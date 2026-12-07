//! The single owner of client state. Fed raw gateway dispatches; answers UI queries.
//! Only the events it handles are parsed; everything else is ignored without a parse.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use model::guild::{
    Channel, ChannelKind, Guild, Permissions, Ready, compute_permissions, snowflake,
};
use model::member::{
    ListItem, ListOp, ListUpdate, Presence, PresenceEntry, ReadySupplemental, Status,
};
use model::message::{Attachment, Author as MsgAuthor, Embed, Emoji, Message, Reaction};
use serde::Deserialize;

#[derive(Debug, PartialEq, Eq)]
pub enum Diff {
    /// Everything changed (READY).
    Reset,
    Guilds,
    /// Channel list of one guild, or the DM list when `None`.
    Channels(Option<u64>),
    /// Unread/mention state of one channel changed.
    Unread(u64),
    /// The open channel's messages changed.
    Messages(MsgDiff),
    /// Who is typing in the open channel changed.
    Typing,
    /// The open member list changed.
    Members(MemberDiff),
}

#[derive(Debug, PartialEq, Eq)]
pub enum MemberDiff {
    Reset,
    Set(usize),
    Insert(usize),
    Remove(usize),
    /// Rows `start..=end` are no longer known.
    Clear(usize, usize),
}

/// The lazily loaded member list of one guild channel. Only rows in subscribed ranges are held.
#[derive(Debug, Default)]
pub struct MemberList {
    pub guild: u64,
    /// Adopted from the first SYNC; updates for other lists are ignored.
    list: Option<String>,
    /// Rows in the whole list (group headers + members), known or not.
    pub total: usize,
    pub rows: BTreeMap<usize, ListItem>,
    pub online: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MsgDiff {
    Reset,
    Insert(usize),
    Set(usize),
    Remove(usize),
    /// `n` older messages were inserted at the front.
    Prepend(usize),
}

/// Most messages kept for the open channel; older/newer ones are dropped when exceeded.
pub const WINDOW: usize = 300;
pub const PAGE: u8 = 50;
const TYPING_TTL: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendState {
    Sent,
    Sending,
    Failed,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub msg: Message,
    pub state: SendState,
    /// Set for messages we sent until the server's copy replaces them.
    pub nonce: Option<String>,
}

#[derive(Debug, Default)]
pub struct OpenChannel {
    pub id: u64,
    pub guild: Option<u64>,
    pub entries: Vec<Entry>, // ascending by id; unsent local messages at the end
    pub has_older: bool,
    pub loaded: bool,
    pub loading_older: bool,
    /// Older pages were loaded: do not trim the front, the user is reading there.
    pub scrolled_back: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unread {
    pub unread: bool,
    pub mentions: u32,
}

#[derive(Default)]
pub struct Store {
    pub me: u64,
    me_name: String,
    me_avatar: Option<String>,
    guilds: Vec<Guild>,
    my_roles: HashMap<u64, Vec<u64>>, // guild id -> my role ids
    dms: Vec<Channel>,
    last_read: HashMap<u64, u64>,
    mentions: HashMap<u64, u32>,
    muted_guilds: HashSet<u64>,
    muted_channels: HashSet<u64>,
    open: Option<OpenChannel>,
    /// user id -> (expires, name), open channel only
    typing: HashMap<u64, (Instant, String)>,
    local_seq: u64,
    members: Option<MemberList>,
    /// Friends' / DM recipients' presence (guild-less).
    presences: HashMap<u64, Presence>,
    /// This session's status as Discord reports it: "online", "idle", "dnd" or "invisible".
    pub my_status: String,
    /// Active DM / group DM calls by channel.
    calls: HashMap<u64, DmCall>,
    /// Who is in which guild voice channel, by user id.
    seats: HashMap<u64, Seat>,
    /// Who is speaking in our current call (set by the session from the call's events).
    speaking: HashSet<u64>,
}

/// One person in a guild voice channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    pub guild: u64,
    pub channel: u64,
    /// From the voice state's member, when the event carried it.
    pub name: Option<String>,
    pub avatar: Option<model::message::Author>,
    pub muted: bool,
    pub deafened: bool,
    /// Live with Go Live.
    pub streaming: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DmCall {
    /// Being rung right now.
    pub ringing: Vec<u64>,
    /// In the call right now.
    pub in_call: HashSet<u64>,
}

#[derive(Deserialize)]
struct Msg {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    #[serde(default, deserialize_with = "opt")]
    guild_id: Option<u64>,
    author: Author,
    #[serde(default)]
    mentions: Vec<Author>,
    #[serde(default)]
    mention_roles: Vec<String>,
    #[serde(default)]
    mention_everyone: bool,
}

#[derive(Deserialize)]
struct Author {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
}

#[derive(Deserialize)]
struct Patch {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    content: Option<String>,
    edited_timestamp: Option<String>,
    embeds: Option<Vec<Embed>>,
    attachments: Option<Vec<Attachment>>,
}

#[derive(Deserialize)]
struct Deleted {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
}

#[derive(Deserialize)]
struct DeletedBulk {
    #[serde(deserialize_with = "ids")]
    ids: Vec<u64>,
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
}

fn ids<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    Ok(Vec::<String>::deserialize(d)?
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect())
}

#[derive(Deserialize)]
struct ReactionEvent {
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake")]
    message_id: u64,
    #[serde(deserialize_with = "snowflake")]
    user_id: u64,
    #[serde(default)]
    emoji: Emoji,
}

#[derive(Deserialize)]
struct Typing {
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake")]
    user_id: u64,
    #[serde(default)]
    member: Option<TypingMember>,
}

#[derive(Deserialize)]
struct TypingMember {
    #[serde(default)]
    nick: Option<String>,
    #[serde(default)]
    user: Option<MsgAuthor>,
}

#[derive(Deserialize)]
struct Ack {
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
    #[serde(deserialize_with = "snowflake")]
    message_id: u64,
    #[serde(default)]
    mention_count: u32,
}

#[derive(Deserialize)]
struct ChannelEvent {
    #[serde(flatten)]
    channel: Channel,
    #[serde(default, deserialize_with = "opt")]
    guild_id: Option<u64>,
}

#[derive(Deserialize)]
struct ChannelIdOnly {
    #[serde(deserialize_with = "snowflake")]
    channel_id: u64,
}

#[derive(Deserialize)]
struct GuildId {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
}

fn opt<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(|s| s.parse().ok()))
}

impl Store {
    pub fn apply_ready(&mut self, mut r: Ready) -> Diff {
        r.resolve_dm_recipients();
        *self = Store {
            me: r.user.id.parse().unwrap_or(0),
            me_name: r
                .user
                .global_name
                .clone()
                .unwrap_or(r.user.username.clone()),
            me_avatar: r.user.avatar.clone(),
            ..Default::default()
        };
        for (i, g) in r.guilds.iter().enumerate() {
            let roles = r
                .merged_members
                .get(i)
                .and_then(|m| m.iter().find(|m| m.user_id == Some(self.me)).or(m.first()));
            self.my_roles
                .insert(g.id, roles.map(|m| m.roles.clone()).unwrap_or_default());
        }
        self.my_status = r
            .sessions
            .iter()
            .find(|s| s.session_id == "all")
            .or(r.sessions.first())
            .map(|s| s.status.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "online".into());
        self.add_presences(r.presences);
        self.add_presences(r.merged_presences.friends);
        for g in &r.guilds {
            for v in &g.voice_states {
                self.seat(g.id, v);
            }
        }
        self.guilds = r.guilds;
        self.dms = r.private_channels;
        self.sort_dms();
        for e in r.read_state.entries {
            if let Some(m) = e.last_message_id {
                self.last_read.insert(e.id, m);
            }
            if e.mention_count > 0 {
                self.mentions.insert(e.id, e.mention_count);
            }
        }
        for s in r.user_guild_settings.entries {
            match s.guild_id {
                Some(g) if s.muted => {
                    self.muted_guilds.insert(g);
                }
                _ => {}
            }
            self.muted_channels.extend(
                s.channel_overrides
                    .iter()
                    .filter(|c| c.muted)
                    .map(|c| c.channel_id),
            );
        }
        Diff::Reset
    }

