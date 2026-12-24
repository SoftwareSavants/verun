//! # Agents
//!
//! Verun runs several coding CLIs (Claude, Codex, Cursor, Gemini, OpenCode)
//! with a single orchestration pipeline. This module is the seam: every
//! agent-specific detail lives behind the [`Agent`] trait so that
//! `task.rs`, `stream.rs`, and `ipc.rs` stay agent-agnostic.
//!
//! ## Rule of thumb
//!
//! If you find yourself writing `if agent_kind == Claude` anywhere outside
//! `agent/`, stop — add a capability method to [`Agent`] instead and override
//! it on the relevant impls.
//!
//! ## Anatomy of an agent
//!
//! Each agent is a zero-sized struct (see [`Claude`], [`Codex`], [`Cursor`],
//! [`Gemini`], [`OpenCode`]) implementing [`Agent`]. [`AgentKind`] is the
//! serializable tag stored on `sessions.agent_type` in the DB; it maps 1:1
//! to a concrete impl via [`AgentKind::implementation`].
//!
//! The trait groups methods into five concerns:
//!
//! 1. **Identity** — `kind`, `display_name`, `cli_binary`, `install_hint`,
//!    `docs_url`. Purely descriptive.
//! 2. **Command shape** — `input_mode`, `build_session_args`, `version_args`,
//!    `available_models`, `model_list_args`, `parse_model_list`. Everything
//!    needed to build the subprocess invocation.
//! 3. **Capability flags** — `supports_plan_mode`, `supports_effort`,
//!    `supports_skills`, `supports_attachments`, `supports_fork`,
//!    `uses_claude_jsonl`, `supports_streaming`, `supports_resume`,
//!    `supports_model_selection`. Drive UI affordances and orchestrator
//!    branching. **Default to conservative (usually `false`)** and opt in
//!    per-agent.
//! 4. **Lifecycle + streaming protocol** — `extract_resume_id`,
//!    `defers_resume_id_until_turn_end`, `persists_across_turns`,
//!    `abort_strategy`, `encode_stream_user_message`, `encode_stream_interrupt`.
//!    Govern how the process is spawned, reused, and cancelled.
//! 5. **Accounts** - `account_profile`, `account_home_env`,
//!    `account_standard_home`, `prepare_account_dir`, `read_account_identity`,
//!    `account_blocked_reason`. Describe how the CLI runs as an added account
//!    next to the user's own login; the `accounts` module acts on them. What the
//!    harnesses share for them (the inherited home var) is in `account_files`.
//!
//! ## Turn model
//!
//! An agent's process is either:
//!
//! - **One-shot per turn** (`persists_across_turns = false`, the default):
//!   `send_message` spawns a fresh CLI, writes the user message, reads
//!   stdout until `turn_end`, closes stdin, and lets the process exit.
//!   Follow-up messages respawn with `--resume`. This matches Codex, Cursor,
//!   Gemini, OpenCode.
//!
//! - **Persistent across turns** (`persists_across_turns = true`): the CLI
//!   is spawned once and kept alive. `send_message` on turn 2+ writes a new
//!   user message to the existing process's stdin via
//!   [`Agent::encode_stream_user_message`]. `abort_message` writes an
//!   interrupt control message via [`Agent::encode_stream_interrupt`]
//!   (if `abort_strategy = Interrupt`). `close_session`, `clear_session`,
//!   and app-exit must explicitly kill the process. This matches Claude.
//!
//! To opt a new agent into the persistent model:
//!
//! ```ignore
//! impl Agent for MyAgent {
//!     fn persists_across_turns(&self) -> bool { true }
//!     fn abort_strategy(&self) -> AbortStrategy { AbortStrategy::Interrupt }
//!     fn encode_stream_user_message(&self, msg: &str, atts: &[Attachment])
//!         -> Result<Vec<u8>, String> { /* newline-delimited stdin frame */ }
//!     fn encode_stream_interrupt(&self, request_id: &str)
//!         -> Result<Vec<u8>, String> { /* control frame */ }
//!     // ...
//! }
//! ```
//!
//! The orchestrator handles fast-path vs. spawn, abort dispatch, pre-warming,
//! and shutdown automatically. You only supply the wire format.
//!
//! ## Adding a brand-new agent
//!
//! 1. Create `agent/<name>.rs` with a unit struct and `impl Agent`.
//! 2. Add a variant to [`AgentKind`] and wire it into `parse`, `as_str`,
//!    `all`, and `implementation`.
//! 3. Add a `pub use <name>::MyAgent;` re-export at the top of this file.
//! 4. Add tests in the `tests` module at the bottom — the existing tests
//!    are a good template: args for each mode, resume-id extraction,
//!    capability flags.
//!
//! ## What NOT to do
//!
//! - Don't put orchestration logic (spawn, stream, abort, pre-warm) in
//!   agent impls — those belong in `task.rs` / `stream.rs`.
//! - Don't let agent-specific JSON shapes leak into the stream loop. Use
//!   `extract_resume_id` and the encoders.
//! - Don't add state to the agent struct. Impls are instantiated on demand
//!   via [`AgentKind::implementation`] and are expected to be zero-sized.

mod account_files;
mod antigravity;
pub(crate) mod claude;
mod codex;
pub mod codex_developer_instructions;
pub mod rpc;
mod cursor;
mod grok;
mod opencode;

use crate::accounts::identity::AccountIdentity;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

// Re-export the concrete types so callers can reference them if needed.
pub use antigravity::Antigravity;
pub use claude::Claude;
pub use codex::Codex;
pub use cursor::Cursor;
pub use grok::Grok;
pub use opencode::OpenCode;

// ---------------------------------------------------------------------------
// AgentKind - serializable identifier stored in the DB
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Antigravity,
    Claude,
    Codex,
    Cursor,
    Grok,
    OpenCode,
}

impl AgentKind {
    pub fn parse(s: &str) -> Self {
        match s {
            "antigravity" => Self::Antigravity,
            "codex" => Self::Codex,
            "cursor" => Self::Cursor,
            "grok" => Self::Grok,
            "opencode" => Self::OpenCode,
            _ => Self::Claude,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Grok => "grok",
            Self::OpenCode => "opencode",
        }
    }

    /// The kind named `s`, or `None` for a name Verun doesn't know (unlike
    /// `parse`, which falls back to Claude).
    pub fn try_parse(s: &str) -> Option<Self> {
        Self::all().iter().copied().find(|k| k.as_str() == s)
    }

    /// Every agent type name, for schemas and error messages.
    pub fn names() -> Vec<&'static str> {
        Self::all().iter().map(|k| k.as_str()).collect()
    }

    pub fn all() -> &'static [AgentKind] {
        &[
            Self::Claude,
            Self::Codex,
            Self::Antigravity,
            Self::Grok,
            Self::OpenCode,
            Self::Cursor,
        ]
    }

    /// Return a boxed trait object for this agent kind.
    pub fn implementation(self) -> Box<dyn Agent> {
        match self {
            Self::Antigravity => Box::new(Antigravity),
            Self::Claude => Box::new(Claude),
            Self::Codex => Box::new(Codex),
            Self::Cursor => Box::new(Cursor),
            Self::Grok => Box::new(Grok),
            Self::OpenCode => Box::new(OpenCode),
        }
    }
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// Per-agent model definition
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub id: String,
    pub label: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
}

impl ModelOption {
    pub fn new(id: &str, label: &str, description: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: description.into(),
            min_version: None,
        }
    }

    pub fn with_min_version(mut self, version: &str) -> Self {
        self.min_version = Some(version.into());
        self
    }
}

// ---------------------------------------------------------------------------
// Agent skill / slash-command definition
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentSkill {
    pub name: String,
    pub description: String,
}

// ---------------------------------------------------------------------------
// How the agent accepts user messages
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    /// Pipe JSON objects to stdin (Claude's `--input-format stream-json`).
    StreamJsonStdin,
    /// Pass the prompt as a positional arg or via stdin plaintext.
    PositionalOrStdin,
    /// Newline-delimited JSON-RPC 2.0 frames over stdio (Codex `app-server`).
    /// The prompt never appears in argv; every turn is sent as a `turn/start`
    /// request on the already-running process.
    JsonRpcStdio,
}

// ---------------------------------------------------------------------------
// How an in-flight turn is cancelled
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortStrategy {
    /// EOF → SIGTERM → SIGKILL. Process dies; next send respawns.
    Kill,
    /// Write an interrupt control message on stdin. Process stays alive and
    /// is ready for the next user message.
    Interrupt,
}

// ---------------------------------------------------------------------------
// Parameters for building a session command
// ---------------------------------------------------------------------------

pub struct SessionArgs<'a> {
    pub resume_session_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub plan_mode: bool,
    pub thinking_mode: bool,
    pub fast_mode: bool,
    pub trust_level: crate::policy::TrustLevel,
    pub worktree_path: &'a str,
    pub repo_path: &'a str,
    /// For `PositionalOrStdin` agents: the user message appended as the final positional arg.
    pub message: &'a str,
    /// Path to the per-task verun MCP config file. When set, agents that
    /// support `--mcp-config` (currently Claude Code) pass it on the CLI so
    /// the project's `.mcp.json` is never modified.
    pub verun_mcp_config_path: Option<&'a std::path::Path>,
    /// Connect Claude in Chrome at startup. The CLI ignores the user's
    /// "Enabled by default" setting in non-interactive (stream-json) mode,
    /// so we mirror it ourselves via `--chrome`.
    pub chrome_enabled: bool,
}

// ---------------------------------------------------------------------------
// Codex approval-decision enums
// ---------------------------------------------------------------------------
//
// The generic RPC handshake/turn framing lives on the `RpcClientInfo` /
// `Rpc*Params` shapes above and the `rpc_*` trait methods. These decision
// enums are Codex-specific and back the three approval-response encoders that
// `stream::encode_codex_approval_response` still routes through.
//
// Upstream protocol reference (t3code): dbfe855f4fd0f5dcdf079882652a8efe622b0595

/// Subset of Codex's `ApplyPatchApprovalResponse__ReviewDecision` /
/// `ExecCommandApprovalResponse__ReviewDecision` that Verun surfaces today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexRpcDecision {
    Approved,
    ApprovedForSession,
    Denied,
    Abort,
}

impl CodexRpcDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ApprovedForSession => "approved_for_session",
            Self::Denied => "denied",
            Self::Abort => "abort",
        }
    }
}

/// Subset of `FileChangeRequestApprovalResponse__FileChangeApprovalDecision`
/// used for `item/fileChange/requestApproval` and
/// `item/commandExecution/requestApproval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexRpcItemDecision {
    Accept,
    AcceptForSession,
    Decline,
    Cancel,
}

impl CodexRpcItemDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::AcceptForSession => "acceptForSession",
            Self::Decline => "decline",
            Self::Cancel => "cancel",
        }
    }
}

/// Decision shape for `item/permissions/requestApproval`. Unlike the other
/// approval methods, this one does **not** carry a `decision` enum — the
/// response is `{permissions, scope}` where `permissions` is a
/// `GrantedPermissionProfile` object.
///
/// Verun only ever declines permission elevation today, which maps to an
/// empty `permissions` object at `scope = "turn"`. We model it as a dedicated
/// enum so future affordances (granting filesystem / network access) can
/// extend this without reshaping every callsite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexRpcPermissionsDecision {
    Deny,
}

// ---------------------------------------------------------------------------
// Generic JSON-RPC payload types (protocol-agnostic RPC seam)
// ---------------------------------------------------------------------------
//
// These generalize the `CodexRpc*` shapes above so a second RPC-based agent
// (e.g. an ACP/Grok client) can share the same trait seam without depending
// on Codex-specific naming (`thread_id` vs. `session_id`, etc.). Only agents
// that override `uses_rpc()` need to implement the encoders/decoders below;
// everyone else keeps the safe defaults.

