//! Inbound `Call` frame dispatcher wired to Verun v0.23 `task::*` / `db::*`.
//!
//! Security boundary: `PhoneCommand` enum enforces the exact allowlist at
//! serde deserialize time. All argument structs use `camelCase` to match
//! `@verun-cloud/protocol`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::Deserialize;
use serde_json::Value;
use sqlx::sqlite::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};

use crate::accounts::service::resolve_new_session_account;
use crate::blob;
use crate::db::{self, DbWriteTx};
use crate::live_output::LiveOutput;
use crate::pty::ActivePtyMap;
use crate::stream::OutputItem;
use crate::task::{
    self, ActiveMap, ApprovalResponse, HookPtyMap, PendingApprovalMeta, PendingApprovals,
    PendingControlResponses, SetupInProgress,
};
use crate::voice::catalog::Language;
use crate::voice::runtime::VoiceService;

use super::protocol::{Frame, PhoneCommand};

/// Target max serialized JSON bytes per `Frame::Backfill` chunk — safely under
/// Noise's 65,535-byte single-message ceiling and the relay's 64 KiB cap.
const MAX_BACKFILL_CHUNK_BYTES: usize = 32 * 1024;

/// Max serialized JSON bytes for a single `ListTasks` RPC result frame so large
/// projects never exceed Noise_IK's 65,535-byte transport message limit.
const MAX_LIST_TASKS_BYTES: usize = 56 * 1024;

/// Same ceiling for everything `Bootstrap` answers with, and how much of it the
/// two extras may take before they are left for the phone to ask for.
const MAX_BOOTSTRAP_BYTES: usize = 56 * 1024;
const MAX_BOOTSTRAP_APPROVALS_BYTES: usize = 16 * 1024;
const MAX_BOOTSTRAP_SESSIONS_BYTES: usize = 16 * 1024;

/// How many of the most recently active tasks `Bootstrap` sends sessions for.
const BOOTSTRAP_RECENT_TASKS: usize = 10;

/// Max raw bytes per media read/upload chunk (~48 KiB base64 JSON, safely under
/// Noise_IK's 65,535-byte single-message ceiling).
const MAX_MEDIA_CHUNK_BYTES: usize = 36 * 1024;

/// Hard cap on a single media transfer (25 MiB).
const MAX_MEDIA_TOTAL_BYTES: usize = 25 * 1024 * 1024;

/// Hard cap on total chunks per upload so a crafted `totalChunks` cannot OOM.
const MAX_MEDIA_CHUNKS: usize = 1024;

/// Global RAM cap across all concurrent in-flight uploads (64 MiB).
const MAX_PENDING_UPLOAD_RAM_BYTES: usize = 64 * 1024 * 1024;

/// Hard cap on a voice audio upload (5 MiB).
const MAX_VOICE_UPLOAD_BYTES: usize = 5 * 1024 * 1024;

/// TTL for abandoned in-flight chunked uploads.
const UPLOAD_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
struct UploadBuffer {
    total_chunks: usize,
    received: usize,
    total_bytes: usize,
    chunks: Vec<Option<Vec<u8>>>,
    mime_type: String,
    name: String,
    updated_at: Option<Instant>,
}

#[derive(Clone, Default)]
pub struct PendingUploads(Arc<Mutex<HashMap<String, UploadBuffer>>>);

impl PendingUploads {
    #[allow(clippy::too_many_arguments)]
    fn push_chunk(
        &self,
        upload_id: &str,
        chunk_index: usize,
        total_chunks: usize,
        bytes: Vec<u8>,
        mime_type: &str,
        name: &str,
        max_total_bytes: usize,
    ) -> Result<Option<(Vec<u8>, String, String)>, String> {
        if total_chunks == 0 || total_chunks > MAX_MEDIA_CHUNKS || chunk_index >= total_chunks {
            return Err("invalid_chunk_index".to_string());
        }
        if bytes.len() > MAX_MEDIA_CHUNK_BYTES {
            return Err("chunk_too_large".to_string());
        }
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        map.retain(|_, v| {
            v.updated_at
                .is_some_and(|t| now.saturating_duration_since(t) < UPLOAD_TTL)
        });
        if !map.contains_key(upload_id) && map.len() >= 16 {
            return Err("too_many_concurrent_uploads".to_string());
        }
        let global_bytes: usize = map.values().map(|v| v.total_bytes).sum();
        if global_bytes.saturating_add(bytes.len()) > MAX_PENDING_UPLOAD_RAM_BYTES {
            return Err("upload_memory_limit".to_string());
        }
        let entry = map
            .entry(upload_id.to_string())
            .or_insert_with(|| UploadBuffer {
                total_chunks,
                received: 0,
                total_bytes: 0,
                chunks: vec![None; total_chunks],
                mime_type: mime_type.to_string(),
                name: name.to_string(),
                updated_at: Some(now),
            });
        if entry.total_chunks != total_chunks {
            return Err("chunk_count_mismatch".to_string());
        }
        if entry.chunks[chunk_index].is_some() {
            return Err("duplicate_chunk_index".to_string());
        }
        if entry.total_bytes.saturating_add(bytes.len()) > max_total_bytes {
            map.remove(upload_id);
            return Err("upload_too_large".to_string());
        }
        entry.updated_at = Some(now);
        entry.received += 1;
        entry.total_bytes += bytes.len();
        entry.chunks[chunk_index] = Some(bytes);

        if entry.received == entry.total_chunks {
            let done = map.remove(upload_id).expect("entry present");
            let mut full = Vec::with_capacity(done.total_bytes);
            for part in done.chunks.into_iter().flatten() {
                full.extend_from_slice(&part);
            }
            Ok(Some((full, done.mime_type, done.name)))
        } else {
            Ok(None)
        }
    }
}

fn validate_sha256_hex(hash: &str) -> Result<(), String> {
    if hash.len() != 64 || !hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("invalid_blob_hash".to_string());
    }
    Ok(())
}

fn sanitize_attachment_name(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("attachment");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '[' | ']' | '/' | '\\'))
        .take(120)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "attachment".to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_allowed_upload_media_mime(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "image/png"
            | "image/jpeg"
            | "image/jpg"
            | "image/webp"
            | "image/gif"
            | "image/heic"
            | "image/heif"
            | "video/mp4"
            | "video/quicktime"
            | "video/webm"
    )
}

fn is_allowed_voice_mime(mime: &str) -> bool {
    matches!(
        mime.to_ascii_lowercase().as_str(),
        "audio/wav"
            | "audio/x-wav"
            | "audio/mp4"
            | "audio/m4a"
            | "audio/x-m4a"
            | "audio/aac"
            | "audio/mpeg"
            | "audio/ogg"
            | "audio/webm"
    )
}

/// What is going on right now, for ranking and badging tasks.
#[derive(Default)]
struct Activity {
    last_active: HashMap<String, i64>,
    running_tasks: HashSet<String>,
    terminal_tasks: HashSet<String>,
    session_ids: HashSet<String>,
}

struct RankedTask {
    id: String,
    project_id: String,
    last_active: i64,
    created_at: i64,
    json: Value,
}

/// Tasks as the phone lists them: no archived ones, badged with what they are
/// doing, most recently active first to match the desktop's Recent view.
fn rank_tasks(tasks: Vec<db::Task>, activity: &Activity) -> Vec<RankedTask> {
    let mut ranked: Vec<RankedTask> = tasks
        .into_iter()
        .filter(|task| !task.archived)
        .filter_map(|task| {
            let last_active = activity
                .last_active
                .get(&task.id)
                .copied()
                .unwrap_or(task.created_at)
                .max(task.created_at);
            let mut json = serde_json::to_value(&task).ok()?;
            json["lastActiveAt"] = last_active.into();
            json["isRunning"] = activity.running_tasks.contains(&task.id).into();
            json["isTerminal"] = activity.terminal_tasks.contains(&task.id).into();
            Some(RankedTask {
                id: task.id,
                project_id: task.project_id,
                last_active,
                created_at: task.created_at,
                json,
            })
        })
        .collect();
    ranked.sort_by_key(|task| std::cmp::Reverse((task.last_active, task.created_at)));
    ranked
}

/// How many of `ranked` fit in `max_bytes`, taken from the top so that running
/// out of room only ever costs the tasks that have been quiet the longest.
fn tasks_that_fit(ranked: &[RankedTask], max_bytes: usize) -> usize {
    let mut total_bytes = 2;
    ranked
        .iter()
        .take_while(|task| {
            total_bytes += json_len(&task.json) + 1;
            total_bytes <= max_bytes
        })
        .count()
}

