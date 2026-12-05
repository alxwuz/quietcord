//! Discord main gateway (v9, JSON, zlib-stream) for a user account.
//!
//! One task owns the socket. Idle cost is one timer per heartbeat interval
//! (~41 s) plus the server's ACK: nothing else wakes this task.

mod inflate;
pub mod remote_auth;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use inflate::Inflater;
use model::{CloseAction, Hello, Payload, ReadySession, close_action, op, props};
use serde_json::{json, value::RawValue};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

pub use tokio_tungstenite::Connector;

pub const GATEWAY_URL: &str = "wss://gateway.discord.gg";
const QUERY: &str = "/?v=9&encoding=json&compress=zlib-stream";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

pub struct Config {
    pub token: String,
    /// Base URL without query, e.g. [`GATEWAY_URL`].
    pub url: String,
    /// `None` uses plain TCP for `ws://` (tests); production passes the shared rustls config.
    pub connector: Option<Connector>,
}

#[derive(Debug)]
pub enum Event {
    /// Every dispatch, READY and RESUMED included. `d` is the raw JSON.
    Dispatch { t: Box<str>, d: Box<RawValue> },
    /// Connection lost; reconnecting after `delay`.
    Reconnecting { resume: bool, delay: Duration },
}

/// The gateway refused us for good (e.g. 4004 = bad token).
#[derive(Debug, PartialEq, Eq)]
pub struct Fatal(pub u16);

struct Session {
    id: String,
    resume_url: String,
}

#[derive(Debug, PartialEq)]
enum End {
    Resume,
    Reidentify,
    Shutdown,
    Fatal(u16),
}

/// Run until `events` is dropped (`Ok`) or the gateway rejects the session (`Err`).
/// `commands` are raw payloads (e.g. op 3 presence, op 37 subscriptions) sent once the session is
/// established; they wait in the channel while disconnected. The app resends its subscriptions after READY.
pub async fn run(
    cfg: Config,
    events: mpsc::Sender<Event>,
    mut commands: mpsc::UnboundedReceiver<String>,
) -> Result<(), Fatal> {
    let mut session: Option<Session> = None;
    let mut seq: Option<u64> = None;
    // Connections in a row that ended before READY/RESUMED.
    let mut failures: u32 = 0;
    loop {
        let url = session
            .as_ref()
            .map_or(cfg.url.as_str(), |s| s.resume_url.as_str());
        let url = format!("{url}{QUERY}");
        let mut established = false;
        let end = connect(
            &cfg,
            &url,
            &mut session,
            &mut seq,
            &events,
            &mut commands,
            &mut established,
        )
        .await;
        failures = if established { 0 } else { failures + 1 };
        let mut delay = backoff(failures);
        match end {
            End::Shutdown => return Ok(()),
            End::Fatal(code) => return Err(Fatal(code)),
            End::Resume => {}
            End::Reidentify => {
                session = None;
                seq = None;
                // Docs ask for a random 1-5 s wait before re-identifying.
                delay = delay.max(Duration::from_millis(fastrand::u64(1000..5000)));
            }
        }
        if events
            .send(Event::Reconnecting {
                resume: session.is_some(),
                delay,
            })
            .await
            .is_err()
        {
            return Ok(());
        }
        if !delay.is_zero() {
            tokio::select! {
                _ = sleep(delay) => {}
                _ = events.closed() => return Ok(()),
            }
        }
    }
}

/// 0 for the first retry after a healthy session, then 1, 2, 4 .. 60 s, with jitter.
fn backoff(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let base = Duration::from_secs(1u64 << (failures - 1).min(6)).min(MAX_BACKOFF);
    base.mul_f64(0.5 + fastrand::f64() / 2.0)
}

