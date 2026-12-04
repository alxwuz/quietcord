//! The state task's logic: owns the store, turns UI intents into REST calls, gateway events into
//! UI updates. Network calls run as spawned tasks whose results come back through a channel, so
//! nothing here ever awaits the network inline and the loop stays responsive.

use std::sync::Arc;
use std::time::{Duration, Instant};

use model::guild::Ready;
use model::message::Message;
use rest::Rest;
use tokio::sync::mpsc;

use crate::store::{Diff, MsgDiff, PAGE, Store};
use crate::view;

pub type Sink = Arc<dyn Fn(ui::Update) + Send + Sync>;

/// The default reaction of the reaction button.
const REACTION: &str = "👍";
/// Discord shows "typing" for ~10 s; resend a little before it lapses, never more often.
const TYPING_EVERY: Duration = Duration::from_secs(8);
/// Messages arriving in the open channel are acknowledged in one call per this interval.
const ACK_AFTER: Duration = Duration::from_secs(2);

/// Result of a spawned REST call.
pub enum Done {
    History {
        channel: u64,
        before: Option<u64>,
        result: Result<Vec<Message>, String>,
    },
    Sent {
        channel: u64,
        nonce: String,
        result: Result<Message, String>,
    },
    /// A call whose success arrives through the gateway; only failures matter.
    Failed(String),
}

pub struct Session {
    pub store: Store,
    rest: Rest,
    out: Option<Sink>,
    done: mpsc::UnboundedSender<Done>,
    pub guild: Option<u64>,
    pub channel: Option<u64>,
    typing_sent: Option<Instant>,
    /// Latest unread message of the open channel, acked once `ack_due` passes.
    pending_ack: Option<(u64, u64)>,
    ack_due: Option<Instant>,
    auto_open: Option<u64>,
}

pub fn describe(e: &rest::Error) -> String {
    match e {
        rest::Error::Captcha => {
            "Discord asked for a captcha. Do this once in the official client.".into()
        }
        rest::Error::Status(403, _) => "You don't have permission to do that here.".into(),
        rest::Error::Status(404, _) => "That message or channel no longer exists.".into(),
        rest::Error::Status(c, _) => format!("Discord refused the request ({c})."),
        rest::Error::Http(_) => "Network error. Check your connection.".into(),
    }
}

impl Session {
    pub fn new(rest: Rest, out: Option<Sink>) -> (Self, mpsc::UnboundedReceiver<Done>) {
        let (done, rx) = mpsc::unbounded_channel();
        let auto_open = std::env::var("QUIETCORD_OPEN_CHANNEL")
            .ok()
            .and_then(|s| s.parse().ok());
        let s = Self {
            store: Store::default(),
            rest,
            out,
            done,
            guild: None,
            channel: None,
            typing_sent: None,
            pending_ack: None,
            ack_due: None,
            auto_open,
        };
        (s, rx)
    }

    fn emit(&self, u: ui::Update) {
        if let Some(o) = &self.out {
            o(u);
        }
    }

    pub fn status(&self, t: &str) {
        self.emit(ui::Update::Status(t.into()));
    }

    pub fn refresh(&self) {
        let (title, rows) = view::channel_rows(&self.store, self.guild);
        self.emit(ui::Update::SelectedGuild(self.guild));
        self.emit(ui::Update::Guilds(view::guild_rows(&self.store)));
        self.emit(ui::Update::Channels {
            title,
            rows,
            selected: self.channel,
        });
    }

    pub fn on_ready(&mut self, r: Ready) {
        let reopen = self.channel;
        self.store.apply_ready(r);
        if let Some(c) = self.auto_open.take() {
            if let Some(g) = self.store.guild_of(c) {
                (self.guild, self.channel) = (g, None);
                self.open(c);
            }
        } else if let Some(c) = reopen {
            // New session: fetch the window again, but keep the user's draft (no `Chat` update).
            self.channel = Some(c);
            self.store.open(c, self.guild);
            self.fetch(c, None);
        } else {
            self.emit(ui::Update::Status("Select a channel.".into()));
        }
        self.refresh();
    }

