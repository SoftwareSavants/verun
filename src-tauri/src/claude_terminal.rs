//! Run Claude Code inside a PTY and mirror its JSONL transcript into the
//! session output stream.
//!
//! When the user flips a Claude session into "terminal" view mode we spawn
//! `claude --resume <id>` in a real PTY so they interact with the unmodified
//! TUI. To keep our UI-backed views (history, fork, branch, search) intact we
//! tail the on-disk JSONL that Claude writes at
//! `<claude home>/projects/<encoded-cwd>/<session-id>.jsonl` (`~/.claude`, or
//! the dir of the session's account) and re-emit each parsed message as an
//! `OutputItem` through the existing `session-output` event + `output_lines`
//! DB table.
//!
//! Shape of a terminal session lifetime:
//!   open_claude_terminal -> spawn PTY + tail JSONL from current EOF
//!                          └─ tail forwards OutputItems -> emit + persist
//!   close_claude_terminal -> close PTY + drop tail (stops the poll loop)
//!
//! The PTY is managed by `crate::pty` (shared with shell/dev-server PTYs);
//! this module only owns the tail + mapping from session_id -> terminal_id.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use dashmap::DashMap;
use serde::Serialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{mpsc, Mutex};

use crate::accounts::env::pty_command_and_env;
use crate::claude_home::{self, ClaudeHome};
use crate::claude_transcript_tail::{spawn_transcript_tail_tracked, TranscriptTail};
use crate::db::{self, DbWrite, DbWriteTx};
use crate::live_output::LiveOutput;
use crate::pty::{self, ActivePtyMap};
use crate::stream::{self, OutputItem, SessionOutputEvent};

/// Display name for the Claude PTY tab/tooltip.
const TERMINAL_DISPLAY_NAME: &str = "Claude Code";

pub struct ClaudeTerminalHandle {
    pub task_id: String,
    pub session_id: String,
    pub terminal_id: String,
    /// Drops to stop the transcript poll loop. `None` for fresh sessions
    /// where the tail is owned by `_watcher` (which spawns it once it
    /// discovers the new session UUID Claude wrote).
    _tail: Option<TranscriptTail>,
    /// Fresh-session-only: watcher task that polls the projects dir for a
    /// new UUID, persists+emits it, then spawns the actual transcript tail.
    /// Aborting it drops the inner tail handle, cancelling that loop too.
    _watcher: Option<tokio::task::JoinHandle<()>>,
    /// Driver task that forwards OutputItems to the app event stream + DB.
    /// Owned here so we can abort it if needed.
    driver: Option<tokio::task::JoinHandle<()>>,
    _activity: Option<crate::activity::ActivityBridge>,
    /// Latest JSONL byte offset consumed by the transcript tail (persisted on
    /// live-update detach so lines written during restart aren't missed).
    jsonl_offset: Arc<AtomicU64>,
}

impl Drop for ClaudeTerminalHandle {
    fn drop(&mut self) {
        if let Some(w) = self._watcher.take() {
            w.abort();
        }
        // Dropping `_tail` stops the file poll loop, which closes the mpsc
        // sender, which makes the driver task exit on its next recv. The
        // abort is a belt-and-braces safeguard in case the driver stalls.
        if let Some(d) = self.driver.take() {
            d.abort();
        }
    }
}

pub type ClaudeTerminalMap = Arc<DashMap<String, ClaudeTerminalHandle>>;

pub fn new_claude_terminal_map() -> ClaudeTerminalMap {
    Arc::new(DashMap::new())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenClaudeTerminalResult {
    pub terminal_id: String,
    pub session_id: String,
}

/// Open a Claude Code PTY for the given session.
///
/// Fails if the session is not a Claude session or has never produced a
/// resumable id (i.e. the first turn never reached `system:init`). If a
/// terminal is already open for this session, returns the existing one.
///
/// The PTY runs on the session's account: with the account's env (see
/// `pty_command_and_env`) and in the account's Claude home. A session on
/// an account that can't be used fails with the `AccountError` (`to_ipc`)
/// before anything is started.
#[allow(clippy::too_many_arguments)]
pub async fn open_claude_terminal(
    app: AppHandle,
    pool: &SqlitePool,
    app_data_dir: std::path::PathBuf,
    db_tx: DbWriteTx,
    pty_map: ActivePtyMap,
    ct_map: ClaudeTerminalMap,
    session_id: String,
    rows: u16,
    cols: u16,
    initial_prompt: Option<String>,
) -> Result<OpenClaudeTerminalResult, String> {
    let _session = crate::task::lock_session(&session_id).await;
    // Drop a previously-open handle whose PTY has died (Ctrl+D, /exit, crash)
    // so we spawn a fresh one instead of returning an id that no longer works.
    drop_if_stale(&pty_map, &ct_map, &session_id);

    // If a terminal is already open for this session, return it as-is.
    if let Some(existing) = ct_map.get(&session_id) {
        return Ok(OpenClaudeTerminalResult {
            terminal_id: existing.terminal_id.clone(),
            session_id: existing.session_id.clone(),
        });
    }

    // Only one live Claude process per session: an idle chat process is
    // retired so it can't answer later from stale history and fork the
    // transcript. A busy one blocks the switch.
    {
        use tauri::Manager;
        if let Some(active) = app.try_state::<crate::task::ActiveMap>() {
            crate::session_handover::hand_over_to_terminal(active.inner(), &session_id).await?;
        }
        #[cfg(unix)]
        crate::shim::retire_helpers(
            &crate::shim::shim_dir(&app_data_dir),
            vec![(session_id.clone(), None)],
        )
        .await;
    }

    let validated = validate_session_for_terminal(pool, &session_id).await?;
    // Terminal activity is tracked exclusively by ActivityBridge/ActivityStore;
    // clear any stale chat DB status ("running"/"background") so it cannot
    // override the terminal's live phase in the sidebar.
    if matches!(validated.status.as_str(), "running" | "background") {
        let _ = db_tx
            .send(DbWrite::UpdateSessionStatus {
                id: session_id.clone(),
                status: "idle".to_string(),
            })
            .await;
        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: session_id.clone(),
                status: "idle".to_string(),
                error: None,
            },
        );
    }
    let task = validated.task;
    let resume_id_opt = validated.resume_id;
    let model = validated.model;
    let account_id = validated.account_id;
    let is_fresh = resume_id_opt.is_none();

    // The session's account env comes first, before anything is started: an
    // account that is signed out, removed or missing fails here and leaves no
    // activity bridge, trusted worktree, PTY or watcher behind. It never falls
    // back to another login.
    let account_env =
        crate::task::session_account_env(&app, &task.project_id, "claude", account_id.as_deref())
            .await?;

    // Claude writes the transcript under the home of the session's account.
    // The terminal has to find it, so a Default session with no $HOME is an
    // error here, as it was before accounts.
    let claude_home = claude_home::for_account(pool, account_id.as_deref()).await?;

    let repo_path = db::get_repo_path_for_task(pool, &task.id).await?;
    let env_vars = crate::worktree::verun_env_vars(task.port_offset, &repo_path);
    let trust_level =
        crate::policy::TrustLevel::from_str(&db::get_trust_level(pool, &task.id).await?);

    let cwd_path = std::path::PathBuf::from(&task.worktree_path);

    // The folder slug follows symlinks in the cwd, which stats the disk.
    let projects_dir = {
        let (home, cwd) = (claude_home.clone(), cwd_path.clone());
        tokio::task::spawn_blocking(move || home.projects_dir(&cwd))
            .await
            .map_err(|e| format!("projects_dir join: {e}"))?
    };
    // For fresh sessions we don't know the UUID yet (Claude generates it
    // when the user sends the first turn). Snapshot the directory now so
    // the watcher can detect "the new one" against this baseline.
    let baseline_ids: std::collections::HashSet<String> = if is_fresh {
        list_session_ids(&projects_dir).await
    } else {
        std::collections::HashSet::new()
    };

    let (jsonl_path, start_offset, command) = match &resume_id_opt {
        Some(rid) => {
            let path = claude_home::transcript_in(&projects_dir, rid);
            // Strip any stale `session-owner` lines left over from a prior
            // cross-account fork/continue before spawning `claude --resume`,
            // otherwise the TUI blocks on "This session belongs to another account".
            let (fix_path, fix_home) = (path.clone(), claude_home.clone());
            if let Ok(Err(e)) = tokio::task::spawn_blocking(move || {
                let expected = fix_home.read_account_uuid();
                crate::claude_jsonl::strip_mismatched_session_owners(&fix_path, expected.as_deref())
            })
            .await
            {
                eprintln!("[verun][claude-terminal] strip_mismatched_session_owners failed: {e}");
            }
            // Skip whatever's already on disk (already in output_lines).
            // Computed AFTER any owner-fix rewrite so the offset matches EOF.
            let offset = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            let cmd = build_claude_shell_command(ClaudeSpawnMode::Resume, rid, model.as_deref());
            (path, offset, cmd)
        }
        None => {
            // Fresh: tail will switch to the discovered file once it appears.
            let cmd = build_claude_shell_command(ClaudeSpawnMode::Fresh, "", model.as_deref());
            (PathBuf::new(), 0, cmd)
        }
    };
    let activity = Some(
        crate::activity::ActivityBridge::start(app.clone(), &session_id)
            .await
            .unwrap_or_else(|_| {
                crate::activity::ActivityBridge::unavailable(app.clone(), &session_id)
            }),
    );
    let hook_settings = activity.as_ref().map_or("", |bridge| bridge.settings.as_str());
    let command = with_permission_flags(&command, trust_level, hook_settings);
    // A new task in terminal view starts its conversation here, not in a chat process.
    let command = with_initial_prompt(&command, initial_prompt.as_deref());
    // Last, so the whole command - `--settings` included - runs inside the
    // account's script.
    let (command, pty_env) = pty_command_and_env(&command, env_vars, &account_env);
    let worktree_path = task.worktree_path.clone();
    let pty_map_clone = pty_map.clone();
    let app_for_pty = app.clone();
    let task_id_for_pty = task.id.clone();

    // Pre-trust this worktree in the session's Claude config so the TUI
    // doesn't prompt on first spawn. Errors are non-fatal: at worst the user
    // answers the trust prompt once for this folder.
    if let Err(e) = pre_trust_worktree(&claude_home, &worktree_path).await {
        eprintln!("[verun][claude-terminal] pre_trust_worktree failed: {e}");
    }

    let spawn = tokio::task::spawn_blocking(move || {
        pty::spawn_pty(
            app_for_pty,
            pty_map_clone,
            task_id_for_pty,
            worktree_path,
            rows,
            cols,
            Some(command),
            pty_env,
            /* direct_command = */ true,
            Some(TERMINAL_DISPLAY_NAME.to_string()),
            /* is_start_command = */ false,
            None,
        )
    })
    .await
    .map_err(|e| format!("spawn_pty join: {e}"))??;

    if let Some(bridge) = &activity {
        bridge.attach(&spawn.terminal_id);
    }
    #[cfg(unix)]
    {
        let sdir = crate::shim::shim_dir(&app_data_dir);
        let meta_path = crate::shim::meta_path_for(&sdir, &spawn.terminal_id);
        if let Ok(raw) = std::fs::read(&meta_path) {
            if let Ok(crate::shim::ShimMeta::Pty(mut pty_meta)) =
                serde_json::from_slice::<crate::shim::ShimMeta>(&raw)
            {
                let (activity_port, activity_token) = activity
                    .as_ref()
                    .and_then(|b| b.rebind_info())
                    .map(|(p, t)| (Some(p), Some(t)))
                    .unwrap_or((None, None));
                pty_meta.claude_terminal = Some(crate::shim::ClaudeTerminalMeta {
                    session_id: session_id.clone(),
                    resume_id: resume_id_opt.clone(),
                    claude_home_path: None,
                    projects_dir: projects_dir.to_string_lossy().into_owned(),
                    activity_port,
                    activity_token,
                    jsonl_offset: (!is_fresh).then_some(start_offset),
                    activity: None,
                });
                let _ = crate::shim::write_meta(&sdir, &crate::shim::ShimMeta::Pty(pty_meta));
            }
        }
    }
    if let Some(handle) = pty_map.get(&spawn.terminal_id) {
        // Claude repaints on resize, so output it printed unseen is redrawn,
        // never noted in the middle of its screen.
        handle.output.set_redraws_itself();
        if let Some(code) = handle.output.exit_status() {
            crate::activity::terminal_exit(&app, &spawn.terminal_id, code);
        }
    }

    let (item_tx, item_rx) = mpsc::unbounded_channel::<OutputItem>();

    let jsonl_offset = Arc::new(AtomicU64::new(start_offset));

    // For resumes: tail the known JSONL immediately.
    // For fresh sessions: the watcher polls projects_dir until Claude writes
    // a new <uuid>.jsonl, persists the discovered id + emits the event, then
    // spawns the tail itself (and parks). Aborting the watcher drops the
    // inner tail handle, cancelling everything.
    let (tail, watcher) = if is_fresh {
        let w = spawn_fresh_session_watcher_and_tail(
            projects_dir.clone(),
            baseline_ids,
            item_tx,
            FreshDiscoverySink {
                app: app.clone(),
                db_tx: db_tx.clone(),
                session_id: session_id.clone(),
            },
            Arc::clone(&jsonl_offset),
        );
        (None, Some(w))
    } else {
        (
            Some(spawn_transcript_tail_tracked(
                &jsonl_path,
                start_offset,
                item_tx,
                crate::transcript_source::for_session(&app, &session_id),
                Arc::clone(&jsonl_offset),
            )),
            None,
        )
    };

    let driver_session_id = session_id.clone();
    let driver_app = app.clone();
    let driver_db_tx = db_tx.clone();
    let driver_pool = pool.clone();
    let driver_data_dir = app_data_dir.clone();
    let driver = tokio::spawn(async move {
        run_tail_driver(
            driver_app,
            driver_pool,
            driver_data_dir,
            driver_db_tx,
            driver_session_id,
            item_rx,
        )
        .await;
    });

    let handle = ClaudeTerminalHandle {
        task_id: task.id.clone(),
        session_id: session_id.clone(),
        terminal_id: spawn.terminal_id.clone(),
        _tail: tail,
        _watcher: watcher,
        driver: Some(driver),
        _activity: activity,
        jsonl_offset,
    };
    ct_map.insert(session_id.clone(), handle);

    Ok(OpenClaudeTerminalResult {
        terminal_id: spawn.terminal_id,
        session_id,
    })
}

