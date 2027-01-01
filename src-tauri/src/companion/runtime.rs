//! Companion runtime supervisor: spawns the relay WS client, its router loop and
//! the LAN server, persists settings via `app_meta`, and allows immediate
//! in-memory peer eviction when a paired phone is revoked.

use std::sync::Arc;

use sqlx::sqlite::SqlitePool;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager};
use tokio::sync::{mpsc, watch, Mutex};

use super::dispatch::BridgeDeps;
use super::lan::{LanListener, LanServer, DEFAULT_LAN_PORT};
use super::link::LinkContext;
use super::relay::RelayClient;
use super::router::run_router_loop;
use super::sessions::PhoneSessions;
use super::state::CompanionState;
use super::subscriptions::{LinkId, SubscriptionMap};
use super::ws::WsClient;

const OUTBOUND_CAPACITY: usize = 256;
const INBOUND_CAPACITY: usize = 64;

/// Resolves once the runtime this belongs to is shutting down (or is gone).
pub(super) async fn stopping(shutdown: &mut watch::Receiver<bool>) {
    let _ = shutdown.wait_for(|stop| *stop).await;
}

pub struct CompanionRuntime {
    shutdown: watch::Sender<bool>,
    relay_sessions: PhoneSessions,
    subs: Arc<SubscriptionMap>,
    lan: Option<LanServer>,
    ws_handle: JoinHandle<()>,
    router_handle: JoinHandle<()>,
    _app_nap: super::app_nap::AppNapGuard,
}

impl CompanionRuntime {
    /// Immediately cut off a revoked phone on every link. Mark it revoked in
    /// the database first, or it can shake hands again right behind this.
    pub fn evict_peer(&self, phone_device_id: &str) {
        self.relay_sessions.remove(phone_device_id);
        self.subs.clear(phone_device_id);
        if let Some(lan) = &self.lan {
            lan.evict(phone_device_id);
        }
    }

    /// Stop every link. Returns once the LAN port is free, so a runtime
    /// started right after gets the port phones have cached.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        drop(self.ws_handle);
        drop(self.router_handle);
        if let Some(lan) = self.lan {
            lan.stopped().await;
        }
    }
}

fn build_deps(app: &AppHandle, peer_label: &str) -> Option<BridgeDeps> {
    Some(BridgeDeps {
        pool: app.try_state::<SqlitePool>()?.inner().clone(),
        db_tx: app.try_state::<crate::db::DbWriteTx>()?.inner().clone(),
        live: app.try_state::<crate::live_output::LiveOutput>()?.inner().clone(),
        active: app.try_state::<crate::task::ActiveMap>()?.inner().clone(),
        pending_approvals: app
            .try_state::<crate::task::PendingApprovals>()?
            .inner()
            .clone(),
        pending_approval_meta: app
            .try_state::<crate::task::PendingApprovalMeta>()?
            .inner()
            .clone(),
        pending_control: app
            .try_state::<crate::task::PendingControlResponses>()?
            .inner()
            .clone(),
        pty_map: app.try_state::<crate::pty::ActivePtyMap>()?.inner().clone(),
        hook_pty_map: app
            .try_state::<crate::task::HookPtyMap>()?
            .inner()
            .clone(),
        setup_in_progress: app
            .try_state::<crate::task::SetupInProgress>()?
            .inner()
            .clone(),
        app_data_dir: app
            .try_state::<crate::blob::AppDataDir>()
            .map(|d| d.0.clone()),
        pending_uploads: Default::default(),
        peer_label: Arc::from(peer_label),
    })
}

pub async fn start(app: &AppHandle, state: &CompanionState) -> Option<CompanionRuntime> {
    let deps = build_deps(app, "phone-companion")?;
    let bridge = app.try_state::<super::bridge::Bridge>()?.inner().clone();

    let keys = state.keys.clone();
    let relay_url = state.relay_url.clone();
    let status = state.status.clone();

    let relay = {
        let url = relay_url.read().await.clone();
        Arc::new(RelayClient::for_keys(url, &*keys.read().await))
    };

    let (out_tx, out_rx) = mpsc::channel(OUTBOUND_CAPACITY);
    let (in_tx, in_rx) = mpsc::channel(INBOUND_CAPACITY);
    let (sd_tx, sd_rx) = watch::channel(false);

    let ws_client = WsClient::new(relay.clone(), keys.clone(), relay_url, status).with_app(app.clone());
    let sd_for_ws = sd_rx.clone();
    let ws_handle = tauri::async_runtime::spawn(async move {
        ws_client.run(out_rx, in_tx, sd_for_ws).await;
    });

    let subs = Arc::new(SubscriptionMap::new());
    let listener = LanListener::bind(DEFAULT_LAN_PORT).await;
    let links = LinkContext {
        app: Some(app.clone()),
        deps,
        keys,
        bridge,
        subs: subs.clone(),
        lan_port: listener.as_ref().map(LanListener::port),
    };
    let lan = listener.map(|listener| listener.serve(links.clone(), sd_rx.clone()));
    let relay_link = links.open(LinkId::RELAY);
    let relay_sessions = relay_link.sessions();
    let router_handle = tauri::async_runtime::spawn(run_router_loop(
        relay_link, relay, out_tx, in_rx, sd_rx,
    ));

    let _app_nap = super::app_nap::AppNapGuard::acquire("Verun Mobile Companion active");

    Some(CompanionRuntime {
        shutdown: sd_tx,
        relay_sessions,
        subs,
        lan,
        ws_handle,
        router_handle,
        _app_nap,
    })
}

pub type CompanionRuntimeSlot = Arc<Mutex<Option<CompanionRuntime>>>;

pub fn new_runtime_slot() -> CompanionRuntimeSlot {
    Arc::new(Mutex::new(None))
}

pub async fn restart_if_running(app: &AppHandle, state: &CompanionState) {
    let mut slot = state.runtime.lock().await;
    if let Some(rt) = slot.take() {
        rt.shutdown().await;
        *slot = start(app, state).await;
    }
}

pub async fn read_persisted_into(pool: &SqlitePool, state: &CompanionState) -> bool {
    if let Ok(Some(url)) = crate::db::read_meta(pool, "companion.relay_url").await {
        if !url.is_empty() {
            *state.relay_url.write().await = url;
        }
    }
    let enabled = matches!(
        crate::db::read_meta(pool, "companion.enabled").await,
        Ok(Some(ref v)) if v == "1"
    );
    if enabled {
        state.status.write().await.enabled = true;
    }
    enabled
}

pub async fn restore_from_persisted(app: &AppHandle, state: &CompanionState) {
    let pool = match app.try_state::<SqlitePool>() {
        Some(p) => p.inner().clone(),
        None => return,
    };
    if read_persisted_into(&pool, state).await {
        let mut slot = state.runtime.lock().await;
        if slot.is_none() {
            *slot = start(app, state).await;
        }
    }
}
