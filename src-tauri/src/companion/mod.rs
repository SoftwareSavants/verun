//! Mobile companion: pairing, per-connection Noise_IK sessions, binary relay WS,
//! event bridge, command dispatcher, and offline encrypted push dispatch.

pub mod app_nap;
pub mod auth;
pub mod bridge;
pub mod dispatch;
pub mod events;
pub mod framing;
pub mod identity;
pub mod ids;
pub mod keys;
pub mod lan;
pub mod link;
pub mod pair;
pub mod paired;
pub mod protocol;
pub mod push;
pub mod relay;
pub mod rotations;
pub mod router;
pub mod runtime;
pub mod sessions;
pub mod state;
pub mod subscriptions;
#[cfg(test)]
pub(crate) mod testing;
pub mod ws;

pub use state::CompanionState;