/// Reattach a surviving Claude terminal PTY discovered on startup after a
/// live update restart: rebinds its activity hook listener and resumes
/// JSONL transcript tailing without restarting Claude.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub async fn reattach_claude_terminal(
    app: AppHandle,
    pool: &SqlitePool,
    app_data_dir: std::path::PathBuf,
    db_tx: DbWriteTx,
    pty_map: ActivePtyMap,
    ct_map: ClaudeTerminalMap,
    task_id: String,
    terminal_id: String,
    meta: crate::shim::ClaudeTerminalMeta,
) -> Result<(), String> {
    let session_id = meta.session_id.clone();
    // Fetch the latest resume_session_id from DB in case a fresh terminal
    // discovered its UUID after initial spawn. Also clear any stale chat DB
    // status so ActivityStore owns liveness while the terminal is attached.
    let db_session = db::get_session(pool, &session_id).await.ok().flatten();
    if db_session
        .as_ref()
        .is_some_and(|s| matches!(s.status.as_str(), "running" | "background"))
    {
        let _ = db_tx
            .send(DbWrite::UpdateSessionStatus {
                id: session_id.clone(),
                status: "idle".to_string(),
            })
            .await;
        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: session_id.clone(),
                status: "idle".to_string(),
                error: None,
            },
        );
    }
    let db_resume_id = db_session
        .and_then(|s| s.resume_session_id)
        .filter(|s| !s.is_empty());
    let resume_id = db_resume_id.or(meta.resume_id.filter(|s| !s.is_empty()));
    let projects_dir = PathBuf::from(&meta.projects_dir);

    let activity = match (meta.activity_port, meta.activity_token) {
        (Some(port), Some(token)) => Some(
            crate::activity::ActivityBridge::rebind(
                app.clone(),
                &session_id,
                port,
                token,
                meta.activity,
            )
            .await
            .unwrap_or_else(|_| {
                crate::activity::ActivityBridge::unavailable(app.clone(), &session_id)
            }),
        ),
        _ => Some(crate::activity::ActivityBridge::unavailable(
            app.clone(),
            &session_id,
        )),
    };

    if let Some(bridge) = &activity {
        bridge.attach(&terminal_id);
    }
    if let Some(handle) = pty_map.get(&terminal_id) {
        handle.output.set_redraws_itself();
        if let Some(code) = handle.output.exit_status() {
            crate::activity::terminal_exit(&app, &terminal_id, code);
        }
    }

    let (item_tx, item_rx) = mpsc::unbounded_channel::<OutputItem>();
    let jsonl_offset = Arc::new(AtomicU64::new(0));
    let (tail, watcher) = match resume_id {
        Some(rid) => {
            let path = claude_home::transcript_in(&projects_dir, &rid);
            let offset = meta
                .jsonl_offset
                .unwrap_or_else(|| std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0));
            (
                Some(spawn_transcript_tail_tracked(
                    &path,
                    offset,
                    item_tx,
                    crate::transcript_source::for_session(&app, &session_id),
                    Arc::clone(&jsonl_offset),
                )),
                None,
            )
        }
        None => {
            let baseline = list_session_ids(&projects_dir).await;
            let w = spawn_fresh_session_watcher_and_tail(
                projects_dir,
                baseline,
                item_tx,
                FreshDiscoverySink {
                    app: app.clone(),
                    db_tx: db_tx.clone(),
                    session_id: session_id.clone(),
                },
                Arc::clone(&jsonl_offset),
            );
            (None, Some(w))
        }
    };

    let driver_session_id = session_id.clone();
    let driver_app = app.clone();
    let driver_db_tx = db_tx.clone();
    let driver_pool = pool.clone();
    let driver_data_dir = app_data_dir.clone();
    let driver = tokio::spawn(async move {
        run_tail_driver(
            driver_app,
            driver_pool,
            driver_data_dir,
            driver_db_tx,
            driver_session_id,
            item_rx,
        )
        .await;
    });

    ct_map.insert(
        session_id.clone(),
        ClaudeTerminalHandle {
            task_id,
            session_id,
            terminal_id,
            _tail: tail,
            _watcher: watcher,
            driver: Some(driver),
            _activity: activity,
            jsonl_offset,
        },
    );
    Ok(())
}

