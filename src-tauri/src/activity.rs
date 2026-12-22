//! Session activity is independent of CLI process liveness.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use tauri::{Emitter, Manager};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Unknown,
    Idle,
    Working,
    Waiting,
    Failed,
    Ended,
}

/// Serializable terminal activity state persisted across live-update restarts
/// so surviving Claude terminals keep their exact sidebar phase (Working /
/// Waiting / Idle / background counts) instead of resetting to Unknown.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivitySnapshot {
    pub phase: Phase,
    #[serde(default)]
    pub pending: BTreeSet<String>,
    #[serde(default)]
    pub pending_tool_names: HashMap<String, String>,
    #[serde(default)]
    pub native_session: Option<String>,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub background: usize,
    #[serde(default)]
    pub background_agents: usize,
    #[serde(default)]
    pub background_shells: usize,
}

/// Only these fields cross the observer bridge. No prompts, paths or tool arguments.
#[derive(Debug, Deserialize, Serialize)]
pub struct HookEvent {
    pub hook_event_name: String,
    pub session_id: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub tool_use_id: Option<String>,
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub elicitation_id: Option<String>,
    #[serde(default)]
    pub notification_type: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// How many background tasks (subagents, background shells) are still
    /// unfinished. Claude sends the full list on Stop/SubagentStop; only the
    /// count crosses the bridge, never their descriptions or commands.
    #[serde(default, deserialize_with = "unfinished_count")]
    pub background_tasks: Option<Background>,
}

/// Unfinished background tasks by kind, so "your turn" can say whether
/// subagents are still working or only a shell or watcher is left.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Background {
    pub agents: usize,
    pub shells: usize,
    pub other: usize,
}
impl Background {
    pub fn total(self) -> usize {
        self.agents + self.shells + self.other
    }
}

fn unfinished_count<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Background>, D::Error> {
    Ok(match serde_json::Value::deserialize(d)? {
        serde_json::Value::Array(tasks) => {
            let mut bg = Background::default();
            for task in tasks.iter().filter(|t| {
                !matches!(
                    t.get("status").and_then(|s| s.as_str()),
                    Some("completed" | "failed" | "killed" | "stopped" | "cancelled")
                )
            }) {
                match task.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                    kind if kind.ends_with("_agent") => bg.agents += 1,
                    kind if kind.ends_with("_bash") || kind.ends_with("_shell") => bg.shells += 1,
                    _ => bg.other += 1,
                }
            }
            Some(bg)
        }
        // What crosses the relay: the counts already split.
        obj @ serde_json::Value::Object(_) => serde_json::from_value(obj).ok(),
        _ => None,
    })
}

