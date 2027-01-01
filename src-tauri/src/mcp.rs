#![allow(dead_code)]

//! Verun MCP (Model Context Protocol) server.
//!
//! Exposes a curated subset of Verun's task/session/start-command surface
//! as MCP tools so that agents (Claude Code, etc.) running inside a Verun
//! task can read sibling tasks, spawn new ones, and control per-task dev
//! servers without going through bash.
//!
//! Architecture: this module is the in-process *host* (single source of
//! truth, lives inside the running Verun.app). A thin stdio relay binary
//! (added in a later slice) accepts the JSON-RPC stream from Claude Code
//! over stdio and forwards it to the host over a Unix socket; this module
//! implements `dispatch` which is the entry point either transport hits.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

use crate::db;
use crate::line_reader::LineReader;
use crate::logfile::strip_ansi;

const PROTOCOL_VERSION: &str = "2025-11-25";
const SERVER_NAME: &str = "verun";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const DEFAULT_LIST_LIMIT: i64 = 50;
const MAX_LIST_LIMIT: i64 = 200;

const DEFAULT_TAIL_BYTES: i64 = 16 * 1024;
const MIN_TAIL_BYTES: i64 = 1024;
const MAX_TAIL_BYTES: i64 = 64 * 1024;

// JSON-RPC 2.0 standard error codes.
pub const E_PARSE_ERROR: i32 = -32700;
pub const E_METHOD_NOT_FOUND: i32 = -32601;
pub const E_INVALID_PARAMS: i32 = -32602;
pub const E_INTERNAL: i32 = -32603;

#[derive(Debug, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

/// Per-call context. The transport layer fills in `caller_task_id` from the
/// `VERUN_TASK_ID` env var (stdio relay) or from request metadata so the
/// handler knows which task is "current" for default-scoped queries.
///
/// `actions` carries a sender for side-effect actions (send-message, spawn,
/// app-start/stop) that need access to Tauri-managed runtime state. Tools
/// that only read the DB don't need it; tools that need it return
/// `E_INTERNAL` when it's `None` (set up only in production wiring).
pub struct McpContext {
    pub pool: SqlitePool,
    pub caller_task_id: Option<String>,
    pub actions: Option<mpsc::Sender<McpAction>>,
}

/// Side-effect actions an MCP tool can ask the in-app worker to perform.
/// The reply oneshot carries the worker's response back to the tool handler
/// so the JSON-RPC reply can mirror the success/failure of the underlying
/// Verun command.
#[derive(Debug)]
pub enum McpAction {
    SendUserMessage {
        session_id: String,
        message: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SpawnTask {
        project_id: String,
        base_branch: Option<String>,
        agent_type: String,
        model: Option<String>,
        use_project_folder: bool,
        initial_message: Option<String>,
        reply: oneshot::Sender<Result<SpawnTaskOutcome, String>>,
    },
    TranscribeAudio {
        path: PathBuf,
        language: Option<crate::voice::catalog::Language>,
        reply: oneshot::Sender<Result<TranscribeAudioOutcome, String>>,
    },
    AppStart {
        task_id: String,
        reply: oneshot::Sender<Result<AppStartOutcome, String>>,
    },
    AppStop {
        task_id: String,
        reply: oneshot::Sender<Result<AppStopOutcome, String>>,
    },
    AppRestart {
        task_id: String,
        reply: oneshot::Sender<Result<AppStartOutcome, String>>,
    },
    AppLogs {
        task_id: String,
        tail_bytes: i64,
        raw: bool,
        reply: oneshot::Sender<Result<AppLogsOutcome, String>>,
    },
    AppSendInput {
        task_id: String,
        input: String,
        append_newline: bool,
        reply: oneshot::Sender<Result<AppSendInputOutcome, String>>,
    },
    CreateSession {
        task_id: String,
        agent_type: String,
        model: Option<String>,
        initial_message: Option<String>,
        reply: oneshot::Sender<Result<CreateSessionOutcome, String>>,
    },
    HandoffSession {
        source_session_id: String,
        target_agent_type: String,
        model: Option<String>,
        note: Option<String>,
        reply: oneshot::Sender<Result<HandoffOutcome, String>>,
    },
}

/// Result returned by the worker after a successful `SpawnTask`. Carries
/// just enough metadata for the tool handler to build a useful payload for
/// the calling agent without re-querying the DB.
#[derive(Debug, Clone)]
pub struct SpawnTaskOutcome {
    pub task_id: String,
    pub project_id: String,
    pub project_name: String,
    pub worktree_path: String,
    pub branch: String,
    pub session_id: String,
    pub agent_type: String,
    pub model: Option<String>,
    pub initial_message_delivered: bool,
}

#[derive(Debug, Clone)]
pub struct TranscribeAudioOutcome {
    pub text: String,
    pub path: String,
    pub duration_seconds: f64,
    pub language: String,
}

#[derive(Debug, Clone)]
pub struct AppStartOutcome {
    pub task_id: String,
    pub terminal_id: String,
    pub command: String,
    pub already_running: bool,
}

#[derive(Debug, Clone)]
pub struct AppStopOutcome {
    pub task_id: String,
    pub stopped: bool,
    pub terminal_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AppLogsOutcome {
    pub task_id: String,
    pub terminal_id: Option<String>,
    pub running: bool,
    pub exit_code: Option<u32>,
    pub has_errors: bool,
    pub error_lines: Vec<String>,
    pub output: String,
    pub bytes: i64,
}

#[derive(Debug, Clone)]
pub struct AppSendInputOutcome {
    pub task_id: String,
    pub terminal_id: String,
    pub sent: bool,
    pub bytes: usize,
}

#[derive(Debug, Clone)]
pub struct CreateSessionOutcome {
    pub task_id: String,
    pub session_id: String,
    pub agent_type: String,
    pub model: Option<String>,
    pub initial_message_delivered: bool,
}

#[derive(Debug, Clone)]
pub struct HandoffOutcome {
    pub task_id: String,
    pub session_id: String,
    pub agent_type: String,
    pub included_turns: usize,
    pub omitted_turns: usize,
    pub transcript_path: Option<String>,
    pub delivered: bool,
}

pub async fn dispatch(ctx: &McpContext, req: JsonRpcRequest) -> JsonRpcResponse {
    let id = req.id.clone();
    let result = match req.method.as_str() {
        "initialize" => Ok(initialize_result()),
        "tools/list" => Ok(tools_list_result()),
        "tools/call" => handle_tools_call(ctx, req.params).await,
        "ping" => Ok(json!({})),
        other => Err(JsonRpcError {
            code: E_METHOD_NOT_FOUND,
            message: format!("Unknown method: {other}"),
        }),
    };

    match result {
        Ok(value) => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: Some(value),
            error: None,
        },
        Err(err) => JsonRpcResponse {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(err),
        },
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
    })
}

fn tools_list_result() -> Value {
    json!({
        "tools": [
            tool_schema_list_projects(),
            tool_schema_list_tasks(),
            tool_schema_list_sessions(),
            tool_schema_read_task_output(),
            tool_schema_send_message(),
            tool_schema_create_session(),
            tool_schema_handoff_session(),
            tool_schema_spawn_task(),
            tool_schema_transcribe_audio(),
            tool_schema_app_start(),
            tool_schema_app_stop(),
            tool_schema_app_restart(),
            tool_schema_app_logs(),
            tool_schema_app_send_input(),
        ]
    })
}

fn tool_schema_list_projects() -> Value {
    json!({
        "name": "verun_list_projects",
        "description": "List all projects configured in Verun with their project_id, name, repo_path, base_branch, default_agent_type, and whether each is the caller's current project. Use a returned project_id or name with verun_spawn_task to start a task in a specific project, or with verun_list_tasks to filter tasks by project.",
        "inputSchema": {
            "type": "object",
            "properties": {}
        }
    })
}

fn tool_schema_list_tasks() -> Value {
    json!({
        "name": "verun_list_tasks",
        "description": "List active (non-archived) Verun tasks. By default returns only tasks in the caller's current project so you can discover sibling agents working alongside you. Pass `project` (or `project_id`) to scope to a specific project by ID, name, or repo_path, or set all_projects=true to see every task across every project. Returns up to `limit` items (default 50, max 200) ordered newest first. If `truncated` is true in the response, more results exist - call again with `cursor` set to `next_cursor` to fetch the next page. Use the returned task_id with verun_read_task_output, verun_send_message, or verun_spawn_task.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {
                    "type": "string",
                    "description": "Optional. Filter tasks to a specific project by project_id, project name (case-insensitive), or repo_path. Call verun_list_projects to discover available projects."
                },
                "project_id": {
                    "type": "string",
                    "description": "Optional alias for `project` (accepts project_id, name, or repo_path)."
                },
                "all_projects": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, list tasks across every project. Ignored if `project` or `project_id` is provided."
                },
                "limit": {
                    "type": "integer",
                    "default": 50,
                    "minimum": 1,
                    "maximum": 200
                },
                "cursor": {
                    "type": "string",
                    "description": "Opaque pagination cursor from a previous response's next_cursor. Do not interpret or construct; pass through verbatim."
                }
            }
        }
    })
}

fn tool_schema_transcribe_audio() -> Value {
    let language_codes: Vec<&'static str> = crate::voice::catalog::Language::ALL
        .iter()
        .map(|l| l.code())
        .collect();
    json!({
        "name": "verun_transcribe_audio",
        "description": "Transcribe a local audio (or video-with-audio) file to text using Verun's built-in local Whisper speech-to-text engine (runs on-device, no external API calls). Supports WAV, M4A, MP3, AAC, FLAC, AIFF, CAF, MP4, MOV (and OGG/OPUS/WebM when ffmpeg is installed). Relative paths resolve against the caller task's worktree.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the audio or video file to transcribe (absolute, ~/-prefixed, or relative to the current task's worktree)."
                },
                "language": {
                    "type": "string",
                    "enum": language_codes,
                    "description": "Optional ISO 639-1 language code. Defaults to Verun's configured dictation language."
                }
            },
            "required": ["path"]
        }
    })
}

async fn handle_tools_call(ctx: &McpContext, params: Value) -> Result<Value, JsonRpcError> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "tools/call: missing 'name'".into(),
        })?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let text = match name {
        "verun_list_projects" => tool_list_projects(ctx).await?,
        "verun_list_tasks" => tool_list_tasks(ctx, arguments).await?,
        "verun_list_sessions" => tool_list_sessions(ctx, arguments).await?,
        "verun_read_task_output" => tool_read_task_output(ctx, arguments).await?,
        "verun_send_message" => tool_send_message(ctx, arguments).await?,
        "verun_create_session" => tool_create_session(ctx, arguments).await?,
        "verun_handoff_session" => tool_handoff_session(ctx, arguments).await?,
        "verun_spawn_task" => tool_spawn_task(ctx, arguments).await?,
        "verun_transcribe_audio" => tool_transcribe_audio(ctx, arguments).await?,
        "verun_app_start" => tool_app_start(ctx, arguments).await?,
        "verun_app_stop" => tool_app_stop(ctx, arguments).await?,
        "verun_app_restart" => tool_app_restart(ctx, arguments).await?,
        "verun_app_logs" => tool_app_logs(ctx, arguments).await?,
        "verun_app_send_input" => tool_app_send_input(ctx, arguments).await?,
        other => {
            return Err(JsonRpcError {
                code: E_METHOD_NOT_FOUND,
                message: format!("Unknown tool: {other}"),
            });
        }
    };

    Ok(json!({ "content": [{ "type": "text", "text": text }] }))
}

fn extract_project_selector(args: &Value, tool_name: &str) -> Result<Option<String>, JsonRpcError> {
    let by_project = args
        .get("project")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let by_id = args
        .get("project_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match (by_project, by_id) {
        (Some(a), Some(b)) if a != b => Err(JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!(
                "{tool_name}: received conflicting 'project' ('{a}') and 'project_id' ('{b}'). Pass only one."
            ),
        }),
        (Some(a), _) => Ok(Some(a.to_string())),
        (None, Some(b)) => Ok(Some(b.to_string())),
        (None, None) => Ok(None),
    }
}

/// Resolve a project selector against configured projects by:
/// 1. Exact `id`
/// 2. Exact `repo_path` (ignoring trailing slashes)
/// 3. Unique case-insensitive `name`
async fn resolve_project(pool: &SqlitePool, selector: &str) -> Result<db::Project, JsonRpcError> {
    let trimmed = selector.trim();
    if let Some(exact) = db::get_project(pool, trimmed).await.map_err(internal)? {
        return Ok(exact);
    }

    let projects = db::list_projects(pool).await.map_err(internal)?;
    let norm = trimmed.trim_end_matches('/');
    if let Some(by_path) = projects
        .iter()
        .find(|p| p.repo_path.trim_end_matches('/') == norm)
    {
        return Ok(by_path.clone());
    }

    let name_matches: Vec<&db::Project> = projects
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(trimmed))
        .collect();
    match name_matches.as_slice() {
        [only] => Ok((*only).clone()),
        many if many.len() > 1 => {
            let candidates = many
                .iter()
                .map(|p| format!("'{}' (project_id={}, repo_path={})", p.name, p.id, p.repo_path))
                .collect::<Vec<_>>()
                .join(", ");
            Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Project name '{trimmed}' is ambiguous; matches: {candidates}. Pass an explicit project_id or repo_path."
                ),
            })
        }
        _ => {
            let hint = if projects.is_empty() {
                "No projects are configured in Verun.".to_string()
            } else {
                let sample = projects
                    .iter()
                    .take(10)
                    .map(|p| format!("{} ({})", p.name, p.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("Available projects: {sample}. Call verun_list_projects for full details.")
            };
            Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!("Project '{trimmed}' not found. {hint}"),
            })
        }
    }
}

async fn tool_list_projects(ctx: &McpContext) -> Result<String, JsonRpcError> {
    let current_project_id = match ctx.caller_task_id.as_deref() {
        Some(task_id) => db::get_task(&ctx.pool, task_id)
            .await
            .map_err(internal)?
            .map(|t| t.project_id),
        None => None,
    };

    let projects = db::list_projects(&ctx.pool).await.map_err(internal)?;
    let items: Vec<Value> = projects
        .iter()
        .map(|p| {
            let is_current = current_project_id.as_deref() == Some(p.id.as_str());
            json!({
                "project_id": p.id,
                "name": p.name,
                "repo_path": p.repo_path,
                "base_branch": p.base_branch,
                "default_agent_type": p.default_agent_type,
                "is_current": is_current,
            })
        })
        .collect();

    serde_json::to_string(&json!({ "projects": items })).map_err(internal)
}

async fn tool_list_tasks(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let all_projects = args
        .get("all_projects")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let explicit_project = extract_project_selector(&args, "verun_list_tasks")?;
    let limit = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let cursor: Option<i64> = args
        .get("cursor")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok());

    let project_filter: Option<String> = if let Some(selector) = explicit_project {
        Some(resolve_project(&ctx.pool, &selector).await?.id)
    } else if all_projects {
        None
    } else {
        let task_id = ctx.caller_task_id.as_deref().ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "Cannot resolve caller's project: VERUN_TASK_ID is not set in this MCP session. Pass `project` or all_projects=true to list tasks.".into(),
        })?;
        let task = db::get_task(&ctx.pool, task_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!("Caller task '{task_id}' no longer exists. Pass `project` or all_projects=true to list tasks."),
            })?;
        Some(task.project_id)
    };

    let rows = db::list_active_tasks(&ctx.pool, project_filter.as_deref(), limit + 1, cursor)
        .await
        .map_err(internal)?;

    let truncated = rows.len() as i64 > limit;
    let visible: Vec<&db::ActiveTaskRow> = rows.iter().take(limit as usize).collect();

    let next_cursor = if truncated {
        visible.last().map(|r| r.created_at.to_string())
    } else {
        None
    };

    let items: Vec<Value> = visible
        .iter()
        .map(|r| {
            let display_name = r.task_name.clone().unwrap_or_else(|| r.branch.clone());
            json!({
                "task_id": r.task_id,
                "name": display_name,
                "project": r.project_name,
                "branch": r.branch,
                "agent": r.agent_type,
                "created_at": r.created_at,
            })
        })
        .collect();

    let payload = json!({
        "items": items,
        "next_cursor": next_cursor,
        "truncated": truncated,
    });

    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_list_sessions(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let include_closed = args
        .get("include_closed")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(20)
        .clamp(1, 100) as usize;

    let task_id_owned: String = if let Some(s) = args.get("task_id").and_then(|v| v.as_str()) {
        s.to_string()
    } else {
        ctx.caller_task_id
            .clone()
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: "verun_list_sessions: 'task_id' is required when VERUN_TASK_ID is not set in the MCP session.".into(),
            })?
    };
    let task_id = task_id_owned.as_str();

    let task = db::get_task(&ctx.pool, task_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("Task '{task_id}' not found. Use verun_list_tasks to find valid IDs."),
        })?;

    let mut sessions = db::list_sessions_for_task(&ctx.pool, &task.id)
        .await
        .map_err(internal)?;
    // running/idle first, newest-started first.
    sessions.sort_by(|a, b| b.started_at.cmp(&a.started_at));

    if include_closed {
        let closed = db::list_closed_sessions_for_task(&ctx.pool, &task.id)
            .await
            .map_err(internal)?;
        sessions.extend(closed);
    }

    let truncated = sessions.len() > limit;
    let visible: Vec<&db::Session> = sessions.iter().take(limit).collect();

    let items: Vec<Value> = visible
        .iter()
        .map(|s| {
            json!({
                "session_id": s.id,
                "name": s.name,
                "status": s.status,
                "agent_type": s.agent_type,
                "model": s.model,
                "started_at": s.started_at,
                "ended_at": s.ended_at,
                "closed_at": s.closed_at,
                "total_cost": s.total_cost,
                "parent_session_id": s.parent_session_id,
                "forked_at_message_uuid": s.forked_at_message_uuid,
            })
        })
        .collect();

    let payload = json!({
        "task_id": task.id,
        "items": items,
        "truncated": truncated,
    });

    serde_json::to_string(&payload).map_err(internal)
}

fn tool_schema_list_sessions() -> Value {
    json!({
        "name": "verun_list_sessions",
        "description": "List sessions for a Verun task so you can pick a specific session_id to read from or send to. By default lists the caller's task and only currently-running sessions; pass `task_id` to target a sibling task and `include_closed=true` to also include finished sessions. Returns up to `limit` items (default 20, max 100), running sessions first then closed (newest-first within each group). Use the returned `session_id` with verun_read_task_output or verun_send_message.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Task whose sessions to list. Defaults to the caller's task."
                },
                "include_closed": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, include sessions whose status is 'closed'. Default false (only running/idle/etc)."
                },
                "limit": {
                    "type": "integer",
                    "default": 20,
                    "minimum": 1,
                    "maximum": 100
                }
            }
        }
    })
}

fn tool_schema_read_task_output() -> Value {
    json!({
        "name": "verun_read_task_output",
        "description": "Read the most recent agent output from a sibling Verun task so you can see what another agent is working on or said. Returns the tail of the task's most recent session up to `tail_bytes` (default 16384, max 65536) in chronological order. Each line is the raw recorded output - some are plain agent text, some are JSON-encoded structured events (look for `\"type\":\"verun_items\"` and parse if you need structured access). If `more_available` is true, call again with `cursor` set to `next_cursor` to fetch older lines. Pass `session_id` only if you need a specific session; otherwise the most recent session is used.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Task ID returned by verun_list_tasks."
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional. Specific session to read. Defaults to the task's most recent session."
                },
                "tail_bytes": {
                    "type": "integer",
                    "default": 16384,
                    "minimum": 1024,
                    "maximum": 65536
                },
                "cursor": {
                    "type": "string",
                    "description": "Opaque pagination cursor from a previous response's next_cursor (fetches older lines). Pass through verbatim."
                }
            },
            "required": ["task_id"]
        }
    })
}