/// Persist each active Claude terminal's exact JSONL tail offset and live
/// `ActivitySnapshot` into its PTY shim metadata right before a live-update
/// restart so lines written during the restart are mirrored and sidebar status
/// survives seamlessly.
#[cfg(unix)]
pub fn save_detach_offsets(
    ct_map: &ClaudeTerminalMap,
    activity_store: &crate::activity::ActivityStore,
    app_data_dir: &Path,
) {
    let sdir = crate::shim::shim_dir(app_data_dir);
    for entry in ct_map.iter() {
        let handle = entry.value();
        let meta_path = crate::shim::meta_path_for(&sdir, &handle.terminal_id);
        let Ok(raw) = std::fs::read(&meta_path) else {
            continue;
        };
        let Ok(crate::shim::ShimMeta::Pty(mut pty_meta)) =
            serde_json::from_slice::<crate::shim::ShimMeta>(&raw)
        else {
            continue;
        };
        if let Some(cm) = pty_meta.claude_terminal.as_mut() {
            cm.jsonl_offset = Some(handle.jsonl_offset.load(Ordering::SeqCst));
            cm.activity = activity_store.export_snapshot(&handle.session_id);
            let _ = crate::shim::write_meta(&sdir, &crate::shim::ShimMeta::Pty(pty_meta));
        }
    }
}

/// Close the Claude terminal for a session: kill the PTY child and stop the
/// transcript tailer. Idempotent.
pub async fn close_claude_terminal(
    pty_map: ActivePtyMap,
    ct_map: ClaudeTerminalMap,
    session_id: String,
) -> Result<(), String> {
    let terminal_id = ct_map
        .remove(&session_id)
        .map(|(_, h)| h.terminal_id.clone());
    if let Some(tid) = terminal_id {
        tokio::task::spawn_blocking(move || pty::close_pty(&pty_map, &tid))
            .await
            .map_err(|e| format!("close_pty join: {e}"))??;
    }
    Ok(())
}

#[derive(Debug)]
pub(crate) struct ValidatedTerminalSession {
    pub task: crate::db::Task,
    /// `Some(id)` if the session has been used before (use `--resume <id>`).
    /// `None` for a fresh session: spawn plain `claude` and watch the
    /// projects dir to discover the UUID Claude generates on first turn.
    pub resume_id: Option<String>,
    /// Per-session model alias or full id (e.g. "sonnet" / "claude-sonnet-4-6").
    /// `None` falls back to the user's Claude default.
    pub model: Option<String>,
    /// The session's account (`None`: Default). Decides which Claude home the
    /// terminal reads and writes and which env it runs with.
    pub account_id: Option<String>,
    /// Current persisted DB status (cleared to idle if stale on terminal open).
    pub status: String,
}

/// Look up the session, ensure it's a Claude session, and return the task
/// it belongs to plus its existing resume id (if any). Pure DB validation
/// extracted from `open_claude_terminal` so the error paths can be unit-
/// tested without an `AppHandle`.
pub(crate) async fn validate_session_for_terminal(
    pool: &SqlitePool,
    session_id: &str,
) -> Result<ValidatedTerminalSession, String> {
    let session = db::get_session(pool, session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;

    if session.agent_type != "claude" {
        return Err(format!(
            "Terminal mode is only available for Claude sessions (got {})",
            session.agent_type
        ));
    }

    let task = db::get_task(pool, &session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", session.task_id))?;

    Ok(ValidatedTerminalSession {
        task,
        resume_id: session.resume_session_id.clone(),
        model: session.model.clone(),
        account_id: session.account_id.clone(),
        status: session.status,
    })
}

/// Build the JSON line we persist into `output_lines` for a batch of items
/// emitted by the transcript tailer. The shape matches `verun_items` synthetic
/// lines produced by the streaming agent path so the chat UI replays them
/// without changes.
pub(crate) fn verun_items_line(items: &[OutputItem]) -> String {
    serde_json::json!({ "type": "verun_items", "items": items }).to_string()
}

/// One persistable chunk of a tail batch. User-content items (UserMessage +
/// UserAttachment) are bundled into a `UserTurn` segment so they can persist
/// as a single `verun_user_message` line — matching the composer flow shape.
/// Everything else flows through `Other` and persists as `verun_items`.
#[derive(Debug)]
pub(crate) enum TailSegment {
    UserTurn {
        text: String,
        /// (mime, base64-encoded data) pairs, straight from the JSONL.
        attachments: Vec<(String, String)>,
    },
    Other(Vec<OutputItem>),
}

/// Walk a tail batch and group contiguous user-content items into
/// `TailSegment::UserTurn`, with everything else flowing into `Other`.
/// Multiple `UserMessage` blocks in the same content array are joined with
/// newlines so they remain a single user turn in persistence.
pub(crate) fn partition_tail_batch(items: &[OutputItem]) -> Vec<TailSegment> {
    let mut segments: Vec<TailSegment> = Vec::new();
    let mut user_text_parts: Vec<String> = Vec::new();
    let mut user_attachments: Vec<(String, String)> = Vec::new();
    let mut other: Vec<OutputItem> = Vec::new();
    let mut in_user_segment = false;

    let flush_user = |segments: &mut Vec<TailSegment>,
                      texts: &mut Vec<String>,
                      atts: &mut Vec<(String, String)>| {
        if texts.is_empty() && atts.is_empty() {
            return;
        }
        segments.push(TailSegment::UserTurn {
            text: std::mem::take(texts).join("\n"),
            attachments: std::mem::take(atts),
        });
    };

    let flush_other = |segments: &mut Vec<TailSegment>, other: &mut Vec<OutputItem>| {
        if other.is_empty() {
            return;
        }
        segments.push(TailSegment::Other(std::mem::take(other)));
    };

    for item in items {
        match item {
            OutputItem::TranscriptUserMessage { text, .. } => {
                if !in_user_segment {
                    flush_other(&mut segments, &mut other);
                    in_user_segment = true;
                }
                user_text_parts.push(text.clone());
            }
            OutputItem::UserAttachment { mime, data_b64 } => {
                if !in_user_segment {
                    flush_other(&mut segments, &mut other);
                    in_user_segment = true;
                }
                user_attachments.push((mime.clone(), data_b64.clone()));
            }
            other_item => {
                if in_user_segment {
                    flush_user(&mut segments, &mut user_text_parts, &mut user_attachments);
                    in_user_segment = false;
                }
                other.push(other_item.clone());
            }
        }
    }
    if in_user_segment {
        flush_user(&mut segments, &mut user_text_parts, &mut user_attachments);
    }
    flush_other(&mut segments, &mut other);
    segments
}

/// Strip `UserAttachment` items so the raw base64 payload never crosses the
/// IPC boundary. The frontend wouldn't render it anyway — it lazy-loads
/// resolved blob bytes via `get_blob(hash)` from the persisted `verun_user_message`.
pub(crate) fn live_items_for_emit(items: &[OutputItem]) -> Vec<OutputItem> {
    items
        .iter()
        .filter(|i| !matches!(i, OutputItem::UserAttachment { .. }))
        .cloned()
        .collect()
}

/// Convert a partitioned batch into JSON lines ready for `output_lines`.
/// User-turn segments write each attachment to the blob store and produce a
/// `verun_user_message` line carrying the resulting refs (matches the
/// composer flow exactly, so the chat UI's existing replay path works).
/// Attachments whose base64 fails to decode or whose blob write fails are
/// silently dropped — text persistence must not regress because of one bad
/// attachment.
pub(crate) async fn build_persist_lines(
    pool: &SqlitePool,
    app_data_dir: &std::path::Path,
    segments: Vec<TailSegment>,
) -> Vec<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let mut lines = Vec::with_capacity(segments.len());
    for seg in segments {
        match seg {
            TailSegment::UserTurn { text, attachments } => {
                let mut refs: Vec<serde_json::Value> = Vec::with_capacity(attachments.len());
                for (mime, data_b64) in attachments {
                    let bytes = match STANDARD.decode(data_b64.as_bytes()) {
                        Ok(b) => b,
                        Err(e) => {
                            eprintln!(
                                "[verun][claude-terminal] dropping attachment with bad base64: {e}"
                            );
                            continue;
                        }
                    };
                    match crate::blob::write_blob(pool, app_data_dir, &mime, &bytes).await {
                        Ok(blob_ref) => {
                            refs.push(serde_json::json!({
                                "hash": blob_ref.hash,
                                "mimeType": blob_ref.mime,
                                "name": "",
                                "size": blob_ref.size,
                            }));
                        }
                        Err(e) => {
                            eprintln!("[verun][claude-terminal] blob write failed: {e}");
                        }
                    }
                }
                lines.push(
                    serde_json::json!({
                        "type": "verun_user_message",
                        "text": text,
                        "attachments": refs,
                        "plan_mode": false,
                        "thinking_mode": false,
                        "fast_mode": false,
                    })
                    .to_string(),
                );
            }
            TailSegment::Other(items) => {
                lines.push(verun_items_line(&items));
            }
        }
    }
    lines
}

/// True when the handle's PTY is still live (present in the pty map). A `false`
/// means the Claude process has exited (or been killed) but our ct_map entry
/// wasn't cleaned up yet — the handle should be discarded and a fresh one
/// spawned before reuse.
fn is_handle_live(handle: &ClaudeTerminalHandle, pty_map: &ActivePtyMap) -> bool {
    pty_map.contains_key(&handle.terminal_id)
}

/// Remove a ct_map entry if its backing PTY is no longer live. Returns true
/// when an entry was dropped.
fn drop_if_stale(pty_map: &ActivePtyMap, ct_map: &ClaudeTerminalMap, session_id: &str) -> bool {
    let stale = ct_map
        .get(session_id)
        .map(|h| !is_handle_live(&h, pty_map))
        .unwrap_or(false);
    if stale {
        ct_map.remove(session_id);
    }
    stale
}

/// Called by task deletion: tear down any Claude terminals tied to the task
/// in one sweep. Drops the ct_map entries (which stops each tail + driver via
/// `ClaudeTerminalHandle::drop`) and then closes the task's PTYs.
pub fn close_all_for_task(pty_map: &ActivePtyMap, ct_map: &ClaudeTerminalMap, task_id: &str) {
    let to_drop: Vec<String> = ct_map
        .iter()
        .filter(|e| e.value().task_id == task_id)
        .map(|e| e.key().clone())
        .collect();
    for sid in to_drop {
        ct_map.remove(&sid);
    }
    pty::close_all_for_task(pty_map, task_id);
}

/// Pre-mark a worktree as trusted in the Claude config of `home` (`~/.claude.json`
/// for the Default account, `<dir>/.claude.json` for an added one) so the Claude
/// TUI doesn't prompt with the "Do you trust this folder?" dialog on first
/// spawn. Verun owns the worktree (we created it, we picked the branch,
/// we're the one running `claude` in it) so the dialog is pure friction.
///
/// Reads the existing config (or starts from `{}` if missing), merges in
/// `projects[<abs_path>].hasTrustDialogAccepted = true` plus
/// `hasCompletedProjectOnboarding = true` to skip the onboarding splash,
/// and writes atomically via temp + rename to avoid corrupting the file
/// if Claude crashes mid-write or another spawn races us. A module-level
/// mutex serializes our own concurrent merges.
///
/// An added account's dir starts empty, so Claude would also greet it with the
/// first-run wizard: its config gets a top-level `hasCompletedOnboarding`
/// too, unless the key is already there. The Default account's is the user's
/// own and is left alone.
///
/// Errors are non-fatal at the call site - if we can't pre-trust, the
/// user just sees the trust prompt once. Worth the extra robustness.
pub(crate) async fn pre_trust_worktree(
    home: &ClaudeHome,
    worktree_path: &str,
) -> Result<(), String> {
    pre_trust_worktree_at(home.config_json(), worktree_path, home.is_account_home()).await
}

/// Test-friendly variant that accepts an explicit config path.
/// `mark_onboarding` also sets the top-level `hasCompletedOnboarding` to `true`
/// when the config has no such key.
async fn pre_trust_worktree_at(
    config_path: &Path,
    worktree_path: &str,
    mark_onboarding: bool,
) -> Result<(), String> {
    static MUTEX: Mutex<()> = Mutex::const_new(());
    let _guard = MUTEX.lock().await;

    let mut config: Value = match tokio::fs::read(config_path).await {
        Ok(bytes) if bytes.is_empty() => json!({}),
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| format!("parse {}: {e}", config_path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(format!("read {}: {e}", config_path.display())),
    };

    let config_obj = config
        .as_object_mut()
        .ok_or_else(|| format!("{} is not a JSON object", config_path.display()))?;
    // Only a missing key is ours to set: whatever Claude recorded stays.
    let onboarding_missing = mark_onboarding && !config_obj.contains_key("hasCompletedOnboarding");

    let projects = config_obj.entry("projects").or_insert_with(|| json!({}));
    let projects_obj = projects
        .as_object_mut()
        .ok_or_else(|| "`projects` is not a JSON object".to_string())?;

    let entry = projects_obj
        .entry(worktree_path.to_string())
        .or_insert_with(|| json!({}));
    let entry_obj = entry
        .as_object_mut()
        .ok_or_else(|| format!("`projects[{worktree_path}]` is not a JSON object"))?;

    // Idempotent: skip the disk write if every flag already matches.
    if entry_obj.get("hasTrustDialogAccepted") == Some(&Value::Bool(true))
        && entry_obj.get("hasCompletedProjectOnboarding") == Some(&Value::Bool(true))
        && !onboarding_missing
    {
        return Ok(());
    }

    entry_obj.insert("hasTrustDialogAccepted".to_string(), Value::Bool(true));
    entry_obj.insert(
        "hasCompletedProjectOnboarding".to_string(),
        Value::Bool(true),
    );
    if onboarding_missing {
        config_obj.insert("hasCompletedOnboarding".to_string(), Value::Bool(true));
    }

    let serialized =
        serde_json::to_vec_pretty(&config).map_err(|e| format!("serialize claude config: {e}"))?;

    // Atomic write: temp file in the same directory, then rename. If something
    // crashes between write and rename, the user's existing config is intact.
    let dir = config_path
        .parent()
        .ok_or_else(|| format!("{} has no parent dir", config_path.display()))?;
    let tmp_path = dir.join(format!(".claude.json.verun-tmp.{}", std::process::id()));
    tokio::fs::write(&tmp_path, &serialized)
        .await
        .map_err(|e| format!("write {}: {e}", tmp_path.display()))?;
    tokio::fs::rename(&tmp_path, config_path)
        .await
        .map_err(|e| {
            format!(
                "rename {} -> {}: {e}",
                tmp_path.display(),
                config_path.display()
            )
        })?;

    Ok(())
}

/// Spawn-mode for the Claude PTY.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClaudeSpawnMode {
    /// Existing session - pass `--resume <id>`.
    Resume,
    /// Fresh session - spawn plain `claude`. Claude generates its own UUID
    /// and writes a new `.jsonl` in `<claude home>/projects/<encoded-cwd>/`;
    /// the caller watches that directory to discover the id and persist it.
    Fresh,
}

/// Append the task's first prompt so `claude` starts the conversation itself.
/// Must come last (after `--settings`), behind `--` so a leading `-` isn't a flag.
pub(crate) fn with_initial_prompt(command: &str, prompt: Option<&str>) -> String {
    match prompt.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{command} -- {}", shell_quote(p)),
        None => command.to_string(),
    }
}

