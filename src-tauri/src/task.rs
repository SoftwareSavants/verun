use crate::accounts::{self, env::EnvPatch};
use crate::agent::AgentKind;
use crate::claude_home::{self, ClaudeHome};
use crate::db::{self, DbWriteTx, Session, Task};
#[cfg(unix)]
use crate::mcp;
use crate::policy::TrustLevel;
use crate::stream;
use crate::worktree;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{oneshot, Mutex as TokioMutex};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Branch name generator — programming-humor themed, stack-aware
// ---------------------------------------------------------------------------

const ADJECTIVES: &[&str] = &[
    // State/condition
    "broken",
    "stale",
    "null",
    "dangling",
    "cursed",
    "legacy",
    "flaky",
    "frozen",
    "leaky",
    "panicking",
    "volatile",
    "blocked",
    "corrupt",
    "unhandled",
    "undefined",
    "deprecated",
    "recursive",
    "mutating",
    "thrashing",
    "fragile",
    "poisoned",
    "detached",
    "overloaded",
    "async",
    // Behavior
    "haunted",
    "sleeping",
    "spinning",
    "crashing",
    "burning",
    "exploding",
    "melting",
    "drifting",
    "sneaking",
    "lurking",
    "escaping",
    "leaking",
    "hanging",
    "starving",
    "evicting",
    "colliding",
    "flushing",
    // Dev-lifecycle
    "tangled",
    "nested",
    "bloated",
    "sharded",
    "cached",
    "proxied",
    "forked",
    "merged",
    "rebased",
    "squashed",
    "reverted",
    "patched",
    "shipped",
    "hotfixed",
    "hacked",
    "yolo",
    // Modern buzzwords
    "serverless",
    "containerized",
    "orchestrated",
    "distributed",
    "eventual",
    "idempotent",
    "immutable",
    "stateless",
    "reactive",
    "declarative",
    "imperative",
    "functional",
    "monadic",
    "curried",
    "memoized",
    "lazy",
];

const NOUNS_GENERIC: &[&str] = &[
    // Classic CS
    "pointer",
    "closure",
    "semaphore",
    "deadlock",
    "segfault",
    "exception",
    "footgun",
    "regression",
    "monolith",
    "bottleneck",
    "timeout",
    "mutex",
    "thread",
    "heap",
    "pipeline",
    "iterator",
    "dependency",
    "hotfix",
    "workaround",
    "refactor",
    "codebase",
    "spaghetti",
    "callback",
    "stack",
    // Architecture/infra
    "microservice",
    "abstraction",
    "singleton",
    "factory",
    "middleware",
    "gateway",
    "proxy",
    "cache",
    "queue",
    "broker",
    "replica",
    "sidecar",
    "loadbalancer",
    "circuit",
    "backpressure",
    "checkpoint",
    // Dev pain
    "migration",
    "rollback",
    "incident",
    "postmortem",
    "oncall",
    "flakiness",
    "flakytest",
    "techdebt",
    "bikeshed",
    "yagni",
    "rewrite",
    "greenfield",
    "brownfield",
    "triage",
    "runbook",
    // Modern concepts
    "container",
    "webhook",
    "cronjob",
    "sideeffect",
    "invariant",
    "predicate",
    "combinator",
    "monad",
    "functor",
    "reducer",
    "selector",
    "observable",
    "subscription",
    "serializer",
    "hydration",
    "abstraction",
    "interface",
];

const NOUNS_RUST: &[&str] = &[
    "borrow",
    "lifetime",
    "trait",
    "ownership",
    "unsafe",
    "transmute",
    "phantom",
    "future",
    "executor",
    "clippy",
    "linker",
    "crate",
    "macro",
    "reference",
    "slice",
    "deriving",
    "pinbox",
    "allocator",
    "borrowchecker",
    "dropglue",
    "sendbound",
    "syncbound",
    "arcmutex",
    "refcell",
    "rwlock",
    "channel",
    "tokioruntime",
    "asynctrait",
    "pinned",
    "variance",
    "covariance",
    "contravariance",
    "turbofish",
    "newtype",
    "typestate",
    "destructor",
    "waker",
    "poll",
    "spawntask",
    "blockingcall",
    "unsafecode",
    "rawpointer",
    "dangler",
    "useafterfree",
    "doublefree",
    "stacksmash",
    "intoverflow",
    "datarace",
    "borrowmut",
    "movesemantics",
    "copytype",
    "cloneimpl",
    "derefcoercion",
    "autoref",
];

const NOUNS_JS: &[&str] = &[
    "prototype",
    "hoisting",
    "coercion",
    "bundler",
    "polyfill",
    "transpiler",
    "promise",
    "hydration",
    "rerender",
    "middleware",
    "lockfile",
    "semver",
    "treeshake",
    "eslint",
    "tsconfig",
    "webpack",
    "vite",
    "closure",
    "eventloop",
    "callstack",
    "microtask",
    "macrotask",
    "settimeout",
    "npmaudit",
    "leftpad",
    "yarnwhy",
    "nodemodules",
    "peerconflict",
    "typewidening",
    "typenarrowing",
    "anytype",
    "assertion",
    "overload",
    "memoization",
    "stalestate",
    "staleclosure",
    "useeffect",
    "infiniteloop",
    "proptypes",
    "hookrule",
    "propdrilling",
    "reactivity",
    "solidstore",
    "sveltestores",
    "nextrouter",
    "bundlesize",
    "chunksplitting",
    "codesplitting",
    "lazyload",
    "suspense",
    "concurrentmode",
    "diffing",
    "treeflattening",
    "signalapocalypse",
];

const NOUNS_PYTHON: &[&str] = &[
    "pickle",
    "gil",
    "decorator",
    "metaclass",
    "generator",
    "virtualenv",
    "dunder",
    "lambda",
    "walrus",
    "asyncio",
    "celery",
    "pydantic",
    "namespace",
    "unpacking",
    "dataclass",
    "comprehension",
    "typehint",
    "importerror",
    "monkeypatch",
    "mutabledefault",
    "latebound",
    "circularimport",
    "venv",
    "conda",
    "poetrylock",
    "pipfreeze",
    "pipconflict",
    "egginfo",
    "abstractmethod",
    "classmethod",
    "staticmethod",
    "propertydecorator",
    "slots",
    "weakref",
    "finalizer",
    "garbagecollector",
    "cyclicref",
    "asyncgenerator",
    "coroutine",
    "threadlocal",
    "multiprocessing",
    "pickling",
    "shelve",
    "ormquery",
    "djangomigration",
    "flaskcontext",
    "fastapimodel",
    "pandasframe",
    "numpybroadcast",
    "typeerror",
    "indentationerror",
    "syntaxwarning",
    "deprecationwarn",
    "runtimeerror",
];

const NOUNS_GO: &[&str] = &[
    "goroutine",
    "channel",
    "interface",
    "defer",
    "recover",
    "embedding",
    "reflection",
    "vendor",
    "context",
    "waitgroup",
    "errorf",
    "nilpointer",
    "module",
    "struct",
    "receiver",
    "concurrency",
    "gofmt",
    "init",
    "goroutineleak",
    "channelblock",
    "selectstmt",
    "closurecapture",
    "nilinterface",
    "goroutinepool",
    "ticker",
    "timer",
    "signalchan",
    "syncmap",
    "atomicop",
    "mutexlock",
    "rwmutex",
    "oncefn",
    "poolreset",
    "goroutinerace",
    "datarace",
    "golangci",
    "govet",
    "gomod",
    "gosum",
    "buildtag",
    "cgocall",
    "unsafeptr",
    "typeassert",
    "panicrecovery",
    "namedreturn",
    "deferorder",
    "initorder",
    "blankimport",
    "shadowedvar",
    "shortdecl",
    "multireturn",
    "errorwrap",
    "errortarget",
    "errorchain",
];

const NOUNS_JAVA: &[&str] = &[
    "nullpointer",
    "classloader",
    "reflection",
    "serializable",
    "generics",
    "boilerplate",
    "singleton",
    "factory",
    "enterprise",
    "inheritance",
    "bytecode",
    "jvm",
    "annotation",
    "abstraction",
    "dependency",
    "injection",
    "exception",
    "stackoverflowex",
    "outofmemory",
    "classcastex",
    "arraybounds",
    "concurrentmod",
    "deadlockjvm",
    "threadpool",
    "executorservice",
    "springbean",
    "hibernateproxy",
    "jpaquery",
    "lazyload",
    "eagerfetch",
    "transactional",
    "aspectj",
    "cglibproxy",
    "lombokdata",
    "buildergenerator",
    "mapstruct",
    "jacksondeser",
    "gradledep",
    "mavenplugin",
    "classpathconflict",
    "jarconflict",
    "modulepath",
    "jigsaw",
    "recordtype",
    "sealedclass",
    "patternmatch",
    "virtualthread",
    "loom",
    "graalvm",
    "nativeimage",
    "jitcompile",
    "g1gc",
    "zgc",
];

fn collect_stack_nouns(repo_path: &str) -> Vec<&'static str> {
    let p = std::path::Path::new(repo_path);
    let mut nouns: Vec<&'static str> = Vec::new();
    let mut found_any = false;

    if p.join("Cargo.toml").exists() {
        nouns.extend_from_slice(NOUNS_RUST);
        found_any = true;
    }
    if p.join("go.mod").exists() {
        nouns.extend_from_slice(NOUNS_GO);
        found_any = true;
    }
    if p.join("requirements.txt").exists()
        || p.join("pyproject.toml").exists()
        || p.join("setup.py").exists()
    {
        nouns.extend_from_slice(NOUNS_PYTHON);
        found_any = true;
    }
    if p.join("package.json").exists() {
        nouns.extend_from_slice(NOUNS_JS);
        found_any = true;
    }
    if p.join("pom.xml").exists() || p.join("build.gradle").exists() {
        nouns.extend_from_slice(NOUNS_JAVA);
        found_any = true;
    }

    if !found_any {
        nouns.extend_from_slice(NOUNS_GENERIC);
    }
    nouns
}

pub fn generate_branch_name(repo_path: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    use std::time::SystemTime;

    let mut hasher = DefaultHasher::new();
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .hash(&mut hasher);
    let h = hasher.finish();

    let nouns = collect_stack_nouns(repo_path);
    let adj = ADJECTIVES[(h as usize) % ADJECTIVES.len()];
    let noun = nouns[((h >> 16) as usize) % nouns.len()];
    let num = (h >> 32) % 1000;

    format!("{adj}-{noun}-{num}")
}

// ---------------------------------------------------------------------------
// Managed child process abstraction (direct subprocess OR detached verun-shim)
// ---------------------------------------------------------------------------

pub enum ManagedChild {
    Direct(Child),
    #[cfg(unix)]
    Shim {
        process: crate::shim::ShimProcess,
        shim_dir: std::path::PathBuf,
        session_id: String,
    },
}

impl ManagedChild {
    pub fn id(&self) -> Option<u32> {
        match self {
            ManagedChild::Direct(c) => c.id(),
            #[cfg(unix)]
            ManagedChild::Shim { process, .. } => process.id(),
        }
    }

    pub fn is_shimmed(&self) -> bool {
        #[cfg(unix)]
        {
            matches!(self, ManagedChild::Shim { .. })
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub fn is_alive(&mut self) -> bool {
        match self {
            ManagedChild::Direct(c) => matches!(c.try_wait(), Ok(None)),
            #[cfg(unix)]
            ManagedChild::Shim { process, .. } => process.try_wait().is_none(),
        }
    }

    pub async fn wait_exit_code(&mut self) -> Option<i32> {
        match self {
            ManagedChild::Direct(c) => c.wait().await.ok().and_then(|s| s.code()),
            #[cfg(unix)]
            ManagedChild::Shim { process, .. } => process.wait().await,
        }
    }

    pub fn start_kill(&mut self) {
        match self {
            ManagedChild::Direct(c) => {
                let _ = c.start_kill();
            }
            #[cfg(unix)]
            ManagedChild::Shim { process, .. } => process.start_kill(),
        }
    }

    #[cfg(unix)]
    pub fn send_sigterm(&self) {
        match self {
            ManagedChild::Direct(c) => {
                if let Some(pid) = c.id() {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGTERM);
                    }
                }
            }
            ManagedChild::Shim { process, .. } => process.signal(libc::SIGTERM),
        }
    }

    pub fn remove_meta(&self) {
        #[cfg(unix)]
        if let ManagedChild::Shim {
            process,
            shim_dir,
            session_id,
        } = self
        {
            if !process.is_replaced() {
                crate::shim::remove_meta_files(shim_dir, session_id);
            }
        }
    }

    #[cfg(unix)]
    pub async fn detach(&self, ack_offset: Option<u64>) -> bool {
        match self {
            ManagedChild::Direct(_) => false,
            ManagedChild::Shim { process, .. } => process.detach(ack_offset).await,
        }
    }
}

pub enum AgentStdin {
    Direct(ChildStdin),
    #[cfg(unix)]
    Shim(crate::shim::ShimStdin),
}

impl AgentStdin {
    pub fn mark_detached(&self) {
        #[cfg(unix)]
        if let AgentStdin::Shim(s) = self {
            s.mark_detached();
        }
    }
}

