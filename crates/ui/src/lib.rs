//! The window. It owns no application state: it renders `Update`s pushed from the
//! state task and reports `Intent`s back. Lists use Slint's virtualized `ListView`,
//! so only visible rows exist as widgets.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::PathBuf;

use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, VecModel};

slint::include_modules!();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRow {
    pub id: u64,
    pub name: String,
    pub unread: bool,
    pub mentions: u32,
    /// Icon image URL, or empty (the initials are shown).
    pub icon: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Header,
    Text,
    Voice,
    Dm,
    /// Someone sitting in the voice channel above (not clickable).
    VoiceMember,
}

/// A person in a voice channel, shown under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatRow {
    pub avatar: String,
    pub muted: bool,
    pub deafened: bool,
    /// Speaking in the call we are in.
    pub speaking: bool,
    /// Live with Go Live (click to watch).
    pub streaming: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Offline,
    Online,
    Idle,
    Dnd,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRow {
    /// `None` for category headers.
    pub id: Option<u64>,
    pub title: String,
    pub kind: ChannelKind,
    pub unread: bool,
    pub mentions: u32,
    /// The other person's status, for one-to-one DMs.
    pub status: Option<Status>,
    /// DMs only: a call is going on there, or ringing you.
    pub call: CallMark,
    /// `VoiceMember` rows only.
    pub seat: Option<SeatRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CallMark {
    #[default]
    None,
    Active,
    RingingYou,
}

/// The call button in an open DM's header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallButton {
    /// Not a DM, or you are already in this call.
    Hidden,
    Start,
    Join,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    /// 0 for a group header.
    pub id: u64,
    pub header: bool,
    pub name: String,
    /// Activity or custom status line.
    pub sub: String,
    pub status: Status,
    /// Name colour (RGB), 0 = default.
    pub color: u32,
    /// Image URL, or empty.
    pub avatar: String,
}

/// Edits of the member list. Indices are positions in the whole list, most of which is never loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemberOp {
    Reset {
        total: usize,
        rows: Vec<(usize, MemberRow)>,
    },
    Set(usize, MemberRow),
    Insert(usize, MemberRow),
    Remove(usize),
    /// Rows `start..=end` are unknown again.
    Clear(usize, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRow {
    pub name: String,
    pub username: String,
    pub status: Status,
    pub activity: String,
    pub roles: String,
    /// Pronouns and bio, once loaded.
    pub about: String,
    pub avatar: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendState {
    Sent,
    Sending,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    /// 0 while the send is in flight.
    pub id: u64,
    /// Nonce of a local (unconfirmed) message, else empty.
    pub key: String,
    pub author: String,
    pub time: String,
    /// Restricted markdown for `StyledText`.
    pub body: String,
    /// Used when `body` fails to parse.
    pub plain: String,
    /// The message's source text (what editing starts from).
    pub raw: String,
    /// One-line preview of the message replied to, or empty.
    pub reply: String,
    pub extras: String,
    pub embeds: Vec<EmbedCard>,
    pub reactions: Vec<ReactionChip>,
    pub author_id: u64,
    pub state: SendState,
    pub edited: bool,
    pub own: bool,
    /// Image URL of the author's picture, or empty.
    pub avatar: String,
    pub thumb: Option<Thumb>,
    /// Continues the previous message's group: no avatar or name, time on hover.
    pub grouped: bool,
    /// Day-separator label above this row ("Today", "7 December 2026"), or empty.
    pub day: String,
    /// "15:37" for the compact rows' hover time.
    pub clock: String,
    /// A system message (no reply, no edit).
    pub system: bool,
}

/// The text of one embed (its image, if any, is the row's `thumb`). Markdown fields are already
/// in the restricted form `StyledText` takes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EmbedCard {
    /// RGB side bar, `None` = the default grey.
    pub color: Option<u32>,
    pub author: String,
    pub title: String,
    /// What clicking the title opens (http(s) only; checked again before opening).
    pub url: String,
    pub body: String,
    /// (name, markdown value)
    pub fields: Vec<(String, String)>,
    pub footer: String,
}

/// The voice panel: which channel, how the connection is doing, and whether it is end-to-end encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceRow {
    pub title: String,
    /// "Connecting…", "Voice Connected", "Reconnecting…"
    pub status: String,
    pub encrypted: bool,
    /// Names of the people talking right now, comma-separated (empty when nobody is).
    pub speaking: String,
    pub muted: bool,
    pub deafened: bool,
}

/// One reaction under a message; clicking it toggles your own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionChip {
    /// The emoji, or `:name:` for a custom one.
    pub label: String,
    pub count: u32,
    pub me: bool,
    /// What the reaction endpoints take (`Emoji::api_key`).
    pub key: String,
}

