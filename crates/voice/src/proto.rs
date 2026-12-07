//! Voice gateway v8 messages: what we send and what we receive, JSON and binary.
//! No I/O here; [`crate::conn`] owns the socket.
//!
//! Binary frames (DAVE MLS opcodes 25-30): server to client `[seq u16 BE][opcode u8][payload]`,
//! client to server `[opcode u8][payload]` (no sequence number).

use serde::Deserialize;
use serde_json::{Value, json};

pub mod op {
    pub const IDENTIFY: u8 = 0;
    pub const SELECT_PROTOCOL: u8 = 1;
    pub const READY: u8 = 2;
    pub const HEARTBEAT: u8 = 3;
    pub const SESSION_DESCRIPTION: u8 = 4;
    pub const SPEAKING: u8 = 5;
    pub const HEARTBEAT_ACK: u8 = 6;
    pub const RESUME: u8 = 7;
    pub const HELLO: u8 = 8;
    pub const RESUMED: u8 = 9;
    pub const VIDEO: u8 = 12;
    pub const CLIENTS_CONNECT: u8 = 11;
    pub const CLIENT_DISCONNECT: u8 = 13;
    pub const DAVE_PREPARE_TRANSITION: u8 = 21;
    pub const DAVE_EXECUTE_TRANSITION: u8 = 22;
    pub const DAVE_TRANSITION_READY: u8 = 23;
    pub const DAVE_PREPARE_EPOCH: u8 = 24;
    pub const DAVE_EXTERNAL_SENDER: u8 = 25;
    pub const DAVE_KEY_PACKAGE: u8 = 26;
    pub const DAVE_PROPOSALS: u8 = 27;
    pub const DAVE_COMMIT_WELCOME: u8 = 28;
    pub const DAVE_ANNOUNCE_COMMIT: u8 = 29;
    pub const DAVE_WELCOME: u8 = 30;
    pub const DAVE_INVALID_COMMIT_WELCOME: u8 = 31;
}

/// The DAVE protocol version we implement (`davey::DAVE_PROTOCOL_VERSION`).
pub const MAX_DAVE_VERSION: u16 = 1;
pub const AES_MODE: &str = "aead_aes256_gcm_rtpsize";
/// Speaking flags: microphone.
pub const SPEAKING_MIC: u32 = 1;
/// Speaking flags: soundshare (a stream's audio, no speaking indicator), used on stream connections.
pub const SPEAKING_SOUNDSHARE: u32 = 2;
/// RTP payload types we offer in Select Protocol (community docs' example values; 96 is reserved).
pub const PT_OPUS: u8 = 120;
pub const PT_H264: u8 = 103;
pub const PT_H264_RTX: u8 = 104;
/// Our camera stream: one quality level (no simulcast yet).
pub const VIDEO_RID: &str = "100";
pub const VIDEO_MAX_BITRATE: u32 = 1_500_000;
pub const VIDEO_FPS: u32 = 30;
pub const VIDEO_WIDTH: u32 = 640;
pub const VIDEO_HEIGHT: u32 = 360;

/// Everything we need from the main gateway to connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Join {
    /// From VOICE_SERVER_UPDATE, `host:port` without a scheme.
    pub endpoint: String,
    /// Guild id, or the DM / group DM channel id for calls.
    pub server_id: u64,
    pub channel_id: u64,
    pub user_id: u64,
    /// From our own VOICE_STATE_UPDATE.
    pub session_id: String,
    /// From VOICE_SERVER_UPDATE.
    pub token: String,
    /// A Go Live stream connection: Identify announces a "screen" stream and Speaking uses the
    /// soundshare flag. `channel_id` is then the DAVE group id (`rtc_server_id - 1`) *(community)*.
    pub stream: bool,
}