async fn connect(
    cfg: &Config,
    url: &str,
    session: &mut Option<Session>,
    seq: &mut Option<u64>,
    events: &mpsc::Sender<Event>,
    commands: &mut mpsc::UnboundedReceiver<String>,
    established: &mut bool,
) -> End {
    let Ok(mut req) = url.into_client_request() else {
        return End::Reidentify;
    };
    if let Ok(ua) = HeaderValue::from_str(&props::user_agent()) {
        req.headers_mut().insert("User-Agent", ua);
    }
    let ws = timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(req, None, true, cfg.connector.clone()),
    )
    .await;
    let Ok(Ok((ws, _))) = ws else {
        return End::Resume;
    };
    let (mut tx, mut rx) = ws.split();
    let mut inflater = Inflater::new();

    let mut interval: Option<Duration> = None;
    let hb = sleep_until(Instant::now() + HELLO_TIMEOUT);
    tokio::pin!(hb);
    let mut acked = true;

    loop {
        tokio::select! {
            msg = rx.next() => {
                let bytes = match msg {
                    Some(Ok(Message::Binary(b))) => match inflater.push(&b) {
                        Ok(Some(out)) => out,
                        Ok(None) => continue,
                        Err(_) => return End::Resume,
                    },
                    Some(Ok(Message::Text(t))) => inflater.passthrough(&t),
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.map_or(1000, |f| u16::from(f.code));
                        return match close_action(code) {
                            CloseAction::Resume if session.is_some() => End::Resume,
                            CloseAction::Resume | CloseAction::Reidentify => End::Reidentify,
                            CloseAction::Fatal => End::Fatal(code),
                        };
                    }
                    Some(Ok(_)) => continue, // ping/pong answered by tungstenite
                    Some(Err(_)) | None => return End::Resume,
                };
                let Ok(p) = serde_json::from_slice::<Payload>(bytes) else { continue };
                match p.op {
                    op::HELLO => {
                        let Some(h) = p.d.and_then(|d| serde_json::from_str::<Hello>(d.get()).ok()) else {
                            return End::Resume;
                        };
                        let iv = Duration::from_millis(h.heartbeat_interval);
                        interval = Some(iv);
                        // First beat at a random point in the interval, per docs.
                        hb.as_mut().reset(Instant::now() + iv.mul_f64(fastrand::f64()));
                        let first = match (&*session, *seq) {
                            (Some(s), Some(n)) => resume_payload(&cfg.token, &s.id, n),
                            _ => identify_payload(&cfg.token),
                        };
                        if tx.send(Message::Text(first.into())).await.is_err() {
                            return End::Resume;
                        }
                    }
                    op::HEARTBEAT_ACK => acked = true,
                    op::HEARTBEAT => {
                        if tx.send(Message::Text(heartbeat_payload(*seq).into())).await.is_err() {
                            return End::Resume;
                        }
                    }
                    op::RECONNECT => return End::Resume,
                    op::INVALID_SESSION => {
                        let resumable = p.d.is_some_and(|d| d.get() == "true");
                        return if resumable && session.is_some() { End::Resume } else { End::Reidentify };
                    }
                    op::DISPATCH => {
                        if p.s.is_some() {
                            *seq = p.s;
                        }
                        let (Some(t), Some(d)) = (p.t, p.d) else { continue };
                        match t {
                            "READY" => {
                                let Ok(r) = serde_json::from_str::<ReadySession>(d.get()) else {
                                    return End::Reidentify;
                                };
                                *session = Some(Session { id: r.session_id, resume_url: r.resume_gateway_url });
                                *established = true;
                            }
                            "RESUMED" => *established = true,
                            _ => {}
                        }
                        if events.send(Event::Dispatch { t: t.into(), d: d.to_owned() }).await.is_err() {
                            return End::Shutdown;
                        }
                    }
                    _ => {}
                }
            }
            _ = &mut hb => {
                let Some(iv) = interval else { return End::Resume }; // no HELLO in time
                if !acked {
                    return End::Resume; // zombied connection
                }
                acked = false;
                if tx.send(Message::Text(heartbeat_payload(*seq).into())).await.is_err() {
                    return End::Resume;
                }
                hb.as_mut().reset(Instant::now() + iv);
            }
            cmd = commands.recv(), if *established => match cmd {
                Some(c) => if tx.send(Message::Text(c.into())).await.is_err() { return End::Resume },
                None => return End::Shutdown,
            },
            _ = events.closed() => return End::Shutdown,
        }
    }
}

fn heartbeat_payload(seq: Option<u64>) -> String {
    json!({ "op": op::HEARTBEAT, "d": seq }).to_string()
}

fn identify_payload(token: &str) -> String {
    json!({
        "op": op::IDENTIFY,
        "d": {
            "token": token,
            "capabilities": props::CAPABILITIES,
            "properties": props::properties(),
            "presence": { "status": "unknown", "since": 0, "activities": [], "afk": false },
            "compress": false,
            "client_state": { "guild_versions": {} },
        }
    })
    .to_string()
}

fn resume_payload(token: &str, session_id: &str, seq: u64) -> String {
    json!({ "op": op::RESUME, "d": { "token": token, "session_id": session_id, "seq": seq } })
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_and_caps() {
        assert_eq!(backoff(0), Duration::ZERO);
        let b1 = backoff(1);
        assert!(b1 >= Duration::from_millis(500) && b1 <= Duration::from_secs(1));
        assert!(backoff(30) <= MAX_BACKOFF);
        assert!(backoff(30) >= MAX_BACKOFF / 2);
    }

    #[test]
    fn payload_shapes() {
        assert_eq!(heartbeat_payload(None), r#"{"d":null,"op":1}"#);
        let v: serde_json::Value = serde_json::from_str(&identify_payload("tok")).unwrap();
        assert_eq!(v["op"], 2);
        assert_eq!(v["d"]["token"], "tok");
        assert_eq!(v["d"]["properties"]["os"], "Windows");
        assert!(
            v["d"].get("intents").is_none(),
            "user accounts must not send intents"
        );
        let v: serde_json::Value = serde_json::from_str(&resume_payload("tok", "s", 7)).unwrap();
        assert_eq!(
            (v["op"].as_u64(), v["d"]["seq"].as_u64()),
            (Some(6), Some(7))
        );
    }
}
