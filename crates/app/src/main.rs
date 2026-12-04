//! quietcord. The window runs on the main thread; networking and state run on a second
//! thread (one tokio current-thread runtime owning the store). They talk over channels only.
//!
//! Usage:
//!   quietcord            open the window and connect with the stored token
//!   quietcord console    connect and print events to the console (no window)
//!   quietcord login      paste a token (input hidden)
//!   quietcord qr         log in by scanning a QR code with the Discord phone app
//!   quietcord logout     delete the stored token

mod store;
mod token_store;
mod view;

use std::process::ExitCode;
use std::sync::Arc;

use gateway::{Config, Connector, Event, Fatal};
use model::guild::Ready;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use rustls_platform_verifier::ConfigVerifierExt;
use tokio::sync::mpsc;

fn main() -> ExitCode {
    if std::env::args().nth(1).is_none() {
        return gui();
    }
    // Single-threaded runtime: one gateway socket and the occasional REST call
    // never need parallelism, and it avoids parked worker threads. Media gets
    // its own OS threads later (see ARCHITECTURE.md).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(app())
}

async fn app() -> ExitCode {
    let tls = match tls() {
        Ok(t) => t,
        Err(e) => return fail(&format!("TLS setup failed: {e}")),
    };
    match std::env::args().nth(1).as_deref() {
        None => unreachable!("handled in main"),
        Some("console") => connect(tls, None).await,
        Some("login") => match rpassword::prompt_password("Token (input hidden): ") {
            Ok(t) if !t.trim().is_empty() => store(t.trim()),
            _ => fail("no token entered"),
        },
        Some("qr") => qr_login(tls).await,
        Some("logout") => {
            token_store::clear();
            println!("Stored token deleted.");
            ExitCode::SUCCESS
        }
        Some(_) => fail("usage: quietcord [console | login | qr | logout]"),
    }
}

/// One rustls config shared by gateway and REST; OS certificate verification
/// (Windows: CryptoAPI), so no root store is bundled or loaded into memory.
fn tls() -> Result<Arc<rustls::ClientConfig>, rustls::Error> {
    // shortcut: ring lacks post-quantum key exchange (hence the deprecation); move to aws-lc-rs once its Windows build needs no extra toolchain.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(Arc::new(rustls::ClientConfig::with_platform_verifier()?))
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("error: {msg}");
    ExitCode::FAILURE
}

fn store(token: &str) -> ExitCode {
    match token_store::save(token) {
        Ok(()) => {
            println!("Token saved. Run `quietcord` to connect.");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e),
    }
}

async fn qr_login(tls: Arc<rustls::ClientConfig>) -> ExitCode {
    let shown = |step| match step {
        gateway::remote_auth::Step::Qr(url) => {
            match QrCode::new(&url) {
                // Inverted colours: scans reliably on dark terminal backgrounds.
                Ok(code) => println!(
                    "{}",
                    code.render::<Dense1x2>()
                        .dark_color(Dense1x2::Light)
                        .light_color(Dense1x2::Dark)
                        .build()
                ),
                Err(_) => println!("{url}"),
            }
            println!("Scan with the Discord mobile app (Settings > Scan QR Code).");
        }
        gateway::remote_auth::Step::Scanned { username, .. } => {
            println!("Scanned by {username}. Approve on your phone…")
        }
    };
    let connector = Some(Connector::Rustls(tls.clone()));
    let ticket =
        match gateway::remote_auth::run(gateway::remote_auth::REMOTE_AUTH_URL, connector, shown)
            .await
        {
            Ok(t) => t,
            Err(e) => return fail(&format!("QR login failed: {e:?}")),
        };
    let rest = match rest::Rest::new(rest::API, (*tls).clone()) {
        Ok(r) => r,
        Err(e) => return fail(&format!("{e:?}")),
    };
    let token = match rest.remote_auth_login(&ticket.ticket).await {
        Ok(enc) => ticket.decrypt_token(&enc),
        Err(rest::Error::Captcha) => {
            return fail("Discord asked for a captcha; use `quietcord login` with a token instead");
        }
        Err(e) => return fail(&format!("ticket exchange failed: {e:?}")),
    };
    match token {
        Ok(t) => store(&t),
        Err(e) => fail(&format!("could not decrypt token: {e:?}")),
    }
}

/// The state task's link to the window.
struct UiLink {
    handle: ui::Handle,
    intents: mpsc::UnboundedReceiver<ui::Intent>,
    guild: Option<u64>,
    channel: Option<u64>,
}

impl UiLink {
    fn refresh(&self, s: &store::Store) {
        let (title, rows) = view::channel_rows(s, self.guild);
        self.handle.send(ui::Update::SelectedGuild(self.guild));
        self.handle.send(ui::Update::Guilds(view::guild_rows(s)));
        self.handle.send(ui::Update::Channels {
            title,
            rows,
            selected: self.channel,
        });
    }
}

fn gui() -> ExitCode {
    let tls = match tls() {
        Ok(t) => t,
        Err(e) => return fail(&format!("TLS setup failed: {e}")),
    };
    if token_store::load().is_none() {
        return fail("not logged in: run `quietcord qr` or `quietcord login`");
    }
    let (itx, irx) = mpsc::unbounded_channel();
    let started = ui::run(
        move |i| {
            let _ = itx.send(i);
        },
        move |handle| {
            std::thread::Builder::new()
                .name("net".into())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("tokio runtime");
                    let link = UiLink {
                        handle: handle.clone(),
                        intents: irx,
                        guild: None,
                        channel: None,
                    };
                    let code = rt.block_on(connect(tls, Some(link)));
                    if code != ExitCode::SUCCESS {
                        handle.send(ui::Update::Status(
                            "Disconnected. See the console for details.".into(),
                        ));
                    }
                })
                .expect("net thread");
        },
    );
    match started {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&format!("window failed: {e}")),
    }
}