impl Join {
    pub fn url(&self) -> String {
        let host = self.endpoint.trim_start_matches("wss://").trim_end_matches('/');
        format!("wss://{host}/?v=8")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    Hello { heartbeat_interval: u64 },
    Ready { ssrc: u32, ip: String, port: u16, modes: Vec<String>, streams: Vec<StreamInfo> },
    SessionDescription {
        mode: String,
        secret_key: [u8; 32],
        dave_protocol_version: u16,
        /// The call's video codec, e.g. "H264" *(community)*.
        video_codec: Option<String>,
    },
    /// Op 12 from the server: this user's media ssrcs; `video_ssrc` 0 = camera off *(community)*.
    Video { user_id: u64, audio_ssrc: u32, video_ssrc: u32, active: bool },
    Speaking { user_id: u64, ssrc: u32, speaking: u32 },
    HeartbeatAck,
    Resumed,
    ClientsConnect(Vec<u64>),
    ClientDisconnect(u64),
    PrepareTransition { transition_id: u16, protocol_version: u16 },
    ExecuteTransition { transition_id: u16 },
    PrepareEpoch { epoch: u64, protocol_version: u16 },
    /// MLS external sender package (op 25 payload).
    ExternalSender(Vec<u8>),
    /// Op 27 payload: `operation_type` (0 append, 1 revoke) and the proposals or refs.
    Proposals { operation_type: u8, data: Vec<u8> },
    AnnounceCommit { transition_id: u16, commit: Vec<u8> },
    Welcome { transition_id: u16, welcome: Vec<u8> },
    /// An opcode we do not handle (kept for the trace, otherwise ignored).
    Other(u8),
}

fn sf<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum V {
        S(String),
        N(u64),
    }
    match V::deserialize(d)? {
        V::S(s) => s.parse().map_err(serde::de::Error::custom),
        V::N(n) => Ok(n),
    }
}

fn sfs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?
        .iter()
        .filter_map(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()))
        .collect())
}

#[derive(Deserialize)]
struct Envelope {
    op: u8,
    #[serde(default)]
    d: Value,
    #[serde(default)]
    seq: Option<u64>,
}

#[derive(Deserialize)]
struct ReadyD {
    ssrc: u32,
    ip: String,
    port: u16,
    #[serde(default)]
    modes: Vec<String>,
    #[serde(default)]
    streams: Vec<StreamInfo>,
}

/// One of our media streams as Ready assigns it (ssrcs to use for video) *(community)*.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StreamInfo {
    #[serde(default)]
    pub ssrc: u32,
    #[serde(default)]
    pub rtx_ssrc: u32,
    #[serde(default)]
    pub rid: String,
    #[serde(default)]
    pub quality: u32,
    #[serde(default)]
    pub active: bool,
}

#[derive(Deserialize)]
struct SessionD {
    mode: String,
    secret_key: Vec<u8>,
    #[serde(default)]
    dave_protocol_version: u16,
    #[serde(default)]
    video_codec: Option<String>,
}

#[derive(Deserialize)]
struct VideoD {
    #[serde(deserialize_with = "sf")]
    user_id: u64,
    #[serde(default)]
    audio_ssrc: u32,
    #[serde(default)]
    video_ssrc: u32,
    #[serde(default)]
    streams: Vec<StreamInfo>,
}

#[derive(Deserialize)]
struct SpeakingD {
    #[serde(deserialize_with = "sf")]
    user_id: u64,
    ssrc: u32,
    #[serde(default)]
    speaking: u32,
}

#[derive(Deserialize)]
struct UserIds {
    #[serde(deserialize_with = "sfs")]
    user_ids: Vec<u64>,
}

#[derive(Deserialize)]
struct UserId {
    #[serde(deserialize_with = "sf")]
    user_id: u64,
}

#[derive(Deserialize)]
struct TransitionD {
    #[serde(default)]
    transition_id: u16,
    #[serde(default)]
    protocol_version: u16,
}

#[derive(Deserialize)]
struct EpochD {
    epoch: u64,
    #[serde(default)]
    protocol_version: u16,
}

