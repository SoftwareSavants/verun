use crate::claude_home::ClaudeHome;
use crate::db::{DbWrite, DbWriteTx};
use crate::policy::{self, PolicyDecision, TrustLevel};
use crate::snapshots;
use crate::task::{
    AgentStdin, AgentStdout, ApprovalResponse, PendingApprovalEntry, PendingApprovalMeta,
    PendingApprovals, PendingControlResponses,
};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(test)]
use tokio::process::ChildStdin;
use tokio::sync::Mutex as TokioMutex;

const FLUSH_INTERVAL: Duration = Duration::from_millis(30);
/// Coalesce streamed UI deltas before writing a `verun_items` row to SQLite.
/// Keeps UI live at 30 ms while collapsing ~33 delta flushes per second into
/// a single SQLite row (and flushing immediately on turn end / approvals / exit).
const PERSIST_INTERVAL: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------
// Events emitted to the frontend
// ---------------------------------------------------------------------------

/// Structured output event — each item is a rendered piece of Claude's response
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOutputEvent {
    pub session_id: String,
    pub items: Vec<OutputItem>,
}

/// A single piece of structured output
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum OutputItem {
    /// Assistant text content
    #[serde(rename_all = "camelCase")]
    Text { text: String },

    /// Thinking/reasoning content
    #[serde(rename_all = "camelCase")]
    Thinking { text: String },

    /// Tool use started
    #[serde(rename_all = "camelCase")]
    ToolStart {
        tool: String,
        input: String,
        /// The tool_use id, when the agent reports one. Lets the frontend tie
        /// an Agent call to its subagent's items, progress and result.
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },

    /// Tool result
    #[serde(rename_all = "camelCase")]
    ToolResult {
        text: String,
        is_error: bool,
        /// The tool_use id this result answers, when reported.
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
    },

    /// An item produced by a Claude subagent. Claude tags a subagent's
    /// messages with `parent_tool_use_id` (the Agent call that spawned it);
    /// wrapping keeps them out of the main agent's list.
    #[serde(rename_all = "camelCase")]
    Subagent {
        parent_tool_use_id: String,
        item: Box<OutputItem>,
    },

    /// Live state of a background task (subagent or background shell), from
    /// Claude's `task_started` / `task_progress` / `task_updated` /
    /// `task_notification` events.
    AgentProgress(AgentProgress),

    /// System/status message
    #[serde(rename_all = "camelCase")]
    System { text: String },

    /// Conversation compaction boundary emitted by Claude Code (`system.compact_boundary`).
    #[serde(rename_all = "camelCase")]
    CompactBoundary {
        #[serde(skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        pre_tokens: Option<u64>,
    },

    /// Provider error (API failure, auth, overload, prompt-too-long, etc.).
    /// Carries the human message plus the raw source JSON so the frontend
    /// can show a persistent retry banner with an expandable details panel.
    #[serde(rename_all = "camelCase")]
    ErrorMessage {
        message: String,
        raw: Option<String>,
    },

    /// Turn completed
    #[serde(rename_all = "camelCase")]
    TurnEnd {
        status: String,
        cost: Option<f64>,
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cache_read_tokens: Option<u64>,
        cache_write_tokens: Option<u64>,
        error: Option<String>,
    },

    /// Per-turn snapshot marker — frontend attaches the message uuid to the
    /// most recent assistant block so the "fork from here" affordance has a
    /// stable identifier to send back to the backend.
    #[serde(rename_all = "camelCase")]
    TurnSnapshot { message_uuid: String },

    /// A user-style message that originated outside the UI (e.g. an agent
    /// sending via the MCP `verun_send_message` tool). The frontend
    /// optimistically inserts UI-sent messages on submit, so this variant
    /// is only emitted for messages it didn't witness locally.
    #[serde(rename_all = "camelCase")]
    UserMessage {
        text: String,
        timestamp: Option<i64>,
        /// Set when Verun's wakeup scheduler synthesised this turn (issue #230).
        /// Carries the `reason` field from the original `ScheduleWakeup` tool
        /// call so the frontend can render a system marker rather than a green
        /// user bubble. `Some("")` is treated like `Some("<no reason>")` and
        /// still triggers the wakeup rendering.
        #[serde(skip_serializing_if = "Option::is_none")]
        wakeup_reason: Option<String>,
    },

    /// Codex plan-mode update. Carries the current checklist and an optional
    /// explanation string. Emitted from `turn/plan/updated` notifications;
    /// the frontend renders this as a plan card distinct from assistant text.
    #[serde(rename_all = "camelCase")]
    PlanUpdate {
        items: Vec<PlanStep>,
        explanation: Option<String>,
    },

    /// Per-turn unified diff update. Emitted from `turn/diff/updated`; the
    /// frontend renders a diff badge that expands to show the patch.
    #[serde(rename_all = "camelCase")]
    DiffUpdate { diff: String },

    /// Live-streaming chunk of a Codex plan-mode `<proposed_plan>` body.
    /// Emitted from `item/plan/delta`; the frontend accumulates these into a
    /// plan viewer that pops open on first delta. Deltas are NOT written to
    /// the chat transcript (the authoritative text arrives via
    /// `CodexPlanReady`).
    #[serde(rename_all = "camelCase")]
    CodexPlanDelta { item_id: String, delta: String },

    /// Authoritative completion of a Codex plan item. Emitted from
    /// `item/completed` with `type: "plan"`. `filePath` points at the
    /// persisted `.md` file (written under `<worktree>/.verun/plans/`) that
    /// the frontend can re-read on session restore.
    #[serde(rename_all = "camelCase")]
    CodexPlanReady {
        item_id: String,
        text: String,
        file_path: Option<String>,
    },

    /// User message replayed from a Claude JSONL transcript (terminal mode).
    /// Normal sends go through `persist_verun_user_message` and the frontend
    /// adds the bubble optimistically, so Rust only emits this variant when
    /// tailing the on-disk transcript for a PTY-backed session.
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)] // constructed by the transcript tailer in the next phase
    TranscriptUserMessage {
        text: String,
        /// Mirrors the CLI's `isMeta` flag on JSONL user turns. True for
        /// CLI-synthesised follow-ups (e.g. ScheduleWakeup in terminal mode).
        /// Defaults to false so existing call sites stay correct.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_meta: bool,
    },

    /// Pasted-image attachment carried alongside a transcript user message.
    /// Holds the still-base64 data straight from the JSONL so the driver can
    /// decode it once and write it to the blob store. The driver consumes
    /// these locally — they are filtered out before the live `session-output`
    /// emit so the frontend never sees the raw payload over IPC.
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)] // constructed by the transcript tailer
    UserAttachment { mime: String, data_b64: String },

    /// Raw line (fallback for unrecognized events)
    #[serde(rename_all = "camelCase")]
    Raw { text: String },
}

/// One task event's view of a Claude background task. Every field but the
/// task id is optional: each event carries only what it knows, and later
/// events win field by field (see `merge`).
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProgress {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_backgrounded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_uses: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_tool_name: Option<String>,
    /// The step the agent is on now. `task_progress` sends it as its
    /// `description` ("Running Confirm the revert"), not the task's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
}

impl AgentProgress {
    /// Parse a `system` task event; None for any other event.
    fn from_task_event(v: &serde_json::Value) -> Option<Self> {
        let subtype = v.get("subtype").and_then(|s| s.as_str())?;
        if !matches!(subtype, "task_started" | "task_progress" | "task_updated" | "task_notification") {
            return None;
        }
        let task_id = v.get("task_id").and_then(|t| t.as_str())?.to_string();
        let patch = v.get("patch");
        let field = |key: &str| {
            v.get(key)
                .or_else(|| patch.and_then(|p| p.get(key)))
                .and_then(|x| x.as_str())
                .filter(|x| !x.is_empty())
                .map(str::to_string)
        };
        let usage = |key: &str| {
            v.get("usage")
                .or_else(|| patch.and_then(|p| p.get("usage")))
                .and_then(|u| u.get(key))
                .and_then(|x| x.as_u64())
        };
        let status = match subtype {
            "task_started" => Some("running".to_string()),
            "task_progress" => None,
            "task_notification" => Some(field("status").unwrap_or_else(|| "completed".into())),
            _ => field("status"),
        };
        let finished = status.as_deref().is_some_and(|s| s != "running" && s != "pending");
        Some(Self {
            task_id,
            tool_use_id: field("tool_use_id"),
            task_type: field("task_type"),
            description: field("description").filter(|_| subtype != "task_progress"),
            activity: field("description")
                .filter(|_| subtype == "task_progress")
                .map(|d| d.strip_prefix("Running ").map(str::to_string).unwrap_or(d)),
            subagent_type: field("subagent_type"),
            is_backgrounded: v
                .get("is_backgrounded")
                .or_else(|| patch.and_then(|p| p.get("is_backgrounded")))
                .and_then(|b| b.as_bool()),
            total_tokens: usage("total_tokens"),
            tool_uses: usage("tool_uses"),
            duration_ms: usage("duration_ms"),
            last_tool_name: field("last_tool_name"),
            summary: field("summary"),
            error: field("error"),
            started_at: (subtype == "task_started").then(epoch_ms),
            ended_at: finished.then(epoch_ms),
            status,
        })
    }

    /// Fold a newer event for the same task into this one.
    fn merge(&mut self, newer: AgentProgress) {
        // A start begins a new run (an agent resumed with SendMessage):
        // nothing from the previous one carries over.
        if newer.started_at.is_some() {
            *self = newer;
            return;
        }
        macro_rules! take {
            ($($f:ident),*) => { $( if newer.$f.is_some() { self.$f = newer.$f; } )* };
        }
        take!(
            tool_use_id, task_type, description, subagent_type, status, is_backgrounded,
            total_tokens, tool_uses, duration_ms, last_tool_name, activity, summary, error, started_at, ended_at
        );
    }
}

/// One row in a Codex plan-mode checklist.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanStep {
    pub status: String,
    pub step: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatusEvent {
    pub session_id: String,
    pub status: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNameEvent {
    pub session_id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumeIdEvent {
    pub session_id: String,
    pub resume_session_id: String,
}

/// MCP server statuses reported in Claude's `system/init`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServersEvent {
    pub session_id: String,
    pub servers: Vec<crate::claude_control::McpServerStatus>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskNameEvent {
    pub task_id: String,
    pub name: String,
}

/// Emitted to frontend when local git state may have changed.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusChangedEvent {
    pub task_id: String,
    pub remote_likely_changed: bool,
}

/// Emitted to frontend when cached GitHub remote state is invalidated.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRemoteInvalidatedEvent {
    pub task_id: String,
    pub scopes: Vec<String>,
}

/// Emitted to frontend with debug info about GitHub cache/fetch activity.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRemoteDebugEvent {
    pub task_id: String,
    pub scope: String,
    pub stage: String,
    pub mode: Option<String>,
    pub cache_state: Option<String>,
    pub from_cache: Option<bool>,
    pub duration_ms: Option<u64>,
    pub detail: Option<String>,
    pub emitted_at: i64,
}

/// Emitted to frontend when a task's hook starts, completes, or fails
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupHookEvent {
    pub task_id: String,
    pub status: String,
    pub error: Option<String>,
    pub terminal_id: Option<String>,
    pub hook_type: Option<String>,
}

/// Emitted to frontend when Claude needs tool approval
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalEvent {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<crate::claude_control::ApprovalPrompt>,
    /// The tool_use id being approved, so a subagent's request can be traced
    /// to its agent block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApprovalResolvedEvent {
    pub request_id: String,
    pub session_id: String,
}

/// The tool_use id a `can_use_tool` control request asks about.
fn request_tool_use_id(request: &serde_json::Value) -> Option<String> {
    request
        .get("tool_use_id")
        .and_then(|i| i.as_str())
        .filter(|i| !i.is_empty())
        .map(str::to_string)
}

/// Emitted to frontend with subscription rate limit info
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RateLimitInfoEvent {
    pub session_id: String,
    /// Limits belong to the account the session runs on, not to the session:
    /// the UI keeps one entry per `accounts::account_key`.
    pub account_key: String,
    /// Quota decision reported by Claude (`"allowed"`, `"allowed_warning"`, `"rejected"`).
    pub status: String,
    pub resets_at: i64,
    pub overage_resets_at: i64,
    pub rate_limit_type: String,
    pub overage_status: String,
    pub is_using_overage: bool,
}

impl RateLimitInfoEvent {
    /// Reads the `rate_limit_info` object of a `rate_limit_event` line. What
    /// the line leaves out is zero, empty or false.
    fn from_info(session_id: &str, account_key: &str, info: &serde_json::Value) -> Self {
        Self {
            session_id: session_id.to_string(),
            account_key: account_key.to_string(),
            status: info
                .get("status")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string(),
            resets_at: info.get("resetsAt").and_then(|r| r.as_i64()).unwrap_or(0),
            overage_resets_at: info
                .get("overageResetsAt")
                .and_then(|r| r.as_i64())
                .unwrap_or(0),
            rate_limit_type: info
                .get("rateLimitType")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string(),
            overage_status: info
                .get("overageStatus")
                .and_then(|r| r.as_str())
                .unwrap_or("")
                .to_string(),
            is_using_overage: info
                .get("isUsingOverage")
                .and_then(|r| r.as_bool())
                .unwrap_or(false),
        }
    }
}

/// Emitted when a Claude session on the Auto tier runs without Claude's auto
/// mode (its model or account can't use it): it runs in the default mode, and
/// Verun asks for what auto mode would have decided. The UI says so once.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoModeUnavailableEvent {
    pub session_id: String,
    /// What gave it away (the CLI's refusal, or the mode a turn started in).
    pub reason: Option<String>,
}

pub const AUTO_MODE_UNAVAILABLE_EVENT: &str = "claude-auto-mode-unavailable";

pub fn emit_auto_mode_unavailable(app: &AppHandle, session_id: &str, reason: Option<String>) {
    eprintln!(
        "[verun][{session_id}] Claude's auto mode is unavailable: {}",
        reason.as_deref().unwrap_or("no reason given")
    );
    let _ = app.emit(
        AUTO_MODE_UNAVAILABLE_EVENT,
        AutoModeUnavailableEvent {
            session_id: session_id.to_string(),
            reason,
        },
    );
}