impl AsyncWrite for AgentStdin {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match &mut *self {
            AgentStdin::Direct(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(unix)]
            AgentStdin::Shim(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            AgentStdin::Direct(s) => Pin::new(s).poll_flush(cx),
            #[cfg(unix)]
            AgentStdin::Shim(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut *self {
            AgentStdin::Direct(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(unix)]
            AgentStdin::Shim(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub enum AgentStdout {
    Direct(ChildStdout),
    #[cfg(unix)]
    Shim(crate::shim::ShimStdout),
}

impl AgentStdout {
    #[cfg(unix)]
    pub fn ack_handle(&self) -> Option<crate::shim::ShimAckHandle> {
        match self {
            AgentStdout::Direct(_) => None,
            AgentStdout::Shim(s) => Some(s.ack_handle()),
        }
    }
}

impl AsyncRead for AgentStdout {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match &mut *self {
            AgentStdout::Direct(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(unix)]
            AgentStdout::Shim(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

/// Static spawn metadata retained on a shimmed `ActiveProcess` so
/// `detach_all_sessions` can write an up-to-the-moment `<session_id>.meta.json`
/// right before a live-update restart.
#[cfg(unix)]
#[derive(Clone)]
pub struct ShimSessionContext {
    pub shim_dir: std::path::PathBuf,
    pub socket_path: std::path::PathBuf,
    pub project_id: String,
    pub worktree_path: String,
    pub agent_type: String,
    pub account_id: Option<String>,
    pub claude_home_path: Option<String>,
}

// ---------------------------------------------------------------------------
// Active process tracking — only sessions currently processing a message
// ---------------------------------------------------------------------------

pub struct ActiveProcess {
    pub child: ManagedChild,
    /// Task this session belongs to. Lets `set_trust_level` find the right
    /// active processes to notify without a DB roundtrip.
    pub task_id: String,
    /// Kept alive so `stream_and_capture` can write control_response messages via the Arc clone.
    /// For persistent agents this stays Some across turns; for one-shot agents it's
    /// `take()`n on `turn_end` to close the fd and let the process exit.
    pub stdin: Arc<TokioMutex<Option<AgentStdin>>>,
    /// True while a turn is in flight. For persistent agents the stream loop
    /// flips this to false on `turn_end` so the next `send_message` can take
    /// the fast path instead of erroring as "already processing".
    pub busy: Arc<AtomicBool>,
    /// True after `abort_message` interrupted a persistent turn, until the CLI
    /// emits its `TurnEnd` (or the user starts a new turn). Keeps trailing
    /// post-abort chunks from flipping the session back to `"running"`.
    pub aborted_turn: Arc<AtomicBool>,
    /// Live trust level for this task. Shared with the stream loop so policy
    /// evaluation re-reads it on every tool call — IPC edits mid-run take
    /// effect on the next `can_use_tool` check instead of the next spawn.
    pub trust_level: Arc<AtomicU8>,
    /// Which agent owns this process. Lets `abort_message` /
    /// `close_session` / app-exit dispatch on the trait without a DB read.
    pub kind: AgentKind,
    /// The permission mode Verun last asked this process for ("plan", or the
    /// tier's base mode: "auto" or "default"). Persistent-session sends
    /// compare against this to decide whether to emit a `set_permission_mode`
    /// control_request before the user message. A refused "auto" stays here,
    /// so later turns don't ask again (the CLI runs in "default" meanwhile)
    /// until a model change might make it available.
    pub current_permission_mode: String,
    /// Last-applied model (`None` = CLI default). Persistent-session sends
    /// compare against this to decide whether to emit a `set_model`
    /// control_request before the user message.
    pub current_model: Option<String>,
    /// Last-applied effort flag (`thinking_mode`/`fast_mode`). The Claude CLI
    /// only accepts `--effort` at spawn — there is no mid-session control
    /// request — so any change forces a respawn.
    pub current_thinking_mode: bool,
    pub current_fast_mode: bool,
    /// Latest stdout byte offset durably flushed to SQLite (used on live-update detach).
    pub ack_offset: Arc<AtomicU64>,
    /// Set true by `detach_all_sessions` so monitor tasks exit cleanly without
    /// killing the shimmed child or marking the session idle.
    pub detached: Arc<AtomicBool>,
    #[cfg(unix)]
    pub shim_context: Option<ShimSessionContext>,
    /// RPC session/thread id (Codex app-server thread, Antigravity/Grok ACP session).
    /// `None` for non-RPC agents. Captured from the start-session response.
    pub rpc_session_id: Option<String>,
    /// Request-id → response-oneshot map for the RPC session. `None` for
    /// non-RPC agents. The reader task writes to this; the main thread reads
    /// via `register_pending`.
    pub rpc_pending: Option<crate::agent::rpc::PendingRpcResponses>,
    /// Monotonic request-id source for RPC calls. `None` for non-RPC agents.
    pub rpc_next_id: Option<Arc<AtomicI64>>,
    /// RPC turn id for the currently-in-flight turn, when the protocol exposes
    /// one (Codex sets it from the `turn/start` response for `turn/interrupt`;
    /// ACP agents leave it `None` and cancel by session id). `None` when no turn is
    /// running (idle, pre-warm, or after turn end).
    pub rpc_current_turn_id: Option<Arc<TokioMutex<Option<String>>>>,
    /// Event sink feeding `stream_and_capture_rpc`, used to route turn-end
    /// `session/prompt` responses in strict order behind buffered notifications.
    pub rpc_events_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::agent::rpc::RpcEvent>>,
    /// Latest session metadata returned by `session/new`, `session/resume`, or
    /// `session/set_config_option` (`configOptions`, `modes`). Used by ACP
    /// agents (e.g. Antigravity) to apply model/effort/mode changes cleanly.
    pub rpc_session_meta: Option<Arc<TokioMutex<serde_json::Value>>>,
}

/// session_id → currently running claude process (only while processing a message)
pub type ActiveMap = Arc<DashMap<String, ActiveProcess>>;

pub fn new_active_map() -> ActiveMap {
    Arc::new(DashMap::new())
}

/// Intersect currently-active session ids with the session ids belonging to a
/// given task. Used by archive/delete to scope the kill to one task only.
fn active_session_ids_for_task<I, S>(active_ids: I, task_session_ids: &[S]) -> Vec<String>
where
    I: IntoIterator<Item = String>,
    S: AsRef<str>,
{
    let task_set: std::collections::HashSet<&str> =
        task_session_ids.iter().map(|s| s.as_ref()).collect();
    active_ids
        .into_iter()
        .filter(|id| task_set.contains(id.as_str()))
        .collect()
}

/// task_id → true while the setup hook is still running in the background
pub type SetupInProgress = Arc<DashMap<String, bool>>;

pub fn new_setup_in_progress() -> SetupInProgress {
    Arc::new(DashMap::new())
}

// ---------------------------------------------------------------------------
// Hook PTY tracking — maps task_id to active hook terminal
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookType {
    Setup,
    Destroy,
}

impl HookType {
    pub fn as_str(&self) -> &'static str {
        match self {
            HookType::Setup => "setup",
            HookType::Destroy => "destroy",
        }
    }
}

#[allow(dead_code)]
pub struct HookPtyEntry {
    pub terminal_id: String,
    pub hook_type: HookType,
}

/// task_id → currently running hook PTY (setup or destroy)
pub type HookPtyMap = Arc<DashMap<String, HookPtyEntry>>;

pub fn new_hook_pty_map() -> HookPtyMap {
    Arc::new(DashMap::new())
}

/// Spawn a hook command via PTY so output streams to the frontend in real-time.
/// Returns the terminal_id on success.
///
/// `project_env` is the project's account env (`hook_account_env`), applied
/// over Verun's own vars so the hook runs on the project's logins.
#[allow(clippy::too_many_arguments)]
pub fn spawn_hook_pty(
    app: &AppHandle,
    pty_map: &crate::pty::ActivePtyMap,
    hook_pty_map: &HookPtyMap,
    setup_in_progress: &SetupInProgress,
    task_id: &str,
    worktree_path: &str,
    hook_command: &str,
    hook_type: HookType,
    port_offset: i64,
    repo_path: &str,
    project_env: EnvPatch,
) -> Result<crate::pty::SpawnResult, String> {
    if hook_command.is_empty() {
        return Err(format!("No {} hook configured", hook_type.as_str()));
    }

    if hook_pty_map.contains_key(task_id) {
        return Err("A hook is already running for this task".to_string());
    }

    let env = worktree::task_env(port_offset, repo_path, project_env);

    let display_name = match hook_type {
        HookType::Setup => "Setup",
        HookType::Destroy => "Destroy",
    };
    let result = crate::pty::spawn_pty(
        app.clone(),
        pty_map.clone(),
        task_id.to_string(),
        worktree_path.to_string(),
        24,
        80,
        Some(hook_command.to_string()),
        env,
        true, // direct_command — PTY exits when hook exits
        Some(display_name.to_string()),
        false,
        Some(hook_type.as_str().to_string()),
    )?;

    hook_pty_map.insert(
        task_id.to_string(),
        HookPtyEntry {
            terminal_id: result.terminal_id.clone(),
            hook_type,
        },
    );

    if hook_type == HookType::Setup {
        setup_in_progress.insert(task_id.to_string(), true);
    }

    let _ = app.emit(
        "setup-hook",
        crate::stream::SetupHookEvent {
            task_id: task_id.to_string(),
            status: "running".to_string(),
            error: None,
            terminal_id: Some(result.terminal_id.clone()),
            hook_type: Some(hook_type.as_str().to_string()),
        },
    );

    // Listen for pty-exited to detect hook completion and emit status
    let bg_app = app.clone();
    let bg_task_id = task_id.to_string();
    let bg_terminal_id = result.terminal_id.clone();
    let bg_hook_pty_map = hook_pty_map.clone();
    let bg_sip = setup_in_progress.clone();
    let bg_hook_type = hook_type;

    tokio::spawn(async move {
        use tauri::Listener;
        let (tx, rx) = tokio::sync::oneshot::channel::<Option<u32>>();
        let tx = std::sync::Mutex::new(Some(tx));
        let target_tid = bg_terminal_id.clone();

        let unlisten_id = bg_app.listen("pty-exited", move |event| {
            if let Ok(payload) = serde_json::from_str::<serde_json::Value>(event.payload()) {
                if payload.get("terminalId").and_then(|v| v.as_str()) == Some(&target_tid) {
                    let exit_code = payload
                        .get("exitCode")
                        .and_then(|v| v.as_u64())
                        .map(|c| c as u32);
                    if let Some(sender) = tx.lock().ok().and_then(|mut s| s.take()) {
                        let _ = sender.send(exit_code);
                    }
                }
            }
        });

        let exit_code = rx.await.unwrap_or(None);

        bg_app.unlisten(unlisten_id);

        // Clean up tracking maps
        bg_hook_pty_map.remove(&bg_task_id);
        if bg_hook_type == HookType::Setup {
            bg_sip.remove(&bg_task_id);
        }

        let (status, error) = match exit_code {
            Some(0) => ("completed".to_string(), None),
            Some(code) => {
                eprintln!(
                    "[verun] {} hook failed with exit code {code}",
                    bg_hook_type.as_str()
                );
                ("failed".to_string(), Some(format!("Exit code: {code}")))
            }
            None => {
                eprintln!("[verun] {} hook terminated", bg_hook_type.as_str());
                ("failed".to_string(), Some("Process terminated".to_string()))
            }
        };

        let _ = bg_app.emit(
            "setup-hook",
            crate::stream::SetupHookEvent {
                task_id: bg_task_id.clone(),
                status,
                error,
                terminal_id: Some(bg_terminal_id),
                hook_type: Some(bg_hook_type.as_str().to_string()),
            },
        );

        // If setup completed, auto-send queued messages
        // (the frontend handles this via the setup-hook event listener)
    });

    Ok(result)
}

/// The setup hook a task runs, given the project's: the same hook, except in an
/// existing directory. That directory is the user's own and gets no setup.
/// Task creation and restoration both ask this once, and use the answer for
/// the hook's account env as well as for `spawn_setup_hook`.
pub fn setup_hook_to_run(existing_directory: bool, setup_hook: &str) -> &str {
    if existing_directory {
        ""
    } else {
        setup_hook
    }
}

/// Run a setup hook in the background via PTY, emitting events to the frontend.
/// Shared by task creation and task restoration. `project_env` is what
/// `hook_account_env` found for `setup_hook`, resolved by the caller before it
/// created anything.
#[allow(clippy::too_many_arguments)]
pub fn spawn_setup_hook(
    app: &AppHandle,
    pty_map: &crate::pty::ActivePtyMap,
    hook_pty_map: &HookPtyMap,
    setup_in_progress: &SetupInProgress,
    task_id: &str,
    worktree_path: &str,
    setup_hook: &str,
    port_offset: i64,
    repo_path: &str,
    project_env: EnvPatch,
) {
    if setup_hook.is_empty() {
        return;
    }

    if let Err(e) = spawn_hook_pty(
        app,
        pty_map,
        hook_pty_map,
        setup_in_progress,
        task_id,
        worktree_path,
        setup_hook,
        HookType::Setup,
        port_offset,
        repo_path,
        project_env,
    ) {
        eprintln!("[verun] failed to spawn setup hook PTY: {e}");
        // Fall back: emit failed event so frontend isn't stuck
        let _ = app.emit(
            "setup-hook",
            crate::stream::SetupHookEvent {
                task_id: task_id.to_string(),
                status: "failed".to_string(),
                error: Some(e),
                terminal_id: None,
                hook_type: Some("setup".to_string()),
            },
        );
    }
}

pub fn get_active_session_ids(active: &ActiveMap) -> Vec<String> {
    active
        .iter()
        .filter(|e| e.value().busy.load(Ordering::SeqCst))
        .map(|e| e.key().clone())
        .collect()
}

// ---------------------------------------------------------------------------
// Pending tool approval requests
// ---------------------------------------------------------------------------

/// Response from the frontend for a tool approval request.
/// For normal tools: behavior is "allow" or "deny".
/// For AskUserQuestion: behavior is "allow" and updated_input contains the answers.
/// For deny: `message` carries the user's reason (e.g. plan-viewer feedback)
/// so Claude can continue the turn with that context instead of seeing a
/// generic "user denied" placeholder.
pub struct ApprovalResponse {
    pub behavior: String,
    pub updated_input: Option<serde_json::Value>,
    pub message: Option<String>,
}

/// Stored metadata for a pending approval so it can be re-emitted on frontend reload
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingApprovalEntry {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub tool_input: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<crate::claude_control::ApprovalPrompt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// request_id → oneshot sender waiting for user's approval decision
pub type PendingApprovals = Arc<DashMap<String, oneshot::Sender<ApprovalResponse>>>;
/// request_id → metadata for re-emitting on frontend reload
pub type PendingApprovalMeta = Arc<DashMap<String, PendingApprovalEntry>>;

pub fn new_pending_approvals() -> PendingApprovals {
    Arc::new(DashMap::new())
}

pub fn new_pending_approval_meta() -> PendingApprovalMeta {
    Arc::new(DashMap::new())
}

/// request_id → oneshot channel awaiting a matching `control_response` from the CLI.
/// Used by IPC callers that issue `control_request`s (interrupt, get_context_usage, ...)
/// and need to correlate the async reply.
pub type PendingControlResponses =
    Arc<DashMap<String, oneshot::Sender<Result<serde_json::Value, String>>>>;

pub fn new_pending_control_responses() -> PendingControlResponses {
    Arc::new(DashMap::new())
}

/// Best-effort graceful shutdown of a claude CLI subprocess. Matches the cadence
/// the official claude-agent-sdk-python uses: EOF on stdin, then a 5s grace,
/// then SIGTERM + 5s, then SIGKILL.
///
/// Why: hard SIGKILL interrupts the CLI mid-write of its session JSONL file,
/// causing the last assistant message to be lost on `--resume` (python-sdk #625/#729).
pub async fn graceful_shutdown(
    child: &mut ManagedChild,
    stdin: &Arc<TokioMutex<Option<AgentStdin>>>,
) {
    // 1. Drop stdin to send EOF — lets the CLI flush its transcript and exit cleanly.
    {
        let mut guard = stdin.lock().await;
        drop(guard.take());
    }

    // 2. Wait up to 5s for natural exit.
    if tokio::time::timeout(Duration::from_secs(5), child.wait_exit_code())
        .await
        .is_ok()
    {
        child.remove_meta();
        return;
    }

    // 3. SIGTERM.
    #[cfg(unix)]
    {
        child.send_sigterm();
        if tokio::time::timeout(Duration::from_secs(5), child.wait_exit_code())
            .await
            .is_ok()
        {
            child.remove_meta();
            return;
        }
    }

    // 4. SIGKILL / Shim shutdown as last resort.
    child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait_exit_code()).await;
    child.remove_meta();
}

// ---------------------------------------------------------------------------
// Task lifecycle
// ---------------------------------------------------------------------------

pub struct CreateTaskParams {
    pub project_id: String,
    pub repo_path: String,
    pub base_branch: String,
    pub setup_hook: String,
    pub port_offset: i64,
    pub from_task_window: bool,
    pub agent_type: String, // flows to the first session, not stored on the task
    /// The first session's account (`None`: Default). Resolved by the caller.
    pub account_id: Option<String>,
    pub source_window: String,
    pub directory: Option<String>,
}

pub async fn create_task(
    app: &AppHandle,
    db_tx: &DbWriteTx,
    pty_map: &crate::pty::ActivePtyMap,
    hook_pty_map: &HookPtyMap,
    setup_in_progress: &SetupInProgress,
    params: CreateTaskParams,
) -> Result<(Task, Session), String> {
    let CreateTaskParams {
        project_id,
        repo_path,
        base_branch,
        setup_hook,
        port_offset,
        from_task_window,
        agent_type,
        account_id,
        source_window,
        directory,
    } = params;
    let existing_directory = directory.is_some();
    let hook = setup_hook_to_run(existing_directory, &setup_hook);
    // Before the lock and the worktree: if the project's accounts can't be read
    // the call fails with nothing created, and the lock isn't held while the
    // keychain answers.
    let project_env = hook_account_env(app, &project_id, hook).await?;
    let _workspace_guard = crate::workspace::LIFECYCLE_LOCK.lock().await;
    let id = Uuid::new_v4().to_string();
    let mut branch = generate_branch_name(&repo_path);
    let now = epoch_ms();

    // Phase 1: Create worktree only (fast — git ops)
    let mut is_git = true;
    let worktree_path = if let Some(path) = directory {
        let info = tokio::task::spawn_blocking(move || crate::workspace::inspect_directory(&path))
            .await
            .map_err(|e| e.to_string())??;
        branch = info.branch;
        is_git = info.is_git;
        info.path
    } else {
        let rp = repo_path.clone();
        let br = branch.clone();
        let bb = base_branch;
        tokio::task::spawn_blocking(move || worktree::create_worktree(&rp, &br, &bb))
            .await
            .map_err(|e| format!("Join error: {e}"))??
    };

    // Write per-task verun MCP config under the app data dir (never the
    // project worktree, so committed `.mcp.json` files are left untouched).
    // Claude Code picks it up via `--mcp-config <path>` on session spawn.
    // Failure is non-fatal — task creation shouldn't break if the relay/socket
    // can't be resolved. Unix only: the MCP server uses Unix domain sockets,
    // so we skip on Windows.
    #[cfg(unix)]
    {
        let app_data = app.state::<crate::blob::AppDataDir>().0.clone();
        let socket_path = mcp::socket_path(&app_data);
        match mcp::relay_binary_path() {
            Ok(relay) => {
                if let Err(e) = mcp::write_verun_mcp_config(&app_data, &id, &socket_path, &relay) {
                    eprintln!("[verun] failed to write verun mcp config for task {id}: {e}");
                }
                if let Err(e) =
                    mcp::pre_approve_verun_in_claude_settings(std::path::Path::new(&worktree_path))
                {
                    eprintln!("[verun] failed to pre-approve verun in claude settings: {e}");
                }
            }
            Err(e) => eprintln!("[verun] could not resolve relay binary path: {e}"),
        }
    }

    let task = Task {
        id,
        project_id,
        name: None,
        worktree_path: worktree_path.clone(),
        branch,
        created_at: now,
        merge_base_sha: None,
        port_offset,
        archived: false,
        archived_at: None,
        last_commit_message: None,
        parent_task_id: None,
        agent_type: agent_type.clone(),
        last_pushed_sha: None,
        existing_directory,
        is_git,
    };

    // Persist both records atomically before the first prompt can be sent.
    let session = new_session(task.id.clone(), agent_type, None, account_id);
    let (done, ready) = tokio::sync::oneshot::channel();
    db_tx
        .send(db::DbWrite::InsertTaskWithSession {
            task: Box::new(task.clone()),
            session: Box::new(session.clone()),
            lines: vec![],
            done,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;
    ready.await.map_err(|e| format!("DB write failed: {e}"))??;
    let _ = app.emit("session-created", &session);

    // Notify all windows about the new task so other windows can reload.
    // The source window skips the reload since it already has the task from
    // the IPC response — this avoids a race where the DB write queue hasn't
    // yet applied InsertTask and the reload would drop the new task.
    let _ = app.emit(
        "task-created",
        serde_json::json!({
            "taskId": task.id,
            "projectId": task.project_id,
            "sourceWindow": source_window,
        }),
    );

    // If created from a task window, also mark it as windowed BEFORE spawning the hook
    // so the main window knows to ignore this task's setup events
    if from_task_window {
        let _ = app.emit(
            "task-window-changed",
            serde_json::json!({ "taskId": task.id, "open": true }),
        );
    }

    // Phase 2: Run setup hook in background (if non-empty)
    spawn_setup_hook(
        app,
        pty_map,
        hook_pty_map,
        setup_in_progress,
        &task.id,
        &worktree_path,
        hook,
        port_offset,
        &repo_path,
        project_env,
    );

    Ok((task, session))
}

/// The destroy hook that removing a task runs, given the project's: the same
/// hook, unless the user skipped it or the task's workspace is not cleaned up
/// with it, which is all the hook is for. An existing directory is never
/// cleaned up, and neither is a worktree another task still uses.
fn destroy_hook_to_run(
    destroy_hook: &str,
    skip_destroy_hook: bool,
    cleanup_workspace: bool,
) -> &str {
    if skip_destroy_hook || !cleanup_workspace {
        ""
    } else {
        destroy_hook
    }
}

/// Whether removing any of `tasks` can clean its workspace up, judged without
/// the workspace lock. A task in an existing directory never does, and no task
/// at all has nothing to clean. A worktree that another task shares is only
/// found under the lock, so such a task still counts here: the destroy hook may
/// then not run, but its env was worth reading.
fn any_workspace_cleaned_up(tasks: &[Task]) -> bool {
    tasks
        .iter()
        .any(|task| crate::workspace::allows_cleanup(task.existing_directory, 0))
}

/// `project_env` is the account env the destroy hook runs with over Verun's
/// own vars: `destroy_hook_account_env`, resolved by the caller before the
/// workspace lock is taken.
#[allow(clippy::too_many_arguments)]
pub async fn delete_task(
    app: &AppHandle,
    pool: &SqlitePool,
    db_tx: &DbWriteTx,
    active: &ActiveMap,
    repo_path: &str,
    task: &Task,
    destroy_hook: &str,
    project_env: &EnvPatch,
    delete_branch: bool,
    skip_destroy_hook: bool,
) -> Result<(), String> {
    let _workspace_guard = crate::workspace::LIFECYCLE_LOCK.lock().await;
    let other_paths: Vec<String> =
        sqlx::query_scalar("SELECT worktree_path FROM tasks WHERE id != ?")
            .bind(&task.id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    let path = task.worktree_path.clone();
    let shared =
        tokio::task::spawn_blocking(move || crate::workspace::has_other_users(&path, &other_paths))
            .await
            .map_err(|e| e.to_string())?;
    let cleanup_workspace =
        crate::workspace::allows_cleanup(task.existing_directory, i64::from(shared));

    // Kill active processes belonging to THIS task only - never sessions on other tasks.
    let task_session_ids = db::list_all_session_ids_for_task(pool, &task.id)
        .await
        .unwrap_or_default();
    let active_ids = active.iter().map(|e| e.key().clone());
    for sid in active_session_ids_for_task(active_ids, &task_session_ids) {
        abort_message(app, db_tx, active, &sid).await?;
    }

    // Close any PTY terminals for this task (including Claude PTYs, which need
    // their tail + driver torn down before the worktree is deleted so the
    // on-disk JSONL stops being tailed).
    if let Some(pty_map) = app.try_state::<crate::pty::ActivePtyMap>() {
        let task_id = task.id.clone();
        let map = pty_map.inner().clone();
        let ct_map = app
            .try_state::<crate::claude_terminal::ClaudeTerminalMap>()
            .map(|s| s.inner().clone());
        let _ = tokio::task::spawn_blocking(move || match ct_map {
            Some(ct) => crate::claude_terminal::close_all_for_task(&map, &ct, &task_id),
            None => crate::pty::close_all_for_task(&map, &task_id),
        })
        .await;
    }

    // Clean up hook tracking
    if let Some(hook_map) = app.try_state::<HookPtyMap>() {
        hook_map.remove(&task.id);
    }

    let rp = repo_path.to_string();
    let wtp = task.worktree_path.clone();
    let hook = destroy_hook_to_run(destroy_hook, skip_destroy_hook, cleanup_workspace).to_string();
    let branch = task.branch.clone();
    let env = worktree::task_env(task.port_offset, repo_path, project_env.clone());
    let _ = tokio::task::spawn_blocking(move || -> Result<(), String> {
        if !hook.is_empty() {
            if let Err(e) = worktree::run_hook(&wtp, &hook, &env) {
                eprintln!("[verun] destroy hook failed: {e}");
            }
        }
        if cleanup_workspace {
            worktree::delete_worktree(&rp, &wtp)?;
        }
        if cleanup_workspace && delete_branch {
            if let Err(e) = worktree::delete_branch(&rp, &branch) {
                eprintln!("[verun] branch delete failed: {e}");
            }
        }
        Ok(())
    })
    .await;

    db_tx
        .send(db::DbWrite::DeleteTask {
            id: task.id.clone(),
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    let _ = app.emit(
        "task-removed",
        serde_json::json!({ "taskId": task.id, "reason": "deleted" }),
    );

    Ok(())
}

/// `project_env` is the account env the destroy hook runs with over Verun's
/// own vars: `destroy_hook_account_env`, resolved by the caller before the
/// workspace lock is taken.
#[allow(clippy::too_many_arguments)]
pub async fn archive_task(
    app: &AppHandle,
    pool: &SqlitePool,
    db_tx: &DbWriteTx,
    active: &ActiveMap,
    task: &Task,
    destroy_hook: &str,
    project_env: &EnvPatch,
    repo_path: &str,
    skip_destroy_hook: bool,
) -> Result<(), String> {
    let workspace_guard = crate::workspace::LIFECYCLE_LOCK.lock().await;
    let other_paths: Vec<String> =
        sqlx::query_scalar("SELECT worktree_path FROM tasks WHERE id != ?")
            .bind(&task.id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
    let path = task.worktree_path.clone();
    let shared =
        tokio::task::spawn_blocking(move || crate::workspace::has_other_users(&path, &other_paths))
            .await
            .map_err(|e| e.to_string())?;
    let cleanup_workspace =
        crate::workspace::allows_cleanup(task.existing_directory, i64::from(shared));

    // Kill active processes belonging to THIS task only - never sessions on other tasks.
    let task_session_ids = db::list_all_session_ids_for_task(pool, &task.id)
        .await
        .unwrap_or_default();
    let active_ids = active.iter().map(|e| e.key().clone());
    for sid in active_session_ids_for_task(active_ids, &task_session_ids) {
        abort_message(app, db_tx, active, &sid).await?;
    }

    // Close any PTY terminals for this task (including Claude PTYs, which need
    // their tail + driver torn down before the worktree is archived).
    if let Some(pty_map) = app.try_state::<crate::pty::ActivePtyMap>() {
        let task_id = task.id.clone();
        let map = pty_map.inner().clone();
        let ct_map = app
            .try_state::<crate::claude_terminal::ClaudeTerminalMap>()
            .map(|s| s.inner().clone());
        let _ = tokio::task::spawn_blocking(move || match ct_map {
            Some(ct) => crate::claude_terminal::close_all_for_task(&map, &ct, &task_id),
            None => crate::pty::close_all_for_task(&map, &task_id),
        })
        .await;
    }

    // Clean up hook tracking
    if let Some(hook_map) = app.try_state::<HookPtyMap>() {
        hook_map.remove(&task.id);
    }

    // Flip the archive flag and notify listeners immediately. The destroy
    // hook + last-commit-message capture run in the background — the user
    // gets instant feedback (window closes, sidebar updates) and the hook's
    // exit status no longer blocks UI.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;

    db_tx
        .send(db::DbWrite::ArchiveTask {
            id: task.id.clone(),
            archived_at: now,
            last_commit_message: None,
        })
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    let _ = app.emit(
        "task-removed",
        serde_json::json!({ "taskId": task.id, "reason": "archived" }),
    );

    let rp = task.worktree_path.clone();
    let branch = "HEAD".to_string();
    let hook = destroy_hook_to_run(destroy_hook, skip_destroy_hook, cleanup_workspace).to_string();
    let wtp = task.worktree_path.clone();
    let env = worktree::task_env(task.port_offset, repo_path, project_env.clone());
    let task_id = task.id.clone();
    let db_tx_bg = db_tx.clone();
    tokio::spawn(async move {
        let _workspace_guard = workspace_guard;
        let last_commit_message = tokio::task::spawn_blocking(move || {
            if !hook.is_empty() {
                if let Err(e) = worktree::run_hook(&wtp, &hook, &env) {
                    eprintln!("[verun] destroy hook failed: {e}");
                }
            }
            worktree::last_commit_message(&rp, &branch)
        })
        .await
        .unwrap_or(None);

        if last_commit_message.is_some() {
            let _ = db_tx_bg
                .send(db::DbWrite::SetLastCommitMessage {
                    id: task_id,
                    msg: last_commit_message,
                })
                .await;
        }
    });

    Ok(())
}

// ---------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------

pub(crate) fn new_session(
    task_id: String,
    agent_type: String,
    model: Option<String>,
    account_id: Option<String>,
) -> Session {
    Session {
        id: Uuid::new_v4().to_string(),
        task_id,
        name: None,
        resume_session_id: None,
        status: "idle".to_string(),
        started_at: epoch_ms(),
        ended_at: None,
        total_cost: 0.0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        parent_session_id: None,
        forked_at_message_uuid: None,
        agent_type,
        model,
        closed_at: None,
        account_id,
    }
}

/// Create a new session record (no process spawned yet — that happens on send_message)
///
/// `account_id` is the account the session runs on for life (`None`: Default);
/// callers resolve it with `accounts::service::resolve_new_session_account`.
pub async fn create_session(
    app: &AppHandle,
    db_tx: &DbWriteTx,
    task_id: String,
    agent_type: String,
    model: Option<String>,
    account_id: Option<String>,
) -> Result<Session, String> {
    let session = new_session(task_id, agent_type, model, account_id);

    db_tx
        .send(db::DbWrite::CreateSession(session.clone()))
        .await
        .map_err(|e| format!("DB write failed: {e}"))?;

    let _ = app.emit("session-created", &session);

    Ok(session)
}

/// A file attachment in resolved (bytes-loaded) form. Constructed from an
/// `AttachmentRef` by reading the blob store; never crosses the IPC wire as
/// frontend → backend (frontend sends refs only). Carries `hash` + `size`
/// alongside the bytes so persistence layers can re-emit refs without going
/// back to the DB.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub hash: String,
    pub name: String,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub size: i64,
}

/// A user turn as an agent receives it. Text attachments (e.g. a handoff
/// packet) are inlined into the prompt, because no harness takes them as
/// files; images stay attachments. The chat keeps showing the message and the
/// attachment chips: this is only the wire form.
pub(crate) struct AgentPrompt {
    pub text: String,
    pub images: Vec<Attachment>,
}

fn is_text_mime(mime: &str) -> bool {
    mime.starts_with("text/") || mime == "application/json"
}

pub(crate) fn agent_prompt(message: &str, attachments: &[Attachment]) -> AgentPrompt {
    let mut parts: Vec<String> = Vec::new();
    if !message.trim().is_empty() {
        parts.push(message.to_string());
    }
    let mut images = Vec::new();
    for a in attachments {
        if a.mime_type.starts_with("image/") {
            images.push(a.clone());
        } else if is_text_mime(&a.mime_type) {
            let body = String::from_utf8_lossy(&a.data);
            parts.push(format!(
                "<attachment name=\"{}\">\n{}\n</attachment>",
                a.name,
                body.trim_end()
            ));
        }
        // Other binaries: no harness takes them, so they are left out.
    }
    AgentPrompt {
        text: parts.join("\n\n"),
        images,
    }
}

impl AgentPrompt {
    /// The images as `data:` URLs, for the RPC harnesses.
    pub fn image_data_urls(&self) -> Vec<String> {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        self.images
            .iter()
            .map(|a| format!("data:{};base64,{}", a.mime_type, STANDARD.encode(&a.data)))
            .collect()
    }
}

/// Wire shape for attachments — what the frontend sends in `send_message`
/// and what is persisted as JSON in `verun_user_message` NDJSON lines and
/// `Step.attachments_json`. Bytes live in the blob store, addressed by
/// `hash`. Mirrors `AttachmentRef` in `src/types/index.ts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentRef {
    pub hash: String,
    pub mime_type: String,
    pub name: String,
    pub size: i64,
}

/// Resolve a slice of refs into `Attachment`s by reading bytes from the blob
/// store. Errors out on the first missing blob — refs and bytes are expected
/// to stay consistent because every persisted ref was created via
/// `blob::write_blob` and ref counting prevents GC of in-use blobs.
pub async fn resolve_attachments(
    refs: &[AttachmentRef],
    app_data_dir: &std::path::Path,
) -> Result<Vec<Attachment>, String> {
    let mut out = Vec::with_capacity(refs.len());
    for r in refs {
        let bytes = crate::blob::read_blob_bytes(app_data_dir, &r.hash).await?;
        out.push(Attachment {
            hash: r.hash.clone(),
            name: r.name.clone(),
            mime_type: r.mime_type.clone(),
            data: bytes,
            size: r.size,
        });
    }
    Ok(out)
}

pub struct SendMessageParams {
    pub session_id: String,
    pub task_id: String,
    pub project_id: String,
    pub worktree_path: String,
    pub repo_path: String,
    pub port_offset: i64,
    pub trust_level: TrustLevel,
    pub message: String,
    pub resume_session_id: Option<String>,
    pub attachments: Vec<Attachment>,
    pub model: Option<String>,
    pub plan_mode: bool,
    pub thinking_mode: bool,
    pub fast_mode: bool,
    pub task_name: Option<String>,
    pub agent_type: String,
    /// The session's account (`None`: Default), copied from its row (or from
    /// the in-memory session when the row may not be written yet) so a spawn
    /// needn't read it again.
    pub account_id: Option<String>,
    /// `true` when the message did NOT originate from the UI (e.g. an
    /// agent calling `verun_send_message` over MCP). The UI optimistically
    /// inserts its own user message on submit; external messages need an
    /// explicit `session-output` event so the active view picks them up.
    pub external: bool,
    /// Set only when the wakeup scheduler is firing a `ScheduleWakeup`
    /// follow-up (issue #230). Threaded through to the persisted user
    /// message so the chat renders a wakeup marker rather than a green
    /// user bubble. UI and MCP sends always leave this `None`.
    pub wakeup_reason: Option<String>,
}

/// Send a message to the agent's CLI in this session's worktree.
///
/// Two paths, both trait-driven:
/// * **Fast path** (persistent agent, process already alive): encode the
///   user message via `agent.encode_stream_user_message` and write it to
///   the existing stdin. No spawn, no cold start.
/// * **Spawn path** (no live process, or non-persistent agent): check the
///   session's account, then name the task, save the message, build the
///   command, spawn the child, and hand off to `spawn_session_process`
///   (`run_spawn_path`). An account that can't be used fails the send before
///   anything is saved.
#[allow(clippy::too_many_arguments)]
pub async fn send_message(
    app: AppHandle,
    db_tx: &DbWriteTx,
    active: ActiveMap,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    pending_control_responses: PendingControlResponses,
    params: SendMessageParams,
) -> Result<(), String> {
    let SendMessageParams {
        session_id,
        task_id,
        project_id,
        worktree_path,
        repo_path,
        port_offset,
        trust_level,
        message,
        resume_session_id,
        attachments,
        model,
        plan_mode,
        thinking_mode,
        fast_mode,
        task_name,
        agent_type,
        account_id,
        external,
        wakeup_reason,
    } = params;
    let agent = AgentKind::parse(&agent_type).implementation();
    let is_first_turn = resume_session_id.as_ref().is_none_or(|s| s.is_empty());
    let _session = lock_session(&session_id).await;

    // A manual user send supersedes any pending scheduled wakeup for this session.
    if !external {
        let _ = db_tx
            .send(db::DbWrite::CancelPendingWakeupsForSession {
                session_id: session_id.clone(),
            })
            .await;
        let _ = app.emit(
            "wakeup-changed",
            crate::wakeup::WakeupChangedEvent {
                session_id: session_id.clone(),
                wakeup: None,
            },
        );
    }

    // A Claude terminal open on this session holds its own in-memory history.
    // Retire it (and any chat process warmed before its turns) so this turn
    // resumes from the transcript instead of forking it.
    if matches!(AgentKind::parse(&agent_type), AgentKind::Claude) {
        crate::session_handover::hand_over_to_chat(&app, &active, &session_id).await?;
    }

    // ── Fast path: persistent agent with a live, idle process in `active` ──
    //
    // Three sub-decisions, evaluated against the `ActiveProcess` entry:
    //   1. Dead / missing   → fall through to spawn path.
    //   2. Busy             → error ("already processing").
    //   3. Effort changed   → kill and respawn (Claude CLI only accepts
    //                         `--effort` at spawn, no mid-session control).
    //   4. Mode/model diff  → write `set_model` / `set_permission_mode`
    //                         control_request frames before the user message.
    if agent.persists_across_turns() {
        enum FastPath {
            Go {
                stdin: Arc<TokioMutex<Option<AgentStdin>>>,
                busy: Arc<AtomicBool>,
                aborted_turn: Arc<AtomicBool>,
                set_permission_mode: Option<&'static str>,
                send_set_model: bool,
            },
            GoRpc {
                stdin: Arc<TokioMutex<Option<AgentStdin>>>,
                busy: Arc<AtomicBool>,
                thread_id: String,
                pending: crate::agent::rpc::PendingRpcResponses,
                next_id: Arc<AtomicI64>,
                current_turn_id: Arc<TokioMutex<Option<String>>>,
                events_tx: tokio::sync::mpsc::UnboundedSender<crate::agent::rpc::RpcEvent>,
                session_meta: Arc<TokioMutex<serde_json::Value>>,
                send_set_model: bool,
                send_set_mode: bool,
            },
            Respawn,
            Spawn,
        }

        let decision = {
            if let Some(mut entry) = active.get_mut(&session_id) {
                let alive = entry.child.is_alive();
                let busy_now = entry.busy.load(Ordering::SeqCst);
                // The live tier: `set_trust_level` updates it at once, the
                // DB this turn's `trust_level` was read from a moment later.
                let want_mode = want_permission_mode(
                    &*agent,
                    TrustLevel::from_atomic(&entry.trust_level),
                    plan_mode,
                );
                if !alive {
                    drop(entry);
                    active.remove(&session_id);
                    FastPath::Spawn
                } else if busy_now {
                    return Err("Session is already processing a message".to_string());
                } else if entry.current_thinking_mode != thinking_mode
                    || entry.current_fast_mode != fast_mode
                {
                    drop(entry);
                    FastPath::Respawn
                } else if agent.uses_rpc() {
                    let thread_id = entry.rpc_session_id.clone().ok_or_else(|| {
                        "Codex RPC session missing thread id — cannot reuse process".to_string()
                    })?;
                    let pending = entry.rpc_pending.clone().ok_or_else(|| {
                        "Codex RPC session missing pending map — cannot reuse process".to_string()
                    })?;
                    let next_id = entry.rpc_next_id.clone().ok_or_else(|| {
                        "Codex RPC session missing request id counter — cannot reuse process"
                            .to_string()
                    })?;
                    let current_turn_id = entry.rpc_current_turn_id.clone().ok_or_else(|| {
                        "RPC session missing current-turn slot — cannot reuse process".to_string()
                    })?;
                    let events_tx = entry.rpc_events_tx.clone().ok_or_else(|| {
                        "RPC session missing event sink — cannot reuse process".to_string()
                    })?;
                    let session_meta = entry.rpc_session_meta.clone().ok_or_else(|| {
                        "RPC session missing metadata slot — cannot reuse process".to_string()
                    })?;
                    let send_set_mode = entry.current_permission_mode != want_mode;
                    let send_set_model = entry.current_model != model;
                    entry.current_permission_mode = want_mode.to_string();
                    entry.current_model.clone_from(&model);
                    FastPath::GoRpc {
                        stdin: entry.stdin.clone(),
                        busy: entry.busy.clone(),
                        thread_id,
                        pending,
                        next_id,
                        current_turn_id,
                        events_tx,
                        session_meta,
                        send_set_model,
                        send_set_mode,
                    }
                } else {
                    let sync = mode_sync(
                        &entry.current_permission_mode,
                        want_mode,
                        entry.current_model != model,
                    );
                    if sync.set_permission_mode {
                        entry.current_permission_mode = want_mode.to_string();
                    }
                    if sync.set_model {
                        entry.current_model.clone_from(&model);
                    }
                    FastPath::Go {
                        stdin: entry.stdin.clone(),
                        busy: entry.busy.clone(),
                        aborted_turn: entry.aborted_turn.clone(),
                        set_permission_mode: sync.set_permission_mode.then_some(want_mode),
                        send_set_model: sync.set_model,
                    }
                }
            } else {
                FastPath::Spawn
            }
        };

        if matches!(decision, FastPath::Go { .. } | FastPath::GoRpc { .. }) {
            refuse_unusable_account(
                app.state::<SqlitePool>().inner(),
                &active,
                &session_id,
                &agent_type,
                account_id.as_deref(),
            )
            .await?;
        }

        match decision {
            FastPath::Go {
                stdin,
                busy,
                aborted_turn,
                set_permission_mode,
                send_set_model,
            } => {
                let prompt = agent_prompt(&message, &attachments);
                let user_bytes = agent.encode_stream_user_message(&prompt.text, &prompt.images)?;
                if agent.kind() == AgentKind::Claude {
                    crate::transcript_source::claim_input(&app, &session_id, &user_bytes);
                }
                persist_verun_user_message(
                    &app,
                    db_tx,
                    &session_id,
                    &message,
                    &attachments,
                    plan_mode,
                    thinking_mode,
                    fast_mode,
                    external,
                    wakeup_reason.clone(),
                )
                .await;
                spawn_session_title_generation(
                    app.clone(),
                    db_tx.clone(),
                    session_id.clone(),
                    task_id.clone(),
                    project_id.clone(),
                    agent_type.clone(),
                    account_id.clone(),
                    message.clone(),
                    worktree_path.clone(),
                    is_first_turn,
                    task_name.is_none(),
                );
                // Control requests must complete before the user message: the
                // CLI applies mode/model changes only after ACKing. Writing the
                // user message first (or before the ACK arrives) can race the
                // switch, leaving Claude running the previous mode/model.
                // The model goes first: auto mode depends on it.
                if send_set_model {
                    let req_id = new_control_request_id();
                    let bytes = agent.encode_stream_set_model(&req_id, model.as_deref())?;
                    await_control_ack(
                        &stdin,
                        &pending_control_responses,
                        &req_id,
                        &bytes,
                        "set_model",
                    )
                    .await?;
                }
                if let Some(mode) = set_permission_mode {
                    let applied =
                        apply_permission_mode(&stdin, &pending_control_responses, &*agent, mode)
                            .await?;
                    if let ModeApplied::FellBack { reason } = applied {
                        stream::emit_auto_mode_unavailable(&app, &session_id, Some(reason));
                    }
                }
                write_to_stdin(&stdin, &user_bytes).await?;
                aborted_turn.store(false, Ordering::SeqCst);
                busy.store(true, Ordering::SeqCst);
                let _ = db_tx
                    .send(db::DbWrite::UpdateSessionStatus {
                        id: session_id.clone(),
                        status: "running".to_string(),
                    })
                    .await;
                let _ = app.emit(
                    "session-status",
                    stream::SessionStatusEvent {
                        session_id,
                        status: "running".to_string(),
                        error: None,
                    },
                );
                return Ok(());
            }
            FastPath::GoRpc {
                stdin,
                busy,
                thread_id,
                pending,
                next_id,
                current_turn_id,
                events_tx,
                session_meta,
                send_set_model,
                send_set_mode,
            } => {
                use crate::agent::rpc;
                persist_verun_user_message(
                    &app,
                    db_tx,
                    &session_id,
                    &message,
                    &attachments,
                    plan_mode,
                    thinking_mode,
                    fast_mode,
                    external,
                    wakeup_reason.clone(),
                )
                .await;
                spawn_session_title_generation(
                    app.clone(),
                    db_tx.clone(),
                    session_id.clone(),
                    task_id.clone(),
                    project_id.clone(),
                    agent_type.clone(),
                    account_id.clone(),
                    message.clone(),
                    worktree_path.clone(),
                    is_first_turn,
                    task_name.is_none(),
                );

                let effort = effort_from_flags(thinking_mode, fast_mode);
                if send_set_model || send_set_mode {
                    let mut meta = session_meta.lock().await;
                    apply_rpc_session_config(
                        &*agent,
                        &stdin,
                        &pending,
                        &next_id,
                        &thread_id,
                        &mut meta,
                        if send_set_model { model.as_deref() } else { None },
                        if send_set_model { effort.as_deref() } else { None },
                        send_set_mode,
                        plan_mode,
                        trust_level,
                    )
                    .await?;
                }
                let prompt = agent_prompt(&message, &attachments);
                let image_urls = prompt.image_data_urls();
                let turn_id = rpc::next_request_id(&next_id);
                let turn_bytes = agent.rpc_encode_turn(
                    turn_id,
                    &crate::agent::RpcTurnParams {
                        session_id: &thread_id,
                        prompt: &prompt.text,
                        image_urls: &image_urls,
                        trust_level,
                        model: model.as_deref(),
                        effort: effort.as_deref(),
                        plan_mode,
                    },
                )?;
                // Clear the stale turn id from the previous turn before we
                // dispatch the new one — otherwise `abort_message` racing
                // ahead of `turn/start`'s response would send `turn/interrupt`
                // targeting the *previous* turn, leaving the real in-flight
                // turn running while the UI flipped to idle.
                *current_turn_id.lock().await = None;
                let turn_rx = rpc::register_pending(&pending, turn_id);
                rpc::write_frame(&stdin, &turn_bytes).await?;
                busy.store(true, Ordering::SeqCst);
                spawn_turn_start_response_watcher(
                    app.clone(),
                    db_tx.clone(),
                    session_id.clone(),
                    agent.kind(),
                    busy.clone(),
                    current_turn_id.clone(),
                    events_tx,
                    turn_rx,
                );
                let _ = db_tx
                    .send(db::DbWrite::UpdateSessionStatus {
                        id: session_id.clone(),
                        status: "running".to_string(),
                    })
                    .await;
                let _ = app.emit(
                    "session-status",
                    stream::SessionStatusEvent {
                        session_id,
                        status: "running".to_string(),
                        error: None,
                    },
                );
                return Ok(());
            }
            FastPath::Respawn => {
                if let Some((_, mut proc)) = active.remove(&session_id) {
                    graceful_shutdown(&mut proc.child, &proc.stdin).await;
                }
            }
            FastPath::Spawn => {}
        }
    }

    // ── Spawn path ──
    if active.contains_key(&session_id) {
        return Err("Session is already processing a message".to_string());
    }

    run_spawn_path(AppSpawnPath {
        app,
        db_tx: db_tx.clone(),
        active,
        pending_approvals,
        pending_approval_meta,
        pending_control_responses,
        is_first_turn,
        task_needs_name: task_name.is_none(),
        external,
        wakeup_reason,
        params: SpawnSessionParams {
            session_id,
            task_id,
            project_id,
            worktree_path,
            repo_path,
            port_offset,
            trust_level,
            resume_session_id,
            model,
            plan_mode,
            thinking_mode,
            fast_mode,
            agent_type,
            account_id,
            account_env: None,
            message,
            attachments,
            prewarm: false,
        },
    })
    .await
}

/// Persist the user's message to `output_lines` so it shows up after reload.
/// Fire-and-forget semantics (send on the write queue; errors are logged upstream).
///
/// Embeds full attachment refs (hash + mime + name + size), not just names —
/// the frontend's reload path lazy-loads bytes from the blob store via
/// `get_blob(hash)` so images survive a session reopen.
#[allow(clippy::too_many_arguments)]
async fn persist_verun_user_message(
    app: &AppHandle,
    db_tx: &DbWriteTx,
    session_id: &str,
    message: &str,
    attachments: &[Attachment],
    plan_mode: bool,
    thinking_mode: bool,
    fast_mode: bool,
    external: bool,
    wakeup_reason: Option<String>,
) {
    let refs: Vec<AttachmentRef> = attachments
        .iter()
        .map(|a| AttachmentRef {
            hash: a.hash.clone(),
            mime_type: a.mime_type.clone(),
            name: a.name.clone(),
            size: a.size,
        })
        .collect();
    let now = epoch_ms();
    let mut user_obj = serde_json::json!({
        "type": "verun_user_message",
        "text": message,
        "attachments": refs,
        "plan_mode": plan_mode,
        "thinking_mode": thinking_mode,
        "fast_mode": fast_mode,
    });
    // Record the wakeup tag in the persisted line so the chat renders the
    // marker on reload, not just on the live emit (issue #230). We always
    // include the field when set, even if the reason string is empty.
    if let Some(reason) = wakeup_reason.as_ref() {
        user_obj["wakeup_reason"] = serde_json::Value::String(reason.clone());
    }
    let user_line = user_obj.to_string();
    let _ = db_tx
        .send(db::DbWrite::InsertOutputLines {
            session_id: session_id.to_string(),
            lines: vec![(user_line, now)],
        })
        .await;
    // UI sends are already inserted optimistically by the frontend before
    // this runs; emitting again would duplicate the message. External
    // sends (MCP `verun_send_message`) need the push so the live view
    // updates without a session reload. Wakeups are always external.
    if external {
        let _ = app.emit(
            "session-output",
            stream::SessionOutputEvent {
                session_id: session_id.to_string(),
                items: vec![stream::OutputItem::UserMessage {
                    text: message.to_string(),
                    timestamp: Some(now),
                    wakeup_reason,
                }],
            },
        );
    }
}

/// Kick off the background Haiku call that names the session and task, on the
/// Claude login the session's message may go to (`session_title_env`: the
/// session's own account, or for another harness the project's Claude account).
/// When there is none, the title is a plain one cut from the message and the
/// message is sent nowhere. No-op unless there's something to name.
#[allow(clippy::too_many_arguments)]
fn spawn_session_title_generation(
    app: AppHandle,
    db_tx: DbWriteTx,
    session_id: String,
    task_id: String,
    project_id: String,
    agent_type: String,
    account_id: Option<String>,
    message: String,
    worktree_path: String,
    is_first_turn: bool,
    task_needs_name: bool,
) {
    let needs_session_name = is_first_turn && !message.is_empty();
    let needs_task_name = task_needs_name && !message.is_empty();
    if !needs_session_name && !needs_task_name {
        return;
    }
    tokio::spawn(async move {
        let env = session_title_env(&app, &project_id, &agent_type, account_id.as_deref()).await;
        if env.is_some() {
            // Only a model call starts a second claude process, so only it
            // waits for the main session to claim CPU/network first.
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        }
        if let Some(title) = session_title(&message, &worktree_path, env.as_ref()).await {
            if needs_session_name {
                let _ = db_tx
                    .send(db::DbWrite::UpdateSessionName {
                        id: session_id.clone(),
                        name: title.clone(),
                    })
                    .await;
                let _ = app.emit(
                    "session-name",
                    stream::SessionNameEvent {
                        session_id,
                        name: title.clone(),
                    },
                );
            }
            if needs_task_name {
                let _ = db_tx
                    .send(db::DbWrite::UpdateTaskName {
                        id: task_id.clone(),
                        name: title.clone(),
                    })
                    .await;
                let _ = app.emit(
                    "task-name",
                    stream::TaskNameEvent {
                        task_id,
                        name: title,
                    },
                );
            }
        }
    });
}

/// Send a `control_request` frame and block until the CLI's matching
/// `control_response` arrives. Use this when the next stdin write depends on
/// the CLI having fully applied the request (e.g. a `set_permission_mode`
/// before the user message, so Claude runs in the new mode).
async fn await_control_ack<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &PendingControlResponses,
    request_id: &str,
    bytes: &[u8],
    label: &str,
) -> Result<(), String> {
    await_control_answer(stdin, pending, request_id, bytes, label)
        .await?
        .map_err(|e| format!("{label} failed: {e}"))
}

/// `await_control_ack`, keeping a refusal apart: the outer error is a request
/// that never got an answer, the inner one the CLI's reason for refusing it.
async fn await_control_answer<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &PendingControlResponses,
    request_id: &str,
    bytes: &[u8],
    label: &str,
) -> Result<Result<(), String>, String> {
    let (tx, rx) = oneshot::channel();
    pending.insert(request_id.to_string(), tx);
    if let Err(e) = write_to_stdin(stdin, bytes).await {
        pending.remove(request_id);
        return Err(e);
    }
    match tokio::time::timeout(Duration::from_secs(5), rx).await {
        Ok(Ok(Ok(_))) => Ok(Ok(())),
        Ok(Ok(Err(e))) => Ok(Err(e)),
        Ok(Err(_)) => Err(format!("{label}: response channel dropped")),
        Err(_) => {
            pending.remove(request_id);
            Err(format!("{label}: CLI did not ACK within 5s"))
        }
    }
}

/// The CLI permission mode a turn runs in: Plan when it's on, else the base
/// mode of the task's tier (Claude: `auto` for the Auto tier).
pub(crate) fn want_permission_mode(
    agent: &dyn crate::agent::Agent,
    trust: TrustLevel,
    plan_mode: bool,
) -> &'static str {
    if plan_mode {
        "plan"
    } else {
        agent.base_permission_mode(trust)
    }
}

/// What the fast path has to tell a live process before the next turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ModeSync {
    pub set_model: bool,
    pub set_permission_mode: bool,
}

/// Decide the control requests a live process needs before the next turn,
/// from the mode Verun last asked it for and the one this turn wants.
pub(crate) fn mode_sync(current_mode: &str, want_mode: &str, model_changed: bool) -> ModeSync {
    ModeSync {
        set_model: model_changed,
        // Switching to a model auto mode doesn't support takes the CLI out of
        // auto mode, and switching back doesn't put it back in.
        set_permission_mode: current_mode != want_mode || (model_changed && want_mode == "auto"),
    }
}

/// The mode a live process switches to when its task changes tier: the new
/// tier's base mode, unless the process is in Plan, which stays on until the
/// next turn without it (leaving Plan applies the tier then).
pub(crate) fn tier_switch_mode<'a>(current_mode: &str, new_base: &'a str) -> Option<&'a str> {
    (current_mode != "plan" && current_mode != new_base).then_some(new_base)
}

/// How a `set_permission_mode` went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModeApplied {
    Applied,
    /// The CLI refused auto mode (a model it doesn't support, an admin
    /// setting), so the process runs in the default mode and Verun asks.
    FellBack { reason: String },
}

/// Switch a live process to `mode` and wait for the CLI to apply it. A
/// refused `auto` settles on the default mode instead: the CLI keeps the mode
/// it was in, which could be Plan.
async fn apply_permission_mode<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &PendingControlResponses,
    agent: &dyn crate::agent::Agent,
    mode: &str,
) -> Result<ModeApplied, String> {
    const LABEL: &str = "set_permission_mode";
    let req_id = new_control_request_id();
    let bytes = agent.encode_stream_set_permission_mode(&req_id, mode)?;
    match await_control_answer(stdin, pending, &req_id, &bytes, LABEL).await? {
        Ok(()) => Ok(ModeApplied::Applied),
        Err(reason) if mode == "auto" => {
            let req_id = new_control_request_id();
            let bytes = agent.encode_stream_set_permission_mode(&req_id, "default")?;
            await_control_ack(stdin, pending, &req_id, &bytes, LABEL).await?;
            Ok(ModeApplied::FellBack { reason })
        }
        Err(reason) => Err(format!("{LABEL} failed: {reason}")),
    }
}

/// Ask a live process to switch to `mode` without waiting for the CLI's
/// answer. For the stream reader, which reads that answer itself and so
/// can't wait on it. Returns the request id and the answer to come.
pub(crate) async fn send_permission_mode<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &PendingControlResponses,
    agent: &dyn crate::agent::Agent,
    mode: &str,
) -> Result<(String, oneshot::Receiver<Result<serde_json::Value, String>>), String> {
    let req_id = new_control_request_id();
    let bytes = agent.encode_stream_set_permission_mode(&req_id, mode)?;
    let (tx, rx) = oneshot::channel();
    pending.insert(req_id.clone(), tx);
    if let Err(e) = write_to_stdin(stdin, &bytes).await {
        pending.remove(&req_id);
        return Err(e);
    }
    Ok((req_id, rx))
}

/// Record the mode Verun asked a live process for outside `send_message`.
pub(crate) fn note_permission_mode(active: &ActiveMap, session_id: &str, mode: &str) {
    if let Some(mut process) = active.get_mut(session_id) {
        process.current_permission_mode = mode.to_string();
    }
}

/// The CLI's answer to a `set_permission_mode` nobody waits on inline.
pub(crate) type ModeAnswer = oneshot::Receiver<Result<serde_json::Value, String>>;

/// How long a tier change waits for the CLI's answer to its switch. An open
/// approval card holds the answer back until the user responds; past this,
/// the session's next turn reports the mode it runs in anyway.
pub(crate) const MODE_SWITCH_ANSWER_LIMIT: Duration = Duration::from_secs(30 * 60);

/// A `set_permission_mode` a tier change sent a live process.
#[derive(Debug)]
pub(crate) struct ModeSwitch {
    pub session_id: String,
    pub mode: &'static str,
    pub request_id: String,
    pub answer: ModeAnswer,
}

/// Move the live processes of `task_id` to the base mode of their new tier,
/// so a tier change applies to a turn already running. Processes in Plan, and
/// agents without permission modes, are left as they are.
///
/// Nothing waits for the CLI's answers, which an open approval card holds
/// back until the user responds; they are returned to be read later.
pub(crate) async fn switch_live_permission_modes(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    task_id: &str,
    trust: TrustLevel,
) -> Vec<ModeSwitch> {
    let candidates: Vec<_> = active
        .iter()
        .filter(|entry| entry.value().task_id == task_id)
        .filter(|entry| {
            let agent = entry.value().kind.implementation();
            agent.persists_across_turns() && !agent.uses_rpc()
        })
        .map(|entry| (entry.key().clone(), entry.value().kind, entry.value().stdin.clone()))
        .collect();

    let mut switches = Vec::with_capacity(candidates.len());
    for (session_id, kind, stdin) in candidates {
        let agent = kind.implementation();
        let mode = agent.base_permission_mode(trust);
        // Checked, sent and recorded while holding the process's stdin. A
        // turn records Plan first and then sends it through that stdin, so a
        // switch either sees Plan and stays out, or lands before it.
        let mut stdin_guard = stdin.lock().await;
        let Some(seen) = active
            .get(&session_id)
            .map(|process| process.current_permission_mode.clone())
        else {
            continue;
        };
        if tier_switch_mode(&seen, mode).is_none() {
            continue;
        }
        let Some(writer) = stdin_guard.as_mut() else {
            continue;
        };
        let request_id = new_control_request_id();
        let bytes = match agent.encode_stream_set_permission_mode(&request_id, mode) {
            Ok(bytes) => bytes,
            Err(e) => {
                eprintln!("[verun][{session_id}] switching to {mode}: {e}");
                continue;
            }
        };
        let (tx, answer) = oneshot::channel();
        pending.insert(request_id.clone(), tx);
        if let Err(e) = write_and_flush(writer, &bytes).await {
            pending.remove(&request_id);
            eprintln!("[verun][{session_id}] switching to {mode}: {e}");
            continue;
        }
        // Recorded unless a turn changed it meanwhile (to Plan, which then
        // follows this switch on stdin).
        if let Some(mut process) = active.get_mut(&session_id) {
            if process.current_permission_mode == seen {
                process.current_permission_mode = mode.to_string();
            }
        }
        drop(stdin_guard);
        switches.push(ModeSwitch {
            session_id,
            mode,
            request_id,
            answer,
        });
    }
    switches
}

/// What became of a mode switch whose answer nobody waited for: the CLI's
/// reason when it refused auto mode. `None` for anything else, including no
/// answer within `limit` (the request then stops being awaited).
pub(crate) async fn auto_mode_refusal(
    mode: &str,
    request_id: &str,
    answer: ModeAnswer,
    pending: &PendingControlResponses,
    limit: Duration,
) -> Option<String> {
    match tokio::time::timeout(limit, answer).await {
        Ok(Ok(Err(reason))) if mode == "auto" => Some(reason),
        Ok(Ok(Err(reason))) => {
            eprintln!("[verun] set_permission_mode {mode} refused: {reason}");
            None
        }
        Ok(_) => None,
        Err(_) => {
            pending.remove(request_id);
            None
        }
    }
}

/// Write a payload to the session's stdin, keeping the fd open afterwards.
/// Used both by the send-message fast path (user message) and abort (interrupt frame).
async fn write_to_stdin<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    bytes: &[u8],
) -> Result<(), String> {
    let mut guard = stdin.lock().await;
    let writer = guard
        .as_mut()
        .ok_or_else(|| "Session stdin is closed".to_string())?;
    write_and_flush(writer, bytes).await
}

/// `write_to_stdin` for a caller already holding the stdin lock.
async fn write_and_flush<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<(), String> {
    writer
        .write_all(bytes)
        .await
        .map_err(|e| format!("write stdin: {e}"))?;
    writer
        .flush()
        .await
        .map_err(|e| format!("flush stdin: {e}"))?;
    Ok(())
}

/// The command that starts a chat session's CLI: piped stdin, stdout and
/// stderr, run in the task's worktree.
///
/// The env is applied in a fixed order, and a later call wins over an earlier
/// one: Verun's own vars, then the session's account patch, then two guards
/// that hold whatever the account says. A Default session's patch holds only
/// the project's accounts for the other harnesses (see `session_env`), so its
/// own harness inherits Verun's env as it is.
pub(crate) fn build_agent_command(
    binary: &str,
    args: &[String],
    worktree_path: &str,
    verun_vars: Vec<(String, String)>,
    account_env: &EnvPatch,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(binary);
    cmd.args(args);
    for (k, v) in &verun_vars {
        cmd.env(k, v);
    }
    account_env.apply_to_command(&mut cmd);
    // Match claude-agent-sdk-python: strip `CLAUDECODE` (issue #573) so the spawned
    // CLI doesn't detect itself as nested, and tag the entrypoint for Anthropic telemetry.
    cmd.env_remove("CLAUDECODE");
    cmd.env("CLAUDE_CODE_ENTRYPOINT", "verun");
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .current_dir(worktree_path);
    cmd
}

struct SpawnedAgentPipes {
    child: ManagedChild,
    stdin: Option<AgentStdin>,
    stdout: AgentStdout,
    #[cfg(unix)]
    shim_context: Option<ShimSessionContext>,
}

/// Spawn an agent CLI process via the detached `verun-shim` sidecar on Unix
/// (falling back to a direct `tokio::process::Child` if the sidecar binary is
/// unavailable, e.g. in unit tests or on Windows).
#[allow(clippy::too_many_arguments)]
async fn spawn_agent_pipes(
    app: &AppHandle,
    session_id: &str,
    project_id: &str,
    agent_type: &str,
    agent_name: &str,
    binary: &str,
    args: &[String],
    worktree_path: &str,
    verun_vars: Vec<(String, String)>,
    account_id: Option<&str>,
    account_env: &EnvPatch,
    claude_home_path: Option<String>,
    keep_stdin: bool,
) -> Result<SpawnedAgentPipes, String> {
    #[cfg(unix)]
    if let (Some(shim_bin), Some(app_data)) = (
        crate::shim::shim_binary_path(),
        app.try_state::<crate::blob::AppDataDir>(),
    ) {
        let sdir = crate::shim::shim_dir(&app_data.0);
        let sock = crate::shim::socket_path_for(&sdir, session_id);
        let mut spec_env = verun_vars.clone();
        spec_env.extend(account_env.set.clone());
        spec_env.push(("CLAUDE_CODE_ENTRYPOINT".to_string(), "verun".to_string()));
        let mut env_remove = account_env.remove.clone();
        if !env_remove.iter().any(|k| k == "CLAUDECODE") {
            env_remove.push("CLAUDECODE".to_string());
        }
        let spec = crate::shim::ShimSpec {
            socket_path: sock.clone(),
            program: binary.to_string(),
            args: args.to_vec(),
            cwd: worktree_path.to_string(),
            env: spec_env,
            env_remove,
            kind: crate::shim::ShimSpawnKind::Pipe {
                close_stdin: !keep_stdin,
            },
        };
        match crate::shim::spawn_pipe_shim(&shim_bin, &sdir, session_id, &spec, keep_stdin).await {
            Ok(bundle) => {
                let mut stderr_rx = bundle.stderr;
                let name_owned = agent_name.to_string();
                let sid_owned = session_id.to_string();
                tokio::spawn(async move {
                    let mut buf = String::new();
                    while let Some(chunk) = stderr_rx.recv().await {
                        buf.push_str(&String::from_utf8_lossy(&chunk));
                        while let Some(pos) = buf.find('\n') {
                            let line = buf[..pos].trim_end();
                            if !line.is_empty() {
                                eprintln!("[verun][{name_owned}][stderr][{sid_owned}] {line}");
                            }
                            buf.drain(..=pos);
                        }
                    }
                    let tail = buf.trim_end();
                    if !tail.is_empty() {
                        eprintln!("[verun][{name_owned}][stderr][{sid_owned}] {tail}");
                    }
                });

                return Ok(SpawnedAgentPipes {
                    child: ManagedChild::Shim {
                        process: bundle.process,
                        shim_dir: sdir.clone(),
                        session_id: session_id.to_string(),
                    },
                    stdin: bundle.stdin.map(AgentStdin::Shim),
                    stdout: AgentStdout::Shim(bundle.stdout),
                    shim_context: Some(ShimSessionContext {
                        shim_dir: sdir,
                        socket_path: sock,
                        project_id: project_id.to_string(),
                        worktree_path: worktree_path.to_string(),
                        agent_type: agent_type.to_string(),
                        account_id: account_id.map(|s| s.to_string()),
                        claude_home_path,
                    }),
                });
            }
            Err(e) => {
                eprintln!("[verun][{agent_name}] shim spawn failed, falling back to direct: {e}");
            }
        }
    }

    let mut cmd = build_agent_command(binary, args, worktree_path, verun_vars, account_env);
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn {agent_name}: {e}"))?;

    let stdin = if keep_stdin {
        Some(AgentStdin::Direct(
            child
                .stdin
                .take()
                .ok_or_else(|| "Failed to capture stdin".to_string())?,
        ))
    } else {
        drop(child.stdin.take());
        None
    };
    let stdout = AgentStdout::Direct(
        child
            .stdout
            .take()
            .ok_or_else(|| "Failed to capture stdout".to_string())?,
    );
    if let Some(stderr) = child.stderr.take() {
        let name_owned = agent_name.to_string();
        let sid_owned = session_id.to_string();
        tokio::spawn(async move {
            let mut reader = tokio::io::BufReader::new(stderr);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let trimmed = line.trim_end();
                if !trimmed.is_empty() {
                    eprintln!("[verun][{name_owned}][stderr][{sid_owned}] {trimmed}");
                }
                line.clear();
            }
        });
    }

