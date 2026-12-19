//! Inbound `Call` frame dispatcher wired to Verun v0.23 `task::*` / `db::*`.
//!
//! Security boundary: `PhoneCommand` enum enforces the exact allowlist at
//! serde deserialize time. All argument structs use `camelCase` to match
//! `@verun-cloud/protocol`.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use sqlx::sqlite::SqlitePool;
use tauri::{AppHandle, Emitter};

use crate::accounts::service::resolve_new_session_account;
use crate::db::{self, DbWriteTx};
use crate::pty::ActivePtyMap;
use crate::task::{
    self, ActiveMap, ApprovalResponse, HookPtyMap, PendingApprovalMeta, PendingApprovals,
    PendingControlResponses, SetupInProgress,
};

use super::protocol::{Frame, PhoneCommand};

/// Target max serialized JSON bytes per `Frame::Backfill` chunk — safely under
/// Noise's 65,535-byte single-message ceiling and the relay's 64 KiB cap.
const MAX_BACKFILL_CHUNK_BYTES: usize = 32 * 1024;

/// Max serialized JSON bytes for a single `ListTasks` RPC result frame so large
/// projects never exceed Noise_IK's 65,535-byte transport message limit.
const MAX_LIST_TASKS_BYTES: usize = 56 * 1024;

fn select_companion_tasks(tasks: Vec<db::Task>, max_bytes: usize) -> Vec<db::Task> {
    let mut out = Vec::new();
    // Account for JSON array framing `[]` and `,` separators.
    let mut total_bytes: usize = 2;
    for task in tasks {
        if task.archived {
            continue;
        }
        let Ok(item_len) = serde_json::to_vec(&task).map(|b| b.len()) else {
            continue;
        };
        let sep = if out.is_empty() { 0 } else { 1 };
        if !out.is_empty() && total_bytes + sep + item_len > max_bytes {
            break;
        }
        total_bytes += sep + item_len;
        out.push(task);
    }
    out
}

#[derive(Clone)]
pub struct BridgeDeps {
    pub pool: SqlitePool,
    pub db_tx: DbWriteTx,
    pub active: ActiveMap,
    pub pending_approvals: PendingApprovals,
    pub pending_approval_meta: PendingApprovalMeta,
    pub pending_control: PendingControlResponses,
    pub pty_map: ActivePtyMap,
    pub hook_pty_map: HookPtyMap,
    pub setup_in_progress: SetupInProgress,
    pub peer_label: Arc<str>,
}

fn decode<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("invalid_args: {e}"))
}