/// Emitted to frontend when a tool call was auto-approved by the policy engine
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAutoApprovedEvent {
    pub session_id: String,
    pub tool_name: String,
    pub tool_input_summary: String,
    pub decision: PolicyDecision,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// NDJSON event parser
// ---------------------------------------------------------------------------

/// Parse a single NDJSON line from Claude's stream-json output into OutputItems.
///
/// Kept for tests and rare call sites that only have the raw line. The stream
/// loop itself parses once upfront and calls `parse_sdk_event_value` directly to
/// avoid re-parsing the same line two or three times per tick.
#[cfg_attr(not(test), allow(dead_code))]
fn parse_sdk_event(line: &str) -> Vec<OutputItem> {
    match serde_json::from_str::<serde_json::Value>(line) {
        Ok(v) => parse_sdk_event_value(&v),
        Err(_) => vec![OutputItem::Raw {
            text: line.to_string(),
        }],
    }
}

fn parse_sdk_event_value(v: &serde_json::Value) -> Vec<OutputItem> {
    let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");

    // A Claude subagent's messages carry the id of the Agent call that
    // spawned it. Its text arrives whole in the message snapshot, so its
    // stream deltas are dropped rather than shown twice.
    if let Some(parent) = v
        .get("parent_tool_use_id")
        .and_then(|p| p.as_str())
        .filter(|p| !p.is_empty())
    {
        let items = match msg_type {
            "assistant" => parse_subagent_assistant_message(v),
            "user" => parse_user_message(v),
            _ => Vec::new(),
        };
        return items
            .into_iter()
            .map(|item| OutputItem::Subagent {
                parent_tool_use_id: parent.to_string(),
                item: Box::new(item),
            })
            .collect();
    }

    match msg_type {
        // -- Streaming token deltas (real-time) --
        "stream_event" => parse_stream_event(v),

        // -- Assistant message --
        // Cursor with --stream-partial-output sends per-token `assistant` events
        // with a `timestamp_ms` field. The final snapshot has no `timestamp_ms`.
        "assistant" => {
            if v.get("timestamp_ms").is_some() {
                // Streaming delta: extract just the text content
                parse_assistant_text_only(v)
            } else {
                // Final snapshot or non-streaming: extract text + tool_use blocks
                parse_assistant_message(v)
            }
        }

        // -- User message (tool results) --
        "user" => parse_user_message(v),

        // -- System messages --
        // `system.init` gives us the resume id + slash_commands (extracted in stream_and_capture);
        // `system.compact_boundary` marks a completed conversation compaction;
        // task events emit AgentProgress; other system subtypes are silently ignored.
        "system" => {
            if v.get("subtype").and_then(|s| s.as_str()) == Some("compact_boundary") {
                let meta = v.get("compact_metadata").or_else(|| v.get("compactMetadata"));
                let trigger = meta
                    .and_then(|m| m.get("trigger"))
                    .and_then(|t| t.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let pre_tokens = meta
                    .and_then(|m| m.get("pre_tokens").or_else(|| m.get("preTokens")))
                    .and_then(|n| n.as_u64());
                vec![OutputItem::CompactBoundary {
                    trigger,
                    pre_tokens,
                }]
            } else {
                AgentProgress::from_task_event(v)
                    .map(|p| vec![OutputItem::AgentProgress(p)])
                    .unwrap_or_default()
            }
        }

        // -- Result (turn completed) --
        // Text is already delivered via stream_event deltas; skip result.result to avoid duplication.
        "result" => {
            let status_str = v
                .get("subtype")
                .and_then(|s| s.as_str())
                .or_else(|| v.get("status").and_then(|s| s.as_str()))
                .unwrap_or("unknown");
            let is_error = v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
            let error = v
                .get("error")
                .and_then(|e| e.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .or_else(|| {
                    if is_error {
                        v.get("result")
                            .and_then(|r| r.as_str())
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string())
                    } else {
                        None
                    }
                });
            // `error_during_execution` is how the Claude CLI signals that the
            // user aborted the turn via `control_request interrupt`. Treat it
            // as a distinct `interrupted` status so the renderer can suppress
            // the bubble (the user already knows they hit stop).
            let status = if status_str == "error_during_execution" {
                "interrupted"
            } else if is_error || status_str != "success" {
                "error"
            } else {
                "completed"
            };
            let cost = v.get("total_cost_usd").and_then(|c| c.as_f64());
            let usage = v.get("usage");
            // Claude: snake_case, Cursor: camelCase
            let input_tokens = usage
                .and_then(|u| u.get("input_tokens").or_else(|| u.get("inputTokens")))
                .and_then(|t| t.as_u64());
            let output_tokens = usage
                .and_then(|u| u.get("output_tokens").or_else(|| u.get("outputTokens")))
                .and_then(|t| t.as_u64());
            let cache_read_tokens = usage
                .and_then(|u| {
                    u.get("cache_read_input_tokens")
                        .or_else(|| u.get("cacheReadTokens"))
                        .or_else(|| u.get("cached"))
                })
                .and_then(|t| t.as_u64());
            let cache_write_tokens = usage
                .and_then(|u| {
                    u.get("cache_creation_input_tokens")
                        .or_else(|| u.get("cacheWriteTokens"))
                })
                .and_then(|t| t.as_u64());
            vec![OutputItem::TurnEnd {
                status: status.to_string(),
                cost,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                error,
            }]
        }

        // -- Telemetry events we can surface --
        "tool_progress" => {
            let tool = v
                .get("tool_name")
                .and_then(|t| t.as_str())
                .unwrap_or("tool");
            let elapsed = v
                .get("elapsed_time_seconds")
                .and_then(|e| e.as_f64())
                .unwrap_or(0.0);
            vec![OutputItem::System {
                text: format!("{tool} running ({elapsed:.0}s)"),
            }]
        }

        // Rate limit events are handled directly in stream_and_capture (emitted as separate Tauri event)
        "rate_limit_event" => vec![],

        // Ignore auth_status, etc. silently
        "auth_status" | "tool_use_summary" => vec![],

        // Control requests are handled separately in stream_and_capture
        "control_request" | "control_response" => vec![],

        // ── Cursor-specific events ───────────────────────────────────────
        "tool_call" => {
            let subtype = v.get("subtype").and_then(|s| s.as_str()).unwrap_or("");
            let tc = v.get("tool_call").and_then(|t| t.as_object());
            match subtype {
                "started" => {
                    if let Some(tc) = tc {
                        let (tool, input) = parse_cursor_tool_call(tc);
                        vec![OutputItem::ToolStart { tool, input, id: None }]
                    } else {
                        vec![]
                    }
                }
                "completed" => {
                    if let Some(tc) = tc {
                        let output = extract_cursor_tool_result(tc);
                        vec![OutputItem::ToolResult {
                            text: output,
                            is_error: false,
                            tool_use_id: None,
                        }]
                    } else {
                        vec![]
                    }
                }
                _ => vec![],
            }
        }

        "thinking" => {
            let subtype = v.get("subtype").and_then(|s| s.as_str()).unwrap_or("");
            if subtype == "delta" {
                if let Some(text) = v.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        return vec![OutputItem::Thinking {
                            text: text.to_string(),
                        }];
                    }
                }
            }
            vec![]
        }

        // ── Codex event format ────────────────────────────────────────────
        // Streaming text delta
        "item.delta" => {
            let delta = v.get("delta");
            if delta.and_then(|d| d.get("type")).and_then(|t| t.as_str()) == Some("text_delta") {
                if let Some(text) = delta.and_then(|d| d.get("text")).and_then(|t| t.as_str()) {
                    return vec![OutputItem::Text {
                        text: text.to_string(),
                    }];
                }
            }
            vec![]
        }

        // Tool started: show the command/tool being invoked
        "item.started" => {
            let item = match v.get("item") {
                Some(i) => i,
                None => return vec![],
            };
            match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "command_execution" => {
                    let cmd = item
                        .get("command")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    vec![OutputItem::ToolStart {
                        tool: "shell".to_string(),
                        input: cmd,
                        id: None,
                    }]
                }
                _ => vec![],
            }
        }

        // Completed item: agent message, command result, tool call, or tool result
        "item.completed" => {
            let item = match v.get("item") {
                Some(i) => i,
                None => return vec![],
            };
            match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "agent_message" => item
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(|text| {
                        vec![OutputItem::Text {
                            text: text.to_string(),
                        }]
                    })
                    .unwrap_or_default(),
                "command_execution" => {
                    let output = item
                        .get("aggregated_output")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_error = item
                        .get("exit_code")
                        .and_then(|c| c.as_i64())
                        .map(|c| c != 0)
                        .unwrap_or(false);
                    vec![OutputItem::ToolResult {
                        text: output,
                        is_error,
                        tool_use_id: None,
                    }]
                }
                "tool_call" => {
                    let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                    let args = item
                        .get("arguments")
                        .map(|a| serde_json::to_string_pretty(a).unwrap_or_default())
                        .unwrap_or_default();
                    vec![OutputItem::ToolStart {
                        tool: name.to_string(),
                        input: args,
                        id: None,
                    }]
                }
                "tool_result" => {
                    let output = item
                        .get("output")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_error = item
                        .get("is_error")
                        .and_then(|e| e.as_bool())
                        .unwrap_or(false);
                    vec![OutputItem::ToolResult {
                        text: output,
                        is_error,
                        tool_use_id: None,
                    }]
                }
                "file_change" => format_codex_file_change(item),
                "file_read" => {
                    let path = item
                        .get("path")
                        .and_then(|p| p.as_str())
                        .unwrap_or("(unknown)")
                        .to_string();
                    vec![
                        OutputItem::ToolStart {
                            tool: "Read".to_string(),
                            input: path.clone(),
                            id: None,
                        },
                        OutputItem::ToolResult {
                            text: path,
                            is_error: false,
                            tool_use_id: None,
                        },
                    ]
                }
                _ => vec![],
            }
        }

        // Turn completed: emit TurnEnd with token usage
        "turn.completed" => {
            let usage = v.get("usage");
            let input_tokens = usage
                .and_then(|u| u.get("input_tokens"))
                .and_then(|t| t.as_u64());
            let output_tokens = usage
                .and_then(|u| u.get("output_tokens"))
                .and_then(|t| t.as_u64());
            let cache_read_tokens = usage
                .and_then(|u| u.get("cached_input_tokens"))
                .and_then(|t| t.as_u64());
            vec![OutputItem::TurnEnd {
                status: "completed".to_string(),
                cost: None,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens: None,
                error: None,
            }]
        }

        // Ignored Codex lifecycle events
        "thread.started" | "turn.started" | "item.created" => vec![],

        // ── OpenCode event format ────────────────────────────────────────
        "text" => {
            let part = match v.get("part") {
                Some(p) => p,
                None => return vec![],
            };
            // OpenCode nests the assistant text inside part — try known field names
            let content = part
                .get("content")
                .and_then(|c| c.as_str())
                .or_else(|| part.get("text").and_then(|t| t.as_str()));
            match content {
                Some(text) if !text.is_empty() => vec![OutputItem::Text {
                    text: text.to_string(),
                }],
                _ => {
                    eprintln!(
                        "[verun][opencode] unhandled text part: {}",
                        serde_json::to_string(part).unwrap_or_default()
                    );
                    vec![]
                }
            }
        }

        "tool_use" => {
            if let Some(part) = v.get("part") {
                // OpenCode format: { type: "tool_use", part: { tool, state: { status, input, output } } }
                let tool = part
                    .get("tool")
                    .and_then(|t| t.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let state = part.get("state");
                let status = state
                    .and_then(|s| s.get("status"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                if status == "completed" {
                    let input = state
                        .and_then(|s| s.get("input"))
                        .map(|i| serde_json::to_string_pretty(i).unwrap_or_default())
                        .unwrap_or_default();
                    let output = state
                        .and_then(|s| s.get("output"))
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    vec![
                        OutputItem::ToolStart { tool, input, id: None },
                        OutputItem::ToolResult {
                            text: output,
                            is_error: false,
                            tool_use_id: None,
                        },
                    ]
                } else {
                    let input = state
                        .and_then(|s| s.get("input"))
                        .map(|i| serde_json::to_string_pretty(i).unwrap_or_default())
                        .unwrap_or_default();
                    vec![OutputItem::ToolStart { tool, input, id: None }]
                }
            } else {
                // Generic `{ type: "tool_use", tool_name, parameters }` shape
                let tool = v
                    .get("tool_name")
                    .and_then(|t| t.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let input = v
                    .get("parameters")
                    .map(|p| serde_json::to_string_pretty(p).unwrap_or_default())
                    .unwrap_or_default();
                vec![OutputItem::ToolStart { tool, input, id: None }]
            }
        }

        "step_finish" => {
            let part = v.get("part");
            let reason = part
                .and_then(|p| p.get("reason"))
                .and_then(|r| r.as_str())
                .unwrap_or("stop");
            if reason == "stop" {
                let tokens = part.and_then(|p| p.get("tokens"));
                // OpenCode's `input` is a fixed overhead (not user message tokens)
                // and `total` is the cumulative context window. Only `output` is
                // meaningful per-turn, so we skip input to avoid misleading numbers.
                let output_tokens = tokens
                    .and_then(|t| t.get("output"))
                    .and_then(|t| t.as_u64());
                let input_tokens = tokens.and_then(|t| t.get("total")).and_then(|t| t.as_u64());
                let cache = tokens.and_then(|t| t.get("cache"));
                let cache_read_tokens = cache.and_then(|c| c.get("read")).and_then(|t| t.as_u64());
                let cache_write_tokens =
                    cache.and_then(|c| c.get("write")).and_then(|t| t.as_u64());
                let cost = part
                    .and_then(|p| p.get("cost"))
                    .and_then(|c| c.as_f64())
                    .filter(|c| *c > 0.0);
                vec![OutputItem::TurnEnd {
                    status: "completed".to_string(),
                    cost,
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_write_tokens,
                    error: None,
                }]
            } else {
                vec![]
            }
        }

        "step_start" => vec![],

        _ => vec![],
    }
}

/// Map a single `codex app-server` JSON-RPC **notification** to UI output
/// items. The legacy `exec --json` path in `parse_sdk_event_value` maps
/// top-level `type` strings; this one maps RPC `method` strings.
///
/// Wire ref: t3code `packages/effect-codex-app-server/src/_generated/meta.gen.ts`.
pub fn process_codex_rpc_notification(method: &str, params: &serde_json::Value) -> Vec<OutputItem> {
    match method {
        // -- Token deltas (streamed into the current assistant / thinking block) --
        "item/agentMessage/delta" => params
            .get("delta")
            .and_then(|d| d.as_str())
            .filter(|s| !s.is_empty())
            .map(|text| {
                vec![OutputItem::Text {
                    text: text.to_string(),
                }]
            })
            .unwrap_or_default(),
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => params
            .get("delta")
            .and_then(|d| d.as_str())
            .filter(|s| !s.is_empty())
            .map(|text| {
                vec![OutputItem::Thinking {
                    text: text.to_string(),
                }]
            })
            .unwrap_or_default(),
        // Plan-mode streams the `<proposed_plan>...</proposed_plan>` body
        // through a dedicated `plan` ThreadItem. Emit deltas as a distinct
        // variant so the frontend can accumulate them into a live plan
        // viewer overlay instead of the chat transcript.
        "item/plan/delta" => {
            let item_id = params
                .get("itemId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            params
                .get("delta")
                .and_then(|d| d.as_str())
                .filter(|s| !s.is_empty())
                .map(|text| {
                    vec![OutputItem::CodexPlanDelta {
                        item_id: item_id.clone(),
                        delta: text.to_string(),
                    }]
                })
                .unwrap_or_default()
        }

        // -- Item lifecycle (command / tool / file change / file read) --
        // Live `codex app-server` (>= 0.120) emits camelCase item types
        // (`commandExecution`, `agentMessage`, `fileChange`, `fileRead`,
        // `toolCall`, `toolResult`) and camelCase fields (`aggregatedOutput`,
        // `exitCode`, `isError`). The snake_case variants are kept as a
        // transitional alias so replayed transcripts from older CLIs still
        // render.
        "item/started" => {
            let Some(item) = params.get("item") else {
                return vec![];
            };
            match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "commandExecution" | "command_execution" => vec![OutputItem::ToolStart {
                    tool: "shell".to_string(),
                    input: item
                        .get("command")
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string(),
                        id: None,
                }],
                "toolCall" | "tool_call" => {
                    let name = item
                        .get("name")
                        .and_then(|n| n.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = item
                        .get("arguments")
                        .map(|a| serde_json::to_string_pretty(a).unwrap_or_default())
                        .unwrap_or_default();
                    vec![OutputItem::ToolStart {
                        tool: name,
                        input: args,
                        id: None,
                    }]
                }
                _ => vec![],
            }
        }
        "item/completed" => {
            let Some(item) = params.get("item") else {
                return vec![];
            };
            match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                // `agentMessage` already streams via `item/agentMessage/delta`;
                // re-emitting the final text here would render the assistant
                // reply twice. Swallow the completion frame.
                "agentMessage" | "agent_message" => vec![],
                // `plan` items stream via `item/plan/delta`; the completion
                // frame carries the authoritative text. Emit it as
                // `CodexPlanReady` so the caller (which has worktree context)
                // can persist the markdown and the frontend can flip the
                // live plan viewer into the "approve / request changes"
                // resolution state.
                "plan" => {
                    let item_id = item
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let text = item
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .to_string();
                    if text.is_empty() {
                        vec![]
                    } else {
                        vec![OutputItem::CodexPlanReady {
                            item_id,
                            text,
                            file_path: None,
                        }]
                    }
                }
                "commandExecution" | "command_execution" => {
                    let output = item
                        .get("aggregatedOutput")
                        .or_else(|| item.get("aggregated_output"))
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_error = item
                        .get("exitCode")
                        .or_else(|| item.get("exit_code"))
                        .and_then(|c| c.as_i64())
                        .map(|c| c != 0)
                        .unwrap_or(false);
                    vec![OutputItem::ToolResult {
                        text: output,
                        is_error,
                        tool_use_id: None,
                    }]
                }
                "toolCall" | "tool_call" => {
                    let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
                    let args = item
                        .get("arguments")
                        .map(|a| serde_json::to_string_pretty(a).unwrap_or_default())
                        .unwrap_or_default();
                    vec![OutputItem::ToolStart {
                        tool: name.to_string(),
                        input: args,
                        id: None,
                    }]
                }
                "toolResult" | "tool_result" => {
                    let output = item
                        .get("output")
                        .and_then(|o| o.as_str())
                        .unwrap_or("")
                        .to_string();
                    let is_error = item
                        .get("isError")
                        .or_else(|| item.get("is_error"))
                        .and_then(|e| e.as_bool())
                        .unwrap_or(false);
                    vec![OutputItem::ToolResult {
                        text: output,
                        is_error,
                        tool_use_id: None,
                    }]
                }
                "fileChange" | "file_change" => format_codex_file_change(item),
                "fileRead" | "file_read" => {
                    let path = item
                        .get("path")
                        .and_then(|p| p.as_str())
                        .unwrap_or("(unknown)")
                        .to_string();
                    vec![
                        OutputItem::ToolStart {
                            tool: "Read".to_string(),
                            input: path.clone(),
                            id: None,
                        },
                        OutputItem::ToolResult {
                            text: path,
                            is_error: false,
                            tool_use_id: None,
                        },
                    ]
                }
                _ => vec![],
            }
        }

        // -- Plan-mode and diff updates --
        "turn/plan/updated" => {
            let plan = params
                .get("plan")
                .and_then(|p| p.as_array())
                .cloned()
                .unwrap_or_default();
            let items = plan
                .into_iter()
                .map(|step| PlanStep {
                    status: step
                        .get("status")
                        .and_then(|s| s.as_str())
                        .unwrap_or("pending")
                        .to_string(),
                    step: step
                        .get("step")
                        .and_then(|s| s.as_str())
                        .unwrap_or("")
                        .to_string(),
                })
                .collect();
            let explanation = params
                .get("explanation")
                .and_then(|e| e.as_str())
                .map(|s| s.to_string());
            vec![OutputItem::PlanUpdate { items, explanation }]
        }
        "turn/diff/updated" => {
            let diff = params
                .get("diff")
                .and_then(|d| d.as_str())
                .unwrap_or("")
                .to_string();
            if diff.is_empty() {
                vec![]
            } else {
                vec![OutputItem::DiffUpdate { diff }]
            }
        }

        // -- Turn completion --
        "turn/completed" => {
            let turn = params
                .get("turn")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let status_str = turn
                .get("status")
                .and_then(|s| s.as_str())
                .unwrap_or("completed");
            let error_msg = turn
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .map(|s| s.to_string());
            let status = match status_str {
                "completed" => "completed",
                "failed" => "error",
                "cancelled" | "canceled" | "interrupted" => "interrupted",
                _ => "completed",
            };
            vec![OutputItem::TurnEnd {
                status: status.to_string(),
                cost: None,
                input_tokens: None,
                output_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
                error: error_msg,
            }]
        }

        // -- Provider-level error outside a turn --
        "error" => {
            let message = params
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("Codex error")
                .to_string();
            vec![OutputItem::ErrorMessage {
                message,
                raw: Some(params.to_string()),
            }]
        }

        // Lifecycle / deltas we don't surface yet — swallow silently, the
        // same way the legacy `exec --json` path drops lifecycle frames.
        _ => vec![],
    }
}

fn format_codex_file_change(item: &serde_json::Value) -> Vec<OutputItem> {
    let changes = item
        .get("changes")
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();

    let mut items = Vec::with_capacity(changes.len() * 2);
    for change in &changes {
        let path = change
            .get("path")
            .and_then(|p| p.as_str())
            .unwrap_or("(unknown)")
            .to_string();
        // `PatchChangeKind` is an object discriminated by `type`
        // (`{"type":"add"}` / `{"type":"delete"}` / `{"type":"update", move_path?}`),
        // not a bare string. Older CLIs emitted a string; accept both.
        let kind = change
            .get("kind")
            .and_then(|k| {
                k.get("type")
                    .and_then(|t| t.as_str())
                    .or_else(|| k.as_str())
            })
            .unwrap_or("");
        let tool = match kind {
            "add" => "Write",
            "delete" => "Delete",
            _ => "Edit",
        };
        items.push(OutputItem::ToolStart {
            tool: tool.to_string(),
            input: path.clone(),
            id: None,
        });
        items.push(OutputItem::ToolResult {
            text: path,
            is_error: false,
            tool_use_id: None,
        });
    }

    if items.is_empty() {
        vec![OutputItem::System {
            text: "File changed".to_string(),
        }]
    } else {
        items
    }
}

/// Parse stream_event (content_block_delta, content_block_start, etc.)
fn parse_stream_event(v: &serde_json::Value) -> Vec<OutputItem> {
    let event = match v.get("event") {
        Some(e) => e,
        None => return vec![],
    };

    let event_type = event.get("type").and_then(|t| t.as_str()).unwrap_or("");

    match event_type {
        "content_block_delta" => {
            let delta = match event.get("delta") {
                Some(d) => d,
                None => return vec![],
            };
            let delta_type = delta.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match delta_type {
                "text_delta" => {
                    let text = delta.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    if text.is_empty() {
                        vec![]
                    } else {
                        vec![OutputItem::Text {
                            text: text.to_string(),
                        }]
                    }
                }
                "thinking_delta" => {
                    let text = delta.get("thinking").and_then(|t| t.as_str()).unwrap_or("");
                    if text.is_empty() {
                        vec![]
                    } else {
                        vec![OutputItem::Thinking {
                            text: text.to_string(),
                        }]
                    }
                }
                "input_json_delta" => {
                    // Partial tool input — skip, we'll get the full input from content_block_start
                    vec![]
                }
                _ => vec![],
            }
        }
        "content_block_start" => {
            let block = match event.get("content_block") {
                Some(b) => b,
                None => return vec![],
            };
            let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match block_type {
                "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                    vec![tool_start_from_block(block)]
                }
                _ => {
                    vec![]
                }
            }
        }
        "content_block_stop" | "message_start" | "message_delta" | "message_stop" => vec![],
        _ => {
            vec![]
        }
    }
}

/// Parse a full assistant message snapshot.
/// With --include-partial-messages, stream_event deltas already deliver text/thinking
/// in real-time, so the snapshot is redundant for those. We skip it to avoid duplication.
/// However, we DO extract tool_use blocks since content_block_start may not always arrive.
fn parse_assistant_message(v: &serde_json::Value) -> Vec<OutputItem> {
    let message = match v.get("message") {
        Some(m) => m,
        None => return vec![],
    };
    let content = match message.get("content").and_then(|c| c.as_array()) {
        Some(c) => c,
        None => return vec![],
    };

    // Synthetic assistant snapshots (e.g. "Prompt is too long", API errors)
    // arrive with `model: "<synthetic>"` and carry the error text as a text
    // block — they never have stream_event deltas, so skipping text here
    // would drop the message entirely. For regular assistant snapshots text
    // is already delivered via deltas, so we skip it to avoid duplication.
    let is_synthetic = message.get("model").and_then(|m| m.as_str()) == Some("<synthetic>");

    let mut items = Vec::new();
    for block in content {
        let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        match block_type {
            "tool_use" | "server_tool_use" | "mcp_tool_use" => {
                items.push(tool_start_from_block(block));
            }
            "text" if is_synthetic => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        let raw = serde_json::to_string(v).ok();
                        items.push(OutputItem::ErrorMessage {
                            message: text.to_string(),
                            raw,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    items
}

/// A subagent's assistant snapshot, in block order: its text, thinking and
/// tool calls. Subagents stream no deltas, so the snapshot is the only copy.
fn parse_subagent_assistant_message(v: &serde_json::Value) -> Vec<OutputItem> {
    let Some(content) = v.pointer("/message/content").and_then(|c| c.as_array()) else {
        return vec![];
    };
    let text = |block: &serde_json::Value, key: &str| {
        block
            .get(key)
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    content
        .iter()
        .filter_map(|block| match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "text" => text(block, "text").map(|text| OutputItem::Text { text }),
            "thinking" => text(block, "thinking").map(|text| OutputItem::Thinking { text }),
            "tool_use" | "server_tool_use" | "mcp_tool_use" => Some(tool_start_from_block(block)),
            _ => None,
        })
        .collect()
}

/// A `tool_use` content block as a ToolStart item.
fn tool_start_from_block(block: &serde_json::Value) -> OutputItem {
    let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("tool");
    let input = block
        .get("input")
        .cloned()
        .unwrap_or(serde_json::Value::Object(Default::default()));
    let input_str = if input.is_object() && input.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        String::new()
    } else {
        serde_json::to_string_pretty(&input).unwrap_or_default()
    };
    OutputItem::ToolStart {
        tool: name.to_string(),
        input: input_str,
        id: block.get("id").and_then(|i| i.as_str()).map(str::to_string),
    }
}

/// Extract text from a Cursor streaming assistant delta (has `timestamp_ms`).
fn parse_assistant_text_only(v: &serde_json::Value) -> Vec<OutputItem> {
    let content = match v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(c) => c,
        None => return vec![],
    };
    let mut items = Vec::new();
    for block in content {
        match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "text" => {
                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        items.push(OutputItem::Text {
                            text: text.to_string(),
                        });
                    }
                }
            }
            "thinking" => {
                if let Some(text) = block.get("thinking").and_then(|t| t.as_str()) {
                    if !text.is_empty() {
                        items.push(OutputItem::Thinking {
                            text: text.to_string(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
    items
}

/// Parse user messages (typically tool results)
fn parse_user_message(v: &serde_json::Value) -> Vec<OutputItem> {
    let content = match v
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
    {
        Some(c) => c,
        None => return vec![],
    };

    let mut items = Vec::new();
    for block in content {
        let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        if block_type == "tool_result" {
            let is_error = block
                .get("is_error")
                .and_then(|e| e.as_bool())
                .unwrap_or(false);
            let text = extract_text_content(block.get("content"));
            if !text.is_empty() {
                let tool_use_id = block
                    .get("tool_use_id")
                    .and_then(|i| i.as_str())
                    .map(str::to_string);
                items.push(OutputItem::ToolResult { text, is_error, tool_use_id });
            }
        }
    }
    items
}

/// Extract text from various content formats
fn extract_text_content(content: Option<&serde_json::Value>) -> String {
    match content {
        None => String::new(),
        Some(v) => {
            if let Some(s) = v.as_str() {
                return s.to_string();
            }
            if let Some(arr) = v.as_array() {
                let mut result = String::new();
                for item in arr {
                    if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                        result.push_str(text);
                    }
                }
                return result;
            }
            String::new()
        }
    }
}

/// Parse a Cursor tool_call object like `{"readToolCall": {"args": {"path": "..."}, ...}}`
/// into (tool_name, input_string).
fn parse_cursor_tool_call(tc: &serde_json::Map<String, serde_json::Value>) -> (String, String) {
    // The object has a single key like "readToolCall", "editToolCall", "bashToolCall", etc.
    if let Some((key, val)) = tc.iter().next() {
        let tool = key
            .trim_end_matches("ToolCall")
            .trim_end_matches("Tool_call")
            .to_string();
        let args = val.get("args");
        let input = args
            .map(|a| serde_json::to_string_pretty(a).unwrap_or_default())
            .unwrap_or_default();
        (tool, input)
    } else {
        ("tool".to_string(), String::new())
    }
}

/// Extract result text from a Cursor completed tool_call object.
fn extract_cursor_tool_result(tc: &serde_json::Map<String, serde_json::Value>) -> String {
    if let Some((_key, val)) = tc.iter().next() {
        val.get("result")
            .and_then(|r| r.as_str())
            .or_else(|| val.get("output").and_then(|o| o.as_str()))
            .unwrap_or("")
            .to_string()
    } else {
        String::new()
    }
}

// ---------------------------------------------------------------------------
// Main streaming loop
// ---------------------------------------------------------------------------

pub struct StreamResult {
    pub error: Option<String>,
}

pub struct GuardedStream {
    pub result: StreamResult,
    /// The reader panicked: its stdout is gone, so the process can't be
    /// read again and must be stopped rather than waited on.
    pub panicked: bool,
}

/// Run a session's output loop on its own task so a panic in it (a bug while
/// handling one line) ends the session with an error the user can retry,
/// instead of killing the reader silently and leaving the session "running"
/// on a process nobody reads.
pub async fn run_stream_guarded<F>(stream: F) -> GuardedStream
where
    F: std::future::Future<Output = StreamResult> + Send + 'static,
{
    match tokio::spawn(stream).await {
        Ok(result) => GuardedStream { result, panicked: false },
        Err(e) => {
            eprintln!("[verun][stream] output reader failed: {e}");
            GuardedStream {
                result: StreamResult {
                    error: Some(
                        "Verun hit an internal error reading this session and stopped it. Send again to resume."
                            .to_string(),
                    ),
                },
                panicked: true,
            }
        }
    }
}

/// After a turn ends, snapshot the worktree and persist a `turn_snapshots`
/// row keyed to the latest assistant message uuid in the on-disk JSONL, which
/// Claude writes in `claude_home`.
///
/// All failures are logged and swallowed — the snapshot machinery is
/// best-effort and must never break the streaming hot path.
async fn snapshot_turn_best_effort(
    verun_session_id: &str,
    worktree_path: &str,
    resume_session_id: Option<&str>,
    claude_home: &ClaudeHome,
    db_tx: &DbWriteTx,
    app: &AppHandle,
) {
    let csid = match resume_session_id {
        Some(s) => s.to_string(),
        None => return,
    };
    let worktree = worktree_path.to_string();
    let verun_sid = verun_session_id.to_string();
    let claude_home = claude_home.clone();
    let db_tx = db_tx.clone();
    let app = app.clone();

    // Do all blocking I/O off the runtime thread.
    let result = tokio::task::spawn_blocking(move || {
        let wt_path = Path::new(&worktree);
        let jsonl = claude_home.session_path(wt_path, &csid);
        if !jsonl.exists() {
            return Err(format!("jsonl not found: {}", jsonl.display()));
        }
        let last_uuid = latest_assistant_text_uuid(&jsonl)
            .ok_or_else(|| "no assistant text uuid in jsonl".to_string())?;
        let sha = snapshots::snapshot_turn(wt_path, &verun_sid, &last_uuid)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "snapshot returned None (no HEAD?)".to_string())?;
        Ok::<(String, String), String>((last_uuid, sha))
    })
    .await;

    if let Ok(Ok((message_uuid, stash_sha))) = result {
        let now = now_ms();
        let _ = db_tx
            .send(DbWrite::InsertTurnSnapshot {
                session_id: verun_session_id.to_string(),
                message_uuid: message_uuid.clone(),
                stash_sha,
                created_at: now,
            })
            .await;

        let marker = serde_json::json!({
            "type": "verun_turn_snapshot",
            "sessionId": verun_session_id,
            "messageUuid": message_uuid,
        })
        .to_string();
        let _ = db_tx
            .send(DbWrite::InsertOutputLines {
                session_id: verun_session_id.to_string(),
                lines: vec![(marker.clone(), now)],
            })
            .await;

        let _ = app.emit(
            "session-output",
            SessionOutputEvent {
                session_id: verun_session_id.to_string(),
                items: vec![OutputItem::TurnSnapshot {
                    message_uuid: message_uuid.clone(),
                }],
            },
        );
    }
}

/// Walk a Claude Code session JSONL and return the uuid of the most recent
/// `type=assistant` line whose message content contains a `text` block.
fn latest_assistant_text_uuid(jsonl_path: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader};
    let f = std::fs::File::open(jsonl_path).ok()?;
    let reader = BufReader::new(f);
    let mut last: Option<String> = None;
    for line in reader.lines().map_while(Result::ok) {
        // Cheap reject before parsing: this runs at the end of every turn over
        // the whole transcript, and most of its bytes are user/tool-result
        // lines. Any `type=assistant` line has the bare token `"assistant"`
        // (inside another string it would be escaped), so skipping lines
        // without it never drops a match.
        if !line.contains("\"assistant\"") {
            continue;
        }
        let v: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if v.get("type").and_then(|t| t.as_str()) != Some("assistant") {
            continue;
        }
        let content = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array());
        let has_text = match content {
            Some(arr) => arr
                .iter()
                .any(|c| c.get("type").and_then(|t| t.as_str()) == Some("text")),
            None => false,
        };
        if !has_text {
            continue;
        }
        if let Some(uuid) = v.get("uuid").and_then(|u| u.as_str()) {
            last = Some(uuid.to_string());
        }
    }
    last
}

fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn github_remote_scopes_for_tool_start(tool: &str, input: &str) -> Option<Vec<String>> {
    let tool = tool.trim().to_ascii_lowercase();
    if tool != "bash" && tool != "commandexecution" && tool != "command_execution" {
        return None;
    }

    let input = input.to_ascii_lowercase();
    let pr_mutation = [
        "gh pr create",
        "gh pr reopen",
        "gh pr close",
        "gh pr ready",
        "gh pr merge",
    ]
    .iter()
    .any(|needle| input.contains(needle));

    if pr_mutation {
        Some(vec!["overview".to_string()])
    } else {
        None
    }
}

fn process_github_remote_invalidation(
    pending: &mut Vec<Vec<String>>,
    item: &OutputItem,
) -> Option<Vec<String>> {
    match item {
        OutputItem::ToolStart { tool, input, .. } => {
            if let Some(scopes) = github_remote_scopes_for_tool_start(tool, input) {
                pending.push(scopes);
            }
            None
        }
        OutputItem::ToolResult { is_error, .. } => {
            let scopes = pending.first().cloned();
            if scopes.is_some() {
                pending.remove(0);
            }
            if *is_error {
                None
            } else {
                scopes
            }
        }
        _ => None,
    }
}

/// Stream stdout from the claude process, parse NDJSON events, emit
/// structured items to frontend, persist to DB, and return all captured lines.
///
/// Items are batched per `FLUSH_INTERVAL`; adjacent text/thinking deltas are
/// merged in the batch, so each flush is one event and one DB row.
///
/// When a `control_request` (tool approval) is detected, we emit it to the
/// frontend and block until the user responds via `respond_to_approval`.
///
/// `claude_home` is where Claude keeps its files for this session: the home of
/// the session's account. It holds the transcript. Only Claude sessions read it.
///
/// `account_key` is the session's `accounts::account_key`. The rate limits the
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSlashCommandsEvent {
    pub session_id: String,
    pub commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactingEvent {
    pub session_id: String,
    pub compacting: bool,
}

/// Extract CLI-advertised slash command names from a Claude `system.init` frame.
/// Leading slashes are stripped and empty strings dropped.
pub fn extract_slash_commands(v: &serde_json::Value) -> Option<Vec<String>> {
    if v.get("type").and_then(|t| t.as_str()) != Some("system")
        || v.get("subtype").and_then(|s| s.as_str()) != Some("init")
    {
        return None;
    }
    let arr = v.get("slash_commands").and_then(|c| c.as_array())?;
    let cmds: Vec<String> = arr
        .iter()
        .filter_map(|item| item.as_str())
        .map(|s| s.trim().trim_start_matches('/'))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect();
    Some(cmds)
}

/// Extract compacting status transitions from Claude `system.status` frames:
/// `Some(true)` when `status == "compacting"`, `Some(false)` when cleared.
pub fn extract_compacting_status(v: &serde_json::Value) -> Option<bool> {
    if v.get("type").and_then(|t| t.as_str()) != Some("system")
        || v.get("subtype").and_then(|s| s.as_str()) != Some("status")
    {
        return None;
    }
    Some(v.get("status").and_then(|s| s.as_str()) == Some("compacting"))
}

/// Convert Claude Code's cumulative `result.total_cost_usd` into a per-turn
/// delta while updating `prev_cumulative`.
///
/// - `raw >= *prev_cumulative`: normal monotonic progression → `raw - *prev_cumulative`.
/// - `raw < *prev_cumulative`:
///   - `raw < *prev_cumulative * 0.5`: counter restarted from 0 (e.g. older CLI
///     without `cost-state` persistence across `--resume`) → `raw`.
///   - otherwise: minor `cost-state` rollback/reconciliation on resume → `0.0`
///     (never double-count the prior cumulative total).
pub fn cumulative_cost_delta(prev_cumulative: &mut f64, raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0.0;
    }
    let prev = if prev_cumulative.is_finite() && *prev_cumulative > 0.0 {
        *prev_cumulative
    } else {
        0.0
    };
    let delta = if raw >= prev {
        raw - prev
    } else if raw < prev * 0.5 {
        raw
    } else {
        0.0
    };
    *prev_cumulative = raw;
    delta
}

/// Read NDJSON lines from `stdout` (pipe or detached shim), parse them into
/// structured `OutputItem`s, batch & emit via `session-output`, persist to DB,
/// and return the final error if any. `account_key` identifies the account this
/// stream belongs to (`accounts::account_key`); any rate-limit event this
/// stream reports are tagged with it.
#[allow(clippy::too_many_arguments)]
pub async fn stream_and_capture(
    app: AppHandle,
    session_id: String,
    task_id: String,
    stdout: AgentStdout,
    stdin: Arc<TokioMutex<Option<AgentStdin>>>,
    busy: Arc<AtomicBool>,
    aborted_turn: Arc<AtomicBool>,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    pending_control_responses: PendingControlResponses,
    db_tx: DbWriteTx,
    worktree_path: String,
    trust_level: Arc<AtomicU8>,
    agent: Box<dyn crate::agent::Agent>,
    claude_home: ClaudeHome,
    account_key: String,
    ack_offset_out: Arc<AtomicU64>,
    detached: Arc<AtomicBool>,
    initial_cumulative_cost: f64,
) -> StreamResult {
    let is_claude = agent.kind() == crate::agent::AgentKind::Claude;
    let mut prev_cumulative_cost = if initial_cumulative_cost.is_finite() && initial_cumulative_cost > 0.0 {
        initial_cumulative_cost
    } else {
        0.0
    };
    let claims = is_claude
        .then(|| crate::transcript_source::for_session(&app, &session_id)).flatten();
    let mut claude_message = None;
    // Whether a session asked to run in auto mode started a turn without it.
    let mut auto_mode_watch = crate::claude_control::AutoModeWatch::default();
    #[cfg(unix)]
    let shim_ack = stdout.ack_handle();
    let mut reader = BufReader::new(stdout);
    let mut raw_line: Vec<u8> = Vec::new();
    let mut bytes_consumed: u64 = 0;
    // Byte offset of the earliest unresolved `control_request` for this session.
    // Holding `safe_ack` behind this ensures a live update while an approval
    // prompt is open replays the prompt in the new Verun window.
    let mut approval_hold_offset: Option<u64> = None;
    let mut buffer: Vec<OutputItem> = Vec::new();
    let mut persist_buffer: Vec<OutputItem> = Vec::new();
    let mut last_flush = Instant::now();
    let mut last_persist = Instant::now();
    let mut last_error: Option<String> = None;
    // Subagents / background shells still running after a turn ends, and
    // whether Claude started a turn on its own when one reported back.
    let mut background = BackgroundWork::default();
    let mut resumed_on_own = false;
    // Captured from `system.init` events for the per-turn snapshot hook.
    let mut resume_id_for_snapshot: Option<String> = None;
    // For agents that defer (Codex): hold the captured id until the first
    // turn completes, because the rollout file isn't persisted until then.
    let mut pending_resume_id: Option<String> = None;
    let defers_resume = agent.defers_resume_id_until_turn_end();
    let mut pending_github_invalidations: Vec<Vec<String>> = Vec::new();

    let report_ack = |consumed: u64, hold: &mut Option<u64>| {
        let has_pending = pending_approval_meta
            .iter()
            .any(|e| e.value().session_id == session_id);
        if !has_pending {
            *hold = None;
        }
        #[cfg(unix)]
        let current_abs = shim_ack
            .as_ref()
            .map(|a| a.start_offset().saturating_add(consumed))
            .unwrap_or(consumed);
        #[cfg(not(unix))]
        let current_abs = consumed;
        let safe = hold.unwrap_or(current_abs);
        ack_offset_out.store(safe, Ordering::SeqCst);
        #[cfg(unix)]
        if let Some(a) = &shim_ack {
            a.ack(safe);
        }
    };

    loop {
        if detached.load(Ordering::SeqCst) {
            break;
        }
        // Flush on a fixed cadence from the last flush, so a steady stream of
        // lines that skip the post-line flush check cannot starve it.
        let deadline = tokio::time::sleep_until((last_flush + FLUSH_INTERVAL).into());
        tokio::pin!(deadline);
        let persist_deadline = tokio::time::sleep_until((last_persist + PERSIST_INTERVAL).into());
        tokio::pin!(persist_deadline);

        raw_line.clear();
        tokio::select! {
            read_res = reader.read_until(b'\n', &mut raw_line) => {
                if detached.load(Ordering::SeqCst) {
                    break;
                }
                match read_res {
                    Ok(n) if n > 0 => {
                        #[cfg(unix)]
                        let line_start_abs = shim_ack
                            .as_ref()
                            .map(|a| a.start_offset().saturating_add(bytes_consumed))
                            .unwrap_or(bytes_consumed);
                        #[cfg(not(unix))]
                        let line_start_abs = bytes_consumed;
                        bytes_consumed = bytes_consumed.saturating_add(n as u64);
                        let line = String::from_utf8_lossy(&raw_line)
                            .trim_end_matches(['\r', '\n'])
                            .to_string();
                        if crate::logfile::log_raw_stream() {
                            eprintln!("[verun][stream][{session_id}] {line}");
                        }

                        // Cleanly skip non-JSON garbage (e.g. `[SandboxDebug]` lines the CLI
                        // can interleave under permission/sandbox modes). Matches the
                        // claude-agent-sdk-python fix for issue #347.
                        let trimmed = line.trim_start();
                        if !trimmed.starts_with('{') {
                            if !trimmed.is_empty() {
                                eprintln!("[verun][stream][{session_id}] skipping non-JSON: {trimmed}");
                            }
                            continue;
                        }

                        // Parse each line exactly once. Every downstream check (control_request,
                        // control_response, resume_id extraction, rate_limit, event parse) now
                        // works off this one `Value`.
                        let mut v: serde_json::Value = match serde_json::from_str(&line) {
                            Ok(v) => v,
                            Err(e) => {
                                eprintln!("[verun][stream][{session_id}] JSON parse error: {e}");
                                // Keep the raw line visible in the UI rather than silently dropping it
                                buffer.push(OutputItem::Raw { text: line.clone() });
                                continue;
                            }
                        };
                        let display_owned = claims.as_ref().is_none_or(|claims| {
                            claims.lock().unwrap().stream(&mut v, &mut claude_message)
                        });
                        let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
                        if msg_type == "control_request" && approval_hold_offset.is_none() {
                            approval_hold_offset = Some(line_start_abs);
                        }

                        // Keep the reported status honest between user turns: a
                        // background task finishing ends "background", and Claude
                        // producing output on its own is "running".
                        if !busy.load(Ordering::SeqCst) {
                            let next = idle_between_turns_status(
                                &v,
                                &mut background,
                                &mut resumed_on_own,
                                aborted_turn.load(Ordering::SeqCst),
                            );
                            if let Some(status) = next {
                                if status == "running" {
                                    busy.store(true, Ordering::SeqCst);
                                }
                                let _ = db_tx.send(DbWrite::UpdateSessionStatus {
                                    id: session_id.clone(),
                                    status: status.to_string(),
                                }).await;
                                let _ = app.emit(
                                    "session-status",
                                    SessionStatusEvent { session_id: session_id.clone(), status: status.to_string(), error: None },
                                );
                            }
                        } else {
                            background.observe(&v);
                        }

                        // Incoming `control_response` — resolve the matching pending oneshot so
                        // IPC callers like `interrupt_session` / `get_session_context_usage`
                        // can unblock. No UI emission for these.
                        if msg_type == "control_response" {
                            if let Some(response) = v.get("response") {
                                if let Some(req_id) = response.get("request_id").and_then(|r| r.as_str()) {
                                    if let Some((_, tx)) = pending_control_responses.remove(req_id) {
                                        let subtype = response.get("subtype").and_then(|s| s.as_str()).unwrap_or("");
                                        let result = if subtype == "error" {
                                            Err(response.get("error")
                                                .and_then(|e| e.as_str())
                                                .unwrap_or("CLI returned error")
                                                .to_string())
                                        } else {
                                            Ok(response.get("response").cloned().unwrap_or(serde_json::Value::Null))
                                        };
                                        let _ = tx.send(result);
                                    }
                                }
                            }
                            if buffer.is_empty() && persist_buffer.is_empty() {
                                report_ack(bytes_consumed, &mut approval_hold_offset);
                            }
                            continue;
                        }

                        // Intercept control_request for tool approval. Flush first so
                        // the text leading up to the tool call lands before the prompt,
                        // and ack everything strictly before the control_request so an
                        // update while waiting for the user replays only the prompt.
                        if msg_type == "control_request" {
                            emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                            last_flush = Instant::now();
                            flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                            last_persist = Instant::now();
                            report_ack(bytes_consumed, &mut approval_hold_offset);
                        }
                        if let Some(cr) = handle_control_request(
                            &app, &session_id, &task_id, &v, &stdin,
                            &pending_approvals, &pending_approval_meta,
                            &pending_control_responses, &*agent,
                            &trust_level, &db_tx,
                        ).await {
                            if cr.handled {
                                if let Some(tool_start) = cr.tool_start {
                                    buffer.push(tool_start);
                                    emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                                    last_flush = Instant::now();
                                    flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                                    last_persist = Instant::now();
                                }
                                // Approval resolved: clear hold & ack past this control_request immediately.
                                report_ack(bytes_consumed, &mut approval_hold_offset);
                                continue;
                            }
                        }

                        if msg_type == "system"
                            && v.get("subtype").and_then(|s| s.as_str()) == Some("init")
                        {
                            if let Some(servers) = crate::claude_control::parse_mcp_servers(&v) {
                                let _ = app.emit(
                                    "mcp-servers",
                                    McpServersEvent { session_id: session_id.clone(), servers },
                                );
                            }
                            if let Some(commands) = extract_slash_commands(&v) {
                                let _ = app.emit(
                                    "session-slash-commands",
                                    SessionSlashCommandsEvent {
                                        session_id: session_id.clone(),
                                        commands,
                                    },
                                );
                            }
                            let base_mode =
                                agent.base_permission_mode(TrustLevel::from_atomic(&trust_level));
                            if let Some(mode) = auto_mode_watch.observe(&v, base_mode) {
                                emit_auto_mode_unavailable(
                                    &app,
                                    &session_id,
                                    Some(format!("the turn started in the {mode} permission mode")),
                                );
                            }
                        }

                        if let Some(compacting) = extract_compacting_status(&v) {
                            let _ = app.emit(
                                "session-compacting",
                                SessionCompactingEvent {
                                    session_id: session_id.clone(),
                                    compacting,
                                },
                            );
                        }

                        // Extract the resume session id via the agent's own logic
                        if resume_id_for_snapshot.is_none() {
                            if let Some(sid) = agent.extract_resume_id(&v) {
                                resume_id_for_snapshot = Some(sid.clone());
                                if defers_resume {
                                    pending_resume_id = Some(sid);
                                } else {
                                    let _ = db_tx.send(crate::db::DbWrite::SetResumeSessionId {
                                        id: session_id.clone(),
                                        resume_session_id: sid.clone(),
                                    }).await;
                                    let _ = app.emit(
                                        "session-resume-id",
                                        SessionResumeIdEvent {
                                            session_id: session_id.clone(),
                                            resume_session_id: sid,
                                        },
                                    );
                                }
                            }
                        }

                        // Intercept rate_limit_event — emit as separate Tauri event
                        if msg_type == "rate_limit_event" {
                            if let Some(info) = v.get("rate_limit_info") {
                                let _ = app.emit(
                                    "rate-limit-info",
                                    RateLimitInfoEvent::from_info(&session_id, &account_key, info),
                                );
                            }
                            if buffer.is_empty() && persist_buffer.is_empty() {
                                report_ack(bytes_consumed, &mut approval_hold_offset);
                            }
                            continue;
                        }

                        // Parse NDJSON into structured items (already have Value — no re-parse)
                        let mut items = if display_owned { parse_sdk_event_value(&v) } else { Vec::new() };
                        if is_claude {
                            for item in &mut items {
                                if let OutputItem::TurnEnd { cost: Some(raw), .. } = item {
                                    *raw = cumulative_cost_delta(&mut prev_cumulative_cost, *raw);
                                }
                            }
                        }

                        let mut is_turn_end = false;
                        for item in &items {
                            if let Some(scopes) = process_github_remote_invalidation(
                                &mut pending_github_invalidations,
                                item,
                            ) {
                                let _ = app.emit(
                                    "github-remote-invalidated",
                                    GitHubRemoteInvalidatedEvent {
                                        task_id: task_id.clone(),
                                        scopes,
                                    },
                                );
                            }
                            // Issue #230: detect ScheduleWakeup tool calls and
                            // record a row so the scheduler can resume this
                            // session with the model's follow-up prompt.
                            if let Some(w) = crate::wakeup::wakeup_from_tool_start(
                                &session_id,
                                item,
                                epoch_ms(),
                            ) {
                                let _ = db_tx
                                    .send(DbWrite::InsertScheduledWakeup(w))
                                    .await;
                            }
                            if matches!(item, OutputItem::CompactBoundary { .. }) {
                                let _ = app.emit(
                                    "session-compacting",
                                    SessionCompactingEvent {
                                        session_id: session_id.clone(),
                                        compacting: false,
                                    },
                                );
                            }
                            if let OutputItem::TurnEnd { error: ref err, .. } = item {
                                is_turn_end = true;
                                if err.is_some() {
                                    last_error.clone_from(err);
                                }
                            }
                        }
                        for item in items {
                            push_coalesced(&mut buffer, item);
                        }

                        // Deltas are batched per FLUSH_INTERVAL (30 ms) for live UI
                        // responsiveness and coalesced into `persist_buffer` per
                        // PERSIST_INTERVAL (1 s) for compact SQLite storage. On turn end
                        // we ALWAYS flush both so TurnEnd reaches the frontend and DB
                        // before the session goes idle and before any turn-snapshot marker.
                        // Whenever we persist, also drain `buffer` first so `report_ack`
                        // never advances past unpersisted items still sitting in `buffer`.
                        let should_persist = is_turn_end || last_persist.elapsed() >= PERSIST_INTERVAL;
                        if should_persist || last_flush.elapsed() >= FLUSH_INTERVAL {
                            emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                            last_flush = Instant::now();
                        }
                        if should_persist {
                            flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                            last_persist = Instant::now();
                            report_ack(bytes_consumed, &mut approval_hold_offset);
                        }

                        // Commit the deferred resume id once a turn has completed —
                        // by this point the agent (e.g. Codex) has written its
                        // rollout file, so the id is safe to use for future resumes.
                        if is_turn_end {
                            if let Some(sid) = pending_resume_id.take() {
                                let _ = db_tx.send(crate::db::DbWrite::SetResumeSessionId {
                                    id: session_id.clone(),
                                    resume_session_id: sid.clone(),
                                }).await;
                                let _ = app.emit(
                                    "session-resume-id",
                                    SessionResumeIdEvent {
                                        session_id: session_id.clone(),
                                        resume_session_id: sid,
                                    },
                                );
                            }
                        }

                        // For one-shot-per-turn agents (e.g. Codex), close stdin so
                        // the CLI exits and we respawn on next send. For persistent
                        // agents (Claude), keep stdin open — `busy=false` signals the
                        // process is ready for the next turn. Since the process never
                        // exits, the monitor's post-stream status emission never fires,
                        // so we emit it here: idle on success, error (with the provider
                        // message) on an API/auth failure so the retry banner renders.
                        if is_turn_end {
                            if !agent.persists_across_turns() {
                                let mut guard = stdin.lock().await;
                                drop(guard.take());
                            } else {
                                let (status, error) = turn_end_status(&last_error, &background);
                                resumed_on_own = false;
                                let _ = db_tx.send(DbWrite::UpdateSessionStatus {
                                    id: session_id.clone(),
                                    status: status.to_string(),
                                }).await;
                                let _ = app.emit(
                                    "session-status",
                                    SessionStatusEvent {
                                        session_id: session_id.clone(),
                                        status: status.to_string(),
                                        error,
                                    },
                                );
                                // Clear so the next turn starts clean — the error is
                                // associated with the turn that just ended, not future ones.
                                last_error = None;
                            }
                            busy.store(false, Ordering::SeqCst);
                            aborted_turn.store(false, Ordering::SeqCst);
                        }

                        // Fire-and-forget: snapshot the worktree and persist a turn_snapshots
                        // row keyed to the latest assistant message uuid in the on-disk JSONL.
                        // Used by the "fork from this message" feature. We deliberately do
                        // NOT await this so the stream loop is never blocked on git I/O.
                        if is_turn_end && agent.uses_claude_jsonl() {
                            let sid = session_id.clone();
                            let wt = worktree_path.clone();
                            let csid = resume_id_for_snapshot.clone();
                            let home = claude_home.clone();
                            let dbtx = db_tx.clone();
                            let app2 = app.clone();
                            tokio::spawn(async move {
                                snapshot_turn_best_effort(
                                    &sid,
                                    &wt,
                                    csid.as_deref(),
                                    &home,
                                    &dbtx,
                                    &app2,
                                )
                                .await;
                            });
                        }
                    }
                    Ok(_) => break,
                    Err(_) => break,
                }
            }
            _ = &mut deadline, if !buffer.is_empty() => {
                if detached.load(Ordering::SeqCst) {
                    break;
                }
                emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                last_flush = Instant::now();
            }
            _ = &mut persist_deadline, if !persist_buffer.is_empty() => {
                if detached.load(Ordering::SeqCst) {
                    break;
                }
                emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                last_flush = Instant::now();
                flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                last_persist = Instant::now();
                report_ack(bytes_consumed, &mut approval_hold_offset);
            }
        }
    }

    // When detached for a live update, leave any unflushed tail in `buffer` /
    // `persist_buffer` unpersisted because its bytes (>= ack_offset) will be
    // replayed by the newly launched Verun process from the shim.
    if !detached.load(Ordering::SeqCst) {
        emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
        flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
        report_ack(bytes_consumed, &mut approval_hold_offset);
    }
    StreamResult { error: last_error }
}

/// JSON-RPC streaming loop for Codex `app-server`. Mirrors the legacy
/// `stream_and_capture` but consumes `RpcEvent`s instead of parsing
/// NDJSON from stdout. Server-originated approval requests are routed
/// through `pending_approvals` the same way Claude's `control_request`
/// tool approvals are.
#[allow(clippy::too_many_arguments)]
pub async fn stream_and_capture_rpc(
    app: AppHandle,
    session_id: String,
    task_id: String,
    mut events_rx: tokio::sync::mpsc::UnboundedReceiver<crate::agent::rpc::RpcEvent>,
    stdin: Arc<TokioMutex<Option<AgentStdin>>>,
    busy: Arc<AtomicBool>,
    _pending_approvals: PendingApprovals,
    _pending_approval_meta: PendingApprovalMeta,
    db_tx: DbWriteTx,
    agent: &dyn crate::agent::Agent,
    // Slot populated by the `turn/start` response watcher and read by
    // `abort_message`. The stream loop clears it on `turn/completed` so the
    // next abort cannot target a stale (already-finished) turn id.
    current_turn_id: Arc<TokioMutex<Option<String>>>,
    // Live task trust level, checked on incoming RPC approval requests.
    trust_level: Arc<std::sync::atomic::AtomicU8>,
    // Worktree path — used to persist Codex plan-mode proposals as markdown
    // under `<worktree>/.verun/plans/` so restoring the session can re-open
    // them via the existing `planFilePathForSession` flow.
    worktree_path: std::path::PathBuf,
) -> StreamResult {
    let mut buffer: Vec<OutputItem> = Vec::new();
    let mut persist_buffer: Vec<OutputItem> = Vec::new();
    let mut last_flush = Instant::now();
    let mut last_persist = Instant::now();
    let mut last_error: Option<String> = None;
    // `turn/completed` from `codex app-server` does not carry token usage —
    // usage arrives via the separate `thread/tokenUsage/updated` notification
    // that fires throughout the turn. Cache the most recent breakdown so we
    // can populate the next `TurnEnd` before emitting it to the UI / db.
    let mut last_token_usage: Option<crate::agent::RpcTokenUsage> = None;
    let mut pending_github_invalidations: Vec<Vec<String>> = Vec::new();

    loop {
        // Flush on a fixed cadence from the last flush, so a steady stream of
        // lines that skip the post-line flush check cannot starve it.
        let deadline = tokio::time::sleep_until((last_flush + FLUSH_INTERVAL).into());
        tokio::pin!(deadline);
        let persist_deadline = tokio::time::sleep_until((last_persist + PERSIST_INTERVAL).into());
        tokio::pin!(persist_deadline);

        tokio::select! {
            ev = events_rx.recv() => {
                let Some(ev) = ev else { break };
                match ev {
                    crate::agent::rpc::RpcEvent::Notification { method, params } => {
                        eprintln!("[verun][rpc][{session_id}] <- {method}");

                        // Cache the most recent per-turn token breakdown so a
                        // later `TurnEnd` can be stamped with the values. Some
                        // agents (Codex) report usage on a dedicated
                        // notification that yields no UI items — for those the
                        // agent returns `Some` here and we swallow the frame.
                        // Agents that fold usage into their turn-end item
                        // return `None` and let the decoder emit it.
                        if let Some(usage) = agent.rpc_extract_usage(&method, &params) {
                            last_token_usage = Some(usage);
                            continue;
                        }

                        let raw_items = agent.rpc_decode_notification(&method, &params);
                        let items: Vec<OutputItem> = raw_items
                            .into_iter()
                            .map(|it| patch_turn_end_with_usage(it, &last_token_usage))
                            .map(|it| persist_plan_if_ready(it, &worktree_path))
                            .collect();
                        let mut is_turn_end = false;

                        for item in &items {
                            if let Some(scopes) = process_github_remote_invalidation(
                                &mut pending_github_invalidations,
                                item,
                            ) {
                                let _ = app.emit(
                                    "github-remote-invalidated",
                                    GitHubRemoteInvalidatedEvent {
                                        task_id: task_id.clone(),
                                        scopes,
                                    },
                                );
                            }
                            if matches!(item, OutputItem::CompactBoundary { .. }) {
                                let _ = app.emit(
                                    "session-compacting",
                                    SessionCompactingEvent {
                                        session_id: session_id.clone(),
                                        compacting: false,
                                    },
                                );
                            }
                            if let OutputItem::TurnEnd { error: ref err, .. } = item {
                                is_turn_end = true;
                                if err.is_some() {
                                    last_error.clone_from(err);
                                }
                            }
                        }
                        for item in items {
                            push_coalesced(&mut buffer, item);
                        }
                        let should_persist = is_turn_end || last_persist.elapsed() >= PERSIST_INTERVAL;
                        if should_persist || last_flush.elapsed() >= FLUSH_INTERVAL {
                            emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                            last_flush = Instant::now();
                        }
                        if should_persist {
                            flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                            last_persist = Instant::now();
                        }

                        if is_turn_end {
                            let (status, error) = turn_end_session_status(&last_error);
                            let _ = db_tx.send(DbWrite::UpdateSessionStatus {
                                id: session_id.clone(),
                                status: status.to_string(),
                            }).await;
                            let _ = app.emit(
                                "session-status",
                                SessionStatusEvent {
                                    session_id: session_id.clone(),
                                    status: status.to_string(),
                                    error,
                                },
                            );
                            last_error = None;
                            // Reset cached usage so the next turn's
                            // `TurnEnd` reflects that turn only.
                            last_token_usage = None;
                            // Clear the in-flight turn id so a subsequent
                            // abort cannot target this already-finished turn.
                            *current_turn_id.lock().await = None;
                            busy.store(false, Ordering::SeqCst);
                        }

                    }
                    crate::agent::rpc::RpcEvent::ServerRequest {
                        id,
                        method,
                        params,
                    } => {
                        eprintln!(
                            "[verun][rpc][{session_id}] <- req {method} id={id}"
                        );
                        if !agent.rpc_is_approval(&method) {
                            // Truly unknown server-originated request: reply
                            // JSON-RPC method-not-found so the CLI doesn't
                            // sit blocked on a response that never arrives.
                            eprintln!(
                                "[verun][rpc][{session_id}] unhandled server request method: {method} — replying method-not-found"
                            );
                            let frame = serde_json::json!({
                                "id": id,
                                "error": {
                                    "code": -32601,
                                    "message": format!("Method not supported: {method}"),
                                },
                            });
                            if let Ok(mut bytes) = serde_json::to_vec(&frame) {
                                bytes.push(b'\n');
                                let mut guard = stdin.lock().await;
                                if let Some(writer) = guard.as_mut() {
                                    let _ = writer.write_all(&bytes).await;
                                    let _ = writer.flush().await;
                                }
                            }
                            continue;
                        }

                        let request_id = uuid::Uuid::new_v4().to_string();
                        let entry = agent.rpc_build_approval_entry(
                            &session_id,
                            &request_id,
                            &method,
                            &params,
                        );
                        let current_trust = crate::policy::TrustLevel::from_atomic(&trust_level);
                        if agent.rpc_should_auto_approve(current_trust, &method, &params) {
                            let allow_resp = ApprovalResponse {
                                behavior: "allow".to_string(),
                                updated_input: None,
                                message: None,
                            };
                            if let Some(Ok(bytes)) = agent.rpc_encode_approval_response(
                                &method,
                                &id,
                                &allow_resp,
                                &entry.tool_input,
                            ) {
                                let mut guard = stdin.lock().await;
                                if let Some(writer) = guard.as_mut() {
                                    let _ = writer.write_all(&bytes).await;
                                    let _ = writer.flush().await;
                                }
                            }
                            continue;
                        }
                        // The responder task encodes the decision after the
                        // entry has been removed from the meta map, so capture
                        // the tool_input up front. Some agents (Grok) stash
                        // per-request data (e.g. permission option ids) here
                        // that the response encoder needs.
                        let responder_entry_input = entry.tool_input.clone();
                        emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                        last_flush = Instant::now();
                        flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                        last_persist = Instant::now();
                        let _ = app.emit("tool-approval-request", ToolApprovalEvent {
                            request_id: request_id.clone(),
                            session_id: session_id.clone(),
                            tool_name: entry.tool_name.clone(),
                            tool_input: entry.tool_input.clone(),
                            prompt: None,
                            tool_use_id: None,
                        });

                        let (tx, rx) = tokio::sync::oneshot::channel::<ApprovalResponse>();
                        _pending_approvals.insert(request_id.clone(), tx);
                        _pending_approval_meta.insert(request_id.clone(), entry);

                        let responder_app = app.clone();
                        let responder_stdin = stdin.clone();
                        let responder_pending = _pending_approvals.clone();
                        let responder_meta = _pending_approval_meta.clone();
                        let responder_sid = session_id.clone();
                        let responder_agent_kind =
                            crate::agent::AgentKind::parse(
                                agent.kind().as_str(),
                            );
                        let responder_method = method.clone();
                        let responder_id = id.clone();
                        let responder_request_id = request_id.clone();
                        tokio::spawn(async move {
                            let response = rx.await.unwrap_or_else(|_| ApprovalResponse {
                                behavior: "deny".to_string(),
                                updated_input: None,
                                message: None,
                            });
                            responder_pending.remove(&responder_request_id);
                            responder_meta.remove(&responder_request_id);
                            let _ = responder_app.emit(
                                "tool-approval-resolved",
                                ToolApprovalResolvedEvent {
                                    request_id: responder_request_id.clone(),
                                    session_id: responder_sid.clone(),
                                },
                            );
                            let responder_agent = responder_agent_kind.implementation();
                            if let Some(Ok(bytes)) = responder_agent.rpc_encode_approval_response(
                                &responder_method,
                                &responder_id,
                                &response,
                                &responder_entry_input,
                            ) {
                                let mut guard = responder_stdin.lock().await;
                                if let Some(writer) = guard.as_mut() {
                                    let _ = writer.write_all(&bytes).await;
                                    let _ = writer.flush().await;
                                }
                            } else {
                                eprintln!(
                                    "[verun][rpc][{responder_sid}] failed to encode approval response for {responder_method}"
                                );
                            }
                        });
                    }
                    crate::agent::rpc::RpcEvent::PromptCompleted { result } => {
                        if let Some(raw_item) = agent.rpc_decode_turn_response(&result) {
                            let item = patch_turn_end_with_usage(raw_item, &last_token_usage);
                            if let OutputItem::TurnEnd { error: ref err, .. } = item {
                                if err.is_some() {
                                    last_error.clone_from(err);
                                }
                            }
                            push_coalesced(&mut buffer, item);
                            emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                            last_flush = Instant::now();
                            flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                            last_persist = Instant::now();
                            let (status, error) = turn_end_session_status(&last_error);
                            let _ = db_tx
                                .send(DbWrite::UpdateSessionStatus {
                                    id: session_id.clone(),
                                    status: status.to_string(),
                                })
                                .await;
                            let _ = app.emit(
                                "session-status",
                                SessionStatusEvent {
                                    session_id: session_id.clone(),
                                    status: status.to_string(),
                                    error,
                                },
                            );
                            let _ = app.emit(
                                "git-local-changed",
                                GitStatusChangedEvent {
                                    task_id: task_id.clone(),
                                    remote_likely_changed: true,
                                },
                            );
                            last_error = None;
                            last_token_usage = None;
                            *current_turn_id.lock().await = None;
                            busy.store(false, Ordering::SeqCst);
                        }
                    }
                    crate::agent::rpc::RpcEvent::ReaderClosed { reason } => {
                        if let Some(r) = reason {
                            last_error = Some(r);
                        }
                        break;
                    }
                    crate::agent::rpc::RpcEvent::ParseError { line, detail } => {
                        eprintln!(
                            "[verun][rpc][{session_id}] parse error {detail}: {line}"
                        );
                    }
                }
            }
            _ = &mut deadline, if !buffer.is_empty() => {
                emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                last_flush = Instant::now();
            }
            _ = &mut persist_deadline, if !persist_buffer.is_empty() => {
                emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
                last_flush = Instant::now();
                flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
                last_persist = Instant::now();
            }
        }
    }

    emit_buffer(&app, &session_id, &mut buffer, &mut persist_buffer);
    flush_persist_buffer(&session_id, &mut persist_buffer, &db_tx);
    StreamResult { error: last_error }
}

/// Check if a line is a `control_request` for tool approval.
/// Evaluates the policy engine first — auto-approves safe actions, only prompts
/// the user for actions that require approval.
/// Returns `Some(true)` if handled, `Some(false)` if not a control_request, `None` on parse error.
#[allow(clippy::too_many_arguments)]
/// Result from handle_control_request: whether it was handled, plus optional ToolStart to emit
struct ControlRequestResult {
    handled: bool,
    tool_start: Option<OutputItem>,
}

#[allow(clippy::too_many_arguments)]
async fn handle_control_request<W: AsyncWrite + Unpin>(
    app: &AppHandle,
    session_id: &str,
    task_id: &str,
    v: &serde_json::Value,
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending_approvals: &PendingApprovals,
    pending_meta: &PendingApprovalMeta,
    pending_control_responses: &PendingControlResponses,
    agent: &dyn crate::agent::Agent,
    trust_level: &Arc<AtomicU8>,
    db_tx: &DbWriteTx,
) -> Option<ControlRequestResult> {
    if v.get("type").and_then(|t| t.as_str()) != Some("control_request") {
        return Some(ControlRequestResult {
            handled: false,
            tool_start: None,
        });
    }

    let request = v.get("request")?;
    // MCP elicitations ride the approval queue as a pseudo tool so they get
    // the same pending/reload/attention handling as AskUserQuestion.
    let elicitation = crate::claude_control::is_elicitation(request);
    if !elicitation && request.get("subtype").and_then(|s| s.as_str()) != Some("can_use_tool") {
        return Some(ControlRequestResult {
            handled: false,
            tool_start: None,
        });
    }

    let cli_request_id = v
        .get("request_id")
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .to_string();
    let (tool_name, tool_input, prompt) = if elicitation {
        (
            crate::claude_control::ELICITATION_TOOL_NAME.to_string(),
            crate::claude_control::elicitation_tool_input(request),
            None,
        )
    } else {
        (
            request
                .get("tool_name")
                .and_then(|t| t.as_str())
                .unwrap_or("unknown")
                .to_string(),
            request.get("input").cloned().unwrap_or(serde_json::Value::Null),
            crate::claude_control::parse_approval_prompt(request),
        )
    };

    // Build a ToolStart item so the frontend knows which tool is running
    let input_str = if tool_input.is_null()
        || (tool_input.is_object() && tool_input.as_object().map(|o| o.is_empty()).unwrap_or(true))
    {
        String::new()
    } else {
        serde_json::to_string_pretty(&tool_input).unwrap_or_default()
    };
    let tool_use_id = request_tool_use_id(request);
    let tool_start = (!elicitation).then(|| OutputItem::ToolStart {
        tool: tool_name.clone(),
        input: input_str,
        id: tool_use_id.clone(),
    });

    // Evaluate policy — load trust level fresh so mid-run IPC edits apply.
    let result = if elicitation {
        policy::PolicyResult {
            decision: PolicyDecision::RequireApproval,
            reason: "MCP server asked for user input".into(),
        }
    } else {
        crate::claude_control::apply_prompt_policy(
            policy::evaluate(&tool_name, &tool_input, TrustLevel::from_atomic(trust_level)),
            prompt.as_ref(),
        )
    };
    let input_summary = policy::summarize_input(&tool_name, &tool_input);

    // Fire-and-forget audit log entry
    let _ = db_tx
        .send(DbWrite::InsertAuditEntry {
            session_id: session_id.to_string(),
            task_id: task_id.to_string(),
            tool_name: tool_name.clone(),
            tool_input_summary: input_summary.clone(),
            decision: result.decision.as_str().to_string(),
            reason: result.reason.clone(),
            created_at: crate::task::epoch_ms(),
        })
        .await;

    match result.decision {
        PolicyDecision::AutoAllow => {
            // Auto-approve: write allow response directly to stdin
            let allow = serde_json::json!({
                "behavior": "allow",
                "updatedInput": tool_input,
            });
            write_tool_answer(
                stdin,
                pending_control_responses,
                agent,
                &cli_request_id,
                allow,
                None,
            )
            .await;

            // Notify frontend (lightweight event for UI indicator)
            let _ = app.emit(
                "policy-auto-approved",
                PolicyAutoApprovedEvent {
                    session_id: session_id.to_string(),
                    tool_name,
                    tool_input_summary: input_summary,
                    decision: result.decision,
                    reason: result.reason,
                },
            );

            Some(ControlRequestResult {
                handled: true,
                tool_start,
            })
        }
        PolicyDecision::RequireApproval => {
            // Original behavior: emit to frontend, wait for user response
            let request_id = uuid::Uuid::new_v4().to_string();

            let _ = app.emit(
                "tool-approval-request",
                ToolApprovalEvent {
                    request_id: request_id.clone(),
                    session_id: session_id.to_string(),
                    tool_name: tool_name.clone(),
                    tool_input: tool_input.clone(),
                    prompt: prompt.clone(),
                    tool_use_id: tool_use_id.clone(),
                },
            );

            let (tx, rx) = tokio::sync::oneshot::channel::<ApprovalResponse>();
            pending_approvals.insert(request_id.clone(), tx);
            pending_meta.insert(
                request_id.clone(),
                PendingApprovalEntry {
                    request_id: request_id.clone(),
                    session_id: session_id.to_string(),
                    tool_name: tool_name.clone(),
                    tool_input: tool_input.clone(),
                    prompt,
                    tool_use_id,
                },
            );

            let answer = rx.await.ok();

            pending_approvals.remove(&request_id);
            pending_meta.remove(&request_id);
            let _ = app.emit(
                "tool-approval-resolved",
                ToolApprovalResolvedEvent {
                    request_id: request_id.clone(),
                    session_id: session_id.to_string(),
                },
            );

            let (behavior, updated_input, deny_message) = match &answer {
                Some(resp) => (
                    resp.behavior.clone(),
                    resp.updated_input.clone(),
                    resp.message.clone(),
                ),
                None => ("deny".to_string(), None, None),
            };

            let response_inner = if elicitation {
                crate::claude_control::encode_elicitation_response(answer.as_ref())
            } else if behavior == "allow" {
                let input = updated_input.unwrap_or(tool_input);
                serde_json::json!({
                    "behavior": "allow",
                    "updatedInput": input
                })
            } else {
                let msg = deny_message.unwrap_or_else(|| "User denied this action".to_string());
                serde_json::json!({
                    "behavior": "deny",
                    "message": msg,
                    "interrupt": false
                })
            };

            // An approved plan leaves Plan for the tier's base mode, read now:
            // the tier may have changed while the plan was on screen.
            let leave_plan_for = if elicitation {
                None
            } else {
                crate::claude_control::plan_exit_mode(
                    &tool_name,
                    &behavior,
                    agent.base_permission_mode(TrustLevel::from_atomic(trust_level)),
                )
            };
            let switch = write_tool_answer(
                stdin,
                pending_control_responses,
                agent,
                &cli_request_id,
                response_inner,
                leave_plan_for,
            )
            .await;
            if let (Some(mode), Some((switch_id, answer))) = (leave_plan_for, switch) {
                watch_plan_exit_switch(
                    app,
                    session_id,
                    pending_control_responses,
                    mode,
                    switch_id,
                    answer,
                );
            }

            Some(ControlRequestResult {
                handled: true,
                tool_start,
            })
        }
    }
}

/// Write the answer to a `can_use_tool` request. With `leave_plan_for`, the
/// answer approves a plan, and a switch to that mode is written first: the CLI
/// applies its stdin in order, so ExitPlanMode leaves Plan for that mode. Its
/// own answer comes back through this stream, which can't wait for it here;
/// the switch's request id and pending answer are returned instead.
async fn write_tool_answer<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &PendingControlResponses,
    agent: &dyn crate::agent::Agent,
    cli_request_id: &str,
    response: serde_json::Value,
    leave_plan_for: Option<&str>,
) -> Option<(String, crate::task::ModeAnswer)> {
    let switch = match leave_plan_for {
        Some(mode) => match crate::task::send_permission_mode(stdin, pending, agent, mode).await {
            Ok(switch) => Some(switch),
            Err(e) => {
                eprintln!("[verun][stream] switching to {mode} before the plan's approval: {e}");
                None
            }
        },
        None => None,
    };
    let control_response = serde_json::json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": cli_request_id,
            "response": response,
        }
    });
    let mut payload = serde_json::to_string(&control_response).unwrap_or_default();
    payload.push('\n');
    let mut stdin_guard = stdin.lock().await;
    if let Some(ref mut writer) = *stdin_guard {
        let _ = writer.write_all(payload.as_bytes()).await;
        let _ = writer.flush().await;
    }
    switch
}

