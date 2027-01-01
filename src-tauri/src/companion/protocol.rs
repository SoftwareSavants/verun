//! Wire types for phone <-> desktop frames. Mirrors `@verun-cloud/protocol`
//! (`packages/protocol/src/frames.ts`). Keep in lockstep.

use serde::{Deserialize, Serialize};

/// Whitelist of commands a phone peer is allowed to invoke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneCommand {
    Bootstrap,
    ListProjects,
    ListTasks,
    ListSessions,
    GetSession,
    GetOutputLines,
    SendMessage,
    RespondToApproval,
    CreateTask,
    InterruptSession,
    CloseSession,
    AbortMessage,
    GetPendingApprovals,
    GetActiveSessions,
    UploadBlobChunk,
    ReadBlobChunk,
    TranscribeAudio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscribeKind {
    Dashboard,
    Task,
    Session,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Frame {
    #[serde(rename = "subscribe", rename_all = "camelCase")]
    Subscribe {
        kind: SubscribeKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },

    #[serde(rename = "unsubscribe")]
    Unsubscribe,

    #[serde(rename = "call", rename_all = "camelCase")]
    Call {
        call_id: String,
        command: PhoneCommand,
        args: serde_json::Value,
    },

    #[serde(rename = "pushTokenUpdate", rename_all = "camelCase")]
    PushTokenUpdate {
        token: String,
        platform: String,
    },

    #[serde(rename = "event", rename_all = "camelCase")]
    Event {
        kind: EventKind,
        payload: serde_json::Value,
    },

    #[serde(rename = "result", rename_all = "camelCase")]
    Result {
        call_id: String,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },

    #[serde(rename = "backfill", rename_all = "camelCase")]
    Backfill {
        session_id: String,
        items: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        chunk_index: Option<u32>,
        done: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        oldest_line_id: Option<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        has_more: Option<bool>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    SessionOutput,
    SessionStatus,
    SessionName,
    SessionAborted,
    TaskName,
    TaskCreated,
    TaskRemoved,
    ToolApprovalRequest,
    RateLimitInfo,
    PolicyAutoApproved,
}

/// What the desktop tells a phone about itself while they shake hands, inside
/// the encrypted answer. Phones from before this existed never look at it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHello {
    pub v: u32,
    /// Commands an older desktop drops without answering. A phone looks for
    /// them here first instead of waiting on a reply that never comes.
    pub caps: Vec<PhoneCommand>,
    /// `ws://` addresses that reach this desktop without the relay.
    pub lan: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscribe_session_round_trips_with_camelcase_field() {
        let f = Frame::Subscribe {
            kind: SubscribeKind::Session,
            task_id: None,
            session_id: Some("s1".into()),
        };
        let s = serde_json::to_string(&f).unwrap();
        assert!(s.contains("\"sessionId\":\"s1\""), "got: {s}");
        let back: Frame = serde_json::from_str(&s).unwrap();
        match back {
            Frame::Subscribe { session_id, .. } => assert_eq!(session_id.as_deref(), Some("s1")),
            _ => panic!("wrong variant"),
        }
    }

    #[test]
    fn unknown_command_rejected_on_deserialize() {
        let json = r#"{"type":"call","callId":"c1","command":"rm_rf","args":{}}"#;
        let res: Result<Frame, _> = serde_json::from_str(json);
        assert!(res.is_err());
    }

    #[test]
    fn backfill_round_trip_preserves_chunk_index() {
        let f = Frame::Backfill {
            session_id: "s9".into(),
            items: serde_json::json!([]),
            chunk_index: Some(1),
            done: true,
            oldest_line_id: Some(42),
            has_more: Some(true),
        };
        let s = serde_json::to_string(&f).unwrap();
        assert!(s.contains("\"chunkIndex\":1"), "got: {s}");
        assert!(s.contains("\"oldestLineId\":42"), "got: {s}");
        assert!(s.contains("\"hasMore\":true"), "got: {s}");
        let back: Frame = serde_json::from_str(&s).unwrap();
        match back {
            Frame::Backfill {
                session_id,
                chunk_index,
                done,
                ..
            } => {
                assert_eq!(session_id, "s9");
                assert_eq!(chunk_index, Some(1));
                assert!(done);
            }
            _ => panic!("wrong variant"),
        }
    }
}
