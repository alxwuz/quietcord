//! Wire types shared by `gateway`, `rest` and `app`.
//!
//! Payloads are parsed in two steps: first the envelope with `d` left as a
//! borrowed `RawValue` (no allocation, no tree building), then only the events
//! we actually handle are deserialized into concrete structs.

use serde::Deserialize;
use serde_json::value::RawValue;

pub mod guild;
pub mod member;
pub mod message;
pub mod props;
pub mod trace;
pub mod voice;

/// Gateway opcodes (main gateway, API v9).
pub mod op {
    pub const DISPATCH: u8 = 0;
    pub const HEARTBEAT: u8 = 1;
    pub const IDENTIFY: u8 = 2;
    pub const RESUME: u8 = 6;
    pub const RECONNECT: u8 = 7;
    pub const INVALID_SESSION: u8 = 9;
    pub const HELLO: u8 = 10;
    pub const HEARTBEAT_ACK: u8 = 11;
}

/// Gateway envelope. Borrows from the inflate buffer.
#[derive(Debug, Deserialize)]
pub struct Payload<'a> {
    pub op: u8,
    #[serde(borrow, default)]
    pub d: Option<&'a RawValue>,
    #[serde(default)]
    pub s: Option<u64>,
    #[serde(borrow, default)]
    pub t: Option<&'a str>,
}

#[derive(Debug, Deserialize)]
pub struct Hello {
    pub heartbeat_interval: u64,
}

/// The slice of READY the gateway itself needs to resume.
#[derive(Debug, Deserialize)]
pub struct ReadySession {
    pub session_id: String,
    pub resume_gateway_url: String,
}

/// What the app shows after login. Unknown fields are skipped without allocating.
#[derive(Debug, Deserialize)]
pub struct ReadySummary {
    pub user: User,
    #[serde(default)]
    pub guilds: Vec<serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    /// Reconnect and send RESUME.
    Resume,
    /// Session is gone: reconnect and IDENTIFY again.
    Reidentify,
    /// Do not reconnect (bad token, or a payload we would just resend).
    Fatal,
}

/// Policy for a server-sent close code.
pub fn close_action(code: u16) -> CloseAction {
    match code {
        // auth failed, invalid shard, sharding required, invalid API version,
        // invalid intents, disallowed intents
        4004 | 4010 | 4011 | 4012 | 4013 | 4014 => CloseAction::Fatal,
        // invalid seq, session timed out
        4007 | 4009 => CloseAction::Reidentify,
        _ => CloseAction::Resume,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_borrows_d() {
        let raw = br#"{"t":"MESSAGE_CREATE","s":42,"op":0,"d":{"id":"1","content":"hi"}}"#;
        let p: Payload = serde_json::from_slice(raw).unwrap();
        assert_eq!((p.op, p.s, p.t), (0, Some(42), Some("MESSAGE_CREATE")));
        assert_eq!(p.d.unwrap().get(), r#"{"id":"1","content":"hi"}"#);
    }

    #[test]
    fn envelope_null_fields() {
        let p: Payload =
            serde_json::from_slice(br#"{"t":null,"s":null,"op":11,"d":null}"#).unwrap();
        assert_eq!((p.op, p.s, p.t), (11, None, None));
        assert!(p.d.is_none());
        let p: Payload = serde_json::from_slice(br#"{"op":9,"d":false}"#).unwrap();
        assert_eq!(p.d.unwrap().get(), "false");
    }

    #[test]
    fn ready_fixture_parses() {
        let raw = include_str!("../../gateway/tests/fixtures/ready.json");
        let p: Payload = serde_json::from_str(raw).unwrap();
        let d = p.d.unwrap().get();
        let r: ReadySummary = serde_json::from_str(d).unwrap();
        assert_eq!(r.user.username, "fixture_user");
        assert_eq!(r.guilds.len(), 2);
        let s: ReadySession = serde_json::from_str(d).unwrap();
        assert_eq!(s.session_id, "sess-1");
    }

    #[test]
    fn close_codes() {
        assert_eq!(close_action(4004), CloseAction::Fatal);
        assert_eq!(close_action(4009), CloseAction::Reidentify);
        assert_eq!(close_action(4000), CloseAction::Resume);
        assert_eq!(close_action(1001), CloseAction::Resume);
    }
}
