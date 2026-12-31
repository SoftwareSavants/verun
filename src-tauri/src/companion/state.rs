//! Shared in-process state for the mobile companion.

use std::collections::HashMap;
use std::sync::Arc;

use sqlx::sqlite::SqlitePool;
use tokio::sync::{Mutex, RwLock};

use super::keys::CompanionKeys;
use super::pair::PendingPair;
use super::paired;
use super::relay::RelayClient;
use super::runtime::{new_runtime_slot, CompanionRuntimeSlot};

pub const DEFAULT_RELAY_URL: &str = "https://relay.verun.dev";

#[derive(Clone, Default)]
pub struct CompanionStatus {
    pub enabled: bool,
    pub connected: bool,
    pub paired_count: usize,
}

#[derive(Clone)]
pub struct CompanionState {
    pub keys: Arc<RwLock<CompanionKeys>>,
    pub relay_url: Arc<RwLock<String>>,
    pub pending_pairs: Arc<Mutex<HashMap<String, PendingPair>>>,
    pub status: Arc<RwLock<CompanionStatus>>,
    pub runtime: CompanionRuntimeSlot,
}

impl CompanionState {
    pub fn new(keys: CompanionKeys) -> Self {
        Self {
            keys: Arc::new(RwLock::new(keys)),
            relay_url: Arc::new(RwLock::new(DEFAULT_RELAY_URL.to_string())),
            pending_pairs: Arc::new(Mutex::new(HashMap::new())),
            status: Arc::new(RwLock::new(CompanionStatus::default())),
            runtime: new_runtime_slot(),
        }
    }

    /// Unpair a phone. The database goes first: a phone shakes hands again the
    /// moment it is cut off, and that row is what turns it away.
    pub async fn revoke_device(&self, pool: &SqlitePool, phone_id: &str) -> Result<(), String> {
        paired::revoke(pool, phone_id, crate::task::epoch_ms())
            .await
            .map_err(|e| e.to_string())?;
        if let Some(runtime) = self.runtime.lock().await.as_ref() {
            runtime.evict_peer(phone_id);
        }
        let relay = {
            let url = self.relay_url.read().await.clone();
            RelayClient::for_keys(url, &*self.keys.read().await)
        };
        // Best effort: the relay stops carrying its frames too.
        let _ = relay.revoke_pair(phone_id).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::testing::{self, FakePhone};
    use std::time::Duration;

    #[tokio::test]
    async fn a_revoked_phone_is_turned_away_before_it_is_cut_off() {
        let desktop = testing::desktop().await;
        FakePhone::paired("phone-1", &desktop).await;
        let state = CompanionState::new(desktop.keys.read().await.clone());
        *state.relay_url.write().await = "http://127.0.0.1:1".into();

        // Being cut off is what makes a phone shake hands again, so by then the
        // database has to say no already.
        let not_yet_cut_off = state.runtime.lock().await;
        let pool = desktop.deps.pool.clone();
        let revoking = {
            let (state, pool) = (state.clone(), pool.clone());
            tokio::spawn(async move { state.revoke_device(&pool, "phone-1").await })
        };
        let turned_away = async {
            while paired::fetch_static_pk(&pool, "phone-1").await.unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(2), turned_away)
            .await
            .expect("still trusted while it waits to be cut off");
        drop(not_yet_cut_off);
        revoking.await.unwrap().unwrap();
    }
}