    /// Handle one dispatch. Unknown events return nothing.
    pub fn dispatch(&mut self, t: &str, d: &str) -> Vec<Diff> {
        match t {
            "MESSAGE_CREATE" => {
                let mut out = serde_json::from_str::<Msg>(d)
                    .map(|m| self.message(m))
                    .unwrap_or_default();
                if let Ok(m) = serde_json::from_str::<Message>(d) {
                    out.extend(self.window_create(m));
                }
                out
            }
            "MESSAGE_UPDATE" => serde_json::from_str::<Patch>(d)
                .map(|p| self.window_update(p))
                .unwrap_or_default(),
            "MESSAGE_DELETE" => serde_json::from_str::<Deleted>(d)
                .map(|x| self.window_delete(x.channel_id, &[x.id]))
                .unwrap_or_default(),
            "MESSAGE_DELETE_BULK" => serde_json::from_str::<DeletedBulk>(d)
                .map(|x| self.window_delete(x.channel_id, &x.ids))
                .unwrap_or_default(),
            "MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" => {
                serde_json::from_str::<ReactionEvent>(d)
                    .map(|r| self.window_reaction(r, t.ends_with("ADD")))
                    .unwrap_or_default()
            }
            "GUILD_MEMBER_LIST_UPDATE" => serde_json::from_str::<ListUpdate>(d)
                .map(|u| self.member_list_update(u))
                .unwrap_or_default(),
            "PRESENCE_UPDATE" => serde_json::from_str::<PresenceEntry>(d)
                .map(|p| self.presence_update(p))
                .unwrap_or_default(),
            "READY_SUPPLEMENTAL" => serde_json::from_str::<ReadySupplemental>(d)
                .map(|r| {
                    self.add_presences(r.merged_presences.friends);
                    vec![Diff::Channels(None)]
                })
                .unwrap_or_default(),
            "TYPING_START" => serde_json::from_str::<Typing>(d)
                .map(|t| self.typing_start(t))
                .unwrap_or_default(),
            "MESSAGE_ACK" => serde_json::from_str::<Ack>(d)
                .map(|a| {
                    self.last_read.insert(a.channel_id, a.message_id);
                    match a.mention_count {
                        0 => self.mentions.remove(&a.channel_id),
                        n => self.mentions.insert(a.channel_id, n),
                    };
                    vec![Diff::Unread(a.channel_id)]
                })
                .unwrap_or_default(),
            "GUILD_CREATE" => match serde_json::from_str::<Guild>(d) {
                Ok(g) => {
                    self.guilds.retain(|x| x.id != g.id);
                    self.guilds.push(g);
                    vec![Diff::Guilds]
                }
                Err(_) => vec![],
            },
            "GUILD_DELETE" => match serde_json::from_str::<GuildId>(d) {
                Ok(g) => {
                    self.guilds.retain(|x| x.id != g.id);
                    vec![Diff::Guilds]
                }
                Err(_) => vec![],
            },
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "CHANNEL_DELETE" => {
                match serde_json::from_str::<ChannelEvent>(d) {
                    Ok(e) => self.channel_event(t, e),
                    Err(_) => vec![],
                }
            }
            "CALL_CREATE" | "CALL_UPDATE" => match serde_json::from_str::<model::voice::Call>(d) {
                Ok(c) => {
                    let call = self.calls.entry(c.channel_id).or_default();
                    call.ringing = c.ringing;
                    call.in_call.extend(
                        c.voice_states
                            .iter()
                            .filter(|v| v.channel_id == Some(c.channel_id))
                            .map(|v| v.user_id),
                    );
                    vec![Diff::Channels(None)]
                }
                Err(_) => vec![],
            },
            "CALL_DELETE" => match serde_json::from_str::<ChannelIdOnly>(d) {
                Ok(c) if self.calls.remove(&c.channel_id).is_some() => vec![Diff::Channels(None)],
                _ => vec![],
            },
            "VOICE_STATE_UPDATE" => match serde_json::from_str::<model::voice::VoiceState>(d) {
                // DM call participants: no guild id.
                Ok(v) if v.guild_id.is_none() => {
                    let before = self.calls.clone();
                    for (ch, call) in &mut self.calls {
                        if v.channel_id == Some(*ch) {
                            call.in_call.insert(v.user_id);
                        } else {
                            call.in_call.remove(&v.user_id);
                        }
                    }
                    if self.calls != before { vec![Diff::Channels(None)] } else { vec![] }
                }
                // Guild voice channels: who sits where (shown under each voice channel).
                Ok(v) => {
                    let g = v.guild_id.unwrap_or(0);
                    let before = self.seats.get(&v.user_id).cloned();
                    self.seat(g, &v);
                    let after = self.seats.get(&v.user_id);
                    if before.as_ref() == after {
                        return vec![];
                    }
                    [before.map(|s| s.guild), after.map(|s| s.guild)]
                        .into_iter()
                        .flatten()
                        .collect::<HashSet<_>>()
                        .into_iter()
                        .map(|g| Diff::Channels(Some(g)))
                        .collect()
                }
                _ => vec![],
            },
            _ => vec![],
        }
    }

    /// Record (or clear, when `channel_id` is none) one person's seat in a guild voice channel.
    fn seat(&mut self, guild: u64, v: &model::voice::VoiceState) {
        let Some(channel) = v.channel_id else {
            self.seats.remove(&v.user_id);
            return;
        };
        let old = self.seats.remove(&v.user_id);
        let user = v.member.as_ref().and_then(|m| m.user.clone());
        self.seats.insert(v.user_id, Seat {
            guild,
            channel,
            // A later event without the member keeps the name and avatar we already had.
            name: v.name().or_else(|| old.as_ref().and_then(|o| o.name.clone())),
            avatar: user.or_else(|| old.and_then(|o| o.avatar)),
            muted: v.self_mute,
            deafened: v.self_deaf,
            streaming: v.self_stream,
        });
    }

    /// People in a guild voice channel, sorted by name.
    pub fn seats_in(&self, channel: u64) -> Vec<(u64, &Seat)> {
        let mut v: Vec<(u64, &Seat)> = self.seats.iter().filter(|(_, s)| s.channel == channel).map(|(u, s)| (*u, s)).collect();
        v.sort_by_cached_key(|(u, s)| s.name.clone().unwrap_or_else(|| self.user_name(*u)).to_lowercase());
        v
    }

    /// Who is speaking in our call; the session updates it from call events.
    pub fn set_speaking(&mut self, user: u64, on: bool) -> bool {
        if on { self.speaking.insert(user) } else { self.speaking.remove(&user) }
    }

    pub fn clear_speaking(&mut self) {
        self.speaking.clear();
    }

    /// Live with Go Live, per their voice state.
    pub fn is_streaming(&self, user: u64) -> bool {
        self.seats.get(&user).is_some_and(|s| s.streaming)
    }

    pub fn is_speaking(&self, user: u64) -> bool {
        self.speaking.contains(&user)
    }

