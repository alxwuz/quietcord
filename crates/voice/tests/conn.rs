//! The voice gateway connection against a local fake voice server:
//! identify, Ready, commands, DAVE binary frames both ways, v8 heartbeat with seq_ack,
//! resume after a 4015 drop, and a 4014 kick ending the session.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use voice::conn::{End, Event, Out, run};
use voice::proto::{self, Incoming, Join};

const T: Duration = Duration::from_secs(5);

struct Server(WebSocketStream<TcpStream>);

impl Server {
    async fn accept(l: &TcpListener) -> Self {
        let (s, _) = timeout(T, l.accept()).await.expect("no connection").unwrap();
        Self(tokio_tungstenite::accept_async(s).await.unwrap())
    }
    async fn text(&mut self, v: Value) {
        self.0.send(Message::Text(v.to_string().into())).await.unwrap();
    }
    async fn binary(&mut self, b: Vec<u8>) {
        self.0.send(Message::Binary(b.into())).await.unwrap();
    }
    /// Next message from the client: JSON as Value, binary as raw bytes.
    async fn recv(&mut self) -> Result<Value, Vec<u8>> {
        loop {
            match timeout(T, self.0.next()).await.expect("client silent").unwrap().unwrap() {
                Message::Text(t) => return Ok(serde_json::from_str(&t).unwrap()),
                Message::Binary(b) => return Err(b.to_vec()),
                _ => continue,
            }
        }
    }
    async fn close(&mut self, code: u16) {
        let frame = CloseFrame { code: CloseCode::from(code), reason: "".into() };
        let _ = self.0.send(Message::Close(Some(frame))).await;
    }
}

async fn next_msg(rx: &mut mpsc::Receiver<Event>) -> Incoming {
    loop {
        match timeout(T, rx.recv()).await.expect("no event").expect("task ended") {
            Event::Msg(m) => return m,
            Event::Reconnecting { .. } => continue,
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn identify_dave_frames_heartbeat_resume_and_kick() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());
    let join = Join {
        endpoint: "unused".into(),
        server_id: 100,
        channel_id: 200,
        user_id: 300,
        session_id: "sess".into(),
        token: "tok".into(),
        stream: false,
    };
    let (etx, mut erx) = mpsc::channel(16);
    let (ctx, crx) = mpsc::unbounded_channel();
    let task = tokio::spawn(run(join, url, None, etx, crx));

    // --- first connection: identify ---
    let mut s = Server::accept(&l).await;
    s.text(json!({"op":8,"d":{"heartbeat_interval":1000,"v":8}})).await;
    let id = s.recv().await.unwrap();
    assert_eq!((id["op"].as_u64(), id["d"]["token"].as_str()), (Some(0), Some("tok")));
    assert_eq!(id["d"]["max_dave_protocol_version"], 1);

    s.text(json!({"op":2,"d":{"ssrc":7,"ip":"127.0.0.1","port":5000,"modes":[proto::AES_MODE]},"seq":1})).await;
    assert!(matches!(next_msg(&mut erx).await, Incoming::Ready { ssrc: 7, .. }));

    // Commands flow once the session is up.
    ctx.send(Out::Text(proto::select_protocol("203.0.113.5", 6000))).unwrap();
    let sel = s.recv().await.unwrap();
    assert_eq!((sel["op"].as_u64(), sel["d"]["data"]["port"].as_u64()), (Some(1), Some(6000)));

    // DAVE: binary external sender in (seq 2), key package out.
    s.binary(vec![0, 2, 25, 0xAB, 0xCD]).await;
    assert_eq!(next_msg(&mut erx).await, Incoming::ExternalSender(vec![0xAB, 0xCD]));
    ctx.send(Out::Binary(proto::key_package(&[1, 2, 3]))).unwrap();
    assert_eq!(s.recv().await, Err(vec![26, 1, 2, 3]));

    // v8 heartbeat acknowledges the last sequence number seen.
    let hb = s.recv().await.unwrap();
    assert_eq!((hb["op"].as_u64(), hb["d"]["seq_ack"].as_i64()), (Some(3), Some(2)));
    s.text(json!({"op":6,"d":{"t":hb["d"]["t"]}})).await;

    // --- voice server crashed (4015): resume with seq_ack, not identify ---
    s.close(4015).await;
    drop(s);
    let mut s = Server::accept(&l).await;
    s.text(json!({"op":8,"d":{"heartbeat_interval":1000,"v":8}})).await;
    let r = s.recv().await.unwrap();
    assert_eq!((r["op"].as_u64(), r["d"]["seq_ack"].as_i64()), (Some(7), Some(2)));
    assert_eq!(r["d"]["session_id"], "sess");
    s.text(json!({"op":9,"d":null})).await;
    assert_eq!(next_msg(&mut erx).await, Incoming::Resumed);

    // --- kicked (4014): the session ends, no reconnect ---
    s.close(4014).await;
    assert_eq!(timeout(T, task).await.unwrap().unwrap(), End::Gone(4014));
    assert!(timeout(Duration::from_millis(300), l.accept()).await.is_err(), "must not reconnect");
}

#[tokio::test(flavor = "current_thread")]
async fn dave_required_is_fatal() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());
    let join = Join {
        endpoint: "unused".into(),
        server_id: 1,
        channel_id: 2,
        user_id: 3,
        session_id: "s".into(),
        token: "t".into(),
        stream: false,
    };
    let (etx, _erx) = mpsc::channel(16);
    let (_ctx, crx) = mpsc::unbounded_channel();
    let task = tokio::spawn(run(join, url, None, etx, crx));
    let mut s = Server::accept(&l).await;
    s.text(json!({"op":8,"d":{"heartbeat_interval":1000}})).await;
    let _ = s.recv().await;
    s.close(4017).await;
    assert_eq!(timeout(T, task).await.unwrap().unwrap(), End::Fatal(4017));
}
