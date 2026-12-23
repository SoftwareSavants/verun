//! WebSocket lifecycle for the desktop companion.
//!
//! Protocol:
//! 1. Register identity (idempotent TOFU) so the relay knows our Ed25519 pk.
//! 2. `GET /ws/challenge?deviceId=...` -> `{nonce, timestamp}`
//! 3. WS upgrade `/relay?deviceId=...`
//! 4. Send a single text auth frame (signed with Ed25519 sk) -> expect `{"type":"auth_ok"}`
//! 5. Exchange **binary** routed frames (`[u32 BE peer_id_len | utf8 peer_id | u32 BE payload_len | payload]`)

use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, RwLock};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use super::identity;
use super::keys::CompanionKeys;
use super::relay::{RelayClient, WsChallenge};
use super::state::CompanionStatus;

pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    Reconnect,
    Stop(StopReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Unauthorized,
    DeviceMismatch,
    Displaced,
}

pub fn classify_close(code: u16) -> CloseAction {
    match code {
        4001 => CloseAction::Reconnect,
        4002 => CloseAction::Reconnect,
        4003 => CloseAction::Stop(StopReason::Unauthorized),
        4005 => CloseAction::Stop(StopReason::DeviceMismatch),
        4006 => CloseAction::Reconnect,
        // 4007 (replaced_by_new_session) can happen transiently on rapid sleep/wake
        // or network-switch overlaps; recover via backoff instead of stopping forever.
        4007 => CloseAction::Reconnect,
        _ => CloseAction::Reconnect,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthFrame<'a> {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub device_id: &'a str,
    pub nonce: &'a str,
    pub timestamp: i64,
    pub signature: String,
}

pub fn build_auth_frame(keys: &CompanionKeys, challenge: &WsChallenge) -> Result<String, String> {
    let nonce_bytes = B64
        .decode(challenge.nonce.as_bytes())
        .map_err(|e| format!("challenge_nonce_b64: {e}"))?;
    let msg = super::keys::build_auth_message(&nonce_bytes, challenge.timestamp, &keys.device_id);
    let sk = SigningKey::from_bytes(&keys.ed_secret);
    let sig = sk.sign(&msg).to_bytes();
    let frame = AuthFrame {
        kind: "auth",
        device_id: &keys.device_id,
        nonce: &challenge.nonce,
        timestamp: challenge.timestamp,
        signature: B64.encode(sig),
    };
    serde_json::to_string(&frame).map_err(|e| e.to_string())
}

pub struct Backoff {
    attempt: u32,
}

impl Backoff {
    pub fn new() -> Self {
        Self { attempt: 0 }
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    pub fn next_ms(&mut self) -> u64 {
        let base: u64 = match self.attempt {
            0 => 500,
            1 => 1_000,
            2 => 2_000,
            3 => 4_000,
            4 => 8_000,
            5 => 16_000,
            6 => 32_000,
            _ => 60_000,
        };
        self.attempt = self.attempt.saturating_add(1);
        let jitter_pct = (rand::random::<u32>() % 51) as i64 - 25;
        let delta = (base as i64 * jitter_pct) / 100;
        ((base as i64) + delta).max(100) as u64
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
pub enum ConnectError {
    Transport(String),
    AuthClosed(CloseAction),
    AuthTimeout,
    AuthRejected(String),
}

pub fn ws_url_for(http_base: &str, device_id: &str) -> String {
    let trimmed = http_base.trim_end_matches('/');
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("wss://", r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("ws://", r)
    } else if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        return format!(
            "{trimmed}/relay?deviceId={}",
            urlencoding::encode(device_id)
        );
    } else {
        ("ws://", trimmed)
    };
    format!(
        "{scheme}{rest}/relay?deviceId={}",
        urlencoding::encode(device_id)
    )
}

pub async fn connect_and_auth(
    ws_url: &str,
    keys: &CompanionKeys,
    challenge: &WsChallenge,
) -> Result<WsStream, ConnectError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let req = ws_url
        .into_client_request()
        .map_err(|e| ConnectError::Transport(e.to_string()))?;
    let (mut stream, _resp) = tokio::time::timeout(Duration::from_secs(10), connect_async(req))
        .await
        .map_err(|_| ConnectError::Transport("ws_connect_timeout".into()))?
        .map_err(|e| ConnectError::Transport(e.to_string()))?;

    let frame = build_auth_frame(keys, challenge).map_err(ConnectError::Transport)?;
    stream
        .send(Message::Text(frame))
        .await
        .map_err(|e| ConnectError::Transport(e.to_string()))?;

    let recv = tokio::time::timeout(Duration::from_secs(5), stream.next()).await;
    match recv {
        Err(_) => Err(ConnectError::AuthTimeout),
        Ok(None) => Err(ConnectError::Transport(
            "stream closed before auth_ok".into(),
        )),
        Ok(Some(Err(e))) => Err(ConnectError::Transport(e.to_string())),
        Ok(Some(Ok(Message::Text(t)))) => {
            let v: serde_json::Value =
                serde_json::from_str(&t).map_err(|e| ConnectError::AuthRejected(e.to_string()))?;
            if v.get("type").and_then(|s| s.as_str()) == Some("auth_ok") {
                Ok(stream)
            } else {
                Err(ConnectError::AuthRejected(t))
            }
        }
        Ok(Some(Ok(Message::Close(frame)))) => {
            let code = frame
                .as_ref()
                .map(|f| u16::from(f.code))
                .unwrap_or(1006u16);
            Err(ConnectError::AuthClosed(classify_close(code)))
        }
        Ok(Some(Ok(_))) => Err(ConnectError::AuthRejected("non-text first frame".into())),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoopExit {
    Reconnect,
    Stop(StopReason),
    Shutdown,
}

const KEEPALIVE_PING_INTERVAL: Duration = Duration::from_secs(25);
const KEEPALIVE_PONG_TIMEOUT: Duration = Duration::from_secs(10);
const KEEPALIVE_PING_TEXT: &str = r#"{"type":"ping"}"#;

/// Binary WebSocket I/O loop. All post-auth routed frames on the relay are
/// binary (`Message::Binary`). Sends periodic keepalive pings so half-open NAT
/// or post-sleep TCP sockets are detected and reconnected quickly instead of
/// wedging in a fake-"Connected" state.
pub async fn run_io_loop(
    stream: WsStream,
    outbound: &mut mpsc::Receiver<Vec<u8>>,
    inbound: &mpsc::Sender<Vec<u8>>,
    shutdown: watch::Receiver<bool>,
) -> LoopExit {
    run_io_loop_with_keepalive(
        stream,
        outbound,
        inbound,
        shutdown,
        KEEPALIVE_PING_INTERVAL,
        KEEPALIVE_PONG_TIMEOUT,
    )
    .await
}

pub async fn run_io_loop_with_keepalive(
    mut stream: WsStream,
    outbound: &mut mpsc::Receiver<Vec<u8>>,
    inbound: &mpsc::Sender<Vec<u8>>,
    mut shutdown: watch::Receiver<bool>,
    ping_interval: Duration,
    pong_timeout: Duration,
) -> LoopExit {
    let mut ticker = tokio::time::interval(ping_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // First tick fires immediately; consume it so the first ping waits one interval.
    ticker.tick().await;
    let mut awaiting_pong_since: Option<tokio::time::Instant> = None;

    loop {
        let pong_deadline = awaiting_pong_since.map(|t| t + pong_timeout);
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    let _ = stream.send(Message::Close(None)).await;
                    return LoopExit::Shutdown;
                }
            }
            _ = async {
                match pong_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let _ = stream.send(Message::Close(None)).await;
                return LoopExit::Reconnect;
            }
            _ = ticker.tick() => {
                if awaiting_pong_since.is_none() {
                    if stream
                        .send(Message::Text(KEEPALIVE_PING_TEXT.to_string()))
                        .await
                        .is_err()
                    {
                        return LoopExit::Reconnect;
                    }
                    awaiting_pong_since = Some(tokio::time::Instant::now());
                }
            }
            msg = stream.next() => {
                awaiting_pong_since = None;
                match msg {
                    None => return LoopExit::Reconnect,
                    Some(Err(_)) => return LoopExit::Reconnect,
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame
                            .as_ref()
                            .map(|f| u16::from(f.code))
                            .unwrap_or(1006u16);
                        return match classify_close(code) {
                            CloseAction::Stop(r) => LoopExit::Stop(r),
                            CloseAction::Reconnect => LoopExit::Reconnect,
                        };
                    }
                    Some(Ok(Message::Ping(p))) => {
                        if stream.send(Message::Pong(p)).await.is_err() {
                            return LoopExit::Reconnect;
                        }
                    }
                    Some(Ok(Message::Binary(bin))) => {
                        let _ = inbound.try_send(bin);
                    }
                    Some(Ok(_)) => {}
                }
            }
            send = outbound.recv() => {
                match send {
                    None => {
                        let _ = stream.send(Message::Close(None)).await;
                        return LoopExit::Shutdown;
                    }
                    Some(bytes) => {
                        if stream.send(Message::Binary(bytes)).await.is_err() {
                            return LoopExit::Reconnect;
                        }
                    }
                }
            }
        }
    }
}

pub struct WsClient {
    pub relay: Arc<RelayClient>,
    pub keys: Arc<RwLock<CompanionKeys>>,
    pub http_base: Arc<RwLock<String>>,
    pub status: Arc<RwLock<CompanionStatus>>,
    pub app: Option<tauri::AppHandle>,
}

impl WsClient {
    pub fn new(
        relay: Arc<RelayClient>,
        keys: Arc<RwLock<CompanionKeys>>,
        http_base: Arc<RwLock<String>>,
        status: Arc<RwLock<CompanionStatus>>,
    ) -> Self {
        Self {
            relay,
            keys,
            http_base,
            status,
            app: None,
        }
    }

    pub fn with_app(mut self, app: tauri::AppHandle) -> Self {
        self.app = Some(app);
        self
    }

    pub async fn run(
        &self,
        mut outbound: mpsc::Receiver<Vec<u8>>,
        inbound: mpsc::Sender<Vec<u8>>,
        shutdown: watch::Receiver<bool>,
    ) {
        let mut backoff = Backoff::new();
        let mut registered = false;
        loop {
            if *shutdown.borrow() {
                self.set_connected(false).await;
                return;
            }

            let keys_snapshot = self.keys.read().await.clone();

            // Ensure desktop identity is registered with the relay (idempotent).
            if !registered && identity::register(&self.relay, &keys_snapshot, None).await.is_ok() {
                registered = true;
            }

            let challenge = match self.relay.ws_challenge().await {
                Ok(c) => c,
                Err(_) => {
                    self.set_connected(false).await;
                    if !sleep_or_shutdown(backoff.next_ms(), shutdown.clone()).await {
                        return;
                    }
                    continue;
                }
            };

            let url = {
                let base = self.http_base.read().await.clone();
                ws_url_for(&base, &keys_snapshot.device_id)
            };

            let stream = match connect_and_auth(&url, &keys_snapshot, &challenge).await {
                Ok(s) => s,
                Err(ConnectError::AuthClosed(CloseAction::Stop(_))) => {
                    self.set_connected(false).await;
                    return;
                }
                Err(_) => {
                    self.set_connected(false).await;
                    if !sleep_or_shutdown(backoff.next_ms(), shutdown.clone()).await {
                        return;
                    }
                    continue;
                }
            };

            backoff.reset();
            self.set_connected(true).await;

            let exit = run_io_loop(stream, &mut outbound, &inbound, shutdown.clone()).await;
            self.set_connected(false).await;
            match exit {
                LoopExit::Stop(_) | LoopExit::Shutdown => return,
                LoopExit::Reconnect => {
                    if !sleep_or_shutdown(backoff.next_ms(), shutdown.clone()).await {
                        return;
                    }
                }
            }
        }
    }

    async fn set_connected(&self, v: bool) {
        let changed = {
            let mut s = self.status.write().await;
            let was = s.connected;
            s.connected = v;
            was != v
        };
        if changed {
            if let Some(app) = &self.app {
                super::events::emit(app).await;
            }
        }
    }
}

async fn sleep_or_shutdown(ms: u64, mut shutdown: watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = tokio::time::sleep(Duration::from_millis(ms)) => true,
        changed = shutdown.changed() => {
            !(changed.is_err() || *shutdown.borrow())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn fresh_keys() -> CompanionKeys {
        let sk = SigningKey::generate(&mut rand::rngs::OsRng);
        let pk: ed25519_dalek::VerifyingKey = (&sk).into();
        CompanionKeys {
            device_id: "00000000-0000-0000-0000-000000000123".into(),
            x_secret: [0u8; 32],
            x_public: [0u8; 32],
            ed_secret: sk.to_bytes(),
            ed_public: pk.to_bytes(),
        }
    }

    #[tokio::test]
    async fn run_io_loop_forwards_binary_frames_both_directions() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(tcp).await.unwrap();
            let _auth = ws.next().await;
            ws.send(Message::Text(r#"{"type":"auth_ok"}"#.into())).await.unwrap();
            ws.send(Message::Binary(vec![0xaa, 0xbb])).await.unwrap();
            let got = ws.next().await.unwrap().unwrap();
            match got {
                Message::Binary(b) => assert_eq!(b, vec![0xcc, 0xdd]),
                other => panic!("expected binary, got {other:?}"),
            }
        });

        let keys = fresh_keys();
        let challenge = WsChallenge {
            nonce: B64.encode([7u8; 32]),
            timestamp: 1_700_000_000_000,
        };
        let url = ws_url_for(&format!("ws://{addr}"), &keys.device_id);
        let stream = connect_and_auth(&url, &keys, &challenge).await.unwrap();

        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(4);
        let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(4);
        let (sd_tx, sd_rx) = watch::channel(false);

        let loop_handle = tokio::spawn(async move {
            run_io_loop(stream, &mut out_rx, &in_tx, sd_rx).await
        });

        let received = in_rx.recv().await.unwrap();
        assert_eq!(received, vec![0xaa, 0xbb]);
        out_tx.send(vec![0xcc, 0xdd]).await.unwrap();
        server.await.unwrap();

        sd_tx.send(true).unwrap();
        let _ = loop_handle.await.unwrap();
    }

    #[test]
    fn classify_close_reconnects_after_4007_replaced_session() {
        assert_eq!(classify_close(4007), CloseAction::Reconnect);
        assert_eq!(classify_close(4003), CloseAction::Stop(StopReason::Unauthorized));
        assert_eq!(classify_close(4005), CloseAction::Stop(StopReason::DeviceMismatch));
    }

    #[tokio::test]
    async fn run_io_loop_reconnects_when_keepalive_ping_gets_no_pong() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Server accepts auth_ok then silently black-holes all traffic (simulating half-open NAT).
        let _server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(tcp).await.unwrap();
            let _auth = ws.next().await;
            ws.send(Message::Text(r#"{"type":"auth_ok"}"#.into())).await.unwrap();
            // Hold socket open without replying to pings.
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let keys = fresh_keys();
        let challenge = WsChallenge {
            nonce: B64.encode([9u8; 32]),
            timestamp: 1_700_000_000_000,
        };
        let url = ws_url_for(&format!("ws://{addr}"), &keys.device_id);
        let stream = connect_and_auth(&url, &keys, &challenge).await.unwrap();

        let (_out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(4);
        let (in_tx, _in_rx) = mpsc::channel::<Vec<u8>>(4);
        let (_sd_tx, sd_rx) = watch::channel(false);

        let exit = tokio::time::timeout(
            Duration::from_secs(2),
            run_io_loop_with_keepalive(
                stream,
                &mut out_rx,
                &in_tx,
                sd_rx,
                Duration::from_millis(60),
                Duration::from_millis(120),
            ),
        )
        .await
        .expect("keepalive must detect zombie socket quickly");
        assert_eq!(exit, LoopExit::Reconnect);
    }
}
