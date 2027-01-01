//! One phone-facing link: everything that happens between a transport that
//! moves routed binary frames and the desktop's own state. That is Noise_IK
//! handshakes, RPC dispatch, subscriptions with their backfill, and live event
//! fanout.
//!
//! The relay socket and each direct LAN connection drive their own
//! [`PhoneLink`] and differ only in how bytes arrive and leave. All encryption
//! for a link happens on the task that owns it, in the order frames are sent,
//! because Noise nonces are strictly sequential.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use tauri::AppHandle;
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use tokio::time::{Interval, MissedTickBehavior};

use crate::db::DbWrite;

use super::bridge::{event_session_id, fanout_event, Bridge, BridgeEvent, OutputBatcher};
use super::dispatch::{backfill_chunks_for_session, dispatch_call, BridgeDeps};
use super::framing::{
    decode_routed_frame, decode_session_payload, encode_routed_frame, encode_session_payload,
    WireTag,
};
use super::keys::CompanionKeys;
use super::lan::lan_endpoints;
use super::paired;
use super::protocol::{DesktopHello, Frame, PhoneCommand};
use super::sessions::PhoneSessions;
use super::subscriptions::{LinkId, Scope, SubscriptionMap};

/// How long streamed output is collected before it is sent as one frame.
const OUTPUT_FLUSH_INTERVAL: Duration = Duration::from_millis(60);
/// Finished RPCs and backfills waiting for their turn to be encrypted.
const FINISHED_WORK_CAPACITY: usize = 256;

#[derive(Debug, PartialEq, Eq)]
pub enum LinkError {
    Framing(String),
    UnknownOrRevokedPeer(String),
    Handshake(String),
    FrameParse(String),
    UnsupportedInbound(&'static str),
}

/// What every link of one companion runtime shares.
#[derive(Clone)]
pub struct LinkContext {
    /// `None` only in tests, where commands that need the app are refused.
    pub app: Option<AppHandle>,
    pub deps: BridgeDeps,
    pub keys: Arc<RwLock<CompanionKeys>>,
    pub bridge: Bridge,
    pub subs: Arc<SubscriptionMap>,
    /// Where phones on this network can connect directly, if they can.
    pub lan_port: Option<u16>,
}

impl LinkContext {
    pub fn open(&self, id: LinkId) -> PhoneLink {
        let mut flush_tick = tokio::time::interval(OUTPUT_FLUSH_INTERVAL);
        flush_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let (finished_tx, finished_rx) = mpsc::channel(FINISHED_WORK_CAPACITY);
        PhoneLink {
            id,
            events: self.bridge.subscribe(),
            backlog: VecDeque::new(),
            ctx: self.clone(),
            sessions: PhoneSessions::new(),
            batcher: OutputBatcher::default(),
            flush_tick,
            finished_tx,
            finished_rx,
        }
    }

    async fn hello(&self) -> DesktopHello {
        let lan = match self.lan_port {
            Some(port) => tokio::task::spawn_blocking(move || lan_endpoints(port))
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        };
        DesktopHello {
            v: 1,
            caps: vec![PhoneCommand::Bootstrap],
            lan,
        }
    }
}

/// Something a link owes its phones, produced by [`PhoneLink::next_work`].
#[derive(Debug)]
pub enum LinkWork {
    FlushOutput,
    /// Point a phone's live updates at something else, or stop them.
    Watch {
        phone_id: String,
        scope: Option<Scope>,
    },
    Event(BridgeEvent),
    Result {
        phone_id: String,
        frame: Frame,
    },
    Backfill {
        phone_id: String,
        session_id: String,
        frames: Vec<Frame>,
    },
}

/// Routed frames to put on the wire in order, and the phones they were for.
#[derive(Debug, Default)]
pub struct Outgoing {
    pub packets: Vec<Vec<u8>>,
    pub delivered_to: HashSet<String>,
}

impl Outgoing {
    fn append(&mut self, mut other: Outgoing) {
        self.packets.append(&mut other.packets);
        self.delivered_to.extend(other.delivered_to);
    }
}

pub struct PhoneLink {
    id: LinkId,
    ctx: LinkContext,
    sessions: PhoneSessions,
    events: broadcast::Receiver<BridgeEvent>,
    /// Comes before anything still in `events`.
    backlog: VecDeque<LinkWork>,
    batcher: OutputBatcher,
    flush_tick: Interval,
    finished_tx: mpsc::Sender<LinkWork>,
    finished_rx: mpsc::Receiver<LinkWork>,
}

impl Drop for PhoneLink {
    fn drop(&mut self) {
        self.ctx.subs.clear_link(self.id);
    }
}

impl PhoneLink {
    /// Handle to this link's Noise sessions, for revocation.
    pub fn sessions(&self) -> PhoneSessions {
        self.sessions.clone()
    }