/// A terminal turn starting or ending: what moves the session's "last active".
pub fn marks_activity(event: &HookEvent) -> bool {
    event.agent_id.is_none()
        && matches!(
            event.hook_event_name.as_str(),
            "UserPromptSubmit" | "Stop" | "StopFailure"
        )
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Activity {
    pub session_id: String,
    pub launch: String,
    pub revision: u64,
    pub phase: Phase,
    pub coverage: &'static str,
    pub source: &'static str,
    pub harness: &'static str,
    pub pending: BTreeSet<String>,
    /// The last turn ended because the user pressed Esc / Ctrl-C, not because
    /// Claude finished: notifications stay quiet for it.
    pub interrupted: bool,
    #[serde(skip)]
    pending_tool_names: HashMap<String, String>,
    #[serde(skip)]
    native_session: Option<String>,
    #[serde(skip)]
    awaiting_start: bool,
    #[serde(skip)]
    ended: bool,
    #[serde(skip)]
    terminal_id: Option<String>,
    /// Background tasks (subagents, shells, watchers) Claude reported still
    /// unfinished at its last turn end. They don't make the session busy:
    /// Claude is at its prompt, and some never report back.
    pub background: usize,
    /// Of those, subagents and background shells.
    pub background_agents: usize,
    pub background_shells: usize,
}
impl Activity {
    fn new(session: &str, launch: &str) -> Self {
        Self {
            session_id: session.into(),
            launch: launch.into(),
            revision: 0,
            phase: Phase::Unknown,
            coverage: "partial",
            source: "hooks",
            harness: "claude",
            pending: BTreeSet::new(),
            pending_tool_names: HashMap::new(),
            interrupted: false,
            native_session: None,
            awaiting_start: false,
            ended: false,
            terminal_id: None,
            background: 0,
            background_agents: 0,
            background_shells: 0,
        }
    }
    fn set_background(&mut self, bg: Background) {
        self.background = bg.total();
        self.background_agents = bg.agents;
        self.background_shells = bg.shells;
    }
    fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_tool_names.clear();
    }
    fn apply(&mut self, event: &HookEvent) {
        // A subagent finishing is the one subagent event that matters to the
        // parent: it refreshes what the parent's turn left running.
        if event.hook_event_name == "SubagentStop" {
            if let (false, Some(bg)) = (self.ended, event.background_tasks) {
                self.set_background(bg);
            }
            return;
        }
        if self.ended || event.agent_id.is_some() || event.session_id.is_empty() {
            return;
        }
        // Claude reported again: whatever happens next is its doing.
        self.interrupted = false;
        if self.awaiting_start {
            if event.hook_event_name != "SessionStart" {
                return;
            }
            self.awaiting_start = false;
        }
        // A main-agent SessionStart on this PTY's private localhost bridge can
        // rebind to a new native session id (e.g. /compact, /resume, /fork)
        // even when Claude didn't fire a preceding SessionEnd.
        if event.hook_event_name == "SessionStart" {
            let switched = self
                .native_session
                .as_deref()
                .is_some_and(|id| id != event.session_id);
            self.native_session = Some(event.session_id.clone());
            if switched || self.phase == Phase::Unknown {
                self.clear_pending();
                self.phase = Phase::Idle;
            }
            return;
        }
        if let Some(id) = &self.native_session {
            if id != &event.session_id {
                return;
            }
        } else {
            self.native_session = Some(event.session_id.clone());
        }
        let tool = event
            .tool_use_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| format!("tool:{id}"));
        let tool_name = event
            .tool_name
            .as_deref()
            .filter(|name| !name.is_empty());
        let elicitation = event
            .elicitation_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .map(|id| format!("input:{id}"));
        match event.hook_event_name.as_str() {
            "UserPromptSubmit" => {
                self.clear_pending();
                self.phase = Phase::Working;
            }
            "PermissionRequest" => {
                if let Some(id) = tool {
                    if let Some(name) = tool_name {
                        self.pending_tool_names.insert(id.clone(), name.into());
                    }
                    self.pending.insert(id);
                } else if let Some(name) = tool_name {
                    // AskUserQuestion / ExitPlanMode already registered a tool:<id>
                    // wait in PreToolUse; don't add a duplicate anonymous wait.
                    if !self.pending_tool_names.values().any(|n| n == name) {
                        self.pending.insert(format!("perm:{name}"));
                    }
                } else {
                    self.pending.insert("unidentified".into());
                }
                self.phase = Phase::Waiting;
            }
            "Elicitation" => {
                self.pending
                    .insert(elicitation.unwrap_or_else(|| "input:unidentified".into()));
                self.phase = Phase::Waiting;
            }
            "PreToolUse" => {
                if matches!(tool_name, Some("AskUserQuestion" | "ExitPlanMode")) {
                    let key = tool.unwrap_or_else(|| "unidentified".into());
                    if let Some(name) = tool_name {
                        self.pending_tool_names.insert(key.clone(), name.into());
                    }
                    self.pending.insert(key);
                }
                self.phase = if self.pending.is_empty() {
                    Phase::Working
                } else {
                    Phase::Waiting
                };
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                if let Some(id) = tool {
                    self.pending.remove(&id);
                    self.pending_tool_names.remove(&id);
                }
                if let Some(name) = tool_name {
                    self.pending.remove(&format!("perm:{name}"));
                }
                self.pending.remove("unidentified");
                if self.phase == Phase::Waiting && self.pending.is_empty() {
                    self.phase = Phase::Working;
                }
            }
            "ElicitationResult" => {
                if let Some(id) = elicitation {
                    self.pending.remove(&id);
                } else {
                    self.pending.remove("input:unidentified");
                    self.pending.remove("unidentified");
                }
                if self.phase == Phase::Waiting && self.pending.is_empty() {
                    self.phase = Phase::Working;
                }
            }
            "PostToolBatch" => {
                self.clear_pending();
                if self.phase == Phase::Waiting {
                    self.phase = Phase::Working;
                }
            }
            "Stop" => {
                self.clear_pending();
                // Claude is back at its prompt: the user's turn, even with
                // background work left running. Claude's tool hooks flip this
                // back to Working if it picks a result up on its own.
                self.set_background(event.background_tasks.unwrap_or_default());
                self.phase = Phase::Idle;
            }
            "StopFailure" => {
                self.clear_pending();
                self.phase = Phase::Failed;
            }
            "Notification"
                if event.notification_type.as_deref() == Some("idle_prompt") =>
            {
                self.clear_pending();
                self.phase = Phase::Idle;
            }
            "SessionEnd" if matches!(event.reason.as_deref(), Some("clear" | "resume")) => {
                self.clear_pending();
                self.native_session = None;
                self.awaiting_start = true;
                self.phase = Phase::Unknown;
            }
            "SessionEnd" => self.end(Some(0)),
            _ => {}
        }
    }
    /// Esc / Ctrl-C typed into the terminal. Claude fires no Stop hook for an
    /// interrupt, but it lands back at its prompt: the user's turn. If work
    /// actually continues, the next tool hook flips this back to Working.
    fn interrupt(&mut self) {
        if !self.ended {
            self.clear_pending();
            self.phase = Phase::Idle;
            self.interrupted = true;
        }
    }
    fn release(&mut self) {
        self.clear_pending();
        self.ended = true;
        self.phase = Phase::Ended;
    }
    fn end(&mut self, code: Option<u32>) {
        // The first outcome wins: a late PTY exit report must not turn a clean
        // SessionEnd or a deliberate close (release) into a crash, and a late
        // SessionEnd must not mask a real crash.
        if self.ended {
            return;
        }
        self.clear_pending();
        self.ended = true;
        self.phase = if code == Some(0) {
            Phase::Ended
        } else {
            Phase::Failed
        };
    }
}

