//! Event bridge: subscribes to the same Tauri emit events the frontend
//! consumes, and exposes a cross-process channel for forwarding them to
//! paired phones via the relay.
//!
//! For MVP the transport is a thin stub: we keep an in-memory tokio broadcast
//! channel. A future commit wires this into the relay WS client.

use std::collections::HashMap;

use sqlx::sqlite::SqlitePool;
use tauri::{AppHandle, Listener};
use tokio::sync::broadcast;

use super::dispatch::{chunk_items, clip_approval, json_len, MAX_PAGE_RESULT_BYTES};
use super::protocol::{EventKind, Frame};
use super::subscriptions::{LinkId, SubscriptionMap};

#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind")]
pub enum BridgeEvent {
    #[serde(rename = "session-output")]
    SessionOutput { session_id: String, payload: serde_json::Value },
    #[serde(rename = "session-status")]
    SessionStatus { payload: serde_json::Value },
    #[serde(rename = "session-name")]
    SessionName { payload: serde_json::Value },
    #[serde(rename = "task-name")]
    TaskName { payload: serde_json::Value },
    #[serde(rename = "task-created")]
    TaskCreated { payload: serde_json::Value },
    /// Phone task lists go stale without this — emitted on both delete
    /// (`reason: "deleted"`) and archive (`reason: "archived"`). The
    /// `taskId` payload field is required for fanout to find subscribers.
    #[serde(rename = "task-removed")]
    TaskRemoved { payload: serde_json::Value },
    #[serde(rename = "tool-approval-request")]
    ToolApprovalRequest { payload: serde_json::Value },
    #[serde(rename = "rate-limit-info")]
    RateLimitInfo { payload: serde_json::Value },
    #[serde(rename = "policy-auto-approved")]
    PolicyAutoApproved { payload: serde_json::Value },
    #[serde(rename = "session-aborted")]
    SessionAborted { payload: serde_json::Value },
}

#[derive(Clone)]
pub struct Bridge {
    pub tx: broadcast::Sender<BridgeEvent>,
}

impl Bridge {
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(1024);
        Self { tx }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BridgeEvent> {
        self.tx.subscribe()
    }

    /// Wire up Tauri event listeners. Safe to call on startup.
    pub fn install(&self, app: &AppHandle) {
        type Wrap = fn(serde_json::Value) -> BridgeEvent;
        let forwards: &[(&str, Wrap)] = &[
            ("session-status", |p| BridgeEvent::SessionStatus { payload: p }),
            ("session-name", |p| BridgeEvent::SessionName { payload: p }),
            ("task-name", |p| BridgeEvent::TaskName { payload: p }),
            ("task-created", |p| BridgeEvent::TaskCreated { payload: p }),
            ("task-removed", |p| BridgeEvent::TaskRemoved { payload: p }),
            ("tool-approval-request", |p| BridgeEvent::ToolApprovalRequest { payload: p }),
            ("rate-limit-info", |p| BridgeEvent::RateLimitInfo { payload: p }),
            ("policy-auto-approved", |p| BridgeEvent::PolicyAutoApproved { payload: p }),
            ("session-aborted", |p| BridgeEvent::SessionAborted { payload: p }),
        ];
        for (name, wrap) in forwards {
            let tx = self.tx.clone();
            let wrap = *wrap;
            let name = *name;
            app.listen(name, move |ev| {
                let json: serde_json::Value = serde_json::from_str(ev.payload()).unwrap_or(serde_json::Value::Null);
                let _ = tx.send(wrap(json));
            });
        }

        // session-output needs to carry the session_id explicitly because
        // the frontend payload structure puts items under sessionId. Normalize
        // items here too so desktop-only variants (like agentProgress) never
        // leak as raw JSON in live mobile streams.
        let tx = self.tx.clone();
        app.listen("session-output", move |ev| {
            let mut json: serde_json::Value =
                serde_json::from_str(ev.payload()).unwrap_or(serde_json::Value::Null);
            let session_id = json
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(items) = json.get("items").and_then(|v| v.as_array()) {
                let normalized: Vec<serde_json::Value> = items
                    .iter()
                    .filter_map(|it| super::dispatch::normalize_output_item(it.clone()))
                    .collect();
                if normalized.is_empty() {
                    return;
                }
                if let Some(obj) = json.as_object_mut() {
                    obj.insert("items".into(), serde_json::Value::Array(normalized));
                }
            }
            let _ = tx.send(BridgeEvent::SessionOutput {
                session_id,
                payload: json,
            });
        });

        // Bridge Claude terminal activity phases (`session-activity`) into
        // `session-status` so terminal-mode tasks reflect live working/idle
        // state in mobile UI mode.
        let tx = self.tx.clone();
        app.listen("session-activity", move |ev| {
            let json: serde_json::Value =
                serde_json::from_str(ev.payload()).unwrap_or(serde_json::Value::Null);
            let Some(session_id) = json.get("sessionId").and_then(|v| v.as_str()) else {
                return;
            };
            let phase = json.get("phase").and_then(|v| v.as_str()).unwrap_or("");
            let status = match phase {
                "working" | "waiting" => "running",
                "failed" => "error",
                "idle" | "ended" => "idle",
                _ => return,
            };
            let _ = tx.send(BridgeEvent::SessionStatus {
                payload: serde_json::json!({
                    "sessionId": session_id,
                    "status": status,
                }),
            });
        });
    }
}