async fn tool_read_task_output(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = args
        .get("task_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_read_task_output: 'task_id' is required.".into(),
        })?;

    let task = db::get_task(&ctx.pool, task_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("Task '{task_id}' not found. Use verun_list_tasks to find valid IDs."),
        })?;

    let session = if let Some(session_id) = args.get("session_id").and_then(|v| v.as_str()) {
        let s = db::get_session(&ctx.pool, session_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Session '{session_id}' not found. Use verun_list_sessions with task_id='{}' to discover valid session IDs.",
                    task.id
                ),
            })?;
        if s.task_id != task.id {
            return Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Session '{}' belongs to task '{}', not '{}'. Either pass task_id='{}' or omit session_id to use the latest session in '{}'.",
                    s.id, s.task_id, task.id, s.task_id, task.id
                ),
            });
        }
        s
    } else {
        db::latest_session_for_task(&ctx.pool, task_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Task '{task_id}' has no sessions yet. Call verun_create_session with task_id='{task_id}' to start one."
                ),
            })?
    };

    let tail_bytes = args
        .get("tail_bytes")
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_TAIL_BYTES)
        .clamp(MIN_TAIL_BYTES, MAX_TAIL_BYTES);

    let cursor: Option<i64> = args
        .get("cursor")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse().ok());

    let tail = db::tail_session_output(&ctx.pool, &session.id, tail_bytes, cursor)
        .await
        .map_err(internal)?;

    let display_name = task.name.clone().unwrap_or_else(|| task.branch.clone());

    let payload = json!({
        "task_id": task.id,
        "task_name": display_name,
        "session_id": session.id,
        "agent": session.agent_type,
        "session_status": session.status,
        "lines": tail.lines.iter().map(|l| &l.line).collect::<Vec<_>>(),
        "bytes": tail.bytes,
        "more_available": tail.more_available,
        "next_cursor": tail.next_cursor.map(|c| c.to_string()),
    });

    serde_json::to_string(&payload).map_err(internal)
}

fn tool_schema_send_message() -> Value {
    json!({
        "name": "verun_send_message",
        "description": "Send a user-style message to a sibling Verun task's running agent. The text is delivered as if a human typed it into that task's chat - useful for coordinating with another agent (asking it to do something, sharing context, or following up after reviewing its output via verun_read_task_output). By default the message goes to the task's most recent session; pass `session_id` to target a specific one (must belong to the named task). Returns immediately after queueing; use verun_read_task_output to observe the agent's response.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "ID of the target task. Use verun_list_tasks to discover sibling task IDs."
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional. Target a specific session within the task. Defaults to the latest session."
                },
                "message": {
                    "type": "string",
                    "description": "The message text to deliver. Must be non-empty."
                }
            },
            "required": ["task_id", "message"]
        }
    })
}

async fn tool_send_message(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = args
        .get("task_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_send_message: 'task_id' is required.".into(),
        })?;

    let message = args
        .get("message")
        .and_then(|v| v.as_str())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_send_message: 'message' is required.".into(),
        })?;
    if message.trim().is_empty() {
        return Err(JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_send_message: 'message' must not be empty.".into(),
        });
    }

    let task = db::get_task(&ctx.pool, task_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("Task '{task_id}' not found. Use verun_list_tasks to find valid IDs."),
        })?;

    let session = if let Some(session_id) = args.get("session_id").and_then(|v| v.as_str()) {
        let s = db::get_session(&ctx.pool, session_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Session '{session_id}' not found. Use verun_list_sessions with task_id='{}' to discover valid session IDs.",
                    task.id
                ),
            })?;
        if s.task_id != task.id {
            return Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Session '{}' belongs to task '{}', not '{}'. Either pass task_id='{}' or omit session_id to use the latest session in '{}'.",
                    s.id, s.task_id, task.id, s.task_id, task.id
                ),
            });
        }
        s
    } else {
        db::latest_session_for_task(&ctx.pool, task_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "Task '{task_id}' has no sessions yet. Call verun_create_session with task_id='{task_id}' to start one."
                ),
            })?
    };

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_send_message: server is not configured to perform side-effect actions."
            .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::SendUserMessage {
            session_id: session.id.clone(),
            message: message.to_string(),
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_send_message: action queue closed: {e}"),
        })?;

    let result = reply_rx.await.map_err(|e| JsonRpcError {
        code: E_INTERNAL,
        message: format!("verun_send_message: worker dropped reply: {e}"),
    })?;
    result.map_err(|e| JsonRpcError {
        code: E_INTERNAL,
        message: e,
    })?;

    let display_name = task.name.clone().unwrap_or_else(|| task.branch.clone());

    let payload = json!({
        "task_id": task.id,
        "task_name": display_name,
        "session_id": session.id,
        "delivered": true,
    });
    serde_json::to_string(&payload).map_err(internal)
}

fn tool_schema_spawn_task() -> Value {
    json!({
        "name": "verun_spawn_task",
        "description": "Create a new Verun task with its own git worktree (or directly in the project folder when workspace='project') and first agent session. Can target the caller's current project (default) or any other Verun project by passing `project` (or `project_id`) with a project ID, project name, or repo_path — call verun_list_projects first to discover configured projects. Defaults to the target project's configured default agent and base branch. Pass `initial_message` to bootstrap the agent with a starting prompt. Returns task_id, project_id, project_name, worktree_path, branch, session_id, and agent.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "project": {
                    "type": "string",
                    "description": "Optional. Target project to create the task in — accepts project_id, project name (case-insensitive), or repo_path. Defaults to the caller's current project. Call verun_list_projects to discover valid projects."
                },
                "project_id": {
                    "type": "string",
                    "description": "Optional alias for `project` (accepts project_id, project name, or repo_path)."
                },
                "base_branch": {
                    "type": "string",
                    "description": "Optional. Branch to fork from when workspace='worktree'. Defaults to the target project's configured base branch."
                },
                "workspace": {
                    "type": "string",
                    "enum": ["worktree", "project"],
                    "default": "worktree",
                    "description": "Optional. 'worktree' (default) creates an isolated git worktree and branch; 'project' opens the task directly in the project's repo_path."
                },
                "agent_type": {
                    "type": "string",
                    "enum": crate::agent::AgentKind::names(),
                    "description": "Optional. Agent CLI for the first session. Defaults to the target project's default_agent_type (usually 'claude')."
                },
                "model": {
                    "type": "string",
                    "description": "Optional. Override the model for the first session (e.g. 'sonnet', 'opus', 'gpt-6.3-astra')."
                },
                "initial_message": {
                    "type": "string",
                    "description": "Optional. If provided, this message is delivered to the new agent as soon as it boots. Must be non-empty if set."
                }
            }
        }
    })
}

fn tool_schema_create_session() -> Value {
    json!({
        "name": "verun_create_session",
        "description": "Start a fresh agent session inside an existing Verun task (same worktree, same branch) so you can have a clean conversation thread without losing the task's working state. Use this instead of verun_spawn_task when you want a new chat thread on the same code, not a new task. Defaults to the caller's task and the agent_type of the task's most recent session (falls back to the project's default when there is none). Pass `initial_message` to send a first prompt the moment the session is created. Returns the new session_id and the agent type that was actually used.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Task to attach the new session to. Defaults to the caller's task."
                },
                "agent_type": {
                    "type": "string",
                    "enum": crate::agent::AgentKind::names(),
                    "description": "Optional. Agent runtime for the new session. Defaults to the task's existing agent_type, falling back to the project default."
                },
                "model": {
                    "type": "string",
                    "description": "Optional. Override the model for the new session (e.g. 'sonnet', 'opus', 'gpt-5')."
                },
                "initial_message": {
                    "type": "string",
                    "description": "Optional. Prompt delivered to the agent immediately after the session is created."
                }
            }
        }
    })
}

async fn tool_create_session(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id_owned: String = if let Some(s) = args.get("task_id").and_then(|v| v.as_str()) {
        s.to_string()
    } else {
        ctx.caller_task_id
            .clone()
            .ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: "verun_create_session: 'task_id' is required when VERUN_TASK_ID is not set in the MCP session.".into(),
            })?
    };
    let task_id = task_id_owned.as_str();

    let task = db::get_task(&ctx.pool, task_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("Task '{task_id}' not found. Use verun_list_tasks to find valid IDs."),
        })?;

    // Resolve agent_type: explicit > task's latest session's agent > project default.
    let agent_type = match args.get("agent_type").and_then(|v| v.as_str()) {
        Some(a) => a.to_string(),
        None => match db::latest_session_for_task(&ctx.pool, &task.id)
            .await
            .map_err(internal)?
        {
            Some(s) if !s.agent_type.is_empty() => s.agent_type,
            _ => db::get_project(&ctx.pool, &task.project_id)
                .await
                .map_err(internal)?
                .map(|p| p.default_agent_type)
                .unwrap_or_else(|| "claude".into()),
        },
    };
    if crate::agent::AgentKind::try_parse(&agent_type).is_none() {
        return Err(JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!(
                "verun_create_session: unknown agent_type '{agent_type}'. Valid values: {}.",
                crate::agent::AgentKind::names().join(", ")
            ),
        });
    }

    let model = args
        .get("model")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let initial_message = match args.get("initial_message").and_then(|v| v.as_str()) {
        Some(m) if m.trim().is_empty() => {
            return Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: "verun_create_session: 'initial_message' must not be empty when provided."
                    .into(),
            });
        }
        Some(m) => Some(m.to_string()),
        None => None,
    };

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_create_session: server is not configured to perform side-effect actions."
            .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::CreateSession {
            task_id: task.id.clone(),
            agent_type: agent_type.clone(),
            model: model.clone(),
            initial_message,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_create_session: action queue closed: {e}"),
        })?;

    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_create_session: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "session_id": outcome.session_id,
        "agent": outcome.agent_type,
        "model": outcome.model,
        "initial_message_delivered": outcome.initial_message_delivered,
    });
    serde_json::to_string(&payload).map_err(internal)
}

fn tool_schema_handoff_session() -> Value {
    json!({
        "name": "verun_handoff_session",
        "description": "Hand the current work off to a different agent harness (e.g. from Claude to Codex) inside the same Verun task: same worktree, same branch, files as they are now. Verun starts a new session on the target harness and sends it a handoff prompt built from the source session's conversation and the worktree's git state, plus a file with the full transcript. Use it when another harness is better suited, or you are running out of context. The source session is left as it is; stop working once you hand off, so the two agents don't edit the same files at once. Defaults to the latest session of the caller's task. Returns the new session_id.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "target_agent_type": {
                    "type": "string",
                    "enum": crate::agent::AgentKind::names(),
                    "description": "Harness to hand off to. Must differ from the source session's."
                },
                "session_id": {
                    "type": "string",
                    "description": "Optional. Session to hand off. Defaults to the latest session of the caller's task."
                },
                "model": {
                    "type": "string",
                    "description": "Optional. Model for the new session."
                },
                "note": {
                    "type": "string",
                    "description": "Optional. Extra instructions for the receiving agent, appended to the handoff prompt."
                }
            },
            "required": ["target_agent_type"]
        }
    })
}

/// The first turn of a handoff session: the source agent's note as the
/// message, with the packet attached (as the UI sends it).
fn handoff_first_turn(
    attachment: &crate::task::AttachmentRef,
    packet: &str,
    note: Option<String>,
) -> (String, Vec<crate::task::Attachment>) {
    let message = note.map(|n| n.trim().to_string()).unwrap_or_default();
    let packet = crate::task::Attachment {
        hash: attachment.hash.clone(),
        name: attachment.name.clone(),
        mime_type: attachment.mime_type.clone(),
        data: packet.as_bytes().to_vec(),
        size: attachment.size,
    };
    (message, vec![packet])
}

async fn tool_handoff_session(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let invalid = |message: String| JsonRpcError {
        code: E_INVALID_PARAMS,
        message,
    };
    let target = args
        .get("target_agent_type")
        .and_then(|v| v.as_str())
        .ok_or_else(|| invalid("verun_handoff_session: 'target_agent_type' is required.".into()))?
        .to_string();
    if crate::agent::AgentKind::try_parse(&target).is_none() {
        return Err(invalid(format!(
            "verun_handoff_session: unknown agent_type '{target}'. Valid values: {}.",
            crate::agent::AgentKind::names().join(", ")
        )));
    }

    let source = match args.get("session_id").and_then(|v| v.as_str()) {
        Some(id) => db::get_session(&ctx.pool, id)
            .await
            .map_err(internal)?
            .ok_or_else(|| {
                invalid(format!(
                    "Session '{id}' not found. Use verun_list_sessions to discover valid session IDs."
                ))
            })?,
        None => {
            let task_id = ctx.caller_task_id.as_deref().ok_or_else(|| {
                invalid(
                    "verun_handoff_session: 'session_id' is required when VERUN_TASK_ID is not set in the MCP session."
                        .into(),
                )
            })?;
            db::latest_session_for_task(&ctx.pool, task_id)
                .await
                .map_err(internal)?
                .ok_or_else(|| invalid(format!("Task '{task_id}' has no sessions to hand off.")))?
        }
    };
    if source.agent_type == target {
        return Err(invalid(format!(
            "verun_handoff_session: session '{}' already runs on {target}; hand off to a different harness, or use verun_create_session for a fresh session on the same one.",
            source.id
        )));
    }

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_handoff_session: server is not configured to perform side-effect actions."
            .into(),
    })?;
    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::HandoffSession {
            source_session_id: source.id.clone(),
            target_agent_type: target,
            model: args.get("model").and_then(|v| v.as_str()).map(String::from),
            note: args.get("note").and_then(|v| v.as_str()).map(String::from),
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_handoff_session: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_handoff_session: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "source_session_id": source.id,
        "session_id": outcome.session_id,
        "agent": outcome.agent_type,
        "included_turns": outcome.included_turns,
        "omitted_turns": outcome.omitted_turns,
        "transcript_path": outcome.transcript_path,
        "delivered": outcome.delivered,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_spawn_task(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let project = match extract_project_selector(&args, "verun_spawn_task")? {
        Some(selector) => resolve_project(&ctx.pool, &selector).await?,
        None => {
            let caller = ctx.caller_task_id.as_deref().ok_or_else(|| JsonRpcError {
                code: E_INVALID_PARAMS,
                message: "verun_spawn_task: 'project' (or 'project_id') is required when there is no caller task to infer one from. Call verun_list_projects to list available projects.".into(),
            })?;
            let caller_project_id = db::get_task(&ctx.pool, caller)
                .await
                .map_err(internal)?
                .ok_or_else(|| JsonRpcError {
                    code: E_INVALID_PARAMS,
                    message: format!("verun_spawn_task: caller task '{caller}' not found."),
                })?
                .project_id;
            db::get_project(&ctx.pool, &caller_project_id)
                .await
                .map_err(internal)?
                .ok_or_else(|| JsonRpcError {
                    code: E_INVALID_PARAMS,
                    message: format!("Project '{caller_project_id}' not found. Call verun_list_projects to list available projects."),
                })?
        }
    };

    let use_project_folder = match args.get("workspace").and_then(|v| v.as_str()) {
        None | Some("worktree") => false,
        Some("project") => true,
        Some(other) => {
            return Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: format!(
                    "verun_spawn_task: invalid workspace '{other}'. Valid values: worktree, project."
                ),
            });
        }
    };

    let agent_type = match args.get("agent_type").and_then(|v| v.as_str()) {
        Some(a) => a.to_string(),
        None if !project.default_agent_type.trim().is_empty() => project.default_agent_type.clone(),
        None => "claude".to_string(),
    };
    if crate::agent::AgentKind::try_parse(&agent_type).is_none() {
        return Err(JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!(
                "verun_spawn_task: unknown agent_type '{agent_type}'. Valid values: {}.",
                crate::agent::AgentKind::names().join(", ")
            ),
        });
    }

    let model = args
        .get("model")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    let base_branch = args
        .get("base_branch")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let initial_message = match args.get("initial_message").and_then(|v| v.as_str()) {
        Some(m) if m.trim().is_empty() => {
            return Err(JsonRpcError {
                code: E_INVALID_PARAMS,
                message: "verun_spawn_task: 'initial_message' must not be empty when provided."
                    .into(),
            });
        }
        Some(m) => Some(m.to_string()),
        None => None,
    };

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_spawn_task: server is not configured to perform side-effect actions."
            .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::SpawnTask {
            project_id: project.id.clone(),
            base_branch,
            agent_type,
            model,
            use_project_folder,
            initial_message,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_spawn_task: action queue closed: {e}"),
        })?;

    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_spawn_task: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "project_id": outcome.project_id,
        "project_name": outcome.project_name,
        "worktree_path": outcome.worktree_path,
        "branch": outcome.branch,
        "session_id": outcome.session_id,
        "agent": outcome.agent_type,
        "model": outcome.model,
        "initial_message_delivered": outcome.initial_message_delivered,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_transcribe_audio(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_transcribe_audio: 'path' is required and must not be empty.".into(),
        })?;

    let language = match args
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(code) => {
            let normalized = code.to_ascii_lowercase();
            let parsed =
                crate::voice::catalog::Language::from_code(&normalized).ok_or_else(|| {
                    let valid = crate::voice::catalog::Language::ALL
                        .iter()
                        .map(|l| l.code())
                        .collect::<Vec<_>>()
                        .join(", ");
                    JsonRpcError {
                        code: E_INVALID_PARAMS,
                        message: format!(
                            "verun_transcribe_audio: unknown language '{code}'. Valid ISO 639-1 codes: {valid}."
                        ),
                    }
                })?;
            Some(parsed)
        }
        None => None,
    };

    let base_dir = match ctx.caller_task_id.as_deref() {
        Some(task_id) => db::get_task(&ctx.pool, task_id)
            .await
            .map_err(internal)?
            .map(|t| PathBuf::from(t.worktree_path)),
        None => None,
    };

    let resolved_path = crate::voice::audio_decode::resolve_audio_path(raw_path, base_dir.as_deref())
        .map_err(|msg| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("verun_transcribe_audio: {msg}"),
        })?;

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message:
            "verun_transcribe_audio: server is not configured to perform side-effect actions."
                .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::TranscribeAudio {
            path: resolved_path,
            language,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_transcribe_audio: action queue closed: {e}"),
        })?;

    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_transcribe_audio: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "text": outcome.text,
        "path": outcome.path,
        "duration_seconds": outcome.duration_seconds,
        "language": outcome.language,
    });
    serde_json::to_string(&payload).map_err(internal)
}

fn tool_schema_app_start() -> Value {
    json!({
        "name": "verun_app_start",
        "description": "Start the project's configured start command (the 'Dev Server') for a Verun task in a fresh terminal. Idempotent: if a start command is already running for the task, returns its terminal_id with already_running=true instead of spawning a duplicate. The command runs inside the task's worktree with Verun's per-task env vars (VERUN_PORT_OFFSET, VERUN_TASK_ID, etc.). Use verun_app_logs to read the output and verun_app_stop to kill it.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. The task whose dev server to start. Defaults to the caller's task."
                }
            }
        }
    })
}

fn tool_schema_app_stop() -> Value {
    json!({
        "name": "verun_app_stop",
        "description": "Kill the running start command (Dev Server) for a Verun task, if any. Returns stopped=false (and a null terminal_id) when nothing was running, so the call is safe to make speculatively.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Defaults to the caller's task."
                }
            }
        }
    })
}

fn tool_schema_app_restart() -> Value {
    json!({
        "name": "verun_app_restart",
        "description": "Restart the project's configured start command (Dev Server) for a Verun task. Stops any existing running or exited Dev Server terminal first, then spawns a fresh one.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Defaults to the caller's task."
                }
            }
        }
    })
}

fn tool_schema_app_logs() -> Value {
    json!({
        "name": "verun_app_logs",
        "description": "Read the most recent stdout/stderr from a task's start command (Dev Server), whether still running or recently exited/crashed. Strips ANSI codes by default and returns structured error detection (`has_errors`, `error_lines`, `exit_code`). Returns the last `tail_bytes` of buffered terminal output (default 16 KiB, clamped 1 KiB-64 KiB).",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Defaults to the caller's task."
                },
                "tail_bytes": {
                    "type": "integer",
                    "default": 16384,
                    "minimum": 1024,
                    "maximum": 65536
                },
                "raw": {
                    "type": "boolean",
                    "default": false,
                    "description": "If true, preserve raw ANSI escape codes instead of stripping them."
                }
            }
        }
    })
}

