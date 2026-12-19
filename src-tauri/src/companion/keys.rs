//! Long-term key material for the companion: X25519 for Noise_IK and Ed25519
//! for relay-facing auth signatures. Stored in the macOS Keychain via the
//! `keyring` crate.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{SigningKey as EdSigning, VerifyingKey as EdVerifying};
use keyring::Entry;
use rand::RngCore;
use x25519_dalek::{PublicKey as XPublic, StaticSecret as XSecret};

// Dev builds persist identity under a separate service name so running
// `pnpm tauri dev` cannot pollute or clobber the production keychain entry.
// Release: "ai.verun.companion". Dev: "ai.verun.companion.dev".
#[cfg(debug_assertions)]
const SERVICE: &str = "ai.verun.companion.dev";
#[cfg(not(debug_assertions))]
const SERVICE: &str = "ai.verun.companion";

const ACCOUNT_DEVICE_ID: &str = "device_id";
const ACCOUNT_X_SK: &str = "x25519.sk";
const ACCOUNT_ED_SK: &str = "ed25519.sk";

#[derive(Clone)]
pub struct CompanionKeys {
    pub device_id: String,
    pub x_secret: [u8; 32],
    pub x_public: [u8; 32],
    pub ed_secret: [u8; 32],
    pub ed_public: [u8; 32],
}

fn entry(account: &str) -> keyring::Result<Entry> {
    Entry::new(SERVICE, account)
}

fn read_b64(account: &str) -> Result<Option<Vec<u8>>, String> {
    match entry(account).and_then(|e| e.get_password()) {
        Ok(s) => B64.decode(s.as_bytes()).map(Some).map_err(|e| e.to_string()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write_b64(account: &str, data: &[u8]) -> Result<(), String> {
    let e = entry(account).map_err(|e| e.to_string())?;
    e.set_password(&B64.encode(data)).map_err(|e| e.to_string())
}

fn read_text(account: &str) -> Result<Option<String>, String> {
    match entry(account).and_then(|e| e.get_password()) {
        Ok(s) => Ok(Some(s)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn write_text(account: &str, s: &str) -> Result<(), String> {
    entry(account)
        .map_err(|e| e.to_string())?
        .set_password(s)
        .map_err(|e| e.to_string())
}

pub fn load_or_create() -> Result<CompanionKeys, String> {
    // Try to load existing.
    if let (Some(did), Some(xsk), Some(edsk)) = (
        read_text(ACCOUNT_DEVICE_ID)?,
        read_b64(ACCOUNT_X_SK)?,
        read_b64(ACCOUNT_ED_SK)?,
    ) {
        if xsk.len() == 32 && edsk.len() == 32 {
            let mut x_secret = [0u8; 32];
            x_secret.copy_from_slice(&xsk);
            let x_public = XPublic::from(&XSecret::from(x_secret));
            let mut ed_secret = [0u8; 32];
            ed_secret.copy_from_slice(&edsk);
            let ed_signing = EdSigning::from_bytes(&ed_secret);
            let ed_verifying: EdVerifying = (&ed_signing).into();
            return Ok(CompanionKeys {
                device_id: did,
                x_secret,
                x_public: *x_public.as_bytes(),
                ed_secret,
                ed_public: ed_verifying.to_bytes(),
            });
        }
    }

    // Otherwise mint fresh identity.
    let device_id = uuid::Uuid::new_v4().to_string();
    let mut x_secret = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut x_secret);
    let x_static = XSecret::from(x_secret);
    let x_public = XPublic::from(&x_static);
    let ed_signing = EdSigning::generate(&mut rand::thread_rng());
    let ed_verifying: EdVerifying = (&ed_signing).into();

    write_text(ACCOUNT_DEVICE_ID, &device_id)?;
    write_b64(ACCOUNT_X_SK, &x_secret)?;
    write_b64(ACCOUNT_ED_SK, &ed_signing.to_bytes())?;

    Ok(CompanionKeys {
        device_id,
        x_secret,
        x_public: *x_public.as_bytes(),
        ed_secret: ed_signing.to_bytes(),
        ed_public: ed_verifying.to_bytes(),
    })
}

pub fn sign(ed_secret: &[u8; 32], message: &[u8]) -> Vec<u8> {
    let signing = EdSigning::from_bytes(ed_secret);
    signing.sign(message).to_bytes().to_vec()
}

/// Result of a key rotation: the caller holds both keys briefly so it can
/// (a) call `/devices/register-identity` with the new pk + old-key rotation
/// signature, and (b) persist the old sk/pk to `identity_rotations` for the
/// 48h retention window (so any message signed with the old key right before
/// rotation can still be verified after paired phones pull new device info).
pub struct Rotated {
    pub old_ed_secret: [u8; 32],
    pub old_ed_public: [u8; 32],
    pub new: CompanionKeys,
}

/// Mint a fresh Ed25519 keypair, write it to the keychain, and return both
/// the old and new key material. Does NOT touch `identity_rotations` — the
/// DB write and the relay call happen in IPC so an error on either side
/// leaves the keychain consistent with whatever the caller does.
pub fn rotate(current: &CompanionKeys) -> Result<Rotated, String> {
    let new_signing = EdSigning::generate(&mut rand::thread_rng());
    let new_verifying: EdVerifying = (&new_signing).into();
    let new_secret = new_signing.to_bytes();

    // Persist the new Ed25519 secret; device_id and X25519 key are unchanged.
    write_b64(ACCOUNT_ED_SK, &new_secret)?;

    Ok(Rotated {
        old_ed_secret: current.ed_secret,
        old_ed_public: current.ed_public,
        new: CompanionKeys {
            device_id: current.device_id.clone(),
            x_secret: current.x_secret,
            x_public: current.x_public,
            ed_secret: new_secret,
            ed_public: new_verifying.to_bytes(),
        },
    })
}

pub fn build_auth_message(nonce: &[u8], timestamp: i64, device_id: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(96 + nonce.len() + device_id.len());
    out.extend_from_slice(b"verun:auth:v1");
    out.push(0x1f);
    out.extend_from_slice(nonce);
    out.push(0x1f);
    out.extend_from_slice(timestamp.to_string().as_bytes());
    out.push(0x1f);
    out.extend_from_slice(device_id.as_bytes());
    out
}

// `ed25519_dalek::Signer` trait lives behind the `signature` re-export.
use ed25519_dalek::Signer;