impl Default for Bridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Best-effort task lookup for a session. Returns `None` for sessions the
/// caller doesn't recognize (e.g. an event for a session that closed before
/// the lookup ran). Errors are silently treated as `None` so a flaky DB
/// doesn't drop the routing decision entirely — task-scoped subscribers
/// just won't get the event for that one tick.
async fn task_id_for_session(pool: &SqlitePool, session_id: &str) -> Option<String> {
    crate::db::get_session(pool, session_id)
        .await
        .ok()
        .flatten()
        .map(|s| s.task_id)
}

/// Collects rapid `session-output` deltas per session so a streaming turn costs
/// a few frames, encryptions and mobile renders instead of one per delta.
#[derive(Debug, Default)]
pub struct OutputBatcher {
    sessions: HashMap<String, PendingOutput>,
}

#[derive(Debug, Default)]
struct PendingOutput {
    items: Vec<serde_json::Value>,
    bytes: usize,
    holds: usize,
}

/// A batch must fit one Noise message. A frame that doesn't is dropped whole.
const MAX_OUTPUT_BATCH_BYTES: usize = 32 * 1024;

impl OutputBatcher {
    /// Queue `items`. Returns true when the session has enough to send without
    /// waiting for the next flush.
    pub fn push(&mut self, session_id: &str, items: &[serde_json::Value]) -> bool {
        if items.is_empty() {
            return false;
        }
        let pending = self.sessions.entry(session_id.to_string()).or_default();
        for item in items {
            pending.bytes += json_len(item);
            pending.items.push(item.clone());
        }
        pending.holds == 0 && pending.bytes >= MAX_OUTPUT_BATCH_BYTES
    }

    /// Keep a session's output queued until the matching [`Self::release`]. A
    /// backfill replaces the phone's whole transcript, so output streamed
    /// while one loads has to follow it.
    pub fn hold(&mut self, session_id: &str) {
        self.sessions.entry(session_id.to_string()).or_default().holds += 1;
    }

    pub fn release(&mut self, session_id: &str) {
        if let Some(pending) = self.sessions.get_mut(session_id) {
            pending.holds = pending.holds.saturating_sub(1);
            if pending.holds == 0 && pending.items.is_empty() {
                self.sessions.remove(session_id);
            }
        }
    }

    pub fn has_ready(&self) -> bool {
        self.sessions.values().any(|pending| pending.holds == 0)
    }

    /// Take a session's output, oldest first, in batches that each fit a frame.
    /// Empty while the session is held.
    pub fn take(&mut self, session_id: &str) -> Vec<Vec<serde_json::Value>> {
        match self.sessions.get(session_id) {
            Some(pending) if pending.holds == 0 => {}
            _ => return Vec::new(),
        }
        let pending = self.sessions.remove(session_id).unwrap_or_default();
        chunk_items(pending.items, MAX_OUTPUT_BATCH_BYTES)
    }

    /// [`Self::take`] for every session that isn't held.
    pub fn take_ready(&mut self) -> Vec<(String, Vec<Vec<serde_json::Value>>)> {
        let ready: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, pending)| pending.holds == 0)
            .map(|(session_id, _)| session_id.clone())
            .collect();
        ready
            .into_iter()
            .map(|session_id| {
                let batches = self.take(&session_id);
                (session_id, batches)
            })
            .collect()
    }
}

