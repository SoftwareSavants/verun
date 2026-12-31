//! Direct LAN WebSocket server, so a phone on the same Wi-Fi or Tailscale
//! network can skip the relay. It speaks the exact same routed framing and
//! `Noise_IK_25519_ChaChaPoly_SHA256` protocol, one phone per connection.
//!
//! Anyone on the network can reach the port, so a connection is worth nothing
//! until its handshake proves the static key pinned when that phone was paired:
//! before that it gets one message, a few seconds, and one of a bounded number
//! of slots. Only the phone's device id is ever readable on the wire.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, Notify, Semaphore};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{accept_async_with_config, WebSocketStream};

use super::framing::decode_routed_frame;
use super::link::{LinkContext, LinkError, PhoneLink};
use super::runtime::stopping;
use super::subscriptions::LinkId;
use super::ws::{KEEPALIVE_PING_TEXT, KEEPALIVE_PONG_TEXT};

/// Preferred port, so the endpoints a phone cached keep working after a restart.
pub const DEFAULT_LAN_PORT: u16 = 47821;

const MAX_CONNECTIONS: usize = 32;
/// A routed frame holds at most one 64 KiB Noise message plus its header.
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
/// A phone races every endpoint it is given, so don't hand it a long list.
const MAX_ENDPOINTS: usize = 4;

#[derive(Debug, Clone, Copy)]
struct Limits {
    /// From accept to a completed Noise handshake.
    handshake: Duration,
    /// How often to probe a connection for life.
    probe: Duration,
    /// How long a connection may stay silent before it is given up on.
    silence: Duration,
    /// How long a send may block on a phone that stopped reading.
    send: Duration,
}

const LIMITS: Limits = Limits {
    handshake: Duration::from_secs(5),
    probe: Duration::from_secs(10),
    silence: Duration::from_secs(25),
    send: Duration::from_secs(10),
};

/// Addresses a phone on the same network could dial, most likely first.
pub fn lan_endpoints(port: u16) -> Vec<String> {
    let networks = sysinfo::Networks::new_with_refreshed_list();
    let addresses = networks.iter().flat_map(|(interface, data)| {
        data.ip_networks()
            .iter()
            .map(move |network| (interface.as_str(), network.addr))
    });
    rank_addresses(addresses)
        .into_iter()
        .map(|ip| format!("ws://{ip}:{port}"))
        .collect()
}

fn rank_addresses<'a>(addresses: impl IntoIterator<Item = (&'a str, IpAddr)>) -> Vec<Ipv4Addr> {
    // Bridges to VMs and containers on this machine; no phone can reach them.
    const HOST_ONLY: &[&str] = &[
        "bridge", "br-", "docker", "veth", "virbr", "vmenet", "vmnet", "vethernet",
    ];
    const TUNNEL: &[&str] = &["utun", "tun", "tap", "wg", "ppp", "ipsec"];

    let mut ranked: Vec<(u8, Ipv4Addr)> = addresses
        .into_iter()
        .filter_map(|(interface, addr)| {
            let IpAddr::V4(ip) = addr else { return None };
            let interface = interface.to_ascii_lowercase();
            let is = |prefixes: &[&str]| prefixes.iter().any(|p| interface.starts_with(p));
            if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || is(HOST_ONLY) {
                return None;
            }
            let rank = match (ip.is_private(), is(TUNNEL)) {
                (true, false) => 0,
                _ if is_tailscale(ip) => 1,
                _ => 2,
            };
            Some((rank, ip))
        })
        .collect();
    ranked.sort();
    ranked.dedup();
    ranked.truncate(MAX_ENDPOINTS);
    ranked.into_iter().map(|(_, ip)| ip).collect()
}

/// The carrier-grade NAT range (100.64.0.0/10) Tailscale assigns from.
fn is_tailscale(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..128).contains(&b)
}

type OpenByPhone = HashMap<String, Vec<(LinkId, Arc<Notify>)>>;

/// Every open connection by the device id it claims, so revoking a phone cuts
/// it off immediately.
#[derive(Clone, Default)]
struct Connections {
    inner: Arc<Mutex<OpenByPhone>>,
}

impl Connections {
    fn register(&self, phone_id: &str) -> Connection {
        let connection = Connection {
            all: self.clone(),
            phone_id: phone_id.to_string(),
            link_id: LinkId::direct(),
            closed: Arc::new(Notify::new()),
        };
        self.inner
            .lock()
            .unwrap()
            .entry(phone_id.to_string())
            .or_default()
            .push((connection.link_id, connection.closed.clone()));
        connection
    }

    fn evict(&self, phone_id: &str) {
        for (_, closed) in self.inner.lock().unwrap().remove(phone_id).unwrap_or_default() {
            closed.notify_one();
        }
    }
}

