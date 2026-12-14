use crate::accounts::env::EnvPatch;
use crate::{env_path, pty_output::OutputBuffer};
use dashmap::DashMap;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Serialize;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

/// Maximum bytes of raw PTY output retained per terminal for scrollback replay
/// on attach (e.g. when a task is opened in a new window). 256 KB holds ~2500
/// lines of typical text at 100 chars/line - more than enough for a typical
/// terminal viewport.
pub const REPLAY_BUFFER_CAP: usize = 256 * 1024;

// ---------------------------------------------------------------------------
// PTY handle & map
// ---------------------------------------------------------------------------

/// Bounded chunk-keyed ring buffer of raw PTY output. Chunks are preserved
/// whole (never split in the middle of a multibyte char) so `snapshot` always
/// returns valid UTF-8. The newest chunk is never evicted, so a single chunk
/// larger than `cap` is still surfaced on snapshot.
pub struct PtyBuffer {
    chunks: VecDeque<String>,
    byte_len: usize,
    cap: usize,
    /// Monotonically increasing count of total bytes ever written, regardless
    /// of what's still in the buffer. Used as a sequence number so clients can
    /// dedupe live events against a snapshot.
    total_written: u64,
}

impl PtyBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            byte_len: 0,
            cap,
            total_written: 0,
        }
    }

    pub fn append(&mut self, chunk: &str) {
        self.total_written = self.total_written.saturating_add(chunk.len() as u64);
        self.byte_len += chunk.len();
        self.chunks.push_back(chunk.to_string());
        while self.byte_len > self.cap && self.chunks.len() > 1 {
            if let Some(front) = self.chunks.pop_front() {
                self.byte_len -= front.len();
            }
        }
    }

    /// Returns (concatenated contents, total bytes ever written).
    pub fn snapshot(&self) -> (String, u64) {
        let mut out = String::with_capacity(self.byte_len);
        for c in &self.chunks {
            out.push_str(c);
        }
        (out, self.total_written)
    }

    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    /// Stream offset of the oldest byte still retained.
    pub fn start(&self) -> u64 {
        self.total_written - self.byte_len as u64
    }

    /// Up to `max` bytes starting at stream offset `from` (clamped to the
    /// oldest retained byte), plus the stream offset just past them. Copies
    /// only the requested window - never the whole replay buffer - and never
    /// splits a multibyte char at either end.
    pub fn read_from(&self, from: u64, max: usize) -> (String, u64) {
        let mut pos = from.max(self.start());
        let mut out = String::new();
        let mut chunk_start = self.start();
        for chunk in &self.chunks {
            let chunk_end = chunk_start + chunk.len() as u64;
            if chunk_end > pos {
                let mut lo = (pos - chunk_start) as usize;
                while !chunk.is_char_boundary(lo) {
                    lo += 1;
                }
                let room = max - out.len();
                let mut hi = (lo + room).min(chunk.len());
                while !chunk.is_char_boundary(hi) {
                    hi -= 1;
                }
                if hi <= lo {
                    // Out of room, or the next char does not fit in it.
                    break;
                }
                out.push_str(&chunk[lo..hi]);
                pos = chunk_start + hi as u64;
                if hi < chunk.len() || out.len() >= max {
                    break;
                }
            }
            chunk_start = chunk_end;
        }
        (out, pos)
    }
}

pub enum PtyBackend {
    Direct {
        master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
        child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    },
    #[cfg(unix)]
    Shim {
        control: crate::shim::ShimPtyControl,
        shim_dir: std::path::PathBuf,
        terminal_id: String,
    },
}

impl PtyBackend {
    pub fn resize(&self, size: PtySize) -> Result<(), String> {
        match self {
            PtyBackend::Direct { master, .. } => {
                let m = master
                    .lock()
                    .map_err(|e| format!("Master lock failed: {e}"))?;
                m.resize(size)
                    .map_err(|e| format!("PTY resize failed: {e}"))
            }
            #[cfg(unix)]
            PtyBackend::Shim { control, .. } => control.resize(size.rows, size.cols),
        }
    }

