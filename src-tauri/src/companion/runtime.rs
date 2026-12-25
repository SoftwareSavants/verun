//! Companion runtime supervisor: spawns the binary WS client + router loop,
//! persists settings via `app_meta`, and allows immediate in-memory peer eviction
//! when a paired phone is revoked.

use std::sync::Arc;

use sqlx::sqlite::SqlitePool;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Manager};
use tokio::sync::{mpsc, watch, Mutex};

use super::dispatch::BridgeDeps;
use super::relay::{RelayClient, RelayCreds};
use super::router::run_router_loop;
use super::sessions::PhoneSessions;
use super::state::CompanionState;
use super::subscriptions::SubscriptionMap;
use super::ws::WsClient;

const OUTBOUND_CAPACITY: usize = 256;
const INBOUND_CAPACITY: usize = 64;

pub struct CompanionRuntime {
    shutdown: watch::Sender<bool>,
    sessions: PhoneSessions,
    subs: Arc<SubscriptionMap>,
    ws_handle: JoinHandle<()>,
    router_handle: JoinHandle<()>,
    _app_nap: super::app_nap::AppNapGuard,
}

impl CompanionRuntime {
    /// Immediately drop a revoked phone's Noise session and subscription scope.
    pub fn evict_peer(&self, phone_device_id: &str) {
        self.sessions.remove(phone_device_id);
        self.subs.clear(phone_device_id);
    }

    pub fn shutdown(self) {
        let _ = self.shutdown.send(true);
        drop(self.ws_handle);
        drop(self.router_handle);
    }
}

fn build_deps(app: &AppHandle, peer_label: &str) -> Option<BridgeDeps> {
    Some(BridgeDeps {
        pool: app.try_state::<SqlitePool>()?.inner().clone(),
        db_tx: app.try_state::<crate::db::DbWriteTx>()?.inner().clone(),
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

    let (creds, url_now) = {
        let k = keys.read().await;
        let u = relay_url.read().await;
        (
            RelayCreds {
                device_id: k.device_id.clone(),
                signing_sk: k.ed_secret,
            },
            u.clone(),
        )
    };
    let relay = Arc::new(RelayClient::new(url_now, creds));

    let sessions = PhoneSessions::new();
    let subs = SubscriptionMap::new();

    let (out_tx, out_rx) = mpsc::channel(OUTBOUND_CAPACITY);
    let (in_tx, in_rx) = mpsc::channel(INBOUND_CAPACITY);
    let (sd_tx, sd_rx) = watch::channel(false);

    let ws_client = WsClient::new(relay.clone(), keys.clone(), relay_url, status).with_app(app.clone());
    let sd_for_ws = sd_rx.clone();
    let ws_handle = tauri::async_runtime::spawn(async move {
        ws_client.run(out_rx, in_tx, sd_for_ws).await;
    });

    let bridge_rx = bridge.subscribe();
    let app_for_router = app.clone();
    let sessions_for_router = sessions.clone();
    let subs = Arc::new(subs);
    let subs_clone = subs.clone();
    let router_handle = tauri::async_runtime::spawn(async move {
        run_router_loop(
            app_for_router,
            deps,
            keys,
            relay,
            sessions_for_router,
            subs_clone,
            out_tx,
            in_rx,
            bridge_rx,
            sd_rx,
        )
        .await;
    });

    let _app_nap = super::app_nap::AppNapGuard::acquire("Verun Mobile Companion active");

    Some(CompanionRuntime {
        shutdown: sd_tx,
        sessions,
        subs,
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
        rt.shutdown();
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
