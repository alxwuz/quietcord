//! Member list (`GUILD_MEMBER_LIST_UPDATE`) and presence types.
//! The member list is the user-account "lazy" list: the server sends only the ranges the client
//! subscribed to (op 37), as a flat list of group headers and members with ops that edit it by index.
//! Shapes are from community docs (Userdoccers) and unverified live; every field defaults.

use serde::Deserialize;

use crate::guild::snowflake;
use crate::message::Author;

fn opt_snowflake<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(|s| s.parse().ok()))
}

fn snowflakes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Offline,
    Online,
    Idle,
    Dnd,
}

impl Status {
    pub fn parse(s: &str) -> Self {
        match s {
            "online" => Self::Online,
            "idle" => Self::Idle,
            "dnd" => Self::Dnd,
            _ => Self::Offline, // "offline", "invisible", unknown
        }
    }
}

fn status<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Status, D::Error> {
    Ok(Status::parse(&String::deserialize(d)?))
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Activity {
    #[serde(default)]
    pub name: String,
    /// 0 playing, 1 streaming, 2 listening, 3 watching, 4 custom status, 5 competing.
    #[serde(rename = "type", default)]
    pub kind: u8,
    /// The text of a custom status, or the detail line of a game.
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Presence {
    #[serde(default, deserialize_with = "status")]
    pub status: Status,
    #[serde(default)]
    pub activities: Vec<Activity>,
}

impl Presence {
    /// One line for the member list: the custom status text, else "Playing X" etc.
    pub fn activity_line(&self) -> Option<String> {
        let a = self.activities.first()?;
        let verb = match a.kind {
            4 => return a.state.clone().filter(|s| !s.is_empty()),
            0 => "Playing",
            1 => "Streaming",
            2 => "Listening to",
            3 => "Watching",
            5 => "Competing in",
            _ => return None,
        };
        (!a.name.is_empty()).then(|| format!("{verb} {}", a.name))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Group {
    /// "online", "offline", or a hoisted role's id.
    pub id: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListMember {
    pub user: Author,
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub roles: Vec<u64>,
    #[serde(default)]
    pub presence: Presence,
}

impl ListMember {
    pub fn name(&self) -> &str {
        self.nick
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(self.user.display_name())
    }
}

/// One row: exactly one of the two is set.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ListItem {
    #[serde(default)]
    pub group: Option<Group>,
    #[serde(default)]
    pub member: Option<ListMember>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "op", rename_all = "UPPERCASE")]
pub enum ListOp {
    Sync {
        range: [usize; 2],
        #[serde(default)]
        items: Vec<ListItem>,
    },
    Insert {
        index: usize,
        item: ListItem,
    },
    Update {
        index: usize,
        item: ListItem,
    },
    Delete {
        index: usize,
    },
    Invalidate {
        range: [usize; 2],
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct ListUpdate {
    #[serde(deserialize_with = "snowflake")]
    pub guild_id: u64,
    /// Which list (lists differ by who can see the channel); "everyone" for public channels.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub member_count: u32,
    #[serde(default)]
    pub online_count: u32,
    #[serde(default)]
    pub groups: Vec<Group>,
    /// Ops whose kind we do not know are skipped, not fatal.
    #[serde(default, deserialize_with = "known_ops")]
    pub ops: Vec<ListOp>,
}

fn known_ops<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<ListOp>, D::Error> {
    Ok(Vec::<serde_json::Value>::deserialize(d)?
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// `PRESENCE_UPDATE`, and the entries of READY's `presences` / READY_SUPPLEMENTAL's `merged_presences.friends`
/// (which carry `user_id` instead of `user`).
#[derive(Debug, Clone, Deserialize)]
pub struct PresenceEntry {
    #[serde(default)]
    user: Option<UserRef>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    user_id: Option<u64>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    #[serde(flatten)]
    pub presence: Presence,
}

#[derive(Debug, Clone, Deserialize)]
struct UserRef {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
}

impl PresenceEntry {
    pub fn user_id(&self) -> Option<u64> {
        self.user.as_ref().map(|u| u.id).or(self.user_id)
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct MergedPresences {
    #[serde(default)]
    pub friends: Vec<PresenceEntry>,
}

/// The parts of READY_SUPPLEMENTAL we use.
#[derive(Debug, Default, Deserialize)]
pub struct ReadySupplemental {
    #[serde(default)]
    pub merged_presences: MergedPresences,
}

/// Build the op 37 subscription for one channel's member list (and typing) in one guild.
/// `ranges` are inclusive `[start, end]` row ranges, normally 100 rows each.
pub fn subscribe_payload(guild: u64, channel: u64, ranges: &[[usize; 2]]) -> String {
    serde_json::json!({
        "op": 37,
        "d": { "subscriptions": { guild.to_string(): {
            "typing": true, "activities": true, "threads": false,
            "channels": { channel.to_string(): ranges }
        }}}
    })
    .to_string()
}

/// op 3: this session's status. Discord keeps it for the session; the saved status lives in settings.
pub fn presence_payload(status: &str) -> String {
    serde_json::json!({ "op": 3, "d": { "status": status, "since": 0, "activities": [], "afk": false } })
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_member_list_update() {
        let u: ListUpdate = serde_json::from_str(r#"{
            "guild_id":"1","id":"everyone","member_count":5,"online_count":3,
            "groups":[{"id":"77","count":1},{"id":"online","count":2},{"id":"offline","count":2}],
            "ops":[
              {"op":"SYNC","range":[0,99],"items":[
                {"group":{"id":"77","count":1}},
                {"member":{"user":{"id":"5","username":"al","global_name":"Al"},"nick":"Boss","roles":["77"],
                  "presence":{"status":"dnd","activities":[{"type":4,"name":"Custom Status","state":"busy"}]}}},
                {"group":{"id":"online","count":2}}]},
              {"op":"INSERT","index":3,"item":{"member":{"user":{"id":"6"},"presence":{"status":"idle"}}}},
              {"op":"DELETE","index":4},
              {"op":"INVALIDATE","range":[100,199]},
              {"op":"SOMETHING_NEW","x":1}
            ]}"#).unwrap();
        assert_eq!((u.guild_id, u.groups.len(), u.ops.len()), (1, 3, 4));
        let ListOp::Sync { range, items } = &u.ops[0] else {
            panic!()
        };
        assert_eq!(*range, [0, 99]);
        let m = items[1].member.as_ref().unwrap();
        assert_eq!(
            (m.name(), m.roles.as_slice(), m.presence.status),
            ("Boss", &[77u64][..], Status::Dnd)
        );
        assert_eq!(m.presence.activity_line().as_deref(), Some("busy"));
        assert!(matches!(u.ops[1], ListOp::Insert { index: 3, .. }));
    }

    #[test]
    fn presence_entries_both_shapes() {
        let a: PresenceEntry =
            serde_json::from_str(r#"{"user":{"id":"9"},"status":"online","guild_id":"3"}"#)
                .unwrap();
        let b: PresenceEntry = serde_json::from_str(
            r#"{"user_id":"8","status":"idle","activities":[{"type":0,"name":"Factorio"}]}"#,
        )
        .unwrap();
        assert_eq!(
            (a.user_id(), a.guild_id, a.presence.status),
            (Some(9), Some(3), Status::Online)
        );
        assert_eq!(
            (b.user_id(), b.presence.activity_line().as_deref()),
            (Some(8), Some("Playing Factorio"))
        );
        assert_eq!(Status::parse("invisible"), Status::Offline);
    }

    #[test]
    fn payloads() {
        let v: serde_json::Value =
            serde_json::from_str(&subscribe_payload(1, 2, &[[0, 99], [100, 199]])).unwrap();
        assert_eq!(v["op"], 37);
        assert_eq!(v["d"]["subscriptions"]["1"]["channels"]["2"][1][0], 100);
        let v: serde_json::Value = serde_json::from_str(&presence_payload("dnd")).unwrap();
        assert_eq!(
            (v["op"].as_u64(), v["d"]["status"].as_str()),
            (Some(3), Some("dnd"))
        );
    }
}