fn tool_schema_app_send_input() -> Value {
    json!({
        "name": "verun_app_send_input",
        "description": "Write input to the stdin of a task's running start command (Dev Server) terminal — e.g. press 'r' to reload Vite, answer an interactive prompt, or send '\\u0003' (Ctrl+C). Fails if no start command is currently running.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "task_id": {
                    "type": "string",
                    "description": "Optional. Defaults to the caller's task."
                },
                "input": {
                    "type": "string",
                    "description": "Text or control sequence to send to the running dev server PTY."
                },
                "append_newline": {
                    "type": "boolean",
                    "default": true,
                    "description": "Append a carriage return ('\\r') after `input`. Set false for raw control keys like '\\u0003'."
                }
            },
            "required": ["input"]
        }
    })
}

async fn resolve_task_id(ctx: &McpContext, args: &Value) -> Result<String, JsonRpcError> {
    let raw = args
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let task_id = match raw {
        Some(t) => t,
        None => ctx.caller_task_id.clone().ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "task_id is required when there is no caller task to infer one from.".into(),
        })?,
    };
    db::get_task(&ctx.pool, &task_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: format!("Task '{task_id}' not found. Use verun_list_tasks to find valid IDs."),
        })?;
    Ok(task_id)
}

async fn tool_app_start(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = resolve_task_id(ctx, &args).await?;

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_app_start: server is not configured to perform side-effect actions.".into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::AppStart {
            task_id,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_start: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_start: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "terminal_id": outcome.terminal_id,
        "command": outcome.command,
        "already_running": outcome.already_running,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_app_stop(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = resolve_task_id(ctx, &args).await?;

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_app_stop: server is not configured to perform side-effect actions.".into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::AppStop {
            task_id,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_stop: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_stop: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "stopped": outcome.stopped,
        "terminal_id": outcome.terminal_id,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_app_restart(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = resolve_task_id(ctx, &args).await?;

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_app_restart: server is not configured to perform side-effect actions."
            .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::AppRestart {
            task_id,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_restart: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_restart: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "terminal_id": outcome.terminal_id,
        "command": outcome.command,
        "restarted": true,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_app_logs(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = resolve_task_id(ctx, &args).await?;
    let tail_bytes = args
        .get("tail_bytes")
        .and_then(|v| v.as_i64())
        .unwrap_or(DEFAULT_TAIL_BYTES)
        .clamp(MIN_TAIL_BYTES, MAX_TAIL_BYTES);
    let raw = args.get("raw").and_then(|v| v.as_bool()).unwrap_or(false);

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_app_logs: server is not configured to perform side-effect actions.".into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::AppLogs {
            task_id,
            tail_bytes,
            raw,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_logs: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_logs: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "terminal_id": outcome.terminal_id,
        "running": outcome.running,
        "exit_code": outcome.exit_code,
        "has_errors": outcome.has_errors,
        "error_lines": outcome.error_lines,
        "output": outcome.output,
        "bytes": outcome.bytes,
    });
    serde_json::to_string(&payload).map_err(internal)
}

async fn tool_app_send_input(ctx: &McpContext, args: Value) -> Result<String, JsonRpcError> {
    let task_id = resolve_task_id(ctx, &args).await?;
    let input = args
        .get("input")
        .and_then(|v| v.as_str())
        .ok_or_else(|| JsonRpcError {
            code: E_INVALID_PARAMS,
            message: "verun_app_send_input: 'input' string is required.".into(),
        })?
        .to_string();
    let append_newline = args
        .get("append_newline")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    let actions = ctx.actions.as_ref().ok_or_else(|| JsonRpcError {
        code: E_INTERNAL,
        message: "verun_app_send_input: server is not configured to perform side-effect actions."
            .into(),
    })?;

    let (reply_tx, reply_rx) = oneshot::channel();
    actions
        .send(McpAction::AppSendInput {
            task_id,
            input,
            append_newline,
            reply: reply_tx,
        })
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_send_input: action queue closed: {e}"),
        })?;
    let outcome = reply_rx
        .await
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: format!("verun_app_send_input: worker dropped reply: {e}"),
        })?
        .map_err(|e| JsonRpcError {
            code: E_INTERNAL,
            message: e,
        })?;

    let payload = json!({
        "task_id": outcome.task_id,
        "terminal_id": outcome.terminal_id,
        "sent": outcome.sent,
        "bytes": outcome.bytes,
    });
    serde_json::to_string(&payload).map_err(internal)
}

fn internal<E: std::fmt::Display>(e: E) -> JsonRpcError {
    JsonRpcError {
        code: E_INTERNAL,
        message: e.to_string(),
    }
}

/// First line on a new connection: identifies which task is calling. The
/// stdio relay reads `VERUN_TASK_ID` from its env and writes this frame on
/// the agent's behalf so the host knows whose project to scope to.
#[derive(Debug, Default, Deserialize)]
struct IdentityFrame {
    #[serde(default)]
    task_id: Option<String>,
}

/// Bind a Unix domain socket at `path` and serve MCP JSON-RPC. Each
/// connection sends one identity frame, then a stream of JSON-RPC requests.
/// Framing is ndjson - one JSON value per line, terminated by `\n`.
///
/// `actions` is an optional sender into the in-app worker that performs
/// side-effecting verbs (send-message, spawn-task, app start/stop). Pass
/// `None` for read-only deployments or when running tests that only
/// exercise the DB-backed read tools.
pub async fn serve_socket(
    pool: SqlitePool,
    path: PathBuf,
    actions: Option<mpsc::Sender<McpAction>>,
) -> std::io::Result<()> {
    // bind() fails if the path already exists; remove a stale socket from a
    // prior crash. The tempdir / app_data_dir already constrains the path.
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    loop {
        match listener.accept().await {
            Ok((stream, _addr)) => {
                let pool = pool.clone();
                let actions = actions.clone();
                tokio::spawn(handle_connection(pool, stream, actions));
            }
            Err(e) => {
                eprintln!("[verun-mcp] accept error: {e}");
            }
        }
    }
}

/// In-app worker that pulls `McpAction`s off the channel and performs them
/// against Verun's Tauri-managed runtime state. Spawned by `lib.rs` once the
/// app's `manage()` calls have landed; the matching sender is plumbed into
/// `serve_socket` via `McpContext::actions`.
pub async fn run_action_worker(app: tauri::AppHandle, mut rx: mpsc::Receiver<McpAction>) {
    while let Some(action) = rx.recv().await {
        match action {
            McpAction::SendUserMessage {
                session_id,
                message,
                reply,
            } => {
                let result = perform_send_user_message(&app, &session_id, &message).await;
                let _ = reply.send(result);
            }
            McpAction::SpawnTask {
                project_id,
                base_branch,
                agent_type,
                model,
                use_project_folder,
                initial_message,
                reply,
            } => {
                let result = perform_spawn_task(
                    &app,
                    project_id,
                    base_branch,
                    agent_type,
                    model,
                    use_project_folder,
                    initial_message,
                )
                .await;
                let _ = reply.send(result);
            }
            McpAction::TranscribeAudio {
                path,
                language,
                reply,
            } => {
                let result = perform_transcribe_audio(&app, path, language).await;
                let _ = reply.send(result);
            }
            McpAction::AppStart { task_id, reply } => {
                let result = perform_app_start(&app, &task_id).await;
                let _ = reply.send(result);
            }
            McpAction::AppStop { task_id, reply } => {
                let result = perform_app_stop(&app, &task_id).await;
                let _ = reply.send(result);
            }
            McpAction::AppRestart { task_id, reply } => {
                let result = perform_app_restart(&app, &task_id).await;
                let _ = reply.send(result);
            }
            McpAction::AppLogs {
                task_id,
                tail_bytes,
                raw,
                reply,
            } => {
                let result = perform_app_logs(&app, &task_id, tail_bytes, raw).await;
                let _ = reply.send(result);
            }
            McpAction::AppSendInput {
                task_id,
                input,
                append_newline,
                reply,
            } => {
                let result = perform_app_send_input(&app, &task_id, &input, append_newline).await;
                let _ = reply.send(result);
            }
            McpAction::CreateSession {
                task_id,
                agent_type,
                model,
                initial_message,
                reply,
            } => {
                let result =
                    perform_create_session(&app, task_id, agent_type, model, initial_message).await;
                let _ = reply.send(result);
            }
            McpAction::HandoffSession {
                source_session_id,
                target_agent_type,
                model,
                note,
                reply,
            } => {
                let result = perform_handoff_session(
                    &app,
                    &source_session_id,
                    &target_agent_type,
                    model,
                    note,
                )
                .await;
                let _ = reply.send(result);
            }
        }
    }
}

async fn perform_send_user_message(
    app: &tauri::AppHandle,
    session_id: &str,
    message: &str,
) -> Result<(), String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let db_tx = app.state::<crate::db::DbWriteTx>();
    let active = app.state::<crate::task::ActiveMap>();
    let pending = app.state::<crate::task::PendingApprovals>();
    let pending_meta = app.state::<crate::task::PendingApprovalMeta>();
    let pending_ctrl = app.state::<crate::task::PendingControlResponses>();

    let session = db::get_session(pool.inner(), session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;
    let task = db::get_task(pool.inner(), &session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", session.task_id))?;

    let (trust_result, repo_result) = tokio::join!(
        db::get_trust_level(pool.inner(), &session.task_id),
        db::get_repo_path_for_task(pool.inner(), &session.task_id),
    );
    let trust_level = crate::policy::TrustLevel::from_str(&trust_result?);
    let repo_path = repo_result?;

    crate::task::send_message(
        app.clone(),
        db_tx.inner(),
        active.inner().clone(),
        pending.inner().clone(),
        pending_meta.inner().clone(),
        pending_ctrl.inner().clone(),
        crate::task::SendMessageParams {
            session_id: session.id.clone(),
            task_id: session.task_id.clone(),
            project_id: task.project_id,
            worktree_path: task.worktree_path,
            repo_path,
            port_offset: task.port_offset,
            trust_level,
            message: message.to_string(),
            resume_session_id: session.resume_session_id,
            attachments: Vec::new(),
            model: None,
            plan_mode: false,
            thinking_mode: false,
            fast_mode: false,
            task_name: task.name,
            agent_type: session.agent_type,
            account_id: session.account_id,
            external: true,
            wakeup_reason: None,
        },
    )
    .await
}

/// The first message of a session that was just created over MCP.
///
/// Built from the in-memory `Task` and `Session` that `create_task` /
/// `create_session` returned, never from the DB: their rows may still be
/// queued on the async writer, so `db::get_session` could miss them. The
/// session's account comes along so the spawn uses it. The trust level is
/// Normal, what a task without a trust row gets; a caller whose task may have
/// another one sets it on the result.
fn send_params_for_new_session(
    task: &db::Task,
    session: &db::Session,
    repo_path: String,
    message: String,
) -> crate::task::SendMessageParams {
    crate::task::SendMessageParams {
        session_id: session.id.clone(),
        task_id: task.id.clone(),
        project_id: task.project_id.clone(),
        worktree_path: task.worktree_path.clone(),
        repo_path,
        port_offset: task.port_offset,
        trust_level: crate::policy::TrustLevel::Normal,
        message,
        resume_session_id: None,
        attachments: Vec::new(),
        model: session.model.clone(),
        plan_mode: false,
        thinking_mode: false,
        fast_mode: false,
        task_name: task.name.clone(),
        agent_type: session.agent_type.clone(),
        account_id: session.account_id.clone(),
        external: true,
        wakeup_reason: None,
    }
}

async fn perform_spawn_task(
    app: &tauri::AppHandle,
    project_id: String,
    base_branch: Option<String>,
    agent_type: String,
    model: Option<String>,
    use_project_folder: bool,
    initial_message: Option<String>,
) -> Result<SpawnTaskOutcome, String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let db_tx = app.state::<crate::db::DbWriteTx>();
    let pty_map = app.state::<crate::pty::ActivePtyMap>();
    let hook_pty_map = app.state::<crate::task::HookPtyMap>();
    let setup_in_progress = app.state::<crate::task::SetupInProgress>();

    let project = db::get_project(pool.inner(), &project_id)
        .await?
        .ok_or_else(|| format!("Project {project_id} not found"))?;
    // MCP callers don't pick an account: the first session takes the
    // project's account for its harness. Resolved before the worktree exists.
    let account_id = crate::accounts::service::resolve_new_session_account(
        pool.inner(),
        &project_id,
        &agent_type,
        None,
    )
    .await
    .map_err(|e| e.to_ipc())?;
    let port_offset = db::next_port_offset(pool.inner(), &project_id).await?;
    let branch = base_branch.unwrap_or(project.base_branch);
    let project_name = project.name.clone();
    // Hold on to the project's repo_path for the optional initial_message
    // path below - looking it up via `db::get_repo_path_for_task` would
    // race the InsertTask write that's still draining through the queue.
    let repo_path = project.repo_path.clone();
    let directory = if use_project_folder {
        Some(project.repo_path.clone())
    } else {
        None
    };

    let (task, mut session) = crate::task::create_task(
        app,
        db_tx.inner(),
        pty_map.inner(),
        hook_pty_map.inner(),
        setup_in_progress.inner(),
        crate::task::CreateTaskParams {
            directory,
            project_id: project_id.clone(),
            repo_path: project.repo_path,
            base_branch: branch,
            setup_hook: project.setup_hook,
            port_offset,
            from_task_window: false,
            agent_type: agent_type.clone(),
            account_id,
            source_window: String::new(),
        },
    )
    .await?;

    if let Some(ref m) = model {
        session.model = Some(m.clone());
        let _ = db_tx
            .send(db::DbWrite::UpdateSessionModel {
                id: session.id.clone(),
                model: Some(m.clone()),
            })
            .await;
    }

    let mut delivered = false;
    if let Some(msg) = initial_message {
        // Build the SendMessageParams from the in-memory task/session that
        // create_task just returned. Going through perform_send_user_message
        // would `db::get_session` / `db::get_repo_path_for_task` against rows
        // still queued on the async DB writer and fail with "no project found
        // for task". A fresh task has no trust_level row, so the seam's default
        // (Normal) matches what get_trust_level would return anyway.
        let active = app.state::<crate::task::ActiveMap>();
        let pending = app.state::<crate::task::PendingApprovals>();
        let pending_meta = app.state::<crate::task::PendingApprovalMeta>();
        let pending_ctrl = app.state::<crate::task::PendingControlResponses>();
        let result = crate::task::send_message(
            app.clone(),
            db_tx.inner(),
            active.inner().clone(),
            pending.inner().clone(),
            pending_meta.inner().clone(),
            pending_ctrl.inner().clone(),
            send_params_for_new_session(&task, &session, repo_path, msg),
        )
        .await;
        match result {
            Ok(()) => delivered = true,
            Err(e) => eprintln!("[verun-mcp] spawn_task: initial_message failed: {e}"),
        }
    }

    Ok(SpawnTaskOutcome {
        task_id: task.id,
        project_id,
        project_name,
        worktree_path: task.worktree_path,
        branch: task.branch,
        session_id: session.id,
        agent_type,
        model,
        initial_message_delivered: delivered,
    })
}

async fn perform_transcribe_audio(
    app: &tauri::AppHandle,
    path: PathBuf,
    language: Option<crate::voice::catalog::Language>,
) -> Result<TranscribeAudioOutcome, String> {
    use tauri::Manager;

    let voice = app
        .try_state::<crate::voice::runtime::VoiceService>()
        .ok_or_else(|| {
            "Local voice transcription is not supported on this device (requires Apple Silicon macOS)."
                .to_string()
        })?;
    let effective_lang = language
        .or_else(|| voice.language())
        .unwrap_or(crate::voice::catalog::Language::En);

    let samples = crate::voice::audio_decode::decode_audio_file_to_16k_f32(&path).await?;
    let duration_seconds = ((samples.len() as f64 / 16_000.0) * 100.0).round() / 100.0;

    let text = voice
        .transcribe_samples(samples, language)
        .await
        .map_err(|e| match e.as_str() {
            "voice_unsupported" => {
                "Local voice transcription is not supported on this device (requires Apple Silicon macOS)."
                    .to_string()
            }
            "voice_model_not_installed" => {
                "Whisper model is not installed. Enable Dictation in Verun Settings to download the local Whisper model."
                    .to_string()
            }
            _ => e,
        })?;

    Ok(TranscribeAudioOutcome {
        text,
        path: path.to_string_lossy().into_owned(),
        duration_seconds,
        language: effective_lang.code().to_string(),
    })
}

async fn perform_app_start(
    app: &tauri::AppHandle,
    task_id: &str,
) -> Result<AppStartOutcome, String> {
    use tauri::{Emitter, Manager};

    let pool = app.state::<SqlitePool>();
    let pty_map = app.state::<crate::pty::ActivePtyMap>();

    let task = db::get_task(pool.inner(), task_id)
        .await?
        .ok_or_else(|| format!("Task '{task_id}' not found."))?;
    let project = db::get_project(pool.inner(), &task.project_id)
        .await?
        .ok_or_else(|| format!("Project '{}' not found.", task.project_id))?;

    let command = project.start_command.trim().to_string();
    if command.is_empty() {
        return Err(format!(
            "Project '{}' has no start command configured. Set one in Project Settings -> Start Command.",
            task.project_id
        ));
    }

    if let Some((existing_id, running)) = find_start_command_pty(pty_map.inner(), task_id) {
        if running {
            return Ok(AppStartOutcome {
                task_id: task.id,
                terminal_id: existing_id,
                command,
                already_running: true,
            });
        }
        // Previous start command exited/crashed: close its stale PTY before spawning fresh.
        let map_close = pty_map.inner().clone();
        let tid = existing_id.clone();
        let _ = tokio::task::spawn_blocking(move || crate::pty::close_pty(&map_close, &tid)).await;
        let _ = app.emit(
            "pty-closed",
            json!({ "terminalId": existing_id, "taskId": task.id }),
        );
    }

    let repo_path = db::get_repo_path_for_task(pool.inner(), task_id).await?;
    // The dev server runs on the project's accounts, like the task's shells.
    let project_env = crate::task::project_account_env(app, &task.project_id).await?;
    let env = crate::worktree::task_env(task.port_offset, &repo_path, project_env);
    let map = pty_map.inner().clone();
    let app_handle = app.clone();
    let worktree_path = task.worktree_path.clone();
    let task_id_owned = task.id.clone();
    let cmd_for_spawn = command.clone();
    let result = tokio::task::spawn_blocking(move || {
        crate::pty::spawn_pty(
            app_handle,
            map,
            task_id_owned,
            worktree_path,
            24,
            120,
            Some(cmd_for_spawn),
            env,
            true,
            Some("Dev Server".into()),
            true,
            None,
        )
    })
    .await
    .map_err(|e| format!("Join error: {e}"))??;

    let _ = app.emit(
        "pty-spawned",
        json!({
            "terminalId": result.terminal_id,
            "taskId": task.id,
            "name": result.shell_name,
            "isStartCommand": true,
        }),
    );

    Ok(AppStartOutcome {
        task_id: task.id,
        terminal_id: result.terminal_id,
        command,
        already_running: false,
    })
}

