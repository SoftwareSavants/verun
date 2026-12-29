//! Per-phone subscription state. The bridge uses this to filter outbound
//! events: a phone subscribed to `Session(s1)` only receives events whose
//! payload's `sessionId == s1`. Thread-safe so the WS read tasks (mutating)
//! and the event-listener tasks (reading) can both touch it.

use std::collections::HashMap;
use std::sync::RwLock;

use super::protocol::SubscribeKind;

/// A phone's current subscription scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Dashboard,
    Task(String),
    Session(String),
}

impl Scope {
    /// True if events about this session should be delivered to a phone with
    /// this scope. Dashboard subscribers don't get session-output traffic;
    /// task subscribers get it for any session under that task (resolved by
    /// the caller via the session->task map); session subscribers get it
    /// only for the matching sessionId.
    pub fn matches_session(&self, session_id: &str) -> bool {
        matches!(self, Scope::Session(s) if s == session_id)
    }

    pub fn matches_task(&self, task_id: &str) -> bool {
        match self {
            Scope::Dashboard => true,
            Scope::Task(t) => t == task_id,
            Scope::Session(_) => false,
        }
    }

    /// Dashboard scope receives `task-*` events globally; task/session scopes
    /// don't (they're zoomed in on a single task/session).
    pub fn is_dashboard(&self) -> bool {
        matches!(self, Scope::Dashboard)
    }
}

#[derive(Debug, Default)]
pub struct SubscriptionMap {
    inner: RwLock<HashMap<String, Scope>>,
}

impl SubscriptionMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set or replace the scope for a phone.
    pub fn set(&self, phone_device_id: impl Into<String>, scope: Scope) {
        let mut g = self.inner.write().unwrap();
        g.insert(phone_device_id.into(), scope);
    }

    /// Drop the subscription for a phone (called on Unsubscribe or WS close).
    pub fn clear(&self, phone_device_id: &str) {
        let mut g = self.inner.write().unwrap();
        g.remove(phone_device_id);
    }

    pub fn get(&self, phone_device_id: &str) -> Option<Scope> {
        self.inner.read().unwrap().get(phone_device_id).cloned()
    }

    /// Resolve, from a `Subscribe` frame, which scope to install.
    pub fn from_subscribe(
        kind: SubscribeKind,
        task_id: Option<String>,
        session_id: Option<String>,
    ) -> Result<Scope, &'static str> {
        match kind {
            SubscribeKind::Dashboard => Ok(Scope::Dashboard),
            SubscribeKind::Task => task_id.map(Scope::Task).ok_or("missing_task_id"),
            SubscribeKind::Session => session_id.map(Scope::Session).ok_or("missing_session_id"),
        }
    }

    /// Phones that should receive a `session-output`-style event. Pass the
    /// session id from the event payload; we return phones whose scope is
    /// `Session(that_id)` OR `Task(t)` where the session belongs to `t`
    /// (caller resolves the session->task lookup and passes both).
    pub fn recipients_for_session(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> Vec<String> {
        let g = self.inner.read().unwrap();
        g.iter()
            .filter(|(_, s)| match s {
                Scope::Session(sid) => sid == session_id,
                Scope::Task(tid) => task_id == Some(tid.as_str()),
                Scope::Dashboard => false,
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Like `recipients_for_session`, but also includes `Dashboard` subscribers
    /// (used for lightweight global events like `session-status` and
    /// `tool-approval-request` so the Tasks & Approvals tabs stay live).
    pub fn recipients_for_session_or_dashboard(
        &self,
        session_id: &str,
        task_id: Option<&str>,
    ) -> Vec<String> {
        let g = self.inner.read().unwrap();
        g.iter()
            .filter(|(_, s)| match s {
                Scope::Session(sid) => sid == session_id,
                Scope::Task(tid) => task_id == Some(tid.as_str()),
                Scope::Dashboard => true,
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Phones that should receive a task-level event (`task-name`,
    /// `task-created`, etc). Dashboard subscribers always do; task-scoped
    /// subscribers do iff their task matches.
    pub fn recipients_for_task(&self, task_id: &str) -> Vec<String> {
        let g = self.inner.read().unwrap();
        g.iter()
            .filter(|(_, s)| s.matches_task(task_id))
            .map(|(k, _)| k.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_subscribe_requires_session_id_for_session_kind() {
        let res = SubscriptionMap::from_subscribe(SubscribeKind::Session, None, None);
        assert_eq!(res, Err("missing_session_id"));
    }

    #[test]
    fn from_subscribe_requires_task_id_for_task_kind() {
        let res = SubscriptionMap::from_subscribe(SubscribeKind::Task, None, None);
        assert_eq!(res, Err("missing_task_id"));
    }

    #[test]
    fn dashboard_scope_does_not_match_session() {
        let m = SubscriptionMap::new();
        m.set("p1", Scope::Dashboard);
        assert!(m.recipients_for_session("s1", Some("t1")).is_empty());
    }

    #[test]
    fn session_scope_filters_by_session_id() {
        let m = SubscriptionMap::new();
        m.set("p1", Scope::Session("s1".into()));
        m.set("p2", Scope::Session("s2".into()));
        let r = m.recipients_for_session("s1", None);
        assert_eq!(r, vec!["p1".to_string()]);
    }

    #[test]
    fn task_scope_receives_session_events_for_its_task() {
        let m = SubscriptionMap::new();
        m.set("p1", Scope::Task("t1".into()));
        m.set("p2", Scope::Task("t2".into()));
        let r = m.recipients_for_session("s1", Some("t1"));
        assert_eq!(r, vec!["p1".to_string()]);
    }

    #[test]
    fn dashboard_and_task_subscribers_get_task_events() {
        let m = SubscriptionMap::new();
        m.set("p1", Scope::Dashboard);
        m.set("p2", Scope::Task("t1".into()));
        m.set("p3", Scope::Task("t9".into()));
        let mut r = m.recipients_for_task("t1");
        r.sort();
        assert_eq!(r, vec!["p1".to_string(), "p2".to_string()]);
    }

    #[test]
    fn clear_removes_subscription() {
        let m = SubscriptionMap::new();
        m.set("p1", Scope::Dashboard);
        m.clear("p1");
        assert!(m.get("p1").is_none());
    }
}