/// An image shown in a message (the first image attachment or embed image).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thumb {
    /// A copy sized for display.
    pub url: String,
    /// What a click opens.
    pub open: String,
    /// Display size in logical pixels (known up front, so rows never jump when it loads).
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MsgOp {
    Reset(Vec<MessageRow>),
    Insert(usize, MessageRow),
    Set(usize, MessageRow),
    Remove(usize),
    Prepend(Vec<MessageRow>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
    /// Show the chat pane titled so, or hide it (`None`).
    Chat(Option<String>),
    Messages(MsgOp),
    /// "Alice is typing…" or empty.
    Typing(String),
    /// A transient error line above the composer; empty clears it.
    Notice(String),
    Members(MemberOp),
    /// Whether the open channel has a member list (guild channels do, DMs do not).
    MembersShown(bool),
    /// The user panel: your name and status ("online", "idle", "dnd", "invisible").
    Me {
        name: String,
        status: String,
        /// Your avatar's image URL.
        avatar: String,
    },
    /// Your mic / headset state, shown in the user panel in and out of calls.
    SelfAudio { muted: bool, deafened: bool },
    /// Open (or refresh) the profile popup; `None` closes it.
    Profile(Option<ProfileRow>),
    Guilds(Vec<GuildRow>),
    /// Sidebar title, channel rows, and which row (if any) is selected.
    Channels {
        title: String,
        rows: Vec<ChannelRow>,
        selected: Option<u64>,
    },
    /// Which guild button is highlighted; `None` = the DM home button.
    SelectedGuild(Option<u64>),
    /// Several updates applied in order with one wake-up of the UI thread.
    Batch(Vec<Update>),
    /// Whether you may send in the open channel (false disables the composer).
    CanSend(bool),
    /// The voice panel above the user panel; `None` hides it (not in a call).
    Voice(Option<VoiceRow>),
    /// The call button in the open DM's header.
    CallButton(CallButton),
    /// The voice panel's stream line ("Watching X", "LIVE: you are streaming"), empty for none.
    StreamStatus(String),
    Status(String),
    /// A requested image as (width, height, RGBA bytes); `None` if it could not be loaded.
    Image {
        url: String,
        pixels: Option<(u32, u32, Vec<u8>)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// `None` = the DM home button.
    SelectGuild(Option<u64>),
    SelectChannel(u64),
    Send {
        text: String,
        reply_to: Option<u64>,
        file: Option<PathBuf>,
    },
    Edit {
        id: u64,
        text: String,
    },
    Delete(u64),
    /// Toggle a reaction on a message: `None` = the default one (the bar's button).
    React { id: u64, emoji: Option<String> },
    /// Remove a failed local message by its nonce.
    Discard(String),
    LoadOlder,
    /// The composer content changed (the app throttles the network call).
    Typing,
    /// A link the user clicked; the app decides whether to open it.
    OpenLink(String),
    /// The member list was scrolled; this row is at the top.
    MembersScrolled(usize),
    OpenProfile(u64),
    CloseProfile,
    /// A voice channel was clicked.
    JoinVoice(u64),
    LeaveVoice,
    /// The open DM's call button: start a call (and ring) or join the running one.
    Call,
    ToggleMute,
    ToggleDeafen,
    /// A person under a voice channel was clicked (watch their stream if they are live).
    VoiceMember(u64),
    /// The Go Live button: start or stop our stream.
    ToggleGoLive,
    /// Stop watching (or our stream).
    StopStream,
    /// "online", "idle", "dnd" or "invisible".
    SetStatus(String),
    /// A row on screen shows this image; `width`×`height` physical pixels. Asked once per URL.
    NeedImage {
        url: String,
        width: u32,
        height: u32,
    },
}

/// Largest file the attach button accepts (the server enforces the account's real limit).
pub const MAX_UPLOAD: u64 = 25 << 20;
/// Decoded images kept for reuse. Rows on screen hold their own references, so this bounds
/// only what is kept for rows that come back into view.
const IMAGE_BUDGET: usize = 8 << 20;

#[derive(Default)]
struct Images {
    /// `None`: requested and not arrived, or failed. shortcut: failures are not retried until evicted.
    map: HashMap<String, Option<slint::Image>>,
    /// Loaded entries, oldest first, for eviction.
    order: VecDeque<(String, usize)>,
    bytes: usize,
}

thread_local! { static IMAGES: RefCell<Images> = RefCell::default(); }

fn cached(url: &str) -> slint::Image {
    IMAGES
        .with(|c| c.borrow().map.get(url).cloned().flatten())
        .unwrap_or_default()
}

/// Store an arrived image and put it in every row that shows it.
fn image_arrived(w: &MainWindow, url: String, pixels: Option<(u32, u32, Vec<u8>)>) {
    let img = pixels
        .filter(|(w, h, px)| px.len() == (*w as usize) * (*h as usize) * 4)
        .map(|(w, h, px)| {
            slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(&px, w, h))
        });
    IMAGES.with(|c| {
        let mut c = c.borrow_mut();
        c.map.insert(url.clone(), img.clone());
        if let Some(i) = &img {
            let n = (i.size().width * i.size().height * 4) as usize;
            c.bytes += n;
            c.order.push_back((url.clone(), n));
            while c.bytes > IMAGE_BUDGET {
                let Some((old, n)) = c.order.pop_front() else {
                    break;
                };
                c.bytes -= n;
                c.map.remove(&old);
            }
        }
    });
    let Some(img) = img else { return };
    if let Some(m) = IDS.with(|i| i.borrow().messages.clone()) {
        for i in 0..m.row_count() {
            let Some(mut r) = m.row_data(i) else { continue };
            let (a, t) = (r.avatar_url == url, r.thumb_url == url);
            if a {
                r.avatar = img.clone();
            }
            if t {
                r.thumb = img.clone();
            }
            if a || t {
                m.set_row_data(i, r);
            }
        }
    }
    if let Some(m) = IDS.with(|i| i.borrow().members.clone()) {
        m.set_avatar(&url, &img);
    }
    let guilds = w.get_guilds();
    for i in 0..guilds.row_count() {
        if let Some(mut g) = guilds.row_data(i).filter(|g| g.icon_url == url) {
            g.icon = img.clone();
            guilds.set_row_data(i, g);
        }
    }
    let channels = w.get_channels();
    for i in 0..channels.row_count() {
        if let Some(mut c) = channels.row_data(i).filter(|c| c.avatar_url == url) {
            c.avatar = img.clone();
            channels.set_row_data(i, c);
        }
    }
    if w.get_me_avatar_url() == url.as_str() {
        w.set_me_avatar(img.clone());
    }
    let mut p = w.get_profile();
    if p.avatar_url == url {
        p.avatar = img;
        w.set_profile(p);
    }
}

fn status_int(s: Status) -> i32 {
    match s {
        Status::Offline => 0,
        Status::Online => 1,
        Status::Idle => 2,
        Status::Dnd => 3,
    }
}

fn member_item(r: &MemberRow) -> MemberItem {
    MemberItem {
        header: r.header,
        known: true,
        name: r.name.as_str().into(),
        sub: r.sub.as_str().into(),
        status: status_int(r.status),
        has_color: r.color != 0,
        color: slint::Color::from_rgb_u8(
            (r.color >> 16) as u8,
            (r.color >> 8) as u8,
            r.color as u8,
        ),
        avatar: cached(&r.avatar),
        avatar_url: r.avatar.as_str().into(),
    }
}

/// The member list as a Slint model: `total` rows, of which only the loaded ones are stored.
/// A 100 000-member server costs the ~300 rows Discord sends, not 100 000 placeholders.
#[derive(Default)]
struct MemberModel {
    total: Cell<usize>,
    rows: RefCell<BTreeMap<usize, (u64, MemberItem)>>,
    notify: ModelNotify,
}

impl Model for MemberModel {
    type Data = MemberItem;
    fn row_count(&self) -> usize {
        self.total.get()
    }
    fn row_data(&self, i: usize) -> Option<MemberItem> {
        if i >= self.total.get() {
            return None;
        }
        Some(
            self.rows
                .borrow()
                .get(&i)
                .map(|r| r.1.clone())
                .unwrap_or_default(),
        )
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl MemberModel {
    fn apply(&self, op: MemberOp) {
        let mut rows = self.rows.borrow_mut();
        match op {
            MemberOp::Reset { total, rows: new } => {
                *rows = new
                    .iter()
                    .map(|(i, r)| (*i, (r.id, member_item(r))))
                    .collect();
                self.total.set(total);
                drop(rows);
                self.notify.reset();
            }
            MemberOp::Set(i, r) => {
                rows.insert(i, (r.id, member_item(&r)));
                drop(rows);
                if i < self.total.get() {
                    self.notify.row_changed(i);
                }
            }
            MemberOp::Insert(i, r) => {
                let tail = rows.split_off(&i);
                rows.insert(i, (r.id, member_item(&r)));
                rows.extend(tail.into_iter().map(|(k, v)| (k + 1, v)));
                self.total.set(self.total.get() + 1);
                drop(rows);
                self.notify.row_added(i, 1);
            }
            MemberOp::Remove(i) => {
                let tail = rows.split_off(&i);
                rows.extend(
                    tail.into_iter()
                        .filter(|(k, _)| *k != i)
                        .map(|(k, v)| (k - 1, v)),
                );
                let had = self.total.get();
                self.total.set(had.saturating_sub(1));
                drop(rows);
                if i < had {
                    self.notify.row_removed(i, 1);
                }
            }
            MemberOp::Clear(a, b) => {
                rows.retain(|k, _| *k < a || *k > b);
                drop(rows);
                for i in a..=b.min(self.total.get().saturating_sub(1)) {
                    self.notify.row_changed(i);
                }
            }
        }
    }

    fn set_avatar(&self, url: &str, img: &slint::Image) {
        let mut changed = vec![];
        for (i, r) in self.rows.borrow_mut().iter_mut() {
            if r.1.avatar_url == url {
                r.1.avatar = img.clone();
                changed.push(*i);
            }
        }
        for i in changed {
            self.notify.row_changed(i);
        }
    }

    fn id(&self, i: usize) -> Option<u64> {
        self.rows
            .borrow()
            .get(&i)
            .map(|r| r.0)
            .filter(|id| *id != 0)
    }
}

/// Thread-safe sender of updates to the window.
#[derive(Clone)]
pub struct Handle(slint::Weak<MainWindow>);

impl Handle {
    /// `false` once the window is gone.
    pub fn send(&self, u: Update) -> bool {
        self.0.upgrade_in_event_loop(move |w| apply(&w, u)).is_ok()
    }
}

struct Meta {
    id: u64,
    key: String,
    raw: String,
    author: String,
    author_id: u64,
    own: bool,
    reactions: Vec<String>,
}

#[derive(Default)]
struct Ids {
    guilds: Vec<u64>,
    channels: Vec<Option<u64>>,
    /// Same rows as `channels`: what each row is (voice channels join, voice members watch).
    kinds: Vec<ChannelKind>,
    selected_guild: Option<u64>,
    metas: Vec<Meta>,
    reply_to: Option<u64>,
    editing: Option<u64>,
    deleting: Option<u64>,
    /// File to send with the next message.
    file: Option<PathBuf>,
    /// Scroll-to-top fires while a freshly opened list is still settling; ignore it until then.
    older_after: Option<Instant>,
    messages: Option<Rc<VecModel<MessageItem>>>,
    members: Option<Rc<MemberModel>>,
}

thread_local! { static IDS: RefCell<Ids> = RefCell::default(); }

fn styled(md: &str) -> slint::StyledText {
    slint::StyledText::from_markdown(md).unwrap_or_else(|_| slint::StyledText::from_plain_text(md))
}

fn embed_item(e: &EmbedCard) -> EmbedItem {
    EmbedItem {
        has_color: e.color.is_some(),
        color: slint::Color::from_rgb_u8(
            (e.color.unwrap_or(0) >> 16) as u8,
            (e.color.unwrap_or(0) >> 8) as u8,
            e.color.unwrap_or(0) as u8,
        ),
        author: e.author.as_str().into(),
        title: e.title.as_str().into(),
        url: e.url.as_str().into(),
        body: styled(&e.body),
        has_body: !e.body.is_empty(),
        fields: slint::ModelRc::new(slint::VecModel::from(
            e.fields
                .iter()
                .map(|(n, v)| EmbedFieldItem {
                    name: n.as_str().into(),
                    value: styled(v),
                })
                .collect::<Vec<_>>(),
        )),
        footer: e.footer.as_str().into(),
    }
}

fn item(r: &MessageRow) -> MessageItem {
    let body = slint::StyledText::from_markdown(&r.body)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(&r.plain));
    MessageItem {
        author: r.author.as_str().into(),
        time: r.time.as_str().into(),
        body,
        reply: r.reply.as_str().into(),
        extras: r.extras.as_str().into(),
        embeds: slint::ModelRc::new(slint::VecModel::from(
            r.embeds.iter().map(embed_item).collect::<Vec<_>>(),
        )),
        reactions: slint::ModelRc::new(slint::VecModel::from(
            r.reactions
                .iter()
                .map(|c| ReactionItem {
                    label: c.label.as_str().into(),
                    count: c.count as i32,
                    me: c.me,
                })
                .collect::<Vec<_>>(),
        )),
        state: r.state as i32,
        edited: r.edited,
        own: r.own,
        avatar: cached(&r.avatar),
        avatar_url: r.avatar.as_str().into(),
        thumb: r.thumb.as_ref().map(|t| cached(&t.url)).unwrap_or_default(),
        thumb_url: r
            .thumb
            .as_ref()
            .map(|t| t.url.as_str())
            .unwrap_or("")
            .into(),
        thumb_open: r
            .thumb
            .as_ref()
            .map(|t| t.open.as_str())
            .unwrap_or("")
            .into(),
        thumb_w: r.thumb.as_ref().map_or(0.0, |t| t.width as f32),
        thumb_h: r.thumb.as_ref().map_or(0.0, |t| t.height as f32),
        grouped: r.grouped,
        day: r.day.as_str().into(),
        clock: r.clock.as_str().into(),
        system: r.system,
    }
}

fn meta(r: &MessageRow) -> Meta {
    Meta {
        id: r.id,
        key: r.key.clone(),
        raw: r.raw.clone(),
        author: r.author.clone(),
        author_id: r.author_id,
        own: r.own,
        reactions: r.reactions.iter().map(|c| c.key.clone()).collect(),
    }
}

fn clear_compose(w: &MainWindow) {
    IDS.with(|i| {
        let mut i = i.borrow_mut();
        (i.reply_to, i.editing, i.deleting) = (None, None, None);
    });
    w.set_banner_kind(0);
    w.set_banner("".into());
}

fn banner(w: &MainWindow, kind: i32, text: String) {
    w.set_banner_kind(kind);
    w.set_banner(text.into());
}

fn apply_messages(w: &MainWindow, op: MsgOp) {
    let Some(model) = IDS.with(|i| i.borrow().messages.clone()) else {
        return;
    };
    let was_bottom = w.get_at_bottom();
    let stick = match &op {
        MsgOp::Reset(_) => true,
        MsgOp::Insert(i, _) => was_bottom && *i + 1 >= model.row_count(),
        _ => false,
    };
    let mut jump_to = None; // row to bring into view after a prepend
    IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        match op {
            MsgOp::Reset(rows) => {
                ids.older_after = Some(Instant::now() + Duration::from_millis(500));
                ids.metas = rows.iter().map(meta).collect();
                model.set_vec(rows.iter().map(item).collect::<Vec<_>>());
            }
            MsgOp::Insert(i, r) => {
                let at = i.min(ids.metas.len());
                ids.metas.insert(at, meta(&r));
                model.insert(i.min(model.row_count()), item(&r));
            }
            MsgOp::Set(i, r) => {
                if i < model.row_count() {
                    ids.metas[i] = meta(&r);
                    model.set_row_data(i, item(&r));
                }
            }
            MsgOp::Remove(i) => {
                if i < model.row_count() {
                    ids.metas.remove(i);
                    model.remove(i);
                }
            }
            MsgOp::Prepend(rows) => {
                let n = rows.len();
                for (k, r) in rows.iter().enumerate() {
                    ids.metas.insert(k, meta(r));
                    model.insert(k, item(r));
                }
                jump_to = Some(n);
            }
        }
    });
    let n = model.row_count();
    if stick && n > 0 {
        w.invoke_scroll_to_row((n - 1) as i32);
    } else if let Some(row) = jump_to.filter(|_| n > 0) {
        w.invoke_scroll_to_row(row as i32);
    }
}