    pub fn get_size(&self) -> Option<PtySize> {
        match self {
            PtyBackend::Direct { master, .. } => master.lock().ok()?.get_size().ok(),
            #[cfg(unix)]
            PtyBackend::Shim { control, .. } => {
                let (rows, cols) = control.get_size();
                Some(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
            }
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            PtyBackend::Direct { child, .. } => child.try_lock().ok()?.process_id(),
            #[cfg(unix)]
            PtyBackend::Shim { control, .. } => control.pid(),
        }
    }

    pub fn is_shimmed(&self) -> bool {
        #[cfg(unix)]
        {
            matches!(self, PtyBackend::Shim { .. })
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

pub struct PtyHandle {
    pub cwd: String,
    pub pid: Option<u32>,
    pub task_id: String,
    /// Display name shown in terminal tab (shell name, "Dev Server", "Setup", etc.)
    pub name: String,
    /// True when spawned as a project start command (auto-exits on completion).
    pub is_start_command: bool,
    /// "setup" or "destroy" when spawned as a lifecycle hook, else None.
    pub hook_type: Option<String>,
    pub backend: PtyBackend,
    /// Dedicated FIFO writer queue so large pastes never hold the DashMap shard
    /// lock or reorder concurrent `pty_write` calls.
    pub writer_tx: std::sync::mpsc::Sender<Vec<u8>>,
    pub output: Arc<OutputBuffer>,
}

/// terminal_id → active PTY handle
pub type ActivePtyMap = Arc<DashMap<String, PtyHandle>>;

pub fn new_active_pty_map() -> ActivePtyMap {
    Arc::new(DashMap::new())
}

// ---------------------------------------------------------------------------
// Events emitted to frontend
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyOutputEvent {
    pub terminal_id: String,
    pub data: String,
    pub sequence: u64,
    /// Total bytes ever written to this PTY (including this chunk). Clients use
    /// this to dedupe against an initial snapshot returned from `pty_list_for_task`.
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyListEntry {
    pub terminal_id: String,
    pub task_id: String,
    pub name: String,
    pub is_start_command: bool,
    pub hook_type: Option<String>,
    /// Everything still in the replay buffer - typically the last ~256 KB of output.
    pub buffered_output: String,
    /// Seq (total bytes ever written) at the moment the snapshot was taken.
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PtyExitedEvent {
    pub terminal_id: String,
    pub exit_code: Option<u32>,
}

// ---------------------------------------------------------------------------
// PTY lifecycle
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnResult {
    pub terminal_id: String,
    pub shell_name: String,
}

/// The command a PTY starts: the user's `shell` in `cwd`, with `TERM` set and
/// `env` applied on top of the env this process inherited. Also returns whether
/// `initial_command` still has to be typed into the shell once it is up.
///
/// When `direct_command` is true and there is a command, the shell runs it
/// directly — the PTY process IS the command, so when it exits (Ctrl+C, crash,
/// etc.) the PTY exits too. Without one it falls back to an interactive shell.
fn pty_command(
    shell: &str,
    cwd: &str,
    initial_command: Option<&str>,
    direct_command: bool,
    env: &EnvPatch,
) -> (CommandBuilder, bool) {
    let mut cmd = CommandBuilder::new(shell);
    let write_initial = match initial_command {
        Some(command) if direct_command => {
            #[cfg(not(target_os = "windows"))]
            {
                // -lic: login + interactive + command — sources .zshrc/.bashrc
                // so nvm/fnm/etc set the correct Node version
                cmd.args(["-lic", command]);
            }
            #[cfg(target_os = "windows")]
            {
                cmd.args(["-c", command]);
            }
            false // don't write to stdin — command is an arg
        }
        _ => {
            // Login shell for $PATH, aliases, etc.
            #[cfg(not(target_os = "windows"))]
            cmd.arg("-l");
            // A direct command took the arm above, so a command left here is
            // for an interactive shell: it gets typed in.
            initial_command.is_some()
        }
    };
    cmd.cwd(cwd);
    cmd.env("TERM", "xterm-256color");
    env.apply_to_pty(&mut cmd);
    (cmd, write_initial)
}

/// Spawn a new PTY running the user's shell in the given working directory.
/// If `initial_command` is provided, it will be written to the PTY immediately after spawn.
/// If `direct_command` is true, the command is run directly via `sh -c` instead of inside
/// a login shell — the PTY exits when the command exits (good for dev servers / start commands).
///
/// `env` is applied on top of the env this process inherited: the vars it
/// removes are dropped and the ones it sets are added. Callers with nothing to
/// change pass `EnvPatch::default()`.
///
/// `name_override` sets the display name shown in the terminal tab. When `None`,
/// the shell's basename is used (e.g. "zsh"). `is_start_command` and `hook_type`
/// are persisted on the handle so `pty_list_for_task` can surface them when a
/// new window attaches.
fn start_pty_pump(app: AppHandle, output: Arc<OutputBuffer>, terminal_id: String) {
    // Coalesce bursts before IPC, and allow only one batch in xterm's parser
    // queue. No timer runs while the terminal is idle. Output is routed only
    // to the window that registered the xterm instance.
    tauri::async_runtime::spawn(async move {
        loop {
            output.changed.notified().await;
            if let Some(pause) = output.coalesce_pause() {
                tokio::time::sleep(pause).await;
            }
            if let Some(batch) = output.next_batch() {
                let window = batch.window;
                if app
                    .emit_to(
                        window.as_str(),
                        "pty-output",
                        PtyOutputEvent {
                            terminal_id: terminal_id.clone(),
                            sequence: batch.sequence,
                            seq: batch.seq,
                            data: batch.data,
                        },
                    )
                    .is_err()
                {
                    output.detach(&window);
                }
            }
            if let Some(exit_code) = output.take_exit() {
                let _ = app.emit(
                    "pty-exited",
                    PtyExitedEvent {
                        terminal_id: terminal_id.clone(),
                        exit_code,
                    },
                );
            }
            if output.is_closed() {
                break;
            }
        }
    });
}

#[cfg(unix)]
fn start_shimmed_pty_tasks(
    app: AppHandle,
    terminal_id: String,
    shim_dir: std::path::PathBuf,
    output: Arc<OutputBuffer>,
    control: crate::shim::ShimPtyControl,
    mut stdout_rx: tokio::sync::mpsc::UnboundedReceiver<(u64, Vec<u8>)>,
) {
    start_pty_pump(app.clone(), Arc::clone(&output), terminal_id.clone());
    tauri::async_runtime::spawn(async move {
        let mut pending: Vec<u8> = Vec::new();
        let started = std::time::Instant::now();
        let mut tail = String::new();
        while let Some((_offset, chunk)) = stdout_rx.recv().await {
            env_path::record_pty_output();
            let data = decode_pty_chunk(&mut pending, &chunk);
            if data.is_empty() {
                continue;
            }
            crate::logfile::keep_tail(&mut tail, &data, crate::logfile::EXIT_TAIL_BYTES);
            if !output.push(&data) {
                break;
            }
        }
        // If we detached for a live update, do NOT mark the PTY exited or erase
        // its metadata — the relaunched Verun process will reattach to it.
        if control.is_detached() {
            return;
        }
        let exit_code = control.exit_code();
        eprintln!(
            "{}",
            crate::logfile::exit_report(
                &terminal_id,
                exit_code,
                started.elapsed().as_millis(),
                &tail,
            )
        );
        crate::shim::remove_meta_files(&shim_dir, &terminal_id);
        output.finish(exit_code);
        crate::activity::terminal_exit(&app, &terminal_id, exit_code);
    });
}

/// Reattach to a live PTY `verun-shim` discovered on startup after an update.
#[cfg(unix)]
pub async fn reattach_pty_shim(
    app: AppHandle,
    map: ActivePtyMap,
    shim_dir: std::path::PathBuf,
    meta: crate::shim::PtyMeta,
) -> Result<String, String> {
    let bundle = crate::shim::attach_pty_shim(&meta.socket_path).await?;
    let terminal_id = meta.terminal_id.clone();
    let control = bundle.control;
    let pid = control.pid();

    // Dedicated writer forwarder into the shim's unbounded command channel.
    let writer_ctl = control.clone();
    let (writer_tx, writer_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = writer_rx.recv() {
            if writer_ctl.write(bytes).is_err() {
                break;
            }
        }
    });

    let output = Arc::new(OutputBuffer::default());
    map.insert(
        terminal_id.clone(),
        PtyHandle {
            cwd: meta.cwd,
            pid,
            task_id: meta.task_id,
            name: meta.name,
            is_start_command: meta.is_start_command,
            hook_type: meta.hook_type,
            backend: PtyBackend::Shim {
                control: control.clone(),
                shim_dir: shim_dir.clone(),
                terminal_id: terminal_id.clone(),
            },
            writer_tx,
            output: Arc::clone(&output),
        },
    );

    start_shimmed_pty_tasks(
        app,
        terminal_id.clone(),
        shim_dir,
        output,
        control,
        bundle.stdout_rx,
    );
    Ok(terminal_id)
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_pty(
    app: AppHandle,
    map: ActivePtyMap,
    task_id: String,
    cwd: String,
    rows: u16,
    cols: u16,
    initial_command: Option<String>,
    env: EnvPatch,
    direct_command: bool,
    name_override: Option<String>,
    is_start_command: bool,
    hook_type: Option<String>,
) -> Result<SpawnResult, String> {
    let terminal_id = Uuid::new_v4().to_string();

    // Determine the user's shell
    #[cfg(not(target_os = "windows"))]
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    #[cfg(target_os = "windows")]
    let shell = std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_string());

    let shell_name = std::path::Path::new(&shell)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "shell".to_string());
    let display_name = name_override.unwrap_or_else(|| shell_name.clone());

    // On Unix, prefer spawning through the detached `verun-shim` sidecar so
    // shells, dev servers, and Claude TUIs survive Verun updates untouched.
    // Skip shimming short-lived destroy hooks; fall back to direct spawn if
    // the sidecar binary is not present (e.g. unit tests).
    #[cfg(unix)]
    if hook_type.as_deref() != Some("destroy") {
        if let (Some(shim_bin), Some(app_data)) = (
            crate::shim::shim_binary_path(),
            app.try_state::<crate::blob::AppDataDir>(),
        ) {
            let sdir = crate::shim::shim_dir(&app_data.0);
            let sock = crate::shim::socket_path_for(&sdir, &terminal_id);
            let (args, initial_write) = match initial_command.as_deref() {
                Some(command) if direct_command => (vec!["-lic".into(), command.into()], None),
                other => (vec!["-l".into()], other.map(|s| s.to_string())),
            };
            let mut spec_env = vec![("TERM".to_string(), "xterm-256color".to_string())];
            spec_env.extend(env.set.clone());
            let spec = crate::shim::ShimSpec {
                socket_path: sock.clone(),
                program: shell.clone(),
                args,
                cwd: cwd.clone(),
                env: spec_env,
                env_remove: env.remove.clone(),
                kind: crate::shim::ShimSpawnKind::Pty {
                    rows,
                    cols,
                    initial_write,
                },
            };
            match crate::shim::spawn_pty_shim_blocking(&shim_bin, &sdir, &terminal_id, &spec) {
                Ok(bundle) => {
                    let control = bundle.control;
                    let pid = control.pid();
                    let _ = crate::shim::write_meta(
                        &sdir,
                        &crate::shim::ShimMeta::Pty(crate::shim::PtyMeta {
                            terminal_id: terminal_id.clone(),
                            task_id: task_id.clone(),
                            cwd: cwd.clone(),
                            name: display_name.clone(),
                            is_start_command,
                            hook_type: hook_type.clone(),
                            rows,
                            cols,
                            socket_path: sock,
                            claude_terminal: None,
                        }),
                    );

                    let writer_ctl = control.clone();
                    let (writer_tx, writer_rx) = std::sync::mpsc::channel::<Vec<u8>>();
                    std::thread::spawn(move || {
                        while let Ok(bytes) = writer_rx.recv() {
                            if writer_ctl.write(bytes).is_err() {
                                break;
                            }
                        }
                    });

                    let output = Arc::new(OutputBuffer::default());
                    map.insert(
                        terminal_id.clone(),
                        PtyHandle {
                            cwd,
                            pid,
                            task_id,
                            name: display_name,
                            is_start_command,
                            hook_type,
                            backend: PtyBackend::Shim {
                                control: control.clone(),
                                shim_dir: sdir.clone(),
                                terminal_id: terminal_id.clone(),
                            },
                            writer_tx,
                            output: Arc::clone(&output),
                        },
                    );
                    start_shimmed_pty_tasks(
                        app,
                        terminal_id.clone(),
                        sdir,
                        output,
                        control,
                        bundle.stdout_rx,
                    );
                    return Ok(SpawnResult {
                        terminal_id,
                        shell_name,
                    });
                }
                Err(e) => {
                    eprintln!("[verun][pty] shim spawn failed, falling back to direct PTY: {e}");
                }
            }
        }
    }

    let pty_system = native_pty_system();

    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("Failed to open PTY: {e}"))?;

    let (cmd, write_initial) = pty_command(
        &shell,
        &cwd,
        initial_command.as_deref(),
        direct_command,
        &env,
    );

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("Failed to spawn shell: {e}"))?;

    // Clone reader for the background thread
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("Failed to clone PTY reader: {e}"))?;

    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("Failed to take PTY writer: {e}"))?;