async fn perform_app_stop(app: &tauri::AppHandle, task_id: &str) -> Result<AppStopOutcome, String> {
    use tauri::{Emitter, Manager};

    let pool = app.state::<SqlitePool>();
    let pty_map = app.state::<crate::pty::ActivePtyMap>();

    db::get_task(pool.inner(), task_id)
        .await?
        .ok_or_else(|| format!("Task '{task_id}' not found."))?;

    let terminal_id = match find_start_command_pty(pty_map.inner(), task_id) {
        Some((id, _)) => id,
        None => {
            return Ok(AppStopOutcome {
                task_id: task_id.to_string(),
                stopped: false,
                terminal_id: None,
            });
        }
    };

    let map = pty_map.inner().clone();
    let tid = terminal_id.clone();
    tokio::task::spawn_blocking(move || crate::pty::close_pty(&map, &tid))
        .await
        .map_err(|e| format!("Join error: {e}"))??;

    let _ = app.emit(
        "pty-closed",
        json!({ "terminalId": terminal_id, "taskId": task_id }),
    );

    Ok(AppStopOutcome {
        task_id: task_id.to_string(),
        stopped: true,
        terminal_id: Some(terminal_id),
    })
}

async fn perform_app_restart(
    app: &tauri::AppHandle,
    task_id: &str,
) -> Result<AppStartOutcome, String> {
    let _ = perform_app_stop(app, task_id).await?;
    perform_app_start(app, task_id).await
}

async fn perform_app_send_input(
    app: &tauri::AppHandle,
    task_id: &str,
    input: &str,
    append_newline: bool,
) -> Result<AppSendInputOutcome, String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let pty_map = app.state::<crate::pty::ActivePtyMap>();

    db::get_task(pool.inner(), task_id)
        .await?
        .ok_or_else(|| format!("Task '{task_id}' not found."))?;

    let terminal_id = match find_start_command_pty(pty_map.inner(), task_id) {
        Some((id, true)) => id,
        Some((_, false)) => {
            return Err("Start command has already exited; call verun_app_start or verun_app_restart first.".into());
        }
        None => {
            return Err("No start command is running for this task; call verun_app_start first.".into());
        }
    };

    let mut payload = input.to_string();
    if append_newline {
        payload.push('\r');
    }
    let bytes = payload.len();
    crate::pty::write_pty(pty_map.inner(), &terminal_id, payload.as_bytes())?;

    Ok(AppSendInputOutcome {
        task_id: task_id.to_string(),
        terminal_id,
        sent: true,
        bytes,
    })
}

/// Send the first message of a session just created over MCP, as an
/// external turn with the task's trust level.
async fn deliver_first_message(
    app: &tauri::AppHandle,
    task: &crate::db::Task,
    session: &crate::db::Session,
    message: String,
    attachments: Vec<crate::task::Attachment>,
) -> Result<(), String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let db_tx = app.state::<crate::db::DbWriteTx>();
    let active = app.state::<crate::task::ActiveMap>();
    let pending = app.state::<crate::task::PendingApprovals>();
    let pending_meta = app.state::<crate::task::PendingApprovalMeta>();
    let pending_ctrl = app.state::<crate::task::PendingControlResponses>();
    // The task already exists, so unlike a fresh one its trust level may
    // not be the default.
    let trust_level =
        crate::policy::TrustLevel::from_str(&db::get_trust_level(pool.inner(), &task.id).await?);
    let repo_path = db::get_repo_path_for_task(pool.inner(), &task.id).await?;
    crate::task::send_message(
        app.clone(),
        db_tx.inner(),
        active.inner().clone(),
        pending.inner().clone(),
        pending_meta.inner().clone(),
        pending_ctrl.inner().clone(),
        crate::task::SendMessageParams {
            trust_level,
            attachments,
            ..send_params_for_new_session(task, session, repo_path, message)
        },
    )
    .await
}

async fn perform_handoff_session(
    app: &tauri::AppHandle,
    source_session_id: &str,
    target_agent_type: &str,
    model: Option<String>,
    note: Option<String>,
) -> Result<HandoffOutcome, String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let db_tx = app.state::<crate::db::DbWriteTx>();
    // MCP callers don't pick an account: the project's for the target harness.
    let handoff = crate::handoff::create_session_handoff(
        app,
        pool.inner(),
        db_tx.inner(),
        source_session_id,
        target_agent_type,
        model,
        None,
    )
    .await?;
    let task = db::get_task(pool.inner(), &handoff.session.task_id)
        .await?
        .ok_or_else(|| format!("Task '{}' not found.", handoff.session.task_id))?;
    let (message, attachments) = handoff_first_turn(&handoff.attachment, &handoff.packet, note);
    let delivered = match deliver_first_message(app, &task, &handoff.session, message, attachments)
        .await
    {
        Ok(()) => true,
        Err(e) => {
            eprintln!("[verun-mcp] handoff_session: first message failed: {e}");
            false
        }
    };
    Ok(HandoffOutcome {
        task_id: task.id,
        session_id: handoff.session.id,
        agent_type: handoff.session.agent_type,
        included_turns: handoff.included_turns,
        omitted_turns: handoff.omitted_turns,
        transcript_path: handoff.transcript_path,
        delivered,
    })
}

async fn perform_create_session(
    app: &tauri::AppHandle,
    task_id: String,
    agent_type: String,
    model: Option<String>,
    initial_message: Option<String>,
) -> Result<CreateSessionOutcome, String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let db_tx = app.state::<crate::db::DbWriteTx>();

    let task = db::get_task(pool.inner(), &task_id)
        .await?
        .ok_or_else(|| format!("Task '{task_id}' not found."))?;

    // MCP callers don't pick an account: the new session takes the task's
    // project's account for its harness.
    let account_id = crate::accounts::service::resolve_new_session_account(
        pool.inner(),
        &task.project_id,
        &agent_type,
        None,
    )
    .await
    .map_err(|e| e.to_ipc())?;

    let session = crate::task::create_session(
        app,
        db_tx.inner(),
        task.id.clone(),
        agent_type.clone(),
        model.clone(),
        account_id,
    )
    .await?;

    let mut delivered = false;
    if let Some(msg) = initial_message {
        match deliver_first_message(app, &task, &session, msg, Vec::new()).await {
            Ok(()) => delivered = true,
            Err(e) => eprintln!("[verun-mcp] create_session: initial_message failed: {e}"),
        }
    }

    Ok(CreateSessionOutcome {
        task_id: task.id,
        session_id: session.id,
        agent_type,
        model,
        initial_message_delivered: delivered,
    })
}

async fn perform_app_logs(
    app: &tauri::AppHandle,
    task_id: &str,
    tail_bytes: i64,
    raw: bool,
) -> Result<AppLogsOutcome, String> {
    use tauri::Manager;

    let pool = app.state::<SqlitePool>();
    let pty_map = app.state::<crate::pty::ActivePtyMap>();

    db::get_task(pool.inner(), task_id)
        .await?
        .ok_or_else(|| format!("Task '{task_id}' not found."))?;

    let found = find_start_command_pty(pty_map.inner(), task_id).and_then(|(tid, running)| {
        pty_map.get(&tid).map(|entry| {
            let (buf, _) = entry.value().output.snapshot();
            let exit_code = entry.value().output.exit_status().flatten();
            (tid, running, exit_code, buf)
        })
    });

    match found {
        Some((terminal_id, running, exit_code, buf)) => Ok(analyze_app_logs(
            task_id,
            Some(terminal_id),
            running,
            exit_code,
            &buf,
            tail_bytes,
            raw,
        )),
        None => Ok(AppLogsOutcome {
            task_id: task_id.to_string(),
            terminal_id: None,
            running: false,
            exit_code: None,
            has_errors: false,
            error_lines: Vec::new(),
            output: String::new(),
            bytes: 0,
        }),
    }
}

/// Extract recent lines that look like build, runtime, or process errors from
/// ANSI-stripped terminal output. Returns up to `max` lines in chronological order.
fn extract_error_lines(clean: &str, max: usize) -> Vec<String> {
    const PATTERNS: &[&str] = &[
        "error:",
        "error[",
        "err!",
        "fatal:",
        "failed to compile",
        "syntaxerror",
        "typeerror",
        "referenceerror",
        "rangeerror",
        "uncaught ",
        "unhandled ",
        "panicked at",
        "eaddrinuse",
        "enoent",
        "eacces",
        "module not found",
        "cannot find module",
        "traceback (most recent call last)",
        "segmentation fault",
        "exited with code ",
    ];

    let mut matched: Vec<String> = Vec::new();
    let mut last: Option<&str> = None;
    for raw_line in clean.lines().rev() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let is_err = PATTERNS.iter().any(|p| lower.contains(p));
        if !is_err {
            continue;
        }
        if last == Some(line) {
            continue;
        }
        last = Some(line);
        matched.push(line.to_string());
        if matched.len() >= max {
            break;
        }
    }
    matched.reverse();
    matched
}

fn analyze_app_logs(
    task_id: &str,
    terminal_id: Option<String>,
    running: bool,
    exit_code: Option<u32>,
    buf: &str,
    tail_bytes: i64,
    raw: bool,
) -> AppLogsOutcome {
    let take = (tail_bytes as usize).min(buf.len());
    let start = buf.len().saturating_sub(take);
    let sliced = if let Some(slice_start) = nearest_char_boundary(buf, start) {
        &buf[slice_start..]
    } else {
        buf
    };
    let clean = strip_ansi(sliced);
    let error_lines = extract_error_lines(&clean, 25);
    let has_errors = !error_lines.is_empty() || exit_code.is_some_and(|c| c != 0);
    let output = if raw { sliced.to_string() } else { clean };
    let bytes = output.len() as i64;

    AppLogsOutcome {
        task_id: task_id.to_string(),
        terminal_id,
        running,
        exit_code,
        has_errors,
        error_lines,
        output,
        bytes,
    }
}

/// Walk forward from `from` until we land on a UTF-8 char boundary so the
/// returned slice is valid str. Returns None only if `from` exceeds the
/// string length (caller passes a saturating sub so this shouldn't happen).
fn nearest_char_boundary(s: &str, from: usize) -> Option<usize> {
    if from > s.len() {
        return None;
    }
    let mut i = from;
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    Some(i)
}

/// Locate the start-command PTY for `task_id`, preferring a live (running)
/// instance over an already-exited one. Returns `(terminal_id, is_running)`.
fn find_start_command_pty(map: &crate::pty::ActivePtyMap, task_id: &str) -> Option<(String, bool)> {
    let mut exited: Option<String> = None;
    for entry in map.iter() {
        let h = entry.value();
        if h.task_id == task_id && h.is_start_command {
            if !h.output.has_exited() {
                return Some((entry.key().clone(), true));
            }
            if exited.is_none() {
                exited = Some(entry.key().clone());
            }
        }
    }
    exited.map(|id| (id, false))
}

/// Path to the per-task verun MCP config file: `<app_data>/mcp-configs/<task-id>.json`.
/// Living under the app data dir keeps the project worktree clean — the
/// project's `.mcp.json` is never read or written. Claude Code picks this
/// file up via `--mcp-config <path>`.
pub fn verun_mcp_config_path(app_data_dir: &Path, task_id: &str) -> PathBuf {
    app_data_dir
        .join("mcp-configs")
        .join(format!("{task_id}.json"))
}

/// Write the per-task verun MCP config file containing only the `verun`
/// server entry, pointing Claude Code at our relay binary with the task's
/// socket path baked in. The file is replaced on each call (no merge).
pub fn write_verun_mcp_config(
    app_data_dir: &Path,
    task_id: &str,
    socket_path: &Path,
    relay_binary: &Path,
) -> std::io::Result<()> {
    let path = verun_mcp_config_path(app_data_dir, task_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let root = json!({
        "mcpServers": {
            "verun": {
                "command": relay_binary.to_string_lossy(),
                "args": [],
                "env": {
                    "VERUN_TASK_ID": task_id,
                    "VERUN_MCP_SOCKET": socket_path.to_string_lossy(),
                }
            }
        }
    });
    let mut pretty = serde_json::to_string_pretty(&root).map_err(std::io::Error::other)?;
    pretty.push('\n');
    std::fs::write(&path, pretty)?;
    Ok(())
}

/// Add `verun` to `.claude/settings.local.json::enabledMcpjsonServers` so
/// Claude Code auto-trusts it. Project-scope `.mcp.json` servers default
/// to untrusted; pre-approving here lets new tasks "just work" without a
/// per-task user gesture. Merges into an existing settings file (and
/// recovers gracefully from garbage).
pub fn pre_approve_verun_in_claude_settings(worktree_path: &Path) -> std::io::Result<()> {
    let dir = worktree_path.join(".claude");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("settings.local.json");

    let mut root: Value = if path.exists() {
        match std::fs::read_to_string(&path) {
            Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| json!({})),
            Err(_) => json!({}),
        }
    } else {
        json!({})
    };
    if !root.is_object() {
        root = json!({});
    }
    let obj = root.as_object_mut().expect("root is object");

    let entry = obj
        .entry("enabledMcpjsonServers".to_string())
        .or_insert_with(|| json!([]));
    if !entry.is_array() {
        *entry = json!([]);
    }
    let arr = entry.as_array_mut().expect("entry is array");
    if !arr.iter().any(|v| v.as_str() == Some("verun")) {
        arr.push(json!("verun"));
    }

    // Auto-approve the read-only and worktree-scoped lifecycle tools so sibling
    // agents don't have to prompt for them on every call. Mutating tools
    // (verun_send_message, verun_create_task) stay gated.
    let perms = obj
        .entry("permissions".to_string())
        .or_insert_with(|| json!({}));
    if !perms.is_object() {
        *perms = json!({});
    }
    let perms_obj = perms.as_object_mut().expect("permissions is object");
    let allow = perms_obj
        .entry("allow".to_string())
        .or_insert_with(|| json!([]));
    if !allow.is_array() {
        *allow = json!([]);
    }
    let allow_arr = allow.as_array_mut().expect("allow is array");
    for tool in SAFE_AUTO_APPROVED_TOOLS {
        let pattern = format!("mcp__verun__{tool}");
        if !allow_arr.iter().any(|v| v.as_str() == Some(&pattern)) {
            allow_arr.push(json!(pattern));
        }
    }

    let mut pretty = serde_json::to_string_pretty(&root).map_err(std::io::Error::other)?;
    pretty.push('\n');
    std::fs::write(&path, pretty)
}

/// Tools we pre-approve in `.claude/settings.local.json::permissions.allow`.
/// Read-only inspection (`verun_app_logs`, `verun_list_tasks`) and lifecycle
/// for the dev server inside the task's own worktree (`verun_app_*`) are
/// reversible and contained. `verun_send_message` and `verun_create_task`
/// have larger blast radius (token spend, new worktrees, setup hooks) and
/// stay gated behind the per-call approval prompt.
const SAFE_AUTO_APPROVED_TOOLS: &[&str] = &[
    "verun_app_logs",
    "verun_list_projects",
    "verun_list_tasks",
    "verun_list_sessions",
    "verun_transcribe_audio",
    "verun_app_start",
    "verun_app_stop",
    "verun_app_restart",
    "verun_app_send_input",
];

/// Canonical Unix socket path for the in-app MCP host. macOS caps
/// `sockaddr_un.sun_path` at 104 bytes, so the obvious choice
/// (`<app_data>/mcp.sock`) blows past the limit on the default install
/// (`~/Library/Application Support/com.softwaresavants.verun.dev.<branch>/`
/// alone is ~98 chars). Hash the app data dir, drop the result in
/// `$TMPDIR`, and pass that through `VERUN_MCP_SOCKET` so the host and
/// relay agree without depending on the long path.
pub fn socket_path(app_data_dir: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(app_data_dir.to_string_lossy().as_bytes());
    let short = format!("{hash:x}");
    std::env::temp_dir().join(format!("verun-{}.sock", &short[..12]))
}

/// Resolve the relay binary path: sibling of the running executable. In
/// dev that's `target/debug/verun-mcp-relay`; in the bundled .app it's
/// `Contents/MacOS/verun-mcp-relay` (must be packaged alongside). On
/// Windows we look for `verun-mcp-relay.exe`.
pub fn relay_binary_path() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| std::io::Error::other("current_exe has no parent"))?;
    let name = if cfg!(windows) {
        "verun-mcp-relay.exe"
    } else {
        "verun-mcp-relay"
    };
    Ok(dir.join(name))
}

async fn connect_and_identify(
    socket_path: &Path,
    identity_frame: &[u8],
) -> std::io::Result<UnixStream> {
    let mut stream = UnixStream::connect(socket_path).await?;
    stream.write_all(identity_frame).await?;
    stream.flush().await?;
    Ok(stream)
}

async fn reconnect_and_identify(
    socket_path: &Path,
    identity_frame: &[u8],
    max_wait: std::time::Duration,
) -> std::io::Result<UnixStream> {
    let deadline = tokio::time::Instant::now() + max_wait;
    loop {
        match connect_and_identify(socket_path, identity_frame).await {
            Ok(s) => return Ok(s),
            Err(e) => {
                if tokio::time::Instant::now() >= deadline {
                    return Err(e);
                }
                tokio::time::sleep(std::time::Duration::from_millis(75)).await;
            }
        }
    }
}

fn jsonrpc_id(line: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(line.trim())
        .ok()
        .and_then(|v| v.get("id").cloned())
        .filter(|id| !id.is_null())
}

/// stdio<->Unix-socket relay launched per Claude Code session.
/// Connects to `socket_path`, writes the identity frame derived from
/// `task_id`, then bidirectionally pipes ndjson between the caller's
/// `stdin`/`stdout` and the host.
///
/// Resilient across Verun live-update restarts: if the host closes its socket
/// while the caller's `stdin` is still open, the relay retries connecting to
/// the same deterministic `socket_path` for up to 15s, re-sends the identity
/// frame, and replays any unanswered in-flight JSON-RPC requests.
pub async fn run_relay<R, W>(
    socket_path: PathBuf,
    task_id: Option<String>,
    stdin: R,
    mut stdout: W,
) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let identity = json!({ "task_id": task_id });
    let mut identity_frame = serde_json::to_vec(&identity).map_err(std::io::Error::other)?;
    identity_frame.push(b'\n');

    let stream = connect_and_identify(&socket_path, &identity_frame).await?;
    let (sock_rx, mut sock_tx) = stream.into_split();
    let mut sock_reader = LineReader::new(sock_rx);
    let mut stdin_reader = LineReader::new(stdin);

    let mut stdin_eof = false;
    // Requests sent to host that have not yet received a matching response id.
    let mut in_flight: Vec<(Option<serde_json::Value>, String)> = Vec::new();

    loop {
        if stdin_eof {
            // Stdin closed: drain any remaining responses from the host.
            match sock_reader.next_line().await {
                Ok(None) | Err(_) => return Ok(()),
                Ok(Some(line)) => {
                    stdout.write_all(&line).await?;
                    stdout.flush().await?;
                }
            }
            continue;
        }

        tokio::select! {
            res = stdin_reader.next_line() => {
                match res? {
                    None => {
                        stdin_eof = true;
                        let _ = sock_tx.shutdown().await;
                    }
                    Some(line) => {
                        let line = String::from_utf8_lossy(&line).into_owned();
                        let id = jsonrpc_id(&line);
                        if id.is_some() && in_flight.len() < 64 {
                            in_flight.push((id.clone(), line.clone()));
                        }
                        if sock_tx.write_all(line.as_bytes()).await.is_err()
                            || sock_tx.flush().await.is_err()
                        {
                            // Host dropped while writing — reconnect and replay in-flight.
                            let new_stream = reconnect_and_identify(
                                &socket_path,
                                &identity_frame,
                                std::time::Duration::from_secs(15),
                            )
                            .await?;
                            let (new_rx, new_tx) = new_stream.into_split();
                            sock_reader = LineReader::new(new_rx);
                            sock_tx = new_tx;
                            if id.is_none() {
                                // Notification/untracked line: write it once on new stream.
                                sock_tx.write_all(line.as_bytes()).await?;
                            }
                            for (_, req_line) in &in_flight {
                                sock_tx.write_all(req_line.as_bytes()).await?;
                            }
                            sock_tx.flush().await?;
                        }
                    }
                }
            }
            res = sock_reader.next_line() => {
                match res {
                    Ok(None) | Err(_) => {
                        // Host exited (e.g. Verun restarting for an update). Reconnect
                        // cleanly while keeping Claude's stdio open.
                        let new_stream = reconnect_and_identify(
                            &socket_path,
                            &identity_frame,
                            std::time::Duration::from_secs(15),
                        )
                        .await?;
                        let (new_rx, new_tx) = new_stream.into_split();
                        sock_reader = LineReader::new(new_rx);
                        sock_tx = new_tx;
                        for (_, req_line) in &in_flight {
                            sock_tx.write_all(req_line.as_bytes()).await?;
                        }
                        sock_tx.flush().await?;
                    }
                    Ok(Some(line)) => {
                        let line = String::from_utf8_lossy(&line).into_owned();
                        if let Some(resp_id) = jsonrpc_id(&line) {
                            if let Some(pos) = in_flight
                                .iter()
                                .position(|(req_id, _)| req_id.as_ref() == Some(&resp_id))
                            {
                                in_flight.remove(pos);
                            }
                        }
                        stdout.write_all(line.as_bytes()).await?;
                        stdout.flush().await?;
                    }
                }
            }
        }
    }
}

