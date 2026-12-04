//! The window. It owns no application state: it renders `Update`s pushed from the
//! state task and reports `Intent`s back. Lists use Slint's virtualized `ListView`,
//! so only visible rows exist as widgets.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, VecModel};

slint::include_modules!();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuildRow {
    pub id: u64,
    pub name: String,
    pub unread: bool,
    pub mentions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelKind {
    Header,
    Text,
    Voice,
    Dm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelRow {
    /// `None` for category headers.
    pub id: Option<u64>,
    pub title: String,
    pub kind: ChannelKind,
    pub unread: bool,
    pub mentions: u32,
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
    pub reactions: String,
    pub state: SendState,
    pub edited: bool,
    pub own: bool,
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
    Guilds(Vec<GuildRow>),
    /// Sidebar title, channel rows, and which row (if any) is selected.
    Channels {
        title: String,
        rows: Vec<ChannelRow>,
        selected: Option<u64>,
    },
    /// Which guild button is highlighted; `None` = the DM home button.
    SelectedGuild(Option<u64>),
    Status(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    /// `None` = the DM home button.
    SelectGuild(Option<u64>),
    SelectChannel(u64),
    Send {
        text: String,
        reply_to: Option<u64>,
    },
    Edit {
        id: u64,
        text: String,
    },
    Delete(u64),
    /// Toggle the default reaction on a message.
    React(u64),
    /// Remove a failed local message by its nonce.
    Discard(String),
    LoadOlder,
    /// The composer content changed (the app throttles the network call).
    Typing,
    /// A link the user clicked; the app decides whether to open it.
    OpenLink(String),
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
    own: bool,
}

#[derive(Default)]
struct Ids {
    guilds: Vec<u64>,
    channels: Vec<Option<u64>>,
    selected_guild: Option<u64>,
    metas: Vec<Meta>,
    reply_to: Option<u64>,
    editing: Option<u64>,
    deleting: Option<u64>,
    /// Scroll-to-top fires while a freshly opened list is still settling; ignore it until then.
    older_after: Option<Instant>,
    messages: Option<Rc<VecModel<MessageItem>>>,
}

thread_local! { static IDS: RefCell<Ids> = RefCell::default(); }

fn item(r: &MessageRow) -> MessageItem {
    let body = slint::StyledText::from_markdown(&r.body)
        .unwrap_or_else(|_| slint::StyledText::from_plain_text(&r.plain));
    MessageItem {
        author: r.author.as_str().into(),
        time: r.time.as_str().into(),
        body,
        reply: r.reply.as_str().into(),
        extras: r.extras.as_str().into(),
        reactions: r.reactions.as_str().into(),
        state: r.state as i32,
        edited: r.edited,
        own: r.own,
    }
}

fn meta(r: &MessageRow) -> Meta {
    Meta {
        id: r.id,
        key: r.key.clone(),
        raw: r.raw.clone(),
        author: r.author.clone(),
        own: r.own,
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
            w.set_chat_title(title.unwrap_or_default().into());
            if let Some(m) = IDS.with(|i| i.borrow().messages.clone()) {
                m.set_vec(vec![]);
            }
            IDS.with(|i| i.borrow_mut().metas.clear());
            w.set_draft("".into());
            IDS.with(|i| {
                i.borrow_mut().older_after = Some(Instant::now() + Duration::from_millis(500))
            });
        }
        Update::Messages(op) => apply_messages(w, op),
        Update::Typing(t) => w.set_typing(t.into()),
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
                    },
                    unread: c.unread,
                    mentions: c.mentions as i32,
                    selected: c.id.is_some() && c.id == selected,
                })
                .collect();
            IDS.with(|i| i.borrow_mut().channels = rows.iter().map(|c| c.id).collect());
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
        Update::Status(s) => w.set_status(s.into()),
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
        if let Some(Some(id)) = IDS.with(|s| {
            usize::try_from(i)
                .ok()
                .and_then(|i| s.borrow().channels.get(i).copied())
        }) {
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
            f(Intent::React(id));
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
        let (reply_to, editing, deleting) = IDS.with(|s| {
            let s = s.borrow();
            (s.reply_to, s.editing, s.deleting)
        });
        let text = text.to_string();
        if let Some(id) = deleting {
            f(Intent::Delete(id));
        } else if let Some(id) = editing {
            if text.trim().is_empty() {
                return; // an empty edit would be a delete; keep the banner so the user sees nothing happened
            }
            f(Intent::Edit { id, text });
        } else if !text.trim().is_empty() {
            f(Intent::Send { text, reply_to });
        } else {
            return;
        }
        clear_compose(&w);
        w.set_draft("".into());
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

    #[test]
    fn initials_cases() {
        assert_eq!(initials("My Server"), "MS");
        assert_eq!(initials("rust"), "R");
        assert_eq!(initials("a b c"), "AB");
        assert_eq!(initials("  "), "?");
        assert_eq!(initials("日本 語"), "日語");
    }
}