    // Dedicated OS writer thread drains writes in FIFO order without holding
    // the ActivePtyMap DashMap shard lock across blocking kernel TTY writes.
    let (writer_tx, writer_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = writer_rx.recv() {
            if writer.write_all(&bytes).is_err() {
                break;
            }
            if writer.flush().is_err() {
                break;
            }
        }
    });

    let output = Arc::new(OutputBuffer::default());

    // Store the handle (master kept for resize)
    map.insert(
        terminal_id.clone(),
        PtyHandle {
            cwd,
            pid: child.process_id(),
            task_id,
            name: display_name,
            is_start_command,
            hook_type,
            backend: PtyBackend::Direct {
                master: Mutex::new(pair.master),
                child: Mutex::new(child),
            },
            writer_tx: writer_tx.clone(),
            output: Arc::clone(&output),
        },
    );

    // Write initial command to stdin (only for non-direct mode)
    if write_initial {
        if let Some(ref cmd) = initial_command {
            if !cmd.is_empty() {
                let _ = writer_tx.send(format!("{cmd}\n").into_bytes());
            }
        }
    }

    start_pty_pump(app.clone(), Arc::clone(&output), terminal_id.clone());

    // Spawn a dedicated OS thread for blocking read
    let tid = terminal_id.clone();
    let exit_map = map.clone();
    let exit_app = app.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        // Trailing partial UTF-8 bytes from the previous read get prepended
        // to the next chunk before decoding. PTY reads can split a multi-byte
        // codepoint across boundaries; without this, `from_utf8_lossy` would
        // emit U+FFFD on each side of the split and corrupt the stream.
        let mut pending: Vec<u8> = Vec::new();
        let started = std::time::Instant::now();
        let mut tail = String::new();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    env_path::record_pty_output();
                    let data = decode_pty_chunk(&mut pending, &buf[..n]);
                    if data.is_empty() {
                        continue;
                    }
                    crate::logfile::keep_tail(&mut tail, &data, crate::logfile::EXIT_TAIL_BYTES);
                    if !output.push(&data) {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        // Capture exit code from the child process before emitting pty-exited
        let exit_code = if let Some(handle) = exit_map.get(&tid) {
            match &handle.backend {
                PtyBackend::Direct { child, .. } => child
                    .lock()
                    .ok()
                    .and_then(|mut c| c.wait().ok())
                    .map(|status| status.exit_code()),
                #[cfg(unix)]
                PtyBackend::Shim { control, .. } => control.exit_code(),
            }
        } else {
            None
        };
        eprintln!(
            "{}",
            crate::logfile::exit_report(&tid, exit_code, started.elapsed().as_millis(), &tail)
        );
        output.finish(exit_code);
        crate::activity::terminal_exit(&exit_app, &tid, exit_code);
    });

    Ok(SpawnResult {
        terminal_id,
        shell_name,
    })
}