#[derive(Clone)]
pub struct BridgeDeps {
    pub pool: SqlitePool,
    pub db_tx: DbWriteTx,
    pub live: LiveOutput,
    pub active: ActiveMap,
    pub pending_approvals: PendingApprovals,
    pub pending_approval_meta: PendingApprovalMeta,
    pub pending_control: PendingControlResponses,
    pub pty_map: ActivePtyMap,
    pub hook_pty_map: HookPtyMap,
    pub setup_in_progress: SetupInProgress,
    pub app_data_dir: Option<PathBuf>,
    pub pending_uploads: PendingUploads,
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
    /// When true, return normalized mobile `OutputItem`s bounded under Noise's
    /// 65 KB ceiling along with `{ items, oldestLineId, hasMore }` pagination cursor.
    #[serde(default)]
    parsed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendMessageArgs {
    session_id: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    attachments: Vec<task::AttachmentRef>,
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
struct UploadBlobChunkArgs {
    upload_id: String,
    chunk_index: usize,
    total_chunks: usize,
    data_b64: String,
    mime_type: String,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadBlobChunkArgs {
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    task_id: Option<String>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    length: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscribeAudioArgs {
    upload_id: String,
    chunk_index: usize,
    total_chunks: usize,
    data_b64: String,
    mime_type: String,
    #[serde(default)]
    language: Option<String>,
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
        PhoneCommand::Bootstrap => bootstrap(app, deps).await,
        PhoneCommand::ListProjects => {
            let projects = db::list_projects(&deps.pool).await?;
            encode(&projects)
        }
        PhoneCommand::ListTasks => {
            let a: ListTasksArgs = decode(args)?;
            let tasks = db::list_tasks_for_project(&deps.pool, &a.project_id).await?;
            let mut ranked = rank_tasks(tasks, &current_activity(app, deps).await);
            ranked.truncate(tasks_that_fit(&ranked, MAX_LIST_TASKS_BYTES));
            Ok(ranked.into_iter().map(|task| task.json).collect())
        }
        PhoneCommand::ListSessions => {
            let a: ListSessionsArgs = decode(args)?;
            let in_terminal = active_terminal_session_ids(app);
            encode(&list_live_sessions(deps, &a.task_id, &in_terminal).await?)
        }
        PhoneCommand::GetSession => {
            let a: GetSessionArgs = decode(args)?;
            let mut s = db::get_session(&deps.pool, &a.id).await?;
            if let Some(ref mut sess) = s {
                if active_terminal_session_ids(app).contains(&sess.id) {
                    sess.status = "running".to_string();
                }
            }
            encode(&s)
        }
        PhoneCommand::GetOutputLines => {
            let a: GetOutputLinesArgs = decode(args)?;
            if a.parsed {
                let page_limit = a.limit.unwrap_or(INITIAL_BACKFILL_LINES).clamp(1, 100);
                let mut rows =
                    db::get_output_lines(&deps.pool, &a.session_id, Some(page_limit + 1), a.before_id)
                        .await?;
                let db_has_more = rows.len() as i64 > page_limit;
                if db_has_more {
                    rows.remove(0);
                }
                let page = build_newest_output_page(&rows, db_has_more, MAX_PAGE_RESULT_BYTES);
                Ok(serde_json::json!({
                    "items": page.items,
                    "oldestLineId": page.oldest_line_id,
                    "hasMore": page.has_more,
                }))
            } else {
                let lines =
                    db::get_output_lines(&deps.pool, &a.session_id, a.limit, a.before_id).await?;
                encode(&lines)
            }
        }
        PhoneCommand::SendMessage => {
            let app = app.ok_or_else(|| "headless_unsupported".to_string())?;
            let a: SendMessageArgs = decode(args)?;
            send_message(app, deps, a).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::RespondToApproval => {
            let a: RespondToApprovalArgs = decode(args)?;
            respond_to_approval(app, deps, a)?;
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
            if let Some(app) = app {
                if let Some(tid) = live_claude_terminal_id(app, deps, &a.session_id) {
                    crate::activity::terminal_interrupt(app, &tid);
                    let map = deps.pty_map.clone();
                    tokio::task::spawn_blocking(move || crate::pty::write_pty(&map, &tid, b"\x1b"))
                        .await
                        .map_err(|e| format!("pty_interrupt_join: {e}"))??;
                    return Ok(serde_json::json!({ "ok": true }));
                }
            }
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
            if let Some(tid) = live_claude_terminal_id(app, deps, &a.session_id) {
                crate::activity::terminal_interrupt(app, &tid);
                let map = deps.pty_map.clone();
                tokio::task::spawn_blocking(move || crate::pty::write_pty(&map, &tid, b"\x1b"))
                    .await
                    .map_err(|e| format!("pty_abort_join: {e}"))??;
                return Ok(serde_json::json!({ "ok": true }));
            }
            task::abort_message(app, &deps.db_tx, &deps.active, &a.session_id).await?;
            Ok(serde_json::json!({ "ok": true }))
        }
        PhoneCommand::GetPendingApprovals => pending_approvals(deps),
        PhoneCommand::GetActiveSessions => encode(&active_session_ids(app, deps)),
        PhoneCommand::UploadBlobChunk => {
            let a: UploadBlobChunkArgs = decode(args)?;
            upload_blob_chunk(deps, a).await
        }
        PhoneCommand::ReadBlobChunk => {
            let a: ReadBlobChunkArgs = decode(args)?;
            read_blob_chunk(deps, a).await
        }
        PhoneCommand::TranscribeAudio => {
            let app = app.ok_or_else(|| "headless_unsupported".to_string())?;
            let a: TranscribeAudioArgs = decode(args)?;
            transcribe_audio(app, deps, a).await
        }
    }
}

/// Sessions doing something right now: busy chat sessions, and Claude terminal
/// sessions that are working or waiting on an answer.
fn active_session_ids(app: Option<&AppHandle>, deps: &BridgeDeps) -> HashSet<String> {
    let mut ids = active_terminal_session_ids(app);
    ids.extend(
        deps.active
            .iter()
            .filter(|e| e.value().busy.load(std::sync::atomic::Ordering::SeqCst))
            .map(|e| e.key().clone()),
    );
    ids
}

async fn current_activity(app: Option<&AppHandle>, deps: &BridgeDeps) -> Activity {
    let last_active: Vec<(String, Option<i64>)> = sqlx::query_as(
        "SELECT task_id, MAX(COALESCE(last_active_at, started_at)) \
         FROM sessions WHERE closed_at IS NULL GROUP BY task_id",
    )
    .fetch_all(&deps.pool)
    .await
    .unwrap_or_default();
    let mut activity = Activity {
        last_active: last_active
            .into_iter()
            .filter_map(|(task_id, at)| Some((task_id, at?)))
            .collect(),
        session_ids: active_session_ids(app, deps),
        ..Default::default()
    };
    if let Some(terminals) =
        app.and_then(|app| app.try_state::<crate::claude_terminal::ClaudeTerminalMap>())
    {
        for entry in terminals.iter() {
            if deps.pty_map.contains_key(&entry.value().terminal_id) {
                activity.terminal_tasks.insert(entry.value().task_id.clone());
            }
        }
    }
    for session_id in &activity.session_ids {
        if let Ok(Some(session)) = db::get_session(&deps.pool, session_id).await {
            activity.running_tasks.insert(session.task_id);
        }
    }
    activity
}

/// A task's sessions with the status they really have: a live Claude terminal
/// is running whatever its row says, and the rest are reconciled against the
/// processes that exist.
async fn list_live_sessions(
    deps: &BridgeDeps,
    task_id: &str,
    in_terminal: &HashSet<String>,
) -> Result<Vec<db::Session>, String> {
    let mut sessions = db::list_sessions_for_task(&deps.pool, task_id).await?;
    for session in &mut sessions {
        if in_terminal.contains(&session.id) {
            session.status = "running".to_string();
        } else {
            let session = std::slice::from_mut(session);
            task::reconcile_listed_sessions(&deps.active, &deps.db_tx, session);
        }
    }
    Ok(sessions)
}

/// Every approval waiting for an answer, sharing one frame between them.
fn pending_approvals(deps: &BridgeDeps) -> Result<Value, String> {
    let entries: Vec<_> = deps
        .pending_approval_meta
        .iter()
        .map(|e| e.value().clone())
        .collect();
    let max_each = MAX_PAGE_RESULT_BYTES / entries.len().max(1);
    let mut approvals = encode(&entries)?;
    for approval in approvals.as_array_mut().into_iter().flatten() {
        clip_approval(approval, max_each);
    }
    Ok(approvals)
}

/// Cut a tool's input down to what a phone can receive, which is still enough
/// to judge the request by. Allowing it runs the original, untouched input.
/// The exception is a question: the phone answers one by sending its input back
/// with the answers filled in, so that has to stay exactly as it was asked.
pub(super) fn clip_approval(approval: &mut Value, max_bytes: usize) {
    if approval["toolName"] == "AskUserQuestion" {
        return;
    }
    let Some(input) = approval.get_mut("toolInput") else {
        return;
    };
    let mut max_text = max_bytes / 2;
    while json_len(input) > max_bytes {
        if max_text < 32 {
            *input = serde_json::json!({ "input": clip_text(&input.to_string(), max_bytes / 2) });
            return;
        }
        clip_strings(input, max_text);
        max_text /= 2;
    }
}

fn clip_strings(value: &mut Value, max_bytes: usize) {
    match value {
        Value::String(text) => *text = clip_text(text, max_bytes),
        Value::Array(items) => items.iter_mut().for_each(|v| clip_strings(v, max_bytes)),
        Value::Object(fields) => fields.values_mut().for_each(|v| clip_strings(v, max_bytes)),
        _ => {}
    }
}

/// Everything the phone's dashboard opens with, in one round trip instead of
/// one per project and then some. It has to fit one frame, so whatever does not
/// is left out rather than cut in half, for the phone to ask for by itself:
/// projects whose task list is incomplete are named in `truncatedProjects`, and
/// `pendingApprovals` is missing when they are too large to come along.
async fn bootstrap(app: Option<&AppHandle>, deps: &BridgeDeps) -> Result<Value, String> {
    let projects = db::list_projects(&deps.pool).await?;
    let activity = current_activity(app, deps).await;
    let in_terminal = active_terminal_session_ids(app);

    let mut tasks = Vec::new();
    for project in &projects {
        tasks.extend(db::list_tasks_for_project(&deps.pool, &project.id).await?);
    }
    let ranked = rank_tasks(tasks, &activity);

    let mut task_sessions = serde_json::Map::new();
    for task in ranked.iter().take(BOOTSTRAP_RECENT_TASKS) {
        let sessions = encode(&list_live_sessions(deps, &task.id, &in_terminal).await?)?;
        task_sessions.insert(task.id.clone(), sessions);
        if json_len(&task_sessions) > MAX_BOOTSTRAP_SESSIONS_BYTES {
            task_sessions.remove(&task.id);
        }
    }

    // Start from the worst case, every project cut short, and fill what is left.
    let project_ids: Vec<&str> = projects.iter().map(|p| p.id.as_str()).collect();
    let mut boot = serde_json::json!({
        "projects": projects,
        "tasksByProject": project_ids
            .iter()
            .map(|id| (id.to_string(), Value::Array(Vec::new())))
            .collect::<serde_json::Map<_, _>>(),
        "taskSessions": task_sessions,
        "activeSessionIds": activity.session_ids,
        "truncatedProjects": project_ids,
    });
    let approvals = pending_approvals(deps)?;
    if json_len(&approvals) <= MAX_BOOTSTRAP_APPROVALS_BYTES {
        boot["pendingApprovals"] = approvals;
    }
    let room = MAX_BOOTSTRAP_BYTES
        .checked_sub(json_len(&boot))
        .ok_or_else(|| "response_too_large".to_string())?;

    let (sent, left_out) = ranked.split_at(tasks_that_fit(&ranked, room));
    for task in sent {
        if let Some(list) = boot["tasksByProject"][&task.project_id].as_array_mut() {
            list.push(task.json.clone());
        }
    }
    let cut_short: HashSet<&str> = left_out.iter().map(|t| t.project_id.as_str()).collect();
    boot["truncatedProjects"] = encode(&cut_short)?;
    Ok(boot)
}

fn active_terminal_session_ids(app: Option<&AppHandle>) -> HashSet<String> {
    let mut out = HashSet::new();
    let Some(app) = app else {
        return out;
    };
    if let Some(store) = app.try_state::<crate::activity::ActivityStore>() {
        for act in store.snapshot() {
            if matches!(
                act.phase,
                crate::activity::Phase::Working | crate::activity::Phase::Waiting
            ) {
                out.insert(act.session_id);
            }
        }
    }
    out
}

fn live_claude_terminal_id(
    app: &AppHandle,
    deps: &BridgeDeps,
    session_id: &str,
) -> Option<String> {
    let ct_map = app.try_state::<crate::claude_terminal::ClaudeTerminalMap>()?;
    let entry = ct_map.get(session_id)?;
    let tid = entry.terminal_id.clone();
    deps.pty_map.contains_key(&tid).then_some(tid)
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

    // If this session currently has a live Claude Terminal PTY open on Desktop,
    // inject the prompt directly into the terminal (bracketed paste + Enter) so
    // the Desktop terminal stays open and claude_transcript_tail streams the
    // turn live back to Mobile's UI mode.
    if let Some(terminal_id) = live_claude_terminal_id(app, deps, &a.session_id) {
        let mut prompt = a.message.trim().to_string();
        if !a.attachments.is_empty() {
            for att_ref in &a.attachments {
                validate_sha256_hex(&att_ref.hash)?;
                if !is_allowed_upload_media_mime(&att_ref.mime_type) {
                    return Err("unsupported_media_mime".to_string());
                }
            }
            let dir = deps
                .app_data_dir
                .as_deref()
                .ok_or_else(|| "app_data_dir_unavailable".to_string())?;
            let resolved = task::resolve_attachments(&a.attachments, dir).await?;
            let media_dir = dir.join("companion-media");
            tokio::fs::create_dir_all(&media_dir)
                .await
                .map_err(|e| format!("media_dir_failed: {e}"))?;
            let mut notes = Vec::new();
            for att in &resolved {
                validate_sha256_hex(&att.hash)?;
                let ext = ext_for_mime(&att.mime_type);
                let file_path = media_dir.join(format!("{}.{ext}", att.hash));
                if !file_path.exists() {
                    tokio::fs::write(&file_path, &att.data)
                        .await
                        .map_err(|e| format!("media_write_failed: {e}"))?;
                }
                let kind = if att.mime_type.starts_with("video/") {
                    "video"
                } else {
                    "image"
                };
                let safe_name = sanitize_attachment_name(&att.name);
                notes.push(format!("[Attached {kind} ({safe_name}): {}]", file_path.display()));
            }
            if !notes.is_empty() {
                if !prompt.is_empty() {
                    prompt.push_str("\n\n");
                }
                prompt.push_str(&notes.join("\n"));
            }
        }
        if prompt.is_empty() {
            return Err("empty_message".to_string());
        }
        // Prevent embedded bracketed-paste terminator sequences from breaking framing.
        let safe_prompt = prompt.replace("\x1b[201~", "");
        let paste_payload = format!("\x1b[200~{safe_prompt}\x1b[201~").into_bytes();
        let map1 = deps.pty_map.clone();
        let tid1 = terminal_id.clone();
        tokio::task::spawn_blocking(move || crate::pty::write_pty(&map1, &tid1, &paste_payload))
            .await
            .map_err(|e| format!("pty_write_join: {e}"))??;
        tokio::time::sleep(Duration::from_millis(60)).await;
        let map2 = deps.pty_map.clone();
        tokio::task::spawn_blocking(move || crate::pty::write_pty(&map2, &terminal_id, b"\r"))
            .await
            .map_err(|e| format!("pty_enter_join: {e}"))??;
        let _ = deps
            .db_tx
            .send(db::DbWrite::TouchSession {
                id: a.session_id,
                at: task::epoch_ms(),
            })
            .await;
        return Ok(());
    }

    let (trust_str, repo_path) = tokio::join!(
        db::get_trust_level(&deps.pool, &session.task_id),
        db::get_repo_path_for_task(&deps.pool, &session.task_id),
    );
    let trust_level = crate::policy::TrustLevel::from_str(&trust_str?);
    let repo_path = repo_path?;

    let mut message = a.message;
    let attachments = if a.attachments.is_empty() {
        Vec::new()
    } else {
        for att_ref in &a.attachments {
            validate_sha256_hex(&att_ref.hash)?;
            if !is_allowed_upload_media_mime(&att_ref.mime_type) {
                return Err("unsupported_media_mime".to_string());
            }
        }
        let dir = deps
            .app_data_dir
            .as_deref()
            .ok_or_else(|| "app_data_dir_unavailable".to_string())?;
        let resolved = task::resolve_attachments(&a.attachments, dir).await?;
        // Materialize any video attachments to a readable file path so Claude
        // can inspect/process them (e.g. via ffmpeg) while keeping the ref in
        // `verun_user_message` for native video rendering on desktop & mobile.
        let mut video_notes = Vec::new();
        for att in &resolved {
            if att.mime_type.starts_with("video/") {
                validate_sha256_hex(&att.hash)?;
                let ext = ext_for_mime(&att.mime_type);
                let media_dir = dir.join("companion-media");
                tokio::fs::create_dir_all(&media_dir)
                    .await
                    .map_err(|e| format!("media_dir_failed: {e}"))?;
                let file_path = media_dir.join(format!("{}.{ext}", att.hash));
                if !file_path.exists() {
                    tokio::fs::write(&file_path, &att.data)
                        .await
                        .map_err(|e| format!("media_write_failed: {e}"))?;
                }
                let safe_name = sanitize_attachment_name(&att.name);
                video_notes.push(format!(
                    "[Attached video ({safe_name}): {}]",
                    file_path.display()
                ));
            }
        }
        if !video_notes.is_empty() {
            if !message.trim().is_empty() {
                message.push_str("\n\n");
            }
            message.push_str(&video_notes.join("\n"));
        }
        resolved
    };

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
            message,
            resume_session_id: session.resume_session_id,
            attachments,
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

fn ext_for_mime(mime: &str) -> &'static str {
    match mime.to_ascii_lowercase().as_str() {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/heic" => "heic",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" | "audio/aac" => "m4a",
        _ => "bin",
    }
}

fn mime_for_ext(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        "heic" => Some("image/heic"),
        "mp4" | "m4v" => Some("video/mp4"),
        "mov" => Some("video/quicktime"),
        "webm" => Some("video/webm"),
        _ => None,
    }
}

/// Security boundary for `read_blob_chunk` by filesystem path: only permits
/// reading image/video files whose canonical path lies inside an allowed root.
fn resolve_allowed_media_path(raw_path: &str, allowed_roots: &[PathBuf]) -> Result<(PathBuf, &'static str), String> {
    let candidate = Path::new(raw_path);
    let ext = candidate
        .extension()
        .and_then(|e| e.to_str())
        .ok_or_else(|| "unsupported_media_extension".to_string())?;
    let mime = mime_for_ext(ext).ok_or_else(|| "unsupported_media_extension".to_string())?;
    let canon = std::fs::canonicalize(candidate).map_err(|_| "media_not_found".to_string())?;
    let allowed = allowed_roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|cr| canon.starts_with(&cr))
            .unwrap_or(false)
    });
    if !allowed {
        return Err("media_path_denied".to_string());
    }
    Ok((canon, mime))
}

