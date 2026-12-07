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
use model::member::{presence_payload, subscribe_payload};
use model::voice::{VoiceServer, VoiceState, voice_state_payload};
use voice::call::{self, CallEvent};

pub type Sink = Arc<dyn Fn(ui::Update) + Send + Sync>;

/// The default reaction of the reaction button.
const REACTION: &str = "👍";
/// Discord shows "typing" for ~10 s; resend a little before it lapses, never more often.
const TYPING_EVERY: Duration = Duration::from_secs(8);
/// Messages arriving in the open channel are acknowledged in one call per this interval.
const ACK_AFTER: Duration = Duration::from_secs(2);
/// Images downloaded and decoded at once; more wait their turn.
const IMAGE_JOBS: usize = 4;
/// Largest image download accepted.
const MAX_IMAGE: usize = 8 << 20;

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
    /// Profile text for the popup (bio, pronouns), or `None` when it could not be loaded.
    Profile { user: u64, about: Option<String> },
    /// Something happened in call number `call` (audio frames go elsewhere, not through here).
    Voice { call: u64, event: CallEvent },
    /// Call number `call` ended.
    VoiceEnded { call: u64, end: voice::conn::End },
    /// Something happened on stream connection number `call`.
    Stream { call: u64, event: CallEvent },
    StreamEnded { call: u64, end: voice::conn::End },
}

/// Joining voice takes two main-gateway events; the call runs once both are in.
enum Voice {
    Idle,
    Joining {
        guild: Option<u64>,
        channel: u64,
        session_id: Option<String>,
        /// (token, endpoint)
        server: Option<(String, String)>,
    },
    InCall {
        guild: Option<u64>,
        channel: u64,
        call: u64,
        /// Dropping this ends the call task.
        _cmds: mpsc::Sender<call::Cmd>,
        /// Microphone and speakers; dropping it stops and joins the audio threads.
        /// `None` if the devices could not be opened (the call still connects).
        audio: Option<voice::audio::Engine>,
        /// Who is talking right now.
        speaking: std::collections::BTreeSet<u64>,
        encrypted: bool,
        /// Our voice session id: stream connections identify with it too.
        session_id: String,
    },
}

/// Go Live: watching someone's stream, or our own. Like voice, two main-gateway events
/// (STREAM_CREATE, STREAM_SERVER_UPDATE) must arrive before the stream connection starts.
enum Stream {
    Idle,
    Pending {
        key: String,
        own: bool,
        rtc_server_id: Option<u64>,
        /// (token, endpoint)
        server: Option<(String, String)>,
    },
    Live {
        key: String,
        own: bool,
        call: u64,
        /// Dropping this ends the stream connection.
        _cmds: mpsc::Sender<call::Cmd>,
    },
}

impl Stream {
    fn key(&self) -> Option<&str> {
        match self {
            Stream::Idle => None,
            Stream::Pending { key, .. } | Stream::Live { key, .. } => Some(key),
        }
    }
}

/// Rows of the member list to subscribe to when row `first` is at the top of the view: the first
/// 100 always (Discord expects it), plus the 100-row chunk in view and the next one.
pub fn member_ranges(first: usize) -> Vec<[usize; 2]> {
    let c = first / 100;
    let mut v = vec![[0, 99]];
    v.extend(
        [c, c + 1]
            .into_iter()
            .filter(|k| *k > 0)
            .map(|k| [k * 100, k * 100 + 99]),
    );
    v
}

pub struct Session {
    pub store: Store,
    rest: Rest,
    /// Raw payloads for the gateway (subscriptions, presence).
    gw: mpsc::UnboundedSender<String>,
    member_ranges: Vec<[usize; 2]>,
    /// User whose profile popup is open.
    profile: Option<u64>,
    out: Option<Sink>,
    done: mpsc::UnboundedSender<Done>,
    pub guild: Option<u64>,
    pub channel: Option<u64>,
    typing_sent: Option<Instant>,
    /// Latest unread message of the open channel, acked once `ack_due` passes.
    pending_ack: Option<(u64, u64)>,
    ack_due: Option<Instant>,
    auto_open: Option<u64>,
    auto_voice: Option<u64>,
    image_jobs: Arc<tokio::sync::Semaphore>,
    /// What `refresh` last sent.
    shown: std::cell::RefCell<Option<Shown>>,
    /// Whether the open channel allows sending (no typing notices otherwise).
    can_send: bool,
    voice: Voice,
    stream: Stream,
    /// Numbers calls, so a late event from an ended call is not mistaken for the current one.
    calls: u64,
    /// Self mute / deafen, kept across calls and told to Discord in op 4.
    muted: bool,
    deafened: bool,
    /// TLS for voice servers (the same rustls config as everything else); `None` in tests.
    voice_connector: Option<voice::Connector>,
}

pub fn describe(e: &rest::Error) -> String {
    match e {
        rest::Error::Captcha => {
            "Discord asked for a captcha. Do this once in the official client.".into()
        }
        rest::Error::Status(403, _) => "You don't have permission to do that here.".into(),
        rest::Error::Status(404, _) => "That message or channel no longer exists.".into(),
        rest::Error::Status(413, _) => "That file is too large for your account.".into(),
        rest::Error::Status(c, _) => format!("Discord refused the request ({c})."),
        rest::Error::Http(_) => "Network error. Check your connection.".into(),
    }
}

/// The sidebar as last sent to the UI, so `refresh` can skip what did not change.
#[derive(PartialEq)]
struct Shown {
    guild: Option<u64>,
    guilds: Vec<ui::GuildRow>,
    title: String,
    rows: Vec<ui::ChannelRow>,
    selected: Option<u64>,
}

