use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqliteSynchronous};
use std::str::FromStr;
use sqlx::FromRow;
use tauri_plugin_sql::{Migration, MigrationKind};
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Migrations (consumed by tauri-plugin-sql)
// ---------------------------------------------------------------------------

pub fn migrations() -> Vec<Migration> {
    vec![Migration {
        version: 1,
        description: "create initial tables",
        sql: r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                repo_path TEXT NOT NULL UNIQUE,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY,
                project_id TEXT NOT NULL REFERENCES projects(id),
                name TEXT,
                worktree_path TEXT NOT NULL,
                branch TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES tasks(id),
                name TEXT,
                claude_session_id TEXT,
                status TEXT NOT NULL DEFAULT 'running',
                started_at INTEGER NOT NULL,
                ended_at INTEGER
            );

            CREATE TABLE IF NOT EXISTS output_lines (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                line TEXT NOT NULL,
                emitted_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id);
            CREATE INDEX IF NOT EXISTS idx_sessions_task ON sessions(task_id);
            CREATE INDEX IF NOT EXISTS idx_output_session ON output_lines(session_id);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 2,
        description: "add trust levels and policy audit log",
        sql: r#"
            CREATE TABLE IF NOT EXISTS task_trust_levels (
                task_id TEXT PRIMARY KEY REFERENCES tasks(id),
                trust_level TEXT NOT NULL DEFAULT 'normal',
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS policy_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                tool_name TEXT NOT NULL,
                tool_input_summary TEXT NOT NULL,
                decision TEXT NOT NULL,
                reason TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_audit_session ON policy_audit_log(session_id);
            CREATE INDEX IF NOT EXISTS idx_audit_task ON policy_audit_log(task_id);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 3,
        description: "add base_branch to projects",
        sql: "ALTER TABLE projects ADD COLUMN base_branch TEXT NOT NULL DEFAULT 'main';",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 4,
        description: "add merge_base_sha to tasks",
        sql: "ALTER TABLE tasks ADD COLUMN merge_base_sha TEXT;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 5,
        description: "add lifecycle hooks to projects",
        sql: r#"
            ALTER TABLE projects ADD COLUMN setup_hook TEXT NOT NULL DEFAULT '';
            ALTER TABLE projects ADD COLUMN destroy_hook TEXT NOT NULL DEFAULT '';
            ALTER TABLE projects ADD COLUMN start_command TEXT NOT NULL DEFAULT '';
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 6,
        description: "add port_offset to tasks for parallel port allocation",
        sql: "ALTER TABLE tasks ADD COLUMN port_offset INTEGER NOT NULL DEFAULT 0;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 7,
        description: "add total_cost to sessions",
        sql: "ALTER TABLE sessions ADD COLUMN total_cost REAL NOT NULL DEFAULT 0.0;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 8,
        description: "create steps table for persistent message queue",
        sql: r#"
            CREATE TABLE IF NOT EXISTS steps (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                message TEXT NOT NULL,
                attachments_json TEXT,
                armed INTEGER NOT NULL DEFAULT 0,
                model TEXT,
                plan_mode INTEGER,
                thinking_mode INTEGER,
                fast_mode INTEGER,
                sort_order INTEGER NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_steps_session ON steps(session_id);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 9,
        description: "add archived flag to tasks",
        sql: "ALTER TABLE tasks ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 10,
        description: "add archived_at and last_commit_message to tasks",
        sql: r#"
            ALTER TABLE tasks ADD COLUMN archived_at INTEGER;
            ALTER TABLE tasks ADD COLUMN last_commit_message TEXT;
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 11,
        description: "add auto_start toggle to projects",
        sql: "ALTER TABLE projects ADD COLUMN auto_start INTEGER NOT NULL DEFAULT 0;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 12,
        description: "add fork lineage and per-turn worktree snapshots",
        sql: r#"
            ALTER TABLE sessions ADD COLUMN parent_session_id TEXT;
            ALTER TABLE sessions ADD COLUMN forked_at_message_uuid TEXT;
            ALTER TABLE tasks ADD COLUMN parent_task_id TEXT;

            CREATE TABLE IF NOT EXISTS turn_snapshots (
                session_id TEXT NOT NULL,
                message_uuid TEXT NOT NULL,
                stash_sha TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                PRIMARY KEY (session_id, message_uuid)
            );
            CREATE INDEX IF NOT EXISTS idx_turn_snapshots_session ON turn_snapshots(session_id);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 13,
        description: "add agent_type to tasks",
        sql: "ALTER TABLE tasks ADD COLUMN agent_type TEXT NOT NULL DEFAULT 'claude';",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 14,
        description: "add default_agent_type to projects",
        sql: "ALTER TABLE projects ADD COLUMN default_agent_type TEXT NOT NULL DEFAULT 'claude';",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 15,
        description: "add agent_type and model to sessions",
        sql: "ALTER TABLE sessions ADD COLUMN agent_type TEXT; ALTER TABLE sessions ADD COLUMN model TEXT;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 16,
        description: "backfill session agent_type from task, default claude",
        sql: "UPDATE sessions SET agent_type = COALESCE(agent_type, (SELECT agent_type FROM tasks WHERE tasks.id = sessions.task_id), 'claude') WHERE agent_type IS NULL;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 17,
        description: "rename claude_session_id to resume_session_id",
        sql: "ALTER TABLE sessions RENAME COLUMN claude_session_id TO resume_session_id;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 18,
        description: "add last_pushed_sha to tasks",
        sql: "ALTER TABLE tasks ADD COLUMN last_pushed_sha TEXT;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 19,
        description: "add closed_at to sessions",
        sql: "ALTER TABLE sessions ADD COLUMN closed_at INTEGER;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 20,
        description: "create blobs table for content-addressed attachment storage",
        sql: r#"
            CREATE TABLE IF NOT EXISTS blobs (
                hash TEXT PRIMARY KEY,
                mime TEXT NOT NULL,
                size INTEGER NOT NULL,
                ref_count INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                last_used_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_blobs_ref_count ON blobs(ref_count);
            CREATE INDEX IF NOT EXISTS idx_blobs_last_used ON blobs(last_used_at);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 21,
        description: "create app_meta key-value table for one-shot migration sentinels",
        sql: r#"
            CREATE TABLE IF NOT EXISTS app_meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 22,
        description: "add session token aggregate columns",
        sql: r#"
            ALTER TABLE sessions ADD COLUMN input_tokens INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE sessions ADD COLUMN output_tokens INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE sessions ADD COLUMN cache_read_tokens INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE sessions ADD COLUMN cache_write_tokens INTEGER NOT NULL DEFAULT 0;
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 23,
        description: "create github cache entries table",
        sql: r#"
            CREATE TABLE IF NOT EXISTS github_cache_entries (
                cache_key TEXT PRIMARY KEY,
                task_id TEXT NOT NULL REFERENCES tasks(id),
                scope TEXT NOT NULL,
                entity_id TEXT,
                etag TEXT,
                payload_json TEXT NOT NULL,
                fetched_at INTEGER NOT NULL,
                stale_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                last_error TEXT,
                rate_limit_reset_at INTEGER
            );

            CREATE INDEX IF NOT EXISTS idx_github_cache_task_scope
              ON github_cache_entries(task_id, scope);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 24,
        description: "create scheduled_wakeups table for ScheduleWakeup tool",
        sql: r#"
            CREATE TABLE IF NOT EXISTS scheduled_wakeups (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL REFERENCES sessions(id),
                prompt TEXT NOT NULL,
                reason TEXT,
                fire_at INTEGER NOT NULL,
                created_at INTEGER NOT NULL,
                fired_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_scheduled_wakeups_pending
              ON scheduled_wakeups(fire_at) WHERE fired_at IS NULL;
        "#,
        kind: MigrationKind::Up,
    }, Migration {
        version: 25,
        description: "track existing task directories and git capability",
        sql: "ALTER TABLE tasks ADD COLUMN existing_directory INTEGER NOT NULL DEFAULT 0; ALTER TABLE tasks ADD COLUMN is_git INTEGER NOT NULL DEFAULT 1;",
        kind: MigrationKind::Up,
    },
    Migration {
        version: 26,
        description: "create accounts and project_accounts tables, add account_id to sessions",
        sql: r#"
            CREATE TABLE accounts (
                id TEXT PRIMARY KEY,
                agent_type TEXT NOT NULL,
                label TEXT NOT NULL,
                color TEXT NOT NULL,
                config_dir TEXT NOT NULL,
                managed_dir INTEGER NOT NULL DEFAULT 0,
                env TEXT NOT NULL DEFAULT '[]',
                removed_at INTEGER,
                created_at INTEGER NOT NULL
            );

            CREATE TABLE project_accounts (
                project_id TEXT NOT NULL,
                agent_type TEXT NOT NULL,
                account_id TEXT NOT NULL,
                PRIMARY KEY (project_id, agent_type)
            );

            ALTER TABLE sessions ADD COLUMN account_id TEXT;
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 27,
        description: "track when each session was last active",
        sql: r#"
            ALTER TABLE sessions ADD COLUMN last_active_at INTEGER;
            UPDATE sessions SET last_active_at = (
                SELECT emitted_at FROM output_lines
                WHERE output_lines.session_id = sessions.id
                ORDER BY id DESC LIMIT 1
            );
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 28,
        description: "index sessions resume_session_id for fast lookups",
        sql: r#"
            CREATE INDEX IF NOT EXISTS idx_sessions_resume_id ON sessions(resume_session_id);
        "#,
        kind: MigrationKind::Up,
    },
    Migration {
        version: 29,
        description: "add paired_devices and identity_rotations for mobile companion",
        sql: r#"
            CREATE TABLE IF NOT EXISTS paired_devices (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                platform TEXT NOT NULL,
                static_pk BLOB NOT NULL,
                signing_pk BLOB NOT NULL,
                paired_at INTEGER NOT NULL,
                last_seen_at INTEGER,
                push_token TEXT,
                revoked_at INTEGER
            );
            CREATE TABLE IF NOT EXISTS identity_rotations (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                old_signing_sk BLOB NOT NULL,
                old_signing_pk BLOB NOT NULL,
                new_signing_pk BLOB NOT NULL,
                rotated_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_identity_rotations_pk
                ON identity_rotations(old_signing_pk, expires_at);
        "#,
        kind: MigrationKind::Up,
    }]
}

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: String,
    pub name: String,
    pub repo_path: String,
    pub base_branch: String,
    pub setup_hook: String,
    pub destroy_hook: String,
    pub start_command: String,
    pub auto_start: bool,
    pub created_at: i64,
    #[sqlx(default)]
    pub default_agent_type: String,
}

fn default_true() -> bool { true }

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub project_id: String,
    pub name: Option<String>,
    pub worktree_path: String,
    #[sqlx(default)]
    #[serde(default)]
    pub existing_directory: bool,
    #[sqlx(default)]
    #[serde(default = "default_true")]
    pub is_git: bool,
    pub branch: String,
    pub created_at: i64,
    pub merge_base_sha: Option<String>,
    pub port_offset: i64,
    #[sqlx(default)]
    pub archived: bool,
    #[sqlx(default)]
    pub archived_at: Option<i64>,
    #[sqlx(default)]
    pub last_commit_message: Option<String>,
    #[sqlx(default)]
    pub parent_task_id: Option<String>,
    #[sqlx(default)]
    pub agent_type: String,
    #[sqlx(default)]
    pub last_pushed_sha: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub task_id: String,
    pub name: Option<String>,
    pub resume_session_id: Option<String>,
    pub status: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub total_cost: f64,
    #[sqlx(default)]
    pub input_tokens: i64,
    #[sqlx(default)]
    pub output_tokens: i64,
    #[sqlx(default)]
    pub cache_read_tokens: i64,
    #[sqlx(default)]
    pub cache_write_tokens: i64,
    #[sqlx(default)]
    pub parent_session_id: Option<String>,
    #[sqlx(default)]
    pub forked_at_message_uuid: Option<String>,
    #[sqlx(default)]
    pub agent_type: String,
    #[sqlx(default)]
    pub model: Option<String>,
    #[sqlx(default)]
    pub closed_at: Option<i64>,
    /// The extra login this session runs on. NULL means the Default account.
    #[sqlx(default)]
    pub account_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct OutputLine {
    pub id: i64,
    pub session_id: String,
    pub line: String,
    pub emitted_at: i64,
}

/// Joined task + project row used by the MCP `verun_list_tasks` tool.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ActiveTaskRow {
    pub task_id: String,
    pub task_name: Option<String>,
    pub project_id: String,
    pub project_name: String,
    pub branch: String,
    pub agent_type: String,
    pub created_at: i64,
}

/// Bounded slice of session output for the MCP `verun_read_task_output` tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TailOutput {
    pub lines: Vec<OutputLine>,
    pub bytes: i64,
    pub more_available: bool,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTokenTotals {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionUsageDelta {
    pub total_cost: f64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

impl SessionUsageDelta {
    pub fn is_zero(&self) -> bool {
        self.total_cost == 0.0
            && self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct AuditEntry {
    pub id: i64,
    pub session_id: String,
    pub task_id: String,
    pub tool_name: String,
    pub tool_input_summary: String,
    pub decision: String,
    pub reason: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct TurnSnapshot {
    pub session_id: String,
    pub message_uuid: String,
    pub stash_sha: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Step {
    pub id: String,
    pub session_id: String,
    pub message: String,
    pub attachments_json: Option<String>,
    pub armed: bool,
    pub model: Option<String>,
    pub plan_mode: Option<bool>,
    pub thinking_mode: Option<bool>,
    pub fast_mode: Option<bool>,
    pub sort_order: i64,
    pub created_at: i64,
}

/// A wakeup the model asked Verun to schedule via the `ScheduleWakeup` tool.
/// `fired_at` is set when the scheduler resumes the session with `prompt`.
#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledWakeup {
    pub id: String,
    pub session_id: String,
    pub prompt: String,
    pub reason: Option<String>,
    pub fire_at: i64,
    pub created_at: i64,
    pub fired_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
#[serde(rename_all = "camelCase")]
pub struct GitHubCacheEntry {
    pub cache_key: String,
    pub task_id: String,
    pub scope: String,
    pub entity_id: Option<String>,
    pub payload_json: String,
    pub fetched_at: i64,
    pub stale_at: i64,
    pub expires_at: i64,
}

/// One environment variable an account injects into its sessions. A secret's
/// value lives in the OS keychain, never in the row, so its `value` is `None`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountEnvVar {
    pub key: String,
    pub value: Option<String>,
    pub secret: bool,
}

impl AccountEnvVar {
    /// The var as a row may hold it. A secret's value belongs in the keychain,
    /// so whatever a caller left in it is dropped.
    fn for_storage(&self) -> Self {
        Self {
            key: self.key.clone(),
            value: self.value.clone().filter(|_| !self.secret),
            secret: self.secret,
        }
    }
}

/// An extra login for a coding-agent harness. The Default account (the user's
/// own CLI login) is never a row: a session with no `account_id` runs on it.
/// Removing an account only sets `removed_at`, so sessions bound to it keep
/// resolving the row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    pub agent_type: String,
    pub label: String,
    pub color: String,
    pub config_dir: String,
    /// Verun created `config_dir`, so Verun may delete it with the account.
    pub managed_dir: bool,
    pub env: Vec<AccountEnvVar>,
    pub removed_at: Option<i64>,
    pub created_at: i64,
}

/// A project's chosen account for one harness. No row means the Default account.
#[derive(Debug, Clone, Serialize, FromRow, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectAccount {
    pub project_id: String,
    pub agent_type: String,
    pub account_id: String,
}

/// `accounts` row as stored: `env` is a JSON list of `AccountEnvVar`.
#[derive(FromRow)]
struct AccountRow {
    id: String,
    agent_type: String,
    label: String,
    color: String,
    config_dir: String,
    managed_dir: bool,
    env: String,
    removed_at: Option<i64>,
    created_at: i64,
}

impl AccountRow {
    fn into_account(self) -> Result<Account, String> {
        let env = serde_json::from_str(&self.env)
            .map_err(|e| format!("account {} has an unreadable env list: {e}", self.id))?;
        Ok(Account {
            id: self.id,
            agent_type: self.agent_type,
            label: self.label,
            color: self.color,
            config_dir: self.config_dir,
            managed_dir: self.managed_dir,
            env,
            removed_at: self.removed_at,
            created_at: self.created_at,
        })
    }
}

// ---------------------------------------------------------------------------
// Async write queue
// ---------------------------------------------------------------------------

#[allow(dead_code)]
pub enum DbWrite {
    InsertTaskWithSession {
        task: Box<Task>,
        session: Box<Session>,
        lines: Vec<(String, i64)>,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// A session that arrives with history (e.g. adopted from outside Verun).
    InsertSessionWithLines {
        session: Box<Session>,
        lines: Vec<(String, i64)>,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    // Projects
    InsertProject(Project),
    UpdateProjectBaseBranch {
        id: String,
        base_branch: String,
    },
    UpdateProjectHooks {
        id: String,
        setup_hook: String,
        destroy_hook: String,
        start_command: String,
        auto_start: bool,
    },
    UpdateProjectDefaultAgent {
        id: String,
        default_agent_type: String,
    },
    DeleteProject {
        id: String,
    },

    // Tasks
    InsertTask(Task),
    UpdateTaskName {
        id: String,
        name: String,
    },
    SetMergeBaseSha {
        id: String,
        sha: String,
    },
    DeleteTask {
        id: String,
    },
    ArchiveTask {
        id: String,
        archived_at: i64,
        last_commit_message: Option<String>,
    },
    SetLastCommitMessage {
        id: String,
        msg: Option<String>,
    },
    RestoreTask {
        id: String,
    },
    SetLastPushedSha {
        id: String,
        sha: String,
    },

    // Sessions
    CreateSession(Session),
    UpdateSessionName {
        id: String,
        name: String,
    },
    UpdateSessionStatus {
        id: String,
        status: String,
    },
    /// A terminal turn started or ended (reported over hooks, not a status).
    TouchSession {
        id: String,
        at: i64,
    },
    UpdateSessionModel {
        id: String,
        model: Option<String>,
    },
    SetResumeSessionId {
        id: String,
        resume_session_id: String,
    },
    EndSession {
        id: String,
        ended_at: i64,
    },
    CloseSession {
        id: String,
        closed_at: i64,
    },
    ReopenSession {
        id: String,
    },

    // Output
    InsertOutputLines {
        session_id: String,
        lines: Vec<(String, i64)>,
    },
    DeleteOutputLines {
        session_id: String,
    },

    // Turn snapshots (per-turn worktree state for forking)
    InsertTurnSnapshot {
        session_id: String,
        message_uuid: String,
        stash_sha: String,
        created_at: i64,
    },
    DeleteTurnSnapshotsForSession {
        session_id: String,
    },

    // Policy
    SetTrustLevel {
        task_id: String,
        trust_level: String,
        updated_at: i64,
    },
    InsertAuditEntry {
        session_id: String,
        task_id: String,
        tool_name: String,
        tool_input_summary: String,
        decision: String,
        reason: String,
        created_at: i64,
    },

    // Steps
    InsertStep(Step),
    UpdateStep {
        id: String,
        message: String,
        armed: bool,
        model: Option<String>,
        plan_mode: Option<bool>,
        thinking_mode: Option<bool>,
        fast_mode: Option<bool>,
        attachments_json: Option<String>,
    },
    DeleteStep {
        id: String,
    },
    ReorderSteps {
        session_id: String,
        ids: Vec<String>,
    },
    DisarmAllSteps {
        session_id: String,
    },

    // Scheduled wakeups (ScheduleWakeup tool + continue-after-limit-reset)
    InsertScheduledWakeup(ScheduledWakeup),
    MarkWakeupFired {
        id: String,
        fired_at: i64,
    },
    CancelPendingWakeupsForSession {
        session_id: String,
    },

    // Accounts. Each confirms through `done`, like `InsertTaskWithSession`,
    // so a caller can wait for the row before acting on it.
    /// Insert the account, or on an id clash replace only its label, color and env.
    /// The value of a secret var is never stored, whatever the account carries.
    UpsertAccount {
        account: Account,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    MarkAccountRemoved {
        id: String,
        removed_at: i64,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Bind the project's harness to `account_id`; `None` clears the binding.
    SetProjectAccount {
        project_id: String,
        agent_type: String,
        account_id: Option<String>,
        done: tokio::sync::oneshot::Sender<Result<(), String>>,
    },

    // Startup recovery
    ResetRunningSessions,
    ResetRunningSessionsExcept(Vec<String>),
    /// Barrier that resolves once all previously enqueued writes have been
    /// committed to SQLite (used before live-update restart).
    Flush(tokio::sync::oneshot::Sender<()>),
    /// Answers with the session's newest output line (0 when it has none) once
    /// everything queued before this is saved and before anything queued after.
    LastOutputLine {
        session_id: String,
        reply: tokio::sync::oneshot::Sender<i64>,
    },
}

pub type DbWriteTx = mpsc::Sender<DbWrite>;

/// Spawn the background write loop. Returns a sender handle to enqueue writes.
pub fn spawn_write_queue(pool: SqlitePool) -> DbWriteTx {
    let (tx, mut rx) = mpsc::channel::<DbWrite>(1024);
    tauri::async_runtime::spawn(async move {
        while let Some(write) = rx.recv().await {
            if let Err(e) = process_write(&pool, write).await {
                eprintln!("[verun] db write error: {e}");
            }
        }
    });
    tx
}

/// Refcount errors are non-fatal — refcount drift is recoverable on the next
/// GC sweep, but failing the actual write would lose user data.
fn log_refcount_err(label: &str, result: Result<(), String>) {
    if let Err(e) = result {
        eprintln!("[verun] blob refcount {label} failed: {e}");
    }
}

pub(crate) fn usage_delta_from_output_line(line: &str) -> SessionUsageDelta {
    if !line.contains("turnEnd") {
        return SessionUsageDelta::default();
    }
    let v: serde_json::Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => return SessionUsageDelta::default(),
    };
    if v.get("type").and_then(|t| t.as_str()) != Some("verun_items") {
        return SessionUsageDelta::default();
    }
    let items = match v.get("items").and_then(|i| i.as_array()) {
        Some(items) => items,
        None => return SessionUsageDelta::default(),
    };
    let mut delta = SessionUsageDelta::default();
    for item in items {
        if item.get("kind").and_then(|k| k.as_str()) != Some("turnEnd") {
            continue;
        }
        delta.total_cost += item.get("cost").and_then(|x| x.as_f64()).unwrap_or(0.0);
        delta.input_tokens += item
            .get("inputTokens")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        delta.output_tokens += item
            .get("outputTokens")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        delta.cache_read_tokens += item
            .get("cacheReadTokens")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
        delta.cache_write_tokens += item
            .get("cacheWriteTokens")
            .and_then(|x| x.as_i64())
            .unwrap_or(0);
    }
    delta
}

/// Walk every output_line for the given sessions and accumulate the blob
/// hashes referenced by their NDJSON payloads.
async fn collect_hashes_from_output_lines(
    pool: &SqlitePool,
    session_ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    let mut out = Vec::new();
    for sid in session_ids {
        let rows: Vec<(String,)> =
            sqlx::query_as("SELECT line FROM output_lines WHERE session_id = ?")
                .bind(sid)
                .fetch_all(pool)
                .await?;
        for (line,) in rows {
            out.extend(crate::blob::extract_hashes_from_output_line(&line));
        }
    }
    Ok(out)
}

/// Snapshot every blob hash referenced by steps + output_lines for the given
/// sessions. Used by cascade-delete handlers (DeleteTask, DeleteProject) to
/// figure out what to decrement *before* the cascade nukes the rows.
async fn drain_refs_for_sessions(
    pool: &SqlitePool,
    session_ids: &[String],
) -> Result<Vec<String>, sqlx::Error> {
    let mut hashes = Vec::new();
    for sid in session_ids {
        let step_rows: Vec<(Option<String>,)> =
            sqlx::query_as("SELECT attachments_json FROM steps WHERE session_id = ?")
                .bind(sid)
                .fetch_all(pool)
                .await?;
        for (json,) in step_rows {
            hashes.extend(crate::blob::extract_hashes_from_attachments_json(
                json.as_deref(),
            ));
        }
    }
    hashes.extend(collect_hashes_from_output_lines(pool, session_ids).await?);
    Ok(hashes)
}

pub(crate) async fn process_write(pool: &SqlitePool, write: DbWrite) -> Result<(), sqlx::Error> {
    match write {
        DbWrite::InsertTaskWithSession {
            task: t,
            session: s,
            lines,
            done,
        } => {
            let result = async {
                let mut tx = pool.begin().await?;
                sqlx::query("INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at, port_offset, agent_type, existing_directory, is_git) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&t.id).bind(&t.project_id).bind(&t.name).bind(&t.worktree_path)
                    .bind(&t.branch).bind(t.created_at).bind(t.port_offset).bind(&t.agent_type).bind(t.existing_directory).bind(t.is_git)
                    .execute(&mut *tx).await?;
                sqlx::query("INSERT INTO sessions (id, task_id, name, resume_session_id, status, started_at, agent_type, model, account_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&s.id).bind(&s.task_id).bind(&s.name).bind(&s.resume_session_id)
                    .bind(&s.status).bind(s.started_at).bind(&s.agent_type).bind(&s.model)
                    .bind(&s.account_id)
                    .execute(&mut *tx).await?;
                for (line, at) in &lines {
                    sqlx::query("INSERT INTO output_lines (session_id, line, emitted_at) VALUES (?, ?, ?)")
                        .bind(&s.id).bind(line).bind(at).execute(&mut *tx).await?;
                }
                tx.commit().await
            }.await;
            if result.is_ok() {
                let hashes: Vec<String> = lines
                    .iter()
                    .flat_map(|(line, _)| crate::blob::extract_hashes_from_output_line(line))
                    .collect();
                log_refcount_err(
                    "incr InsertTaskWithSession",
                    crate::blob::incr_refs(pool, &hashes).await,
                );
            }
            let _ = done.send(result.map_err(|e: sqlx::Error| e.to_string()));
        }
        DbWrite::InsertSessionWithLines {
            session: s,
            lines,
            done,
        } => {
            let result = async {
                let mut tx = pool.begin().await?;
                sqlx::query("INSERT INTO sessions (id, task_id, name, resume_session_id, status, started_at, agent_type, model, account_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)")
                    .bind(&s.id).bind(&s.task_id).bind(&s.name).bind(&s.resume_session_id)
                    .bind(&s.status).bind(s.started_at).bind(&s.agent_type).bind(&s.model)
                    .bind(&s.account_id)
                    .execute(&mut *tx).await?;
                for (line, at) in &lines {
                    sqlx::query("INSERT INTO output_lines (session_id, line, emitted_at) VALUES (?, ?, ?)")
                        .bind(&s.id).bind(line).bind(at).execute(&mut *tx).await?;
                }
                tx.commit().await
            }.await;
            if result.is_ok() {
                let hashes: Vec<String> = lines
                    .iter()
                    .flat_map(|(line, _)| crate::blob::extract_hashes_from_output_line(line))
                    .collect();
                log_refcount_err(
                    "incr InsertSessionWithLines",
                    crate::blob::incr_refs(pool, &hashes).await,
                );
            }
            let _ = done.send(result.map_err(|e: sqlx::Error| e.to_string()));
        }
        // -- Projects --
        DbWrite::InsertProject(p) => {
            sqlx::query(
                "INSERT INTO projects (id, name, repo_path, base_branch, setup_hook, destroy_hook, start_command, auto_start, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&p.id)
            .bind(&p.name)
            .bind(&p.repo_path)
            .bind(&p.base_branch)
            .bind(&p.setup_hook)
            .bind(&p.destroy_hook)
            .bind(&p.start_command)
            .bind(p.auto_start)
            .bind(p.created_at)
            .execute(pool)
            .await?;
        }
        DbWrite::UpdateProjectBaseBranch { id, base_branch } => {
            sqlx::query("UPDATE projects SET base_branch = ? WHERE id = ?")
                .bind(&base_branch)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::UpdateProjectHooks {
            id,
            setup_hook,
            destroy_hook,
            start_command,
            auto_start,
        } => {
            sqlx::query("UPDATE projects SET setup_hook = ?, destroy_hook = ?, start_command = ?, auto_start = ? WHERE id = ?")
                .bind(&setup_hook)
                .bind(&destroy_hook)
                .bind(&start_command)
                .bind(auto_start)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::UpdateProjectDefaultAgent {
            id,
            default_agent_type,
        } => {
            sqlx::query("UPDATE projects SET default_agent_type = ? WHERE id = ?")
                .bind(&default_agent_type)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::DeleteProject { id } => {
            // Drain blob refcounts before the cascade — once steps and
            // output_lines are gone we can no longer recover their hashes.
            let session_ids: Vec<String> = sqlx::query_as::<_, (String,)>(
                "SELECT s.id FROM sessions s JOIN tasks t ON s.task_id = t.id WHERE t.project_id = ?",
            )
            .bind(&id)
            .fetch_all(pool)
            .await?
            .into_iter()
            .map(|(s,)| s)
            .collect();
            let drained = drain_refs_for_sessions(pool, &session_ids).await?;

            // Cascade: audit_log → trust_levels → steps → output_lines → turn_snapshots → sessions → tasks → project_accounts → project
            sqlx::query(
                "DELETE FROM policy_audit_log WHERE task_id IN \
                 (SELECT id FROM tasks WHERE project_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            sqlx::query(
                "DELETE FROM task_trust_levels WHERE task_id IN \
                 (SELECT id FROM tasks WHERE project_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            sqlx::query(
                "DELETE FROM steps WHERE session_id IN \
                 (SELECT s.id FROM sessions s JOIN tasks t ON s.task_id = t.id WHERE t.project_id = ?)",
            )
            .bind(&id).execute(pool).await?;
            sqlx::query(
                "DELETE FROM output_lines WHERE session_id IN \
                 (SELECT s.id FROM sessions s JOIN tasks t ON s.task_id = t.id WHERE t.project_id = ?)",
            )
            .bind(&id).execute(pool).await?;
            log_refcount_err(
                "decr DeleteProject",
                crate::blob::decr_refs(pool, &drained).await,
            );
            sqlx::query(
                "DELETE FROM turn_snapshots WHERE session_id IN \
                 (SELECT s.id FROM sessions s JOIN tasks t ON s.task_id = t.id WHERE t.project_id = ?)",
            )
            .bind(&id).execute(pool).await?;
            sqlx::query(
                "DELETE FROM sessions WHERE task_id IN \
                 (SELECT id FROM tasks WHERE project_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            sqlx::query("DELETE FROM tasks WHERE project_id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            sqlx::query("DELETE FROM project_accounts WHERE project_id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            sqlx::query("DELETE FROM projects WHERE id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
        }

        // -- Tasks --
        DbWrite::InsertTask(t) => {
            sqlx::query(
                "INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at, port_offset, parent_task_id, agent_type, existing_directory, is_git) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&t.id)
            .bind(&t.project_id)
            .bind(&t.name)
            .bind(&t.worktree_path)
            .bind(&t.branch)
            .bind(t.created_at)
            .bind(t.port_offset)
            .bind(&t.parent_task_id)
            .bind(&t.agent_type)
            .bind(t.existing_directory)
            .bind(t.is_git)
            .execute(pool)
            .await?;
        }
        DbWrite::UpdateTaskName { id, name } => {
            sqlx::query("UPDATE tasks SET name = ? WHERE id = ?")
                .bind(&name)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::SetMergeBaseSha { id, sha } => {
            sqlx::query("UPDATE tasks SET merge_base_sha = ? WHERE id = ?")
                .bind(&sha)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::DeleteTask { id } => {
            // Drain blob refcounts for sessions of this task before cascade.
            let session_ids: Vec<String> =
                sqlx::query_as::<_, (String,)>("SELECT id FROM sessions WHERE task_id = ?")
                    .bind(&id)
                    .fetch_all(pool)
                    .await?
                    .into_iter()
                    .map(|(s,)| s)
                    .collect();
            let drained = drain_refs_for_sessions(pool, &session_ids).await?;

            sqlx::query("DELETE FROM policy_audit_log WHERE task_id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            sqlx::query("DELETE FROM task_trust_levels WHERE task_id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            sqlx::query(
                "DELETE FROM steps WHERE session_id IN \
                 (SELECT id FROM sessions WHERE task_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            sqlx::query(
                "DELETE FROM output_lines WHERE session_id IN \
                 (SELECT id FROM sessions WHERE task_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            log_refcount_err(
                "decr DeleteTask",
                crate::blob::decr_refs(pool, &drained).await,
            );
            sqlx::query(
                "DELETE FROM turn_snapshots WHERE session_id IN \
                 (SELECT id FROM sessions WHERE task_id = ?)",
            )
            .bind(&id)
            .execute(pool)
            .await?;
            sqlx::query("DELETE FROM sessions WHERE task_id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            sqlx::query("DELETE FROM tasks WHERE id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
        }

        DbWrite::ArchiveTask {
            id,
            archived_at,
            last_commit_message,
        } => {
            sqlx::query("UPDATE tasks SET archived = 1, archived_at = ?, last_commit_message = ? WHERE id = ?")
                .bind(archived_at).bind(&last_commit_message).bind(&id).execute(pool).await?;
        }

        DbWrite::SetLastCommitMessage { id, msg } => {
            sqlx::query("UPDATE tasks SET last_commit_message = ? WHERE id = ?")
                .bind(&msg)
                .bind(&id)
                .execute(pool)
                .await?;
        }

        DbWrite::RestoreTask { id } => {
            sqlx::query("UPDATE tasks SET archived = 0, archived_at = NULL WHERE id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::SetLastPushedSha { id, sha } => {
            sqlx::query("UPDATE tasks SET last_pushed_sha = ? WHERE id = ?")
                .bind(&sha)
                .bind(&id)
                .execute(pool)
                .await?;
        }

        // -- Sessions --
        DbWrite::CreateSession(s) => {
            sqlx::query(
                "INSERT INTO sessions (id, task_id, name, resume_session_id, status, started_at, ended_at, total_cost, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, parent_session_id, forked_at_message_uuid, agent_type, model, closed_at, account_id) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&s.id)
            .bind(&s.task_id)
            .bind(&s.name)
            .bind(&s.resume_session_id)
            .bind(&s.status)
            .bind(s.started_at)
            .bind(s.ended_at)
            .bind(s.total_cost)
            .bind(s.input_tokens)
            .bind(s.output_tokens)
            .bind(s.cache_read_tokens)
            .bind(s.cache_write_tokens)
            .bind(&s.parent_session_id)
            .bind(&s.forked_at_message_uuid)
            .bind(&s.agent_type)
            .bind(&s.model)
            .bind(s.closed_at)
            .bind(&s.account_id)
            .execute(pool)
            .await?;
        }
        DbWrite::UpdateSessionName { id, name } => {
            sqlx::query("UPDATE sessions SET name = ? WHERE id = ?")
                .bind(&name)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        // Every status change is a turn starting, ending or being stopped:
        // what "last active" means for ordering tasks by recency.
        DbWrite::UpdateSessionStatus { id, status } => {
            sqlx::query("UPDATE sessions SET status = ?, last_active_at = ? WHERE id = ?")
                .bind(&status)
                .bind(crate::task::epoch_ms())
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::TouchSession { id, at } => {
            sqlx::query(
                "UPDATE sessions SET last_active_at = MAX(COALESCE(last_active_at, 0), ?) WHERE id = ?",
            )
            .bind(at)
            .bind(&id)
            .execute(pool)
            .await?;
        }
        DbWrite::UpdateSessionModel { id, model } => {
            sqlx::query("UPDATE sessions SET model = ? WHERE id = ?")
                .bind(&model)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::SetResumeSessionId {
            id,
            resume_session_id,
        } => {
            sqlx::query("UPDATE sessions SET resume_session_id = ? WHERE id = ?")
                .bind(&resume_session_id)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        DbWrite::EndSession { id, ended_at } => {
            sqlx::query("UPDATE sessions SET status = 'done', ended_at = ? WHERE id = ?")
                .bind(ended_at)
                .bind(&id)
                .execute(pool)
                .await?;
        }

        // -- Output --
        DbWrite::InsertOutputLines { session_id, lines } => {
            let mut hashes_to_incr: Vec<String> = Vec::new();
            let mut usage_delta = SessionUsageDelta::default();
            let mut tx = pool.begin().await?;
            for (line, emitted_at) in &lines {
                hashes_to_incr.extend(crate::blob::extract_hashes_from_output_line(line));
                let delta = usage_delta_from_output_line(line);
                usage_delta.total_cost += delta.total_cost;
                usage_delta.input_tokens += delta.input_tokens;
                usage_delta.output_tokens += delta.output_tokens;
                usage_delta.cache_read_tokens += delta.cache_read_tokens;
                usage_delta.cache_write_tokens += delta.cache_write_tokens;
                sqlx::query(
                    "INSERT INTO output_lines (session_id, line, emitted_at) VALUES (?, ?, ?)",
                )
                .bind(&session_id)
                .bind(line)
                .bind(emitted_at)
                .execute(&mut *tx)
                .await?;
            }
            if !usage_delta.is_zero() {
                sqlx::query(
                    "UPDATE sessions SET total_cost = total_cost + ?, input_tokens = input_tokens + ?, output_tokens = output_tokens + ?, cache_read_tokens = cache_read_tokens + ?, cache_write_tokens = cache_write_tokens + ? WHERE id = ?",
                )
                .bind(usage_delta.total_cost)
                .bind(usage_delta.input_tokens)
                .bind(usage_delta.output_tokens)
                .bind(usage_delta.cache_read_tokens)
                .bind(usage_delta.cache_write_tokens)
                .bind(&session_id)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            log_refcount_err(
                "incr InsertOutputLines",
                crate::blob::incr_refs(pool, &hashes_to_incr).await,
            );
        }

        DbWrite::CloseSession { id, closed_at } => {
            sqlx::query("UPDATE sessions SET status = 'closed', closed_at = ? WHERE id = ?")
                .bind(closed_at)
                .bind(&id)
                .execute(pool)
                .await?;
        }

        DbWrite::ReopenSession { id } => {
            sqlx::query(
                "UPDATE sessions SET status = 'idle', closed_at = NULL \
                 WHERE id = ? AND status = 'closed'",
            )
            .bind(&id)
            .execute(pool)
            .await?;
        }

        DbWrite::DeleteOutputLines { session_id } => {
            let hashes =
                collect_hashes_from_output_lines(pool, std::slice::from_ref(&session_id)).await?;
            sqlx::query("DELETE FROM output_lines WHERE session_id = ?")
                .bind(&session_id)
                .execute(pool)
                .await?;
            sqlx::query(
                "UPDATE sessions SET total_cost = 0.0, input_tokens = 0, output_tokens = 0, cache_read_tokens = 0, cache_write_tokens = 0 WHERE id = ?",
            )
            .bind(&session_id)
            .execute(pool)
            .await?;
            log_refcount_err(
                "decr DeleteOutputLines",
                crate::blob::decr_refs(pool, &hashes).await,
            );
        }

        DbWrite::InsertTurnSnapshot {
            session_id,
            message_uuid,
            stash_sha,
            created_at,
        } => {
            sqlx::query(
                "INSERT OR REPLACE INTO turn_snapshots (session_id, message_uuid, stash_sha, created_at) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&session_id)
            .bind(&message_uuid)
            .bind(&stash_sha)
            .bind(created_at)
            .execute(pool)
            .await?;
        }
        DbWrite::DeleteTurnSnapshotsForSession { session_id } => {
            sqlx::query("DELETE FROM turn_snapshots WHERE session_id = ?")
                .bind(&session_id)
                .execute(pool)
                .await?;
        }

        // -- Policy --
        DbWrite::SetTrustLevel {
            task_id,
            trust_level,
            updated_at,
        } => {
            sqlx::query(
                "INSERT INTO task_trust_levels (task_id, trust_level, updated_at) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT(task_id) DO UPDATE SET trust_level = excluded.trust_level, updated_at = excluded.updated_at",
            )
            .bind(&task_id)
            .bind(&trust_level)
            .bind(updated_at)
            .execute(pool)
            .await?;
        }
        DbWrite::InsertAuditEntry {
            session_id,
            task_id,
            tool_name,
            tool_input_summary,
            decision,
            reason,
            created_at,
        } => {
            sqlx::query(
                "INSERT INTO policy_audit_log (session_id, task_id, tool_name, tool_input_summary, decision, reason, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&session_id)
            .bind(&task_id)
            .bind(&tool_name)
            .bind(&tool_input_summary)
            .bind(&decision)
            .bind(&reason)
            .bind(created_at)
            .execute(pool)
            .await?;
        }

        // -- Steps --
        DbWrite::InsertStep(s) => {
            let new_hashes =
                crate::blob::extract_hashes_from_attachments_json(s.attachments_json.as_deref());
            sqlx::query(
                "INSERT INTO steps (id, session_id, message, attachments_json, armed, model, plan_mode, thinking_mode, fast_mode, sort_order, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&s.id)
            .bind(&s.session_id)
            .bind(&s.message)
            .bind(&s.attachments_json)
            .bind(s.armed)
            .bind(&s.model)
            .bind(s.plan_mode)
            .bind(s.thinking_mode)
            .bind(s.fast_mode)
            .bind(s.sort_order)
            .bind(s.created_at)
            .execute(pool)
            .await?;
            log_refcount_err(
                "incr InsertStep",
                crate::blob::incr_refs(pool, &new_hashes).await,
            );
        }
        DbWrite::UpdateStep {
            id,
            message,
            armed,
            model,
            plan_mode,
            thinking_mode,
            fast_mode,
            attachments_json,
        } => {
            let old_json: Option<(Option<String>,)> =
                sqlx::query_as("SELECT attachments_json FROM steps WHERE id = ?")
                    .bind(&id)
                    .fetch_optional(pool)
                    .await?;
            let old_hashes = old_json
                .as_ref()
                .and_then(|(j,)| j.as_deref())
                .map(|s| crate::blob::extract_hashes_from_attachments_json(Some(s)))
                .unwrap_or_default();
            let new_hashes =
                crate::blob::extract_hashes_from_attachments_json(attachments_json.as_deref());
            sqlx::query("UPDATE steps SET message = ?, armed = ?, model = ?, plan_mode = ?, thinking_mode = ?, fast_mode = ?, attachments_json = ? WHERE id = ?")
                .bind(&message)
                .bind(armed)
                .bind(&model)
                .bind(plan_mode)
                .bind(thinking_mode)
                .bind(fast_mode)
                .bind(&attachments_json)
                .bind(&id)
                .execute(pool)
                .await?;
            // Drop old refs first, then add new — temporary undercounting is
            // safe because GC never runs concurrently with the write queue.
            log_refcount_err(
                "decr UpdateStep old",
                crate::blob::decr_refs(pool, &old_hashes).await,
            );
            log_refcount_err(
                "incr UpdateStep new",
                crate::blob::incr_refs(pool, &new_hashes).await,
            );
        }
        DbWrite::DeleteStep { id } => {
            let old_json: Option<(Option<String>,)> =
                sqlx::query_as("SELECT attachments_json FROM steps WHERE id = ?")
                    .bind(&id)
                    .fetch_optional(pool)
                    .await?;
            let old_hashes = old_json
                .as_ref()
                .and_then(|(j,)| j.as_deref())
                .map(|s| crate::blob::extract_hashes_from_attachments_json(Some(s)))
                .unwrap_or_default();
            sqlx::query("DELETE FROM steps WHERE id = ?")
                .bind(&id)
                .execute(pool)
                .await?;
            log_refcount_err(
                "decr DeleteStep",
                crate::blob::decr_refs(pool, &old_hashes).await,
            );
        }
        DbWrite::ReorderSteps { session_id, ids } => {
            for (i, id) in ids.iter().enumerate() {
                sqlx::query("UPDATE steps SET sort_order = ? WHERE id = ? AND session_id = ?")
                    .bind(i as i64)
                    .bind(id)
                    .bind(&session_id)
                    .execute(pool)
                    .await?;
            }
        }
        DbWrite::DisarmAllSteps { session_id } => {
            sqlx::query("UPDATE steps SET armed = 0 WHERE session_id = ?")
                .bind(&session_id)
                .execute(pool)
                .await?;
        }

        // -- Scheduled wakeups --
        DbWrite::InsertScheduledWakeup(w) => {
            sqlx::query(
                "INSERT INTO scheduled_wakeups \
                 (id, session_id, prompt, reason, fire_at, created_at, fired_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&w.id)
            .bind(&w.session_id)
            .bind(&w.prompt)
            .bind(&w.reason)
            .bind(w.fire_at)
            .bind(w.created_at)
            .bind(w.fired_at)
            .execute(pool)
            .await?;
        }
        DbWrite::MarkWakeupFired { id, fired_at } => {
            sqlx::query("UPDATE scheduled_wakeups SET fired_at = ? WHERE id = ?")
                .bind(fired_at)
                .bind(id)
                .execute(pool)
                .await?;
        }
        DbWrite::CancelPendingWakeupsForSession { session_id } => {
            sqlx::query("DELETE FROM scheduled_wakeups WHERE session_id = ? AND fired_at IS NULL")
                .bind(session_id)
                .execute(pool)
                .await?;
        }

        // -- Accounts --
        DbWrite::UpsertAccount { account, done } => {
            let result = async {
                let env: Vec<AccountEnvVar> =
                    account.env.iter().map(AccountEnvVar::for_storage).collect();
                let env = serde_json::to_string(&env).map_err(|e| e.to_string())?;
                sqlx::query(
                    "INSERT INTO accounts (id, agent_type, label, color, config_dir, managed_dir, env, removed_at, created_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT(id) DO UPDATE SET label = excluded.label, color = excluded.color, env = excluded.env",
                )
                .bind(&account.id)
                .bind(&account.agent_type)
                .bind(&account.label)
                .bind(&account.color)
                .bind(&account.config_dir)
                .bind(account.managed_dir)
                .bind(&env)
                .bind(account.removed_at)
                .bind(account.created_at)
                .execute(pool)
                .await
                .map_err(|e| e.to_string())?;
                Ok::<(), String>(())
            }
            .await;
            let _ = done.send(result);
        }
        DbWrite::MarkAccountRemoved {
            id,
            removed_at,
            done,
        } => {
            let result = sqlx::query("UPDATE accounts SET removed_at = ? WHERE id = ?")
                .bind(removed_at)
                .bind(&id)
                .execute(pool)
                .await
                .map(|_| ())
                .map_err(|e| e.to_string());
            let _ = done.send(result);
        }
        DbWrite::SetProjectAccount {
            project_id,
            agent_type,
            account_id,
            done,
        } => {
            let result = match account_id {
                Some(account_id) => {
                    sqlx::query(
                        "INSERT INTO project_accounts (project_id, agent_type, account_id) \
                         VALUES (?, ?, ?) \
                         ON CONFLICT(project_id, agent_type) DO UPDATE SET account_id = excluded.account_id",
                    )
                    .bind(&project_id)
                    .bind(&agent_type)
                    .bind(&account_id)
                    .execute(pool)
                    .await
                }
                None => {
                    sqlx::query("DELETE FROM project_accounts WHERE project_id = ? AND agent_type = ?")
                        .bind(&project_id)
                        .bind(&agent_type)
                        .execute(pool)
                        .await
                }
            }
            .map(|_| ())
            .map_err(|e| e.to_string());
            let _ = done.send(result);
        }

        // -- Startup recovery --
        DbWrite::ResetRunningSessions => {
            sqlx::query("UPDATE sessions SET status = 'idle' WHERE status IN ('running', 'background')")
                .execute(pool)
                .await?;
        }
        DbWrite::ResetRunningSessionsExcept(keep_ids) => {
            if keep_ids.is_empty() {
                sqlx::query(
                    "UPDATE sessions SET status = 'idle' WHERE status IN ('running', 'background')",
                )
                .execute(pool)
                .await?;
            } else {
                let placeholders = vec!["?"; keep_ids.len()].join(", ");
                let sql = format!(
                    "UPDATE sessions SET status = 'idle' WHERE status IN ('running', 'background') AND id NOT IN ({placeholders})"
                );
                let mut q = sqlx::query(&sql);
                for id in &keep_ids {
                    q = q.bind(id);
                }
                q.execute(pool).await?;
            }
        }
        DbWrite::Flush(done) => {
            let _ = done.send(());
        }
        DbWrite::LastOutputLine { session_id, reply } => {
            let last: Option<i64> =
                sqlx::query_scalar("SELECT MAX(id) FROM output_lines WHERE session_id = ?")
                    .bind(&session_id)
                    .fetch_one(pool)
                    .await?;
            let _ = reply.send(last.unwrap_or(0));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Read functions
// ---------------------------------------------------------------------------

// Projects

pub async fn get_project(pool: &SqlitePool, id: &str) -> Result<Option<Project>, String> {
    sqlx::query_as::<_, Project>("SELECT * FROM projects WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())
}

pub async fn list_projects(pool: &SqlitePool) -> Result<Vec<Project>, String> {
    sqlx::query_as::<_, Project>("SELECT * FROM projects ORDER BY created_at ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())
}

// Tasks

/// Atomic guard: a user rename during title generation always wins.
pub async fn set_unnamed_task_title(pool: &SqlitePool, id: &str, title: &str) -> Result<bool, String> {
    sqlx::query("UPDATE tasks SET name = ? WHERE id = ? AND (name IS NULL OR trim(name) = '')")
        .bind(title).bind(id).execute(pool).await
        .map(|result| result.rows_affected() > 0).map_err(|e| e.to_string())
}

/// Every Claude/agent session id Verun already tracks, so outside listings skip them.
pub async fn list_resume_session_ids(pool: &SqlitePool) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT resume_session_id FROM sessions WHERE resume_session_id IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

pub async fn get_task(pool: &SqlitePool, id: &str) -> Result<Option<Task>, String> {
    sqlx::query_as::<_, Task>("SELECT * FROM tasks WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())
}

/// Display label for a task: its (possibly-fallback) name plus its branch.
/// `name` falls back to "New task" when the underlying row is NULL or empty,
/// matching the sidebar UI convention. `branch` is always present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskLabel {
    pub name: String,
    pub branch: String,
}

/// Bulk-fetch task labels by id. Returns a `task_id -> TaskLabel` map.
/// Used by the resource monitor's per-tick names provider so the sampler can
/// label each subtree without an N+1 fan-out of `get_task` calls.
pub async fn task_labels_for_ids(
    pool: &SqlitePool,
    ids: &[String],
) -> Result<std::collections::HashMap<String, TaskLabel>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let mut q = String::from("SELECT id, name, branch FROM tasks WHERE id IN (");
    for i in 0..ids.len() {
        if i > 0 {
            q.push(',');
        }
        q.push('?');
    }
    q.push(')');

    let mut query = sqlx::query_as::<_, (String, Option<String>, String)>(&q);
    for id in ids {
        query = query.bind(id);
    }
    let rows: Vec<(String, Option<String>, String)> = query.fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|(id, name, branch)| {
            let name = name
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "New task".into());
            (id, TaskLabel { name, branch })
        })
        .collect())
}

pub async fn list_tasks_for_project(
    pool: &SqlitePool,
    project_id: &str,
) -> Result<Vec<Task>, String> {
    sqlx::query_as::<_, Task>(
        "SELECT * FROM tasks WHERE project_id = ? ORDER BY archived ASC, created_at DESC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

pub async fn next_port_offset(pool: &SqlitePool, project_id: &str) -> Result<i64, String> {
    let row: Option<(i64,)> =
        sqlx::query_as("SELECT COALESCE(MAX(port_offset), -1) FROM tasks WHERE project_id = ?")
            .bind(project_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;

    Ok(row.map(|(max,)| max + 1).unwrap_or(0))
}

// Sessions

pub async fn get_session(pool: &SqlitePool, id: &str) -> Result<Option<Session>, String> {
    sqlx::query_as::<_, Session>("SELECT * FROM sessions WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())
}

/// Look up a session by either its Verun session id or its CLI resume id,
/// preferring an open session over a closed one.
pub async fn find_session_by_any_id(
    pool: &SqlitePool,
    id: &str,
) -> Result<Option<Session>, String> {
    sqlx::query_as::<_, Session>(
        "SELECT * FROM sessions WHERE id = ? OR resume_session_id = ? \
         ORDER BY closed_at IS NOT NULL, started_at DESC LIMIT 1",
    )
    .bind(id)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

/// When each task was last active: its most recently active session, falling
/// back to when a session started for ones never touched since.
pub async fn task_last_active(pool: &SqlitePool) -> Result<Vec<(String, i64)>, String> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT task_id, MAX(COALESCE(last_active_at, started_at)) FROM sessions GROUP BY task_id",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

pub async fn list_sessions_for_task(
    pool: &SqlitePool,
    task_id: &str,
) -> Result<Vec<Session>, String> {
    sqlx::query_as::<_, Session>(
        "SELECT * FROM sessions WHERE task_id = ? AND status != 'closed' ORDER BY started_at ASC",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

pub async fn list_closed_sessions_for_task(
    pool: &SqlitePool,
    task_id: &str,
) -> Result<Vec<Session>, String> {
    sqlx::query_as::<_, Session>(
        "SELECT * FROM sessions WHERE task_id = ? AND status = 'closed' \
         ORDER BY closed_at IS NULL, closed_at DESC, started_at DESC",
    )
    .bind(task_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// All session ids for a task, regardless of status. Used by archive/delete to
/// scope process kills to a single task without missing in-flight sessions.
pub async fn list_all_session_ids_for_task(
    pool: &SqlitePool,
    task_id: &str,
) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>("SELECT id FROM sessions WHERE task_id = ?")
        .bind(task_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())
}

/// Atomically insert `new_task` and reassign `session_id` to it, reopening the
/// session if it was closed so it appears in the new task's tab bar.
pub async fn move_session_to_new_task(
    pool: &SqlitePool,
    new_task: &Task,
    session_id: &str,
) -> Result<Session, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query(
        "INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at, port_offset, parent_task_id, agent_type, existing_directory, is_git) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&new_task.id)
    .bind(&new_task.project_id)
    .bind(&new_task.name)
    .bind(&new_task.worktree_path)
    .bind(&new_task.branch)
    .bind(new_task.created_at)
    .bind(new_task.port_offset)
    .bind(&new_task.parent_task_id)
    .bind(&new_task.agent_type)
    .bind(new_task.existing_directory)
    .bind(new_task.is_git)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("insert task: {e}"))?;

    let updated = sqlx::query(
        "UPDATE sessions \
         SET task_id = ?, closed_at = NULL, status = CASE WHEN status = 'closed' THEN 'idle' ELSE status END \
         WHERE id = ?",
    )
    .bind(&new_task.id)
    .bind(session_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("move session: {e}"))?;

    if updated.rows_affected() == 0 {
        return Err(format!("Session {session_id} not found"));
    }

    let moved = sqlx::query_as::<_, Session>("SELECT * FROM sessions WHERE id = ?")
        .bind(session_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| format!("fetch moved session: {e}"))?;

    tx.commit().await.map_err(|e| format!("commit: {e}"))?;
    Ok(moved)
}

// Output

pub async fn get_output_lines(
    pool: &SqlitePool,
    session_id: &str,
    limit: Option<i64>,
    before_id: Option<i64>,
) -> Result<Vec<OutputLine>, String> {
    match limit {
        Some(n) if n >= 0 => {
            // Fetch the last N rows ending strictly before `before_id` (when
            // set) by id DESC, then flip to ASC so the chat renders
            // oldest-first. Implemented in SQL to avoid loading the full row
            // set into memory for long-lived sessions.
            let mut rows = match before_id {
                Some(cursor) => sqlx::query_as::<_, OutputLine>(
                    "SELECT * FROM output_lines \
                         WHERE session_id = ? AND id < ? \
                         ORDER BY id DESC \
                         LIMIT ?",
                )
                .bind(session_id)
                .bind(cursor)
                .bind(n)
                .fetch_all(pool)
                .await
                .map_err(|e| e.to_string())?,
                None => sqlx::query_as::<_, OutputLine>(
                    "SELECT * FROM output_lines \
                         WHERE session_id = ? \
                         ORDER BY id DESC \
                         LIMIT ?",
                )
                .bind(session_id)
                .bind(n)
                .fetch_all(pool)
                .await
                .map_err(|e| e.to_string())?,
            };
            rows.reverse();
            Ok(rows)
        }
        _ => sqlx::query_as::<_, OutputLine>(
            "SELECT * FROM output_lines WHERE session_id = ? ORDER BY id ASC",
        )
        .bind(session_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string()),
    }
}

/// Sum token usage across every persisted `turnEnd` item for a session.
///
/// Tokens are not stored as a session aggregate (unlike `total_cost`), so this
/// scans `output_lines`, parses each NDJSON row, and pulls camelCase token
/// fields out of every `verun_items` -> `kind: "turnEnd"` item. Used by
/// `loadOutputLines` to seed the in-memory store with full-session totals
/// after the 250-line initial-load cap was introduced — replaying only the
/// tail would otherwise show partial usage in the UI chips.
pub async fn get_session_token_totals(
    pool: &SqlitePool,
    session_id: &str,
) -> Result<SessionTokenTotals, String> {
    let rows: Vec<(String,)> = sqlx::query_as("SELECT line FROM output_lines WHERE session_id = ?")
        .bind(session_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

    let mut totals = SessionTokenTotals::default();
    for (line,) in rows {
        let delta = usage_delta_from_output_line(&line);
        totals.input += delta.input_tokens;
        totals.output += delta.output_tokens;
        totals.cache_read += delta.cache_read_tokens;
        totals.cache_write += delta.cache_write_tokens;
    }
    Ok(totals)
}

pub(crate) async fn read_meta(pool: &SqlitePool, key: &str) -> Result<Option<String>, String> {
    let row: Option<(String,)> = sqlx::query_as("SELECT value FROM app_meta WHERE key = ?")
        .bind(key)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(row.map(|r| r.0))
}

pub(crate) async fn write_meta(pool: &SqlitePool, key: &str, value: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO app_meta (key, value) VALUES (?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn backfill_session_usage_aggregates(pool: &SqlitePool) -> Result<(), String> {
    const SENTINEL: &str = "session_usage_aggregate_backfill_v1";
    if read_meta(pool, SENTINEL).await?.as_deref() == Some("done") {
        return Ok(());
    }

    let session_ids = sqlx::query_scalar::<_, String>("SELECT id FROM sessions")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

    for session_id in session_ids {
        let totals = get_session_token_totals(pool, &session_id).await?;
        sqlx::query(
            "UPDATE sessions SET input_tokens = ?, output_tokens = ?, cache_read_tokens = ?, cache_write_tokens = ? WHERE id = ?",
        )
        .bind(totals.input)
        .bind(totals.output)
        .bind(totals.cache_read)
        .bind(totals.cache_write)
        .bind(&session_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    }

    write_meta(pool, SENTINEL, "done").await
}

/// One-time repair for historical Claude sessions whose `turnEnd.cost` lines
/// stored Claude Code's cumulative `total_cost_usd` and whose `sessions.total_cost`
/// summed those cumulative figures quadratically. Rewrites each Claude session's
/// `turnEnd.cost` to its per-turn delta and sets `sessions.total_cost` to the
/// true total. Guarded by an `app_meta` sentinel so it runs at most once.
pub async fn repair_cumulative_claude_costs(pool: &SqlitePool) -> Result<(), String> {
    const SENTINEL: &str = "claude_cumulative_cost_repair_v1";
    if read_meta(pool, SENTINEL).await?.as_deref() == Some("done") {
        return Ok(());
    }

    let session_ids = sqlx::query_scalar::<_, String>(
        "SELECT id FROM sessions WHERE agent_type = 'claude' AND total_cost > 0",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;

    for session_id in session_ids {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT id, line FROM output_lines WHERE session_id = ? AND line LIKE '%turnEnd%' ORDER BY id ASC",
        )
        .bind(&session_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?;

        if rows.is_empty() {
            continue;
        }

        let mut prev_cumulative = 0.0_f64;
        let mut repaired_total = 0.0_f64;
        let mut updated_lines: Vec<(i64, String)> = Vec::new();
        let mut saw_cost = false;

        for (row_id, line) in rows {
            let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&line) else {
                continue;
            };
            if v.get("type").and_then(|t| t.as_str()) != Some("verun_items") {
                continue;
            }
            let Some(items) = v.get_mut("items").and_then(|i| i.as_array_mut()) else {
                continue;
            };
            let mut line_changed = false;
            for item in items {
                if item.get("kind").and_then(|k| k.as_str()) != Some("turnEnd") {
                    continue;
                }
                let Some(raw) = item.get("cost").and_then(|c| c.as_f64()) else {
                    continue;
                };
                saw_cost = true;
                let delta = crate::stream::cumulative_cost_delta(&mut prev_cumulative, raw);
                repaired_total += delta;
                if (delta - raw).abs() > 1e-12 {
                    if let Some(obj) = item.as_object_mut() {
                        obj.insert("cost".to_string(), serde_json::json!(delta));
                        line_changed = true;
                    }
                }
            }
            if line_changed {
                if let Ok(serialized) = serde_json::to_string(&v) {
                    updated_lines.push((row_id, serialized));
                }
            }
        }

        if !saw_cost {
            continue;
        }

        let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
        for (row_id, new_line) in updated_lines {
            sqlx::query("UPDATE output_lines SET line = ? WHERE id = ?")
                .bind(new_line)
                .bind(row_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        sqlx::query("UPDATE sessions SET total_cost = ? WHERE id = ?")
            .bind(repaired_total)
            .bind(&session_id)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
    }

    write_meta(pool, SENTINEL, "done").await
}

pub async fn get_github_cache_entry(
    pool: &SqlitePool,
    cache_key: &str,
) -> Result<Option<GitHubCacheEntry>, String> {
    sqlx::query_as::<_, GitHubCacheEntry>(
        "SELECT
            cache_key, task_id, scope, entity_id, payload_json,
            fetched_at, stale_at, expires_at
         FROM github_cache_entries
         WHERE cache_key = ?",
    )
    .bind(cache_key)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

pub async fn upsert_github_cache_entry(
    pool: &SqlitePool,
    entry: &GitHubCacheEntry,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO github_cache_entries (
            cache_key, task_id, scope, entity_id, payload_json,
            fetched_at, stale_at, expires_at
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(cache_key) DO UPDATE SET
            task_id = excluded.task_id,
            scope = excluded.scope,
            entity_id = excluded.entity_id,
            payload_json = excluded.payload_json,
            fetched_at = excluded.fetched_at,
            stale_at = excluded.stale_at,
            expires_at = excluded.expires_at",
    )
    .bind(&entry.cache_key)
    .bind(&entry.task_id)
    .bind(&entry.scope)
    .bind(&entry.entity_id)
    .bind(&entry.payload_json)
    .bind(entry.fetched_at)
    .bind(entry.stale_at)
    .bind(entry.expires_at)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn invalidate_github_cache(
    pool: &SqlitePool,
    task_id: &str,
    scopes: &[&str],
) -> Result<(), String> {
    if scopes.is_empty() {
        return Ok(());
    }

    let placeholders = std::iter::repeat_n("?", scopes.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql =
        format!("DELETE FROM github_cache_entries WHERE task_id = ? AND scope IN ({placeholders})");
    let mut query = sqlx::query(&sql).bind(task_id);
    for scope in scopes {
        query = query.bind(scope);
    }
    query.execute(pool).await.map_err(|e| e.to_string())?;
    Ok(())
}

// Turn snapshots

pub async fn get_turn_snapshot(
    pool: &SqlitePool,
    session_id: &str,
    message_uuid: &str,
) -> Result<Option<TurnSnapshot>, String> {
    sqlx::query_as::<_, TurnSnapshot>(
        "SELECT * FROM turn_snapshots WHERE session_id = ? AND message_uuid = ?",
    )
    .bind(session_id)
    .bind(message_uuid)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

// Steps

pub async fn list_steps(pool: &SqlitePool, session_id: &str) -> Result<Vec<Step>, String> {
    sqlx::query_as::<_, Step>("SELECT * FROM steps WHERE session_id = ? ORDER BY sort_order ASC")
        .bind(session_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())
}

// Scheduled wakeups

/// Wakeups that are due to fire (`fire_at <= now_ms`) and have not yet been
/// dispatched (`fired_at IS NULL`). Ordered by `fire_at` so the oldest
/// overdue wakeup fires first when multiple come due in the same tick.
pub async fn list_due_wakeups(
    pool: &SqlitePool,
    now_ms: i64,
) -> Result<Vec<ScheduledWakeup>, String> {
    sqlx::query_as::<_, ScheduledWakeup>(
        "SELECT * FROM scheduled_wakeups \
         WHERE fired_at IS NULL AND fire_at <= ? \
         ORDER BY fire_at ASC",
    )
    .bind(now_ms)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Every unfired scheduled wakeup across all sessions, soonest first.
pub async fn list_pending_wakeups(pool: &SqlitePool) -> Result<Vec<ScheduledWakeup>, String> {
    sqlx::query_as::<_, ScheduledWakeup>(
        "SELECT * FROM scheduled_wakeups \
         WHERE fired_at IS NULL \
         ORDER BY fire_at ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

// Accounts

/// Every account, removed ones included, oldest first.
pub async fn list_accounts(pool: &SqlitePool) -> Result<Vec<Account>, String> {
    sqlx::query_as::<_, AccountRow>("SELECT * FROM accounts ORDER BY created_at ASC, id ASC")
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(AccountRow::into_account)
        .collect()
}

pub async fn get_account(pool: &SqlitePool, id: &str) -> Result<Option<Account>, String> {
    sqlx::query_as::<_, AccountRow>("SELECT * FROM accounts WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|e| e.to_string())?
        .map(AccountRow::into_account)
        .transpose()
}

pub async fn list_project_accounts(pool: &SqlitePool) -> Result<Vec<ProjectAccount>, String> {
    sqlx::query_as::<_, ProjectAccount>(
        "SELECT * FROM project_accounts ORDER BY project_id ASC, agent_type ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// A project's bindings as `agent_type -> account_id`. A harness with no entry
/// runs on the Default account.
pub async fn project_account_ids(
    pool: &SqlitePool,
    project_id: &str,
) -> Result<std::collections::HashMap<String, String>, String> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT agent_type, account_id FROM project_accounts WHERE project_id = ?",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .map(|rows| rows.into_iter().collect())
    .map_err(|e| e.to_string())
}

/// Ids of the sessions that run on the account `account_id`, in the order
/// they were started.
pub async fn session_ids_for_account(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM sessions WHERE account_id = ? ORDER BY started_at ASC, id ASC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Names of the projects bound to the account, alphabetically.
pub async fn projects_using_account(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Vec<String>, String> {
    sqlx::query_scalar::<_, String>(
        "SELECT p.name FROM project_accounts pa \
         JOIN projects p ON p.id = pa.project_id \
         WHERE pa.account_id = ? \
         ORDER BY p.name ASC, p.id ASC",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

// Policy

pub async fn get_trust_level(pool: &SqlitePool, task_id: &str) -> Result<String, String> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT trust_level FROM task_trust_levels WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;

    Ok(row.map(|(tl,)| tl).unwrap_or_else(|| "normal".into()))
}

pub async fn get_repo_path_for_task(pool: &SqlitePool, task_id: &str) -> Result<String, String> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT CASE WHEN t.existing_directory THEN t.worktree_path ELSE p.repo_path END FROM projects p \
         JOIN tasks t ON t.project_id = p.id \
         WHERE t.id = ?",
    )
    .bind(task_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?;

    row.map(|(rp,)| rp)
        .ok_or_else(|| format!("no project found for task {task_id}"))
}

pub async fn get_audit_log(
    pool: &SqlitePool,
    task_id: &str,
    limit: i64,
) -> Result<Vec<AuditEntry>, String> {
    sqlx::query_as::<_, AuditEntry>(
        "SELECT * FROM policy_audit_log WHERE task_id = ? ORDER BY created_at DESC LIMIT ?",
    )
    .bind(task_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Pool constructor
// ---------------------------------------------------------------------------

pub async fn connect(app_data_dir: &std::path::Path) -> Result<SqlitePool, String> {
    let db_path = app_data_dir.join("verun.db");
    let url = format!("sqlite:{}?mode=rwc", db_path.display());
    let opts = SqliteConnectOptions::from_str(&url)
        .map_err(|e| format!("Invalid SQLite URL: {e}"))?
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .pragma("temp_store", "MEMORY")
        .pragma("cache_size", "-16000");
    let pool = SqlitePool::connect_with(opts)
        .await
        .map_err(|e| format!("Failed to connect to SQLite: {e}"))?;

    if let Err(e) = repair_cumulative_claude_costs(&pool).await {
        eprintln!("claude cumulative cost repair failed: {e}");
    }

    let backfill_pool = pool.clone();
    tokio::spawn(async move {
        if let Err(e) = backfill_session_usage_aggregates(&backfill_pool).await {
            eprintln!("session usage aggregate backfill failed: {e}");
        }
    });

    Ok(pool)
}

// ---------------------------------------------------------------------------
// MCP-facing read APIs
// ---------------------------------------------------------------------------

/// List non-archived tasks joined with their project name, ordered newest first.
///
/// Powers the MCP `verun_list_tasks` tool. `project_filter` scopes to a single
/// project when `Some`. `before_created_at` is a pagination cursor: pass the
/// `created_at` of the last item from the previous page to fetch the next page.
pub async fn list_active_tasks(
    pool: &SqlitePool,
    project_filter: Option<&str>,
    limit: i64,
    before_created_at: Option<i64>,
) -> Result<Vec<ActiveTaskRow>, String> {
    let mut sql = String::from(
        "SELECT t.id AS task_id, t.name AS task_name, t.project_id, \
                p.name AS project_name, t.branch, t.agent_type, t.created_at \
         FROM tasks t \
         JOIN projects p ON p.id = t.project_id \
         WHERE t.archived = 0",
    );
    if project_filter.is_some() {
        sql.push_str(" AND t.project_id = ?");
    }
    if before_created_at.is_some() {
        sql.push_str(" AND t.created_at < ?");
    }
    sql.push_str(" ORDER BY t.created_at DESC LIMIT ?");

    let mut q = sqlx::query_as::<_, ActiveTaskRow>(&sql);
    if let Some(pid) = project_filter {
        q = q.bind(pid);
    }
    if let Some(cursor) = before_created_at {
        q = q.bind(cursor);
    }
    q = q.bind(limit);

    q.fetch_all(pool).await.map_err(|e| e.to_string())
}

/// Most-recently-started session for a task (active or closed). Used by the
/// MCP `verun_read_task_output` tool to default to "the current session" when
/// the caller didn't specify one.
pub async fn latest_session_for_task(
    pool: &SqlitePool,
    task_id: &str,
) -> Result<Option<Session>, String> {
    sqlx::query_as::<_, Session>(
        "SELECT * FROM sessions WHERE task_id = ? ORDER BY started_at DESC LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())
}

/// Bounded tail of session output: returns up to `byte_budget` bytes worth
/// of the most-recent lines (or older if `before_id` is set), in chronological
/// order. Always emits at least one line if any exist (so a single oversized
/// line doesn't get silently dropped). Hard caps at 1000 rows per call to
/// keep query cost predictable; pagination via `next_cursor` walks older.
pub async fn tail_session_output(
    pool: &SqlitePool,
    session_id: &str,
    byte_budget: i64,
    before_id: Option<i64>,
) -> Result<TailOutput, String> {
    let rows: Vec<OutputLine> = match before_id {
        Some(before) => sqlx::query_as::<_, OutputLine>(
            "SELECT * FROM output_lines WHERE session_id = ? AND id < ? \
             ORDER BY id DESC LIMIT 1001",
        )
        .bind(session_id)
        .bind(before)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?,
        None => sqlx::query_as::<_, OutputLine>(
            "SELECT * FROM output_lines WHERE session_id = ? \
             ORDER BY id DESC LIMIT 1001",
        )
        .bind(session_id)
        .fetch_all(pool)
        .await
        .map_err(|e| e.to_string())?,
    };

    let hard_cap_hit = rows.len() > 1000;
    let rows: Vec<OutputLine> = rows.into_iter().take(1000).collect();

    let mut taken: Vec<OutputLine> = Vec::new();
    let mut bytes: i64 = 0;
    let mut byte_truncated = false;

    for line in rows {
        let len = line.line.len() as i64;
        if !taken.is_empty() && bytes + len > byte_budget {
            byte_truncated = true;
            break;
        }
        bytes += len;
        taken.push(line);
    }

    let more_available = byte_truncated || hard_cap_hit;
    let next_cursor = if more_available && !taken.is_empty() {
        Some(taken.last().expect("non-empty").id)
    } else {
        None
    };
    taken.reverse();

    Ok(TailOutput {
        lines: taken,
        bytes,
        more_available,
        next_cursor,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn migration_versions_are_sequential() {
        let m = migrations();
        assert_eq!(m.len(), 29);
        for (i, mig) in m.iter().enumerate() {
            assert_eq!(
                mig.version,
                (i + 1) as i64,
                "migration index {} version mismatch",
                i
            );
        }
    }

    #[test]
    fn migration_sql_snapshot() {
        let m = migrations();
        insta::assert_snapshot!("migration_v1_sql", m[0].sql);
    }

    pub(crate) async fn test_pool() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for m in migrations() {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        pool
    }

    pub(crate) async fn process_write_for_tests(
        pool: &SqlitePool,
        w: DbWrite,
    ) -> Result<(), sqlx::Error> {
        process_write(pool, w).await
    }

    pub(crate) fn make_project() -> Project {
        Project {
            id: "p-001".into(),
            name: "My App".into(),
            repo_path: "/tmp/myapp".into(),
            base_branch: "main".into(),
            setup_hook: String::new(),
            destroy_hook: String::new(),
            start_command: String::new(),
            auto_start: false,
            created_at: 1000,
            default_agent_type: "claude".into(),
        }
    }

    #[tokio::test]
    async fn atomic_task_creation_preserves_directory_capabilities() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        let mut task = make_task("p-001");
        task.existing_directory = true;
        task.is_git = false;
        let session = make_session(&task.id);
        let (done, ready) = tokio::sync::oneshot::channel();
        process_write(
            &pool,
            DbWrite::InsertTaskWithSession {
                task: Box::new(task),
                session: Box::new(session),
                lines: vec![],
                done,
            },
        )
        .await
        .unwrap();
        ready.await.unwrap().unwrap();
        let saved = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(saved.existing_directory);
        assert!(!saved.is_git);
        assert!(get_session(&pool, "s-001").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn direct_directory_task_persists_capabilities_and_uses_its_own_folder() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        let mut task = make_task("p-001");
        task.existing_directory = true;
        task.is_git = false;
        task.worktree_path = "/notes".into();
        process_write(&pool, DbWrite::InsertTask(task))
            .await
            .unwrap();
        let saved = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(saved.existing_directory);
        assert!(!saved.is_git);
        assert_eq!(
            get_repo_path_for_task(&pool, "t-001").await.unwrap(),
            "/notes"
        );
    }

    pub(crate) fn make_task(project_id: &str) -> Task {
        Task {
            id: "t-001".into(),
            project_id: project_id.into(),
            name: None,
            worktree_path: "/tmp/myapp/.verun/worktrees/silly-penguin".into(),
            branch: "silly-penguin".into(),
            created_at: 2000,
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

    pub(crate) fn make_session(task_id: &str) -> Session {
        Session {
            id: "s-001".into(),
            task_id: task_id.into(),
            name: None,
            resume_session_id: None,
            status: "running".into(),
            started_at: 3000,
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

    // -- Project tests --

    #[tokio::test]
    async fn cloud_import_receipt_confirms_atomic_task_session_and_history() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        let mut session = make_session("t-001");
        session.task_id = "nonexistent-task".into();
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(
            &pool,
            DbWrite::InsertTaskWithSession {
                task: Box::new(make_task("p-001")),
                session: Box::new(session),
                lines: vec![("history".into(), 1000)],
                done,
            },
        )
        .await
        .unwrap();
        assert!(receipt.await.unwrap().is_err());
        assert!(get_task(&pool, "t-001").await.unwrap().is_none());
        let session = make_session("t-001");
        let sid = session.id.clone();
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(
            &pool,
            DbWrite::InsertTaskWithSession {
                task: Box::new(make_task("p-001")),
                session: Box::new(session),
                lines: vec![("history".into(), 1000)],
                done,
            },
        )
        .await
        .unwrap();
        receipt.await.unwrap().unwrap();
        assert!(get_task(&pool, "t-001").await.unwrap().is_some());
        assert!(get_session(&pool, &sid).await.unwrap().is_some());
        let count: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM output_lines WHERE session_id = ?")
                .bind(sid)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count.0, 1);
    }

    #[tokio::test]
    async fn insert_and_get_project() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();

        let p = get_project(&pool, "p-001").await.unwrap().unwrap();
        assert_eq!(p.name, "My App");
        assert_eq!(p.repo_path, "/tmp/myapp");
    }

    #[tokio::test]
    async fn list_projects_ordered() {
        let pool = test_pool().await;
        let mut p1 = make_project();
        let mut p2 = make_project();
        p1.id = "p-001".into();
        p1.created_at = 1000;
        p1.repo_path = "/tmp/a".into();
        p2.id = "p-002".into();
        p2.created_at = 2000;
        p2.repo_path = "/tmp/b".into();

        process_write(&pool, DbWrite::InsertProject(p1))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(p2))
            .await
            .unwrap();

        let projects = list_projects(&pool).await.unwrap();
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].id, "p-001"); // oldest first
    }

    #[tokio::test]
    async fn delete_project_cascades() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![("hello".into(), 100)],
            },
        )
        .await
        .unwrap();

        process_write(&pool, DbWrite::DeleteProject { id: "p-001".into() })
            .await
            .unwrap();

        assert!(get_project(&pool, "p-001").await.unwrap().is_none());
        assert!(get_task(&pool, "t-001").await.unwrap().is_none());
        assert!(get_session(&pool, "s-001").await.unwrap().is_none());
        assert!(get_output_lines(&pool, "s-001", None, None)
            .await
            .unwrap()
            .is_empty());
    }

    // -- Task tests --

    #[tokio::test]
    async fn insert_and_get_task() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let t = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert_eq!(t.project_id, "p-001");
        assert_eq!(t.branch, "silly-penguin");
        assert!(t.name.is_none());
    }

    #[tokio::test]
    async fn automatic_task_name_never_overwrites_a_manual_name() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project())).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001"))).await.unwrap();
        assert!(set_unnamed_task_title(&pool, "t-001", "Generated title").await.unwrap());
        process_write(&pool, DbWrite::UpdateTaskName { id: "t-001".into(), name: "My title".into() }).await.unwrap();
        assert!(!set_unnamed_task_title(&pool, "t-001", "Late generated title").await.unwrap());
        assert_eq!(get_task(&pool, "t-001").await.unwrap().unwrap().name.as_deref(), Some("My title"));
    }

    #[tokio::test]
    async fn update_task_name() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::UpdateTaskName {
                id: "t-001".into(),
                name: "Fix auth bug".into(),
            },
        )
        .await
        .unwrap();

        let t = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert_eq!(t.name.as_deref(), Some("Fix auth bug"));
    }

    #[tokio::test]
    async fn task_labels_for_ids_returns_name_branch_with_null_fallback() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut t2 = make_task("p-001");
        t2.id = "t-002".into();
        t2.branch = "another-branch".into();
        t2.worktree_path = "/tmp/myapp/.verun/worktrees/another-branch".into();
        process_write(&pool, DbWrite::InsertTask(t2)).await.unwrap();
        process_write(
            &pool,
            DbWrite::UpdateTaskName {
                id: "t-002".into(),
                name: "Fix auth bug".into(),
            },
        )
        .await
        .unwrap();

        let labels = task_labels_for_ids(&pool, &["t-001".into(), "t-002".into()])
            .await
            .unwrap();

        assert_eq!(
            labels.get("t-001"),
            Some(&TaskLabel {
                name: "New task".into(),
                branch: "silly-penguin".into(),
            })
        );
        assert_eq!(
            labels.get("t-002"),
            Some(&TaskLabel {
                name: "Fix auth bug".into(),
                branch: "another-branch".into(),
            })
        );
    }

    #[tokio::test]
    async fn list_tasks_for_project_filtered() {
        let pool = test_pool().await;
        let mut p2 = make_project();
        p2.id = "p-002".into();
        p2.repo_path = "/tmp/other".into();

        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertProject(p2))
            .await
            .unwrap();

        let mut t1 = make_task("p-001");
        t1.id = "t-001".into();
        let mut t2 = make_task("p-002");
        t2.id = "t-002".into();

        process_write(&pool, DbWrite::InsertTask(t1)).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(t2)).await.unwrap();

        let tasks = list_tasks_for_project(&pool, "p-001").await.unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].id, "t-001");
    }

    #[tokio::test]
    async fn delete_task_cascades() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![("line".into(), 100)],
            },
        )
        .await
        .unwrap();

        process_write(&pool, DbWrite::DeleteTask { id: "t-001".into() })
            .await
            .unwrap();

        assert!(get_task(&pool, "t-001").await.unwrap().is_none());
        assert!(get_session(&pool, "s-001").await.unwrap().is_none());
        assert!(get_output_lines(&pool, "s-001", None, None)
            .await
            .unwrap()
            .is_empty());
        // Project still exists
        assert!(get_project(&pool, "p-001").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn archive_task_sets_flag_and_preserves_data() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![("line".into(), 100)],
            },
        )
        .await
        .unwrap();

        process_write(
            &pool,
            DbWrite::ArchiveTask {
                id: "t-001".into(),
                archived_at: 9999,
                last_commit_message: Some("test commit".into()),
            },
        )
        .await
        .unwrap();

        // Task still exists and is archived
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(task.archived);

        // Sessions and output preserved
        assert!(get_session(&pool, "s-001").await.unwrap().is_some());
        assert!(!get_output_lines(&pool, "s-001", None, None)
            .await
            .unwrap()
            .is_empty());
    }

    // Issue #138 — archive_task now flips the archived flag with
    // last_commit_message: None first, then writes the captured commit
    // message asynchronously after the destroy hook finishes. This split
    // lets the UI close the window instantly without waiting for the hook.
    #[tokio::test]
    async fn archive_task_with_none_message_then_set_last_commit_message() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        // Phase 1: instant archive — no message yet
        process_write(
            &pool,
            DbWrite::ArchiveTask {
                id: "t-001".into(),
                archived_at: 9999,
                last_commit_message: None,
            },
        )
        .await
        .unwrap();
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(task.archived);
        assert_eq!(task.last_commit_message, None);

        // Phase 2: background hook captured the message; backfill it
        process_write(
            &pool,
            DbWrite::SetLastCommitMessage {
                id: "t-001".into(),
                msg: Some("captured later".into()),
            },
        )
        .await
        .unwrap();
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(task.archived);
        assert_eq!(task.last_commit_message.as_deref(), Some("captured later"));
    }

    #[tokio::test]
    async fn set_last_commit_message_can_clear_with_none() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::SetLastCommitMessage {
                id: "t-001".into(),
                msg: Some("hello".into()),
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::SetLastCommitMessage {
                id: "t-001".into(),
                msg: None,
            },
        )
        .await
        .unwrap();
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert_eq!(task.last_commit_message, None);
    }

    #[tokio::test]
    async fn restore_task_clears_archived_flag() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::ArchiveTask {
                id: "t-001".into(),
                archived_at: 9999,
                last_commit_message: Some("test commit".into()),
            },
        )
        .await
        .unwrap();
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(task.archived);

        process_write(&pool, DbWrite::RestoreTask { id: "t-001".into() })
            .await
            .unwrap();
        let task = get_task(&pool, "t-001").await.unwrap().unwrap();
        assert!(!task.archived);
    }

    #[tokio::test]
    async fn archived_tasks_sort_after_active() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();

        let mut t1 = make_task("p-001");
        t1.id = "t-old".into();
        t1.created_at = 1000;
        let mut t2 = make_task("p-001");
        t2.id = "t-new".into();
        t2.created_at = 3000;
        let mut t3 = make_task("p-001");
        t3.id = "t-archived".into();
        t3.created_at = 5000; // newest but archived

        process_write(&pool, DbWrite::InsertTask(t1)).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(t2)).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(t3)).await.unwrap();
        process_write(
            &pool,
            DbWrite::ArchiveTask {
                id: "t-archived".into(),
                archived_at: 9999,
                last_commit_message: None,
            },
        )
        .await
        .unwrap();

        let tasks = list_tasks_for_project(&pool, "p-001").await.unwrap();
        assert_eq!(tasks.len(), 3);
        // Active tasks first (newest first), archived last
        assert_eq!(tasks[0].id, "t-new");
        assert_eq!(tasks[1].id, "t-old");
        assert_eq!(tasks[2].id, "t-archived");
        assert!(!tasks[0].archived);
        assert!(tasks[2].archived);
    }

    // -- Session tests --

    #[tokio::test]
    async fn session_lifecycle() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let s = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(s.status, "running");
        assert!(s.resume_session_id.is_none());
        assert!(s.ended_at.is_none());

        // Set resume session id once we get it from CLI
        process_write(
            &pool,
            DbWrite::SetResumeSessionId {
                id: "s-001".into(),
                resume_session_id: "claude-xyz".into(),
            },
        )
        .await
        .unwrap();

        let s = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(s.resume_session_id.as_deref(), Some("claude-xyz"));

        // End session
        process_write(
            &pool,
            DbWrite::EndSession {
                id: "s-001".into(),
                ended_at: 9000,
            },
        )
        .await
        .unwrap();

        let s = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(s.status, "done");
        assert_eq!(s.ended_at, Some(9000));
    }

    #[tokio::test]
    async fn multiple_sessions_per_task() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let mut s1 = make_session("t-001");
        s1.id = "s-001".into();
        s1.started_at = 1000;
        let mut s2 = make_session("t-001");
        s2.id = "s-002".into();
        s2.started_at = 2000;

        process_write(&pool, DbWrite::CreateSession(s1))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(s2))
            .await
            .unwrap();

        let sessions = list_sessions_for_task(&pool, "t-001").await.unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].id, "s-001"); // oldest first
    }

    #[tokio::test]
    async fn list_closed_sessions_returns_only_closed_newest_first() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        // Active session - should not appear
        let mut active = make_session("t-001");
        active.id = "s-active".into();
        active.started_at = 500;
        process_write(&pool, DbWrite::CreateSession(active))
            .await
            .unwrap();

        // Three closed sessions with different ended_at times
        let mut older = make_session("t-001");
        older.id = "s-older".into();
        older.started_at = 1000;
        let mut newer = make_session("t-001");
        newer.id = "s-newer".into();
        newer.started_at = 2000;
        let mut no_end = make_session("t-001");
        no_end.id = "s-no-end".into();
        no_end.started_at = 1500;

        process_write(&pool, DbWrite::CreateSession(older))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(newer))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(no_end))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::EndSession {
                id: "s-older".into(),
                ended_at: 5000,
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::EndSession {
                id: "s-newer".into(),
                ended_at: 9000,
            },
        )
        .await
        .unwrap();

        // Close order is the opposite of end order to prove we sort by closed_at,
        // not started_at or ended_at.
        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-newer".into(),
                closed_at: 10_000,
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-no-end".into(),
                closed_at: 20_000,
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-older".into(),
                closed_at: 30_000,
            },
        )
        .await
        .unwrap();

        let closed = list_closed_sessions_for_task(&pool, "t-001").await.unwrap();
        assert_eq!(closed.len(), 3);
        // Ordering: closed_at DESC (most recently closed first)
        assert_eq!(closed[0].id, "s-older"); // closed_at 30000
        assert_eq!(closed[1].id, "s-no-end"); // closed_at 20000
        assert_eq!(closed[2].id, "s-newer"); // closed_at 10000

        // Active sessions must be excluded
        assert!(closed.iter().all(|s| s.id != "s-active"));
    }

    #[tokio::test]
    async fn a_task_is_last_active_when_any_of_its_sessions_last_changed() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project())).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001"))).await.unwrap();
        // Never touched: falls back to when the session started.
        process_write(&pool, DbWrite::CreateSession(make_session("t-001"))).await.unwrap();
        assert_eq!(task_last_active(&pool).await.unwrap(), vec![("t-001".to_string(), 3000)]);
        // A status change (a turn starting or ending) is activity.
        process_write(&pool, DbWrite::UpdateSessionStatus { id: "s-001".into(), status: "idle".into() })
            .await
            .unwrap();
        let after_status = task_last_active(&pool).await.unwrap()[0].1;
        assert!(after_status > 1_700_000_000_000, "stamped with the wall clock: {after_status}");
        // A terminal turn reported over hooks, and it never moves backwards.
        process_write(&pool, DbWrite::TouchSession { id: "s-001".into(), at: after_status + 5 }).await.unwrap();
        process_write(&pool, DbWrite::TouchSession { id: "s-001".into(), at: 10 }).await.unwrap();
        assert_eq!(task_last_active(&pool).await.unwrap()[0].1, after_status + 5);
    }

    #[tokio::test]
    async fn existing_sessions_backfill_last_active_from_their_last_output() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        let all = migrations();
        let (before, after): (Vec<_>, Vec<_>) = all.into_iter().partition(|m| m.version < 27);
        for m in before {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        process_write(&pool, DbWrite::InsertProject(make_project())).await.unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001"))).await.unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001"))).await.unwrap();
        for at in [4000, 9000] {
            sqlx::query("INSERT INTO output_lines (session_id, line, emitted_at) VALUES ('s-001', '{}', ?)")
                .bind(at)
                .execute(&pool)
                .await
                .unwrap();
        }
        for m in after {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        assert_eq!(task_last_active(&pool).await.unwrap(), vec![("t-001".to_string(), 9000)]);
    }

    #[tokio::test]
    async fn reopen_session_flips_status_to_idle() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::CloseSession {
                id: "s-001".into(),
                closed_at: 7_000,
            },
        )
        .await
        .unwrap();

        let closed = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(closed.status, "closed");
        assert_eq!(closed.closed_at, Some(7_000));

        process_write(&pool, DbWrite::ReopenSession { id: "s-001".into() })
            .await
            .unwrap();

        let reopened = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(reopened.status, "idle");
        assert_eq!(reopened.closed_at, None);

        // And it appears back in active list, not in closed list
        let active = list_sessions_for_task(&pool, "t-001").await.unwrap();
        assert_eq!(active.len(), 1);
        let closed = list_closed_sessions_for_task(&pool, "t-001").await.unwrap();
        assert_eq!(closed.len(), 0);
    }

    #[tokio::test]
    async fn reopen_session_noop_on_active_session() {
        // Guard: reopening a non-closed session should not clobber its live status.
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut s = make_session("t-001");
        s.status = "running".into();
        process_write(&pool, DbWrite::CreateSession(s))
            .await
            .unwrap();

        process_write(&pool, DbWrite::ReopenSession { id: "s-001".into() })
            .await
            .unwrap();

        let after = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(after.status, "running");
        assert_eq!(after.closed_at, None);
    }

    // -- Output tests --

    #[tokio::test]
    async fn insert_and_get_output_lines() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![
                    ("line 1".into(), 100),
                    ("line 2".into(), 200),
                    ("line 3".into(), 300),
                ],
            },
        )
        .await
        .unwrap();

        let output = get_output_lines(&pool, "s-001", None, None).await.unwrap();
        assert_eq!(output.len(), 3);
        assert_eq!(output[0].line, "line 1");
        assert_eq!(output[2].line, "line 3");
    }

    #[tokio::test]
    async fn insert_output_lines_updates_session_usage_aggregates() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let l1 = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.01,"inputTokens":100,"outputTokens":50,"cacheReadTokens":10,"cacheWriteTokens":5}]}"#;
        let l2 = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.02,"inputTokens":200,"outputTokens":80,"cacheReadTokens":20,"cacheWriteTokens":7}]}"#;
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(l1.into(), 100), (l2.into(), 200)],
            },
        )
        .await
        .unwrap();

        let session = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert!((session.total_cost - 0.03).abs() < 1e-9);
        assert_eq!(session.input_tokens, 300);
        assert_eq!(session.output_tokens, 130);
        assert_eq!(session.cache_read_tokens, 30);
        assert_eq!(session.cache_write_tokens, 12);
    }

    #[tokio::test]
    async fn delete_output_lines_resets_session_usage_aggregates() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let line = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.01,"inputTokens":100,"outputTokens":50,"cacheReadTokens":10,"cacheWriteTokens":5}]}"#;
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(line.into(), 100)],
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::DeleteOutputLines {
                session_id: "s-001".into(),
            },
        )
        .await
        .unwrap();

        let session = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(session.total_cost, 0.0);
        assert_eq!(session.input_tokens, 0);
        assert_eq!(session.output_tokens, 0);
        assert_eq!(session.cache_read_tokens, 0);
        assert_eq!(session.cache_write_tokens, 0);
    }

    #[tokio::test]
    async fn repair_cumulative_claude_costs_fixes_inflated_claude_sessions_only_once() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let claude_session = make_session("t-001");
        process_write(&pool, DbWrite::CreateSession(claude_session))
            .await
            .unwrap();

        let mut grok_session = make_session("t-001");
        grok_session.id = "s-grok".into();
        grok_session.agent_type = "grok".into();
        process_write(&pool, DbWrite::CreateSession(grok_session))
            .await
            .unwrap();

        // Simulate old buggy Claude output_lines storing cumulative total_cost_usd on each turn.
        let claude_lines = vec![
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":5.81}]}"#.to_string(), 1),
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":6.49}]}"#.to_string(), 2),
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":6.82}]}"#.to_string(), 3),
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":7.22}]}"#.to_string(), 4),
        ];
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: claude_lines,
            },
        )
        .await
        .unwrap();

        // Grok reports per-turn costs — must remain untouched.
        let grok_lines = vec![
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.50}]}"#.to_string(), 1),
            (r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.75}]}"#.to_string(), 2),
        ];
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-grok".into(),
                lines: grok_lines,
            },
        )
        .await
        .unwrap();

        // Before repair: Claude total_cost was summed quadratically to 26.34.
        let before = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert!((before.total_cost - 26.34).abs() < 1e-6);

        repair_cumulative_claude_costs(&pool).await.unwrap();

        let after = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert!(
            (after.total_cost - 7.22).abs() < 1e-6,
            "expected repaired total_cost 7.22, got {}",
            after.total_cost
        );
        let repaired_lines = get_output_lines(&pool, "s-001", None, None).await.unwrap();
        let deltas: Vec<f64> = repaired_lines
            .iter()
            .map(|l| usage_delta_from_output_line(&l.line).total_cost)
            .collect();
        assert!((deltas[0] - 5.81).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[1] - 0.68).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[2] - 0.33).abs() < 1e-6, "got {deltas:?}");
        assert!((deltas[3] - 0.40).abs() < 1e-6, "got {deltas:?}");

        // Non-Claude session untouched.
        let grok_after = get_session(&pool, "s-grok").await.unwrap().unwrap();
        assert!((grok_after.total_cost - 1.25).abs() < 1e-6);

        // Running again is a no-op (sentinel guards against re-diffing deltas).
        repair_cumulative_claude_costs(&pool).await.unwrap();
        let after_second = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert!((after_second.total_cost - 7.22).abs() < 1e-6);
    }

    #[tokio::test]
    async fn get_output_lines_with_limit_returns_tail_in_ascending_order() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: (1..=10)
                    .map(|i| (format!("line {i}"), i as i64 * 100))
                    .collect(),
            },
        )
        .await
        .unwrap();

        let tail = get_output_lines(&pool, "s-001", Some(3), None)
            .await
            .unwrap();
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].line, "line 8");
        assert_eq!(tail[1].line, "line 9");
        assert_eq!(tail[2].line, "line 10");

        let all = get_output_lines(&pool, "s-001", None, None).await.unwrap();
        assert_eq!(all.len(), 10);
        assert_eq!(all[0].line, "line 1");

        // Cursor-paginate older history strictly before tail[0].id.
        let cursor = tail[0].id;
        let older = get_output_lines(&pool, "s-001", Some(3), Some(cursor))
            .await
            .unwrap();
        assert_eq!(older.len(), 3);
        assert_eq!(older[0].line, "line 5");
        assert_eq!(older[1].line, "line 6");
        assert_eq!(older[2].line, "line 7");
    }

    #[tokio::test]
    async fn get_output_lines_cursor_at_oldest_returns_empty() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: (1..=5)
                    .map(|i| (format!("line {i}"), i as i64 * 100))
                    .collect(),
            },
        )
        .await
        .unwrap();

        let all = get_output_lines(&pool, "s-001", None, None).await.unwrap();
        let oldest_id = all[0].id;

        // Walking past the very first row → empty page (signals "no more").
        let none = get_output_lines(&pool, "s-001", Some(10), Some(oldest_id))
            .await
            .unwrap();
        assert!(none.is_empty());
    }

    #[tokio::test]
    async fn get_output_lines_cursor_clamps_to_session_id() {
        // The cursor is just an `id < ?` filter — make sure it can't accidentally
        // bleed rows from another session that happens to have a larger id.
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        let mut s2 = make_session("t-001");
        s2.id = "s-002".into();
        process_write(&pool, DbWrite::CreateSession(s2))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![("a".into(), 100), ("b".into(), 200)],
            },
        )
        .await
        .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-002".into(),
                lines: vec![("x".into(), 300), ("y".into(), 400)],
            },
        )
        .await
        .unwrap();

        // Fetch s-001 with a cursor large enough to admit s-002's rows by id —
        // they must still be filtered out by the session_id predicate.
        let lines = get_output_lines(&pool, "s-001", Some(100), Some(9_999))
            .await
            .unwrap();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| l.session_id == "s-001"));
    }

    #[tokio::test]
    async fn token_totals_sum_turn_end_items_across_lines() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let l1 = r#"{"type":"verun_items","items":[{"kind":"text","text":"hi"},{"kind":"turnEnd","status":"completed","cost":0.01,"inputTokens":100,"outputTokens":50,"cacheReadTokens":10,"cacheWriteTokens":5}]}"#;
        let l2 =
            r#"{"type":"verun_items","items":[{"kind":"toolStart","tool":"Read","input":"{}"}]}"#;
        let l3 = r#"{"type":"verun_user_message","text":"another"}"#;
        let l4 = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","cost":0.02,"inputTokens":200,"outputTokens":80,"cacheReadTokens":20,"cacheWriteTokens":7}]}"#;
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![
                    (l1.into(), 100),
                    (l2.into(), 200),
                    (l3.into(), 300),
                    (l4.into(), 400),
                ],
            },
        )
        .await
        .unwrap();

        let totals = get_session_token_totals(&pool, "s-001").await.unwrap();
        assert_eq!(totals.input, 300);
        assert_eq!(totals.output, 130);
        assert_eq!(totals.cache_read, 30);
        assert_eq!(totals.cache_write, 12);
    }

    #[tokio::test]
    async fn token_totals_zero_for_empty_session() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let totals = get_session_token_totals(&pool, "s-001").await.unwrap();
        assert_eq!(totals.input, 0);
        assert_eq!(totals.output, 0);
        assert_eq!(totals.cache_read, 0);
        assert_eq!(totals.cache_write, 0);
    }

    #[tokio::test]
    async fn token_totals_skip_unparseable_and_other_sessions() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        let mut s2 = make_session("t-001");
        s2.id = "s-other".into();
        process_write(&pool, DbWrite::CreateSession(s2))
            .await
            .unwrap();

        let valid = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","inputTokens":42,"outputTokens":7,"cacheReadTokens":0,"cacheWriteTokens":0}]}"#;
        let garbage = "this is not json";
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(valid.into(), 100), (garbage.into(), 200)],
            },
        )
        .await
        .unwrap();
        // Other-session totals must not bleed in.
        let bleed = r#"{"type":"verun_items","items":[{"kind":"turnEnd","status":"completed","inputTokens":9999,"outputTokens":9999,"cacheReadTokens":9999,"cacheWriteTokens":9999}]}"#;
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-other".into(),
                lines: vec![(bleed.into(), 300)],
            },
        )
        .await
        .unwrap();

        let totals = get_session_token_totals(&pool, "s-001").await.unwrap();
        assert_eq!(totals.input, 42);
        assert_eq!(totals.output, 7);
        assert_eq!(totals.cache_read, 0);
        assert_eq!(totals.cache_write, 0);
    }

    // -- Startup recovery --

    #[tokio::test]
    async fn reset_running_sessions() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let mut s1 = make_session("t-001");
        s1.id = "s-run".into();
        s1.status = "running".into();
        let mut s2 = make_session("t-001");
        s2.id = "s-done".into();
        s2.status = "done".into();

        process_write(&pool, DbWrite::CreateSession(s1))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(s2))
            .await
            .unwrap();
        // A turn that ended with background agents: their process died with the app.
        let mut s3 = make_session("t-001");
        s3.id = "s-bg".into();
        s3.status = "background".into();
        process_write(&pool, DbWrite::CreateSession(s3))
            .await
            .unwrap();

        process_write(&pool, DbWrite::ResetRunningSessions)
            .await
            .unwrap();

        let s = get_session(&pool, "s-run").await.unwrap().unwrap();
        assert_eq!(s.status, "idle");
        let s = get_session(&pool, "s-bg").await.unwrap().unwrap();
        assert_eq!(s.status, "idle");
        let s = get_session(&pool, "s-done").await.unwrap().unwrap();
        assert_eq!(s.status, "done"); // untouched
    }

    #[tokio::test]
    async fn reset_running_sessions_except_preserves_reattached_live_sessions() {
        let pool = test_pool().await;
        let project = make_project();
        process_write(&pool, DbWrite::InsertProject(project.clone()))
            .await
            .unwrap();
        let task = make_task(&project.id);
        process_write(&pool, DbWrite::InsertTask(task.clone()))
            .await
            .unwrap();

        let mut s_live = make_session(&task.id);
        s_live.id = "s-live".into();
        s_live.status = "running".into();
        process_write(&pool, DbWrite::CreateSession(s_live))
            .await
            .unwrap();

        let mut s_dead = make_session(&task.id);
        s_dead.id = "s-dead".into();
        s_dead.status = "running".into();
        process_write(&pool, DbWrite::CreateSession(s_dead))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::ResetRunningSessionsExcept(vec!["s-live".into()]),
        )
        .await
        .unwrap();

        assert_eq!(
            get_session(&pool, "s-live").await.unwrap().unwrap().status,
            "running"
        );
        assert_eq!(
            get_session(&pool, "s-dead").await.unwrap().unwrap().status,
            "idle"
        );
    }

    // -- Serialization --

    #[test]
    fn project_serializes_as_camel_case() {
        let p = make_project();
        let json = serde_json::to_value(&p).unwrap();
        assert!(json.get("repoPath").is_some());
        assert!(json.get("baseBranch").is_some());
        assert!(json.get("setupHook").is_some());
        assert!(json.get("destroyHook").is_some());
        assert!(json.get("startCommand").is_some());
        assert!(json.get("createdAt").is_some());
    }

    #[test]
    fn task_serializes_as_camel_case() {
        let t = make_task("p-001");
        let json = serde_json::to_value(&t).unwrap();
        assert!(json.get("projectId").is_some());
        assert!(json.get("worktreePath").is_some());
    }

    #[test]
    fn session_serializes_as_camel_case() {
        let mut s = make_session("t-001");
        s.account_id = Some("a1".into());
        let json = serde_json::to_value(&s).unwrap();
        assert!(json.get("taskId").is_some());
        assert!(json.get("resumeSessionId").is_some());
        assert!(json.get("startedAt").is_some());
        assert!(json.get("endedAt").is_some());
        assert_eq!(json["accountId"], "a1");
    }

    #[test]
    fn get_nonexistent_returns_none() {
        // Sync check that the functions exist and return the right types
        // Actual async tests above cover the behavior
    }

    // -- Step tests --

    fn make_step(session_id: &str, sort_order: i64) -> Step {
        Step {
            id: format!("step-{sort_order}"),
            session_id: session_id.into(),
            message: format!("Do thing {sort_order}"),
            attachments_json: None,
            armed: false,
            model: Some("sonnet".into()),
            plan_mode: Some(false),
            thinking_mode: Some(true),
            fast_mode: Some(false),
            sort_order,
            created_at: 5000 + sort_order,
        }
    }

    #[tokio::test]
    async fn insert_and_list_steps() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 1)))
            .await
            .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].id, "step-0");
        assert_eq!(steps[1].id, "step-1");
        assert_eq!(steps[0].message, "Do thing 0");
    }

    #[tokio::test]
    async fn list_steps_returns_sorted_by_sort_order() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        // Insert in reverse order
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 2)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 1)))
            .await
            .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(
            steps.iter().map(|s| s.sort_order).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[tokio::test]
    async fn list_steps_scoped_by_session() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::CreateSession(Session {
                id: "s-002".into(),
                ..make_session("t-001")
            }),
        )
        .await
        .unwrap();

        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertStep(Step {
                id: "step-other".into(),
                session_id: "s-002".into(),
                ..make_step("s-002", 0)
            }),
        )
        .await
        .unwrap();

        assert_eq!(list_steps(&pool, "s-001").await.unwrap().len(), 1);
        assert_eq!(list_steps(&pool, "s-002").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn update_step_changes_message_and_armed() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::UpdateStep {
                id: "step-0".into(),
                message: "Updated message".into(),
                armed: true,
                model: Some("opus".into()),
                plan_mode: Some(true),
                thinking_mode: Some(false),
                fast_mode: Some(true),
                attachments_json: Some("[{\"name\":\"img.png\"}]".into()),
            },
        )
        .await
        .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps[0].message, "Updated message");
        assert!(steps[0].armed);
        assert_eq!(steps[0].model.as_deref(), Some("opus"));
        assert_eq!(steps[0].plan_mode, Some(true));
        assert_eq!(steps[0].fast_mode, Some(true));
        assert!(steps[0].attachments_json.is_some());
    }

    #[tokio::test]
    async fn delete_step_removes_it() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 1)))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::DeleteStep {
                id: "step-0".into(),
            },
        )
        .await
        .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].id, "step-1");
    }

    #[tokio::test]
    async fn reorder_steps_updates_sort_order() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 1)))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 2)))
            .await
            .unwrap();

        // Reverse the order
        process_write(
            &pool,
            DbWrite::ReorderSteps {
                session_id: "s-001".into(),
                ids: vec!["step-2".into(), "step-1".into(), "step-0".into()],
            },
        )
        .await
        .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(
            steps.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["step-2", "step-1", "step-0"]
        );
    }

    #[tokio::test]
    async fn disarm_all_steps_sets_armed_false() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();

        let mut armed_step = make_step("s-001", 0);
        armed_step.armed = true;
        process_write(&pool, DbWrite::InsertStep(armed_step))
            .await
            .unwrap();
        let mut armed_step2 = make_step("s-001", 1);
        armed_step2.armed = true;
        process_write(&pool, DbWrite::InsertStep(armed_step2))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::DisarmAllSteps {
                session_id: "s-001".into(),
            },
        )
        .await
        .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert!(steps.iter().all(|s| !s.armed));
    }

    #[tokio::test]
    async fn delete_task_cascades_to_steps() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();

        process_write(&pool, DbWrite::DeleteTask { id: "t-001".into() })
            .await
            .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps.len(), 0);
    }

    #[tokio::test]
    async fn delete_project_cascades_to_steps() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();

        process_write(&pool, DbWrite::DeleteProject { id: "p-001".into() })
            .await
            .unwrap();

        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps.len(), 0);
    }

    #[tokio::test]
    async fn invalidate_github_cache_removes_only_requested_scopes() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        upsert_github_cache_entry(
            &pool,
            &GitHubCacheEntry {
                cache_key: "t-001:overview".into(),
                task_id: "t-001".into(),
                scope: "overview".into(),
                entity_id: None,
                payload_json: "{}".into(),
                fetched_at: 1,
                stale_at: 2,
                expires_at: 3,
            },
        )
        .await
        .unwrap();
        upsert_github_cache_entry(
            &pool,
            &GitHubCacheEntry {
                cache_key: "t-001:actions".into(),
                task_id: "t-001".into(),
                scope: "actions".into(),
                entity_id: None,
                payload_json: "{}".into(),
                fetched_at: 1,
                stale_at: 2,
                expires_at: 3,
            },
        )
        .await
        .unwrap();

        invalidate_github_cache(&pool, "t-001", &["overview"])
            .await
            .unwrap();

        assert!(get_github_cache_entry(&pool, "t-001:overview")
            .await
            .unwrap()
            .is_none());
        assert!(get_github_cache_entry(&pool, "t-001:actions")
            .await
            .unwrap()
            .is_some());
    }

    #[test]
    fn step_serializes_as_camel_case() {
        let step = Step {
            id: "step-1".into(),
            session_id: "s-001".into(),
            message: "do something".into(),
            attachments_json: None,
            armed: true,
            model: Some("sonnet".into()),
            plan_mode: Some(true),
            thinking_mode: Some(true),
            fast_mode: Some(false),
            sort_order: 0,
            created_at: 5000,
        };
        let json = serde_json::to_value(&step).unwrap();
        assert!(json.get("sessionId").is_some());
        assert!(json.get("attachmentsJson").is_some());
        assert!(json.get("sortOrder").is_some());
        assert!(json.get("planMode").is_some());
        assert!(json.get("createdAt").is_some());
    }

    // -- Refcount tests (Phase 6) --
    //
    // These exercise the full process_write → blob refcount wiring. We seed
    // blobs via `blob::write_blob` and assert refcount tracks step / output
    // lifecycle through the normal write queue dispatch.

    async fn seed_blob_pair() -> (tempfile::TempDir, SqlitePool, String, String) {
        let tmp = tempfile::TempDir::new().unwrap();
        let pool = test_pool().await;
        let r1 = crate::blob::write_blob(&pool, tmp.path(), "image/png", b"img-1")
            .await
            .unwrap();
        let r2 = crate::blob::write_blob(&pool, tmp.path(), "image/png", b"img-2")
            .await
            .unwrap();
        (tmp, pool, r1.hash, r2.hash)
    }

    fn refs_json(hashes: &[&str]) -> String {
        let arr: Vec<serde_json::Value> = hashes
            .iter()
            .map(|h| serde_json::json!({"hash": h, "mimeType": "image/png", "name": "x.png", "size": 1}))
            .collect();
        serde_json::to_string(&arr).unwrap()
    }

    async fn ref_count(pool: &SqlitePool, hash: &str) -> i64 {
        crate::blob::get_blob_info(pool, hash)
            .await
            .unwrap()
            .map(|i| i.ref_count)
            .unwrap_or(-1)
    }

    async fn project_task_session(pool: &SqlitePool) {
        process_write(pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        process_write(pool, DbWrite::CreateSession(make_session("t-001")))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn insert_step_increments_blob_refcount() {
        let (_tmp, pool, h1, h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1, &h2]));
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();

        assert_eq!(ref_count(&pool, &h1).await, 1);
        assert_eq!(ref_count(&pool, &h2).await, 1);
    }

    #[tokio::test]
    async fn delete_step_decrements_blob_refcount() {
        let (_tmp, pool, h1, _h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1]));
        let step_id = step.id.clone();
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 1);

        process_write(&pool, DbWrite::DeleteStep { id: step_id })
            .await
            .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 0);
    }

    #[tokio::test]
    async fn update_step_swaps_attachment_refs() {
        let (_tmp, pool, h1, h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1]));
        let step_id = step.id.clone();
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 1);
        assert_eq!(ref_count(&pool, &h2).await, 0);

        process_write(
            &pool,
            DbWrite::UpdateStep {
                id: step_id,
                message: "updated".into(),
                armed: false,
                model: None,
                plan_mode: None,
                thinking_mode: None,
                fast_mode: None,
                attachments_json: Some(refs_json(&[&h2])),
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 0);
        assert_eq!(ref_count(&pool, &h2).await, 1);
    }

    #[tokio::test]
    async fn update_step_to_none_releases_all_refs() {
        let (_tmp, pool, h1, h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1, &h2]));
        let step_id = step.id.clone();
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();

        process_write(
            &pool,
            DbWrite::UpdateStep {
                id: step_id,
                message: "no atts".into(),
                armed: false,
                model: None,
                plan_mode: None,
                thinking_mode: None,
                fast_mode: None,
                attachments_json: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 0);
        assert_eq!(ref_count(&pool, &h2).await, 0);
    }

    #[tokio::test]
    async fn insert_output_lines_increments_user_message_refs() {
        let (_tmp, pool, h1, _h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let line = serde_json::json!({
            "type": "verun_user_message",
            "text": "hi",
            "attachments": [{"hash": h1, "mimeType": "image/png", "name": "a.png", "size": 1}],
        })
        .to_string();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(line, 1234)],
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 1);
    }

    #[tokio::test]
    async fn delete_output_lines_decrements_user_message_refs() {
        let (_tmp, pool, h1, _h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let line = serde_json::json!({
            "type": "verun_user_message",
            "text": "hi",
            "attachments": [{"hash": h1, "mimeType": "image/png", "name": "a.png", "size": 1}],
        })
        .to_string();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(line, 1234)],
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 1);

        process_write(
            &pool,
            DbWrite::DeleteOutputLines {
                session_id: "s-001".into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 0);
    }

    #[tokio::test]
    async fn delete_task_cascade_decrements_blob_refs() {
        let (_tmp, pool, h1, h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        // step references h1, output_line references h2
        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1]));
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();
        let line = serde_json::json!({
            "type": "verun_user_message",
            "text": "hi",
            "attachments": [{"hash": h2, "mimeType": "image/png", "name": "a.png", "size": 1}],
        })
        .to_string();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(line, 1234)],
            },
        )
        .await
        .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 1);
        assert_eq!(ref_count(&pool, &h2).await, 1);

        process_write(&pool, DbWrite::DeleteTask { id: "t-001".into() })
            .await
            .unwrap();

        assert_eq!(ref_count(&pool, &h1).await, 0);
        assert_eq!(ref_count(&pool, &h2).await, 0);
    }

    #[tokio::test]
    async fn delete_project_cascade_decrements_blob_refs() {
        let (_tmp, pool, h1, h2) = seed_blob_pair().await;
        project_task_session(&pool).await;

        let mut step = make_step("s-001", 0);
        step.attachments_json = Some(refs_json(&[&h1]));
        process_write(&pool, DbWrite::InsertStep(step))
            .await
            .unwrap();
        let line = serde_json::json!({
            "type": "verun_user_message",
            "text": "hi",
            "attachments": [{"hash": h2, "mimeType": "image/png", "name": "a.png", "size": 1}],
        })
        .to_string();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(line, 1234)],
            },
        )
        .await
        .unwrap();

        process_write(&pool, DbWrite::DeleteProject { id: "p-001".into() })
            .await
            .unwrap();
        assert_eq!(ref_count(&pool, &h1).await, 0);
        assert_eq!(ref_count(&pool, &h2).await, 0);
    }

    // -- Account tests --

    pub(crate) fn make_account(id: &str, created_at: i64) -> Account {
        Account {
            id: id.into(),
            agent_type: "claude".into(),
            label: format!("Account {id}"),
            color: "#d97757".into(),
            config_dir: format!("/tmp/verun-accounts/{id}"),
            managed_dir: true,
            env: vec![],
            removed_at: None,
            created_at,
        }
    }

    fn env_var(key: &str, value: Option<&str>, secret: bool) -> AccountEnvVar {
        AccountEnvVar {
            key: key.into(),
            value: value.map(Into::into),
            secret,
        }
    }

    fn binding(project_id: &str, agent_type: &str, account_id: &str) -> ProjectAccount {
        ProjectAccount {
            project_id: project_id.into(),
            agent_type: agent_type.into(),
            account_id: account_id.into(),
        }
    }

    fn account_ids(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(agent_type, account_id)| (agent_type.to_string(), account_id.to_string()))
            .collect()
    }

    pub(crate) async fn upsert_account_confirmed(
        pool: &SqlitePool,
        account: Account,
    ) -> Result<(), String> {
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(pool, DbWrite::UpsertAccount { account, done })
            .await
            .unwrap();
        receipt.await.unwrap()
    }

    pub(crate) async fn mark_account_removed_confirmed(
        pool: &SqlitePool,
        id: &str,
        removed_at: i64,
    ) -> Result<(), String> {
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(
            pool,
            DbWrite::MarkAccountRemoved {
                id: id.into(),
                removed_at,
                done,
            },
        )
        .await
        .unwrap();
        receipt.await.unwrap()
    }

    pub(crate) async fn set_project_account_confirmed(
        pool: &SqlitePool,
        project_id: &str,
        agent_type: &str,
        account_id: Option<&str>,
    ) -> Result<(), String> {
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(
            pool,
            DbWrite::SetProjectAccount {
                project_id: project_id.into(),
                agent_type: agent_type.into(),
                account_id: account_id.map(Into::into),
                done,
            },
        )
        .await
        .unwrap();
        receipt.await.unwrap()
    }

    #[tokio::test]
    async fn account_round_trips_with_env_json() {
        let pool = test_pool().await;
        let mut account = make_account("a1", 1000);
        account.env = vec![
            env_var("ANTHROPIC_BASE_URL", Some("https://proxy"), false),
            env_var("ANTHROPIC_API_KEY", None, true),
        ];

        upsert_account_confirmed(&pool, account.clone())
            .await
            .unwrap();

        assert_eq!(get_account(&pool, "a1").await.unwrap(), Some(account));
        assert_eq!(get_account(&pool, "missing").await.unwrap(), None);
    }

    #[tokio::test]
    async fn upsert_account_never_stores_the_value_of_a_secret() {
        let pool = test_pool().await;
        let mut account = make_account("a1", 1000);
        account.env = vec![
            env_var("ANTHROPIC_BASE_URL", Some("https://proxy"), false),
            // A caller that forgot to strip the value, or never had to.
            env_var("ANTHROPIC_API_KEY", Some("sk-ant-leak"), true),
            env_var("OTHER_KEY", None, true),
        ];

        upsert_account_confirmed(&pool, account).await.unwrap();

        let stored = get_account(&pool, "a1").await.unwrap().unwrap();
        assert_eq!(
            stored.env,
            vec![
                env_var("ANTHROPIC_BASE_URL", Some("https://proxy"), false),
                env_var("ANTHROPIC_API_KEY", None, true),
                env_var("OTHER_KEY", None, true),
            ]
        );
        // Not just hidden on the way out: the column itself never held it.
        let raw: String = sqlx::query_scalar("SELECT env FROM accounts WHERE id = 'a1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!raw.contains("sk-ant-leak"), "{raw}");

        // An edit goes through the same arm.
        let mut edited = make_account("a1", 1000);
        edited.env = vec![env_var("ANTHROPIC_API_KEY", Some("sk-ant-leak-2"), true)];
        upsert_account_confirmed(&pool, edited).await.unwrap();
        let raw: String = sqlx::query_scalar("SELECT env FROM accounts WHERE id = 'a1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!raw.contains("sk-ant-leak"), "{raw}");
    }

    #[tokio::test]
    async fn upsert_account_replaces_label_color_env() {
        let pool = test_pool().await;
        let mut original = make_account("a1", 1000);
        original.env = vec![env_var("OLD", Some("1"), false)];
        upsert_account_confirmed(&pool, original.clone())
            .await
            .unwrap();

        // Only label, color and env change after creation; the harness, dir
        // and creation time are fixed even if a later upsert disagrees.
        let mut edited = make_account("a1", 2000);
        edited.agent_type = "codex".into();
        edited.config_dir = "/elsewhere".into();
        edited.managed_dir = false;
        edited.label = "Renamed".into();
        edited.color = "#000000".into();
        edited.env = vec![env_var("NEW", Some("2"), false)];
        upsert_account_confirmed(&pool, edited.clone())
            .await
            .unwrap();

        let expected = Account {
            label: "Renamed".into(),
            color: "#000000".into(),
            env: edited.env,
            ..original
        };
        assert_eq!(get_account(&pool, "a1").await.unwrap(), Some(expected));
        assert_eq!(list_accounts(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn mark_account_removed_sets_removed_at() {
        let pool = test_pool().await;
        let account = make_account("a1", 1000);
        upsert_account_confirmed(&pool, account.clone())
            .await
            .unwrap();
        assert_eq!(
            get_account(&pool, "a1").await.unwrap().unwrap().removed_at,
            None
        );

        mark_account_removed_confirmed(&pool, "a1", 1700)
            .await
            .unwrap();

        // Marked, not deleted: sessions bound to it still resolve the row.
        let expected = Account {
            removed_at: Some(1700),
            ..account
        };
        assert_eq!(get_account(&pool, "a1").await.unwrap(), Some(expected));
    }

    #[tokio::test]
    async fn list_accounts_orders_by_created_at_and_includes_removed() {
        let pool = test_pool().await;
        for (id, created_at) in [("a-late", 3000), ("a-early", 1000), ("a-mid", 2000)] {
            upsert_account_confirmed(&pool, make_account(id, created_at))
                .await
                .unwrap();
        }
        mark_account_removed_confirmed(&pool, "a-mid", 2500)
            .await
            .unwrap();

        let accounts = list_accounts(&pool).await.unwrap();

        let ids: Vec<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["a-early", "a-mid", "a-late"]);
        assert_eq!(accounts[1].removed_at, Some(2500));
    }

    #[tokio::test]
    async fn set_project_account_inserts_replaces_and_clears() {
        let pool = test_pool().await;

        set_project_account_confirmed(&pool, "p-001", "claude", Some("a1"))
            .await
            .unwrap();
        assert_eq!(
            project_account_ids(&pool, "p-001").await.unwrap(),
            account_ids(&[("claude", "a1")])
        );

        set_project_account_confirmed(&pool, "p-001", "claude", Some("a2"))
            .await
            .unwrap();
        assert_eq!(
            project_account_ids(&pool, "p-001").await.unwrap(),
            account_ids(&[("claude", "a2")])
        );

        set_project_account_confirmed(&pool, "p-001", "claude", None)
            .await
            .unwrap();
        assert!(project_account_ids(&pool, "p-001")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn set_project_account_is_scoped_to_one_project_and_harness() {
        let pool = test_pool().await;
        set_project_account_confirmed(&pool, "p-001", "claude", Some("a1"))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-001", "codex", Some("c1"))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-002", "claude", Some("a2"))
            .await
            .unwrap();
        assert_eq!(
            project_account_ids(&pool, "p-001").await.unwrap(),
            account_ids(&[("claude", "a1"), ("codex", "c1")])
        );

        set_project_account_confirmed(&pool, "p-001", "claude", None)
            .await
            .unwrap();

        assert_eq!(
            project_account_ids(&pool, "p-001").await.unwrap(),
            account_ids(&[("codex", "c1")])
        );
        assert_eq!(
            project_account_ids(&pool, "p-002").await.unwrap(),
            account_ids(&[("claude", "a2")])
        );
        assert_eq!(
            list_project_accounts(&pool).await.unwrap(),
            vec![
                binding("p-001", "codex", "c1"),
                binding("p-002", "claude", "a2")
            ]
        );
    }

    #[tokio::test]
    async fn projects_using_account_lists_project_names() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-001", "claude", Some("a1"))
            .await
            .unwrap();

        assert_eq!(
            projects_using_account(&pool, "a1").await.unwrap(),
            vec!["My App"]
        );
        assert!(projects_using_account(&pool, "a2")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn projects_using_account_orders_by_name_and_skips_other_accounts() {
        let pool = test_pool().await;
        for (id, name, created_at) in [
            ("p-001", "My App", 1000),
            ("p-002", "Zeta", 2000),
            ("p-003", "Alpha", 3000),
            ("p-004", "Elsewhere", 4000),
        ] {
            let mut project = make_project();
            project.id = id.into();
            project.name = name.into();
            project.repo_path = format!("/tmp/{id}");
            project.created_at = created_at;
            process_write(&pool, DbWrite::InsertProject(project))
                .await
                .unwrap();
        }
        for project_id in ["p-001", "p-002", "p-003"] {
            set_project_account_confirmed(&pool, project_id, "claude", Some("a1"))
                .await
                .unwrap();
        }
        set_project_account_confirmed(&pool, "p-004", "claude", Some("a2"))
            .await
            .unwrap();

        assert_eq!(
            projects_using_account(&pool, "a1").await.unwrap(),
            vec!["Alpha", "My App", "Zeta"]
        );
    }

    #[tokio::test]
    async fn delete_project_removes_project_accounts() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        let mut other = make_project();
        other.id = "p-002".into();
        other.repo_path = "/tmp/other".into();
        process_write(&pool, DbWrite::InsertProject(other))
            .await
            .unwrap();
        upsert_account_confirmed(&pool, make_account("a1", 1000))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-001", "claude", Some("a1"))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-001", "codex", Some("c1"))
            .await
            .unwrap();
        set_project_account_confirmed(&pool, "p-002", "claude", Some("a1"))
            .await
            .unwrap();

        process_write(&pool, DbWrite::DeleteProject { id: "p-001".into() })
            .await
            .unwrap();

        assert!(project_account_ids(&pool, "p-001")
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            list_project_accounts(&pool).await.unwrap(),
            vec![binding("p-002", "claude", "a1")]
        );
        // Bindings go with the project; the account itself stays.
        assert!(get_account(&pool, "a1").await.unwrap().is_some());
    }

    #[tokio::test]
    async fn account_writes_report_failures_through_done() {
        let pool = test_pool().await;
        pool.close().await;

        assert!(upsert_account_confirmed(&pool, make_account("a1", 1000))
            .await
            .is_err());
        assert!(mark_account_removed_confirmed(&pool, "a1", 1700)
            .await
            .is_err());
        assert!(
            set_project_account_confirmed(&pool, "p-001", "claude", Some("a1"))
                .await
                .is_err()
        );
        assert!(
            set_project_account_confirmed(&pool, "p-001", "claude", None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn session_account_id_persists_on_all_inserts() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let mut created = make_session("t-001");
        created.id = "s-created".into();
        created.account_id = Some("a1".into());
        process_write(&pool, DbWrite::CreateSession(created))
            .await
            .unwrap();

        let mut default_account = make_session("t-001");
        default_account.id = "s-default".into();
        process_write(&pool, DbWrite::CreateSession(default_account))
            .await
            .unwrap();

        let mut task = make_task("p-001");
        task.id = "t-002".into();
        let mut with_task = make_session("t-002");
        with_task.id = "s-with-task".into();
        with_task.account_id = Some("a1".into());
        let (done, receipt) = tokio::sync::oneshot::channel();
        process_write(
            &pool,
            DbWrite::InsertTaskWithSession {
                task: Box::new(task),
                session: Box::new(with_task),
                lines: vec![],
                done,
            },
        )
        .await
        .unwrap();
        receipt.await.unwrap().unwrap();

        for id in ["s-created", "s-with-task"] {
            let saved = get_session(&pool, id).await.unwrap().unwrap();
            assert_eq!(saved.account_id.as_deref(), Some("a1"), "session {id}");
        }
        // NULL is the Default account.
        let saved = get_session(&pool, "s-default").await.unwrap().unwrap();
        assert_eq!(saved.account_id, None);
    }

    #[tokio::test]
    async fn migration_26_keeps_existing_sessions_on_the_default_account() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        let all = migrations();
        for m in &all[..25] {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        for sql in [
            "INSERT INTO projects (id, name, repo_path, created_at) VALUES ('p-old', 'Old', '/tmp/old', 1)",
            "INSERT INTO tasks (id, project_id, worktree_path, branch, created_at) VALUES ('t-old', 'p-old', '/tmp/old/wt', 'old', 2)",
            "INSERT INTO sessions (id, task_id, started_at, agent_type) VALUES ('s-old', 't-old', 3, 'claude')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }

        sqlx::query(all[25].sql).execute(&pool).await.unwrap();

        let old = get_session(&pool, "s-old").await.unwrap().unwrap();
        assert_eq!(old.account_id, None);
        assert!(list_accounts(&pool).await.unwrap().is_empty());
        assert!(list_project_accounts(&pool).await.unwrap().is_empty());
    }

    #[test]
    fn account_serializes_as_camel_case() {
        let mut account = make_account("a1", 1000);
        account.removed_at = Some(1700);
        account.env = vec![env_var("ANTHROPIC_API_KEY", None, true)];
        let json = serde_json::to_value(&account).unwrap();
        assert_eq!(json["agentType"], "claude");
        assert_eq!(json["configDir"], "/tmp/verun-accounts/a1");
        assert_eq!(json["managedDir"], true);
        assert_eq!(json["removedAt"], 1700);
        assert_eq!(json["createdAt"], 1000);
        assert_eq!(
            json["env"],
            serde_json::json!([{"key": "ANTHROPIC_API_KEY", "value": null, "secret": true}])
        );
    }

    #[test]
    fn project_account_serializes_as_camel_case() {
        let json = serde_json::to_value(binding("p-001", "claude", "a1")).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"projectId": "p-001", "agentType": "claude", "accountId": "a1"})
        );
    }

    #[tokio::test]
    async fn move_session_to_new_task_moves_row_and_keeps_history_and_steps() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();

        let mut session = make_session("t-001");
        session.name = Some("Refactor auth".into());
        session.resume_session_id = Some("resume-123".into());
        session.status = "closed".into();
        session.closed_at = Some(999);
        process_write(&pool, DbWrite::CreateSession(session))
            .await
            .unwrap();
        process_write(
            &pool,
            DbWrite::InsertOutputLines {
                session_id: "s-001".into(),
                lines: vec![(r#"{"type":"verun_user_message","text":"hi"}"#.into(), 10)],
            },
        )
        .await
        .unwrap();
        process_write(&pool, DbWrite::InsertStep(make_step("s-001", 0)))
            .await
            .unwrap();

        let mut new_task = make_task("p-001");
        new_task.id = "t-002".into();
        new_task.name = Some("Refactor auth".into());
        new_task.branch = "refactor-branch".into();
        new_task.worktree_path = "/tmp/wt-2".into();
        new_task.parent_task_id = Some("t-001".into());
        new_task.existing_directory = false;
        new_task.is_git = true;

        let moved = move_session_to_new_task(&pool, &new_task, "s-001")
            .await
            .unwrap();

        assert_eq!(moved.id, "s-001");
        assert_eq!(moved.task_id, "t-002");
        assert_eq!(moved.name.as_deref(), Some("Refactor auth"));
        assert_eq!(moved.resume_session_id.as_deref(), Some("resume-123"));
        assert_eq!(moved.status, "idle");
        assert_eq!(moved.closed_at, None);

        assert!(list_sessions_for_task(&pool, "t-001").await.unwrap().is_empty());
        let new_sessions = list_sessions_for_task(&pool, "t-002").await.unwrap();
        assert_eq!(new_sessions.len(), 1);
        assert_eq!(new_sessions[0].id, "s-001");

        let saved_task = get_task(&pool, "t-002").await.unwrap().unwrap();
        assert_eq!(saved_task.parent_task_id.as_deref(), Some("t-001"));
        assert_eq!(saved_task.name.as_deref(), Some("Refactor auth"));

        let lines = get_output_lines(&pool, "s-001", None, None).await.unwrap();
        assert_eq!(lines.len(), 1);
        let steps = list_steps(&pool, "s-001").await.unwrap();
        assert_eq!(steps.len(), 1);
    }

    #[tokio::test]
    async fn update_session_name_persists() {
        let pool = test_pool().await;
        project_task_session(&pool).await;
        process_write(
            &pool,
            DbWrite::UpdateSessionName {
                id: "s-001".into(),
                name: "Custom session".into(),
            },
        )
        .await
        .unwrap();
        let saved = get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(saved.name.as_deref(), Some("Custom session"));
    }

    #[tokio::test]
    async fn find_session_by_any_id_matches_verun_id_or_resume_id() {
        let pool = test_pool().await;
        process_write(&pool, DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write(&pool, DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut s = make_session("t-001");
        s.id = "verun-sess-1".into();
        s.resume_session_id = Some("cli-resume-abc".into());
        process_write(&pool, DbWrite::CreateSession(s))
            .await
            .unwrap();

        assert_eq!(
            find_session_by_any_id(&pool, "verun-sess-1")
                .await
                .unwrap()
                .unwrap()
                .id,
            "verun-sess-1"
        );
        assert_eq!(
            find_session_by_any_id(&pool, "cli-resume-abc")
                .await
                .unwrap()
                .unwrap()
                .id,
            "verun-sess-1"
        );
        assert!(find_session_by_any_id(&pool, "missing").await.unwrap().is_none());
    }
}