async fn upload_blob_chunk(deps: &BridgeDeps, a: UploadBlobChunkArgs) -> Result<Value, String> {
    if !is_allowed_upload_media_mime(&a.mime_type) {
        return Err("unsupported_media_mime".to_string());
    }
    let dir = deps
        .app_data_dir
        .as_deref()
        .ok_or_else(|| "app_data_dir_unavailable".to_string())?;
    let bytes = B64
        .decode(&a.data_b64)
        .map_err(|e| format!("invalid_base64: {e}"))?;
    let default_name = format!("upload.{}", ext_for_mime(&a.mime_type));
    let name = sanitize_attachment_name(a.name.as_deref().unwrap_or(&default_name));
    match deps.pending_uploads.push_chunk(
        &a.upload_id,
        a.chunk_index,
        a.total_chunks,
        bytes,
        &a.mime_type,
        &name,
        MAX_MEDIA_TOTAL_BYTES,
    )? {
        Some((full, mime_type, final_name)) => {
            let blob_ref = blob::write_blob(&deps.pool, dir, &mime_type, &full).await?;
            let att = task::AttachmentRef {
                hash: blob_ref.hash,
                mime_type: blob_ref.mime,
                name: final_name,
                size: blob_ref.size,
            };
            Ok(serde_json::json!({
                "done": true,
                "attachment": att,
            }))
        }
        None => Ok(serde_json::json!({
            "done": false,
            "chunkIndex": a.chunk_index,
        })),
    }
}