impl Session {
    pub fn new(
        rest: Rest,
        gw: mpsc::UnboundedSender<String>,
        out: Option<Sink>,
    ) -> (Self, mpsc::UnboundedReceiver<Done>) {
        let (done, rx) = mpsc::unbounded_channel();
        let auto_open = std::env::var("QUIETCORD_OPEN_CHANNEL")
            .ok()
            .and_then(|s| s.parse().ok());
        // Benchmark aid: join this voice channel (or DM call) right after READY.
        let auto_voice = std::env::var("QUIETCORD_JOIN_VOICE")
            .ok()
            .and_then(|s| s.parse().ok());
        let s = Self {
            store: Store::default(),
            rest,
            gw,
            member_ranges: vec![],
            profile: None,
            out,
            done,
            guild: None,
            channel: None,
            typing_sent: None,
            pending_ack: None,
            ack_due: None,
            auto_open,
            auto_voice,
            image_jobs: Arc::new(tokio::sync::Semaphore::new(IMAGE_JOBS)),
            shown: std::cell::RefCell::new(None),
            can_send: true,
            voice: Voice::Idle,
            stream: Stream::Idle,
            calls: 0,
            muted: false,
            deafened: false,
            voice_connector: None,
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

    /// TLS for voice servers; set once by the app (tests leave it unset).
    pub fn set_voice_connector(&mut self, c: voice::Connector) {
        self.voice_connector = Some(c);
    }

    /// Join `channel` (a guild voice channel or a DM call); leaves the current call first.
    fn join_voice(&mut self, channel: u64) {
        self.leave_voice();
        let guild = self.store.guild_of(channel).flatten();
        let _ = self.gw.send(voice_state_payload(guild, Some(channel), self.muted, self.deafened));
        self.voice = Voice::Joining { guild, channel, session_id: None, server: None };
        self.voice_panel("Connecting…", false);
    }

    fn leave_voice(&mut self) {
        self.stop_stream();
        let guild = match &self.voice {
            Voice::Idle => return,
            Voice::Joining { guild, .. } | Voice::InCall { guild, .. } => *guild,
        };
        let _ = self.gw.send(voice_state_payload(guild, None, false, false));
        self.voice = Voice::Idle; // drops the command sender: the call task ends
        self.store.clear_speaking();
        self.emit(ui::Update::Voice(None));
        self.refresh();
    }

    /// The open DM's call button: start, join, or nothing (not a DM, or already in its call).
    fn call_button(&self) {
        let b = match (self.guild, self.channel) {
            (None, Some(c)) => {
                let mine = matches!(self.voice,
                    Voice::Joining { channel, .. } | Voice::InCall { channel, .. } if channel == c);
                match self.store.dm_call(c) {
                    _ if mine => ui::CallButton::Hidden,
                    Some(call) if !call.in_call.is_empty() => ui::CallButton::Join,
                    _ => ui::CallButton::Start,
                }
            }
            _ => ui::CallButton::Hidden,
        };
        self.emit(ui::Update::CallButton(b));
    }

    /// The DM call button: join the running call, or start one and ring the others.
    fn call_open_dm(&mut self) {
        let (None, Some(c)) = (self.guild, self.channel) else { return };
        let running = self.store.dm_call(c).is_some_and(|call| !call.in_call.is_empty());
        self.join_voice(c);
        if !running {
            let rest = self.rest.clone();
            self.spawn(async move { rest.ring(c).await });
        }
        self.call_button();
    }

    fn voice_panel(&self, status: &str, encrypted: bool) {
        let channel = match &self.voice {
            Voice::Idle => return,
            Voice::Joining { channel, .. } | Voice::InCall { channel, .. } => *channel,
        };
        let guild = self.store.guild_of(channel).flatten();
        let title = self.store.channel(guild, channel).map(|c| c.title()).unwrap_or_default();
        let speaking = match &self.voice {
            Voice::InCall { speaking, .. } => {
                speaking.iter().map(|u| self.store.user_name(*u)).collect::<Vec<_>>().join(", ")
            }
            _ => String::new(),
        };
        self.emit(ui::Update::Voice(Some(ui::VoiceRow {
            title,
            status: status.into(),
            encrypted,
            speaking,
            muted: self.muted,
            deafened: self.deafened,
        })));
    }

    /// Mute / deafen: the audio threads stop sending / playing, and Discord shows the icons (op 4).
    /// Deafening also mutes, as in the official client.
    fn set_mute_deaf(&mut self, muted: bool, deafened: bool) {
        self.muted = muted || deafened;
        self.deafened = deafened;
        self.emit(ui::Update::SelfAudio { muted: self.muted, deafened: self.deafened });
        let target = match &self.voice {
            Voice::InCall { guild, channel, audio, .. } => {
                if let Some(a) = audio {
                    a.set_muted(self.muted);
                    a.set_deafened(self.deafened);
                }
                Some((*guild, *channel))
            }
            Voice::Joining { guild, channel, .. } => Some((*guild, *channel)),
            Voice::Idle => None,
        };
        if let Some((g, c)) = target {
            let _ = self.gw.send(voice_state_payload(g, Some(c), self.muted, self.deafened));
            let (status, enc) = match &self.voice {
                Voice::InCall { encrypted, .. } => ("Voice Connected", *encrypted),
                _ => ("Connecting…", false),
            };
            self.voice_panel(status, enc);
        }
    }

    /// Our own VOICE_STATE_UPDATE and the VOICE_SERVER_UPDATE: collect both, then start the call.
    fn on_voice_dispatch(&mut self, t: &str, d: &str) {
        match t {
            "VOICE_STATE_UPDATE" => {
                let Ok(s) = serde_json::from_str::<VoiceState>(d) else { return };
                if s.user_id != self.store.me {
                    return; // other people's voice states: for the speaking list later
                }
                if s.channel_id.is_none() {
                    // Disconnected by Discord (or by another client of ours).
                    if !matches!(self.voice, Voice::Idle) {
                        self.voice = Voice::Idle;
                        self.emit(ui::Update::Voice(None));
                    }
                    return;
                }
                if let Voice::Joining { channel, session_id, .. } = &mut self.voice
                    && s.channel_id == Some(*channel)
                {
                    *session_id = Some(s.session_id);
                }
            }
            "VOICE_SERVER_UPDATE" => {
                let Ok(s) = serde_json::from_str::<VoiceServer>(d) else { return };
                if let (Voice::Joining { server, .. }, Some(endpoint)) = (&mut self.voice, s.endpoint) {
                    *server = Some((s.token, endpoint));
                }
            }
            _ => return,
        }
        self.start_call();
    }

    fn start_call(&mut self) {
        let Voice::Joining { guild, channel, session_id: Some(session_id), server: Some((token, endpoint)) } =
            &self.voice
        else {
            return;
        };
        let (guild, channel) = (*guild, *channel);
        let voice_session = session_id.clone();
        let join = voice::proto::Join {
            endpoint: endpoint.clone(),
            server_id: guild.unwrap_or(channel),
            channel_id: channel,
            user_id: self.store.me,
            session_id: session_id.clone(),
            token: token.clone(),
            stream: false,
        };
        self.calls += 1;
        let n = self.calls;
        let cfg = call::Config { url: join.url(), join, connector: self.voice_connector.clone() };
        let (etx, mut erx) = mpsc::channel(256);
        let (ctx, crx) = mpsc::channel(64);
        let done = self.done.clone();
        // Audio threads exist only for the call (ARCHITECTURE.md section 5); the call works without them.
        let audio = match voice::audio::Engine::start(ctx.clone()) {
            Ok(a) => {
                a.set_muted(self.muted);
                a.set_deafened(self.deafened);
                Some(a)
            }
            Err(e) => {
                self.emit(ui::Update::Notice(format!("Could not open audio devices: {e}")));
                None
            }
        };
        let player = audio.as_ref().map(voice::audio::Engine::player);
        let task = tokio::spawn(call::run(cfg, etx, crx));
        let done2 = done.clone();
        // Received audio goes straight to the render thread; everything else to the state task.
        tokio::spawn(async move {
            while let Some(event) = erx.recv().await {
                if let CallEvent::Audio { user_id, sequence, opus } = event {
                    if let Some(p) = &player {
                        let _ = p.try_send(voice::audio::Frame { user: user_id, sequence, opus });
                    }
                    continue;
                }
                if done2.send(Done::Voice { call: n, event }).is_err() {
                    return;
                }
            }
        });
        tokio::spawn(async move {
            let end = task.await.unwrap_or(voice::conn::End::Left);
            let _ = done.send(Done::VoiceEnded { call: n, end });
        });
        self.voice = Voice::InCall {
            guild,
            channel,
            call: n,
            _cmds: ctx,
            audio,
            speaking: Default::default(),
            encrypted: false,
            session_id: voice_session,
        };
        self.voice_panel("Connecting…", false);
    }

    fn on_call_event(&mut self, n: u64, event: CallEvent) {
        if !matches!(self.voice, Voice::InCall { call, .. } if call == n) {
            return;
        }
        let Voice::InCall { speaking, encrypted, .. } = &mut self.voice else { return };
        // The lock shows only once DAVE really encrypts (Encrypted), not when it is merely negotiated.
        let status = match event {
            CallEvent::Connected { .. } => "Voice Connected",
            CallEvent::Encrypted(on) => {
                *encrypted = on;
                "Voice Connected"
            }
            CallEvent::Reconnecting => "Reconnecting…",
            CallEvent::Speaking { user_id, speaking: on } => {
                let changed = if on { speaking.insert(user_id) } else { speaking.remove(&user_id) };
                if !changed {
                    return;
                }
                // The channel list's speaking rings (refresh sends only what changed).
                self.store.set_speaking(user_id, on);
                self.refresh();
                let Voice::InCall { encrypted, .. } = &self.voice else { return };
                let enc = *encrypted;
                self.voice_panel("Voice Connected", enc);
                return;
            }
            CallEvent::Left(user_id) => {
                if !speaking.remove(&user_id) {
                    return;
                }
                "Voice Connected"
            }
            _ => return,
        };
        let enc = *encrypted;
        self.voice_panel(status, enc);
    }

    fn on_call_ended(&mut self, n: u64, end: voice::conn::End) {
        if !matches!(self.voice, Voice::InCall { call, .. } if call == n) {
            return; // an earlier call, or we already left
        }
        self.leave_voice();
        self.call_button();
        let why = match end {
            voice::conn::End::Left => return,
            voice::conn::End::Gone(4014) => "Disconnected from voice.".to_string(),
            voice::conn::End::Gone(c) | voice::conn::End::Fatal(c) => format!("Voice disconnected ({c})."),
        };
        self.emit(ui::Update::Notice(why));
    }

    /// The voice call we are in: (guild, channel, voice session id), if connected.
    fn in_call(&self) -> Option<(Option<u64>, u64, String)> {
        match &self.voice {
            Voice::InCall { guild, channel, session_id, .. } => Some((*guild, *channel, session_id.clone())),
            _ => None,
        }
    }

    /// Clicking a person under a voice channel: watch their stream if they are live.
    fn watch_stream(&mut self, user: u64) {
        if user == self.store.me || !self.store.is_streaming(user) {
            return;
        }
        let Some((guild, channel, _)) = self.in_call() else {
            self.emit(ui::Update::Notice("Join the voice channel to watch a stream.".into()));
            return;
        };
        let key = model::voice::stream::key(guild, channel, user);
        if self.stream.key() == Some(key.as_str()) {
            return;
        }
        self.stop_stream();
        let _ = self.gw.send(model::voice::stream::watch(&key));
        self.stream = Stream::Pending { key, own: false, rtc_server_id: None, server: None };
        self.stream_panel();
    }

    /// The Go Live button: start our stream in the call we are in, or stop it.
    fn toggle_go_live(&mut self) {
        if matches!(&self.stream, Stream::Pending { own: true, .. } | Stream::Live { own: true, .. }) {
            self.stop_stream();
            return;
        }
        let Some((guild, channel, _)) = self.in_call() else { return };
        self.stop_stream();
        let key = model::voice::stream::key(guild, channel, self.store.me);
        let _ = self.gw.send(model::voice::stream::create(guild, channel));
        let _ = self.gw.send(model::voice::stream::set_paused(&key, false));
        self.stream = Stream::Pending { key, own: true, rtc_server_id: None, server: None };
        self.stream_panel();
    }

    fn stop_stream(&mut self) {
        let Some(key) = self.stream.key().map(str::to_owned) else { return };
        let _ = self.gw.send(model::voice::stream::delete(&key));
        self.stream = Stream::Idle; // drops the command sender: the stream connection ends
        self.stream_panel();
    }

    /// The stream line in the voice panel.
    fn stream_panel(&self) {
        let text = match &self.stream {
            Stream::Idle => String::new(),
            Stream::Pending { own: true, .. } => "Starting your stream…".into(),
            Stream::Live { own: true, .. } => "LIVE: you are streaming".into(),
            Stream::Pending { key, .. } | Stream::Live { key, .. } => {
                let who = model::voice::stream::key_user(key).map(|u| self.store.user_name(u)).unwrap_or_default();
                format!("Watching {who}")
            }
        };
        self.emit(ui::Update::StreamStatus(text));
    }

    fn on_stream_dispatch(&mut self, t: &str, d: &str) {
        use model::voice::stream;
        match t {
            "STREAM_CREATE" => {
                let Ok(c) = serde_json::from_str::<stream::Create>(d) else { return };
                if let Stream::Pending { key, rtc_server_id, .. } = &mut self.stream
                    && *key == c.stream_key
                {
                    *rtc_server_id = Some(c.rtc_server_id);
                }
            }
            "STREAM_SERVER_UPDATE" => {
                let Ok(s) = serde_json::from_str::<stream::Server>(d) else { return };
                if let (Stream::Pending { key, server, .. }, Some(endpoint)) = (&mut self.stream, s.endpoint)
                    && *key == s.stream_key
                {
                    *server = Some((s.token, endpoint));
                }
            }
            "STREAM_DELETE" => {
                let Ok(x) = serde_json::from_str::<stream::Delete>(d) else { return };
                if self.stream.key() == Some(x.stream_key.as_str()) {
                    self.stream = Stream::Idle;
                    self.stream_panel();
                    if let Some(r) = x.reason.filter(|r| r != "user_requested") {
                        self.emit(ui::Update::Notice(format!("Stream ended ({r}).")));
                    }
                }
                return;
            }
            _ => return,
        }
        self.start_stream();
    }

    /// Both stream events are in: open the stream connection (same protocol as voice).
    fn start_stream(&mut self) {
        let Stream::Pending { key, own, rtc_server_id: Some(rtc), server: Some((token, endpoint)) } = &self.stream else {
            return;
        };
        let Some((_, _, session_id)) = self.in_call() else { return };
        let (key, own, rtc) = (key.clone(), *own, *rtc);
        let join = voice::proto::Join {
            endpoint: endpoint.clone(),
            server_id: rtc,
            // DAVE group of a stream: rtc_server_id - 1 *(community: open-source Go Live client)*.
            channel_id: rtc.saturating_sub(1),
            user_id: self.store.me,
            session_id,
            token: token.clone(),
            stream: true,
        };
        self.calls += 1;
        let n = self.calls;
        let cfg = call::Config { url: join.url(), join, connector: self.voice_connector.clone() };
        let (etx, mut erx) = mpsc::channel(256);
        let (ctx, crx) = mpsc::channel(64);
        // A stream's sound plays through the call's speakers.
        let player = match &self.voice {
            Voice::InCall { audio: Some(a), .. } => Some(a.player()),
            _ => None,
        };
        let task = tokio::spawn(call::run(cfg, etx, crx));
        let (done, done2) = (self.done.clone(), self.done.clone());
        tokio::spawn(async move {
            while let Some(event) = erx.recv().await {
                if let CallEvent::Audio { user_id, sequence, opus } = event {
                    if let Some(p) = &player {
                        let _ = p.try_send(voice::audio::Frame { user: user_id, sequence, opus });
                    }
                    continue;
                }
                if done2.send(Done::Stream { call: n, event }).is_err() {
                    return;
                }
            }
        });
        tokio::spawn(async move {
            let end = task.await.unwrap_or(voice::conn::End::Left);
            let _ = done.send(Done::StreamEnded { call: n, end });
        });
        self.stream = Stream::Live { key, own, call: n, _cmds: ctx };
        self.stream_panel();
    }

    fn on_stream_event(&mut self, n: u64, _event: CallEvent) {
        if !matches!(self.stream, Stream::Live { call, .. } if call == n) {
            return;
        }
        // Video frames are not decoded yet (M7 in progress): the trace shows what arrives.
    }

    fn on_stream_ended(&mut self, n: u64, end: voice::conn::End) {
        if !matches!(self.stream, Stream::Live { call, .. } if call == n) {
            return;
        }
        self.stream = Stream::Idle;
        self.stream_panel();
        if !matches!(end, voice::conn::End::Left) {
            self.emit(ui::Update::Notice("Stream disconnected.".into()));
        }
    }

    /// Push the server rail and channel list to the UI: only the parts that differ from what was
    /// last sent, as one `Batch` (one wake-up of the UI thread). Measured live: most dispatches that
    /// reach here (an unread in an already-unread or muted channel, ...) change nothing visible,
    /// and each of the three separate updates sent before woke the UI thread.
    pub fn refresh(&self) {
        let (title, rows) = view::channel_rows(&self.store, self.guild);
        let now = Shown {
            guild: self.guild,
            guilds: view::guild_rows(&self.store),
            title,
            rows,
            selected: self.channel,
        };
        let mut shown = self.shown.borrow_mut();
        let prev = shown.as_ref();
        let mut batch = vec![];
        if prev.is_none_or(|p| p.guild != now.guild || p.guilds != now.guilds) {
            // SelectedGuild must come first: Guilds reads the selection.
            batch.push(ui::Update::SelectedGuild(now.guild));
            batch.push(ui::Update::Guilds(now.guilds.clone()));
        }
        if prev.is_none_or(|p| p.title != now.title || p.rows != now.rows || p.selected != now.selected)
        {
            batch.push(ui::Update::Channels {
                title: now.title.clone(),
                rows: now.rows.clone(),
                selected: now.selected,
            });
        }
        *shown = Some(now);
        drop(shown);
        if !batch.is_empty() {
            self.emit(ui::Update::Batch(batch));
        }
    }

    pub fn on_ready(&mut self, r: Ready) {
        let reopen = self.channel;
        let name = r
            .user
            .global_name
            .clone()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| r.user.username.clone());
        self.store.apply_ready(r);
        self.emit(ui::Update::Me {
            name,
            status: self.store.my_status.clone(),
            avatar: view::avatar_url(&self.store.me_author(), 64),
        });
        self.emit(ui::Update::SelfAudio { muted: self.muted, deafened: self.deafened });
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
            self.subscribe_members(c, false);
        } else {
            self.emit(ui::Update::Status("Select a channel.".into()));
        }
        self.refresh();
        if let Some(c) = self.auto_voice.take() {
            self.join_voice(c);
        }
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
        // Found live: sending (and typing) in a read-only channel only failed with a 403.
        self.can_send = self.store.can_send(self.guild, c);
        self.emit(ui::Update::CanSend(self.can_send));
        self.call_button();
        self.fetch(c, None);
        self.subscribe_members(c, true);
    }