/// A JSON message: its sequence number (if sequenced) and content; `None` if malformed.
pub fn parse_text(text: &str) -> Option<(Option<u64>, Incoming)> {
    let e: Envelope = serde_json::from_str(text).ok()?;
    let d = e.d;
    let get = |v: Value| -> Option<Incoming> {
        Some(match e.op {
            op::HELLO => Incoming::Hello {
                heartbeat_interval: v.get("heartbeat_interval")?.as_f64()? as u64,
            },
            op::READY => {
                let r: ReadyD = serde_json::from_value(v).ok()?;
                Incoming::Ready { ssrc: r.ssrc, ip: r.ip, port: r.port, modes: r.modes, streams: r.streams }
            }
            op::SESSION_DESCRIPTION => {
                let s: SessionD = serde_json::from_value(v).ok()?;
                Incoming::SessionDescription {
                    mode: s.mode,
                    secret_key: s.secret_key.try_into().ok()?,
                    dave_protocol_version: s.dave_protocol_version,
                    video_codec: s.video_codec,
                }
            }
            op::VIDEO => {
                let x: VideoD = serde_json::from_value(v).ok()?;
                let active = x.streams.iter().any(|s| s.active) || x.video_ssrc != 0;
                Incoming::Video { user_id: x.user_id, audio_ssrc: x.audio_ssrc, video_ssrc: x.video_ssrc, active }
            }
            op::SPEAKING => {
                let s: SpeakingD = serde_json::from_value(v).ok()?;
                Incoming::Speaking { user_id: s.user_id, ssrc: s.ssrc, speaking: s.speaking }
            }
            op::HEARTBEAT_ACK => Incoming::HeartbeatAck,
            op::RESUMED => Incoming::Resumed,
            op::CLIENTS_CONNECT => {
                Incoming::ClientsConnect(serde_json::from_value::<UserIds>(v).ok()?.user_ids)
            }
            op::CLIENT_DISCONNECT => {
                Incoming::ClientDisconnect(serde_json::from_value::<UserId>(v).ok()?.user_id)
            }
            op::DAVE_PREPARE_TRANSITION => {
                let t: TransitionD = serde_json::from_value(v).ok()?;
                Incoming::PrepareTransition {
                    transition_id: t.transition_id,
                    protocol_version: t.protocol_version,
                }
            }
            op::DAVE_EXECUTE_TRANSITION => Incoming::ExecuteTransition {
                transition_id: serde_json::from_value::<TransitionD>(v).ok()?.transition_id,
            },
            op::DAVE_PREPARE_EPOCH => {
                let t: EpochD = serde_json::from_value(v).ok()?;
                Incoming::PrepareEpoch { epoch: t.epoch, protocol_version: t.protocol_version }
            }
            other => Incoming::Other(other),
        })
    };
    Some((e.seq, get(d)?))
}

/// A binary (DAVE MLS) message from the server: `(seq, message)`.
pub fn parse_binary(b: &[u8]) -> Option<(u64, Incoming)> {
    if b.len() < 3 {
        return None;
    }
    let seq = u64::from(u16::from_be_bytes([b[0], b[1]]));
    let p = &b[3..];
    let tid = |p: &[u8]| -> Option<(u16, Vec<u8>)> {
        (p.len() >= 2).then(|| (u16::from_be_bytes([p[0], p[1]]), p[2..].to_vec()))
    };
    let m = match b[2] {
        op::DAVE_EXTERNAL_SENDER => Incoming::ExternalSender(p.to_vec()),
        op::DAVE_PROPOSALS => {
            let (&operation_type, data) = p.split_first()?;
            Incoming::Proposals { operation_type, data: data.to_vec() }
        }
        op::DAVE_ANNOUNCE_COMMIT => {
            let (transition_id, commit) = tid(p)?;
            Incoming::AnnounceCommit { transition_id, commit }
        }
        op::DAVE_WELCOME => {
            let (transition_id, welcome) = tid(p)?;
            Incoming::Welcome { transition_id, welcome }
        }
        other => Incoming::Other(other),
    };
    Some((seq, m))
}