fn apply(w: &MainWindow, u: Update) {
    match u {
        Update::Chat(title) => {
            clear_compose(w);
            w.set_notice("".into());
            w.set_typing("".into());
            w.set_has_channel(title.is_some());
            // "# name" = a server channel: the header draws a hashtag icon and the composer says "Message #name".
            let t = title.unwrap_or_default();
            match t.strip_prefix("# ") {
                Some(name) => {
                    w.set_chat_is_channel(true);
                    w.set_chat_title(name.into());
                }
                None => {
                    w.set_chat_is_channel(false);
                    w.set_chat_title(t.into());
                }
            }
            if let Some(m) = IDS.with(|i| i.borrow().messages.clone()) {
                m.set_vec(vec![]);
            }
            IDS.with(|i| {
                let mut i = i.borrow_mut();
                i.metas.clear();
                i.file = None;
            });
            w.set_attachment("".into());
            w.set_draft("".into());
            IDS.with(|i| {
                i.borrow_mut().older_after = Some(Instant::now() + Duration::from_millis(500))
            });
        }
        Update::Messages(op) => apply_messages(w, op),
        Update::Typing(t) => w.set_typing(t.into()),
        Update::Members(op) => {
            if let Some(m) = IDS.with(|i| i.borrow().members.clone()) {
                m.apply(op);
            }
        }
        Update::MembersShown(on) => w.set_has_members(on),
        Update::Me { name, status, avatar } => {
            w.set_me_name(name.into());
            w.set_me_status(status.into());
            w.set_me_avatar(cached(&avatar));
            w.set_me_avatar_url(avatar.into());
        }
        Update::SelfAudio { muted, deafened } => {
            w.set_voice_muted(muted);
            w.set_voice_deafened(deafened);
        }
        Update::Profile(p) => match p {
            Some(p) => {
                w.set_profile(ProfileItem {
                    name: p.name.into(),
                    username: p.username.into(),
                    status: status_int(p.status),
                    activity: p.activity.into(),
                    roles: p.roles.into(),
                    about: p.about.into(),
                    avatar: cached(&p.avatar),
                    avatar_url: p.avatar.into(),
                });
                w.set_profile_open(true);
            }
            None => w.set_profile_open(false),
        },
        Update::Notice(t) => w.set_notice(t.into()),
        Update::Guilds(rows) => {
            let sel = IDS.with(|i| i.borrow().selected_guild);
            let items: Vec<GuildItem> = rows
                .iter()
                .map(|g| GuildItem {
                    name: g.name.as_str().into(),
                    initial: initials(&g.name).into(),
                    unread: g.unread,
                    mentions: g.mentions as i32,
                    selected: Some(g.id) == sel,
                    icon: cached(&g.icon),
                    icon_url: g.icon.as_str().into(),
                })
                .collect();
            IDS.with(|i| i.borrow_mut().guilds = rows.iter().map(|g| g.id).collect());
            if let Some(m) = sync(&w.get_guilds(), items) {
                w.set_guilds(m);
            }
        }
        Update::Channels {
            title,
            rows,
            selected,
        } => {
            let items: Vec<ChannelItem> = rows
                .iter()
                .map(|c| ChannelItem {
                    title: c.title.as_str().into(),
                    kind: match c.kind {
                        ChannelKind::Header => 0,
                        ChannelKind::Text => 1,
                        ChannelKind::Voice => 2,
                        ChannelKind::Dm => 3,
                        ChannelKind::VoiceMember => 4,
                    },
                    unread: c.unread,
                    mentions: c.mentions as i32,
                    selected: c.id.is_some() && c.id == selected,
                    status: c.status.map_or(-1, status_int),
                    call: match c.call {
                        CallMark::None => 0,
                        CallMark::Active => 1,
                        CallMark::RingingYou => 2,
                    },
                    avatar: c.seat.as_ref().map(|s| cached(&s.avatar)).unwrap_or_default(),
                    avatar_url: c.seat.as_ref().map_or("", |s| s.avatar.as_str()).into(),
                    muted: c.seat.as_ref().is_some_and(|s| s.muted),
                    deafened: c.seat.as_ref().is_some_and(|s| s.deafened),
                    speaking: c.seat.as_ref().is_some_and(|s| s.speaking),
                    streaming: c.seat.as_ref().is_some_and(|s| s.streaming),
                })
                .collect();
            IDS.with(|i| {
                let mut i = i.borrow_mut();
                i.channels = rows.iter().map(|c| c.id).collect();
                i.kinds = rows.iter().map(|c| c.kind).collect();
            });
            w.set_side_title(title.into());
            if let Some(m) = sync(&w.get_channels(), items) {
                w.set_channels(m);
            }
        }
        Update::SelectedGuild(g) => {
            // Takes effect on the next `Guilds` update, which the app sends right after.
            IDS.with(|i| i.borrow_mut().selected_guild = g);
            w.set_home_selected(g.is_none());
        }
        Update::Batch(list) => list.into_iter().for_each(|u| apply(w, u)),
        Update::CanSend(b) => w.set_can_send(b),
        Update::StreamStatus(s) => w.set_stream_status(s.into()),
        Update::CallButton(b) => w.set_call_button(match b {
            CallButton::Hidden => 0,
            CallButton::Start => 1,
            CallButton::Join => 2,
        }),
        Update::Voice(v) => match v {
            Some(v) => {
                w.set_voice_title(v.title.into());
                w.set_voice_status(v.status.into());
                w.set_voice_encrypted(v.encrypted);
                w.set_voice_speaking(v.speaking.into());
                w.set_voice_muted(v.muted);
                w.set_voice_deafened(v.deafened);
                w.set_in_voice(true);
            }
            None => w.set_in_voice(false),
        },
        Update::Status(s) => w.set_status(s.into()),
        Update::Image { url, pixels } => image_arrived(w, url, pixels),
    }
}

