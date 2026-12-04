//! The window. It owns no application state: it renders `Update`s pushed from the
//! state task and reports `Intent`s back. Lists use Slint's virtualized `ListView`,
//! so only visible rows exist as widgets.

use std::cell::RefCell;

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Update {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intent {
    /// `None` = the DM home button.
    SelectGuild(Option<u64>),
    SelectChannel(u64),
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

#[derive(Default)]
struct Ids {
    guilds: Vec<u64>,
    channels: Vec<Option<u64>>,
    selected_guild: Option<u64>,
}

thread_local! { static IDS: RefCell<Ids> = RefCell::default(); }

fn apply(w: &MainWindow, u: Update) {
    match u {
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
    w.set_home_selected(true);
    w.set_status("Connecting…".into());
    let on_intent = std::rc::Rc::new(on_intent);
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
    w.on_channel_clicked(move |i| {
        if let Some(Some(id)) = IDS.with(|s| {
            usize::try_from(i)
                .ok()
                .and_then(|i| s.borrow().channels.get(i).copied())
        }) {
            on_intent(Intent::SelectChannel(id));
        }
    });
    start(Handle(w.as_weak()));
    w.run()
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