/// Append the permission flags of the task's tier and the `--settings`
/// (`hook_settings`: the activity hooks, `""` when there are none).
///
/// In a terminal the TUI asks the user itself and Verun is never asked, so
/// each tier picks the Claude mode closest to its chat behaviour:
/// - Ask: the default mode. Interactive Claude would otherwise start new
///   sessions in auto mode and resume in whatever mode a session ended in.
/// - Auto: Claude's auto mode, as a chat session of that tier runs.
/// - Full auto: bypass permissions, Claude's "no prompts". It still prompts for
///   the guard's ask rules, and the inline `skipDangerousModePermissionPrompt`
///   skips the warning a bypass session opens with, without writing the
///   user's settings. Where an admin turned bypass off, Claude starts in the
///   default mode instead.
///
/// Every tier carries Verun's worktree guard: Shift+Tab can move the TUI into
/// auto mode, and in the default mode its ask rules just prompt. The CLI
/// takes one `--settings`, so the guard joins the hooks in it.
pub(crate) fn with_permission_flags(
    command: &str,
    trust: crate::policy::TrustLevel,
    hook_settings: &str,
) -> String {
    use crate::policy::TrustLevel;
    let mode = match trust {
        TrustLevel::Supervised => "default",
        TrustLevel::Normal => "auto",
        TrustLevel::FullAuto => "bypassPermissions",
    };
    let mut settings = serde_json::from_str::<Value>(hook_settings)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    if let (Some(settings), Value::Object(guard)) = (
        settings.as_object_mut(),
        crate::agent::claude::worktree_guard_settings(),
    ) {
        settings.extend(guard);
        if trust == TrustLevel::FullAuto {
            settings.insert("skipDangerousModePermissionPrompt".into(), Value::Bool(true));
        }
    }
    format!(
        "{command} --permission-mode '{mode}' --settings {}",
        shell_quote(&settings.to_string())
    )
}

/// Build the shell command passed to `sh -lic "<cmd>"` that spawns Claude.
/// `exec` ensures the PTY dies with Claude instead of dropping to a login
/// shell prompt when the user exits with Ctrl+D.
///
/// `model` is the value of `sessions.model` (alias like "sonnet"/"opus" or
/// a full id like "claude-sonnet-4-6"); when set, threads it through as
/// `--model <name>` so the TUI honors the per-session model the same way
/// our SDK-backed UI mode does.
pub(crate) fn build_claude_shell_command(
    mode: ClaudeSpawnMode,
    id: &str,
    model: Option<&str>,
) -> String {
    let mut cmd = String::from("exec claude");
    if let Some(m) = model.filter(|s| !s.is_empty()) {
        cmd.push_str(" --model ");
        cmd.push_str(&shell_quote(m));
    }
    if let ClaudeSpawnMode::Resume = mode {
        cmd.push_str(" --resume ");
        cmd.push_str(&shell_quote(id));
    }
    cmd
}

/// Snapshot the set of session UUIDs Claude has already written for `cwd`.
/// Used as a baseline so the watcher can identify the file Claude creates
/// when the user sends their first turn.
async fn list_session_ids(dir: &Path) -> std::collections::HashSet<String> {
    let mut ids = std::collections::HashSet::new();
    let Ok(mut rd) = tokio::fs::read_dir(dir).await else {
        return ids;
    };
    while let Ok(Some(entry)) = rd.next_entry().await {
        if let Some(name) = entry.file_name().to_str() {
            if let Some(stem) = name.strip_suffix(".jsonl") {
                ids.insert(stem.to_string());
            }
        }
    }
    ids
}

/// Side-effect handler for fresh-session discovery: persists the discovered
/// UUID to the DB and emits `session-resume-id` so the rest of the app
/// instantly sees the session as resumable.
pub(crate) struct FreshDiscoverySink {
    pub app: AppHandle,
    pub db_tx: DbWriteTx,
    pub session_id: String,
}