#[derive(Default)]
pub struct ActivityStore(Mutex<(u64, HashMap<String, Activity>)>);
impl ActivityStore {
    pub fn register(&self, session: &str, launch: &str) -> Activity {
        let mut store = self.0.lock().unwrap();
        store.0 += 1;
        let mut activity = Activity::new(session, launch);
        activity.revision = store.0;
        store.1.insert(session.into(), activity.clone());
        activity
    }
    pub fn export_snapshot(&self, session: &str) -> Option<ActivitySnapshot> {
        let store = self.0.lock().unwrap();
        let state = store.1.get(session)?;
        if state.ended {
            return None;
        }
        Some(ActivitySnapshot {
            phase: state.phase,
            pending: state.pending.clone(),
            pending_tool_names: state.pending_tool_names.clone(),
            native_session: state.native_session.clone(),
            interrupted: state.interrupted,
            background: state.background,
            background_agents: state.background_agents,
            background_shells: state.background_shells,
        })
    }
    pub fn register_rebound(
        &self,
        session: &str,
        launch: &str,
        snapshot: Option<ActivitySnapshot>,
    ) -> Activity {
        let mut store = self.0.lock().unwrap();
        store.0 += 1;
        let mut activity = Activity::new(session, launch);
        activity.revision = store.0;
        if let Some(snap) = snapshot {
            activity.phase = match snap.phase {
                Phase::Unknown => Phase::Idle,
                other => other,
            };
            activity.pending = snap.pending;
            activity.pending_tool_names = snap.pending_tool_names;
            activity.native_session = snap.native_session;
            activity.interrupted = snap.interrupted;
            activity.background = snap.background;
            activity.background_agents = snap.background_agents;
            activity.background_shells = snap.background_shells;
        } else {
            // Upgrading from an older Verun that didn't save ActivitySnapshot:
            // the hook listener rebound cleanly, so start Idle instead of
            // marking every surviving terminal "Status unavailable".
            activity.phase = Phase::Idle;
        }
        store.1.insert(session.into(), activity.clone());
        activity
    }
    pub fn phase_and_background(&self, session: &str) -> Option<(Phase, usize)> {
        self.0
            .lock()
            .unwrap()
            .1
            .get(session)
            .map(|s| (s.phase, s.background))
    }
    pub fn snapshot(&self) -> Vec<Activity> {
        self.0.lock().unwrap().1.values().cloned().collect()
    }
    fn update(
        &self,
        session: &str,
        launch: &str,
        f: impl FnOnce(&mut Activity),
    ) -> Option<Activity> {
        let mut store = self.0.lock().unwrap();
        if store.1.get(session)?.launch != launch {
            return None;
        }
        store.0 += 1;
        let revision = store.0;
        let state = store.1.get_mut(session)?;
        f(state);
        state.revision = revision;
        Some(state.clone())
    }
}
fn publish(app: &tauri::AppHandle, state: Option<Activity>) {
    if let Some(state) = state {
        let _ = app.emit("session-activity", state);
    }
}
pub fn terminal_exit(app: &tauri::AppHandle, terminal: &str, code: Option<u32>) {
    let store = app.state::<ActivityStore>();
    for state in store
        .snapshot()
        .iter()
        .filter(|s| s.terminal_id.as_deref() == Some(terminal))
    {
        publish(
            app,
            store.update(&state.session_id, &state.launch, |s| s.end(code)),
        );
    }
}
pub fn terminal_interrupt(app: &tauri::AppHandle, terminal: &str) {
    let store = app.state::<ActivityStore>();
    for state in store
        .snapshot()
        .iter()
        .filter(|s| s.terminal_id.as_deref() == Some(terminal))
    {
        publish(
            app,
            store.update(&state.session_id, &state.launch, Activity::interrupt),
        );
    }
}
#[tauri::command]
pub fn session_activity_snapshot(state: tauri::State<'_, ActivityStore>) -> Vec<Activity> {
    state.snapshot()
}

