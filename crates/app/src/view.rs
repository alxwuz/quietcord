//! Store -> UI rows. Pure functions, so they are unit-tested without a window.

use model::guild::ChannelKind;
use ui::{ChannelRow, GuildRow};

use crate::clock;
use crate::markdown::{self, Kind};
use crate::store::{Entry, MemberDiff, MsgDiff, SendState, Store};
use model::member::{ListItem, Status};
use model::message::{Author, Message, Reaction};

/// CDN origin; QUIETCORD_CDN overrides it (the fake gateway serves images for the benchmark).
fn cdn() -> &'static str {
    static C: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        std::env::var("QUIETCORD_CDN").unwrap_or_else(|_| "https://cdn.discordapp.com".into())
    })
}

/// A user's picture at `size` px (a power of two); users without one get a default picture.
pub fn avatar_url(u: &Author, size: u32) -> String {
    match &u.avatar {
        Some(h) => format!("{}/avatars/{}/{h}.png?size={size}", cdn(), u.id),
        None => format!(
            "{}/embed/avatars/{}.png?size={size}",
            cdn(),
            (u.id >> 22) % 6
        ),
    }
}

/// Largest thumbnail, in logical pixels.
const THUMB: (u32, u32) = (320, 240);

/// The first image attachment, else the first embed image. Only media-proxy copies are fetched:
/// an embed's original URL is a third-party host that would see the user's IP.
fn thumb(m: &Message) -> Option<ui::Thumb> {
    let (src, open, w, h) = m
        .attachments
        .iter()
        .filter(|a| a.is_image() && !a.proxy_url.is_empty())
        .find_map(|a| Some((a.proxy_url.as_str(), a.url.as_str(), a.width?, a.height?)))
        .or_else(|| {
            m.embeds.iter().find_map(|e| {
                let i = e.image.as_ref().or(e.thumbnail.as_ref())?;
                Some((i.proxy_url.as_deref()?, i.url.as_str(), i.width?, i.height?))
            })
        })?;
    if w == 0 || h == 0 {
        return None;
    }
    let k = (THUMB.0 as f32 / w as f32)
        .min(THUMB.1 as f32 / h as f32)
        .min(1.0);
    let (dw, dh) = (
        ((w as f32 * k) as u32).max(1),
        ((h as f32 * k) as u32).max(1),
    );
    let sep = if src.contains('?') { '&' } else { '?' };
    Some(ui::Thumb {
        // Twice the display size covers high-DPI screens; the decoder scales to the exact size.
        url: format!(
            "{src}{sep}width={}&height={}",
            (dw * 2).min(w),
            (dh * 2).min(h)
        ),
        open: open.to_owned(),
        width: dw,
        height: dh,
    })
}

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
                icon: guild_icon_url(g.id, g.icon()),
            }
        })
        .collect()
}

/// Server icon at 96 px (48 logical px at up to 2x). Animated (`a_`) icons come as their first frame.
fn guild_icon_url(id: u64, hash: Option<&str>) -> String {
    hash.map(|h| format!("{}/icons/{id}/{h}.png?size=96", cdn()))
        .unwrap_or_default()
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
                    status: s.dm_status(c).map(status),
                    call: match s.dm_call(c.id) {
                        Some(call) if call.ringing.contains(&s.me) => ui::CallMark::RingingYou,
                        Some(call) if !call.in_call.is_empty() => ui::CallMark::Active,
                        _ => ui::CallMark::None,
                    },
                    seat: None,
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
                title: c.title().to_uppercase(),
                kind: ui::ChannelKind::Header,
                unread: false,
                mentions: 0,
                status: None,
                call: ui::CallMark::None,
                seat: None,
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
                status: None,
                call: ui::CallMark::None,
                seat: None,
            });
            // Who is in this voice channel, one row each (Discord shows them under the channel).
            if kind == ui::ChannelKind::Voice {
                for (user, seat) in s.seats_in(c.id) {
                    rows.push(ChannelRow {
                        id: Some(user), // a click watches their stream if they are live
                        title: seat.name.clone().unwrap_or_else(|| s.user_name(user)),
                        kind: ui::ChannelKind::VoiceMember,
                        unread: false,
                        mentions: 0,
                        status: None,
                        call: ui::CallMark::None,
                        seat: Some(ui::SeatRow {
                            avatar: seat.avatar.as_ref().map(|a| avatar_url(a, 48)).unwrap_or_default(),
                            muted: seat.muted,
                            deafened: seat.deafened,
                            speaking: s.is_speaking(user),
                            streaming: seat.streaming,
                        }),
                    });
                }
            }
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