pub struct RpcClientInfo<'a> {
    pub name: &'a str,
    pub version: &'a str,
}

pub struct RpcStartParams<'a> {
    pub cwd: &'a str,
    pub trust_level: crate::policy::TrustLevel,
    pub model: Option<&'a str>,
}

pub struct RpcResumeParams<'a> {
    pub session_id: &'a str,
    pub cwd: &'a str,
    pub trust_level: crate::policy::TrustLevel,
    pub model: Option<&'a str>,
}

pub struct RpcTurnParams<'a> {
    pub session_id: &'a str,
    pub prompt: &'a str,
    pub image_urls: &'a [String],
    pub trust_level: crate::policy::TrustLevel,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub plan_mode: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RpcApprovalDecision {
    Approve,
    ApproveForSession,
    Deny,
    Abort,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RpcTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
}

// ---------------------------------------------------------------------------
// Account support
// ---------------------------------------------------------------------------
//
// A harness takes part in multiple accounts by describing itself with these
// types and the account methods on `Agent`. The `accounts` module acts on the
// description and never branches on which harness it is.

/// How a harness runs next to the user's own login: which env vars isolate an
/// account, which commands sign it in and out, and what the UI needs to know
/// before it offers one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountProfile {
    /// Vars removed from the env of an added account's processes, so nothing
    /// Verun inherited (the home var, API keys, tokens, provider routing) can
    /// override it. An account that needs one sets it in its own env.
    pub scrub_vars: &'static [&'static str],
    /// Vars every added account sets, before its own env vars.
    pub fixed_env: &'static [(&'static str, &'static str)],
    /// Vars that sign the CLI in without a login. An account whose env holds
    /// one shows as "API key" while it has no login of its own.
    pub api_key_vars: &'static [&'static str],
    /// Args after the binary for the login and logout terminals. `Some(&[])`
    /// runs the bare CLI, `None` means the harness has no such command.
    pub login_args: Option<&'static [&'static str]>,
    pub logout_args: Option<&'static [&'static str]>,
    /// What the user does in the login or logout terminal when the command
    /// alone does not finish the job.
    pub login_hint: Option<&'static str>,
    pub logout_hint: Option<&'static str>,
    /// An account may use a dir the user already logged in from.
    pub allows_existing_dir: bool,
    /// An env var every account has to define as a secret (Cursor's API key).
    pub required_secret: Option<&'static str>,
    /// The project's account for this harness also applies to task shells,
    /// hooks and the start command.
    pub in_project_env: bool,
    /// The oldest CLI version that supports added accounts.
    pub min_cli_version: Option<&'static str>,
}

