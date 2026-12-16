//! Push-side mirror of `companion_get_status`. Frontend listens on the
//! `companion-status` Tauri event so the Settings UI stays live without polling.

use serde::Serialize;
use sqlx::sqlite::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};

use super::CompanionState;

pub const STATUS_EVENT: &str = "companion-status";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanionStatusPayload {
    pub enabled: bool,
    pub connected: bool,
    pub paired_count: usize,
    pub device_id: String,
    pub relay_url: String,
}

pub async fn snapshot(app: &AppHandle) -> Option<CompanionStatusPayload> {
    let state = app.try_state::<CompanionState>()?;
    let pool = app.try_state::<SqlitePool>()?;
    Some(snapshot_from(state.inner(), pool.inner()).await)
}

pub async fn snapshot_from(state: &CompanionState, pool: &SqlitePool) -> CompanionStatusPayload {
    let status = state.status.read().await.clone();
    let device_id = state.keys.read().await.device_id.clone();
    let relay_url = state.relay_url.read().await.clone();
    let paired_count = super::paired::list(pool)
        .await
        .map(|d| d.len())
        .unwrap_or(0);
    CompanionStatusPayload {
        enabled: status.enabled,
        connected: status.connected,
        paired_count,
        device_id,
        relay_url,
    }
}

pub async fn emit(app: &AppHandle) {
    if let Some(payload) = snapshot(app).await {
        let _ = app.emit(STATUS_EVENT, payload);
    }
}