/// Record the mode an approved plan switched a process to, and say so when
/// the CLI refused auto mode (the plan then runs in the default mode, and
/// Verun asks for each call).
fn watch_plan_exit_switch(
    app: &AppHandle,
    session_id: &str,
    pending: &PendingControlResponses,
    mode: &'static str,
    switch_id: String,
    answer: crate::task::ModeAnswer,
) {
    use tauri::Manager;
    if let Some(active) = app.try_state::<crate::task::ActiveMap>() {
        crate::task::note_permission_mode(active.inner(), session_id, mode);
    }
    let (app, session_id, pending) = (app.clone(), session_id.to_string(), pending.clone());
    tokio::spawn(async move {
        // This stream reads the answer as soon as the approval is written.
        let limit = Duration::from_secs(10);
        if let Some(reason) =
            crate::task::auto_mode_refusal(mode, &switch_id, answer, &pending, limit).await
        {
            emit_auto_mode_unavailable(&app, &session_id, Some(reason));
        }
    });
}

/// Queue an item for the next flush, merging a streaming delta into the
/// previous item when it continues the same run (text after text, thinking
/// after thinking, plan delta after a delta of the same plan item). Every
/// consumer concatenates such runs (ChatView `rebuildBlocks`, the handoff
/// transcript builder, the Codex live-plan buffer), so one merged item is
/// equivalent to the tokens it replaces - but costs one event, one store
/// push and one DB row per flush instead of one per token.
fn push_coalesced(buffer: &mut Vec<OutputItem>, item: OutputItem) {
    match (buffer.last_mut(), item) {
        (Some(OutputItem::Text { text: acc }), OutputItem::Text { text })
        | (Some(OutputItem::Thinking { text: acc }), OutputItem::Thinking { text }) => {
            acc.push_str(&text)
        }
        (
            Some(OutputItem::CodexPlanDelta { item_id: acc_id, delta: acc }),
            OutputItem::CodexPlanDelta { item_id, delta },
        ) if *acc_id == item_id => acc.push_str(&delta),
        // A subagent's text merges only with its own previous text.
        (
            Some(OutputItem::Subagent { parent_tool_use_id: acc_parent, item: acc }),
            OutputItem::Subagent { parent_tool_use_id, item },
        ) if *acc_parent == parent_tool_use_id => match (acc.as_mut(), *item) {
            (OutputItem::Text { text: acc }, OutputItem::Text { text })
            | (OutputItem::Thinking { text: acc }, OutputItem::Thinking { text }) => acc.push_str(&text),
            (_, item) => buffer.push(OutputItem::Subagent { parent_tool_use_id, item: Box::new(item) }),
        },
        // Only a task's latest state matters: fold progress into the queued
        // event for the same task.
        (_, OutputItem::AgentProgress(p)) => {
            let queued = buffer.iter_mut().find_map(|i| match i {
                OutputItem::AgentProgress(q) if q.task_id == p.task_id => Some(q),
                _ => None,
            });
            match queued {
                Some(q) => q.merge(p),
                None => buffer.push(OutputItem::AgentProgress(p)),
            }
        }
        (_, item) => buffer.push(item),
    }
}