    /// Best-effort display name for a user id (voice speakers): DM recipients, the loaded member
    /// list, then the open channel's authors; the id itself if nothing knows them.
    pub fn user_name(&self, id: u64) -> String {
        let dm = self.dms.iter().flat_map(|c| &c.recipients).find(|r| r.id == id).map(|r| {
            r.global_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| r.username.clone())
        });
        let member = || {
            self.members.as_ref()?.rows.values().find_map(|it| {
                it.member.as_ref().filter(|m| m.user.id == id).map(|m| m.name().to_owned())
            })
        };
        let author = || {
            self.open.as_ref()?.entries.iter().find_map(|e| {
                (e.msg.author.id == id).then(|| e.msg.author.display_name().to_owned())
            })
        };
        dm.or_else(member).or_else(author).unwrap_or_else(|| {
            if id == self.me { self.me_name.clone() } else { id.to_string() }
        })
    }

    /// The active call in a DM, if any.
    pub fn dm_call(&self, channel: u64) -> Option<&DmCall> {
        self.calls.get(&channel)
    }

    fn channel_event(&mut self, t: &str, e: ChannelEvent) -> Vec<Diff> {
        let list = match e.guild_id {
            Some(g) => match self.guilds.iter_mut().find(|x| x.id == g) {
                Some(g) => &mut g.channels,
                None => return vec![],
            },
            None => &mut self.dms,
        };
        list.retain(|c| c.id != e.channel.id);
        if t != "CHANNEL_DELETE" {
            list.push(e.channel);
        }
        if e.guild_id.is_none() {
            self.sort_dms();
        }
        vec![Diff::Channels(e.guild_id)]
    }

    fn message(&mut self, m: Msg) -> Vec<Diff> {
        if m.author.id == self.me {
            self.last_read.insert(m.channel_id, m.id); // own message: reading position moves with it
            self.mentions.remove(&m.channel_id);
        } else {
            let mine_roles = m.guild_id.and_then(|g| self.my_roles.get(&g));
            let mentioned = m.mention_everyone
                || m.mentions.iter().any(|u| u.id == self.me)
                || m.mention_roles.iter().filter_map(|r| r.parse::<u64>().ok()).any(|r| mine_roles.is_some_and(|mr| mr.contains(&r)))
                // any message in a DM is a mention
                || m.guild_id.is_none();
            if mentioned {
                *self.mentions.entry(m.channel_id).or_default() += 1;
            }
        }
        if let Some(c) = self.channel_mut(m.guild_id, m.channel_id) {
            c.last_message_id = Some(m.id);
        }
        if m.guild_id.is_none() {
            self.sort_dms();
        }
        vec![Diff::Unread(m.channel_id)]
    }

    fn channel_mut(&mut self, guild: Option<u64>, id: u64) -> Option<&mut Channel> {
        match guild {
            Some(g) => self
                .guilds
                .iter_mut()
                .find(|x| x.id == g)?
                .channels
                .iter_mut()
                .find(|c| c.id == id),
            None => self.dms.iter_mut().find(|c| c.id == id),
        }
    }

    /// Most recent conversation first.
    fn sort_dms(&mut self) {
        self.dms
            .sort_by_key(|c| std::cmp::Reverse(c.last_message_id.unwrap_or(0)));
    }

    pub fn guilds(&self) -> &[Guild] {
        &self.guilds
    }

    pub fn dms(&self) -> &[Channel] {
        &self.dms
    }

    /// Channels of a guild the user may view, grouped as the official client does:
    /// uncategorised first, then each category (by position) with text-like channels before voice.
    pub fn visible_channels(&self, guild_id: u64) -> Vec<(Option<&Channel>, Vec<&Channel>)> {
        let Some(g) = self.guilds.iter().find(|g| g.id == guild_id) else {
            return vec![];
        };
        let roles = self.my_roles.get(&guild_id).map_or(&[][..], |v| v);
        let can_view = |c: &Channel| {
            compute_permissions(g, self.me, roles, Some(c)).has(Permissions::VIEW_CHANNEL)
        };
        let voice = |c: &Channel| matches!(c.kind, ChannelKind::Voice | ChannelKind::Stage);
        let key = |c: &&Channel| (voice(c), c.position, c.id);

        let mut cats: Vec<&Channel> = g
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Category)
            .collect();
        cats.sort_by_key(|c| (c.position, c.id));
        // A parent that is not a category of this guild counts as none, so the channel is not lost.
        let parent = |c: &Channel| c.parent_id.filter(|p| cats.iter().any(|k| k.id == *p));
        let children = |p: Option<u64>| {
            let mut v: Vec<&Channel> = g
                .channels
                .iter()
                .filter(|c| c.kind != ChannelKind::Category && parent(c) == p && can_view(c))
                .collect();
            v.sort_by_key(key);
            v
        };
        let mut out = vec![(None, children(None))];
        for cat in &cats {
            let kids = children(Some(cat.id));
            // Found live: a channel you can see stays listed under its header even when the
            // category itself denies VIEW_CHANNEL, as in the official client. Empty categories are hidden.
            if !kids.is_empty() {
                out.push((Some(*cat), kids));
            }
        }
        out.retain(|(c, k)| c.is_some() || !k.is_empty());
        out
    }

    /// Whether you may post in a channel (DMs: always; the server still has the last word).
    pub fn can_send(&self, guild: Option<u64>, channel: u64) -> bool {
        let Some(gid) = guild else { return true };
        let (Some(g), Some(c)) = (
            self.guilds.iter().find(|g| g.id == gid),
            self.channel(guild, channel),
        ) else {
            return true; // unknown: let the server decide rather than block
        };
        let roles = self.my_roles.get(&gid).map_or(&[][..], |v| v);
        compute_permissions(g, self.me, roles, Some(c))
            .has(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES)
    }

    pub fn unread(&self, channel: &Channel) -> Unread {
        let mentions = self.mentions.get(&channel.id).copied().unwrap_or(0);
        let newer = channel.last_message_id.unwrap_or(0)
            > self.last_read.get(&channel.id).copied().unwrap_or(0);
        Unread {
            unread: newer && !self.muted_channels.contains(&channel.id),
            mentions,
        }
    }

    /// Guild badge: unread if any visible, unmuted channel is; mentions summed.
    pub fn guild_unread(&self, guild_id: u64) -> Unread {
        let mut total = Unread::default();
        let muted = self.muted_guilds.contains(&guild_id);
        for (_, chans) in self.visible_channels(guild_id) {
            for c in chans {
                let u = self.unread(c);
                total.unread |= u.unread && !muted;
                total.mentions += u.mentions;
            }
        }
        total
    }
}

/// Message window of the open channel, sends and typing. Only one channel is held in memory.
impl Store {
    pub fn channel(&self, guild: Option<u64>, id: u64) -> Option<&Channel> {
        match guild {
            Some(g) => self
                .guilds
                .iter()
                .find(|x| x.id == g)?
                .channels
                .iter()
                .find(|c| c.id == id),
            None => self.dms.iter().find(|c| c.id == id),
        }
    }

    /// The guild a channel belongs to (`Some(None)` for a DM), if the channel is known.
    pub fn guild_of(&self, id: u64) -> Option<Option<u64>> {
        if self.dms.iter().any(|c| c.id == id) {
            return Some(None);
        }
        self.guilds
            .iter()
            .find(|g| g.channels.iter().any(|c| c.id == id))
            .map(|g| Some(g.id))
    }

    pub fn role_name(&self, guild: u64, id: u64) -> Option<&str> {
        let g = self.guilds.iter().find(|g| g.id == guild)?;
        g.roles.iter().find(|r| r.id == id).map(|r| r.name.as_str())
    }

    pub fn open_channel(&self) -> Option<&OpenChannel> {
        self.open.as_ref()
    }

    /// A friend's presence (from READY / PRESENCE_UPDATE), if known.
    pub fn presence(&self, user: u64) -> Option<&Presence> {
        self.presences.get(&user)
    }

    /// Start showing `id`; the previous window is dropped (it is re-fetched on reopen).
    pub fn open(&mut self, id: u64, guild: Option<u64>) -> Diff {
        self.open = Some(OpenChannel {
            id,
            guild,
            ..Default::default()
        });
        self.typing.clear();
        Diff::Messages(MsgDiff::Reset)
    }

    pub fn close(&mut self) {
        self.open = None;
        self.typing.clear();
    }

