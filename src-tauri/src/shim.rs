//! Detached per-session / per-PTY process shim (`verun-shim`).
//!
//! Each live agent CLI process or terminal PTY runs under a tiny detached
//! `verun-shim` sidecar process listening on a Unix domain socket in
//! `$TMPDIR/verun-shims-<hash12>/<id>.sock`. The shim owns only the child's
//! OS FDs and a bounded monotonic-offset output ring buffer; all Verun
//! business logic stays in the main Tauri binary.
//!
//! On update (`restart_for_update`), the GUI sends `Detach { ack_offset }` to
//! every shim and exits without killing any children. The newly launched
//! updated Verun binary scans `<shim_dir>/*.meta.json`, reconnects to each
//! live socket, replays only the bytes buffered during the restart, and
//! continues streaming seamlessly.

use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, Notify};

/// Ring buffer capacity for PTY shims (1 MB — 4× `pty::REPLAY_BUFFER_CAP`).
pub const PTY_RING_CAP: usize = 1024 * 1024;
/// Ring buffer capacity for piped agent shims (16 MB — holds thousands of
/// NDJSON frames across any restart window).
pub const PIPE_RING_CAP: usize = 16 * 1024 * 1024;
/// Maximum allowed wire frame payload size (32 MB).
const MAX_FRAME_LEN: usize = 32 * 1024 * 1024;
/// How long an exited shim waits for a detached GUI to reconnect and drain
/// remaining output before cleaning up and exiting on its own.
const POST_EXIT_DRAIN_TTL: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------------------
// Paths & sidecar discovery
// ---------------------------------------------------------------------------

/// Deterministic short directory under `/tmp` keyed by uid + `app_data_dir`
/// hash, keeping Unix socket paths well under macOS's 104-byte `sun_path`
/// limit (macOS `$TMPDIR` is `/var/folders/.../T/`, ~49 bytes on its own)
/// while isolating prod vs dev builds and OS users (`0o700`).
pub fn shim_dir(app_data_dir: &Path) -> PathBuf {
    let hash = Sha256::digest(app_data_dir.to_string_lossy().as_bytes());
    let short = format!("{hash:x}");
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/verun-s-{uid}-{}", &short[..8]))
}

pub fn ensure_shim_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    Ok(())
}

pub fn socket_path_for(dir: &Path, id: &str) -> PathBuf {
    let direct = dir.join(format!("{id}.sock"));
    // macOS sockaddr_un.sun_path is 104 bytes including the NUL terminator.
    if direct.as_os_str().len() <= 100 {
        return direct;
    }
    let hash = Sha256::digest(id.as_bytes());
    let short = format!("{hash:x}");
    dir.join(format!("{}.sock", &short[..16]))
}

pub fn meta_path_for(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.meta.json"))
}

/// Locate the sibling `verun-shim` sidecar executable (next to `current_exe()`,
/// or one parent up when running from `target/debug/deps/<test-bin>`).
/// Returns `None` if absent or a 0-byte placeholder so tests / fallback envs
/// degrade cleanly to direct in-process spawning.
pub fn shim_binary_path() -> Option<PathBuf> {
    if std::env::var_os("VERUN_DISABLE_SHIM").is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let direct = dir.join("verun-shim");
    if is_real_executable(&direct) {
        return Some(direct);
    }
    None
}

fn is_real_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && meta.len() > 0 && (meta.permissions().mode() & 0o111 != 0)
}

// ---------------------------------------------------------------------------
// Launch spec & persistent reattach metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShimSpawnKind {
    Pipe {
        close_stdin: bool,
    },
    Pty {
        rows: u16,
        cols: u16,
        initial_write: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimSpec {
    pub socket_path: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub env: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    pub kind: ShimSpawnKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeTerminalMeta {
    pub session_id: String,
    pub resume_id: Option<String>,
    pub claude_home_path: Option<String>,
    pub projects_dir: String,
    pub activity_port: Option<u16>,
    pub activity_token: Option<String>,
    #[serde(default)]
    pub jsonl_offset: Option<u64>,
    #[serde(default)]
    pub activity: Option<crate::activity::ActivitySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyMeta {
    pub terminal_id: String,
    pub task_id: String,
    pub cwd: String,
    pub name: String,
    pub is_start_command: bool,
    pub hook_type: Option<String>,
    pub rows: u16,
    pub cols: u16,
    pub socket_path: PathBuf,
    #[serde(default)]
    pub claude_terminal: Option<ClaudeTerminalMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMeta {
    pub session_id: String,
    pub task_id: String,
    pub project_id: String,
    pub worktree_path: String,
    pub agent_type: String,
    pub account_id: Option<String>,
    pub claude_home_path: Option<String>,
    pub trust_level: String,
    pub current_permission_mode: String,
    pub current_model: Option<String>,
    pub current_thinking_mode: bool,
    pub current_fast_mode: bool,
    pub busy: bool,
    pub socket_path: PathBuf,
    #[serde(default)]
    pub rpc_session_id: Option<String>,
    #[serde(default)]
    pub rpc_next_id: Option<i64>,
    #[serde(default)]
    pub rpc_current_turn_id: Option<String>,
    #[serde(default)]
    pub rpc_session_meta: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "meta_kind", rename_all = "snake_case")]
pub enum ShimMeta {
    Pty(PtyMeta),
    Agent(AgentMeta),
}

impl ShimMeta {
    pub fn id(&self) -> &str {
        match self {
            ShimMeta::Pty(m) => &m.terminal_id,
            ShimMeta::Agent(m) => &m.session_id,
        }
    }

    pub fn socket_path(&self) -> &Path {
        match self {
            ShimMeta::Pty(m) => &m.socket_path,
            ShimMeta::Agent(m) => &m.socket_path,
        }
    }
}

pub fn write_meta(dir: &Path, meta: &ShimMeta) -> std::io::Result<PathBuf> {
    ensure_shim_dir(dir)?;
    let path = meta_path_for(dir, meta.id());
    let tmp = dir.join(format!("{}.meta.tmp", meta.id()));
    let bytes = serde_json::to_vec(meta).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, bytes)?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

pub fn remove_meta_files(dir: &Path, id: &str) {
    let _ = std::fs::remove_file(meta_path_for(dir, id));
    let _ = std::fs::remove_file(dir.join(format!("{id}.meta.tmp")));
}

pub fn read_all_metas(dir: &Path) -> Vec<(PathBuf, ShimMeta)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".meta.json"))
        {
            continue;
        }
        match std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<ShimMeta>(&b).ok())
        {
            Some(meta) => out.push((path, meta)),
            None => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Monotonic-offset byte ring buffer
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct RingBuffer {
    chunks: VecDeque<Vec<u8>>,
    byte_len: usize,
    cap: usize,
    total_written: u64,
}

impl RingBuffer {
    pub fn new(cap: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            byte_len: 0,
            cap: cap.max(1),
            total_written: 0,
        }
    }

    /// Append a chunk and return the stream offset of its first byte.
    pub fn push(&mut self, data: Vec<u8>) -> u64 {
        let start = self.total_written;
        if data.is_empty() {
            return start;
        }
        let len = data.len();
        self.total_written = self.total_written.saturating_add(len as u64);
        self.byte_len += len;
        self.chunks.push_back(data);
        while self.byte_len > self.cap && self.chunks.len() > 1 {
            if let Some(front) = self.chunks.pop_front() {
                self.byte_len -= front.len();
            }
        }
        start
    }

    pub fn total_written(&self) -> u64 {
        self.total_written
    }

    pub fn start(&self) -> u64 {
        self.total_written.saturating_sub(self.byte_len as u64)
    }

    /// Return `(actual_start_offset, chunks)` covering `[from.max(start()) .. total_written)`.
    pub fn slice_from(&self, from: u64) -> (u64, Vec<Vec<u8>>) {
        let actual_start = from.max(self.start()).min(self.total_written);
        if actual_start >= self.total_written {
            return (self.total_written, Vec::new());
        }
        let mut out = Vec::new();
        let mut chunk_start = self.start();
        for chunk in &self.chunks {
            let chunk_end = chunk_start + chunk.len() as u64;
            if chunk_end > actual_start {
                let lo = actual_start.saturating_sub(chunk_start) as usize;
                out.push(chunk[lo..].to_vec());
            }
            chunk_start = chunk_end;
        }
        (actual_start, out)
    }
}

// ---------------------------------------------------------------------------
// Binary wire framing
// ---------------------------------------------------------------------------

const TAG_ATTACH: u8 = 1;
const TAG_STDIN: u8 = 2;
const TAG_CLOSE_STDIN: u8 = 3;
const TAG_RESIZE: u8 = 4;
const TAG_ACK: u8 = 5;
const TAG_SIGNAL: u8 = 6;
const TAG_SHUTDOWN: u8 = 7;
const TAG_DETACH: u8 = 8;

const TAG_HELLO: u8 = 10;
const TAG_STDOUT: u8 = 11;
const TAG_STDERR: u8 = 12;
const TAG_EXITED: u8 = 13;
const TAG_DETACHED: u8 = 14;
const TAG_SPAWN_ERROR: u8 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMsg {
    Attach { from_offset: Option<u64> },
    Stdin(Vec<u8>),
    CloseStdin,
    Resize { rows: u16, cols: u16 },
    Ack { offset: u64 },
    Signal(i32),
    Shutdown,
    Detach { ack_offset: Option<u64> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloInfo {
    pub pid: u32,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub ack_offset: u64,
    pub current_offset: u64,
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    Hello(HelloInfo),
    Stdout { offset: u64, data: Vec<u8> },
    Stderr { data: Vec<u8> },
    Exited { code: Option<i32> },
    Detached,
    SpawnError(String),
}

async fn write_raw_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    tag: u8,
    payload: &[u8],
) -> std::io::Result<()> {
    let total_len = 1usize
        .checked_add(payload.len())
        .ok_or_else(|| std::io::Error::other("frame too large"))?;
    if total_len > MAX_FRAME_LEN {
        return Err(std::io::Error::other("frame exceeds max size"));
    }
    // One write per frame: helpers started before 0.25.4 drop the connection
    // when a frame reaches them in parts.
    let mut frame = Vec::with_capacity(4 + total_len);
    frame.extend_from_slice(&(total_len as u32).to_be_bytes());
    frame.push(tag);
    frame.extend_from_slice(payload);
    w.write_all(&frame).await?;
    w.flush().await
}

async fn read_raw_frame<R: AsyncRead + Unpin>(r: &mut R) -> std::io::Result<Option<(u8, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    match r.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let total_len = u32::from_be_bytes(len_buf) as usize;
    if total_len == 0 || total_len > MAX_FRAME_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid frame length {total_len}"),
        ));
    }
    let mut tag = [0u8; 1];
    r.read_exact(&mut tag).await?;
    let mut payload = vec![0u8; total_len - 1];
    if !payload.is_empty() {
        r.read_exact(&mut payload).await?;
    }
    Ok(Some((tag[0], payload)))
}