    pub fn context(&self) -> &LinkContext {
        &self.ctx
    }

    /// Wait for the next thing this link owes a phone, or `None` once the app
    /// is shutting down. Cancel-safe: nothing is lost if it is dropped before
    /// it returns, so it can sit in a `select!` next to a socket read.
    pub async fn next_work(&mut self) -> Option<LinkWork> {
        if let Some(work) = self.backlog.pop_front() {
            return Some(work);
        }
        loop {
            tokio::select! {
                biased;
                _ = self.flush_tick.tick(), if self.batcher.has_ready() => {
                    return Some(LinkWork::FlushOutput);
                }
                Some(work) = self.finished_rx.recv() => return Some(work),
                event = self.events.recv() => match event {
                    Ok(event) => return Some(LinkWork::Event(event)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                },
            }
        }
    }

    pub async fn perform(&mut self, work: &LinkWork) -> Outgoing {
        match work {
            LinkWork::FlushOutput => {
                let mut out = Outgoing::default();
                for (session_id, batches) in self.batcher.take_ready() {
                    out.append(self.send_output(&session_id, batches).await);
                }
                out
            }
            LinkWork::Watch { phone_id, scope } => self.watch(phone_id, scope.as_ref()).await,
            LinkWork::Result { phone_id, frame } => {
                self.send_frames(phone_id, std::slice::from_ref(frame)).await
            }
            LinkWork::Backfill {
                phone_id,
                session_id,
                frames,
            } => {
                let out = self.send_frames(phone_id, frames).await;
                self.batcher.release(session_id);
                out
            }
            LinkWork::Event(event) => self.send_event(event).await,
        }
    }

    async fn watch(&mut self, phone_id: &str, scope: Option<&Scope>) -> Outgoing {
        let Some(scope) = scope else {
            self.ctx.subs.clear_on(self.id, phone_id);
            return Outgoing::default();
        };
        let mut out = Outgoing::default();
        if let Scope::Session(session_id) = scope {
            // What is queued predates this subscription, so it belongs to
            // whoever was already watching. What comes next has to wait for
            // the backfill.
            out = self.flush_output(session_id).await;
            self.batcher.hold(session_id);
        }
        self.ctx.subs.set(self.id, phone_id, scope.clone());
        out
    }

    /// Load what a session has shown so far. It ends exactly where the events
    /// that follow the backlog begin, so the phone sees everything once.
    fn load_backfill(&mut self, phone_id: String, session_id: String) {
        let deps = &self.ctx.deps;
        let (unsaved, last_line) = deps.live.snapshot(&session_id, || {
            loop {
                match self.events.try_recv() {
                    Ok(event) => self.backlog.push_back(LinkWork::Event(event)),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => {}
                    Err(_) => break,
                }
            }
            let (reply, last_line) = oneshot::channel();
            let mark = DbWrite::LastOutputLine {
                session_id: session_id.clone(),
                reply,
            };
            deps.db_tx.try_send(mark).ok().map(|()| last_line)
        });
        let pool = deps.pool.clone();
        let finished = self.finished_tx.clone();
        tokio::spawn(async move {
            let last_line = match last_line {
                Some(answer) => answer.await.ok(),
                None => None,
            };
            let frames = backfill_chunks_for_session(&pool, &session_id, last_line, unsaved)
                .await
                .unwrap_or_default();
            let backfill = LinkWork::Backfill {
                phone_id,
                session_id,
                frames,
            };
            let _ = finished.send(backfill).await;
        });
    }

    async fn send_event(&mut self, event: &BridgeEvent) -> Outgoing {
        if let BridgeEvent::SessionOutput { session_id, payload } = event {
            if !self.ctx.subs.may_want_output(self.id, session_id) {
                return Outgoing::default();
            }
            let items = payload.get("items").and_then(|v| v.as_array());
            if self.batcher.push(session_id, items.map_or(&[], |v| v)) {
                return self.flush_output(session_id).await;
            }
            return Outgoing::default();
        }
        // Status, approval and abort transitions must not overtake the output
        // that led up to them.
        let mut out = match event_session_id(event) {
            Some(session_id) => self.flush_output(session_id).await,
            None => Outgoing::default(),
        };
        out.append(self.fan_out(event).await);
        out
    }

    async fn flush_output(&mut self, session_id: &str) -> Outgoing {
        let batches = self.batcher.take(session_id);
        self.send_output(session_id, batches).await
    }

    async fn send_output(
        &self,
        session_id: &str,
        batches: Vec<Vec<serde_json::Value>>,
    ) -> Outgoing {
        let mut out = Outgoing::default();
        for items in batches {
            let event = BridgeEvent::SessionOutput {
                session_id: session_id.to_string(),
                payload: serde_json::json!({ "sessionId": session_id, "items": items }),
            };
            out.append(self.fan_out(&event).await);
        }
        out
    }

    async fn send_frames(&self, phone_id: &str, frames: &[Frame]) -> Outgoing {
        let mut out = Outgoing::default();
        for frame in frames {
            if let Some(packet) = self.seal(phone_id, frame).await {
                out.packets.push(packet);
            }
        }
        out
    }

    async fn fan_out(&self, event: &BridgeEvent) -> Outgoing {
        let mut out = Outgoing::default();
        let targets = fanout_event(event, self.id, &self.ctx.subs, &self.ctx.deps.pool).await;
        for (phone_id, frame) in targets {
            if let Some(packet) = self.seal(&phone_id, &frame).await {
                out.packets.push(packet);
                out.delivered_to.insert(phone_id);
            }
        }
        out
    }

    /// Process one inbound routed frame and return the frames to answer with:
    /// - `HandshakeMsg1`: verify the sender is an active paired phone holding
    ///   its pinned static key, install the session, answer `HandshakeMsg2`.
    /// - `Transport`: decrypt and act on the `Frame`. RPCs and backfills run on
    ///   their own tasks and surface later through [`Self::next_work`], so a
    ///   slow one never stalls the link. Without a usable session (e.g. the
    ///   desktop restarted) a paired phone is told to handshake again.
    pub async fn on_inbound(&mut self, raw: &[u8]) -> Result<Vec<Vec<u8>>, LinkError> {
        let (phone_id, payload) = decode_routed_frame(raw).map_err(LinkError::Framing)?;
        let (tag, body) = decode_session_payload(payload).map_err(LinkError::Framing)?;
        match tag {
            WireTag::HandshakeMsg1 => self.accept_handshake(&phone_id, body).await,
            WireTag::Transport => {
                let Ok(plain) = self.sessions.decrypt(&phone_id, body).await else {
                    return self.ask_for_handshake(&phone_id).await;
                };
                let frame = serde_json::from_slice(&plain)
                    .map_err(|e| LinkError::FrameParse(e.to_string()))?;
                self.on_frame(phone_id, frame).await
            }
            WireTag::HandshakeMsg2 | WireTag::SessionReset => {
                Err(LinkError::UnsupportedInbound("responder_only"))
            }
        }
    }

    async fn accept_handshake(
        &self,
        phone_id: &str,
        msg1: &[u8],
    ) -> Result<Vec<Vec<u8>>, LinkError> {
        let pinned_pk = self.pinned_key(phone_id).await?;
        let x_secret = self.ctx.keys.read().await.x_secret;
        let hello = serde_json::to_vec(&self.ctx.hello().await).unwrap_or_default();
        let msg2 = self
            .sessions
            .accept_handshake(phone_id, &x_secret, &pinned_pk, msg1, &hello)
            .map_err(LinkError::Handshake)?;
        // Revoking cuts off the sessions it finds, and this one was not there
        // yet if that happened just now.
        if let Err(revoked) = self.pinned_key(phone_id).await {
            self.sessions.remove(phone_id);
            return Err(revoked);
        }
        let (pool, id) = (self.ctx.deps.pool.clone(), phone_id.to_string());
        tokio::spawn(async move {
            let _ = paired::touch_last_seen(&pool, &id, crate::task::epoch_ms()).await;
        });
        Ok(vec![routed(phone_id, WireTag::HandshakeMsg2, &msg2)])
    }

    /// The Noise session is missing, or its nonces went out of step (e.g. a
    /// frame was dropped across a network blip). Start over instead of
    /// silently swallowing every RPC that follows.
    async fn ask_for_handshake(&self, phone_id: &str) -> Result<Vec<Vec<u8>>, LinkError> {
        self.sessions.remove(phone_id);
        self.pinned_key(phone_id).await?;
        Ok(vec![routed(phone_id, WireTag::SessionReset, &[])])
    }

    async fn pinned_key(&self, phone_id: &str) -> Result<[u8; 32], LinkError> {
        paired::fetch_static_pk(&self.ctx.deps.pool, phone_id)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| LinkError::UnknownOrRevokedPeer(phone_id.to_string()))
    }