    /// A REST page (newest first). `before` is the request's cursor: `None` for the initial load.
    pub fn history(&mut self, channel: u64, before: Option<u64>, page: Vec<Message>) -> Vec<Diff> {
        let Some(o) = self.open.as_mut().filter(|o| o.id == channel) else {
            return vec![]; // user moved on while the request was in flight
        };
        let full = page.len() >= PAGE as usize;
        let mut fresh: Vec<Entry> = page
            .into_iter()
            .rev()
            .map(|msg| Entry {
                msg,
                state: SendState::Sent,
                nonce: None,
            })
            .collect();
        if before.is_some() {
            o.loading_older = false;
            o.scrolled_back = true;
            o.has_older = full;
            fresh.retain(|e| !o.entries.iter().any(|x| x.msg.id == e.msg.id));
            let n = fresh.len();
            fresh.append(&mut o.entries);
            o.entries = fresh;
            vec![Diff::Messages(MsgDiff::Prepend(n))]
        } else {
            // Live messages and pending sends that arrived during the load are kept.
            let live = std::mem::take(&mut o.entries);
            for e in live {
                if e.nonce.is_some() || !fresh.iter().any(|x| x.msg.id == e.msg.id) {
                    fresh.push(e);
                }
            }
            fresh.sort_by_key(|e| (e.nonce.is_some(), e.msg.id));
            o.entries = fresh;
            o.loaded = true;
            o.has_older = full;
            vec![Diff::Messages(MsgDiff::Reset)]
        }
    }

    /// Mark an older-page request as started; `None` when there is nothing to load or one is running.
    pub fn begin_older(&mut self) -> Option<(u64, u64)> {
        let o = self.open.as_mut()?;
        let first = o.entries.iter().find(|e| e.nonce.is_none())?.msg.id;
        if !o.has_older || o.loading_older || !o.loaded {
            return None;
        }
        o.loading_older = true;
        Some((o.id, first))
    }

    /// Show our own message immediately. Returns its nonce for the REST call.
    pub fn begin_send(
        &mut self,
        content: &str,
        reply_to: Option<u64>,
        file: Option<(String, u64)>,
    ) -> Option<(String, Vec<Diff>)> {
        let me = MsgAuthor {
            id: self.me,
            username: self.me_name.clone(),
            global_name: None,
            bot: false,
            avatar: self.me_avatar.clone(),
        };
        self.local_seq += 1;
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        // Same shape as a snowflake, unique per send.
        let nonce = (((ms.saturating_sub(1_420_070_400_000)) << 22) | (self.local_seq & 0x3f_ffff))
            .to_string();
        let o = self.open.as_mut()?;
        let referenced = reply_to
            .and_then(|r| o.entries.iter().find(|e| e.msg.id == r))
            .map(|e| Box::new(e.msg.clone()));
        let msg = Message {
            id: 0,
            channel_id: o.id,
            guild_id: o.guild,
            author: me,
            content: content.to_string(),
            timestamp: String::new(),
            edited_timestamp: None,
            kind: if referenced.is_some() { 19 } else { 0 },
            attachments: file
                .map(|(filename, size)| model::message::Attachment {
                    filename,
                    size,
                    ..Default::default()
                })
                .into_iter()
                .collect(),
            embeds: vec![],
            reactions: vec![],
            mentions: vec![],
            referenced_message: referenced,
            nonce: Some(nonce.clone().into()),
        };
        o.entries.push(Entry {
            msg,
            state: SendState::Sending,
            nonce: Some(nonce.clone()),
        });
        let idx = o.entries.len() - 1;
        Some((nonce, vec![Diff::Messages(MsgDiff::Insert(idx))]))
    }

    /// The REST reply to a send: the server's copy replaces ours, or ours is marked failed.
    pub fn send_done(
        &mut self,
        channel: u64,
        nonce: &str,
        result: Result<Message, ()>,
    ) -> Vec<Diff> {
        let Some(o) = self.open.as_mut().filter(|o| o.id == channel) else {
            return vec![];
        };
        let Some(i) = o
            .entries
            .iter()
            .position(|e| e.nonce.as_deref() == Some(nonce))
        else {
            return vec![]; // the gateway echo already replaced it
        };
        match result {
            Ok(m) if o.entries.iter().any(|e| e.msg.id == m.id) => {
                o.entries.remove(i);
                vec![Diff::Messages(MsgDiff::Remove(i))]
            }
            Ok(m) => {
                o.entries[i] = Entry {
                    msg: m,
                    state: SendState::Sent,
                    nonce: None,
                };
                vec![Diff::Messages(MsgDiff::Set(i))]
            }
            Err(()) => {
                o.entries[i].state = SendState::Failed;
                vec![Diff::Messages(MsgDiff::Set(i))]
            }
        }
    }

    /// Drop a failed local message.
    pub fn discard(&mut self, nonce: &str) -> Vec<Diff> {
        let Some(o) = self.open.as_mut() else {
            return vec![];
        };
        match o
            .entries
            .iter()
            .position(|e| e.nonce.as_deref() == Some(nonce))
        {
            Some(i) => {
                o.entries.remove(i);
                vec![Diff::Messages(MsgDiff::Remove(i))]
            }
            None => vec![],
        }
    }

    fn window_create(&mut self, m: Message) -> Vec<Diff> {
        let Some(o) = self.open.as_mut().filter(|o| o.id == m.channel_id) else {
            return vec![];
        };
        let mut out = vec![];
        if self.typing.remove(&m.author.id).is_some() {
            out.push(Diff::Typing);
        }
        if let Some(n) = m.nonce_str()
            && let Some(i) = o
                .entries
                .iter()
                .position(|e| e.nonce.as_deref() == Some(&n))
        {
            o.entries[i] = Entry {
                msg: m,
                state: SendState::Sent,
                nonce: None,
            };
            out.push(Diff::Messages(MsgDiff::Set(i)));
            return out;
        }
        if o.entries.iter().any(|e| e.msg.id == m.id) {
            return out;
        }
        // Before any still-pending local sends so they stay last.
        let at = o
            .entries
            .iter()
            .position(|e| e.nonce.is_some())
            .unwrap_or(o.entries.len());
        o.entries.insert(
            at,
            Entry {
                msg: m,
                state: SendState::Sent,
                nonce: None,
            },
        );
        out.push(Diff::Messages(MsgDiff::Insert(at)));
        while o.entries.len() > WINDOW && !o.scrolled_back {
            o.entries.remove(0);
            o.has_older = true;
            out.push(Diff::Messages(MsgDiff::Remove(0)));
        }
        out
    }

    fn window_update(&mut self, p: Patch) -> Vec<Diff> {
        let Some(i) = self.find(p.channel_id, p.id) else {
            return vec![];
        };
        let m = &mut self.open.as_mut().unwrap().entries[i].msg;
        if let Some(c) = p.content {
            m.content = c;
        }
        if p.edited_timestamp.is_some() {
            m.edited_timestamp = p.edited_timestamp;
        }
        if let Some(e) = p.embeds {
            m.embeds = e;
        }
        if let Some(a) = p.attachments {
            m.attachments = a;
        }
        vec![Diff::Messages(MsgDiff::Set(i))]
    }

    fn window_delete(&mut self, channel: u64, ids: &[u64]) -> Vec<Diff> {
        let Some(o) = self.open.as_mut().filter(|o| o.id == channel) else {
            return vec![];
        };
        let mut out = vec![];
        for id in ids {
            if let Some(i) = o.entries.iter().position(|e| e.msg.id == *id) {
                o.entries.remove(i);
                out.push(Diff::Messages(MsgDiff::Remove(i)));
            }
        }
        out
    }

    fn window_reaction(&mut self, r: ReactionEvent, add: bool) -> Vec<Diff> {
        let Some(i) = self.find(r.channel_id, r.message_id) else {
            return vec![];
        };
        let mine = r.user_id == self.me;
        let list = &mut self.open.as_mut().unwrap().entries[i].msg.reactions;
        match list.iter().position(|x| x.emoji == r.emoji) {
            Some(j) if add => {
                list[j].count += 1;
                list[j].me |= mine;
            }
            Some(j) => {
                list[j].count = list[j].count.saturating_sub(1);
                if mine {
                    list[j].me = false;
                }
                if list[j].count == 0 {
                    list.remove(j);
                }
            }
            None if add => list.push(Reaction {
                emoji: r.emoji,
                count: 1,
                me: mine,
            }),
            None => return vec![],
        }
        vec![Diff::Messages(MsgDiff::Set(i))]
    }

    fn find(&self, channel: u64, id: u64) -> Option<usize> {
        let o = self.open.as_ref().filter(|o| o.id == channel)?;
        o.entries.iter().position(|e| e.msg.id == id)
    }