    Ok(SpawnedAgentPipes {
        child: ManagedChild::Direct(child),
        stdin,
        stdout,
        #[cfg(unix)]
        shim_context: None,
    })
}

#[cfg(unix)]
async fn write_agent_shim_meta(session_id: &str, proc: &ActiveProcess) {
    let Some(ctx) = &proc.shim_context else {
        return;
    };
    let rpc_current_turn_id = match &proc.rpc_current_turn_id {
        Some(slot) => slot.lock().await.clone(),
        None => None,
    };
    let rpc_session_meta = match &proc.rpc_session_meta {
        Some(slot) => Some(slot.lock().await.clone()),
        None => None,
    };
    let meta = crate::shim::ShimMeta::Agent(crate::shim::AgentMeta {
        session_id: session_id.to_string(),
        task_id: proc.task_id.clone(),
        project_id: ctx.project_id.clone(),
        worktree_path: ctx.worktree_path.clone(),
        agent_type: ctx.agent_type.clone(),
        account_id: ctx.account_id.clone(),
        claude_home_path: ctx.claude_home_path.clone(),
        trust_level: TrustLevel::from_atomic(&proc.trust_level)
            .as_str()
            .to_string(),
        current_permission_mode: proc.current_permission_mode.clone(),
        current_model: proc.current_model.clone(),
        current_thinking_mode: proc.current_thinking_mode,
        current_fast_mode: proc.current_fast_mode,
        busy: proc.busy.load(Ordering::SeqCst),
        socket_path: ctx.socket_path.clone(),
        rpc_session_id: proc.rpc_session_id.clone(),
        rpc_next_id: proc.rpc_next_id.as_ref().map(|a| a.load(Ordering::SeqCst)),
        rpc_current_turn_id,
        rpc_session_meta,
    });
    let _ = crate::shim::write_meta(&ctx.shim_dir, &meta);
}

/// Whether any live chat session process is un-shimmed (so restarting would stop it).
pub fn has_unshimmed_running(active: &ActiveMap) -> bool {
    active
        .iter()
        .any(|e| e.value().busy.load(Ordering::SeqCst) && !e.value().child.is_shimmed())
}

/// Detach every shimmed agent session cleanly before a live-update restart so
/// mid-turn Claude/Codex/Antigravity processes continue uninterrupted.
/// Non-shimmed fallback processes are shut down gracefully as before.
pub async fn detach_all_sessions(active: &ActiveMap) {
    let session_ids: Vec<String> = active.iter().map(|e| e.key().clone()).collect();
    let mut direct_shutdowns = tokio::task::JoinSet::new();
    for sid in session_ids {
        let Some((_, mut proc)) = active.remove(&sid) else {
            continue;
        };
        #[cfg(unix)]
        if proc.child.is_shimmed() {
            write_agent_shim_meta(&sid, &proc).await;
            proc.detached.store(true, Ordering::SeqCst);
            if let Some(stdin) = proc.stdin.lock().await.as_ref() {
                stdin.mark_detached();
            }
            let ack = proc.ack_offset.load(Ordering::SeqCst);
            proc.child.detach(Some(ack)).await;
            continue;
        }
        direct_shutdowns.spawn(async move {
            graceful_shutdown(&mut proc.child, &proc.stdin).await;
        });
    }
    direct_shutdowns.join_all().await;
}

/// Outcome of reattaching a detached agent shim on startup.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReattachOutcome {
    /// Session was gone, closed, or already exited with no unread output.
    Dropped,
    /// Reattached a persistent subprocess that was idle between turns.
    ReattachedIdle,
    /// Reattached a session that was mid-turn or had background tasks running
    /// (so its DB status should be preserved).
    ReattachedActive,
}

#[cfg(unix)]
pub(crate) fn classify_reattach_outcome(
    meta_busy: bool,
    _has_unread: bool,
    session_status: &str,
) -> ReattachOutcome {
    if meta_busy || session_status == "background" {
        ReattachOutcome::ReattachedActive
    } else {
        ReattachOutcome::ReattachedIdle
    }
}

/// Reconcile sessions read from SQLite against the authoritative in-memory
/// `ActiveMap`:
/// - Any row marked `"running"` without a live `busy` process is healed to `"idle"`.
/// - Any row NOT marked `"running"` that HAS a live `busy` process (e.g. right
///   after a live-update reattach or queued DB write) is promoted to `"running"`.
pub fn reconcile_listed_sessions(
    active: &ActiveMap,
    db_tx: &DbWriteTx,
    sessions: &mut [db::Session],
) {
    for session in sessions.iter_mut() {
        let is_busy = active
            .get(&session.id)
            .is_some_and(|proc| proc.busy.load(Ordering::SeqCst));
        if session.status == "running" && !is_busy {
            session.status = "idle".to_string();
            let _ = db_tx.try_send(db::DbWrite::UpdateSessionStatus {
                id: session.id.clone(),
                status: "idle".to_string(),
            });
        } else if session.status != "running" && is_busy {
            session.status = "running".to_string();
            let _ = db_tx.try_send(db::DbWrite::UpdateSessionStatus {
                id: session.id.clone(),
                status: "running".to_string(),
            });
        }
    }
}

/// Reattach a surviving shimmed chat session discovered on startup after a
/// live update restart.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub async fn reattach_agent_session(
    app: AppHandle,
    pool: &SqlitePool,
    db_tx: DbWriteTx,
    active: ActiveMap,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    pending_control_responses: PendingControlResponses,
    shim_dir: std::path::PathBuf,
    meta: crate::shim::AgentMeta,
) -> Result<ReattachOutcome, String> {
    // A message sent meanwhile waits for the reattach instead of starting a
    // second process.
    let _session = lock_session(&meta.session_id).await;
    // Verify the session still exists in SQLite (skip if task/session was deleted).
    let Some(session) = db::get_session(pool, &meta.session_id).await? else {
        if let Ok(bundle) = crate::shim::attach_pipe_shim(&meta.socket_path, Some(0), false).await {
            bundle.process.start_kill();
        }
        crate::shim::remove_meta_files(&shim_dir, &meta.session_id);
        return Ok(ReattachOutcome::Dropped);
    };
    if session.closed_at.is_some() {
        if let Ok(bundle) = crate::shim::attach_pipe_shim(&meta.socket_path, Some(0), false).await {
            bundle.process.start_kill();
        }
        crate::shim::remove_meta_files(&shim_dir, &meta.session_id);
        return Ok(ReattachOutcome::Dropped);
    }

    let agent = AgentKind::parse(&meta.agent_type).implementation();
    let keep_stdin = !matches!(agent.input_mode(), crate::agent::InputMode::PositionalOrStdin);
    let bundle = crate::shim::attach_pipe_shim(&meta.socket_path, None, keep_stdin).await?;

    // If the child already exited AND there are zero unread bytes buffered,
    // nothing remains to replay.
    if bundle.hello.exited && bundle.hello.ack_offset >= bundle.hello.current_offset {
        crate::shim::remove_meta_files(&shim_dir, &meta.session_id);
        return Ok(ReattachOutcome::Dropped);
    }
    let has_unread = bundle.hello.ack_offset < bundle.hello.current_offset;
    let outcome = classify_reattach_outcome(meta.busy, has_unread, &session.status);

    // Forward stderr from the reattached shim to logs.
    let mut stderr_rx = bundle.stderr;
    let err_agent = agent.display_name().to_string();
    let err_sid = meta.session_id.clone();
    tokio::spawn(async move {
        while let Some(chunk) = stderr_rx.recv().await {
            let text = String::from_utf8_lossy(&chunk);
            for line in text.lines() {
                let trimmed = line.trim_end();
                if !trimmed.is_empty() {
                    eprintln!("[verun][{err_agent}][stderr][{err_sid}] {trimmed}");
                }
            }
        }
    });

    let child = ManagedChild::Shim {
        process: bundle.process,
        shim_dir: shim_dir.clone(),
        session_id: meta.session_id.clone(),
    };
    let stdin = Arc::new(TokioMutex::new(bundle.stdin.map(AgentStdin::Shim)));
    let stdout = AgentStdout::Shim(bundle.stdout);
    let busy = Arc::new(AtomicBool::new(meta.busy));
    let aborted_turn = Arc::new(AtomicBool::new(false));
    // Ensure DB + frontend agree when a live-update reattach resumes an
    // in-flight turn (even if DB had stale status or ResetRunningSessionsExcept raced).
    if meta.busy && session.status != "running" {
        let _ = db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: meta.session_id.clone(),
                status: "running".to_string(),
            })
            .await;
        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: meta.session_id.clone(),
                status: "running".to_string(),
                error: None,
            },
        );
    }
    let trust_level_enum = TrustLevel::from_str(&meta.trust_level);
    let trust_level_atom = Arc::new(AtomicU8::new(trust_level_enum.to_u8()));
    let ack_offset = Arc::new(AtomicU64::new(bundle.hello.ack_offset));
    let detached = Arc::new(AtomicBool::new(false));
    let kind = AgentKind::parse(&meta.agent_type);
    let shim_context = Some(ShimSessionContext {
        shim_dir: shim_dir.clone(),
        socket_path: meta.socket_path.clone(),
        project_id: meta.project_id.clone(),
        worktree_path: meta.worktree_path.clone(),
        agent_type: meta.agent_type.clone(),
        account_id: meta.account_id.clone(),
        claude_home_path: meta.claude_home_path.clone(),
    });

    if agent.uses_rpc() {
        use crate::agent::rpc;
        let pending = rpc::new_pending_rpc_responses();
        let next_id = Arc::new(AtomicI64::new(meta.rpc_next_id.unwrap_or(100)));
        let current_turn_id = Arc::new(TokioMutex::new(meta.rpc_current_turn_id.clone()));
        let session_meta = Arc::new(TokioMutex::new(
            meta.rpc_session_meta.clone().unwrap_or(serde_json::Value::Null),
        ));
        let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel::<rpc::RpcEvent>();
        let ack_handle = stdout.ack_handle();
        rpc::spawn_reader_tracked(
            stdout,
            pending.clone(),
            events_tx.clone(),
            Some(ack_offset.clone()),
            ack_handle,
            Some(detached.clone()),
        );

        active.insert(
            meta.session_id.clone(),
            ActiveProcess {
                child,
                task_id: meta.task_id.clone(),
                stdin: stdin.clone(),
                busy: busy.clone(),
                aborted_turn: aborted_turn.clone(),
                trust_level: trust_level_atom.clone(),
                kind,
                current_permission_mode: meta.current_permission_mode.clone(),
                current_model: meta.current_model.clone(),
                current_thinking_mode: meta.current_thinking_mode,
                current_fast_mode: meta.current_fast_mode,
                ack_offset,
                detached: detached.clone(),
                shim_context,
                rpc_session_id: meta.rpc_session_id.clone(),
                rpc_pending: Some(pending),
                rpc_next_id: Some(next_id),
                rpc_current_turn_id: Some(current_turn_id.clone()),
                rpc_events_tx: Some(events_tx),
                rpc_session_meta: Some(session_meta),
            },
        );

        let monitor_app = app.clone();
        let monitor_db_tx = db_tx.clone();
        let monitor_sid = meta.session_id.clone();
        let monitor_tid = meta.task_id.clone();
        let monitor_active = active.clone();
        let monitor_wt = meta.worktree_path.clone();
        let monitor_agent = AgentKind::parse(&meta.agent_type).implementation();
        let monitor_detached = detached;
        tokio::spawn(async move {
            let guarded = stream::run_stream_guarded(async move {
                stream::stream_and_capture_rpc(
                    monitor_app.clone(),
                    monitor_sid.clone(),
                    monitor_tid,
                    events_rx,
                    stdin,
                    busy,
                    pending_approvals,
                    pending_approval_meta,
                    monitor_db_tx.clone(),
                    &*monitor_agent,
                    current_turn_id,
                    trust_level_atom,
                    monitor_wt.into(),
                )
                .await
            })
            .await;
            if monitor_detached.load(Ordering::SeqCst) {
                return;
            }
            let stream_result = guarded.result;
            let status = match finish_process(
            &monitor_active,
            &meta.session_id,
            &monitor_detached,
            guarded.panicked,
        )
        .await
        {
            Some(status) => status,
            None => return,
        };
            let final_status = if status == "error" { "error" } else { "idle" };
            let _ = db_tx
                .send(db::DbWrite::UpdateSessionStatus {
                    id: meta.session_id.clone(),
                    status: final_status.to_string(),
                })
                .await;
            let _ = app.emit(
                "session-status",
                stream::SessionStatusEvent {
                    session_id: meta.session_id,
                    status: final_status.to_string(),
                    error: stream_result.error,
                },
            );
        });
        return Ok(outcome);
    }

    let claude_home = session_claude_home(
        pool,
        kind,
        meta.account_id.as_deref(),
        claude_home::process_default(),
    )
    .await?;

    active.insert(
        meta.session_id.clone(),
        ActiveProcess {
            child,
            task_id: meta.task_id.clone(),
            stdin: stdin.clone(),
            busy: busy.clone(),
            aborted_turn: aborted_turn.clone(),
            trust_level: trust_level_atom.clone(),
            kind,
            current_permission_mode: meta.current_permission_mode.clone(),
            current_model: meta.current_model.clone(),
            current_thinking_mode: meta.current_thinking_mode,
            current_fast_mode: meta.current_fast_mode,
            ack_offset: ack_offset.clone(),
            detached: detached.clone(),
            shim_context,
            rpc_session_id: None,
            rpc_pending: None,
            rpc_next_id: None,
            rpc_current_turn_id: None,
            rpc_events_tx: None,
            rpc_session_meta: None,
        },
    );

    let monitor_app = app.clone();
    let monitor_db_tx = db_tx.clone();
    let monitor_sid = meta.session_id.clone();
    let monitor_tid = meta.task_id.clone();
    let monitor_active = active.clone();
    let monitor_wt = meta.worktree_path.clone();
    let monitor_agent = AgentKind::parse(&meta.agent_type).implementation();
    let monitor_account_key = accounts::account_key(&meta.agent_type, meta.account_id.as_deref());
    let monitor_detached = detached;
    let initial_cumulative_cost = if meta.agent_type == "claude" {
        db::get_session(pool, &meta.session_id)
            .await
            .ok()
            .flatten()
            .map(|s| s.total_cost)
            .unwrap_or(0.0)
    } else {
        0.0
    };
    tokio::spawn(async move {
        let guarded = stream::run_stream_guarded(stream::stream_and_capture(
            monitor_app.clone(),
            monitor_sid.clone(),
            monitor_tid,
            stdout,
            stdin,
            busy,
            aborted_turn,
            pending_approvals,
            pending_approval_meta,
            pending_control_responses,
            monitor_db_tx.clone(),
            monitor_wt,
            trust_level_atom,
            monitor_agent,
            claude_home,
            monitor_account_key,
            ack_offset,
            monitor_detached.clone(),
            initial_cumulative_cost,
        ))
        .await;
        if monitor_detached.load(Ordering::SeqCst) {
            return;
        }
        let stream_result = guarded.result;
        let status = match finish_process(
            &monitor_active,
            &monitor_sid,
            &monitor_detached,
            guarded.panicked,
        )
        .await
        {
            Some(status) => status,
            None => return,
        };
        let final_status = if status == "error" { "error" } else { "idle" };
        let _ = monitor_db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: monitor_sid.clone(),
                status: final_status.to_string(),
            })
            .await;
        let _ = monitor_app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: monitor_sid,
                status: final_status.to_string(),
                error: stream_result.error,
            },
        );
    });

    Ok(outcome)
}