/// A clickable chip. Custom emoji show as `:name:` (their images are not loaded yet).
fn reaction(r: &Reaction) -> Option<ui::ReactionChip> {
    let e = &r.emoji;
    let label = match (&e.name, e.id) {
        (Some(n), None) => n.clone(),
        (Some(n), Some(_)) => format!(":{n}:"),
        _ => return None,
    };
    Some(ui::ReactionChip {
        label,
        count: r.count,
        me: r.me,
        key: e.api_key()?,
    })
}

/// The text parts of an embed as a card; `None` for image/video-only embeds (the thumbnail shows them).
/// Long texts are cut like the official client's limits (256 title, 4096 description, 25 fields).
fn embed_card(
    e: &model::message::Embed,
    names: &dyn Fn(Kind, u64) -> Option<String>,
) -> Option<ui::EmbedCard> {
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let author = e
        .author
        .as_ref()
        .or(e.provider.as_ref())
        .map(|a| cut(&a.name, 256))
        .unwrap_or_default();
    let title = e.title.as_deref().map(|t| cut(t, 256)).unwrap_or_default();
    let body = e
        .description
        .as_deref()
        .map(|d| markdown::render(&cut(d, 4096), names))
        .unwrap_or_default();
    let fields: Vec<(String, String)> = e
        .fields
        .iter()
        .take(25)
        .map(|f| (cut(&f.name, 256), markdown::render(&cut(&f.value, 1024), names)))
        .collect();
    let footer = e.footer.as_ref().map(|f| cut(&f.name, 2048)).unwrap_or_default();
    if author.is_empty() && title.is_empty() && body.is_empty() && fields.is_empty() && footer.is_empty() {
        return None;
    }
    Some(ui::EmbedCard {
        color: e.color.filter(|c| *c != 0),
        author,
        title,
        url: e
            .url
            .clone()
            .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            .unwrap_or_default(),
        body,
        fields,
        footer,
    })
}

fn reply_preview(m: &Message) -> String {
    let text: String = markdown::plain(&m.content)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text: String = text.chars().take(80).collect();
    format!("{}: {}", m.author.display_name(), text)
}

/// Consecutive messages by one author within this many minutes share one header (avatar + name).
const GROUP_MINUTES: i64 = 7;

/// Whether `e` continues `prev`'s group, and the day-separator label above it ("" for none).
/// A message still being sent has no timestamp yet: it joins its author's group and adds no separator.
fn grouping(e: &Entry, prev: Option<&Entry>) -> (bool, String) {
    let m = &e.msg;
    let Some(p) = prev.map(|p| &p.msg) else {
        return (false, clock::day_label(&m.timestamp));
    };
    let (day, pday) = (clock::day(&m.timestamp), clock::day(&p.timestamp));
    let new_day = matches!((day, pday), (Some(a), Some(b)) if a != b);
    let close = match (clock::minutes(&m.timestamp), clock::minutes(&p.timestamp)) {
        (Some(a), Some(b)) => (0..=GROUP_MINUTES).contains(&(a - b)),
        (None, _) => true,
        (Some(_), None) => false,
    };
    let grouped = !new_day
        && close
        && m.author.id == p.author.id
        && m.referenced_message.is_none()
        && m.system_text().is_none()
        && p.system_text().is_none();
    (grouped, if new_day { clock::day_label(&m.timestamp) } else { String::new() })
}