const MAX_FRAME: usize = 16 * 1024;
#[derive(Deserialize, Serialize)]
struct Frame {
    token: String,
    event: HookEvent,
}
async fn read_frame(reader: impl tokio::io::AsyncRead + Unpin, token: &str) -> Option<HookEvent> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    reader
        .take((MAX_FRAME + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > MAX_FRAME {
        return None;
    }
    let frame: Frame = serde_json::from_slice(&bytes).ok()?;
    (frame.token == token).then_some(frame.event)
}

/// Run before Tauri initializes: no windows, plugins, database or application state.
/// Using the app executable avoids a stale/missing sidecar in development builds.
pub fn run_hook_if_requested() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--verun-activity") {
        return false;
    }
    if let (Some(address), Some(token)) = (args.get(2), args.get(3)) {
        relay_hook_sync(address, token);
    }
    true
}

/// Short-lived, silent command hook. Failure must never affect a permission decision.
/// Runs synchronously without booting a Tokio runtime so each hook returns in a few ms.
fn relay_hook_sync(address: &str, token: &str) {
    use std::io::{Read, Write};
    let Ok(address) = address.parse::<std::net::SocketAddr>() else {
        return;
    };
    if !address.ip().is_loopback() {
        return;
    }
    let mut bytes = Vec::new();
    if std::io::stdin()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .is_err()
        || bytes.len() > 1024 * 1024
    {
        return;
    }
    let Ok(event) = serde_json::from_slice::<HookEvent>(&bytes) else {
        return;
    };
    let Ok(frame) = serde_json::to_vec(&Frame {
        token: token.into(),
        event,
    }) else {
        return;
    };
    if frame.len() > MAX_FRAME {
        return;
    }
    let timeout = std::time::Duration::from_secs(3);
    // Retry briefly on ConnectionRefused so hooks firing during the 1-2 s
    // live-update restart window still land once the new Verun rebinds the port.
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(2_500);
    let mut socket = loop {
        match std::net::TcpStream::connect_timeout(&address, timeout) {
            Ok(s) => break s,
            Err(e)
                if e.kind() == std::io::ErrorKind::ConnectionRefused
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
            Err(_) => return,
        }
    };
    let _ = socket.set_write_timeout(Some(timeout));
    let _ = socket.set_read_timeout(Some(timeout));
    if socket.write_all(&frame).is_err() {
        return;
    }
    let _ = socket.shutdown(std::net::Shutdown::Write);
    let mut ack = [0u8; 1];
    let _ = socket.read_exact(&mut ack);
}

pub struct ActivityBridge {
    app: tauri::AppHandle,
    session: String,
    launch: String,
    listener: Option<tokio::task::JoinHandle<()>>,
    port: Option<u16>,
    token: Option<String>,
    pub settings: String,
}
impl ActivityBridge {
    pub async fn start(app: tauri::AppHandle, session: &str) -> Result<Self, String> {
        let token = uuid::Uuid::new_v4().to_string();
        Self::start_on(app, session, 0, token, None).await
    }

    /// Rebind an existing Claude terminal's hook listener after a Verun live
    /// update restart using the same localhost port and auth token, restoring
    /// its pre-restart activity snapshot when available.
    #[cfg(unix)]
    pub async fn rebind(
        app: tauri::AppHandle,
        session: &str,
        port: u16,
        token: String,
        snapshot: Option<ActivitySnapshot>,
    ) -> Result<Self, String> {
        Self::start_on(app, session, port, token, Some(snapshot)).await
    }