pub fn identify(j: &Join) -> String {
    json!({"op": op::IDENTIFY, "d": {
        "server_id": j.server_id.to_string(),
        "user_id": j.user_id.to_string(),
        "session_id": j.session_id,
        "token": j.token,
        "max_dave_protocol_version": MAX_DAVE_VERSION,
        // Ask Ready to assign video ssrcs (needed to send a camera) *(community)*.
        "video": true,
        "streams": [{"type": if j.stream { "screen" } else { "video" }, "rid": VIDEO_RID, "quality": 100}],
    }})
    .to_string()
}

/// Op 12: our media ssrcs and whether our camera is on. Must be sent once before sending *or receiving*
/// video *(community)*.
pub fn video(audio_ssrc: u32, video_ssrc: u32, rtx_ssrc: u32, active: bool) -> String {
    json!({"op": op::VIDEO, "d": {
        "audio_ssrc": audio_ssrc,
        "video_ssrc": if active { video_ssrc } else { 0 },
        "rtx_ssrc": if active { rtx_ssrc } else { 0 },
        "streams": [{
            "type": "video", "rid": VIDEO_RID, "ssrc": video_ssrc, "rtx_ssrc": rtx_ssrc,
            "active": active, "quality": 100,
            "max_bitrate": VIDEO_MAX_BITRATE, "max_framerate": VIDEO_FPS,
            "max_resolution": {"type": "fixed", "width": VIDEO_WIDTH, "height": VIDEO_HEIGHT},
        }],
    }})
    .to_string()
}

pub fn resume(j: &Join, seq_ack: Option<u64>) -> String {
    json!({"op": op::RESUME, "d": {
        "server_id": j.server_id.to_string(),
        "session_id": j.session_id,
        "token": j.token,
        "seq_ack": seq_ack.map_or(-1, |s| s as i64),
    }})
    .to_string()
}

/// v8 heartbeat: a nonce (we use milliseconds) and the last sequence number seen (-1 if none).
pub fn heartbeat(nonce: u64, seq_ack: Option<u64>) -> String {
    json!({"op": op::HEARTBEAT, "d": {"t": nonce, "seq_ack": seq_ack.map_or(-1, |s| s as i64)}})
        .to_string()
}

pub fn select_protocol(address: &str, port: u16) -> String {
    json!({"op": op::SELECT_PROTOCOL, "d": {
        "protocol": "udp",
        "data": {"address": address, "port": port, "mode": AES_MODE},
        // Opus for audio, H.264 (encode + decode) for video; the server picks the call's video codec.
        "codecs": [
            {"name": "opus", "type": "audio", "priority": 1000, "payload_type": PT_OPUS},
            {"name": "H264", "type": "video", "priority": 1000, "payload_type": PT_H264,
             "rtx_payload_type": PT_H264_RTX, "encode": true, "decode": true},
        ],
    }})
    .to_string()
}

pub fn speaking(ssrc: u32, flags: u32) -> String {
    json!({"op": op::SPEAKING, "d": {"speaking": flags, "delay": 0, "ssrc": ssrc}}).to_string()
}

pub fn transition_ready(transition_id: u16) -> String {
    json!({"op": op::DAVE_TRANSITION_READY, "d": {"transition_id": transition_id}}).to_string()
}

pub fn invalid_commit_welcome(transition_id: u16) -> String {
    json!({"op": op::DAVE_INVALID_COMMIT_WELCOME, "d": {"transition_id": transition_id}}).to_string()
}

pub fn key_package(kp: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(1 + kp.len());
    b.push(op::DAVE_KEY_PACKAGE);
    b.extend_from_slice(kp);
    b
}