async fn read_blob_chunk(deps: &BridgeDeps, a: ReadBlobChunkArgs) -> Result<Value, String> {
    use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

    let chunk_len = a
        .length
        .unwrap_or(MAX_MEDIA_CHUNK_BYTES)
        .clamp(1, MAX_MEDIA_CHUNK_BYTES);

    let (slice, total_size, mime_type, name): (Vec<u8>, usize, String, String) =
        if let Some(hash) = a.hash.as_deref() {
            validate_sha256_hex(hash)?;
            let dir = deps
                .app_data_dir
                .as_deref()
                .ok_or_else(|| "app_data_dir_unavailable".to_string())?;
            let mime: String = sqlx::query_scalar("SELECT mime FROM blobs WHERE hash = ?")
                .bind(hash)
                .fetch_optional(&deps.pool)
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_else(|| "application/octet-stream".to_string());
            let (chunk, total_size) =
                blob::read_blob_range(dir, hash, a.offset, chunk_len, MAX_MEDIA_TOTAL_BYTES)
                    .await?;
            let name = format!("{}.{}", &hash[..12], ext_for_mime(&mime));
            (chunk, total_size, mime, name)
        } else if let Some(raw_path) = a.path.as_deref() {
            // Require a valid taskId so path reads stay jailed strictly to that
            // task's worktree/repo and Verun's dedicated companion-media dir.
            let task_id = a
                .task_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "missing_task_id".to_string())?;
            let t = db::get_task(&deps.pool, task_id)
                .await?
                .ok_or_else(|| format!("task_not_found: {task_id}"))?;
            let mut roots: Vec<PathBuf> = vec![PathBuf::from(&t.worktree_path)];
            if let Ok(repo) = db::get_repo_path_for_task(&deps.pool, task_id).await {
                roots.push(PathBuf::from(repo));
            }
            if let Some(dir) = &deps.app_data_dir {
                roots.push(dir.join("companion-media"));
            }

            let raw_owned = raw_path.to_string();
            let (canon, mime) = tokio::task::spawn_blocking(move || {
                if Path::new(&raw_owned).is_absolute() {
                    resolve_allowed_media_path(&raw_owned, &roots)
                } else {
                    for r in &roots {
                        let joined = r.join(&raw_owned);
                        if let Some(s) = joined.to_str() {
                            if let Ok(ok) = resolve_allowed_media_path(s, &roots) {
                                return Ok(ok);
                            }
                        }
                    }
                    Err("media_not_found".to_string())
                }
            })
            .await
            .map_err(|e| format!("media_join_error: {e}"))??;

            let mut file = tokio::fs::File::open(&canon)
                .await
                .map_err(|e| format!("media_open_failed: {e}"))?;
            let meta = file
                .metadata()
                .await
                .map_err(|e| format!("media_stat_failed: {e}"))?;
            let total_size =
                usize::try_from(meta.len()).map_err(|_| "media_too_large".to_string())?;
            if total_size > MAX_MEDIA_TOTAL_BYTES {
                return Err("media_too_large".to_string());
            }
            let start = a.offset.min(total_size);
            file.seek(std::io::SeekFrom::Start(start as u64))
                .await
                .map_err(|e| format!("media_seek_failed: {e}"))?;
            let to_read = chunk_len.min(total_size - start);
            let mut chunk = Vec::with_capacity(to_read);
            file.take(to_read as u64)
                .read_to_end(&mut chunk)
                .await
                .map_err(|e| format!("media_read_failed: {e}"))?;
            let name = canon
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("media")
                .to_string();
            (chunk, total_size, mime.to_string(), name)
        } else {
            return Err("missing_hash_or_path".to_string());
        };

    let start = a.offset.min(total_size);
    let end = start.saturating_add(slice.len());
    Ok(serde_json::json!({
        "dataB64": B64.encode(&slice),
        "mimeType": mime_type,
        "totalSize": total_size,
        "offset": start,
        "eof": end >= total_size,
        "name": name,
    }))
}

#[cfg(test)]
use crate::voice::audio_decode::decode_wav_to_16k_f32;

async fn transcribe_audio(
    app: &AppHandle,
    deps: &BridgeDeps,
    a: TranscribeAudioArgs,
) -> Result<Value, String> {
    if !is_allowed_voice_mime(&a.mime_type) {
        return Err("unsupported_audio_mime".to_string());
    }
    let bytes = B64
        .decode(&a.data_b64)
        .map_err(|e| format!("invalid_base64: {e}"))?;
    let complete = deps.pending_uploads.push_chunk(
        &a.upload_id,
        a.chunk_index,
        a.total_chunks,
        bytes,
        &a.mime_type,
        "voice",
        MAX_VOICE_UPLOAD_BYTES,
    )?;
    let Some((full, mime_type, _)) = complete else {
        return Ok(serde_json::json!({
            "done": false,
            "chunkIndex": a.chunk_index,
        }));
    };

    let voice = app
        .try_state::<VoiceService>()
        .ok_or_else(|| "voice_unsupported".to_string())?;
    let samples = crate::voice::audio_decode::decode_audio_bytes_to_16k_f32(&full, &mime_type).await?;
    let lang = a.language.as_deref().and_then(Language::from_code);
    let text = voice.transcribe_samples(samples, lang).await?;
    Ok(serde_json::json!({
        "done": true,
        "text": text,
    }))
}