/// Update a model in place when only row contents changed, so list scroll positions survive
/// (replacing the model resets them). Returns a new model only when the row count differs.
fn sync<T: Clone + PartialEq + 'static>(cur: &ModelRc<T>, items: Vec<T>) -> Option<ModelRc<T>> {
    if let Some(vm) = cur
        .as_any()
        .downcast_ref::<VecModel<T>>()
        .filter(|vm| vm.row_count() == items.len())
    {
        for (i, it) in items.into_iter().enumerate() {
            if vm.row_data(i).as_ref() != Some(&it) {
                vm.set_row_data(i, it);
            }
        }
        return None;
    }
    Some(ModelRc::new(VecModel::from(items)))
}

/// "1.2 MB", "340 KB", "12 B".
pub fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{} KB", n / 1024),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// The system's open-file dialog, owned by the active window so the app waits for it.
#[cfg(windows)]
fn pick_file() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    let mut buf = [0u16; 4096];
    // SAFETY: OPENFILENAMEW is plain data; zeroed is its documented "unset" state.
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = unsafe { GetActiveWindow() };
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
    // SAFETY: ofn points at buf, which outlives the call.
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0)?;
    Some(std::ffi::OsString::from_wide(&buf[..n]).into())
}

/// No dialog off Windows; the path comes from QUIETCORD_PICK (for the headless harness).
#[cfg(not(windows))]
fn pick_file() -> Option<PathBuf> {
    std::env::var_os("QUIETCORD_PICK").map(Into::into)
}

