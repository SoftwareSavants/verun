//! Companion binary router: glues the binary relay WS to Noise_IK per-connection
//! sessions, `dispatch_call`, event fanout, and offline encrypted push dispatch.

use std::collections::HashSet;
use std::sync::Arc;

use tauri::AppHandle;
use tokio::sync::{broadcast, mpsc, watch, RwLock};

use super::bridge::{fanout_event, BridgeEvent};
use super::dispatch::{backfill_chunks_for_session, dispatch_call, BridgeDeps};
use super::framing::{
    decode_routed_frame, decode_session_payload, encode_routed_frame, encode_session_payload,
    WireTag,
};
use super::keys::CompanionKeys;
use super::paired;
use super::protocol::Frame;
use super::push::{self, IdempotencyCache};
use super::relay::{PushOutcome, RelayClient};
use super::sessions::PhoneSessions;
use super::subscriptions::{Scope, SubscriptionMap};

#[derive(Debug, PartialEq, Eq)]
pub enum RouterError {
    Framing(String),
    UnknownOrRevokedPeer(String),
    Handshake(String),
    Decrypt(String),
    FrameParse(String),
    UnsupportedInbound(&'static str),
}

/// Process one inbound binary routed frame from the relay.
///
/// Returns zero or more outbound binary routed frames to send back over WS:
/// - `WireTag::HandshakeMsg1`: verifies `from_device_id` is an active paired
///   device, runs Noise_IK responder verifying pinned `static_pk`, installs the
///   session, and returns `[WireTag::HandshakeMsg2]`.
/// - `WireTag::Transport`: if no live session exists for an active paired phone
///   (e.g. desktop restarted), replies `[WireTag::SessionReset]` so the phone
///   immediately re-handshakes; otherwise decrypts and dispatches the `Frame`.
pub async fn route_inbound_binary(
    app: Option<&AppHandle>,
    deps: &BridgeDeps,
    desktop_x_secret: &[u8; 32],
    sessions: &PhoneSessions,
    subs: &SubscriptionMap,
    raw: &[u8],
) -> Result<Vec<Vec<u8>>, RouterError> {
    let (from_device_id, payload) =
        decode_routed_frame(raw).map_err(RouterError::Framing)?;
    let (tag, body) =
        decode_session_payload(payload).map_err(RouterError::Framing)?;

    match tag {
        WireTag::HandshakeMsg1 => {
            let expected_pk = paired::fetch_static_pk(&deps.pool, &from_device_id)
                .await
                .map_err(|e| RouterError::Handshake(e.to_string()))?
                .ok_or_else(|| RouterError::UnknownOrRevokedPeer(from_device_id.clone()))?;

            let msg2 = sessions
                .accept_handshake(&from_device_id, desktop_x_secret, &expected_pk, body)
                .map_err(RouterError::Handshake)?;

            let _ = paired::touch_last_seen(&deps.pool, &from_device_id, crate::task::epoch_ms()).await;

            let resp_payload = encode_session_payload(WireTag::HandshakeMsg2, &msg2);
            Ok(vec![encode_routed_frame(&from_device_id, &resp_payload)])
        }
        WireTag::HandshakeMsg2 | WireTag::SessionReset => {
            Err(RouterError::UnsupportedInbound("responder_only"))
        }
        WireTag::Transport => {
            if !sessions.contains(&from_device_id) {
                // If this is still a legitimately paired phone, tell it to
                // initiate a fresh Noise_IK handshake immediately.
                let is_paired = paired::fetch_static_pk(&deps.pool, &from_device_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some();
                if is_paired {
                    let reset = encode_session_payload(WireTag::SessionReset, &[]);
                    return Ok(vec![encode_routed_frame(&from_device_id, &reset)]);
                }
                return Err(RouterError::UnknownOrRevokedPeer(from_device_id));
            }

            let plain = match sessions.decrypt(&from_device_id, body).await {
                Ok(p) => p,
                Err(e) => {
                    // Noise nonce desync (e.g. dropped frame across a network blip):
                    // drop the wedged session and tell the paired phone to re-handshake
                    // immediately instead of silently swallowing every subsequent RPC.
                    sessions.remove(&from_device_id);
                    let is_paired = paired::fetch_static_pk(&deps.pool, &from_device_id)
                        .await
                        .ok()
                        .flatten()
                        .is_some();
                    if is_paired {
                        let reset = encode_session_payload(WireTag::SessionReset, &[]);
                        return Ok(vec![encode_routed_frame(&from_device_id, &reset)]);
                    }
                    return Err(RouterError::Decrypt(e));
                }
            };
            let frame: Frame = serde_json::from_slice(&plain)
                .map_err(|e| RouterError::FrameParse(e.to_string()))?;

            let mut out = Vec::new();
            match frame {
                Frame::Subscribe {
                    kind,
                    task_id,
                    session_id,
                } => {
                    let scope = SubscriptionMap::from_subscribe(kind, task_id, session_id.clone())
                        .map_err(|e| RouterError::FrameParse(e.to_string()))?;
                    let session_for_backfill = match &scope {
                        Scope::Session(s) => Some(s.clone()),
                        _ => None,
                    };
                    subs.set(from_device_id.clone(), scope);
                    if let Some(sid) = session_for_backfill {
                        let chunks = backfill_chunks_for_session(&deps.pool, &sid)
                            .await
                            .map_err(RouterError::FrameParse)?;
                        for bf in chunks {
                            if let Some(pkt) = encrypt_frame_for(sessions, &from_device_id, &bf).await {
                                out.push(pkt);
                            }
                        }
                    }
                }
                Frame::Unsubscribe => {
                    subs.clear(&from_device_id);
                }
                Frame::Call {
                    call_id,
                    command,
                    args,
                } => {
                    let result = match dispatch_call(app, deps, command, args).await {
                        Ok(data) => Frame::Result {
                            call_id,
                            ok: true,
                            data: Some(data),
                            error: None,
                        },
                        Err(error) => Frame::Result {
                            call_id,
                            ok: false,
                            data: None,
                            error: Some(error),
                        },
                    };
                    if let Some(pkt) = encrypt_frame_for(sessions, &from_device_id, &result).await {
                        out.push(pkt);
                    }
                }
                Frame::PushTokenUpdate { token, platform: _ } => {
                    let _ = paired::set_push_token(&deps.pool, &from_device_id, Some(&token)).await;
                }
                Frame::Event { .. } => return Err(RouterError::UnsupportedInbound("event")),
                Frame::Result { .. } => return Err(RouterError::UnsupportedInbound("result")),
                Frame::Backfill { .. } => return Err(RouterError::UnsupportedInbound("backfill")),
            }
            Ok(out)
        }
    }
}

pub async fn route_outbound_event(
    deps: &BridgeDeps,
    sessions: &PhoneSessions,
    subs: &SubscriptionMap,
    event: &BridgeEvent,
) -> (Vec<Vec<u8>>, HashSet<String>) {
    let pairs = fanout_event(event, subs, &deps.pool).await;
    let mut out = Vec::with_capacity(pairs.len());
    let mut delivered_to = HashSet::new();
    for (phone_id, frame) in pairs {
        if let Some(pkt) = encrypt_frame_for(sessions, &phone_id, &frame).await {
            delivered_to.insert(phone_id);
            out.push(pkt);
        }
    }
    (out, delivered_to)
}

async fn encrypt_frame_for(
    sessions: &PhoneSessions,
    phone_device_id: &str,
    frame: &Frame,
) -> Option<Vec<u8>> {
    let plain = serde_json::to_vec(frame).ok()?;
    match sessions.encrypt(phone_device_id, &plain).await {
        Ok(ct) => {
            let payload = encode_session_payload(WireTag::Transport, &ct);
            Some(encode_routed_frame(phone_device_id, &payload))
        }
        Err(_) => {
            // Never let an oversized Frame::Result silently vanish and hang the
            // mobile RPC for 15 seconds — return a compact error frame instead.
            if let Frame::Result { call_id, .. } = frame {
                let fallback = Frame::Result {
                    call_id: call_id.clone(),
                    ok: false,
                    data: None,
                    error: Some("response_too_large".to_string()),
                };
                let fb_plain = serde_json::to_vec(&fallback).ok()?;
                let ct = sessions.encrypt(phone_device_id, &fb_plain).await.ok()?;
                let payload = encode_session_payload(WireTag::Transport, &ct);
                return Some(encode_routed_frame(phone_device_id, &payload));
            }
            None
        }
    }
}

/// Build an encrypted push notification payload for high-priority events
/// (approvals, session done/error, rate limits). Returns
/// `(kind, time_sensitive, idempotency_key, json_bytes)`.
async fn build_push_for_event(
    deps: &BridgeDeps,
    event: &BridgeEvent,
) -> Option<(&'static str, bool, String, Vec<u8>)> {
    match event {
        BridgeEvent::ToolApprovalRequest { payload } => {
            let request_id = payload.get("requestId")?.as_str()?;
            let session_id = payload.get("sessionId")?.as_str()?;
            let tool_name = payload
                .get("toolName")
                .and_then(|v| v.as_str())
                .unwrap_or("tool");
            let summary = payload
                .get("toolInput")
                .map(|v| {
                    let s = v.to_string();
                    if s.len() > 140 {
                        format!("{}…", &s[..140])
                    } else {
                        s
                    }
                })
                .unwrap_or_default();
            let (task_id, task_name) = lookup_session_task_info(deps, session_id).await;
            let body = serde_json::json!({
                "kind": "approval",
                "requestId": request_id,
                "sessionId": session_id,
                "taskId": task_id,
                "toolName": tool_name,
                "toolInputSummary": summary,
                "taskName": task_name,
            });
            Some((
                "approval",
                true,
                format!("approval:{request_id}"),
                serde_json::to_vec(&body).ok()?,
            ))
        }
        BridgeEvent::SessionStatus { payload } => {
            let session_id = payload.get("sessionId")?.as_str()?;
            let status = payload.get("status")?.as_str()?;
            if status != "done" && status != "error" {
                return None;
            }
            let (task_id, task_name) = lookup_session_task_info(deps, session_id).await;
            let ts_bucket = crate::task::epoch_ms() / 5_000;
            if status == "error" {
                let err = payload
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Session failed");
                let body = serde_json::json!({
                    "kind": "session_error",
                    "sessionId": session_id,
                    "taskId": task_id,
                    "error": err,
                    "taskName": task_name,
                });
                Some((
                    "session_error",
                    true,
                    format!("session_error:{session_id}:{ts_bucket}"),
                    serde_json::to_vec(&body).ok()?,
                ))
            } else {
                let body = serde_json::json!({
                    "kind": "session_done",
                    "sessionId": session_id,
                    "taskId": task_id,
                    "status": status,
                    "taskName": task_name,
                });
                Some((
                    "session_done",
                    false,
                    format!("session_done:{session_id}:{ts_bucket}"),
                    serde_json::to_vec(&body).ok()?,
                ))
            }
        }
        BridgeEvent::RateLimitInfo { payload } => {
            // Claude emits `rate_limit_event` with `status: "allowed"` on every
            // normal turn as quota-window telemetry. Only notify when a request
            // is actually rejected by a rate limit.
            if payload.get("status").and_then(|v| v.as_str()) != Some("rejected") {
                return None;
            }
            let session_id = payload.get("sessionId")?.as_str()?;
            let account_key = payload
                .get("accountKey")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(session_id);
            let resets_at = payload.get("resetsAt").and_then(|v| v.as_i64()).unwrap_or(0);
            let body = serde_json::json!({
                "kind": "rate_limit",
                "sessionId": session_id,
                "info": payload,
            });
            Some((
                "rate_limit",
                false,
                format!("rate_limit:{account_key}:{resets_at}"),
                serde_json::to_vec(&body).ok()?,
            ))
        }
        _ => None,
    }
}

async fn lookup_session_task_info(deps: &BridgeDeps, session_id: &str) -> (String, Option<String>) {
    let Ok(Some(session)) = crate::db::get_session(&deps.pool, session_id).await else {
        return (String::new(), None);
    };
    let task_name = crate::db::get_task(&deps.pool, &session.task_id)
        .await
        .ok()
        .flatten()
        .and_then(|t| t.name);
    (session.task_id, task_name)
}

async fn dispatch_offline_pushes(
    relay: &RelayClient,
    cache: &IdempotencyCache,
    deps: &BridgeDeps,
    desktop_x_secret: &[u8; 32],
    delivered_online: &HashSet<String>,
    event: &BridgeEvent,
) {
    let Some((kind, time_sensitive, idem_key, plaintext)) =
        build_push_for_event(deps, event).await
    else {
        return;
    };
    let Ok(targets) = paired::list_push_targets(&deps.pool).await else {
        return;
    };
    for target in targets {
        if delivered_online.contains(&target.id) {
            continue;
        }
        if let Ok(PushOutcome::DeadToken) = push::dispatch(
            relay,
            cache,
            desktop_x_secret,
            &target.id,
            &target.static_pk,
            kind,
            &plaintext,
            time_sensitive,
            &idem_key,
        )
        .await
        {
            let _ = paired::set_push_token(&deps.pool, &target.id, None).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_router_loop(
    app: AppHandle,
    deps: BridgeDeps,
    keys: Arc<RwLock<CompanionKeys>>,
    relay: Arc<RelayClient>,
    sessions: PhoneSessions,
    subs: Arc<SubscriptionMap>,
    outbound: mpsc::Sender<Vec<u8>>,
    mut inbound: mpsc::Receiver<Vec<u8>>,
    mut bridge_rx: broadcast::Receiver<BridgeEvent>,
    mut shutdown: watch::Receiver<bool>,
) {
    let push_cache = Arc::new(IdempotencyCache::default());
    // Spawned RPC / backfill workers send completed `(phone_id, frames)` back
    // here so ALL Noise encryption stays strictly serialized on this loop in
    // exact outbound send order (preventing nonce races AND head-of-line stalls).
    let (reply_tx, mut reply_rx) = mpsc::channel::<(String, Vec<Frame>)>(256);

    loop {
        tokio::select! {
            biased;
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
            }
            reply = reply_rx.recv() => {
                if let Some((phone_id, frames)) = reply {
                    for frame in frames {
                        if let Some(pkt) = encrypt_frame_for(&sessions, &phone_id, &frame).await {
                            let _ = outbound.send(pkt).await;
                        }
                    }
                }
            }
            bin = inbound.recv() => {
                let Some(bin) = bin else { return; };
                let Ok((from_device_id, payload)) = decode_routed_frame(&bin) else {
                    continue;
                };
                let Ok((tag, body)) = decode_session_payload(payload) else {
                    continue;
                };
                match tag {
                    WireTag::HandshakeMsg1 => {
                        let x_secret = keys.read().await.x_secret;
                        if let Ok(Some(expected_pk)) =
                            paired::fetch_static_pk(&deps.pool, &from_device_id).await
                        {
                            if let Ok(msg2) = sessions.accept_handshake(
                                &from_device_id,
                                &x_secret,
                                &expected_pk,
                                body,
                            ) {
                                let _ = paired::touch_last_seen(
                                    &deps.pool,
                                    &from_device_id,
                                    crate::task::epoch_ms(),
                                )
                                .await;
                                let resp_payload =
                                    encode_session_payload(WireTag::HandshakeMsg2, &msg2);
                                let _ = outbound
                                    .send(encode_routed_frame(&from_device_id, &resp_payload))
                                    .await;
                            }
                        }
                    }
                    WireTag::Transport => {
                        if !sessions.contains(&from_device_id) {
                            let is_paired =
                                paired::fetch_static_pk(&deps.pool, &from_device_id)
                                    .await
                                    .ok()
                                    .flatten()
                                    .is_some();
                            if is_paired {
                                let reset = encode_session_payload(WireTag::SessionReset, &[]);
                                let _ = outbound
                                    .send(encode_routed_frame(&from_device_id, &reset))
                                    .await;
                            }
                            continue;
                        }
                        let plain = match sessions.decrypt(&from_device_id, body).await {
                            Ok(p) => p,
                            Err(_) => {
                                sessions.remove(&from_device_id);
                                let is_paired =
                                    paired::fetch_static_pk(&deps.pool, &from_device_id)
                                        .await
                                        .ok()
                                        .flatten()
                                        .is_some();
                                if is_paired {
                                    let reset = encode_session_payload(WireTag::SessionReset, &[]);
                                    let _ = outbound
                                        .send(encode_routed_frame(&from_device_id, &reset))
                                        .await;
                                }
                                continue;
                            }
                        };
                        let Ok(frame) = serde_json::from_slice::<Frame>(&plain) else {
                            continue;
                        };
                        match frame {
                            Frame::Subscribe {
                                kind,
                                task_id,
                                session_id,
                            } => {
                                if let Ok(scope) =
                                    SubscriptionMap::from_subscribe(kind, task_id, session_id)
                                {
                                    let backfill_sid = match &scope {
                                        Scope::Session(s) => Some(s.clone()),
                                        _ => None,
                                    };
                                    subs.set(from_device_id.clone(), scope);
                                    if let Some(sid) = backfill_sid {
                                        let pool = deps.pool.clone();
                                        let tx = reply_tx.clone();
                                        let peer = from_device_id.clone();
                                        tokio::spawn(async move {
                                            if let Ok(chunks) =
                                                backfill_chunks_for_session(&pool, &sid).await
                                            {
                                                let _ = tx.send((peer, chunks)).await;
                                            }
                                        });
                                    }
                                }
                            }
                            Frame::Unsubscribe => {
                                subs.clear(&from_device_id);
                            }
                            Frame::Call {
                                call_id,
                                command,
                                args,
                            } => {
                                let app_c = app.clone();
                                let deps_c = deps.clone();
                                let tx = reply_tx.clone();
                                let peer = from_device_id.clone();
                                tokio::spawn(async move {
                                    let result =
                                        match dispatch_call(Some(&app_c), &deps_c, command, args)
                                            .await
                                        {
                                            Ok(data) => Frame::Result {
                                                call_id,
                                                ok: true,
                                                data: Some(data),
                                                error: None,
                                            },
                                            Err(error) => Frame::Result {
                                                call_id,
                                                ok: false,
                                                data: None,
                                                error: Some(error),
                                            },
                                        };
                                    let _ = tx.send((peer, vec![result])).await;
                                });
                            }
                            Frame::PushTokenUpdate { token, platform: _ } => {
                                let pool = deps.pool.clone();
                                let peer = from_device_id.clone();
                                tokio::spawn(async move {
                                    let _ = paired::set_push_token(&pool, &peer, Some(&token)).await;
                                });
                            }
                            _ => {}
                        }
                    }
                    WireTag::HandshakeMsg2 | WireTag::SessionReset => {}
                }
            }
            ev = bridge_rx.recv() => {
                let ev = match ev {
                    Ok(ev) => ev,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let (packets, delivered) = route_outbound_event(&deps, &sessions, &subs, &ev).await;
                for pkt in packets {
                    let _ = outbound.send(pkt).await;
                }
                let relay_c = relay.clone();
                let cache_c = push_cache.clone();
                let deps_c = deps.clone();
                let x_secret = keys.read().await.x_secret;
                tokio::spawn(async move {
                    dispatch_offline_pushes(
                        &relay_c,
                        &cache_c,
                        &deps_c,
                        &x_secret,
                        &delivered,
                        &ev,
                    )
                    .await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::framing::SESSION_PROLOGUE;
    use crate::companion::protocol::{PhoneCommand, SubscribeKind};
    use crate::companion::sessions::NOISE_PARAMS;
    use snow::{params::NoiseParams, Builder};
    use x25519_dalek::{PublicKey as XPublic, StaticSecret as XSecret};

    async fn fake_deps() -> BridgeDeps {
        let pool = sqlx::sqlite::SqlitePool::connect("sqlite::memory:")
            .await
            .unwrap();
        for m in crate::db::migrations() {
            sqlx::query(m.sql).execute(&pool).await.unwrap();
        }
        let (db_tx, _db_rx) = tokio::sync::mpsc::channel(16);
        BridgeDeps {
            pool,
            db_tx,
            active: crate::task::new_active_map(),
            pending_approvals: crate::task::new_pending_approvals(),
            pending_approval_meta: crate::task::new_pending_approval_meta(),
            pending_control: crate::task::new_pending_control_responses(),
            pty_map: crate::pty::new_active_pty_map(),
            hook_pty_map: crate::task::new_hook_pty_map(),
            setup_in_progress: crate::task::new_setup_in_progress(),
            app_data_dir: None,
            pending_uploads: Default::default(),
            peer_label: Arc::from("test"),
        }
    }

    #[tokio::test]
    async fn full_binary_handshake_call_and_session_reset_round_trip() {
        let deps = fake_deps().await;
        let desktop_sk = [4u8; 32];
        let desktop_pk = *XPublic::from(&XSecret::from(desktop_sk)).as_bytes();
        let phone_sk = [3u8; 32];
        let phone_pk = *XPublic::from(&XSecret::from(phone_sk)).as_bytes();

        paired::insert(
            &deps.pool,
            "phone-1",
            "iPhone",
            "ios",
            &phone_pk,
            &[9u8; 32],
            1000,
            None,
        )
        .await
        .unwrap();

        let sessions = PhoneSessions::new();
        let subs = SubscriptionMap::new();

        // 1. If phone sends Transport before desktop has a session, desktop returns SessionReset.
        let orphan = encode_routed_frame("phone-1", &encode_session_payload(WireTag::Transport, &[1, 2, 3]));
        let reset_out = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &orphan)
            .await
            .unwrap();
        assert_eq!(reset_out.len(), 1);
        let (to, payload) = decode_routed_frame(&reset_out[0]).unwrap();
        assert_eq!(to, "phone-1");
        let (tag, body) = decode_session_payload(payload).unwrap();
        assert_eq!(tag, WireTag::SessionReset);
        assert!(body.is_empty());

        // 2. Phone initiates Noise_IK HandshakeMsg1.
        let params: NoiseParams = NOISE_PARAMS.parse().unwrap();
        let mut init = Builder::new(params)
            .local_private_key(&phone_sk)
            .remote_public_key(&desktop_pk)
            .prologue(SESSION_PROLOGUE)
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 256];
        let n1 = init.write_message(br#"{"v":1}"#, &mut msg1).unwrap();
        msg1.truncate(n1);

        let hs_in = encode_routed_frame("phone-1", &encode_session_payload(WireTag::HandshakeMsg1, &msg1));
        let hs_out = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &hs_in)
            .await
            .unwrap();
        assert_eq!(hs_out.len(), 1);
        let (_, resp_payload) = decode_routed_frame(&hs_out[0]).unwrap();
        let (tag2, msg2) = decode_session_payload(resp_payload).unwrap();
        assert_eq!(tag2, WireTag::HandshakeMsg2);
        let mut out_buf = vec![0u8; 256];
        init.read_message(msg2, &mut out_buf).unwrap();
        let mut phone_transport = init.into_transport_mode().unwrap();

        // 3. Phone sends encrypted Call::ListProjects.
        let call_bytes = serde_json::to_vec(&Frame::Call {
            call_id: "c1".into(),
            command: PhoneCommand::ListProjects,
            args: serde_json::json!({}),
        })
        .unwrap();
        let mut ct = vec![0u8; call_bytes.len() + 64];
        let cn = phone_transport.write_message(&call_bytes, &mut ct).unwrap();
        ct.truncate(cn);

        let call_in = encode_routed_frame("phone-1", &encode_session_payload(WireTag::Transport, &ct));
        let call_out = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &call_in)
            .await
            .unwrap();
        assert_eq!(call_out.len(), 1);
        let (_, res_payload) = decode_routed_frame(&call_out[0]).unwrap();
        let (res_tag, res_ct) = decode_session_payload(res_payload).unwrap();
        assert_eq!(res_tag, WireTag::Transport);
        let mut pt = vec![0u8; res_ct.len()];
        let pn = phone_transport.read_message(res_ct, &mut pt).unwrap();
        let reply: Frame = serde_json::from_slice(&pt[..pn]).unwrap();
        match reply {
            Frame::Result { call_id, ok, data, .. } => {
                assert_eq!(call_id, "c1");
                assert!(ok);
                assert_eq!(data, Some(serde_json::json!([])));
            }
            other => panic!("expected Result, got {other:?}"),
        }

        // 4. Phone subscribes to session -> receives encrypted Backfill.
        let sub_bytes = serde_json::to_vec(&Frame::Subscribe {
            kind: SubscribeKind::Session,
            task_id: None,
            session_id: Some("s1".into()),
        })
        .unwrap();
        let mut sct = vec![0u8; sub_bytes.len() + 64];
        let sn = phone_transport.write_message(&sub_bytes, &mut sct).unwrap();
        sct.truncate(sn);
        let sub_in = encode_routed_frame("phone-1", &encode_session_payload(WireTag::Transport, &sct));
        let sub_out = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &sub_in)
            .await
            .unwrap();
        assert_eq!(sub_out.len(), 1);
    }

    #[tokio::test]
    async fn revoked_phone_is_rejected_on_handshake() {
        let deps = fake_deps().await;
        let desktop_sk = [4u8; 32];
        let desktop_pk = *XPublic::from(&XSecret::from(desktop_sk)).as_bytes();
        let phone_sk = [3u8; 32];
        let phone_pk = *XPublic::from(&XSecret::from(phone_sk)).as_bytes();

        paired::insert(&deps.pool, "phone-rev", "Old", "ios", &phone_pk, &[1; 32], 0, None)
            .await
            .unwrap();
        paired::revoke(&deps.pool, "phone-rev", 5).await.unwrap();

        let params: NoiseParams = NOISE_PARAMS.parse().unwrap();
        let mut init = Builder::new(params)
            .local_private_key(&phone_sk)
            .remote_public_key(&desktop_pk)
            .prologue(SESSION_PROLOGUE)
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 256];
        let n = init.write_message(&[], &mut msg1).unwrap();
        msg1.truncate(n);

        let sessions = PhoneSessions::new();
        let subs = SubscriptionMap::new();
        let raw = encode_routed_frame("phone-rev", &encode_session_payload(WireTag::HandshakeMsg1, &msg1));
        let err = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &raw)
            .await
            .unwrap_err();
        assert_eq!(err, RouterError::UnknownOrRevokedPeer("phone-rev".into()));
    }

    #[tokio::test]
    async fn rate_limit_push_only_fires_when_status_is_rejected() {
        let deps = fake_deps().await;

        // Routine Claude turn telemetry (`status: "allowed"`, even with `overageStatus: "rejected"`)
        // must NOT send a push notification.
        for payload in [
            serde_json::json!({
                "sessionId": "s1",
                "accountKey": "default:claude",
                "status": "allowed",
                "resetsAt": 1_700_000_000,
                "overageStatus": "rejected",
                "isUsingOverage": false,
            }),
            serde_json::json!({
                "sessionId": "s1",
                "accountKey": "default:claude",
                "status": "allowed_warning",
                "resetsAt": 1_700_000_000,
            }),
            serde_json::json!({
                "sessionId": "s1",
                "accountKey": "default:claude",
                "resetsAt": 1_700_000_000,
            }),
        ] {
            let ev = BridgeEvent::RateLimitInfo { payload };
            assert!(
                build_push_for_event(&deps, &ev).await.is_none(),
                "expected no push for non-rejected rate_limit_event"
            );
        }

        // Only an actual rejected rate limit triggers a push, deduplicated per account+reset.
        let rejected = BridgeEvent::RateLimitInfo {
            payload: serde_json::json!({
                "sessionId": "s1",
                "accountKey": "acct-1",
                "status": "rejected",
                "resetsAt": 1_700_000_000,
            }),
        };
        let (kind, _, idem_key, _) = build_push_for_event(&deps, &rejected)
            .await
            .expect("rejected rate limit must trigger push");
        assert_eq!(kind, "rate_limit");
        assert_eq!(idem_key, "rate_limit:acct-1:1700000000");
    }

    #[tokio::test]
    async fn corrupt_ciphertext_triggers_session_reset_for_paired_phone() {
        let deps = fake_deps().await;
        let desktop_sk = [4u8; 32];
        let desktop_pk = *XPublic::from(&XSecret::from(desktop_sk)).as_bytes();
        let phone_sk = [3u8; 32];
        let phone_pk = *XPublic::from(&XSecret::from(phone_sk)).as_bytes();

        paired::insert(
            &deps.pool,
            "phone-1",
            "iPhone",
            "ios",
            &phone_pk,
            &[9u8; 32],
            1000,
            None,
        )
        .await
        .unwrap();

        let sessions = PhoneSessions::new();
        let subs = SubscriptionMap::new();

        // Establish a real Noise session first.
        let params: NoiseParams = NOISE_PARAMS.parse().unwrap();
        let mut init = Builder::new(params)
            .local_private_key(&phone_sk)
            .remote_public_key(&desktop_pk)
            .prologue(SESSION_PROLOGUE)
            .build_initiator()
            .unwrap();
        let mut msg1 = vec![0u8; 256];
        let n = init.write_message(&[], &mut msg1).unwrap();
        msg1.truncate(n);
        let raw_hs = encode_routed_frame("phone-1", &encode_session_payload(WireTag::HandshakeMsg1, &msg1));
        route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &raw_hs)
            .await
            .unwrap();
        assert!(sessions.contains("phone-1"));

        // Now send desynced / corrupted ciphertext -> Desktop must recover via SessionReset.
        let bad = encode_routed_frame(
            "phone-1",
            &encode_session_payload(WireTag::Transport, &[0xdeu8; 32]),
        );
        let resp = route_inbound_binary(None, &deps, &desktop_sk, &sessions, &subs, &bad)
            .await
            .expect("decrypt desync for paired phone must return SessionReset");
        assert_eq!(resp.len(), 1);
        let (_, payload) = decode_routed_frame(&resp[0]).unwrap();
        let (tag, _) = decode_session_payload(payload).unwrap();
        assert_eq!(tag, WireTag::SessionReset);
        assert!(!sessions.contains("phone-1"));
    }
}