    pub fn rebind_info(&self) -> Option<(u16, String)> {
        Some((self.port?, self.token.clone()?))
    }

    async fn start_on(
        app: tauri::AppHandle,
        session: &str,
        port: u16,
        token: String,
        rebind_snapshot: Option<Option<ActivitySnapshot>>,
    ) -> Result<Self, String> {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;
        let bound_port = address.port();
        let launch = uuid::Uuid::new_v4().to_string();
        let relay = std::env::current_exe().map_err(|e| e.to_string())?;
        let command = format!(
            "{} --verun-activity {} {}",
            quote(&relay.to_string_lossy()),
            address,
            token
        );
        let settings = hook_settings(&command).to_string();
        let store = app.state::<ActivityStore>();
        let initial = match rebind_snapshot {
            Some(snap) => store.register_rebound(session, &launch, snap),
            None => store.register(session, &launch),
        };
        publish(&app, Some(initial));
        let listener_app = app.clone();
        let listener_session = session.to_owned();
        let listener_launch = launch.clone();
        let listener_token = token.clone();
        let listener = tokio::spawn(async move {
            // Command hooks wait for an acknowledgement, retaining event order.
            while let Ok((mut socket, _)) = listener.accept().await {
                let event = tokio::time::timeout(
                    std::time::Duration::from_secs(1),
                    read_frame(&mut socket, &listener_token),
                )
                .await;
                if let Ok(Some(event)) = event {
                    if marks_activity(&event) {
                        if let Some(db) = listener_app.try_state::<crate::db::DbWriteTx>() {
                            let _ = db.try_send(crate::db::DbWrite::TouchSession {
                                id: listener_session.clone(),
                                at: crate::task::epoch_ms(),
                            });
                        }
                        let _ = listener_app.emit("session-touched", &listener_session);
                    }
                    let store = listener_app.state::<ActivityStore>();
                    publish(
                        &listener_app,
                        store.update(&listener_session, &listener_launch, |s| s.apply(&event)),
                    );
                }
                let _ = socket.write_all(&[1]).await;
            }
        });
        Ok(Self {
            app,
            session: session.into(),
            launch,
            listener: Some(listener),
            port: Some(bound_port),
            token: Some(token),
            settings,
        })
    }
    pub fn unavailable(app: tauri::AppHandle, session: &str) -> Self {
        let launch = uuid::Uuid::new_v4().to_string();
        let store = app.state::<ActivityStore>();
        store.register(session, &launch);
        publish(
            &app,
            store.update(session, &launch, |s| s.coverage = "unavailable"),
        );
        Self {
            app,
            session: session.into(),
            launch,
            listener: None,
            port: None,
            token: None,
            settings: String::new(),
        }
    }
    pub fn attach(&self, terminal: &str) {
        let store = self.app.state::<ActivityStore>();
        publish(
            &self.app,
            store.update(&self.session, &self.launch, |s| {
                s.terminal_id = Some(terminal.into())
            }),
        );
    }
}
impl Drop for ActivityBridge {
    fn drop(&mut self) {
        if let Some(listener) = &self.listener {
            listener.abort();
        }
        let store = self.app.state::<ActivityStore>();
        publish(
            &self.app,
            store.update(&self.session, &self.launch, Activity::release),
        );
    }
}
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
fn hook_settings(command: &str) -> serde_json::Value {
    let mut hooks = serde_json::Map::new();
    for event in [
        "SessionStart",
        "UserPromptSubmit",
        "PreToolUse",
        "PermissionRequest",
        "PermissionDenied",
        "PostToolUse",
        "PostToolUseFailure",
        "PostToolBatch",
        "Stop",
        "StopFailure",
        "SubagentStop",
        "SessionEnd",
        "Elicitation",
        "ElicitationResult",
        "Notification",
    ] {
        hooks.insert(
            event.into(),
            serde_json::json!([{"hooks":[{"type":"command","command":command,"timeout":5}]}]),
        );
    }
    serde_json::json!({"hooks": hooks})
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(name: &str, id: &str) -> HookEvent {
        serde_json::from_value(
            json!({"hook_event_name":name,"session_id":"claude-1","tool_use_id":id}),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn transport_rejects_wrong_token_and_oversized_payload() {
        let valid = serde_json::json!({"token":"secret","event":{"hook_event_name":"Stop","session_id":"c"}}).to_string();
        assert!(read_frame(valid.as_bytes(), "secret").await.is_some());
        assert!(read_frame(valid.as_bytes(), "wrong").await.is_none());
        let large = vec![b' '; MAX_FRAME + 1];
        assert!(read_frame(large.as_slice(), "secret").await.is_none());
    }

    #[test]
    fn claude_permission_without_id_resolves_after_its_tool_batch() {
        let mut state = Activity::new("s", "l");
        state.apply(&serde_json::from_value(serde_json::json!({"session_id":"claude-1","hook_event_name":"PermissionRequest","tool_name":"Bash"})).unwrap());
        assert_eq!(state.phase, Phase::Waiting);
        state.apply(&event("PostToolBatch", ""));
        assert_eq!(state.phase, Phase::Working);
    }

    #[test]
    fn clear_switches_native_session_without_restarting_the_pty() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        let clear: HookEvent = serde_json::from_value(serde_json::json!({"session_id":"claude-1","hook_event_name":"SessionEnd","reason":"clear"})).unwrap();
        state.apply(&clear);
        assert_eq!(state.phase, Phase::Unknown);
        let mut start = event("SessionStart", "");
        start.session_id = "claude-2".into();
        state.apply(&start);
        start.hook_event_name = "UserPromptSubmit".into();
        state.apply(&start);
        state.apply(&event("Stop", ""));
        assert_eq!(state.phase, Phase::Working);
    }

    #[test]
    fn closing_terminal_releases_its_override_after_a_crash() {
        let mut state = Activity::new("s", "l");
        state.end(Some(1));
        state.release();
        assert_eq!(state.phase, Phase::Ended);
    }

    #[test]
    fn closing_terminal_before_its_exit_is_reported_does_not_fake_a_crash() {
        // Verun drops the bridge first, then kills the PTY; the reader thread
        // reports the kill afterwards with no exit code.
        let mut state = Activity::new("s", "l");
        state.apply(&event("Stop", ""));
        state.release();
        state.end(None);
        assert_eq!(state.phase, Phase::Ended);
    }

    #[test]
    fn late_session_end_does_not_mask_a_crash() {
        let mut state = Activity::new("s", "l");
        state.end(Some(1));
        state.end(Some(0));
        assert_eq!(state.phase, Phase::Failed);
    }

    #[test]
    fn waits_are_independent_and_pretool_does_not_resolve_permission() {
        let mut state = Activity::new("session", "launch");
        state.apply(&event("UserPromptSubmit", ""));
        assert_eq!(state.phase, Phase::Working);
        for id in ["a", "b"] {
            state.apply(&event("PermissionRequest", id));
        }
        state.apply(&event("PreToolUse", "a"));
        state.apply(&event("PostToolUse", "a"));
        assert_eq!(state.phase, Phase::Waiting);
        state.apply(&event("PostToolUseFailure", "b"));
        assert_eq!(state.phase, Phase::Working);
    }

    #[test]
    fn subagent_and_foreign_session_cannot_finish_parent() {
        let mut state = Activity::new("session", "launch");
        state.apply(&event("UserPromptSubmit", ""));
        let mut stop = event("Stop", "");
        stop.agent_id = Some("child".into());
        state.apply(&stop);
        stop.agent_id = None;
        stop.session_id = "foreign".into();
        state.apply(&stop);
        assert_eq!(state.phase, Phase::Working);
        state.apply(&event("Stop", ""));
        assert_eq!(state.phase, Phase::Idle);
    }

    #[test]
    fn interrupted_and_ended_launches_cannot_stay_busy() {
        let mut state = Activity::new("session", "launch");
        state.apply(&event("PermissionRequest", "a"));
        // Esc / Ctrl-C lands Claude back at its prompt: the user's turn, not
        // an unknown state. The next hook corrects it if work continues.
        state.interrupt();
        assert_eq!(state.phase, Phase::Idle);
        assert!(state.pending.is_empty());
        state.apply(&event("UserPromptSubmit", ""));
        state.end(Some(1));
        state.apply(&event("PostToolUse", "a"));
        assert_eq!(state.phase, Phase::Failed);
    }

    #[test]
    fn a_turn_that_ends_with_background_work_is_the_users_turn_with_a_count() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        let stop: HookEvent = serde_json::from_value(json!({
            "hook_event_name": "Stop", "session_id": "claude-1",
            "background_tasks": [
                {"id": "a1", "type": "local_agent", "status": "running", "description": "secret"},
                {"id": "w1", "type": "artifact_watch", "status": "running"}
            ]
        })).unwrap();
        state.apply(&stop);
        // Claude finished its turn and is at its prompt: not working, even
        // though work it started keeps going (and may never report back).
        assert_eq!(state.phase, Phase::Idle);
        assert_eq!(state.background, 2);
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(wire["background"], 2);
        assert_eq!(wire["backgroundAgents"], 1);
        assert_eq!(wire["backgroundShells"], 0);
        // A subagent reporting back updates the count.
        let done: HookEvent = serde_json::from_value(json!({
            "hook_event_name": "SubagentStop", "session_id": "claude-1", "agent_id": "a1",
            "background_tasks": [{"id": "w1", "type": "artifact_watch", "status": "running"}]
        })).unwrap();
        state.apply(&done);
        assert_eq!(state.background, 1);
        assert_eq!(state.background_agents, 0);
        assert_eq!(state.phase, Phase::Idle);
        // Claude picking a result up and working on it is working again.
        let mut tool = event("PreToolUse", "t");
        tool.session_id = "claude-1".into();
        state.apply(&tool);
        assert_eq!(state.phase, Phase::Working);
        // The next turn end carries the fresh count.
        let mut stop = event("Stop", "");
        stop.session_id = "claude-1".into();
        stop.background_tasks = Some(Background::default());
        state.apply(&stop);
        assert_eq!((state.phase, state.background), (Phase::Idle, 0));
    }

    #[test]
    fn turns_starting_and_ending_mark_the_session_active() {
        for name in ["UserPromptSubmit", "Stop", "StopFailure"] {
            assert!(marks_activity(&event(name, "")), "{name}");
        }
        for name in ["PreToolUse", "PostToolUse", "Notification", "SessionStart"] {
            assert!(!marks_activity(&event(name, "")), "{name}");
        }
        let mut sub = event("Stop", "");
        sub.agent_id = Some("child".into());
        assert!(!marks_activity(&sub), "a subagent's turn is not the session's");
    }

    #[test]
    fn background_tasks_cross_the_bridge_as_a_count_only() {
        let input = json!({"hook_event_name":"Stop","session_id":"c","background_tasks":[
            {"id":"b1","type":"local_bash","status":"running","command":"export TOKEN=hunter2"},
            {"id":"b2","type":"local_agent","status":"completed","description":"done"}]});
        let event: HookEvent = serde_json::from_value(input).unwrap();
        let wire = serde_json::to_string(&event).unwrap();
        assert!(!wire.contains("hunter2"));
        assert!(!wire.contains("local_bash"));
        // Round-trips through the relay frame as the count of unfinished tasks.
        let back: HookEvent = serde_json::from_str(&wire).unwrap();
        assert_eq!(back.background_tasks, Some(Background { agents: 0, shells: 1, other: 0 }));
    }

    #[test]
    fn background_tasks_split_into_agents_shells_and_the_rest() {
        let input = json!({"hook_event_name":"Stop","session_id":"c","background_tasks":[
            {"id":"a1","type":"local_agent","status":"running"},
            {"id":"a2","type":"remote_agent","status":"pending"},
            {"id":"a3","type":"local_agent","status":"completed"},
            {"id":"b1","type":"local_bash","status":"running"},
            {"id":"w1","type":"artifact_watch","status":"running"}]});
        let event: HookEvent = serde_json::from_value(input).unwrap();
        let bg = event.background_tasks.unwrap();
        assert_eq!(bg, Background { agents: 2, shells: 1, other: 1 });
        assert_eq!(bg.total(), 4);
    }

    #[test]
    fn an_interrupt_is_marked_as_the_users_own_stop_until_claude_reports_again() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        state.interrupt();
        assert!(state.interrupted, "Esc / Ctrl-C ended this turn, not Claude");
        state.apply(&event("UserPromptSubmit", ""));
        assert!(!state.interrupted);
    }

    #[test]
    fn hook_payload_discards_content_and_arguments() {
        let input = json!({"hook_event_name":"PreToolUse", "session_id":"c", "tool_name":"AskUserQuestion", "tool_use_id":"ask", "tool_input":{"secret":"hidden"},"prompt":"private"});
        let event: HookEvent = serde_json::from_value(input).unwrap();
        let wire = serde_json::to_string(&event).unwrap();
        assert!(!wire.contains("private"));
        assert!(!wire.contains("hidden"));
        let mut state = Activity::new("s", "l");
        state.apply(&event);
        assert_eq!(state.phase, Phase::Waiting);
    }

    #[test]
    fn stale_launch_is_rejected() {
        let store = ActivityStore::default();
        store.register("s", "old");
        store.register("s", "new");
        assert!(store
            .update("s", "old", |s| s.apply(&event("UserPromptSubmit", "")))
            .is_none());
        assert_eq!(store.snapshot()[0].phase, Phase::Unknown);
    }

    #[test]
    fn anonymous_permission_request_resolves_on_post_tool_use_without_post_tool_batch() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        // Real Claude Code omits tool_use_id on PermissionRequest, then sends
        // PostToolUse with tool_use_id + tool_name after the user approves.
        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PreToolUse",
                "tool_use_id": "t1",
                "tool_name": "Bash"
            }))
            .unwrap(),
        );
        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PermissionRequest",
                "tool_name": "Bash"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Waiting);

        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PostToolUse",
                "tool_use_id": "t1",
                "tool_name": "Bash"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Working);
        assert!(state.pending.is_empty());
    }

    #[test]
    fn ask_user_question_plus_anonymous_permission_request_resolves_when_answered() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PreToolUse",
                "tool_use_id": "ask-1",
                "tool_name": "AskUserQuestion"
            }))
            .unwrap(),
        );
        // Claude also fires PermissionRequest without tool_use_id for the same prompt.
        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PermissionRequest",
                "tool_name": "AskUserQuestion"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Waiting);

        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-1",
                "hook_event_name": "PostToolUse",
                "tool_use_id": "ask-1",
                "tool_name": "AskUserQuestion"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Working);
        assert!(state.pending.is_empty());
    }

    #[test]
    fn late_post_tool_use_after_stop_does_not_reenter_working() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        state.apply(&event("Stop", ""));
        assert_eq!(state.phase, Phase::Idle);

        // Concurrent/out-of-order PostToolUse arriving after Stop must not
        // flip an idle terminal back to Working forever.
        state.apply(&event("PostToolUse", "t-late"));
        assert_eq!(state.phase, Phase::Idle);
        state.apply(&event("PostToolUseFailure", "t-late-2"));
        assert_eq!(state.phase, Phase::Idle);
    }

    #[test]
    fn main_session_start_rebinds_native_session_id_without_prior_session_end() {
        let mut state = Activity::new("s", "l");
        state.apply(&event("UserPromptSubmit", ""));
        assert_eq!(state.phase, Phase::Working);

        // E.g. /compact or /resume switches session_id via SessionStart.
        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-2",
                "hook_event_name": "SessionStart"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Idle);

        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-2",
                "hook_event_name": "UserPromptSubmit"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Working);

        state.apply(
            &serde_json::from_value(json!({
                "session_id": "claude-2",
                "hook_event_name": "Stop"
            }))
            .unwrap(),
        );
        assert_eq!(state.phase, Phase::Idle);
    }

    #[test]
    fn activity_snapshot_round_trips_phase_pending_background_and_native_session() {
        let store1 = ActivityStore::default();
        store1.register("s", "l1");
        store1.update("s", "l1", |s| {
            s.apply(&event("UserPromptSubmit", ""));
            s.apply(
                &serde_json::from_value(json!({
                    "session_id": "claude-1",
                    "hook_event_name": "PermissionRequest",
                    "tool_name": "Bash"
                }))
                .unwrap(),
            );
        });
        let snap = store1.export_snapshot("s").expect("snapshot exported");
        assert_eq!(snap.phase, Phase::Waiting);

        let store2 = ActivityStore::default();
        let restored = store2.register_rebound("s", "l2", Some(snap));
        assert_eq!(restored.phase, Phase::Waiting);
        assert!(!restored.pending.is_empty());

        // Subsequent hook on the same native_session resolves cleanly after restart.
        let updated = store2
            .update("s", "l2", |s| {
                s.apply(
                    &serde_json::from_value(json!({
                        "session_id": "claude-1",
                        "hook_event_name": "PostToolUse",
                        "tool_use_id": "t1",
                        "tool_name": "Bash"
                    }))
                    .unwrap(),
                );
            })
            .unwrap();
        assert_eq!(updated.phase, Phase::Working);
    }

    #[test]
    fn rebound_terminal_without_saved_snapshot_starts_idle_not_unknown() {
        let store = ActivityStore::default();
        let restored = store.register_rebound("s", "l2", None);
        assert_eq!(restored.phase, Phase::Idle);
    }
}