/// Extract `sessionId` for session-scoped events so pending batched output can
/// be flushed before status transitions, approvals, or aborts.
pub fn event_session_id(ev: &BridgeEvent) -> Option<&str> {
    match ev {
        BridgeEvent::SessionOutput { session_id, .. } => Some(session_id.as_str()),
        BridgeEvent::SessionStatus { payload }
        | BridgeEvent::SessionName { payload }
        | BridgeEvent::SessionAborted { payload }
        | BridgeEvent::ToolApprovalRequest { payload }
        | BridgeEvent::PolicyAutoApproved { payload }
        | BridgeEvent::RateLimitInfo { payload } => pick_session_id(payload),
        BridgeEvent::TaskName { .. }
        | BridgeEvent::TaskCreated { .. }
        | BridgeEvent::TaskRemoved { .. } => None,
    }
}

fn pick_session_id(payload: &serde_json::Value) -> Option<&str> {
    payload.get("sessionId").and_then(|v| v.as_str())
}

fn pick_task_id(payload: &serde_json::Value) -> Option<&str> {
    payload.get("taskId").and_then(|v| v.as_str())
}

/// Resolve a `BridgeEvent` to the set of `(phone_device_id, Frame::Event)`
/// pairs that should go out over `link`, given current subscriptions. The wire frame is
/// constructed once per event and cloned per recipient — cheap because the
/// payload is already a `serde_json::Value`.
///
/// Routing rules:
/// - `session-*` and `tool-approval-request` and `policy-auto-approved` and
///   `rate-limit-info`: filter by `Session(s)` or `Task(t)` where the session
///   belongs to `t`. Dashboard subscribers do NOT get session-scoped traffic.
/// - `task-name`, `task-created`: filter by `Task(t)` plus all dashboard
///   subscribers (they're following the task list).
pub async fn fanout_event(
    event: &BridgeEvent,
    link: LinkId,
    subs: &SubscriptionMap,
    pool: &SqlitePool,
) -> Vec<(String, Frame)> {
    let (kind, payload, recipients) = match event {
        BridgeEvent::SessionOutput { session_id, payload } => {
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session(link, session_id, task_id.as_deref());
            (EventKind::SessionOutput, payload, r)
        }
        BridgeEvent::SessionStatus { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session_or_dashboard(link, session_id, task_id.as_deref());
            (EventKind::SessionStatus, payload, r)
        }
        BridgeEvent::SessionName { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session(link, session_id, task_id.as_deref());
            (EventKind::SessionName, payload, r)
        }
        BridgeEvent::SessionAborted { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session(link, session_id, task_id.as_deref());
            (EventKind::SessionAborted, payload, r)
        }
        BridgeEvent::ToolApprovalRequest { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session_or_dashboard(link, session_id, task_id.as_deref());
            (EventKind::ToolApprovalRequest, payload, r)
        }
        BridgeEvent::PolicyAutoApproved { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session(link, session_id, task_id.as_deref());
            (EventKind::PolicyAutoApproved, payload, r)
        }
        BridgeEvent::RateLimitInfo { payload } => {
            let session_id = pick_session_id(payload).unwrap_or("");
            let task_id = task_id_for_session(pool, session_id).await;
            let r = subs.recipients_for_session(link, session_id, task_id.as_deref());
            (EventKind::RateLimitInfo, payload, r)
        }
        BridgeEvent::TaskName { payload } => {
            let task_id = pick_task_id(payload).unwrap_or("");
            let r = subs.recipients_for_task(link, task_id);
            (EventKind::TaskName, payload, r)
        }
        BridgeEvent::TaskCreated { payload } => {
            let task_id = pick_task_id(payload).unwrap_or("");
            let r = subs.recipients_for_task(link, task_id);
            (EventKind::TaskCreated, payload, r)
        }
        BridgeEvent::TaskRemoved { payload } => {
            let task_id = pick_task_id(payload).unwrap_or("");
            let r = subs.recipients_for_task(link, task_id);
            (EventKind::TaskRemoved, payload, r)
        }
    };

    if recipients.is_empty() {
        return Vec::new();
    }
    let mut payload = payload.clone();
    if kind == EventKind::ToolApprovalRequest {
        clip_approval(&mut payload, MAX_PAGE_RESULT_BYTES);
    }
    let frame = Frame::Event { kind, payload };
    recipients
        .into_iter()
        .map(|phone| (phone, frame.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::companion::subscriptions::Scope;
    use crate::db::migrations;
    use serde_json::json;

    async fn pool() -> SqlitePool {
        let p = SqlitePool::connect("sqlite::memory:").await.unwrap();
        for m in migrations() {
            sqlx::query(m.sql).execute(&p).await.unwrap();
        }
        p
    }

    fn make_subs(entries: &[(&str, Scope)]) -> SubscriptionMap {
        let m = SubscriptionMap::new();
        for (id, s) in entries {
            m.set(LinkId::RELAY, *id, s.clone());
        }
        m
    }

    #[tokio::test]
    async fn task_event_reaches_dashboard_and_matching_task_scope() {
        let p = pool().await;
        let subs = make_subs(&[
            ("phone-dash", Scope::Dashboard),
            ("phone-t1", Scope::Task("t1".into())),
            ("phone-t9", Scope::Task("t9".into())),
        ]);
        let ev = BridgeEvent::TaskName {
            payload: json!({ "taskId": "t1", "name": "x" }),
        };
        let mut out = fanout_event(&ev, LinkId::RELAY, &subs, &p).await;
        out.sort_by(|a, b| a.0.cmp(&b.0));
        let ids: Vec<_> = out.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(ids, vec!["phone-dash".to_string(), "phone-t1".to_string()]);
        for (_, frame) in &out {
            match frame {
                Frame::Event { kind, .. } => assert_eq!(*kind, EventKind::TaskName),
                _ => panic!("expected event frame"),
            }
        }
    }

    #[tokio::test]
    async fn session_output_skips_dashboard_subscribers() {
        let p = pool().await;
        let subs = make_subs(&[
            ("phone-dash", Scope::Dashboard),
            ("phone-s1", Scope::Session("s1".into())),
        ]);
        let ev = BridgeEvent::SessionOutput {
            session_id: "s1".into(),
            payload: json!({ "sessionId": "s1" }),
        };
        let out = fanout_event(&ev, LinkId::RELAY, &subs, &p).await;
        let ids: Vec<_> = out.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(ids, vec!["phone-s1".to_string()]);
    }

    #[tokio::test]
    async fn task_removed_reaches_dashboard_and_matching_task_scope() {
        // Mobile task lists need this — without forwarding `task-removed`,
        // an archive/delete on desktop leaves the phone showing a ghost row
        // until the next manual refresh.
        let p = pool().await;
        let subs = make_subs(&[
            ("phone-dash", Scope::Dashboard),
            ("phone-t1", Scope::Task("t1".into())),
            ("phone-t9", Scope::Task("t9".into())),
        ]);
        let ev = BridgeEvent::TaskRemoved {
            payload: json!({ "taskId": "t1", "reason": "archived" }),
        };
        let mut out = fanout_event(&ev, LinkId::RELAY, &subs, &p).await;
        out.sort_by(|a, b| a.0.cmp(&b.0));
        let ids: Vec<_> = out.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(ids, vec!["phone-dash".to_string(), "phone-t1".to_string()]);
        for (_, frame) in &out {
            match frame {
                Frame::Event { kind, payload } => {
                    assert_eq!(*kind, EventKind::TaskRemoved);
                    assert_eq!(payload["reason"], "archived");
                }
                _ => panic!("expected event frame"),
            }
        }
    }

    #[tokio::test]
    async fn unknown_session_falls_back_to_session_only_recipients() {
        // No DB rows: task_id_for_session returns None. Task-scoped phones
        // should not receive the event; session-scoped phones still do.
        let p = pool().await;
        let subs = make_subs(&[
            ("phone-t1", Scope::Task("t1".into())),
            ("phone-s9", Scope::Session("s9".into())),
        ]);
        let ev = BridgeEvent::SessionStatus {
            payload: json!({ "sessionId": "s9", "status": "running" }),
        };
        let out = fanout_event(&ev, LinkId::RELAY, &subs, &p).await;
        let ids: Vec<_> = out.iter().map(|(id, _)| id.clone()).collect();
        assert_eq!(ids, vec!["phone-s9".to_string()]);
    }

    #[tokio::test]
    async fn approvals_and_status_reach_dashboard_subscribers() {
        let p = pool().await;
        let subs = make_subs(&[
            ("phone-dash", Scope::Dashboard),
            ("phone-s1", Scope::Session("s1".into())),
        ]);
        let approval_ev = BridgeEvent::ToolApprovalRequest {
            payload: json!({ "requestId": "r1", "sessionId": "s2", "toolName": "Bash" }),
        };
        let out = fanout_event(&approval_ev, LinkId::RELAY, &subs, &p).await;
        let ids: Vec<_> = out.iter().map(|(id, _)| id.clone()).collect();
        assert!(ids.contains(&"phone-dash".to_string()));

        let status_ev = BridgeEvent::SessionStatus {
            payload: json!({ "sessionId": "s2", "status": "running" }),
        };
        let out2 = fanout_event(&status_ev, LinkId::RELAY, &subs, &p).await;
        let ids2: Vec<_> = out2.iter().map(|(id, _)| id.clone()).collect();
        assert!(ids2.contains(&"phone-dash".to_string()));
    }
}
