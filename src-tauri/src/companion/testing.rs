//! Test doubles for the companion: an in-memory desktop and a phone that
//! speaks the real wire protocol, so tests exercise the same bytes a device
//! would send.

use std::sync::Arc;

use snow::{Builder, HandshakeState, TransportState};
use sqlx::sqlite::{SqlitePool, SqlitePoolOptions};
use tokio::sync::RwLock;
use x25519_dalek::{PublicKey as XPublic, StaticSecret as XSecret};

use super::bridge::Bridge;
use super::dispatch::BridgeDeps;
use super::framing::{
    decode_routed_frame, decode_session_payload, encode_routed_frame, encode_session_payload,
    WireTag, SESSION_PROLOGUE,
};
use super::keys::CompanionKeys;
use super::link::LinkContext;
use super::paired;
use super::protocol::{Frame, PhoneCommand, SubscribeKind};
use super::sessions::NOISE_PARAMS;
use super::subscriptions::SubscriptionMap;

const DESKTOP_SECRET: [u8; 32] = [4u8; 32];

/// One connection, so tasks running side by side see the same in-memory
/// database instead of each opening an empty one of its own.
pub async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    for m in crate::db::migrations() {
        sqlx::query(m.sql).execute(&pool).await.unwrap();
    }
    pool
}

pub fn deps(pool: SqlitePool) -> BridgeDeps {
    BridgeDeps {
        db_tx: crate::db::spawn_write_queue(pool.clone()),
        pool,
        live: Default::default(),
        active: Default::default(),
        pending_approvals: Default::default(),
        pending_approval_meta: Default::default(),
        pending_control: Default::default(),
        pty_map: Default::default(),
        hook_pty_map: Default::default(),
        setup_in_progress: Default::default(),
        app_data_dir: None,
        pending_uploads: Default::default(),
        peer_label: Arc::from("test"),
    }
}

pub async fn desktop() -> LinkContext {
    LinkContext {
        app: None,
        deps: deps(pool().await),
        keys: Arc::new(RwLock::new(CompanionKeys {
            device_id: "desktop-1".into(),
            x_secret: DESKTOP_SECRET,
            x_public: public_key(&DESKTOP_SECRET),
            ed_secret: [0u8; 32],
            ed_public: [0u8; 32],
        })),
        bridge: Bridge::new(),
        subs: Arc::new(SubscriptionMap::new()),
        lan_port: None,
    }
}

/// A project, a task and one session, enough to subscribe to.
pub async fn seed_session(pool: &SqlitePool, session_id: &str) {
    for sql in [
        "INSERT OR IGNORE INTO projects (id, name, repo_path, created_at) VALUES ('p1', 'Verun', '/tmp/v', 1)",
        "INSERT OR IGNORE INTO tasks (id, project_id, name, worktree_path, branch, created_at) VALUES ('t1', 'p1', 'Task', '/tmp/v', 'main', 100)",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO sessions (id, task_id, status, started_at) VALUES (?, 't1', 'idle', 200)")
        .bind(session_id)
        .execute(pool)
        .await
        .unwrap();
}

fn public_key(secret: &[u8; 32]) -> [u8; 32] {
    *XPublic::from(&XSecret::from(*secret)).as_bytes()
}

enum Noise {
    Idle,
    Handshaking(Box<HandshakeState>),
    Ready(Box<TransportState>),
}

pub struct FakePhone {
    pub id: String,
    secret: [u8; 32],
    noise: Noise,
}

impl FakePhone {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.into(),
            secret: [3u8; 32],
            noise: Noise::Idle,
        }
    }

    /// Same device id, but not the key the desktop pinned when it was paired.
    pub fn impostor(id: &str) -> Self {
        Self {
            secret: [7u8; 32],
            ..Self::new(id)
        }
    }

    pub async fn paired(id: &str, desktop: &LinkContext) -> Self {
        let phone = Self::new(id);
        let pk = public_key(&phone.secret);
        paired::insert(&desktop.deps.pool, id, "iPhone", "ios", &pk, &[9u8; 32], 1000, None)
            .await
            .unwrap();
        phone
    }

    pub fn routed(&self, tag: WireTag, body: &[u8]) -> Vec<u8> {
        encode_routed_frame(&self.id, &encode_session_payload(tag, body))
    }

    pub fn hello(&mut self) -> Vec<u8> {
        let mut noise = Builder::new(NOISE_PARAMS.parse().unwrap())
            .local_private_key(&self.secret)
            .remote_public_key(&public_key(&DESKTOP_SECRET))
            .prologue(SESSION_PROLOGUE)
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 256];
        let n = noise.write_message(br#"{"v":1}"#, &mut msg1).unwrap();
        self.noise = Noise::Handshaking(Box::new(noise));
        self.routed(WireTag::HandshakeMsg1, &msg1[..n])
    }

    /// Finish the handshake with the desktop's answer; returns its payload.
    pub fn welcome(&mut self, raw: &[u8]) -> Vec<u8> {
        let (tag, msg2) = self.unwrap_routed(raw);
        assert_eq!(tag, WireTag::HandshakeMsg2);
        let Noise::Handshaking(mut noise) = std::mem::replace(&mut self.noise, Noise::Idle) else {
            panic!("no handshake in flight");
        };
        let mut payload = vec![0u8; msg2.len()];
        let n = noise.read_message(&msg2, &mut payload).unwrap();
        self.noise = Noise::Ready(Box::new(noise.into_transport_mode().unwrap()));
        payload[..n].to_vec()
    }

    pub fn seal(&mut self, frame: &Frame) -> Vec<u8> {
        let Noise::Ready(noise) = &mut self.noise else {
            panic!("no session");
        };
        let plain = serde_json::to_vec(frame).unwrap();
        let mut ct = vec![0u8; plain.len() + 64];
        let n = noise.write_message(&plain, &mut ct).unwrap();
        self.routed(WireTag::Transport, &ct[..n])
    }

    pub fn open(&mut self, raw: &[u8]) -> Frame {
        let (tag, ct) = self.unwrap_routed(raw);
        assert_eq!(tag, WireTag::Transport);
        let Noise::Ready(noise) = &mut self.noise else {
            panic!("no session");
        };
        let mut plain = vec![0u8; ct.len()];
        let n = noise.read_message(&ct, &mut plain).unwrap();
        serde_json::from_slice(&plain[..n]).unwrap()
    }

    pub fn unwrap_routed(&self, raw: &[u8]) -> (WireTag, Vec<u8>) {
        let (to, payload) = decode_routed_frame(raw).unwrap();
        assert_eq!(to, self.id);
        let (tag, body) = decode_session_payload(payload).unwrap();
        (tag, body.to_vec())
    }
}

pub fn call(command: PhoneCommand) -> Frame {
    Frame::Call {
        call_id: "c1".into(),
        command,
        args: serde_json::json!({}),
    }
}

pub fn watch_session(session_id: &str) -> Frame {
    Frame::Subscribe {
        kind: SubscribeKind::Session,
        task_id: None,
        session_id: Some(session_id.into()),
    }
}

pub fn watch_dashboard() -> Frame {
    Frame::Subscribe {
        kind: SubscribeKind::Dashboard,
        task_id: None,
        session_id: None,
    }
}
