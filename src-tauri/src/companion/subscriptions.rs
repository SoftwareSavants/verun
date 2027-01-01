//! Per-phone subscription state. The bridge uses this to filter outbound
//! events: a phone subscribed to `Session(s1)` only receives events whose
//! payload's `sessionId == s1`. Thread-safe so the WS read tasks (mutating)
//! and the event-listener tasks (reading) can both touch it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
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

/// The transport a phone is talking over: the relay socket every phone shares,
/// or one direct LAN connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkId(u64);

impl LinkId {
    pub const RELAY: LinkId = LinkId(0);

    /// A fresh id for one direct connection.
    pub fn direct() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        LinkId(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// One live scope per phone, tagged with the link it subscribed over. A phone
/// that moves between the relay and the LAN subscribes again on its new link,
/// which retires the old one, so no event can reach it twice.
#[derive(Debug, Default)]
pub struct SubscriptionMap {
    inner: RwLock<HashMap<String, (LinkId, Scope)>>,
}

impl SubscriptionMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set or replace the scope for a phone. The latest link to subscribe wins.
    pub fn set(&self, link: LinkId, phone_device_id: impl Into<String>, scope: Scope) {
        let mut g = self.inner.write().unwrap();
        g.insert(phone_device_id.into(), (link, scope));
    }

    /// Drop a phone's subscription whichever link holds it (revocation).
    pub fn clear(&self, phone_device_id: &str) {
        self.inner.write().unwrap().remove(phone_device_id);
    }

    /// Drop a phone's subscription only if `link` still holds it, so an
    /// `Unsubscribe` on the link it just left can't silence the new one.
    pub fn clear_on(&self, link: LinkId, phone_device_id: &str) {
        let mut g = self.inner.write().unwrap();
        if g.get(phone_device_id).is_some_and(|(l, _)| *l == link) {
            g.remove(phone_device_id);
        }
    }

    /// Drop everything subscribed over `link` (connection closed).
    pub fn clear_link(&self, link: LinkId) {
        self.inner.write().unwrap().retain(|_, (l, _)| *l != link);
    }

    pub fn get(&self, phone_device_id: &str) -> Option<Scope> {
        self.inner
            .read()
            .unwrap()
            .get(phone_device_id)
            .map(|(_, scope)| scope.clone())
    }

    /// Whether any phone on `link` could want this session's output. Task
    /// scopes count as a yes: resolving them needs the database.
    pub fn may_want_output(&self, link: LinkId, session_id: &str) -> bool {
        self.inner.read().unwrap().values().any(|(l, scope)| {
            *l == link && (matches!(scope, Scope::Task(_)) || scope.matches_session(session_id))
        })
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

    fn phones_on(&self, link: LinkId, wants: impl Fn(&Scope) -> bool) -> Vec<String> {
        let g = self.inner.read().unwrap();
        g.iter()
            .filter(|(_, (l, scope))| *l == link && wants(scope))
            .map(|(phone, _)| phone.clone())
            .collect()
    }

    /// Phones on `link` that should receive a `session-output`-style event:
    /// those zoomed in on the session, or on the task it belongs to (the
    /// caller resolves the session->task lookup and passes both).
    pub fn recipients_for_session(
        &self,
        link: LinkId,
        session_id: &str,
        task_id: Option<&str>,
    ) -> Vec<String> {
        self.phones_on(link, |scope| match scope {
            Scope::Session(sid) => sid == session_id,
            Scope::Task(tid) => task_id == Some(tid.as_str()),
            Scope::Dashboard => false,
        })
    }

    /// Like `recipients_for_session`, but also includes `Dashboard` subscribers
    /// (used for lightweight global events like `session-status` and
    /// `tool-approval-request` so the Tasks & Approvals tabs stay live).
    pub fn recipients_for_session_or_dashboard(
        &self,
        link: LinkId,
        session_id: &str,
        task_id: Option<&str>,
    ) -> Vec<String> {
        self.phones_on(link, |scope| match scope {
            Scope::Session(sid) => sid == session_id,
            Scope::Task(tid) => task_id == Some(tid.as_str()),
            Scope::Dashboard => true,
        })
    }

    /// Phones on `link` that should receive a task-level event (`task-name`,
    /// `task-created`, etc). Dashboard subscribers always do; task-scoped
    /// subscribers do iff their task matches.
    pub fn recipients_for_task(&self, link: LinkId, task_id: &str) -> Vec<String> {
        self.phones_on(link, |scope| scope.matches_task(task_id))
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
        m.set(LinkId::RELAY, "p1", Scope::Dashboard);
        assert!(m.recipients_for_session(LinkId::RELAY, "s1", Some("t1")).is_empty());
    }

    #[test]
    fn session_scope_filters_by_session_id() {
        let m = SubscriptionMap::new();
        m.set(LinkId::RELAY, "p1", Scope::Session("s1".into()));
        m.set(LinkId::RELAY, "p2", Scope::Session("s2".into()));
        let r = m.recipients_for_session(LinkId::RELAY, "s1", None);
        assert_eq!(r, vec!["p1".to_string()]);
    }

    #[test]
    fn task_scope_receives_session_events_for_its_task() {
        let m = SubscriptionMap::new();
        m.set(LinkId::RELAY, "p1", Scope::Task("t1".into()));
        m.set(LinkId::RELAY, "p2", Scope::Task("t2".into()));
        let r = m.recipients_for_session(LinkId::RELAY, "s1", Some("t1"));
        assert_eq!(r, vec!["p1".to_string()]);
    }

    #[test]
    fn dashboard_and_task_subscribers_get_task_events() {
        let m = SubscriptionMap::new();
        m.set(LinkId::RELAY, "p1", Scope::Dashboard);
        m.set(LinkId::RELAY, "p2", Scope::Task("t1".into()));
        m.set(LinkId::RELAY, "p3", Scope::Task("t9".into()));
        let mut r = m.recipients_for_task(LinkId::RELAY, "t1");
        r.sort();
        assert_eq!(r, vec!["p1".to_string(), "p2".to_string()]);
    }

    #[test]
    fn clear_removes_subscription() {
        let m = SubscriptionMap::new();
        m.set(LinkId::RELAY, "p1", Scope::Dashboard);
        m.clear("p1");
        assert!(m.get("p1").is_none());
    }

    #[test]
    fn subscribing_on_a_new_link_retires_the_old_one() {
        let m = SubscriptionMap::new();
        let lan = LinkId::direct();
        m.set(LinkId::RELAY, "p1", Scope::Session("s1".into()));
        m.set(lan, "p1", Scope::Session("s1".into()));

        assert!(m.recipients_for_session(LinkId::RELAY, "s1", None).is_empty());
        assert_eq!(m.recipients_for_session(lan, "s1", None), vec!["p1".to_string()]);
        assert!(!m.may_want_output(LinkId::RELAY, "s1"));
        assert!(m.may_want_output(lan, "s1"));
    }

    #[test]
    fn a_stale_link_cannot_silence_the_one_that_replaced_it() {
        let m = SubscriptionMap::new();
        let lan = LinkId::direct();
        m.set(LinkId::RELAY, "p1", Scope::Dashboard);
        m.set(lan, "p1", Scope::Dashboard);

        m.clear_on(LinkId::RELAY, "p1");
        m.clear_link(LinkId::RELAY);
        assert_eq!(m.get("p1"), Some(Scope::Dashboard));

        m.clear_link(lan);
        assert!(m.get("p1").is_none());
    }
}