pub fn message_row(s: &Store, guild: Option<u64>, e: &Entry, prev: Option<&Entry>) -> ui::MessageRow {
    let m = &e.msg;
    let (grouped, day) = grouping(e, prev);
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
    let system = m.system_text();
    let extras: Vec<String> = m
        .attachments
        .iter()
        .map(|a| format!("📎 {} ({})", a.filename, size(a.size)))
        .collect();
    let embeds = m
        .embeds
        .iter()
        .filter_map(|e| embed_card(e, &names))
        .collect();
    ui::MessageRow {
        id: m.id,
        key: e.nonce.clone().unwrap_or_default(),
        author: m.author.display_name().to_owned(),
        time: clock::short(&m.timestamp),
        body: match &system {
            Some(t) => markdown::italic(t),
            None => markdown::render(&m.content, &names),
        },
        plain: system.clone().unwrap_or_else(|| markdown::plain(&m.content)),
        raw: m.content.clone(),
        reply: m
            .referenced_message
            .as_deref()
            .map(reply_preview)
            .unwrap_or_default(),
        extras: extras.join("\n"),
        embeds,
        reactions: m.reactions.iter().filter_map(reaction).collect(),
        author_id: m.author.id,
        state: match e.state {
            SendState::Sent => ui::SendState::Sent,
            SendState::Sending => ui::SendState::Sending,
            SendState::Failed => ui::SendState::Failed,
        },
        edited: m.edited_timestamp.is_some(),
        // System messages cannot be edited, so they get no own-message actions.
        own: m.author.id == s.me && system.is_none(),
        avatar: avatar_url(&m.author, 80),
        thumb: thumb(m),
        grouped,
        day,
        clock: clock::time(&m.timestamp),
        system: system.is_some(),
    }
}

/// Translate a store diff of the open channel into the equivalent list operation.
/// Grouping depends on the previous message, so inserting, removing or prepending also re-sends the
/// row after the change (its header or day separator may appear or disappear).
pub fn message_ops(s: &Store, d: &MsgDiff) -> Vec<ui::MsgOp> {
    let Some(o) = s.open_channel() else { return vec![] };
    let row = |i: usize| {
        o.entries
            .get(i)
            .map(|e| message_row(s, o.guild, e, i.checked_sub(1).and_then(|p| o.entries.get(p))))
    };
    let set = |i: usize| row(i).map(|r| ui::MsgOp::Set(i, r));
    match d {
        MsgDiff::Reset => vec![ui::MsgOp::Reset((0..o.entries.len()).filter_map(row).collect())],
        MsgDiff::Insert(i) => [row(*i).map(|r| ui::MsgOp::Insert(*i, r)), set(i + 1)]
            .into_iter()
            .flatten()
            .collect(),
        MsgDiff::Set(i) => set(*i).into_iter().collect(),
        MsgDiff::Remove(i) => [Some(ui::MsgOp::Remove(*i)), set(*i)].into_iter().flatten().collect(),
        MsgDiff::Prepend(n) => [Some(ui::MsgOp::Prepend((0..*n).filter_map(row).collect())), set(*n)]
            .into_iter()
            .flatten()
            .collect(),
    }
}

pub fn status(s: Status) -> ui::Status {
    match s {
        Status::Offline => ui::Status::Offline,
        Status::Online => ui::Status::Online,
        Status::Idle => ui::Status::Idle,
        Status::Dnd => ui::Status::Dnd,
    }
}

fn member_row(s: &Store, guild: u64, it: &ListItem) -> Option<ui::MemberRow> {
    if let Some(g) = &it.group {
        let name = match g.id.as_str() {
            "online" => "Online".to_owned(),
            "offline" => "Offline".to_owned(),
            id => id
                .parse()
                .ok()
                .and_then(|r| s.role_name(guild, r))
                .unwrap_or("Members")
                .to_owned(),
        };
        return Some(ui::MemberRow {
            id: 0,
            header: true,
            name: format!("{} — {}", name.to_uppercase(), g.count),
            sub: String::new(),
            status: ui::Status::Offline,
            color: 0,
            avatar: String::new(),
        });
    }
    let m = it.member.as_ref()?;
    Some(ui::MemberRow {
        id: m.user.id,
        header: false,
        name: m.name().to_owned(),
        sub: m.presence.activity_line().unwrap_or_default(),
        status: status(m.presence.status),
        color: s.role_color(guild, &m.roles),
        avatar: avatar_url(&m.user, 64),
    })
}

/// Translate a member-list diff into the window's list operation.
pub fn member_op(s: &Store, d: &MemberDiff) -> Option<ui::MemberOp> {
    let l = s.member_list()?;
    let row = |i: usize| l.rows.get(&i).and_then(|it| member_row(s, l.guild, it));
    Some(match *d {
        MemberDiff::Reset => ui::MemberOp::Reset {
            total: l.total,
            rows: l
                .rows
                .iter()
                .filter_map(|(i, it)| Some((*i, member_row(s, l.guild, it)?)))
                .collect(),
        },
        MemberDiff::Set(i) => match row(i) {
            Some(r) => ui::MemberOp::Set(i, r),
            None => ui::MemberOp::Clear(i, i),
        },
        MemberDiff::Insert(i) => ui::MemberOp::Insert(i, row(i)?),
        MemberDiff::Remove(i) => ui::MemberOp::Remove(i),
        MemberDiff::Clear(a, b) => ui::MemberOp::Clear(a, b),
    })
}