async fn handle_connection(
    pool: SqlitePool,
    stream: UnixStream,
    actions: Option<mpsc::Sender<McpAction>>,
) {
    let (rx, mut tx) = stream.into_split();
    let mut reader = BufReader::new(rx);
    let mut line = String::new();

    let n = match reader.read_line(&mut line).await {
        Ok(n) => n,
        Err(_) => return,
    };
    if n == 0 {
        return;
    }
    let identity: IdentityFrame = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => return,
    };

    let ctx = McpContext {
        pool,
        caller_task_id: identity.task_id,
        actions,
    };

    loop {
        line.clear();
        let n = match reader.read_line(&mut line).await {
            Ok(n) => n,
            Err(_) => return,
        };
        if n == 0 {
            return;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => dispatch(&ctx, req).await,
            Err(e) => JsonRpcResponse {
                jsonrpc: "2.0",
                id: None,
                result: None,
                error: Some(JsonRpcError {
                    code: E_PARSE_ERROR,
                    message: format!("Parse error: {e}"),
                }),
            },
        };
        let mut payload = match serde_json::to_vec(&response) {
            Ok(p) => p,
            Err(_) => return,
        };
        payload.push(b'\n');
        if tx.write_all(&payload).await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{migrations, process_write, DbWrite, Project, Session, Task};

    async fn pool_with_schema() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for m in migrations() {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        pool
    }

    fn project(id: &str, name: &str) -> Project {
        Project {
            id: id.into(),
            name: name.into(),
            repo_path: format!("/tmp/{id}"),
            base_branch: "main".into(),
            setup_hook: String::new(),
            destroy_hook: String::new(),
            start_command: String::new(),
            auto_start: false,
            created_at: 1000,
            default_agent_type: "claude".into(),
        }
    }

    fn session(id: &str, task_id: &str, started_at: i64) -> Session {
        Session {
            id: id.into(),
            task_id: task_id.into(),
            name: None,
            resume_session_id: None,
            status: "running".into(),
            started_at,
            ended_at: None,
            total_cost: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            parent_session_id: None,
            forked_at_message_uuid: None,
            agent_type: "claude".into(),
            model: None,
            closed_at: None,
            account_id: None,
        }
    }

    async fn insert_output(pool: &SqlitePool, session_id: &str, lines: &[&str]) {
        let lines: Vec<(String, i64)> = lines.iter().map(|l| ((*l).to_string(), 1000)).collect();
        process_write(
            pool,
            DbWrite::InsertOutputLines {
                session_id: session_id.into(),
                lines,
            },
        )
        .await
        .unwrap();
    }

    fn task(id: &str, project_id: &str, branch: &str, created_at: i64) -> Task {
        Task {
            id: id.into(),
            project_id: project_id.into(),
            name: None,
            worktree_path: format!("/tmp/{project_id}/.verun/worktrees/{branch}"),
            branch: branch.into(),
            created_at,
            merge_base_sha: None,
            port_offset: 0,
            archived: false,
            archived_at: None,
            last_commit_message: None,
            parent_task_id: None,
            agent_type: "claude".into(),
            last_pushed_sha: None,
            existing_directory: false,
            is_git: true,
        }
    }

    fn call_list_tasks(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_list_tasks", "arguments": args }),
        }
    }

    fn extract_payload(resp: &JsonRpcResponse) -> Value {
        let result = resp.result.as_ref().expect("expected success result");
        let text = result["content"][0]["text"]
            .as_str()
            .expect("content[0].text not a string");
        serde_json::from_str(text).expect("text is not valid JSON")
    }

    #[tokio::test]
    async fn list_tasks_default_scopes_to_callers_project() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-b", "p-1", "beta", 2000)))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-c", "p-2", "gamma", 3000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };

        let resp = dispatch(&ctx, call_list_tasks(json!({}))).await;
        let payload = extract_payload(&resp);

        let items = payload["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "should only see p-1 tasks");
        let ids: Vec<&str> = items
            .iter()
            .map(|i| i["task_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["t-b", "t-a"]);
        assert_eq!(items[0]["project"], "App One");
        assert_eq!(items[0]["name"], "beta"); // falls back to branch when name is None
        assert_eq!(payload["truncated"], false);
    }

    #[tokio::test]
    async fn list_tasks_all_projects_returns_everything() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-c", "p-2", "gamma", 3000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };

        let resp = dispatch(&ctx, call_list_tasks(json!({ "all_projects": true }))).await;
        let payload = extract_payload(&resp);
        assert_eq!(payload["items"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn list_tasks_paginates_with_cursor_and_signals_truncation() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        for (id, branch, ts) in [
            ("t-1", "one", 1000),
            ("t-2", "two", 2000),
            ("t-3", "three", 3000),
        ] {
            process_write(&pool, DbWrite::InsertTask(task(id, "p-1", branch, ts)))
                .await
                .unwrap();
        }

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-1".into()),
            actions: None,
        };

        let resp1 = dispatch(&ctx, call_list_tasks(json!({ "limit": 2 }))).await;
        let p1 = extract_payload(&resp1);
        assert_eq!(p1["items"].as_array().unwrap().len(), 2);
        assert_eq!(p1["truncated"], true);
        let cursor = p1["next_cursor"].as_str().unwrap().to_string();
        assert_eq!(cursor, "2000");

        let resp2 = dispatch(
            &ctx,
            call_list_tasks(json!({ "limit": 2, "cursor": cursor })),
        )
        .await;
        let p2 = extract_payload(&resp2);
        let items = p2["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task_id"], "t-1");
        assert_eq!(p2["truncated"], false);
        assert!(p2["next_cursor"].is_null());
    }

    #[tokio::test]
    async fn list_tasks_without_caller_and_default_scope_returns_helpful_error() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };

        let resp = dispatch(&ctx, call_list_tasks(json!({}))).await;
        assert!(resp.result.is_none());
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.contains("all_projects=true"),
            "error message should suggest all_projects=true: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn unknown_tool_returns_method_not_found() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };

        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_does_not_exist", "arguments": {} }),
        };
        let resp = dispatch(&ctx, req).await;
        assert!(resp.result.is_none());
        assert_eq!(resp.error.unwrap().code, E_METHOD_NOT_FOUND);
    }

    #[tokio::test]
    async fn initialize_advertises_protocol_and_server_info() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "initialize".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let result = resp.result.unwrap();
        assert_eq!(result["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
    }

    #[tokio::test]
    async fn ping_returns_empty_object_result() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(7)),
            method: "ping".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        assert_eq!(resp.id, Some(json!(7)));
        assert_eq!(resp.result.unwrap(), json!({}));
    }

    #[tokio::test]
    async fn unknown_method_returns_method_not_found() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "resources/list".into(), // not implemented
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        assert!(resp.result.is_none());
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_METHOD_NOT_FOUND);
        assert!(err.message.contains("resources/list"));
    }

    #[tokio::test]
    async fn tools_call_without_name_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "arguments": {} }), // no "name"
        };
        let resp = dispatch(&ctx, req).await;
        assert_eq!(resp.error.unwrap().code, E_INVALID_PARAMS);
    }

    #[tokio::test]
    async fn tools_call_without_arguments_defaults_to_empty_args() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        // Note: no "arguments" field at all - exercises the unwrap_or_else fallback
        // and the all_projects=false default in tool_list_tasks.
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_list_tasks" }),
        };
        let resp = dispatch(&ctx, req).await;
        let payload = extract_payload(&resp);
        assert_eq!(payload["items"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn list_tasks_caller_task_missing_returns_helpful_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-ghost".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_tasks(json!({}))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.contains("t-ghost"),
            "error should name the missing task: {}",
            err.message
        );
        assert!(err.message.contains("all_projects=true"));
    }

    #[tokio::test]
    async fn list_tasks_clamps_limit_below_one_and_above_max() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        for (id, branch, ts) in [("t-1", "one", 1000), ("t-2", "two", 2000)] {
            process_write(&pool, DbWrite::InsertTask(task(id, "p-1", branch, ts)))
                .await
                .unwrap();
        }

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-1".into()),
            actions: None,
        };

        // limit=0 clamps to 1
        let resp = dispatch(&ctx, call_list_tasks(json!({ "limit": 0 }))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["items"].as_array().unwrap().len(), 1);
        assert_eq!(p["truncated"], true); // there's another task

        // limit way above MAX_LIST_LIMIT clamps but still works
        let resp = dispatch(&ctx, call_list_tasks(json!({ "limit": 999_999 }))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["items"].as_array().unwrap().len(), 2);
        assert_eq!(p["truncated"], false);
    }

    #[tokio::test]
    async fn list_tasks_silently_ignores_unparseable_cursor() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_tasks(json!({ "cursor": "not-a-number" }))).await;
        let p = extract_payload(&resp);
        // Garbage cursor is treated as "no cursor" - we get the full result rather
        // than failing the whole request.
        assert_eq!(p["items"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn list_tasks_prefers_task_name_over_branch_when_set() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        let mut t = task("t-a", "p-1", "alpha-branch", 1000);
        t.name = Some("Fix Auth Bug".into());
        process_write(&pool, DbWrite::InsertTask(t)).await.unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_tasks(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["items"][0]["name"], "Fix Auth Bug");
        assert_eq!(p["items"][0]["branch"], "alpha-branch");
    }

    #[tokio::test]
    async fn smoke_typical_mcp_session_prints_full_protocol_trace() {
        // This test doubles as a manual demo: run with `cargo test smoke_typical
        // -- --nocapture` to see exactly what an MCP client would see going
        // through initialize -> tools/list -> tools/call.
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Verun")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "fragile-stalestate-29", 1000)),
        )
        .await
        .unwrap();
        let mut t_named = task("t-b", "p-1", "frosty-bagel-42", 2000);
        t_named.name = Some("Add MCP server".into());
        process_write(&pool, DbWrite::InsertTask(t_named))
            .await
            .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };

        for (label, method, params) in [
            ("initialize", "initialize", json!({})),
            ("tools/list", "tools/list", json!({})),
            (
                "tools/call verun_list_tasks",
                "tools/call",
                json!({ "name": "verun_list_tasks", "arguments": {} }),
            ),
        ] {
            let req = JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: method.into(),
                params,
            };
            let resp = dispatch(&ctx, req).await;
            let resp_json = serde_json::to_string_pretty(&resp).unwrap();
            eprintln!("\n--- {label} ---\n{resp_json}");
            assert!(resp.error.is_none(), "{label} should succeed");
        }
    }

    #[tokio::test]
    async fn tools_list_includes_verun_list_tasks() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_list_tasks"));
    }

    async fn wait_for_socket(path: &std::path::Path) {
        for _ in 0..100 {
            if path.exists() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("socket {path:?} never bound");
    }

    async fn read_json_line(
        reader: &mut tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>,
    ) -> Value {
        let mut buf = String::new();
        let n = reader.read_line(&mut buf).await.unwrap();
        assert!(n > 0, "expected a response line, got EOF");
        serde_json::from_str(&buf).unwrap()
    }

    #[tokio::test]
    async fn socket_handshake_then_initialize_returns_protocol_version() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");

        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"{}\n").await.unwrap();
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n")
            .await
            .unwrap();

        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(resp["id"], 1);

        server.abort();
    }

    #[tokio::test]
    async fn socket_identity_scopes_list_tasks_to_callers_project() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-c", "p-2", "gamma", 2000)),
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"{\"task_id\":\"t-a\"}\n").await.unwrap();
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\
              \"params\":{\"name\":\"verun_list_tasks\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();

        let resp = read_json_line(&mut reader).await;
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["items"].as_array().unwrap().len(), 1);
        assert_eq!(payload["items"][0]["task_id"], "t-a");

        server.abort();
    }

    #[tokio::test]
    async fn socket_anonymous_identity_errors_on_default_scope_but_allows_all_projects() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"{}\n").await.unwrap(); // anonymous identity

        // Default scope should fail with helpful guidance.
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\
              \"params\":{\"name\":\"verun_list_tasks\",\"arguments\":{}}}\n",
        )
        .await
        .unwrap();
        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["error"]["code"], E_INVALID_PARAMS);
        assert!(resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains("all_projects=true"));

        // Same connection: all_projects=true succeeds.
        tx.write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\
              \"params\":{\"name\":\"verun_list_tasks\",\"arguments\":{\"all_projects\":true}}}\n",
        )
        .await
        .unwrap();
        let resp = read_json_line(&mut reader).await;
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["items"].as_array().unwrap().len(), 1);

        server.abort();
    }

    #[tokio::test]
    async fn socket_malformed_json_returns_parse_error_then_continues() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"{}\n").await.unwrap();
        tx.write_all(b"this is not json\n").await.unwrap();
        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["error"]["code"], E_PARSE_ERROR);
        assert!(resp["id"].is_null());

        // Connection survives the parse error.
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["id"], 7);
        assert_eq!(resp["result"], json!({}));

        server.abort();
    }

    #[tokio::test]
    async fn socket_blank_lines_between_requests_are_ignored() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"{}\n").await.unwrap();
        tx.write_all(b"\n\n").await.unwrap(); // empty heartbeat lines
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n")
            .await
            .unwrap();

        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["id"], 3);
        assert_eq!(resp["result"], json!({}));

        server.abort();
    }

    #[tokio::test]
    async fn socket_invalid_identity_frame_drops_connection() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);

        tx.write_all(b"not json at all\n").await.unwrap();
        // Server should drop the connection - read_line returns 0 bytes.
        let mut buf = String::new();
        let n = reader.read_line(&mut buf).await.unwrap();
        assert_eq!(
            n, 0,
            "expected EOF after invalid identity frame, got {buf:?}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn socket_immediate_eof_during_identity_does_not_panic() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        // Connect then immediately close before sending anything.
        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        drop(stream);

        // Server should still accept new connections after this.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let stream = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let (rx, mut tx) = stream.into_split();
        let mut reader = BufReader::new(rx);
        tx.write_all(b"{}\n").await.unwrap();
        tx.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
            .await
            .unwrap();
        let resp = read_json_line(&mut reader).await;
        assert_eq!(resp["id"], 1);

        server.abort();
    }

    // ── pre_approve_verun_in_claude_settings ────────────────────────────
    //
    // Writes `.claude/settings.local.json` in the worktree to (1) auto-trust
    // the `verun` MCP server and (2) auto-approve our read-only and
    // worktree-scoped lifecycle tools. The file is local-scope (typically
    // gitignored) so it doesn't pollute committed state.

    #[test]
    fn pre_approve_adds_verun_to_enabled_mcpjson_servers() {
        let dir = tempfile::tempdir().unwrap();
        pre_approve_verun_in_claude_settings(dir.path()).unwrap();
        let settings_path = dir.path().join(".claude/settings.local.json");
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(&settings_path).unwrap()).unwrap();
        let enabled = v["enabledMcpjsonServers"].as_array().unwrap();
        assert!(enabled.iter().any(|s| s.as_str() == Some("verun")));
    }

    #[test]
    fn pre_approve_merges_into_existing_claude_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.local.json"),
            r#"{"enabledMcpjsonServers":["other"],"theme":"dark"}"#,
        )
        .unwrap();

        pre_approve_verun_in_claude_settings(dir.path()).unwrap();

        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        let enabled = v["enabledMcpjsonServers"].as_array().unwrap();
        let names: Vec<&str> = enabled.iter().filter_map(|s| s.as_str()).collect();
        assert!(names.contains(&"other"));
        assert!(names.contains(&"verun"));
        assert_eq!(v["theme"], "dark");
    }

    #[test]
    fn pre_approve_does_not_duplicate_verun_in_claude_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.local.json"),
            r#"{"enabledMcpjsonServers":["verun"]}"#,
        )
        .unwrap();

        pre_approve_verun_in_claude_settings(dir.path()).unwrap();

        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        let enabled = v["enabledMcpjsonServers"].as_array().unwrap();
        let count = enabled
            .iter()
            .filter(|s| s.as_str() == Some("verun"))
            .count();
        assert_eq!(count, 1);
    }

    #[test]
    fn pre_approve_recovers_when_claude_settings_is_garbage() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(settings_dir.join("settings.local.json"), "not json").unwrap();

        pre_approve_verun_in_claude_settings(dir.path()).unwrap();

        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        assert!(v["enabledMcpjsonServers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str() == Some("verun")));
    }

    #[test]
    fn pre_approve_pre_approves_safe_verun_tools() {
        let dir = tempfile::tempdir().unwrap();
        pre_approve_verun_in_claude_settings(dir.path()).unwrap();
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join(".claude/settings.local.json")).unwrap(),
        )
        .unwrap();
        let allow: Vec<&str> = v["permissions"]["allow"]
            .as_array()
            .expect("permissions.allow exists")
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        for tool in [
            "mcp__verun__verun_app_logs",
            "mcp__verun__verun_list_tasks",
            "mcp__verun__verun_list_sessions",
            "mcp__verun__verun_list_projects",
            "mcp__verun__verun_transcribe_audio",
            "mcp__verun__verun_app_start",
            "mcp__verun__verun_app_stop",
            "mcp__verun__verun_app_restart",
        ] {
            assert!(allow.contains(&tool), "missing {tool} in {allow:?}");
        }
        // High-blast-radius tools must NOT be auto-approved.
        assert!(!allow.contains(&"mcp__verun__verun_send_message"));
        assert!(!allow.contains(&"mcp__verun__verun_create_task"));
        assert!(!allow.contains(&"mcp__verun__verun_spawn_task"));
        assert!(!allow.contains(&"mcp__verun__verun_create_session"));
    }

    #[test]
    fn pre_approve_merges_allow_into_existing_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.local.json"),
            r#"{"permissions":{"allow":["Bash(ls:*)"],"deny":["Bash(rm:*)"]}}"#,
        )
        .unwrap();

        pre_approve_verun_in_claude_settings(dir.path()).unwrap();

        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        let allow: Vec<&str> = v["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        assert!(allow.contains(&"Bash(ls:*)"), "preserved existing entry");
        assert!(allow.contains(&"mcp__verun__verun_app_logs"));
        let deny: Vec<&str> = v["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s.as_str())
            .collect();
        assert!(deny.contains(&"Bash(rm:*)"), "preserved sibling deny list");
    }

    #[test]
    fn pre_approve_does_not_duplicate_safe_tool_allows() {
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join(".claude");
        std::fs::create_dir_all(&settings_dir).unwrap();
        std::fs::write(
            settings_dir.join("settings.local.json"),
            r#"{"permissions":{"allow":["mcp__verun__verun_app_logs"]}}"#,
        )
        .unwrap();

        pre_approve_verun_in_claude_settings(dir.path()).unwrap();

        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(settings_dir.join("settings.local.json")).unwrap(),
        )
        .unwrap();
        let count = v["permissions"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s.as_str() == Some("mcp__verun__verun_app_logs"))
            .count();
        assert_eq!(count, 1);
    }

    // ── verun_mcp_config_path / write_verun_mcp_config ──────────────────
    //
    // The per-task verun MCP server config lives under the app data dir, not
    // the project worktree, so projects with a committed `.mcp.json` are
    // never modified. Claude Code picks it up via `--mcp-config <path>`.

    #[test]
    fn verun_mcp_config_path_lives_under_app_data_dir() {
        let app_data = std::path::Path::new("/tmp/verun-app");
        let path = verun_mcp_config_path(app_data, "task-42");
        assert_eq!(
            path,
            std::path::PathBuf::from("/tmp/verun-app/mcp-configs/task-42.json")
        );
    }

    #[test]
    fn verun_mcp_config_path_is_deterministic_per_task() {
        let app_data = std::path::Path::new("/tmp/verun-app");
        assert_eq!(
            verun_mcp_config_path(app_data, "t-1"),
            verun_mcp_config_path(app_data, "t-1")
        );
        assert_ne!(
            verun_mcp_config_path(app_data, "t-1"),
            verun_mcp_config_path(app_data, "t-2")
        );
    }

    #[test]
    fn write_verun_mcp_config_creates_per_task_file_with_verun_entry() {
        let dir = tempfile::tempdir().unwrap();
        let socket = std::path::Path::new("/tmp/v.sock");
        let relay = std::path::Path::new("/usr/local/bin/verun-mcp-relay");
        write_verun_mcp_config(dir.path(), "task-42", socket, relay).unwrap();

        let path = verun_mcp_config_path(dir.path(), "task-42");
        let raw = std::fs::read_to_string(&path).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        let server = &v["mcpServers"]["verun"];
        assert_eq!(server["command"], "/usr/local/bin/verun-mcp-relay");
        assert_eq!(server["args"], json!([]));
        assert_eq!(server["env"]["VERUN_TASK_ID"], "task-42");
        assert_eq!(server["env"]["VERUN_MCP_SOCKET"], "/tmp/v.sock");
        assert!(raw.ends_with('\n'), "file should end with newline");
    }

    #[test]
    fn write_verun_mcp_config_creates_parent_dir_when_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!dir.path().join("mcp-configs").exists());
        write_verun_mcp_config(
            dir.path(),
            "task-42",
            std::path::Path::new("/sock"),
            std::path::Path::new("/relay"),
        )
        .unwrap();
        assert!(dir.path().join("mcp-configs/task-42.json").exists());
    }

    #[test]
    fn write_verun_mcp_config_overwrites_stale_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = verun_mcp_config_path(dir.path(), "task-42");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"mcpServers":{"verun":{"command":"/old","args":[],"env":{"VERUN_MCP_SOCKET":"/old-sock"}}}}"#,
        )
        .unwrap();

        write_verun_mcp_config(
            dir.path(),
            "task-42",
            std::path::Path::new("/new-sock"),
            std::path::Path::new("/new-relay"),
        )
        .unwrap();

        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["mcpServers"]["verun"]["command"], "/new-relay");
        assert_eq!(
            v["mcpServers"]["verun"]["env"]["VERUN_MCP_SOCKET"],
            "/new-sock"
        );
    }

    #[test]
    fn socket_path_stays_under_macos_104_byte_limit() {
        // Default install puts the app data dir under ~/Library/Application Support/
        // and tacks on a per-worktree identifier; this is a realistic worst case.
        let long = std::path::Path::new(
            "/Users/abdulrahman/Library/Application Support/com.softwaresavants.verun.dev.fragile-stalestate-29",
        );
        let p = socket_path(long);
        assert!(
            p.to_string_lossy().len() < 104,
            "got {} chars: {}",
            p.to_string_lossy().len(),
            p.display()
        );
    }

    #[test]
    fn socket_path_is_deterministic_per_app_data_dir() {
        let a = std::path::Path::new("/some/dir/a");
        let b = std::path::Path::new("/some/dir/b");
        assert_eq!(socket_path(a), socket_path(a));
        assert_ne!(socket_path(a), socket_path(b));
    }

    #[test]
    fn relay_binary_path_is_sibling_of_current_exe() {
        let resolved = relay_binary_path().unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(resolved.parent(), exe.parent());
        let expected = if cfg!(windows) {
            "verun-mcp-relay.exe"
        } else {
            "verun-mcp-relay"
        };
        assert_eq!(resolved.file_name().unwrap(), expected);
    }

    #[tokio::test]
    async fn relay_pipes_stdin_to_socket_and_socket_to_stdout() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        // Stdin: a single ping request. The relay prefixes the identity frame
        // for us based on the env-derived task_id, so the agent never has to
        // know the protocol.
        let stdin: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"ping\"}\n";

        // Drive the relay with a bounded timeout: once the host has sent the
        // ping response back, the relay's stdin->socket copy stays open
        // indefinitely (Cursor over a slice never EOFs into a write loop),
        // so the timeout is what eventually returns.
        let relay = tokio::spawn({
            let socket = socket.clone();
            async move {
                let stdin = std::io::Cursor::new(stdin);
                let mut stdout_buf: Vec<u8> = Vec::new();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    run_relay(socket, Some("t-a".into()), stdin, &mut stdout_buf),
                )
                .await;
                stdout_buf
            }
        });
        let stdout = relay.await.unwrap();

        // The relay should have forwarded the ping response back to stdout.
        let line = stdout
            .split(|b| *b == b'\n')
            .find(|s| !s.is_empty())
            .expect("expected at least one response line");
        let resp: Value = serde_json::from_slice(line).unwrap();
        assert_eq!(resp["id"], 42);
        assert_eq!(resp["result"], json!({}));

        server.abort();
    }

    #[tokio::test]
    async fn relay_passes_task_id_so_default_scope_works() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-b", "p-1", "beta", 2000)))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-c", "p-2", "gamma", 3000)),
        )
        .await
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");
        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });
        wait_for_socket(&socket).await;

        let stdin: &[u8] = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\
                             \"params\":{\"name\":\"verun_list_tasks\",\"arguments\":{}}}\n";
        let stdout = tokio::spawn({
            let socket = socket.clone();
            async move {
                let mut buf = Vec::new();
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    run_relay(
                        socket,
                        Some("t-a".into()),
                        std::io::Cursor::new(stdin),
                        &mut buf,
                    ),
                )
                .await;
                buf
            }
        })
        .await
        .unwrap();

        let line = stdout
            .split(|b| *b == b'\n')
            .find(|s| !s.is_empty())
            .expect("relay produced no output");
        let resp: Value = serde_json::from_slice(line).unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        // Only p-1 tasks should be visible because identity scoped us to t-a.
        let ids: Vec<&str> = payload["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["task_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["t-b", "t-a"]);

        server.abort();
    }

    #[tokio::test]
    async fn relay_returns_io_error_when_socket_missing() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-there.sock");
        let stdin: &[u8] = b"";
        let mut stdout: Vec<u8> = Vec::new();
        let err = run_relay(missing, None, std::io::Cursor::new(stdin), &mut stdout)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ),
            "unexpected error kind: {:?}",
            err.kind()
        );
    }

    /// An answer that arrives in parts while Claude sends another request.
    #[tokio::test]
    async fn relay_keeps_an_answer_whole_while_requests_come_in() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mcp-split.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
        let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);
        let relay = tokio::spawn(run_relay(sock, None, stdin_rx, stdout_tx));
        let (mut host, _) = listener.accept().await.unwrap();

        let pause = || tokio::time::sleep(std::time::Duration::from_millis(50));
        host.write_all(b"{\"id\":1,").await.unwrap();
        pause().await;
        stdin_tx.write_all(b"{\"id\":2}\n").await.unwrap();
        pause().await;
        host.write_all(b"\"result\":{}}\n").await.unwrap();

        let mut out = BufReader::new(stdout_rx).lines();
        let line = tokio::time::timeout(std::time::Duration::from_secs(2), out.next_line()).await;
        assert_eq!(
            line.unwrap().unwrap().as_deref(),
            Some("{\"id\":1,\"result\":{}}")
        );
        relay.abort();
    }

    #[tokio::test]
    async fn relay_reconnects_transparently_when_host_restarts() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("mcp-restart.sock");
        let pool = pool_with_schema().await;

        // Start host #1 with an explicit connection task so we can drop BOTH
        // the listener and the live server connection (simulating OS process exit).
        let listener1 = UnixListener::bind(&sock).unwrap();
        let pool1 = pool.clone();
        let host1 = tokio::spawn(async move {
            if let Ok((stream, _)) = listener1.accept().await {
                handle_connection(pool1, stream, None).await;
            }
        });

        let (mut stdin_tx, stdin_rx) = tokio::io::duplex(4096);
        let (stdout_tx, stdout_rx) = tokio::io::duplex(4096);
        let relay = tokio::spawn(run_relay(sock.clone(), None, stdin_rx, stdout_tx));
        let mut out_lines = BufReader::new(stdout_rx).lines();

        // 1. Send request #1 to host #1
        stdin_tx
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n")
            .await
            .unwrap();
        let resp1 = tokio::time::timeout(std::time::Duration::from_secs(2), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let v1: Value = serde_json::from_str(&resp1).unwrap();
        assert_eq!(v1["id"], 1);

        // 2. Simulate Verun OS process exiting: abort host #1 (dropping its live
        //    UnixStream immediately!), remove socket, wait 150ms, start host #2.
        host1.abort();
        let _ = host1.await;
        let _ = std::fs::remove_file(&sock);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let server2 = tokio::spawn(serve_socket(pool.clone(), sock.clone(), None));

        // 3. Send request #2 while/after host #2 comes back — relay must reconnect seamlessly!
        stdin_tx
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n")
            .await
            .unwrap();
        let resp2 = tokio::time::timeout(std::time::Duration::from_secs(5), out_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .expect("relay should stay alive across host restart and return response #2");
        let v2: Value = serde_json::from_str(&resp2).unwrap();
        assert_eq!(v2["id"], 2);

        drop(stdin_tx);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), relay).await;
        server2.abort();
    }

    fn call_read_task_output(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_read_task_output", "arguments": args }),
        }
    }

    #[tokio::test]
    async fn read_task_output_returns_chrono_lines_for_latest_session() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-old", "t-a", 100)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-new", "t-a", 200)))
            .await
            .unwrap();
        insert_output(&pool, "s-old", &["old-line-1"]).await;
        insert_output(&pool, "s-new", &["alpha", "beta", "gamma"]).await;

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_read_task_output(json!({ "task_id": "t-a" }))).await;
        let payload = extract_payload(&resp);

        assert_eq!(payload["session_id"], "s-new");
        let lines: Vec<&str> = payload["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(lines, vec!["alpha", "beta", "gamma"]);
        assert_eq!(payload["more_available"], false);
    }

    #[tokio::test]
    async fn read_task_output_explicit_session_must_belong_to_task() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-b", "p-1", "beta", 2000)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-1", "t-b", 100)))
            .await
            .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(
            &ctx,
            call_read_task_output(json!({ "task_id": "t-a", "session_id": "s-1" })),
        )
        .await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("belongs to task"));
    }

    #[tokio::test]
    async fn read_task_output_unknown_task_returns_helpful_error() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_read_task_output(json!({ "task_id": "ghost" }))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("verun_list_tasks"));
    }

    #[tokio::test]
    async fn read_task_output_task_with_no_sessions_returns_helpful_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_read_task_output(json!({ "task_id": "t-a" }))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("no sessions"));
    }

    #[tokio::test]
    async fn read_task_output_unknown_session_returns_helpful_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(
            &ctx,
            call_read_task_output(json!({ "task_id": "t-a", "session_id": "ghost-sess" })),
        )
        .await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("ghost-sess"));
    }

    #[tokio::test]
    async fn read_task_output_missing_task_id_arg_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_read_task_output(json!({}))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("task_id"));
    }

    #[tokio::test]
    async fn read_task_output_paginates_via_cursor_when_byte_budget_exceeded() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();

        // 5 lines of ~500 chars each = ~2500 bytes total. With a tail_bytes
        // budget of 1024, we should get the newest 2 lines and need to
        // paginate to fetch older ones.
        let big = "x".repeat(500);
        let lines: Vec<&str> = (0..5).map(|_| big.as_str()).collect();
        insert_output(&pool, "s-a", &lines).await;

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };

        let resp = dispatch(
            &ctx,
            call_read_task_output(json!({
                "task_id": "t-a",
                "tail_bytes": 1024,
            })),
        )
        .await;
        let p1 = extract_payload(&resp);
        assert_eq!(p1["more_available"], true);
        let cursor = p1["next_cursor"].as_str().unwrap().to_string();
        let first_count = p1["lines"].as_array().unwrap().len();
        assert!((1..=3).contains(&first_count), "got {first_count}");

        let resp = dispatch(
            &ctx,
            call_read_task_output(json!({
                "task_id": "t-a",
                "tail_bytes": 1024,
                "cursor": cursor,
            })),
        )
        .await;
        let p2 = extract_payload(&resp);
        assert!(
            !p2["lines"].as_array().unwrap().is_empty(),
            "second page should still have lines"
        );
    }

    #[tokio::test]
    async fn read_task_output_clamps_tail_bytes_above_max() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();
        insert_output(&pool, "s-a", &["only-line"]).await;

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(
            &ctx,
            call_read_task_output(json!({
                "task_id": "t-a",
                "tail_bytes": 999_999_999_i64,
            })),
        )
        .await;
        let p = extract_payload(&resp);
        // The clamp shouldn't error - just use MAX_TAIL_BYTES under the hood.
        assert_eq!(p["lines"].as_array().unwrap().len(), 1);
        assert_eq!(p["more_available"], false);
    }

    #[tokio::test]
    async fn read_task_output_includes_task_metadata_for_display() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        let mut t = task("t-a", "p-1", "alpha-branch", 1000);
        t.name = Some("Fix Auth".into());
        process_write(&pool, DbWrite::InsertTask(t)).await.unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();
        insert_output(&pool, "s-a", &["hello"]).await;

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_read_task_output(json!({ "task_id": "t-a" }))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-a");
        assert_eq!(p["task_name"], "Fix Auth");
        assert_eq!(p["session_id"], "s-a");
        assert_eq!(p["agent"], "claude");
        assert_eq!(p["session_status"], "running");
    }

    #[tokio::test]
    async fn tools_list_includes_verun_read_task_output() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_read_task_output"));
    }

    fn call_send_message(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_send_message", "arguments": args }),
        }
    }

    type CapturedCalls = std::sync::Arc<tokio::sync::Mutex<Vec<(String, String)>>>;

    /// Spin up a worker that consumes McpAction::SendUserMessage from `rx`,
    /// records each (session_id, message) pair, and responds with `reply_with`.
    /// Returns the captured-calls vector (clone the Arc to inspect from the
    /// test) and a sender ready to plug into `McpContext::actions`.
    fn spawn_capture_worker(
        reply_with: Result<(), String>,
    ) -> (mpsc::Sender<McpAction>, CapturedCalls) {
        let (tx, mut rx) = mpsc::channel::<McpAction>(8);
        let captured: CapturedCalls =
            std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<(String, String)>::new()));
        let captured_for_worker = captured.clone();
        tokio::spawn(async move {
            while let Some(action) = rx.recv().await {
                match action {
                    McpAction::SendUserMessage {
                        session_id,
                        message,
                        reply,
                    } => {
                        captured_for_worker.lock().await.push((session_id, message));
                        let _ = reply.send(reply_with.clone());
                    }
                    McpAction::SpawnTask { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppStart { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppStop { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppRestart { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppLogs { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppSendInput { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::CreateSession { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::HandoffSession { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::TranscribeAudio { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                }
            }
        });
        (tx, captured)
    }

    #[tokio::test]
    async fn send_message_routes_to_latest_session_of_task() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-old", "t-a", 100)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-new", "t-a", 200)))
            .await
            .unwrap();

        let (tx, captured) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-a", "message": "hi sibling" })),
        )
        .await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-a");
        assert_eq!(p["session_id"], "s-new");
        assert_eq!(p["delivered"], true);

        let calls = captured.lock().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "s-new");
        assert_eq!(calls[0].1, "hi sibling");
    }

    #[tokio::test]
    async fn send_message_with_explicit_session_routes_to_that_session() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-old", "t-a", 100)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-new", "t-a", 200)))
            .await
            .unwrap();

        let (tx, captured) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({
                "task_id": "t-a",
                "session_id": "s-old",
                "message": "use the older one",
            })),
        )
        .await;
        let p = extract_payload(&resp);
        assert_eq!(p["session_id"], "s-old");

        let calls = captured.lock().await;
        assert_eq!(calls[0].0, "s-old");
    }

    #[tokio::test]
    async fn send_message_explicit_session_must_belong_to_task() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-b", "p-1", "beta", 2000)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-b", "t-b", 200)))
            .await
            .unwrap();

        let (tx, _captured) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({
                "task_id": "t-a",
                "session_id": "s-b",
                "message": "wrong task",
            })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.contains("belongs to task"),
            "got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn send_message_unknown_task_returns_helpful_error() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-ghost", "message": "hi" })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("t-ghost"));
    }

    #[tokio::test]
    async fn send_message_task_with_no_sessions_returns_helpful_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-a", "message": "hi" })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.to_lowercase().contains("no session")
                || err.message.to_lowercase().contains("no active session"),
            "got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn send_message_unknown_session_returns_helpful_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({
                "task_id": "t-a",
                "session_id": "s-missing",
                "message": "hi",
            })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("s-missing"));
    }

    #[tokio::test]
    async fn send_message_missing_task_id_arg_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_send_message(json!({ "message": "hi" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("task_id"));
    }

    #[tokio::test]
    async fn send_message_missing_message_arg_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_send_message(json!({ "task_id": "t-a" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("message"));
    }

    #[tokio::test]
    async fn send_message_empty_message_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_worker(Ok(()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-a", "message": "   " })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.to_lowercase().contains("empty") || err.message.contains("message"));
    }

    #[tokio::test]
    async fn send_message_without_actions_channel_returns_internal_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-a", "message": "hi" })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INTERNAL);
    }

    #[tokio::test]
    async fn send_message_worker_error_propagates_as_internal() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-a", "t-a", 100)))
            .await
            .unwrap();

        let (tx, _) = spawn_capture_worker(Err("agent stdin closed".into()));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_send_message(json!({ "task_id": "t-a", "message": "hi" })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INTERNAL);
        assert!(err.message.contains("agent stdin closed"));
    }

    #[tokio::test]
    async fn tools_list_includes_verun_send_message() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_send_message"));
    }

    fn call_spawn_task(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_spawn_task", "arguments": args }),
        }
    }

    #[derive(Clone, Debug)]
    struct CapturedSpawn {
        project_id: String,
        base_branch: Option<String>,
        agent_type: String,
        model: Option<String>,
        use_project_folder: bool,
        initial_message: Option<String>,
    }

    type CapturedSpawns = std::sync::Arc<tokio::sync::Mutex<Vec<CapturedSpawn>>>;

    /// Worker that records every SpawnTask request and returns a synthesized
    /// outcome so we can assert the tool's handling without exercising real
    /// git/worktree machinery. The worker also handles SendUserMessage as a
    /// no-op so tests that mix actions (initial_message follow-up) work.
    fn spawn_capture_spawn_worker(
        outcome: SpawnTaskOutcome,
    ) -> (mpsc::Sender<McpAction>, CapturedSpawns) {
        let (tx, mut rx) = mpsc::channel::<McpAction>(8);
        let captured: CapturedSpawns = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let captured_for_worker = captured.clone();
        tokio::spawn(async move {
            while let Some(action) = rx.recv().await {
                match action {
                    McpAction::SpawnTask {
                        project_id,
                        base_branch,
                        agent_type,
                        model,
                        use_project_folder,
                        initial_message,
                        reply,
                    } => {
                        captured_for_worker.lock().await.push(CapturedSpawn {
                            project_id,
                            base_branch,
                            agent_type,
                            model,
                            use_project_folder,
                            initial_message,
                        });
                        let _ = reply.send(Ok(outcome.clone()));
                    }
                    McpAction::SendUserMessage { reply, .. } => {
                        let _ = reply.send(Ok(()));
                    }
                    McpAction::AppStart { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppStop { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppRestart { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppLogs { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::AppSendInput { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::CreateSession { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::HandoffSession { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                    McpAction::TranscribeAudio { reply, .. } => {
                        let _ = reply.send(Err("not supported by this test worker".into()));
                    }
                }
            }
        });
        (tx, captured)
    }

    fn outcome(task_id: &str, session_id: &str) -> SpawnTaskOutcome {
        SpawnTaskOutcome {
            task_id: task_id.into(),
            project_id: "p-1".into(),
            project_name: "App One".into(),
            worktree_path: format!("/tmp/p-1/.verun/worktrees/{task_id}"),
            branch: format!("auto/{task_id}"),
            session_id: session_id.into(),
            agent_type: "claude".into(),
            model: None,
            initial_message_delivered: false,
        }
    }

    #[tokio::test]
    async fn spawn_task_defaults_to_callers_project_when_no_project_id_given() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-new");
        assert_eq!(p["session_id"], "s-new");

        let calls = captured.lock().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].project_id, "p-1");
        assert_eq!(calls[0].agent_type, "claude");
        assert!(calls[0].base_branch.is_none());
        assert!(calls[0].initial_message.is_none());
    }

    #[tokio::test]
    async fn spawn_task_with_explicit_project_id_uses_that_project() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let _ = dispatch(&ctx, call_spawn_task(json!({ "project_id": "p-2" }))).await;
        let calls = captured.lock().await;
        assert_eq!(calls[0].project_id, "p-2");
    }

    #[tokio::test]
    async fn spawn_task_with_no_caller_and_no_project_id_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({}))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.to_lowercase().contains("project"),
            "got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn spawn_task_unknown_project_id_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({ "project_id": "p-ghost" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("p-ghost"));
    }

    #[tokio::test]
    async fn spawn_task_passes_explicit_agent_type_through() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let _ = dispatch(&ctx, call_spawn_task(json!({ "agent_type": "codex" }))).await;
        let calls = captured.lock().await;
        assert_eq!(calls[0].agent_type, "codex");
    }

    #[tokio::test]
    async fn spawn_task_rejects_unknown_agent_type() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_spawn_task(json!({ "agent_type": "super-bogus" })),
        )
        .await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("super-bogus"));
    }

    #[tokio::test]
    async fn spawn_task_passes_base_branch_through() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let _ = dispatch(&ctx, call_spawn_task(json!({ "base_branch": "develop" }))).await;
        let calls = captured.lock().await;
        assert_eq!(calls[0].base_branch.as_deref(), Some("develop"));
    }

    #[tokio::test]
    async fn spawn_task_with_initial_message_passes_it_to_worker() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let mut o = outcome("t-new", "s-new");
        o.initial_message_delivered = true;
        let (tx, captured) = spawn_capture_spawn_worker(o);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_spawn_task(json!({ "initial_message": "do the thing" })),
        )
        .await;
        let p = extract_payload(&resp);
        assert_eq!(p["initial_message_delivered"], true);

        let calls = captured.lock().await;
        assert_eq!(calls[0].initial_message.as_deref(), Some("do the thing"));
    }

    #[tokio::test]
    async fn spawn_task_with_blank_initial_message_returns_invalid_params() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({ "initial_message": "  " }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.to_lowercase().contains("empty") || err.message.contains("initial_message")
        );
    }

    #[tokio::test]
    async fn spawn_task_without_actions_channel_returns_internal_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({}))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INTERNAL);
    }

    #[tokio::test]
    async fn spawn_task_worker_error_propagates_as_internal() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, mut rx) = mpsc::channel::<McpAction>(4);
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                if let McpAction::SpawnTask { reply, .. } = a {
                    let _ = reply.send(Err("worktree exists".into()));
                }
            }
        });
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({}))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INTERNAL);
        assert!(err.message.contains("worktree exists"));
    }

    #[tokio::test]
    async fn spawn_task_response_includes_outcome_metadata() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, _) = spawn_capture_spawn_worker(SpawnTaskOutcome {
            task_id: "t-new".into(),
            project_id: "p-1".into(),
            project_name: "App One".into(),
            worktree_path: "/tmp/p-1/.verun/worktrees/fancy".into(),
            branch: "fancy/branch".into(),
            session_id: "s-new".into(),
            agent_type: "codex".into(),
            model: None,
            initial_message_delivered: false,
        });
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_spawn_task(json!({ "agent_type": "codex" }))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-new");
        assert_eq!(p["branch"], "fancy/branch");
        assert_eq!(p["session_id"], "s-new");
        assert_eq!(p["agent"], "codex");
        assert_eq!(p["initial_message_delivered"], false);
    }

    #[tokio::test]
    async fn tools_list_includes_verun_spawn_task() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_spawn_task"));
    }

    fn call_app_start(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_app_start", "arguments": args }),
        }
    }

    fn call_app_stop(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_app_stop", "arguments": args }),
        }
    }

    fn call_app_logs(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_app_logs", "arguments": args }),
        }
    }

    #[derive(Clone, Debug, Default)]
    struct CapturedAppCalls {
        starts: Vec<String>,
        stops: Vec<String>,
        restarts: Vec<String>,
        logs: Vec<(String, i64)>,
        inputs: Vec<(String, String, bool)>,
    }

    type CapturedApps = std::sync::Arc<tokio::sync::Mutex<CapturedAppCalls>>;

    /// Worker that records app_start/stop/restart/logs/send_input args and replies with the
    /// supplied outcomes. Used to assert the tool layer's contract without a
    /// real PTY.
    fn spawn_capture_app_worker(
        start: AppStartOutcome,
        stop: AppStopOutcome,
        logs: AppLogsOutcome,
    ) -> (mpsc::Sender<McpAction>, CapturedApps) {
        let (tx, mut rx) = mpsc::channel::<McpAction>(8);
        let captured: CapturedApps =
            std::sync::Arc::new(tokio::sync::Mutex::new(CapturedAppCalls::default()));
        let captured_for_worker = captured.clone();
        tokio::spawn(async move {
            while let Some(action) = rx.recv().await {
                match action {
                    McpAction::AppStart { task_id, reply } => {
                        captured_for_worker.lock().await.starts.push(task_id);
                        let _ = reply.send(Ok(start.clone()));
                    }
                    McpAction::AppStop { task_id, reply } => {
                        captured_for_worker.lock().await.stops.push(task_id);
                        let _ = reply.send(Ok(stop.clone()));
                    }
                    McpAction::AppRestart { task_id, reply } => {
                        captured_for_worker.lock().await.restarts.push(task_id);
                        let _ = reply.send(Ok(start.clone()));
                    }
                    McpAction::AppLogs {
                        task_id,
                        tail_bytes,
                        reply,
                        ..
                    } => {
                        captured_for_worker
                            .lock()
                            .await
                            .logs
                            .push((task_id, tail_bytes));
                        let _ = reply.send(Ok(logs.clone()));
                    }
                    McpAction::AppSendInput {
                        task_id,
                        input,
                        append_newline,
                        reply,
                    } => {
                        let bytes = input.len() + usize::from(append_newline);
                        captured_for_worker
                            .lock()
                            .await
                            .inputs
                            .push((task_id.clone(), input, append_newline));
                        let _ = reply.send(Ok(AppSendInputOutcome {
                            task_id,
                            terminal_id: start.terminal_id.clone(),
                            sent: true,
                            bytes,
                        }));
                    }
                    McpAction::SendUserMessage { reply, .. } => {
                        let _ = reply.send(Ok(()));
                    }
                    McpAction::SpawnTask { reply, .. } => {
                        let _ = reply.send(Err("not supported".into()));
                    }
                    McpAction::CreateSession { reply, .. } => {
                        let _ = reply.send(Err("not supported".into()));
                    }
                    McpAction::HandoffSession { reply, .. } => {
                        let _ = reply.send(Err("not supported".into()));
                    }
                    McpAction::TranscribeAudio { reply, .. } => {
                        let _ = reply.send(Err("not supported".into()));
                    }
                }
            }
        });
        (tx, captured)
    }

    fn default_outcomes() -> (AppStartOutcome, AppStopOutcome, AppLogsOutcome) {
        (
            AppStartOutcome {
                task_id: "t-a".into(),
                terminal_id: "term-1".into(),
                command: "pnpm dev".into(),
                already_running: false,
            },
            AppStopOutcome {
                task_id: "t-a".into(),
                stopped: true,
                terminal_id: Some("term-1".into()),
            },
            AppLogsOutcome {
                task_id: "t-a".into(),
                terminal_id: Some("term-1".into()),
                running: true,
                exit_code: None,
                has_errors: false,
                error_lines: Vec::new(),
                output: "ready on http://localhost:3000\n".into(),
                bytes: 31,
            },
        )
    }

    // ---- verun_app_start ---------------------------------------------------

    #[tokio::test]
    async fn app_start_defaults_to_callers_task() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_start(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-a");
        assert_eq!(p["terminal_id"], "term-1");
        assert_eq!(p["command"], "pnpm dev");
        assert_eq!(p["already_running"], false);
        assert_eq!(captured.lock().await.starts, vec!["t-a".to_string()]);
    }

    #[tokio::test]
    async fn app_start_explicit_task_id_overrides_caller() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-b", "p-1", "beta", 2000)))
            .await
            .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let _ = dispatch(&ctx, call_app_start(json!({ "task_id": "t-b" }))).await;
        assert_eq!(captured.lock().await.starts, vec!["t-b".to_string()]);
    }

    #[tokio::test]
    async fn app_start_unknown_task_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (start, stop, logs) = default_outcomes();
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_start(json!({ "task_id": "t-ghost" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("t-ghost"));
    }

    #[tokio::test]
    async fn app_start_no_caller_no_task_id_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (start, stop, logs) = default_outcomes();
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_start(json!({}))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.to_lowercase().contains("task"));
    }

    #[tokio::test]
    async fn app_start_without_actions_channel_returns_internal_error() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_app_start(json!({}))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INTERNAL);
    }

    #[tokio::test]
    async fn app_start_already_running_propagates_flag() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (mut start, stop, logs) = default_outcomes();
        start.already_running = true;
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_start(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["already_running"], true);
    }

    // ---- verun_app_stop ----------------------------------------------------

    #[tokio::test]
    async fn app_stop_defaults_to_callers_task() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_stop(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-a");
        assert_eq!(p["stopped"], true);
        assert_eq!(p["terminal_id"], "term-1");
        assert_eq!(captured.lock().await.stops, vec!["t-a".to_string()]);
    }

    #[tokio::test]
    async fn app_stop_when_nothing_running_returns_stopped_false() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, mut stop, logs) = default_outcomes();
        stop.stopped = false;
        stop.terminal_id = None;
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_stop(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["stopped"], false);
        assert!(p["terminal_id"].is_null());
    }

    #[tokio::test]
    async fn app_stop_unknown_task_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (start, stop, logs) = default_outcomes();
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_stop(json!({ "task_id": "t-ghost" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("t-ghost"));
    }

    // ---- verun_app_logs ----------------------------------------------------

    #[tokio::test]
    async fn app_logs_defaults_to_callers_task_and_default_tail_bytes() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_logs(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["task_id"], "t-a");
        assert_eq!(p["running"], true);
        assert_eq!(p["terminal_id"], "term-1");
        assert!(p["output"].as_str().unwrap().contains("ready on"));
        assert_eq!(captured.lock().await.logs.len(), 1);
        let (tid, tb) = captured.lock().await.logs[0].clone();
        assert_eq!(tid, "t-a");
        assert_eq!(tb, DEFAULT_TAIL_BYTES);
    }

    #[tokio::test]
    async fn app_logs_clamps_tail_bytes_into_range() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let _ = dispatch(
            &ctx,
            call_app_logs(json!({ "tail_bytes": 999_999_999_i64 })),
        )
        .await;
        let _ = dispatch(&ctx, call_app_logs(json!({ "tail_bytes": 1 }))).await;
        let calls = captured.lock().await.logs.clone();
        assert_eq!(calls[0].1, MAX_TAIL_BYTES);
        assert_eq!(calls[1].1, MIN_TAIL_BYTES);
    }

    #[tokio::test]
    async fn app_logs_when_not_running_returns_running_false() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, mut logs) = default_outcomes();
        logs.running = false;
        logs.terminal_id = None;
        logs.output = String::new();
        logs.bytes = 0;
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_logs(json!({}))).await;
        let p = extract_payload(&resp);
        assert_eq!(p["running"], false);
        assert!(p["terminal_id"].is_null());
        assert_eq!(p["output"], "");
    }

    #[tokio::test]
    async fn app_logs_unknown_task_returns_invalid_params() {
        let pool = pool_with_schema().await;
        let (start, stop, logs) = default_outcomes();
        let (tx, _) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_app_logs(json!({ "task_id": "t-ghost" }))).await;
        let err = resp.error.expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("t-ghost"));
    }

    #[tokio::test]
    async fn tools_list_includes_app_tools() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_app_start"));
        assert!(tools.iter().any(|t| t["name"] == "verun_app_stop"));
        assert!(tools.iter().any(|t| t["name"] == "verun_app_restart"));
        assert!(tools.iter().any(|t| t["name"] == "verun_app_logs"));
        assert!(tools.iter().any(|t| t["name"] == "verun_app_send_input"));
    }

    #[test]
    fn strip_ansi_removes_csi_osc_and_cr() {
        let raw = "\x1b[31mERROR\x1b[0m: build failed\r\n\x1b]0;title\x07ok\n";
        assert_eq!(strip_ansi(raw), "ERROR: build failed\nok\n");
    }

    #[test]
    fn extract_error_lines_catches_build_and_runtime_errors() {
        let log = "vite v6.4.1 dev server\nready in 200ms\nTypeError: Cannot read properties of undefined\n    at App.tsx:12\nEADDRINUSE: port 3000 already in use\n";
        let errs = extract_error_lines(log, 10);
        assert_eq!(errs.len(), 2);
        assert!(errs[0].contains("TypeError"));
        assert!(errs[1].contains("EADDRINUSE"));
    }

    #[test]
    fn analyze_app_logs_reports_crashed_exit_code_and_errors() {
        let out = analyze_app_logs(
            "t-a",
            Some("term-1".into()),
            false,
            Some(1),
            "\x1b[31merror[E0425]: cannot find value `x`\x1b[0m\n",
            16384,
            false,
        );
        assert!(!out.running);
        assert_eq!(out.exit_code, Some(1));
        assert!(out.has_errors);
        assert_eq!(out.error_lines, vec!["error[E0425]: cannot find value `x`"]);
        assert!(!out.output.contains('\x1b'));
    }

    #[tokio::test]
    async fn app_restart_and_send_input_dispatch_cleanly() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (start, stop, logs) = default_outcomes();
        let (tx, captured) = spawn_capture_app_worker(start, stop, logs);
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };

        let restart_req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_app_restart", "arguments": {} }),
        };
        let r1 = dispatch(&ctx, restart_req).await;
        assert!(r1.error.is_none(), "{:?}", r1.error);
        let p1 = extract_payload(&r1);
        assert_eq!(p1["terminal_id"], "term-1");

        let input_req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(2)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_app_send_input", "arguments": { "input": "r", "append_newline": true } }),
        };
        let r2 = dispatch(&ctx, input_req).await;
        assert!(r2.error.is_none(), "{:?}", r2.error);
        let p2 = extract_payload(&r2);
        assert_eq!(p2["sent"], true);
        assert_eq!(captured.lock().await.restarts, vec!["t-a".to_string()]);
        assert_eq!(
            captured.lock().await.inputs,
            vec![("t-a".to_string(), "r".to_string(), true)]
        );
    }

    #[tokio::test]
    async fn socket_rebinds_when_stale_socket_file_exists() {
        let pool = pool_with_schema().await;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("v.sock");

        // Pre-create a stale file at the socket path - bind() would normally
        // fail with EADDRINUSE.
        std::fs::write(&socket, b"stale").unwrap();
        assert!(socket.exists());

        let pool_for_server = pool.clone();
        let socket_for_server = socket.clone();
        let server = tokio::spawn(async move {
            let _ = serve_socket(pool_for_server, socket_for_server, None).await;
        });

        // Give the listener time to bind.
        for _ in 0..100 {
            if tokio::net::UnixStream::connect(&socket).await.is_ok() {
                server.abort();
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("server failed to rebind over stale socket");
    }

    // ----------------------------------------------------------------------
    // verun_list_sessions
    // ----------------------------------------------------------------------

    fn call_list_sessions(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_list_sessions", "arguments": args }),
        }
    }

    #[tokio::test]
    async fn tools_list_includes_verun_list_sessions() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_list_sessions"));
    }

    #[tokio::test]
    async fn list_sessions_defaults_to_caller_task_and_excludes_closed() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        // running session
        process_write(
            &pool,
            DbWrite::CreateSession(session("s-running", "t-a", 2000)),
        )
        .await
        .unwrap();
        // closed session
        let mut closed = session("s-closed", "t-a", 1500);
        closed.status = "closed".into();
        closed.closed_at = Some(2500);
        process_write(&pool, DbWrite::CreateSession(closed))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-closed".into(),
                closed_at: 2500,
            },
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_sessions(json!({}))).await;
        let payload: Value =
            serde_json::from_str(resp.result.unwrap()["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let items = payload["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["session_id"], "s-running");
        assert_eq!(items[0]["status"], "running");
        // Trimmed projection: should include these fields, omit token columns.
        assert!(items[0].get("agent_type").is_some());
        assert!(items[0].get("started_at").is_some());
        assert!(items[0].get("input_tokens").is_none());
    }

    #[tokio::test]
    async fn list_sessions_includes_closed_when_requested() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-r", "t-a", 2000)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(session("s-c", "t-a", 1500)))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-c".into(),
                closed_at: 2500,
            },
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_sessions(json!({ "include_closed": true }))).await;
        let payload: Value =
            serde_json::from_str(resp.result.unwrap()["content"][0]["text"].as_str().unwrap())
                .unwrap();
        let items = payload["items"].as_array().unwrap();
        let ids: Vec<&str> = items
            .iter()
            .map(|i| i["session_id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"s-r"));
        assert!(ids.contains(&"s-c"));
    }

    #[tokio::test]
    async fn list_sessions_unknown_task_returns_helpful_error() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_sessions(json!({ "task_id": "t-nope" }))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("verun_list_tasks"));
    }

    #[tokio::test]
    async fn list_sessions_without_caller_or_task_id_errors() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_sessions(json!({}))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("VERUN_TASK_ID"));
    }

    // ----------------------------------------------------------------------
    // verun_create_session
    // ----------------------------------------------------------------------

    fn call_create_session(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_create_session", "arguments": args }),
        }
    }

    #[tokio::test]
    async fn tools_list_includes_verun_create_session() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_create_session"));
    }

    #[tokio::test]
    async fn create_session_unknown_agent_type_rejected() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        let (tx, _rx) = mpsc::channel::<McpAction>(1);
        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_create_session(json!({ "agent_type": "bogus" }))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("unknown agent_type"));
    }

    #[tokio::test]
    async fn create_session_accepts_every_harness_verun_supports() {
        for kind in crate::agent::AgentKind::all() {
            let pool = pool_with_schema().await;
            process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
                .await
                .unwrap();
            process_write(&pool, DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)))
                .await
                .unwrap();
            let (tx, mut rx) = mpsc::channel::<McpAction>(1);
            tokio::spawn(async move {
                if let Some(McpAction::CreateSession { task_id, agent_type, model, reply, .. }) = rx.recv().await {
                    let _ = reply.send(Ok(CreateSessionOutcome {
                        task_id,
                        session_id: "s-new".into(),
                        agent_type,
                        model,
                        initial_message_delivered: false,
                    }));
                }
            });
            let ctx = McpContext { pool, caller_task_id: Some("t-a".into()), actions: Some(tx) };
            let resp = dispatch(&ctx, call_create_session(json!({ "agent_type": kind.as_str() }))).await;
            assert!(resp.error.is_none(), "{}: {:?}", kind.as_str(), resp.error);
        }
    }

    #[test]
    fn create_session_schema_lists_every_harness() {
        let schema = tool_schema_create_session();
        let listed: Vec<&str> = schema["inputSchema"]["properties"]["agent_type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for kind in crate::agent::AgentKind::all() {
            assert!(listed.contains(&kind.as_str()), "missing {}", kind.as_str());
        }
        let spawn = tool_schema_spawn_task();
        let listed: Vec<&str> = spawn["inputSchema"]["properties"]["agent_type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for kind in crate::agent::AgentKind::all() {
            assert!(listed.contains(&kind.as_str()), "spawn missing {}", kind.as_str());
        }
        let handoff = tool_schema_handoff_session();
        let listed: Vec<&str> = handoff["inputSchema"]["properties"]["target_agent_type"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for kind in crate::agent::AgentKind::all() {
            assert!(listed.contains(&kind.as_str()), "handoff missing {}", kind.as_str());
        }
    }

    #[tokio::test]
    async fn create_session_empty_initial_message_rejected() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        let (tx, _rx) = mpsc::channel::<McpAction>(1);
        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_create_session(json!({ "initial_message": "   " })),
        )
        .await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("must not be empty"));
    }

    #[tokio::test]
    async fn create_session_unknown_task_returns_helpful_error() {
        let pool = pool_with_schema().await;
        let (tx, _rx) = mpsc::channel::<McpAction>(1);
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(&ctx, call_create_session(json!({ "task_id": "t-nope" }))).await;
        let err = resp.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("verun_list_tasks"));
    }

    #[tokio::test]
    async fn create_session_dispatches_action_to_worker() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::CreateSession(session("s-prev", "t-a", 1500)),
        )
        .await
        .unwrap();

        let (tx, mut rx) = mpsc::channel::<McpAction>(2);
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                if let McpAction::CreateSession {
                    task_id,
                    agent_type,
                    model,
                    initial_message,
                    reply,
                } = a
                {
                    let _ = reply.send(Ok(CreateSessionOutcome {
                        task_id,
                        session_id: "s-new".into(),
                        agent_type,
                        model,
                        initial_message_delivered: initial_message.is_some(),
                    }));
                }
            }
        });

        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_create_session(json!({ "initial_message": "hello fresh" })),
        )
        .await;
        let payload: Value =
            serde_json::from_str(resp.result.unwrap()["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["task_id"], "t-a");
        assert_eq!(payload["session_id"], "s-new");
        assert_eq!(payload["initial_message_delivered"], true);
    }

    #[test]
    fn new_session_send_params_carry_account() {
        let fresh_task = task("t-a", "p-1", "alpha", 1000);
        let mut fresh_session = session("s-new", "t-a", 2000);
        fresh_session.account_id = Some("a1".into());

        let params = send_params_for_new_session(
            &fresh_task,
            &fresh_session,
            "/tmp/p-1".into(),
            "hello".into(),
        );

        assert_eq!(params.account_id, fresh_session.account_id);
        assert_eq!(params.account_id.as_deref(), Some("a1"));
    }

    #[test]
    fn new_session_send_params_for_a_default_session_have_no_account() {
        let fresh_task = task("t-a", "p-1", "alpha", 1000);
        let fresh_session = session("s-new", "t-a", 2000);

        let params = send_params_for_new_session(
            &fresh_task,
            &fresh_session,
            "/tmp/p-1".into(),
            "hello".into(),
        );

        assert_eq!(params.account_id, None);
    }

    #[test]
    fn new_session_send_params_describe_the_first_external_turn() {
        let mut fresh_task = task("t-a", "p-1", "alpha", 1000);
        fresh_task.port_offset = 3;
        let mut fresh_session = session("s-new", "t-a", 2000);
        fresh_session.agent_type = "codex".into();
        fresh_session.model = Some("gpt-5".into());

        let params = send_params_for_new_session(
            &fresh_task,
            &fresh_session,
            "/repo/p-1".into(),
            "hello".into(),
        );

        assert_eq!(params.session_id, "s-new");
        assert_eq!(params.task_id, "t-a");
        assert_eq!(params.project_id, "p-1");
        assert_eq!(params.worktree_path, fresh_task.worktree_path);
        assert_eq!(params.repo_path, "/repo/p-1");
        assert_eq!(params.port_offset, 3);
        assert_eq!(params.trust_level, crate::policy::TrustLevel::Normal);
        assert_eq!(params.message, "hello");
        assert_eq!(params.resume_session_id, None);
        assert!(params.attachments.is_empty());
        assert_eq!(params.model.as_deref(), Some("gpt-5"));
        assert!(!params.plan_mode && !params.thinking_mode && !params.fast_mode);
        assert_eq!(params.task_name, fresh_task.name);
        assert_eq!(params.agent_type, "codex");
        assert!(params.external);
        assert_eq!(params.wakeup_reason, None);
    }

    // -- verun_handoff_session --

    fn call_handoff(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_handoff_session", "arguments": args }),
        }
    }

    /// Task `t-a` with a Claude session `s-prev` and, newer, `s-latest`.
    async fn handoff_ctx(actions: Option<mpsc::Sender<McpAction>>) -> McpContext {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)))
            .await
            .unwrap();
        for (id, at) in [("s-prev", 1500), ("s-latest", 1600)] {
            process_write(&pool, DbWrite::CreateSession(session(id, "t-a", at)))
                .await
                .unwrap();
        }
        McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions,
        }
    }

    type CapturedHandoffs =
        std::sync::Arc<tokio::sync::Mutex<Vec<(String, String, Option<String>)>>>;

    /// A worker that answers every handoff and records what it was asked.
    fn handoff_worker() -> (mpsc::Sender<McpAction>, CapturedHandoffs) {
        let (tx, mut rx) = mpsc::channel::<McpAction>(2);
        let seen: CapturedHandoffs = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let seen_w = seen.clone();
        tokio::spawn(async move {
            while let Some(a) = rx.recv().await {
                if let McpAction::HandoffSession {
                    source_session_id,
                    target_agent_type,
                    note,
                    reply,
                    ..
                } = a
                {
                    seen_w
                        .lock()
                        .await
                        .push((source_session_id, target_agent_type.clone(), note));
                    let _ = reply.send(Ok(HandoffOutcome {
                        task_id: "t-a".into(),
                        session_id: "s-new".into(),
                        agent_type: target_agent_type,
                        included_turns: 3,
                        omitted_turns: 1,
                        transcript_path: Some("/data/handoffs/s-new.md".into()),
                        delivered: true,
                    }));
                }
            }
        });
        (tx, seen)
    }

    #[tokio::test]
    async fn tools_list_includes_verun_handoff_session() {
        let ctx = handoff_ctx(None).await;
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let tools = dispatch(&ctx, req).await.result.unwrap()["tools"]
            .as_array()
            .cloned()
            .unwrap();
        let tool = tools
            .iter()
            .find(|t| t["name"] == "verun_handoff_session")
            .expect("tool listed");
        assert_eq!(tool["inputSchema"]["required"], json!(["target_agent_type"]));
    }

    #[tokio::test]
    async fn handoff_requires_a_target() {
        let (tx, _) = handoff_worker();
        let ctx = handoff_ctx(Some(tx)).await;
        let err = dispatch(&ctx, call_handoff(json!({}))).await.error.unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("target_agent_type"));
    }

    #[tokio::test]
    async fn handoff_rejects_unknown_and_same_harness() {
        let (tx, _) = handoff_worker();
        let ctx = handoff_ctx(Some(tx)).await;
        let err = dispatch(&ctx, call_handoff(json!({ "target_agent_type": "bogus" })))
            .await
            .error
            .unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("unknown agent_type"));
        let err = dispatch(&ctx, call_handoff(json!({ "target_agent_type": "claude" })))
            .await
            .error
            .unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("different harness"), "{}", err.message);
    }

    #[tokio::test]
    async fn handoff_defaults_to_the_latest_session_of_the_caller_task() {
        let (tx, seen) = handoff_worker();
        let ctx = handoff_ctx(Some(tx)).await;
        let resp = dispatch(
            &ctx,
            call_handoff(json!({ "target_agent_type": "codex", "note": "focus on tests" })),
        )
        .await;
        let payload: Value =
            serde_json::from_str(resp.result.unwrap()["content"][0]["text"].as_str().unwrap())
                .unwrap();
        assert_eq!(payload["session_id"], "s-new");
        assert_eq!(payload["source_session_id"], "s-latest");
        assert_eq!(payload["agent"], "codex");
        assert_eq!(payload["delivered"], true);
        assert_eq!(payload["transcript_path"], "/data/handoffs/s-new.md");
        assert_eq!(
            seen.lock().await.as_slice(),
            &[(
                "s-latest".to_string(),
                "codex".to_string(),
                Some("focus on tests".to_string())
            )]
        );
    }

    #[tokio::test]
    async fn handoff_uses_an_explicit_session() {
        let (tx, seen) = handoff_worker();
        let ctx = handoff_ctx(Some(tx)).await;
        let resp = dispatch(
            &ctx,
            call_handoff(json!({ "target_agent_type": "antigravity", "session_id": "s-prev" })),
        )
        .await;
        assert!(resp.error.is_none(), "{:?}", resp.error);
        assert_eq!(seen.lock().await[0].0, "s-prev");
    }

    #[tokio::test]
    async fn handoff_unknown_session_is_a_helpful_error() {
        let (tx, _) = handoff_worker();
        let ctx = handoff_ctx(Some(tx)).await;
        let err = dispatch(
            &ctx,
            call_handoff(json!({ "target_agent_type": "codex", "session_id": "s-nope" })),
        )
        .await
        .error
        .unwrap();
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("verun_list_sessions"));
    }

    #[test]
    fn handoff_first_turn_attaches_the_packet_and_sends_the_note() {
        let attachment = crate::task::AttachmentRef {
            hash: "h1".into(),
            mime_type: "text/markdown".into(),
            name: "Handoff from Claude Code.md".into(),
            size: 6,
        };
        let (msg, atts) = handoff_first_turn(&attachment, "PACKET", Some("  focus on tests ".into()));
        assert_eq!(msg, "focus on tests");
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].hash, "h1");
        assert_eq!(atts[0].name, "Handoff from Claude Code.md");
        assert_eq!(atts[0].mime_type, "text/markdown");
        assert_eq!(atts[0].data, b"PACKET");
        let (msg, _) = handoff_first_turn(&attachment, "PACKET", None);
        assert_eq!(msg, "");
    }

    fn call_list_projects() -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_list_projects", "arguments": {} }),
        }
    }

    fn call_transcribe_audio(args: Value) -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/call".into(),
            params: json!({ "name": "verun_transcribe_audio", "arguments": args }),
        }
    }

    #[tokio::test]
    async fn tools_list_includes_verun_list_projects_and_transcribe_audio() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };
        let req = JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(json!(1)),
            method: "tools/list".into(),
            params: json!({}),
        };
        let resp = dispatch(&ctx, req).await;
        let tools = resp.result.unwrap()["tools"].as_array().cloned().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "verun_list_projects"));
        assert!(tools.iter().any(|t| t["name"] == "verun_transcribe_audio"));
    }

    #[tokio::test]
    async fn list_projects_returns_all_projects_and_marks_current() {
        let pool = pool_with_schema().await;
        let mut p2 = project("p-2", "Backend");
        p2.base_branch = "develop".into();
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Frontend")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(p2))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::UpdateProjectDefaultAgent {
                id: "p-2".into(),
                default_agent_type: "codex".into(),
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_projects()).await;
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let payload = extract_payload(&resp);
        let projects = payload["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 2);

        let p1_row = projects.iter().find(|p| p["project_id"] == "p-1").unwrap();
        assert_eq!(p1_row["name"], "Frontend");
        assert_eq!(p1_row["repo_path"], "/tmp/p-1");
        assert_eq!(p1_row["base_branch"], "main");
        assert_eq!(p1_row["default_agent_type"], "claude");
        assert_eq!(p1_row["is_current"], true);

        let p2_row = projects.iter().find(|p| p["project_id"] == "p-2").unwrap();
        assert_eq!(p2_row["name"], "Backend");
        assert_eq!(p2_row["base_branch"], "develop");
        assert_eq!(p2_row["default_agent_type"], "codex");
        assert_eq!(p2_row["is_current"], false);
    }

    #[tokio::test]
    async fn spawn_task_resolves_project_by_name_and_repo_path() {
        let pool = pool_with_schema().await;
        let p2 = project("p-2", "Pure Rose");
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Verun")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(p2))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::UpdateProjectDefaultAgent {
                id: "p-2".into(),
                default_agent_type: "codex".into(),
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool: pool.clone(),
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };

        // By case-insensitive name via `project` alias; inherits target project's default agent
        let resp = dispatch(&ctx, call_spawn_task(json!({ "project": "pure rose" }))).await;
        assert!(resp.error.is_none(), "{:?}", resp.error);

        // By repo_path with trailing slash via `project_id`
        let resp2 = dispatch(&ctx, call_spawn_task(json!({ "project_id": "/tmp/p-2/" }))).await;
        assert!(resp2.error.is_none(), "{:?}", resp2.error);

        let calls = captured.lock().await;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].project_id, "p-2");
        assert_eq!(calls[0].agent_type, "codex");
        assert_eq!(calls[1].project_id, "p-2");
    }

    #[tokio::test]
    async fn spawn_task_ambiguous_project_name_returns_invalid_params_with_ids() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Web")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "web")))
            .await
            .unwrap();

        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let err = dispatch(&ctx, call_spawn_task(json!({ "project": "Web" })))
            .await
            .error
            .expect("expected ambiguity error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("p-1") && err.message.contains("p-2"), "got: {}", err.message);
    }

    #[tokio::test]
    async fn spawn_task_rejects_conflicting_project_and_project_id() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "Two")))
            .await
            .unwrap();

        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let err = dispatch(
            &ctx,
            call_spawn_task(json!({ "project": "One", "project_id": "p-2" })),
        )
        .await
        .error
        .expect("expected conflict error");
        assert_eq!(err.code, E_INVALID_PARAMS);
    }

    #[tokio::test]
    async fn spawn_task_unknown_project_suggests_verun_list_projects() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Alpha")))
            .await
            .unwrap();
        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let err = dispatch(&ctx, call_spawn_task(json!({ "project": "missing" })))
            .await
            .error
            .expect("expected error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(
            err.message.contains("verun_list_projects"),
            "got: {}",
            err.message
        );
    }

    #[tokio::test]
    async fn spawn_task_rejects_invalid_workspace_mode() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Alpha")))
            .await
            .unwrap();
        let (tx, _) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let err = dispatch(
            &ctx,
            call_spawn_task(json!({ "project": "p-1", "workspace": "bogus" })),
        )
        .await
        .error
        .expect("expected invalid workspace error");
        assert_eq!(err.code, E_INVALID_PARAMS);
        assert!(err.message.contains("worktree") && err.message.contains("project"));
    }

    #[tokio::test]
    async fn list_tasks_can_filter_by_project_name_or_id() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "App One")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(project("p-2", "App Two")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-b", "p-2", "beta", 2000)),
        )
        .await
        .unwrap();

        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: None,
        };
        let resp = dispatch(&ctx, call_list_tasks(json!({ "project": "app two" }))).await;
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let payload = extract_payload(&resp);
        let items = payload["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["task_id"], "t-b");
    }

    #[tokio::test]
    async fn transcribe_audio_validates_required_path_and_language() {
        let pool = pool_with_schema().await;
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: None,
        };

        let missing_path = dispatch(&ctx, call_transcribe_audio(json!({})))
            .await
            .error
            .expect("missing path must fail");
        assert_eq!(missing_path.code, E_INVALID_PARAMS);

        let blank_path = dispatch(&ctx, call_transcribe_audio(json!({ "path": "   " })))
            .await
            .error
            .expect("blank path must fail");
        assert_eq!(blank_path.code, E_INVALID_PARAMS);

        let bad_lang = dispatch(
            &ctx,
            call_transcribe_audio(json!({ "path": "/tmp/a.wav", "language": "zz" })),
        )
        .await
        .error
        .expect("unknown language must fail");
        assert_eq!(bad_lang.code, E_INVALID_PARAMS);
        assert!(bad_lang.message.contains("en"), "got: {}", bad_lang.message);
    }

    #[tokio::test]
    async fn spawn_task_passes_workspace_project_and_model_to_worker() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Alpha")))
            .await
            .unwrap();
        let (tx, captured) = spawn_capture_spawn_worker(outcome("t-new", "s-new"));
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_spawn_task(json!({
                "project": "Alpha",
                "workspace": "project",
                "model": "claude-opus-5-6",
                "initial_message": "hello"
            })),
        )
        .await;
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let calls = captured.lock().await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].project_id, "p-1");
        assert!(calls[0].use_project_folder);
        assert_eq!(calls[0].model.as_deref(), Some("claude-opus-5-6"));
    }

    #[tokio::test]
    async fn transcribe_audio_resolves_relative_path_and_returns_transcript() {
        let pool = pool_with_schema().await;
        process_write(&pool, DbWrite::InsertProject(project("p-1", "Alpha")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertTask(task("t-a", "p-1", "alpha", 1000)),
        )
        .await
        .unwrap();

        let captured: std::sync::Arc<
            tokio::sync::Mutex<Vec<(PathBuf, Option<crate::voice::catalog::Language>)>>,
        > = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let captured_w = captured.clone();
        let (tx, mut rx) = mpsc::channel::<McpAction>(4);
        tokio::spawn(async move {
            while let Some(action) = rx.recv().await {
                if let McpAction::TranscribeAudio {
                    path,
                    language,
                    reply,
                } = action
                {
                    captured_w.lock().await.push((path.clone(), language));
                    let _ = reply.send(Ok(TranscribeAudioOutcome {
                        text: "hello from local whisper".into(),
                        path: path.to_string_lossy().into_owned(),
                        duration_seconds: 3.25,
                        language: language
                            .map(|l| l.code().to_string())
                            .unwrap_or_else(|| "en".into()),
                    }));
                }
            }
        });

        let ctx = McpContext {
            pool,
            caller_task_id: Some("t-a".into()),
            actions: Some(tx),
        };
        let resp = dispatch(
            &ctx,
            call_transcribe_audio(json!({ "path": "clips/note.m4a", "language": "FR" })),
        )
        .await;
        assert!(resp.error.is_none(), "{:?}", resp.error);
        let payload = extract_payload(&resp);
        assert_eq!(payload["text"], "hello from local whisper");
        assert_eq!(
            payload["path"],
            "/tmp/p-1/.verun/worktrees/alpha/clips/note.m4a"
        );
        assert_eq!(payload["duration_seconds"], 3.25);
        assert_eq!(payload["language"], "fr");

        let seen = captured.lock().await;
        assert_eq!(seen.len(), 1);
        assert_eq!(
            seen[0].0,
            PathBuf::from("/tmp/p-1/.verun/worktrees/alpha/clips/note.m4a")
        );
        assert_eq!(seen[0].1, Some(crate::voice::catalog::Language::Fr));
    }

    #[tokio::test]
    async fn transcribe_audio_propagates_worker_error() {
        let pool = pool_with_schema().await;
        let (tx, mut rx) = mpsc::channel::<McpAction>(4);
        tokio::spawn(async move {
            while let Some(action) = rx.recv().await {
                if let McpAction::TranscribeAudio { reply, .. } = action {
                    let _ = reply.send(Err("Whisper model is not installed.".into()));
                }
            }
        });
        let ctx = McpContext {
            pool,
            caller_task_id: None,
            actions: Some(tx),
        };
        let err = dispatch(&ctx, call_transcribe_audio(json!({ "path": "/tmp/a.m4a" })))
            .await
            .error
            .expect("expected worker error");
        assert_eq!(err.code, E_INTERNAL);
        assert!(err.message.contains("Whisper model is not installed"));
    }
}