    fn typing_start(&mut self, t: Typing) -> Vec<Diff> {
        if t.user_id == self.me || self.open.as_ref().is_none_or(|o| o.id != t.channel_id) {
            return vec![];
        }
        let name = t
            .member
            .as_ref()
            .and_then(|m| {
                m.nick
                    .clone()
                    .or_else(|| m.user.as_ref().map(|u| u.display_name().to_string()))
            })
            .filter(|n| !n.is_empty())
            .or_else(|| {
                let o = self.open.as_ref()?;
                o.entries
                    .iter()
                    .find(|e| e.msg.author.id == t.user_id)
                    .map(|e| e.msg.author.display_name().to_string())
            })
            // Verified live: DM typing carries only channel_id/user_id/timestamp (no member);
            // the DM's recipients know the name even when they have not posted recently.
            .or_else(|| {
                self.dms
                    .iter()
                    .find(|c| c.id == t.channel_id)?
                    .recipients
                    .iter()
                    .find(|r| r.id == t.user_id)
                    .map(|r| r.global_name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| r.username.clone()))
            })
            .unwrap_or_else(|| "Someone".into());
        let new = self
            .typing
            .insert(t.user_id, (Instant::now() + TYPING_TTL, name))
            .is_none();
        if new { vec![Diff::Typing] } else { vec![] }
    }

    /// When the earliest typing indicator lapses: the only timer the state task needs for typing.
    pub fn typing_deadline(&self) -> Option<Instant> {
        self.typing.values().map(|(t, _)| *t).min()
    }

    /// Drop lapsed indicators; true if the visible set changed.
    pub fn expire_typing(&mut self, now: Instant) -> bool {
        let n = self.typing.len();
        self.typing.retain(|_, (t, _)| *t > now);
        self.typing.len() != n
    }

    pub fn typing_names(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.typing.values().map(|(_, n)| n.as_str()).collect();
        v.sort_unstable();
        v
    }
}

/// Member list and presence.
impl Store {
    fn add_presences(&mut self, list: Vec<PresenceEntry>) {
        for p in list {
            if let (Some(id), None) = (p.user_id(), p.guild_id) {
                self.presences.insert(id, p.presence);
            }
        }
    }

    /// Status of a DM: the other person's, for one-to-one DMs only.
    pub fn dm_status(&self, c: &Channel) -> Option<Status> {
        match (c.kind, c.recipients.as_slice()) {
            (ChannelKind::Dm, [r]) => Some(
                self.presences
                    .get(&r.id)
                    .map_or(Status::Offline, |p| p.status),
            ),
            _ => None,
        }
    }

    pub fn me_name(&self) -> &str {
        &self.me_name
    }

    /// Ourselves as a message author (for the avatar URL).
    pub fn me_author(&self) -> model::message::Author {
        model::message::Author {
            id: self.me,
            username: self.me_name.clone(),
            global_name: None,
            bot: false,
            avatar: self.me_avatar.clone(),
        }
    }

    pub fn member_list(&self) -> Option<&MemberList> {
        self.members.as_ref()
    }

    /// Start (or restart) the member list of a guild channel; rows arrive with the next SYNC.
    pub fn open_members(&mut self, guild: u64) -> Diff {
        self.members = Some(MemberList {
            guild,
            ..Default::default()
        });
        Diff::Members(MemberDiff::Reset)
    }

    pub fn close_members(&mut self) {
        self.members = None;
    }

    /// Name colour: the highest-positioned coloured role among `roles`.
    pub fn role_color(&self, guild: u64, roles: &[u64]) -> u32 {
        let Some(g) = self.guilds.iter().find(|g| g.id == guild) else {
            return 0;
        };
        g.roles
            .iter()
            .filter(|r| r.color != 0 && roles.contains(&r.id))
            .max_by_key(|r| (r.position, r.id))
            .map_or(0, |r| r.color)
    }

    fn presence_update(&mut self, p: PresenceEntry) -> Vec<Diff> {
        let Some(user) = p.user_id() else {
            return vec![];
        };
        let Some(guild) = p.guild_id else {
            self.presences.insert(user, p.presence);
            return vec![Diff::Channels(None)];
        };
        let Some(l) = self.members.as_mut().filter(|l| l.guild == guild) else {
            return vec![];
        };
        let hit = l.rows.iter_mut().find_map(|(i, it)| {
            let m = it.member.as_mut().filter(|m| m.user.id == user)?;
            m.presence = p.presence.clone();
            Some(*i)
        });
        hit.map(|i| vec![Diff::Members(MemberDiff::Set(i))])
            .unwrap_or_default()
    }

    fn member_list_update(&mut self, u: ListUpdate) -> Vec<Diff> {
        let Some(l) = self.members.as_mut().filter(|l| l.guild == u.guild_id) else {
            return vec![];
        };
        match &l.list {
            Some(id) if *id != u.id => return vec![],
            None if !u.ops.iter().any(|o| matches!(o, ListOp::Sync { .. })) => return vec![],
            _ => {}
        }
        l.list = Some(u.id);
        l.online = u.online_count;
        let mut out = vec![];
        let mut total = l.total;
        for op in u.ops {
            match op {
                ListOp::Sync { range, items } => {
                    l.rows.retain(|i, _| *i < range[0] || *i > range[1]);
                    for (k, it) in items.into_iter().enumerate() {
                        l.rows.insert(range[0] + k, it);
                    }
                    out.push(MemberDiff::Reset);
                }
                ListOp::Update { index, item } => {
                    l.rows.insert(index, item);
                    out.push(MemberDiff::Set(index));
                }
                ListOp::Insert { index, item } => {
                    let tail = l.rows.split_off(&index);
                    l.rows.insert(index, item);
                    l.rows.extend(tail.into_iter().map(|(k, v)| (k + 1, v)));
                    total += 1;
                    out.push(MemberDiff::Insert(index));
                }
                ListOp::Delete { index } => {
                    let tail = l.rows.split_off(&index);
                    l.rows.extend(
                        tail.into_iter()
                            .filter(|(k, _)| *k != index)
                            .map(|(k, v)| (k - 1, v)),
                    );
                    total = total.saturating_sub(1);
                    out.push(MemberDiff::Remove(index));
                }
                ListOp::Invalidate { range } => {
                    l.rows.retain(|i, _| *i < range[0] || *i > range[1]);
                    out.push(MemberDiff::Clear(range[0], range[1]));
                }
            }
        }
        // The groups give the true length. If the ops did not add up to it, resync the UI wholesale.
        let real: usize = u.groups.iter().map(|g| 1 + g.count as usize).sum();
        l.rows.retain(|i, _| *i < real);
        l.total = real;
        if total != real || out.contains(&MemberDiff::Reset) {
            out = vec![MemberDiff::Reset];
        }
        out.into_iter().map(Diff::Members).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: u64 = 100;

    fn ready() -> Ready {
        serde_json::from_str(
            r#"{
            "user": {"id":"1","username":"me"},
            "guilds": [{"id":"100","properties":{"name":"G","owner_id":"9"},
              "roles":[{"id":"100","permissions":"3072"},{"id":"300","permissions":"0"}],
              "channels":[
                {"id":"10","type":4,"name":"Text","position":1},
                {"id":"11","type":0,"name":"general","parent_id":"10","position":0,"last_message_id":"500"},
                {"id":"12","type":2,"name":"voice","parent_id":"10","position":0},
                {"id":"13","type":0,"name":"secret","parent_id":"10","position":1,
                 "permission_overwrites":[{"id":"100","type":0,"allow":"0","deny":"1024"}]},
                {"id":"14","type":0,"name":"loose","position":0,"last_message_id":"50"},
                {"id":"15","type":4,"name":"AllHidden","position":0},
                {"id":"16","type":0,"name":"hidden2","parent_id":"15","position":0,
                 "permission_overwrites":[{"id":"100","type":0,"allow":"0","deny":"1024"}]}
              ]}],
            "private_channels": [
              {"id":"20","type":1,"recipients":[{"id":"2","username":"bob"}],"last_message_id":"70"},
              {"id":"21","type":3,"name":"","recipients":[{"id":"2","username":"bob"},{"id":"3","username":"cy","global_name":"Cy"}],"last_message_id":"90"}],
            "read_state": {"entries":[{"id":"11","last_message_id":"400","mention_count":2},{"id":"14","last_message_id":"50"}]},
            "user_guild_settings": {"entries":[{"guild_id":"100","muted":false,"channel_overrides":[{"channel_id":"14","muted":true}]}]},
            "merged_members": [[{"user_id":"1","roles":["300"]}]]
        }"#,
        )
        .unwrap()
    }