/// Takes a session's process out of `active` once its output has ended, and
/// returns how it ended. `None` when it is no longer there: it was stopped on
/// purpose, or a newer process has the session (`detached` tells them apart).
///
/// The session is free for a new process as soon as it leaves `active`, so the
/// old one must not live on: one whose output reader failed is stopped, and so
/// is one that closed its output and keeps running.
async fn finish_process(
    active: &ActiveMap,
    session_id: &str,
    detached: &Arc<AtomicBool>,
    reader_failed: bool,
) -> Option<&'static str> {
    let (_, mut proc) =
        active.remove_if(session_id, |_, p| Arc::ptr_eq(&p.detached, detached))?;
    if reader_failed {
        proc.child.start_kill();
    }
    let exit_code = match tokio::time::timeout(EXIT_GRACE, proc.child.wait_exit_code()).await {
        Ok(code) => code,
        Err(_) => {
            proc.child.start_kill();
            tokio::time::timeout(EXIT_GRACE, proc.child.wait_exit_code())
                .await
                .unwrap_or(None)
        }
    };
    proc.child.remove_meta();
    eprintln!("[verun][{session_id}] exited code={exit_code:?}");
    Some(stream::map_exit_status(exit_code))
}

/// How long a process may take to end after closing its output.
const EXIT_GRACE: Duration = Duration::from_secs(3);

/// Held while a session's process is looked up and started. Without it a
/// prewarm and a send, or a send and a terminal, can both find nothing running
/// and start one each.
pub async fn lock_session(session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: std::sync::LazyLock<DashMap<String, Arc<TokioMutex<()>>>> =
        std::sync::LazyLock::new(DashMap::new);
    let lock = LOCKS.entry(session_id.to_string()).or_default().clone();
    lock.lock_owned().await
}

/// Ends helpers that lost their session to a newer one, for every session
/// reattached at startup. See [`crate::shim::retire_helpers`].
#[cfg(unix)]
pub async fn retire_stray_helpers(active: &ActiveMap, shim_dir: &std::path::Path) {
    let session_ids: Vec<String> = active.iter().map(|e| e.key().clone()).collect();
    for id in session_ids {
        let _guard = lock_session(&id).await;
        let pid = active
            .get(&id)
            .filter(|p| p.child.is_shimmed())
            .and_then(|p| p.child.id());
        if pid.is_some() {
            crate::shim::retire_helpers(shim_dir, vec![(id, pid)]).await;
        }
    }
}

/// Stops the live process of each session in `session_ids`, gracefully.
/// Sessions with none are skipped.
pub async fn stop_active_sessions(active: &ActiveMap, session_ids: &[String]) {
    for id in session_ids {
        if let Some((_, mut proc)) = active.remove(id) {
            graceful_shutdown(&mut proc.child, &proc.stdin).await;
        }
    }
}

/// Stops everything running for `session_ids`: their processes and their Claude
/// terminals.
pub async fn stop_sessions(
    active: &ActiveMap,
    pty_map: &crate::pty::ActivePtyMap,
    ct_map: &crate::claude_terminal::ClaudeTerminalMap,
    session_ids: &[String],
) {
    stop_active_sessions(active, session_ids).await;
    for id in session_ids {
        let _ = crate::claude_terminal::close_claude_terminal(
            pty_map.clone(),
            ct_map.clone(),
            id.clone(),
        )
        .await;
    }
}

/// Checks that the session's account can still run before a message goes to
/// its live process. The spawn path checks the account, but a process that
/// outlives a removal or a sign-out never goes through it. When the account
/// can't be used, the process is stopped and the error is returned in its IPC
/// form.
async fn refuse_unusable_account(
    pool: &SqlitePool,
    active: &ActiveMap,
    session_id: &str,
    agent_type: &str,
    account_id: Option<&str>,
) -> Result<(), String> {
    match accounts::service::ensure_account_usable(pool, agent_type, account_id).await {
        Ok(()) => Ok(()),
        Err(error) => {
            stop_active_sessions(active, &[session_id.to_string()]).await;
            Err(error.to_ipc())
        }
    }
}

/// The account env a session's CLI is spawned with: see
/// `accounts::service::session_env_for`. A session on an account that is
/// signed out, removed or missing fails here, before anything is spawned, with
/// the `AccountError` in its IPC form so the frontend can offer the fix. It
/// never falls back to another login.
pub async fn session_account_env(
    app: &AppHandle,
    project_id: &str,
    agent_type: &str,
    account_id: Option<&str>,
) -> Result<EnvPatch, String> {
    let secrets = app.state::<accounts::Secrets>().0.clone();
    accounts::service::session_env_for(
        app.state::<SqlitePool>().inner(),
        secrets,
        project_id,
        agent_type,
        account_id,
    )
    .await
    .map_err(|e| e.to_ipc())
}

/// The account env a project's task shells and start command run with, over
/// Verun's own vars: see `accounts::service::project_env_for`. An account that
/// can't be read (a secret the keychain won't give, a binding to an account
/// that's gone) fails here, before anything is spawned, with the `AccountError`
/// in its IPC form so the frontend can offer the fix. It never falls back to
/// another login.
pub async fn project_account_env(app: &AppHandle, project_id: &str) -> Result<EnvPatch, String> {
    let secrets = app.state::<accounts::Secrets>().0.clone();
    accounts::service::project_env_for(app.state::<SqlitePool>().inner(), secrets, project_id)
        .await
        .map_err(|e| e.to_ipc())
}

/// `project_account_env` for a hook, `hook` being its command: see
/// `accounts::service::hook_env_for`. No hook means nothing to spawn, so no env
/// is read and no account can fail it.
pub async fn hook_account_env(
    app: &AppHandle,
    project_id: &str,
    hook: &str,
) -> Result<EnvPatch, String> {
    let secrets = app.state::<accounts::Secrets>().0.clone();
    accounts::service::hook_env_for(app.state::<SqlitePool>().inner(), secrets, project_id, hook)
        .await
        .map_err(|e| e.to_ipc())
}

/// The account env for the destroy hook of `tasks`, which are being deleted or
/// archived: see `accounts::service::destroy_hook_env_for`. Unlike every other
/// spawn it cannot fail, so an account problem never blocks removing a task.
/// There is no hook to run, and so no env, when `skip_destroy_hook` is set or
/// no task's workspace is cleaned up (`any_workspace_cleaned_up`), and the
/// accounts are not read at all.
pub async fn destroy_hook_account_env(
    app: &AppHandle,
    project: &db::Project,
    tasks: &[Task],
    skip_destroy_hook: bool,
) -> EnvPatch {
    let hook = destroy_hook_to_run(
        &project.destroy_hook,
        skip_destroy_hook,
        any_workspace_cleaned_up(tasks),
    );
    let secrets = app.state::<accounts::Secrets>().0.clone();
    accounts::service::destroy_hook_env_for(
        app.state::<SqlitePool>().inner(),
        secrets,
        &project.id,
        hook,
    )
    .await
}

/// The env a spawn uses: the one its caller already resolved, else what
/// `resolve` finds.
async fn resolved_or<Fut>(
    resolved: Option<EnvPatch>,
    resolve: impl FnOnce() -> Fut,
) -> Result<EnvPatch, String>
where
    Fut: Future<Output = Result<EnvPatch, String>>,
{
    match resolved {
        Some(env) => Ok(env),
        None => resolve().await,
    }
}

/// The account env a spawn uses. `send_message` resolves it before it saves
/// anything and passes it down in `SpawnSessionParams::account_env`; a spawn
/// that got none (prewarm) resolves the session's own here.
async fn spawn_account_env(
    app: &AppHandle,
    resolved: Option<EnvPatch>,
    project_id: &str,
    agent_type: &str,
    account_id: Option<&str>,
) -> Result<EnvPatch, String> {
    resolved_or(resolved, || {
        session_account_env(app, project_id, agent_type, account_id)
    })
    .await
}

/// The steps `send_message` takes to start a new process for a message. A
/// trait only so a test can check the order they run in without an
/// `AppHandle`; `AppSpawnPath` is the real one.
trait SpawnPath: Send + Sync {
    /// The account env the process spawns with. Fails when the session's
    /// account can't be used.
    fn account_env(&self) -> impl Future<Output = Result<EnvPatch, String>> + Send;
    /// Starts naming the session and the task in the background.
    fn start_title_generation(&self);
    /// Saves the user's message to the session's history.
    fn persist_message(&self) -> impl Future<Output = ()> + Send;
    /// Spawns the CLI with `account_env`.
    fn spawn(self, account_env: EnvPatch) -> impl Future<Output = Result<(), String>> + Send;
}

/// Starts a new process for a message. The account comes first: a session on
/// one that can't be used (signed out, removed, missing) ends here with the
/// error, before the task is named or the message saved. Neither would reach an
/// agent that never starts, and the message would be in the history twice once
/// the user fixes the account and sends it again.
async fn run_spawn_path(path: impl SpawnPath) -> Result<(), String> {
    let account_env = path.account_env().await?;
    path.start_title_generation();
    path.persist_message().await;
    path.spawn(account_env).await
}

/// The real `SpawnPath`: the steps on the app, the database queue and the
/// process maps, for the session in `params`.
struct AppSpawnPath {
    app: AppHandle,
    db_tx: DbWriteTx,
    active: ActiveMap,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    pending_control_responses: PendingControlResponses,
    /// The session's first turn, so the message names the session.
    is_first_turn: bool,
    /// The task has no name yet, so the message names it.
    task_needs_name: bool,
    /// The message did not come from the UI (`SendMessageParams::external`).
    external: bool,
    wakeup_reason: Option<String>,
    /// `account_env` is `None` until the account has been resolved.
    params: SpawnSessionParams,
}

impl SpawnPath for AppSpawnPath {
    async fn account_env(&self) -> Result<EnvPatch, String> {
        session_account_env(
            &self.app,
            &self.params.project_id,
            &self.params.agent_type,
            self.params.account_id.as_deref(),
        )
        .await
    }

    fn start_title_generation(&self) {
        spawn_session_title_generation(
            self.app.clone(),
            self.db_tx.clone(),
            self.params.session_id.clone(),
            self.params.task_id.clone(),
            self.params.project_id.clone(),
            self.params.agent_type.clone(),
            self.params.account_id.clone(),
            self.params.message.clone(),
            self.params.worktree_path.clone(),
            self.is_first_turn,
            self.task_needs_name,
        );
    }

    async fn persist_message(&self) {
        persist_verun_user_message(
            &self.app,
            &self.db_tx,
            &self.params.session_id,
            &self.params.message,
            &self.params.attachments,
            self.params.plan_mode,
            self.params.thinking_mode,
            self.params.fast_mode,
            self.external,
            self.wakeup_reason.clone(),
        )
        .await;
    }

    async fn spawn(mut self, account_env: EnvPatch) -> Result<(), String> {
        self.params.account_env = Some(account_env);
        spawn_session_process(
            self.app,
            self.db_tx,
            self.active,
            self.pending_approvals,
            self.pending_approval_meta,
            self.pending_control_responses,
            self.params,
        )
        .await
    }
}

/// Params for [`spawn_session_process`]. `prewarm=true` skips writing any
/// initial user message; the CLI just boots and waits for the first send.
pub struct SpawnSessionParams {
    pub session_id: String,
    pub task_id: String,
    pub project_id: String,
    pub worktree_path: String,
    pub repo_path: String,
    pub port_offset: i64,
    pub trust_level: TrustLevel,
    pub resume_session_id: Option<String>,
    pub model: Option<String>,
    pub plan_mode: bool,
    pub thinking_mode: bool,
    pub fast_mode: bool,
    pub agent_type: String,
    /// The session's account (`None`: Default).
    pub account_id: Option<String>,
    /// The account's env, when the caller has already resolved it:
    /// `send_message` does so before it saves the message. `None` (prewarm):
    /// the spawn resolves it from `account_id` itself.
    pub account_env: Option<EnvPatch>,
    pub message: String,
    pub attachments: Vec<Attachment>,
    pub prewarm: bool,
}

/// Spawn an RPC agent subprocess (Codex app-server, Grok ACP) and bootstrap
/// the JSON-RPC session. Handles initialize → (optional initialized) →
/// start/resume session → (optional first turn) before registering the process
/// in `active` and kicking off the RPC stream monitor. The per-protocol wire
/// details all come from the `Agent::rpc_*` methods.
///
/// Called from `spawn_session_process` when `agent.uses_rpc()` is
/// true. Short-circuits the Claude-style path entirely — no stream-json
/// user message, no control_request plumbing.
#[allow(clippy::too_many_arguments)]
async fn spawn_rpc_session(
    app: AppHandle,
    db_tx: DbWriteTx,
    active: ActiveMap,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    agent: Box<dyn crate::agent::Agent>,
    params: SpawnSessionParams,
) -> Result<(), String> {
    use crate::agent::rpc;

    let SpawnSessionParams {
        session_id,
        task_id,
        project_id,
        worktree_path,
        repo_path,
        port_offset,
        trust_level,
        resume_session_id,
        model,
        plan_mode,
        thinking_mode,
        fast_mode,
        agent_type,
        account_id,
        account_env: resolved_env,
        message,
        attachments,
        prewarm,
    } = params;

    // Resolved before anything is spawned, so an account that can't be used
    // leaves no process behind.
    let account_env = spawn_account_env(
        &app,
        resolved_env,
        &project_id,
        &agent_type,
        account_id.as_deref(),
    )
    .await?;
    let app_data = app.state::<crate::blob::AppDataDir>().0.clone();
    let mcp_config_path = verun_mcp_config_path_for_task(&app_data, &task_id);
    let args_list = agent.build_session_args(&crate::agent::SessionArgs {
        resume_session_id: None,
        model: model.as_deref(),
        plan_mode,
        thinking_mode,
        fast_mode,
        trust_level,
        worktree_path: &worktree_path,
        repo_path: &repo_path,
        message: &agent_prompt(&message, &attachments).text,
        verun_mcp_config_path: mcp_config_path.as_deref(),
        chrome_enabled: false,
    });

    eprintln!(
        "[verun][{}] spawn (app-server{}): {} {}",
        agent.display_name(),
        if prewarm { ", prewarm" } else { "" },
        agent.cli_binary(),
        args_list.join(" ")
    );
    eprintln!("[verun][{}] cwd: {}", agent.display_name(), worktree_path);

    let spawned = spawn_agent_pipes(
        &app,
        &session_id,
        &project_id,
        &agent_type,
        agent.display_name(),
        agent.cli_binary(),
        &args_list,
        &worktree_path,
        worktree::verun_env_vars(port_offset, &repo_path),
        account_id.as_deref(),
        &account_env,
        None,
        /* keep_stdin = */ true,
    )
    .await?;
    let child = spawned.child;
    let stdin = Arc::new(TokioMutex::new(spawned.stdin));
    let stdout = spawned.stdout;
    #[cfg(unix)]
    let shim_context = spawned.shim_context;

    eprintln!(
        "[verun][{}] spawned pid={:?}",
        agent.display_name(),
        child.id()
    );

    let pending = rpc::new_pending_rpc_responses();
    let next_id = Arc::new(AtomicI64::new(1));
    let (events_tx, events_rx) = tokio::sync::mpsc::unbounded_channel::<rpc::RpcEvent>();
    let ack_offset = Arc::new(AtomicU64::new(0));
    let detached = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let ack_handle = stdout.ack_handle();
    #[cfg(not(unix))]
    let ack_handle = None;
    rpc::spawn_reader_tracked(
        stdout,
        pending.clone(),
        events_tx.clone(),
        Some(ack_offset.clone()),
        ack_handle,
        Some(detached.clone()),
    );

    // -- 1. initialize + optional initialized + optional authenticate --
    let init_id = rpc::next_request_id(&next_id);
    let init_bytes = agent.rpc_encode_initialize(
        init_id,
        &crate::agent::RpcClientInfo {
            name: "verun",
            version: env!("CARGO_PKG_VERSION"),
        },
    )?;
    let init_result = rpc::call(&stdin, &pending, init_id, &init_bytes)
        .await
        .map_err(|e| format!("rpc initialize failed: {}", e.detail()))?;
    // Some protocols (Codex app-server) require an `initialized` notification
    // after `initialize`; others (ACP) do not.
    if let Some(initialized) = agent.rpc_encode_initialized() {
        rpc::write_frame(&stdin, &initialized?).await?;
    }
    // Some ACP servers (Antigravity) require an eager `authenticate` call
    // before opening a session so they select the right credential source.
    let has_api_key = child_env_has_api_key(&account_env, &*agent);
    let auth_id = rpc::next_request_id(&next_id);
    if let Some(auth_frame) = agent.rpc_encode_authenticate(auth_id, &init_result, has_api_key) {
        let auth_bytes = auth_frame?;
        if let Err(err) = rpc::call(&stdin, &pending, auth_id, &auth_bytes).await {
            return Err(format!(
                "{} authentication failed: {} (run `agy acp --login` to sign in)",
                agent.display_name(),
                err.detail()
            ));
        }
    }

    // -- 2. start/resume session (with fallback on recoverable err) --
    let resume = resume_session_id.as_deref().filter(|s| !s.is_empty());
    let (thread_id, mut start_meta): (String, serde_json::Value) = if let Some(rid) = resume {
        let rid_owned = rid.to_string();
        let resume_id = rpc::next_request_id(&next_id);
        let resume_bytes = agent.rpc_encode_resume(
            resume_id,
            &crate::agent::RpcResumeParams {
                session_id: &rid_owned,
                cwd: &worktree_path,
                trust_level,
                model: model.as_deref(),
            },
        )?;
        match rpc::call(&stdin, &pending, resume_id, &resume_bytes).await {
            Ok(meta) => {
                let id = agent.rpc_parse_session_id(&meta).unwrap_or(rid_owned);
                (id, meta)
            }
            Err(err) if agent.rpc_is_recoverable_resume_error(&err.message) => {
                eprintln!(
                    "[verun][rpc][{session_id}] resume recoverable, falling back to new session: {err}"
                );
                start_new_rpc_session(
                    &*agent,
                    &stdin,
                    &pending,
                    &next_id,
                    &worktree_path,
                    trust_level,
                    model.as_deref(),
                )
                .await?
            }
            Err(err) => {
                return Err(format!(
                    "{} session resume failed: {}",
                    agent.display_name(),
                    err.detail()
                ));
            }
        }
    } else {
        start_new_rpc_session(
            &*agent,
            &stdin,
            &pending,
            &next_id,
            &worktree_path,
            trust_level,
            model.as_deref(),
        )
        .await?
    };

    // -- 2b. post-start ACP configuration (model, effort, mode) --
    let initial_effort = effort_from_flags(thinking_mode, fast_mode);
    apply_rpc_session_config(
        &*agent,
        &stdin,
        &pending,
        &next_id,
        &thread_id,
        &mut start_meta,
        model.as_deref(),
        initial_effort.as_deref(),
        true,
        plan_mode,
        trust_level,
    )
    .await?;
    let session_meta = Arc::new(TokioMutex::new(start_meta));

    // Persist the thread id immediately — no waiting for turn end.
    let _ = db_tx
        .send(db::DbWrite::SetResumeSessionId {
            id: session_id.clone(),
            resume_session_id: thread_id.clone(),
        })
        .await;
    let _ = app.emit(
        "session-resume-id",
        stream::SessionResumeIdEvent {
            session_id: session_id.clone(),
            resume_session_id: thread_id.clone(),
        },
    );

    let busy = Arc::new(AtomicBool::new(!prewarm));
    let current_turn_id: Arc<TokioMutex<Option<String>>> = Arc::new(TokioMutex::new(None));

    // -- 3. turn/start (unless prewarming) --
    if !prewarm {
        let effort = effort_from_flags(thinking_mode, fast_mode);
        let prompt = agent_prompt(&message, &attachments);
        let image_urls = prompt.image_data_urls();
        let turn_id = rpc::next_request_id(&next_id);
        let turn_bytes = agent.rpc_encode_turn(
            turn_id,
            &crate::agent::RpcTurnParams {
                session_id: &thread_id,
                prompt: &prompt.text,
                image_urls: &image_urls,
                trust_level,
                model: model.as_deref(),
                effort: effort.as_deref(),
                plan_mode,
            },
        )?;
        // Register a pending slot and keep the receiver — codex app-server
        // resolves `turn/start` synchronously with the Codex turn id
        // (`result.turn.id`), so the watcher populates
        // `rpc_current_turn_id` (needed for `turn/interrupt`) on success
        // and surfaces any JSON-RPC error (e.g. missing `experimentalApi`
        // capability) on failure.
        let turn_rx = rpc::register_pending(&pending, turn_id);
        rpc::write_frame(&stdin, &turn_bytes).await?;
        spawn_turn_start_response_watcher(
            app.clone(),
            db_tx.clone(),
            session_id.clone(),
            agent.kind(),
            busy.clone(),
            current_turn_id.clone(),
            events_tx.clone(),
            turn_rx,
        );
    }

    let kind = AgentKind::parse(&agent_type);
    let trust_level_atom = Arc::new(AtomicU8::new(trust_level.to_u8()));
    let active_proc = ActiveProcess {
        child,
        task_id: task_id.clone(),
        stdin: stdin.clone(),
        busy: busy.clone(),
        aborted_turn: Arc::new(AtomicBool::new(false)),
        trust_level: trust_level_atom.clone(),
        kind,
        current_permission_mode: want_permission_mode(&*agent, trust_level, plan_mode).to_string(),
        current_model: model.clone(),
        current_thinking_mode: thinking_mode,
        current_fast_mode: fast_mode,
        ack_offset,
        detached: detached.clone(),
        #[cfg(unix)]
        shim_context,
        rpc_session_id: Some(thread_id),
        rpc_pending: Some(pending),
        rpc_next_id: Some(next_id),
        rpc_current_turn_id: Some(current_turn_id.clone()),
        rpc_events_tx: Some(events_tx),
        rpc_session_meta: Some(session_meta),
    };
    #[cfg(unix)]
    write_agent_shim_meta(&session_id, &active_proc).await;
    active.insert(session_id.clone(), active_proc);

    if !prewarm {
        let _ = db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: session_id.clone(),
                status: "running".to_string(),
            })
            .await;
        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: session_id.clone(),
                status: "running".to_string(),
                error: None,
            },
        );
    }

    // -- 4. Monitor: drive the RPC event stream, then clean up on reader close --
    let monitor_app = app.clone();
    let monitor_db_tx = db_tx.clone();
    let monitor_sid = session_id.clone();
    let monitor_tid = task_id.clone();
    let monitor_pid = project_id.clone();
    let monitor_active = active.clone();
    let monitor_pending = pending_approvals;
    let monitor_pending_meta = pending_approval_meta;
    let monitor_wt = worktree_path.clone();
    let monitor_agent = AgentKind::parse(&agent_type).implementation();
    let monitor_busy = busy.clone();
    let monitor_stdin = stdin;
    let monitor_current_turn_id = current_turn_id;
    let monitor_trust = trust_level_atom;
    let monitor_detached = detached;
    tokio::spawn(async move {
        let wt_for_hooks = monitor_wt.clone();
        let (rpc_app, rpc_sid, rpc_tid, rpc_db_tx, rpc_wt) = (
            monitor_app.clone(),
            monitor_sid.clone(),
            monitor_tid.clone(),
            monitor_db_tx.clone(),
            monitor_wt.clone(),
        );
        let guarded = stream::run_stream_guarded(async move {
            stream::stream_and_capture_rpc(
                rpc_app,
                rpc_sid,
                rpc_tid,
                events_rx,
                monitor_stdin,
                monitor_busy,
                monitor_pending,
                monitor_pending_meta,
                rpc_db_tx,
                &*monitor_agent,
                monitor_current_turn_id,
                monitor_trust,
                rpc_wt.into(),
            )
            .await
        })
        .await;
        if monitor_detached.load(Ordering::SeqCst) {
            return;
        }
        let stream_result = guarded.result;

        let status = match finish_process(
            &monitor_active,
            &monitor_sid,
            &monitor_detached,
            guarded.panicked,
        )
        .await
        {
            Some(status) => status,
            None => return,
        };

        let config_path = format!("{wt_for_hooks}/.verun.json");
        if let Some((setup, destroy, start)) = parse_verun_config_file(&config_path) {
            let auto_start = if let Some(pool) = monitor_app.try_state::<sqlx::sqlite::SqlitePool>()
            {
                db::get_project(pool.inner(), &monitor_pid)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.auto_start)
                    .unwrap_or(false)
            } else {
                false
            };
            let _ = monitor_db_tx
                .send(db::DbWrite::UpdateProjectHooks {
                    id: monitor_pid.clone(),
                    setup_hook: setup.clone(),
                    destroy_hook: destroy.clone(),
                    start_command: start.clone(),
                    auto_start,
                })
                .await;
            let _ = monitor_app.emit(
                "project-hooks-updated",
                serde_json::json!({
                    "projectId": monitor_pid,
                    "setupHook": setup,
                    "destroyHook": destroy,
                    "startCommand": start,
                }),
            );
        }

        let final_status = if status == "error" { "error" } else { "idle" };
        let _ = monitor_db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: monitor_sid.clone(),
                status: final_status.to_string(),
            })
            .await;
        if status == "error" {
            let _ = monitor_db_tx
                .send(db::DbWrite::EndSession {
                    id: monitor_sid.clone(),
                    ended_at: epoch_ms(),
                })
                .await;
        }

        let error_msg = if final_status == "error" {
            stream_result
                .error
                .or_else(|| Some("Codex session exited unexpectedly".to_string()))
        } else {
            None
        };
        let _ = monitor_app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: monitor_sid,
                status: final_status.to_string(),
                error: error_msg,
            },
        );
        let _ = monitor_app.emit(
            "git-local-changed",
            stream::GitStatusChangedEvent {
                task_id: monitor_tid,
                remote_likely_changed: true,
            },
        );
    });

    Ok(())
}