/// Where an identity is read from.
#[derive(Debug, Clone, Copy)]
pub enum AccountHome<'a> {
    /// The Default account: whatever home the CLI uses when Verun overrides
    /// nothing.
    Default { user_home: &'a Path },
    /// The config dir of an added account.
    Dir(&'a Path),
}

// ---------------------------------------------------------------------------
// The trait
// ---------------------------------------------------------------------------

pub trait Agent: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn display_name(&self) -> &'static str;

    /// The executable name on $PATH.
    fn cli_binary(&self) -> &'static str;

    /// How the agent receives user messages.
    fn input_mode(&self) -> InputMode;

    /// Build the full argument list for spawning a session.
    /// This is the single place that knows each agent's CLI contract.
    fn build_session_args(&self, args: &SessionArgs<'_>) -> Vec<String>;

    /// Arguments to check the CLI version (e.g. `["--version"]`).
    fn version_args(&self) -> &[&str] {
        &["--version"]
    }

    /// Human-readable install instructions.
    fn install_hint(&self) -> &'static str;

    /// Command to update the CLI to the latest version.
    /// Defaults to `install_hint` if not overridden.
    fn update_hint(&self) -> &'static str {
        self.install_hint()
    }

    /// Static fallback model list (first = default). Used when dynamic listing
    /// is unavailable or fails.
    fn available_models(&self) -> Vec<ModelOption>;

    /// CLI args to dynamically list models (e.g. `["--list-models"]`).
    /// Returns `None` if the agent has no such command.
    fn model_list_args(&self) -> Option<Vec<String>> {
        None
    }

    /// Parse the stdout of the model-listing command into `ModelOption`s.
    fn parse_model_list(&self, _output: &str) -> Vec<ModelOption> {
        vec![]
    }

    /// URL to the agent's official documentation / install page.
    fn docs_url(&self) -> &'static str {
        ""
    }

    // ── Capability flags ─────────────────────────────────────────────────
    // Override only the ones that differ from the defaults.

    fn supports_streaming(&self) -> bool {
        true
    }
    fn supports_resume(&self) -> bool {
        true
    }
    fn supports_plan_mode(&self) -> bool {
        false
    }
    fn supports_model_selection(&self) -> bool {
        true
    }
    fn supports_effort(&self) -> bool {
        false
    }
    fn supports_skills(&self) -> bool {
        false
    }
    fn supports_attachments(&self) -> bool {
        false
    }
    fn supports_fork(&self) -> bool {
        false
    }

    /// Whether this agent uses Claude Code's on-disk JSONL transcript
    /// format at `<claude home>/projects/` (`~/.claude`, or the dir of the
    /// session's account). Gates transcript manipulation in fork operations.
    fn uses_claude_jsonl(&self) -> bool {
        false
    }

    // ── Generic RPC seam (protocol-agnostic) ──────────────────────────
    //
    // Whether the agent speaks JSON-RPC 2.0 over stdio (Codex app-server,
    // Grok ACP). When true, `task.rs`/`stream.rs` drive the session entirely
    // through these methods instead of the stream-json / positional flows.
    // Defaults return errors/empty so non-RPC agents keep
    // compiling untouched.

    fn uses_rpc(&self) -> bool {
        false
    }

    fn rpc_encode_initialize(
        &self,
        _req_id: i64,
        _ci: &RpcClientInfo<'_>,
    ) -> Result<Vec<u8>, String> {
        Err("agent is not RPC-based".into())
    }

    fn rpc_encode_initialized(&self) -> Option<Result<Vec<u8>, String>> {
        None
    }

    /// Optional eager `authenticate` request sent after `initialize` for ACP
    /// servers (e.g. Antigravity) that select their credential source from the
    /// auth method before opening a session. `has_api_key` reflects whether
    /// the child process environment contains a configured API key.
    fn rpc_encode_authenticate(
        &self,
        _req_id: i64,
        _init_response: &serde_json::Value,
        _has_api_key: bool,
    ) -> Option<Result<Vec<u8>, String>> {
        None
    }

    fn rpc_encode_start(
        &self,
        _req_id: i64,
        _p: &RpcStartParams<'_>,
    ) -> Result<Vec<u8>, String> {
        Err("agent is not RPC-based".into())
    }

    fn rpc_encode_resume(
        &self,
        _req_id: i64,
        _p: &RpcResumeParams<'_>,
    ) -> Result<Vec<u8>, String> {
        Err("agent is not RPC-based".into())
    }

    fn rpc_parse_session_id(&self, _start_response: &serde_json::Value) -> Option<String> {
        None
    }

    /// Optional post-start / mid-session model selection frame (e.g. ACP
    /// `session/set_config_option` for `model`).
    fn rpc_encode_set_model(
        &self,
        _req_id: i64,
        _session_id: &str,
        _session_meta: &serde_json::Value,
        _model: Option<&str>,
    ) -> Option<Result<Vec<u8>, String>> {
        None
    }

    /// Optional post-start / mid-session effort/thinking selection frame (e.g.
    /// ACP `session/set_config_option` for `thought_level`).
    fn rpc_encode_set_effort(
        &self,
        _req_id: i64,
        _session_id: &str,
        _session_meta: &serde_json::Value,
        _effort: Option<&str>,
    ) -> Option<Result<Vec<u8>, String>> {
        None
    }

    /// Optional post-start / mid-session mode selection frame (e.g. ACP
    /// `session/set_mode` for `plan`, `auto`, or `default`).
    fn rpc_encode_set_mode(
        &self,
        _req_id: i64,
        _session_id: &str,
        _session_meta: &serde_json::Value,
        _plan_mode: bool,
        _trust_level: crate::policy::TrustLevel,
    ) -> Option<Result<Vec<u8>, String>> {
        None
    }

    fn rpc_encode_turn(&self, _req_id: i64, _p: &RpcTurnParams<'_>) -> Result<Vec<u8>, String> {
        Err("agent is not RPC-based".into())
    }

    fn rpc_parse_turn_id(&self, _turn_response: &serde_json::Value) -> Option<String> {
        None
    }

    /// Decode the JSON-RPC response to a turn request (`session/prompt`) when
    /// the protocol signals turn completion via that response (standard ACP v1:
    /// `{ stopReason, usage? }`) rather than a separate `turn_completed`
    /// notification. Returns `None` for protocols that emit turn-end as a
    /// notification (Codex, Grok).
    fn rpc_decode_turn_response(
        &self,
        _result: &serde_json::Value,
    ) -> Option<crate::stream::OutputItem> {
        None
    }

    fn rpc_encode_interrupt(
        &self,
        _req_id: i64,
        _session_id: &str,
        _turn_id: Option<&str>,
    ) -> Result<Option<Vec<u8>>, String> {
        Err("agent is not RPC-based".into())
    }

    fn rpc_decode_notification(
        &self,
        _method: &str,
        _params: &serde_json::Value,
    ) -> Vec<crate::stream::OutputItem> {
        vec![]
    }

    fn rpc_extract_usage(
        &self,
        _method: &str,
        _params: &serde_json::Value,
    ) -> Option<RpcTokenUsage> {
        None
    }

    fn rpc_is_approval(&self, _method: &str) -> bool {
        false
    }

    /// Whether a server-originated approval request should be auto-approved
    /// immediately under `trust_level` without showing a UI modal.
    fn rpc_should_auto_approve(
        &self,
        _trust_level: crate::policy::TrustLevel,
        _method: &str,
        _params: &serde_json::Value,
    ) -> bool {
        false
    }

    fn rpc_build_approval_entry(
        &self,
        _session_id: &str,
        _request_id: &str,
        _method: &str,
        _params: &serde_json::Value,
    ) -> crate::task::PendingApprovalEntry {
        unreachable!("rpc_build_approval_entry called on non-RPC agent")
    }

    fn rpc_encode_approval_response(
        &self,
        _method: &str,
        _server_req_id: &serde_json::Value,
        _response: &crate::task::ApprovalResponse,
        _entry_input: &serde_json::Value,
    ) -> Option<Result<Vec<u8>, String>> {
        None
    }

    fn rpc_is_recoverable_resume_error(&self, _message: &str) -> bool {
        false
    }

    /// Extract the agent's native resume/session ID from a parsed NDJSON event.
    /// Called on each line during streaming; returns `Some(id)` on the first
    /// event that carries one (e.g. Claude's `system.init`, Codex's
    /// `thread.started`, OpenCode's `step_start`).
    fn extract_resume_id(&self, _v: &serde_json::Value) -> Option<String> {
        None
    }

    /// If true, the captured resume id is only safe to persist after at least
    /// one turn completes. Codex emits `thread.started` with a thread_id at
    /// startup, but the rollout file is only written to disk once a turn
    /// completes — resuming before that fails with "no rollout found".
    fn defers_resume_id_until_turn_end(&self) -> bool {
        false
    }

    /// Whether the CLI's process is reused across multiple turns in a
    /// single session. When true:
    ///   - stdin stays open after `turn_end`
    ///   - `send_message` writes to the existing process instead of spawning
    ///   - the process can be pre-warmed before the first user message
    ///   - `close_session` / `clear_session` / app-exit must kill it explicitly
    fn persists_across_turns(&self) -> bool {
        false
    }

    /// How to cancel an in-flight turn. Meaningful only when
    /// `persists_across_turns()` is true — otherwise we always kill.
    fn abort_strategy(&self) -> AbortStrategy {
        AbortStrategy::Kill
    }

    /// Serialize a user message (with attachments) to bytes for writing to
    /// the CLI's stdin while it's already running. Called on every turn after
    /// the first for persistent agents.
    fn encode_stream_user_message(
        &self,
        _message: &str,
        _attachments: &[crate::task::Attachment],
    ) -> Result<Vec<u8>, String> {
        Err("agent does not support streaming user input".into())
    }

    /// Serialize an interrupt control message to stdin bytes. The caller
    /// supplies the request id so the same id can be correlated elsewhere.
    fn encode_stream_interrupt(&self, _request_id: &str) -> Result<Vec<u8>, String> {
        Err("agent does not support stream interrupt".into())
    }

    /// Serialize a `set_permission_mode` control request for persistent
    /// sessions. `mode` is the target mode ("default", "plan", "auto",
    /// "acceptEdits", "bypassPermissions"). Only needed when
    /// `persists_across_turns()` is true, since respawning naturally picks
    /// up the new mode from CLI args.
    fn encode_stream_set_permission_mode(
        &self,
        _request_id: &str,
        _mode: &str,
    ) -> Result<Vec<u8>, String> {
        Err("agent does not support set_permission_mode".into())
    }

    /// The CLI permission mode a session of this tier runs in when Plan is
    /// off: what it starts in, and what leaving Plan goes back to.
    fn base_permission_mode(&self, _trust: crate::policy::TrustLevel) -> &'static str {
        "default"
    }

    /// Serialize a `set_model` control request. `model = None` resets to
    /// the CLI's default. Only needed when `persists_across_turns()` is
    /// true.
    fn encode_stream_set_model(
        &self,
        _request_id: &str,
        _model: Option<&str>,
    ) -> Result<Vec<u8>, String> {
        Err("agent does not support set_model".into())
    }

    /// Discover agent-specific skills/commands available in the given scan
    /// root (typically a repo root or worktree path) and in `agent_home`, the
    /// harness's config root (Claude: `~/.claude`, or the dir of the session's
    /// account). Returns empty by default; each agent that supports skills
    /// overrides this.
    fn discover_skills(&self, _scan_root: Option<&Path>, _agent_home: &Path) -> Vec<AgentSkill> {
        Vec::new()
    }

    // ── Accounts ───────────────────────────────────────────────────────
    //
    // How the harness runs as an added account. The defaults describe a
    // harness without support: no profile, and the rest is never asked.

    /// The harness's account support. `None`: no added accounts, only the
    /// Default login.
    fn account_profile(&self) -> Option<AccountProfile> {
        None
    }

    /// Env vars that make the CLI use `dir` as its home. The dir is passed
    /// byte for byte: Claude hashes the exact string into its keychain entry.
    fn account_home_env(&self, _dir: &Path) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The CLI's own home (Claude: `~/.claude`, Codex: `~/.codex`, Gemini: the
    /// user's home, Grok: `~/.grok`), which an added account may not use. For
    /// Claude, named explicitly it is a login separate from Default's; for Codex,
    /// Gemini and Grok it is the very home Default uses, so the account would be
    /// Default under another name.
    fn account_standard_home(&self, _user_home: &Path) -> Option<PathBuf> {
        None
    }

    /// Lays out what the CLI needs inside a dir Verun created for an account.
    /// Never called for a dir the user brought in.
    fn prepare_account_dir(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)
    }

    /// Who is signed in at `home`, read from the CLI's files. It blocks on
    /// file I/O, so async callers go through `spawn_blocking`.
    fn read_account_identity(&self, _home: AccountHome<'_>) -> AccountIdentity {
        AccountIdentity::default()
    }

    /// Why added accounts cannot work with the CLI as installed, shown in
    /// Settings. `None`: nothing in the way.
    fn account_blocked_reason(&self) -> Option<String> {
        None
    }

    // ── JSON-RPC approval-response encoders (Codex app-server) ─────────
    //
    // Handshake/turn framing lives on the generic `rpc_encode_*` seam above.
    // These three response encoders return a single newline-delimited
    // JSON-RPC frame and are still routed through
    // `stream::encode_codex_approval_response`. Non-Codex agents return `Err`.

    /// Reply to an `applyPatchApproval` / `execCommandApproval` server
    /// request with `{decision}`.
    fn encode_rpc_review_decision_response(
        &self,
        _server_request_id: &serde_json::Value,
        _decision: CodexRpcDecision,
    ) -> Result<Vec<u8>, String> {
        Err("agent does not speak Codex app-server JSON-RPC".into())
    }

    /// Reply to `item/fileChange/requestApproval` or
    /// `item/commandExecution/requestApproval` with `{decision}`.
    fn encode_rpc_item_approval_response(
        &self,
        _server_request_id: &serde_json::Value,
        _decision: CodexRpcItemDecision,
    ) -> Result<Vec<u8>, String> {
        Err("agent does not speak Codex app-server JSON-RPC".into())
    }

    /// Reply to `item/permissions/requestApproval`. The response shape is
    /// `{permissions, scope}` — the "deny" path is an empty permissions
    /// object, which is what Verun always sends today.
    fn encode_rpc_permissions_response(
        &self,
        _server_request_id: &serde_json::Value,
        _decision: CodexRpcPermissionsDecision,
    ) -> Result<Vec<u8>, String> {
        Err("agent does not speak Codex app-server JSON-RPC".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn default_args() -> SessionArgs<'static> {
        SessionArgs {
            resume_session_id: None,
            model: None,
            plan_mode: false,
            thinking_mode: false,
            fast_mode: false,
            trust_level: crate::policy::TrustLevel::Normal,
            worktree_path: "",
            repo_path: "",
            message: "",
            verun_mcp_config_path: None,
            chrome_enabled: false,
        }
    }

    // ── AgentKind round-trip ────────────────────────────────────────────

    #[test]
    fn kind_parse_roundtrip() {
        for &kind in AgentKind::all() {
            assert_eq!(AgentKind::parse(kind.as_str()), kind);
        }
    }

    #[test]
    fn kind_parse_unknown_defaults_to_claude() {
        assert_eq!(AgentKind::parse("unknown"), AgentKind::Claude);
    }

    // ── Claude ──────────────────────────────────────────────────────────

    #[test]
    fn claude_build_args_basic() {
        let agent = Claude;
        let args = agent.build_session_args(&default_args());
        // `-p` (print-and-exit mode) must NOT be present — we want the CLI to
        // stay alive reading stdin across turns, matching claude-agent-sdk-python.
        assert!(!args.contains(&"-p".to_string()));
        assert!(args.contains(&"stream-json".to_string()));
    }

    #[test]
    fn claude_build_args_plan_mode() {
        let agent = Claude;
        let args = agent.build_session_args(&SessionArgs {
            plan_mode: true,
            ..default_args()
        });
        assert!(args.contains(&"plan".to_string()));
    }

    #[test]
    fn claude_build_args_resume() {
        let agent = Claude;
        let args = agent.build_session_args(&SessionArgs {
            resume_session_id: Some("sess-1"),
            ..default_args()
        });
        assert!(args.contains(&"--resume".to_string()));
        assert!(args.contains(&"sess-1".to_string()));
    }

    #[test]
    fn claude_build_args_model() {
        let agent = Claude;
        let args = agent.build_session_args(&SessionArgs {
            model: Some("opus"),
            ..default_args()
        });
        assert!(args.contains(&"--model".to_string()));
        assert!(args.contains(&"opus".to_string()));
    }

    #[test]
    fn claude_build_args_thinking() {
        let agent = Claude;
        let args = agent.build_session_args(&SessionArgs {
            thinking_mode: true,
            ..default_args()
        });
        assert!(args.contains(&"--effort".to_string()));
        assert!(args.contains(&"max".to_string()));
    }

    #[test]
    fn claude_build_args_fast() {
        let agent = Claude;
        let args = agent.build_session_args(&SessionArgs {
            fast_mode: true,
            ..default_args()
        });
        assert!(args.contains(&"--effort".to_string()));
        assert!(args.contains(&"low".to_string()));
    }

    #[test]
    fn claude_build_args_emits_mcp_config_flag_when_path_set() {
        let agent = Claude;
        let path = std::path::Path::new("/tmp/verun/mcp-configs/task-42.json");
        let args = agent.build_session_args(&SessionArgs {
            verun_mcp_config_path: Some(path),
            ..default_args()
        });
        let i = args
            .iter()
            .position(|a| a == "--mcp-config")
            .expect("--mcp-config flag present");
        assert_eq!(
            args[i + 1],
            "/tmp/verun/mcp-configs/task-42.json".to_string()
        );
    }

    #[test]
    fn claude_build_args_omits_mcp_config_flag_when_path_unset() {
        let agent = Claude;
        let args = agent.build_session_args(&default_args());
        assert!(!args.iter().any(|a| a == "--mcp-config"));
    }

    #[test]
    fn claude_build_args_emits_chrome_flag_when_enabled() {
        let args = Claude.build_session_args(&SessionArgs {
            chrome_enabled: true,
            ..default_args()
        });
        assert!(args.iter().any(|a| a == "--chrome"));
    }

    #[test]
    fn claude_build_args_omits_chrome_flag_by_default() {
        let args = Claude.build_session_args(&default_args());
        assert!(!args.iter().any(|a| a == "--chrome"));
    }

    /// Every value `flag` is given in `args`.
    fn flag_values<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    #[test]
    fn claude_build_args_auto_tier_starts_in_claudes_auto_mode() {
        let args = Claude.build_session_args(&SessionArgs {
            trust_level: crate::policy::TrustLevel::Normal,
            ..default_args()
        });
        assert_eq!(flag_values(&args, "--permission-mode"), vec!["auto"]);
    }

    #[test]
    fn claude_build_args_plan_wins_over_the_auto_tier() {
        let args = Claude.build_session_args(&SessionArgs {
            plan_mode: true,
            trust_level: crate::policy::TrustLevel::Normal,
            ..default_args()
        });
        assert_eq!(flag_values(&args, "--permission-mode"), vec!["plan"]);
    }

    #[test]
    fn claude_build_args_ask_and_full_auto_start_in_the_default_mode() {
        // Named, not left out: without the flag Claude takes the user's
        // `defaultMode` (which can be auto) or resumes a session in plan.
        for trust in [
            crate::policy::TrustLevel::Supervised,
            crate::policy::TrustLevel::FullAuto,
        ] {
            let args = Claude.build_session_args(&SessionArgs {
                trust_level: trust,
                ..default_args()
            });
            assert_eq!(flag_values(&args, "--permission-mode"), vec!["default"], "{trust:?}");
        }
    }

    #[test]
    fn claude_build_args_start_in_the_mode_verun_records() {
        // The spawn records `want_permission_mode` as the process's mode; the
        // flag has to say the same, in every tier, with and without Plan.
        use crate::policy::TrustLevel;
        for trust in [TrustLevel::Normal, TrustLevel::Supervised, TrustLevel::FullAuto] {
            for plan_mode in [false, true] {
                let args = Claude.build_session_args(&SessionArgs {
                    trust_level: trust,
                    plan_mode,
                    ..default_args()
                });
                assert_eq!(
                    flag_values(&args, "--permission-mode"),
                    vec![crate::task::want_permission_mode(&Claude, trust, plan_mode)],
                    "{trust:?}, plan {plan_mode}"
                );
            }
        }
    }

    #[test]
    fn claude_build_args_carry_the_worktree_guard_in_every_tier() {
        // `--settings` is read once, at spawn, and a running session can be
        // switched into auto mode later: every tier carries the guard.
        for trust in [
            crate::policy::TrustLevel::Normal,
            crate::policy::TrustLevel::Supervised,
            crate::policy::TrustLevel::FullAuto,
        ] {
            let args = Claude.build_session_args(&SessionArgs {
                trust_level: trust,
                ..default_args()
            });
            let settings = flag_values(&args, "--settings");
            assert_eq!(settings.len(), 1, "{trust:?}: {args:?}");
            let settings: serde_json::Value = serde_json::from_str(settings[0]).unwrap();
            assert_eq!(settings, claude::worktree_guard_settings(), "{trust:?}");
        }
    }

    #[test]
    fn claude_base_permission_mode_follows_the_tier() {
        use crate::policy::TrustLevel;
        assert_eq!(Claude.base_permission_mode(TrustLevel::Normal), "auto");
        assert_eq!(Claude.base_permission_mode(TrustLevel::Supervised), "default");
        assert_eq!(Claude.base_permission_mode(TrustLevel::FullAuto), "default");
    }

    #[test]
    fn other_agents_base_permission_mode_is_default() {
        use crate::policy::TrustLevel;
        for agent in [
            Box::new(Antigravity) as Box<dyn Agent>,
            Box::new(Codex),
            Box::new(Grok),
        ] {
            assert_eq!(agent.base_permission_mode(TrustLevel::Normal), "default");
        }
    }

    #[test]
    fn claude_extract_resume_from_init() {
        let agent = Claude;
        let v = json!({"type":"system","subtype":"init","session_id":"s-1"});
        assert_eq!(agent.extract_resume_id(&v), Some("s-1".into()));
    }

    #[test]
    fn claude_extract_resume_from_result() {
        let agent = Claude;
        let v = json!({"type":"result","session_id":"s-2","cost":0.01});
        assert_eq!(agent.extract_resume_id(&v), Some("s-2".into()));
    }

    #[test]
    fn claude_extract_resume_ignores_other() {
        let agent = Claude;
        let v = json!({"type":"assistant","content":"hello"});
        assert_eq!(agent.extract_resume_id(&v), None);
    }

    #[test]
    fn claude_capabilities() {
        let agent = Claude;
        assert!(agent.supports_plan_mode());
        assert!(agent.supports_effort());
        assert!(agent.supports_skills());
        assert!(agent.supports_attachments());
        assert!(agent.supports_fork());
        assert!(agent.uses_claude_jsonl());
    }

    #[test]
    fn claude_available_models_default_to_opus_5_6_and_include_sonnet_5_6() {
        let models = Claude.available_models();
        assert_eq!(models[0].id, "claude-opus-5-6");
        assert_eq!(models[0].label, "Claude Opus 5.6");
        assert_eq!(models[1].id, "claude-sonnet-5-6");
        assert_eq!(models[1].label, "Claude Sonnet 5.6");
        assert_eq!(models[2].id, "claude-fable-5-2");
        assert_eq!(models[2].label, "Claude Fable 5.2");
        assert!(models.iter().any(|m| m.id == "claude-haiku-5-5"));
        // Sessions pinned to earlier models keep named entries.
        assert!(models.iter().any(|m| m.id == "claude-opus-5-5"));
        assert!(models.iter().any(|m| m.id == "claude-sonnet-5-5"));
        assert!(models.iter().any(|m| m.id == "claude-fable-5-1"));
    }

    #[test]
    fn claude_available_models_include_opus_5_6() {
        let models = Claude.available_models();
        let opus = models
            .iter()
            .find(|m| m.id == "claude-opus-5-6")
            .expect("Opus 5.6 must be selectable");
        assert_eq!(opus.label, "Claude Opus 5.6");
        let args = Claude.build_session_args(&SessionArgs {
            model: Some(&opus.id),
            ..default_args()
        });
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--model", "claude-opus-5-6"]));
    }

    // ── Persistence + abort strategy + stream encoders ──────────────────

    #[test]
    fn claude_persists_across_turns() {
        assert!(Claude.persists_across_turns());
    }

    #[test]
    fn codex_persists_across_turns_via_app_server() {
        assert!(Codex.persists_across_turns());
    }

    #[test]
    fn other_agents_do_not_persist() {
        assert!(!Cursor.persists_across_turns());
        assert!(!OpenCode.persists_across_turns());
    }

    #[test]
    fn antigravity_persists_across_turns_via_acp() {
        assert!(Antigravity.persists_across_turns());
        assert_eq!(Antigravity.abort_strategy(), AbortStrategy::Interrupt);
    }

    #[test]
    fn claude_abort_strategy_is_interrupt() {
        assert_eq!(Claude.abort_strategy(), AbortStrategy::Interrupt);
    }

    #[test]
    fn codex_abort_strategy_is_interrupt() {
        assert_eq!(Codex.abort_strategy(), AbortStrategy::Interrupt);
    }

    #[test]
    fn other_agents_abort_strategy_is_kill() {
        assert_eq!(Cursor.abort_strategy(), AbortStrategy::Kill);
        assert_eq!(OpenCode.abort_strategy(), AbortStrategy::Kill);
    }

    #[test]
    fn claude_encodes_stream_user_message_as_newline_delimited_json() {
        let agent = Claude;
        let bytes = agent
            .encode_stream_user_message("hi there", &[])
            .expect("claude should encode");
        assert!(
            bytes.ends_with(b"\n"),
            "stream lines must be newline-delimited"
        );
        let text = std::str::from_utf8(&bytes).expect("utf8");
        let v: serde_json::Value = serde_json::from_str(text.trim_end()).expect("valid json");
        assert_eq!(v["type"], "user");
        assert_eq!(v["session_id"], "");
        assert!(uuid::Uuid::parse_str(v["uuid"].as_str().expect("stable input identity")).is_ok());
        assert!(v["parent_tool_use_id"].is_null());
        assert_eq!(v["message"]["role"], "user");
        let content = v["message"]["content"].as_array().expect("content array");
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "hi there");
    }

    #[test]
    fn claude_encodes_stream_user_message_with_attachments_before_text() {
        let agent = Claude;
        let att = crate::task::Attachment {
            hash: "deadbeef".into(),
            name: "logo.png".into(),
            mime_type: "image/png".into(),
            data: vec![1, 2, 3, 4, 5],
            size: 5,
        };
        let bytes = agent
            .encode_stream_user_message("look at this", std::slice::from_ref(&att))
            .expect("encode");
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap();
        let content = v["message"]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2);
        assert_eq!(content[0]["type"], "image");
        assert_eq!(content[0]["source"]["type"], "base64");
        assert_eq!(content[0]["source"]["media_type"], "image/png");
        // Bytes [1,2,3,4,5] base64-encoded.
        assert_eq!(content[0]["source"]["data"], "AQIDBAU=");
        assert_eq!(content[1]["type"], "text");
        assert_eq!(content[1]["text"], "look at this");
    }

    #[test]
    fn claude_encodes_stream_interrupt_as_control_request() {
        let agent = Claude;
        let bytes = agent.encode_stream_interrupt("req_abc").expect("encode");
        assert!(bytes.ends_with(b"\n"));
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("json");
        assert_eq!(v["type"], "control_request");
        assert_eq!(v["request_id"], "req_abc");
        assert_eq!(v["request"]["subtype"], "interrupt");
    }

    #[test]
    fn claude_encodes_set_permission_mode_plan() {
        let agent = Claude;
        let bytes = agent
            .encode_stream_set_permission_mode("req_1", "plan")
            .expect("encode");
        assert!(bytes.ends_with(b"\n"));
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("json");
        assert_eq!(v["type"], "control_request");
        assert_eq!(v["request_id"], "req_1");
        assert_eq!(v["request"]["subtype"], "set_permission_mode");
        assert_eq!(v["request"]["mode"], "plan");
    }

    #[test]
    fn claude_encodes_set_permission_mode_default() {
        let agent = Claude;
        let bytes = agent
            .encode_stream_set_permission_mode("req_2", "default")
            .expect("encode");
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("json");
        assert_eq!(v["request"]["mode"], "default");
    }

    #[test]
    fn claude_encodes_set_model() {
        let agent = Claude;
        let bytes = agent
            .encode_stream_set_model("req_3", Some("claude-sonnet-4-6"))
            .expect("encode");
        assert!(bytes.ends_with(b"\n"));
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("json");
        assert_eq!(v["type"], "control_request");
        assert_eq!(v["request_id"], "req_3");
        assert_eq!(v["request"]["subtype"], "set_model");
        assert_eq!(v["request"]["model"], "claude-sonnet-4-6");
    }

    #[test]
    fn claude_encodes_set_model_null_resets_to_default() {
        let agent = Claude;
        let bytes = agent
            .encode_stream_set_model("req_4", None)
            .expect("encode");
        let v: serde_json::Value = serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("json");
        assert!(v["request"]["model"].is_null());
    }

    #[test]
    fn other_agents_reject_stream_encoders_by_default() {
        for agent in [
            Box::new(Antigravity) as Box<dyn Agent>,
            Box::new(Codex),
            Box::new(Cursor),
            Box::new(OpenCode),
        ] {
            assert!(agent.encode_stream_user_message("x", &[]).is_err());
            assert!(agent.encode_stream_interrupt("req_x").is_err());
            assert!(agent
                .encode_stream_set_permission_mode("req_x", "plan")
                .is_err());
            assert!(agent.encode_stream_set_model("req_x", Some("m")).is_err());
        }
    }

    #[test]
    fn non_codex_agents_reject_rpc_approval_response_encoders_by_default() {
        for agent in [
            Box::new(Antigravity) as Box<dyn Agent>,
            Box::new(Claude),
            Box::new(Cursor),
            Box::new(OpenCode),
        ] {
            assert!(agent
                .encode_rpc_review_decision_response(&json!(1), CodexRpcDecision::Approved)
                .is_err());
            assert!(agent
                .encode_rpc_item_approval_response(&json!(1), CodexRpcItemDecision::Accept)
                .is_err());
            assert!(agent
                .encode_rpc_permissions_response(&json!(1), CodexRpcPermissionsDecision::Deny)
                .is_err());
        }
    }

    #[test]
    fn non_rpc_agents_default_rpc_seam_to_empty() {
        for agent in [Box::new(Cursor) as Box<dyn Agent>, Box::new(OpenCode)] {
            assert!(!agent.uses_rpc());
            assert!(agent
                .rpc_encode_initialize(1, &RpcClientInfo { name: "v", version: "0" })
                .is_err());
            assert!(agent.rpc_encode_initialized().is_none());
            assert!(agent.rpc_parse_turn_id(&json!({})).is_none());
            assert!(agent.rpc_decode_notification("x", &json!({})).is_empty());
            assert!(agent.rpc_extract_usage("x", &json!({})).is_none());
            assert!(!agent.rpc_is_approval("x"));
        }
    }

    // ── Codex ───────────────────────────────────────────────────────────

    #[test]
    fn codex_build_args_is_app_server_only() {
        let agent = Codex;
        let args = agent.build_session_args(&SessionArgs {
            message: "fix the bug",
            trust_level: crate::policy::TrustLevel::FullAuto,
            resume_session_id: Some("t-1"),
            plan_mode: true,
            ..default_args()
        });
        // All CLI contract knobs (approval, sandbox, resume, prompt) move off
        // argv and into `turn/start` params — argv is just `app-server`.
        assert_eq!(args, vec!["app-server".to_string()]);
    }

    #[test]
    fn codex_input_mode_is_json_rpc_stdio() {
        assert_eq!(Codex.input_mode(), InputMode::JsonRpcStdio);
    }

    #[test]
    fn codex_uses_rpc() {
        assert!(Codex.uses_rpc());
    }

    #[test]
    fn codex_does_not_defer_resume_id() {
        // `thread/started` ships a persisted id immediately.
        assert!(!Codex.defers_resume_id_until_turn_end());
    }

    #[test]
    fn codex_extract_resume_from_legacy_thread_started() {
        let agent = Codex;
        let v = json!({"type":"thread.started","thread_id":"t-99"});
        assert_eq!(agent.extract_resume_id(&v), Some("t-99".into()));
    }

    #[test]
    fn codex_extract_resume_from_rpc_thread_started_notification() {
        let agent = Codex;
        let v = json!({
            "method": "thread/started",
            "params": {"thread": {"id": "t-42", "cwd": "/tmp"}}
        });
        assert_eq!(agent.extract_resume_id(&v), Some("t-42".into()));
    }

    #[test]
    fn codex_extract_resume_ignores_other() {
        let agent = Codex;
        let v = json!({"type":"message","content":"hi"});
        assert_eq!(agent.extract_resume_id(&v), None);
    }

    #[test]
    fn codex_capabilities() {
        let agent = Codex;
        assert!(agent.supports_plan_mode());
        assert!(agent.supports_effort());
        assert!(agent.supports_skills());
        assert!(agent.supports_attachments());
        assert!(agent.supports_fork());
        assert!(!agent.uses_claude_jsonl());
    }

    #[test]
    fn codex_available_models_match_current_openai_coding_models() {
        let ids: Vec<String> = Codex
            .available_models()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(
            ids,
            vec![
                "gpt-6.3-astra",
                "gpt-6.2-sol",
                "gpt-6.2-astra",
                "gpt-6.1-terra",
                "gpt-6-luna",
                "gpt-6-astra",
                "gpt-6.1-sol",
                "gpt-5.6-sol",
                "gpt-5.6-terra",
                "gpt-5.6-luna",
            ]
        );
    }

    #[test]
    fn other_agents_do_not_defer_resume_id() {
        assert!(!Antigravity.defers_resume_id_until_turn_end());
        assert!(!Claude.defers_resume_id_until_turn_end());
        assert!(!Codex.defers_resume_id_until_turn_end());
        assert!(!Cursor.defers_resume_id_until_turn_end());
        assert!(!OpenCode.defers_resume_id_until_turn_end());
    }

    // ── Codex JSON-RPC encoders ─────────────────────────────────────────

    fn parse_rpc_frame(bytes: &[u8]) -> serde_json::Value {
        assert!(
            bytes.ends_with(b"\n"),
            "rpc frame must be newline-delimited"
        );
        serde_json::from_slice(&bytes[..bytes.len() - 1]).expect("valid json-rpc frame")
    }

    #[test]
    fn codex_generic_rpc_encoders_match_wire() {
        let a = Codex;
        assert!(a.uses_rpc());
        // initialize
        let v = parse_rpc_frame(
            &a.rpc_encode_initialize(
                1,
                &RpcClientInfo {
                    name: "verun",
                    version: "0.9.0",
                },
            )
            .unwrap(),
        );
        assert_eq!(v["method"], "initialize");
        assert_eq!(v["params"]["capabilities"]["experimentalApi"], true);
        // initialized notification present
        let init = a.rpc_encode_initialized().expect("codex sends initialized");
        assert_eq!(parse_rpc_frame(&init.unwrap())["method"], "initialized");
        // start (thread/start)
        let s = parse_rpc_frame(
            &a.rpc_encode_start(
                2,
                &RpcStartParams {
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: Some("gpt-5.4"),
                },
            )
            .unwrap(),
        );
        assert_eq!(s["method"], "thread/start");
        assert_eq!(s["params"]["sandbox"], "workspace-write");
        // resume (thread/resume)
        let r = parse_rpc_frame(
            &a.rpc_encode_resume(
                3,
                &RpcResumeParams {
                    session_id: "t-abc",
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: None,
                },
            )
            .unwrap(),
        );
        assert_eq!(r["method"], "thread/resume");
        assert_eq!(r["params"]["threadId"], "t-abc");
        // parse session id
        assert_eq!(
            a.rpc_parse_session_id(&json!({"thread": {"id": "t-9"}})),
            Some("t-9".into())
        );
        // turn (turn/start)
        let t = parse_rpc_frame(
            &a.rpc_encode_turn(
                4,
                &RpcTurnParams {
                    session_id: "t-x",
                    prompt: "hi",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: Some("gpt-5.4"),
                    effort: Some("medium"),
                    plan_mode: false,
                },
            )
            .unwrap(),
        );
        assert_eq!(t["method"], "turn/start");
        assert_eq!(t["params"]["threadId"], "t-x");
        // parse turn id
        assert_eq!(
            a.rpc_parse_turn_id(&json!({"turn": {"id": "turn-7"}})),
            Some("turn-7".into())
        );
        // interrupt: Some(turn) -> Some(frame); None -> None
        let i = a
            .rpc_encode_interrupt(5, "t-x", Some("turn-7"))
            .unwrap()
            .expect("frame");
        assert_eq!(parse_rpc_frame(&i)["method"], "turn/interrupt");
        assert!(a.rpc_encode_interrupt(6, "t-x", None).unwrap().is_none());
        // recoverable resume error
        assert!(a.rpc_is_recoverable_resume_error("thread t-1 not found"));
    }

    #[test]
    fn codex_rpc_decode_notification_maps_text_and_turn_end() {
        let a = Codex;
        let out = a.rpc_decode_notification("item/agentMessage/delta", &json!({"delta": "hello"}));
        assert!(matches!(out.as_slice(), [crate::stream::OutputItem::Text { text }] if text == "hello"));
        let end = a.rpc_decode_notification("turn/completed", &json!({"turn": {"status": "completed"}}));
        assert!(matches!(end.as_slice(), [crate::stream::OutputItem::TurnEnd { .. }]));
    }

    #[test]
    fn codex_rpc_extract_usage_reads_token_usage_updated() {
        let a = Codex;
        let u = a
            .rpc_extract_usage(
                "thread/tokenUsage/updated",
                &json!({"tokenUsage": {"last": {"inputTokens": 10, "outputTokens": 5, "cachedInputTokens": 3}}}),
            )
            .unwrap();
        assert_eq!(u.input_tokens, 10);
        assert_eq!(u.output_tokens, 5);
        assert_eq!(u.cached_input_tokens, 3);
        assert!(a
            .rpc_extract_usage("item/agentMessage/delta", &json!({}))
            .is_none());
    }

    #[test]
    fn codex_rpc_approval_seam() {
        let a = Codex;
        assert!(a.rpc_is_approval("applyPatchApproval"));
        assert!(!a.rpc_is_approval("turn/completed"));
        let entry = a.rpc_build_approval_entry("s1", "r1", "execCommandApproval", &json!({"command": "ls"}));
        assert_eq!(entry.tool_name, "Bash");
        let resp = crate::task::ApprovalResponse {
            behavior: "allow".into(),
            updated_input: None,
            message: None,
        };
        let bytes = a
            .rpc_encode_approval_response("applyPatchApproval", &json!(42), &resp, &json!({}))
            .unwrap()
            .unwrap();
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["result"]["decision"], "approved");
    }

    // ── Grok ────────────────────────────────────────────────────────────

    #[test]
    fn grok_registration_and_caps() {
        assert_eq!(AgentKind::parse("grok"), AgentKind::Grok);
        assert_eq!(AgentKind::Grok.as_str(), "grok");
        assert!(AgentKind::all().contains(&AgentKind::Grok));
        let a = AgentKind::Grok.implementation();
        assert_eq!(a.cli_binary(), "grok");
        assert_eq!(
            a.build_session_args(&default_args()),
            vec!["agent".to_string(), "stdio".to_string()]
        );
        assert!(a.uses_rpc());
        assert!(a.persists_across_turns());
        assert_eq!(a.abort_strategy(), AbortStrategy::Interrupt);
        assert!(a.supports_resume());
        assert!(!a.defers_resume_id_until_turn_end());
        assert!(!a.supports_effort());
        assert!(!a.supports_plan_mode());
        assert_eq!(a.available_models()[0].id, "grok-4.7");
        assert!(a.available_models().iter().any(|m| m.id == "grok-4.6"));
        assert!(a.available_models().iter().any(|m| m.id == "grok-4.3"));
        assert_eq!(a.model_list_args(), Some(vec!["models".to_string()]));
    }

    #[test]
    fn grok_parse_model_list() {
        // Exact shape of `grok models` (1.0.x): the default is starred, others
        // dashed; the default must come first regardless of print order.
        let output = "You are logged in with grok.com.\n\nDefault model: grok-4.6\n\nAvailable models:\n  - grok-4.5\n  * grok-4.6 (default)\n";
        let models = Grok.parse_model_list(output);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, vec!["grok-4.6", "grok-4.5"]);
        assert_eq!(models[0].label, "grok-4.6");
        // Unauthenticated output has no model lines -> empty -> caller falls
        // back to the static list.
        assert!(Grok.parse_model_list("You are not authenticated.\n\nDefault model: grok-4.6\n").is_empty());
    }

    #[test]
    fn grok_acp_encoders() {
        let a = Grok;
        // initialize: protocolVersion 1, NO fs capability advertised
        let init = parse_rpc_frame(
            &a.rpc_encode_initialize(1, &RpcClientInfo { name: "verun", version: "0.9.0" })
                .unwrap(),
        );
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert!(
            init["params"]["clientCapabilities"].get("fs").is_none(),
            "must NOT advertise fs"
        );
        // no initialized notification in ACP
        assert!(a.rpc_encode_initialized().is_none());
        // session/new
        let s = parse_rpc_frame(
            &a.rpc_encode_start(2, &RpcStartParams { cwd: "/repo", trust_level: crate::policy::TrustLevel::Normal, model: None })
                .unwrap(),
        );
        assert_eq!(s["method"], "session/new");
        assert_eq!(s["params"]["cwd"], "/repo");
        assert!(s["params"]["mcpServers"].is_array());
        // parse session id from session/new result
        assert_eq!(a.rpc_parse_session_id(&json!({"sessionId": "sess-9"})), Some("sess-9".into()));
        // session/load
        let l = parse_rpc_frame(
            &a.rpc_encode_resume(3, &RpcResumeParams { session_id: "sess-9", cwd: "/repo", trust_level: crate::policy::TrustLevel::Normal, model: None })
                .unwrap(),
        );
        assert_eq!(l["method"], "session/load");
        assert_eq!(l["params"]["sessionId"], "sess-9");
        assert_eq!(l["params"]["cwd"], "/repo");
        // session/prompt
        let t = parse_rpc_frame(
            &a.rpc_encode_turn(4, &RpcTurnParams { session_id: "sess-9", prompt: "fix the bug", image_urls: &[], trust_level: crate::policy::TrustLevel::Normal, model: None, effort: None, plan_mode: false })
                .unwrap(),
        );
        assert_eq!(t["method"], "session/prompt");
        assert_eq!(t["params"]["sessionId"], "sess-9");
        assert_eq!(t["params"]["prompt"][0]["type"], "text");
        assert_eq!(t["params"]["prompt"][0]["text"], "fix the bug");
        // no turn id in ACP
        assert!(a.rpc_parse_turn_id(&json!({"stopReason":"end_turn"})).is_none());
        // interrupt = session/cancel, always Some (even with no turn id)
        let i = a.rpc_encode_interrupt(5, "sess-9", None).unwrap().expect("cancel frame");
        let iv = parse_rpc_frame(&i);
        assert_eq!(iv["method"], "session/cancel");
        assert_eq!(iv["params"]["sessionId"], "sess-9");
        // recoverable resume error
        assert!(a.rpc_is_recoverable_resume_error("session sess-9 not found"));
        assert!(!a.rpc_is_recoverable_resume_error("network refused"));
    }

    #[test]
    fn grok_decode_thought_and_message() {
        let a = Grok;
        let th = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hmm"}}}),
        );
        assert!(matches!(th.as_slice(), [crate::stream::OutputItem::Thinking { text }] if text == "hmm"));
        let msg = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "hi"}}}),
        );
        assert!(matches!(msg.as_slice(), [crate::stream::OutputItem::Text { text }] if text == "hi"));
    }

    #[test]
    fn grok_decode_tool_call_and_diff_and_result() {
        let a = Grok;
        let tc = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "read_file", "rawInput": {"target_file": "x.rs"}}}),
        );
        assert!(matches!(tc.as_slice(), [crate::stream::OutputItem::ToolStart { tool, .. }] if tool == "read_file"));

        // A completed edit's diff lands as a ToolResult on the tool card,
        // carrying the rendered unified diff (per-card, no clobber).
        let diff = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c2", "status": "completed",
                "content": [{"type": "diff", "path": "out.txt", "oldText": "", "newText": "DONE\n"}]}}),
        );
        assert!(diff.iter().any(|i| matches!(i, crate::stream::OutputItem::ToolResult { text, is_error, .. } if text.contains("+DONE") && !is_error)));

        // In-progress updates surface nothing.
        let pending = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c2", "status": "in_progress", "content": []}}),
        );
        assert!(pending.is_empty());

        // Command output at completion -> ToolResult.
        let res = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c3", "status": "completed",
                "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]}}),
        );
        assert!(res.iter().any(|i| matches!(i, crate::stream::OutputItem::ToolResult { text, is_error, .. } if text == "ok" && !is_error)));

        // Failed tool -> is_error true.
        let failed = a.rpc_decode_notification(
            "session/update",
            &json!({"update": {"sessionUpdate": "tool_call_update", "toolCallId": "c4", "status": "failed",
                "content": [{"type": "content", "content": {"type": "text", "text": "boom"}}]}}),
        );
        assert!(failed.iter().any(|i| matches!(i, crate::stream::OutputItem::ToolResult { is_error, .. } if *is_error)));
    }

    #[test]
    fn grok_decode_turn_completed_folds_usage_into_turn_end() {
        let a = Grok;
        // Grok does NOT override rpc_extract_usage (defaults to None) so the
        // stream loop does not short-circuit; usage is folded into TurnEnd.
        assert!(a
            .rpc_extract_usage("session/update", &json!({"update": {"sessionUpdate": "turn_completed"}}))
            .is_none());
        let params = json!({"update": {"sessionUpdate": "turn_completed", "stop_reason": "end_turn",
            "usage": {"inputTokens": 100, "outputTokens": 20, "cachedReadTokens": 60, "costUsdTicks": 471460000i64}}});
        let end = a.rpc_decode_notification("session/update", &params);
        match end.as_slice() {
            [crate::stream::OutputItem::TurnEnd { status, input_tokens, output_tokens, cache_read_tokens, cost, .. }] => {
                assert_eq!(status, "completed");
                assert_eq!(*input_tokens, Some(100));
                assert_eq!(*output_tokens, Some(20));
                assert_eq!(*cache_read_tokens, Some(60));
                assert!((cost.unwrap() - 0.047146).abs() < 1e-9, "cost was {cost:?}");
            }
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn grok_approval_classify_and_encode() {
        let a = Grok;
        assert!(a.rpc_is_approval("session/request_permission"));
        assert!(!a.rpc_is_approval("session/update"));
        let params = json!({
            "toolCall": {"toolCallId": "c1", "kind": "edit", "title": "Write out.txt", "rawInput": {"file_path": "out.txt"}},
            "options": [
                {"optionId": "allow-once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
            ]
        });
        let entry = a.rpc_build_approval_entry("s1", "r1", "session/request_permission", &params);
        assert_eq!(entry.tool_name, "Edit");
        // allow -> selects an allow_* optionId
        let allow = crate::task::ApprovalResponse { behavior: "allow".into(), updated_input: None, message: None };
        let bytes = a
            .rpc_encode_approval_response("session/request_permission", &json!(7), &allow, &entry.tool_input)
            .unwrap()
            .unwrap();
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 7);
        assert_eq!(v["result"]["outcome"]["outcome"], "selected");
        assert_eq!(v["result"]["outcome"]["optionId"], "allow-once");
        // deny -> selects a reject_* optionId
        let deny = crate::task::ApprovalResponse { behavior: "deny".into(), updated_input: None, message: None };
        let db = a
            .rpc_encode_approval_response("session/request_permission", &json!(7), &deny, &entry.tool_input)
            .unwrap()
            .unwrap();
        assert_eq!(parse_rpc_frame(&db)["result"]["outcome"]["optionId"], "reject-once");
    }

    #[test]
    fn codex_rpc_encode_initialize_has_client_info() {
        let bytes = Codex
            .rpc_encode_initialize(1, &RpcClientInfo { name: "verun", version: "0.9.0" })
            .expect("encode initialize");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 1);
        assert_eq!(v["method"], "initialize");
        assert_eq!(v["params"]["clientInfo"]["name"], "verun");
        assert_eq!(v["params"]["clientInfo"]["version"], "0.9.0");
    }

    #[test]
    fn codex_rpc_encode_initialize_requests_experimental_api_capability() {
        // codex app-server >= 0.120 rejects `turn/start.collaborationMode`
        // unless the client negotiated `capabilities.experimentalApi = true`
        // during `initialize`.
        let bytes = Codex
            .rpc_encode_initialize(1, &RpcClientInfo { name: "verun", version: "0.9.0" })
            .expect("encode initialize");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["capabilities"]["experimentalApi"], true);
    }

    #[test]
    fn codex_rpc_encode_initialized_notification_has_no_id() {
        let bytes = Codex
            .rpc_encode_initialized()
            .expect("codex sends initialized")
            .expect("encode initialized");
        let v = parse_rpc_frame(&bytes);
        assert!(v.get("id").is_none(), "notifications must not carry an id");
        assert_eq!(v["method"], "initialized");
    }

    #[test]
    fn codex_rpc_encode_start_maps_normal_trust_to_workspace_write() {
        let bytes = Codex
            .rpc_encode_start(
                7,
                &RpcStartParams {
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: Some("gpt-5.4"),
                },
            )
            .expect("encode thread/start");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 7);
        assert_eq!(v["method"], "thread/start");
        assert_eq!(v["params"]["cwd"], "/repo");
        assert_eq!(v["params"]["approvalPolicy"], "on-request");
        assert_eq!(v["params"]["sandbox"], "workspace-write");
        assert_eq!(v["params"]["model"], "gpt-5.4");
    }

    #[test]
    fn codex_rpc_encode_start_maps_full_auto_to_danger() {
        let bytes = Codex
            .rpc_encode_start(
                2,
                &RpcStartParams {
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::FullAuto,
                    model: None,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["approvalPolicy"], "never");
        assert_eq!(v["params"]["sandbox"], "danger-full-access");
        assert!(v["params"].get("model").is_none());
    }

    #[test]
    fn codex_rpc_encode_start_maps_supervised_to_read_only() {
        let bytes = Codex
            .rpc_encode_start(
                3,
                &RpcStartParams {
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::Supervised,
                    model: None,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["approvalPolicy"], "untrusted");
        assert_eq!(v["params"]["sandbox"], "read-only");
    }

    #[test]
    fn codex_rpc_encode_resume_carries_thread_id() {
        let bytes = Codex
            .rpc_encode_resume(
                4,
                &RpcResumeParams {
                    session_id: "t-abc",
                    cwd: "/repo",
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: None,
                },
            )
            .expect("encode thread/resume");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 4);
        assert_eq!(v["method"], "thread/resume");
        assert_eq!(v["params"]["threadId"], "t-abc");
        assert_eq!(v["params"]["cwd"], "/repo");
    }

    #[test]
    fn codex_rpc_encode_turn_default_has_text_input_and_default_collab_mode() {
        let bytes = Codex
            .rpc_encode_turn(
                10,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "list files",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: Some("gpt-5.4"),
                    effort: Some("medium"),
                    plan_mode: false,
                },
            )
            .expect("encode turn/start");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 10);
        assert_eq!(v["method"], "turn/start");
        assert_eq!(v["params"]["threadId"], "t-xyz");
        assert_eq!(v["params"]["input"][0]["type"], "text");
        assert_eq!(v["params"]["input"][0]["text"], "list files");
        assert_eq!(v["params"]["approvalPolicy"], "on-request");
        assert_eq!(v["params"]["sandboxPolicy"]["type"], "workspaceWrite");
        assert_eq!(v["params"]["collaborationMode"]["mode"], "default");
        assert_eq!(
            v["params"]["collaborationMode"]["settings"]["model"],
            "gpt-5.4"
        );
        assert_eq!(
            v["params"]["collaborationMode"]["settings"]["reasoning_effort"],
            "medium"
        );
        let di = v["params"]["collaborationMode"]["settings"]["developer_instructions"]
            .as_str()
            .expect("developer_instructions string");
        assert!(
            di.contains("Collaboration Mode: Default"),
            "default mode must ship default developer instructions"
        );
    }

    #[test]
    fn codex_rpc_encode_turn_plan_mode_sets_collaboration_mode_plan() {
        let bytes = Codex
            .rpc_encode_turn(
                11,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "design a rate limiter",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: Some("gpt-5.4"),
                    effort: None,
                    plan_mode: true,
                },
            )
            .expect("encode turn/start plan");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["collaborationMode"]["mode"], "plan");
        let di = v["params"]["collaborationMode"]["settings"]["developer_instructions"]
            .as_str()
            .expect("developer_instructions");
        assert!(
            di.contains("# Plan Mode (Conversational)"),
            "plan mode must ship the plan developer instructions"
        );
        // Default effort is "medium" if unset.
        assert_eq!(
            v["params"]["collaborationMode"]["settings"]["reasoning_effort"],
            "medium"
        );
    }

    #[test]
    fn codex_rpc_encode_turn_full_auto_sets_danger_sandbox_policy() {
        let bytes = Codex
            .rpc_encode_turn(
                12,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "rm -rf",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::FullAuto,
                    model: None,
                    effort: None,
                    plan_mode: false,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["approvalPolicy"], "never");
        assert_eq!(v["params"]["sandboxPolicy"]["type"], "dangerFullAccess");
    }

    #[test]
    fn codex_rpc_encode_turn_supervised_sets_read_only_sandbox_policy() {
        let bytes = Codex
            .rpc_encode_turn(
                13,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "ls",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::Supervised,
                    model: None,
                    effort: None,
                    plan_mode: false,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["params"]["approvalPolicy"], "untrusted");
        assert_eq!(v["params"]["sandboxPolicy"]["type"], "readOnly");
    }

    #[test]
    fn codex_rpc_encode_turn_defaults_collaboration_model_to_gpt_6_3_astra() {
        let bytes = Codex
            .rpc_encode_turn(
                13,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "ls",
                    image_urls: &[],
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: None,
                    effort: None,
                    plan_mode: false,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(
            v["params"]["collaborationMode"]["settings"]["model"],
            "gpt-6.3-astra"
        );
    }

    #[test]
    fn codex_rpc_encode_turn_appends_image_attachments() {
        let urls = vec!["data:image/png;base64,abc".to_string()];
        let bytes = Codex
            .rpc_encode_turn(
                14,
                &RpcTurnParams {
                    session_id: "t-xyz",
                    prompt: "look",
                    image_urls: &urls,
                    trust_level: crate::policy::TrustLevel::Normal,
                    model: None,
                    effort: None,
                    plan_mode: false,
                },
            )
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        let input = v["params"]["input"].as_array().expect("array");
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["type"], "text");
        assert_eq!(input[1]["type"], "image");
        assert_eq!(input[1]["url"], "data:image/png;base64,abc");
    }

    #[test]
    fn codex_rpc_encode_interrupt_has_thread_and_turn_id() {
        // Live `codex app-server` rejects `turn/interrupt` without `turnId`
        // with "Invalid request: missing field turnId". Both ids must be
        // emitted; a missing turn id yields no frame.
        let bytes = Codex
            .rpc_encode_interrupt(15, "t-xyz", Some("turn-7"))
            .expect("encode interrupt")
            .expect("frame present when turn id known");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 15);
        assert_eq!(v["method"], "turn/interrupt");
        assert_eq!(v["params"]["threadId"], "t-xyz");
        assert_eq!(v["params"]["turnId"], "turn-7");
        assert!(
            Codex.rpc_encode_interrupt(16, "t-xyz", None).unwrap().is_none(),
            "no turn id -> no interrupt frame"
        );
    }

    #[test]
    fn codex_encode_permissions_response_deny_is_empty_permissions() {
        // Schema says the response wants
        // `{permissions: GrantedPermissionProfile, scope}`, NOT `{decision}`.
        // Deny path sends an empty permissions object with `scope: "turn"`.
        let bytes = Codex
            .encode_rpc_permissions_response(&json!(42), CodexRpcPermissionsDecision::Deny)
            .expect("encode permissions");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 42);
        assert!(v["result"]["decision"].is_null());
        assert_eq!(v["result"]["permissions"], json!({}));
        assert_eq!(v["result"]["scope"], "turn");
    }

    #[test]
    fn codex_encode_review_decision_response_approved() {
        let bytes = Codex
            .encode_rpc_review_decision_response(&json!(99), CodexRpcDecision::Approved)
            .expect("encode response");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 99);
        assert_eq!(v["result"]["decision"], "approved");
    }

    #[test]
    fn codex_encode_review_decision_response_denied() {
        let bytes = Codex
            .encode_rpc_review_decision_response(&json!("srv-1"), CodexRpcDecision::Denied)
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], "srv-1");
        assert_eq!(v["result"]["decision"], "denied");
    }

    #[test]
    fn codex_encode_item_approval_response_accept() {
        let bytes = Codex
            .encode_rpc_item_approval_response(&json!(100), CodexRpcItemDecision::Accept)
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["id"], 100);
        assert_eq!(v["result"]["decision"], "accept");
    }

    #[test]
    fn codex_encode_item_approval_response_decline() {
        let bytes = Codex
            .encode_rpc_item_approval_response(&json!(101), CodexRpcItemDecision::Decline)
            .expect("encode");
        let v = parse_rpc_frame(&bytes);
        assert_eq!(v["result"]["decision"], "decline");
    }

    // ── Cursor ──────────────────────────────────────────────────────────

    #[test]
    fn cursor_build_args_basic() {
        let agent = Cursor;
        let args = agent.build_session_args(&SessionArgs {
            message: "hello",
            ..default_args()
        });
        assert!(args.contains(&"-p".to_string()));
        assert!(args.contains(&"stream-json".to_string()));
        assert!(args.contains(&"--force".to_string()));
        assert!(args.contains(&"hello".to_string()));
    }

    #[test]
    fn cursor_build_args_plan_mode() {
        let agent = Cursor;
        let args = agent.build_session_args(&SessionArgs {
            plan_mode: true,
            ..default_args()
        });
        assert!(args.contains(&"--mode".to_string()));
        assert!(args.contains(&"plan".to_string()));
    }

    #[test]
    fn cursor_extract_resume_from_init() {
        let agent = Cursor;
        let v = json!({"type":"system","subtype":"init","session_id":"c-1"});
        assert_eq!(agent.extract_resume_id(&v), Some("c-1".into()));
    }

    #[test]
    fn cursor_extract_resume_from_result() {
        let agent = Cursor;
        let v = json!({"type":"result","session_id":"c-2"});
        assert_eq!(agent.extract_resume_id(&v), Some("c-2".into()));
    }

    #[test]
    fn cursor_capabilities() {
        let agent = Cursor;
        assert!(agent.supports_plan_mode());
        assert!(!agent.supports_effort());
        assert!(!agent.supports_skills());
        assert!(!agent.supports_attachments());
        assert!(!agent.supports_fork());
        assert!(!agent.uses_claude_jsonl());
    }

    #[test]
    fn cursor_parse_model_list() {
        let agent = Cursor;
        let output = "Available models:\n  composer-2-fast - Composer 2 Fast  (default)\n  gpt-5.4-medium - GPT-5.4\n\nTip: use --model <id>\n";
        let models = agent.parse_model_list(output);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "composer-2-fast");
        assert_eq!(models[0].label, "Composer 2 Fast");
        assert_eq!(models[1].id, "gpt-5.4-medium");
    }

    // ── OpenCode ────────────────────────────────────────────────────────

    #[test]
    fn opencode_build_args_basic() {
        let agent = OpenCode;
        let args = agent.build_session_args(&SessionArgs {
            message: "do it",
            ..default_args()
        });
        assert!(args.contains(&"run".to_string()));
        assert!(args.contains(&"--format".to_string()));
        assert!(args.contains(&"json".to_string()));
        assert!(args.contains(&"do it".to_string()));
    }

    #[test]
    fn opencode_build_args_plan_mode() {
        let agent = OpenCode;
        let args = agent.build_session_args(&SessionArgs {
            plan_mode: true,
            ..default_args()
        });
        assert!(args.contains(&"--agent".to_string()));
        assert!(args.contains(&"plan".to_string()));
    }

    #[test]
    fn opencode_build_args_resume() {
        let agent = OpenCode;
        let args = agent.build_session_args(&SessionArgs {
            resume_session_id: Some("oc-1"),
            ..default_args()
        });
        assert!(args.contains(&"--session".to_string()));
        assert!(args.contains(&"oc-1".to_string()));
    }

    #[test]
    fn opencode_extract_resume_id() {
        let agent = OpenCode;
        let v = json!({"sessionID":"oc-42","type":"step_start"});
        assert_eq!(agent.extract_resume_id(&v), Some("oc-42".into()));
    }

    #[test]
    fn opencode_extract_resume_id_missing() {
        let agent = OpenCode;
        let v = json!({"type":"step_start"});
        assert_eq!(agent.extract_resume_id(&v), None);
    }

    #[test]
    fn opencode_capabilities() {
        let agent = OpenCode;
        assert!(agent.supports_plan_mode());
        assert!(!agent.supports_effort());
        assert!(!agent.supports_skills());
        assert!(agent.supports_attachments());
        assert!(!agent.supports_fork());
        assert!(!agent.uses_claude_jsonl());
    }

    #[test]
    fn opencode_parse_model_list() {
        let agent = OpenCode;
        let output =
            "anthropic/claude-sonnet-4-5\nopenai/gpt-5.3\nsome migration message with spaces\n";
        let models = agent.parse_model_list(output);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "anthropic/claude-sonnet-4-5");
        assert_eq!(models[0].label, "claude-sonnet-4-5");
        assert_eq!(models[1].id, "openai/gpt-5.3");
    }

    // ── Antigravity (ACP) ───────────────────────────────────────────────

    #[test]
    fn antigravity_identity_and_models_lead_with_gemini_4_neon() {
        assert_eq!(AgentKind::parse("antigravity"), AgentKind::Antigravity);
        assert_eq!(AgentKind::parse("gemini"), AgentKind::Claude);
        assert!(AgentKind::all().contains(&AgentKind::Antigravity));

        let agent = Antigravity;
        assert_eq!(agent.kind(), AgentKind::Antigravity);
        assert_eq!(agent.display_name(), "Antigravity");
        assert_eq!(agent.cli_binary(), "agy");
        assert_eq!(agent.input_mode(), InputMode::JsonRpcStdio);
        assert_eq!(agent.build_session_args(&default_args()), vec!["acp"]);
        assert!(agent.uses_rpc());
        assert!(agent.persists_across_turns());
        assert_eq!(agent.abort_strategy(), AbortStrategy::Interrupt);
        assert!(agent.supports_resume());
        assert!(agent.supports_model_selection());
        assert!(agent.supports_plan_mode());
        assert!(agent.supports_effort());
        assert!(agent.supports_attachments());
        assert!(agent.supports_skills());
        assert!(!agent.supports_fork());
        assert!(!agent.uses_claude_jsonl());

        let models = agent.available_models();
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids[0], "gemini-4-neon");
        assert!(ids.contains(&"gemini-helium"));
        assert!(ids.contains(&"gemini-4-hydrogen"));
        assert!(ids.contains(&"gemini-4-carbon"));
    }

    #[test]
    fn antigravity_acp_initialize_authenticate_start_resume() {
        let agent = Antigravity;

        let init = parse_rpc_frame(
            &agent
                .rpc_encode_initialize(
                    1,
                    &RpcClientInfo {
                        name: "verun",
                        version: "0.17.2",
                    },
                )
                .unwrap(),
        );
        assert_eq!(init["jsonrpc"], "2.0");
        assert_eq!(init["id"], 1);
        assert_eq!(init["method"], "initialize");
        assert_eq!(init["params"]["protocolVersion"], 1);
        assert_eq!(init["params"]["clientInfo"]["name"], "verun");
        assert_eq!(
            init["params"]["clientCapabilities"]["fs"]["writeTextFile"],
            false
        );
        assert_eq!(init["params"]["clientCapabilities"]["terminal"], false);

        let init_resp = json!({
            "protocolVersion": 1,
            "authMethods": [
                { "id": "oauth-personal", "name": "Log in with Google" },
                { "id": "gemini-api-key", "name": "Gemini API key" }
            ]
        });
        let auth_oauth = parse_rpc_frame(
            &agent
                .rpc_encode_authenticate(2, &init_resp, false)
                .expect("should encode oauth authenticate")
                .unwrap(),
        );
        assert_eq!(auth_oauth["method"], "authenticate");
        assert_eq!(auth_oauth["params"]["methodId"], "oauth-personal");

        let auth_key = parse_rpc_frame(
            &agent
                .rpc_encode_authenticate(2, &init_resp, true)
                .expect("should encode api key authenticate")
                .unwrap(),
        );
        assert_eq!(auth_key["params"]["methodId"], "gemini-api-key");

        let no_auth_resp = json!({ "protocolVersion": 1, "authMethods": [] });
        assert!(agent.rpc_encode_authenticate(2, &no_auth_resp, false).is_none());

        let start = parse_rpc_frame(
            &agent
                .rpc_encode_start(
                    3,
                    &RpcStartParams {
                        cwd: "/tmp/wt",
                        trust_level: crate::policy::TrustLevel::Normal,
                        model: Some("gemini-4-neon"),
                    },
                )
                .unwrap(),
        );
        assert_eq!(start["method"], "session/new");
        assert_eq!(start["params"]["cwd"], "/tmp/wt");
        assert_eq!(start["params"]["mcpServers"], json!([]));

        let resume = parse_rpc_frame(
            &agent
                .rpc_encode_resume(
                    4,
                    &RpcResumeParams {
                        session_id: "ag-sess-1",
                        cwd: "/tmp/wt",
                        trust_level: crate::policy::TrustLevel::Normal,
                        model: Some("gemini-4-neon"),
                    },
                )
                .unwrap(),
        );
        assert_eq!(resume["method"], "session/resume");
        assert_eq!(resume["params"]["sessionId"], "ag-sess-1");
        assert_eq!(resume["params"]["cwd"], "/tmp/wt");

        assert_eq!(
            agent.rpc_parse_session_id(&json!({ "sessionId": "ag-sess-1" })),
            Some("ag-sess-1".into())
        );
        assert!(agent.rpc_is_recoverable_resume_error("session ag-1 not found"));
        assert!(!agent.rpc_is_recoverable_resume_error("network timeout"));
    }

    #[test]
    fn antigravity_acp_config_options_model_effort_and_mode() {
        let agent = Antigravity;
        let session_meta = json!({
            "sessionId": "s-1",
            "configOptions": [
                {
                    "id": "model",
                    "name": "Model",
                    "type": "select",
                    "currentValue": "gemini-4-hydrogen",
                    "options": [
                        { "value": "gemini-4-hydrogen", "name": "Gemini 4 Hydrogen" },
                        { "value": "gemini-4-neon", "name": "Gemini 4 Neon" }
                    ]
                },
                {
                    "id": "thinking_level",
                    "category": "thought_level",
                    "name": "Thinking",
                    "type": "select",
                    "currentValue": "medium",
                    "options": [
                        { "value": "low", "name": "Low" },
                        { "value": "medium", "name": "Medium" },
                        { "value": "high", "name": "High" }
                    ]
                }
            ],
            "modes": {
                "currentModeId": "default",
                "availableModes": [
                    { "id": "default", "name": "Default" },
                    { "id": "auto", "name": "Auto" },
                    { "id": "plan", "name": "Plan" }
                ]
            }
        });

        let set_model = parse_rpc_frame(
            &agent
                .rpc_encode_set_model(10, "s-1", &session_meta, Some("gemini-4-neon"))
                .expect("should set model")
                .unwrap(),
        );
        assert_eq!(set_model["method"], "session/set_config_option");
        assert_eq!(set_model["params"]["configId"], "model");
        assert_eq!(set_model["params"]["value"], "gemini-4-neon");

        assert!(agent
            .rpc_encode_set_model(10, "s-1", &session_meta, Some("gemini-4-hydrogen"))
            .is_none());
        assert!(agent
            .rpc_encode_set_model(10, "s-1", &session_meta, None)
            .is_none());

        let set_effort = parse_rpc_frame(
            &agent
                .rpc_encode_set_effort(11, "s-1", &session_meta, Some("high"))
                .expect("should set effort")
                .unwrap(),
        );
        assert_eq!(set_effort["method"], "session/set_config_option");
        assert_eq!(set_effort["params"]["configId"], "thinking_level");
        assert_eq!(set_effort["params"]["value"], "high");

        let no_thinking_meta = json!({ "configOptions": [] });
        assert!(agent
            .rpc_encode_set_effort(11, "s-1", &no_thinking_meta, Some("high"))
            .is_none());

        let set_plan = parse_rpc_frame(
            &agent
                .rpc_encode_set_mode(
                    12,
                    "s-1",
                    &session_meta,
                    true,
                    crate::policy::TrustLevel::Normal,
                )
                .expect("should set plan mode")
                .unwrap(),
        );
        assert_eq!(set_plan["method"], "session/set_mode");
        assert_eq!(set_plan["params"]["modeId"], "plan");

        let set_auto = parse_rpc_frame(
            &agent
                .rpc_encode_set_mode(
                    13,
                    "s-1",
                    &session_meta,
                    false,
                    crate::policy::TrustLevel::FullAuto,
                )
                .expect("should set auto mode")
                .unwrap(),
        );
        assert_eq!(set_auto["params"]["modeId"], "auto");

        assert!(agent
            .rpc_encode_set_mode(
                14,
                "s-1",
                &session_meta,
                false,
                crate::policy::TrustLevel::Normal,
            )
            .is_none());
    }

    #[test]
    fn antigravity_acp_prompt_images_cancel_and_turn_response() {
        let agent = Antigravity;
        let imgs = vec!["data:image/png;base64,iVBORw0KGgo=".to_string()];
        let turn = parse_rpc_frame(
            &agent
                .rpc_encode_turn(
                    20,
                    &RpcTurnParams {
                        session_id: "s-1",
                        prompt: "inspect this screenshot",
                        image_urls: &imgs,
                        trust_level: crate::policy::TrustLevel::Normal,
                        model: Some("gemini-4-neon"),
                        effort: Some("high"),
                        plan_mode: false,
                    },
                )
                .unwrap(),
        );
        assert_eq!(turn["method"], "session/prompt");
        assert_eq!(turn["params"]["sessionId"], "s-1");
        assert_eq!(turn["params"]["prompt"][0]["type"], "text");
        assert_eq!(turn["params"]["prompt"][0]["text"], "inspect this screenshot");
        assert_eq!(turn["params"]["prompt"][1]["type"], "image");
        assert_eq!(turn["params"]["prompt"][1]["mimeType"], "image/png");
        assert_eq!(turn["params"]["prompt"][1]["data"], "iVBORw0KGgo=");

        let cancel = parse_rpc_frame(
            &agent
                .rpc_encode_interrupt(21, "s-1", None)
                .unwrap()
                .expect("should encode cancel"),
        );
        assert_eq!(cancel["method"], "session/cancel");
        assert!(cancel.get("id").is_none());
        assert_eq!(cancel["params"]["sessionId"], "s-1");

        let done = agent
            .rpc_decode_turn_response(&json!({
                "stopReason": "end_turn",
                "usage": {
                    "inputTokens": 1200,
                    "outputTokens": 340,
                    "cachedReadTokens": 800,
                    "cachedWriteTokens": 50
                }
            }))
            .expect("should produce TurnEnd");
        match done {
            crate::stream::OutputItem::TurnEnd {
                status,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..
            } => {
                assert_eq!(status, "completed");
                assert_eq!(input_tokens, Some(1200));
                assert_eq!(output_tokens, Some(340));
                assert_eq!(cache_read_tokens, Some(800));
                assert_eq!(cache_write_tokens, Some(50));
            }
            other => panic!("expected TurnEnd, got {other:?}"),
        }

        let cancelled = agent
            .rpc_decode_turn_response(&json!({ "stopReason": "cancelled" }))
            .expect("should produce interrupted TurnEnd");
        match cancelled {
            crate::stream::OutputItem::TurnEnd { status, .. } => {
                assert_eq!(status, "interrupted");
            }
            other => panic!("expected TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn antigravity_acp_notifications_approvals_and_skills() {
        let agent = Antigravity;

        let thought = agent.rpc_decode_notification(
            "session/update",
            &json!({ "update": { "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "thinking..." } } }),
        );
        assert_eq!(thought.len(), 1);

        let text = agent.rpc_decode_notification(
            "session/update",
            &json!({ "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "hello" } } }),
        );
        assert_eq!(text.len(), 1);

        let tool = agent.rpc_decode_notification(
            "session/update",
            &json!({ "update": { "sessionUpdate": "tool_call", "toolCallId": "tc-1", "title": "Run command", "rawInput": { "CommandLine": "cargo test" } } }),
        );
        assert_eq!(tool.len(), 1);
        match &tool[0] {
            crate::stream::OutputItem::ToolStart { id, .. } => {
                assert_eq!(id.as_deref(), Some("tc-1"));
            }
            other => panic!("expected ToolStart, got {other:?}"),
        }

        let usage = agent
            .rpc_extract_usage(
                "session/update",
                &json!({
                    "update": {
                        "sessionUpdate": "usage_update",
                        "usage": { "inputTokens": 500, "outputTokens": 100, "cachedReadTokens": 200 }
                    }
                }),
            )
            .expect("should extract usage_update");
        assert_eq!(usage.input_tokens, 500);
        assert_eq!(usage.output_tokens, 100);
        assert_eq!(usage.cached_input_tokens, 200);

        assert!(agent.rpc_is_approval("session/request_permission"));
        let exec_params = json!({
            "toolCall": { "toolCallId": "call-1", "kind": "execute", "title": "Run command" },
            "options": [
                { "optionId": "allow_once_id", "kind": "allow_once", "name": "Allow" },
                { "optionId": "reject_once_id", "kind": "reject_once", "name": "Deny" }
            ]
        });
        assert!(agent.rpc_should_auto_approve(
            crate::policy::TrustLevel::FullAuto,
            "session/request_permission",
            &exec_params
        ));
        assert!(!agent.rpc_should_auto_approve(
            crate::policy::TrustLevel::Normal,
            "session/request_permission",
            &exec_params
        ));
        let question_params = json!({
            "toolCall": { "toolCallId": "interaction_42", "kind": "other", "title": "Question" },
            "options": []
        });
        assert!(!agent.rpc_should_auto_approve(
            crate::policy::TrustLevel::FullAuto,
            "session/request_permission",
            &question_params
        ));

        let entry = agent.rpc_build_approval_entry(
            "s-1",
            "req-1",
            "session/request_permission",
            &exec_params,
        );
        assert_eq!(entry.tool_name, "Bash");
        assert_eq!(entry.tool_use_id.as_deref(), Some("call-1"));
        let reply = parse_rpc_frame(
            &agent
                .rpc_encode_approval_response(
                    "session/request_permission",
                    &json!(99),
                    &crate::task::ApprovalResponse {
                        behavior: "allow".into(),
                        updated_input: None,
                        message: None,
                    },
                    &entry.tool_input,
                )
                .unwrap()
                .unwrap(),
        );
        assert_eq!(reply["id"], 99);
        assert_eq!(reply["result"]["outcome"]["optionId"], "allow_once_id");

        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(home.join(".gemini/config/skills/global-skill")).unwrap();
        std::fs::write(
            home.join(".gemini/config/skills/global-skill/SKILL.md"),
            "---\nname: global-skill\ndescription: From config\n---\nbody\n",
        )
        .unwrap();
        std::fs::create_dir_all(repo.join(".agents/skills/repo-skill")).unwrap();
        std::fs::write(
            repo.join(".agents/skills/repo-skill/SKILL.md"),
            "---\nname: repo-skill\ndescription: From repo\n---\nbody\n",
        )
        .unwrap();
        let skills = agent.discover_skills(Some(&repo), &home);
        let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, vec!["global-skill", "repo-skill"]);
    }

    // ── All agents have non-empty basics ────────────────────────────────

    // ── Skill discovery defaults ────────────────────────────────────────

    #[test]
    fn non_claude_agents_discover_empty_skills_by_default() {
        let tmp = tempfile::TempDir::new().unwrap();
        for &kind in AgentKind::all() {
            if kind == AgentKind::Claude {
                continue;
            }
            let agent = kind.implementation();
            assert!(
                agent.discover_skills(None, tmp.path()).is_empty(),
                "{kind:?} should default to empty skills"
            );
        }
    }

    #[test]
    fn all_agents_have_display_name_and_binary() {
        for &kind in AgentKind::all() {
            let agent = kind.implementation();
            assert!(
                !agent.display_name().is_empty(),
                "{kind:?} has empty display_name"
            );
            assert!(
                !agent.cli_binary().is_empty(),
                "{kind:?} has empty cli_binary"
            );
            assert!(
                !agent.install_hint().is_empty(),
                "{kind:?} has empty install_hint"
            );
        }
    }
}