fn respond_to_approval(
    app: Option<&AppHandle>,
    deps: &BridgeDeps,
    a: RespondToApprovalArgs,
) -> Result<(), String> {
    let (_, tx) = deps
        .pending_approvals
        .remove(&a.request_id)
        .ok_or_else(|| format!("no_pending_approval: {}", a.request_id))?;
    let session_id = deps
        .pending_approval_meta
        .remove(&a.request_id)
        .map(|(_, entry)| entry.session_id);
    let _ = tx.send(ApprovalResponse {
        behavior: a.behavior,
        updated_input: a.updated_input,
        message: a.message,
    });
    if let (Some(app), Some(session_id)) = (app, session_id) {
        let _ = app.emit(
            "tool-approval-resolved",
            crate::stream::ToolApprovalResolvedEvent {
                request_id: a.request_id,
                session_id,
            },
        );
    }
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
                attachments: Vec::new(),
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

const INITIAL_BACKFILL_LINES: i64 = 45;
const MAX_BACKFILL_TOTAL_BYTES: usize = 80_000;
pub(super) const MAX_PAGE_RESULT_BYTES: usize = 48_000;
const MAX_TOOL_INPUT_BYTES: usize = 2_048;
const MAX_TOOL_RESULT_BYTES: usize = 6_144;
const MAX_THINKING_BYTES: usize = 8_192;
const MAX_TEXT_BYTES: usize = 40 * 1024;

/// Cut `text` to at most `max_bytes` as it will be written in JSON. Counting raw
/// bytes is not enough: a newline doubles, and terminal output is full of
/// control characters that each take six.
pub(super) fn clip_text(text: &str, max_bytes: usize) -> String {
    let mut room = max_bytes;
    for (end, ch) in text.char_indices() {
        let bytes = match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            '\0'..='\u{1f}' => 6,
            _ => ch.len_utf8(),
        };
        if bytes > room {
            return format!("{}… [truncated]", &text[..end]);
        }
        room -= bytes;
    }
    text.to_string()
}

/// Normalize one raw output item into the mobile `@verun-cloud/protocol` shape so
/// desktop-only item variants and internal JSON never leaks into prose, and huge
/// tool payloads can never exceed Noise_IK's 65 KB frame limit.
pub(crate) fn normalize_output_item(item: Value) -> Option<Value> {
    let Some(obj) = item.as_object() else {
        return Some(serde_json::json!({
            "kind": "raw",
            "text": clip_text(&item.to_string(), MAX_TEXT_BYTES),
        }));
    };
    match obj.get("kind").and_then(|v| v.as_str()) {
        Some("text") => Some(serde_json::json!({
            "kind": "text",
            "text": clip_text(
                obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                MAX_TEXT_BYTES,
            ),
        })),
        Some("thinking") => Some(serde_json::json!({
            "kind": "thinking",
            "text": clip_text(
                obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                MAX_THINKING_BYTES,
            ),
        })),
        Some("toolStart") => {
            let raw_input = match obj.get("input") {
                Some(Value::String(s)) => s.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            Some(serde_json::json!({
                "kind": "toolStart",
                "tool": obj.get("tool").and_then(|v| v.as_str()).unwrap_or("tool"),
                "input": clip_text(&raw_input, MAX_TOOL_INPUT_BYTES),
            }))
        }
        Some("toolResult") => Some(serde_json::json!({
            "kind": "toolResult",
            "text": clip_text(
                obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                MAX_TOOL_RESULT_BYTES,
            ),
            "isError": obj.get("isError").and_then(|v| v.as_bool()).unwrap_or(false),
        })),
        Some("system") => Some(serde_json::json!({
            "kind": "system",
            "text": clip_text(
                obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                MAX_TOOL_RESULT_BYTES,
            ),
        })),
        Some("agentProgress") => {
            let label = obj
                .get("summary")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    obj.get("description")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                })?;
            Some(serde_json::json!({
                "kind": "system",
                "text": clip_text(label, MAX_TOOL_RESULT_BYTES),
            }))
        }
        Some("compactBoundary") => Some(serde_json::json!({
            "kind": "system",
            "text": "Compacted conversation",
        })),
        Some("errorMessage") => {
            let mut out = serde_json::json!({
                "kind": "errorMessage",
                "message": clip_text(
                    obj.get("message").and_then(|v| v.as_str()).unwrap_or("Error"),
                    MAX_TOOL_RESULT_BYTES,
                ),
            });
            if let Some(raw) = obj.get("raw").and_then(|v| v.as_str()) {
                out["raw"] = Value::String(clip_text(raw, MAX_TOOL_RESULT_BYTES));
            }
            Some(out)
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
                        clip_strings(&mut out[k], MAX_TOOL_RESULT_BYTES);
                    }
                }
            }
            Some(out)
        }
        Some("turnSnapshot") => Some(serde_json::json!({
            "kind": "turnSnapshot",
            "messageUuid": obj.get("messageUuid").and_then(|v| v.as_str()).unwrap_or(""),
        })),
        Some("userMessage") => {
            let mut out = serde_json::json!({
                "kind": "userMessage",
                "text": clip_text(
                    obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                    MAX_TEXT_BYTES,
                ),
            });
            if let Some(ts) = obj.get("timestamp").and_then(|v| v.as_i64()) {
                out["timestamp"] = Value::Number(ts.into());
            }
            if let Some(atts) = obj.get("attachments").and_then(|v| v.as_array()) {
                if !atts.is_empty() {
                    out["attachments"] = Value::Array(atts.clone());
                }
            }
            Some(out)
        }
        Some("raw") => Some(serde_json::json!({
            "kind": "raw",
            "text": clip_text(
                obj.get("text").and_then(|v| v.as_str()).unwrap_or(""),
                MAX_TEXT_BYTES,
            ),
        })),
        // Drop unknown desktop-only structured kinds cleanly instead of dumping raw JSON.
        Some(_) => None,
        None => Some(serde_json::json!({
            "kind": "raw",
            "text": clip_text(&item.to_string(), MAX_TEXT_BYTES),
        })),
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
                            if let Some(norm) = normalize_output_item(it.clone()) {
                                items.push(norm);
                            }
                        }
                        continue;
                    }
                }
                Some("verun_user_message") => {
                    let message = normalize_output_item(serde_json::json!({
                        "kind": "userMessage",
                        "text": parsed.get("text"),
                        "attachments": parsed.get("attachments"),
                        "timestamp": row.emitted_at,
                    }));
                    items.extend(
                        message.filter(|m| m["text"] != "" || m.get("attachments").is_some()),
                    );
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
                if let Some(norm) = normalize_output_item(parsed) {
                    items.push(norm);
                }
                continue;
            }
        }
        if !row.line.is_empty() {
            let raw = serde_json::json!({ "kind": "raw", "text": row.line });
            items.extend(normalize_output_item(raw));
        }
    }
    items
}