    async fn on_frame(
        &mut self,
        phone_id: String,
        frame: Frame,
    ) -> Result<Vec<Vec<u8>>, LinkError> {
        match frame {
            Frame::Subscribe {
                kind,
                task_id,
                session_id,
            } => {
                let scope = SubscriptionMap::from_subscribe(kind, task_id, session_id)
                    .map_err(|e| LinkError::FrameParse(e.to_string()))?;
                if let Scope::Session(session_id) = &scope {
                    self.load_backfill(phone_id.clone(), session_id.clone());
                }
                self.backlog.push_back(LinkWork::Watch {
                    phone_id,
                    scope: Some(scope),
                });
            }
            Frame::Unsubscribe => self.backlog.push_back(LinkWork::Watch {
                phone_id,
                scope: None,
            }),
            Frame::Call {
                call_id,
                command,
                args,
            } => {
                let ctx = self.ctx.clone();
                let finished = self.finished_tx.clone();
                tokio::spawn(async move {
                    let outcome = dispatch_call(ctx.app.as_ref(), &ctx.deps, command, args).await;
                    let frame = result_frame(call_id, outcome);
                    let _ = finished.send(LinkWork::Result { phone_id, frame }).await;
                });
            }
            Frame::PushTokenUpdate { token, platform: _ } => {
                let pool = self.ctx.deps.pool.clone();
                tokio::spawn(async move {
                    let _ = paired::set_push_token(&pool, &phone_id, Some(&token)).await;
                });
            }
            Frame::Event { .. } => return Err(LinkError::UnsupportedInbound("event")),
            Frame::Result { .. } => return Err(LinkError::UnsupportedInbound("result")),
            Frame::Backfill { .. } => return Err(LinkError::UnsupportedInbound("backfill")),
        }
        Ok(Vec::new())
    }