pub async fn write_client_msg<W: AsyncWrite + Unpin>(
    w: &mut W,
    msg: &ClientMsg,
) -> std::io::Result<()> {
    match msg {
        ClientMsg::Attach { from_offset } => {
            let mut buf = Vec::with_capacity(9);
            match from_offset {
                None => buf.push(0),
                Some(off) => {
                    buf.push(1);
                    buf.extend_from_slice(&off.to_be_bytes());
                }
            }
            write_raw_frame(w, TAG_ATTACH, &buf).await
        }
        ClientMsg::Stdin(data) => write_raw_frame(w, TAG_STDIN, data).await,
        ClientMsg::CloseStdin => write_raw_frame(w, TAG_CLOSE_STDIN, &[]).await,
        ClientMsg::Resize { rows, cols } => {
            let mut buf = [0u8; 4];
            buf[0..2].copy_from_slice(&rows.to_be_bytes());
            buf[2..4].copy_from_slice(&cols.to_be_bytes());
            write_raw_frame(w, TAG_RESIZE, &buf).await
        }
        ClientMsg::Ack { offset } => write_raw_frame(w, TAG_ACK, &offset.to_be_bytes()).await,
        ClientMsg::Signal(sig) => write_raw_frame(w, TAG_SIGNAL, &sig.to_be_bytes()).await,
        ClientMsg::Shutdown => write_raw_frame(w, TAG_SHUTDOWN, &[]).await,
        ClientMsg::Detach { ack_offset } => {
            let mut buf = Vec::with_capacity(9);
            match ack_offset {
                None => buf.push(0),
                Some(off) => {
                    buf.push(1);
                    buf.extend_from_slice(&off.to_be_bytes());
                }
            }
            write_raw_frame(w, TAG_DETACH, &buf).await
        }
    }
}

pub async fn read_client_msg<R: AsyncRead + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<ClientMsg>> {
    let Some((tag, p)) = read_raw_frame(r).await? else {
        return Ok(None);
    };
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed client frame");
    let msg = match tag {
        TAG_ATTACH => {
            if p.first() == Some(&0) && p.len() == 1 {
                ClientMsg::Attach { from_offset: None }
            } else if p.first() == Some(&1) && p.len() == 9 {
                let off = u64::from_be_bytes(p[1..9].try_into().map_err(|_| invalid())?);
                ClientMsg::Attach {
                    from_offset: Some(off),
                }
            } else {
                return Err(invalid());
            }
        }
        TAG_STDIN => ClientMsg::Stdin(p),
        TAG_CLOSE_STDIN => ClientMsg::CloseStdin,
        TAG_RESIZE => {
            if p.len() != 4 {
                return Err(invalid());
            }
            ClientMsg::Resize {
                rows: u16::from_be_bytes([p[0], p[1]]),
                cols: u16::from_be_bytes([p[2], p[3]]),
            }
        }
        TAG_ACK => {
            if p.len() != 8 {
                return Err(invalid());
            }
            ClientMsg::Ack {
                offset: u64::from_be_bytes(p.try_into().map_err(|_| invalid())?),
            }
        }
        TAG_SIGNAL => {
            if p.len() != 4 {
                return Err(invalid());
            }
            ClientMsg::Signal(i32::from_be_bytes(p.try_into().map_err(|_| invalid())?))
        }
        TAG_SHUTDOWN => ClientMsg::Shutdown,
        TAG_DETACH => {
            if p.first() == Some(&0) && p.len() == 1 {
                ClientMsg::Detach { ack_offset: None }
            } else if p.first() == Some(&1) && p.len() == 9 {
                let off = u64::from_be_bytes(p[1..9].try_into().map_err(|_| invalid())?);
                ClientMsg::Detach {
                    ack_offset: Some(off),
                }
            } else {
                return Err(invalid());
            }
        }
        _ => return Err(invalid()),
    };
    Ok(Some(msg))
}

pub async fn write_server_msg<W: AsyncWrite + Unpin>(
    w: &mut W,
    msg: &ServerMsg,
) -> std::io::Result<()> {
    match msg {
        ServerMsg::Hello(h) => {
            let mut buf = Vec::with_capacity(30);
            buf.extend_from_slice(&h.pid.to_be_bytes());
            buf.push(u8::from(h.exited));
            match h.exit_code {
                None => {
                    buf.push(0);
                    buf.extend_from_slice(&0i32.to_be_bytes());
                }
                Some(code) => {
                    buf.push(1);
                    buf.extend_from_slice(&code.to_be_bytes());
                }
            }
            buf.extend_from_slice(&h.ack_offset.to_be_bytes());
            buf.extend_from_slice(&h.current_offset.to_be_bytes());
            buf.extend_from_slice(&h.rows.to_be_bytes());
            buf.extend_from_slice(&h.cols.to_be_bytes());
            write_raw_frame(w, TAG_HELLO, &buf).await
        }
        ServerMsg::Stdout { offset, data } => {
            let mut buf = Vec::with_capacity(8 + data.len());
            buf.extend_from_slice(&offset.to_be_bytes());
            buf.extend_from_slice(data);
            write_raw_frame(w, TAG_STDOUT, &buf).await
        }
        ServerMsg::Stderr { data } => write_raw_frame(w, TAG_STDERR, data).await,
        ServerMsg::Exited { code } => {
            let mut buf = [0u8; 5];
            if let Some(c) = code {
                buf[0] = 1;
                buf[1..5].copy_from_slice(&c.to_be_bytes());
            }
            write_raw_frame(w, TAG_EXITED, &buf).await
        }
        ServerMsg::Detached => write_raw_frame(w, TAG_DETACHED, &[]).await,
        ServerMsg::SpawnError(msg) => write_raw_frame(w, TAG_SPAWN_ERROR, msg.as_bytes()).await,
    }
}

pub async fn read_server_msg<R: AsyncRead + Unpin>(
    r: &mut R,
) -> std::io::Result<Option<ServerMsg>> {
    let Some((tag, p)) = read_raw_frame(r).await? else {
        return Ok(None);
    };
    let invalid = || std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed server frame");
    let msg = match tag {
        TAG_HELLO => {
            if p.len() != 30 {
                return Err(invalid());
            }
            let pid = u32::from_be_bytes(p[0..4].try_into().map_err(|_| invalid())?);
            let exited = p[4] != 0;
            let exit_code = if p[5] != 0 {
                Some(i32::from_be_bytes(p[6..10].try_into().map_err(|_| invalid())?))
            } else {
                None
            };
            let ack_offset = u64::from_be_bytes(p[10..18].try_into().map_err(|_| invalid())?);
            let current_offset = u64::from_be_bytes(p[18..26].try_into().map_err(|_| invalid())?);
            let rows = u16::from_be_bytes([p[26], p[27]]);
            let cols = u16::from_be_bytes([p[28], p[29]]);
            ServerMsg::Hello(HelloInfo {
                pid,
                exited,
                exit_code,
                ack_offset,
                current_offset,
                rows,
                cols,
            })
        }
        TAG_STDOUT => {
            if p.len() < 8 {
                return Err(invalid());
            }
            let offset = u64::from_be_bytes(p[0..8].try_into().map_err(|_| invalid())?);
            ServerMsg::Stdout {
                offset,
                data: p[8..].to_vec(),
            }
        }
        TAG_STDERR => ServerMsg::Stderr { data: p },
        TAG_EXITED => {
            if p.len() != 5 {
                return Err(invalid());
            }
            let code = if p[0] != 0 {
                Some(i32::from_be_bytes(p[1..5].try_into().map_err(|_| invalid())?))
            } else {
                None
            };
            ServerMsg::Exited { code }
        }
        TAG_DETACHED => ServerMsg::Detached,
        TAG_SPAWN_ERROR => ServerMsg::SpawnError(String::from_utf8_lossy(&p).into_owned()),
        _ => return Err(invalid()),
    };
    Ok(Some(msg))
}

// ---------------------------------------------------------------------------
// Shim server (executed by the detached `verun-shim` binary)
// ---------------------------------------------------------------------------

enum ChildWriteCmd {
    Data(Vec<u8>),
    Close,
}

enum LiveEvent {
    Stdout { offset: u64, data: Vec<u8> },
    Stderr { data: Vec<u8> },
    Exited { code: Option<i32> },
}

struct ServerShared {
    ring: RingBuffer,
    ack_offset: u64,
    exited: bool,
    exit_code: Option<i32>,
    rows: u16,
    cols: u16,
    /// Currently attached client's live event sink (replaced atomically on reattach).
    subscriber: Option<mpsc::UnboundedSender<LiveEvent>>,
    /// True once at least one client has received `Exited`.
    exit_delivered: bool,
}

/// Removes the helper's socket when it ends, unless a newer helper has bound
/// its own at the same path since.
struct SocketCleanup {
    path: PathBuf,
    id: Option<SocketId>,
}

