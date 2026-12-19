//! Binary routed WebSocket framing shared with `@verun-cloud/crypto/framing`
//! and `apps/relay/src/ws.ts`.
//!
//! Wire format per binary WebSocket message:
//!
//! ```text
//! [ u32 BE peer_id_len | utf8 peer_id | u32 BE payload_len | payload ]
//! ```
//!
//! - Outbound (desktop -> relay): `peer_id` is `toDeviceId`.
//! - Inbound  (relay -> desktop): relay rewrites `peer_id` to authenticated `fromDeviceId`.
//!
//! Inside `payload`, the leading byte is a `WireTag` multiplexing per-connection
//! Noise_IK handshakes and encrypted transport frames:
//! - `0x01` HandshakeMsg1 (phone -> desktop, prologue `"verun:session:v1"`)
//! - `0x02` HandshakeMsg2 (desktop -> phone)
//! - `0x03` Transport     (Noise_IK transport ciphertext of JSON `Frame`)
//! - `0x04` SessionReset  (desktop -> phone: no live Noise state, please re-handshake)

pub const SESSION_PROLOGUE: &[u8] = b"verun:session:v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum WireTag {
    HandshakeMsg1 = 0x01,
    HandshakeMsg2 = 0x02,
    Transport = 0x03,
    SessionReset = 0x04,
}

impl TryFrom<u8> for WireTag {
    type Error = String;
    fn try_from(v: u8) -> Result<Self, Self::Error> {
        match v {
            0x01 => Ok(WireTag::HandshakeMsg1),
            0x02 => Ok(WireTag::HandshakeMsg2),
            0x03 => Ok(WireTag::Transport),
            0x04 => Ok(WireTag::SessionReset),
            other => Err(format!("unknown_wire_tag: 0x{other:02x}")),
        }
    }
}

pub fn encode_session_payload(tag: WireTag, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + body.len());
    out.push(tag as u8);
    out.extend_from_slice(body);
    out
}

pub fn decode_session_payload(payload: &[u8]) -> Result<(WireTag, &[u8]), String> {
    let (&first, rest) = payload
        .split_first()
        .ok_or_else(|| "empty_session_payload".to_string())?;
    let tag = WireTag::try_from(first)?;
    Ok((tag, rest))
}

pub fn encode_routed_frame(peer_device_id: &str, payload: &[u8]) -> Vec<u8> {
    let id_bytes = peer_device_id.as_bytes();
    let mut out = Vec::with_capacity(4 + id_bytes.len() + 4 + payload.len());
    out.extend_from_slice(&(id_bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(id_bytes);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn decode_routed_frame(buf: &[u8]) -> Result<(String, &[u8]), String> {
    if buf.len() < 8 {
        return Err("frame_too_short".to_string());
    }
    let id_len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if buf.len() < 4 + id_len + 4 {
        return Err("truncated_peer_id".to_string());
    }
    let peer_id = std::str::from_utf8(&buf[4..4 + id_len])
        .map_err(|e| format!("invalid_peer_id_utf8: {e}"))?
        .to_string();
    let len_off = 4 + id_len;
    let payload_len =
        u32::from_be_bytes([buf[len_off], buf[len_off + 1], buf[len_off + 2], buf[len_off + 3]])
            as usize;
    let payload_off = len_off + 4;
    if buf.len() < payload_off + payload_len {
        return Err("truncated_payload".to_string());
    }
    Ok((peer_id, &buf[payload_off..payload_off + payload_len]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routed_frame_round_trip() {
        let payload = encode_session_payload(WireTag::Transport, &[1, 2, 3, 4]);
        let bytes = encode_routed_frame("phone-123", &payload);
        let (peer, body) = decode_routed_frame(&bytes).unwrap();
        assert_eq!(peer, "phone-123");
        let (tag, inner) = decode_session_payload(body).unwrap();
        assert_eq!(tag, WireTag::Transport);
        assert_eq!(inner, &[1, 2, 3, 4]);
    }

    #[test]
    fn rejects_truncated_or_unknown_tag() {
        assert!(decode_routed_frame(&[0, 0, 0]).is_err());
        assert!(decode_session_payload(&[]).is_err());
        assert!(decode_session_payload(&[0x99]).is_err());
    }
}
