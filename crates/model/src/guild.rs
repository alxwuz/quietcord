//! Guilds, channels, roles and read state, as sent in the user-account READY.
//!
//! Shapes follow the community user-API reference (Discord Userdoccers) and are
//! UNVERIFIED against a live READY: every field is optional/defaulted so a
//! missing one degrades a feature instead of failing the whole login.
//! See ARCHITECTURE.md ("Known unverified items").

use serde::{Deserialize, Deserializer};

/// Snowflakes arrive as JSON strings; accept numbers too.
pub fn snowflake<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V<'a> {
        // Cow, not &str: inside buffered (tagged/untagged) enums the string is owned.
        S(#[serde(borrow)] std::borrow::Cow<'a, str>),
        N(u64),
    }
    match V::deserialize(d)? {
        V::S(s) => s.parse().map_err(serde::de::Error::custom),
        V::N(n) => Ok(n),
    }
}

fn opt_snowflake<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V<'a> {
        S(&'a str),
        N(u64),
    }
    Ok(match Option::<V>::deserialize(d)? {
        Some(V::S(s)) => s.parse().ok(),
        Some(V::N(n)) => Some(n),
        None => None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Permissions(pub u64);

impl<'de> Deserialize<'de> for Permissions {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        snowflake(d).map(Permissions) // same string-or-number encoding
    }
}

impl Permissions {
    pub const ADMINISTRATOR: u64 = 1 << 3;
    pub const ADD_REACTIONS: u64 = 1 << 6;
    pub const VIEW_CHANNEL: u64 = 1 << 10;
    pub const SEND_MESSAGES: u64 = 1 << 11;
    pub const MANAGE_MESSAGES: u64 = 1 << 13;
    pub const EMBED_LINKS: u64 = 1 << 14;
    pub const ATTACH_FILES: u64 = 1 << 15;
    pub const READ_MESSAGE_HISTORY: u64 = 1 << 16;
    pub const CONNECT: u64 = 1 << 20;
    pub const ALL: Self = Self(u64::MAX);

    pub fn has(self, bit: u64) -> bool {
        self.0 & bit == bit
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChannelKind {
    Text,
    Dm,
    Voice,
    GroupDm,
    Category,
    Announcement,
    Stage,
    Forum,
    #[default]
    Other,
}

impl<'de> Deserialize<'de> for ChannelKind {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match u8::deserialize(d)? {
            0 => Self::Text,
            1 => Self::Dm,
            2 => Self::Voice,
            3 => Self::GroupDm,
            4 => Self::Category,
            5 => Self::Announcement,
            13 => Self::Stage,
            15 | 16 => Self::Forum,
            _ => Self::Other,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Overwrite {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    /// 0 = role, 1 = member (sent as number; strings seen in older payloads).
    #[serde(rename = "type", default, deserialize_with = "overwrite_kind")]
    pub is_member: bool,
    #[serde(default)]
    pub allow: Permissions,
    #[serde(default)]
    pub deny: Permissions,
}

fn overwrite_kind<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V<'a> {
        N(u8),
        S(&'a str),
    }
    Ok(match V::deserialize(d)? {
        V::N(n) => n == 1,
        V::S(s) => s == "member" || s == "1",
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct Role {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub position: i32,
    /// RGB; 0 = no colour.
    #[serde(default)]
    pub color: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Recipient {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Channel {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(rename = "type", default)]
    pub kind: ChannelKind,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub parent_id: Option<u64>,
    #[serde(default)]
    pub position: i32,
    #[serde(default)]
    pub permission_overwrites: Vec<Overwrite>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub last_message_id: Option<u64>,
    /// DMs and group DMs only.
    #[serde(default)]
    pub recipients: Vec<Recipient>,
    /// Deduplicated READY sends ids only; see `Ready::resolve_dm_recipients`.
    #[serde(default, deserialize_with = "snowflakes")]
    pub recipient_ids: Vec<u64>,
}

fn snowflakes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    let v = Vec::<String>::deserialize(d)?;
    Ok(v.iter().filter_map(|s| s.parse().ok()).collect())
}

impl Channel {
    /// Display name: the channel name, or the recipients' names for DMs.
    pub fn title(&self) -> String {
        match (&self.name, self.recipients.as_slice()) {
            (Some(n), _) if !n.is_empty() => n.clone(),
            (_, r) if !r.is_empty() => r
                .iter()
                .map(|u| u.global_name.as_deref().unwrap_or(&u.username))
                .collect::<Vec<_>>()
                .join(", "),
            _ => format!("channel {}", self.id),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct GuildProps {
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub owner_id: Option<u64>,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Guild {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    /// User READY nests these under `properties`; GUILD_CREATE and bots send them flat.
    #[serde(default)]
    pub properties: GuildProps,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    owner_id: Option<u64>,
    /// Icon hash (verified live: top-level in the user READY), `None` = no icon.
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    pub channels: Vec<Channel>,
    #[serde(default)]
    pub roles: Vec<Role>,
    /// Who is in this guild's voice channels at READY (then VOICE_STATE_UPDATE).
    #[serde(default)]
    pub voice_states: Vec<crate::voice::VoiceState>,
}

impl Guild {
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.properties.name)
    }
    pub fn owner_id(&self) -> Option<u64> {
        self.owner_id.or(self.properties.owner_id)
    }
    pub fn icon(&self) -> Option<&str> {
        self.icon
            .as_deref()
            .or(self.properties.icon.as_deref())
            .filter(|h| !h.is_empty())
    }
}

/// Own membership for one guild (from `merged_members`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Member {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub user_id: Option<u64>,
    #[serde(default, deserialize_with = "role_ids")]
    pub roles: Vec<u64>,
}

fn role_ids<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    let v = Vec::<String>::deserialize(d)?;
    Ok(v.iter().filter_map(|s| s.parse().ok()).collect())
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReadStateEntry {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub last_message_id: Option<u64>,
    #[serde(default)]
    pub mention_count: u32,
}

/// Verified live (2026-12): without the VERSIONED_READ_STATE / VERSIONED_USER_GUILD_SETTINGS
/// capability bits, READY sends `read_state` and `user_guild_settings` as bare arrays; with them,
/// as `{entries, partial, version}`. Both shapes are accepted.
#[derive(Deserialize)]
#[serde(untagged)]
enum ListOrEntries<T> {
    List(Vec<T>),
    Wrapped {
        #[serde(default = "Vec::new")]
        entries: Vec<T>,
    },
}

impl<T> From<ListOrEntries<T>> for Vec<T> {
    fn from(v: ListOrEntries<T>) -> Self {
        match v {
            ListOrEntries::List(l) | ListOrEntries::Wrapped { entries: l } => l,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(from = "ListOrEntries<ReadStateEntry>")]
pub struct ReadState {
    pub entries: Vec<ReadStateEntry>,
}

impl From<ListOrEntries<ReadStateEntry>> for ReadState {
    fn from(v: ListOrEntries<ReadStateEntry>) -> Self {
        Self { entries: v.into() }
    }
}

/// Parse a READY field on its own: a shape we did not expect hides that one feature (logged
/// once) instead of failing the whole login. Costs no copy: the field is taken as a borrowed raw slice.
fn lenient<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let raw = <&serde_json::value::RawValue>::deserialize(d)?;
    Ok(serde_json::from_str(raw.get()).unwrap_or_else(|e| {
        eprintln!("READY: skipped a field with an unexpected shape ({e})");
        T::default()
    }))
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChannelOverride {
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: u64,
    #[serde(default)]
    pub muted: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GuildSettings {
    /// `null` for DM settings.
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default)]
    pub channel_overrides: Vec<ChannelOverride>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(from = "ListOrEntries<GuildSettings>")]
pub struct GuildSettingsList {
    pub entries: Vec<GuildSettings>,
}

impl From<ListOrEntries<GuildSettings>> for GuildSettingsList {
    fn from(v: ListOrEntries<GuildSettings>) -> Self {
        Self { entries: v.into() }
    }
}

/// The parts of READY the store consumes. Every field but `user` is parsed leniently.
#[derive(Debug, Deserialize)]
pub struct Ready {
    pub user: super::User,
    #[serde(default, deserialize_with = "lenient")]
    pub guilds: Vec<Guild>,
    #[serde(default, deserialize_with = "lenient")]
    pub private_channels: Vec<Channel>,
    /// With DEDUPE_USER_OBJECTS, DMs carry `recipient_ids` and the users are listed here once.
    #[serde(default, deserialize_with = "lenient")]
    pub users: Vec<Recipient>,
    #[serde(default, deserialize_with = "lenient")]
    pub read_state: ReadState,
    #[serde(default, deserialize_with = "lenient")]
    pub user_guild_settings: GuildSettingsList,
    /// One list per guild, same order as `guilds`.
    #[serde(default, deserialize_with = "lenient")]
    pub merged_members: Vec<Vec<Member>>,
    /// Friends' presences, older shape (not seen live; kept because it costs nothing).
    #[serde(default, deserialize_with = "lenient")]
    pub presences: Vec<crate::member::PresenceEntry>,
    /// Verified live: READY itself carries `merged_presences.friends` (with `user_id`).
    #[serde(default, deserialize_with = "lenient")]
    pub merged_presences: crate::member::MergedPresences,
    /// This account's sessions; the one with id "all" carries the effective status.
    #[serde(default, deserialize_with = "lenient")]
    pub sessions: Vec<SessionInfo>,
}

impl Ready {
    /// Fill each DM's `recipients` from `recipient_ids` + `users` (deduplicated READY).
    pub fn resolve_dm_recipients(&mut self) {
        let users = std::mem::take(&mut self.users);
        for c in &mut self.private_channels {
            if c.recipients.is_empty() {
                c.recipients = c
                    .recipient_ids
                    .iter()
                    .map(|id| {
                        users.iter().find(|u| u.id == *id).cloned().unwrap_or(Recipient {
                            id: *id,
                            username: String::new(),
                            global_name: None,
                        })
                    })
                    .collect();
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionInfo {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub status: String,
}

/// Effective permissions of a member in a guild, optionally within one channel.
/// Follows Discord's documented algorithm: base (owner / @everyone + roles / administrator),
/// then @everyone overwrite, role overwrites (all denies, then all allows), member overwrite.
pub fn compute_permissions(
    guild: &Guild,
    user_id: u64,
    member_roles: &[u64],
    channel: Option<&Channel>,
) -> Permissions {
    if guild.owner_id() == Some(user_id) {
        return Permissions::ALL;
    }
    let everyone_id = guild.id; // the @everyone role shares the guild's id
    let mut perms = 0u64;
    for r in &guild.roles {
        if r.id == everyone_id || member_roles.contains(&r.id) {
            perms |= r.permissions.0;
        }
    }
    if perms & Permissions::ADMINISTRATOR != 0 {
        return Permissions::ALL;
    }
    let Some(ch) = channel else {
        return Permissions(perms);
    };
    if let Some(o) = ch
        .permission_overwrites
        .iter()
        .find(|o| !o.is_member && o.id == everyone_id)
    {
        perms = (perms & !o.deny.0) | o.allow.0;
    }
    let (mut allow, mut deny) = (0u64, 0u64);
    for o in ch
        .permission_overwrites
        .iter()
        .filter(|o| !o.is_member && o.id != everyone_id && member_roles.contains(&o.id))
    {
        allow |= o.allow.0;
        deny |= o.deny.0;
    }
    perms = (perms & !deny) | allow;
    if let Some(o) = ch
        .permission_overwrites
        .iter()
        .find(|o| o.is_member && o.id == user_id)
    {
        perms = (perms & !o.deny.0) | o.allow.0;
    }
    Permissions(perms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUILD: u64 = 100;
    const ME: u64 = 7;
    const MOD: u64 = 200;
    const MUTED: u64 = 201;

    fn guild(owner: u64) -> Guild {
        let role = |id, bits| Role {
            id,
            name: String::new(),
            permissions: Permissions(bits),
            position: 0,
            color: 0,
        };
        Guild {
            id: GUILD,
            properties: GuildProps {
                name: "g".into(),
                owner_id: Some(owner),
                icon: None,
            },
            name: None,
            owner_id: None,
            icon: None,
            channels: vec![],
            roles: vec![
                role(
                    GUILD,
                    Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
                ),
                role(MOD, Permissions::MANAGE_MESSAGES),
                role(MUTED, 0),
            ],
            voice_states: vec![],
        }
    }

    fn chan(overwrites: Vec<Overwrite>) -> Channel {
        Channel {
            id: 1,
            kind: ChannelKind::Text,
            name: Some("c".into()),
            parent_id: None,
            position: 0,
            permission_overwrites: overwrites,
            last_message_id: None,
            recipients: vec![],
            recipient_ids: vec![],
        }
    }

    /// The structure of a real user READY (2026-12, capabilities = LAZY_USER_NOTES | DEDUPE_USER_OBJECTS),
    /// with invented values: bare-array read state and guild settings, deduplicated DM recipients,
    /// friends' presences in READY's own `merged_presences`.
    #[test]
    fn live_ready_shape() {
        let mut r: Ready = serde_json::from_str(r#"{
            "user":{"id":"1","username":"me","global_name":null},
            "users":[{"id":"2","username":"pal","global_name":"Pal","discriminator":"0"}],
            "guilds":[{"id":"100","name":"G","owner_id":"9","icon":"abc","roles":[{"id":"100","permissions":"1024","colors":{}}],"channels":[]}],
            "private_channels":[{"id":"50","type":1,"recipient_ids":["2"],"last_message_id":"55"},
                                {"id":"51","type":3,"recipient_ids":["2","3"]}],
            "read_state":[{"id":"50","last_message_id":"54","mention_count":2,"flags":0,"last_viewed":0}],
            "user_guild_settings":[{"guild_id":"100","muted":true,"channel_overrides":[{"channel_id":"7","muted":true,"collapsed":false}],"version":3}],
            "merged_members":[[{"user_id":"1","roles":["100"],"joined_at":"x"}]],
            "merged_presences":{"friends":[{"user_id":"2","status":"idle","activities":[],"client_status":{}}],"guilds":[[]]},
            "sessions":[{"session_id":"all","status":"dnd","activities":[],"client_info":{}}]
        }"#).unwrap();
        r.resolve_dm_recipients();
        assert_eq!(r.guilds[0].icon(), Some("abc"));
        assert_eq!(r.private_channels[0].title(), "Pal");
        assert_eq!(r.private_channels[1].recipients.len(), 2, "unknown ids kept");
        assert_eq!((r.read_state.entries[0].id, r.read_state.entries[0].mention_count), (50, 2));
        assert!(r.user_guild_settings.entries[0].muted);
        assert_eq!(r.merged_presences.friends[0].user_id(), Some(2));
        assert_eq!(r.sessions[0].status, "dnd");
        // The versioned (wrapped) shape still parses.
        let w: Ready = serde_json::from_str(
            r#"{"user":{"id":"1","username":"me"},"read_state":{"entries":[{"id":"5"}],"partial":false,"version":1}}"#,
        ).unwrap();
        assert_eq!(w.read_state.entries.len(), 1);
        // A field with a wrong shape is dropped, not fatal.
        let bad: Ready = serde_json::from_str(
            r#"{"user":{"id":"1","username":"me"},"guilds":{"oops":1},"sessions":[{"session_id":"all","status":"idle"}]}"#,
        ).unwrap();
        assert!(bad.guilds.is_empty());
        assert_eq!(bad.sessions[0].status, "idle");
    }

    fn ow(id: u64, member: bool, allow: u64, deny: u64) -> Overwrite {
        Overwrite {
            id,
            is_member: member,
            allow: Permissions(allow),
            deny: Permissions(deny),
        }
    }

    #[test]
    fn owner_and_admin_get_everything() {
        assert_eq!(
            compute_permissions(&guild(ME), ME, &[], None),
            Permissions::ALL
        );
        let mut g = guild(1);
        g.roles[1].permissions = Permissions(Permissions::ADMINISTRATOR);
        let c = chan(vec![ow(GUILD, false, 0, Permissions::VIEW_CHANNEL)]);
        assert_eq!(
            compute_permissions(&g, ME, &[MOD], Some(&c)),
            Permissions::ALL
        );
    }

    #[test]
    fn base_is_everyone_plus_roles() {
        let p = compute_permissions(&guild(1), ME, &[MOD], None);
        assert!(p.has(Permissions::SEND_MESSAGES | Permissions::MANAGE_MESSAGES));
        assert!(!p.has(Permissions::ATTACH_FILES));
    }

    #[test]
    fn overwrite_order_everyone_roles_member() {
        // @everyone denies SEND; MUTED role denies VIEW, MOD role allows SEND back; member re-allows VIEW.
        let c = chan(vec![
            ow(GUILD, false, 0, Permissions::SEND_MESSAGES),
            ow(MUTED, false, 0, Permissions::VIEW_CHANNEL),
            ow(MOD, false, Permissions::SEND_MESSAGES, 0),
        ]);
        let g = guild(1);
        let p = compute_permissions(&g, ME, &[MOD, MUTED], Some(&c));
        assert!(
            p.has(Permissions::SEND_MESSAGES),
            "role allow beats @everyone deny"
        );
        assert!(!p.has(Permissions::VIEW_CHANNEL), "role deny applies");

        let mut c2 = c.clone();
        c2.permission_overwrites
            .push(ow(ME, true, Permissions::VIEW_CHANNEL, 0));
        assert!(
            compute_permissions(&g, ME, &[MOD, MUTED], Some(&c2)).has(Permissions::VIEW_CHANNEL),
            "member overwrite wins last"
        );
    }

    #[test]
    fn json_shapes() {
        let g: Guild = serde_json::from_str(r#"{"id":"100","properties":{"name":"Nested","owner_id":"7"},"roles":[{"id":"100","permissions":"1024"}],"channels":[{"id":"5","type":0,"name":"x","parent_id":null,"permission_overwrites":[{"id":"7","type":1,"allow":"1","deny":"0"}]}]}"#).unwrap();
        assert_eq!((g.name(), g.owner_id()), ("Nested", Some(7)));
        assert!(g.channels[0].permission_overwrites[0].is_member);
        let flat: Guild =
            serde_json::from_str(r#"{"id":"1","name":"Flat","owner_id":"2"}"#).unwrap();
        assert_eq!((flat.name(), flat.owner_id()), ("Flat", Some(2)));
    }
}
