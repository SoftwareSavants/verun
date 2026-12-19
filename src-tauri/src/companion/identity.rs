//! High-level identity registration + rotation. Composes `keys`, `auth`,
//! `relay`, and `rotations` so the IPC layer has a single async entry point
//! per user action.
//!
//! TOFU: the very first time a desktop talks to the relay, the new key
//! self-signs a fresh nonce and POSTs to `/devices/register-identity`. The
//! relay stores the signing_pk for that device_id and will later verify
//! every authed request against it.
//!
//! Rotation: a later call mints a new Ed25519 keypair, keeps the old sk in
//! `identity_rotations` for 48h, and POSTs `/devices/register-identity`
//! with both the new-key self-signature and an old-key rotation signature
//! binding the new pk. A MITM cannot swap the new pk mid-flight because
//! both signatures cover the same canonical `verun:reg-id:v1` message
//! (nonce + ts + device_id + new_pk).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use rand::RngCore;
use sqlx::SqlitePool;

use super::auth::build_register_identity_message;
use super::keys::CompanionKeys;
use super::relay::{RegisterIdentityRequest, RegisterIdentityResponse, RelayClient, RelayError};
use super::rotations;

/// Base32 chars that zod's `Base32` accepts. Relay validation only cares
/// that it's non-empty and under `NONCE_MAX`.
fn random_nonce_ascii(n: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut bytes = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char).collect()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Build + submit a register-identity request for `keys`, optionally binding
/// `old_secret` as the rotation signer. Returns the relay's verdict.
pub async fn register(
    client: &RelayClient,
    keys: &CompanionKeys,
    old_secret: Option<&[u8; 32]>,
) -> Result<RegisterIdentityResponse, RelayError> {
    let nonce = random_nonce_ascii(26);
    let ts = now_ms();
    let msg = build_register_identity_message(
        nonce.as_bytes(),
        ts,
        &keys.device_id,
        &keys.ed_public,
    );
    let new_sk = SigningKey::from_bytes(&keys.ed_secret);
    let self_sig = new_sk.sign(&msg).to_bytes();
    let rotation_signature = old_secret.map(|sk| {
        let os = SigningKey::from_bytes(sk);
        B64.encode(os.sign(&msg).to_bytes())
    });

    let body = RegisterIdentityRequest {
        device_id: keys.device_id.clone(),
        signing_pk: B64.encode(keys.ed_public),
        nonce,
        timestamp: ts,
        signature: B64.encode(self_sig),
        rotation_signature,
    };
    client.register_identity(&body).await
}

/// Perform a full rotation: mint new keys, register with the relay (bound by
/// the old-key rotation signature), then stash the old sk in
/// `identity_rotations` for the 48h retention window. If the relay rejects
/// the rotation, the keychain has already been updated (so the caller must
/// decide whether to roll the keychain back — current policy is to leave
/// the new key in place and log; the phone will force a re-pair next time
/// it notices the pk mismatch).
pub async fn rotate(
    client: &RelayClient,
    pool: &SqlitePool,
    current: &CompanionKeys,
) -> Result<CompanionKeys, String> {
    let rotated = super::keys::rotate(current)?;
    let res = register(client, &rotated.new, Some(&rotated.old_ed_secret))
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok || res.status != "rotated" {
        return Err(format!(
            "relay did not confirm rotation: ok={} status={}",
            res.ok, res.status
        ));
    }
    rotations::insert(
        pool,
        &rotated.old_ed_secret,
        &rotated.old_ed_public,
        &rotated.new.ed_public,
        now_ms(),
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(rotated.new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_nonce_ascii_has_expected_length_and_alphabet() {
        let n = random_nonce_ascii(26);
        assert_eq!(n.len(), 26);
        for c in n.chars() {
            assert!(
                c.is_ascii_uppercase() || c.is_ascii_digit(),
                "unexpected nonce char: {}",
                c
            );
        }
    }
}
