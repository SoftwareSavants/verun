//! Outbound push: encrypt a payload to a paired phone, post `/push` to the
//! relay (signed via `RelayClient`), and remember the idempotency key so
//! retries don't double-deliver.
//!
//! Encryption: X25519(desktop_static_sk, phone_static_pk) -> shared secret,
//! KDF'd via SHA256 with the `verun:push:v1` tag, then ChaCha20-Poly1305
//! with a fresh 12-byte nonce per push. The phone reverses with the
//! mirror ECDH.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use rand::RngCore;
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey as XPublic, StaticSecret as XSecret};

use super::relay::{PushOutcome, RelayClient, RelayError};

const PUSH_KDF_TAG: &[u8] = b"verun:push:v1";

/// Derive the symmetric AEAD key for a (desktop, phone) pair via X25519
/// ECDH + SHA256 KDF. Both sides compute the same key from their inputs.
pub fn derive_session_key(desktop_secret: &[u8; 32], phone_public: &[u8; 32]) -> [u8; 32] {
    let secret = XSecret::from(*desktop_secret);
    let public = XPublic::from(*phone_public);
    let shared = secret.diffie_hellman(&public);
    let mut hasher = Sha256::new();
    hasher.update(PUSH_KDF_TAG);
    hasher.update(shared.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Encrypt `plaintext` with `key` + `nonce` (ChaCha20-Poly1305). Returns
/// ciphertext including the 16-byte AEAD tag.
pub fn seal(key: &[u8; 32], nonce_bytes: &[u8; 12], plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = Nonce::from_slice(nonce_bytes);
    cipher
        .encrypt(nonce, plaintext)
        .map_err(|e| format!("seal: {e}"))
}

/// Symmetric decrypt — mirror of `seal`. Used by tests and (eventually) by
/// the desktop's own NSE-equivalent code path; kept here so the
/// encrypt/decrypt pair lives in one file.
pub fn open(key: &[u8; 32], nonce_bytes: &[u8; 12], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = Nonce::from_slice(nonce_bytes);
    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|e| format!("open: {e}"))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Bounded in-process cache keyed by (target_device_id, idempotency_key).
/// We keep this *in addition to* the relay-side claim so retries that hit
/// transient transport errors don't re-encrypt + re-sign + re-POST. TTL is
/// short (default 10 minutes) — long enough to suppress churn from a flaky
/// network, short enough that a true second push for the same key (e.g. a
/// re-issued approval after timeout) eventually goes through.
pub struct IdempotencyCache {
    capacity: usize,
    ttl_ms: i64,
    entries: Mutex<VecDeque<CacheEntry>>,
}

struct CacheEntry {
    key: String,
    inserted_at: i64,
}

impl IdempotencyCache {
    pub fn new(capacity: usize, ttl_ms: i64) -> Self {
        Self {
            capacity,
            ttl_ms,
            entries: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    /// Returns `true` if the (target, key) was newly claimed, `false` if it
    /// was already in the cache and still within TTL (caller should skip
    /// the network call).
    pub fn claim(&self, target: &str, idempotency_key: &str) -> bool {
        self.claim_at(target, idempotency_key, now_ms())
    }

    pub fn claim_at(&self, target: &str, idempotency_key: &str, now: i64) -> bool {
        let composite = format!("{target}|{idempotency_key}");
        let mut q = self.entries.lock().expect("idempotency cache mutex");
        // Drop entries older than TTL from the front.
        while let Some(front) = q.front() {
            if now - front.inserted_at > self.ttl_ms {
                q.pop_front();
            } else {
                break;
            }
        }
        if q.iter().any(|e| e.key == composite) {
            return false;
        }
        if q.len() >= self.capacity {
            q.pop_front();
        }
        q.push_back(CacheEntry { key: composite, inserted_at: now });
        true
    }
}

impl Default for IdempotencyCache {
    fn default() -> Self {
        Self::new(256, 10 * 60 * 1000)
    }
}

/// One push: encrypt the plaintext to the phone's static X25519 pk and
/// dispatch via the relay. Caller owns dead-token handling — on
/// `PushOutcome::DeadToken`, clear `paired_devices.push_token`.
#[allow(clippy::too_many_arguments)]
pub async fn dispatch(
    client: &RelayClient,
    cache: &IdempotencyCache,
    desktop_secret: &[u8; 32],
    target_device_id: &str,
    target_static_pk: &[u8; 32],
    kind: &str,
    plaintext: &[u8],
    time_sensitive: bool,
    idempotency_key: &str,
) -> Result<PushOutcome, RelayError> {
    if !cache.claim(target_device_id, idempotency_key) {
        return Ok(PushOutcome::IdempotentReplay);
    }
    let key = derive_session_key(desktop_secret, target_static_pk);
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ciphertext = seal(&key, &nonce, plaintext)
        .map_err(RelayError::Transport)?;
    client
        .push(
            target_device_id,
            kind,
            &ciphertext,
            &nonce,
            time_sensitive,
            Some(idempotency_key),
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;
    use x25519_dalek::StaticSecret as XSecret;

    fn fresh_x() -> ([u8; 32], [u8; 32]) {
        let sk = XSecret::random_from_rng(OsRng);
        let pk: XPublic = (&sk).into();
        (sk.to_bytes(), *pk.as_bytes())
    }

    #[test]
    fn ecdh_session_key_is_symmetric() {
        let (a_sk, a_pk) = fresh_x();
        let (b_sk, b_pk) = fresh_x();
        let from_a = derive_session_key(&a_sk, &b_pk);
        let from_b = derive_session_key(&b_sk, &a_pk);
        assert_eq!(from_a, from_b);
    }

    #[test]
    fn seal_open_round_trips() {
        let key = [9u8; 32];
        let nonce = [4u8; 12];
        let plaintext = b"approval body json blob";
        let ct = seal(&key, &nonce, plaintext).unwrap();
        let pt = open(&key, &nonce, &ct).unwrap();
        assert_eq!(pt, plaintext);
    }

    #[test]
    fn seal_then_tamper_fails_open() {
        let key = [9u8; 32];
        let nonce = [4u8; 12];
        let mut ct = seal(&key, &nonce, b"hi").unwrap();
        ct[0] ^= 0xff;
        assert!(open(&key, &nonce, &ct).is_err());
    }

    #[test]
    fn idempotency_cache_dedupes_within_ttl() {
        let cache = IdempotencyCache::new(8, 1000);
        assert!(cache.claim_at("phone1", "k1", 0));
        assert!(!cache.claim_at("phone1", "k1", 500));
        assert!(cache.claim_at("phone1", "k1", 1500)); // past TTL
        assert!(cache.claim_at("phone2", "k1", 0)); // different target
    }

    #[test]
    fn idempotency_cache_evicts_at_capacity() {
        let cache = IdempotencyCache::new(2, 60_000);
        assert!(cache.claim_at("p", "k1", 0));
        assert!(cache.claim_at("p", "k2", 1));
        assert!(cache.claim_at("p", "k3", 2)); // evicts k1
        assert!(cache.claim_at("p", "k1", 3)); // re-claimable after eviction
    }
}