/// Delay before the `attempt`-th transcript-dir listing: 200 ms doubling up to
/// 2 s, so a fresh terminal the user never types into stops listing the dir
/// five times a second forever.
fn fresh_session_poll_delay(attempt: u32) -> std::time::Duration {
    const BASE_MS: u64 = 200;
    const MAX_MS: u64 = 2_000;
    let ms = BASE_MS.saturating_mul(1u64 << attempt.min(16));
    std::time::Duration::from_millis(ms.min(MAX_MS))
}

/// Spawn a watcher that polls `projects_dir` for a new session UUID
/// (relative to `baseline_ids`), persists+emits when found, then starts a
/// `spawn_transcript_tail` on the discovered file. Returns the watcher
/// JoinHandle; abort it to cancel both the watcher and (transitively) its
/// inner tail when the parent terminal handle is dropped.
fn spawn_fresh_session_watcher_and_tail(
    projects_dir: PathBuf,
    baseline_ids: std::collections::HashSet<String>,
    sender: mpsc::UnboundedSender<OutputItem>,
    sink: FreshDiscoverySink,
    jsonl_offset: Arc<AtomicU64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut attempt: u32 = 0;
        let new_id = loop {
            tokio::time::sleep(fresh_session_poll_delay(attempt)).await;
            attempt = attempt.saturating_add(1);
            let current = list_session_ids(&projects_dir).await;
            if let Some(id) = current.difference(&baseline_ids).next().cloned() {
                break id;
            }
        };

        let _ = sink
            .db_tx
            .send(db::DbWrite::SetResumeSessionId {
                id: sink.session_id.clone(),
                resume_session_id: new_id.clone(),
            })
            .await;
        let _ = sink.app.emit(
            "session-resume-id",
            stream::SessionResumeIdEvent {
                session_id: sink.session_id.clone(),
                resume_session_id: new_id.clone(),
            },
        );

        let path = claude_home::transcript_in(&projects_dir, &new_id);
        // The inner tail handle is dropped when this task exits (or is
        // aborted). Drop fires its stop channel, which cancels the tail
        // loop. So one abort on `_watcher` cleans everything up.
        let _tail = spawn_transcript_tail_tracked(
            &path,
            0,
            sender,
            crate::transcript_source::for_session(&sink.app, &sink.session_id),
            jsonl_offset,
        );
        // Park forever; the parent aborts us when the terminal handle is
        // dropped (close_claude_terminal / close_all_for_task).
        std::future::pending::<()>().await;
    })
}

/// Minimal POSIX single-quote wrapping. Single-quotes inside the input are
/// replaced with `'\''` (close quote, escaped quote, open quote).
pub(crate) fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn terminal_title_prompt(items: &[OutputItem]) -> Option<String> {
    items.iter().find_map(|item| match item {
        OutputItem::TranscriptUserMessage { text, is_meta: false } => {
            let text = text.trim();
            (text.chars().count() >= 8 && !text.starts_with('/') && !text.starts_with('<'))
                .then(|| text.to_string())
        }
        _ => None,
    })
}

