//! Signed-HTTP request authentication for the companion <-> relay transport.
//!
//! Must stay byte-exact with `apps/relay/src/auth.ts::buildHttpAuthMessage`
//! in verun-cloud. Parity is enforced by the shared fixture at
//! `tests/fixtures/http-auth-vectors.json` (source of truth:
//! `verun-cloud/packages/protocol/fixtures/http-auth-vectors.json`).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

const HTTP_AUTH_TAG: &[u8] = b"verun:http:v1";
const REG_IDENTITY_TAG: &[u8] = b"verun:reg-id:v1";
const US: u8 = 0x1f;

/// Canonical signed message for HTTP requests.
///
/// Layout:
///   "verun:http:v1" US METHOD US PATH US sha256(body) US NONCE US TIMESTAMP US DEVICE_ID
pub fn build_http_auth_message(
    method: &str,
    path: &str,
    body_hash: &[u8],
    nonce: &[u8],
    timestamp_ms: i64,
    device_id: &str,
) -> Vec<u8> {
    let ts = timestamp_ms.to_string();
    let mut out = Vec::with_capacity(
        HTTP_AUTH_TAG.len()
            + 1
            + method.len()
            + 1
            + path.len()
            + 1
            + body_hash.len()
            + 1
            + nonce.len()
            + 1
            + ts.len()
            + 1
            + device_id.len(),
    );
    out.extend_from_slice(HTTP_AUTH_TAG);
    out.push(US);
    out.extend_from_slice(method.as_bytes());
    out.push(US);
    out.extend_from_slice(path.as_bytes());
    out.push(US);
    out.extend_from_slice(body_hash);
    out.push(US);
    out.extend_from_slice(nonce);
    out.push(US);
    out.extend_from_slice(ts.as_bytes());
    out.push(US);
    out.extend_from_slice(device_id.as_bytes());
    out
}

/// Canonical signed message for the TOFU `register-identity` endpoint.
///
/// Layout:
///   "verun:reg-id:v1" US NONCE US TIMESTAMP US DEVICE_ID US SIGNING_PK
///
/// Both the self-signature (new key) and, in the rotation case, the
/// rotation signature (old key) cover this exact message so a MITM cannot
/// swap the new pk while replaying a captured old-key signature.
pub fn build_register_identity_message(
    nonce: &[u8],
    timestamp_ms: i64,
    device_id: &str,
    signing_pk: &[u8; 32],
) -> Vec<u8> {
    let ts = timestamp_ms.to_string();
    let mut out = Vec::with_capacity(
        REG_IDENTITY_TAG.len()
            + 1
            + nonce.len()
            + 1
            + ts.len()
            + 1
            + device_id.len()
            + 1
            + signing_pk.len(),
    );
    out.extend_from_slice(REG_IDENTITY_TAG);
    out.push(US);
    out.extend_from_slice(nonce);
    out.push(US);
    out.extend_from_slice(ts.as_bytes());
    out.push(US);
    out.extend_from_slice(device_id.as_bytes());
    out.push(US);
    out.extend_from_slice(signing_pk);
    out
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().into()
}