/// The profile popup for a member of the open list (or a DM contact), with `about` once loaded.
pub fn profile(
    s: &Store,
    guild: Option<u64>,
    user: u64,
    about: Option<String>,
) -> Option<ui::ProfileRow> {
    let listed = s.member_list().and_then(|l| {
        l.rows
            .values()
            .find_map(|it| it.member.as_ref().filter(|m| m.user.id == user))
    });
    let Some(m) = listed else {
        return author_profile(s, user, about);
    };
    let roles: Vec<&str> = guild
        .map(|g| m.roles.iter().filter_map(|r| s.role_name(g, *r)).collect())
        .unwrap_or_default();
    Some(ui::ProfileRow {
        name: m.name().to_owned(),
        username: m.user.username.clone(),
        status: status(m.presence.status),
        activity: m.presence.activity_line().unwrap_or_default(),
        roles: roles.join(", "),
        about: about.unwrap_or_default(),
        avatar: avatar_url(&m.user, 128),
    })
}

/// Card for someone not in the loaded member list (a message author, a DM partner): what the
/// open channel's messages say about them, plus their presence if they are a friend.
fn author_profile(s: &Store, user: u64, about: Option<String>) -> Option<ui::ProfileRow> {
    let a = s.open_channel()?.entries.iter().find_map(|e| {
        let m = &e.msg;
        if m.author.id == user {
            Some(&m.author)
        } else {
            m.referenced_message
                .as_deref()
                .map(|r| &r.author)
                .filter(|a| a.id == user)
        }
    })?;
    let p = s.presence(user);
    Some(ui::ProfileRow {
        name: a.display_name().to_owned(),
        username: a.username.clone(),
        status: status(p.map_or(Status::Offline, |p| p.status)),
        activity: p.and_then(|p| p.activity_line()).unwrap_or_default(),
        roles: String::new(),
        about: about.unwrap_or_default(),
        avatar: avatar_url(a, 128),
    })
}