    fn open(&mut self, c: u64) {
        self.channel = Some(c);
        self.typing_sent = None;
        let title = self
            .store
            .channel(self.guild, c)
            .map(|c| c.title())
            .unwrap_or_default();
        let is_dm = self.guild.is_none();
        self.store.open(c, self.guild);
        self.emit(ui::Update::Chat(Some(if is_dm {
            title
        } else {
            format!("# {title}")
        })));
        self.fetch(c, None);
    }

    fn fetch(&self, channel: u64, before: Option<u64>) {
        let rest = self.rest.clone();
        let done = self.done.clone();
        tokio::spawn(async move {
            let result = rest
                .messages(channel, before, PAGE)
                .await
                .map_err(|e| describe(&e));
            let _ = done.send(Done::History {
                channel,
                before,
                result,
            });
        });
    }

    /// Run a call whose success is reported by the gateway; a failure becomes a notice.
    fn spawn<F>(&self, f: F)
    where
        F: std::future::Future<Output = Result<(), rest::Error>> + Send + 'static,
    {
        let done = self.done.clone();
        tokio::spawn(async move {
            if let Err(e) = f.await {
                let _ = done.send(Done::Failed(describe(&e)));
            }
        });
    }

    pub fn on_intent(&mut self, i: ui::Intent) {
        match i {
            ui::Intent::SelectGuild(g) => {
                (self.guild, self.channel) = (g, None);
                self.store.close();
                self.emit(ui::Update::Chat(None));
                self.emit(ui::Update::Status("Select a channel.".into()));
                self.refresh();
            }
            ui::Intent::SelectChannel(c) => {
                self.open(c);
                self.refresh();
            }
            ui::Intent::Send { text, reply_to } => {
                let Some(channel) = self.channel else { return };
                let Some((nonce, diffs)) = self.store.begin_send(&text, reply_to) else {
                    return;
                };
                self.forward(&diffs);
                let (rest, done) = (self.rest.clone(), self.done.clone());
                tokio::spawn(async move {
                    let result = rest
                        .send_message(channel, &text, reply_to, &nonce)
                        .await
                        .map_err(|e| describe(&e));
                    let _ = done.send(Done::Sent {
                        channel,
                        nonce,
                        result,
                    });
                });
            }
            ui::Intent::Edit { id, text } => {
                let Some(channel) = self.channel else { return };
                let rest = self.rest.clone();
                self.spawn(async move { rest.edit_message(channel, id, &text).await.map(drop) });
            }
            ui::Intent::Delete(id) => {
                let Some(channel) = self.channel else { return };
                let rest = self.rest.clone();
                self.spawn(async move { rest.delete_message(channel, id).await });
            }
            ui::Intent::React(id) => {
                let Some(channel) = self.channel else { return };
                let mine = self.store.open_channel().and_then(|o| {
                    let m = &o.entries.iter().find(|e| e.msg.id == id)?.msg;
                    m.reactions
                        .iter()
                        .find(|r| r.emoji.name.as_deref() == Some(REACTION))
                        .map(|r| r.me)
                });
                let rest = self.rest.clone();
                self.spawn(
                    async move { rest.react(channel, id, REACTION, mine != Some(true)).await },
                );
            }
            ui::Intent::Discard(key) => {
                let diffs = self.store.discard(&key);
                self.forward(&diffs);
            }
            ui::Intent::LoadOlder => {
                if let Some((channel, first)) = self.store.begin_older() {
                    self.fetch(channel, Some(first));
                }
            }
            ui::Intent::Typing => {
                let Some(channel) = self.channel else { return };
                let now = Instant::now();
                if self
                    .typing_sent
                    .is_some_and(|t| now.duration_since(t) < TYPING_EVERY)
                {
                    return;
                }
                self.typing_sent = Some(now);
                let rest = self.rest.clone();
                self.spawn(async move { rest.typing(channel).await });
            }
            ui::Intent::OpenLink(url) => crate::open::url(&url),
        }
    }