impl SocketCleanup {
    fn new(path: PathBuf) -> Self {
        let id = socket_id(&path);
        Self { path, id }
    }
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        if socket_id(&self.path) == self.id {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Which socket file is at a path: inode and ctime, as inodes are reused.
type SocketId = (u64, i64, i64);

fn socket_id(path: &Path) -> Option<SocketId> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.ino(), meta.ctime(), meta.ctime_nsec()))
}

/// Entrypoint invoked by `src/bin/verun_shim.rs`.
pub async fn run_from_spec_file(spec_path: &Path) -> Result<(), String> {
    let raw = std::fs::read(spec_path)
        .map_err(|e| format!("failed to read spec {}: {e}", spec_path.display()))?;
    // Remove spec immediately so env secrets don't linger on disk.
    let _ = std::fs::remove_file(spec_path);
    let spec: ShimSpec =
        serde_json::from_slice(&raw).map_err(|e| format!("invalid shim spec: {e}"))?;

    // Detach into our own session so SIGHUP / parent exit never hits us.
    unsafe {
        libc::setsid();
    }

    run_server(spec).await
}

/// Run the shim server loop for `spec`. Exposed as `pub` so unit tests can
/// exercise the full server + client protocol in-process too.
pub async fn run_server(spec: ShimSpec) -> Result<(), String> {
    if let Some(parent) = spec.socket_path.parent() {
        ensure_shim_dir(parent).map_err(|e| format!("failed to create shim dir: {e}"))?;
    }
    let _ = std::fs::remove_file(&spec.socket_path);
    let listener = UnixListener::bind(&spec.socket_path)
        .map_err(|e| format!("failed to bind {}: {e}", spec.socket_path.display()))?;
    let _ = std::fs::set_permissions(&spec.socket_path, std::fs::Permissions::from_mode(0o600));
    let _cleanup = SocketCleanup::new(spec.socket_path.clone());

    let (is_pty, init_rows, init_cols, ring_cap) = match &spec.kind {
        ShimSpawnKind::Pty { rows, cols, .. } => (true, *rows, *cols, PTY_RING_CAP),
        ShimSpawnKind::Pipe { .. } => (false, 0, 0, PIPE_RING_CAP),
    };

    let shared = Arc::new(StdMutex::new(ServerShared {
        ring: RingBuffer::new(ring_cap),
        ack_offset: 0,
        exited: false,
        exit_code: None,
        rows: init_rows,
        cols: init_cols,
        subscriber: None,
        exit_delivered: false,
    }));

    let shutdown_notify = Arc::new(Notify::new());
    let exit_notify = Arc::new(Notify::new());

    // Spawn the underlying child (PTY or Pipe). If spawn fails, report the
    // exact error to the first connecting client and exit cleanly.
    let spawned = spawn_child_for_shim(&spec, Arc::clone(&shared), Arc::clone(&exit_notify));
    let child_ctl = match spawned {
        Ok(ctl) => ctl,
        Err(err_msg) => {
            if let Ok(Ok((mut stream, _))) =
                tokio::time::timeout(Duration::from_secs(5), listener.accept()).await
            {
                let _ = write_server_msg(&mut stream, &ServerMsg::SpawnError(err_msg)).await;
            }
            return Ok(());
        }
    };

    let child_pid = child_ctl.pid;
    let write_tx = child_ctl.write_tx.clone();
    let pty_master = child_ctl.pty_master.clone();
    let kill_fn = child_ctl.kill_fn.clone();

    // Watch for post-exit expiry when no client is attached.
    let exit_watch_shared = Arc::clone(&shared);
    let exit_watch_notify = Arc::clone(&exit_notify);
    let exit_watch_shutdown = Arc::clone(&shutdown_notify);
    tokio::spawn(async move {
        exit_watch_notify.notified().await;
        // Give attached or reattaching GUI up to POST_EXIT_DRAIN_TTL to drain.
        let deadline = tokio::time::Instant::now() + POST_EXIT_DRAIN_TTL;
        loop {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let done = {
                let s = exit_watch_shared.lock().unwrap();
                s.exited && s.exit_delivered && s.subscriber.is_none()
            };
            if done || tokio::time::Instant::now() >= deadline {
                exit_watch_shutdown.notify_one();
                break;
            }
        }
    });

    // Accept loop: handle clients sequentially/reattachably until Shutdown or exit drain.
    loop {
        tokio::select! {
            _ = shutdown_notify.notified() => {
                break;
            }
            accept_res = listener.accept() => {
                let Ok((stream, _)) = accept_res else {
                    break;
                };
                let shared_c = Arc::clone(&shared);
                let write_tx_c = write_tx.clone();
                let pty_master_c = pty_master.clone();
                let kill_fn_c = kill_fn.clone();
                let shutdown_c = Arc::clone(&shutdown_notify);
                tokio::spawn(async move {
                    handle_client(
                        stream,
                        child_pid,
                        is_pty,
                        shared_c,
                        write_tx_c,
                        pty_master_c,
                        kill_fn_c,
                        shutdown_c,
                    )
                    .await;
                });
            }
        }
    }

    // Ensure child is terminated if shutdown was requested while still running.
    if !shared.lock().unwrap().exited {
        (kill_fn)();
    }
    Ok(())
}

struct SpawnedChildControl {
    pid: u32,
    write_tx: std::sync::mpsc::Sender<ChildWriteCmd>,
    pty_master: Option<Arc<StdMutex<Box<dyn portable_pty::MasterPty + Send>>>>,
    kill_fn: Arc<dyn Fn() + Send + Sync>,
}