    fn store() -> Store {
        let mut s = Store::default();
        s.apply_ready(ready());
        s
    }

    fn names(s: &Store) -> Vec<(Option<String>, Vec<String>)> {
        s.visible_channels(G)
            .into_iter()
            .map(|(c, k)| {
                (
                    c.and_then(|c| c.name.clone()),
                    k.iter().map(|c| c.name.clone().unwrap()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn channel_tree_hides_and_orders() {
        assert_eq!(
            names(&store()),
            vec![
                (None, vec!["loose".to_string()]),
                (
                    Some("Text".into()),
                    vec!["general".to_string(), "voice".to_string()]
                ), // text before voice; secret + empty category hidden
            ]
        );
    }

    /// Voice channels list who sits in them: from READY's per-guild voice states, then guild
    /// VOICE_STATE_UPDATEs (with member names and mute/deaf flags); speaking comes from our call.
    #[test]
    fn voice_channel_members() {
        let mut r = ready();
        r.guilds[0].voice_states =
            serde_json::from_str(r#"[{"user_id":"2","channel_id":"12","session_id":"s"}]"#).unwrap();
        let mut s = Store::default();
        s.apply_ready(r);
        let under_voice = |s: &Store| {
            let (_, rows) = crate::view::channel_rows(s, Some(G));
            let at = rows.iter().position(|r| r.id == Some(12)).unwrap();
            rows[at + 1..]
                .iter()
                .take_while(|r| r.kind == ui::ChannelKind::VoiceMember)
                .map(|r| (r.title.clone(), r.seat.clone().unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(under_voice(&s).len(), 1, "READY voice state");
        // Someone joins, muted, with a nickname; the update changes this guild's channel list.
        let d = s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"7","guild_id":"100","channel_id":"12","session_id":"t",
            "self_mute":true,"self_deaf":false,"member":{"nick":"Zed","user":{"id":"7","username":"z"}}}"#);
        assert_eq!(d, vec![Diff::Channels(Some(G))]);
        let rows = under_voice(&s);
        assert_eq!(rows.len(), 2);
        let zed = rows.iter().find(|(n, _)| n == "Zed").unwrap();
        assert!(zed.1.muted && !zed.1.deafened && !zed.1.avatar.is_empty());
        // Speaking in our call lights the ring.
        s.set_speaking(7, true);
        assert!(under_voice(&s).iter().any(|(n, seat)| n == "Zed" && seat.speaking));
        // A repeat with nothing new changes nothing; leaving removes the row.
        assert!(s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"7","guild_id":"100","channel_id":"12","session_id":"t","self_mute":true}"#).is_empty());
        s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"7","guild_id":"100","channel_id":null,"session_id":"t"}"#);
        assert_eq!(under_voice(&s).len(), 1);
    }

    /// DM calls as captured live: CALL_CREATE (ringing + voice states), participants via
    /// VOICE_STATE_UPDATE without guild, ringing changes via CALL_UPDATE, then CALL_DELETE.
    #[test]
    fn dm_call_lifecycle_marks_the_dm_row() {
        let mut s = store();
        let mark = |s: &Store| {
            crate::view::channel_rows(s, None).1.into_iter().find(|r| r.id == Some(20)).unwrap().call
        };
        assert_eq!(mark(&s), ui::CallMark::None);
        let d = s.dispatch("CALL_CREATE", r#"{"channel_id":"20","message_id":"5","region":"sydney","ringing":["1"],"voice_states":[{"user_id":"2","channel_id":"20","session_id":"x"}],"ongoing_rings":{}}"#);
        assert_eq!(d, vec![Diff::Channels(None)]);
        assert_eq!(mark(&s), ui::CallMark::RingingYou);
        assert_eq!(s.dm_call(20).unwrap().in_call, HashSet::from([2]));
        // We stop being rung (answered elsewhere or declined): still an active call.
        s.dispatch("CALL_UPDATE", r#"{"channel_id":"20","guild_id":null,"ringing":[]}"#);
        assert_eq!(mark(&s), ui::CallMark::Active);
        // A guild voice state does not touch DM calls; bob leaving the call does.
        assert_eq!(
            s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"2","guild_id":"100","channel_id":"12","session_id":"y"}"#),
            vec![Diff::Channels(Some(G))],
            "only that guild's channel list (its voice channel gained a member), not the DM list"
        );
        s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"2","guild_id":null,"channel_id":null,"session_id":"x"}"#);
        assert_eq!(mark(&s), ui::CallMark::None, "nobody in it any more");
        s.dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"2","channel_id":"20","session_id":"x"}"#);
        assert_eq!(mark(&s), ui::CallMark::Active);
        assert_eq!(s.dispatch("CALL_DELETE", r#"{"channel_id":"20"}"#), vec![Diff::Channels(None)]);
        assert_eq!(s.dm_call(20), None);
        assert!(s.dispatch("CALL_DELETE", r#"{"channel_id":"20"}"#).is_empty());
    }

    /// Found live: read-only channels let you type and only failed with a 403 on send.
    #[test]
    fn can_send_follows_permissions() {
        let mut r = ready();
        let deny_send: model::guild::Overwrite =
            serde_json::from_str(r#"{"id":"100","type":0,"allow":"0","deny":"2048"}"#).unwrap();
        r.guilds[0].channels[4].permission_overwrites.push(deny_send); // "loose" becomes read-only
        let mut s = Store::default();
        s.apply_ready(r);
        assert!(s.can_send(Some(G), 11), "@everyone may send in general");
        assert!(!s.can_send(Some(G), 14), "read-only channel");
        assert!(!s.can_send(Some(G), 13), "cannot even see it");
        assert!(s.can_send(None, 20), "DMs");
    }

    /// Live DM typing has no `member`: the name comes from the DM's recipients.
    #[test]
    fn dm_typing_named_from_recipients() {
        let mut s = store();
        s.open(20, None);
        s.dispatch("TYPING_START", r#"{"channel_id":"20","user_id":"2","timestamp":1796600000}"#);
        assert_eq!(s.typing_names(), ["bob"]);
    }

    /// Found live: channels you can see under a category you cannot see were dropped with it;
    /// a parent id that is not a category of the guild lost the channel entirely.
    #[test]
    fn visible_channel_under_hidden_category_is_listed() {
        let mut r = ready();
        let deny_view: model::guild::Overwrite =
            serde_json::from_str(r#"{"id":"100","type":0,"allow":"0","deny":"1024"}"#).unwrap();
        let allow_me: model::guild::Overwrite =
            serde_json::from_str(r#"{"id":"1","type":1,"allow":"1024","deny":"0"}"#).unwrap();
        let g = &mut r.guilds[0];
        g.channels[0].permission_overwrites.push(deny_view); // category "Text" hidden
        g.channels[1].permission_overwrites.push(allow_me); // but "general" granted to me
        g.channels[6].permission_overwrites.clear(); // "hidden2" now visible ...
        g.channels[6].parent_id = Some(999); // ... under a parent that does not exist
        let mut s = Store::default();
        s.apply_ready(r);
        assert_eq!(
            names(&s),
            vec![
                (None, vec!["loose".to_string(), "hidden2".to_string()]), // same position: by id
                // "voice" has no overwrites of its own: children do not inherit the category's
                // at read time (a synced child carries copies), so it stays visible too.
                (Some("Text".into()), vec!["general".to_string(), "voice".to_string()]),
            ]
        );
    }

    #[test]
    fn dms_sorted_and_titled() {
        let s = store();
        assert_eq!(
            s.dms().iter().map(|c| c.title()).collect::<Vec<_>>(),
            ["bob, Cy", "bob"]
        );
    }

    #[test]
    fn unread_and_mentions_from_ready() {
        let s = store();
        let general = &s.guilds()[0].channels[1];
        assert_eq!(
            s.unread(general),
            Unread {
                unread: true,
                mentions: 2
            }
        );
        let loose = &s.guilds()[0].channels[4];
        assert_eq!(
            s.unread(loose),
            Unread {
                unread: false,
                mentions: 0
            }
        ); // read and muted
        assert_eq!(
            s.guild_unread(G),
            Unread {
                unread: true,
                mentions: 2
            }
        );
    }

    #[test]
    fn message_flow() {
        let mut s = store();
        // someone else posts in muted "loose": newer, but muted so no unread flag, no mention
        s.dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"60","channel_id":"14","guild_id":"100","author":{"id":"5"}}"#,
        );
        assert_eq!(
            s.unread(&s.guilds()[0].channels[4]),
            Unread {
                unread: false,
                mentions: 0
            }
        );
        // @mention of me and of my role
        s.dispatch("MESSAGE_CREATE", r#"{"id":"600","channel_id":"11","guild_id":"100","author":{"id":"5"},"mentions":[{"id":"1"}]}"#);
        s.dispatch("MESSAGE_CREATE", r#"{"id":"601","channel_id":"11","guild_id":"100","author":{"id":"5"},"mention_roles":["300"]}"#);
        s.dispatch("MESSAGE_CREATE", r#"{"id":"602","channel_id":"11","guild_id":"100","author":{"id":"5"},"mention_roles":["999"]}"#);
        assert_eq!(s.unread(&s.guilds()[0].channels[1]).mentions, 4);
        // ack clears
        assert_eq!(
            s.dispatch("MESSAGE_ACK", r#"{"channel_id":"11","message_id":"602"}"#),
            vec![Diff::Unread(11)]
        );
        assert_eq!(
            s.unread(&s.guilds()[0].channels[1]),
            Unread {
                unread: false,
                mentions: 0
            }
        );
        // own message never marks unread
        s.dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"700","channel_id":"11","guild_id":"100","author":{"id":"1"}}"#,
        );
        assert!(!s.unread(&s.guilds()[0].channels[1]).unread);
        // DM: any message mentions, and the DM jumps to the top
        s.dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"800","channel_id":"20","author":{"id":"2"}}"#,
        );
        assert_eq!(s.dms()[0].id, 20);
        assert_eq!(
            s.unread(&s.dms()[0]),
            Unread {
                unread: true,
                mentions: 1
            }
        );
    }

    #[test]
    fn channel_and_guild_events() {
        let mut s = store();
        assert_eq!(s.dispatch("CHANNEL_CREATE", r#"{"id":"17","type":0,"name":"new","guild_id":"100","parent_id":"10","position":5}"#), vec![Diff::Channels(Some(G))]);
        assert!(names(&s)[1].1.contains(&"new".to_string()));
        s.dispatch("CHANNEL_DELETE", r#"{"id":"17","type":0,"guild_id":"100"}"#);
        assert!(!names(&s)[1].1.contains(&"new".to_string()));
        assert_eq!(
            s.dispatch("GUILD_DELETE", r#"{"id":"100"}"#),
            vec![Diff::Guilds]
        );
        assert!(s.guilds().is_empty());
        assert!(s.dispatch("TYPING_START", "{}").is_empty());
    }

    fn m(id: u64, content: &str) -> Message {
        serde_json::from_str(&format!(
            r#"{{"id":"{id}","channel_id":"11","guild_id":"100","author":{{"id":"5","username":"al"}},"content":"{content}"}}"#
        ))
        .unwrap()
    }

    fn texts(s: &Store) -> Vec<String> {
        s.open_channel()
            .unwrap()
            .entries
            .iter()
            .map(|e| e.msg.content.clone())
            .collect()
    }

    #[test]
    fn window_history_send_echo_dedupes() {
        let mut s = store();
        s.open(11, Some(G));
        // REST page is newest first; a live message arrives during the load.
        s.dispatch("MESSAGE_CREATE", r#"{"id":"903","channel_id":"11","guild_id":"100","author":{"id":"5"},"content":"live"}"#);
        s.history(11, None, vec![m(902, "b"), m(901, "a")]);
        assert_eq!(texts(&s), ["a", "b", "live"]);
        // send: shown once as Sending, gateway echo (nonce) replaces it, REST reply is then a no-op.
        let (nonce, _) = s.begin_send("hello", None, None).unwrap();
        assert_eq!(texts(&s).last().unwrap(), "hello");
        let echo = format!(
            r#"{{"id":"910","channel_id":"11","guild_id":"100","author":{{"id":"1"}},"content":"hello","nonce":"{nonce}"}}"#
        );
        s.dispatch("MESSAGE_CREATE", &echo);
        s.send_done(11, &nonce, Ok(serde_json::from_str(&echo).unwrap()));
        assert_eq!(texts(&s), ["a", "b", "live", "hello"]);
        assert!(
            s.open_channel()
                .unwrap()
                .entries
                .iter()
                .all(|e| e.state == SendState::Sent)
        );
        // REST reply first, echo second: still exactly once.
        let (n2, _) = s.begin_send("again", None, None).unwrap();
        let echo2 = format!(
            r#"{{"id":"911","channel_id":"11","author":{{"id":"1"}},"content":"again","nonce":"{n2}"}}"#
        );
        s.send_done(11, &n2, Ok(serde_json::from_str(&echo2).unwrap()));
        s.dispatch("MESSAGE_CREATE", &echo2);
        assert_eq!(texts(&s).iter().filter(|t| *t == "again").count(), 1);
        // failure is kept, and can be discarded
        let (n3, _) = s.begin_send("oops", None, None).unwrap();
        s.send_done(11, &n3, Err(()));
        assert_eq!(
            s.open_channel().unwrap().entries.last().unwrap().state,
            SendState::Failed
        );
        s.discard(&n3);
        assert!(!texts(&s).contains(&"oops".to_string()));
    }

    #[test]
    fn window_edit_delete_reactions_typing_and_cap() {
        let mut s = store();
        s.open(11, Some(G));
        s.history(11, None, vec![m(2, "b"), m(1, "a")]);
        assert_eq!(
            s.dispatch(
                "MESSAGE_UPDATE",
                r#"{"id":"1","channel_id":"11","content":"a2","edited_timestamp":"t"}"#
            ),
            vec![Diff::Messages(MsgDiff::Set(0))]
        );
        assert_eq!(texts(&s)[0], "a2");
        // embed-only partial update leaves content alone
        s.dispatch(
            "MESSAGE_UPDATE",
            r#"{"id":"1","channel_id":"11","embeds":[{"title":"t"}]}"#,
        );
        assert_eq!(texts(&s)[0], "a2");
        let emoji = r#""emoji":{"id":null,"name":"👍"}"#;
        s.dispatch(
            "MESSAGE_REACTION_ADD",
            &format!(r#"{{"channel_id":"11","message_id":"2","user_id":"1",{emoji}}}"#),
        );
        s.dispatch(
            "MESSAGE_REACTION_ADD",
            &format!(r#"{{"channel_id":"11","message_id":"2","user_id":"7",{emoji}}}"#),
        );
        let r = &s.open_channel().unwrap().entries[1].msg.reactions;
        assert_eq!((r[0].count, r[0].me), (2, true));
        s.dispatch(
            "MESSAGE_REACTION_REMOVE",
            &format!(r#"{{"channel_id":"11","message_id":"2","user_id":"1",{emoji}}}"#),
        );
        let r = &s.open_channel().unwrap().entries[1].msg.reactions;
        assert_eq!((r[0].count, r[0].me), (1, false));
        assert_eq!(
            s.dispatch("MESSAGE_DELETE", r#"{"id":"1","channel_id":"11"}"#),
            vec![Diff::Messages(MsgDiff::Remove(0))]
        );
        // other channels never touch the window
        assert!(
            s.dispatch("MESSAGE_DELETE", r#"{"id":"2","channel_id":"99"}"#)
                .is_empty()
        );
        // typing: appears, is ignored for me, clears when that user posts, and expires
        assert_eq!(
            s.dispatch(
                "TYPING_START",
                r#"{"channel_id":"11","user_id":"5","member":{"nick":"Al"}}"#
            ),
            vec![Diff::Typing]
        );
        assert!(
            s.dispatch("TYPING_START", r#"{"channel_id":"11","user_id":"1"}"#)
                .is_empty()
        );
        assert_eq!(s.typing_names(), ["Al"]);
        let d = s.typing_deadline().unwrap();
        assert!(!s.expire_typing(d - Duration::from_secs(1)));
        assert!(s.expire_typing(d + Duration::from_millis(1)));
        s.dispatch("TYPING_START", r#"{"channel_id":"11","user_id":"5"}"#);
        s.dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"3","channel_id":"11","author":{"id":"5"},"content":"x"}"#,
        );
        assert!(s.typing_names().is_empty());
        // window cap
        for i in 0..(WINDOW as u64 + 20) {
            s.dispatch(
                "MESSAGE_CREATE",
                &format!(
                    r#"{{"id":"{}","channel_id":"11","author":{{"id":"5"}}}}"#,
                    100 + i
                ),
            );
        }
        let o = s.open_channel().unwrap();
        assert_eq!(o.entries.len(), WINDOW);
        assert!(o.has_older);
    }

    #[test]
    fn older_pages_prepend_without_duplicates() {
        let mut s = store();
        s.open(11, Some(G));
        let page: Vec<Message> = (51..=100).rev().map(|i| m(i, "x")).collect();
        s.history(11, None, page);
        assert_eq!(s.begin_older(), Some((11, 51)));
        assert_eq!(s.begin_older(), None); // one in flight at a time
        let older: Vec<Message> = (2..=51).rev().map(|i| m(i, "o")).collect();
        assert_eq!(
            s.history(11, Some(51), older),
            vec![Diff::Messages(MsgDiff::Prepend(49))]
        );
        assert_eq!(s.open_channel().unwrap().entries.len(), 99);
        // after scrolling back, live messages must not trim the rows being read
        for i in 0..(WINDOW as u64) {
            s.dispatch(
                "MESSAGE_CREATE",
                &format!(
                    r#"{{"id":"{}","channel_id":"11","author":{{"id":"5"}}}}"#,
                    500 + i
                ),
            );
        }
        assert!(s.open_channel().unwrap().entries.len() > WINDOW);
        assert_eq!(s.open_channel().unwrap().entries[0].msg.id, 2);
        // a page for a channel we left is dropped
        s.open(12, None);
        assert!(s.history(11, Some(2), vec![m(1, "z")]).is_empty());
    }

    fn list(ops: &str, groups: &str) -> String {
        format!(
            r#"{{"guild_id":"100","id":"everyone","online_count":3,"groups":{groups},"ops":{ops}}}"#
        )
    }

    fn mem(id: u64, status: &str) -> String {
        format!(
            r#"{{"member":{{"user":{{"id":"{id}","username":"u{id}"}},"presence":{{"status":"{status}"}}}}}}"#
        )
    }

    fn row_ids(s: &Store) -> Vec<String> {
        let l = s.member_list().unwrap();
        (0..l.total)
            .map(|i| match l.rows.get(&i) {
                Some(it) if it.group.is_some() => format!("[{}]", it.group.as_ref().unwrap().id),
                Some(it) => it.member.as_ref().unwrap().user.id.to_string(),
                None => "?".into(),
            })
            .collect()
    }

    #[test]
    fn member_list_ops() {
        let mut s = store();
        s.open_members(G);
        // Updates before the first SYNC are not ours yet.
        assert!(
            s.dispatch(
                "GUILD_MEMBER_LIST_UPDATE",
                &list(
                    &format!(
                        r#"[{{"op":"UPDATE","index":0,"item":{}}}]"#,
                        mem(9, "online")
                    ),
                    "[]"
                )
            )
            .is_empty()
        );
        let sync = format!(
            r#"[{{"op":"SYNC","range":[0,99],"items":[{{"group":{{"id":"online","count":2}}}},{},{},{{"group":{{"id":"offline","count":1}}}},{}]}}]"#,
            mem(1, "online"),
            mem(2, "idle"),
            mem(3, "offline")
        );
        let groups = r#"[{"id":"online","count":2},{"id":"offline","count":1}]"#;
        assert_eq!(
            s.dispatch("GUILD_MEMBER_LIST_UPDATE", &list(&sync, groups)),
            vec![Diff::Members(MemberDiff::Reset)]
        );
        assert_eq!(row_ids(&s), ["[online]", "1", "2", "[offline]", "3"]);
        // 3 comes online: removed from offline, inserted into online. Indices shift as Discord sends them.
        // The emptied offline group's header is deleted too.
        let groups2 = r#"[{"id":"online","count":3}]"#;
        let ops = format!(
            r#"[{{"op":"DELETE","index":4}},{{"op":"DELETE","index":3}},{{"op":"INSERT","index":3,"item":{}}}]"#,
            mem(3, "online")
        );
        assert_eq!(
            s.dispatch("GUILD_MEMBER_LIST_UPDATE", &list(&ops, groups2)),
            vec![
                Diff::Members(MemberDiff::Remove(4)),
                Diff::Members(MemberDiff::Remove(3)),
                Diff::Members(MemberDiff::Insert(3))
            ]
        );
        assert_eq!(row_ids(&s), ["[online]", "1", "2", "3"]);
        // Ops that do not add up to the groups' length make the UI resync wholesale.
        let bad = r#"[{"id":"online","count":9}]"#;
        assert_eq!(
            s.dispatch("GUILD_MEMBER_LIST_UPDATE", &list("[]", bad)),
            vec![Diff::Members(MemberDiff::Reset)]
        );
        s.dispatch("GUILD_MEMBER_LIST_UPDATE", &list("[]", groups2));
        // presence update for a listed member
        assert_eq!(
            s.dispatch(
                "PRESENCE_UPDATE",
                r#"{"user":{"id":"2"},"guild_id":"100","status":"dnd"}"#
            ),
            vec![Diff::Members(MemberDiff::Set(2))]
        );
        assert_eq!(
            s.member_list().unwrap().rows[&2]
                .member
                .as_ref()
                .unwrap()
                .presence
                .status,
            Status::Dnd
        );
        // a different list id (another channel's list) is ignored
        let other = format!(
            r#"{{"guild_id":"100","id":"123","groups":[],"ops":[{{"op":"DELETE","index":1}}]}}"#
        );
        assert!(s.dispatch("GUILD_MEMBER_LIST_UPDATE", &other).is_empty());
        // invalidate forgets rows
        s.dispatch(
            "GUILD_MEMBER_LIST_UPDATE",
            &list(r#"[{"op":"INVALIDATE","range":[0,99]}]"#, groups2),
        );
        assert_eq!(row_ids(&s), ["?", "?", "?", "?"]);
    }

    #[test]
    fn dm_presence_from_ready_and_updates() {
        let mut s = store();
        let dm = |s: &Store| {
            s.dms()
                .iter()
                .find(|c| c.id == 20)
                .map(|c| s.dm_status(c))
                .unwrap()
        };
        assert_eq!(dm(&s), Some(Status::Offline));
        assert_eq!(
            s.dispatch("PRESENCE_UPDATE", r#"{"user":{"id":"2"},"status":"idle"}"#),
            vec![Diff::Channels(None)]
        );
        assert_eq!(dm(&s), Some(Status::Idle));
        s.dispatch(
            "READY_SUPPLEMENTAL",
            r#"{"merged_presences":{"friends":[{"user_id":"2","status":"dnd"}]}}"#,
        );
        assert_eq!(dm(&s), Some(Status::Dnd));
        // group DMs have no single status
        assert_eq!(
            s.dms()
                .iter()
                .find(|c| c.id == 21)
                .map(|c| s.dm_status(c))
                .unwrap(),
            None
        );
        assert_eq!(s.my_status, "online");
    }
}