fn encode<T: serde::Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| format!("encode_failed: {e}"))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListTasksArgs {
    project_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListSessionsArgs {
    task_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetSessionArgs {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetOutputLinesArgs {
    session_id: String,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    before_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    session_id: String,
    message: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    plan_mode: Option<bool>,
    #[serde(default)]
    thinking_mode: Option<bool>,
    #[serde(default)]
    fast_mode: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RespondToApprovalArgs {
    request_id: String,
    behavior: String,
    #[serde(default)]
    updated_input: Option<Value>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateTaskArgs {
    project_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    initial_prompt: Option<String>,
    #[serde(default)]
    base_branch: Option<String>,
    #[serde(default)]
    agent_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionIdArgs {
    session_id: String,
}

pub async fn dispatch_call(
    app: Option<&AppHandle>,
    deps: &BridgeDeps,
    command: PhoneCommand,
    args: Value,
) -> Result<Value, String> {
    match command {
        PhoneCommand::ListProjects => {
            let projects = db::list_projects(&deps.pool).await?;
            encode(&projects)
        }
        PhoneCommand::ListTasks => {
            let a: ListTasksArgs = decode(args)?;
            let tasks = db::list_tasks_for_project(&deps.pool, &a.project_id).await?;
            let active = select_companion_tasks(tasks, MAX_LIST_TASKS_BYTES);
            encode(&active)
        }
        PhoneCommand::ListSessions => {
            let a: ListSessionsArgs = decode(args)?;
            let sessions = db::list_sessions_for_task(&deps.pool, &a.task_id).await?;
            encode(&sessions)
        }
        PhoneCommand::GetSession => {
            let a: GetSessionArgs = decode(args)?;
            let s = db::get_session(&deps.pool, &a.id).await?;
            encode(&s)
        }
        PhoneCommand::GetOutputLines => {
            let a: GetOutputLinesArgs = decode(args)?;
            let lines = db::get_output_lines(&deps.pool, &a.session_id, a.limit, a.before_id).await?;
            encode(&lines)
        }
        PhoneCommand::SendMessage => {
            let app = app.ok_or_else(|| "headless_unsupported".to_string())?;
            let a: SendMessageArgs = decode(args)?;
            send_message(app, deps, a).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::RespondToApproval => {
            let a: RespondToApprovalArgs = decode(args)?;
            respond_to_approval(deps, a)?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::CreateTask => {
            let app = app.ok_or_else(|| "headless_unsupported".to_string())?;
            let a: CreateTaskArgs = decode(args)?;
            let (task_row, session) = create_task(app, deps, a).await?;
            Ok(serde_json::json!({
                "taskId": task_row.id,
                "sessionId": session.id,
            }))
        }
        PhoneCommand::InterruptSession => {
            let a: SessionIdArgs = decode(args)?;
            task::interrupt_session(&deps.active, &a.session_id).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::CloseSession => {
            let a: SessionIdArgs = decode(args)?;
            close_session(app, deps, &a.session_id).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::AbortMessage => {
            let app = app.ok_or_else(|| "headless_unsupported".to_string())?;
            let a: SessionIdArgs = decode(args)?;
            task::abort_message(app, &deps.db_tx, &deps.active, &a.session_id).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::GetPendingApprovals => {
            let entries: Vec<_> = deps
                .pending_approval_meta
                .iter()
                .map(|e| e.value().clone())
                .collect();
            encode(&entries)
        }
        PhoneCommand::GetActiveSessions => {
            // Only report sessions with an active turn in flight (`busy == true`),
            // not persistent CLI processes sitting warm/idle between turns.
            let ids: Vec<String> = deps
                .active
                .iter()
                .filter(|e| e.value().busy.load(std::sync::atomic::Ordering::SeqCst))
                .map(|e| e.key().clone())
                .collect();
            encode(&ids)
        }
    }
}

async fn send_message(
    app: &AppHandle,
    deps: &BridgeDeps,
    a: SendMessageArgs,
) -> Result<(), String> {
    let session = db::get_session(&deps.pool, &a.session_id)
        .await?
        .ok_or_else(|| format!("session_not_found: {}", a.session_id))?;
    let t = db::get_task(&deps.pool, &session.task_id)
        .await?
        .ok_or_else(|| format!("task_not_found: {}", session.task_id))?;

    let (trust_str, repo_path) = tokio::join!(
        db::get_trust_level(&deps.pool, &session.task_id),
        db::get_repo_path_for_task(&deps.pool, &session.task_id),
    );
    let trust_level = crate::policy::TrustLevel::from_str(&trust_str?);
    let repo_path = repo_path?;

    task::send_message(
        app.clone(),
        &deps.db_tx,
        deps.active.clone(),
        deps.pending_approvals.clone(),
        deps.pending_approval_meta.clone(),
        deps.pending_control.clone(),
        task::SendMessageParams {
            session_id: a.session_id,
            task_id: session.task_id.clone(),
            project_id: t.project_id,
            worktree_path: t.worktree_path,
            repo_path,
            port_offset: t.port_offset,
            trust_level,
            message: a.message,
            resume_session_id: session.resume_session_id,
            attachments: Vec::new(),
            model: a.model,
            plan_mode: a.plan_mode.unwrap_or(false),
            thinking_mode: a.thinking_mode.unwrap_or(false),
            fast_mode: a.fast_mode.unwrap_or(false),
            task_name: t.name,
            agent_type: session.agent_type.clone(),
            account_id: session.account_id,
            external: true,
            wakeup_reason: None,
        },
    )
    .await
}

fn respond_to_approval(deps: &BridgeDeps, a: RespondToApprovalArgs) -> Result<(), String> {
    let (_, tx) = deps
        .pending_approvals
        .remove(&a.request_id)
        .ok_or_else(|| format!("no_pending_approval: {}", a.request_id))?;
    let _ = tx.send(ApprovalResponse {
        behavior: a.behavior,
        updated_input: a.updated_input,
        message: a.message,
    });
    Ok(())
}

async fn create_task(
    app: &AppHandle,
    deps: &BridgeDeps,
    a: CreateTaskArgs,
) -> Result<(crate::db::Task, crate::db::Session), String> {
    let project = db::get_project(&deps.pool, &a.project_id)
        .await?
        .ok_or_else(|| format!("project_not_found: {}", a.project_id))?;

    let agent_type = a
        .agent_type
        .unwrap_or_else(|| project.default_agent_type.clone());
    let account_id = resolve_new_session_account(&deps.pool, &a.project_id, &agent_type, None)
        .await
        .map_err(|e| e.to_ipc())?;

    let branch = a.base_branch.unwrap_or(project.base_branch);
    let port_offset = db::next_port_offset(&deps.pool, &a.project_id).await?;

    let (mut task_row, session) = task::create_task(
        app,
        &deps.db_tx,
        &deps.pty_map,
        &deps.hook_pty_map,
        &deps.setup_in_progress,
        task::CreateTaskParams {
            directory: None,
            project_id: a.project_id,
            repo_path: project.repo_path,
            base_branch: branch,
            setup_hook: project.setup_hook,
            port_offset,
            from_task_window: false,
            agent_type,
            account_id,
            source_window: deps.peer_label.to_string(),
        },
    )
    .await?;

    if let Some(name) = a.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        task_row.name = Some(name.to_string());
        let _ = deps
            .db_tx
            .send(db::DbWrite::UpdateTaskName {
                id: task_row.id.clone(),
                name: name.to_string(),
            })
            .await;
        let _ = app.emit(
            "task-name",
            serde_json::json!({ "taskId": task_row.id, "name": name }),
        );
    }

    if let Some(prompt) = a
        .initial_prompt
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        send_message(
            app,
            deps,
            SendMessageArgs {
                session_id: session.id.clone(),
                message: prompt.to_string(),
                model: None,
                plan_mode: None,
                thinking_mode: None,
                fast_mode: None,
            },
        )
        .await?;
    }

    Ok((task_row, session))
}

async fn close_session(
    app: Option<&AppHandle>,
    deps: &BridgeDeps,
    session_id: &str,
) -> Result<(), String> {
    if let Some((_, mut proc)) = deps.active.remove(session_id) {
        task::graceful_shutdown(&mut proc.child, &proc.stdin).await;
    }
    let task_id = db::get_session(&deps.pool, session_id)
        .await?
        .map(|s| s.task_id);
    deps.db_tx
        .send(db::DbWrite::CloseSession {
            id: session_id.to_string(),
            closed_at: task::epoch_ms(),
        })
        .await
        .map_err(|e| format!("db_write_failed: {e}"))?;
    if let Some(app) = app {
        let _ = app.emit(
            "session-removed",
            serde_json::json!({ "sessionId": session_id, "taskId": task_id }),
        );
    }
    Ok(())
}

/// Normalize a single stored `OutputItem` JSON object into the mobile
/// `@verun-cloud/protocol` `OutputItem` union so `Frame.parse` never fails on
/// desktop-only item variants.
fn normalize_output_item(item: Value) -> Value {
    let Some(obj) = item.as_object() else {
        return serde_json::json!({ "kind": "raw", "text": item.to_string() });
    };
    match obj.get("kind").and_then(|v| v.as_str()) {
        Some("text") => serde_json::json!({
            "kind": "text",
            "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
        }),
        Some("thinking") => serde_json::json!({
            "kind": "thinking",
            "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
        }),
        Some("toolStart") => serde_json::json!({
            "kind": "toolStart",
            "tool": obj.get("tool").and_then(|v| v.as_str()).unwrap_or("tool"),
            "input": match obj.get("input") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            },
        }),
        Some("toolResult") => serde_json::json!({
            "kind": "toolResult",
            "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
            "isError": obj.get("isError").and_then(|v| v.as_bool()).unwrap_or(false),
        }),
        Some("system") => serde_json::json!({
            "kind": "system",
            "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
        }),
        Some("errorMessage") => {
            let mut out = serde_json::json!({
                "kind": "errorMessage",
                "message": obj.get("message").and_then(|v| v.as_str()).unwrap_or("Error"),
            });
            if let Some(raw) = obj.get("raw").and_then(|v| v.as_str()) {
                out["raw"] = Value::String(raw.to_string());
            }
            out
        }
        Some("turnEnd") => {
            let mut out = serde_json::json!({
                "kind": "turnEnd",
                "status": obj.get("status").and_then(|v| v.as_str()).unwrap_or("done"),
            });
            for k in ["timestamp", "cost", "inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens", "error"] {
                if let Some(v) = obj.get(k) {
                    if !v.is_null() {
                        out[k] = v.clone();
                    }
                }
            }
            out
        }
        Some("turnSnapshot") => serde_json::json!({
            "kind": "turnSnapshot",
            "messageUuid": obj.get("messageUuid").and_then(|v| v.as_str()).unwrap_or(""),
        }),
        Some("userMessage") => {
            let mut out = serde_json::json!({
                "kind": "userMessage",
                "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
            });
            if let Some(ts) = obj.get("timestamp").and_then(|v| v.as_i64()) {
                out["timestamp"] = Value::Number(ts.into());
            }
            out
        }
        Some("raw") => serde_json::json!({
            "kind": "raw",
            "text": obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
        }),
        _ => serde_json::json!({ "kind": "raw", "text": item.to_string() }),
    }
}

/// Extract mobile-compatible `OutputItem` values from persisted `output_lines` rows.
pub fn parse_output_lines_to_items(lines: &[db::OutputLine]) -> Vec<Value> {
    let mut items = Vec::new();
    for row in lines {
        if let Ok(parsed) = serde_json::from_str::<Value>(&row.line) {
            match parsed.get("type").and_then(|v| v.as_str()) {
                Some("verun_items") => {
                    if let Some(arr) = parsed.get("items").and_then(|v| v.as_array()) {
                        for it in arr {
                            items.push(normalize_output_item(it.clone()));
                        }
                        continue;
                    }
                }
                Some("verun_user_message") => {
                    let text = parsed
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if !text.is_empty() {
                        items.push(serde_json::json!({
                            "kind": "userMessage",
                            "text": text,
                            "timestamp": row.emitted_at,
                        }));
                    }
                    continue;
                }
                Some("verun_turn_snapshot") => {
                    let uuid = parsed
                        .get("messageUuid")
                        .or_else(|| parsed.get("message_uuid"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    items.push(serde_json::json!({
                        "kind": "turnSnapshot",
                        "messageUuid": uuid,
                    }));
                    continue;
                }
                _ => {}
            }
            if parsed.get("kind").is_some() {
                items.push(normalize_output_item(parsed));
                continue;
            }
        }
        if !row.line.is_empty() {
            items.push(serde_json::json!({ "kind": "raw", "text": row.line }));
        }
    }
    items
}

/// Build one or more size-bounded `Frame::Backfill` chunks for `session_id`
/// so no single Noise transport message exceeds 65,535 bytes.
pub async fn backfill_chunks_for_session(
    pool: &SqlitePool,
    session_id: &str,
) -> Result<Vec<Frame>, String> {
    let lines = db::get_output_lines(pool, session_id, Some(500), None).await?;
    let items = parse_output_lines_to_items(&lines);
    Ok(chunk_backfill_items(session_id, items, MAX_BACKFILL_CHUNK_BYTES))
}

pub fn chunk_backfill_items(session_id: &str, items: Vec<Value>, max_bytes: usize) -> Vec<Frame> {
    if items.is_empty() {
        return vec![Frame::Backfill {
            session_id: session_id.to_string(),
            items: Value::Array(Vec::new()),
            chunk_index: Some(0),
            done: true,
        }];
    }

    let mut chunks: Vec<Vec<Value>> = Vec::new();
    let mut cur: Vec<Value> = Vec::new();
    let mut cur_bytes: usize = 0;

    for item in items {
        let item_bytes = serde_json::to_vec(&item).map(|b| b.len()).unwrap_or(64);
        if !cur.is_empty() && cur_bytes + item_bytes + 2 > max_bytes {
            chunks.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
        cur_bytes += item_bytes + 2;
        cur.push(item);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }

    let total = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(idx, batch)| Frame::Backfill {
            session_id: session_id.to_string(),
            items: Value::Array(batch),
            chunk_index: Some(idx as u32),
            done: idx + 1 == total,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::migrations;

    async fn pool() -> SqlitePool {
        let p = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for m in migrations() {
            sqlx::query(m.sql).execute(&p).await.unwrap();
        }
        p
    }

    #[test]
    fn camel_case_args_decode_for_list_and_output_commands() {
        let lt: ListTasksArgs = decode(serde_json::json!({ "projectId": "p1" })).unwrap();
        assert_eq!(lt.project_id, "p1");

        let ls: ListSessionsArgs = decode(serde_json::json!({ "taskId": "t1" })).unwrap();
        assert_eq!(ls.task_id, "t1");

        let go: GetOutputLinesArgs = decode(serde_json::json!({ "sessionId": "s1" })).unwrap();
        assert_eq!(go.session_id, "s1");

        let ct: CreateTaskArgs = decode(serde_json::json!({
            "projectId": "p1",
            "name": "Fix bug",
            "initialPrompt": "Fix the bug",
            "agentType": "codex"
        }))
        .unwrap();
        assert_eq!(ct.project_id, "p1");
        assert_eq!(ct.name.as_deref(), Some("Fix bug"));
        assert_eq!(ct.initial_prompt.as_deref(), Some("Fix the bug"));
        assert_eq!(ct.agent_type.as_deref(), Some("codex"));
    }

    #[test]
    fn parse_output_lines_unwraps_verun_items_and_chunks() {
        let lines = vec![
            db::OutputLine {
                id: 1,
                session_id: "s1".into(),
                line: serde_json::json!({
                    "type": "verun_items",
                    "items": [
                        { "kind": "userMessage", "text": "hi" },
                        { "kind": "text", "text": "hello world" }
                    ]
                })
                .to_string(),
                emitted_at: 100,
            },
            db::OutputLine {
                id: 2,
                session_id: "s1".into(),
                line: "plain raw line".into(),
                emitted_at: 101,
            },
        ];
        let items = parse_output_lines_to_items(&lines);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["kind"], "userMessage");
        assert_eq!(items[1]["kind"], "text");
        assert_eq!(items[2]["kind"], "raw");

        let chunks = chunk_backfill_items("s1", items, 50);
        assert!(chunks.len() >= 2);
        for (i, frame) in chunks.iter().enumerate() {
            match frame {
                Frame::Backfill {
                    chunk_index, done, ..
                } => {
                    assert_eq!(*chunk_index, Some(i as u32));
                    assert_eq!(*done, i + 1 == chunks.len());
                }
                _ => panic!("expected Backfill"),
            }
        }
    }

    #[test]
    fn parse_verun_user_message_and_turn_snapshot_envelopes() {
        let lines = vec![
            db::OutputLine {
                id: 1,
                session_id: "s1".into(),
                line: serde_json::json!({
                    "type": "verun_user_message",
                    "text": "we need a better name",
                    "attachments": [],
                    "plan_mode": false
                })
                .to_string(),
                emitted_at: 1234,
            },
            db::OutputLine {
                id: 2,
                session_id: "s1".into(),
                line: serde_json::json!({
                    "type": "verun_turn_snapshot",
                    "messageUuid": "uuid-1"
                })
                .to_string(),
                emitted_at: 1235,
            },
        ];
        let items = parse_output_lines_to_items(&lines);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["kind"], "userMessage");
        assert_eq!(items[0]["text"], "we need a better name");
        assert_eq!(items[0]["timestamp"], 1234);
        assert_eq!(items[1]["kind"], "turnSnapshot");
        assert_eq!(items[1]["messageUuid"], "uuid-1");
    }

    #[tokio::test]
    async fn backfill_empty_session_emits_single_done_chunk() {
        let p = pool().await;
        let frames = backfill_chunks_for_session(&p, "missing").await.unwrap();
        assert_eq!(frames.len(), 1);
        match &frames[0] {
            Frame::Backfill {
                session_id,
                items,
                chunk_index,
                done,
            } => {
                assert_eq!(session_id, "missing");
                assert_eq!(*chunk_index, Some(0));
                assert!(*done);
                assert_eq!(items.as_array().unwrap().len(), 0);
            }
            _ => panic!("expected Backfill"),
        }
    }

    #[test]
    fn select_companion_tasks_filters_archived_and_respects_noise_budget() {
        let make = |id: &str, archived: bool, pad: usize| db::Task {
            id: id.into(),
            project_id: "p1".into(),
            name: Some("x".repeat(pad)),
            worktree_path: "/tmp/wt".into(),
            existing_directory: false,
            is_git: true,
            branch: format!("branch-{id}"),
            created_at: 100,
            merge_base_sha: None,
            port_offset: 0,
            archived,
            archived_at: if archived { Some(200) } else { None },
            last_commit_message: None,
            parent_task_id: None,
            agent_type: "claude".into(),
            last_pushed_sha: None,
        };
        let input = vec![
            make("a1", false, 100),
            make("arch1", true, 100),
            make("a2", false, 100),
            make("a3", false, 100),
        ];
        // Excludes archived tasks, preserves order, and caps serialized bytes.
        let filtered = select_companion_tasks(input, 900);
        assert!(filtered.iter().all(|t| !t.archived));
        assert!(filtered.len() >= 1 && filtered.len() < 3);
        let bytes = serde_json::to_vec(&filtered).unwrap().len();
        assert!(bytes <= 900);
    }
}