/// Op 28: the commit, followed by the Welcome when the commit adds members.
pub fn commit_welcome(commit: &[u8], welcome: Option<&[u8]>) -> Vec<u8> {
    let mut b = Vec::with_capacity(1 + commit.len() + welcome.map_or(0, <[u8]>::len));
    b.push(op::DAVE_COMMIT_WELCOME);
    b.extend_from_slice(commit);
    if let Some(w) = welcome {
        b.extend_from_slice(w);
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn join() -> Join {
        Join {
            endpoint: "c-ams12-abcd.discord.media:443".into(),
            server_id: 100,
            channel_id: 200,
            user_id: 300,
            session_id: "sess".into(),
            token: "tok".into(),
            stream: false,
        }
    }

    #[test]
    fn url_and_outgoing_shapes() {
        assert_eq!(join().url(), "wss://c-ams12-abcd.discord.media:443/?v=8");
        let v: Value = serde_json::from_str(&identify(&join())).unwrap();
        assert_eq!(v["op"], 0);
        assert_eq!(v["d"]["server_id"], "100");
        assert_eq!(v["d"]["user_id"], "300");
        assert_eq!(v["d"]["max_dave_protocol_version"], 1);
        let v: Value = serde_json::from_str(&heartbeat(5, None)).unwrap();
        assert_eq!((v["op"].as_u64(), v["d"]["seq_ack"].as_i64()), (Some(3), Some(-1)));
        let v: Value = serde_json::from_str(&resume(&join(), Some(10))).unwrap();
        assert_eq!((v["op"].as_u64(), v["d"]["seq_ack"].as_i64()), (Some(7), Some(10)));
        let v: Value = serde_json::from_str(&select_protocol("1.2.3.4", 5)).unwrap();
        assert_eq!(v["d"]["data"]["mode"], AES_MODE);
        let v: Value = serde_json::from_str(&speaking(9, SPEAKING_MIC)).unwrap();
        assert_eq!((v["d"]["speaking"].as_u64(), v["d"]["ssrc"].as_u64()), (Some(1), Some(9)));
        assert_eq!(key_package(&[1, 2]), [26, 1, 2]);
        assert_eq!(commit_welcome(&[1], Some(&[2, 3])), [28, 1, 2, 3]);
        assert_eq!(commit_welcome(&[1], None), [28, 1]);
    }

    /// Video signalling shapes from the community docs' examples.
    #[test]
    fn video_signalling() {
        let v: Value = serde_json::from_str(&identify(&join())).unwrap();
        assert_eq!((v["d"]["video"].as_bool(), v["d"]["streams"][0]["rid"].as_str()), (Some(true), Some("100")));
        let v: Value = serde_json::from_str(&select_protocol("1.2.3.4", 5)).unwrap();
        let codecs = v["d"]["codecs"].as_array().unwrap();
        assert_eq!((codecs[0]["name"].as_str(), codecs[0]["payload_type"].as_u64()), (Some("opus"), Some(120)));
        assert_eq!((codecs[1]["name"].as_str(), codecs[1]["rtx_payload_type"].as_u64()), (Some("H264"), Some(104)));
        let on: Value = serde_json::from_str(&video(10, 11, 12, true)).unwrap();
        assert_eq!((on["op"].as_u64(), on["d"]["video_ssrc"].as_u64(), on["d"]["streams"][0]["active"].as_bool()), (Some(12), Some(11), Some(true)));
        let off: Value = serde_json::from_str(&video(10, 11, 12, false)).unwrap();
        assert_eq!(off["d"]["video_ssrc"], 0, "camera off: no video ssrc announced");

        let (_, m) = parse_text(r#"{"op":2,"d":{"ssrc":12871,"ip":"1.2.3.4","port":5,"modes":[],
            "streams":[{"type":"video","ssrc":12872,"rtx_ssrc":12873,"rid":"50","quality":50,"active":false},
                       {"type":"video","ssrc":12874,"rtx_ssrc":12875,"rid":"100","quality":100,"active":false}]}}"#).unwrap();
        let Incoming::Ready { streams, .. } = m else { panic!() };
        assert_eq!((streams[1].rid.as_str(), streams[1].ssrc, streams[1].rtx_ssrc), ("100", 12874, 12875));
        let (_, m) = parse_text(r#"{"op":12,"d":{"user_id":"42","audio_ssrc":5,"video_ssrc":6,
            "streams":[{"ssrc":6,"rtx_ssrc":7,"rid":"100","quality":100,"active":true}]}}"#).unwrap();
        assert_eq!(m, Incoming::Video { user_id: 42, audio_ssrc: 5, video_ssrc: 6, active: true });
        let (_, m) = parse_text(r#"{"op":4,"d":{"mode":"m","secret_key":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"video_codec":"H264"}}"#).unwrap();
        assert!(matches!(m, Incoming::SessionDescription { video_codec: Some(c), .. } if c == "H264"));
    }

    #[test]
    fn parses_json_messages() {
        let (_, m) = parse_text(r#"{"op":8,"d":{"heartbeat_interval":41250.5,"v":8}}"#).unwrap();
        assert_eq!(m, Incoming::Hello { heartbeat_interval: 41250 });
        let (seq, m) = parse_text(
            r#"{"op":2,"d":{"ssrc":7,"ip":"1.2.3.4","port":50001,"modes":["aead_aes256_gcm_rtpsize"],"heartbeat_interval":1},"seq":3}"#,
        )
        .unwrap();
        assert_eq!(seq, Some(3));
        assert!(matches!(m, Incoming::Ready { ssrc: 7, port: 50001, .. }));
        let key: Vec<u8> = (0..32).collect();
        let (_, m) = parse_text(&format!(
            r#"{{"op":4,"d":{{"mode":"aead_aes256_gcm_rtpsize","secret_key":{key:?},"dave_protocol_version":1}}}}"#
        ))
        .unwrap();
        let Incoming::SessionDescription { secret_key, dave_protocol_version, .. } = m else {
            panic!()
        };
        assert_eq!((secret_key[31], dave_protocol_version), (31, 1));
        let (_, m) = parse_text(r#"{"op":5,"d":{"user_id":"42","ssrc":9,"speaking":1}}"#).unwrap();
        assert_eq!(m, Incoming::Speaking { user_id: 42, ssrc: 9, speaking: 1 });
        let (_, m) = parse_text(r#"{"op":11,"d":{"user_ids":["1","2"]}}"#).unwrap();
        assert_eq!(m, Incoming::ClientsConnect(vec![1, 2]));
        let (_, m) = parse_text(r#"{"op":13,"d":{"user_id":"2"}}"#).unwrap();
        assert_eq!(m, Incoming::ClientDisconnect(2));
        let (_, m) =
            parse_text(r#"{"op":21,"d":{"transition_id":4,"protocol_version":0}}"#).unwrap();
        assert_eq!(m, Incoming::PrepareTransition { transition_id: 4, protocol_version: 0 });
        let (_, m) = parse_text(r#"{"op":24,"d":{"epoch":1,"protocol_version":1}}"#).unwrap();
        assert_eq!(m, Incoming::PrepareEpoch { epoch: 1, protocol_version: 1 });
        let (_, m) = parse_text(r#"{"op":18,"d":{}}"#).unwrap();
        assert_eq!(m, Incoming::Other(18));
        assert!(parse_text("not json").is_none());
        assert!(parse_text(r#"{"op":4,"d":{"mode":"x","secret_key":[1,2]}}"#).is_none(), "short key");
    }

    #[test]
    fn parses_binary_dave_messages() {
        assert_eq!(parse_binary(&[0, 5, 25, 9, 9]), Some((5, Incoming::ExternalSender(vec![9, 9]))));
        assert_eq!(
            parse_binary(&[0, 6, 27, 1, 7, 7]),
            Some((6, Incoming::Proposals { operation_type: 1, data: vec![7, 7] }))
        );
        assert_eq!(
            parse_binary(&[1, 0, 29, 0, 3, 8]),
            Some((256, Incoming::AnnounceCommit { transition_id: 3, commit: vec![8] }))
        );
        assert_eq!(
            parse_binary(&[0, 1, 30, 0, 4, 5, 5]),
            Some((1, Incoming::Welcome { transition_id: 4, welcome: vec![5, 5] }))
        );
        assert_eq!(parse_binary(&[0, 1]), None);
        assert_eq!(parse_binary(&[0, 1, 29, 0]), None, "no room for transition id");
    }
}
