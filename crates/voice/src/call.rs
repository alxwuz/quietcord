//! One voice call: voice gateway connection + UDP media + transport crypto + DAVE.
//!
//! The caller feeds 20 ms Opus frames in ([`Cmd::Opus`]) and gets each participant's decrypted Opus
//! frames out ([`CallEvent::Audio`]); audio devices and codecs live outside this module. Received
//! audio is handed over with `try_send`: if the consumer lags, frames are dropped rather than
//! stalling the network side.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{Instant, interval_at, timeout};
use tokio_tungstenite::Connector;

use crate::conn::{self, End, Event, Out};
use crate::dave::Dave;
use crate::proto::{self, Incoming, Join};
use crate::{ipdisc, rtp};

/// Samples per 20 ms frame at 48 kHz (the RTP timestamp step).
const FRAME_SAMPLES: u32 = 960;
/// Opus silence frame, sent five times when we stop talking (Discord docs).
const SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];
/// UDP keepalive (impl: discord.js): 8 bytes, a little-endian counter, every 5 s. Keeps NAT mappings alive.
const KEEPALIVE_EVERY: Duration = Duration::from_secs(5);
const DISCOVERY_TRIES: u32 = 3;
const DISCOVERY_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// One 20 ms Opus frame to send.
    Opus(Vec<u8>),
    /// We stopped talking: send the silence frames and clear the speaking flag.
    StopTalking,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    /// Media is flowing (transport keys in place). `dave_version` 0 = not end-to-end encrypted.
    Connected { dave_version: u16 },
    /// Our frames became (or stopped being) end-to-end encrypted: the DAVE group is (not) in place.
    Encrypted(bool),
    /// Someone's speaking indicator.
    Speaking { user_id: u64, speaking: bool },
    /// One decrypted Opus frame from a participant.
    Audio { user_id: u64, sequence: u16, opus: Vec<u8> },
    Joined(Vec<u64>),
    Left(u64),
    Reconnecting,
}

pub struct Config {
    pub join: Join,
    /// Normally `join.url()`; tests use `ws://`.
    pub url: String,
    pub connector: Option<Connector>,
}

struct Media {
    udp: UdpSocket,
    ssrc: u32,
    transport: Option<rtp::Transport>,
    sequence: u16,
    timestamp: u32,
    talking: bool,
    keepalive: u32,
    /// Our video ssrcs from Ready (rid "100"): (video, rtx). 0 if not assigned.
    video: (u32, u32),
}