/// Emit the queued items as one `session-output` event and fold them into the
/// coalesced persistence buffer (flushed to SQLite on `PERSIST_INTERVAL`, turn
/// end, approval prompts, or stream exit).
fn emit_buffer(
    app: &AppHandle,
    session_id: &str,
    buffer: &mut Vec<OutputItem>,
    persist_buffer: &mut Vec<OutputItem>,
) {
    if buffer.is_empty() {
        return;
    }

    let items = std::mem::take(buffer);
    for item in &items {
        push_coalesced(persist_buffer, item.clone());
    }
    let _ = app.emit(
        "session-output",
        SessionOutputEvent {
            session_id: session_id.to_string(),
            items,
        },
    );
}

fn flush_persist_buffer(
    session_id: &str,
    persist_buffer: &mut Vec<OutputItem>,
    db_tx: &DbWriteTx,
) {
    if persist_buffer.is_empty() {
        return;
    }
    let items = std::mem::take(persist_buffer);
    persist_items(db_tx, session_id, &items);
}

fn persist_items(db_tx: &DbWriteTx, session_id: &str, items: &[OutputItem]) {
    if items.is_empty() {
        return;
    }
    let line = serde_json::json!({ "type": "verun_items", "items": items }).to_string();
    let now = epoch_ms();
    let _ = db_tx.try_send(DbWrite::InsertOutputLines {
        session_id: session_id.to_string(),
        lines: vec![(line, now)],
    });
}