/// First letters of up to two words: "My Server" -> "MS".
pub fn initials(name: &str) -> String {
    let mut it = name.split_whitespace().filter_map(|w| w.chars().next());
    let s: String = it.by_ref().take(2).collect();
    if s.is_empty() {
        "?".into()
    } else {
        s.to_uppercase()
    }
}

/// Create the window, call `start` with a [`Handle`] (typically to spawn the state task), and run
/// the event loop until the window closes. Intents are reported through `on_intent` on the UI thread.
pub fn run(
    on_intent: impl Fn(Intent) + 'static,
    start: impl FnOnce(Handle),
) -> Result<(), slint::PlatformError> {
    let w = MainWindow::new()?;
    wire(&w, Rc::new(on_intent));
    start(Handle(w.as_weak()));
    w.run()
}

/// For headless rendering (the `snapshot` example) and tests: a window with no event loop.
#[doc(hidden)]
pub mod testing {
    pub use super::{MainWindow, Update};
    pub fn window(on_intent: impl Fn(super::Intent) + 'static) -> MainWindow {
        let w = MainWindow::new().expect("window");
        super::wire(&w, std::rc::Rc::new(on_intent));
        w
    }
    pub fn apply(w: &MainWindow, u: Update) {
        super::apply(w, u)
    }
}