/// Run the call until it ends (`cmds` closed = we left).
pub async fn run(
    cfg: Config,
    events: mpsc::Sender<CallEvent>,
    mut cmds: mpsc::Receiver<Cmd>,
) -> End {
    let (etx, mut erx) = mpsc::channel(64);
    let (otx, orx) = mpsc::unbounded_channel();
    let user_id = cfg.join.user_id;
    let stream = cfg.join.stream;
    let mut dave = Dave::new(user_id, cfg.join.channel_id);
    let mut gw = tokio::spawn(conn::run(cfg.join, cfg.url, cfg.connector, etx, orx));
    let mut media: Option<Media> = None;
    let mut users: HashMap<u32, u64> = HashMap::new();
    let mut buf = vec![0u8; 2048];
    let mut out = Vec::with_capacity(1500);
    let mut keepalive = interval_at(Instant::now() + KEEPALIVE_EVERY, KEEPALIVE_EVERY);
    let mut e2ee = false;
    // Video stream ssrc -> user (op 12), and trace-only: video streams already reported.
    let mut video_users: HashMap<u32, u64> = HashMap::new();
    let mut seen_video: std::collections::HashSet<(u32, u8)> = std::collections::HashSet::new();
    // Trace only: (user, decrypted?) pairs already reported.
    let mut heard: std::collections::HashSet<(u64, bool)> = std::collections::HashSet::new();

    loop {
        tokio::select! {
            end = &mut gw => return end.unwrap_or(End::Left),
            ev = erx.recv() => {
                let Some(ev) = ev else { continue };
                let m = match ev {
                    Event::Msg(m) => m,
                    Event::Reconnecting { .. } => {
                        if model::trace::enabled() { eprintln!("[voice] reconnecting"); }
                        let _ = events.try_send(CallEvent::Reconnecting);
                        continue;
                    }
                };
                if model::trace::enabled() {
                    eprintln!("[voice] <- {}", describe(&m));
                }
                match &m {
                    Incoming::Ready { ssrc, ip, port, streams, .. } => {
                        match open_media(*ssrc, ip, *port).await {
                            Some((udp, addr, port)) => {
                                let _ = otx.send(Out::Text(proto::select_protocol(&addr, port)));
                                let video = streams
                                    .iter()
                                    .find(|s| s.rid == proto::VIDEO_RID)
                                    .map_or((0, 0), |s| (s.ssrc, s.rtx_ssrc));
                                media = Some(Media { udp, ssrc: *ssrc, transport: None, sequence: fastrand::u16(..), timestamp: fastrand::u32(..), talking: false, keepalive: 0, video });
                            }
                            None => return End::Gone(0), // UDP blocked: no media path
                        }
                    }
                    Incoming::SessionDescription { secret_key, dave_protocol_version, .. } => {
                        if let Some(md) = &mut media {
                            md.transport = Some(rtp::Transport::new(secret_key));
                            // Op 12 (camera off) is needed before we may receive others' video *(community)*.
                            let _ = otx.send(Out::Text(proto::video(md.ssrc, md.video.0, md.video.1, false)));
                        }
                        let _ = events.send(CallEvent::Connected { dave_version: *dave_protocol_version }).await;
                    }
                    Incoming::Video { user_id, video_ssrc, .. } if *video_ssrc != 0 => {
                        video_users.insert(*video_ssrc, *user_id);
                    }
                    Incoming::Speaking { user_id, ssrc, speaking } => {
                        users.insert(*ssrc, *user_id);
                        let _ = events.try_send(CallEvent::Speaking { user_id: *user_id, speaking: *speaking != 0 });
                    }
                    Incoming::ClientsConnect(ids) => { let _ = events.try_send(CallEvent::Joined(ids.clone())); }
                    Incoming::ClientDisconnect(id) => {
                        users.retain(|_, u| u != id);
                        let _ = events.try_send(CallEvent::Left(*id));
                    }
                    _ => {}
                }
                for o in dave.handle(&m) {
                    if model::trace::enabled() {
                        match &o {
                            Out::Text(t) => eprintln!("[voice] -> {t}"),
                            Out::Binary(b) => eprintln!("[voice] -> binary op {} ({} bytes)", b.first().copied().unwrap_or(0), b.len()),
                        }
                    }
                    let _ = otx.send(o);
                }
                if dave.is_e2ee() != e2ee {
                    e2ee = !e2ee;
                    if model::trace::enabled() {
                        eprintln!("[voice] end-to-end encrypted: {e2ee} (dave {}, privacy code {:?})", dave.version(), dave.privacy_code());
                    }
                    let _ = events.try_send(CallEvent::Encrypted(e2ee));
                }
            }
            got = recv(&media, &mut buf) => {
                let Some(n) = got else { continue };
                let Some(md) = &media else { continue };
                let Some(t) = &md.transport else { continue };
                let Ok(p) = t.open(&mut buf[..n]) else { continue };
                if p.payload_type != proto::PT_OPUS {
                    // Video (M6 in progress): not decoded yet. The trace records the first packet per
                    // stream, to learn the header extensions official clients send.
                    if model::trace::enabled() && seen_video.insert((p.ssrc, p.payload_type)) {
                        eprintln!(
                            "[voice] first video packet ssrc {} (user {:?}): pt {} marker {} ext {:02x?} payload {} bytes, starts {:02x?}",
                            p.ssrc, video_users.get(&p.ssrc), p.payload_type, p.marker, p.extension,
                            p.payload.len(), &p.payload[..p.payload.len().min(4)]
                        );
                    }
                    continue;
                }
                let Some(&uid) = users.get(&p.ssrc) else { continue };
                // Found live: empty packets (no frame) arrive between frames; silence frames carry no audio.
                if p.payload.is_empty() || p.payload == SILENCE {
                    continue;
                }
                let plain = dave.decrypt(uid, p.payload);
                if model::trace::enabled() && heard.insert((uid, plain.is_some())) {
                    match &plain {
                        Some(f) => eprintln!("[voice] first audio from {uid}: {} -> {} bytes (decrypted)", p.payload.len(), f.len()),
                        None => eprintln!("[voice] first undecryptable frame from {uid} ({} bytes)", p.payload.len()),
                    }
                }
                if let Some(opus) = plain {
                    let _ = events.try_send(CallEvent::Audio { user_id: uid, sequence: p.sequence, opus });
                }
            }
            cmd = cmds.recv() => {
                let Some(cmd) = cmd else {
                    gw.abort();
                    return End::Left;
                };
                let Some(md) = &mut media else { continue };
                match cmd {
                    Cmd::Opus(frame) => {
                        if !md.talking {
                            md.talking = true;
                            let flag = if stream { proto::SPEAKING_SOUNDSHARE } else { proto::SPEAKING_MIC };
                            let _ = otx.send(Out::Text(proto::speaking(md.ssrc, flag)));
                        }
                        if let Some(enc) = dave.encrypt(&frame) {
                            send_frame(md, &enc, &mut out).await;
                        }
                    }
                    Cmd::StopTalking if md.talking => {
                        for _ in 0..5 {
                            send_frame(md, &SILENCE, &mut out).await;
                        }
                        md.talking = false;
                        let _ = otx.send(Out::Text(proto::speaking(md.ssrc, 0)));
                    }
                    Cmd::StopTalking => {}
                }
            }
            _ = keepalive.tick() => {
                if let Some(md) = &mut media {
                    md.keepalive = md.keepalive.wrapping_add(1);
                    let mut k = [0u8; 8];
                    k[..4].copy_from_slice(&md.keepalive.to_le_bytes());
                    let _ = md.udp.send(&k).await;
                }
            }
        }
    }
}

