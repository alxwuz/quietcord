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
