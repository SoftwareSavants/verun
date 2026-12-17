//! Shared in-process state for the mobile companion.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};

use super::keys::CompanionKeys;
use super::pair::PendingPair;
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
}