/// Sign `(method, path, body)` with the companion's Ed25519 signing key and
/// produce the `X-Verun-Auth` header value the relay expects:
///
/// ```text
/// v=1;id=<device_id>;ts=<ms>;n=<b64 nonce>;s=<b64 sig>
/// ```
pub fn build_auth_header(
    signing_sk: &[u8; 32],
    device_id: &str,
    method: &str,
    path: &str,
    body: &[u8],
    nonce: &[u8],
    timestamp_ms: i64,
) -> String {
    let body_hash = sha256(body);
    let msg = build_http_auth_message(
        method,
        path,
        &body_hash,
        nonce,
        timestamp_ms,
        device_id,
    );
    let sk = SigningKey::from_bytes(signing_sk);
    let sig = sk.sign(&msg).to_bytes();
    format!(
        "v=1;id={};ts={};n={};s={}",
        device_id,
        timestamp_ms,
        B64.encode(nonce),
        B64.encode(sig),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Vector {
        name: String,
        method: String,
        path: String,
        body: String,
        #[serde(rename = "nonceHex")]
        nonce_hex: String,
        #[serde(rename = "timestampMs")]
        timestamp_ms: i64,
        #[serde(rename = "deviceId")]
        device_id: String,
        #[serde(rename = "signingSkHex")]
        signing_sk_hex: String,
        #[serde(rename = "bodyHashHex")]
        body_hash_hex: String,
        #[serde(rename = "messageHex")]
        message_hex: String,
        #[serde(rename = "signingPkHex")]
        signing_pk_hex: String,
        #[serde(rename = "signatureHex")]
        signature_hex: String,
        #[serde(rename = "authHeader")]
        auth_header: String,
    }

    #[derive(Deserialize)]
    struct Fixture {
        version: u32,
        spec: String,
        vectors: Vec<Vector>,
    }

    const FIXTURE: &str =
        include_str!("../../tests/fixtures/http-auth-vectors.json");

    fn from_hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn to_hex(b: &[u8]) -> String {
        let mut s = String::with_capacity(b.len() * 2);
        for x in b {
            s.push_str(&format!("{:02x}", x));
        }
        s
    }

    fn load_fixture() -> Fixture {
        serde_json::from_str(FIXTURE).expect("fixture json")
    }

    #[test]
    fn fixture_metadata_is_http_v1() {
        let f = load_fixture();
        assert_eq!(f.version, 1);
        assert_eq!(f.spec, "verun:http:v1");
        assert!(!f.vectors.is_empty());
    }

    #[test]
    fn body_hash_matches_for_all_vectors() {
        let f = load_fixture();
        for v in &f.vectors {
            let got = sha256(v.body.as_bytes());
            assert_eq!(
                to_hex(&got),
                v.body_hash_hex,
                "body hash mismatch: {}",
                v.name
            );
        }
    }

    #[test]
    fn canonical_message_is_byte_exact() {
        let f = load_fixture();
        for v in &f.vectors {
            let nonce = from_hex(&v.nonce_hex);
            let body_hash = from_hex(&v.body_hash_hex);
            let msg = build_http_auth_message(
                &v.method,
                &v.path,
                &body_hash,
                &nonce,
                v.timestamp_ms,
                &v.device_id,
            );
            assert_eq!(
                to_hex(&msg),
                v.message_hex,
                "message mismatch: {}",
                v.name
            );
        }
    }

    #[test]
    fn signature_matches_for_all_vectors() {
        let f = load_fixture();
        for v in &f.vectors {
            let sk_bytes = from_hex(&v.signing_sk_hex);
            let mut sk_arr = [0u8; 32];
            sk_arr.copy_from_slice(&sk_bytes);
            let nonce = from_hex(&v.nonce_hex);

            let header = build_auth_header(
                &sk_arr,
                &v.device_id,
                &v.method,
                &v.path,
                v.body.as_bytes(),
                &nonce,
                v.timestamp_ms,
            );

            assert_eq!(header, v.auth_header, "header mismatch: {}", v.name);
        }
    }

    #[test]
    fn derived_pk_matches_for_all_vectors() {
        use ed25519_dalek::VerifyingKey;
        let f = load_fixture();
        for v in &f.vectors {
            let sk_bytes = from_hex(&v.signing_sk_hex);
            let mut sk_arr = [0u8; 32];
            sk_arr.copy_from_slice(&sk_bytes);
            let sk = SigningKey::from_bytes(&sk_arr);
            let pk: VerifyingKey = (&sk).into();
            assert_eq!(
                to_hex(&pk.to_bytes()),
                v.signing_pk_hex,
                "pk mismatch: {}",
                v.name
            );
        }
    }

    #[test]
    fn signature_verifies_against_relay_public_key() {
        use ed25519_dalek::{Signature, VerifyingKey, Verifier};
        let f = load_fixture();
        for v in &f.vectors {
            let pk_bytes = from_hex(&v.signing_pk_hex);
            let mut pk_arr = [0u8; 32];
            pk_arr.copy_from_slice(&pk_bytes);
            let pk = VerifyingKey::from_bytes(&pk_arr).unwrap();

            let nonce = from_hex(&v.nonce_hex);
            let body_hash = from_hex(&v.body_hash_hex);
            let msg = build_http_auth_message(
                &v.method,
                &v.path,
                &body_hash,
                &nonce,
                v.timestamp_ms,
                &v.device_id,
            );
            let sig_bytes = from_hex(&v.signature_hex);
            let mut sig_arr = [0u8; 64];
            sig_arr.copy_from_slice(&sig_bytes);
            let sig = Signature::from_bytes(&sig_arr);
            pk.verify(&msg, &sig)
                .unwrap_or_else(|e| panic!("verify failed for {}: {}", v.name, e));
        }
    }

    #[test]
    fn changing_path_invalidates_signature() {
        use ed25519_dalek::{Signature, VerifyingKey, Verifier};
        let f = load_fixture();
        let v = &f.vectors[0];
        let pk_bytes = from_hex(&v.signing_pk_hex);
        let mut pk_arr = [0u8; 32];
        pk_arr.copy_from_slice(&pk_bytes);
        let pk = VerifyingKey::from_bytes(&pk_arr).unwrap();
        let nonce = from_hex(&v.nonce_hex);
        let body_hash = from_hex(&v.body_hash_hex);

        // Tamper with the path — verification must fail.
        let tampered_msg = build_http_auth_message(
            &v.method,
            "/evil",
            &body_hash,
            &nonce,
            v.timestamp_ms,
            &v.device_id,
        );
        let sig_bytes = from_hex(&v.signature_hex);
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(&sig_bytes);
        let sig = Signature::from_bytes(&sig_arr);
        assert!(pk.verify(&tampered_msg, &sig).is_err());
    }

    // ---------- register-identity vectors ----------

    #[derive(Deserialize)]
    struct RegIdVector {
        name: String,
        #[serde(rename = "nonceAscii")]
        nonce_ascii: String,
        #[serde(rename = "timestampMs")]
        timestamp_ms: i64,
        #[serde(rename = "deviceId")]
        device_id: String,
        #[serde(rename = "newSkHex")]
        new_sk_hex: String,
        #[serde(rename = "oldSkHex", default)]
        old_sk_hex: Option<String>,
        #[serde(rename = "newPkHex")]
        new_pk_hex: String,
        #[serde(rename = "oldPkHex", default)]
        old_pk_hex: Option<String>,
        #[serde(rename = "messageHex")]
        message_hex: String,
        #[serde(rename = "signatureHex")]
        signature_hex: String,
        #[serde(rename = "rotationSignatureHex", default)]
        rotation_signature_hex: Option<String>,
    }

    #[derive(Deserialize)]
    struct RegIdFixture {
        version: u32,
        spec: String,
        vectors: Vec<RegIdVector>,
    }

    const REG_ID_FIXTURE: &str = include_str!(
        "../../tests/fixtures/register-identity-vectors.json"
    );

    fn load_reg_id_fixture() -> RegIdFixture {
        serde_json::from_str(REG_ID_FIXTURE).expect("reg-id fixture")
    }

    #[test]
    fn reg_id_fixture_metadata_is_v1() {
        let f = load_reg_id_fixture();
        assert_eq!(f.version, 1);
        assert_eq!(f.spec, "verun:reg-id:v1");
        assert!(!f.vectors.is_empty());
    }

    #[test]
    fn reg_id_message_is_byte_exact() {
        let f = load_reg_id_fixture();
        for v in &f.vectors {
            let new_pk_bytes = from_hex(&v.new_pk_hex);
            let mut new_pk_arr = [0u8; 32];
            new_pk_arr.copy_from_slice(&new_pk_bytes);
            let msg = build_register_identity_message(
                v.nonce_ascii.as_bytes(),
                v.timestamp_ms,
                &v.device_id,
                &new_pk_arr,
            );
            assert_eq!(to_hex(&msg), v.message_hex, "msg mismatch: {}", v.name);
        }
    }

    #[test]
    fn reg_id_self_signature_matches() {
        let f = load_reg_id_fixture();
        for v in &f.vectors {
            let sk_bytes = from_hex(&v.new_sk_hex);
            let mut sk_arr = [0u8; 32];
            sk_arr.copy_from_slice(&sk_bytes);
            let sk = SigningKey::from_bytes(&sk_arr);
            let new_pk_bytes = from_hex(&v.new_pk_hex);
            let mut new_pk_arr = [0u8; 32];
            new_pk_arr.copy_from_slice(&new_pk_bytes);
            let msg = build_register_identity_message(
                v.nonce_ascii.as_bytes(),
                v.timestamp_ms,
                &v.device_id,
                &new_pk_arr,
            );
            let sig = sk.sign(&msg).to_bytes();
            assert_eq!(
                to_hex(&sig),
                v.signature_hex,
                "self-sig mismatch: {}",
                v.name
            );
        }
    }

    #[test]
    fn reg_id_rotation_signature_matches_when_present() {
        let f = load_reg_id_fixture();
        for v in &f.vectors {
            let (Some(old_sk_hex), Some(rot_sig_hex), Some(old_pk_hex)) = (
                v.old_sk_hex.as_ref(),
                v.rotation_signature_hex.as_ref(),
                v.old_pk_hex.as_ref(),
            ) else {
                continue;
            };
            let sk_bytes = from_hex(old_sk_hex);
            let mut sk_arr = [0u8; 32];
            sk_arr.copy_from_slice(&sk_bytes);
            let old_sk = SigningKey::from_bytes(&sk_arr);
            let old_pk: ed25519_dalek::VerifyingKey = (&old_sk).into();
            assert_eq!(to_hex(&old_pk.to_bytes()), *old_pk_hex);

            let new_pk_bytes = from_hex(&v.new_pk_hex);
            let mut new_pk_arr = [0u8; 32];
            new_pk_arr.copy_from_slice(&new_pk_bytes);
            let msg = build_register_identity_message(
                v.nonce_ascii.as_bytes(),
                v.timestamp_ms,
                &v.device_id,
                &new_pk_arr,
            );
            let rot_sig = old_sk.sign(&msg).to_bytes();
            assert_eq!(to_hex(&rot_sig), *rot_sig_hex, "rot sig: {}", v.name);
        }
    }

    #[test]
    fn changing_body_invalidates_signature() {
        use ed25519_dalek::{Signature, VerifyingKey, Verifier};
        let f = load_fixture();
        let v = &f.vectors[1];
        let pk_bytes = from_hex(&v.signing_pk_hex);
        let mut pk_arr = [0u8; 32];
        pk_arr.copy_from_slice(&pk_bytes);
        let pk = VerifyingKey::from_bytes(&pk_arr).unwrap();
        let nonce = from_hex(&v.nonce_hex);
        let tampered_body_hash = sha256(b"{\"not\":\"the original\"}");

        let tampered_msg = build_http_auth_message(
            &v.method,
            &v.path,
            &tampered_body_hash,
            &nonce,
            v.timestamp_ms,
            &v.device_id,
        );
        let sig_bytes = from_hex(&v.signature_hex);
        let mut sig_arr = [0u8; 64];
        sig_arr.copy_from_slice(&sig_bytes);
        let sig = Signature::from_bytes(&sig_arr);
        assert!(pk.verify(&tampered_msg, &sig).is_err());
    }
}