/// Whether the spawned child environment will carry any of the agent's
/// `api_key_vars` (accounting for account `EnvPatch` overrides and scrubs).
fn child_env_has_api_key(
    account_env: &crate::accounts::env::EnvPatch,
    agent: &dyn crate::agent::Agent,
) -> bool {
    let Some(profile) = agent.account_profile() else {
        return false;
    };
    profile.api_key_vars.iter().any(|var| {
        if let Some((_, val)) = account_env.set.iter().rev().find(|(k, _)| k == var) {
            return !val.trim().is_empty();
        }
        if account_env.remove.iter().any(|k| k == var) {
            return false;
        }
        std::env::var(var)
            .ok()
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
    })
}

async fn start_new_rpc_session<W: AsyncWrite + Unpin>(
    agent: &dyn crate::agent::Agent,
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &crate::agent::rpc::PendingRpcResponses,
    next_id: &AtomicI64,
    worktree_path: &str,
    trust_level: TrustLevel,
    model: Option<&str>,
) -> Result<(String, serde_json::Value), String> {
    use crate::agent::rpc;
    let req_id = rpc::next_request_id(next_id);
    let bytes = agent.rpc_encode_start(
        req_id,
        &crate::agent::RpcStartParams {
            cwd: worktree_path,
            trust_level,
            model,
        },
    )?;
    let result = rpc::call(stdin, pending, req_id, &bytes)
        .await
        .map_err(|e| format!("rpc start session failed: {}", e.detail()))?;
    let sid = agent
        .rpc_parse_session_id(&result)
        .ok_or_else(|| "rpc start response missing session id".to_string())?;
    Ok((sid, result))
}

#[allow(clippy::too_many_arguments)]
async fn apply_rpc_session_config<W: AsyncWrite + Unpin>(
    agent: &dyn crate::agent::Agent,
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: &crate::agent::rpc::PendingRpcResponses,
    next_id: &AtomicI64,
    rpc_session_id: &str,
    session_meta: &mut serde_json::Value,
    model: Option<&str>,
    effort: Option<&str>,
    apply_mode: bool,
    plan_mode: bool,
    trust_level: TrustLevel,
) -> Result<(), String> {
    use crate::agent::rpc;

    let model_req_id = rpc::next_request_id(next_id);
    if let Some(frame_res) =
        agent.rpc_encode_set_model(model_req_id, rpc_session_id, session_meta, model)
    {
        let bytes = frame_res?;
        let resp = rpc::call(stdin, pending, model_req_id, &bytes)
            .await
            .map_err(|e| format!("{} set model failed: {}", agent.display_name(), e.detail()))?;
        if let Some(new_opts) = resp.get("configOptions") {
            if let Some(obj) = session_meta.as_object_mut() {
                obj.insert("configOptions".to_string(), new_opts.clone());
            }
        }
    }

    let effort_req_id = rpc::next_request_id(next_id);
    if let Some(frame_res) =
        agent.rpc_encode_set_effort(effort_req_id, rpc_session_id, session_meta, effort)
    {
        let bytes = frame_res?;
        let resp = rpc::call(stdin, pending, effort_req_id, &bytes)
            .await
            .map_err(|e| format!("{} set effort failed: {}", agent.display_name(), e.detail()))?;
        if let Some(new_opts) = resp.get("configOptions") {
            if let Some(obj) = session_meta.as_object_mut() {
                obj.insert("configOptions".to_string(), new_opts.clone());
            }
        }
    }

    if apply_mode {
        let mode_req_id = rpc::next_request_id(next_id);
        if let Some(frame_res) = agent.rpc_encode_set_mode(
            mode_req_id,
            rpc_session_id,
            session_meta,
            plan_mode,
            trust_level,
        ) {
            let bytes = frame_res?;
            rpc::call(stdin, pending, mode_req_id, &bytes)
                .await
                .map_err(|e| {
                    format!("{} set mode failed: {}", agent.display_name(), e.detail())
                })?;
            if let Some(modes) = session_meta
                .as_object_mut()
                .and_then(|o| o.get_mut("modes"))
                .and_then(|m| m.as_object_mut())
            {
                let mode_id = if plan_mode {
                    "plan"
                } else if trust_level == TrustLevel::FullAuto {
                    "auto"
                } else {
                    "default"
                };
                modes.insert(
                    "currentModeId".to_string(),
                    serde_json::Value::String(mode_id.to_string()),
                );
            }
        }
    }

    Ok(())
}

fn effort_from_flags(thinking_mode: bool, fast_mode: bool) -> Option<String> {
    match (thinking_mode, fast_mode) {
        (true, _) => Some("high".to_string()),
        (_, true) => Some("low".to_string()),
        _ => None,
    }
}

/// Watch the JSON-RPC response for a turn request.
#[allow(clippy::too_many_arguments)]
fn spawn_turn_start_response_watcher(
    app: AppHandle,
    db_tx: DbWriteTx,
    session_id: String,
    agent_kind: crate::agent::AgentKind,
    busy: Arc<AtomicBool>,
    current_turn_id: Arc<TokioMutex<Option<String>>>,
    events_tx: tokio::sync::mpsc::UnboundedSender<crate::agent::rpc::RpcEvent>,
    rx: tokio::sync::oneshot::Receiver<Result<serde_json::Value, crate::agent::rpc::JsonRpcError>>,
) {
    tokio::spawn(async move {
        let err_msg = match rx.await {
            Ok(Ok(val)) => {
                let agent = agent_kind.implementation();
                if let Some(tid) = agent.rpc_parse_turn_id(&val) {
                    *current_turn_id.lock().await = Some(tid);
                }
                if agent.rpc_decode_turn_response(&val).is_some() {
                    let _ = events_tx.send(crate::agent::rpc::RpcEvent::PromptCompleted {
                        result: val,
                    });
                }
                return;
            }
            Ok(Err(err)) => err.detail(),
            Err(_) => return,
        };
        if !busy.load(Ordering::SeqCst) {
            return;
        }
        eprintln!("[verun][rpc][{session_id}] turn/start failed: {err_msg}");
        busy.store(false, Ordering::SeqCst);
        let _ = app.emit(
            "session-output",
            stream::SessionOutputEvent {
                session_id: session_id.clone(),
                items: vec![stream::OutputItem::ErrorMessage {
                    message: err_msg.clone(),
                    raw: None,
                }],
            },
        );
        let _ = db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: session_id.clone(),
                status: "error".to_string(),
            })
            .await;
        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id,
                status: "error".to_string(),
                error: Some(err_msg),
            },
        );
    });
}

/// The Claude home a session of harness `kind` is spawned with, which
/// `stream_and_capture` hands to the per-turn snapshot. `process_default` is
/// `claude_home::process_default()`.
///
/// A spawn doesn't need a home to exist: only that best-effort snapshot reads
/// it, and only for a harness that keeps a Claude transcript (Claude). So a
/// session on the Default account, and every session of another harness, keeps
/// spawning when `$HOME` can't be resolved: it gets the standard layout under
/// `/`, where the snapshot finds no transcript. The one thing that stops a
/// spawn is a Claude session on an added account whose row is missing.
async fn session_claude_home(
    pool: &SqlitePool,
    kind: AgentKind,
    account_id: Option<&str>,
    process_default: Option<ClaudeHome>,
) -> Result<ClaudeHome, String> {
    let default_home = process_default
        .unwrap_or_else(|| ClaudeHome::default_home(std::path::Path::new("/"), None));
    if !kind.implementation().uses_claude_jsonl() {
        return Ok(default_home);
    }
    claude_home::for_account_with_default(pool, account_id, Some(default_home)).await
}

/// Spawn a new CLI process for this session and start the stream monitor.
///
/// Registers the child in `active` with `busy = !prewarm` (pre-warm leaves
/// the process idle). The caller is responsible for persisting the user
/// message and kicking off title generation.
#[allow(clippy::too_many_arguments)]
pub async fn spawn_session_process(
    app: AppHandle,
    db_tx: DbWriteTx,
    active: ActiveMap,
    pending_approvals: PendingApprovals,
    pending_approval_meta: PendingApprovalMeta,
    pending_control_responses: PendingControlResponses,
    params: SpawnSessionParams,
) -> Result<(), String> {
    let agent = AgentKind::parse(&params.agent_type).implementation();

    if agent.uses_rpc() {
        return spawn_rpc_session(
            app,
            db_tx,
            active,
            pending_approvals,
            pending_approval_meta,
            agent,
            params,
        )
        .await;
    }

    let SpawnSessionParams {
        session_id,
        task_id,
        project_id,
        worktree_path,
        repo_path,
        port_offset,
        trust_level,
        resume_session_id,
        model,
        plan_mode,
        thinking_mode,
        fast_mode,
        agent_type,
        account_id,
        account_env: resolved_env,
        message,
        attachments,
        prewarm,
    } = params;
    // Resolved before anything is spawned, so an account that can't be used
    // leaves no process behind. The env goes first: it reports a missing
    // account in the form the UI acts on, which the home lookup does not.
    let account_env = spawn_account_env(
        &app,
        resolved_env,
        &project_id,
        &agent_type,
        account_id.as_deref(),
    )
    .await?;
    let claude_home = session_claude_home(
        app.state::<SqlitePool>().inner(),
        agent.kind(),
        account_id.as_deref(),
        claude_home::process_default(),
    )
    .await?;
    let resume_id = resume_session_id.as_deref().filter(|s| !s.is_empty());
    let app_data = app.state::<crate::blob::AppDataDir>().0.clone();
    let mcp_config_path = verun_mcp_config_path_for_task(&app_data, &task_id);
    let chrome_enabled = agent.kind() == AgentKind::Claude && {
        let home = claude_home.clone();
        tokio::task::spawn_blocking(move || crate::agent::claude::chrome_default_enabled_in(&home))
            .await
            .unwrap_or(false)
    };
    let session_args = crate::agent::SessionArgs {
        resume_session_id: resume_id,
        model: model.as_deref(),
        plan_mode,
        thinking_mode,
        fast_mode,
        trust_level,
        worktree_path: &worktree_path,
        repo_path: &repo_path,
        message: &agent_prompt(&message, &attachments).text,
        verun_mcp_config_path: mcp_config_path.as_deref(),
        chrome_enabled,
    };

    let args_list = agent.build_session_args(&session_args);
    eprintln!(
        "[verun][{}] spawn{}: {} {}",
        agent.display_name(),
        if prewarm { " (prewarm)" } else { "" },
        agent.cli_binary(),
        args_list.join(" ")
    );
    eprintln!("[verun][{}] cwd: {}", agent.display_name(), worktree_path);
    eprintln!(
        "[verun][{}] input_mode: {:?}",
        agent.display_name(),
        agent.input_mode()
    );

    let keep_stdin = !matches!(agent.input_mode(), crate::agent::InputMode::PositionalOrStdin);
    let spawned = spawn_agent_pipes(
        &app,
        &session_id,
        &project_id,
        &agent_type,
        agent.display_name(),
        agent.cli_binary(),
        &args_list,
        &worktree_path,
        worktree::verun_env_vars(port_offset, &repo_path),
        account_id.as_deref(),
        &account_env,
        None,
        keep_stdin,
    )
    .await?;
    let child = spawned.child;
    let stdout = spawned.stdout;
    #[cfg(unix)]
    let shim_context = spawned.shim_context;

    eprintln!(
        "[verun][{}] spawned pid={:?}",
        agent.display_name(),
        child.id()
    );

    let stdin = match agent.input_mode() {
        crate::agent::InputMode::StreamJsonStdin => {
            let mut stdin_handle = spawned
                .stdin
                .ok_or_else(|| "Failed to capture stdin".to_string())?;

            if !prewarm {
                let prompt = agent_prompt(&message, &attachments);
                let bytes = agent.encode_stream_user_message(&prompt.text, &prompt.images)?;
                if agent.kind() == AgentKind::Claude {
                    crate::transcript_source::claim_input(&app, &session_id, &bytes);
                }
                stdin_handle
                    .write_all(&bytes)
                    .await
                    .map_err(|e| format!("Failed to write to stdin: {e}"))?;
                stdin_handle
                    .flush()
                    .await
                    .map_err(|e| format!("Failed to flush stdin: {e}"))?;
            }

            // Keep stdin open — persistent agents reuse it for subsequent
            // user messages + control_request/response frames.
            Arc::new(TokioMutex::new(Some(stdin_handle)))
        }
        crate::agent::InputMode::PositionalOrStdin => {
            // Non-stream agents take the prompt as a positional arg (already in args_list).
            // Stdin was already closed on spawn.
            drop(spawned.stdin);
            Arc::new(TokioMutex::new(None::<AgentStdin>))
        }
        crate::agent::InputMode::JsonRpcStdio => {
            let stdin_handle = spawned
                .stdin
                .ok_or_else(|| "Failed to capture stdin".to_string())?;
            Arc::new(TokioMutex::new(Some(stdin_handle)))
        }
    };

    // Busy flag: prewarm = idle, real send = in-flight. Stream loop will flip
    // it to false on turn_end (only meaningful for persistent agents).
    let busy = Arc::new(AtomicBool::new(!prewarm));
    let aborted_turn = Arc::new(AtomicBool::new(false));

    // Track the active process BEFORE writing status="running" to SQLite so
    // `list_sessions` / `reconcile_listed_sessions` always sees the busy entry.
    let kind = AgentKind::parse(&agent_type);
    let trust_level_atom = Arc::new(AtomicU8::new(trust_level.to_u8()));
    let ack_offset = Arc::new(AtomicU64::new(0));
    let detached = Arc::new(AtomicBool::new(false));
    let active_proc = ActiveProcess {
        child,
        task_id: task_id.clone(),
        stdin: stdin.clone(),
        busy: busy.clone(),
        aborted_turn: aborted_turn.clone(),
        trust_level: trust_level_atom.clone(),
        kind,
        current_permission_mode: want_permission_mode(&*agent, trust_level, plan_mode).to_string(),
        current_model: model.clone(),
        current_thinking_mode: thinking_mode,
        current_fast_mode: fast_mode,
        ack_offset: ack_offset.clone(),
        detached: detached.clone(),
        #[cfg(unix)]
        shim_context,
        rpc_session_id: None,
        rpc_pending: None,
        rpc_next_id: None,
        rpc_current_turn_id: None,
        rpc_events_tx: None,
        rpc_session_meta: None,
    };
    #[cfg(unix)]
    write_agent_shim_meta(&session_id, &active_proc).await;
    active.insert(session_id.clone(), active_proc);

    // Mark session as running (skip for prewarm — the session is idle).
    if !prewarm {
        let _ = db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: session_id.clone(),
                status: "running".to_string(),
            })
            .await;

        let _ = app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: session_id.clone(),
                status: "running".to_string(),
                error: None,
            },
        );
    }

    // Spawn monitor: stream output, detect exit, update DB
    let monitor_app = app.clone();
    let monitor_db_tx = db_tx.clone();
    let monitor_sid = session_id.clone();
    let monitor_tid = task_id.clone();
    let monitor_pid = project_id.clone();
    let monitor_active = active.clone();
    let monitor_pending = pending_approvals.clone();
    let monitor_pending_meta = pending_approval_meta.clone();
    let monitor_pending_ctrl = pending_control_responses.clone();
    let monitor_wt = worktree_path.clone();
    let monitor_trust = trust_level_atom.clone();
    let monitor_agent = AgentKind::parse(&agent_type).implementation();
    let monitor_busy = busy.clone();
    let monitor_account_key = accounts::account_key(&agent_type, account_id.as_deref());
    let monitor_detached = detached;
    let initial_cumulative_cost = if agent_type == "claude" && resume_session_id.is_some() {
        if let Some(pool) = app.try_state::<sqlx::sqlite::SqlitePool>() {
            db::get_session(pool.inner(), &session_id)
                .await
                .ok()
                .flatten()
                .map(|s| s.total_cost)
                .unwrap_or(0.0)
        } else {
            0.0
        }
    } else {
        0.0
    };
    tokio::spawn(async move {
        // Stream stdout lines to frontend + DB
        let wt_for_hooks = monitor_wt.clone();
        let guarded = stream::run_stream_guarded(stream::stream_and_capture(
            monitor_app.clone(),
            monitor_sid.clone(),
            monitor_tid.clone(),
            stdout,
            stdin,
            monitor_busy,
            aborted_turn,
            monitor_pending,
            monitor_pending_meta,
            monitor_pending_ctrl,
            monitor_db_tx.clone(),
            monitor_wt,
            monitor_trust,
            monitor_agent,
            claude_home,
            monitor_account_key,
            ack_offset,
            monitor_detached.clone(),
            initial_cumulative_cost,
        ))
        .await;
        if monitor_detached.load(Ordering::SeqCst) {
            return;
        }
        let stream_result = guarded.result;

        let status = match finish_process(
            &monitor_active,
            &monitor_sid,
            &monitor_detached,
            guarded.panicked,
        )
        .await
        {
            Some(status) => status,
            None => return,
        };

        // Check for .verun.json config written by Claude auto-detect
        let config_path = format!("{wt_for_hooks}/.verun.json");
        if let Some((setup, destroy, start)) = parse_verun_config_file(&config_path) {
            // Look up existing auto_start so auto-detect doesn't reset it
            let auto_start = if let Some(pool) = monitor_app.try_state::<sqlx::sqlite::SqlitePool>()
            {
                db::get_project(pool.inner(), &monitor_pid)
                    .await
                    .ok()
                    .flatten()
                    .map(|p| p.auto_start)
                    .unwrap_or(false)
            } else {
                false
            };
            let _ = monitor_db_tx
                .send(db::DbWrite::UpdateProjectHooks {
                    id: monitor_pid.clone(),
                    setup_hook: setup.clone(),
                    destroy_hook: destroy.clone(),
                    start_command: start.clone(),
                    auto_start,
                })
                .await;
            let _ = monitor_app.emit(
                "project-hooks-updated",
                serde_json::json!({
                    "projectId": monitor_pid,
                    "setupHook": setup,
                    "destroyHook": destroy,
                    "startCommand": start,
                }),
            );
        }

        // Update session status
        let final_status = if status == "error" { "error" } else { "idle" };
        let _ = monitor_db_tx
            .send(db::DbWrite::UpdateSessionStatus {
                id: monitor_sid.clone(),
                status: final_status.to_string(),
            })
            .await;
        if status == "error" {
            let _ = monitor_db_tx
                .send(db::DbWrite::EndSession {
                    id: monitor_sid.clone(),
                    ended_at: epoch_ms(),
                })
                .await;
        }

        let error_msg = if final_status == "error" {
            stream_result
                .error
                .or_else(|| Some("Session exited unexpectedly".to_string()))
        } else {
            None
        };
        let _ = monitor_app.emit(
            "session-status",
            stream::SessionStatusEvent {
                session_id: monitor_sid,
                status: final_status.to_string(),
                error: error_msg,
            },
        );

        // Notify frontend that git status may have changed
        let _ = monitor_app.emit(
            "git-local-changed",
            stream::GitStatusChangedEvent {
                task_id: monitor_tid,
                remote_likely_changed: true,
            },
        );
    });

    Ok(())
}