    /// Guild channels show a member list; it is subscribed for this channel only.
    fn subscribe_members(&mut self, c: u64, announce: bool) {
        let Some(g) = self.guild else {
            self.store.close_members();
            self.emit(ui::Update::MembersShown(false));
            return;
        };
        let d = self.store.open_members(g);
        if announce {
            self.emit(ui::Update::MembersShown(true));
        }
        self.forward(&[d]);
        self.member_ranges = member_ranges(0);
        let _ = self.gw.send(subscribe_payload(g, c, &self.member_ranges));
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
                self.store.close_members();
                self.emit(ui::Update::Chat(None));
                self.emit(ui::Update::MembersShown(false));
                self.emit(ui::Update::Status("Select a channel.".into()));
                self.refresh();
            }
            ui::Intent::SelectChannel(c) => {
                self.open(c);
                self.refresh();
            }
            ui::Intent::Send {
                text,
                reply_to,
                file,
            } => {
                let Some(channel) = self.channel else { return };
                let meta = file.as_ref().map(|p| {
                    let name = p.file_name().unwrap_or_default().to_string_lossy();
                    (
                        name.into_owned(),
                        std::fs::metadata(p).map_or(0, |m| m.len()),
                    )
                });
                let Some((nonce, diffs)) = self.store.begin_send(&text, reply_to, meta.clone())
                else {
                    return;
                };
                self.forward(&diffs);
                let (rest, done) = (self.rest.clone(), self.done.clone());
                tokio::spawn(async move {
                    let upload = match (file, meta) {
                        (Some(p), Some((name, _))) => {
                            match tokio::task::spawn_blocking(move || std::fs::read(p)).await {
                                Ok(Ok(d)) if d.len() as u64 <= ui::MAX_UPLOAD => Some((name, d)),
                                _ => {
                                    let result = Err("Couldn't read that file.".to_owned());
                                    let _ = done.send(Done::Sent {
                                        channel,
                                        nonce,
                                        result,
                                    });
                                    return;
                                }
                            }
                        }
                        _ => None,
                    };
                    let result = rest
                        .send_message(channel, &text, reply_to, &nonce, upload)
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
            ui::Intent::React { id, emoji } => {
                let Some(channel) = self.channel else { return };
                let emoji = emoji.unwrap_or_else(|| REACTION.to_owned());
                let mine = self.store.open_channel().and_then(|o| {
                    let m = &o.entries.iter().find(|e| e.msg.id == id)?.msg;
                    m.reactions
                        .iter()
                        .find(|r| r.emoji.api_key().as_deref() == Some(emoji.as_str()))
                        .map(|r| r.me)
                });
                let rest = self.rest.clone();
                self.spawn(
                    async move { rest.react(channel, id, &emoji, mine != Some(true)).await },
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
                let Some(channel) = self.channel.filter(|_| self.can_send) else {
                    return;
                };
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
            ui::Intent::NeedImage { url, width, height } => {
                let Some(out) = self.out.clone() else { return };
                let (rest, jobs) = (self.rest.clone(), self.image_jobs.clone());
                tokio::spawn(async move {
                    let _turn = jobs.acquire_owned().await;
                    let pixels = match rest.media(&url, MAX_IMAGE).await {
                        Ok(data) => tokio::task::spawn_blocking(move || {
                            crate::image::decode(&data, width, height)
                        })
                        .await
                        .ok()
                        .flatten(),
                        Err(_) => None,
                    };
                    out(ui::Update::Image { url, pixels });
                });
            }
            ui::Intent::MembersScrolled(first) => {
                let (Some(g), Some(c)) = (self.guild, self.channel) else {
                    return;
                };
                let r = member_ranges(first);
                if r != self.member_ranges {
                    self.member_ranges = r;
                    let _ = self.gw.send(subscribe_payload(g, c, &self.member_ranges));
                }
            }
            ui::Intent::SetStatus(st) => {
                if !matches!(st.as_str(), "online" | "idle" | "dnd" | "invisible") {
                    return;
                }
                // shortcut: op 3 sets this session's status only; the saved status lives in the protobuf
                // settings (PATCH /users/@me/settings-proto/1), not implemented yet.
                let _ = self.gw.send(presence_payload(&st));
                self.store.my_status = st.clone();
                let name = self.store.me_name().to_owned();
                let avatar = view::avatar_url(&self.store.me_author(), 64);
                self.emit(ui::Update::Me { name, status: st, avatar });
            }
            ui::Intent::OpenProfile(user) => {
                let Some(view) = view::profile(&self.store, self.guild, user, None) else {
                    return;
                };
                self.profile = Some(user);
                self.emit(ui::Update::Profile(Some(view)));
                let (rest, done, guild) = (self.rest.clone(), self.done.clone(), self.guild);
                tokio::spawn(async move {
                    let about = rest
                        .user_profile(user, guild)
                        .await
                        .ok()
                        .and_then(|v| view::about(&v));
                    let _ = done.send(Done::Profile { user, about });
                });
            }
            ui::Intent::JoinVoice(c) => self.join_voice(c),
            ui::Intent::LeaveVoice => {
                self.leave_voice();
                self.call_button();
            }
            ui::Intent::Call => self.call_open_dm(),
            ui::Intent::VoiceMember(user) => self.watch_stream(user),
            ui::Intent::ToggleGoLive => self.toggle_go_live(),
            ui::Intent::StopStream => self.stop_stream(),
            // Unmuting while deafened undeafens too (official client behaviour).
            ui::Intent::ToggleMute if self.deafened => self.set_mute_deaf(false, false),
            ui::Intent::ToggleMute => self.set_mute_deaf(!self.muted, false),
            ui::Intent::ToggleDeafen => {
                let deaf = !self.deafened;
                // Undeafening restores the mic too, as the official client does.
                self.set_mute_deaf(deaf, deaf);
            }
            ui::Intent::CloseProfile => {
                // Found live: without this the card (and its full-window click-catcher) never closed.
                self.profile = None;
                self.emit(ui::Update::Profile(None));
            }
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
            Done::Voice { call, event } => self.on_call_event(call, event),
            Done::VoiceEnded { call, end } => self.on_call_ended(call, end),
            Done::Stream { call, event } => self.on_stream_event(call, event),
            Done::StreamEnded { call, end } => self.on_stream_ended(call, end),
            Done::Profile { user, about } => {
                // Only if that popup is still the one open.
                if self.profile == Some(user)
                    && let Some(v) = view::profile(&self.store, self.guild, user, about)
                {
                    self.emit(ui::Update::Profile(Some(v)));
                }
            }
        }
    }

    /// Verified live: a channel's `last_message_id` is not rewound when its newest message is
    /// deleted, so it can be newer than anything history returns. Acking only the newest fetched
    /// message then leaves the channel unread forever; ack the newer of the two (as the official
    /// client does), also when the fetched page is empty.
    fn ack_if_unread(&self, channel: u64, newest: Option<u64>) {
        let Some(c) = self.store.channel(self.guild, channel) else {
            return;
        };
        let Some(id) = newest.max(c.last_message_id) else {
            return;
        };
        let u = self.store.unread(c);
        if u.unread || u.mentions > 0 {
            let rest = self.rest.clone();
            self.spawn(async move { rest.ack(channel, id).await });
        }
    }

    /// Handle a gateway dispatch; returns the store's diffs (the console mode prints them).
    pub fn on_dispatch(&mut self, t: &str, d: &str) -> Vec<Diff> {
        if t.starts_with("STREAM_") {
            self.on_stream_dispatch(t, d);
        }
        if t == "VOICE_STATE_UPDATE" || t == "VOICE_SERVER_UPDATE" {
            self.on_voice_dispatch(t, d);
        }
        let diffs = self.store.dispatch(t, d);
        if t.starts_with("CALL_") || t == "VOICE_STATE_UPDATE" {
            self.call_button();
        }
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
            .any(|d| !matches!(d, Diff::Messages(_) | Diff::Typing | Diff::Members(_)))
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
                    for op in view::message_ops(&self.store, m) {
                        self.emit(ui::Update::Messages(op));
                    }
                }
                Diff::Typing => self.emit(ui::Update::Typing(view::typing_text(
                    &self.store.typing_names(),
                ))),
                Diff::Members(m) => {
                    if let Some(op) = view::member_op(&self.store, m) {
                        self.emit(ui::Update::Members(op));
                    }
                }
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

    #[test]
    fn ranges() {
        assert_eq!(member_ranges(0), [[0, 99], [100, 199]]);
        assert_eq!(member_ranges(150), [[0, 99], [100, 199], [200, 299]]);
    }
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

    /// Joining voice: op 4 out; the call starts only once our VOICE_STATE_UPDATE and the
    /// VOICE_SERVER_UPDATE are both in; leaving (or being disconnected) clears the panel.
    #[tokio::test(flavor = "current_thread")]
    async fn voice_join_waits_for_both_events_and_leaves() {
        let (base, _log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let updates = Arc::new(Mutex::new(Vec::<Update>::new()));
        let u = updates.clone();
        let (gw, mut gw_rx) = mpsc::unbounded_channel();
        let (mut s, _done) = Session::new(rest, gw, Some(Arc::new(move |x| u.lock().unwrap().push(x))));
        s.on_ready(ready());
        updates.lock().unwrap().clear();

        s.on_intent(ui::Intent::JoinVoice(11));
        let op4: serde_json::Value = serde_json::from_str(&gw_rx.try_recv().unwrap()).unwrap();
        assert_eq!((op4["op"].as_u64(), op4["d"]["guild_id"].as_str(), op4["d"]["channel_id"].as_str()), (Some(4), Some("100"), Some("11")));
        let panel = |ups: &[Update]| ups.iter().rev().find_map(|u| match u {
            Update::Voice(v) => Some(v.clone()),
            _ => None,
        });
        assert_eq!(panel(&updates.lock().unwrap()).flatten().map(|v| v.status), Some("Connecting…".into()));

        // Someone else's voice state and a server update without endpoint change nothing.
        s.on_dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"5","guild_id":"100","channel_id":"11","session_id":"x"}"#);
        s.on_dispatch("VOICE_SERVER_UPDATE", r#"{"token":"tok","guild_id":"100","endpoint":null}"#);
        assert!(matches!(s.voice, Voice::Joining { session_id: None, server: None, .. }));
        // Ours plus a real endpoint: the call starts.
        s.on_dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"1","guild_id":"100","channel_id":"11","session_id":"sess"}"#);
        assert!(matches!(s.voice, Voice::Joining { session_id: Some(_), server: None, .. }));
        s.on_dispatch("VOICE_SERVER_UPDATE", r#"{"token":"tok","guild_id":"100","endpoint":"127.0.0.1:9"}"#);
        assert!(matches!(s.voice, Voice::InCall { channel: 11, call: 1, .. }));

        // Leave: op 4 with no channel, panel hidden.
        s.on_intent(ui::Intent::LeaveVoice);
        let op4: serde_json::Value = serde_json::from_str(&gw_rx.try_recv().unwrap()).unwrap();
        assert!(op4["d"]["channel_id"].is_null());
        assert_eq!(panel(&updates.lock().unwrap()), Some(None));
        // A late "ended" from that call changes nothing.
        s.on_done(Done::VoiceEnded { call: 1, end: voice::conn::End::Gone(4014) });
        assert!(matches!(s.voice, Voice::Idle));

        // Disconnected by Discord while joining: panel hidden too.
        s.on_intent(ui::Intent::JoinVoice(11));
        updates.lock().unwrap().clear();
        s.on_dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"1","guild_id":"100","channel_id":null,"session_id":"sess"}"#);
        assert!(matches!(s.voice, Voice::Idle));
        assert_eq!(panel(&updates.lock().unwrap()), Some(None));
    }

    /// Go Live: watching (op 20) and going live (op 18 + 22), each waiting for STREAM_CREATE and
    /// STREAM_SERVER_UPDATE before the stream connection starts; STREAM_DELETE / op 19 end it.
    #[tokio::test(flavor = "current_thread")]
    async fn go_live_watch_and_stream_flows() {
        let (base, _log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let (gw, mut gw_rx) = mpsc::unbounded_channel();
        let (mut s, _done) = Session::new(rest, gw, None);
        s.on_ready(ready());
        let mut sent = || {
            let mut v = vec![];
            while let Ok(m) = gw_rx.try_recv() {
                v.push(serde_json::from_str::<serde_json::Value>(&m).unwrap());
            }
            v
        };
        // In the call (voice channel 11 of guild 100), with user 7 live there.
        s.on_intent(ui::Intent::JoinVoice(11));
        s.on_dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"1","guild_id":"100","channel_id":"11","session_id":"sess"}"#);
        s.on_dispatch("VOICE_SERVER_UPDATE", r#"{"token":"tok","guild_id":"100","endpoint":"127.0.0.1:9"}"#);
        s.on_dispatch("VOICE_STATE_UPDATE", r#"{"user_id":"7","guild_id":"100","channel_id":"11","session_id":"x","self_stream":true}"#);
        sent();

        // Watch user 7.
        s.on_intent(ui::Intent::VoiceMember(7));
        let out = sent();
        assert_eq!((out[0]["op"].as_u64(), out[0]["d"]["stream_key"].as_str()), (Some(20), Some("guild:100:11:7")));
        s.on_dispatch("STREAM_CREATE", r#"{"stream_key":"guild:100:11:7","rtc_server_id":"500","paused":false}"#);
        assert!(matches!(s.stream, Stream::Pending { rtc_server_id: Some(500), .. }));
        s.on_dispatch("STREAM_SERVER_UPDATE", r#"{"stream_key":"guild:100:11:7","endpoint":"127.0.0.1:9","token":"st"}"#);
        assert!(matches!(&s.stream, Stream::Live { own: false, key, .. } if key == "guild:100:11:7"));
        // A different stream's events change nothing; its own delete ends it.
        s.on_dispatch("STREAM_DELETE", r#"{"stream_key":"guild:100:11:8","reason":"user_requested"}"#);
        assert!(matches!(s.stream, Stream::Live { .. }));
        s.on_dispatch("STREAM_DELETE", r#"{"stream_key":"guild:100:11:7","reason":"user_requested"}"#);
        assert!(matches!(s.stream, Stream::Idle));

        // Someone not live: nothing happens.
        s.on_intent(ui::Intent::VoiceMember(9));
        assert!(sent().is_empty());

        // Go live ourselves, then stop.
        s.on_intent(ui::Intent::ToggleGoLive);
        let out = sent();
        assert_eq!((out[0]["op"].as_u64(), out[0]["d"]["type"].as_str()), (Some(18), Some("guild")));
        assert_eq!((out[1]["op"].as_u64(), out[1]["d"]["stream_key"].as_str(), out[1]["d"]["paused"].as_bool()), (Some(22), Some("guild:100:11:1"), Some(false)));
        s.on_dispatch("STREAM_CREATE", r#"{"stream_key":"guild:100:11:1","rtc_server_id":"600"}"#);
        s.on_dispatch("STREAM_SERVER_UPDATE", r#"{"stream_key":"guild:100:11:1","endpoint":"127.0.0.1:9","token":"st2"}"#);
        assert!(matches!(s.stream, Stream::Live { own: true, .. }));
        s.on_intent(ui::Intent::ToggleGoLive);
        let out = sent();
        assert_eq!((out[0]["op"].as_u64(), out[0]["d"]["stream_key"].as_str()), (Some(19), Some("guild:100:11:1")));
        assert!(matches!(s.stream, Stream::Idle));

        // Leaving voice ends any stream.
        s.on_intent(ui::Intent::VoiceMember(7));
        s.on_intent(ui::Intent::LeaveVoice);
        assert!(matches!(s.stream, Stream::Idle));
    }

    /// Measured live: most sidebar refreshes changed nothing visible, and each sent three updates
    /// (three UI wake-ups). Now: nothing when nothing changed, one batch when something did.
    #[tokio::test(flavor = "current_thread")]
    async fn refresh_sends_only_changes_in_one_batch() {
        let (base, _log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let updates = Arc::new(Mutex::new(Vec::<Update>::new()));
        let u = updates.clone();
        let (gw, _gw_rx) = mpsc::unbounded_channel();
        let (mut s, _done) =
            Session::new(rest, gw, Some(Arc::new(move |x| u.lock().unwrap().push(x))));
        s.on_ready(ready());
        s.on_intent(ui::Intent::SelectGuild(Some(100)));
        updates.lock().unwrap().clear();

        // Channel 11 is already unread: another message there changes no visible row.
        s.on_dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"1001","channel_id":"11","guild_id":"100","author":{"id":"5","username":"al"},"content":"x"}"#,
        );
        assert!(updates.lock().unwrap().is_empty(), "{:?}", updates.lock().unwrap());

        // A mention changes the badge: exactly one wake-up carrying both lists.
        s.on_dispatch(
            "MESSAGE_CREATE",
            r#"{"id":"1002","channel_id":"11","guild_id":"100","author":{"id":"5","username":"al"},"content":"<@1>","mentions":[{"id":"1","username":"me"}]}"#,
        );
        let ups = updates.lock().unwrap().clone();
        assert_eq!(ups.len(), 1, "{ups:?}");
        let Update::Batch(b) = &ups[0] else { panic!("{ups:?}") };
        assert!(b.iter().any(|u| matches!(u, Update::Guilds(_))));
        assert!(b.iter().any(|u| matches!(u, Update::Channels { .. })));
    }

    /// Found live: the newest message was deleted, so `last_message_id` (1200) is newer than
    /// anything history returns (1000). The ack must name 1200, or the badge never clears.
    #[tokio::test(flavor = "current_thread")]
    async fn ack_covers_last_message_id_newer_than_history() {
        let (base, log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let (gw, _gw_rx) = mpsc::unbounded_channel();
        let (mut s, mut done) = Session::new(rest, gw, None);
        let mut r = ready();
        r.guilds[0].channels[0].last_message_id = Some(1200);
        s.on_ready(r);
        s.on_intent(ui::Intent::SelectGuild(Some(100)));
        s.on_intent(ui::Intent::SelectChannel(11));
        let d = done.recv().await.unwrap();
        s.on_done(d);
        for _ in 0..200 {
            if log.lock().unwrap().iter().any(|l| l.contains("/ack")) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let acks: Vec<String> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.contains("/ack"))
            .cloned()
            .collect();
        assert_eq!(acks.len(), 1, "{acks:?}");
        assert!(acks[0].starts_with("POST /channels/11/messages/1200/ack"), "{acks:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn open_channel_loads_history_and_a_sent_message_appears_once() {
        let (base, log) = stub();
        let tls = crate::tls().unwrap();
        let rest = Rest::new(&base, (*tls).clone(), Some("t".into())).unwrap();
        let updates = Arc::new(Mutex::new(Vec::<Update>::new()));
        let u = updates.clone();
        let (gw, mut gw_rx) = mpsc::unbounded_channel();
        let (mut s, mut done) =
            Session::new(rest, gw, Some(Arc::new(move |x| u.lock().unwrap().push(x))));
        s.on_ready(ready());

        s.on_intent(ui::Intent::SelectGuild(Some(100)));
        s.on_intent(ui::Intent::SelectChannel(11));
        // The member list of this channel is subscribed through the gateway.
        let sub: serde_json::Value = serde_json::from_str(&gw_rx.try_recv().unwrap()).unwrap();
        assert_eq!(sub["op"], 37);
        assert_eq!(
            sub["d"]["subscriptions"]["100"]["channels"]["11"][0],
            serde_json::json!([0, 99])
        );
        // Scrolling the member list widens the subscription once per 100-row chunk.
        s.on_intent(ui::Intent::MembersScrolled(30));
        assert!(gw_rx.try_recv().is_err(), "still inside the first chunk");
        s.on_intent(ui::Intent::MembersScrolled(250));
        let sub: serde_json::Value = serde_json::from_str(&gw_rx.try_recv().unwrap()).unwrap();
        assert_eq!(
            sub["d"]["subscriptions"]["100"]["channels"]["11"],
            serde_json::json!([[0, 99], [200, 299], [300, 399]])
        );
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
            file: None,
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
