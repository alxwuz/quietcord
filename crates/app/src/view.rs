//! Store -> UI rows. Pure functions, so they are unit-tested without a window.

use model::guild::ChannelKind;
use ui::{ChannelRow, GuildRow};

use crate::store::Store;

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
                    kind: ui::ChannelKind::Text,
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
}