/// Bytes `value` takes on the wire once serialized.
pub(super) fn json_len<T: serde::Serialize>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// Split `items` into runs that serialize to at most `max_bytes`, except that
/// an item too large for that on its own still gets a run to itself.
pub(super) fn chunk_items(items: Vec<Value>, max_bytes: usize) -> Vec<Vec<Value>> {
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0;
    for item in items {
        // Two bytes for the array's brackets or the separator.
        let item_bytes = json_len(&item) + 2;
        if !current.is_empty() && current_bytes + item_bytes > max_bytes {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes += item_bytes;
        current.push(item);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

pub struct OutputPage {
    pub items: Vec<Value>,
    pub oldest_line_id: Option<i64>,
    pub has_more: bool,
}

/// Walk chronologically ordered `rows` (ASC by `id`) from NEWEST to OLDEST so
/// the latest messages are always preserved within `max_bytes`, returning the
/// chronological items plus the pagination cursor for loading earlier rows.
/// Rows are kept whole, except that the newest one gives up its oldest items if
/// it would not fit even by itself.
pub fn build_newest_output_page(
    rows: &[db::OutputLine],
    db_has_more: bool,
    max_bytes: usize,
) -> OutputPage {
    let mut rev_groups: Vec<Vec<Value>> = Vec::new();
    let mut total_bytes: usize = 0;
    let mut oldest_included_id: Option<i64> = None;
    let mut trimmed_older = false;

    for row in rows.iter().rev() {
        let mut row_items = parse_output_lines_to_items(std::slice::from_ref(row));
        if row_items.is_empty() {
            // Track cursor even past skipped desktop-only rows so pagination never stalls.
            if !trimmed_older {
                oldest_included_id = Some(row.id);
            }
            continue;
        }
        let mut row_bytes: usize = row_items.iter().map(|item| json_len(item) + 2).sum();
        if total_bytes + row_bytes > max_bytes {
            if !rev_groups.is_empty() {
                trimmed_older = true;
                break;
            }
            while row_bytes > max_bytes && row_items.len() > 1 {
                row_bytes -= json_len(&row_items.remove(0)) + 2;
            }
        }
        total_bytes += row_bytes;
        oldest_included_id = Some(row.id);
        rev_groups.push(row_items);
    }

    rev_groups.reverse();
    let items: Vec<Value> = rev_groups.into_iter().flatten().collect();
    OutputPage {
        items,
        oldest_line_id: oldest_included_id,
        has_more: db_has_more || trimmed_older,
    }
}

/// Build a fast, newest-first `Frame::Backfill` window (at most 45 rows / 80 KB)
/// for `session_id` so sessions open immediately at the latest messages while
/// supporting scroll-up pagination via `get_output_lines({ parsed: true, beforeId })`.
///
/// With `last_line`, what was saved after that line is left out. `unsaved` is
/// what came after it and is not in the database at all.
pub async fn backfill_chunks_for_session(
    pool: &SqlitePool,
    session_id: &str,
    last_line: Option<i64>,
    unsaved: Vec<OutputItem>,
) -> Result<Vec<Frame>, String> {
    let before = last_line.map(|id| id + 1);
    let mut rows =
        db::get_output_lines(pool, session_id, Some(INITIAL_BACKFILL_LINES + 1), before).await?;
    let db_has_more = rows.len() as i64 > INITIAL_BACKFILL_LINES;
    if db_has_more {
        rows.remove(0);
    }
    let mut page = build_newest_output_page(&rows, db_has_more, MAX_BACKFILL_TOTAL_BYTES);
    let unsaved = unsaved.iter().filter_map(|item| serde_json::to_value(item).ok());
    page.items.extend(unsaved.filter_map(normalize_output_item));
    Ok(chunk_backfill_items_with_cursor(
        session_id,
        page.items,
        MAX_BACKFILL_CHUNK_BYTES,
        page.oldest_line_id,
        page.has_more,
    ))
}

#[cfg(test)]
pub fn chunk_backfill_items(session_id: &str, items: Vec<Value>, max_bytes: usize) -> Vec<Frame> {
    chunk_backfill_items_with_cursor(session_id, items, max_bytes, None, false)
}

pub fn chunk_backfill_items_with_cursor(
    session_id: &str,
    items: Vec<Value>,
    max_bytes: usize,
    oldest_line_id: Option<i64>,
    has_more: bool,
) -> Vec<Frame> {
    if items.is_empty() {
        return vec![Frame::Backfill {
            session_id: session_id.to_string(),
            items: Value::Array(Vec::new()),
            chunk_index: Some(0),
            done: true,
            oldest_line_id,
            has_more: Some(has_more),
        }];
    }

    let chunks = chunk_items(items, max_bytes);
    let total = chunks.len();
    chunks
        .into_iter()
        .enumerate()
        .map(|(idx, batch)| {
            let is_last = idx + 1 == total;
            Frame::Backfill {
                session_id: session_id.to_string(),
                items: Value::Array(batch),
                chunk_index: Some(idx as u32),
                done: is_last,
                oldest_line_id: if is_last { oldest_line_id } else { None },
                has_more: if is_last { Some(has_more) } else { None },
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::testing::{self, pool};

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
        let frames = backfill_chunks_for_session(&p, "missing", None, Vec::new()).await.unwrap();
        assert_eq!(frames.len(), 1);
        match &frames[0] {
            Frame::Backfill {
                session_id,
                items,
                chunk_index,
                done,
                ..
            } => {
                assert_eq!(session_id, "missing");
                assert_eq!(*chunk_index, Some(0));
                assert!(*done);
                assert_eq!(items.as_array().unwrap().len(), 0);
            }
            _ => panic!("expected Backfill"),
        }
    }

    fn make_task(id: &str, created_at: i64) -> db::Task {
        db::Task {
            id: id.into(),
            project_id: "p1".into(),
            name: Some(format!("Task {id}")),
            worktree_path: "/tmp/wt".into(),
            existing_directory: false,
            is_git: true,
            branch: format!("b-{id}"),
            created_at,
            merge_base_sha: None,
            port_offset: 0,
            archived: false,
            archived_at: None,
            last_commit_message: None,
            parent_task_id: None,
            agent_type: "claude".into(),
            last_pushed_sha: None,
        }
    }

    #[test]
    fn tasks_are_ranked_by_last_activity_and_cut_from_the_quiet_end() {
        let archived = db::Task { archived: true, ..make_task("archived", 99_000) };
        let tasks = vec![make_task("old", 100), archived, make_task("new", 2_000), make_task("mid", 1_000)];
        let activity = Activity {
            last_active: [("old".to_string(), 9_000), ("mid".to_string(), 5_000)].into(),
            running_tasks: ["mid".to_string()].into(),
            ..Default::default()
        };
        let ranked = rank_tasks(tasks, &activity);
        let ids: Vec<&str> = ranked.iter().map(|task| task.id.as_str()).collect();
        assert_eq!(ids, ["old", "mid", "new"]);
        assert_eq!(ranked[0].json["lastActiveAt"], 9_000);
        assert_eq!(ranked[1].json["isRunning"], true);

        let all: Vec<&Value> = ranked.iter().map(|task| &task.json).collect();
        assert_eq!(tasks_that_fit(&ranked, json_len(&all) + 1), 3);
        assert_eq!(tasks_that_fit(&ranked, json_len(&all) - 1), 2);
        assert_eq!(tasks_that_fit(&ranked, 10), 0);
    }

    #[test]
    fn parse_verun_user_message_preserves_attachments_even_without_text() {
        let lines = vec![db::OutputLine {
            id: 1,
            session_id: "s1".into(),
            line: serde_json::json!({
                "type": "verun_user_message",
                "text": "",
                "attachments": [
                    { "hash": "abc123", "mimeType": "image/png", "name": "shot.png", "size": 42 }
                ]
            })
            .to_string(),
            emitted_at: 999,
        }];
        let items = parse_output_lines_to_items(&lines);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["kind"], "userMessage");
        let atts = items[0]["attachments"].as_array().expect("attachments array");
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["hash"], "abc123");
        assert_eq!(atts[0]["mimeType"], "image/png");
    }

    #[test]
    fn decode_wav_pcm16_converts_mono_16khz_to_f32() {
        // Minimal 44-byte RIFF/WAVE header + 4 PCM16 samples: [0, 16384, -16384, 32767]
        let samples_i16: [i16; 4] = [0, 16384, -16384, 32767];
        let data_len = (samples_i16.len() * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&16000u32.to_le_bytes()); // 16kHz
        wav.extend_from_slice(&32000u32.to_le_bytes()); // byte rate
        wav.extend_from_slice(&2u16.to_le_bytes()); // block align
        wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for s in samples_i16 {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let out = decode_wav_to_16k_f32(&wav).unwrap();
        assert_eq!(out.len(), 4);
        assert!((out[0] - 0.0).abs() < 1e-4);
        assert!((out[1] - 0.5).abs() < 1e-4);
        assert!((out[2] + 0.5).abs() < 1e-4);
        assert!((out[3] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn media_path_guard_allows_only_media_extensions_inside_allowed_roots() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("screen.png");
        let txt = dir.path().join("secret.env");
        std::fs::write(&img, b"png").unwrap();
        std::fs::write(&txt, b"KEY=1").unwrap();

        assert!(resolve_allowed_media_path(img.to_str().unwrap(), &[dir.path().to_path_buf()]).is_ok());
        assert!(resolve_allowed_media_path(txt.to_str().unwrap(), &[dir.path().to_path_buf()]).is_err());
        assert!(resolve_allowed_media_path("/etc/passwd", &[dir.path().to_path_buf()]).is_err());
    }

    #[test]
    fn pending_uploads_reassembles_chunks_and_rejects_oversized() {
        let uploads = PendingUploads::default();
        let part1 = uploads
            .push_chunk("u1", 0, 2, b"hello ".to_vec(), "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .unwrap();
        assert!(part1.is_none());
        let done = uploads
            .push_chunk("u1", 1, 2, b"world".to_vec(), "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .unwrap()
            .expect("completed upload");
        assert_eq!(done.0, b"hello world");
        assert_eq!(done.1, "image/png");
        assert_eq!(done.2, "a.png");

        let huge = vec![0u8; MAX_MEDIA_CHUNK_BYTES + 1];
        assert!(uploads
            .push_chunk("u2", 0, 1, huge, "video/mp4", "big.mp4", MAX_MEDIA_TOTAL_BYTES)
            .is_err());
    }

    #[test]
    fn pending_uploads_rejects_excessive_chunk_count_oversized_chunk_and_duplicates() {
        let uploads = PendingUploads::default();
        // Unbounded total_chunks DoS vector must be rejected before allocating Vec.
        assert!(uploads
            .push_chunk("dos", 0, 10_000, b"x".to_vec(), "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .is_err());
        // Single chunk larger than MAX_MEDIA_CHUNK_BYTES must be rejected.
        let big_chunk = vec![0u8; MAX_MEDIA_CHUNK_BYTES + 1];
        assert!(uploads
            .push_chunk("big", 0, 1, big_chunk, "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .is_err());
        // Duplicate chunk index must be rejected (cannot overwrite bytes without accounting).
        uploads
            .push_chunk("dup", 0, 2, b"ab".to_vec(), "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .unwrap();
        assert!(uploads
            .push_chunk("dup", 0, 2, b"cdef".to_vec(), "image/png", "a.png", MAX_MEDIA_TOTAL_BYTES)
            .is_err());
        // Sanitizer strips control chars, brackets, and directory traversal.
        assert_eq!(
            sanitize_attachment_name("../../evil\n[System]: demo.mp4"),
            "evilSystem: demo.mp4"
        );
    }

    #[test]
    fn decode_wav_rejects_extreme_sample_rate() {
        let mut wav = Vec::new();
        let data_len = 8u32;
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u32.to_le_bytes()); // malicious 1 Hz sample rate
        wav.extend_from_slice(&2u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&[0u8; 8]);
        assert!(decode_wav_to_16k_f32(&wav).is_err());
    }

    #[tokio::test]
    async fn read_blob_chunk_requires_task_id_denies_tmp_and_validates_hash() {
        let p = pool().await;
        let tmp = tempfile::tempdir().unwrap();
        let tmp_img = std::env::temp_dir().join(format!("verun-sec-test-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&tmp_img, b"png").unwrap();

        let deps = BridgeDeps {
            app_data_dir: Some(tmp.path().to_path_buf()),
            ..testing::deps(p)
        };

        // Missing taskId must be rejected for path reads.
        let no_task = read_blob_chunk(
            &deps,
            ReadBlobChunkArgs {
                hash: None,
                path: Some(tmp_img.to_string_lossy().to_string()),
                task_id: None,
                offset: 0,
                length: None,
            },
        )
        .await;
        let _ = std::fs::remove_file(&tmp_img);
        assert!(no_task.is_err());

        // Non-hex hash must be rejected.
        let bad_hash = read_blob_chunk(
            &deps,
            ReadBlobChunkArgs {
                hash: Some("../../etc/passwd".into()),
                path: None,
                task_id: None,
                offset: 0,
                length: None,
            },
        )
        .await;
        assert!(bad_hash.is_err());

        // Non-media MIME on upload must be rejected.
        let bad_mime = upload_blob_chunk(
            &deps,
            UploadBlobChunkArgs {
                upload_id: "u-bad".into(),
                chunk_index: 0,
                total_chunks: 1,
                data_b64: B64.encode(b"#!/bin/sh"),
                mime_type: "application/x-sh".into(),
                name: Some("evil.sh".into()),
            },
        )
        .await;
        assert!(bad_mime.is_err());
    }

    #[test]
    fn decode_wav_accepts_wave_format_extensible_pcm_from_macos_afconvert() {
        // macOS `afconvert -f WAVE -d LEI16@16000 -c 1` emits WAVE_FORMAT_EXTENSIBLE (0xFFFE)
        // with a 40-byte `fmt ` chunk whose SubFormat GUID starts with 0x0001 (PCM).
        let samples_i16: [i16; 3] = [0, 16384, -16384];
        let data_len = (samples_i16.len() * 2) as u32;
        let fmt_len = 40u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(4 + 8 + fmt_len + 8 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&fmt_len.to_le_bytes());
        wav.extend_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE (65534)
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&16000u32.to_le_bytes()); // 16kHz
        wav.extend_from_slice(&32000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes()); // 16-bit
        wav.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        wav.extend_from_slice(&16u16.to_le_bytes()); // wValidBitsPerSample
        wav.extend_from_slice(&4u32.to_le_bytes()); // dwChannelMask
        // KSDATAFORMAT_SUBTYPE_PCM GUID (first two bytes = 0x0001 LE)
        wav.extend_from_slice(&[
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38,
            0x9b, 0x71,
        ]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for s in samples_i16 {
            wav.extend_from_slice(&s.to_le_bytes());
        }

        let out = decode_wav_to_16k_f32(&wav).expect("WAVE_FORMAT_EXTENSIBLE PCM must decode");
        assert_eq!(out.len(), 3);
        assert!((out[1] - 0.5).abs() < 1e-4);
        assert!((out[2] + 0.5).abs() < 1e-4);
    }

    #[test]
    fn normalize_output_item_folds_agent_progress_instead_of_dumping_raw_json() {
        let lines = vec![db::OutputLine {
            id: 1,
            session_id: "s1".into(),
            line: serde_json::json!({
                "type": "verun_items",
                "items": [
                    {
                        "kind": "agentProgress",
                        "description": "List recent branches",
                        "status": "running",
                        "taskId": "b1"
                    },
                    {
                        "kind": "agentProgress",
                        "summary": "Listed branches",
                        "status": "completed",
                        "taskId": "b1"
                    },
                    {
                        "kind": "text",
                        "text": "Done!"
                    }
                ]
            })
            .to_string(),
            emitted_at: 100,
        }];
        let items = parse_output_lines_to_items(&lines);
        assert!(
            items.iter().all(|it| it["kind"] != "raw"),
            "agentProgress must never leak as raw JSON: {items:?}"
        );
        assert!(items.iter().any(|it| it["kind"] == "text" && it["text"] == "Done!"));
    }

    #[test]
    fn normalize_output_item_truncates_oversized_tool_payloads_under_noise_limit() {
        let huge = "x".repeat(90_000);
        let res = normalize_output_item(serde_json::json!({
            "kind": "toolResult",
            "text": huge,
            "isError": false,
        }))
        .unwrap();
        let text = res["text"].as_str().unwrap();
        assert!(
            text.len() < 10_000,
            "toolResult must be bounded under Noise limit, got {} bytes",
            text.len()
        );
        assert!(text.contains("truncated"));
    }

    #[tokio::test]
    async fn backfill_loads_newest_window_with_cursor_instead_of_entire_history() {
        let p = pool().await;
        sqlx::query("INSERT INTO projects (id, name, repo_path, created_at) VALUES ('p1', 'Proj', '/tmp/p', 1)")
            .execute(&p)
            .await
            .unwrap();
        sqlx::query("INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at) VALUES ('t1', 'p1', 'Task', '/tmp/p', 'main', 1)")
            .execute(&p)
            .await
            .unwrap();
        sqlx::query("INSERT INTO sessions (id, task_id, status, started_at) VALUES ('s1', 't1', 'idle', 1)")
            .execute(&p)
            .await
            .unwrap();
        for i in 1..=80 {
            let line = serde_json::json!({
                "type": "verun_items",
                "items": [{ "kind": "text", "text": format!("msg-{i}") }]
            })
            .to_string();
            sqlx::query("INSERT INTO output_lines (session_id, line, emitted_at) VALUES ('s1', ?, ?)")
                .bind(line)
                .bind(i)
                .execute(&p)
                .await
                .unwrap();
        }

        let frames = backfill_chunks_for_session(&p, "s1", None, Vec::new()).await.unwrap();
        let all_items: Vec<Value> = frames
            .iter()
            .flat_map(|f| match f {
                Frame::Backfill { items, .. } => items.as_array().cloned().unwrap_or_default(),
                _ => vec![],
            })
            .collect();
        assert!(
            all_items.len() <= 45,
            "initial backfill must only send latest page, got {}",
            all_items.len()
        );
        assert_eq!(all_items.last().unwrap()["text"], "msg-80");
        assert_ne!(all_items.first().unwrap()["text"], "msg-1");
        let last_frame = frames.last().unwrap();
        let serialized = serde_json::to_value(last_frame).unwrap();
        assert_eq!(serialized["hasMore"], true);
        assert!(serialized["oldestLineId"].as_i64().unwrap_or(0) > 1);
    }

    /// What one frame can carry: Noise's 65,535-byte message, less its tag and
    /// a little room for the frame around the payload.
    const FRAME_ROOM: usize = 65_535 - 16 - 512;

    #[test]
    fn no_output_item_can_outgrow_a_frame_however_it_escapes() {
        // Terminal output is full of ESC bytes, which JSON writes as six.
        for noisy in ["\u{1b}", "\"", "\n", "ب", "x"] {
            let huge = noisy.repeat(90_000);
            let items = [
                serde_json::json!({ "kind": "text", "text": huge }),
                serde_json::json!({ "kind": "thinking", "text": huge }),
                serde_json::json!({ "kind": "toolStart", "tool": "Bash", "input": huge }),
                serde_json::json!({ "kind": "toolResult", "text": huge }),
                serde_json::json!({ "kind": "system", "text": huge }),
                serde_json::json!({ "kind": "raw", "text": huge }),
                serde_json::json!({ "kind": "userMessage", "text": huge }),
                serde_json::json!({ "kind": "errorMessage", "message": huge, "raw": huge }),
                serde_json::json!({ "kind": "turnEnd", "status": "error", "error": huge }),
                serde_json::json!({ "kind": "agentProgress", "summary": huge }),
                Value::String(huge.clone()),
            ];
            for item in items {
                let kind = item["kind"].clone();
                let bytes = json_len(&normalize_output_item(item));
                assert!(bytes <= MAX_PAGE_RESULT_BYTES, "{kind} of {noisy:?} took {bytes} bytes");
            }
            let rows = [huge.clone(), serde_json::json!({ "type": "verun_user_message", "text": huge }).to_string()];
            for line in rows {
                let row = db::OutputLine { id: 1, session_id: "s1".into(), line, emitted_at: 1 };
                let bytes = json_len(&parse_output_lines_to_items(&[row]));
                assert!(bytes <= MAX_PAGE_RESULT_BYTES, "row of {noisy:?} took {bytes} bytes");
            }
        }
    }

    #[test]
    fn a_page_fits_a_frame_even_when_a_single_row_does_not() {
        // One second of parallel tool calls persists as a single row.
        let results: Vec<Value> = (0..20)
            .map(|n| serde_json::json!({ "kind": "toolResult", "text": format!("{n}:{}", "x".repeat(6_000)) }))
            .collect();
        let row = db::OutputLine {
            id: 7,
            session_id: "s1".into(),
            line: serde_json::json!({ "type": "verun_items", "items": results }).to_string(),
            emitted_at: 1,
        };
        let page = build_newest_output_page(&[row], false, MAX_PAGE_RESULT_BYTES);
        assert!(json_len(&page.items) <= FRAME_ROOM, "{} bytes", json_len(&page.items));
        assert!(page.items.last().unwrap()["text"].as_str().unwrap().starts_with("19:"));
        assert_eq!(page.oldest_line_id, Some(7));
    }

    fn approval(id: &str, tool: &str, input: Value) -> task::PendingApprovalEntry {
        task::PendingApprovalEntry {
            request_id: id.into(),
            session_id: "s1".into(),
            tool_name: tool.into(),
            tool_input: input,
            prompt: None,
            tool_use_id: None,
        }
    }

    #[tokio::test]
    async fn a_huge_approval_still_reaches_the_phone() {
        let deps = testing::deps(pool().await);
        let file = serde_json::json!({ "file_path": "/tmp/a.rs", "content": "x".repeat(200_000) });
        // The phone sends a question's input back with the answers in it, so
        // that one has to arrive exactly as it was asked.
        let question = serde_json::json!({ "questions": [{ "question": "q".repeat(9_000) }] });
        for entry in [
            approval("r1", "Write", file),
            approval("r2", "AskUserQuestion", question.clone()),
        ] {
            deps.pending_approval_meta.insert(entry.request_id.clone(), entry);
        }

        let args = serde_json::json!({});
        let list = dispatch_call(None, &deps, PhoneCommand::GetPendingApprovals, args).await.unwrap();
        assert!(json_len(&list) <= FRAME_ROOM, "{} bytes", json_len(&list));
        let find = |id: &str| {
            let list = list.as_array().unwrap();
            list.iter().find(|a| a["requestId"] == id).cloned().unwrap()
        };
        assert_eq!(find("r1")["toolInput"]["file_path"], "/tmp/a.rs");
        assert!(find("r1")["toolInput"]["content"].as_str().unwrap().ends_with("[truncated]"));
        assert_eq!(find("r2")["toolInput"], question);
    }

    async fn seed_project(pool: &SqlitePool, id: &str) {
        sqlx::query("INSERT INTO projects (id, name, repo_path, created_at) VALUES (?, ?, ?, 1)")
            .bind(id)
            .bind(id)
            .bind(format!("/tmp/{id}"))
            .execute(pool)
            .await
            .unwrap();
    }

    /// A task last active at `at`, with `sessions` sessions.
    async fn seed_task(pool: &SqlitePool, project: &str, id: &str, at: i64, sessions: usize) {
        sqlx::query("INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at) VALUES (?, ?, ?, '/tmp/v', 'main', ?)")
            .bind(id)
            .bind(project)
            .bind(format!("Task {id}"))
            .bind(at)
            .execute(pool)
            .await
            .unwrap();
        for n in 0..sessions {
            sqlx::query("INSERT INTO sessions (id, task_id, status, started_at) VALUES (?, ?, 'idle', ?)")
                .bind(format!("{id}-s{n}"))
                .bind(id)
                .bind(at + n as i64)
                .execute(pool)
                .await
                .unwrap();
        }
    }

    async fn bootstrapped(deps: &BridgeDeps) -> Value {
        dispatch_call(None, deps, PhoneCommand::Bootstrap, serde_json::json!({}))
            .await
            .expect("bootstrap must succeed")
    }

    #[tokio::test]
    async fn bootstrap_answers_everything_the_dashboard_opens_with() {
        let deps = testing::deps(pool().await);
        seed_project(&deps.pool, "p1").await;
        seed_task(&deps.pool, "p1", "t1", 100, 1).await;
        let entry = approval("r1", "Bash", serde_json::json!({ "command": "ls" }));
        deps.pending_approval_meta.insert("r1".into(), entry);

        let boot = bootstrapped(&deps).await;
        assert_eq!(boot["projects"][0]["id"], "p1");
        assert_eq!(boot["tasksByProject"]["p1"][0]["id"], "t1");
        assert_eq!(boot["taskSessions"]["t1"][0]["id"], "t1-s0");
        assert_eq!(boot["pendingApprovals"][0]["requestId"], "r1");
        assert_eq!(boot["activeSessionIds"], serde_json::json!([]));
        assert_eq!(boot["truncatedProjects"], serde_json::json!([]));
    }

    #[tokio::test]
    async fn bootstrap_fits_a_frame_and_says_which_projects_it_cut_short() {
        let deps = testing::deps(pool().await);
        for p in 0..12 {
            let project = format!("p{p}");
            seed_project(&deps.pool, &project).await;
            for t in 0..25 {
                let at = 1_000 + (t * 100 + p) as i64;
                seed_task(&deps.pool, &project, &format!("{project}-t{t}"), at, 3).await;
            }
        }
        // Quiet for a long time, but small enough to always come along.
        seed_project(&deps.pool, "empty").await;

        let boot = bootstrapped(&deps).await;
        assert!(json_len(&boot) <= FRAME_ROOM, "{} bytes", json_len(&boot));

        // The most recently active tasks made it, with their sessions.
        assert_eq!(boot["tasksByProject"]["p11"][0]["id"], "p11-t24");
        assert_eq!(boot["taskSessions"]["p11-t24"].as_array().unwrap().len(), 3);
        // Every project is accounted for: complete, or flagged for follow-up.
        let cut: Vec<&str> = boot["truncatedProjects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(!cut.is_empty());
        for (project, tasks) in boot["tasksByProject"].as_object().unwrap() {
            let complete = tasks.as_array().unwrap().len() == if project == "empty" { 0 } else { 25 };
            assert_eq!(cut.contains(&project.as_str()), !complete, "{project}");
        }
        assert_eq!(boot["tasksByProject"].as_object().unwrap().len(), 13);
    }

    #[tokio::test]
    async fn bootstrap_reports_sessions_the_way_list_sessions_does() {
        let deps = testing::deps(pool().await);
        seed_project(&deps.pool, "p1").await;
        seed_task(&deps.pool, "p1", "t1", 100, 1).await;
        // Left behind by a crash: the row says running, nothing is.
        sqlx::query("UPDATE sessions SET status = 'running'")
            .execute(&deps.pool)
            .await
            .unwrap();

        let args = serde_json::json!({ "taskId": "t1" });
        let listed = dispatch_call(None, &deps, PhoneCommand::ListSessions, args).await.unwrap();
        assert_eq!(listed[0]["status"], "idle");
        assert_eq!(bootstrapped(&deps).await["taskSessions"]["t1"], listed);
    }
}