/// Abort the in-flight turn.
///
/// Dispatches on [`crate::agent::AbortStrategy`]:
/// * `Interrupt` (persistent agents): write a control_request interrupt frame
///   to stdin and leave the process alive. Emits `session-status: idle` and
///   `session-aborted` immediately — both near-instant.
/// * `Kill` (one-shot agents): remove from `active` and run
///   `graceful_shutdown` (EOF → SIGTERM → SIGKILL) in the background.
///   The process exits; a subsequent `send_message` respawns with `--resume`.
pub async fn abort_message(
    app: &AppHandle,
    db_tx: &DbWriteTx,
    active: &ActiveMap,
    session_id: &str,
) -> Result<(), String> {
    let kind = match active.get(session_id) {
        Some(entry) => entry.kind,
        None => return Ok(()), // Nothing to abort
    };
    let agent = kind.implementation();

    match agent.abort_strategy() {
        crate::agent::AbortStrategy::Interrupt => {
            let (stdin, rpc_state, busy, aborted_turn) = match active.get(session_id) {
                Some(entry) => {
                    let rpc = if agent.uses_rpc() {
                        match (
                            entry.rpc_session_id.clone(),
                            entry.rpc_pending.clone(),
                            entry.rpc_next_id.clone(),
                            entry.rpc_current_turn_id.clone(),
                        ) {
                            (Some(tid), Some(pending), Some(next_id), Some(current_turn)) => {
                                Some((tid, pending, next_id, current_turn))
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    (
                        entry.stdin.clone(),
                        rpc,
                        entry.busy.clone(),
                        entry.aborted_turn.clone(),
                    )
                }
                None => return Ok(()),
            };
            let (maybe_bytes, sent_rpc_interrupt) = if let Some((
                ref thread_id,
                ref _pending,
                ref next_id,
                ref current_turn_id,
            )) = rpc_state
            {
                // codex app-server requires both threadId AND turnId on
                // `turn/interrupt`. If `turn/start`'s response hasn't yet
                // populated the slot — either because we're mid-dispatch or
                // because the server is still processing the first frame —
                // we do NOT know which turn to cancel. Silently dropping the
                // interrupt *and* flipping the session to idle would leave
                // the real turn running under a UI that says it stopped.
                // Instead, treat a missing turn id as "abort is in-flight,
                // bail out and let the stream loop clear state on the real
                // `turn/completed { status: "interrupted" }` frame".
                // Each protocol decides whether it can interrupt without a
                // turn id: Codex needs one (returns None -> skip), Grok's
                // `session/cancel` needs only the session id (always Some).
                let turn_id_opt = current_turn_id.lock().await.clone();
                let req_id = crate::agent::rpc::next_request_id(next_id);
                match agent.rpc_encode_interrupt(req_id, thread_id, turn_id_opt.as_deref())? {
                    Some(bytes) => (Some(bytes), true),
                    None => {
                        eprintln!(
                            "[verun][rpc][{session_id}] abort requested before turn resolved — skipping interrupt and leaving busy flag set so the stream loop can clear it on turn/completed"
                        );
                        (None, false)
                    }
                }
            } else {
                (
                    Some(agent.encode_stream_interrupt(&new_control_request_id())?),
                    false,
                )
            };
            if let Some(bytes) = maybe_bytes {
                // Best-effort: if stdin is already closed we fall through
                // (session will hit the regular exit path).
                let _ = write_to_stdin(&stdin, &bytes).await;
            }

            // Only flip the session to idle when we actually sent an RPC
            // interrupt (or we're on the legacy kill path, handled below).
            // If we skipped the interrupt because the turn id was not yet
            // known, the real turn is still running — leave busy set and
            // let `turn/completed` drive the status.
            if sent_rpc_interrupt || rpc_state.is_none() {
                // Clear busy so the next send_message doesn't bounce with
                // "already processing". The stream monitor will later see
                // `turn/completed { status: "interrupted" }` and clear
                // again — idempotent.
                busy.store(false, Ordering::SeqCst);
                aborted_turn.store(true, Ordering::SeqCst);

                let _ = db_tx
                    .send(db::DbWrite::UpdateSessionStatus {
                        id: session_id.to_string(),
                        status: "idle".to_string(),
                    })
                    .await;
                let _ = app.emit(
                    "session-status",
                    stream::SessionStatusEvent {
                        session_id: session_id.to_string(),
                        status: "idle".to_string(),
                        error: None,
                    },
                );
                // Interrupt completes on a single stdin write; no background
                // wait. Emit session-aborted right away so the frontend
                // drains armed steps.
                let _ = app.emit("session-aborted", session_id.to_string());
            }
        }
        crate::agent::AbortStrategy::Kill => {
            let Some((_, mut proc)) = active.remove(session_id) else {
                return Ok(());
            };
            // Send interrupt first so the CLI cancels token generation immediately,
            // instead of finishing the in-flight turn before seeing EOF on stdin.
            // Non-persistent agents: best-effort, most won't support it.
            if let Ok(bytes) = agent.encode_stream_interrupt(&new_control_request_id()) {
                let _ = write_to_stdin(&proc.stdin, &bytes).await;
            }

            // Do the EOF → SIGTERM → SIGKILL dance in the background so the UI
            // doesn't block on the grace period. Emit `session-aborted` when truly
            // stopped so the frontend can drain its armed-step queue.
            let app_clone = app.clone();
            let sid_clone = session_id.to_string();
            tokio::spawn(async move {
                graceful_shutdown(&mut proc.child, &proc.stdin).await;
                let _ = app_clone.emit("session-aborted", sid_clone);
            });

            let _ = db_tx
                .send(db::DbWrite::UpdateSessionStatus {
                    id: session_id.to_string(),
                    status: "idle".to_string(),
                })
                .await;
            let _ = app.emit(
                "session-status",
                stream::SessionStatusEvent {
                    session_id: session_id.to_string(),
                    status: "idle".to_string(),
                    error: None,
                },
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Control protocol helpers — send `control_request` to a running CLI over stdin
// and correlate the `control_response` reply.
// ---------------------------------------------------------------------------

/// Generate a unique request id matching the claude-agent-sdk format.
fn new_control_request_id() -> String {
    let mut bytes = [0u8; 4];
    getrandom_bytes(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("req_{}_{hex}", uuid::Uuid::new_v4().simple())
}

/// Tiny wrapper around /dev/urandom — avoids pulling in a new crate just for 4 bytes.
fn getrandom_bytes(buf: &mut [u8]) {
    use std::io::Read;
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(buf);
    }
}

/// Write a `control_request` JSON line to the given stdin and optionally register
/// a oneshot to await the matching `control_response`. Returns the request id.
async fn send_control_request<W: AsyncWrite + Unpin>(
    stdin: &Arc<TokioMutex<Option<W>>>,
    pending: Option<&PendingControlResponses>,
    request: serde_json::Value,
) -> Result<
    (
        String,
        Option<oneshot::Receiver<Result<serde_json::Value, String>>>,
    ),
    String,
> {
    let request_id = new_control_request_id();
    let envelope = serde_json::json!({
        "type": "control_request",
        "request_id": request_id,
        "request": request,
    });

    let mut payload = serde_json::to_string(&envelope).map_err(|e| e.to_string())?;
    payload.push('\n');

    let rx = if let Some(pending) = pending {
        let (tx, rx) = oneshot::channel();
        pending.insert(request_id.clone(), tx);
        Some(rx)
    } else {
        None
    };

    let mut guard = stdin.lock().await;
    let writer = guard
        .as_mut()
        .ok_or_else(|| "Session stdin is closed".to_string())?;
    writer
        .write_all(payload.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())?;

    Ok((request_id, rx))
}

/// Send `{subtype: "interrupt"}` to cancel the current turn without killing the process.
/// Fire-and-forget — the CLI ACKs via a control_response we don't need to inspect.
pub async fn interrupt_session(active: &ActiveMap, session_id: &str) -> Result<(), String> {
    let stdin = active
        .get(session_id)
        .map(|proc| proc.stdin.clone())
        .ok_or_else(|| "No active session".to_string())?;

    let (_req_id, _rx) =
        send_control_request(&stdin, None, serde_json::json!({ "subtype": "interrupt" })).await?;
    Ok(())
}

/// Ask the CLI for the current context-window usage, awaiting the response.
pub async fn get_session_context_usage(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
) -> Result<serde_json::Value, String> {
    await_control_request(
        active,
        pending,
        session_id,
        serde_json::json!({ "subtype": "get_context_usage" }),
        Duration::from_secs(10),
    )
    .await
}

/// Current status of every MCP server in a live Claude session.
pub async fn get_mcp_status(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
) -> Result<Vec<crate::claude_control::McpServerStatus>, String> {
    let v = await_control_request(
        active,
        pending,
        session_id,
        serde_json::json!({ "subtype": "mcp_status" }),
        Duration::from_secs(10),
    )
    .await?;
    crate::claude_control::parse_mcp_servers(&v)
        .ok_or_else(|| "mcp_status reply missing mcpServers".to_string())
}

/// Start the OAuth flow for an MCP server. The CLI listens for the redirect
/// on localhost and reconnects the server itself; we only get the URL to
/// open. `None` when the server needed no user action.
pub async fn authenticate_mcp_server(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
    server_name: &str,
) -> Result<Option<String>, String> {
    let v = await_control_request(
        active,
        pending,
        session_id,
        serde_json::json!({ "subtype": "mcp_authenticate", "serverName": server_name }),
        Duration::from_secs(30),
    )
    .await?;
    Ok(crate::claude_control::mcp_auth_url(&v))
}

pub async fn reconnect_mcp_server(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
    server_name: &str,
) -> Result<(), String> {
    await_control_request(
        active,
        pending,
        session_id,
        serde_json::json!({ "subtype": "mcp_reconnect", "serverName": server_name }),
        Duration::from_secs(60),
    )
    .await
    .map(|_| ())
}

/// Send a control_request and wait for the matching control_response.
async fn await_control_request(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
    body: serde_json::Value,
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let stdin = active
        .get(session_id)
        .map(|proc| proc.stdin.clone())
        .ok_or_else(|| "No active session".to_string())?;

    let (request_id, rx) = send_control_request(&stdin, Some(pending), body).await?;
    let rx = rx.expect("pending map provided");

    let result = tokio::time::timeout(timeout, rx).await;

    // Always clean up the pending entry on timeout so we don't leak.
    if result.is_err() {
        pending.remove(&request_id);
    }

    match result {
        Ok(Ok(Ok(v))) => Ok(v),
        Ok(Ok(Err(e))) => Err(e),
        Ok(Err(_)) => Err("Session closed before responding".to_string()),
        Err(_) => Err("Timed out waiting for CLI response".to_string()),
    }
}

/// Response shape for an ephemeral `/btw` side question. `synthetic = true`
/// signals a fallback canned reply (e.g. when the turn isn't far enough along
/// to answer meaningfully).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SideQuestionResponse {
    pub response: String,
    pub synthetic: bool,
}

/// Build the inner `request` body for a `side_question` control_request.
/// Pure (no I/O) so the wire shape can be asserted in unit tests.
fn build_side_question_request(question: &str) -> serde_json::Value {
    serde_json::json!({
        "subtype": "side_question",
        "question": question,
    })
}

fn verun_mcp_config_path_for_task(
    app_data_dir: &std::path::Path,
    task_id: &str,
) -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        Some(crate::mcp::verun_mcp_config_path(app_data_dir, task_id))
    }
    #[cfg(not(unix))]
    {
        let _ = (app_data_dir, task_id);
        None
    }
}

/// Parse the CLI's `control_response` payload for a `side_question` request.
/// The Anthropic SDK envelope is `{"response": {"subtype": "success",
/// "request_id": ..., "response": {"response": "...", "synthetic": false}}}`,
/// but `stream.rs` already unwraps one `response` layer before resolving the
/// oneshot, so what arrives here is the inner `{"response": ..., "synthetic": ...}`.
/// `null` at `response` means the CLI couldn't answer (e.g. before the first
/// turn completes on a resumed session): returns `Ok(None)`.
fn parse_side_question_response(
    value: &serde_json::Value,
) -> Result<Option<SideQuestionResponse>, String> {
    let response_field = value
        .get("response")
        .ok_or_else(|| "side_question reply missing `response` field".to_string())?;
    if response_field.is_null() {
        return Ok(None);
    }
    let response = response_field
        .as_str()
        .ok_or_else(|| "side_question reply `response` is not a string".to_string())?
        .to_string();
    let synthetic = value
        .get("synthetic")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(Some(SideQuestionResponse {
        response,
        synthetic,
    }))
}

/// Ask Claude an ephemeral side question while a turn is mid-stream. The Q/A
/// is not added to conversation history and never persisted to `output_lines`.
/// Returns `Ok(None)` when the CLI returned a null response (e.g. nothing to
/// answer about yet on a freshly resumed session).
pub async fn send_side_question(
    active: &ActiveMap,
    pending: &PendingControlResponses,
    session_id: &str,
    question: &str,
) -> Result<Option<SideQuestionResponse>, String> {
    let stdin = active
        .get(session_id)
        .map(|proc| proc.stdin.clone())
        .ok_or_else(|| "No active session".to_string())?;

    let (request_id, rx) =
        send_control_request(&stdin, Some(pending), build_side_question_request(question)).await?;
    let rx = rx.expect("pending map provided");

    let result = tokio::time::timeout(Duration::from_secs(60), rx).await;

    if result.is_err() {
        pending.remove(&request_id);
    }

    match result {
        Ok(Ok(Ok(v))) => parse_side_question_response(&v),
        Ok(Ok(Err(e))) => Err(e),
        Ok(Err(_)) => Err("Session closed before responding".to_string()),
        Err(_) => Err("Timed out waiting for CLI response".to_string()),
    }
}

fn title_generation_args(prompt: &str) -> Vec<String> {
    vec![
        "-p".into(),
        prompt.into(),
        "--output-format".into(),
        "text".into(),
        "--no-session-persistence".into(),
        "--strict-mcp-config".into(),
        "--model".into(),
        "haiku".into(),
    ]
}

/// Naming is detached from the terminal driver so CLI output never waits on it.
/// A terminal session is a Claude session, so its title is named on its own
/// account.
pub(crate) fn name_terminal_task(app: AppHandle, pool: SqlitePool, session_id: String, prompt: String) {
    tokio::spawn(async move {
        let Ok(Some(session)) = db::get_session(&pool, &session_id).await else { return };
        let Ok(Some(task)) = db::get_task(&pool, &session.task_id).await else { return };
        if task.name.as_deref().is_some_and(|name| !name.trim().is_empty()) { return; }
        let env = session_title_env(
            &app,
            &task.project_id,
            &session.agent_type,
            session.account_id.as_deref(),
        )
        .await;
        let Ok(Some(title)) = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            session_title(&prompt, &task.worktree_path, env.as_ref()),
        ).await else { return };
        if db::set_unnamed_task_title(&pool, &task.id, &title).await.unwrap_or(false) {
            let _ = app.emit("task-name", stream::TaskNameEvent { task_id: task.id, name: title });
        }
    });
}

/// The env of the Claude call that names a session, or `None` when no Claude
/// login is safe for its message: see `accounts::service::session_title_env_for`.
/// It never falls back to the Default login on its own, so a session on a
/// client's account can't have its first message sent to the user's own.
async fn session_title_env(
    app: &AppHandle,
    project_id: &str,
    agent_type: &str,
    account_id: Option<&str>,
) -> Option<EnvPatch> {
    let secrets = app.state::<accounts::Secrets>().0.clone();
    accounts::service::session_title_env_for(
        app.state::<SqlitePool>().inner(),
        secrets,
        project_id,
        agent_type,
        account_id,
    )
    .await
}

/// The longest a plain title gets, before its ellipsis.
const FALLBACK_TITLE_MAX_CHARS: usize = 50;

/// A title cut from the message itself, for when no Claude login may see it:
/// the first line that has anything on it, its whitespace collapsed, cut at a
/// word boundary to at most `FALLBACK_TITLE_MAX_CHARS` chars and then an
/// ellipsis. A line that fits is the title as it is. A first word longer than
/// the limit has no boundary, so it is cut at the limit. `None` when there is
/// nothing to name.
pub(crate) fn fallback_title(message: &str) -> Option<String> {
    let line = message
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|line| !line.is_empty())?;
    let Some((cut, _)) = line.char_indices().nth(FALLBACK_TITLE_MAX_CHARS) else {
        return Some(line);
    };
    let head = &line[..cut];
    // The head ends on a word boundary if the next char is the space after it.
    let words = if line[cut..].starts_with(' ') {
        head
    } else {
        head.rsplit_once(' ').map_or(head, |(words, _)| words)
    };
    Some(format!("{}…", words.trim_end()))
}

/// The title for a first message: the model's, on the Claude login `env` is
/// the env of, or the plain one from the message when `env` is `None` because
/// no Claude login is safe to send it to. The model is not called in that case.
async fn session_title(
    first_message: &str,
    worktree_path: &str,
    env: Option<&EnvPatch>,
) -> Option<String> {
    match env {
        Some(env) => generate_session_title(first_message, worktree_path, env).await,
        None => fallback_title(first_message),
    }
}

/// The Haiku call that names a session, run in the worktree on the Claude login
/// `env` is the env of.
///
/// The env is applied in a fixed order, and a later call wins over an earlier
/// one: the login's patch, then the two nested-CLI guards that hold whatever the
/// account says (as in `build_agent_command`). The Default login has an empty
/// patch and so inherits Verun's env as it is.
fn title_generation_command(
    prompt: &str,
    worktree_path: &str,
    env: &EnvPatch,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(AgentKind::Claude.implementation().cli_binary());
    cmd.args(title_generation_args(prompt)).kill_on_drop(true);
    env.apply_to_command(&mut cmd);
    cmd.env_remove("CLAUDECODE")
        .env("CLAUDE_CODE_ENTRYPOINT", "verun")
        .current_dir(worktree_path);
    cmd
}

/// Generate a short title using a standalone Haiku call (fast, doesn't affect session).
/// Uses the Claude CLI regardless of agent type since title generation is a Verun feature.
/// `env` is the env of the Claude login that makes the call (`session_title_env`):
/// the message goes to that login's account and no other.
async fn generate_session_title(
    first_message: &str,
    worktree_path: &str,
    env: &EnvPatch,
) -> Option<String> {
    let prompt = format!(
        "Generate a 3-5 word title summarizing what the user wants. Reply with ONLY the title, nothing else. Never include passwords, tokens, credentials, or other secret values in the title. If the message is too vague or unclear to summarize (e.g. just a greeting), reply with exactly NONE.\n\nUser message: {}",
        first_message.chars().take(300).collect::<String>()
    );
    let output = title_generation_command(&prompt, worktree_path, env)
        .output()
        .await
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let title = String::from_utf8_lossy(&output.stdout)
        .trim()
        .trim_matches('"')
        .to_string();
    if title.is_empty() || title.len() > 60 || title.eq_ignore_ascii_case("NONE") {
        None
    } else {
        Some(title)
    }
}

/// Parse a .verun.json config file. Returns (setup_hook, destroy_hook, start_command) if valid.
/// Supports the structured format: { hooks: { setup, destroy }, startCommand }
pub fn parse_verun_config_file(path: &str) -> Option<(String, String, String)> {
    let content = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&content).ok()?;

    let hooks = v.get("hooks");
    let setup = hooks
        .and_then(|h| h.get("setup"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let destroy = hooks
        .and_then(|h| h.get("destroy"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let start = v
        .get("startCommand")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Only return if at least one field is set
    if setup.is_empty() && destroy.is_empty() && start.is_empty() {
        return None;
    }

    Some((setup, destroy, start))
}

pub fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

// ---------------------------------------------------------------------------
// Fork from a past message
// ---------------------------------------------------------------------------

/// Worktree state to use when forking to a new task. The "in this task" fork
/// path always preserves the parent's worktree as-is and is not gated by this
/// enum.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorktreeForkState {
    /// Use the per-turn snapshot of the worktree taken at the chosen message.
    Snapshot,
    /// Copy the parent's current worktree state (HEAD + uncommitted changes).
    Current,
}

/// Session row for a fork of `parent` after `fork_after_message_uuid`, placed
/// in `task_id`. It starts idle with the usage accrued up to that message and
/// keeps the parent's agent and model, and its account unless `target` names
/// another one.
#[allow(clippy::too_many_arguments)]
fn forked_session(
    parent: &Session,
    task_id: &str,
    id: String,
    resume_session_id: String,
    fork_after_message_uuid: Option<&str>,
    target: Option<&ForkTarget>,
    usage: &db::SessionUsageDelta,
    started_at: i64,
) -> Session {
    Session {
        id,
        task_id: task_id.to_string(),
        name: parent.name.as_ref().map(|n| format!("{n} (fork)")),
        resume_session_id: Some(resume_session_id),
        status: "idle".to_string(),
        started_at,
        ended_at: None,
        total_cost: usage.total_cost,
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        cache_read_tokens: usage.cache_read_tokens,
        cache_write_tokens: usage.cache_write_tokens,
        parent_session_id: Some(parent.id.clone()),
        forked_at_message_uuid: fork_after_message_uuid.map(str::to_string),
        agent_type: parent.agent_type.clone(),
        model: parent.model.clone(),
        closed_at: None,
        account_id: match target {
            Some(t) => t.account_id.clone(),
            None => parent.account_id.clone(),
        },
    }
}

/// The account a fork runs on, when it isn't the parent's. `account_id: None`
/// is the Default account.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkTarget {
    pub account_id: Option<String>,
}

/// Where a fork reads the parent's transcript and where it writes its own:
/// the parent's account home and the fork's.
#[derive(Clone, Debug, PartialEq)]
struct ForkHomes {
    from: ClaudeHome,
    to: ClaudeHome,
}

/// Writes the fork's Claude transcript: the parent's, cut after `cut_after`
/// (the whole of it when `None`) and renumbered `fork_csid`, in the fork's
/// account home. The parent's stays as it was. Blocking file I/O.
fn fork_claude_transcript(
    homes: &ForkHomes,
    parent_cwd: &std::path::Path,
    parent_csid: &str,
    fork_cwd: &std::path::Path,
    fork_csid: &str,
    cut_after: Option<&str>,
) -> Result<(), String> {
    let cross_account = homes.from != homes.to;
    crate::claude_jsonl::copy_transcript_with_options(
        &homes.from.session_path(parent_cwd, parent_csid),
        &homes.to.session_path(fork_cwd, fork_csid),
        fork_csid,
        cut_after,
        cross_account,
    )
    .map_err(|e| e.to_string())
}

/// The Claude homes of a fork of `parent`: the parent's account's, and the
/// target account's (the parent's again without a target). `None` for a
/// harness that keeps no Claude transcript. `process_default` is
/// `claude_home::process_default()`.
///
/// Unlike a spawn, a fork has to find the parent's transcript, so a Default
/// session with no `$HOME` is an error here, as it was before accounts.
async fn fork_claude_home(
    pool: &SqlitePool,
    parent: &Session,
    target: Option<&ForkTarget>,
    process_default: Option<ClaudeHome>,
) -> Result<Option<ForkHomes>, String> {
    let keeps_claude_transcript = AgentKind::parse(&parent.agent_type)
        .implementation()
        .uses_claude_jsonl();
    if !keeps_claude_transcript {
        return match target {
            Some(_) => Err("Only Claude sessions can be forked to another account".into()),
            None => Ok(None),
        };
    }
    let from = claude_home::for_account_with_default(
        pool,
        parent.account_id.as_deref(),
        process_default.clone(),
    )
    .await?;
    let to = match target {
        Some(t) => {
            claude_home::for_account_with_default(pool, t.account_id.as_deref(), process_default)
                .await?
        }
        None => from.clone(),
    };
    Ok(Some(ForkHomes { from, to }))
}

/// Fork a session at a specific assistant message uuid into a NEW session
/// inside the SAME task (the worktree is unchanged).
///
/// The new session has a fresh claude session id; we hand-craft a truncated
/// JSONL transcript at `<claude home>/projects/<dir>/<new-uuid>.jsonl` so
/// `claude --resume <new-uuid>` picks up exactly the prefix the user chose.
///
/// We also copy the parent's `output_lines` rows up to and including the
/// `verun_turn_snapshot` marker for `fork_after_message_uuid` so the new
/// session's chat view shows the inherited history. Session row + output
/// lines are written in a single transaction for consistency.
pub async fn fork_session_in_task(
    app: &AppHandle,
    pool: &sqlx::sqlite::SqlitePool,
    source_session_id: String,
    fork_after_message_uuid: Option<String>,
    target: Option<ForkTarget>,
) -> Result<Session, String> {
    let parent = db::get_session(pool, &source_session_id)
        .await?
        .ok_or_else(|| format!("Session {source_session_id} not found"))?;
    let parent_csid = parent
        .resume_session_id
        .clone()
        .ok_or_else(|| "Parent session has no resume session id (never started?)".to_string())?;

    let task = db::get_task(pool, &parent.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", parent.task_id))?;

    // Claude only: its transcript goes in the home of the fork's account.
    let claude_home =
        fork_claude_home(pool, &parent, target.as_ref(), claude_home::process_default()).await?;
    let new_csid = Uuid::new_v4().to_string();
    let new_verun_sid = Uuid::new_v4().to_string();
    let now = epoch_ms();

    // Truncate the on-disk JSONL transcript (Claude only).
    if let Some(claude_home) = claude_home {
        let worktree_path = task.worktree_path.clone();
        let parent_csid_for_blocking = parent_csid.clone();
        let new_csid_for_blocking = new_csid.clone();
        let fork_uuid_for_blocking = fork_after_message_uuid.clone();
        tokio::task::spawn_blocking(move || {
            let wt = std::path::Path::new(&worktree_path);
            fork_claude_transcript(
                &claude_home,
                wt,
                &parent_csid_for_blocking,
                wt,
                &new_csid_for_blocking,
                fork_uuid_for_blocking.as_deref(),
            )
        })
        .await
        .map_err(|e| format!("spawn_blocking: {e}"))??;
    }

    // Load parent output_lines outside the transaction so we can hold the
    // boundary check's error path separate from DB state.
    let parent_lines = db::get_output_lines(pool, &parent.id, None, None).await?;
    let kept_lines = lines_to_copy(&parent_lines, fork_after_message_uuid.as_deref())?;
    let fork_usage = usage_of(kept_lines);

    let new_session = forked_session(
        &parent,
        &parent.task_id,
        new_verun_sid.clone(),
        new_csid,
        fork_after_message_uuid.as_deref(),
        target.as_ref(),
        &fork_usage,
        now,
    );

    // Single transaction: insert session row + copy output_lines up to the
    // matching verun_turn_snapshot marker. If the marker is missing we fail
    // BEFORE committing so the DB stays clean.
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    insert_session_row_tx(&mut tx, &new_session).await?;
    copy_output_lines_tx(&mut tx, kept_lines, &new_verun_sid).await?;
    copy_turn_snapshots_tx(&mut tx, &parent.id, &new_verun_sid).await?;
    tx.commit().await.map_err(|e| format!("commit: {e}"))?;

    let _ = app.emit("session-created", &new_session);

    Ok(new_session)
}

/// The parent's output_lines a fork keeps: up to and including the
/// `verun_turn_snapshot` marker whose `messageUuid` is `fork_uuid`, or all of
/// them for a whole-session fork. A missing marker is an error, otherwise the
/// copy would silently include the entire parent session.
fn lines_to_copy<'a>(
    parent_lines: &'a [crate::db::OutputLine],
    fork_uuid: Option<&str>,
) -> Result<&'a [crate::db::OutputLine], String> {
    let Some(fork_uuid) = fork_uuid else {
        return Ok(parent_lines);
    };
    let needle = format!("\"messageUuid\":\"{fork_uuid}\"");
    parent_lines
        .iter()
        .position(|ol| ol.line.contains("\"verun_turn_snapshot\"") && ol.line.contains(&needle))
        .map(|i| &parent_lines[..=i])
        .ok_or_else(|| format!("fork marker not found for message {fork_uuid}"))
}

/// What the kept lines cost, carried over to the fork.
fn usage_of(lines: &[crate::db::OutputLine]) -> crate::db::SessionUsageDelta {
    let mut totals = crate::db::SessionUsageDelta::default();
    for ol in lines {
        let delta = crate::db::usage_delta_from_output_line(&ol.line);
        totals.total_cost += delta.total_cost;
        totals.input_tokens += delta.input_tokens;
        totals.output_tokens += delta.output_tokens;
        totals.cache_read_tokens += delta.cache_read_tokens;
        totals.cache_write_tokens += delta.cache_write_tokens;
    }
    totals
}

async fn copy_output_lines_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    lines: &[crate::db::OutputLine],
    new_session_id: &str,
) -> Result<(), String> {
    for ol in lines {
        sqlx::query("INSERT INTO output_lines (session_id, line, emitted_at) VALUES (?, ?, ?)")
            .bind(new_session_id)
            .bind(&ol.line)
            .bind(ol.emitted_at)
            .execute(&mut **tx)
            .await
            .map_err(|e| format!("insert output_line: {e}"))?;
    }
    Ok(())
}

/// Copy `turn_snapshots` rows from the parent session to the newly-forked
/// session. Without this the forked session has output_lines markers that
/// reference message uuids, but no corresponding snapshot rows under its own
/// session_id — so every subsequent fork from the forked session in
/// "code as of this message" mode fails with "no snapshot exists for this
/// message". The git commit objects themselves are shared (they're anchored
/// under refs/verun/snapshots/<parent>/... regardless of this table), so
/// these are cheap pointer rows, not a duplication of git state.
async fn copy_turn_snapshots_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    parent_session_id: &str,
    new_session_id: &str,
) -> Result<(), String> {
    sqlx::query(
        "INSERT OR IGNORE INTO turn_snapshots (session_id, message_uuid, stash_sha, created_at) \
         SELECT ?, message_uuid, stash_sha, created_at \
         FROM turn_snapshots WHERE session_id = ?",
    )
    .bind(new_session_id)
    .bind(parent_session_id)
    .execute(&mut **tx)
    .await
    .map_err(|e| format!("copy turn_snapshots: {e}"))?;
    Ok(())
}

async fn insert_session_row_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    s: &Session,
) -> Result<(), String> {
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
    .execute(&mut **tx)
    .await
    .map_err(|e| format!("insert session: {e}"))?;
    Ok(())
}

async fn insert_task_row_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    t: &Task,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO tasks (id, project_id, name, worktree_path, branch, created_at, port_offset, parent_task_id, agent_type) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
    .execute(&mut **tx)
    .await
    .map_err(|e| format!("insert task: {e}"))?;
    Ok(())
}

/// Fork a session into a NEW task with its OWN worktree.
///
/// `worktree_state` controls whether the new worktree starts from the
/// per-turn snapshot taken at the chosen message (true counterfactual) or
/// from the parent's current worktree state (HEAD + any uncommitted edits).
///
/// Returns the new task + session, and the account env of the project's setup
/// hook (`hook_account_env`). The caller is responsible for spawning the hook
/// on the new worktree with it (see ipc::fork_session_to_new_task). The env is
/// resolved before the worktree exists, so an account that can't be read fails
/// the fork with nothing created.
pub async fn fork_session_to_new_task(
    app: &AppHandle,
    pool: &sqlx::sqlite::SqlitePool,
    source_session_id: String,
    fork_after_message_uuid: Option<String>,
    worktree_state: WorktreeForkState,
    target: Option<ForkTarget>,
) -> Result<(Task, Session, EnvPatch), String> {
    let parent_session = db::get_session(pool, &source_session_id)
        .await?
        .ok_or_else(|| format!("Session {source_session_id} not found"))?;
    let parent_csid = parent_session
        .resume_session_id
        .clone()
        .ok_or_else(|| "Parent session has no resume session id (never started?)".to_string())?;
    let parent_task = db::get_task(pool, &parent_session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", parent_session.task_id))?;
    if parent_task.existing_directory || !parent_task.is_git {
        return Err(
            "Fork into a new task requires an isolated worktree. Fork in this task instead.".into(),
        );
    }
    let project = db::get_project(pool, &parent_task.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", parent_task.project_id))?;

    // Snapshot SHA lookup for "code as it was at this message" mode.
    let snapshot_sha = match worktree_state {
        WorktreeForkState::Snapshot => Some(
            db::get_turn_snapshot(
                pool,
                &parent_session.id,
                fork_after_message_uuid
                    .as_deref()
                    .ok_or("a whole-session fork has no snapshot; use the current code")?,
            )
                .await?
                .ok_or_else(|| {
                    "no snapshot exists for this message — try 'current code' instead".to_string()
                })?
                .stash_sha,
        ),
        WorktreeForkState::Current => None,
    };

    // Load parent output_lines BEFORE creating the worktree so a missing
    // marker fails fast without leaving stray filesystem state behind.
    let parent_lines = db::get_output_lines(pool, &parent_session.id, None, None).await?;
    let kept_lines = lines_to_copy(&parent_lines, fork_after_message_uuid.as_deref())?;
    let fork_usage = usage_of(kept_lines);

    // Claude only: its transcript goes in the home of the fork's account.
    // Resolve it before the worktree exists, for the same reason.
    let claude_home = fork_claude_home(
        pool,
        &parent_session,
        target.as_ref(),
        claude_home::process_default(),
    )
    .await?;
    // The project's accounts for its setup hook, for the same reason.
    let setup_env = hook_account_env(app, &project.id, &project.setup_hook).await?;

    // Create the new worktree (off the runtime).
    let repo_path = project.repo_path.clone();
    let branch = generate_branch_name(&repo_path);
    let parent_worktree = parent_task.worktree_path.clone();
    let base_branch = project.base_branch.clone();
    let branch_for_blocking = branch.clone();
    let snapshot_for_blocking = snapshot_sha.clone();
    let new_worktree_path = tokio::task::spawn_blocking(move || -> Result<String, String> {
        match snapshot_for_blocking {
            Some(sha) => {
                // Build the new worktree path manually so we can hand it to
                // restore_into_new_worktree, then attach a real branch after.
                let new_path = std::path::Path::new(&repo_path)
                    .join(".verun")
                    .join("worktrees")
                    .join(&branch_for_blocking);
                let new_path_str = new_path
                    .to_str()
                    .ok_or_else(|| "non-utf8 worktree path".to_string())?
                    .to_string();
                crate::snapshots::restore_into_new_worktree(
                    std::path::Path::new(&repo_path),
                    &new_path,
                    &sha,
                )
                .map_err(|e| e.to_string())?;
                // Attach the funny branch name pointing at the snapshot's HEAD
                // parent so subsequent commits go on a real branch (not detached).
                run_git_ignoring_env(&new_path, &["checkout", "-b", &branch_for_blocking])
                    .map_err(|e| format!("git checkout -b {branch_for_blocking}: {e}"))?;
                Ok(new_path_str)
            }
            None => {
                // Plain worktree creation, then overlay the parent's current
                // tracked + untracked changes via a transient commit-tree so
                // uncommitted work is carried over. Unlike the per-turn
                // snapshot machinery this does NOT anchor a ref — git gc
                // will reap the transient commit when nothing else holds it.
                let new_path = crate::worktree::create_worktree(
                    &repo_path,
                    &branch_for_blocking,
                    &base_branch,
                )?;
                let parent_wt = std::path::Path::new(&parent_worktree);
                match crate::snapshots::ephemeral_snapshot(parent_wt) {
                    Ok(Some(temp_sha)) => {
                        let new_pb = std::path::PathBuf::from(&new_path);
                        let tree_ref = format!("{temp_sha}^{{tree}}");
                        run_git_ignoring_env(&new_pb, &["read-tree", "--reset", "-u", &tree_ref])
                            .map_err(|e| format!("git read-tree on new worktree: {e}"))?;
                    }
                    Ok(None) => {
                        // Parent worktree has no HEAD — nothing to overlay.
                    }
                    Err(e) => {
                        // Non-fatal: the new worktree is usable without the overlay,
                        // the user just loses their uncommitted parent work.
                        eprintln!("[verun] fork-current ephemeral snapshot failed: {e}");
                    }
                }
                Ok(new_path)
            }
        }
    })
    .await
    .map_err(|e| format!("spawn_blocking: {e}"))??;

    let new_task = Task {
        id: Uuid::new_v4().to_string(),
        project_id: parent_task.project_id.clone(),
        name: parent_task.name.as_ref().map(|n| format!("{n} (fork)")),
        worktree_path: new_worktree_path,
        branch,
        created_at: epoch_ms(),
        merge_base_sha: None,
        port_offset: db::next_port_offset(pool, &parent_task.project_id).await?,
        archived: false,
        archived_at: None,
        last_commit_message: None,
        parent_task_id: Some(parent_task.id.clone()),
        agent_type: parent_session.agent_type.clone(),
        last_pushed_sha: None,
        existing_directory: false,
        is_git: true,
    };

    let new_csid = Uuid::new_v4().to_string();
    let new_verun_sid = Uuid::new_v4().to_string();
    let now = epoch_ms();

    // Truncate on-disk JSONL transcript (Claude only)
    if let Some(claude_home) = claude_home {
        let parent_csid_for_blocking = parent_csid.clone();
        let new_csid_for_blocking = new_csid.clone();
        let fork_uuid_for_blocking = fork_after_message_uuid.clone();
        let new_wt_for_blocking = new_task.worktree_path.clone();
        let parent_wt_for_blocking = parent_task.worktree_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            fork_claude_transcript(
                &claude_home,
                std::path::Path::new(&parent_wt_for_blocking),
                &parent_csid_for_blocking,
                std::path::Path::new(&new_wt_for_blocking),
                &new_csid_for_blocking,
                fork_uuid_for_blocking.as_deref(),
            )
        })
        .await
        .map_err(|e| format!("spawn_blocking: {e}"))??;
    }

    let new_session = forked_session(
        &parent_session,
        &new_task.id,
        new_verun_sid.clone(),
        new_csid,
        fork_after_message_uuid.as_deref(),
        target.as_ref(),
        &fork_usage,
        now,
    );

    // Single transaction: task row + session row + copied output_lines.
    // If anything fails, the DB rolls back cleanly. The filesystem worktree
    // is already created at this point — on failure the caller should tell
    // the user to clean up, but that's rare given we validated the marker up top.
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    insert_task_row_tx(&mut tx, &new_task).await?;
    insert_session_row_tx(&mut tx, &new_session).await?;
    copy_output_lines_tx(&mut tx, kept_lines, &new_verun_sid).await?;
    copy_turn_snapshots_tx(&mut tx, &parent_session.id, &new_verun_sid).await?;
    tx.commit().await.map_err(|e| format!("commit: {e}"))?;

    let _ = app.emit(
        "task-created",
        serde_json::json!({ "taskId": new_task.id, "projectId": new_task.project_id }),
    );
    let _ = app.emit("session-created", &new_session);

    Ok((new_task, new_session, setup_env))
}

pub(crate) fn build_moved_task(
    parent_task: &Task,
    session: &Session,
    worktree_path: String,
    branch: String,
    port_offset: i64,
) -> Task {
    let name = session
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| parent_task.name.clone());
    Task {
        id: Uuid::new_v4().to_string(),
        project_id: parent_task.project_id.clone(),
        name,
        worktree_path,
        branch,
        created_at: epoch_ms(),
        merge_base_sha: None,
        port_offset,
        archived: false,
        archived_at: None,
        last_commit_message: None,
        parent_task_id: Some(parent_task.id.clone()),
        agent_type: session.agent_type.clone(),
        last_pushed_sha: None,
        existing_directory: parent_task.existing_directory,
        is_git: parent_task.is_git,
    }
}

/// Move an existing session out of its current task into a brand-new task.
///
/// For isolated git worktree tasks, creates a fresh worktree seeded with the
/// parent worktree's current tree (including uncommitted edits) and copies any
/// Claude JSONL transcript into the new worktree's project directory so
/// `--resume` keeps working seamlessly. Existing-directory tasks keep pointing
/// at the same folder.
pub async fn move_session_to_new_task(
    app: &AppHandle,
    active: &ActiveMap,
    pool: &sqlx::sqlite::SqlitePool,
    session_id: String,
) -> Result<(Task, Session, EnvPatch), String> {
    let session = db::get_session(pool, &session_id)
        .await?
        .ok_or_else(|| format!("Session {session_id} not found"))?;
    if session.status == "running" {
        return Err("Stop the session before moving it to a new task.".into());
    }
    let parent_task = db::get_task(pool, &session.task_id)
        .await?
        .ok_or_else(|| format!("Task {} not found", session.task_id))?;
    let project = db::get_project(pool, &parent_task.project_id)
        .await?
        .ok_or_else(|| format!("Project {} not found", parent_task.project_id))?;

    // Shut down any idle persistent CLI (e.g., prewarmed Claude/ACP process)
    // bound to the old worktree cwd before relocating the session.
    if let Some((_, mut proc)) = active.remove(&session_id) {
        graceful_shutdown(&mut proc.child, &proc.stdin).await;
    }

    let needs_new_worktree = !parent_task.existing_directory && parent_task.is_git;

    // Resolve Claude transcript home and setup hook env before touching disk.
    let claude_home = if needs_new_worktree && session.resume_session_id.is_some() {
        fork_claude_home(pool, &session, None, claude_home::process_default()).await?
    } else {
        None
    };
    let setup_env = if needs_new_worktree {
        hook_account_env(app, &project.id, &project.setup_hook).await?
    } else {
        EnvPatch::default()
    };

    let (new_worktree_path, branch) = if needs_new_worktree {
        let repo_path = project.repo_path.clone();
        let branch = generate_branch_name(&repo_path);
        let parent_worktree = parent_task.worktree_path.clone();
        let base_branch = project.base_branch.clone();
        let branch_for_blocking = branch.clone();
        let path = tokio::task::spawn_blocking(move || -> Result<String, String> {
            let new_path = crate::worktree::create_worktree(
                &repo_path,
                &branch_for_blocking,
                &base_branch,
            )?;
            let parent_wt = std::path::Path::new(&parent_worktree);
            match crate::snapshots::ephemeral_snapshot(parent_wt) {
                Ok(Some(temp_sha)) => {
                    let new_pb = std::path::PathBuf::from(&new_path);
                    let tree_ref = format!("{temp_sha}^{{tree}}");
                    run_git_ignoring_env(&new_pb, &["read-tree", "--reset", "-u", &tree_ref])
                        .map_err(|e| format!("git read-tree on new worktree: {e}"))?;
                }
                Ok(None) => {}
                Err(e) => {
                    eprintln!("[verun] move-session ephemeral snapshot failed: {e}");
                }
            }
            Ok(new_path)
        })
        .await
        .map_err(|e| format!("spawn_blocking: {e}"))??;
        (path, branch)
    } else {
        (parent_task.worktree_path.clone(), parent_task.branch.clone())
    };

    let port_offset = db::next_port_offset(pool, &parent_task.project_id).await?;
    let new_task = build_moved_task(&parent_task, &session, new_worktree_path, branch, port_offset);

    if let (Some(claude_home), Some(csid)) = (claude_home, session.resume_session_id.clone()) {
        let parent_wt = parent_task.worktree_path.clone();
        let new_wt = new_task.worktree_path.clone();
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let src = claude_home.from.session_path(std::path::Path::new(&parent_wt), &csid);
            if src.exists() {
                fork_claude_transcript(
                    &claude_home,
                    std::path::Path::new(&parent_wt),
                    &csid,
                    std::path::Path::new(&new_wt),
                    &csid,
                    None,
                )?;
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("spawn_blocking: {e}"))??;
    }

    let moved_session = db::move_session_to_new_task(pool, &new_task, &session.id).await?;

    let _ = app.emit(
        "task-created",
        serde_json::json!({ "taskId": new_task.id, "projectId": new_task.project_id }),
    );
    let _ = app.emit(
        "session-moved",
        serde_json::json!({ "session": moved_session, "fromTaskId": parent_task.id }),
    );

    Ok((new_task, moved_session, setup_env))
}

