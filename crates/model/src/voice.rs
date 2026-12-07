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
    }
}
