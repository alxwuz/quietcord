//! Joining voice through the main gateway: op 4 Voice State Update out, our own
//! `VOICE_STATE_UPDATE` (session id) and `VOICE_SERVER_UPDATE` (token, endpoint) in.
//! Both events are needed before connecting to the voice server, and neither may be cached
//! across joins (Discord docs).

use serde::Deserialize;

use crate::guild::snowflake;

fn opt_sf<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(|s| s.parse().ok()))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceState {
    #[serde(deserialize_with = "snowflake")]
    pub user_id: u64,
    #[serde(default, deserialize_with = "opt_sf")]
    pub guild_id: Option<u64>,
    /// `None` = this user left voice.
    #[serde(default, deserialize_with = "opt_sf")]
    pub channel_id: Option<u64>,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub self_mute: bool,
    #[serde(default)]
    pub self_deaf: bool,
    /// Streaming with Go Live.
    #[serde(default)]
    pub self_stream: bool,
    /// Guild voice states carry the member (name, avatar); READY's per-guild list may not.
    #[serde(default)]
    pub member: Option<VoiceMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceMember {
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default)]
    pub user: Option<crate::message::Author>,
}

impl VoiceState {
    /// Server nickname, else display name, if the event carried the member.
    pub fn name(&self) -> Option<String> {
        let m = self.member.as_ref()?;
        m.nick
            .clone()
            .filter(|n| !n.is_empty())
            .or_else(|| m.user.as_ref().map(|u| u.display_name().to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceServer {
    pub token: String,
    #[serde(default, deserialize_with = "opt_sf")]
    pub guild_id: Option<u64>,
    /// Set instead of `guild_id` for DM / group DM calls.
    #[serde(default, deserialize_with = "opt_sf")]
    pub channel_id: Option<u64>,
    /// `None` while Discord is allocating a server: wait for the next update.
    #[serde(default)]
    pub endpoint: Option<String>,
}

fn sfs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?.iter().filter_map(|s| s.parse().ok()).collect())
}

/// `CALL_CREATE` / `CALL_UPDATE` (a DM or group DM call). Verified live: CREATE carries `voice_states`,
/// UPDATE only the changed ringing list; participants then come and go via `VOICE_STATE_UPDATE`
/// with no `guild_id`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Call {
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: u64,
    /// Users being rung right now.
    #[serde(default, deserialize_with = "sfs")]
    pub ringing: Vec<u64>,
    #[serde(default)]
    pub voice_states: Vec<VoiceState>,
}

/// Go Live (ARCHITECTURE.md, "Screen sharing / Go Live"; community docs + an open-source client).
pub mod stream {
    use serde::Deserialize;
    use serde_json::json;

    /// `guild:{guild}:{channel}:{user}` or `call:{channel}:{user}`.
    pub fn key(guild: Option<u64>, channel: u64, user: u64) -> String {
        match guild {
            Some(g) => format!("guild:{g}:{channel}:{user}"),
            None => format!("call:{channel}:{user}"),
        }
    }

    /// The streamer's user id in a key.
    pub fn key_user(key: &str) -> Option<u64> {
        key.rsplit(':').next()?.parse().ok()
    }

    /// Op 18: start our stream in the voice channel / call we are in.
    pub fn create(guild: Option<u64>, channel: u64) -> String {
        json!({"op": 18, "d": {
            "type": if guild.is_some() { "guild" } else { "call" },
            "guild_id": guild.map(|g| g.to_string()),
            "channel_id": channel.to_string(),
            "preferred_region": null,
        }})
        .to_string()
    }

    /// Op 22: (un)pause our stream; the reference client sends `false` right after op 18.
    pub fn set_paused(key: &str, paused: bool) -> String {
        json!({"op": 22, "d": {"stream_key": key, "paused": paused}}).to_string()
    }

    /// Op 19: stop our stream, or stop watching.
    pub fn delete(key: &str) -> String {
        json!({"op": 19, "d": {"stream_key": key}}).to_string()
    }

    /// Op 20: watch someone's stream (we must be in that voice channel).
    pub fn watch(key: &str) -> String {
        json!({"op": 20, "d": {"stream_key": key}}).to_string()
    }

    fn sf<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        crate::guild::snowflake(d)
    }

    #[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
    pub struct Create {
        pub stream_key: String,
        /// The stream server: Identify's `server_id`; the DAVE group id is this minus one.
        #[serde(deserialize_with = "sf")]
        pub rtc_server_id: u64,
        #[serde(default)]
        pub paused: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
    pub struct Server {
        pub stream_key: String,
        #[serde(default)]
        pub endpoint: Option<String>,
        pub token: String,
    }