/// Pronouns and bio from `GET /users/{id}/profile` (shape unverified: any missing part is skipped).
pub fn about(v: &serde_json::Value) -> Option<String> {
    let pick = |k: &str| {
        [
            &v["guild_member_profile"][k],
            &v["user_profile"][k],
            &v["user"][k],
        ]
        .into_iter()
        .find_map(|x| x.as_str().filter(|s| !s.trim().is_empty()))
        .map(|s| s.chars().take(400).collect::<String>())
    };
    let parts: Vec<String> = [pick("pronouns"), pick("bio")]
        .into_iter()
        .flatten()
        .collect();
    (!parts.is_empty()).then(|| parts.join("\n"))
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
                mentions: 3,
                icon: String::new(),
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
    fn image_urls() {
        let m: Message = serde_json::from_value(serde_json::json!({
            "id":"1","channel_id":"2","content":"","timestamp":"",
            "author":{"id":"4194304","username":"a"},
            "attachments":[
                {"filename":"a.zip","size":1,"url":"u","proxy_url":"p"},
                {"filename":"cat.png","size":1,"url":"https://cdn/cat.png","proxy_url":"https://media/cat.png?ex=1",
                 "content_type":"image/png","width":1280,"height":720}],
            "embeds":[{"image":{"url":"https://third.party/x.png","width":10,"height":10}}]
        }))
        .unwrap();
        assert_eq!(
            avatar_url(&m.author, 64),
            "https://cdn.discordapp.com/embed/avatars/1.png?size=64"
        );
        let t = thumb(&m).unwrap();
        assert_eq!((t.width, t.height), (320, 180));
        assert_eq!(t.url, "https://media/cat.png?ex=1&width=640&height=360");
        assert_eq!(t.open, "https://cdn/cat.png");
        let mut m = m;
        m.attachments.clear();
        assert_eq!(
            thumb(&m),
            None,
            "no proxy copy: never fetch the third-party original"
        );
    }

    /// Shapes as seen live: rich embeds with author/fields/footer; image-only embeds make no card.
    #[test]
    fn embed_cards() {
        let e: Vec<model::message::Embed> = serde_json::from_value(serde_json::json!([
            {"type":"rich","title":"Match *1*","url":"https://x.gg/m/1","color":5793266,
             "description":"Score **3-1**","author":{"name":"Bot","icon_url":"i"},
             "fields":[{"name":"Map","value":"Dust","inline":true}],"footer":{"text":"today"}},
            {"type":"article","title":"News","provider":{"name":"Site"},"url":"javascript:alert(1)"},
            {"type":"image","url":"https://i.gg/a.png","thumbnail":{"url":"u","proxy_url":"p","width":1,"height":1}}
        ]))
        .unwrap();
        let none = |_: Kind, _: u64| None;
        let c = embed_card(&e[0], &none).unwrap();
        assert_eq!((c.color, c.author.as_str(), c.title.as_str()), (Some(5793266), "Bot", "Match *1*"));
        assert_eq!((c.url.as_str(), c.footer.as_str()), ("https://x.gg/m/1", "today"));
        assert!(c.body.contains("**3"), "description is rendered markdown: {}", c.body);
        assert_eq!(c.fields[0].0, "Map");
        let a = embed_card(&e[1], &none).unwrap();
        assert_eq!((a.author.as_str(), a.url.as_str()), ("Site", ""), "provider as author; non-http url dropped");
        assert!(embed_card(&e[2], &none).is_none());
    }

    #[test]
    fn about_from_profile_json() {
        let v = serde_json::json!({"user":{"bio":"old"},"user_profile":{"bio":"hi there","pronouns":"they/them"},"guild_member_profile":{"bio":""}});
        assert_eq!(about(&v).as_deref(), Some("they/them\nhi there"));
        assert_eq!(about(&serde_json::json!({})), None);
    }

    #[test]
    fn typing_wording() {
        assert_eq!(typing_text(&[]), "");
        assert_eq!(typing_text(&["A"]), "A is typing…");
        assert_eq!(typing_text(&["A", "B"]), "A and B are typing…");
        assert_eq!(typing_text(&["A", "B", "C"]), "Several people are typing…");
    }
}

#[cfg(test)]
mod grouping_tests {
    use super::*;

    fn entry(author: u64, ts: &str, kind: u8, reply: bool) -> Entry {
        let mut v = serde_json::json!({
            "id": "1", "channel_id": "2", "content": "x", "type": kind, "timestamp": ts,
            "author": {"id": author.to_string(), "username": "u"},
        });
        if reply {
            v["referenced_message"] = serde_json::json!({"id": "9", "channel_id": "2", "content": "q",
                "timestamp": ts, "author": {"id": "5", "username": "v"}});
        }
        Entry { msg: serde_json::from_value(v).unwrap(), state: SendState::Sent, nonce: None }
    }

    #[test]
    fn groups_by_author_time_and_day() {
        let a = entry(1, "2026-12-04T10:00:00+00:00", 0, false);
        let (g, day) = grouping(&a, None);
        assert!(!g && !day.is_empty(), "first row: header and a day separator");
        // Same author 5 minutes later: grouped, no separator.
        let b = entry(1, "2026-12-04T10:05:00+00:00", 0, false);
        assert_eq!(grouping(&b, Some(&a)), (true, String::new()));
        // 10 minutes later: new header.
        let c = entry(1, "2026-12-04T10:15:00+00:00", 0, false);
        assert!(!grouping(&c, Some(&b)).0);
        // Another author, a reply, a system message: never grouped.
        assert!(!grouping(&entry(2, "2026-12-04T10:16:00+00:00", 0, false), Some(&c)).0);
        assert!(!grouping(&entry(1, "2026-12-04T10:16:00+00:00", 0, true), Some(&c)).0);
        assert!(!grouping(&entry(1, "2026-12-04T10:16:00+00:00", 1, false), Some(&c)).0);
        // A new day: separator, header.
        let d = entry(1, "2026-12-09T10:16:00+00:00", 0, false);
        let (g, day) = grouping(&d, Some(&c));
        assert!(!g && day.ends_with("2026"));
        // A message being sent (no timestamp yet) joins its author's group.
        assert_eq!(grouping(&entry(1, "", 0, false), Some(&d)), (true, String::new()));
    }
}