/// Run a git command in `cwd` with inherited `GIT_*` env vars stripped so
/// the child process always operates on the given directory's own git state.
fn run_git_ignoring_env(cwd: &std::path::Path, args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("git")
        .current_dir(cwd)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- Agent prompt (text attachments inlined) --

    fn att(name: &str, mime: &str, data: &[u8]) -> Attachment {
        Attachment {
            hash: format!("h-{name}"),
            name: name.into(),
            mime_type: mime.into(),
            data: data.to_vec(),
            size: data.len() as i64,
        }
    }

    #[test]
    fn agent_prompt_without_attachments_is_the_message() {
        let p = agent_prompt("hello", &[]);
        assert_eq!(p.text, "hello");
        assert!(p.images.is_empty());
    }

    #[test]
    fn agent_prompt_inlines_text_attachments_after_the_message() {
        let p = agent_prompt(
            "focus on the tests",
            &[att("handoff.md", "text/markdown", b"# Packet\nbody")],
        );
        assert!(p.text.starts_with("focus on the tests\n\n"), "{}", p.text);
        assert!(p.text.contains("<attachment name=\"handoff.md\">\n# Packet\nbody\n</attachment>"), "{}", p.text);
        assert!(p.images.is_empty(), "text attachments are not sent as files");
    }

    #[test]
    fn agent_prompt_with_only_an_attachment_is_just_the_attachment() {
        let p = agent_prompt("  ", &[att("notes.txt", "text/plain", b"x")]);
        assert!(p.text.starts_with("<attachment name=\"notes.txt\">"), "{}", p.text);
    }

    #[test]
    fn agent_prompt_keeps_images_and_drops_other_binaries() {
        let p = agent_prompt(
            "look",
            &[
                att("a.png", "image/png", &[1, 2]),
                att("b.json", "application/json", b"{}"),
                att("c.pdf", "application/pdf", &[0]),
            ],
        );
        assert_eq!(p.images.len(), 1);
        assert_eq!(p.images[0].name, "a.png");
        assert!(p.text.contains("<attachment name=\"b.json\">\n{}\n</attachment>"));
        assert!(!p.text.contains("c.pdf"));
        assert_eq!(p.image_data_urls(), vec!["data:image/png;base64,AQI=".to_string()]);
    }
    use crate::accounts::env::{account_env, env_change, EnvChange};
    use crate::accounts::secrets::MemorySecretStore;
    use crate::accounts::AccountError;
    use crate::agent::Claude;

    #[test]
    fn branch_name_format() {
        let name = generate_branch_name("");
        let parts: Vec<&str> = name.split('-').collect();
        assert!(!name.is_empty(), "Branch name should not be empty");
        assert!(
            parts.last().unwrap().parse::<u64>().is_ok(),
            "Last part should be a number, got: {name}"
        );
    }

    #[test]
    fn branch_names_vary() {
        let a = generate_branch_name("");
        std::thread::sleep(std::time::Duration::from_millis(1));
        let b = generate_branch_name("");
        assert_ne!(a, b, "Branch names should differ");
    }

    #[test]
    fn active_map_starts_empty() {
        let map = new_active_map();
        assert!(map.is_empty());
    }

    #[test]
    fn epoch_ms_returns_reasonable_timestamp() {
        let ts = epoch_ms();
        assert!(ts > 1_704_067_200_000);
        assert!(ts < 4_102_444_800_000);
    }

    #[test]
    fn word_banks_have_enough_variety() {
        assert!(ADJECTIVES.len() >= 72);
        assert!(NOUNS_GENERIC.len() >= 72);
    }

    #[test]
    fn collect_stack_nouns_empty_path_returns_generic() {
        let nouns = collect_stack_nouns("/tmp/verun-nonexistent-test-path-xyz");
        assert_eq!(nouns, NOUNS_GENERIC);
    }

    #[test]
    fn collect_stack_nouns_merges_multiple_stacks() {
        let dir = std::env::temp_dir().join(format!("verun-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.join("package.json"), "{}").unwrap();

        let nouns = collect_stack_nouns(dir.to_str().unwrap());
        let has_rust = NOUNS_RUST.iter().any(|n| nouns.contains(n));
        let has_js = NOUNS_JS.iter().any(|n| nouns.contains(n));
        assert!(has_rust, "Should contain Rust nouns");
        assert!(has_js, "Should contain JS nouns");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn control_request_id_is_unique_and_prefixed() {
        let a = new_control_request_id();
        let b = new_control_request_id();
        assert!(a.starts_with("req_"));
        assert!(b.starts_with("req_"));
        assert_ne!(a, b);
    }

    // Regression: archiving / deleting a task must not kill sessions on other tasks.
    // See https://github.com/SoftwareSavants/verun/issues/169
    #[test]
    fn active_session_ids_for_task_returns_only_matching_sessions() {
        let active_ids = vec!["s1".to_string(), "s2".to_string(), "s3".to_string()];
        let task_session_ids = ["s2".to_string(), "s4".to_string()];
        let result = active_session_ids_for_task(active_ids, &task_session_ids);
        assert_eq!(result, vec!["s2".to_string()]);
    }

    #[test]
    fn active_session_ids_for_task_empty_when_no_overlap() {
        let active_ids = vec!["s1".to_string()];
        let task_session_ids = ["s2".to_string()];
        let result = active_session_ids_for_task(active_ids, &task_session_ids);
        assert!(result.is_empty());
    }

    #[test]
    fn active_session_ids_for_task_excludes_other_tasks_sessions() {
        // Active sessions: s1, s2 belong to task A; s3, s4 belong to task B.
        // Archiving task B should return only s3, s4 - never s1, s2.
        let active_ids: Vec<String> = vec!["s1".into(), "s2".into(), "s3".into(), "s4".into()];
        let task_b_session_ids = ["s3".to_string(), "s4".to_string()];
        let mut result = active_session_ids_for_task(active_ids, &task_b_session_ids);
        result.sort();
        assert_eq!(result, vec!["s3".to_string(), "s4".to_string()]);
    }

    #[test]
    fn setup_hook_to_run_is_the_projects_except_in_an_existing_directory() {
        assert_eq!(setup_hook_to_run(false, "pnpm install"), "pnpm install");
        // The directory is the user's own: it gets no setup.
        assert_eq!(setup_hook_to_run(true, "pnpm install"), "");
        assert_eq!(setup_hook_to_run(false, ""), "");
    }

    #[test]
    fn destroy_hook_to_run_needs_a_workspace_that_is_cleaned_up_and_no_skip() {
        assert_eq!(
            destroy_hook_to_run("rm -rf node_modules", false, true),
            "rm -rf node_modules"
        );
        // Skipped by the user, or nothing to clean up: the hook has no job.
        assert_eq!(destroy_hook_to_run("rm -rf node_modules", true, true), "");
        assert_eq!(destroy_hook_to_run("rm -rf node_modules", false, false), "");
        assert_eq!(destroy_hook_to_run("", false, true), "");
    }

    #[test]
    fn any_workspace_cleaned_up_needs_a_task_that_owns_its_workspace() {
        let owned = make_task("p-001");
        let mut existing = make_task("p-001");
        existing.existing_directory = true;

        // Nothing is removed, so no destroy hook can run.
        assert!(!any_workspace_cleaned_up(&[]));
        // An existing directory is the user's: it is never cleaned up.
        assert!(!any_workspace_cleaned_up(std::slice::from_ref(&existing)));
        assert!(any_workspace_cleaned_up(std::slice::from_ref(&owned)));
        assert!(any_workspace_cleaned_up(&[existing, owned]));
    }

    #[test]
    fn title_generation_args_disables_mcp() {
        let args = title_generation_args("do something");
        assert!(
            args.iter().any(|a| a == "--strict-mcp-config"),
            "title generation must pass --strict-mcp-config to avoid MCP context inflation"
        );
    }

    #[test]
    fn title_generation_args_includes_required_flags() {
        let args = title_generation_args("test prompt");
        assert!(args.iter().any(|a| a == "-p"));
        assert!(args.iter().any(|a| a == "test prompt"));
        assert!(args.iter().any(|a| a == "--no-session-persistence"));
        assert!(args.iter().any(|a| a == "haiku"));
    }

    #[test]
    fn fallback_title_cuts_at_word_boundary() {
        // "tokens" would end at 53 chars, so the title stops after "that" (46).
        assert_eq!(
            fallback_title(
                "Refactor the authentication middleware so that tokens refresh before expiry"
            ),
            Some("Refactor the authentication middleware so that…".to_string())
        );

        // A word that ends exactly on the 50th char is kept whole.
        let fifty = "aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd eeeeee";
        assert_eq!(fifty.chars().count(), 50);
        assert_eq!(
            fallback_title(&format!("{fifty} ffff")),
            Some(format!("{fifty}…"))
        );
        // One char further in and that word is cut off.
        assert_eq!(
            fallback_title(&format!("{fifty}e ffff")),
            Some("aaaaaaaaaa bbbbbbbbbb cccccccccc dddddddddd…".to_string())
        );

        // A line that fits is its own title, with no ellipsis.
        assert_eq!(fallback_title(fifty), Some(fifty.to_string()));
        assert_eq!(
            fallback_title("Fix the login bug"),
            Some("Fix the login bug".to_string())
        );
    }

    #[test]
    fn fallback_title_cuts_a_single_long_word_at_the_limit() {
        // A path or URL has no word boundary to cut at. Chars are counted,
        // not bytes, so this does not split a multi-byte char either.
        for word in ["x".repeat(80), "é".repeat(80), "日".repeat(80)] {
            let title = fallback_title(&word).unwrap();
            let kept: String = word.chars().take(50).collect();
            assert_eq!(title, format!("{kept}…"));
        }
    }

    #[test]
    fn fallback_title_uses_first_line_and_none_when_empty() {
        // The first line that has anything on it, with its whitespace collapsed.
        assert_eq!(
            fallback_title("\n \t\n  Fix   the\tbuild  \nthen deploy it\n"),
            Some("Fix the build".to_string())
        );
        // Later lines never make it into the title, and nor does an ellipsis
        // for them: the line itself was not cut.
        assert_eq!(
            fallback_title("Fix the build\nand then add a very long list of follow-up work items"),
            Some("Fix the build".to_string())
        );
        // Nothing to name.
        for blank in ["", " ", "\n\n", " \t \r\n  \n"] {
            assert_eq!(fallback_title(blank), None, "{blank:?}");
        }
    }

    #[tokio::test]
    async fn session_title_without_a_safe_login_is_the_plain_title() {
        // No Claude login to send the message to, so nothing is sent. The
        // directory is not there: a model call that started anyway could not
        // run in it, and would come back with no title at all.
        let title = session_title(
            "Fix the login bug\nsecond line",
            "/nonexistent/worktree",
            None,
        )
        .await;

        assert_eq!(title, Some("Fix the login bug".to_string()));
    }

    #[test]
    fn title_generation_command_runs_on_the_given_accounts_env() {
        let mut account = make_account("a1", 1);
        account.config_dir = "/acc/a1".into();
        let patch = account_env(&Claude, &account, &MemorySecretStore::default()).unwrap();

        let cmd = title_generation_command("name this", "/work/tree", &patch);

        // The account's home is the one the call runs on, and what Verun
        // inherited can't override it.
        assert_eq!(
            env_change(&cmd, "CLAUDE_CONFIG_DIR"),
            EnvChange::Set("/acc/a1".into())
        );
        assert_eq!(env_change(&cmd, "ANTHROPIC_API_KEY"), EnvChange::Removed);
        // The nested-CLI guards of every Claude call Verun starts.
        assert_eq!(env_change(&cmd, "CLAUDECODE"), EnvChange::Removed);
        assert_eq!(
            env_change(&cmd, "CLAUDE_CODE_ENTRYPOINT"),
            EnvChange::Set("verun".into())
        );
        // The rest of the command is the Haiku call, in the worktree.
        assert_eq!(cmd.as_std().get_program(), "claude");
        let args = title_generation_args("name this");
        assert_eq!(
            cmd.as_std().get_args().collect::<Vec<_>>(),
            args.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(
            cmd.as_std().get_current_dir(),
            Some(std::path::Path::new("/work/tree"))
        );
    }

    #[test]
    fn title_generation_command_on_default_touches_only_the_guards() {
        let cmd = title_generation_command("name this", "/work/tree", &EnvPatch::default());

        // The Default login inherits Verun's env as it is, as the call always did.
        for key in ["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"] {
            assert_eq!(env_change(&cmd, key), EnvChange::Untouched, "{key}");
        }
        let mut touched: Vec<String> = cmd
            .as_std()
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        touched.sort();
        assert_eq!(touched, ["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT"]);
    }

    #[test]
    fn title_generation_command_keeps_the_guards_over_the_account_env() {
        let patch = EnvPatch::from_vars(vec![
            ("CLAUDECODE".to_string(), "1".to_string()),
            ("CLAUDE_CODE_ENTRYPOINT".to_string(), "cli".to_string()),
        ]);

        let cmd = title_generation_command("name this", "/work/tree", &patch);

        assert_eq!(env_change(&cmd, "CLAUDECODE"), EnvChange::Removed);
        assert_eq!(
            env_change(&cmd, "CLAUDE_CODE_ENTRYPOINT"),
            EnvChange::Set("verun".into())
        );
    }

    #[test]
    #[cfg(unix)]
    fn verun_mcp_config_path_helper_matches_unix_mcp_path() {
        let app_data = std::path::Path::new("/tmp/verun-app-data");
        let path = verun_mcp_config_path_for_task(app_data, "task-42");
        assert_eq!(
            path,
            Some(crate::mcp::verun_mcp_config_path(app_data, "task-42"))
        );
    }

    #[test]
    #[cfg(not(unix))]
    fn verun_mcp_config_path_helper_is_none_off_unix() {
        let app_data = std::path::Path::new(r"C:\verun-app-data");
        let path = verun_mcp_config_path_for_task(app_data, "task-42");
        assert_eq!(path, None);
    }

    #[test]
    fn side_question_request_has_correct_wire_shape() {
        let body = build_side_question_request("what was that var name?");
        assert_eq!(body["subtype"], "side_question");
        assert_eq!(body["question"], "what was that var name?");
        // No extra top-level fields.
        let obj = body.as_object().expect("object");
        assert_eq!(obj.len(), 2);
    }

    // Note on shape: stream.rs unwraps one `response` layer before resolving
    // the oneshot, so what `parse_side_question_response` sees is the inner
    // `{"response": "...", "synthetic": ...}` object - not the SDK's outer
    // `{"response": {"response": ..., "synthetic": ...}}` envelope.

    #[test]
    fn side_question_response_parses_full_payload() {
        let v = serde_json::json!({ "response": "it was foo", "synthetic": false });
        let parsed = parse_side_question_response(&v).unwrap();
        assert_eq!(
            parsed,
            Some(SideQuestionResponse {
                response: "it was foo".to_string(),
                synthetic: false
            })
        );
    }

    #[test]
    fn side_question_response_parses_synthetic_true() {
        let v = serde_json::json!({ "response": "fallback", "synthetic": true });
        let parsed = parse_side_question_response(&v).unwrap().unwrap();
        assert!(parsed.synthetic);
        assert_eq!(parsed.response, "fallback");
    }

    #[test]
    fn side_question_response_defaults_synthetic_to_false_when_missing() {
        let v = serde_json::json!({ "response": "ok" });
        let parsed = parse_side_question_response(&v).unwrap().unwrap();
        assert!(!parsed.synthetic);
    }

    #[test]
    fn side_question_response_null_response_returns_none() {
        let v = serde_json::json!({ "response": null, "synthetic": false });
        let parsed = parse_side_question_response(&v).unwrap();
        assert_eq!(parsed, None);
    }

    #[test]
    fn side_question_response_missing_response_field_errors() {
        let v = serde_json::json!({ "synthetic": true });
        assert!(parse_side_question_response(&v).is_err());
    }

    #[test]
    fn side_question_response_non_string_response_errors() {
        let v = serde_json::json!({ "response": 42 });
        assert!(parse_side_question_response(&v).is_err());
    }

    #[tokio::test]
    async fn send_side_question_errors_when_session_not_active() {
        let active = new_active_map();
        let pending = new_pending_control_responses();
        let err = send_side_question(&active, &pending, "no-such-session", "hi")
            .await
            .unwrap_err();
        assert!(err.contains("No active session"), "got: {err}");
    }

    // -- Session account on forks --

    use crate::db::tests::{
        make_account, make_project, make_session, make_task, process_write_for_tests, test_pool,
        upsert_account_confirmed,
    };

    #[test]
    fn forked_session_keeps_the_source_account() {
        let mut parent = make_session("t-001");
        parent.name = Some("Refactor".into());
        parent.agent_type = "codex".into();
        parent.model = Some("gpt-5".into());
        parent.account_id = Some("a1".into());
        let usage = db::SessionUsageDelta {
            total_cost: 0.5,
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 30,
            cache_write_tokens: 40,
        };

        let fork = forked_session(
            &parent,
            "t-002",
            "s-fork".into(),
            "resume-fork".into(),
            Some("msg-1"),
            None,
            &usage,
            9000,
        );

        assert_eq!(fork.account_id.as_deref(), Some("a1"));
        assert_eq!(fork.id, "s-fork");
        assert_eq!(fork.task_id, "t-002");
        assert_eq!(fork.name.as_deref(), Some("Refactor (fork)"));
        assert_eq!(fork.resume_session_id.as_deref(), Some("resume-fork"));
        assert_eq!(fork.status, "idle");
        assert_eq!(fork.started_at, 9000);
        assert_eq!(fork.ended_at, None);
        assert_eq!(fork.closed_at, None);
        assert_eq!(fork.parent_session_id.as_deref(), Some("s-001"));
        assert_eq!(fork.forked_at_message_uuid.as_deref(), Some("msg-1"));
        assert_eq!(fork.agent_type, "codex");
        assert_eq!(fork.model.as_deref(), Some("gpt-5"));
        assert_eq!(fork.total_cost, 0.5);
        assert_eq!(
            (
                fork.input_tokens,
                fork.output_tokens,
                fork.cache_read_tokens,
                fork.cache_write_tokens
            ),
            (10, 20, 30, 40)
        );
    }

    #[test]
    fn forked_session_of_a_default_account_session_stays_default() {
        let parent = make_session("t-001");
        let fork = forked_session(
            &parent,
            "t-001",
            "s-fork".into(),
            "resume-fork".into(),
            Some("msg-1"),
            None,
            &db::SessionUsageDelta::default(),
            9000,
        );
        assert_eq!(fork.account_id, None);
    }

    #[tokio::test]
    async fn insert_session_row_tx_persists_account_id() {
        let pool = test_pool().await;
        process_write_for_tests(&pool, db::DbWrite::InsertProject(make_project()))
            .await
            .unwrap();
        process_write_for_tests(&pool, db::DbWrite::InsertTask(make_task("p-001")))
            .await
            .unwrap();
        let mut session = make_session("t-001");
        session.account_id = Some("a1".into());

        let mut tx = pool.begin().await.unwrap();
        insert_session_row_tx(&mut tx, &session).await.unwrap();
        tx.commit().await.unwrap();

        let saved = db::get_session(&pool, "s-001").await.unwrap().unwrap();
        assert_eq!(saved.account_id.as_deref(), Some("a1"));
    }

    // -- Session account at creation --

    #[test]
    fn new_session_records_the_account() {
        let bound = new_session(
            "t-001".into(),
            "claude".into(),
            Some("opus".into()),
            Some("a1".into()),
        );
        assert_eq!(bound.account_id.as_deref(), Some("a1"));
        assert_eq!(bound.task_id, "t-001");
        assert_eq!(bound.agent_type, "claude");
        assert_eq!(bound.model.as_deref(), Some("opus"));
        assert_eq!(bound.status, "idle");

        let default = new_session("t-001".into(), "claude".into(), None, None);
        assert_eq!(default.account_id, None);
    }

    // -- Claude home of a session --

    #[test]
    fn a_fork_to_another_account_writes_its_transcript_in_that_accounts_home() {
        let (from_dir, to_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let homes = ForkHomes {
            from: ClaudeHome::for_config_dir(from_dir.path().to_str().unwrap()),
            to: ClaudeHome::for_config_dir(to_dir.path().to_str().unwrap()),
        };
        let wt = tempfile::tempdir().unwrap();
        let src = homes.from.session_path(wt.path(), "parent-csid");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, "{\"uuid\":\"u1\",\"sessionId\":\"parent-csid\"}\n{\"uuid\":\"a1\",\"sessionId\":\"parent-csid\"}\n").unwrap();

        // No cut: the whole conversation carries over.
        fork_claude_transcript(&homes, wt.path(), "parent-csid", wt.path(), "fork-csid", None).unwrap();
        let dest = homes.to.session_path(wt.path(), "fork-csid");
        assert!(dest.starts_with(to_dir.path()), "got: {dest:?}");
        assert_eq!(std::fs::read_to_string(&dest).unwrap().lines().count(), 2);
        assert!(src.exists(), "the source stays where it was");
    }

    #[test]
    fn a_fork_to_another_account_strips_session_owner_lines() {
        let (from_dir, to_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let homes = ForkHomes {
            from: ClaudeHome::for_config_dir(from_dir.path().to_str().unwrap()),
            to: ClaudeHome::for_config_dir(to_dir.path().to_str().unwrap()),
        };
        let wt = tempfile::tempdir().unwrap();
        let src = homes.from.session_path(wt.path(), "parent-csid");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(
            &src,
            concat!(
                r#"{"type":"user","uuid":"u1","sessionId":"parent-csid"}"#,
                "\n",
                r#"{"type":"session-owner","accountUuid":"acct-old","organizationUuid":"org-old","sessionId":"parent-csid"}"#,
                "\n",
                r#"{"type":"assistant","uuid":"a1","sessionId":"parent-csid"}"#,
                "\n",
            ),
        )
        .unwrap();

        fork_claude_transcript(&homes, wt.path(), "parent-csid", wt.path(), "fork-csid", None).unwrap();
        let dest = homes.to.session_path(wt.path(), "fork-csid");
        let text = std::fs::read_to_string(&dest).unwrap();
        assert!(!text.contains("session-owner"), "stale session-owner leaked: {text}");
        assert_eq!(text.lines().count(), 2);
    }

    #[test]
    fn fork_transcript_stays_in_the_source_accounts_home() {
        let account_dir = tempfile::tempdir().unwrap();
        let home = ClaudeHome::for_config_dir(account_dir.path().to_str().unwrap());
        let homes = ForkHomes { from: home.clone(), to: home.clone() };
        let parent_wt = tempfile::tempdir().unwrap();
        let fork_wt = tempfile::tempdir().unwrap();
        let src = home.session_path(parent_wt.path(), "parent-csid");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(
            &src,
            concat!(
                r#"{"type":"user","uuid":"u1","sessionId":"parent-csid"}"#,
                "\n",
                r#"{"type":"assistant","uuid":"a1","sessionId":"parent-csid"}"#,
                "\n",
                r#"{"type":"user","uuid":"u2","sessionId":"parent-csid"}"#,
                "\n",
            ),
        )
        .unwrap();

        fork_claude_transcript(
            &homes,
            parent_wt.path(),
            "parent-csid",
            fork_wt.path(),
            "fork-csid",
            Some("a1"),
        )
        .unwrap();

        // Same account dir, the fork worktree's own folder in it; cut after
        // the fork point and renumbered.
        let dest = home.session_path(fork_wt.path(), "fork-csid");
        assert!(dest.starts_with(account_dir.path()), "got: {dest:?}");
        let text = std::fs::read_to_string(&dest).unwrap();
        assert_eq!(text.lines().count(), 2, "got: {text}");
        assert!(text.lines().all(|l| l.contains("\"fork-csid\"")));
    }

    #[test]
    fn fork_transcript_reports_a_missing_source() {
        let account_dir = tempfile::tempdir().unwrap();
        let home = ClaudeHome::for_config_dir(account_dir.path().to_str().unwrap());
        let homes = ForkHomes { from: home.clone(), to: home };
        let wt = tempfile::tempdir().unwrap();

        let err = fork_claude_transcript(&homes, wt.path(), "gone", wt.path(), "new", Some("a1"))
            .unwrap_err();
        assert!(err.contains("not found"), "got: {err}");
    }

    #[tokio::test]
    async fn claude_sessions_run_against_their_accounts_home() {
        let pool = test_pool().await;
        upsert_account_confirmed(&pool, make_account("a1", 1))
            .await
            .unwrap();

        let default = ClaudeHome::default_home(std::path::Path::new("/Users/me"), None);

        // An added account: the dir its row stores. The default is not used.
        assert_eq!(
            session_claude_home(&pool, AgentKind::Claude, Some("a1"), Some(default.clone())).await,
            Ok(ClaudeHome::for_config_dir("/tmp/verun-accounts/a1"))
        );
        // The Default account: the process default as it is.
        assert_eq!(
            session_claude_home(&pool, AgentKind::Claude, None, Some(default.clone())).await,
            Ok(default.clone())
        );
        // An account that can't be found is an error, not the Default home.
        assert!(
            session_claude_home(&pool, AgentKind::Claude, Some("nope"), Some(default))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_fork_copies_within_the_parents_account_home() {
        let pool = test_pool().await;
        upsert_account_confirmed(&pool, make_account("a1", 1))
            .await
            .unwrap();
        let mut parent = make_session("t-001");
        parent.account_id = Some("a1".into());

        let a1 = ClaudeHome::for_config_dir("/tmp/verun-accounts/a1");
        assert_eq!(
            fork_claude_home(&pool, &parent, None, None).await,
            Ok(Some(ForkHomes { from: a1.clone(), to: a1 }))
        );
    }

    #[tokio::test]
    async fn a_fork_to_another_account_reads_from_the_parents_home_and_writes_to_the_targets() {
        let pool = test_pool().await;
        upsert_account_confirmed(&pool, make_account("a1", 1)).await.unwrap();
        upsert_account_confirmed(&pool, make_account("a2", 2)).await.unwrap();
        let mut parent = make_session("t-001");
        parent.account_id = Some("a1".into());
        let to_a2 = ForkTarget { account_id: Some("a2".into()) };
        assert_eq!(
            fork_claude_home(&pool, &parent, Some(&to_a2), None).await,
            Ok(Some(ForkHomes {
                from: ClaudeHome::for_config_dir("/tmp/verun-accounts/a1"),
                to: ClaudeHome::for_config_dir("/tmp/verun-accounts/a2"),
            }))
        );
        // To the Default account: its home is the process default.
        let default = ClaudeHome::default_home(std::path::Path::new("/Users/me"), None);
        let to_default = ForkTarget { account_id: None };
        assert_eq!(
            fork_claude_home(&pool, &parent, Some(&to_default), Some(default.clone())).await.unwrap().unwrap().to,
            default
        );
        // A target that isn't a Claude account is refused.
        let to_missing = ForkTarget { account_id: Some("nope".into()) };
        assert!(fork_claude_home(&pool, &parent, Some(&to_missing), None).await.is_err());
    }

    #[test]
    fn a_fork_to_another_account_runs_on_it() {
        let mut parent = make_session("t-001");
        parent.account_id = Some("a1".into());
        let usage = db::SessionUsageDelta::default();
        let target = ForkTarget { account_id: Some("a2".into()) };
        let fork = forked_session(&parent, "t-001", "s".into(), "r".into(), None, Some(&target), &usage, 1);
        assert_eq!(fork.account_id.as_deref(), Some("a2"));
        assert_eq!(fork.forked_at_message_uuid, None);
    }

    #[test]
    fn a_whole_session_fork_copies_every_line_and_all_usage() {
        let lines: Vec<crate::db::OutputLine> = [r#"{"type":"text"}"#, r#"{"type":"verun_turn_snapshot","messageUuid":"m1"}"#, r#"{"type":"text"}"#]
            .iter()
            .enumerate()
            .map(|(i, l)| crate::db::OutputLine { id: i as i64, session_id: "p".into(), line: l.to_string(), emitted_at: 0 })
            .collect();
        assert_eq!(lines_to_copy(&lines, None).unwrap().len(), 3);
        assert_eq!(lines_to_copy(&lines, Some("m1")).unwrap().len(), 2);
        assert!(lines_to_copy(&lines, Some("gone")).is_err());
    }

    #[tokio::test]
    async fn a_fork_of_a_default_session_still_needs_a_home() {
        // Unlike a spawn, a fork has to find the parent's transcript. A
        // Default Claude session with no $HOME to look in is an error, as it
        // was before accounts.
        let pool = test_pool().await;
        let parent = make_session("t-001");
        let err = fork_claude_home(&pool, &parent, None, None).await.unwrap_err();
        assert!(err.contains("HOME"), "got: {err}");

        let default = ClaudeHome::default_home(std::path::Path::new("/Users/me"), None);
        assert_eq!(
            fork_claude_home(&pool, &parent, None, Some(default.clone())).await,
            Ok(Some(ForkHomes { from: default.clone(), to: default }))
        );
    }

    #[tokio::test]
    async fn a_fork_needs_its_account_row() {
        let pool = test_pool().await;
        let mut parent = make_session("t-001");
        parent.account_id = Some("nope".into());

        let err = fork_claude_home(&pool, &parent, None, None).await.unwrap_err();
        assert!(err.contains("nope"), "got: {err}");
    }

    #[tokio::test]
    async fn a_fork_of_another_harness_has_no_claude_transcript_to_copy() {
        // Nothing to find, so nothing to look up and nothing to fail on.
        let pool = test_pool().await;
        let mut parent = make_session("t-001");
        parent.agent_type = "codex".into();
        parent.account_id = Some("codex-account".into());

        assert_eq!(fork_claude_home(&pool, &parent, None, None).await, Ok(None));
    }

    #[tokio::test]
    async fn default_sessions_spawn_without_a_home() {
        // No account and no $HOME to find a home in: the spawn still goes
        // ahead, on the standard layout under "/", where the per-turn snapshot
        // finds no transcript. Claude is no exception.
        let pool = test_pool().await;
        for kind in [AgentKind::Claude, AgentKind::Codex] {
            let home = session_claude_home(&pool, kind, None, None)
                .await
                .unwrap_or_else(|e| panic!("{kind:?} must still spawn: {e}"));
            assert_eq!(home.root(), std::path::Path::new("/.claude"), "{kind:?}");
            assert_eq!(
                home,
                ClaudeHome::default_home(std::path::Path::new("/"), None),
                "{kind:?}"
            );
            assert!(!home.is_account_home(), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn only_a_missing_account_row_stops_a_spawn() {
        // The account is the one thing a spawn can't guess, so it stays an
        // error even where the Default home would fall back.
        let pool = test_pool().await;
        let err = session_claude_home(&pool, AgentKind::Claude, Some("nope"), None)
            .await
            .unwrap_err();
        assert!(err.contains("nope"), "got: {err}");
    }

    #[tokio::test]
    async fn other_harnesses_never_look_up_an_account_for_a_claude_home() {
        // No accounts exist, and no $HOME is needed: nothing but Claude reads
        // this home, so a Codex session must never fail over it.
        let pool = test_pool().await;
        let home = session_claude_home(&pool, AgentKind::Codex, Some("codex-account"), None)
            .await
            .unwrap();
        assert!(!home.is_account_home());
    }

    // -- Env of a session's CLI --

    #[test]
    fn agent_command_applies_account_env() {
        let mut account = make_account("a1", 1);
        account.config_dir = "/acc/a1".into();
        let patch = account_env(&Claude, &account, &MemorySecretStore::default()).unwrap();

        let cmd = build_agent_command(
            "claude",
            &["--print".to_string()],
            "/work/tree",
            worktree::verun_env_vars(3, "/repo"),
            &patch,
        );

        // The account's home, and the Claude vars Verun inherited are gone.
        assert_eq!(
            env_change(&cmd, "CLAUDE_CONFIG_DIR"),
            EnvChange::Set("/acc/a1".into())
        );
        assert_eq!(env_change(&cmd, "ANTHROPIC_API_KEY"), EnvChange::Removed);
        // Verun's own vars and the nested-CLI guards are still applied.
        assert_eq!(
            env_change(&cmd, "VERUN_PORT_0"),
            EnvChange::Set("10030".into())
        );
        assert_eq!(
            env_change(&cmd, "VERUN_REPO_PATH"),
            EnvChange::Set("/repo".into())
        );
        assert_eq!(env_change(&cmd, "CLAUDECODE"), EnvChange::Removed);
        assert_eq!(
            env_change(&cmd, "CLAUDE_CODE_ENTRYPOINT"),
            EnvChange::Set("verun".into())
        );
        // The rest of the command is what was asked for.
        assert_eq!(cmd.as_std().get_program(), "claude");
        assert_eq!(cmd.as_std().get_args().collect::<Vec<_>>(), ["--print"]);
        assert_eq!(
            cmd.as_std().get_current_dir(),
            Some(std::path::Path::new("/work/tree"))
        );
    }

    #[test]
    fn agent_command_default_session_env_untouched() {
        let verun_vars = worktree::verun_env_vars(0, "/repo");
        let cmd = build_agent_command(
            "claude",
            &[],
            "/work/tree",
            verun_vars.clone(),
            &EnvPatch::default(),
        );

        // The Default account inherits Verun's env as it is.
        for key in ["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"] {
            assert_eq!(env_change(&cmd, key), EnvChange::Untouched, "{key}");
        }
        // Nothing is touched beyond what a spawn did before accounts: Verun's
        // vars and the two nested-CLI guards.
        let mut touched: Vec<String> = cmd
            .as_std()
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        touched.sort();
        let mut expected: Vec<String> = verun_vars.into_iter().map(|(key, _)| key).collect();
        expected.extend([
            "CLAUDECODE".to_string(),
            "CLAUDE_CODE_ENTRYPOINT".to_string(),
        ]);
        expected.sort();
        assert_eq!(touched, expected);
    }

    #[test]
    fn agent_command_keeps_the_nested_cli_guards_over_the_account_env() {
        // An account's own vars are applied before the guards, so they cannot
        // make the CLI think it is nested or hide that Verun started it.
        let patch = EnvPatch::from_vars(vec![
            ("CLAUDECODE".to_string(), "1".to_string()),
            ("CLAUDE_CODE_ENTRYPOINT".to_string(), "cli".to_string()),
        ]);

        let cmd = build_agent_command("claude", &[], "/work/tree", vec![], &patch);

        assert_eq!(env_change(&cmd, "CLAUDECODE"), EnvChange::Removed);
        assert_eq!(
            env_change(&cmd, "CLAUDE_CODE_ENTRYPOINT"),
            EnvChange::Set("verun".into())
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn agent_command_spawns_in_the_worktree_with_piped_stdio() {
        let worktree = tempfile::tempdir().unwrap();
        let patch = EnvPatch::from_vars(vec![(
            "CLAUDE_CONFIG_DIR".to_string(),
            "/acc/a1".to_string(),
        )]);
        let script = r#"pwd; printf '%s|%s|%s|' "$CLAUDE_CONFIG_DIR" "$CLAUDE_CODE_ENTRYPOINT" "${CLAUDECODE-unset}"; read line; printf '%s' "$line""#;

        let mut cmd = build_agent_command(
            "sh",
            &["-c".to_string(), script.to_string()],
            worktree.path().to_str().unwrap(),
            vec![],
            &patch,
        );
        // If an assertion fails first, the shell must not stay behind waiting
        // on a stdin nobody writes to.
        cmd.kill_on_drop(true);
        let mut child = cmd.spawn().unwrap();
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(b"hello\n").await.unwrap();
        drop(stdin);
        let output = child.wait_with_output().await.unwrap();

        // Run in the worktree, with the account's env on the child, the
        // guards over whatever this process inherited, and both ends piped.
        let cwd = worktree.path().canonicalize().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("{}\n/acc/a1|verun|unset|hello", cwd.display())
        );
    }

    // -- Order of the spawn path --

    fn account_patch(dir: &str) -> EnvPatch {
        EnvPatch::from_vars(vec![("CLAUDE_CONFIG_DIR".to_string(), dir.to_string())])
    }

    /// What a `RecordingPath` was asked to do.
    #[derive(Debug, PartialEq)]
    enum Step {
        AccountEnv,
        Title,
        Persist,
        Spawn(EnvPatch),
    }

    /// A `SpawnPath` that only notes the steps it is asked to take, in order.
    /// Its account resolves to `account`.
    struct RecordingPath {
        steps: Arc<std::sync::Mutex<Vec<Step>>>,
        account: Result<EnvPatch, String>,
    }

    impl RecordingPath {
        fn new(account: Result<EnvPatch, String>) -> (Self, Arc<std::sync::Mutex<Vec<Step>>>) {
            let steps = Arc::new(std::sync::Mutex::new(Vec::new()));
            let path = Self {
                steps: steps.clone(),
                account,
            };
            (path, steps)
        }

        fn note(&self, step: Step) {
            self.steps.lock().unwrap().push(step);
        }
    }

    impl SpawnPath for RecordingPath {
        async fn account_env(&self) -> Result<EnvPatch, String> {
            self.note(Step::AccountEnv);
            self.account.clone()
        }

        fn start_title_generation(&self) {
            self.note(Step::Title);
        }

        async fn persist_message(&self) {
            self.note(Step::Persist);
        }

        async fn spawn(self, account_env: EnvPatch) -> Result<(), String> {
            self.note(Step::Spawn(account_env));
            Ok(())
        }
    }

    #[tokio::test]
    async fn spawn_path_stops_at_an_account_that_cannot_be_used() {
        let error = AccountError::SignedOut {
            account_id: "a1".into(),
            label: "Acme".into(),
        }
        .to_ipc();
        let (path, steps) = RecordingPath::new(Err(error.clone()));

        let result = run_spawn_path(path).await;

        // The caller gets the error as it is. Nothing else happened: no title
        // call for an account that cannot run, and no message in the history
        // for an agent that never received it (it would show twice once the
        // user fixes the account and sends it again).
        assert_eq!(result, Err(error));
        assert_eq!(*steps.lock().unwrap(), vec![Step::AccountEnv]);
    }

    #[tokio::test]
    async fn spawn_path_names_the_task_and_saves_the_message_once_the_account_passes() {
        let env = account_patch("/acc/a1");
        let (path, steps) = RecordingPath::new(Ok(env.clone()));

        assert_eq!(run_spawn_path(path).await, Ok(()));

        // The account comes first, and the env it found is the one the
        // process spawns with.
        assert_eq!(
            *steps.lock().unwrap(),
            vec![
                Step::AccountEnv,
                Step::Title,
                Step::Persist,
                Step::Spawn(env)
            ]
        );
    }

    #[tokio::test]
    async fn a_spawn_uses_the_env_its_caller_resolved() {
        let env = account_patch("/acc/a1");
        let resolved_again = AtomicBool::new(false);

        let found = resolved_or(Some(env.clone()), || async {
            resolved_again.store(true, Ordering::SeqCst);
            Ok(account_patch("/acc/other"))
        })
        .await;

        assert_eq!(found, Ok(env));
        assert!(
            !resolved_again.load(Ordering::SeqCst),
            "the account was resolved a second time"
        );
    }

    #[tokio::test]
    async fn a_spawn_nobody_resolved_for_resolves_the_account_itself() {
        // Prewarm and any other direct caller: an added account must never
        // start on the Default env because the caller had nothing to pass.
        let env = account_patch("/acc/a1");
        assert_eq!(
            resolved_or(None, || async { Ok(env.clone()) }).await,
            Ok(env)
        );

        let error = AccountError::Removed {
            account_id: "a1".into(),
            label: "Acme".into(),
        }
        .to_ipc();
        assert_eq!(
            resolved_or(None, || async { Err(error.clone()) }).await,
            Err(error)
        );
    }

    // -- A live process on an account that can no longer run --

    /// A live idle process (`cat`, which exits when its stdin closes) that
    /// stands in for a prewarmed persistent CLI.
    fn live_process(task_id: &str) -> ActiveProcess {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().map(AgentStdin::Direct);
        ActiveProcess {
            child: ManagedChild::Direct(child),
            task_id: task_id.to_string(),
            stdin: Arc::new(TokioMutex::new(stdin)),
            busy: Arc::new(AtomicBool::new(false)),
            aborted_turn: Arc::new(AtomicBool::new(false)),
            trust_level: Arc::new(AtomicU8::new(TrustLevel::Normal.to_u8())),
            kind: AgentKind::Claude,
            current_permission_mode: "default".to_string(),
            current_model: None,
            current_thinking_mode: false,
            current_fast_mode: false,
            ack_offset: Arc::new(AtomicU64::new(0)),
            detached: Arc::new(AtomicBool::new(false)),
            #[cfg(unix)]
            shim_context: None,
            rpc_session_id: None,
            rpc_pending: None,
            rpc_next_id: None,
            rpc_current_turn_id: None,
            rpc_events_tx: None,
            rpc_session_meta: None,
        }
    }

    async fn pool_with_account(
        removed_at: Option<i64>,
        signed_in: bool,
    ) -> (SqlitePool, tempfile::TempDir) {
        use crate::accounts::service::tests::{acme, claude_dir, SIGNED_IN};
        let pool = crate::db::tests::test_pool().await;
        let dir = claude_dir(if signed_in { SIGNED_IN } else { "{}" });
        let mut account = acme("a1", &dir);
        account.removed_at = removed_at;
        crate::db::tests::upsert_account_confirmed(&pool, account)
            .await
            .unwrap();
        (pool, dir)
    }

    #[tokio::test]
    async fn get_active_session_ids_excludes_idle_persistent_sessions() {
        let active = new_active_map();
        let idle = live_process("t1");
        let busy = live_process("t2");
        busy.busy.store(true, Ordering::SeqCst);
        active.insert("s-idle".to_string(), idle);
        active.insert("s-busy".to_string(), busy);

        assert_eq!(get_active_session_ids(&active), vec!["s-busy".to_string()]);
    }

    #[cfg(unix)]
    #[test]
    fn reattach_does_not_preserve_stale_running_status_just_for_unread_bytes() {
        // An idle persistent shim with trailing un-acked bytes (e.g. a
        // rate_limit_event) must classify as ReattachedIdle so startup resets
        // any stale DB `status = 'running'` back to `idle`.
        assert_eq!(
            classify_reattach_outcome(false, true, "running"),
            ReattachOutcome::ReattachedIdle
        );
        assert_eq!(
            classify_reattach_outcome(true, false, "running"),
            ReattachOutcome::ReattachedActive
        );
        assert_eq!(
            classify_reattach_outcome(false, false, "background"),
            ReattachOutcome::ReattachedActive
        );
    }

    #[tokio::test]
    async fn reconcile_listed_sessions_heals_stale_running_rows_without_busy_process() {
        let pool = crate::db::tests::test_pool().await;
        let db_tx = crate::db::spawn_write_queue(pool.clone());
        let active = new_active_map();
        let idle = live_process("t1");
        let busy = live_process("t1");
        busy.busy.store(true, Ordering::SeqCst);
        active.insert("s-idle-proc".to_string(), idle);
        active.insert("s-busy-proc".to_string(), busy);

        let make_row = |id: &str, status: &str| db::Session {
            id: id.into(),
            task_id: "t1".into(),
            name: None,
            resume_session_id: None,
            status: status.into(),
            started_at: 1,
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
        };

        let mut rows = vec![
            make_row("s-dead", "running"),
            make_row("s-idle-proc", "running"),
            make_row("s-busy-proc", "running"),
            make_row("s-bg", "background"),
            make_row("s-busy-proc", "idle"),
        ];
        reconcile_listed_sessions(&active, &db_tx, &mut rows);

        assert_eq!(rows[0].status, "idle");
        assert_eq!(rows[1].status, "idle");
        assert_eq!(rows[2].status, "running");
        assert_eq!(rows[3].status, "background");
        assert_eq!(rows[4].status, "running");
    }

    #[tokio::test]
    async fn a_process_that_outlives_its_output_is_stopped() {
        let active = new_active_map();
        let mut proc = live_process("t1");
        proc.child = ManagedChild::Direct(
            tokio::process::Command::new("/bin/sh")
                .args(["-c", "exec >&-; exec sleep 60"])
                .kill_on_drop(true)
                .spawn()
                .unwrap(),
        );
        let detached = proc.detached.clone();
        active.insert("s1".to_string(), proc);

        let finish = finish_process(&active, "s1", &detached, false);
        let status = tokio::time::timeout(Duration::from_secs(10), finish).await;
        assert_eq!(status.expect("still waiting"), Some("error"));
        assert!(!active.contains_key("s1"));
    }

    #[tokio::test]
    async fn an_ended_process_leaves_its_successor_running() {
        let active = new_active_map();
        let old = live_process("t1");
        active.insert("s1".to_string(), live_process("t1"));

        assert_eq!(finish_process(&active, "s1", &old.detached, false).await, None);
        assert!(active.get_mut("s1").unwrap().child.is_alive());
    }

    #[tokio::test]
    async fn starting_a_sessions_process_is_exclusive() {
        let first = lock_session("lock-test").await;
        let second = tokio::time::timeout(Duration::from_millis(50), lock_session("lock-test"));
        assert!(second.await.is_err(), "two starts at once");
        lock_session("lock-test-other").await;
        drop(first);
        lock_session("lock-test").await;
    }

    #[tokio::test]
    async fn a_send_on_a_removed_account_is_refused_and_its_process_stopped() {
        let (pool, _dir) = pool_with_account(Some(1700), true).await;
        let active = new_active_map();
        active.insert("s1".to_string(), live_process("t1"));

        let result = refuse_unusable_account(&pool, &active, "s1", "claude", Some("a1")).await;

        assert_eq!(
            result,
            Err(AccountError::Removed {
                account_id: "a1".into(),
                label: "Acme".into()
            }
            .to_ipc())
        );
        assert!(!active.contains_key("s1"), "the process was left running");
    }

    #[tokio::test]
    async fn a_send_on_a_signed_out_account_is_refused_and_its_process_stopped() {
        let (pool, _dir) = pool_with_account(None, false).await;
        let active = new_active_map();
        active.insert("s1".to_string(), live_process("t1"));

        let result = refuse_unusable_account(&pool, &active, "s1", "claude", Some("a1")).await;

        assert_eq!(
            result,
            Err(AccountError::SignedOut {
                account_id: "a1".into(),
                label: "Acme".into()
            }
            .to_ipc())
        );
        assert!(!active.contains_key("s1"));
    }

    #[tokio::test]
    async fn a_send_on_a_usable_or_default_account_keeps_its_process() {
        let (pool, _dir) = pool_with_account(None, true).await;
        let active = new_active_map();
        active.insert("s1".to_string(), live_process("t1"));

        assert_eq!(
            refuse_unusable_account(&pool, &active, "s1", "claude", Some("a1")).await,
            Ok(())
        );
        assert_eq!(
            refuse_unusable_account(&pool, &active, "s1", "claude", None).await,
            Ok(())
        );
        assert!(active.contains_key("s1"));
    }

    #[tokio::test]
    async fn stopping_sessions_stops_only_the_ones_named() {
        let active = new_active_map();
        active.insert("s1".to_string(), live_process("t1"));
        active.insert("s2".to_string(), live_process("t1"));

        stop_active_sessions(&active, &["s1".to_string(), "unknown".to_string()]).await;

        assert!(!active.contains_key("s1"));
        assert!(active.contains_key("s2"));
    }

    // -- Permission modes of a live Claude process --

    #[test]
    fn a_turn_with_nothing_changed_sends_no_control_request() {
        assert_eq!(
            mode_sync("auto", "auto", false),
            ModeSync { set_model: false, set_permission_mode: false }
        );
    }

    #[test]
    fn leaving_plan_goes_back_to_the_tiers_base_mode() {
        assert_eq!(
            mode_sync("plan", "auto", false),
            ModeSync { set_model: false, set_permission_mode: true }
        );
        assert_eq!(
            mode_sync("plan", "default", false),
            ModeSync { set_model: false, set_permission_mode: true }
        );
    }

    #[test]
    fn a_new_model_asks_for_auto_mode_again() {
        // The CLI drops a session out of auto mode when it switches to a model
        // auto mode doesn't support, and leaves it out after switching back.
        assert_eq!(
            mode_sync("auto", "auto", true),
            ModeSync { set_model: true, set_permission_mode: true }
        );
        // The other modes outlive a model switch.
        assert_eq!(
            mode_sync("default", "default", true),
            ModeSync { set_model: true, set_permission_mode: false }
        );
        assert_eq!(
            mode_sync("plan", "plan", true),
            ModeSync { set_model: true, set_permission_mode: false }
        );
    }

    #[test]
    fn a_tier_change_switches_a_live_process_unless_it_is_planning() {
        assert_eq!(tier_switch_mode("auto", "default"), Some("default"));
        assert_eq!(tier_switch_mode("default", "auto"), Some("auto"));
        assert_eq!(tier_switch_mode("auto", "auto"), None);
        // Plan stays on; leaving it applies the new tier.
        assert_eq!(tier_switch_mode("plan", "auto"), None);
        assert_eq!(tier_switch_mode("plan", "default"), None);
    }

    /// A stand-in for a live Claude: `cat` writes back every control request
    /// it is sent, so a test can read each one and answer it as the CLI would.
    fn echo_cli() -> (
        Child,
        Arc<TokioMutex<Option<AgentStdin>>>,
        tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    ) {
        let mut child = tokio::process::Command::new("cat")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = Arc::new(TokioMutex::new(child.stdin.take().map(AgentStdin::Direct)));
        let lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        (child, stdin, lines)
    }

    /// Read the next control request the stand-in was sent, answer it, and
    /// return its `request`.
    async fn answer_next(
        lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
        pending: &PendingControlResponses,
        answer: Result<serde_json::Value, String>,
    ) -> serde_json::Value {
        let line = lines.next_line().await.unwrap().expect("a control request");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        let id = v["request_id"].as_str().unwrap();
        let (_, tx) = pending.remove(id).expect("the request waits for an answer");
        tx.send(answer).unwrap();
        v["request"].clone()
    }

    const AUTO_REFUSED: &str =
        "Cannot set permission mode to auto: auto mode unavailable for this model";

    #[tokio::test]
    async fn auto_mode_the_cli_refuses_falls_back_to_the_default_mode() {
        let (_child, stdin, mut lines) = echo_cli();
        let pending = new_pending_control_responses();
        let claude = AgentKind::Claude.implementation();

        let cli = async {
            let first = answer_next(&mut lines, &pending, Err(AUTO_REFUSED.into())).await;
            let second =
                answer_next(&mut lines, &pending, Ok(serde_json::json!({"mode": "default"}))).await;
            (first, second)
        };
        let (applied, (first, second)) = tokio::time::timeout(
            Duration::from_secs(10),
            async { tokio::join!(apply_permission_mode(&stdin, &pending, &*claude, "auto"), cli) },
        )
        .await
        .expect("both requests answered");

        assert_eq!(first["mode"], "auto");
        // Left as it was, a process leaving Plan would go on planning.
        assert_eq!(second["mode"], "default");
        match applied {
            Ok(ModeApplied::FellBack { reason }) => assert!(reason.contains(AUTO_REFUSED), "{reason}"),
            other => panic!("expected a fall back, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn auto_mode_the_cli_accepts_is_applied() {
        let (_child, stdin, mut lines) = echo_cli();
        let pending = new_pending_control_responses();
        let claude = AgentKind::Claude.implementation();

        let cli = answer_next(&mut lines, &pending, Ok(serde_json::json!({"mode": "auto"})));
        let (applied, request) = tokio::join!(
            apply_permission_mode(&stdin, &pending, &*claude, "auto"),
            cli
        );

        assert_eq!(request["subtype"], "set_permission_mode");
        assert_eq!(request["mode"], "auto");
        assert_eq!(applied, Ok(ModeApplied::Applied));
    }

    #[tokio::test]
    async fn another_mode_the_cli_refuses_is_an_error() {
        let (_child, stdin, mut lines) = echo_cli();
        let pending = new_pending_control_responses();
        let claude = AgentKind::Claude.implementation();

        let cli = answer_next(&mut lines, &pending, Err("no".into()));
        let (applied, _) = tokio::join!(
            apply_permission_mode(&stdin, &pending, &*claude, "plan"),
            cli
        );

        assert!(applied.is_err(), "{applied:?}");
    }

    /// A live Claude process of `task_id` in `mode`, talking to `stdin`.
    fn live_claude(
        task_id: &str,
        stdin: Arc<TokioMutex<Option<AgentStdin>>>,
        mode: &str,
    ) -> ActiveProcess {
        let mut process = live_process(task_id);
        process.stdin = stdin;
        process.current_permission_mode = mode.to_string();
        process
    }

    /// Read the next frame the stand-in was sent, without answering it.
    async fn next_request(
        lines: &mut tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    ) -> serde_json::Value {
        let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
            .await
            .expect("a frame")
            .unwrap()
            .expect("a control request");
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn a_tier_change_switches_a_live_process_without_waiting_for_the_cli() {
        // While an approval card is open the stream reader waits on the user,
        // so the CLI's answer can't be read: the switch mustn't wait for it.
        let (_child, stdin, mut lines) = echo_cli();
        let pending = new_pending_control_responses();
        let active = new_active_map();
        active.insert("s1".to_string(), live_claude("t1", stdin, "auto"));

        let switches = tokio::time::timeout(
            Duration::from_secs(2),
            switch_live_permission_modes(&active, &pending, "t1", TrustLevel::Supervised),
        )
        .await
        .expect("the switch returns before anyone answers");

        let request = next_request(&mut lines).await;
        assert_eq!(request["request"]["subtype"], "set_permission_mode");
        assert_eq!(request["request"]["mode"], "default");
        assert_eq!(switches.len(), 1);
        assert_eq!(switches[0].session_id, "s1");
        assert_eq!(switches[0].mode, "default");
        assert_eq!(request["request_id"], switches[0].request_id.as_str());
        // Its answer is read whenever the stream reader gets to it.
        assert!(pending.contains_key(&switches[0].request_id));
        assert_eq!(active.get("s1").unwrap().current_permission_mode, "default");
    }

    #[tokio::test]
    async fn a_tier_change_leaves_planning_and_other_tasks_processes_alone() {
        let pending = new_pending_control_responses();
        let active = new_active_map();
        active.insert("planning".to_string(), {
            let mut p = live_process("t1");
            p.current_permission_mode = "plan".to_string();
            p
        });
        active.insert("other-task".to_string(), {
            let mut p = live_process("t2");
            p.current_permission_mode = "default".to_string();
            p
        });

        let switches =
            switch_live_permission_modes(&active, &pending, "t1", TrustLevel::Normal).await;

        assert!(switches.is_empty());
        assert_eq!(active.get("planning").unwrap().current_permission_mode, "plan");
        assert_eq!(active.get("other-task").unwrap().current_permission_mode, "default");
    }

    #[tokio::test]
    async fn a_tier_change_never_undoes_plan_asked_for_while_it_waited() {
        // A turn records Plan, then sends it through the process's stdin. A
        // tier switch that was waiting for that stdin must see Plan once it
        // gets it and stay out of the way, or its mode would land after Plan.
        let (_child, stdin, mut lines) = echo_cli();
        let pending = new_pending_control_responses();
        let active = new_active_map();
        active.insert("s1".to_string(), live_claude("t1", stdin.clone(), "default"));

        let held = stdin.lock().await;
        let switch = tokio::spawn({
            let (active, pending) = (active.clone(), pending.clone());
            async move {
                switch_live_permission_modes(&active, &pending, "t1", TrustLevel::Normal).await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        note_permission_mode(&active, "s1", "plan");
        drop(held);

        let switches = switch.await.unwrap();
        assert!(switches.is_empty());
        assert_eq!(active.get("s1").unwrap().current_permission_mode, "plan");
        // Nothing reached the process.
        let wrote = tokio::time::timeout(Duration::from_millis(300), lines.next_line()).await;
        assert!(wrote.is_err(), "{wrote:?}");
    }

    /// A pending answer to a mode switch, and the end the CLI answers through.
    fn mode_answer(
        pending: &PendingControlResponses,
        request_id: &str,
    ) -> oneshot::Receiver<Result<serde_json::Value, String>> {
        let (tx, rx) = oneshot::channel();
        pending.insert(request_id.to_string(), tx);
        rx
    }

    /// Answer the switch `request_id` as the CLI would.
    fn answer_switch(
        pending: &PendingControlResponses,
        request_id: &str,
        answer: Result<serde_json::Value, String>,
    ) {
        let (_, tx) = pending.remove(request_id).unwrap();
        tx.send(answer).unwrap();
    }

    #[tokio::test]
    async fn a_refused_auto_switch_is_reported_when_its_answer_comes() {
        let pending = new_pending_control_responses();
        let limit = Duration::from_secs(5);

        let answer = mode_answer(&pending, "r1");
        answer_switch(&pending, "r1", Err(AUTO_REFUSED.into()));
        assert_eq!(
            auto_mode_refusal("auto", "r1", answer, &pending, limit).await,
            Some(AUTO_REFUSED.to_string())
        );

        // Only auto can be unavailable.
        let answer = mode_answer(&pending, "r2");
        answer_switch(&pending, "r2", Err("no".into()));
        assert_eq!(auto_mode_refusal("default", "r2", answer, &pending, limit).await, None);

        let answer = mode_answer(&pending, "r3");
        answer_switch(&pending, "r3", Ok(serde_json::json!({"mode": "auto"})));
        assert_eq!(auto_mode_refusal("auto", "r3", answer, &pending, limit).await, None);
    }

    #[tokio::test]
    async fn a_switch_nobody_answers_stops_being_awaited() {
        let pending = new_pending_control_responses();
        let answer = mode_answer(&pending, "r1");

        let refusal =
            auto_mode_refusal("auto", "r1", answer, &pending, Duration::from_millis(50)).await;

        assert_eq!(refusal, None);
        assert!(!pending.contains_key("r1"));
    }

    #[test]
    fn moved_task_prefers_session_name_and_preserves_directory_mode() {
        let parent = Task {
            id: "t1".into(),
            project_id: "p1".into(),
            name: Some("Parent task".into()),
            worktree_path: "/repo/wt1".into(),
            branch: "old-branch".into(),
            created_at: 1,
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
        };
        let mut session = Session {
            id: "s1".into(),
            task_id: "t1".into(),
            name: Some("Auth migration".into()),
            resume_session_id: Some("r1".into()),
            status: "idle".into(),
            started_at: 1,
            ended_at: None,
            total_cost: 0.0,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            parent_session_id: None,
            forked_at_message_uuid: None,
            agent_type: "antigravity".into(),
            model: None,
            closed_at: None,
            account_id: None,
        };

        let moved = build_moved_task(&parent, &session, "/repo/wt2".into(), "new-branch".into(), 2);
        assert_eq!(moved.name.as_deref(), Some("Auth migration"));
        assert_eq!(moved.parent_task_id.as_deref(), Some("t1"));
        assert_eq!(moved.agent_type, "antigravity");
        assert_eq!(moved.worktree_path, "/repo/wt2");
        assert_eq!(moved.branch, "new-branch");
        assert!(!moved.existing_directory);
        assert!(moved.is_git);

        session.name = Some("   ".into());
        let fallback = build_moved_task(&parent, &session, "/repo/wt2".into(), "new-branch".into(), 2);
        assert_eq!(fallback.name.as_deref(), Some("Parent task"));
    }
}
