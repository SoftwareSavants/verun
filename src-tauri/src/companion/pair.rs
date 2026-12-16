//! Pairing handshake (desktop side, the Noise_IK responder).

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use snow::params::NoiseParams;
use snow::Builder;

use super::ids::{base32_encode, sha256};
use super::keys::CompanionKeys;

const NOISE_PARAMS: &str = "Noise_IK_25519_ChaChaPoly_SHA256";

#[derive(Debug, Clone)]
pub struct QrPayload {
    pub relay: String,
    pub desktop_device_id: String,
    pub desktop_static_pk: [u8; 32],
    pub desktop_signing_pk: [u8; 32],
    pub pairing_code: String,
    pub pair_session_id: String,
    pub expires_at: i64,
}

impl QrPayload {
    pub fn url(&self) -> String {
        format!(
            "verun://pair?v=1&relay={}&did={}&spk={}&sspk={}&code={}&ps={}&exp={}",
            urlencoding::encode(&self.relay),
            self.desktop_device_id,
            urlencoding::encode(&B64.encode(self.desktop_static_pk)),
            urlencoding::encode(&B64.encode(self.desktop_signing_pk)),
            self.pairing_code,
            self.pair_session_id,
            self.expires_at,
        )
    }
}

/// Payload the phone embeds inside Noise_IK message 1. Relay sees only
/// ciphertext; only the desktop responder ever decodes this. Field names
/// must match the mobile/protocol package (camelCase JSON).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairHelloPayload {
    pub phone_device_id: String,
    pub name: String,
    pub platform: String, // "ios" | "android"
    pub signing_pk: String, // base64 Ed25519 32-byte
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push_token: Option<String>,
}

/// Result of a successful pair finalize: everything callers need to persist
/// the device + show a "paired with X" confirmation.
#[derive(Debug, Clone)]
pub struct PairCompletion {
    pub phone_device_id: String,
    pub name: String,
    pub platform: String,
    pub static_pk: [u8; 32],   // phone X25519 (from Noise IK)
    pub signing_pk: [u8; 32],  // phone Ed25519 (from payload)
    pub push_token: Option<String>,
    pub msg2: Vec<u8>,         // bytes to POST to /pair/complete
}

pub struct PendingPair {
    pub raw_code: [u8; 20],
    pub pair_session_id: String,
    pub desktop_device_id: String,
    pub expires_at: i64,
    responder: Option<snow::HandshakeState>,
}

pub fn generate_pairing_code() -> ([u8; 20], String, String) {
    let mut raw = [0u8; 20];
    rand::thread_rng().fill_bytes(&mut raw);
    let display = base32_encode(&raw);
    let commit_bytes = sha256(&raw);
    let commit = B64.encode(commit_bytes);
    (raw, display, commit)
}

pub fn pairing_prologue(raw_code: &[u8]) -> Vec<u8> {
    let hash = sha256(raw_code);
    let mut out = Vec::with_capacity(32 + hash.len());
    out.extend_from_slice(b"verun:pair:v1");
    out.extend_from_slice(&hash);
    out
}

pub fn new_responder(
    keys: &CompanionKeys,
    raw_code: &[u8],
) -> Result<snow::HandshakeState, String> {
    let params: NoiseParams = NOISE_PARAMS
        .parse()
        .map_err(|e: snow::Error| e.to_string())?;
    let prologue = pairing_prologue(raw_code);
    Builder::new(params)
        .local_private_key(&keys.x_secret)
        .prologue(&prologue)
        .build_responder()
        .map_err(|e| e.to_string())
}

impl PendingPair {
    pub fn new(
        desktop_device_id: String,
        raw_code: [u8; 20],
        pair_session_id: String,
        expires_at: i64,
        keys: &CompanionKeys,
    ) -> Result<Self, String> {
        let responder = new_responder(keys, &raw_code)?;
        Ok(Self {
            raw_code,
            pair_session_id,
            desktop_device_id,
            expires_at,
            responder: Some(responder),
        })
    }

    /// Consume the phone's message 1, returning the decrypted payload.
    pub fn consume_msg1(&mut self, msg1: &[u8]) -> Result<Vec<u8>, String> {
        let mut buf = vec![0u8; 1024];
        let resp = self.responder.as_mut().ok_or_else(|| "already_done".to_string())?;
        let n = resp.read_message(msg1, &mut buf).map_err(|e| e.to_string())?;
        buf.truncate(n);
        Ok(buf)
    }

    /// Produce message 2 (includes our static key encrypted to the phone).
    pub fn produce_msg2(&mut self, payload: &[u8]) -> Result<(Vec<u8>, snow::TransportState), String> {
        let mut buf = vec![0u8; 1024];
        let mut resp = self
            .responder
            .take()
            .ok_or_else(|| "already_done".to_string())?;
        let n = resp.write_message(payload, &mut buf).map_err(|e| e.to_string())?;
        buf.truncate(n);
        let transport = resp.into_transport_mode().map_err(|e| e.to_string())?;
        Ok((buf, transport))
    }

    /// Phone's static X25519 pk. Available after `consume_msg1` succeeds —
    /// Noise_IK transmits the initiator static key in message 1.
    pub fn remote_static_pk(&self) -> Option<[u8; 32]> {
        let resp = self.responder.as_ref()?;
        let bytes = resp.get_remote_static()?;
        if bytes.len() != 32 {
            return None;
        }
        let mut out = [0u8; 32];
        out.copy_from_slice(bytes);
        Some(out)
    }