pub fn map_exit_status(code: Option<i32>) -> &'static str {
    match code {
        Some(0) => "done",
        Some(_) => "error",
        None => "error",
    }
}

/// Decide the `session-status` event payload to emit at turn_end for a
/// persistent agent. The process stays alive, so we can't wait for exit —
/// a turn-level error (e.g. API 401, overload) must propagate as the
/// session status so the frontend can render the retry banner.
/// Background work (subagents, background shells) Claude reports through
/// `system` task events. A turn can end while it keeps running; Claude may
/// then resume on its own when it reports back.
#[derive(Default)]
pub(crate) struct BackgroundWork {
    tasks: std::collections::HashSet<String>,
}

impl BackgroundWork {
    /// Feed any event; returns true when the set of running tasks changed.
    pub(crate) fn observe(&mut self, v: &serde_json::Value) -> bool {
        if v.get("type").and_then(|t| t.as_str()) != Some("system") {
            return false;
        }
        let Some(id) = v.get("task_id").and_then(|t| t.as_str()) else {
            return false;
        };
        let finished = |status: Option<&str>| {
            matches!(
                status,
                Some("completed" | "failed" | "killed" | "stopped" | "cancelled" | "error")
            )
        };
        match v.get("subtype").and_then(|t| t.as_str()) {
            Some("task_started") => self.tasks.insert(id.to_string()),
            Some("task_notification") => self.tasks.remove(id),
            Some("task_updated")
                if finished(v.pointer("/patch/status").and_then(|s| s.as_str())) =>
            {
                self.tasks.remove(id)
            }
            _ => false,
        }
    }
    pub(crate) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// Output from the main agent itself (not a subagent or a task event): seen
/// between user turns, it means Claude resumed on its own.
pub(crate) fn is_main_agent_output(v: &serde_json::Value) -> bool {
    matches!(v.get("type").and_then(|t| t.as_str()), Some("assistant" | "stream_event"))
        && v
            .get("parent_tool_use_id")
            .and_then(|p| p.as_str())
            .is_none_or(|p| p.is_empty())
}

/// Status transition when a frame arrives between user turns (`!busy`).
pub(crate) fn idle_between_turns_status(
    v: &serde_json::Value,
    background: &mut BackgroundWork,
    resumed_on_own: &mut bool,
    aborted_turn: bool,
) -> Option<&'static str> {
    if background.observe(v) && background.is_empty() && !*resumed_on_own {
        Some("idle")
    } else if !*resumed_on_own && !aborted_turn && is_main_agent_output(v) {
        *resumed_on_own = true;
        Some("running")
    } else {
        None
    }
}

/// Turn-end status: an error wins, then still-running background work.
pub(crate) fn turn_end_status(
    err: &Option<String>,
    bg: &BackgroundWork,
) -> (&'static str, Option<String>) {
    match turn_end_session_status(err) {
        ("idle", None) if !bg.is_empty() => ("background", None),
        other => other,
    }
}

pub fn turn_end_session_status(err: &Option<String>) -> (&'static str, Option<String>) {
    match err {
        Some(msg) => ("error", Some(msg.clone())),
        None => ("idle", None),
    }
}

fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Per-turn token accounting captured from `thread/tokenUsage/updated`.
/// `cached_input_tokens` is the "cache read" count reported by the upstream
/// model — Codex does not currently report a separate "cache write" number,
/// so that field stays `None` on emitted `TurnEnd` items.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