struct Connection {
    all: Connections,
    phone_id: String,
    link_id: LinkId,
    closed: Arc<Notify>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut all = self.all.inner.lock().unwrap();
        if let Some(open) = all.get_mut(&self.phone_id) {
            open.retain(|(id, _)| *id != self.link_id);
            if open.is_empty() {
                all.remove(&self.phone_id);
            }
        }
    }
}

pub struct LanListener {
    listener: TcpListener,
    port: u16,
}

impl LanListener {
    /// Bind `preferred`, or any free port when something else holds it.
    pub async fn bind(preferred: u16) -> Option<Self> {
        let listener = match TcpListener::bind(("0.0.0.0", preferred)).await {
            Ok(listener) => listener,
            Err(_) => TcpListener::bind(("0.0.0.0", 0)).await.ok()?,
        };
        let port = listener.local_addr().ok()?.port();
        Some(Self { listener, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn serve(self, ctx: LinkContext, shutdown: watch::Receiver<bool>) -> LanServer {
        self.serve_with(ctx, shutdown, LIMITS)
    }

    fn serve_with(
        self,
        ctx: LinkContext,
        mut shutdown: watch::Receiver<bool>,
        limits: Limits,
    ) -> LanServer {
        let connections = Connections::default();
        let open = connections.clone();
        let accepting = tokio::spawn(async move {
            let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = stopping(&mut shutdown) => return,
                    accepted = self.listener.accept() => accepted,
                };
                let Ok((tcp, _)) = accepted else {
                    // Out of file descriptors, most likely. Don't spin on it.
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    continue;
                };
                let (ctx, open, mut shutdown) = (ctx.clone(), open.clone(), shutdown.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        biased;
                        _ = stopping(&mut shutdown) => {}
                        _ = serve_connection(tcp, ctx, open, limits) => {}
                    }
                    drop(slot);
                });
            }
        });
        LanServer {
            connections,
            accepting,
        }
    }
}

pub struct LanServer {
    connections: Connections,
    accepting: JoinHandle<()>,
}

impl LanServer {
    /// Disconnect a phone whose pairing was just revoked.
    pub fn evict(&self, phone_id: &str) {
        self.connections.evict(phone_id);
    }

    /// Wait for the port to be free again after shutdown was signalled.
    pub async fn stopped(self) {
        let _ = tokio::time::timeout(Duration::from_secs(2), self.accepting).await;
    }
}

struct Socket {
    ws: WebSocketStream<TcpStream>,
    send_limit: Duration,
}

impl Socket {
    async fn send(&mut self, message: Message) -> Option<()> {
        tokio::time::timeout(self.send_limit, self.ws.send(message))
            .await
            .ok()?
            .ok()
    }

    async fn send_all(&mut self, packets: Vec<Vec<u8>>) -> Option<()> {
        for packet in packets {
            self.send(Message::Binary(packet)).await?;
        }
        Some(())
    }
}

async fn serve_connection(tcp: TcpStream, ctx: LinkContext, open: Connections, limits: Limits) {
    let _ = tcp.set_nodelay(true);
    let Ok(Some((mut socket, mut link, connection))) =
        tokio::time::timeout(limits.handshake, greet(tcp, ctx, open, limits)).await
    else {
        return;
    };
    let _ = converse(&mut socket, &mut link, &connection, limits).await;
    let _ = tokio::time::timeout(limits.send, socket.ws.close(None)).await;
}

/// Upgrade to a WebSocket and complete the Noise handshake, or hang up.
async fn greet(
    tcp: TcpStream,
    ctx: LinkContext,
    open: Connections,
    limits: Limits,
) -> Option<(Socket, PhoneLink, Connection)> {
    let config = WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE_BYTES),
        max_frame_size: Some(MAX_MESSAGE_BYTES),
        ..Default::default()
    };
    let mut socket = Socket {
        ws: accept_async_with_config(tcp, Some(config)).await.ok()?,
        send_limit: limits.send,
    };
    let hello = loop {
        match socket.ws.next().await?.ok()? {
            Message::Binary(raw) => break raw,
            Message::Close(_) => return None,
            _ => continue,
        }
    };
    let (phone_id, _) = decode_routed_frame(&hello).ok()?;
    // Registered under the id it claims before its key is checked, so a
    // revocation that lands mid-handshake still finds this socket to close.
    let connection = open.register(&phone_id);
    let mut link = ctx.open(connection.link_id);
    let answer = link.on_inbound(&hello).await.ok()?;
    if !link.sessions().contains(&phone_id) {
        return None;
    }
    socket.send_all(answer).await?;
    Some((socket, link, connection))
}