    pub fn on_done(&mut self, d: Done) {
        match d {
            Done::History {
                channel,
                before,
                result,
            } => match result {
                Ok(page) => {
                    let newest = page.first().map(|m| m.id);
                    let diffs = self.store.history(channel, before, page);
                    self.forward(&diffs);
                    self.emit(ui::Update::Notice(String::new()));
                    if before.is_none() {
                        self.ack_if_unread(channel, newest);
                    }
                }
                Err(e) => {
                    if let Some(o) = self.store.open_channel().filter(|o| o.id == channel) {
                        let _ = o; // still the open channel: say why it is empty
                        self.emit(ui::Update::Notice(e));
                    }
                }
            },
            Done::Sent {
                channel,
                nonce,
                result,
            } => {
                let diffs = self
                    .store
                    .send_done(channel, &nonce, result.clone().map_err(drop));
                self.forward(&diffs);
                if let Err(e) = result {
                    self.emit(ui::Update::Notice(e));
                }
            }
            Done::Failed(e) => self.emit(ui::Update::Notice(e)),
        }
    }

    fn ack_if_unread(&self, channel: u64, newest: Option<u64>) {
        let Some(id) = newest else { return };
        let unread = self
            .store
            .channel(self.guild, channel)
            .map(|c| self.store.unread(c));
        if unread.is_some_and(|u| u.unread || u.mentions > 0) {
            let rest = self.rest.clone();
            self.spawn(async move { rest.ack(channel, id).await });
        }
    }

    /// Handle a gateway dispatch; returns the store's diffs (the console mode prints them).
    pub fn on_dispatch(&mut self, t: &str, d: &str) -> Vec<Diff> {
        let diffs = self.store.dispatch(t, d);
        self.forward(&diffs);
        // A message from someone else in the channel being read counts as read.
        // shortcut: assumes the window is focused; milestone 8 gates this on focus.
        for df in &diffs {
            if let Diff::Messages(MsgDiff::Insert(i)) = df {
                let from_other = self.store.open_channel().and_then(|o| {
                    let m = &o.entries.get(*i)?.msg;
                    (m.id != 0 && m.author.id != self.store.me).then_some((o.id, m.id))
                });
                if let Some((c, id)) = from_other {
                    self.pending_ack = Some((c, id));
                    self.ack_due
                        .get_or_insert_with(|| Instant::now() + ACK_AFTER);
                }
            }
        }
        if diffs
            .iter()
            .any(|d| !matches!(d, Diff::Messages(_) | Diff::Typing))
        {
            self.refresh();
        }
        diffs
    }

    /// Push store diffs to the window: message ops and the typing line.
    fn forward(&self, diffs: &[Diff]) {
        for d in diffs {
            match d {
                Diff::Messages(m) => {
                    if let Some(op) = view::message_op(&self.store, m) {
                        self.emit(ui::Update::Messages(op));
                    }
                }
                Diff::Typing => self.emit(ui::Update::Typing(view::typing_text(
                    &self.store.typing_names(),
                ))),
                _ => {}
            }
        }
    }

    /// The next moment the loop must wake: a typing indicator lapsing or a coalesced ack falling due.
    /// Both are plain deadlines, so an idle client sleeps until a real event.
    pub fn deadline(&self) -> Option<tokio::time::Instant> {
        [self.store.typing_deadline(), self.ack_due]
            .into_iter()
            .flatten()
            .min()
            .map(Into::into)
    }

