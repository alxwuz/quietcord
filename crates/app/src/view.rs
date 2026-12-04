//! Store -> UI rows. Pure functions, so they are unit-tested without a window.

use model::guild::ChannelKind;
use ui::{ChannelRow, GuildRow};

use crate::clock;
use crate::markdown::{self, Kind};
use crate::store::{Entry, MsgDiff, SendState, Store};
use model::message::{Message, Reaction};

pub fn guild_rows(s: &Store) -> Vec<GuildRow> {
    s.guilds()
        .iter()
        .map(|g| {
            let u = s.guild_unread(g.id);
            GuildRow {
                id: g.id,
                name: g.name().to_owned(),
                unread: u.unread,
                mentions: u.mentions,
            }
        })
        .collect()
}

/// Sidebar title and rows for a guild, or for the DM list when `guild` is `None`.
pub fn channel_rows(s: &Store, guild: Option<u64>) -> (String, Vec<ChannelRow>) {
    let Some(gid) = guild else {
        let rows = s
            .dms()
            .iter()
            .map(|c| {
                let u = s.unread(c);
                ChannelRow {
                    id: Some(c.id),
                    title: c.title(),
                    kind: ui::ChannelKind::Dm,
                    unread: u.unread,
                    mentions: u.mentions,
                }
            })
            .collect();
        return ("Direct messages".into(), rows);
    };
    let title = s
        .guilds()
        .iter()
        .find(|g| g.id == gid)
        .map(|g| g.name().to_owned())
        .unwrap_or_default();
    let mut rows = vec![];
    for (cat, chans) in s.visible_channels(gid) {
        if let Some(c) = cat {
            rows.push(ChannelRow {
                id: None,
                title: c.title(),
                kind: ui::ChannelKind::Header,
                unread: false,
                mentions: 0,
            });
        }
        for c in chans {
            let u = s.unread(c);
            let kind = if matches!(c.kind, ChannelKind::Voice | ChannelKind::Stage) {
                ui::ChannelKind::Voice
            } else {
                ui::ChannelKind::Text
            };
            rows.push(ChannelRow {
                id: Some(c.id),
                title: c.title(),
                kind,
                unread: u.unread,
                mentions: u.mentions,
            });
        }
    }
    (title, rows)
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} B"),
    }
}

fn reaction(r: &Reaction) -> String {
    let e = &r.emoji;
    let name = match (&e.name, e.id) {
        (Some(n), None) => n.clone(),
        (Some(n), Some(_)) => format!(":{n}:"),
        _ => "?".into(),
    };
    format!("{name} {}{}", r.count, if r.me { " (you)" } else { "" })
}

fn reply_preview(m: &Message) -> String {
    let text: String = markdown::plain(&m.content)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text: String = text.chars().take(80).collect();
    format!("{}: {}", m.author.display_name(), text)
}

pub fn message_row(s: &Store, guild: Option<u64>, e: &Entry) -> ui::MessageRow {
    let m = &e.msg;
    let names = |kind: Kind, id: u64| -> Option<String> {
        match kind {
            Kind::User => m
                .mentions
                .iter()
                .find(|u| u.id == id)
                .map(|u| u.display_name().to_owned()),
            Kind::Channel => s.channel(guild, id).map(|c| c.title()),
            Kind::Role => guild.and_then(|g| s.role_name(g, id)).map(str::to_owned),
        }
    };
    let mut extras: Vec<String> = m
        .attachments
        .iter()
        .map(|a| format!("📎 {} ({})", a.filename, size(a.size)))
        .collect();
    extras.extend(m.embeds.iter().filter_map(|e| {
        let t = e.title.as_deref().or(e.description.as_deref())?;
        Some(format!("▸ {}", t.chars().take(120).collect::<String>()))
    }));
    ui::MessageRow {
        id: m.id,
        key: e.nonce.clone().unwrap_or_default(),
        author: m.author.display_name().to_owned(),
        time: clock::short(&m.timestamp),
        body: markdown::render(&m.content, &names),
        plain: markdown::plain(&m.content),
        raw: m.content.clone(),
        reply: m
            .referenced_message
            .as_deref()
            .map(reply_preview)
            .unwrap_or_default(),
        extras: extras.join("\n"),
        reactions: m
            .reactions
            .iter()
            .map(reaction)
            .collect::<Vec<_>>()
            .join("  ·  "),
        state: match e.state {
            SendState::Sent => ui::SendState::Sent,
            SendState::Sending => ui::SendState::Sending,
            SendState::Failed => ui::SendState::Failed,
        },
        edited: m.edited_timestamp.is_some(),
        own: m.author.id == s.me,
    }
}