/// Serve a phone until either side leaves. `None` means it is time to hang up.
async fn converse(
    socket: &mut Socket,
    link: &mut PhoneLink,
    connection: &Connection,
    limits: Limits,
) -> Option<()> {
    let mut probe = tokio::time::interval(limits.probe);
    probe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    probe.tick().await;
    let mut last_heard = Instant::now();
    loop {
        tokio::select! {
            biased;
            _ = connection.closed.notified() => return None,
            message = socket.ws.next() => {
                last_heard = Instant::now();
                match message?.ok()? {
                    Message::Binary(raw) => {
                        if decode_routed_frame(&raw).ok()?.0 != connection.phone_id {
                            return None;
                        }
                        match link.on_inbound(&raw).await {
                            Ok(answer) => socket.send_all(answer).await?,
                            Err(LinkError::UnknownOrRevokedPeer(_) | LinkError::Handshake(_)) => return None,
                            Err(_) => {}
                        }
                    }
                    Message::Text(text) if text == KEEPALIVE_PING_TEXT => {
                        socket.send(Message::Text(KEEPALIVE_PONG_TEXT.into())).await?;
                    }
                    Message::Close(_) => return None,
                    _ => {}
                }
            }
            _ = probe.tick() => {
                if last_heard.elapsed() >= limits.silence {
                    return None;
                }
                socket.send(Message::Ping(Vec::new())).await?;
            }
            work = link.next_work() => {
                let sent = link.perform(&work?).await;
                socket.send_all(sent.packets).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::bridge::BridgeEvent;
    use crate::companion::framing::WireTag;
    use crate::companion::protocol::{EventKind, Frame, PhoneCommand};
    use crate::companion::testing::{self, FakePhone};
    use tokio_tungstenite::MaybeTlsStream;

    type Client = WebSocketStream<MaybeTlsStream<TcpStream>>;

    struct Desktop {
        ctx: LinkContext,
        server: LanServer,
        port: u16,
        shutdown: watch::Sender<bool>,
    }

    async fn desktop_with(limits: Limits) -> Desktop {
        let ctx = testing::desktop().await;
        let listener = LanListener::bind(0).await.unwrap();
        let port = listener.port();
        let (shutdown, stop) = watch::channel(false);
        let server = listener.serve_with(ctx.clone(), stop, limits);
        Desktop {
            ctx,
            server,
            port,
            shutdown,
        }
    }

    async fn desktop() -> Desktop {
        desktop_with(LIMITS).await
    }

    impl Desktop {
        async fn dial(&self) -> Client {
            let url = format!("ws://127.0.0.1:{}", self.port);
            tokio_tungstenite::connect_async(url).await.unwrap().0
        }

        async fn connect(&self, phone: &mut FakePhone) -> Client {
            let mut client = self.dial().await;
            client.send(Message::Binary(phone.hello())).await.unwrap();
            phone.welcome(&next_binary(&mut client).await);
            client
        }
    }

    async fn next_binary(client: &mut Client) -> Vec<u8> {
        let read = async {
            loop {
                match client.next().await.expect("connection closed").unwrap() {
                    Message::Binary(raw) => return raw,
                    Message::Close(_) => panic!("connection closed"),
                    _ => continue,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), read)
            .await
            .expect("desktop never answered")
    }

    /// Resolves once the server hangs up, ignoring anything it sends first.
    async fn hung_up(client: &mut Client) {
        let read = async {
            while let Some(Ok(message)) = client.next().await {
                if message.is_close() {
                    return;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(3), read)
            .await
            .expect("desktop kept the connection open");
    }

    #[tokio::test]
    async fn a_paired_phone_gets_rpcs_backfill_and_live_events() {
        let desktop = desktop().await;
        testing::seed_session(&desktop.ctx.deps.pool, "s1").await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let mut client = desktop.connect(&mut phone).await;

        client
            .send(Message::Binary(phone.seal(&testing::call(PhoneCommand::ListProjects))))
            .await
            .unwrap();
        match phone.open(&next_binary(&mut client).await) {
            Frame::Result { ok, data, .. } => {
                assert!(ok);
                assert_eq!(data.unwrap()[0]["id"], "p1");
            }
            other => panic!("expected Result, got {other:?}"),
        }

        client
            .send(Message::Binary(phone.seal(&testing::watch_session("s1"))))
            .await
            .unwrap();
        assert!(matches!(
            phone.open(&next_binary(&mut client).await),
            Frame::Backfill { done: true, .. }
        ));

        desktop
            .ctx
            .bridge
            .tx
            .send(BridgeEvent::SessionStatus {
                payload: serde_json::json!({ "sessionId": "s1", "status": "running" }),
            })
            .unwrap();
        assert!(matches!(
            phone.open(&next_binary(&mut client).await),
            Frame::Event { kind: EventKind::SessionStatus, .. }
        ));
    }

    #[tokio::test]
    async fn a_keepalive_ping_is_answered() {
        let desktop = desktop().await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let mut client = desktop.connect(&mut phone).await;
        client
            .send(Message::Text(KEEPALIVE_PING_TEXT.into()))
            .await
            .unwrap();
        let reply = client.next().await.unwrap().unwrap();
        assert_eq!(reply, Message::Text(KEEPALIVE_PONG_TEXT.into()));
    }

    #[tokio::test]
    async fn strangers_are_hung_up_on() {
        let desktop = desktop().await;
        FakePhone::paired("phone-1", &desktop.ctx).await;

        for mut stranger in [FakePhone::new("phone-9"), FakePhone::impostor("phone-1")] {
            let mut client = desktop.dial().await;
            client.send(Message::Binary(stranger.hello())).await.unwrap();
            hung_up(&mut client).await;
        }

        // Ciphertext without a handshake proves nothing either.
        let phone = FakePhone::new("phone-1");
        let mut client = desktop.dial().await;
        client
            .send(Message::Binary(phone.routed(WireTag::Transport, &[1, 2, 3])))
            .await
            .unwrap();
        hung_up(&mut client).await;
    }

    #[tokio::test]
    async fn a_connection_that_never_shakes_hands_is_dropped() {
        let desktop = desktop_with(Limits {
            handshake: Duration::from_millis(100),
            ..LIMITS
        })
        .await;
        let mut client = desktop.dial().await;
        hung_up(&mut client).await;
    }

    #[tokio::test]
    async fn a_phone_that_goes_silent_is_dropped_and_unsubscribed() {
        let desktop = desktop_with(Limits {
            probe: Duration::from_millis(30),
            silence: Duration::from_millis(100),
            ..LIMITS
        })
        .await;
        testing::seed_session(&desktop.ctx.deps.pool, "s1").await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let mut client = desktop.connect(&mut phone).await;
        client
            .send(Message::Binary(phone.seal(&testing::watch_session("s1"))))
            .await
            .unwrap();
        next_binary(&mut client).await;
        assert!(desktop.ctx.subs.get("phone-1").is_some());

        // Not reading the socket means probes go unanswered, like a phone that
        // was locked or walked out of range.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(desktop.ctx.subs.get("phone-1").is_none());
    }

    #[tokio::test]
    async fn one_connection_cannot_speak_for_two_phones() {
        let desktop = desktop().await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let mut other = FakePhone::paired("phone-2", &desktop.ctx).await;
        let mut client = desktop.connect(&mut phone).await;
        client.send(Message::Binary(other.hello())).await.unwrap();
        hung_up(&mut client).await;
    }

    #[tokio::test]
    async fn revoking_a_phone_disconnects_it() {
        let desktop = desktop().await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let mut client = desktop.connect(&mut phone).await;
        desktop.server.evict("phone-1");
        hung_up(&mut client).await;
    }

    #[tokio::test]
    async fn oversized_messages_are_refused() {
        let desktop = desktop().await;
        let mut client = desktop.dial().await;
        let _ = client
            .send(Message::Binary(vec![0u8; MAX_MESSAGE_BYTES + 1]))
            .await;
        hung_up(&mut client).await;
    }

    #[tokio::test]
    async fn restarting_keeps_the_port_phones_have_cached() {
        let desktop = desktop().await;
        let mut phone = FakePhone::paired("phone-1", &desktop.ctx).await;
        let _client = desktop.connect(&mut phone).await;

        desktop.shutdown.send(true).unwrap();
        desktop.server.stopped().await;
        let again = LanListener::bind(desktop.port).await.unwrap();
        assert_eq!(again.port(), desktop.port);

        // Held by something else: any free port will do.
        let fallback = LanListener::bind(desktop.port).await.unwrap();
        assert_ne!(fallback.port(), desktop.port);
    }

    #[test]
    fn addresses_are_ranked_by_how_likely_a_phone_can_reach_them() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        let ranked = rank_addresses([
            ("lo0", ip("127.0.0.1")),
            ("utun4", ip("10.8.0.2")),
            ("utun7", ip("100.101.102.103")),
            ("bridge100", ip("192.168.64.1")),
            ("en0", ip("192.168.8.4")),
            ("en0", ip("fe80::1")),
            ("en5", ip("169.254.10.1")),
            ("en0", ip("192.168.8.4")),
        ]);
        let ranked: Vec<String> = ranked.iter().map(|ip| ip.to_string()).collect();
        assert_eq!(ranked, ["192.168.8.4", "100.101.102.103", "10.8.0.2"]);
    }

    #[test]
    fn a_phone_is_never_handed_a_long_list_of_endpoints() {
        let many: Vec<(&str, IpAddr)> = (1..=9u8)
            .map(|n| ("en0", IpAddr::from([10, 0, 0, n])))
            .collect();
        assert_eq!(rank_addresses(many).len(), MAX_ENDPOINTS);
    }
}