/// One trace line per gateway message: no key material, binary payloads by size.
fn describe(m: &Incoming) -> String {
    match m {
        Incoming::SessionDescription { mode, dave_protocol_version, .. } => {
            format!("SessionDescription mode={mode} dave={dave_protocol_version}")
        }
        Incoming::ExternalSender(b) => format!("ExternalSender ({} bytes)", b.len()),
        Incoming::Proposals { operation_type, data } => format!("Proposals op={operation_type} ({} bytes)", data.len()),
        Incoming::AnnounceCommit { transition_id, commit } => format!("AnnounceCommit tid={transition_id} ({} bytes)", commit.len()),
        Incoming::Welcome { transition_id, welcome } => format!("Welcome tid={transition_id} ({} bytes)", welcome.len()),
        other => format!("{other:?}"),
    }
}

async fn recv(media: &Option<Media>, buf: &mut [u8]) -> Option<usize> {
    match media {
        Some(m) => m.udp.recv(buf).await.ok(),
        None => std::future::pending().await,
    }
}

async fn send_frame(md: &mut Media, payload: &[u8], out: &mut Vec<u8>) {
    let Some(t) = &mut md.transport else { return };
    t.seal(md.ssrc, md.sequence, md.timestamp, payload, out);
    md.sequence = md.sequence.wrapping_add(1);
    md.timestamp = md.timestamp.wrapping_add(FRAME_SAMPLES);
    let _ = md.udp.send(out).await;
}

/// Connect a UDP socket to the voice server and learn our external address (IP discovery).
async fn open_media(ssrc: u32, ip: &str, port: u16) -> Option<(UdpSocket, String, u16)> {
    let server: SocketAddr = format!("{ip}:{port}").parse().ok()?;
    let bind = if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let udp = UdpSocket::bind(bind).await.ok()?;
    udp.connect(server).await.ok()?;
    let req = ipdisc::request(ssrc);
    let mut buf = [0u8; 128];
    for _ in 0..DISCOVERY_TRIES {
        udp.send(&req).await.ok()?;
        if let Ok(Ok(n)) = timeout(DISCOVERY_WAIT, udp.recv(&mut buf)).await
            && let Some((addr, port)) = ipdisc::parse_response(&buf[..n])
        {
            return Some((udp, addr, port));
        }
    }
    None
}
