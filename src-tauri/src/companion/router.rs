//! The relay's side of the companion: pumps the one WebSocket every paired
//! phone shares through its [`PhoneLink`], and falls back to encrypted pushes
//! for phones an event did not reach.

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::{mpsc, watch};

use super::bridge::BridgeEvent;
use super::dispatch::BridgeDeps;
use super::link::{LinkWork, PhoneLink};
use super::paired;
use super::push::{self, IdempotencyCache};
use super::relay::{PushOutcome, RelayClient};
use super::runtime::stopping;
use crate::text::truncate_bytes;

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
                    let input = v.to_string();
                    match truncate_bytes(&input, 140) {
                        start if start.len() < input.len() => format!("{start}…"),
                        _ => input,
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

pub async fn run_router_loop(
    mut link: PhoneLink,
    relay: Arc<RelayClient>,
    outbound: mpsc::Sender<Vec<u8>>,
    mut inbound: mpsc::Receiver<Vec<u8>>,
    mut shutdown: watch::Receiver<bool>,
) {
    let push_cache = Arc::new(IdempotencyCache::default());
    loop {
        tokio::select! {
            biased;
            _ = stopping(&mut shutdown) => return,
            raw = inbound.recv() => {
                let Some(raw) = raw else { return };
                for packet in link.on_inbound(&raw).await.unwrap_or_default() {
                    let _ = outbound.send(packet).await;
                }
            }
            work = link.next_work() => {
                let Some(work) = work else { return };
                let sent = link.perform(&work).await;
                for packet in sent.packets {
                    let _ = outbound.send(packet).await;
                }
                if let LinkWork::Event(event) = work {
                    if matches!(event, BridgeEvent::SessionOutput { .. }) {
                        continue;
                    }
                    let ctx = link.context();
                    let x_secret = ctx.keys.read().await.x_secret;
                    let deps = ctx.deps.clone();
                    let relay = relay.clone();
                    let cache = push_cache.clone();
                    tokio::spawn(async move {
                        dispatch_offline_pushes(
                            &relay,
                            &cache,
                            &deps,
                            &x_secret,
                            &sent.delivered_to,
                            &event,
                        )
                        .await;
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::testing;

    #[tokio::test]
    async fn an_approval_push_sums_up_the_request_in_any_language() {
        let deps = testing::deps(testing::pool().await);
        // Two-byte letters after an odd number of bytes, so a cut at a round
        // number lands inside one.
        let command = format!("a{}", "م".repeat(300));
        let event = BridgeEvent::ToolApprovalRequest {
            payload: serde_json::json!({
                "requestId": "r1",
                "sessionId": "s1",
                "toolName": "Bash",
                "toolInput": { "command": command },
            }),
        };
        let (_, _, _, body) = build_push_for_event(&deps, &event).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let summary = body["toolInputSummary"].as_str().unwrap();
        assert!(summary.starts_with(r#"{"command":"aم"#));
        assert!(summary.ends_with('…') && summary.len() < 150);
    }

    #[tokio::test]
    async fn rate_limit_push_only_fires_when_status_is_rejected() {
        let deps = testing::deps(testing::pool().await);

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
}