async fn connect(tls: Arc<rustls::ClientConfig>, mut link: Option<UiLink>) -> ExitCode {
    let Some(token) = token_store::load() else {
        return fail("not logged in: run `quietcord qr` or `quietcord login`");
    };
    let cfg = Config {
        token,
        // Override lets the CI benchmark point at the local fake gateway.
        url: std::env::var("QUIETCORD_GATEWAY").unwrap_or_else(|_| gateway::GATEWAY_URL.into()),
        connector: Some(Connector::Rustls(tls)),
    };
    let mut store = store::Store::default();
    let (tx, mut rx) = mpsc::channel(64);
    let mut gw = tokio::spawn(gateway::run(cfg, tx));
    println!("Connecting…");
    loop {
        tokio::select! {
            intent = async {
                match link.as_mut() {
                    Some(l) => l.intents.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let (Some(intent), Some(l)) = (intent, link.as_mut()) else { return ExitCode::SUCCESS }; // window closed
                match intent {
                    ui::Intent::SelectGuild(g) => {
                        (l.guild, l.channel) = (g, None);
                        l.handle.send(ui::Update::Status("Select a channel.".into()));
                    }
                    ui::Intent::SelectChannel(c) => {
                        l.channel = Some(c);
                        l.handle.send(ui::Update::Status("Messages arrive in the next milestone.".into()));
                    }
                }
                l.refresh(&store);
            }
            ev = rx.recv() => match ev {
                Some(Event::Dispatch { t, d }) => match &*t {
                    "READY" => {
                        if let Ok(path) = std::env::var("QUIETCORD_DUMP_READY") {
                            dump_ready(&path, d.get());
                        }
                        match serde_json::from_str::<Ready>(d.get()) {
                            Ok(r) => {
                                let name = r.user.global_name.clone().unwrap_or_else(|| r.user.username.clone());
                                // The benchmark script waits for a line starting with READY.
                                println!("READY: logged in as {name} ({}), {} servers", r.user.username, r.guilds.len());
                                store.apply_ready(r);
                                match &link {
                                    Some(l) => {
                                        l.handle.send(ui::Update::Status("Select a channel.".into()));
                                        l.refresh(&store);
                                    }
                                    None => print_tree(&store),
                                }
                            }
                            Err(e) => println!("READY (unparsed: {e})"),
                        }
                    }
                    "RESUMED" => println!("RESUMED"),
                    _ => {
                        let diffs = store.dispatch(&t, d.get());
                        match &link {
                            Some(l) if !diffs.is_empty() => l.refresh(&store),
                            Some(_) => {}
                            None => diffs.iter().for_each(|d| println!("{d:?}")),
                        }
                    }
                },
                Some(Event::Reconnecting { resume, delay }) => {
                    if let Some(l) = &link {
                        l.handle.send(ui::Update::Status("Reconnecting…".into()));
                    }
                    println!("Disconnected; {} in {:.1}s", if resume { "resuming" } else { "reconnecting" }, delay.as_secs_f32());
                }
                None => break,
            },
            _ = tokio::signal::ctrl_c() => return ExitCode::SUCCESS,
        }
    }
    match (&mut gw).await {
        Ok(Err(Fatal(4004))) => {
            token_store::clear();
            fail("token rejected (logged out or revoked); log in again")
        }
        Ok(Err(Fatal(code))) => fail(&format!("gateway closed the session (code {code})")),
        _ => ExitCode::SUCCESS,
    }
}

fn print_tree(store: &store::Store) {
    let badge = |u: store::Unread| match (u.mentions, u.unread) {
        (0, false) => String::new(),
        (0, true) => " •".into(),
        (n, _) => format!(" ({n})"),
    };
    for g in store.guilds() {
        println!("{}{}", g.name(), badge(store.guild_unread(g.id)));
        for (cat, chans) in store.visible_channels(g.id) {
            if let Some(c) = cat {
                println!("  v {}", c.title());
            }
            for c in chans {
                println!("    {}{}", c.title(), badge(store.unread(c)));
            }
        }
    }
    println!("Direct messages");
    for c in store.dms() {
        println!("    {}{}", c.title(), badge(store.unread(c)));
    }
}

/// Write READY to `path` for use as a test fixture, with credentials and contact details removed.
/// Names and IDs of your servers and contacts remain: read the file before sharing it.
fn dump_ready(path: &str, raw: &str) {
    fn scrub(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                m.retain(|k, _| {
                    let k = k.to_ascii_lowercase();
                    !(k.contains("token")
                        || k.contains("email")
                        || k.contains("phone")
                        || k.contains("password")
                        || k.contains("secret"))
                });
                m.values_mut().for_each(scrub);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(scrub),
            _ => {}
        }
    }
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return;
    };
    scrub(&mut v);
    match std::fs::write(path, serde_json::to_string_pretty(&v).unwrap_or_default()) {
        Ok(()) => println!("Scrubbed READY written to {path}"),
        Err(e) => eprintln!("could not write {path}: {e}"),
    }
}