/// Create the window's models and hook its callbacks to `on_intent`.
fn wire(w: &MainWindow, on_intent: Rc<dyn Fn(Intent)>) {
    let messages = Rc::new(VecModel::<MessageItem>::default());
    IDS.with(|i| i.borrow_mut().messages = Some(messages.clone()));
    w.set_messages(messages.into());
    let members = Rc::new(MemberModel::default());
    IDS.with(|i| i.borrow_mut().members = Some(members.clone()));
    w.set_members(ModelRc::from(members));
    w.set_home_selected(true);
    w.set_status("Connecting…".into());
    let f = on_intent.clone();
    w.on_guild_clicked(move |i| {
        let id = IDS.with(|s| {
            usize::try_from(i)
                .ok()
                .and_then(|i| s.borrow().guilds.get(i).copied())
        });
        if i < 0 || id.is_some() {
            f(Intent::SelectGuild(id));
        }
    });
    let (f, wk) = (on_intent.clone(), w.as_weak());
    w.on_channel_clicked(move |i| {
        let hit = IDS.with(|s| {
            let s = s.borrow();
            let i = usize::try_from(i).ok()?;
            Some((s.channels.get(i).copied().flatten()?, s.kinds.get(i).copied()?))
        });
        if let Some((id, kind)) = hit {
            match kind {
                ChannelKind::Voice => return f(Intent::JoinVoice(id)),
                ChannelKind::VoiceMember => return f(Intent::VoiceMember(id)),
                _ => {}
            }
            f(Intent::SelectChannel(id));







            // Only on a user's click: a focused text input arms the platform's caret-blink timer.
            if let Some(w) = wk.upgrade() {
                w.invoke_focus_composer();
            }
        }
    });
    let weak = w.as_weak();
    let row = move |i: i32| -> Option<(u64, String, String, String, bool)> {
        IDS.with(|s| {
            let s = s.borrow();
            let m = s.metas.get(usize::try_from(i).ok()?)?;
            Some((m.id, m.key.clone(), m.raw.clone(), m.author.clone(), m.own))
        })
    };
    let (wk, r) = (weak.clone(), row.clone());
    w.on_row_reply(move |i| {
        if let (Some((id, _, _, author, _)), Some(w)) = (r(i), wk.upgrade()) {
            if id != 0 {
                IDS.with(|s| {
                    let mut s = s.borrow_mut();
                    (s.reply_to, s.editing) = (Some(id), None);
                });
                banner(&w, 1, format!("Replying to {author}"));
                w.invoke_focus_composer();
            }
        }
    });
    let (wk, r) = (weak.clone(), row.clone());
    let begin_edit = move |i: i32| {
        if let (Some((id, _, raw, _, true)), Some(w)) = (r(i), wk.upgrade()) {
            if id != 0 {
                IDS.with(|s| {
                    let mut s = s.borrow_mut();
                    (s.editing, s.reply_to) = (Some(id), None);
                });
                w.set_draft(raw.into());
                banner(&w, 2, "Editing message".into());
                w.invoke_focus_composer();
            }
        }
    };
    let e = begin_edit.clone();
    w.on_row_edit(move |i| e(i));
    let (wk, r) = (weak.clone(), row.clone());
    w.on_edit_last(move || {
        let n = IDS.with(|s| s.borrow().metas.iter().rposition(|m| m.own && m.id != 0));
        if let (Some(i), Some(_)) = (n, wk.upgrade()) {
            begin_edit(i as i32);
        }
        let _ = &r;
    });
    let (wk, r) = (weak.clone(), row.clone());
    w.on_row_delete(move |i| {
        if let (Some((id, _, _, _, true)), Some(w)) = (r(i), wk.upgrade()) {
            if id != 0 {
                IDS.with(|s| s.borrow_mut().deleting = Some(id));
                banner(&w, 3, "Delete this message?".into());
                w.invoke_focus_composer();
            }
        }
    });
    let (f, r) = (on_intent.clone(), row.clone());
    w.on_row_react(move |i| {
        if let Some((id, ..)) = r(i).filter(|m| m.0 != 0) {
            f(Intent::React { id, emoji: None });
        }
    });
    let f = on_intent.clone();
    w.on_row_react_chip(move |i, chip| {
        let hit = IDS.with(|s| {
            let s = s.borrow();
            let m = s.metas.get(usize::try_from(i).ok()?)?;
            let key = m.reactions.get(usize::try_from(chip).ok()?)?.clone();
            (m.id != 0).then_some((m.id, key))
        });
        if let Some((id, key)) = hit {
            f(Intent::React { id, emoji: Some(key) });
        }
    });
    let f = on_intent.clone();
    w.on_row_profile(move |i| {
        let user = IDS.with(|s| s.borrow().metas.get(usize::try_from(i).ok()?).map(|m| m.author_id));
        if let Some(u) = user.filter(|u| *u != 0) {
            f(Intent::OpenProfile(u));
        }
    });
    let (f, r) = (on_intent.clone(), row);
    w.on_row_discard(move |i| {
        if let Some((_, key, ..)) = r(i).filter(|m| !m.1.is_empty()) {
            f(Intent::Discard(key));
        }
    });
    let (f, wk) = (on_intent.clone(), weak.clone());
    w.on_send(move |text| {
        let Some(w) = wk.upgrade() else { return };
        let (reply_to, editing, deleting, has_file) = IDS.with(|s| {
            let s = s.borrow();
            (s.reply_to, s.editing, s.deleting, s.file.is_some())
        });
        let text = text.to_string();
        if let Some(id) = deleting {
            f(Intent::Delete(id));
        } else if let Some(id) = editing {
            if text.trim().is_empty() {
                return; // an empty edit would be a delete; keep the banner so the user sees nothing happened
            }
            f(Intent::Edit { id, text });
        } else if !text.trim().is_empty() || has_file {
            let file = IDS.with(|s| s.borrow_mut().file.take());
            w.set_attachment("".into());
            f(Intent::Send {
                text,
                reply_to,
                file,
            });
        } else {
            return;
        }
        clear_compose(&w);
        w.set_draft("".into());
    });
    let wk = weak.clone();
    w.on_attach(move || {
        let (Some(w), Some(path)) = (wk.upgrade(), pick_file()) else {
            return;
        };
        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
        if size > MAX_UPLOAD {
            w.set_notice(format!("Files over {} MB can't be sent.", MAX_UPLOAD >> 20).into());
            return;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        w.set_attachment(format!("📎 {name} ({})", human_size(size)).into());
        w.set_notice("".into());
        IDS.with(|s| s.borrow_mut().file = Some(path));
        w.invoke_focus_composer();
    });
    let wk = weak.clone();
    w.on_clear_attachment(move || {
        IDS.with(|s| s.borrow_mut().file = None);
        if let Some(w) = wk.upgrade() {
            w.set_attachment("".into());
        }
    });
    let f = on_intent.clone();
    w.on_need_image(move |url, width, height| {
        let url = url.to_string();
        let new = IMAGES.with(|c| {
            let mut c = c.borrow_mut();
            let new = !c.map.contains_key(&url);
            if new {
                c.map.insert(url.clone(), None);
            }
            new
        });
        if new {
            f(Intent::NeedImage {
                url,
                width: width.clamp(1, 2048) as u32,
                height: height.clamp(1, 2048) as u32,
            });
        }
    });
    let wk = weak;
    w.on_cancel_banner(move || {
        if let Some(w) = wk.upgrade() {
            if w.get_banner_kind() == 2 {
                w.set_draft("".into());
            }
            clear_compose(&w);
        }
    });
    let f = on_intent.clone();
    w.on_load_older(move || {
        if IDS.with(|i| i.borrow().older_after.is_none_or(|t| Instant::now() >= t)) {
            f(Intent::LoadOlder);
        }
    });
    let f = on_intent.clone();
    w.on_typing_edited(move || f(Intent::Typing));
    let f = on_intent.clone();
    w.on_members_scrolled(move |i| f(Intent::MembersScrolled(usize::try_from(i).unwrap_or(0))));
    let f = on_intent.clone();
    w.on_member_clicked(move |i| {
        let id = IDS.with(|s| {
            s.borrow()
                .members
                .as_ref()
                .and_then(|m| m.id(usize::try_from(i).ok()?))
        });
        if let Some(id) = id {
            f(Intent::OpenProfile(id));
        }
    });
    let f = on_intent.clone();
    w.on_close_profile(move || f(Intent::CloseProfile));
    let f = on_intent.clone();
    w.on_leave_voice(move || f(Intent::LeaveVoice));
    let f = on_intent.clone();
    w.on_call_clicked(move || f(Intent::Call));
    let f = on_intent.clone();
    w.on_toggle_mute(move || f(Intent::ToggleMute));
    let f = on_intent.clone();
    w.on_toggle_deafen(move || f(Intent::ToggleDeafen));
    let f = on_intent.clone();
    w.on_toggle_go_live(move || f(Intent::ToggleGoLive));
    let f = on_intent.clone();
    w.on_stop_stream(move || f(Intent::StopStream));
    let f = on_intent.clone();
    w.on_set_status(move |s| f(Intent::SetStatus(s.to_string())));
    w.on_open_link(move |l| on_intent(Intent::OpenLink(l.to_string())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_keeps_model_when_length_matches() {
        let m = ModelRc::new(VecModel::from(vec![1, 2, 3]));
        assert!(sync(&m, vec![1, 9, 3]).is_none());
        assert_eq!(m.row_data(1), Some(9));
        let replaced = sync(&m, vec![1, 2]).expect("different length replaces the model");
        assert_eq!(replaced.row_count(), 2);
    }

    fn row(id: u64) -> MemberRow {
        MemberRow {
            id,
            header: false,
            name: id.to_string(),
            sub: String::new(),
            status: Status::Online,
            color: 0,
            avatar: String::new(),
        }
    }

    #[test]
    fn member_model_is_sparse_and_shifts() {
        let m = MemberModel::default();
        m.apply(MemberOp::Reset {
            total: 100_000,
            rows: vec![(0, row(1)), (1, row(2))],
        });
        assert_eq!(m.row_count(), 100_000);
        assert_eq!(m.rows.borrow().len(), 2, "only loaded rows are stored");
        assert!(
            !m.row_data(50_000).unwrap().known,
            "unloaded rows are placeholders"
        );
        m.apply(MemberOp::Insert(1, row(3)));
        assert_eq!(
            (m.id(0), m.id(1), m.id(2), m.row_count()),
            (Some(1), Some(3), Some(2), 100_001)
        );
        m.apply(MemberOp::Remove(0));
        assert_eq!(
            (m.id(0), m.id(1), m.row_count()),
            (Some(3), Some(2), 100_000)
        );
        m.apply(MemberOp::Clear(0, 0));
        assert_eq!(m.id(0), None);
    }

    #[test]
    fn initials_cases() {
        assert_eq!(initials("My Server"), "MS");
        assert_eq!(initials("rust"), "R");
        assert_eq!(initials("a b c"), "AB");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("日本 語"), "日語");
    }
}
