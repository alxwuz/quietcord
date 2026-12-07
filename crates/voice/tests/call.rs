//! A whole call against a fake voice server (WebSocket + UDP), transport-only (DAVE version 0):
//! IP discovery, Select Protocol, keys, sending and receiving encrypted audio, stop-talking silence.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use voice::call::{CallEvent, Cmd, Config, run};
use voice::conn::End;
use voice::proto::{self, Join};
use voice::{ipdisc, rtp};

const T: Duration = Duration::from_secs(5);
const KEY: [u8; 32] = [5; 32];

async fn event(rx: &mut mpsc::Receiver<CallEvent>) -> CallEvent {
    timeout(T, rx.recv()).await.expect("no call event").expect("call ended")
}

type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn recv_json(ws: &mut Ws) -> Value {
    loop {
        if let Message::Text(t) = timeout(T, ws.next()).await.unwrap().unwrap().unwrap() {
            return serde_json::from_str(&t).unwrap();
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn transport_only_call_end_to_end() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_port = udp.local_addr().unwrap().port();
    let cfg = Config {
        join: Join {
            endpoint: "unused".into(),
            server_id: 1,
            channel_id: 2,
            user_id: 3,
            session_id: "s".into(),
            token: "t".into(),
            stream: false,
        },
        url: format!("ws://{}", l.local_addr().unwrap()),
        connector: None,
    };
    let (etx, mut erx) = mpsc::channel(64);
    let (ctx, crx) = mpsc::channel(64);
    let call = tokio::spawn(run(cfg, etx, crx));

    let (s, _) = timeout(T, l.accept()).await.unwrap().unwrap();
    let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
    let send = |v: Value| Message::Text(v.to_string().into());

    ws.send(send(json!({"op":8,"d":{"heartbeat_interval":30000}}))).await.unwrap();
    assert_eq!(recv_json(&mut ws).await["op"], 0);
    ws.send(send(json!({"op":2,"d":{"ssrc":7,"ip":"127.0.0.1","port":udp_port,"modes":[proto::AES_MODE]}})))
        .await
        .unwrap();

    // IP discovery over UDP.
    let mut buf = [0u8; 2048];
    let (n, client) = timeout(T, udp.recv_from(&mut buf)).await.unwrap().unwrap();
    assert_eq!(&buf[..n], &ipdisc::request(7));
    let mut resp = ipdisc::request(7);
    resp[1] = 2;
    resp[8..17].copy_from_slice(b"127.0.0.1");
    resp[72..74].copy_from_slice(&4242u16.to_be_bytes());
    udp.send_to(&resp, client).await.unwrap();

    let sel = recv_json(&mut ws).await;
    assert_eq!(sel["op"], 1);
    assert_eq!(sel["d"]["data"]["address"], "127.0.0.1");
    assert_eq!(sel["d"]["data"]["port"], 4242);
    assert_eq!(sel["d"]["data"]["mode"], proto::AES_MODE);

    ws.send(send(json!({"op":4,"d":{"mode":proto::AES_MODE,"secret_key":KEY.to_vec(),"dave_protocol_version":0}})))
        .await
        .unwrap();
    assert_eq!(event(&mut erx).await, CallEvent::Connected { dave_version: 0 });
    // Op 12 announces our ssrcs (camera off) so we may receive video.
    let vid = recv_json(&mut ws).await;
    assert_eq!((vid["op"].as_u64(), vid["d"]["audio_ssrc"].as_u64(), vid["d"]["video_ssrc"].as_u64()), (Some(12), Some(7), Some(0)));

    // Another participant (user 77) speaks on ssrc 1234.
    ws.send(send(json!({"op":5,"d":{"user_id":"77","ssrc":1234,"speaking":1}}))).await.unwrap();
    assert_eq!(event(&mut erx).await, CallEvent::Speaking { user_id: 77, speaking: true });

    // We talk: Speaking (mic) first, then the encrypted frame over UDP.
    ctx.send(Cmd::Opus(b"hello".to_vec())).await.unwrap();
    let sp = recv_json(&mut ws).await;
    assert_eq!((sp["op"].as_u64(), sp["d"]["speaking"].as_u64(), sp["d"]["ssrc"].as_u64()), (Some(5), Some(1), Some(7)));
    let server = rtp::Transport::new(&KEY);
    let (n, _) = timeout(T, udp.recv_from(&mut buf)).await.unwrap().unwrap();
    let p = server.open(&mut buf[..n]).unwrap();
    assert_eq!((p.ssrc, p.payload), (7, &b"hello"[..]));
    let first_seq = p.sequence;

    // They talk: we decrypt and hand the frame up with their user id.
    let mut srv = rtp::Transport::new(&KEY);
    let mut pkt = vec![];
    srv.seal(1234, 1, 960, b"world", &mut pkt);
    udp.send_to(&pkt, client).await.unwrap();
    assert_eq!(
        event(&mut erx).await,
        CallEvent::Audio { user_id: 77, sequence: 1, opus: b"world".to_vec() }
    );

    // Stop talking: five silence frames (consecutive sequence numbers), then speaking 0.
    ctx.send(Cmd::StopTalking).await.unwrap();
    for i in 1..=5u16 {
        let (n, _) = timeout(T, udp.recv_from(&mut buf)).await.unwrap().unwrap();
        let p = server.open(&mut buf[..n]).unwrap();
        assert_eq!((p.payload, p.sequence), (&[0xF8, 0xFF, 0xFE][..], first_seq.wrapping_add(i)));
    }
    let sp = recv_json(&mut ws).await;
    assert_eq!((sp["op"].as_u64(), sp["d"]["speaking"].as_u64()), (Some(5), Some(0)));

    // Leaving ends the call.
    drop(ctx);
    assert_eq!(timeout(T, call).await.unwrap().unwrap(), End::Left);
}