    async fn seal(&self, phone_id: &str, frame: &Frame) -> Option<Vec<u8>> {
        let plain = serde_json::to_vec(frame).ok()?;
        if let Ok(ct) = self.sessions.encrypt(phone_id, &plain).await {
            return Some(routed(phone_id, WireTag::Transport, &ct));
        }
        // Never let an oversized Frame::Result silently vanish and hang the
        // mobile RPC for 15 seconds: answer with a compact error instead.
        let Frame::Result { call_id, .. } = frame else {
            return None;
        };
        let too_large = result_frame(call_id.clone(), Err("response_too_large".to_string()));
        let plain = serde_json::to_vec(&too_large).ok()?;
        let ct = self.sessions.encrypt(phone_id, &plain).await.ok()?;
        Some(routed(phone_id, WireTag::Transport, &ct))
    }
}

fn routed(phone_id: &str, tag: WireTag, body: &[u8]) -> Vec<u8> {
    encode_routed_frame(phone_id, &encode_session_payload(tag, body))
}

fn result_frame(call_id: String, outcome: Result<serde_json::Value, String>) -> Frame {
    let (ok, data, error) = match outcome {
        Ok(data) => (true, Some(data), None),
        Err(error) => (false, None, Some(error)),
    };
    Frame::Result {
        call_id,
        ok,
        data,
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::testing::{self, FakePhone};
    use serde_json::{json, Value};

    async fn connected(desktop: &LinkContext, id: LinkId) -> (PhoneLink, FakePhone) {
        let mut link = desktop.open(id);
        let mut phone = FakePhone::paired("phone-1", desktop).await;
        let answer = link.on_inbound(&phone.hello()).await.unwrap();
        phone.welcome(&answer[0]);
        (link, phone)
    }

    /// Hand the link a frame and collect what it sends until `done` says so.
    async fn exchange(
        link: &mut PhoneLink,
        phone: &mut FakePhone,
        frame: &Frame,
        done: impl Fn(&Frame) -> bool,
    ) -> Vec<Frame> {
        let raw = phone.seal(frame);
        assert!(link.on_inbound(&raw).await.unwrap().is_empty());
        receive(link, phone, done).await
    }

    async fn receive(
        link: &mut PhoneLink,
        phone: &mut FakePhone,
        done: impl Fn(&Frame) -> bool,
    ) -> Vec<Frame> {
        let mut frames = Vec::new();
        let collect = async {
            while !frames.last().is_some_and(&done) {
                let work = link.next_work().await.expect("link closed");
                for packet in link.perform(&work).await.packets {
                    frames.push(phone.open(&packet));
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), collect)
            .await
            .expect("the phone never got what it was waiting for");
        frames
    }

    fn is_backfill(frame: &Frame) -> bool {
        matches!(frame, Frame::Backfill { done: true, .. })
    }

    fn output(session_id: &str, items: Vec<Value>) -> BridgeEvent {
        BridgeEvent::SessionOutput {
            session_id: session_id.into(),
            payload: json!({ "sessionId": session_id, "items": items }),
        }
    }

    fn status(session_id: &str, status: &str) -> BridgeEvent {
        BridgeEvent::SessionStatus {
            payload: json!({ "sessionId": session_id, "status": status }),
        }
    }

    /// The text of every output item in `frames`, in order.
    fn texts(frames: &[Frame]) -> Vec<String> {
        frames
            .iter()
            .filter_map(|frame| match frame {
                Frame::Event { payload, .. } => payload["items"].as_array().cloned(),
                _ => None,
            })
            .flatten()
            .map(|item| item["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    fn is_status(frame: &Frame) -> bool {
        matches!(
            frame,
            Frame::Event { kind: super::super::protocol::EventKind::SessionStatus, .. }
        )
    }

    #[tokio::test]
    async fn a_phone_shakes_hands_and_calls_an_rpc() {
        let desktop = testing::desktop().await;
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;
        let call = testing::call(PhoneCommand::ListProjects);
        let frames = exchange(&mut link, &mut phone, &call, |_| true).await;
        match &frames[0] {
            Frame::Result { call_id, ok, data, .. } => {
                assert_eq!(call_id, "c1");
                assert!(ok);
                assert_eq!(data, &Some(json!([])));
            }
            other => panic!("expected Result, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_phone_the_desktop_lost_track_of_is_told_to_shake_hands_again() {
        let desktop = testing::desktop().await;
        let mut link = desktop.open(LinkId::RELAY);
        let phone = FakePhone::paired("phone-1", &desktop).await;
        let answer = link
            .on_inbound(&phone.routed(WireTag::Transport, &[1, 2, 3]))
            .await
            .unwrap();
        assert_eq!(phone.unwrap_routed(&answer[0]), (WireTag::SessionReset, vec![]));
    }

    #[tokio::test]
    async fn a_desynced_session_is_dropped_and_restarted() {
        let desktop = testing::desktop().await;
        let (mut link, phone) = connected(&desktop, LinkId::RELAY).await;
        let answer = link
            .on_inbound(&phone.routed(WireTag::Transport, &[0xde; 32]))
            .await
            .unwrap();
        assert_eq!(phone.unwrap_routed(&answer[0]), (WireTag::SessionReset, vec![]));
        assert!(!link.sessions().contains("phone-1"));
    }

    #[tokio::test]
    async fn a_revoked_phone_cannot_shake_hands() {
        let desktop = testing::desktop().await;
        let mut link = desktop.open(LinkId::RELAY);
        let mut phone = FakePhone::paired("phone-1", &desktop).await;
        paired::revoke(&desktop.deps.pool, "phone-1", 5).await.unwrap();
        assert_eq!(
            link.on_inbound(&phone.hello()).await,
            Err(LinkError::UnknownOrRevokedPeer("phone-1".into()))
        );
    }

    #[tokio::test]
    async fn a_phone_revoked_while_it_shakes_hands_is_not_let_in() {
        let desktop = testing::desktop().await;
        let mut link = desktop.open(LinkId::RELAY);
        let mut phone = FakePhone::paired("phone-1", &desktop).await;
        // There is one database connection and it is handed out in turn, so the
        // revocation lands between the handshake's first lookup and its next.
        let hello = phone.hello();
        let (answer, revoked) = tokio::join!(
            link.on_inbound(&hello),
            paired::revoke(&desktop.deps.pool, "phone-1", 5),
        );
        revoked.unwrap();
        assert_eq!(answer, Err(LinkError::UnknownOrRevokedPeer("phone-1".into())));
        assert!(!link.sessions().contains("phone-1"));
    }

    #[tokio::test]
    async fn the_handshake_says_what_the_desktop_can_do_and_where_it_is() {
        let mut desktop = testing::desktop().await;
        let mut phone = FakePhone::paired("phone-1", &desktop).await;
        for lan_port in [Some(47821), None] {
            desktop.lan_port = lan_port;
            let answer = desktop.open(LinkId::RELAY).on_inbound(&phone.hello()).await.unwrap();
            let hello: Value = serde_json::from_slice(&phone.welcome(&answer[0])).unwrap();
            assert_eq!(hello["v"], 1);
            assert_eq!(hello["caps"], json!(["bootstrap"]));
            let expected = lan_port.map(lan_endpoints).unwrap_or_default();
            assert_eq!(hello["lan"], json!(expected));
        }
    }

    #[tokio::test]
    async fn a_huge_approval_reaches_the_phone_the_moment_it_is_raised() {
        let desktop = testing::desktop().await;
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;
        let watch = phone.seal(&testing::watch_dashboard());
        assert!(link.on_inbound(&watch).await.unwrap().is_empty());

        let payload = json!({
            "requestId": "r1",
            "sessionId": "s1",
            "toolName": "Write",
            "toolInput": { "file_path": "/tmp/a.rs", "content": "x".repeat(200_000) },
        });
        desktop.bridge.tx.send(BridgeEvent::ToolApprovalRequest { payload }).unwrap();
        let frames = receive(&mut link, &mut phone, |_| true).await;
        let Frame::Event { payload, .. } = &frames[0] else {
            panic!("expected an event, got {:?}", frames[0]);
        };
        assert_eq!(payload["requestId"], "r1");
        assert_eq!(payload["toolInput"]["file_path"], "/tmp/a.rs");
    }

    #[tokio::test]
    async fn output_is_batched_but_never_overtaken_by_a_status_change() {
        let desktop = testing::desktop().await;
        testing::seed_session(&desktop.deps.pool, "s1").await;
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;
        let watch = testing::watch_session("s1");
        exchange(&mut link, &mut phone, &watch, is_backfill).await;

        let live = &desktop.bridge.tx;
        live.send(output("s1", vec![json!({ "kind": "text", "text": "Hel" })])).unwrap();
        live.send(output("s1", vec![json!({ "kind": "text", "text": "lo" })])).unwrap();
        live.send(status("s1", "idle")).unwrap();

        let frames = receive(&mut link, &mut phone, is_status).await;
        assert_eq!(texts(&frames).concat(), "Hello");
    }

    #[tokio::test]
    async fn a_burst_of_large_output_reaches_the_phone_in_full() {
        let desktop = testing::desktop().await;
        testing::seed_session(&desktop.deps.pool, "s1").await;
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;
        let watch = testing::watch_session("s1");
        exchange(&mut link, &mut phone, &watch, is_backfill).await;

        // Each fits a Noise message on its own; together they never would.
        let sent: Vec<String> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|c| c.repeat(30_000))
            .collect();
        for text in &sent {
            let item = json!({ "kind": "text", "text": text });
            desktop.bridge.tx.send(output("s1", vec![item])).unwrap();
        }
        desktop.bridge.tx.send(status("s1", "idle")).unwrap();

        let got = texts(&receive(&mut link, &mut phone, is_status).await).concat();
        assert!(got == sent.concat(), "got {} of 150000 bytes", got.len());
    }

    #[tokio::test]
    async fn output_that_lands_while_a_session_is_opening_follows_the_backfill() {
        let desktop = testing::desktop().await;
        testing::seed_session(&desktop.deps.pool, "s1").await;
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;

        // Hold the only database connection so the backfill can't finish yet.
        let busy = desktop.deps.pool.acquire().await.unwrap();
        let opened = link.on_inbound(&phone.seal(&testing::watch_session("s1"))).await;
        assert!(opened.unwrap().is_empty());
        let item = json!({ "kind": "text", "text": "live" });
        desktop.bridge.tx.send(output("s1", vec![item])).unwrap();
        // Long enough for a flush to come due while the backfill is pending.
        for _ in 0..2 {
            if let Ok(work) = tokio::time::timeout(OUTPUT_FLUSH_INTERVAL * 2, link.next_work()).await {
                let work = work.unwrap();
                assert!(
                    link.perform(&work).await.packets.is_empty(),
                    "sent before the backfill that replaces everything on screen"
                );
            }
        }
        drop(busy);

        let frames = receive(&mut link, &mut phone, |f| !is_backfill(f)).await;
        assert!(is_backfill(&frames[0]));
        assert_eq!(texts(&frames), ["live"]);
    }

    /// Everything a phone that opens `session_id` has on screen in the end.
    fn on_screen(frames: &[Frame]) -> String {
        let mut screen = String::new();
        for frame in frames {
            let items = match frame {
                Frame::Backfill { items, chunk_index, .. } => {
                    if chunk_index.unwrap_or(0) == 0 {
                        screen.clear();
                    }
                    items
                }
                Frame::Event { payload, .. } => &payload["items"],
                _ => continue,
            };
            for item in items.as_array().into_iter().flatten() {
                screen.push_str(item["text"].as_str().unwrap_or_default());
            }
        }
        screen
    }

    #[tokio::test]
    async fn a_session_opened_mid_reply_shows_every_word_once() {
        let desktop = testing::desktop().await;
        testing::seed_session(&desktop.deps.pool, "s1").await;
        let mut writer = desktop.deps.live.writer("s1");
        let bridge = desktop.bridge.tx.clone();
        let mut say = |text: &str, save: bool| {
            let item = crate::stream::OutputItem::Text { text: text.into() };
            writer.emit(vec![item], |items| {
                let items = items.iter().map(|i| serde_json::to_value(i).unwrap()).collect();
                let _ = bridge.send(output("s1", items));
            });
            if save {
                writer.save(|items| {
                    let line = json!({ "type": "verun_items", "items": items }).to_string();
                    let write = crate::db::DbWrite::InsertOutputLines {
                        session_id: "s1".into(),
                        lines: vec![(line, 1)],
                    };
                    assert!(desktop.deps.db_tx.try_send(write).is_ok());
                });
            }
        };
        let (mut link, mut phone) = connected(&desktop, LinkId::RELAY).await;
        say("a", true);
        say("b", false);

        // The link has not got round to any of this when the phone opens it,
        // and the rest is saved before the backfill is read.
        let watch = phone.seal(&testing::watch_session("s1"));
        assert!(link.on_inbound(&watch).await.unwrap().is_empty());
        say("c", false);
        say("d", true);
        say("e", false);
        desktop.bridge.tx.send(status("s1", "idle")).unwrap();
        let frames = receive(&mut link, &mut phone, |f| {
            matches!(f, Frame::Event { payload, .. } if payload["items"][0]["text"] == "c")
        })
        .await;
        assert_eq!(on_screen(&frames), "abcde");
    }

    #[tokio::test]
    async fn moving_to_another_link_stops_the_old_ones_copy() {
        let desktop = testing::desktop().await;
        testing::seed_session(&desktop.deps.pool, "s1").await;
        let (mut relay, mut on_relay) = connected(&desktop, LinkId::RELAY).await;
        let watch = testing::watch_session("s1");
        exchange(&mut relay, &mut on_relay, &watch, is_backfill).await;

        let mut lan = desktop.open(LinkId::direct());
        let mut on_lan = FakePhone::new("phone-1");
        let answer = lan.on_inbound(&on_lan.hello()).await.unwrap();
        on_lan.welcome(&answer[0]);
        exchange(&mut lan, &mut on_lan, &watch, is_backfill).await;

        let event = status("s1", "running");
        desktop.bridge.tx.send(event.clone()).unwrap();
        receive(&mut lan, &mut on_lan, is_status).await;
        let stale = relay.perform(&LinkWork::Event(event)).await;
        assert!(stale.packets.is_empty());
        assert!(stale.delivered_to.is_empty());
    }
}
