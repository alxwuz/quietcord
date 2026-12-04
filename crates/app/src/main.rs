//! quietcord, milestone 1: console client. Log in (token or QR), connect,
//! stay connected (resume/reconnect with backoff). The UI arrives in milestone 2.
//!
//! Usage:
//!   quietcord            connect with the stored token
//!   quietcord login      paste a token (input hidden)
//!   quietcord qr         log in by scanning a QR code with the Discord phone app
//!   quietcord logout     delete the stored token

mod token_store;

use std::process::ExitCode;
use std::sync::Arc;

use gateway::{Config, Connector, Event, Fatal};
use model::ReadySummary;
use qrcode::QrCode;
use qrcode::render::unicode::Dense1x2;
use rustls_platform_verifier::ConfigVerifierExt;
use tokio::sync::mpsc;

fn main() -> ExitCode {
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
        None => connect(tls).await,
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
        Some(_) => fail("usage: quietcord [login | qr | logout]"),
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

async fn connect(tls: Arc<rustls::ClientConfig>) -> ExitCode {
    let Some(token) = token_store::load() else {
        return fail("not logged in: run `quietcord qr` or `quietcord login`");
    };
    let cfg = Config {
        token,
        // Override lets the CI benchmark point at the local fake gateway.
        url: std::env::var("QUIETCORD_GATEWAY").unwrap_or_else(|_| gateway::GATEWAY_URL.into()),
        connector: Some(Connector::Rustls(tls)),
    };
    let (tx, mut rx) = mpsc::channel(64);
    let mut gw = tokio::spawn(gateway::run(cfg, tx));
    println!("Connecting…");
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Some(Event::Dispatch { t, d }) => match &*t {
                    "READY" => match serde_json::from_str::<ReadySummary>(d.get()) {
                        Ok(r) => {
                            let name = r.user.global_name.as_deref().unwrap_or(&r.user.username);
                            // The benchmark script waits for a line starting with READY.
                            println!("READY: logged in as {name} ({}), {} servers", r.user.username, r.guilds.len());
                        }
                        Err(e) => println!("READY (unparsed: {e})"),
                    },
                    "RESUMED" => println!("RESUMED"),
                    _ => {} // handled from milestone 2 on
                },
                Some(Event::Reconnecting { resume, delay }) => {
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