fn spawn_child_for_shim(
    spec: &ShimSpec,
    shared: Arc<StdMutex<ServerShared>>,
    exit_notify: Arc<Notify>,
) -> Result<SpawnedChildControl, String> {
    match &spec.kind {
        ShimSpawnKind::Pty {
            rows,
            cols,
            initial_write,
        } => {
            let pty_system = native_pty_system();
            let pair = pty_system
                .openpty(PtySize {
                    rows: *rows,
                    cols: *cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .map_err(|e| format!("Failed to open PTY: {e}"))?;

            let mut cmd = CommandBuilder::new(&spec.program);
            for arg in &spec.args {
                cmd.arg(arg);
            }
            cmd.cwd(&spec.cwd);
            for key in &spec.env_remove {
                cmd.env_remove(key);
            }
            for (k, v) in &spec.env {
                cmd.env(k, v);
            }

            let child = pair
                .slave
                .spawn_command(cmd)
                .map_err(|e| format!("Failed to spawn shell: {e}"))?;
            let pid = child.process_id().unwrap_or(0);

            let mut reader = pair
                .master
                .try_clone_reader()
                .map_err(|e| format!("Failed to clone PTY reader: {e}"))?;
            let mut writer = pair
                .master
                .take_writer()
                .map_err(|e| format!("Failed to take PTY writer: {e}"))?;

            let (write_tx, write_rx) = std::sync::mpsc::channel::<ChildWriteCmd>();
            if let Some(init) = initial_write {
                if !init.is_empty() {
                    let _ = write_tx.send(ChildWriteCmd::Data(format!("{init}\n").into_bytes()));
                }
            }
            std::thread::spawn(move || {
                while let Ok(cmd) = write_rx.recv() {
                    match cmd {
                        ChildWriteCmd::Data(bytes) => {
                            if writer.write_all(&bytes).is_err() || writer.flush().is_err() {
                                break;
                            }
                        }
                        ChildWriteCmd::Close => break,
                    }
                }
            });

            let child_arc = Arc::new(StdMutex::new(child));
            let child_for_wait = Arc::clone(&child_arc);
            let child_for_kill = Arc::clone(&child_arc);
            let kill_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Ok(mut c) = child_for_kill.lock() {
                    let _ = c.kill();
                }
            });

            let shared_reader = Arc::clone(&shared);
            let exit_notify_reader = Arc::clone(&exit_notify);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let data = buf[..n].to_vec();
                            let mut s = shared_reader.lock().unwrap();
                            let offset = s.ring.push(data.clone());
                            if let Some(tx) = &s.subscriber {
                                let _ = tx.send(LiveEvent::Stdout { offset, data });
                            }
                        }
                        Err(_) => break,
                    }
                }
                let code = child_for_wait
                    .lock()
                    .ok()
                    .and_then(|mut c| c.wait().ok())
                    .map(|st| st.exit_code() as i32);
                {
                    let mut s = shared_reader.lock().unwrap();
                    s.exited = true;
                    s.exit_code = code;
                    if let Some(tx) = &s.subscriber {
                        let _ = tx.send(LiveEvent::Exited { code });
                    }
                }
                exit_notify_reader.notify_one();
            });

            Ok(SpawnedChildControl {
                pid,
                write_tx,
                pty_master: Some(Arc::new(StdMutex::new(pair.master))),
                kill_fn,
            })
        }
        ShimSpawnKind::Pipe { close_stdin } => {
            let mut cmd = Command::new(&spec.program);
            cmd.args(&spec.args)
                .current_dir(&spec.cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for key in &spec.env_remove {
                cmd.env_remove(key);
            }
            for (k, v) in &spec.env {
                cmd.env(k, v);
            }

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("Failed to spawn {}: {e}", spec.program))?;
            let pid = child.id();

            let stdin_opt = child.stdin.take();
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| "Failed to capture stdout".to_string())?;
            let stderr_opt = child.stderr.take();

            let (write_tx, write_rx) = std::sync::mpsc::channel::<ChildWriteCmd>();
            if *close_stdin {
                drop(stdin_opt);
            } else if let Some(mut stdin) = stdin_opt {
                std::thread::spawn(move || {
                    while let Ok(cmd) = write_rx.recv() {
                        match cmd {
                            ChildWriteCmd::Data(bytes) => {
                                if stdin.write_all(&bytes).is_err() || stdin.flush().is_err() {
                                    break;
                                }
                            }
                            ChildWriteCmd::Close => {
                                drop(stdin);
                                break;
                            }
                        }
                    }
                });
            }

            if let Some(mut stderr) = stderr_opt {
                let shared_err = Arc::clone(&shared);
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    loop {
                        match stderr.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                let data = buf[..n].to_vec();
                                let s = shared_err.lock().unwrap();
                                if let Some(tx) = &s.subscriber {
                                    let _ = tx.send(LiveEvent::Stderr { data });
                                }
                            }
                            Err(_) => break,
                        }
                    }
                });
            }

            let kill_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if pid > 0 {
                    unsafe {
                        libc::kill(pid as i32, libc::SIGKILL);
                    }
                }
            });

            let shared_out = Arc::clone(&shared);
            let exit_notify_out = Arc::clone(&exit_notify);
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match stdout.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let data = buf[..n].to_vec();
                            let mut s = shared_out.lock().unwrap();
                            let offset = s.ring.push(data.clone());
                            if let Some(tx) = &s.subscriber {
                                let _ = tx.send(LiveEvent::Stdout { offset, data });
                            }
                        }
                        Err(_) => break,
                    }
                }
                let code = child.wait().ok().and_then(|st| st.code());
                {
                    let mut s = shared_out.lock().unwrap();
                    s.exited = true;
                    s.exit_code = code;
                    if let Some(tx) = &s.subscriber {
                        let _ = tx.send(LiveEvent::Exited { code });
                    }
                }
                exit_notify_out.notify_one();
            });

            Ok(SpawnedChildControl {
                pid,
                write_tx,
                pty_master: None,
                kill_fn,
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_client(
    stream: UnixStream,
    child_pid: u32,
    is_pty: bool,
    shared: Arc<StdMutex<ServerShared>>,
    write_tx: std::sync::mpsc::Sender<ChildWriteCmd>,
    pty_master: Option<Arc<StdMutex<Box<dyn portable_pty::MasterPty + Send>>>>,
    kill_fn: Arc<dyn Fn() + Send + Sync>,
    shutdown_notify: Arc<Notify>,
) {
    let (mut rx, mut tx) = stream.into_split();

    // First message must be Attach.
    let from_offset = match read_client_msg(&mut rx).await {
        Ok(Some(ClientMsg::Attach { from_offset })) => from_offset,
        _ => return,
    };

    // Atomically register as live subscriber and snapshot ring buffer so zero
    // bytes can slip between replay and live stream.
    let (live_tx, mut live_rx) = mpsc::unbounded_channel::<LiveEvent>();
    let (hello, replay_start, replay_chunks, replay_end) = {
        let mut s = shared.lock().unwrap();
        s.subscriber = Some(live_tx.clone());
        let want = from_offset.unwrap_or(s.ack_offset);
        let (start, chunks) = s.ring.slice_from(want);
        let end = s.ring.total_written();
        let hello = HelloInfo {
            pid: child_pid,
            exited: s.exited,
            exit_code: s.exit_code,
            ack_offset: s.ack_offset,
            current_offset: end,
            rows: s.rows,
            cols: s.cols,
        };
        (hello, start, chunks, end)
    };

    if write_server_msg(&mut tx, &ServerMsg::Hello(hello.clone()))
        .await
        .is_err()
    {
        clear_subscriber(&shared, &live_tx);
        return;
    }

    let mut cursor = replay_start;
    for chunk in replay_chunks {
        let len = chunk.len() as u64;
        if write_server_msg(
            &mut tx,
            &ServerMsg::Stdout {
                offset: cursor,
                data: chunk,
            },
        )
        .await
        .is_err()
        {
            clear_subscriber(&shared, &live_tx);
            return;
        }
        cursor += len;
    }

    if hello.exited {
        if write_server_msg(
            &mut tx,
            &ServerMsg::Exited {
                code: hello.exit_code,
            },
        )
        .await
        .is_err()
        {
            clear_subscriber(&shared, &live_tx);
            return;
        }
        shared.lock().unwrap().exit_delivered = true;
    }

    // Forward live events & process client commands concurrently. Commands are
    // read in their own task: `read_client_msg` loses the bytes it has read when
    // `select!` drops it, and the connection with them.
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<ClientMsg>();
    let cmd_reader = tokio::spawn(async move {
        while let Ok(Some(msg)) = read_client_msg(&mut rx).await {
            if cmd_tx.send(msg).is_err() {
                break;
            }
        }
    });
    let mut sent_exited = hello.exited;
    loop {
        tokio::select! {
            ev = live_rx.recv() => {
                let Some(ev) = ev else {
                    // Replaced by a newer attaching client.
                    break;
                };
                match ev {
                    LiveEvent::Stdout { offset, data } => {
                        let end = offset + data.len() as u64;
                        if end <= replay_end {
                            continue;
                        }
                        let (send_off, send_data) = if offset < replay_end {
                            let skip = (replay_end - offset) as usize;
                            (replay_end, data[skip..].to_vec())
                        } else {
                            (offset, data)
                        };
                        if write_server_msg(&mut tx, &ServerMsg::Stdout { offset: send_off, data: send_data }).await.is_err() {
                            break;
                        }
                    }
                    LiveEvent::Stderr { data } => {
                        if write_server_msg(&mut tx, &ServerMsg::Stderr { data }).await.is_err() {
                            break;
                        }
                    }
                    LiveEvent::Exited { code } => {
                        if !sent_exited {
                            sent_exited = true;
                            if write_server_msg(&mut tx, &ServerMsg::Exited { code }).await.is_err() {
                                break;
                            }
                            shared.lock().unwrap().exit_delivered = true;
                        }
                    }
                }
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(ClientMsg::Stdin(data)) => {
                        let _ = write_tx.send(ChildWriteCmd::Data(data));
                    }
                    Some(ClientMsg::CloseStdin) => {
                        let _ = write_tx.send(ChildWriteCmd::Close);
                    }
                    Some(ClientMsg::Resize { rows, cols }) => {
                        if is_pty {
                            if let Some(m) = &pty_master {
                                if let Ok(master) = m.lock() {
                                    let _ = master.resize(PtySize {
                                        rows,
                                        cols,
                                        pixel_width: 0,
                                        pixel_height: 0,
                                    });
                                }
                            }
                            let mut s = shared.lock().unwrap();
                            s.rows = rows;
                            s.cols = cols;
                        }
                    }
                    Some(ClientMsg::Ack { offset }) => {
                        let mut s = shared.lock().unwrap();
                        if offset > s.ack_offset {
                            s.ack_offset = offset;
                        }
                    }
                    Some(ClientMsg::Signal(sig)) => {
                        if child_pid > 0 {
                            unsafe {
                                libc::kill(child_pid as i32, sig);
                            }
                        }
                    }
                    Some(ClientMsg::Detach { ack_offset }) => {
                        if let Some(off) = ack_offset {
                            shared.lock().unwrap().ack_offset = off;
                        }
                        let _ = write_server_msg(&mut tx, &ServerMsg::Detached).await;
                        break;
                    }
                    Some(ClientMsg::Shutdown) => {
                        let _ = write_tx.send(ChildWriteCmd::Close);
                        (kill_fn)();
                        shutdown_notify.notify_one();
                        break;
                    }
                    Some(ClientMsg::Attach { .. }) => {}
                    None => break,
                }
            }
        }
    }

    cmd_reader.abort();
    clear_subscriber(&shared, &live_tx);
    // If child already exited and we delivered the exit status, trigger clean shim exit.
    let should_exit = {
        let s = shared.lock().unwrap();
        s.exited && s.exit_delivered && s.subscriber.is_none()
    };
    if should_exit {
        shutdown_notify.notify_one();
    }
}

fn clear_subscriber(
    shared: &Arc<StdMutex<ServerShared>>,
    mine: &mpsc::UnboundedSender<LiveEvent>,
) {
    let mut s = shared.lock().unwrap();
    if s.subscriber.as_ref().is_some_and(|cur| cur.same_channel(mine)) {
        s.subscriber = None;
    }
}

// ---------------------------------------------------------------------------
// Client side: spawn detached `verun-shim` binary and connect over UDS
// ---------------------------------------------------------------------------

enum DriverCmd {
    Msg(ClientMsg),
    Detach {
        ack_offset: Option<u64>,
        done: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
struct ClientCore {
    pid: u32,
    cmd_tx: mpsc::UnboundedSender<DriverCmd>,
    detached: Arc<AtomicBool>,
    exit_code: Arc<StdMutex<Option<Option<i32>>>>,
    exit_notify: Arc<Notify>,
    size: Arc<StdMutex<(u16, u16)>>,
    socket_path: PathBuf,
    socket_id: Option<SocketId>,
}

impl ClientCore {
    fn send(&self, msg: ClientMsg) -> bool {
        self.cmd_tx.send(DriverCmd::Msg(msg)).is_ok()
    }

    async fn detach(&self, ack_offset: Option<u64>) -> bool {
        self.detached.store(true, Ordering::SeqCst);
        let (done_tx, done_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(DriverCmd::Detach {
                ack_offset,
                done: done_tx,
            })
            .is_err()
        {
            return false;
        }
        tokio::time::timeout(Duration::from_secs(2), done_rx)
            .await
            .is_ok()
    }

    fn detach_blocking(&self, ack_offset: Option<u64>) {
        self.detached.store(true, Ordering::SeqCst);
        let (done_tx, mut done_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(DriverCmd::Detach {
                ack_offset,
                done: done_tx,
            })
            .is_err()
        {
            return;
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            if done_rx.try_recv().is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Ends every helper running under one of `ids` in `dir`, and its process,
/// except the one whose process is given. A session has one helper: a second
/// one is out of reach, since its socket was replaced, yet its agent still
/// works on the same transcript and worktree. Returns how many were ended.
pub async fn retire_helpers(dir: &Path, ids: Vec<(String, Option<u32>)>) -> usize {
    let specs: Vec<(PathBuf, Option<u32>)> = ids
        .into_iter()
        .map(|(id, keep)| (spec_path_for(dir, &id), keep))
        .collect();
    tokio::task::spawn_blocking(move || retire_helpers_blocking(&specs))
        .await
        .unwrap_or(0)
}

fn retire_helpers_blocking(specs: &[(PathBuf, Option<u32>)]) -> usize {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    if specs.is_empty() {
        return 0;
    }
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::new().with_cmd(UpdateKind::Always),
    );
    let mut helpers = Vec::new();
    let mut children = Vec::new();
    for (pid, process) in sys.processes() {
        let spec = process
            .cmd()
            .windows(2)
            .find(|args| args[0] == "--spec")
            .and_then(|args| specs.iter().find(|(path, _)| args[1] == *path.as_os_str()));
        let Some((path, keep)) = spec else { continue };
        let own: Vec<u32> = sys
            .processes()
            .iter()
            .filter(|(_, p)| p.parent() == Some(*pid))
            .map(|(p, _)| p.as_u32())
            .collect();
        if keep.is_some_and(|k| own.contains(&k)) {
            continue;
        }
        eprintln!("[verun][shim] retiring stray helper {pid} ({})", path.display());
        helpers.push(pid.as_u32());
        children.extend(own);
    }
    if helpers.is_empty() {
        return 0;
    }
    let signal = |pid: u32, sig: i32| unsafe { libc::kill(pid as i32, sig) };
    // The agent first, so it can save its transcript.
    for &pid in &children {
        signal(pid, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while children.iter().any(|&pid| signal(pid, 0) == 0) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    for &pid in children.iter().chain(&helpers) {
        signal(pid, libc::SIGKILL);
    }
    helpers.len()
}

fn spec_path_for(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.spec.json"))
}

/// Spawn a detached `verun-shim` sidecar for `spec` and wait until its socket
/// accepts our initial connection.
///
/// Spawned via `tokio::process::Command` with `kill_on_drop(false)` and a
/// lightweight `wait().await` reaper task so exited shims are reaped on
/// tokio's shared `SIGCHLD` driver (no `<defunct>` zombies while Verun runs),
/// while live shims continue running detached after Verun exits.
pub async fn spawn_detached_shim(
    shim_bin: &Path,
    dir: &Path,
    id: &str,
    spec: &ShimSpec,
) -> Result<(), String> {
    ensure_shim_dir(dir).map_err(|e| format!("Failed to prepare shim dir: {e}"))?;
    let spec_path = spec_path_for(dir, id);
    let spec_bytes = serde_json::to_vec(spec).map_err(|e| format!("Spec encode: {e}"))?;
    std::fs::write(&spec_path, spec_bytes).map_err(|e| format!("Spec write: {e}"))?;
    let _ = std::fs::set_permissions(&spec_path, std::fs::Permissions::from_mode(0o600));
    let _ = std::fs::remove_file(&spec.socket_path);

    let err_path = dir.join(format!("{id}.err"));
    let _ = std::fs::remove_file(&err_path);
    let stderr_stdio = std::fs::File::create(&err_path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null());

    let mut cmd = tokio::process::Command::new(shim_bin);
    cmd.arg("--spec")
        .arg(&spec_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_stdio)
        .kill_on_drop(false)
        .process_group(0);

    let mut child = cmd
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_file(&err_path);
            format!("Failed to spawn verun-shim: {e}")
        })?;

    // Wait briefly for socket to appear (typically < 15 ms).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !spec.socket_path.exists() {
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_file(&spec_path);
            let detail = std::fs::read_to_string(&err_path).unwrap_or_default();
            let _ = std::fs::remove_file(&err_path);
            let detail = detail.trim();
            return if detail.is_empty() {
                Err(format!("verun-shim exited early ({status})"))
            } else {
                Err(format!("verun-shim exited early ({status}): {detail}"))
            };
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.start_kill();
            let _ = child.wait().await;
            let _ = std::fs::remove_file(&spec_path);
            let _ = std::fs::remove_file(&err_path);
            return Err("Timed out waiting for verun-shim socket".to_string());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Unlink startup stderr file now that the socket is live (open FD stays
    // valid without EPIPE, and zero stray files remain in shim_dir).
    let _ = std::fs::remove_file(&err_path);

    // Reap the shim via tokio's shared SIGCHLD driver if it exits while Verun
    // is still running; if Verun exits first, `kill_on_drop(false)` + `setsid`
    // lets init/launchd adopt the live shim cleanly.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// Blocking variant of `spawn_detached_shim` for `pty::spawn_pty` (which runs
/// inside `spawn_blocking`).
pub fn spawn_detached_shim_blocking(
    shim_bin: &Path,
    dir: &Path,
    id: &str,
    spec: &ShimSpec,
) -> Result<(), String> {
    tauri::async_runtime::block_on(spawn_detached_shim(shim_bin, dir, id, spec))
}

struct ConnectedShim {
    core: ClientCore,
    hello: HelloInfo,
    stdout_rx: mpsc::UnboundedReceiver<(u64, Vec<u8>)>,
    stderr_rx: mpsc::UnboundedReceiver<Vec<u8>>,
}

const GREETING_TIMEOUT: Duration = Duration::from_secs(10);

/// Connects to a helper, attaches from `from_offset` and reads its greeting.
/// `tries` covers a socket file that appears just before `listen()`.
async fn open_connection(
    socket_path: &Path,
    from_offset: Option<u64>,
    tries: u32,
) -> Result<(OwnedReadHalf, OwnedWriteHalf, HelloInfo), String> {
    let mut attempt = 1;
    let stream = loop {
        match UnixStream::connect(socket_path).await {
            Ok(s) => break s,
            Err(e) if attempt >= tries => {
                return Err(format!(
                    "Failed to connect to shim {}: {e}",
                    socket_path.display()
                ));
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
        attempt += 1;
    };
    let (mut rx, mut tx) = stream.into_split();
    write_client_msg(&mut tx, &ClientMsg::Attach { from_offset })
        .await
        .map_err(|e| format!("Shim attach write failed: {e}"))?;
    match tokio::time::timeout(GREETING_TIMEOUT, read_server_msg(&mut rx)).await {
        Ok(Ok(Some(ServerMsg::Hello(hello)))) => Ok((rx, tx, hello)),
        Ok(Ok(Some(ServerMsg::SpawnError(msg)))) => Err(msg),
        Ok(Ok(other)) => Err(format!("Unexpected shim greeting: {other:?}")),
        Ok(Err(e)) => Err(format!("Shim attach read failed: {e}")),
        Err(_) => Err("The shim did not answer".to_string()),
    }
}

async fn connect_shim(
    socket_path: &Path,
    from_offset: Option<u64>,
) -> Result<ConnectedShim, String> {
    let (rx, tx, hello) = open_connection(socket_path, from_offset, 50).await?;

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<DriverCmd>();
    let (stdout_tx, stdout_rx) = mpsc::unbounded_channel::<(u64, Vec<u8>)>();
    let (stderr_tx, stderr_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let core = ClientCore {
        pid: hello.pid,
        cmd_tx,
        detached: Arc::new(AtomicBool::new(false)),
        exit_code: Arc::new(StdMutex::new(hello.exited.then_some(hello.exit_code))),
        exit_notify: Arc::new(Notify::new()),
        size: Arc::new(StdMutex::new((hello.rows, hello.cols))),
        socket_path: socket_path.to_path_buf(),
        socket_id: socket_id(socket_path),
    };
    let driver = ConnectionDriver {
        socket_path: core.socket_path.clone(),
        pid: core.pid,
        cmd_rx,
        unsent: None,
        next_offset: from_offset.unwrap_or(hello.ack_offset),
        stdout_tx,
        stderr_tx,
        detached: Arc::clone(&core.detached),
        exit_code: Arc::clone(&core.exit_code),
        exit_notify: Arc::clone(&core.exit_notify),
    };
    tokio::spawn(driver.run(rx, tx));

    Ok(ConnectedShim {
        core,
        hello,
        stdout_rx,
        stderr_rx,
    })
}

enum ConnectionEnd {
    /// The process ended, the client detached, or nobody uses the handles.
    Finished,
    /// The connection ended by itself. The process may still be running.
    Dropped,
}

/// Connections shorter than this are retried ever more slowly, up to one try
/// per `SHORT_CONNECTION`. There is no limit: a helper that answers for the
/// same process has it running, so giving up would lose a live session.
const SHORT_CONNECTION: Duration = Duration::from_secs(1);

/// Owns the client's side of a helper for as long as its process runs. Helpers
/// outlive app updates, so an old one that drops its connection has to be
/// survived: the driver reconnects, takes the output up from the first byte it
/// has not received, and sends what it could not send. The output channel
/// closes only once the exit is known, so "no more output" always means "the
/// process is gone".
struct ConnectionDriver {
    socket_path: PathBuf,
    pid: u32,
    cmd_rx: mpsc::UnboundedReceiver<DriverCmd>,
    /// Taken from `cmd_rx` and not yet fully written. A `Detach` or `Shutdown`
    /// stays here until the helper has acted on it.
    unsent: Option<DriverCmd>,
    next_offset: u64,
    stdout_tx: mpsc::UnboundedSender<(u64, Vec<u8>)>,
    stderr_tx: mpsc::UnboundedSender<Vec<u8>>,
    detached: Arc<AtomicBool>,
    exit_code: Arc<StdMutex<Option<Option<i32>>>>,
    exit_notify: Arc<Notify>,
}

impl ConnectionDriver {
    async fn run(mut self, mut rx: OwnedReadHalf, mut tx: OwnedWriteHalf) {
        let mut short_connections = 0;
        loop {
            let started = tokio::time::Instant::now();
            if let ConnectionEnd::Finished = self.serve(rx, tx).await {
                break;
            }
            short_connections = if started.elapsed() < SHORT_CONNECTION {
                short_connections + 1
            } else {
                0
            };
            let pause = Duration::from_millis(20) * short_connections;
            tokio::time::sleep(pause.min(SHORT_CONNECTION)).await;
            match self.reconnect().await {
                Some(halves) => (rx, tx) = halves,
                None => break,
            }
        }
        if !self.detached.load(Ordering::SeqCst) {
            // Gone without a word: unknown exit code, but an exit all the same.
            self.exit_code.lock().unwrap().get_or_insert(None);
        }
        if let Some(DriverCmd::Detach { done, .. }) = self.unsent.take() {
            let _ = done.send(());
        }
        self.exit_notify.notify_waiters();
    }

    async fn reconnect(&self) -> Option<(OwnedReadHalf, OwnedWriteHalf)> {
        match open_connection(&self.socket_path, Some(self.next_offset), 5).await {
            Ok((rx, tx, hello)) if hello.pid == self.pid => {
                eprintln!("[verun][shim] pid {}: reconnected", self.pid);
                Some((rx, tx))
            }
            _ => None,
        }
    }

    async fn serve(&mut self, mut rx: OwnedReadHalf, mut tx: OwnedWriteHalf) -> ConnectionEnd {
        let Self {
            cmd_rx,
            unsent,
            next_offset,
            stdout_tx,
            stderr_tx,
            exit_code,
            ..
        } = self;
        // Returns once every handle is dropped. After a failed write or a final
        // command, the reader decides how the connection ends.
        let write = async {
            loop {
                if unsent.is_none() {
                    *unsent = cmd_rx.recv().await;
                }
                let (sent, last) = match &*unsent {
                    None => return,
                    Some(DriverCmd::Msg(msg)) => (
                        write_client_msg(&mut tx, msg).await,
                        matches!(msg, ClientMsg::Shutdown),
                    ),
                    Some(DriverCmd::Detach { ack_offset, .. }) => {
                        let ack_offset = *ack_offset;
                        let msg = ClientMsg::Detach { ack_offset };
                        (write_client_msg(&mut tx, &msg).await, true)
                    }
                };
                if sent.is_err() || last {
                    std::future::pending::<()>().await;
                }
                *unsent = None;
            }
        };
        // A closed output channel is no reason to stop: the exit still matters.
        let read = async {
            loop {
                match read_server_msg(&mut rx).await {
                    Ok(Some(ServerMsg::Stdout { offset, data })) => {
                        *next_offset = offset + data.len() as u64;
                        let _ = stdout_tx.send((offset, data));
                    }
                    Ok(Some(ServerMsg::Stderr { data })) => {
                        let _ = stderr_tx.send(data);
                    }
                    Ok(Some(ServerMsg::Exited { code })) => {
                        *exit_code.lock().unwrap() = Some(code);
                        return ConnectionEnd::Finished;
                    }
                    Ok(Some(ServerMsg::Detached)) => return ConnectionEnd::Finished,
                    Ok(Some(ServerMsg::Hello(_) | ServerMsg::SpawnError(_))) => {}
                    Ok(None) | Err(_) => return ConnectionEnd::Dropped,
                }
            }
        };
        tokio::select! {
            end = read => end,
            _ = write => ConnectionEnd::Finished,
        }
    }
}

// ---------------------------------------------------------------------------
// Pipe client handles (for chat agent sessions in `task.rs` + `stream.rs`)
// ---------------------------------------------------------------------------

pub struct ShimProcess {
    core: ClientCore,
}

impl ShimProcess {
    pub fn id(&self) -> Option<u32> {
        (self.core.pid > 0).then_some(self.core.pid)
    }

    pub fn try_wait(&self) -> Option<Option<i32>> {
        *self.core.exit_code.lock().unwrap()
    }

    pub async fn wait(&self) -> Option<i32> {
        loop {
            // Made before the check, so an exit in between still wakes it.
            let notified = self.core.exit_notify.notified();
            if let Some(code) = *self.core.exit_code.lock().unwrap() {
                return code;
            }
            notified.await;
            if let Some(code) = *self.core.exit_code.lock().unwrap() {
                return code;
            }
            if self.core.detached.load(Ordering::SeqCst) {
                return None;
            }
        }
    }

    pub fn signal(&self, sig: i32) {
        self.core.send(ClientMsg::Signal(sig));
    }

    pub fn start_kill(&self) {
        self.core.send(ClientMsg::Shutdown);
    }

    pub fn send_ack(&self, offset: u64) {
        self.core.send(ClientMsg::Ack { offset });
    }

    pub async fn detach(&self, ack_offset: Option<u64>) -> bool {
        self.core.detach(ack_offset).await
    }

    pub fn socket_path(&self) -> &Path {
        &self.core.socket_path
    }

    /// Whether a newer helper has taken this one's socket path. The files kept
    /// under the session's id are the newer one's then.
    pub fn is_replaced(&self) -> bool {
        let current = socket_id(&self.core.socket_path);
        current.is_some() && current != self.core.socket_id
    }
}

/// AsyncWrite handle for writing to a shimmed agent's stdin.
/// Dropping sends `CloseStdin` (real EOF to the child) UNLESS the process was
/// detached for a live update (`core.detached == true`).
pub struct ShimStdin {
    core: ClientCore,
    closed: bool,
}

impl ShimStdin {
    pub fn mark_detached(&self) {
        self.core.detached.store(true, Ordering::SeqCst);
    }
}

impl Drop for ShimStdin {
    fn drop(&mut self) {
        if !self.closed && !self.core.detached.load(Ordering::SeqCst) {
            self.core.send(ClientMsg::CloseStdin);
        }
    }
}

impl AsyncWrite for ShimStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        if self.closed {
            return Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "shim stdin closed",
            )));
        }
        if self.core.send(ClientMsg::Stdin(buf.to_vec())) {
            Poll::Ready(Ok(buf.len()))
        } else {
            Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "shim disconnected",
            )))
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        if !self.closed {
            self.closed = true;
            if !self.core.detached.load(Ordering::SeqCst) {
                self.core.send(ClientMsg::CloseStdin);
            }
        }
        Poll::Ready(Ok(()))
    }
}

/// Lightweight handle allowing `stream_and_capture` to acknowledge processed
/// stdout byte offsets back to the shim (and read the initial replay offset).
#[derive(Clone)]
pub struct ShimAckHandle {
    core: ClientCore,
    start_offset: Arc<AtomicU64>,
    last_acked: Arc<AtomicU64>,
}

impl ShimAckHandle {
    pub fn start_offset(&self) -> u64 {
        self.start_offset.load(Ordering::SeqCst)
    }

    pub fn ack(&self, offset: u64) {
        let prev = self.last_acked.load(Ordering::SeqCst);
        if offset > prev {
            self.last_acked.store(offset, Ordering::SeqCst);
            self.core.send(ClientMsg::Ack { offset });
        }
    }

    pub async fn detach_at(&self, offset: u64) -> bool {
        self.last_acked.store(offset, Ordering::SeqCst);
        self.core.detach(Some(offset)).await
    }
}

/// AsyncRead handle fed by a shimmed agent's stdout stream.
pub struct ShimStdout {
    rx: mpsc::UnboundedReceiver<(u64, Vec<u8>)>,
    current: Vec<u8>,
    pos: usize,
    seen_first: bool,
    start_offset: Arc<AtomicU64>,
    ack: ShimAckHandle,
}

impl ShimStdout {
    pub fn ack_handle(&self) -> ShimAckHandle {
        self.ack.clone()
    }
}

impl AsyncRead for ShimStdout {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        while self.pos >= self.current.len() {
            match self.rx.poll_recv(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Ready(Some((offset, chunk))) => {
                    if !self.seen_first {
                        self.seen_first = true;
                        self.start_offset.store(offset, Ordering::SeqCst);
                    }
                    if !chunk.is_empty() {
                        self.current = chunk;
                        self.pos = 0;
                    }
                }
            }
        }
        let avail = &self.current[self.pos..];
        let n = avail.len().min(buf.remaining());
        buf.put_slice(&avail[..n]);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

pub struct ShimPipeBundle {
    pub process: ShimProcess,
    pub stdin: Option<ShimStdin>,
    pub stdout: ShimStdout,
    pub stderr: mpsc::UnboundedReceiver<Vec<u8>>,
    pub hello: HelloInfo,
}

/// Spawn a detached `Pipe` shim and attach to it from offset 0. Any helper the
/// session still has is ended first: two agents must never share a session.
pub async fn spawn_pipe_shim(
    shim_bin: &Path,
    dir: &Path,
    id: &str,
    spec: &ShimSpec,
    keep_stdin: bool,
) -> Result<ShimPipeBundle, String> {
    retire_helpers(dir, vec![(id.to_string(), None)]).await;
    spawn_detached_shim(shim_bin, dir, id, spec).await?;
    attach_pipe_shim(&spec.socket_path, Some(0), keep_stdin).await
}

/// Attach to an existing live `Pipe` shim. Pass `from_offset = None` on
/// post-update reattach so the shim replays from its `ack_offset`.
pub async fn attach_pipe_shim(
    socket_path: &Path,
    from_offset: Option<u64>,
    keep_stdin: bool,
) -> Result<ShimPipeBundle, String> {
    let conn = connect_shim(socket_path, from_offset).await?;
    let initial_offset = from_offset.unwrap_or(conn.hello.ack_offset);
    let start_offset = Arc::new(AtomicU64::new(initial_offset));
    let ack = ShimAckHandle {
        core: conn.core.clone(),
        start_offset: Arc::clone(&start_offset),
        last_acked: Arc::new(AtomicU64::new(conn.hello.ack_offset)),
    };
    let stdin = keep_stdin.then(|| ShimStdin {
        core: conn.core.clone(),
        closed: false,
    });
    let stdout = ShimStdout {
        rx: conn.stdout_rx,
        current: Vec::new(),
        pos: 0,
        seen_first: false,
        start_offset,
        ack,
    };
    Ok(ShimPipeBundle {
        process: ShimProcess { core: conn.core },
        stdin,
        stdout,
        stderr: conn.stderr_rx,
        hello: conn.hello,
    })
}

// ---------------------------------------------------------------------------
// PTY client handles (for `pty.rs` — shells, dev servers, Claude terminals)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ShimPtyControl {
    core: ClientCore,
}

impl ShimPtyControl {
    pub fn pid(&self) -> Option<u32> {
        (self.core.pid > 0).then_some(self.core.pid)
    }

    pub fn write(&self, data: Vec<u8>) -> Result<(), String> {
        if self.core.send(ClientMsg::Stdin(data)) {
            Ok(())
        } else {
            Err("PTY shim disconnected".to_string())
        }
    }

    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), String> {
        *self.core.size.lock().unwrap() = (rows, cols);
        if self.core.send(ClientMsg::Resize { rows, cols }) {
            Ok(())
        } else {
            Err("PTY shim disconnected".to_string())
        }
    }

    pub fn get_size(&self) -> (u16, u16) {
        *self.core.size.lock().unwrap()
    }

    pub fn signal(&self, sig: i32) {
        self.core.send(ClientMsg::Signal(sig));
    }

    pub fn shutdown(&self) {
        self.core.send(ClientMsg::Shutdown);
    }

    pub async fn detach(&self) -> bool {
        self.core.detach(None).await
    }

    pub fn detach_blocking(&self) {
        self.core.detach_blocking(None);
    }

    pub fn exit_code(&self) -> Option<u32> {
        self.core
            .exit_code
            .lock()
            .unwrap()
            .and_then(|c| c.map(|v| v as u32))
    }

    pub fn is_detached(&self) -> bool {
        self.core.detached.load(Ordering::SeqCst)
    }

    pub fn socket_path(&self) -> &Path {
        &self.core.socket_path
    }
}

pub struct ShimPtyBundle {
    pub control: ShimPtyControl,
    pub stdout_rx: mpsc::UnboundedReceiver<(u64, Vec<u8>)>,
    pub hello: HelloInfo,
}

/// Spawn a detached `Pty` shim and attach from offset 0 (blocking helper for
/// `pty::spawn_pty` which runs inside `spawn_blocking`).
pub fn spawn_pty_shim_blocking(
    shim_bin: &Path,
    dir: &Path,
    id: &str,
    spec: &ShimSpec,
) -> Result<ShimPtyBundle, String> {
    spawn_detached_shim_blocking(shim_bin, dir, id, spec)?;
    tauri::async_runtime::block_on(attach_pty_shim(&spec.socket_path))
}

/// Attach to a live `Pty` shim from offset 0 so all retained scrollback is
/// replayed into `pty::OutputBuffer`.
pub async fn attach_pty_shim(socket_path: &Path) -> Result<ShimPtyBundle, String> {
    let conn = connect_shim(socket_path, Some(0)).await?;
    Ok(ShimPtyBundle {
        control: ShimPtyControl { core: conn.core },
        stdout_rx: conn.stdout_rx,
        hello: conn.hello,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, BufReader};

    #[test]
    fn ring_buffer_slices_exact_ranges_and_evicts_oldest() {
        let mut rb = RingBuffer::new(10);
        assert_eq!(rb.push(b"hello".to_vec()), 0);
        assert_eq!(rb.push(b"world".to_vec()), 5);
        assert_eq!(rb.start(), 0);
        assert_eq!(rb.total_written(), 10);

        // Slice mid-first-chunk
        let (off, chunks) = rb.slice_from(2);
        assert_eq!(off, 2);
        assert_eq!(chunks.concat(), b"lloworld");

        // Push 4 more bytes -> evicts "hello" (5 bytes), retains "world!!!!" (9 bytes, offsets 5..14)
        assert_eq!(rb.push(b"!!!!".to_vec()), 10);
        assert_eq!(rb.start(), 5);
        assert_eq!(rb.total_written(), 14);

        // Asking for offset 0 clamps to start (5)
        let (off2, chunks2) = rb.slice_from(0);
        assert_eq!(off2, 5);
        assert_eq!(chunks2.concat(), b"world!!!!");

        // Asking for current end returns empty
        let (off3, chunks3) = rb.slice_from(14);
        assert_eq!(off3, 14);
        assert!(chunks3.is_empty());
    }

    #[test]
    fn shim_socket_path_fits_within_macos_sun_path_limit() {
        let dir = shim_dir(Path::new(
            "/Users/abdulrahman/Library/Application Support/com.softwaresavants.verun",
        ));
        let sock = socket_path_for(&dir, "ea9f8622-ce32-4a54-9bb9-9437518b16de");
        let len = sock.as_os_str().len();
        assert!(
            len <= 100,
            "socket path too long for macOS 104-byte sun_path ({len} bytes): {}",
            sock.display()
        );
    }

    #[tokio::test]
    async fn wire_frames_round_trip() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let client_msgs = vec![
            ClientMsg::Attach { from_offset: None },
            ClientMsg::Attach {
                from_offset: Some(42),
            },
            ClientMsg::Stdin(b"abc".to_vec()),
            ClientMsg::CloseStdin,
            ClientMsg::Resize { rows: 40, cols: 120 },
            ClientMsg::Ack { offset: 999 },
            ClientMsg::Signal(15),
            ClientMsg::Detach {
                ack_offset: Some(123),
            },
            ClientMsg::Shutdown,
        ];
        for m in &client_msgs {
            write_client_msg(&mut a, m).await.unwrap();
        }
        for expected in &client_msgs {
            let got = read_client_msg(&mut b).await.unwrap().unwrap();
            assert_eq!(&got, expected);
        }

        let server_msgs = vec![
            ServerMsg::Hello(HelloInfo {
                pid: 777,
                exited: false,
                exit_code: None,
                ack_offset: 10,
                current_offset: 25,
                rows: 24,
                cols: 80,
            }),
            ServerMsg::Stdout {
                offset: 10,
                data: b"hello".to_vec(),
            },
            ServerMsg::Stderr {
                data: b"warn".to_vec(),
            },
            ServerMsg::Exited { code: Some(0) },
            ServerMsg::Detached,
            ServerMsg::SpawnError("nope".into()),
        ];
        for m in &server_msgs {
            write_server_msg(&mut a, m).await.unwrap();
        }
        for expected in &server_msgs {
            let got = read_server_msg(&mut b).await.unwrap().unwrap();
            assert_eq!(&got, expected);
        }
    }

    #[tokio::test]
    async fn pipe_shim_detaches_and_reattaches_from_exact_ack_offset_without_loss_or_duplication() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pipe-test.sock");
        // Child echoes lines from stdin and prints a marker while detached.
        let spec = ShimSpec {
            socket_path: sock.clone(),
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "echo line1; read x; echo \"got:$x\"; sleep 0.25; echo while_detached; read y; echo \"after:$y\"".into(),
            ],
            cwd: dir.path().to_string_lossy().into_owned(),
            env: vec![],
            env_remove: vec![],
            kind: ShimSpawnKind::Pipe { close_stdin: false },
        };

        let server_task = tokio::spawn(run_server(spec));
        // Wait for socket bind
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // 1. First client attaches, reads line1, writes "ping", reads "got:ping", acks exact bytes, detaches!
        let bundle1 = attach_pipe_shim(&sock, Some(0), true).await.unwrap();
        let mut stdin1 = bundle1.stdin.unwrap();
        let ack1 = bundle1.stdout.ack_handle();
        let mut reader1 = BufReader::new(bundle1.stdout);

        let mut raw = Vec::new();
        let n1 = reader1.read_until(b'\n', &mut raw).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&raw), "line1\n");
        let mut consumed = n1 as u64;

        stdin1.write_all(b"ping\n").await.unwrap();
        stdin1.flush().await.unwrap();

        raw.clear();
        let n2 = reader1.read_until(b'\n', &mut raw).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&raw), "got:ping\n");
        consumed += n2 as u64;

        // Detach at exact ack offset — child must stay alive!
        stdin1.mark_detached();
        assert!(ack1.detach_at(consumed).await);
        drop(stdin1);
        drop(reader1);

        // Give child time to emit "while_detached\n" while ZERO clients are connected
        tokio::time::sleep(Duration::from_millis(350)).await;

        // 2. Second client reattaches with from_offset = None (resumes from ack_offset)
        let bundle2 = attach_pipe_shim(&sock, None, true).await.unwrap();
        assert_eq!(bundle2.hello.ack_offset, consumed);
        let mut stdin2 = bundle2.stdin.unwrap();
        let mut reader2 = BufReader::new(bundle2.stdout);

        raw.clear();
        reader2.read_until(b'\n', &mut raw).await.unwrap();
        // Must NOT duplicate "line1" or "got:ping", and MUST deliver "while_detached"!
        assert_eq!(String::from_utf8_lossy(&raw), "while_detached\n");

        stdin2.write_all(b"pong\n").await.unwrap();
        stdin2.flush().await.unwrap();
        raw.clear();
        reader2.read_until(b'\n', &mut raw).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&raw), "after:pong\n");

        // Wait for clean exit
        assert_eq!(bundle2.process.wait().await, Some(0));
        drop(stdin2);
        drop(reader2);
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[tokio::test]
    async fn pty_shim_preserves_running_shell_and_replays_scrollback_on_reattach() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pty-test.sock");
        let spec = ShimSpec {
            socket_path: sock.clone(),
            program: "/bin/sh".into(),
            args: vec![],
            cwd: dir.path().to_string_lossy().into_owned(),
            env: vec![("TERM".into(), "xterm-256color".into())],
            env_remove: vec![],
            kind: ShimSpawnKind::Pty {
                rows: 24,
                cols: 80,
                initial_write: Some("echo PTY_HELLO_1".into()),
            },
        };

        let server_task = tokio::spawn(run_server(spec));
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // First attach sees PTY_HELLO_1
        let mut b1 = attach_pty_shim(&sock).await.unwrap();
        let mut seen = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while !seen.contains("PTY_HELLO_1") && tokio::time::Instant::now() < deadline {
            if let Ok(Some((_, chunk))) =
                tokio::time::timeout(Duration::from_millis(200), b1.stdout_rx.recv()).await
            {
                seen.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        assert!(seen.contains("PTY_HELLO_1"), "got: {seen:?}");

        // Queue a delayed command, then detach immediately before it prints
        b1.control
            .write(b"sleep 0.2; echo PTY_WHILE_DETACHED\n".to_vec())
            .unwrap();
        assert!(b1.control.detach().await);
        drop(b1);

        tokio::time::sleep(Duration::from_millis(350)).await;

        // Reattach and verify BOTH earlier scrollback and output emitted while detached are present!
        let mut b2 = attach_pty_shim(&sock).await.unwrap();
        let mut seen2 = String::new();
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
        while !(seen2.contains("PTY_HELLO_1") && seen2.contains("PTY_WHILE_DETACHED"))
            && tokio::time::Instant::now() < deadline2
        {
            if let Ok(Some((_, chunk))) =
                tokio::time::timeout(Duration::from_millis(200), b2.stdout_rx.recv()).await
            {
                seen2.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        assert!(seen2.contains("PTY_HELLO_1"), "missing scrollback: {seen2:?}");
        assert!(
            seen2.contains("PTY_WHILE_DETACHED"),
            "missing detached output: {seen2:?}"
        );

        // Resize works and updates tracked size
        b2.control.resize(40, 120).unwrap();
        assert_eq!(b2.control.get_size(), (40, 120));

        // Explicit shutdown terminates child and removes socket
        b2.control.shutdown();
        let _ = tokio::time::timeout(Duration::from_secs(3), server_task).await;
        assert!(!sock.exists(), "socket should be cleaned up on shutdown");
    }

    #[tokio::test]
    async fn spawn_error_is_returned_to_connecting_client() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("bad-bin.sock");
        let spec = ShimSpec {
            socket_path: sock.clone(),
            program: "/nonexistent-verun-binary-xyz".into(),
            args: vec![],
            cwd: dir.path().to_string_lossy().into_owned(),
            env: vec![],
            env_remove: vec![],
            kind: ShimSpawnKind::Pipe { close_stdin: true },
        };
        let server_task = tokio::spawn(run_server(spec));
        for _ in 0..50 {
            if sock.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let err = attach_pipe_shim(&sock, Some(0), false).await.err().unwrap();
        assert!(err.contains("Failed to spawn"), "unexpected err: {err}");
        let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;
    }

    #[test]
    fn meta_round_trip_and_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let meta = ShimMeta::Pty(PtyMeta {
            terminal_id: "term-1".into(),
            task_id: "task-1".into(),
            cwd: "/tmp".into(),
            name: "Dev Server".into(),
            is_start_command: true,
            hook_type: None,
            rows: 24,
            cols: 80,
            socket_path: socket_path_for(dir.path(), "term-1"),
            claude_terminal: None,
        });
        write_meta(dir.path(), &meta).unwrap();
        let all = read_all_metas(dir.path());
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].1.id(), "term-1");
        remove_meta_files(dir.path(), "term-1");
        assert!(read_all_metas(dir.path()).is_empty());
    }

    fn pipe_spec(sock: &Path, script: &str) -> ShimSpec {
        ShimSpec {
            socket_path: sock.to_path_buf(),
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: sock.parent().unwrap().to_string_lossy().into_owned(),
            env: vec![],
            env_remove: vec![],
            kind: ShimSpawnKind::Pipe { close_stdin: false },
        }
    }

    async fn socket_ready(sock: &Path) {
        while !sock.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Plays the helper's side of one connection: takes the attach, says hello.
    async fn accept_attach(listener: &UnixListener) -> (UnixStream, Option<u64>) {
        let (mut conn, _) = listener.accept().await.unwrap();
        let Ok(Some(ClientMsg::Attach { from_offset })) = read_client_msg(&mut conn).await else {
            panic!("expected an attach");
        };
        let hello = HelloInfo {
            pid: 4242,
            exited: false,
            exit_code: None,
            ack_offset: 0,
            current_offset: 0,
            rows: 0,
            cols: 0,
        };
        write_server_msg(&mut conn, &ServerMsg::Hello(hello)).await.unwrap();
        (conn, from_offset)
    }

    /// A client message that arrives in two parts while the child is printing
    /// must not end the connection.
    #[tokio::test]
    async fn split_client_frame_survives_live_output() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("split.sock");
        tokio::spawn(run_server(pipe_spec(
            &sock,
            "while :; do echo tick; sleep 0.02; done",
        )));
        socket_ready(&sock).await;
        let (mut rx, mut tx) = UnixStream::connect(&sock).await.unwrap().into_split();
        write_client_msg(&mut tx, &ClientMsg::Attach { from_offset: Some(0) })
            .await
            .unwrap();
        assert!(matches!(
            read_server_msg(&mut rx).await,
            Ok(Some(ServerMsg::Hello(_)))
        ));
        // One Ack frame: its header, then its 8-byte offset 100 ms later.
        tx.write_all(&[0, 0, 0, 9, TAG_ACK]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.write_all(&1u64.to_be_bytes()).await.unwrap();
        for _ in 0..20 {
            let msg = read_server_msg(&mut rx).await;
            assert!(
                matches!(msg, Ok(Some(ServerMsg::Stdout { .. }))),
                "connection ended: {msg:?}"
            );
        }
        write_client_msg(&mut tx, &ClientMsg::Shutdown).await.unwrap();
    }

    /// Helpers started by an older Verun can still drop the connection while
    /// their child runs: the client picks up where it stopped.
    #[tokio::test]
    async fn a_dropped_connection_resumes_without_losing_output_or_input() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("drop.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let helper = tokio::spawn(async move {
            let (mut first, _) = accept_attach(&listener).await;
            let data = b"one\n".to_vec();
            write_server_msg(&mut first, &ServerMsg::Stdout { offset: 0, data })
                .await
                .unwrap();
            drop(first);
            let (mut second, from) = accept_attach(&listener).await;
            let stdin = read_client_msg(&mut second).await.unwrap();
            let data = b"two\n".to_vec();
            write_server_msg(&mut second, &ServerMsg::Stdout { offset: 4, data })
                .await
                .unwrap();
            write_server_msg(&mut second, &ServerMsg::Exited { code: Some(0) })
                .await
                .unwrap();
            (from, stdin)
        });

        let mut bundle = attach_pipe_shim(&sock, Some(0), true).await.unwrap();
        let mut lines = BufReader::new(bundle.stdout).lines();
        assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("one"));
        tokio::time::sleep(Duration::from_millis(50)).await;
        bundle.stdin.as_mut().unwrap().write_all(b"hi\n").await.unwrap();
        let next = tokio::time::timeout(Duration::from_secs(3), lines.next_line()).await;
        assert_eq!(next.unwrap().unwrap().as_deref(), Some("two"));
        assert_eq!(bundle.process.wait().await, Some(0));

        let (from, stdin) = helper.await.unwrap();
        assert_eq!(from, Some(4), "replays from the first byte not received");
        assert_eq!(stdin, Some(ClientMsg::Stdin(b"hi\n".to_vec())));
    }

    /// Nobody may wait for a process whose helper is gone.
    #[tokio::test]
    async fn a_helper_that_dies_ends_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("dead.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let attached = tokio::spawn({
            let sock = sock.clone();
            async move { attach_pipe_shim(&sock, Some(0), true).await }
        });
        let (conn, _) = accept_attach(&listener).await;
        let bundle = attached.await.unwrap().unwrap();
        drop((conn, listener));
        std::fs::remove_file(&sock).unwrap();
        let code = tokio::time::timeout(Duration::from_secs(5), bundle.process.wait()).await;
        assert_eq!(code.expect("still waiting"), None);
    }

    /// Killing a process whose output nobody reads any more still reports its exit.
    #[tokio::test]
    async fn exit_is_reported_after_the_output_reader_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("unread.sock");
        tokio::spawn(run_server(pipe_spec(&sock, "echo a; sleep 0.1; echo b; exit 3")));
        socket_ready(&sock).await;
        let bundle = attach_pipe_shim(&sock, Some(0), true).await.unwrap();
        drop(bundle.stdout);
        let code = tokio::time::timeout(Duration::from_secs(5), bundle.process.wait()).await;
        assert_eq!(code.expect("still waiting"), Some(3));
    }

    /// A helper that ends late must not take its successor's socket with it.
    #[tokio::test]
    async fn an_ending_helper_leaves_a_newer_socket_alone() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("same.sock");
        let old = tokio::spawn(run_server(pipe_spec(&sock, "sleep 30")));
        socket_ready(&sock).await;
        let bundle = attach_pipe_shim(&sock, Some(0), true).await.unwrap();
        std::fs::remove_file(&sock).unwrap();
        let _newer = UnixListener::bind(&sock).unwrap();
        bundle.process.start_kill();
        let _ = tokio::time::timeout(Duration::from_secs(3), old).await;
        assert!(sock.exists(), "the newer helper lost its socket");
    }

    #[test]
    fn retiring_helpers_ends_strays_and_keeps_the_connected_one() {
        let dir = tempfile::tempdir().unwrap();
        // Stands in for a helper: `--spec <path>` in its args, one child.
        let helper = |id: &str| {
            let mut sh = Command::new("/bin/sh")
                .args(["-c", "sleep 60 & echo $!; wait", "verun-shim", "--spec"])
                .arg(spec_path_for(dir.path(), id))
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut pid = String::new();
            let mut out = std::io::BufReader::new(sh.stdout.take().unwrap());
            std::io::BufRead::read_line(&mut out, &mut pid).unwrap();
            (sh, pid.trim().parse::<u32>().unwrap())
        };
        let (mut stray, stray_child) = helper("s1");
        let (mut kept, kept_child) = helper("s1");
        let (mut other, _) = helper("s2");

        let keep = [(spec_path_for(dir.path(), "s1"), Some(kept_child))];
        assert_eq!(retire_helpers_blocking(&keep), 1);
        stray.wait().unwrap();
        assert_ne!(unsafe { libc::kill(stray_child as i32, 0) }, 0);
        assert!(kept.try_wait().unwrap().is_none());
        assert!(other.try_wait().unwrap().is_none());

        let all = ["s1", "s2"].map(|id| (spec_path_for(dir.path(), id), None));
        assert_eq!(retire_helpers_blocking(&all), 2);
        let _ = (kept.wait(), other.wait());
    }
}
