//! The voice gateway connection: one task owns the WebSocket, like the main gateway's.
//!
//! It identifies (or resumes after a drop, with `seq_ack`, so the server re-delivers missed messages),
//! heartbeats every `heartbeat_interval` with zombie detection, forwards every message as
//! [`Incoming`], and sends the caller's [`Out`] commands. Idle cost: one timer per interval.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use model::props;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

use crate::proto::{self, Incoming, Join};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
/// Reconnects in a row that fail before the session is back; then the call is given up.
const MAX_FAILURES: u32 = 5;

/// A command for the voice gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Text(String),
    /// DAVE MLS binary message (already starts with its opcode byte).
    Binary(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Msg(Incoming),
    /// The socket dropped; resuming after `delay`.
    Reconnecting { delay: Duration },
}

/// Why the task ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The caller left (command or event channel closed).
    Left,
    /// The session is over on the server side (kicked, call ended, session invalid or timed out,
    /// or resuming kept failing). Joining again goes through the main gateway.
    Gone(u16),
    /// The server refused us (bad auth, unknown mode, DAVE required, bad request).
    Fatal(u16),
}

enum Drop {
    Resume,
    End(End),
}

/// What a close code means (voice close codes from Discord's docs); `None` = resume.
pub fn close_policy(code: u16) -> Option<End> {
    match code {
        4001 | 4002 | 4003 | 4004 | 4005 | 4011 | 4012 | 4016 | 4017 | 4020 => Some(End::Fatal(code)),
        4006 | 4009 | 4014 | 4021 | 4022 => Some(End::Gone(code)),
        _ => None, // network drops, 4015 (voice server crashed), anything unknown
    }
}

/// Run one voice session until it ends. `url` is normally `join.url()`; tests pass `ws://`.
pub async fn run(
    join: Join,
    url: String,
    connector: Option<Connector>,
    events: mpsc::Sender<Event>,
    mut commands: mpsc::UnboundedReceiver<Out>,
) -> End {
    let mut seq: Option<u64> = None;
    let mut identified = false;
    let mut failures = 0u32;
    loop {
        let mut established = false;
        let drop = connect(
            &join,
            &url,
            &connector,
            &mut seq,
            &mut identified,
            &mut established,
            &events,
            &mut commands,
        )
        .await;
        match drop {
            Drop::End(e) => return e,
            Drop::Resume => {}
        }
        failures = if established { 0 } else { failures + 1 };
        if failures >= MAX_FAILURES {
            return End::Gone(0);
        }
        // First retry at once, then 1, 2, 4, 8 s.
        let delay = if failures == 0 {
            Duration::ZERO
        } else {
            Duration::from_secs(1 << (failures - 1))
        };
        if events.send(Event::Reconnecting { delay }).await.is_err() {
            return End::Left;
        }
        tokio::select! {
            _ = sleep(delay) => {}
            _ = events.closed() => return End::Left,
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect(
    join: &Join,
    url: &str,
    connector: &Option<Connector>,
    seq: &mut Option<u64>,
    identified: &mut bool,
    established: &mut bool,
    events: &mpsc::Sender<Event>,
    commands: &mut mpsc::UnboundedReceiver<Out>,
) -> Drop {
    let Ok(mut req) = url.into_client_request() else {
        return Drop::End(End::Fatal(0));
    };
    if let Ok(ua) = HeaderValue::from_str(&props::user_agent()) {
        req.headers_mut().insert("User-Agent", ua);
    }
    let ws = timeout(
        CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async_tls_with_config(req, None, true, connector.clone()),
    )
    .await;
    let Ok(Ok((ws, _))) = ws else {
        return Drop::Resume;
    };
    let (mut tx, mut rx) = ws.split();
    let mut interval: Option<Duration> = None;
    let hb = sleep_until(Instant::now() + HELLO_TIMEOUT);
    tokio::pin!(hb);
    let mut acked = true;

    loop {
        tokio::select! {
            msg = rx.next() => {
                let (s, m) = match msg {
                    Some(Ok(Message::Text(t))) => match proto::parse_text(&t) {
                        Some(x) => x,
                        None => continue,
                    },
                    Some(Ok(Message::Binary(b))) => match proto::parse_binary(&b) {
                        Some((s, m)) => (Some(s), m),
                        None => continue,
                    },
                    Some(Ok(Message::Close(frame))) => {
                        let code = frame.map_or(1000, |f| u16::from(f.code));
                        return close_policy(code).map_or(Drop::Resume, Drop::End);
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(_)) | None => return Drop::Resume,
                };
                if s.is_some() {
                    *seq = s;
                }
                match &m {
                    Incoming::Hello { heartbeat_interval } => {
                        let iv = Duration::from_millis((*heartbeat_interval).max(1000));
                        interval = Some(iv);
                        hb.as_mut().reset(Instant::now() + iv);
                        let first = if *identified { proto::resume(join, *seq) } else { proto::identify(join) };
                        if tx.send(Message::Text(first.into())).await.is_err() {
                            return Drop::Resume;
                        }
                        continue;
                    }
                    Incoming::HeartbeatAck => {
                        acked = true;
                        continue;
                    }
                    Incoming::Ready { .. } => {
                        *identified = true;
                        *established = true;
                    }
                    Incoming::Resumed => *established = true,
                    _ => {}
                }
                if events.send(Event::Msg(m)).await.is_err() {
                    return Drop::End(End::Left);
                }
            }
            _ = &mut hb => {
                let Some(iv) = interval else { return Drop::Resume }; // no Hello in time
                if !acked {
                    return Drop::Resume; // zombied connection
                }
                acked = false;
                let nonce = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
                if tx.send(Message::Text(proto::heartbeat(nonce, *seq).into())).await.is_err() {
                    return Drop::Resume;
                }
                hb.as_mut().reset(Instant::now() + iv);
            }
            cmd = commands.recv(), if *established => match cmd {
                Some(Out::Text(t)) => if tx.send(Message::Text(t.into())).await.is_err() { return Drop::Resume },
                Some(Out::Binary(b)) => if tx.send(Message::Binary(b.into())).await.is_err() { return Drop::Resume },
                None => {
                    let _ = tx.send(Message::Close(None)).await;
                    return Drop::End(End::Left);
                }
            },
            _ = events.closed() => return Drop::End(End::Left),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_codes() {
        assert_eq!(close_policy(4017), Some(End::Fatal(4017)), "DAVE required");
        assert_eq!(close_policy(4004), Some(End::Fatal(4004)));
        assert_eq!(close_policy(4014), Some(End::Gone(4014)), "kicked: do not reconnect");
        assert_eq!(close_policy(4006), Some(End::Gone(4006)));
        assert_eq!(close_policy(4015), None, "voice server crashed: resume");
        assert_eq!(close_policy(1006), None);
        assert_eq!(close_policy(4016), Some(End::Fatal(4016)));
    }
}
