use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use data_encoding::BASE32_NOPAD;
use sha2::{Digest, Sha256};

pub fn b64(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s.as_bytes()).map_err(|e| e.to_string())
}

pub fn base32_encode(data: &[u8]) -> String {
    BASE32_NOPAD.encode(data)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn new_device_id() -> String {
    uuid::Uuid::new_v4().to_string()
}