    pub fn on_timer(&mut self) {
        let now = Instant::now();
        if self.store.expire_typing(now) {
            self.emit(ui::Update::Typing(view::typing_text(
                &self.store.typing_names(),
            )));
        }
        if self.ack_due.is_some_and(|t| t <= now) {
            self.ack_due = None;
            if let Some((c, id)) = self.pending_ack.take() {
                let rest = self.rest.clone();
                self.spawn(async move { rest.ack(c, id).await });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;
    use ui::{MessageRow, MsgOp, SendState, Update};

    /// A one-purpose HTTP server: GET messages -> 50 messages, POST -> the created message.
    fn stub() -> (String, Arc<Mutex<Vec<String>>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let log = Arc::new(Mutex::new(vec![]));
        let seen = log.clone();
        std::thread::spawn(move || {
            for conn in l.incoming() {
                let (mut c, seen) = (conn.unwrap(), seen.clone());
                std::thread::spawn(move || {
                    let mut buf = vec![];
                    let mut chunk = [0u8; 4096];
                    loop {
                        let end = loop {
                            if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break p + 4;
                            }
                            match c.read(&mut chunk) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        };
                        let head = String::from_utf8_lossy(&buf[..end]).to_string();
                        let len = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        while buf.len() < end + len {
                            match c.read(&mut chunk) {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                        let body = String::from_utf8_lossy(&buf[end..end + len]).to_string();
                        buf.drain(..end + len);
                        let line = head.lines().next().unwrap().to_string();
                        seen.lock().unwrap().push(line.clone());
                        let json = if line.starts_with("GET /channels/11/messages") {
                            let msgs: Vec<String> = (0..50u64)
                                .map(|i| format!(r#"{{"id":"{}","channel_id":"11","author":{{"id":"5","username":"al"}},"content":"old {}","timestamp":"2026-12-04T10:00:00+00:00"}}"#, 1000 - i, 1000 - i))
                                .collect();
                            format!("[{}]", msgs.join(","))
                        } else if line.starts_with("POST /channels/11/messages") {
                            let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                            format!(
                                r#"{{"id":"5000","channel_id":"11","author":{{"id":"1","username":"me"}},"content":{},"nonce":{}}}"#,
                                v["content"], v["nonce"]
                            )
                        } else {
                            "{}".into()
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{json}",
                            json.len()
                        );
                        if c.write_all(resp.as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        (base, log)
    }

    fn ready() -> Ready {
        serde_json::from_str(r#"{
            "user": {"id":"1","username":"me"},
            "guilds": [{"id":"100","properties":{"name":"G","owner_id":"9"},
              "roles":[{"id":"100","permissions":"3072"}],
              "channels":[{"id":"11","type":0,"name":"general","position":0,"last_message_id":"1000"}]}],
            "merged_members": [[{"user_id":"1","roles":[]}]]
        }"#).unwrap()
    }

    fn replay(rows: &mut Vec<MessageRow>, op: MsgOp) {
        match op {
            MsgOp::Reset(r) => *rows = r,
            MsgOp::Insert(i, r) => rows.insert(i, r),
            MsgOp::Set(i, r) => rows[i] = r,
            MsgOp::Remove(i) => {
                rows.remove(i);
            }
            MsgOp::Prepend(r) => {
                rows.splice(0..0, r);
            }
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn open_channel_loads_history_and_a_sent_message_appears_once() {
        let (base, log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let updates = Arc::new(Mutex::new(Vec::<Update>::new()));
        let u = updates.clone();
        let (mut s, mut done) =
            Session::new(rest, Some(Arc::new(move |x| u.lock().unwrap().push(x))));
        s.on_ready(ready());

        s.on_intent(ui::Intent::SelectGuild(Some(100)));
        s.on_intent(ui::Intent::SelectChannel(11));
        let d = done.recv().await.unwrap();
        s.on_done(d);

        let rows = || {
            let mut rows = vec![];
            for up in updates.lock().unwrap().iter().cloned() {
                match up {
                    Update::Messages(op) => replay(&mut rows, op),
                    Update::Chat(_) => rows.clear(),
                    _ => {}
                }
            }
            rows
        };
        let r = rows();
        assert_eq!(r.len(), 50);
        assert_eq!(r[0].raw, "old 951", "oldest first");
        assert_eq!(r[49].raw, "old 1000");

        // Send: shown immediately as sending, then confirmed by REST and echoed by the gateway.
        s.on_intent(ui::Intent::Send {
            text: "hello".into(),
            reply_to: None,
        });
        let r = rows();
        assert_eq!((r.len(), r[50].state), (51, SendState::Sending));
        let d = done.recv().await.unwrap();
        s.on_done(d);
        s.on_dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"5000","channel_id":"11","guild_id":"100","author":{"id":"1","username":"me"},"content":"hello","nonce":"x"}"#,
        );
        let r = rows();
        assert_eq!(
            r.iter().filter(|m| m.raw == "hello").count(),
            1,
            "exactly once"
        );
        assert_eq!(
            (r.len(), r[50].state, r[50].id),
            (51, SendState::Sent, 5000)
        );
        let reqs = log.lock().unwrap().clone();
        assert!(
            reqs.iter()
                .any(|l| l.starts_with("GET /channels/11/messages?limit=50")),
            "{reqs:?}"
        );
        assert!(
            reqs.iter()
                .any(|l| l.starts_with("POST /channels/11/messages")),
            "{reqs:?}"
        );
    }
}