/// Write user input to the PTY (enqueues on the dedicated FIFO writer thread
/// and drops the DashMap shard lock immediately).
pub fn write_pty(map: &ActivePtyMap, terminal_id: &str, data: &[u8]) -> Result<(), String> {
    let tx = {
        let handle = map
            .get(terminal_id)
            .ok_or_else(|| format!("Terminal {terminal_id} not found"))?;
        handle.writer_tx.clone()
    };
    tx.send(data.to_vec())
        .map_err(|_| "PTY writer closed".to_string())?;
    // Mark the user as having committed a command if their input contains a
    // newline / carriage return — the idle watcher will reload PATH once the
    // PTY output stream goes quiet.
    if data.iter().any(|&b| b == b'\n' || b == b'\r') {
        env_path::mark_user_committed_command();
    }
    Ok(())
}

/// Resize the PTY.
pub fn resize_pty(
    map: &ActivePtyMap,
    terminal_id: &str,
    rows: u16,
    cols: u16,
) -> Result<(), String> {
    let handle = map
        .get(terminal_id)
        .ok_or_else(|| format!("Terminal {terminal_id} not found"))?;
    handle.backend.resize(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

/// How long a redraw keeps the terminal one column narrower. Node reads the
/// size when SIGWINCH arrives and redraws only if it changed, so the
/// narrower size has to be seen before the real one comes back.
const REDRAW_SETTLE: std::time::Duration = std::time::Duration::from_millis(150);

/// A redraw in progress: the size to restore, and the one it set.
pub struct RedrawNudge {
    original: PtySize,
    narrowed: PtySize,
}

fn set_size(map: &ActivePtyMap, terminal_id: &str, size: PtySize) -> Option<()> {
    map.get(terminal_id)?.backend.resize(size).ok()
}

fn current_size(map: &ActivePtyMap, terminal_id: &str) -> Option<PtySize> {
    map.get(terminal_id)?.backend.get_size()
}

/// First half of a redraw: one column narrower.
pub fn start_redraw(map: &ActivePtyMap, terminal_id: &str) -> Option<RedrawNudge> {
    let original = current_size(map, terminal_id)?;
    let cols = if original.cols > 1 { original.cols - 1 } else { original.cols + 1 };
    let narrowed = PtySize { cols, ..original };
    set_size(map, terminal_id, narrowed)?;
    Some(RedrawNudge { original, narrowed })
}

/// Second half: back to the real size, unless the terminal was resized meanwhile.
pub fn finish_redraw(map: &ActivePtyMap, terminal_id: &str, nudge: RedrawNudge) {
    if current_size(map, terminal_id) == Some(nudge.narrowed) {
        set_size(map, terminal_id, nudge.original);
    }
}

/// Make the program in `terminal_id` repaint its screen, as a resize does.
pub fn request_redraw(map: &ActivePtyMap, terminal_id: &str) {
    let Some(nudge) = start_redraw(map, terminal_id) else { return };
    let map = Arc::clone(map);
    let terminal_id = terminal_id.to_owned();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(REDRAW_SETTLE).await;
        finish_redraw(&map, &terminal_id, nudge);
    });
}