    #[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
    pub struct Delete {
        pub stream_key: String,
        #[serde(default)]
        pub reason: Option<String>,
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn keys_and_payloads() {
            assert_eq!(key(Some(1), 2, 3), "guild:1:2:3");
            assert_eq!(key(None, 2, 3), "call:2:3");
            assert_eq!((key_user("guild:1:2:3"), key_user("call:2:9")), (Some(3), Some(9)));
            let v: serde_json::Value = serde_json::from_str(&create(None, 5)).unwrap();
            assert_eq!((v["op"].as_u64(), v["d"]["type"].as_str(), v["d"]["guild_id"].is_null()), (Some(18), Some("call"), true));
            let v: serde_json::Value = serde_json::from_str(&create(Some(1), 5)).unwrap();
            assert_eq!((v["d"]["type"].as_str(), v["d"]["guild_id"].as_str()), (Some("guild"), Some("1")));
            assert!(watch("k").contains(r#""op":20"#) && delete("k").contains(r#""op":19"#));
            assert!(set_paused("k", false).contains(r#""paused":false"#));
            let c: Create = serde_json::from_str(r#"{"stream_key":"call:2:3","rtc_server_id":"77","region":"x","viewer_ids":[],"paused":false}"#).unwrap();
            assert_eq!(c.rtc_server_id, 77);
            let s: Server = serde_json::from_str(r#"{"stream_key":"call:2:3","endpoint":"e.discord.media","token":"t"}"#).unwrap();
            assert_eq!(s.endpoint.as_deref(), Some("e.discord.media"));
        }
    }
}

/// Op 4: join `channel` (in `guild`, or a DM call when `None`), or leave voice with `channel: None`.
pub fn voice_state_payload(guild: Option<u64>, channel: Option<u64>, mute: bool, deaf: bool) -> String {
    serde_json::json!({"op": 4, "d": {
        "guild_id": guild.map(|g| g.to_string()),
        "channel_id": channel.map(|c| c.to_string()),
        "self_mute": mute,
        "self_deaf": deaf,
    }})
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes() {
        let v: serde_json::Value =
            serde_json::from_str(&voice_state_payload(Some(1), Some(2), false, true)).unwrap();
        assert_eq!((v["op"].as_u64(), v["d"]["guild_id"].as_str(), v["d"]["channel_id"].as_str()), (Some(4), Some("1"), Some("2")));
        assert_eq!(v["d"]["self_deaf"], true);
        let v: serde_json::Value = serde_json::from_str(&voice_state_payload(Some(1), None, false, false)).unwrap();
        assert!(v["d"]["channel_id"].is_null(), "leave");

        let s: VoiceState = serde_json::from_str(
            r#"{"user_id":"5","guild_id":"1","channel_id":"2","session_id":"abc","deaf":false,"member":{}}"#,
        )
        .unwrap();
        assert_eq!((s.user_id, s.guild_id, s.channel_id, s.session_id.as_str()), (5, Some(1), Some(2), "abc"));
        let left: VoiceState = serde_json::from_str(r#"{"user_id":"5","channel_id":null,"session_id":"abc"}"#).unwrap();
        assert_eq!(left.channel_id, None);

        let srv: VoiceServer =
            serde_json::from_str(r#"{"token":"t","guild_id":"1","endpoint":"c-ams.discord.media:443"}"#).unwrap();
        assert_eq!((srv.guild_id, srv.endpoint.as_deref()), (Some(1), Some("c-ams.discord.media:443")));
        let pending: VoiceServer = serde_json::from_str(r#"{"token":"t","guild_id":"1","endpoint":null}"#).unwrap();
        assert_eq!(pending.endpoint, None);

        // Shapes as captured live.
        let c: Call = serde_json::from_str(
            r#"{"channel_id":"9","message_id":"8","region":"sydney","ringing":["1","2"],"ongoing_rings":{},
                "embedded_activities":[],"voice_states":[{"user_id":"3","channel_id":"9","session_id":"s"}]}"#,
        )
        .unwrap();
        assert_eq!((c.channel_id, c.ringing.as_slice(), c.voice_states[0].user_id), (9, &[1u64, 2][..], 3));
        let u: Call = serde_json::from_str(r#"{"channel_id":"9","guild_id":null,"ringing":[]}"#).unwrap();
        assert!(u.voice_states.is_empty());
    }
}