    /// Drive the responder through msg1 -> msg2, parsing the phone's payload
    /// in the middle. Returns everything the caller needs to (a) persist the
    /// device locally and (b) post msg2 to `/pair/complete`. After this
    /// returns Ok, the responder is consumed and `produce_msg2` will fail.
    pub fn finalize(&mut self, msg1: &[u8]) -> Result<PairCompletion, String> {
        let inner = self.consume_msg1(msg1)?;
        let hello: PairHelloPayload = serde_json::from_slice(&inner)
            .map_err(|e| format!("pair_hello_parse: {e}"))?;
        let static_pk = self
            .remote_static_pk()
            .ok_or_else(|| "missing_remote_static".to_string())?;
        let signing_pk_bytes = B64
            .decode(hello.signing_pk.as_bytes())
            .map_err(|e| format!("signing_pk_b64: {e}"))?;
        if signing_pk_bytes.len() != 32 {
            return Err("signing_pk_len".to_string());
        }
        let mut signing_pk = [0u8; 32];
        signing_pk.copy_from_slice(&signing_pk_bytes);
        let (msg2, _transport) = self.produce_msg2(&[])?;
        Ok(PairCompletion {
            phone_device_id: hello.phone_device_id,
            name: hello.name,
            platform: hello.platform,
            static_pk,
            signing_pk,
            push_token: hello.push_token,
            msg2,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey as EdSigning;
    use x25519_dalek::{PublicKey as XPublic, StaticSecret as XSecret};

    fn fresh_companion_keys() -> CompanionKeys {
        let mut x_secret_bytes = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut x_secret_bytes);
        let xs = XSecret::from(x_secret_bytes);
        let xp = XPublic::from(&xs);
        let ed = EdSigning::generate(&mut rand::thread_rng());
        CompanionKeys {
            device_id: "desktop-1".into(),
            x_secret: x_secret_bytes,
            x_public: *xp.as_bytes(),
            ed_secret: ed.to_bytes(),
            ed_public: ed.verifying_key().to_bytes(),
        }
    }

    fn fresh_phone_x_keys() -> ([u8; 32], [u8; 32]) {
        let mut sk = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut sk);
        let secret = XSecret::from(sk);
        let public = XPublic::from(&secret);
        (sk, *public.as_bytes())
    }

    fn build_initiator(
        phone_x_sk: &[u8; 32],
        desktop_x_pk: &[u8; 32],
        raw_code: &[u8],
    ) -> snow::HandshakeState {
        let params: NoiseParams = NOISE_PARAMS.parse().unwrap();
        Builder::new(params)
            .local_private_key(phone_x_sk)
            .remote_public_key(desktop_x_pk)
            .prologue(&pairing_prologue(raw_code))
            .build_initiator()
            .unwrap()
    }

    #[test]
    fn pair_hello_payload_round_trips() {
        let payload = PairHelloPayload {
            phone_device_id: "11111111-2222-3333-4444-555555555555".into(),
            name: "Alice's iPhone".into(),
            platform: "ios".into(),
            signing_pk: B64.encode([7u8; 32]),
            push_token: Some("apns-token".into()),
        };
        let bytes = serde_json::to_vec(&payload).unwrap();
        let parsed: PairHelloPayload = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.phone_device_id, payload.phone_device_id);
        assert_eq!(parsed.platform, "ios");
        assert_eq!(parsed.push_token.as_deref(), Some("apns-token"));
    }

    #[test]
    fn finalize_consumes_msg1_and_returns_phone_keys() {
        let keys = fresh_companion_keys();
        let (raw_code, _display, _commit) = generate_pairing_code();
        let mut pending = PendingPair::new(
            keys.device_id.clone(),
            raw_code,
            "session-1".into(),
            0,
            &keys,
        )
        .unwrap();

        let (phone_x_sk, phone_x_pk) = fresh_phone_x_keys();
        let phone_ed = EdSigning::generate(&mut rand::thread_rng());
        let mut initiator = build_initiator(&phone_x_sk, &keys.x_public, &raw_code);

        let payload = PairHelloPayload {
            phone_device_id: "ph-id".into(),
            name: "Test Phone".into(),
            platform: "ios".into(),
            signing_pk: B64.encode(phone_ed.verifying_key().to_bytes()),
            push_token: None,
        };
        let payload_bytes = serde_json::to_vec(&payload).unwrap();
        let mut msg1 = vec![0u8; 1024];
        let n = initiator.write_message(&payload_bytes, &mut msg1).unwrap();
        msg1.truncate(n);

        let completion = pending.finalize(&msg1).expect("finalize ok");
        assert_eq!(completion.phone_device_id, "ph-id");
        assert_eq!(completion.platform, "ios");
        assert_eq!(completion.static_pk, phone_x_pk);
        assert_eq!(completion.signing_pk, phone_ed.verifying_key().to_bytes());
        assert!(!completion.msg2.is_empty());

        let mut decoded = vec![0u8; 1024];
        let n2 = initiator.read_message(&completion.msg2, &mut decoded).unwrap();
        assert_eq!(n2, 0);
        assert!(initiator.is_handshake_finished());
    }

    #[test]
    fn finalize_rejects_msg1_with_wrong_pairing_code() {
        let keys = fresh_companion_keys();
        let (correct_code, _, _) = generate_pairing_code();
        let (wrong_code, _, _) = generate_pairing_code();
        let mut pending = PendingPair::new(
            keys.device_id.clone(),
            correct_code,
            "session-1".into(),
            0,
            &keys,
        )
        .unwrap();

        let (phone_x_sk, _) = fresh_phone_x_keys();
        let mut initiator = build_initiator(&phone_x_sk, &keys.x_public, &wrong_code);
        let mut msg1 = vec![0u8; 1024];
        let n = initiator.write_message(b"{}", &mut msg1).unwrap();
        msg1.truncate(n);

        assert!(pending.finalize(&msg1).is_err());
    }
}
