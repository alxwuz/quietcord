//! The single owner of client state. Fed raw gateway dispatches; answers UI queries.
//! Only the events it handles are parsed; everything else is ignored without a parse.

use std::collections::{HashMap, HashSet};

use model::guild::{
    Channel, ChannelKind, Guild, Permissions, Ready, compute_permissions, snowflake,
};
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
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unread {
    pub unread: bool,
    pub mentions: u32,
}

#[derive(Default)]
pub struct Store {
    pub me: u64,
    guilds: Vec<Guild>,
    my_roles: HashMap<u64, Vec<u64>>, // guild id -> my role ids
    dms: Vec<Channel>,
    last_read: HashMap<u64, u64>,
    mentions: HashMap<u64, u32>,
    muted_guilds: HashSet<u64>,
    muted_channels: HashSet<u64>,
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
struct GuildId {
    #[serde(deserialize_with = "snowflake")]
    id: u64,
}

fn opt<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(|s| s.parse().ok()))
}

impl Store {
    pub fn apply_ready(&mut self, r: Ready) -> Diff {
        *self = Store {
            me: r.user.id.parse().unwrap_or(0),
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
            "MESSAGE_CREATE" => serde_json::from_str::<Msg>(d)
                .map(|m| self.message(m))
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
            _ => vec![],
        }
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
        let children = |parent: Option<u64>| {
            let mut v: Vec<&Channel> = g
                .channels
                .iter()
                .filter(|c| c.kind != ChannelKind::Category && c.parent_id == parent && can_view(c))
                .collect();
            v.sort_by_key(key);
            v
        };
        let mut out = vec![(None, children(None))];
        for cat in cats {
            let kids = children(Some(cat.id));
            // Hidden categories with no visible children are not shown.
            if !kids.is_empty() && can_view(cat) {
                out.push((Some(cat), kids));
            }
        }
        out.retain(|(c, k)| c.is_some() || !k.is_empty());
        out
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
}