fn kill_handle(handle: PtyHandle) {
    handle.output.close();
    match handle.backend {
        PtyBackend::Direct { child, .. } => {
            if let Ok(mut c) = child.lock() {
                let _ = c.kill();
            }
        }
        #[cfg(unix)]
        PtyBackend::Shim {
            control,
            shim_dir,
            terminal_id,
        } => {
            control.shutdown();
            crate::shim::remove_meta_files(&shim_dir, &terminal_id);
        }
    }
}

/// Collect `(task_id, pid)` for every live PTY child. Used by the resource
/// monitor to attribute PTY/terminal memory back to its task. Skips entries
/// whose child mutex is poisoned or whose process has already exited.
pub fn pids_for_tasks(map: &ActivePtyMap) -> Vec<(String, u32)> {
    map.iter()
        .filter_map(|entry| {
            let h = entry.value();
            h.backend.pid().map(|pid| (h.task_id.clone(), pid))
        })
        .collect()
}

/// Whether any live PTY is running un-shimmed (so restarting would stop it).
pub fn has_unshimmed_running(map: &ActivePtyMap) -> bool {
    map.iter()
        .any(|e| !e.value().output.has_exited() && !e.value().backend.is_shimmed())
}

/// Detach all shimmed PTYs cleanly for a live update restart so running
/// shells, dev servers, and Claude TUIs continue unaffected. Any direct
/// (un-shimmed) PTYs are hung up cleanly as before.
pub async fn detach_all(map: &ActivePtyMap, grace: std::time::Duration) {
    #[cfg(unix)]
    {
        let mut shims = Vec::new();
        for entry in map.iter() {
            if let PtyBackend::Shim { control, .. } = &entry.value().backend {
                shims.push(control.clone());
            }
        }
        for ctl in shims {
            ctl.detach().await;
        }
    }

    // Hang up any remaining non-shimmed direct PTYs.
    let direct_ids: Vec<String> = map
        .iter()
        .filter(|e| !e.value().backend.is_shimmed())
        .map(|e| e.key().clone())
        .collect();
    if !direct_ids.is_empty() {
        let live: Vec<(String, u32)> = direct_ids
            .iter()
            .filter_map(|id| {
                let e = map.get(id)?;
                (!e.output.has_exited()).then_some(())?;
                e.pid.map(|pid| (id.clone(), pid))
            })
            .collect();
        let pids: Vec<u32> = live.iter().map(|(_, pid)| *pid).collect();
        hang_up(&pids, grace, |pid| {
            live.iter()
                .find(|(_, p)| *p == pid)
                .is_some_and(|(id, _)| is_running(map, id))
        })
        .await;
        for id in direct_ids {
            let _ = close_pty(map, &id);
        }
    }
}

/// Whether the PTY `terminal_id` is in the map and its process has not ended.
/// Being in the map says nothing of the process: a PTY stays there after the
/// process ends, until somebody closes it. Nor does the `pty-exited` event: it
/// waits until the window showing the PTY has acknowledged all of its output
/// (see `OutputBuffer::take_exit`), and a window that went away, a page that
/// was reloaded say, never does.
pub fn is_running(map: &ActivePtyMap, terminal_id: &str) -> bool {
    map.get(terminal_id)
        .is_some_and(|pty| !pty.output.has_exited())
}

/// Close a PTY: kill the child process and remove from the map.
pub fn close_pty(map: &ActivePtyMap, terminal_id: &str) -> Result<(), String> {
    if let Some((_, handle)) = map.remove(terminal_id) {
        kill_handle(handle);
    }
    Ok(())
}

/// Hang up every terminal, as closing its window would: Claude saves its
/// session and exits on SIGHUP. Whatever is still running after `grace` is
/// killed with the rest when the PTYs close.
pub async fn hang_up_all(map: &ActivePtyMap, grace: std::time::Duration) {
    let live: Vec<(String, u32)> = map
        .iter()
        .filter(|e| !e.value().output.has_exited())
        .filter_map(|e| e.value().pid.map(|pid| (e.key().clone(), pid)))
        .collect();
    let pids: Vec<u32> = live.iter().map(|(_, pid)| *pid).collect();
    hang_up(&pids, grace, |pid| {
        live.iter()
            .find(|(_, p)| *p == pid)
            .is_some_and(|(id, _)| is_running(map, id))
    })
    .await;
    let ids: Vec<String> = map.iter().map(|e| e.key().clone()).collect();
    for id in ids {
        let _ = close_pty(map, &id);
    }
}