/// Pull the per-turn usage (`tokenUsage.last`) out of a
/// `thread/tokenUsage/updated` params object. Returns `None` if the shape is
/// unrecognised so the caller can simply skip the frame.
pub fn extract_codex_token_usage(params: &serde_json::Value) -> Option<CodexTokenUsage> {
    let last = params.pointer("/tokenUsage/last")?;
    let input_tokens = last
        .get("inputTokens")
        .or_else(|| last.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = last
        .get("outputTokens")
        .or_else(|| last.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_input_tokens = last
        .get("cachedInputTokens")
        .or_else(|| last.get("cached_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    Some(CodexTokenUsage {
        input_tokens,
        output_tokens,
        cached_input_tokens,
    })
}

/// Stamp the most recent `thread/tokenUsage/updated` breakdown onto a
/// `TurnEnd` item. Leaves non-`TurnEnd` items untouched.
pub fn patch_turn_end_with_usage(
    item: OutputItem,
    usage: &Option<crate::agent::RpcTokenUsage>,
) -> OutputItem {
    match (item, usage) {
        (
            OutputItem::TurnEnd {
                status,
                cost,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                error,
            },
            Some(u),
        ) => OutputItem::TurnEnd {
            status,
            cost,
            input_tokens: input_tokens.or(Some(u.input_tokens)),
            output_tokens: output_tokens.or(Some(u.output_tokens)),
            cache_read_tokens: cache_read_tokens.or(Some(u.cached_input_tokens)),
            cache_write_tokens,
            error,
        },
        (item, _) => item,
    }
}

/// Persist a finalized Codex plan-mode proposal to
/// `<worktree>/.verun/plans/plan-<YYYYMMDD-HHmmss>.md`. Returns the absolute
/// path on success. Errors are non-fatal — the caller surfaces the plan in
/// the viewer either way, the file is just for restore / user reference.
pub fn persist_codex_plan_markdown(
    worktree_path: &Path,
    item_id: &str,
    text: &str,
) -> std::io::Result<std::path::PathBuf> {
    let dir = worktree_path.join(".verun").join("plans");
    std::fs::create_dir_all(&dir)?;
    // Use Unix epoch seconds for a stable, sortable, dependency-free stamp;
    // the frontend formats it for display.
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // itemId tail keeps colliding timestamps separable while staying
    // readable; Codex item ids look like `item_...` (~20+ chars).
    let suffix: String = item_id
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let filename = if suffix.is_empty() {
        format!("plan-{ts}.md")
    } else {
        format!("plan-{ts}-{suffix}.md")
    };
    let path = dir.join(filename);
    std::fs::write(&path, text)?;
    Ok(path)
}

/// Fill in `file_path` on a `CodexPlanReady` item by writing the plan
/// markdown under the worktree. Leaves non-`CodexPlanReady` items untouched.
pub fn persist_plan_if_ready(item: OutputItem, worktree_path: &Path) -> OutputItem {
    match item {
        OutputItem::CodexPlanReady {
            item_id,
            text,
            file_path,
        } => {
            let resolved = file_path.or_else(|| {
                match persist_codex_plan_markdown(worktree_path, &item_id, &text) {
                    Ok(p) => Some(p.to_string_lossy().into_owned()),
                    Err(e) => {
                        eprintln!("[verun][codex-rpc] failed to persist plan markdown: {e}");
                        None
                    }
                }
            });
            OutputItem::CodexPlanReady {
                item_id,
                text,
                file_path: resolved,
            }
        }
        other => other,
    }
}

/// True when a Codex JSON-RPC server-originated request is one of the
/// approval prompts Verun routes through `PendingApprovals`.
pub fn is_codex_approval_method(method: &str) -> bool {
    matches!(
        method,
        "applyPatchApproval"
            | "execCommandApproval"
            | "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "item/permissions/requestApproval"
            | "item/tool/requestUserInput"
    )
}

/// Build the `PendingApprovalEntry` for a Codex JSON-RPC server-originated
/// approval request. Maps the method name onto Verun's canonical tool names
/// so the existing frontend approval UI can render exec / patch / permission
/// prompts without a special-case branch.
pub fn build_codex_approval_entry(
    session_id: &str,
    request_id: &str,
    method: &str,
    params: &serde_json::Value,
) -> PendingApprovalEntry {
    let tool_name = match method {
        "applyPatchApproval" | "item/fileChange/requestApproval" => "Edit",
        "execCommandApproval" | "item/commandExecution/requestApproval" => "Bash",
        "item/permissions/requestApproval" => "Permission",
        "item/tool/requestUserInput" => "AskUserQuestion",
        _ => "Unknown",
    }
    .to_string();
    let tool_input = if method == "item/tool/requestUserInput" {
        build_codex_user_input_tool_input(params)
    } else {
        params.clone()
    };
    PendingApprovalEntry {
        request_id: request_id.to_string(),
        session_id: session_id.to_string(),
        tool_name,
        tool_input,
        prompt: None,
        tool_use_id: None,
    }
}

/// Translate `item/tool/requestUserInput` params into the Claude
/// `AskUserQuestion` `tool_input` shape so the existing UI can render it
/// verbatim: `{ questions: [{ question, header?, options?: [{label, description?}], multiSelect: false }] }`.
/// Preserves the Codex question id per question under `_codexQuestionIds`
/// (keyed by question text) so the responder can build the
/// `Record<questionId, {answers: string[]}>` payload without a second lookup.
fn build_codex_user_input_tool_input(params: &serde_json::Value) -> serde_json::Value {
    let questions_in = params
        .get("questions")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut questions_out: Vec<serde_json::Value> = Vec::with_capacity(questions_in.len());
    let mut ids: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    for q in &questions_in {
        let question = q.get("question").and_then(|v| v.as_str()).unwrap_or("");
        if question.is_empty() {
            continue;
        }
        let header = q.get("header").and_then(|v| v.as_str());
        let id = q.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let options_out = q
            .get("options")
            .and_then(|v| v.as_array())
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| {
                        let label = o.get("label").and_then(|v| v.as_str())?;
                        let description = o.get("description").and_then(|v| v.as_str());
                        let mut m = serde_json::Map::new();
                        m.insert("label".into(), serde_json::Value::String(label.into()));
                        if let Some(d) = description {
                            m.insert("description".into(), serde_json::Value::String(d.into()));
                        }
                        Some(serde_json::Value::Object(m))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut qm = serde_json::Map::new();
        qm.insert(
            "question".into(),
            serde_json::Value::String(question.to_string()),
        );
        if let Some(h) = header {
            qm.insert("header".into(), serde_json::Value::String(h.to_string()));
        }
        qm.insert("options".into(), serde_json::Value::Array(options_out));
        qm.insert("multiSelect".into(), serde_json::Value::Bool(false));
        questions_out.push(serde_json::Value::Object(qm));
        ids.insert(question.to_string(), serde_json::Value::String(id.into()));
    }
    serde_json::json!({
        "questions": questions_out,
        "_codexQuestionIds": serde_json::Value::Object(ids),
    })
}

/// Encode the JSON-RPC response frame for a Codex server-originated approval.
/// Returns `None` if `method` is not a recognised approval request; the outer
/// `Result` surfaces encoder serialization failures.
pub fn encode_codex_approval_response(
    agent: &dyn crate::agent::Agent,
    method: &str,
    server_req_id: &serde_json::Value,
    response: &ApprovalResponse,
) -> Option<Result<Vec<u8>, String>> {
    let behavior = response.behavior.as_str();
    let allow = behavior == "allow";
    match method {
        "applyPatchApproval" | "execCommandApproval" => {
            let decision = if allow {
                crate::agent::CodexRpcDecision::Approved
            } else {
                crate::agent::CodexRpcDecision::Denied
            };
            Some(agent.encode_rpc_review_decision_response(server_req_id, decision))
        }
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            let decision = if allow {
                crate::agent::CodexRpcItemDecision::Accept
            } else {
                crate::agent::CodexRpcItemDecision::Decline
            };
            Some(agent.encode_rpc_item_approval_response(server_req_id, decision))
        }
        "item/permissions/requestApproval" => {
            // Live schema says this response wants
            // `{permissions: GrantedPermissionProfile, scope}` — NOT
            // `{decision: "accept"|"decline"}`. Verun has no UI for granting
            // scoped paths / network yet, so only the deny path is wired up:
            // "allow" falls through to deny so the request does not hang.
            let _ = allow; // granted-permission UI not wired yet
            Some(agent.encode_rpc_permissions_response(
                server_req_id,
                crate::agent::CodexRpcPermissionsDecision::Deny,
            ))
        }
        "item/tool/requestUserInput" => Some(encode_codex_user_input_response(
            server_req_id,
            response.updated_input.as_ref(),
        )),
        _ => None,
    }
}

/// Translate the frontend's `answerQuestion` payload (question-text keyed)
/// back into Codex's `ToolRequestUserInputResponse` shape
/// (question-id keyed, `{answers: string[]}` per entry). The question id
/// side-channel is `updated_input._codexQuestionIds` inserted by
/// `build_codex_user_input_tool_input`.
fn encode_codex_user_input_response(
    server_req_id: &serde_json::Value,
    updated_input: Option<&serde_json::Value>,
) -> Result<Vec<u8>, String> {
    let mut out: serde_json::Map<String, serde_json::Value> = serde_json::Map::new();
    if let Some(input) = updated_input {
        let answers = input.get("answers").and_then(|v| v.as_object());
        let ids = input.get("_codexQuestionIds").and_then(|v| v.as_object());
        if let (Some(answers), Some(ids)) = (answers, ids) {
            for (question_text, answer_val) in answers {
                let Some(answer_text) = answer_val.as_str() else {
                    continue;
                };
                let Some(id_val) = ids.get(question_text) else {
                    continue;
                };
                let Some(id) = id_val.as_str() else { continue };
                out.insert(
                    id.to_string(),
                    serde_json::json!({ "answers": [answer_text] }),
                );
            }
        }
    }
    let frame = serde_json::json!({
        "id": server_req_id,
        "result": { "answers": serde_json::Value::Object(out) },
    });
    let mut bytes =
        serde_json::to_vec(&frame).map_err(|e| format!("serialize user input response: {e}"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

#[cfg(test)]
mod tests {

    #[tokio::test]
    async fn a_panicking_stream_ends_as_an_error_instead_of_a_dead_task() {
        let result = run_stream_guarded(async { panic!("byte index 497 is not a char boundary") }).await;
        assert!(result.panicked);
        assert!(result.result.error.unwrap().contains("internal error"));
        let ok = run_stream_guarded(async { StreamResult { error: None } }).await;
        assert!(!ok.panicked);
        assert!(ok.result.error.is_none());
    }

    use super::*;

    #[test]
    fn latest_assistant_text_uuid_picks_the_last_assistant_line_with_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        let lines = [
            // A user line that merely mentions the word, escaped inside a string.
            r#"{"type":"user","uuid":"u1","message":{"content":"say \"assistant\" please"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"content":[{"type":"text","text":"hi"}]}}"#,
            // Spaced JSON still counts.
            r#"{ "type": "assistant", "uuid": "a2", "message": { "content": [ { "type": "text", "text": "more" } ] } }"#,
            // Tool-use only: not a text reply.
            r#"{"type":"assistant","uuid":"a3","message":{"content":[{"type":"tool_use","id":"t","name":"Bash","input":{}}]}}"#,
            r#"{"type":"user","uuid":"u2","message":{"content":[{"type":"tool_result","content":"big output"}]}}"#,
            "not json",
            "",
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        assert_eq!(latest_assistant_text_uuid(&path).as_deref(), Some("a2"));
    }

    #[test]
    fn latest_assistant_text_uuid_is_none_without_assistant_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(
            &path,
            r#"{"type":"user","uuid":"u1","message":{"content":"the \"assistant\" is quiet"}}"#,
        )
        .unwrap();
        assert_eq!(latest_assistant_text_uuid(&path), None);
        assert_eq!(latest_assistant_text_uuid(&dir.path().join("missing")), None);
    }

    #[test]
    fn parse_text_delta() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Text { text } => assert_eq!(text, "Hello"),
            _ => panic!("Expected Text item"),
        }
    }

    #[test]
    fn parse_thinking_delta() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Let me think..."}}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Thinking { text } => assert_eq!(text, "Let me think..."),
            _ => panic!("Expected Thinking item"),
        }
    }

    #[test]
    fn parse_tool_start() {
        let line = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tool_1","name":"Bash","input":{}}}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Bash"),
            _ => panic!("Expected ToolStart item"),
        }
    }

    #[test]
    fn parse_tool_result() {
        let line = r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tool_1","content":"output here","is_error":false}]}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::ToolResult { text, is_error, .. } => {
                assert_eq!(text, "output here");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult item"),
        }
    }

    #[test]
    fn parse_system_init_is_silent() {
        let line = r#"{"type":"system","subtype":"init","session_id":"abc","model":"claude-sonnet-4-6","tools":[]}"#;
        let items = parse_sdk_event(line);
        assert!(
            items.is_empty(),
            "System messages should be silently consumed"
        );
    }

    #[test]
    fn parse_result_success_with_usage() {
        let line = r#"{"type":"result","subtype":"success","session_id":"abc","total_cost_usd":0.042,"usage":{"input_tokens":100,"output_tokens":50}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd {
                status,
                cost,
                input_tokens,
                output_tokens,
                error,
                ..
            } => {
                assert_eq!(status, "completed");
                assert_eq!(*cost, Some(0.042));
                assert_eq!(*input_tokens, Some(100));
                assert_eq!(*output_tokens, Some(50));
                assert!(error.is_none());
            }
            _ => panic!("Expected TurnEnd item"),
        }
    }

    #[test]
    fn parse_result_without_usage() {
        let line = r#"{"type":"result","subtype":"success","session_id":"abc"}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd {
                cost,
                input_tokens,
                output_tokens,
                ..
            } => {
                assert_eq!(*cost, None);
                assert_eq!(*input_tokens, None);
                assert_eq!(*output_tokens, None);
            }
            _ => panic!("Expected TurnEnd item"),
        }
    }

    #[test]
    fn parse_result_error_with_message() {
        let line = r#"{"type":"result","subtype":"error","error":"API Error: 529 overloaded","session_id":"abc"}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd { status, error, .. } => {
                assert_eq!(status, "error");
                assert_eq!(error.as_deref(), Some("API Error: 529 overloaded"));
            }
            _ => panic!("Expected TurnEnd item"),
        }
    }

    #[test]
    fn parse_result_success_with_is_error_uses_result_text() {
        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"Prompt is too long","api_error_status":400,"session_id":"abc"}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd { status, error, .. } => {
                assert_eq!(status, "error");
                assert_eq!(error.as_deref(), Some("Prompt is too long"));
            }
            _ => panic!("Expected TurnEnd item"),
        }
    }

    #[test]
    fn parse_invalid_json_returns_raw() {
        let line = "not json at all";
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Raw { text } => assert_eq!(text, "not json at all"),
            _ => panic!("Expected Raw item"),
        }
    }

    #[test]
    fn only_main_agent_output_means_claude_resumed_on_its_own() {
        let main = serde_json::json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}});
        let delta = serde_json::json!({"type":"stream_event","event":{}});
        let sub = serde_json::json!({"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[]}});
        let progress = serde_json::json!({"type":"system","subtype":"task_progress","task_id":"t"});
        assert!(is_main_agent_output(&main));
        assert!(is_main_agent_output(&delta));
        assert!(!is_main_agent_output(&sub));
        assert!(!is_main_agent_output(&progress));
    }

    #[test]
    fn stray_output_without_background_work_does_not_flip_idle_session_to_running() {
        let mut bg = BackgroundWork::default();
        let mut resumed = false;
        // Post-abort trailing assistant/stream_event frames must NOT re-enter
        // "running" while the aborted turn is still draining.
        let delta = serde_json::json!({"type":"stream_event","event":{}});
        assert_eq!(idle_between_turns_status(&delta, &mut bg, &mut resumed, true), None);
        assert!(!resumed);

        let main = serde_json::json!({"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}});
        assert_eq!(idle_between_turns_status(&main, &mut bg, &mut resumed, true), None);
        assert!(!resumed);

        // When NOT aborting (e.g. a reattached live-update session whose logs
        // continue streaming, or an autonomous wakeup), live main-agent output
        // MUST flip the session to "running" even without prior background state.
        assert_eq!(idle_between_turns_status(&main, &mut bg, &mut resumed, false), Some("running"));
        assert!(resumed);
    }

    #[test]
    fn background_agents_keep_a_session_working_after_its_turn_ends() {
        let mut bg = BackgroundWork::default();
        let started = serde_json::json!({"type":"system","subtype":"task_started","task_id":"t1","is_backgrounded":true});
        assert!(bg.observe(&started));
        assert!(!bg.is_empty());
        assert_eq!(turn_end_status(&None, &bg).0, "background");
        // Progress doesn't change the count; the notification ends it.
        assert!(!bg.observe(&serde_json::json!({"type":"system","subtype":"task_progress","task_id":"t1"})));
        assert!(bg.observe(&serde_json::json!({"type":"system","subtype":"task_notification","task_id":"t1","status":"completed"})));
        assert!(bg.is_empty());
        assert_eq!(turn_end_status(&None, &bg).0, "idle");
    }

    #[test]
    fn a_task_update_to_a_final_status_ends_it_and_errors_still_win() {
        let mut bg = BackgroundWork::default();
        bg.observe(&serde_json::json!({"type":"system","subtype":"task_started","task_id":"t2"}));
        assert!(!bg.observe(&serde_json::json!({"type":"system","subtype":"task_updated","task_id":"t2","patch":{"description":"x"}})));
        assert_eq!(turn_end_status(&Some("boom".into()), &bg).0, "error");
        assert!(bg.observe(&serde_json::json!({"type":"system","subtype":"task_updated","task_id":"t2","patch":{"status":"killed"}})));
        assert!(bg.is_empty());
        assert!(!bg.observe(&serde_json::json!({"type":"system","subtype":"init"})));
    }

    #[test]
    fn turn_end_session_status_idle_when_no_error() {
        let (status, err) = turn_end_session_status(&None);
        assert_eq!(status, "idle");
        assert!(err.is_none());
    }

    #[test]
    fn turn_end_session_status_error_when_present() {
        // Regression: auth/API errors on persistent Claude sessions were
        // dropped because the persistent-agent turn_end branch always
        // emitted idle. The red retry banner depends on status=error +
        // the provider message propagating through session-status.
        let msg = "API Error: 401 authentication_error".to_string();
        let (status, err) = turn_end_session_status(&Some(msg.clone()));
        assert_eq!(status, "error");
        assert_eq!(err.as_deref(), Some(msg.as_str()));
    }

    #[test]
    fn parse_result_error_during_execution_maps_to_interrupted() {
        // Claude CLI emits this subtype when the user sends a
        // `control_request interrupt` mid-turn. It is NOT an error worth
        // surfacing as a red bubble in chat — the user already knows they
        // hit stop. We map it to a distinct `interrupted` status so the
        // renderer can suppress the bubble entirely.
        let line = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"duration_ms":1000,"session_id":"abc"}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd { status, error, .. } => {
                assert_eq!(status, "interrupted");
                assert!(error.is_none(), "interrupt should not carry an error");
            }
            _ => panic!("Expected TurnEnd item"),
        }
    }

    #[test]
    fn parse_assistant_synthetic_error_emits_error_message_with_raw() {
        // When the Claude API returns an error mid-turn (e.g. "Prompt is
        // too long"), the CLI emits a synthetic assistant message with
        // `model: "<synthetic>"` and a text block carrying the error
        // message. We surface it as an `ErrorMessage` item so the UI can
        // render a single persistent retry banner (no duplicate text / sys
        // bubbles) with the raw JSON available for "Show details".
        let line = r#"{"type":"assistant","message":{"id":"x","model":"<synthetic>","role":"assistant","type":"message","content":[{"type":"text","text":"Prompt is too long"}]},"session_id":"abc","uuid":"u","error":"invalid_request"}"#;
        let items = parse_sdk_event(line);
        let err = items.iter().find_map(|i| match i {
            OutputItem::ErrorMessage { message, raw } => Some((message.clone(), raw.clone())),
            _ => None,
        });
        let (message, raw) = err.expect("expected ErrorMessage item");
        assert_eq!(message, "Prompt is too long");
        let raw = raw.expect("expected raw JSON payload");
        assert!(
            raw.contains("\"<synthetic>\""),
            "raw should carry source JSON: {raw}"
        );
        // Should NOT emit a duplicate plain Text item for the same synthetic error.
        assert!(
            !items.iter().any(|i| matches!(i, OutputItem::Text { .. })),
            "synthetic error must not also emit a plain Text item: {items:?}"
        );
    }

    #[test]
    fn parse_codex_file_change_as_tool_call() {
        let line = r#"{"type":"item.completed","item":{"id":"item_1","type":"file_change","changes":[{"path":"/tmp/verun-normal-test.txt","kind":"add"}],"status":"completed"}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 2);
        match &items[0] {
            OutputItem::ToolStart { tool, input, .. } => {
                assert_eq!(tool, "Write");
                assert_eq!(input, "/tmp/verun-normal-test.txt");
            }
            _ => panic!("Expected ToolStart"),
        }
        match &items[1] {
            OutputItem::ToolResult { text, is_error, .. } => {
                assert_eq!(text, "/tmp/verun-normal-test.txt");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult"),
        }
    }

    #[test]
    fn format_codex_file_change_multiple() {
        let item = serde_json::json!({
            "changes": [
                { "path": "src/a.ts", "kind": "update" },
                { "path": "src/b.ts", "kind": "delete" },
                { "path": "src/c.ts", "kind": "add" }
            ]
        });

        let items = format_codex_file_change(&item);
        assert_eq!(items.len(), 6);
        match &items[0] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Edit"),
            _ => panic!("Expected ToolStart"),
        }
        match &items[2] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Delete"),
            _ => panic!("Expected ToolStart"),
        }
        match &items[4] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Write"),
            _ => panic!("Expected ToolStart"),
        }
    }

    #[test]
    fn parse_codex_file_read_as_tool_call() {
        let line = r#"{"type":"item.completed","item":{"id":"item_3","type":"file_read","path":"/tmp/foo.txt","status":"completed"}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 2);
        match &items[0] {
            OutputItem::ToolStart { tool, input, .. } => {
                assert_eq!(tool, "Read");
                assert_eq!(input, "/tmp/foo.txt");
            }
            _ => panic!("Expected ToolStart"),
        }
        match &items[1] {
            OutputItem::ToolResult { text, is_error, .. } => {
                assert_eq!(text, "/tmp/foo.txt");
                assert!(!is_error);
            }
            _ => panic!("Expected ToolResult"),
        }
    }

    #[test]
    fn parse_rate_limit_ignored() {
        let line = r#"{"type":"rate_limit_event","data":{}}"#;
        let items = parse_sdk_event(line);
        assert!(items.is_empty());
    }

    #[test]
    fn rate_limit_event_carries_the_session_and_its_account() {
        let info = serde_json::json!({
            "status": "allowed",
            "resetsAt": 1_700_000_000,
            "overageResetsAt": 1_700_003_600,
            "rateLimitType": "five_hour",
            "overageStatus": "allowed",
            "isUsingOverage": true,
        });
        let event = RateLimitInfoEvent::from_info("s-001", "a1", &info);
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["sessionId"], "s-001");
        // The UI files the limits under this key: one entry per account.
        assert_eq!(json["accountKey"], "a1");
        assert_eq!(json["status"], "allowed");
        assert_eq!(json["resetsAt"], 1_700_000_000);
        assert_eq!(json["overageResetsAt"], 1_700_003_600);
        assert_eq!(json["rateLimitType"], "five_hour");
        assert_eq!(json["overageStatus"], "allowed");
        assert_eq!(json["isUsingOverage"], true);
    }

    #[test]
    fn rate_limit_event_defaults_what_the_line_leaves_out() {
        let event =
            RateLimitInfoEvent::from_info("s-001", "default:claude", &serde_json::json!({}));
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["accountKey"], "default:claude");
        assert_eq!(json["status"], "");
        assert_eq!(json["resetsAt"], 0);
        assert_eq!(json["overageResetsAt"], 0);
        assert_eq!(json["rateLimitType"], "");
        assert_eq!(json["overageStatus"], "");
        assert_eq!(json["isUsingOverage"], false);
    }

    // -- Subagents --
    fn parsed(lines: &[&str]) -> serde_json::Value {
        let items: Vec<OutputItem> = lines.iter().flat_map(|l| parse_sdk_event(l)).collect();
        serde_json::to_value(&items).unwrap()
    }
    fn parsed_coalesced(lines: &[&str]) -> serde_json::Value {
        pushed(lines.iter().flat_map(|l| parse_sdk_event(l)).collect())
    }

    #[test]
    fn tool_starts_and_results_carry_their_tool_use_id() {
        let start = r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_A","name":"Agent","input":{}}}}"#;
        let snap = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[{"type":"tool_use","id":"toolu_A","name":"Agent","input":{"description":"Review"}}]}}"#;
        let result = r#"{"type":"user","parent_tool_use_id":null,"message":{"content":[{"type":"tool_result","tool_use_id":"toolu_A","content":"done"}]}}"#;
        let v = parsed(&[start, snap, result]);
        assert_eq!(v[0]["kind"], "toolStart");
        assert_eq!(v[0]["id"], "toolu_A");
        assert_eq!(v[1]["id"], "toolu_A");
        assert_eq!(v[2]["kind"], "toolResult");
        assert_eq!(v[2]["toolUseId"], "toolu_A");
    }

    #[test]
    fn approval_requests_carry_the_tool_use_id_they_ask_about() {
        let request = serde_json::json!({"subtype":"can_use_tool","tool_name":"Bash","input":{},"tool_use_id":"toolu_B1"});
        assert_eq!(request_tool_use_id(&request).as_deref(), Some("toolu_B1"));
        assert_eq!(request_tool_use_id(&serde_json::json!({"subtype":"can_use_tool"})), None);
        let event = ToolApprovalEvent {
            request_id: "r".into(),
            session_id: "s".into(),
            tool_name: "Bash".into(),
            tool_input: serde_json::Value::Null,
            prompt: None,
            tool_use_id: Some("toolu_B1".into()),
        };
        assert_eq!(serde_json::to_value(&event).unwrap()["toolUseId"], "toolu_B1");
    }

    #[test]
    fn tool_starts_without_an_id_serialize_as_before() {
        let v = serde_json::to_value(parse_sdk_event(r#"{"type":"tool_call","subtype":"started","tool_call":{"shellToolCall":{"args":{"command":"ls"}}}}"#)).unwrap();
        assert!(v[0].get("id").is_none(), "{v}");
    }

    #[test]
    fn subagent_messages_are_wrapped_with_their_parent_tool_use_id() {
        let snap = r#"{"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"text","text":"Looking"},{"type":"tool_use","id":"toolu_B","name":"Read","input":{"file_path":"a.ts"}}]}}"#;
        let result = r#"{"type":"user","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_B","content":"x"}]}}"#;
        let v = parsed(&[snap, result]);
        assert_eq!(v.as_array().unwrap().len(), 3);
        for item in v.as_array().unwrap() {
            assert_eq!(item["kind"], "subagent");
            assert_eq!(item["parentToolUseId"], "toolu_A");
        }
        assert_eq!(v[0]["item"], serde_json::json!({"kind":"text","text":"Looking"}));
        assert_eq!(v[1]["item"]["kind"], "toolStart");
        assert_eq!(v[1]["item"]["tool"], "Read");
        assert_eq!(v[1]["item"]["id"], "toolu_B");
        assert_eq!(v[2]["item"]["kind"], "toolResult");
        assert_eq!(v[2]["item"]["toolUseId"], "toolu_B");
    }

    #[test]
    fn subagent_stream_deltas_are_dropped_in_favour_of_the_snapshot() {
        let delta = r#"{"type":"stream_event","parent_tool_use_id":"toolu_A","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}}"#;
        assert_eq!(parsed(&[delta]), serde_json::json!([]));
    }

    #[test]
    fn subagent_text_never_merges_with_the_main_agent_or_another_subagent() {
        let main = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"main"}}}"#;
        let a1 = r#"{"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"text","text":"a1"}]}}"#;
        let a2 = r#"{"type":"assistant","parent_tool_use_id":"toolu_A","message":{"content":[{"type":"text","text":"a2"}]}}"#;
        let b = r#"{"type":"assistant","parent_tool_use_id":"toolu_B","message":{"content":[{"type":"text","text":"b"}]}}"#;
        let v = parsed_coalesced(&[main, a1, a2, b, main]);
        let kinds: Vec<_> = v.as_array().unwrap().iter().map(|i| i["kind"].as_str().unwrap().to_string()).collect();
        assert_eq!(kinds, ["text", "subagent", "subagent", "text"]);
        assert_eq!(v[1]["item"]["text"], "a1a2");
        assert_eq!(v[2]["parentToolUseId"], "toolu_B");
    }

    #[test]
    fn task_events_become_agent_progress_items() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_A","description":"Review diff","task_type":"local_agent","subagent_type":"code-reviewer"}"#;
        let progress = r#"{"type":"system","subtype":"task_progress","task_id":"t1","tool_use_id":"toolu_A","description":"Review diff","usage":{"total_tokens":41000,"tool_uses":12,"duration_ms":5000},"last_tool_name":"Read","summary":"reading types.ts"}"#;
        let updated = r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"is_backgrounded":true}}"#;
        let done = r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"toolu_A","status":"failed","summary":"Agent crashed"}"#;
        let v = parsed(&[started, progress, updated, done]);
        assert_eq!(v[0]["kind"], "agentProgress");
        assert_eq!(v[0]["taskId"], "t1");
        assert_eq!(v[0]["toolUseId"], "toolu_A");
        assert_eq!(v[0]["status"], "running");
        assert_eq!(v[0]["subagentType"], "code-reviewer");
        assert_eq!(v[0]["taskType"], "local_agent");
        assert!(v[0]["startedAt"].is_i64());
        assert_eq!(v[1]["totalTokens"], 41000);
        assert_eq!(v[1]["toolUses"], 12);
        assert_eq!(v[1]["durationMs"], 5000);
        assert_eq!(v[1]["lastToolName"], "Read");
        assert_eq!(v[1]["summary"], "reading types.ts");
        assert!(v[1].get("status").is_none());
        assert_eq!(v[2]["isBackgrounded"], true);
        assert_eq!(v[3]["status"], "failed");
        assert!(v[3]["endedAt"].is_i64());
    }

    #[test]
    fn agent_progress_coalesces_per_task_keeping_the_latest_fields() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_A","description":"Review diff"}"#;
        let other = r#"{"type":"system","subtype":"task_started","task_id":"t2","tool_use_id":"toolu_B","description":"Tests"}"#;
        let p1 = r#"{"type":"system","subtype":"task_progress","task_id":"t1","usage":{"tool_uses":1}}"#;
        let p2 = r#"{"type":"system","subtype":"task_progress","task_id":"t1","usage":{"tool_uses":2}}"#;
        let v = parsed_coalesced(&[started, other, p1, p2]);
        assert_eq!(v.as_array().unwrap().len(), 2);
        assert_eq!(v[0]["taskId"], "t1");
        assert_eq!(v[0]["description"], "Review diff");
        assert_eq!(v[0]["status"], "running");
        assert_eq!(v[0]["toolUses"], 2);
        assert_eq!(v[1]["taskId"], "t2");
    }

    #[test]
    fn a_progress_description_is_the_current_step() {
        let started = r#"{"type":"system","subtype":"task_started","task_id":"t1","description":"Implement Task 15"}"#;
        let progress = r#"{"type":"system","subtype":"task_progress","task_id":"t1","description":"Running Confirm the revert"}"#;
        let v = parsed(&[started, progress]);
        assert_eq!(v[0]["description"], "Implement Task 15");
        assert!(v[1].get("description").is_none());
        assert_eq!(v[1]["activity"], "Confirm the revert");
        let c = parsed_coalesced(&[started, progress]);
        assert_eq!(c[0]["description"], "Implement Task 15");
        assert_eq!(c[0]["activity"], "Confirm the revert");
    }

    #[test]
    fn a_restarted_task_drops_what_its_last_run_left() {
        let stopped = r#"{"type":"system","subtype":"task_notification","task_id":"t1","status":"stopped","summary":"didn't finish"}"#;
        let again = r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_S","description":"Implement"}"#;
        let c = parsed_coalesced(&[stopped, again]);
        assert_eq!(c[0]["status"], "running");
        assert!(c[0].get("summary").is_none());
        assert!(c[0].get("endedAt").is_none());
    }

    fn text(t: &str) -> OutputItem {
        OutputItem::Text { text: t.into() }
    }
    fn thinking(t: &str) -> OutputItem {
        OutputItem::Thinking { text: t.into() }
    }
    fn plan_delta(id: &str, d: &str) -> OutputItem {
        OutputItem::CodexPlanDelta { item_id: id.into(), delta: d.into() }
    }
    fn pushed(items: Vec<OutputItem>) -> serde_json::Value {
        let mut buffer = Vec::new();
        for item in items {
            push_coalesced(&mut buffer, item);
        }
        serde_json::to_value(&buffer).unwrap()
    }

    #[test]
    fn adjacent_text_and_thinking_deltas_merge_into_one_item() {
        assert_eq!(
            pushed(vec![thinking("Let "), thinking("me"), text("Hel"), text("lo"), text("!")]),
            serde_json::to_value(vec![thinking("Let me"), text("Hello!")]).unwrap()
        );
    }

    #[test]
    fn deltas_do_not_merge_across_other_items() {
        let tool = OutputItem::ToolStart { tool: "Read".into(), input: "{}".into(), id: None };
        assert_eq!(
            pushed(vec![text("a"), tool.clone(), text("b"), text("c")]),
            serde_json::to_value(vec![text("a"), tool, text("bc")]).unwrap()
        );
    }

    #[test]
    fn codex_plan_deltas_merge_only_within_the_same_plan_item() {
        assert_eq!(
            pushed(vec![plan_delta("p1", "<pro"), plan_delta("p1", "posed"), plan_delta("p2", "x")]),
            serde_json::to_value(vec![plan_delta("p1", "<proposed"), plan_delta("p2", "x")]).unwrap()
        );
    }

    #[test]
    fn flush_interval_is_30ms() {
        assert_eq!(FLUSH_INTERVAL, std::time::Duration::from_millis(30));
    }

    #[test]
    fn persist_items_does_not_drop_output_in_long_sessions() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        persist_items(
            &tx,
            "s-long",
            &[OutputItem::Text {
                text: "still saved".into(),
            }],
        );
        assert!(
            rx.try_recv().is_ok(),
            "long-lived persistent sessions must keep persisting assistant output without dropping"
        );
    }

    #[test]
    fn persist_interval_is_1s() {
        assert_eq!(PERSIST_INTERVAL, std::time::Duration::from_secs(1));
    }

    #[test]
    fn status_event_serializes_as_camel_case() {
        let event = SessionStatusEvent {
            session_id: "s-001".into(),
            status: "done".into(),
            error: None,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["sessionId"], "s-001");
        assert_eq!(json["status"], "done");
    }

    #[test]
    fn git_status_event_serializes_remote_likely_changed_as_camel_case() {
        let event = GitStatusChangedEvent {
            task_id: "t-001".into(),
            remote_likely_changed: true,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["taskId"], "t-001");
        assert_eq!(json["remoteLikelyChanged"], true);
    }

    #[test]
    fn github_remote_debug_event_serializes_as_camel_case() {
        let event = GitHubRemoteDebugEvent {
            task_id: "t-001".into(),
            scope: "overview".into(),
            stage: "fetch-success".into(),
            mode: Some("network-only".into()),
            cache_state: Some("miss".into()),
            from_cache: Some(false),
            duration_ms: Some(42),
            detail: Some("overview".into()),
            emitted_at: 123,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["taskId"], "t-001");
        assert_eq!(json["cacheState"], "miss");
        assert_eq!(json["durationMs"], 42);
        assert_eq!(json["emittedAt"], 123);
    }

    #[test]
    fn github_pr_reopen_triggers_overview_invalidation_after_successful_result() {
        let mut pending = Vec::new();

        let start = OutputItem::ToolStart {
            tool: "Bash".into(),
            input: r#"{"command":"gh pr reopen 5"}"#.into(),
            id: None,
        };
        assert!(process_github_remote_invalidation(&mut pending, &start).is_none());
        assert_eq!(pending, vec![vec!["overview".to_string()]]);

        let result = OutputItem::ToolResult {
            text: "Reopened the existing PR".into(),
            is_error: false,
            tool_use_id: None,
        };
        let scopes = process_github_remote_invalidation(&mut pending, &result);
        assert_eq!(scopes, Some(vec!["overview".to_string()]));
        assert!(pending.is_empty());
    }

    #[test]
    fn github_pr_reopen_does_not_invalidate_on_failed_result() {
        let mut pending = Vec::new();

        let start = OutputItem::ToolStart {
            tool: "Bash".into(),
            input: r#"{"command":"gh pr reopen 5"}"#.into(),
            id: None,
        };
        process_github_remote_invalidation(&mut pending, &start);

        let result = OutputItem::ToolResult {
            text: "failed".into(),
            is_error: true,
            tool_use_id: None,
        };
        let scopes = process_github_remote_invalidation(&mut pending, &result);
        assert_eq!(scopes, None);
        assert!(pending.is_empty());
    }

    #[test]
    fn github_pr_checks_does_not_arm_invalidation() {
        let mut pending = Vec::new();

        let start = OutputItem::ToolStart {
            tool: "Bash".into(),
            input: r#"{"command":"gh pr checks 5"}"#.into(),
            id: None,
        };
        let scopes = process_github_remote_invalidation(&mut pending, &start);
        assert_eq!(scopes, None);
        assert!(pending.is_empty());
    }

    #[test]
    fn output_item_text_serializes() {
        let item = OutputItem::Text {
            text: "hello".into(),
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["kind"], "text");
        assert_eq!(json["text"], "hello");
    }

    #[test]
    fn output_item_thinking_serializes() {
        let item = OutputItem::Thinking { text: "hmm".into() };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["kind"], "thinking");
        assert_eq!(json["text"], "hmm");
    }

    #[test]
    fn output_item_tool_start_serializes() {
        let item = OutputItem::ToolStart {
            tool: "Bash".into(),
            input: "ls".into(),
            id: None,
        };
        let json = serde_json::to_value(&item).unwrap();
        assert_eq!(json["kind"], "toolStart");
        assert_eq!(json["tool"], "Bash");
    }

    #[test]
    fn map_exit_status_zero_is_done() {
        assert_eq!(map_exit_status(Some(0)), "done");
    }

    #[test]
    fn map_exit_status_nonzero_is_error() {
        assert_eq!(map_exit_status(Some(1)), "error");
    }

    #[test]
    fn map_exit_status_signal_is_error() {
        assert_eq!(map_exit_status(None), "error");
    }

    // ── Codex app-server JSON-RPC notification mapping ────────────────

    #[test]
    fn rpc_agent_message_delta_becomes_text() {
        let params = serde_json::json!({
            "delta": "Hello ",
            "itemId": "item_1",
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/agentMessage/delta", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Text { text } => assert_eq!(text, "Hello "),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn rpc_reasoning_text_delta_becomes_thinking() {
        let params = serde_json::json!({
            "delta": "Let me think",
            "itemId": "item_r",
            "contentIndex": 0,
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/reasoning/textDelta", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Thinking { text } => assert_eq!(text, "Let me think"),
            other => panic!("expected Thinking, got {other:?}"),
        }
    }

    #[test]
    fn rpc_reasoning_summary_text_delta_becomes_thinking() {
        let params = serde_json::json!({
            "delta": "Summary bits",
            "itemId": "item_r",
            "summaryIndex": 0,
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/reasoning/summaryTextDelta", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::Thinking { text } => assert_eq!(text, "Summary bits"),
            other => panic!("expected Thinking, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_started_command_execution_becomes_toolstart() {
        // Live app-server emits camelCase item types.
        let params = serde_json::json!({
            "item": {
                "id": "i1",
                "type": "commandExecution",
                "command": "ls -la",
            },
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/started", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::ToolStart { tool, input, .. } => {
                assert_eq!(tool, "shell");
                assert_eq!(input, "ls -la");
            }
            other => panic!("expected ToolStart, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_started_command_execution_snake_case_alias_still_works() {
        let params = serde_json::json!({
            "item": { "id": "i1", "type": "command_execution", "command": "ls" },
        });
        let items = process_codex_rpc_notification("item/started", &params);
        assert_eq!(items.len(), 1);
    }

    #[test]
    fn rpc_item_completed_command_execution_with_exit_code_is_error() {
        let params = serde_json::json!({
            "item": {
                "id": "i3",
                "type": "commandExecution",
                "aggregatedOutput": "bash: bad\n",
                "exitCode": 1,
            },
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::ToolResult { text, is_error, .. } => {
                assert!(is_error);
                assert!(text.contains("bash"));
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_completed_file_change_formats_changes() {
        // Live schema: `kind` is `PatchChangeKind`, an object discriminated
        // by `type`. The older string form is still accepted as a
        // transitional alias; the object form must also produce the right
        // tool (`Write` for "add", `Edit` for "update", `Delete`).
        let params = serde_json::json!({
            "item": {
                "id": "i4",
                "type": "fileChange",
                "changes": [{"path": "/tmp/x.rs", "kind": {"type": "add"}}],
                "status": "completed",
            },
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        assert_eq!(items.len(), 2);
        match &items[0] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Write"),
            other => panic!("expected ToolStart, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_completed_file_change_kind_update_object_is_edit() {
        let params = serde_json::json!({
            "item": {
                "id": "i5",
                "type": "fileChange",
                "changes": [{"path": "/tmp/y.rs", "kind": {"type": "update"}}],
                "status": "completed",
            },
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        match &items[0] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Edit"),
            other => panic!("expected ToolStart, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_completed_file_change_kind_delete_object_is_delete() {
        let params = serde_json::json!({
            "item": {
                "id": "i6",
                "type": "fileChange",
                "changes": [{"path": "/tmp/z.rs", "kind": {"type": "delete"}}],
                "status": "completed",
            },
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        match &items[0] {
            OutputItem::ToolStart { tool, .. } => assert_eq!(tool, "Delete"),
            other => panic!("expected ToolStart, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_completed_agent_message_is_swallowed() {
        // `item/agentMessage/delta` already streams this text; re-emitting on
        // completion would render the same assistant reply twice.
        let params = serde_json::json!({
            "item": {
                "id": "a1",
                "type": "agentMessage",
                "text": "Hello world",
            },
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        assert!(items.is_empty(), "agentMessage must not double-emit");
    }

    #[test]
    fn rpc_item_plan_delta_streams_codex_plan_delta() {
        // Codex plan-mode emits `<proposed_plan>...</proposed_plan>` via a
        // dedicated `item/plan/delta` channel. The delta is routed into a
        // live plan viewer overlay, NOT the chat transcript, so the
        // authoritative completion text doesn't duplicate the stream.
        let params = serde_json::json!({
            "delta": "<proposed_plan>",
            "itemId": "p1",
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/plan/delta", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::CodexPlanDelta { item_id, delta } => {
                assert_eq!(item_id, "p1");
                assert_eq!(delta, "<proposed_plan>");
            }
            other => panic!("expected CodexPlanDelta, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_plan_delta_empty_is_swallowed() {
        let params = serde_json::json!({
            "delta": "",
            "itemId": "p1",
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/plan/delta", &params);
        assert!(items.is_empty());
    }

    #[test]
    fn rpc_item_completed_plan_emits_codex_plan_ready() {
        // The `plan` ThreadItem's `text` is the authoritative plan body;
        // the frontend uses it to finalize the live viewer (deltas may not
        // match concat per schema). The caller fills `filePath` after
        // persisting the markdown.
        let params = serde_json::json!({
            "item": {
                "id": "p1",
                "type": "plan",
                "text": "<proposed_plan>design it</proposed_plan>",
            },
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::CodexPlanReady {
                item_id,
                text,
                file_path,
            } => {
                assert_eq!(item_id, "p1");
                assert!(text.contains("design it"));
                assert!(
                    file_path.is_none(),
                    "filePath is filled by the stream loop after writing"
                );
            }
            other => panic!("expected CodexPlanReady, got {other:?}"),
        }
    }

    #[test]
    fn rpc_item_completed_plan_empty_text_is_swallowed() {
        let params = serde_json::json!({
            "item": {"id": "p1", "type": "plan", "text": ""},
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("item/completed", &params);
        assert!(items.is_empty());
    }

    #[test]
    fn persist_codex_plan_markdown_writes_under_verun_plans() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = persist_codex_plan_markdown(
            tmp.path(),
            "item_abcdef",
            "<proposed_plan>hello</proposed_plan>",
        )
        .expect("write plan");
        assert!(path.starts_with(tmp.path().join(".verun").join("plans")));
        assert!(path.extension().and_then(|e| e.to_str()) == Some("md"));
        let contents = std::fs::read_to_string(&path).expect("read back");
        assert!(contents.contains("hello"));
    }

    #[test]
    fn persist_plan_if_ready_fills_file_path() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let item = OutputItem::CodexPlanReady {
            item_id: "item_xyz".into(),
            text: "body".into(),
            file_path: None,
        };
        match persist_plan_if_ready(item, tmp.path()) {
            OutputItem::CodexPlanReady { file_path, .. } => {
                let path = file_path.expect("filePath populated");
                assert!(path.contains(".verun/plans/plan-"));
                assert!(std::path::Path::new(&path).exists());
            }
            other => panic!("expected CodexPlanReady, got {other:?}"),
        }
    }

    #[test]
    fn persist_plan_if_ready_leaves_other_items_untouched() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let item = OutputItem::Text { text: "hi".into() };
        match persist_plan_if_ready(item, tmp.path()) {
            OutputItem::Text { text } => assert_eq!(text, "hi"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn extract_codex_token_usage_reads_last_breakdown() {
        let params = serde_json::json!({
            "threadId": "t",
            "turnId": "u",
            "tokenUsage": {
                "last": {
                    "inputTokens": 120,
                    "outputTokens": 45,
                    "cachedInputTokens": 10,
                    "reasoningOutputTokens": 0,
                    "totalTokens": 165,
                },
                "total": {
                    "inputTokens": 999,
                    "outputTokens": 999,
                    "cachedInputTokens": 999,
                    "reasoningOutputTokens": 999,
                    "totalTokens": 999,
                },
            },
        });
        let u = extract_codex_token_usage(&params).expect("usage");
        assert_eq!(u.input_tokens, 120);
        assert_eq!(u.output_tokens, 45);
        assert_eq!(u.cached_input_tokens, 10);
    }

    #[test]
    fn patch_turn_end_with_usage_fills_in_missing_fields() {
        let usage = Some(crate::agent::RpcTokenUsage {
            input_tokens: 120,
            output_tokens: 45,
            cached_input_tokens: 10,
        });
        let base = OutputItem::TurnEnd {
            status: "completed".into(),
            cost: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            error: None,
        };
        match patch_turn_end_with_usage(base, &usage) {
            OutputItem::TurnEnd {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                ..
            } => {
                assert_eq!(input_tokens, Some(120));
                assert_eq!(output_tokens, Some(45));
                assert_eq!(cache_read_tokens, Some(10));
            }
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn patch_turn_end_preserves_non_turn_end_items() {
        let item = OutputItem::Text { text: "hi".into() };
        match patch_turn_end_with_usage(item, &None) {
            OutputItem::Text { text } => assert_eq!(text, "hi"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[test]
    fn rpc_turn_plan_updated_becomes_plan_update() {
        let params = serde_json::json!({
            "explanation": "Proposed plan",
            "plan": [
                {"status": "pending", "step": "Read files"},
                {"status": "in_progress", "step": "Write tests"},
            ],
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("turn/plan/updated", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::PlanUpdate { items, explanation } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].status, "pending");
                assert_eq!(items[0].step, "Read files");
                assert_eq!(explanation.as_deref(), Some("Proposed plan"));
            }
            other => panic!("expected PlanUpdate, got {other:?}"),
        }
    }

    #[test]
    fn rpc_turn_diff_updated_becomes_diff_update() {
        let params = serde_json::json!({
            "diff": "--- a\n+++ b\n@@\n-x\n+y\n",
            "threadId": "t",
            "turnId": "u",
        });
        let items = process_codex_rpc_notification("turn/diff/updated", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::DiffUpdate { diff } => assert!(diff.contains("+y")),
            other => panic!("expected DiffUpdate, got {other:?}"),
        }
    }

    #[test]
    fn rpc_turn_completed_becomes_turn_end_with_usage() {
        let params = serde_json::json!({
            "threadId": "t",
            "turn": {
                "id": "u",
                "status": "completed",
                "items": [],
            },
        });
        let items = process_codex_rpc_notification("turn/completed", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::TurnEnd { status, .. } => assert_eq!(status, "completed"),
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn rpc_turn_completed_failed_becomes_error_status() {
        let params = serde_json::json!({
            "threadId": "t",
            "turn": {
                "id": "u",
                "status": "failed",
                "items": [],
                "error": {"message": "overloaded"},
            },
        });
        let items = process_codex_rpc_notification("turn/completed", &params);
        match &items[0] {
            OutputItem::TurnEnd { status, error, .. } => {
                assert_eq!(status, "error");
                assert_eq!(error.as_deref(), Some("overloaded"));
            }
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn rpc_error_notification_becomes_error_message() {
        let params = serde_json::json!({
            "threadId": "t",
            "turnId": "u",
            "willRetry": false,
            "error": {"message": "unauthorized"},
        });
        let items = process_codex_rpc_notification("error", &params);
        assert_eq!(items.len(), 1);
        match &items[0] {
            OutputItem::ErrorMessage { message, .. } => assert!(message.contains("unauthorized")),
            other => panic!("expected ErrorMessage, got {other:?}"),
        }
    }

    #[test]
    fn rpc_lifecycle_notifications_are_ignored() {
        for m in [
            "thread/started",
            "turn/started",
            "thread/status/changed",
            "thread/closed",
            "thread/tokenUsage/updated",
            "item/commandExecution/outputDelta",
        ] {
            let items = process_codex_rpc_notification(m, &serde_json::json!({}));
            assert!(items.is_empty(), "{m} should be swallowed");
        }
    }

    #[test]
    fn codex_approval_entry_maps_exec_to_bash_tool() {
        let entry = build_codex_approval_entry(
            "session-1",
            "req-123",
            "execCommandApproval",
            &serde_json::json!({"command": ["rm", "-rf", "node_modules"]}),
        );
        assert_eq!(entry.request_id, "req-123");
        assert_eq!(entry.session_id, "session-1");
        assert_eq!(entry.tool_name, "Bash");
        assert_eq!(
            entry.tool_input,
            serde_json::json!({"command": ["rm", "-rf", "node_modules"]})
        );
    }

    #[test]
    fn codex_approval_entry_maps_patch_to_edit_tool() {
        let entry = build_codex_approval_entry(
            "s",
            "r",
            "applyPatchApproval",
            &serde_json::json!({"changes": {}}),
        );
        assert_eq!(entry.tool_name, "Edit");
    }

    #[test]
    fn codex_approval_entry_maps_item_command_execution_to_bash() {
        let entry = build_codex_approval_entry(
            "s",
            "r",
            "item/commandExecution/requestApproval",
            &serde_json::json!({}),
        );
        assert_eq!(entry.tool_name, "Bash");
    }

    #[test]
    fn codex_approval_entry_maps_item_file_change_to_edit() {
        let entry = build_codex_approval_entry(
            "s",
            "r",
            "item/fileChange/requestApproval",
            &serde_json::json!({}),
        );
        assert_eq!(entry.tool_name, "Edit");
    }

    #[test]
    fn encode_codex_approval_allow_maps_to_approved_for_exec() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "execCommandApproval",
            &serde_json::json!("srv-1"),
            &approval_response("allow"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("\"decision\":\"approved\""), "{s}");
        assert!(s.contains("\"id\":\"srv-1\""));
    }

    #[test]
    fn encode_codex_approval_deny_maps_to_denied_for_exec() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "applyPatchApproval",
            &serde_json::json!(42),
            &approval_response("deny"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("\"decision\":\"denied\""), "{s}");
    }

    #[test]
    fn encode_codex_approval_allow_maps_to_accept_for_item_method() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "item/fileChange/requestApproval",
            &serde_json::json!("x"),
            &approval_response("allow"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("\"decision\":\"accept\""), "{s}");
    }

    #[test]
    fn encode_codex_approval_permissions_deny_sends_empty_permissions() {
        // `item/permissions/requestApproval` expects `{permissions, scope}`,
        // not `{decision}`. Deny = empty permissions at turn scope.
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "item/permissions/requestApproval",
            &serde_json::json!("y"),
            &approval_response("deny"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(!s.contains("\"decision\""), "{s}");
        assert!(s.contains("\"permissions\":{}"), "{s}");
        assert!(s.contains("\"scope\":\"turn\""), "{s}");
    }

    #[test]
    fn encode_codex_approval_item_command_allow_maps_to_accept() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "item/commandExecution/requestApproval",
            &serde_json::json!("z"),
            &approval_response("allow"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("\"decision\":\"accept\""), "{s}");
    }

    #[test]
    fn encode_codex_approval_unknown_method_returns_none() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let out = encode_codex_approval_response(
            &*agent,
            "not/an/approval",
            &serde_json::json!(1),
            &approval_response("allow"),
        );
        assert!(out.is_none());
    }

    fn approval_response(behavior: &str) -> ApprovalResponse {
        ApprovalResponse {
            behavior: behavior.to_string(),
            updated_input: None,
            message: None,
        }
    }

    #[test]
    fn codex_approval_entry_maps_request_user_input_to_ask_user_question() {
        let entry = build_codex_approval_entry(
            "session-1",
            "req-42",
            "item/tool/requestUserInput",
            &serde_json::json!({
                "itemId": "it-1",
                "threadId": "t-1",
                "turnId": "tr-1",
                "questions": [
                    {
                        "id": "q1",
                        "question": "Pick a framework",
                        "header": "Frontend",
                        "options": [
                            { "label": "Solid", "description": "Fine-grained reactive" },
                            { "label": "React" },
                        ],
                    }
                ],
            }),
        );
        assert_eq!(entry.tool_name, "AskUserQuestion");
        let qs = entry
            .tool_input
            .get("questions")
            .and_then(|v| v.as_array())
            .expect("questions array");
        assert_eq!(qs.len(), 1);
        assert_eq!(
            qs[0].get("question").and_then(|v| v.as_str()),
            Some("Pick a framework")
        );
        assert_eq!(
            qs[0].get("header").and_then(|v| v.as_str()),
            Some("Frontend")
        );
        assert_eq!(
            qs[0].get("multiSelect").and_then(|v| v.as_bool()),
            Some(false)
        );
        let opts = qs[0].get("options").and_then(|v| v.as_array()).unwrap();
        assert_eq!(opts.len(), 2);
        assert_eq!(opts[0].get("label").and_then(|v| v.as_str()), Some("Solid"));
        assert_eq!(
            opts[0].get("description").and_then(|v| v.as_str()),
            Some("Fine-grained reactive"),
        );
        let ids = entry
            .tool_input
            .get("_codexQuestionIds")
            .and_then(|v| v.as_object())
            .unwrap();
        assert_eq!(
            ids.get("Pick a framework").and_then(|v| v.as_str()),
            Some("q1"),
        );
    }

    #[test]
    fn encode_codex_user_input_response_maps_answers_back_to_question_ids() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let response = ApprovalResponse {
            behavior: "allow".to_string(),
            updated_input: Some(serde_json::json!({
                "answers": { "Pick a framework": "Solid" },
                "_codexQuestionIds": { "Pick a framework": "q1" },
            })),
            message: None,
        };
        let bytes = encode_codex_approval_response(
            &*agent,
            "item/tool/requestUserInput",
            &serde_json::json!(7),
            &response,
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("\"id\":7"), "{s}");
        assert!(s.contains("\"q1\":{\"answers\":[\"Solid\"]}"), "{s}");
    }

    #[test]
    fn encode_codex_user_input_response_empty_when_no_answers() {
        let agent = crate::agent::AgentKind::Codex.implementation();
        let bytes = encode_codex_approval_response(
            &*agent,
            "item/tool/requestUserInput",
            &serde_json::json!("s"),
            &approval_response("deny"),
        )
        .expect("method recognised")
        .expect("encoder ok");
        let s = String::from_utf8(bytes).unwrap();
        // Empty map, not array — matches `Record<questionId, {answers}>` schema
        assert!(s.contains("\"answers\":{}"), "{s}");
    }

    // -- Answering a tool call --

    /// `cat` standing in for the CLI: every frame written to it comes back
    /// on its stdout, in order.
    fn echo_cli() -> (
        tokio::process::Child,
        Arc<TokioMutex<Option<ChildStdin>>>,
        tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    ) {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take()));
        let lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        (child, stdin, lines)
    }

    async fn next_frame(
        lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    ) -> serde_json::Value {
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
            .await
            .expect("a frame")
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn an_approved_plan_switches_to_the_tiers_mode_before_it_is_approved() {
        // The CLI applies its stdin in order, so the mode is in place when
        // ExitPlanMode leaves Plan, and the stream reader, busy with this
        // answer, doesn't wait for the switch's own answer.
        let (_child, stdin, mut lines) = echo_cli();
        let pending = crate::task::new_pending_control_responses();
        let claude = crate::agent::AgentKind::Claude.implementation();
        let allow = serde_json::json!({"behavior": "allow", "updatedInput": {}});

        let switch =
            write_tool_answer(&stdin, &pending, &*claude, "cli-1", allow.clone(), Some("auto")).await;

        let first = next_frame(&mut lines).await;
        assert_eq!(first["type"], "control_request");
        assert_eq!(first["request"]["subtype"], "set_permission_mode");
        assert_eq!(first["request"]["mode"], "auto");
        let second = next_frame(&mut lines).await;
        assert_eq!(second["type"], "control_response");
        assert_eq!(second["response"]["request_id"], "cli-1");
        assert_eq!(second["response"]["response"], allow);
        // The switch's answer is still awaited, read by the stream later.
        let (switch_id, _answer) = switch.expect("the switch's answer to come");
        assert_eq!(first["request_id"], switch_id.as_str());
        assert!(pending.contains_key(&switch_id));
    }

    #[tokio::test]
    async fn other_answers_are_written_alone() {
        let (_child, stdin, mut lines) = echo_cli();
        let pending = crate::task::new_pending_control_responses();
        let claude = crate::agent::AgentKind::Claude.implementation();
        let deny = serde_json::json!({"behavior": "deny", "message": "no", "interrupt": false});

        let switch = write_tool_answer(&stdin, &pending, &*claude, "cli-2", deny.clone(), None).await;

        let only = next_frame(&mut lines).await;
        assert_eq!(only["type"], "control_response");
        assert_eq!(only["response"]["response"], deny);
        assert!(switch.is_none());
        assert!(pending.is_empty());
    }

    #[test]
    fn cumulative_cost_delta_computes_per_turn_deltas_and_handles_resumes() {
        let mut prev = 0.0;
        let raw_turns = [5.81, 6.49, 6.82, 7.22];
        let deltas: Vec<f64> = raw_turns
            .iter()
            .map(|&r| cumulative_cost_delta(&mut prev, r))
            .collect();
        let sum: f64 = deltas.iter().sum();
        assert!((deltas[0] - 5.81).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[1] - 0.68).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[2] - 0.33).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[3] - 0.40).abs() < 1e-6, "got {deltas:?}");
        assert!((sum - 7.22).abs() < 1e-6, "sum={sum}");

        // Resumed session seeded from prior total_cost (7.22): next turn is 7.50 -> +0.28.
        let mut resumed_prev = 7.22;
        assert!((cumulative_cost_delta(&mut resumed_prev, 7.50) - 0.28).abs() < 1e-6);

        // Minor cost-state rollback on resume (843.56 -> 713.14 -> 714.00):
        // must not double-count $713 as a single turn delta!
        let mut rollback_prev = 843.56;
        assert!((cumulative_cost_delta(&mut rollback_prev, 713.14) - 0.0).abs() < 1e-6);
        assert!((cumulative_cost_delta(&mut rollback_prev, 714.00) - 0.86).abs() < 1e-6);

        // Fresh counter after reset/older CLI (15.86 -> 0.45 -> 0.90):
        let mut reset_prev = 15.86;
        assert!((cumulative_cost_delta(&mut reset_prev, 0.45) - 0.45).abs() < 1e-6);
        assert!((cumulative_cost_delta(&mut reset_prev, 0.90) - 0.45).abs() < 1e-6);
    }

    #[test]
    fn parse_compact_boundary_system_event() {
        let line = r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"manual","pre_tokens":142500}}"#;
        let items = parse_sdk_event(line);
        assert_eq!(items.len(), 1, "got {items:?}");
        match &items[0] {
            OutputItem::CompactBoundary { trigger, pre_tokens } => {
                assert_eq!(trigger.as_deref(), Some("manual"));
                assert_eq!(*pre_tokens, Some(142500));
            }
            other => panic!("expected CompactBoundary, got {other:?}"),
        }
    }

    #[test]
    fn extract_slash_commands_from_system_init() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"type":"system","subtype":"init","slash_commands":["/compact","init","review",""]}"#,
        )
        .unwrap();
        assert_eq!(
            extract_slash_commands(&v),
            Some(vec![
                "compact".to_string(),
                "init".to_string(),
                "review".to_string(),
            ])
        );
    }

    #[test]
    fn extract_compacting_status_from_system_status() {
        let start: serde_json::Value =
            serde_json::from_str(r#"{"type":"system","subtype":"status","status":"compacting"}"#)
                .unwrap();
        assert_eq!(extract_compacting_status(&start), Some(true));

        let done: serde_json::Value =
            serde_json::from_str(r#"{"type":"system","subtype":"status","status":null}"#).unwrap();
        assert_eq!(extract_compacting_status(&done), Some(false));

        let other: serde_json::Value =
            serde_json::from_str(r#"{"type":"system","subtype":"init"}"#).unwrap();
        assert_eq!(extract_compacting_status(&other), None);
    }
}