async fn run_tail_driver(
    app: AppHandle,
    pool: SqlitePool,
    app_data_dir: std::path::PathBuf,
    db_tx: DbWriteTx,
    session_id: String,
    mut rx: mpsc::UnboundedReceiver<OutputItem>,
) {
    let mut naming_started = false;
    let mut live = app.state::<LiveOutput>().writer(&session_id);
    // Batch items that arrive in the same poll tick into a single emit+write
    // to cut down on event overhead and DB round-trips.
    loop {
        let first = match rx.recv().await {
            Some(item) => item,
            None => return,
        };
        let mut items = vec![first];
        while let Ok(next) = rx.try_recv() {
            items.push(next);
        }

        if !naming_started {
            if let Some(prompt) = terminal_title_prompt(&items) {
                naming_started = true;
                crate::task::name_terminal_task(app.clone(), pool.clone(), session_id.clone(), prompt);
            }
        }

        // The live event drops `UserAttachment` items so the raw base64
        // payload doesn't traverse IPC. The chat UI lazy-loads bytes through
        // the blob store off the persisted `verun_user_message` line.
        live.emit(live_items_for_emit(&items), |items| {
            let _ = app.emit(
                "session-output",
                SessionOutputEvent {
                    session_id: session_id.clone(),
                    items,
                },
            );
        });

        let segments = partition_tail_batch(&items);
        let lines = build_persist_lines(&pool, &app_data_dir, segments).await;
        if lines.is_empty() {
            live.save(drop);
            continue;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let timestamped: Vec<(String, i64)> = lines.into_iter().map(|l| (l, now)).collect();
        live.save(drop);
        let _ = db_tx.try_send(DbWrite::InsertOutputLines {
            session_id: session_id.clone(),
            lines: timestamped,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_session_poll_backs_off_to_two_seconds() {
        use std::time::Duration;
        assert_eq!(fresh_session_poll_delay(0), Duration::from_millis(200));
        assert_eq!(fresh_session_poll_delay(1), Duration::from_millis(400));
        assert_eq!(fresh_session_poll_delay(3), Duration::from_millis(1600));
        assert_eq!(fresh_session_poll_delay(4), Duration::from_millis(2000));
        assert_eq!(fresh_session_poll_delay(u32::MAX), Duration::from_millis(2000));
    }

    #[test]
    fn naming_uses_real_terminal_prompts_not_commands_or_metadata() {
        let items = vec![
            OutputItem::TranscriptUserMessage { text: "internal context".into(), is_meta: true },
            OutputItem::TranscriptUserMessage { text: "/compact".into(), is_meta: false },
            OutputItem::TranscriptUserMessage { text: "hi".into(), is_meta: false },
            OutputItem::TranscriptUserMessage { text: "Fix notification delivery".into(), is_meta: false },
        ];
        assert_eq!(terminal_title_prompt(&items).as_deref(), Some("Fix notification delivery"));
    }

    #[test]
    fn shell_quote_wraps_plain_value_in_single_quotes() {
        assert_eq!(shell_quote("abc"), "'abc'");
    }

    #[test]
    fn shell_quote_escapes_embedded_single_quote() {
        // POSIX has no way to escape a single quote inside single quotes, so
        // we close-escape-open: 'it'\''s'
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn shell_quote_passes_through_uuid_like_ids() {
        let id = "43454de0-e7f0-46bf-a971-4c234fc102fc";
        assert_eq!(shell_quote(id), format!("'{id}'"));
    }

    #[test]
    fn build_claude_shell_command_quotes_weird_ids_for_resume() {
        // A future CLI might accept ids with shell metachars; the quoting
        // must neutralise them even though today's UUIDs don't need it.
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Resume, "$(rm -rf /)", None);
        assert_eq!(cmd, "exec claude --resume '$(rm -rf /)'");
    }

    #[tokio::test]
    async fn pre_trust_creates_config_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        assert!(!config.exists());

        pre_trust_worktree_at(&config, "/repo/wt", false)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
        assert_eq!(
            v["projects"]["/repo/wt"]["hasCompletedProjectOnboarding"],
            true
        );
    }

    #[tokio::test]
    async fn pre_trust_preserves_existing_top_level_fields() {
        // Claude stores user prefs, MCP servers, history pointers etc. at the
        // top level alongside `projects`. Clobbering the file would nuke all
        // of that. Lock in that we only touch the entry we care about.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({
            "userId": "u-1",
            "mcpServers": { "github": { "command": "gh" } },
            "projects": {
                "/repo/wt": { "allowedTools": ["bash"], "projectOnboardingSeenCount": 1 }
            }
        });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();

        pre_trust_worktree_at(&config, "/repo/wt", false)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["userId"], "u-1");
        assert_eq!(v["mcpServers"]["github"]["command"], "gh");
        assert_eq!(v["projects"]["/repo/wt"]["allowedTools"], json!(["bash"]));
        assert_eq!(v["projects"]["/repo/wt"]["projectOnboardingSeenCount"], 1);
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
        assert_eq!(
            v["projects"]["/repo/wt"]["hasCompletedProjectOnboarding"],
            true
        );
    }

    #[tokio::test]
    async fn pre_trust_adds_new_project_without_touching_others() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({
            "projects": {
                "/repo/other": { "hasTrustDialogAccepted": true, "allowedTools": ["bash"] }
            }
        });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();

        pre_trust_worktree_at(&config, "/repo/wt", false)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(
            v["projects"]["/repo/other"]["allowedTools"],
            json!(["bash"])
        );
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
    }

    #[tokio::test]
    async fn pre_trust_is_idempotent_when_flags_already_set() {
        // Skipping the disk write when there's nothing to change avoids
        // racing with a live Claude process for the same project.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({
            "projects": {
                "/repo/wt": {
                    "hasTrustDialogAccepted": true,
                    "hasCompletedProjectOnboarding": true,
                }
            }
        });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();
        let mtime_before = std::fs::metadata(&config).unwrap().modified().unwrap();

        // Tiny sleep so a write would produce a different mtime.
        std::thread::sleep(std::time::Duration::from_millis(20));
        pre_trust_worktree_at(&config, "/repo/wt", false)
            .await
            .unwrap();

        let mtime_after = std::fs::metadata(&config).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "should be a no-op when already trusted"
        );
    }

    #[tokio::test]
    async fn pre_trust_handles_corrupt_existing_file() {
        // We refuse to clobber a file we can't parse - safer to surface the
        // error and let the user keep their settings than to wipe them.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        std::fs::write(&config, b"not json").unwrap();

        let err = pre_trust_worktree_at(&config, "/repo/wt", false)
            .await
            .unwrap_err();
        assert!(err.contains("parse"));
    }

    #[tokio::test]
    async fn pre_trust_marks_onboarding_complete_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        // What `claude auth login` leaves in a fresh dir: the account, no
        // onboarding flag.
        let starting = json!({ "oauthAccount": { "emailAddress": "dev@acme.com" } });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();

        pre_trust_worktree_at(&config, "/repo/wt", true)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["hasCompletedOnboarding"], true);
        assert_eq!(v["oauthAccount"]["emailAddress"], "dev@acme.com");
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
    }

    #[tokio::test]
    async fn pre_trust_sets_onboarding_only_when_the_key_is_absent() {
        // Whatever Claude recorded stays, so a flag it wrote is never
        // overridden.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({ "hasCompletedOnboarding": false });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();

        pre_trust_worktree_at(&config, "/repo/wt", true)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["hasCompletedOnboarding"], false);
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
    }

    #[tokio::test]
    async fn pre_trust_marks_onboarding_even_when_the_worktree_is_already_trusted() {
        // The no-op shortcut must not skip a flag it was asked to add.
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({
            "projects": {
                "/repo/wt": {
                    "hasTrustDialogAccepted": true,
                    "hasCompletedProjectOnboarding": true,
                }
            }
        });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();

        pre_trust_worktree_at(&config, "/repo/wt", true)
            .await
            .unwrap();

        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["hasCompletedOnboarding"], true);
    }

    #[tokio::test]
    async fn pre_trust_is_idempotent_when_onboarding_is_already_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".claude.json");
        let starting = json!({
            "hasCompletedOnboarding": true,
            "projects": {
                "/repo/wt": {
                    "hasTrustDialogAccepted": true,
                    "hasCompletedProjectOnboarding": true,
                }
            }
        });
        std::fs::write(&config, serde_json::to_vec_pretty(&starting).unwrap()).unwrap();
        let mtime_before = std::fs::metadata(&config).unwrap().modified().unwrap();

        std::thread::sleep(std::time::Duration::from_millis(20));
        pre_trust_worktree_at(&config, "/repo/wt", true)
            .await
            .unwrap();

        let mtime_after = std::fs::metadata(&config).unwrap().modified().unwrap();
        assert_eq!(
            mtime_before, mtime_after,
            "should be a no-op when nothing is left to set"
        );
    }

    #[tokio::test]
    async fn pre_trust_writes_inside_account_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let account_dir = tmp.path().join("acc");
        std::fs::create_dir(&account_dir).unwrap();
        let home = ClaudeHome::for_config_dir(&account_dir);

        pre_trust_worktree(&home, "/repo/wt").await.unwrap();

        let config = account_dir.join(".claude.json");
        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["hasCompletedOnboarding"], true);
        // The Default account's file, beside `~/.claude`, is not touched.
        assert!(!tmp.path().join(".claude.json").exists());
    }

    #[tokio::test]
    async fn pre_trust_default_home_leaves_onboarding_alone() {
        let user_home = tempfile::tempdir().unwrap();
        let home = ClaudeHome::default_home(user_home.path(), None);

        pre_trust_worktree(&home, "/repo/wt").await.unwrap();

        let config = user_home.path().join(".claude.json");
        let v: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        assert_eq!(v["projects"]["/repo/wt"]["hasTrustDialogAccepted"], true);
        // The Default account's onboarding is the user's own: never set here.
        assert!(v.get("hasCompletedOnboarding").is_none());
    }

    fn test_handle(task_id: &str, session_id: &str, terminal_id: &str) -> ClaudeTerminalHandle {
        ClaudeTerminalHandle {
            task_id: task_id.to_string(),
            session_id: session_id.to_string(),
            terminal_id: terminal_id.to_string(),
            _tail: None,
            _watcher: None,
            driver: None,
            _activity: None,
            jsonl_offset: Arc::new(AtomicU64::new(0)),
        }
    }

    #[test]
    fn close_all_for_task_drops_only_matching_task_entries() {
        let pty_map = pty::new_active_pty_map();
        let ct_map = new_claude_terminal_map();
        ct_map.insert("s-a".to_string(), test_handle("t-1", "s-a", "term-a"));
        ct_map.insert("s-b".to_string(), test_handle("t-1", "s-b", "term-b"));
        ct_map.insert("s-c".to_string(), test_handle("t-2", "s-c", "term-c"));

        close_all_for_task(&pty_map, &ct_map, "t-1");

        assert!(
            ct_map.get("s-a").is_none(),
            "handle for t-1/s-a should be dropped"
        );
        assert!(
            ct_map.get("s-b").is_none(),
            "handle for t-1/s-b should be dropped"
        );
        assert!(
            ct_map.get("s-c").is_some(),
            "handle for t-2/s-c must survive"
        );
    }

    #[test]
    fn close_all_for_task_noop_when_no_matching_entries() {
        let pty_map = pty::new_active_pty_map();
        let ct_map = new_claude_terminal_map();
        ct_map.insert("s-x".to_string(), test_handle("t-other", "s-x", "term-x"));

        close_all_for_task(&pty_map, &ct_map, "t-missing");

        assert!(ct_map.get("s-x").is_some());
    }

    #[test]
    fn is_handle_live_false_when_pty_gone() {
        let pty_map = pty::new_active_pty_map();
        let handle = test_handle("t-1", "s-1", "term-dead");
        // pty_map is empty, so the handle's PTY is not live
        assert!(!is_handle_live(&handle, &pty_map));
    }

    #[test]
    fn drop_if_stale_removes_entry_when_pty_missing() {
        let pty_map = pty::new_active_pty_map();
        let ct_map = new_claude_terminal_map();
        ct_map.insert("s-1".to_string(), test_handle("t-1", "s-1", "term-dead"));

        let dropped = drop_if_stale(&pty_map, &ct_map, "s-1");

        assert!(dropped, "stale entry should be reported as dropped");
        assert!(ct_map.get("s-1").is_none());
    }

    #[test]
    fn drop_if_stale_is_noop_for_missing_session() {
        let pty_map = pty::new_active_pty_map();
        let ct_map = new_claude_terminal_map();
        assert!(!drop_if_stale(&pty_map, &ct_map, "s-none"));
    }

    // ---------------------- verun_items_line ---------------------------

    #[test]
    fn verun_items_line_wraps_in_synthetic_envelope() {
        let items = vec![OutputItem::Text { text: "hi".into() }];
        let line = verun_items_line(&items);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "verun_items");
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["kind"], "text");
        assert_eq!(v["items"][0]["text"], "hi");
    }

    #[test]
    fn verun_items_line_handles_empty_batch() {
        let line = verun_items_line(&[]);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["type"], "verun_items");
        assert!(v["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn verun_items_line_serializes_multiple_kinds_in_order() {
        let items = vec![
            OutputItem::Text {
                text: "first".into(),
            },
            OutputItem::Thinking {
                text: "thought".into(),
            },
            OutputItem::ToolStart {
                tool: "Read".into(),
                input: "{}".into(),
                id: None,
            },
        ];
        let line = verun_items_line(&items);
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        let arr = v["items"].as_array().unwrap();
        assert_eq!(arr[0]["kind"], "text");
        assert_eq!(arr[1]["kind"], "thinking");
        assert_eq!(arr[2]["kind"], "toolStart");
        assert_eq!(arr[2]["tool"], "Read");
    }

    // ---------------------- validate_session_for_terminal -------------------
    //
    // Exercises every error path that does not require a live AppHandle. The
    // happy path is also covered so we know the validator doesn't reject a
    // perfectly good session.

    use crate::db::tests::{
        make_project, make_session, make_task, process_write_for_tests, test_pool,
    };
    use crate::db::DbWrite;

    #[tokio::test]
    async fn validate_session_for_terminal_errors_when_session_missing() {
        let pool = test_pool().await;
        let err = validate_session_for_terminal(&pool, "s-none")
            .await
            .unwrap_err();
        assert!(err.contains("not found"), "got: {err}");
    }

    #[tokio::test]
    async fn validate_session_for_terminal_rejects_non_claude_agent() {
        let pool = test_pool().await;
        process_write_for_tests(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut s = make_session("t-001");
        s.agent_type = "codex".into();
        s.resume_session_id = Some("r-1".into());
        process_write_for_tests(&pool, DbWrite::CreateSession(s))
            .await
            .unwrap();

        let err = validate_session_for_terminal(&pool, "s-001")
            .await
            .unwrap_err();
        assert!(err.contains("Claude sessions"), "got: {err}");
        assert!(err.contains("codex"), "should name the actual agent: {err}");
    }

    #[tokio::test]
    async fn validate_session_for_terminal_returns_none_resume_id_for_fresh_session() {
        // Fresh sessions (resume_session_id = None) are valid - the caller
        // generates a UUID and spawns `claude --session-id <uuid>`. The
        // validator just shouldn't reject them.
        let pool = test_pool().await;
        process_write_for_tests(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        // make_session leaves resume_session_id = None
        process_write_for_tests(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let validated = validate_session_for_terminal(&pool, "s-001").await.unwrap();
        assert_eq!(validated.task.id, "t-001");
        assert_eq!(validated.resume_id, None);
        // A session on the Default account carries no account.
        assert_eq!(validated.account_id, None);
    }

    #[tokio::test]
    async fn validate_session_for_terminal_returns_task_and_resume_id_for_valid_session() {
        let pool = test_pool().await;
        process_write_for_tests(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut s = make_session("t-001");
        s.resume_session_id = Some("resume-uuid-abc".into());
        s.account_id = Some("a1".into());
        process_write_for_tests(&pool, DbWrite::CreateSession(s))
            .await
            .unwrap();

        let validated = validate_session_for_terminal(&pool, "s-001").await.unwrap();
        assert_eq!(validated.task.id, "t-001");
        assert_eq!(validated.resume_id, Some("resume-uuid-abc".into()));
        // The terminal spawn resolves the session's Claude home from this.
        assert_eq!(validated.account_id, Some("a1".into()));
    }

    #[tokio::test]
    async fn validate_session_for_terminal_propagates_session_model() {
        // Per-session model needs to flow into the spawn command so the TUI
        // honors the user's model pick.
        let pool = test_pool().await;
        process_write_for_tests(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut s = make_session("t-001");
        s.model = Some("opus".into());
        process_write_for_tests(&pool, DbWrite::CreateSession(s))
            .await
            .unwrap();

        let validated = validate_session_for_terminal(&pool, "s-001").await.unwrap();
        assert_eq!(validated.model, Some("opus".into()));
    }

    #[tokio::test]
    async fn validate_session_for_terminal_returns_account_id() {
        // The account is the session's own, fixed when it was created, and it
        // decides the env the terminal runs with: two sessions of one task
        // each get theirs.
        let pool = test_pool().await;
        process_write_for_tests(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut on_account = make_session("t-001");
        on_account.account_id = Some("a1".into());
        process_write_for_tests(&pool, DbWrite::CreateSession(on_account))
            .await
            .unwrap();
        let mut on_default = make_session("t-001");
        on_default.id = "s-002".into();
        process_write_for_tests(&pool, DbWrite::CreateSession(on_default))
            .await
            .unwrap();

        let account = validate_session_for_terminal(&pool, "s-001").await.unwrap();
        let default = validate_session_for_terminal(&pool, "s-002").await.unwrap();

        assert_eq!(account.account_id, Some("a1".into()));
        assert_eq!(default.account_id, None);
    }

    #[test]
    fn build_claude_shell_command_spawns_plain_claude_for_fresh_sessions() {
        // Fresh sessions: spawn plain `claude` and let it create its own
        // UUID. The id arg is ignored in this mode (we discover the id by
        // watching <claude home>/projects/<encoded-cwd>/ for a new file).
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Fresh, "ignored", None);
        assert_eq!(cmd, "exec claude");
    }

    #[test]
    fn initial_prompt_goes_last_after_a_flag_terminator_and_is_quoted() {
        assert_eq!(with_initial_prompt("exec claude --settings '{}'", None), "exec claude --settings '{}'");
        assert_eq!(with_initial_prompt("exec claude", Some("  ")), "exec claude");
        assert_eq!(
            with_initial_prompt("exec claude --settings '{}'", Some("-fix it's $(x)")),
            "exec claude --settings '{}' -- '-fix it'\\''s $(x)'"
        );
    }

    /// The JSON a command passes to `--settings`, unquoted.
    fn settings_of(command: &str) -> serde_json::Value {
        let quoted = command
            .split_once(" --settings '")
            .unwrap_or_else(|| panic!("no --settings in {command}"))
            .1;
        let json = quoted
            .strip_suffix('\'')
            .unwrap_or_else(|| panic!("--settings is not last in {command}"))
            .replace("'\\''", "'");
        serde_json::from_str(&json).unwrap()
    }

    const HOOKS: &str = r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"relay","timeout":1}]}]}}"#;

    #[test]
    fn an_auto_tier_terminal_runs_in_auto_mode_with_the_guard_beside_the_hooks() {
        use crate::policy::TrustLevel;
        let command = with_permission_flags("exec claude --resume 'r1'", TrustLevel::Normal, HOOKS);
        assert!(
            command.starts_with("exec claude --resume 'r1' --permission-mode 'auto' --settings '"),
            "{command}"
        );
        let settings = settings_of(&command);
        let guard = crate::agent::claude::worktree_guard_settings();
        let hooks: serde_json::Value = serde_json::from_str(HOOKS).unwrap();
        assert_eq!(settings["hooks"], hooks["hooks"]);
        assert_eq!(settings["permissions"], guard["permissions"]);
        assert_eq!(settings["autoMode"], guard["autoMode"]);
        // Only the bypass tier skips bypass mode's warning.
        assert!(settings.get(SKIP_BYPASS_WARNING).is_none(), "{settings}");
    }

    #[test]
    fn an_auto_tier_terminal_without_hooks_still_gets_the_guard() {
        let command = with_permission_flags("exec claude", crate::policy::TrustLevel::Normal, "");
        assert!(command.starts_with("exec claude --permission-mode 'auto' --settings '"), "{command}");
        assert_eq!(settings_of(&command), crate::agent::claude::worktree_guard_settings());
    }

    #[test]
    fn an_ask_tier_terminal_asks_and_keeps_the_guard() {
        use crate::policy::TrustLevel;
        // Interactive Claude starts new sessions in auto mode by default and
        // resumes in the mode a session ended in, so Ask has to say so. The
        // guard still comes along: Shift+Tab can take the TUI into auto mode,
        // and in the default mode its ask rules just prompt.
        let command = with_permission_flags("exec claude", TrustLevel::Supervised, HOOKS);
        assert!(command.starts_with("exec claude --permission-mode 'default' --settings '"), "{command}");
        let settings = settings_of(&command);
        let guard = crate::agent::claude::worktree_guard_settings();
        let hooks: serde_json::Value = serde_json::from_str(HOOKS).unwrap();
        assert_eq!(settings["hooks"], hooks["hooks"]);
        assert_eq!(settings["permissions"], guard["permissions"]);
        assert_eq!(settings["autoMode"], guard["autoMode"]);
        assert!(settings.get(SKIP_BYPASS_WARNING).is_none(), "{settings}");

        let without_hooks = with_permission_flags("exec claude", TrustLevel::Supervised, "");
        assert_eq!(settings_of(&without_hooks), guard);
    }

    const SKIP_BYPASS_WARNING: &str = "skipDangerousModePermissionPrompt";

    #[test]
    fn a_full_auto_terminal_bypasses_permissions_but_keeps_the_guard() {
        // "No prompts. Anything goes." Claude still asks for the guard's ask
        // rules in bypass mode, and the inline setting skips the warning a
        // bypass session opens with, without writing the user's settings.
        use crate::policy::TrustLevel;
        let command = with_permission_flags("exec claude", TrustLevel::FullAuto, HOOKS);
        assert!(
            command.starts_with("exec claude --permission-mode 'bypassPermissions' --settings '"),
            "{command}"
        );
        let settings = settings_of(&command);
        let guard = crate::agent::claude::worktree_guard_settings();
        let hooks: serde_json::Value = serde_json::from_str(HOOKS).unwrap();
        assert_eq!(settings["hooks"], hooks["hooks"]);
        assert_eq!(settings["permissions"], guard["permissions"]);
        assert_eq!(settings["autoMode"], guard["autoMode"]);
        assert_eq!(settings[SKIP_BYPASS_WARNING], true);

        let without_hooks = with_permission_flags("exec claude", TrustLevel::FullAuto, "");
        let mut expected = guard;
        expected[SKIP_BYPASS_WARNING] = serde_json::json!(true);
        assert_eq!(settings_of(&without_hooks), expected);
    }

    #[test]
    fn build_claude_shell_command_uses_resume_flag_for_existing_sessions() {
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Resume, "abc-123", None);
        assert_eq!(cmd, "exec claude --resume 'abc-123'");
    }

    #[test]
    fn build_claude_shell_command_passes_model_for_fresh_spawns() {
        // The toggle's "create with this model" path: terminal mode honors
        // the per-session model the same way the SDK-backed UI does.
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Fresh, "", Some("opus"));
        assert_eq!(cmd, "exec claude --model 'opus'");
    }

    #[test]
    fn build_claude_shell_command_passes_model_for_resumes() {
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Resume, "abc-123", Some("sonnet"));
        assert_eq!(cmd, "exec claude --model 'sonnet' --resume 'abc-123'");
    }

    #[test]
    fn build_claude_shell_command_treats_empty_model_as_unset() {
        // Defensive: a stored "" should not produce `--model ''`, which
        // Claude would reject.
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Fresh, "", Some(""));
        assert_eq!(cmd, "exec claude");
    }

    #[test]
    fn build_claude_shell_command_quotes_weird_model_names() {
        let cmd = build_claude_shell_command(ClaudeSpawnMode::Fresh, "", Some("$(rm -rf /)"));
        assert_eq!(cmd, "exec claude --model '$(rm -rf /)'");
    }

    #[tokio::test]
    async fn list_session_ids_returns_uuids_from_jsonl_filenames() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("aaaa-1111.jsonl"), b"").unwrap();
        std::fs::write(dir.path().join("bbbb-2222.jsonl"), b"").unwrap();
        // Non-jsonl files and subdirectories are ignored.
        std::fs::write(dir.path().join("notes.txt"), b"").unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();

        let ids = list_session_ids(dir.path()).await;
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("aaaa-1111"));
        assert!(ids.contains("bbbb-2222"));
    }

    #[tokio::test]
    async fn list_session_ids_returns_empty_for_missing_directory() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let ids = list_session_ids(&missing).await;
        assert!(ids.is_empty());
    }

    // ---------------------- attachment plumbing ---------------------------
    //
    // The transcript tailer surfaces pasted images as `OutputItem::UserAttachment`
    // items adjacent to the `UserMessage`. The driver's job is to:
    //   1. Split a batch into "user-turn" segments (text + attachments) vs
    //      "other" segments (text/thinking/tool_*) preserving order.
    //   2. Write each attachment to the blob store, producing an `AttachmentRef`.
    //   3. Persist user-turn segments as `verun_user_message` lines (matches
    //      composer flow), and other segments as `verun_items` lines.
    //   4. Filter `UserAttachment` items out of the live event payload so the
    //      raw base64 doesn't traverse IPC.

    #[test]
    fn partition_tail_batch_groups_user_content_into_a_single_segment() {
        let items = vec![
            OutputItem::UserAttachment {
                mime: "image/png".into(),
                data_b64: "AAAA".into(),
            },
            OutputItem::TranscriptUserMessage {
                text: "look".into(),
                is_meta: false,
            },
            OutputItem::Text { text: "ok".into() },
            OutputItem::ToolStart {
                tool: "Read".into(),
                input: "{}".into(),
                id: None,
            },
        ];
        let segs = partition_tail_batch(&items);
        assert_eq!(segs.len(), 2, "segments: {segs:?}");
        match &segs[0] {
            TailSegment::UserTurn { text, attachments } => {
                assert_eq!(text, "look");
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].0, "image/png");
                assert_eq!(attachments[0].1, "AAAA");
            }
            other => panic!("expected UserTurn, got {other:?}"),
        }
        match &segs[1] {
            TailSegment::Other(its) => {
                assert_eq!(its.len(), 2);
                assert!(matches!(its[0], OutputItem::Text { .. }));
                assert!(matches!(its[1], OutputItem::ToolStart { .. }));
            }
            other => panic!("expected Other, got {other:?}"),
        }
    }

    #[test]
    fn partition_tail_batch_text_only_user_segment_yields_no_attachments() {
        // A batch with just a UserMessage (no UserAttachment) is still a
        // user-turn segment so persistence routes through verun_user_message.
        // Doing this consistently avoids two parallel persistence shapes.
        let items = vec![OutputItem::TranscriptUserMessage {
            text: "hi".into(),
            is_meta: false,
        }];
        let segs = partition_tail_batch(&items);
        assert_eq!(segs.len(), 1);
        match &segs[0] {
            TailSegment::UserTurn { text, attachments } => {
                assert_eq!(text, "hi");
                assert!(attachments.is_empty());
            }
            other => panic!("expected UserTurn, got {other:?}"),
        }
    }

    #[test]
    fn partition_tail_batch_attachment_only_yields_user_segment_with_empty_text() {
        // Image-only paste — text is empty, attachments populated.
        let items = vec![OutputItem::UserAttachment {
            mime: "image/png".into(),
            data_b64: "AAAA".into(),
        }];
        let segs = partition_tail_batch(&items);
        assert_eq!(segs.len(), 1);
        match &segs[0] {
            TailSegment::UserTurn { text, attachments } => {
                assert_eq!(text, "");
                assert_eq!(attachments.len(), 1);
            }
            other => panic!("expected UserTurn, got {other:?}"),
        }
    }

    #[test]
    fn partition_tail_batch_two_user_turns_become_two_segments() {
        // If a tick captures two distinct user turns separated by an
        // assistant chunk, each should be its own segment.
        let items = vec![
            OutputItem::TranscriptUserMessage {
                text: "first".into(),
                is_meta: false,
            },
            OutputItem::Text {
                text: "reply".into(),
            },
            OutputItem::TranscriptUserMessage {
                text: "second".into(),
                is_meta: false,
            },
        ];
        let segs = partition_tail_batch(&items);
        assert_eq!(segs.len(), 3);
        assert!(matches!(&segs[0], TailSegment::UserTurn { text, .. } if text == "first"));
        assert!(matches!(&segs[1], TailSegment::Other(_)));
        assert!(matches!(&segs[2], TailSegment::UserTurn { text, .. } if text == "second"));
    }

    #[test]
    fn partition_tail_batch_concatenates_multiple_user_text_blocks_with_newlines() {
        // Claude can emit multiple text blocks in a single user content array;
        // keep them in one verun_user_message line by joining with newlines.
        let items = vec![
            OutputItem::TranscriptUserMessage {
                text: "one".into(),
                is_meta: false,
            },
            OutputItem::TranscriptUserMessage {
                text: "two".into(),
                is_meta: false,
            },
        ];
        let segs = partition_tail_batch(&items);
        assert_eq!(segs.len(), 1);
        match &segs[0] {
            TailSegment::UserTurn { text, .. } => assert_eq!(text, "one\ntwo"),
            other => panic!("expected UserTurn, got {other:?}"),
        }
    }

    #[test]
    fn live_items_for_emit_filters_user_attachments() {
        let items = vec![
            OutputItem::UserAttachment {
                mime: "image/png".into(),
                data_b64: "AAAA".into(),
            },
            OutputItem::TranscriptUserMessage {
                text: "hi".into(),
                is_meta: false,
            },
            OutputItem::Text { text: "ok".into() },
        ];
        let live = live_items_for_emit(&items);
        assert_eq!(live.len(), 2);
        assert!(matches!(live[0], OutputItem::TranscriptUserMessage { .. }));
        assert!(matches!(live[1], OutputItem::Text { .. }));
    }

    #[tokio::test]
    async fn process_tail_batch_writes_blob_and_emits_verun_user_message_with_attachment_ref() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let bytes = b"PNGFAKE-bytes-for-test";
        let data_b64 = STANDARD.encode(bytes);

        let items = vec![
            OutputItem::UserAttachment {
                mime: "image/png".into(),
                data_b64: data_b64.clone(),
            },
            OutputItem::TranscriptUserMessage {
                text: "look at this".into(),
                is_meta: false,
            },
        ];

        let lines = build_persist_lines(&pool, dir.path(), partition_tail_batch(&items)).await;
        assert_eq!(lines.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(v["type"], "verun_user_message");
        assert_eq!(v["text"], "look at this");
        let atts = v["attachments"].as_array().unwrap();
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0]["mimeType"], "image/png");
        assert_eq!(atts[0]["size"].as_i64().unwrap(), bytes.len() as i64);
        assert_eq!(atts[0]["name"], "");
        let hash = atts[0]["hash"].as_str().unwrap();
        assert_eq!(hash.len(), 64, "sha256 hex");

        // Bytes are now in the blob store under the expected hash.
        let stored = crate::blob::read_blob_bytes(dir.path(), hash)
            .await
            .unwrap();
        assert_eq!(stored, bytes);
    }

    #[tokio::test]
    async fn process_tail_batch_skips_attachments_with_invalid_base64() {
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let items = vec![
            OutputItem::UserAttachment {
                mime: "image/png".into(),
                data_b64: "not!!base64".into(),
            },
            OutputItem::TranscriptUserMessage {
                text: "still text".into(),
                is_meta: false,
            },
        ];
        let lines = build_persist_lines(&pool, dir.path(), partition_tail_batch(&items)).await;
        assert_eq!(lines.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(v["type"], "verun_user_message");
        assert_eq!(v["text"], "still text");
        // Bad base64 is dropped; text still persists.
        assert!(v["attachments"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn process_tail_batch_emits_verun_items_for_other_segments() {
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let items = vec![
            OutputItem::Text {
                text: "hello".into(),
            },
            OutputItem::ToolStart {
                tool: "Read".into(),
                input: "{}".into(),
                id: None,
            },
        ];
        let lines = build_persist_lines(&pool, dir.path(), partition_tail_batch(&items)).await;
        assert_eq!(lines.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(v["type"], "verun_items");
        let arr = v["items"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["kind"], "text");
        assert_eq!(arr[1]["kind"], "toolStart");
    }

    #[tokio::test]
    async fn process_tail_batch_mixed_batch_yields_two_lines_in_order() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let pool = test_pool().await;
        let dir = tempfile::tempdir().unwrap();
        let png_b64 = STANDARD.encode(b"img");
        let items = vec![
            OutputItem::UserAttachment {
                mime: "image/png".into(),
                data_b64: png_b64,
            },
            OutputItem::TranscriptUserMessage {
                text: "what's this".into(),
                is_meta: false,
            },
            OutputItem::Text {
                text: "an image".into(),
            },
        ];
        let lines = build_persist_lines(&pool, dir.path(), partition_tail_batch(&items)).await;
        assert_eq!(lines.len(), 2);
        let user: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        let other: serde_json::Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(user["type"], "verun_user_message");
        assert_eq!(user["attachments"].as_array().unwrap().len(), 1);
        assert_eq!(other["type"], "verun_items");
        assert_eq!(other["items"][0]["kind"], "text");
    }

    #[tokio::test]
    async fn validate_session_for_terminal_errors_when_task_missing() {
        // Force a session whose task_id does not exist. The DB schema would
        // normally prevent this via FK; we disable FKs on the same connection
        // and insert a session pointing at a non-existent task to exercise the
        // validator's own task-lookup error path.
        let pool = test_pool().await;
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions(id, task_id, name, resume_session_id, status, started_at, ended_at, total_cost, parent_session_id, forked_at_message_uuid, agent_type, model, closed_at) \
             VALUES('s-orphan', 't-missing', NULL, 'r-1', 'idle', 0, NULL, 0.0, NULL, NULL, 'claude', NULL, NULL)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        drop(conn);

        let err = validate_session_for_terminal(&pool, "s-orphan")
            .await
            .unwrap_err();
        assert!(err.contains("Task t-missing not found"), "got: {err}");
    }
}