/// SIGHUP each process, then wait until none is `alive` or `grace` runs out.
pub async fn hang_up(pids: &[u32], grace: std::time::Duration, alive: impl Fn(u32) -> bool) {
    #[cfg(unix)]
    for &pid in pids {
        // SAFETY: plain signal send to a child we spawned.
        unsafe { libc::kill(pid as i32, libc::SIGHUP) };
    }
    let deadline = std::time::Instant::now() + grace;
    while pids.iter().any(|&pid| alive(pid)) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Close all PTYs for a given task (used during task deletion).
pub fn close_all_for_task(map: &ActivePtyMap, task_id: &str) {
    let ids: Vec<String> = map
        .iter()
        .filter(|e| e.value().task_id == task_id)
        .map(|e| e.key().clone())
        .collect();
    for id in ids {
        if let Some((_, handle)) = map.remove(&id) {
            kill_handle(handle);
        }
    }
}

/// Return metadata + replay buffer for every PTY currently running for a given task.
/// Callers on a freshly-opened window use this to rebuild their terminal list and
/// replay scrollback into their xterm instances.
/// The bottom panel's terminals: everything but PTYs a session view owns.
pub fn panel_terminals(
    entries: Vec<PtyListEntry>,
    session_owned: &std::collections::HashSet<String>,
) -> Vec<PtyListEntry> {
    entries
        .into_iter()
        .filter(|e| !session_owned.contains(&e.terminal_id))
        .collect()
}

pub fn list_for_task(map: &ActivePtyMap, task_id: &str) -> Vec<PtyListEntry> {
    let mut entries: Vec<PtyListEntry> = map
        .iter()
        .filter(|e| e.value().task_id == task_id)
        .map(|e| {
            let handle = e.value();
            let (buffered_output, seq) = handle.output.snapshot();
            PtyListEntry {
                terminal_id: e.key().clone(),
                task_id: handle.task_id.clone(),
                name: handle.name.clone(),
                is_start_command: handle.is_start_command,
                hook_type: handle.hook_type.clone(),
                buffered_output,
                seq,
            }
        })
        .collect();
    // Stable ordering: hooks first (setup then destroy), then start command, then shells.
    // Within each group, keep DashMap's iteration order (arbitrary but consistent per run).
    entries.sort_by_key(|e| match (e.hook_type.as_deref(), e.is_start_command) {
        (Some("setup"), _) => 0,
        (Some(_), _) => 2,
        (None, true) => 1,
        (None, false) => 3,
    });
    entries
}

/// Decode a PTY read chunk as UTF-8, holding back any trailing bytes that
/// look like the start of an unfinished multi-byte codepoint. The held-back
/// bytes are stored in `pending` and prepended to the next chunk before
/// decoding. Genuinely invalid bytes (not a split, real garbage) are still
/// replaced with U+FFFD per the standard, but split codepoints round-trip
/// cleanly across read boundaries.
fn decode_pty_chunk(pending: &mut Vec<u8>, chunk: &[u8]) -> String {
    pending.extend_from_slice(chunk);

    // Length of the longest valid UTF-8 prefix.
    let valid_up_to = match std::str::from_utf8(pending) {
        Ok(_) => pending.len(),
        Err(e) => match e.error_len() {
            // Invalid sequence inside the buffer — decode the prefix up to the
            // bad byte; the remaining bytes (including the invalid one) get
            // handled by from_utf8_lossy below as U+FFFD.
            Some(_) => pending.len(),
            // Buffer ends mid-codepoint — emit only the valid prefix and keep
            // the trailing partial bytes for the next read.
            None => e.valid_up_to(),
        },
    };

    if valid_up_to == 0 {
        return String::new();
    }

    let to_emit: Vec<u8> = pending.drain(..valid_up_to).collect();
    String::from_utf8_lossy(&to_emit).into_owned()
}

/// Registers a PTY in `map` the way `spawn_pty` does, for the tests of what is
/// done with the map. Its output is `output`, which the test drives (`finish`
/// is what the reader thread does when the process is over). The process
/// behind it is a shell that has exited already, so nothing about it changes
/// under the test.
#[cfg(test)]
pub(crate) fn insert_test_pty(map: &ActivePtyMap, terminal_id: &str, output: Arc<OutputBuffer>) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut command = CommandBuilder::new("/bin/sh");
    command.args(["-c", "exit 0"]);
    let mut child = pair.slave.spawn_command(command).unwrap();
    child.wait().unwrap();
    let mut writer = pair.master.take_writer().unwrap();
    let (writer_tx, writer_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = writer_rx.recv() {
            if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                break;
            }
        }
    });
    map.insert(
        terminal_id.to_string(),
        PtyHandle {
            cwd: "/".to_string(),
            pid: child.process_id(),
            task_id: "test-task".to_string(),
            name: "test".to_string(),
            is_start_command: false,
            hook_type: None,
            backend: PtyBackend::Direct {
                master: Mutex::new(pair.master),
                child: Mutex::new(child),
            },
            writer_tx,
            output,
        },
    );
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn hanging_up_waits_for_processes_to_exit_but_not_past_the_grace() {
        use std::sync::Mutex;
        let children: Vec<Mutex<std::process::Child>> = (0..2)
            .map(|_| Mutex::new(std::process::Command::new("sleep").arg("30").spawn().unwrap()))
            .collect();
        let pids: Vec<u32> = children.iter().map(|c| c.lock().unwrap().id()).collect();
        let alive = |pid: u32| {
            children.iter().any(|c| {
                let mut c = c.lock().unwrap();
                c.id() == pid && matches!(c.try_wait(), Ok(None))
            })
        };
        let started = std::time::Instant::now();
        super::hang_up(&pids, std::time::Duration::from_secs(5), alive).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "SIGHUP ends sleep at once");
        assert!(pids.iter().all(|&p| !alive(p)));

        // A process that ignores the hang-up holds us only for the grace.
        let stubborn = Mutex::new(
            std::process::Command::new("/bin/sh").args(["-c", "trap '' HUP; sleep 30"]).spawn().unwrap(),
        );
        let pid = stubborn.lock().unwrap().id();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let started = std::time::Instant::now();
        super::hang_up(&[pid], std::time::Duration::from_millis(300), |_| matches!(stubborn.lock().unwrap().try_wait(), Ok(None))).await;
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let _ = stubborn.lock().unwrap().kill();
    }

    fn entry(id: &str) -> PtyListEntry {
        PtyListEntry {
            terminal_id: id.into(),
            task_id: "t".into(),
            name: id.into(),
            is_start_command: false,
            hook_type: None,
            buffered_output: String::new(),
            seq: 0,
        }
    }

    #[test]
    fn a_sessions_claude_terminal_is_not_a_panel_terminal() {
        // The session view owns it; listing it made the panel add a "Claude
        // Code" tab that stole the session's xterm (#249, #250).
        let owned = std::collections::HashSet::from(["claude-pty".to_string()]);
        let listed = panel_terminals(vec![entry("zsh"), entry("claude-pty"), entry("setup")], &owned);
        let ids: Vec<_> = listed.iter().map(|e| e.terminal_id.as_str()).collect();
        assert_eq!(ids, ["zsh", "setup"]);
    }

    use super::*;

    #[test]
    fn read_from_returns_only_the_requested_window_across_chunks() {
        let mut buf = PtyBuffer::new(10);
        buf.append("aaaa");
        buf.append("bbbb");
        buf.append("cccc"); // evicts "aaaa"; retained stream offsets 4..12
        assert_eq!(buf.read_from(6, 4), ("bbcc".to_string(), 10));
        assert_eq!(buf.read_from(10, 100), ("cc".to_string(), 12));
        // An evicted cursor resumes at the oldest retained byte.
        assert_eq!(buf.read_from(0, 3), ("bbb".to_string(), 7));
        assert_eq!(buf.read_from(12, 5), (String::new(), 12));
    }

    #[test]
    fn read_from_never_splits_a_multibyte_char() {
        let mut buf = PtyBuffer::new(100);
        buf.append("a🙂b"); // 🙂 occupies offsets 1..5
        assert_eq!(buf.read_from(0, 3), ("a".to_string(), 1));
        assert_eq!(buf.read_from(2, 10), ("b".to_string(), 6));
    }

    #[test]
    fn buffer_retains_full_content_below_cap() {
        let mut buf = PtyBuffer::new(1024);
        buf.append("hello ");
        buf.append("world");
        let (snap, seq) = buf.snapshot();
        assert_eq!(snap, "hello world");
        assert_eq!(seq, 11);
    }

    #[test]
    fn buffer_evicts_oldest_chunks_when_over_cap() {
        let mut buf = PtyBuffer::new(10);
        buf.append("aaaa"); // 4
        buf.append("bbbb"); // 8
        buf.append("cccc"); // over cap -> evict "aaaa"
        let (snap, seq) = buf.snapshot();
        assert_eq!(snap, "bbbbcccc");
        assert_eq!(seq, 12, "seq counts total bytes ever written");
    }

    #[test]
    fn buffer_preserves_single_oversize_chunk() {
        // Eviction should never drop the newest chunk, even if it alone exceeds cap,
        // so clients always see the latest output.
        let mut buf = PtyBuffer::new(4);
        buf.append("ab");
        buf.append("cdefghij");
        let (snap, _) = buf.snapshot();
        assert_eq!(snap, "cdefghij");
    }

    #[test]
    fn buffer_preserves_multibyte_utf8() {
        // Chunks are kept whole, so a multibyte char can never be split at the
        // eviction boundary.
        let mut buf = PtyBuffer::new(6);
        buf.append("日本"); // 6 bytes
        buf.append("語"); // 3 bytes -> over cap, evict 日本
        let (snap, _) = buf.snapshot();
        assert_eq!(snap, "語");
    }

    #[test]
    fn total_written_advances_past_evicted_bytes() {
        let mut buf = PtyBuffer::new(4);
        buf.append("aa"); // 2
        buf.append("bb"); // 4
        buf.append("cc"); // 6 → evict "aa"
        assert_eq!(buf.total_written(), 6);
    }

    #[test]
    fn decode_pty_chunk_passes_pure_ascii() {
        let mut pending = Vec::new();
        let s = decode_pty_chunk(&mut pending, b"hello world");
        assert_eq!(s, "hello world");
        assert!(pending.is_empty());
    }

    #[test]
    fn decode_pty_chunk_holds_back_split_emoji() {
        // 😄 is U+1F604 — 4 bytes: F0 9F 98 84
        let bytes = "😄".as_bytes();
        let mut pending = Vec::new();
        // First read: only the first 2 bytes arrive — buffer should hold them.
        let s1 = decode_pty_chunk(&mut pending, &bytes[..2]);
        assert_eq!(s1, "");
        assert_eq!(pending.len(), 2);
        // Second read: the remaining 2 bytes complete the codepoint.
        let s2 = decode_pty_chunk(&mut pending, &bytes[2..]);
        assert_eq!(s2, "😄");
        assert!(pending.is_empty());
    }

    #[test]
    fn decode_pty_chunk_holds_back_split_em_dash() {
        // — is U+2014 — 3 bytes: E2 80 94
        let bytes = "—".as_bytes();
        let mut pending = Vec::new();
        let s1 = decode_pty_chunk(&mut pending, &bytes[..1]);
        assert_eq!(s1, "");
        let s2 = decode_pty_chunk(&mut pending, &bytes[1..]);
        assert_eq!(s2, "—");
        assert!(pending.is_empty());
    }

    #[test]
    fn decode_pty_chunk_emits_text_before_partial_tail() {
        // Mixed: ASCII text followed by the start of a multi-byte codepoint.
        // The ASCII prefix should emit immediately; the partial tail should be
        // held back. Otherwise interactive output would stutter.
        let bytes = "abc😄".as_bytes();
        let mut pending = Vec::new();
        // First read covers "abc" + first 2 bytes of the emoji.
        let s1 = decode_pty_chunk(&mut pending, &bytes[..5]);
        assert_eq!(s1, "abc");
        assert_eq!(pending.len(), 2);
        // Second read completes the emoji.
        let s2 = decode_pty_chunk(&mut pending, &bytes[5..]);
        assert_eq!(s2, "😄");
    }

    #[test]
    fn decode_pty_chunk_replaces_genuinely_invalid_bytes() {
        // 0xFF is never valid UTF-8 anywhere - shouldn't be held back forever.
        let mut pending = Vec::new();
        let s = decode_pty_chunk(&mut pending, &[b'a', 0xFF, b'b']);
        assert_eq!(s, "a\u{FFFD}b");
        assert!(pending.is_empty());
    }

    #[test]
    fn decode_pty_chunk_handles_consecutive_split_codepoints() {
        // Realistic stream: PTY emits "Razzle…" but the … gets split across
        // chunks. Lock in that the next read still completes correctly.
        // … is U+2026 (E2 80 A6).
        let bytes = "Razzle…dazzling".as_bytes();
        let mut pending = Vec::new();
        // 7 bytes = "Razzle" + first byte of …
        let s1 = decode_pty_chunk(&mut pending, &bytes[..7]);
        assert_eq!(s1, "Razzle");
        let s2 = decode_pty_chunk(&mut pending, &bytes[7..]);
        assert_eq!(s2, "…dazzling");
    }

    fn argv(cmd: &CommandBuilder) -> Vec<String> {
        cmd.get_argv()
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn direct_command_runs_in_a_login_interactive_shell() {
        let (cmd, write_initial) = pty_command(
            "/bin/zsh",
            "/work",
            Some("npm run dev"),
            true,
            &EnvPatch::default(),
        );

        // `-lic` sources the profile, so nvm and friends pick the right Node.
        assert_eq!(argv(&cmd), ["/bin/zsh", "-lic", "npm run dev"]);
        assert!(!write_initial, "the command is an argument, not typed in");
        assert_eq!(cmd.get_cwd().and_then(|cwd| cwd.to_str()), Some("/work"));
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn interactive_shell_has_the_initial_command_typed_in() {
        let (cmd, write_initial) =
            pty_command("/bin/zsh", "/work", Some("ls"), false, &EnvPatch::default());

        assert_eq!(argv(&cmd), ["/bin/zsh", "-l"]);
        assert!(write_initial);
    }

    #[cfg(not(target_os = "windows"))]
    #[test]
    fn without_a_command_the_shell_is_a_plain_login_shell() {
        for direct_command in [true, false] {
            let (cmd, write_initial) = pty_command(
                "/bin/zsh",
                "/work",
                None,
                direct_command,
                &EnvPatch::default(),
            );

            assert_eq!(argv(&cmd), ["/bin/zsh", "-l"], "direct: {direct_command}");
            assert!(!write_initial, "direct: {direct_command}");
        }
    }

    #[test]
    fn pty_command_sets_term_and_applies_the_env_patch() {
        // Every process has a PATH, so the removal below has one to remove.
        assert!(std::env::var_os("PATH").is_some());
        let env = EnvPatch {
            remove: vec!["PATH".to_string()],
            set: vec![("VERUN_PORT_0".to_string(), "10000".to_string())],
        };

        // However the shell is started, it gets the same env.
        for (initial_command, direct_command) in [
            (Some("ls"), true),
            (Some("ls"), false),
            (None, true),
            (None, false),
        ] {
            let (cmd, _) = pty_command("/bin/zsh", "/work", initial_command, direct_command, &env);

            let case = format!("command: {initial_command:?}, direct: {direct_command}");
            assert_eq!(
                cmd.get_env("TERM"),
                Some(std::ffi::OsStr::new("xterm-256color")),
                "{case}"
            );
            assert_eq!(
                cmd.get_env("VERUN_PORT_0"),
                Some(std::ffi::OsStr::new("10000")),
                "{case}"
            );
            assert_eq!(cmd.get_env("PATH"), None, "{case}");
        }
    }

    #[test]
    fn a_pty_is_running_until_its_process_ends() {
        let map = new_active_pty_map();
        let output = Arc::new(OutputBuffer::default());
        insert_test_pty(&map, "t1", Arc::clone(&output));

        assert!(is_running(&map, "t1"));

        // What the reader thread does when the process is over. The PTY is in
        // the map still, as it stays there until somebody closes it.
        output.finish(Some(0));

        assert!(map.contains_key("t1"));
        assert!(!is_running(&map, "t1"));
    }

    fn size_of(map: &ActivePtyMap, id: &str) -> (u16, u16) {
        let size = map.get(id).unwrap().backend.get_size().unwrap();
        (size.rows, size.cols)
    }

    #[test]
    fn a_redraw_narrows_the_terminal_by_a_column_then_puts_it_back() {
        let map = new_active_pty_map();
        insert_test_pty(&map, "t1", Arc::new(OutputBuffer::default()));
        let nudge = start_redraw(&map, "t1").unwrap();
        assert_eq!(size_of(&map, "t1"), (24, 79));
        finish_redraw(&map, "t1", nudge);
        assert_eq!(size_of(&map, "t1"), (24, 80));
    }

    #[test]
    fn a_resize_during_a_redraw_is_kept() {
        let map = new_active_pty_map();
        insert_test_pty(&map, "t1", Arc::new(OutputBuffer::default()));
        let nudge = start_redraw(&map, "t1").unwrap();
        resize_pty(&map, "t1", 30, 100).unwrap();
        finish_redraw(&map, "t1", nudge);
        assert_eq!(size_of(&map, "t1"), (30, 100));
    }

    #[test]
    fn a_pty_that_is_not_in_the_map_is_not_running() {
        let map = new_active_pty_map();
        let output = Arc::new(OutputBuffer::default());
        insert_test_pty(&map, "t1", output);

        assert!(!is_running(&map, "t2"));
        close_pty(&map, "t1").unwrap();
        assert!(!is_running(&map, "t1"));
    }

    #[test]
    fn a_pty_whose_exit_event_is_held_back_is_over_all_the_same() {
        // A window shows the PTY and the page is reloaded: the output it was
        // sent is never acknowledged, so the exit event, which waits for that,
        // is not sent.
        let map = new_active_pty_map();
        let output = Arc::new(OutputBuffer::default());
        insert_test_pty(&map, "t1", Arc::clone(&output));
        output.attach("main", 0);
        output.push("Open this link to sign in");
        output.finish(Some(0));
        assert_eq!(output.take_exit(), None, "the exit event was not held back");

        assert!(!is_running(&map, "t1"));
    }
}

/// Release a destroyed window's flow-control ownership without stopping its PTYs.
pub fn detach_window(map: &ActivePtyMap, window: &str) {
    for handle in map.iter() {
        handle.output.detach(window);
    }
}