/// Translate a store diff of the open channel into the equivalent list operation.
pub fn message_op(s: &Store, d: &MsgDiff) -> Option<ui::MsgOp> {
    let o = s.open_channel()?;
    let row = |i: usize| o.entries.get(i).map(|e| message_row(s, o.guild, e));
    Some(match d {
        MsgDiff::Reset => ui::MsgOp::Reset((0..o.entries.len()).filter_map(row).collect()),
        MsgDiff::Insert(i) => ui::MsgOp::Insert(*i, row(*i)?),
        MsgDiff::Set(i) => ui::MsgOp::Set(*i, row(*i)?),
        MsgDiff::Remove(i) => ui::MsgOp::Remove(*i),
        MsgDiff::Prepend(n) => ui::MsgOp::Prepend((0..*n).filter_map(row).collect()),
    })
}

pub fn typing_text(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("{a} is typing…"),
        [a, b] => format!("{a} and {b} are typing…"),
        _ => "Several people are typing…".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::default();
        s.apply_ready(
            serde_json::from_str(
                r#"{"user":{"id":"1","username":"me"},
                "guilds":[{"id":"100","properties":{"name":"G","owner_id":"9"},"roles":[{"id":"100","permissions":"3072"}],
                  "channels":[{"id":"10","type":4,"name":"Cat","position":0},
                              {"id":"11","type":0,"name":"general","parent_id":"10","last_message_id":"5"},
                              {"id":"12","type":2,"name":"talk","parent_id":"10"}]}],
                "private_channels":[{"id":"20","type":1,"recipients":[{"id":"2","username":"bob"}],"last_message_id":"9"}],
                "read_state":{"entries":[{"id":"11","last_message_id":"1","mention_count":3}]},
                "merged_members":[[{"user_id":"1","roles":[]}]]}"#,
            )
            .unwrap(),
        );
        s
    }

    #[test]
    fn guild_and_channel_rows() {
        let s = store();
        assert_eq!(
            guild_rows(&s),
            vec![GuildRow {
                id: 100,
                name: "G".into(),
                unread: true,
                mentions: 3
            }]
        );
        let (title, rows) = channel_rows(&s, Some(100));
        assert_eq!(title, "G");
        assert_eq!(
            rows.iter()
                .map(|r| (r.id, r.kind.clone(), r.mentions))
                .collect::<Vec<_>>(),
            vec![
                (None, ui::ChannelKind::Header, 0),
                (Some(11), ui::ChannelKind::Text, 3),
                (Some(12), ui::ChannelKind::Voice, 0),
            ]
        );
    }

    #[test]
    fn dm_rows() {
        let (title, rows) = channel_rows(&store(), None);
        assert_eq!(title, "Direct messages");
        assert_eq!(
            (rows[0].id, rows[0].title.as_str(), rows[0].unread),
            (Some(20), "bob", true)
        );
    }

    #[test]
    fn typing_wording() {
        assert_eq!(typing_text(&[]), "");
        assert_eq!(typing_text(&["A"]), "A is typing…");
        assert_eq!(typing_text(&["A", "B"]), "A and B are typing…");
        assert_eq!(typing_text(&["A", "B", "C"]), "Several people are typing…");
    }
}
