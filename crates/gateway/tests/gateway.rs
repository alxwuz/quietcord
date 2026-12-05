//! Runs the real client against a local fake gateway speaking zlib-stream,
//! replaying the fixtures in `tests/fixtures`.

use std::time::Duration;

use flate2::{Compress, Compression, FlushCompress};
use futures_util::{SinkExt, StreamExt};
use gateway::{Config, Event, Fatal, run};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, frame::coding::CloseCode};

const HELLO: &str = include_str!("fixtures/hello.json");
const READY: &str = include_str!("fixtures/ready.json");
const RESUMED: &str = include_str!("fixtures/resumed.json");
const T: Duration = Duration::from_secs(5);

struct Conn {
    ws: WebSocketStream<TcpStream>,
    z: Compress,
}

impl Conn {
    async fn accept(l: &TcpListener) -> Self {
        let (s, _) = timeout(T, l.accept())
            .await
            .expect("client did not connect")
            .unwrap();
        let ws = tokio_tungstenite::accept_async(s).await.unwrap();
        Self {
            ws,
            z: Compress::new(Compression::default(), true),
        }
    }

    async fn send(&mut self, json: &str) {
        let mut out = Vec::with_capacity(json.len() + 64);
        let start = self.z.total_in();
        loop {
            let done = (self.z.total_in() - start) as usize;
            self.z
                .compress_vec(&json.as_bytes()[done..], &mut out, FlushCompress::Sync)
                .unwrap();
            if done == json.len()
                && self.z.total_in() - start == json.len() as u64
                && out.len() < out.capacity()
            {
                break;
            }
            out.reserve(out.capacity().max(4096));
        }
        // Split in two frames to exercise reassembly.
        let (a, b) = out.split_at(out.len() / 2);
        self.ws
            .send(Message::Binary(a.to_vec().into()))
            .await
            .unwrap();
        self.ws
            .send(Message::Binary(b.to_vec().into()))
            .await
            .unwrap();
    }

    /// Next client payload, skipping heartbeats unless asked for.
    async fn recv(&mut self, want_heartbeat: bool) -> serde_json::Value {
        loop {
            let m = timeout(T, self.ws.next())
                .await
                .expect("no message from client")
                .unwrap()
                .unwrap();
            if let Message::Text(t) = m {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                if want_heartbeat || v["op"] != 1 {
                    return v;
                }
            }
        }
    }

    async fn hello(&mut self, interval_ms: u64) {
        self.send(&HELLO.replace("41250", &interval_ms.to_string()))
            .await;
    }
}

async fn setup() -> (TcpListener, String, String) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());
    let ready = READY.replace("wss://gateway-us-east1-b.discord.gg", &url);
    (l, url, ready)
}

fn start(
    url: String,
) -> (
    mpsc::Receiver<Event>,
    tokio::task::JoinHandle<Result<(), Fatal>>,
) {
    let (rx, _cmd, task) = start_with_commands(url);
    std::mem::forget(_cmd); // keep the command channel open for tests that never send
    (rx, task)
}

fn start_with_commands(
    url: String,
) -> (
    mpsc::Receiver<Event>,
    mpsc::UnboundedSender<String>,
    tokio::task::JoinHandle<Result<(), Fatal>>,
) {
    let (ctx, crx) = mpsc::unbounded_channel();
    let (tx, rx) = mpsc::channel(16);
    let cfg = Config {
        token: "tok".into(),
        url,
        connector: None,
    };
    (rx, ctx, tokio::spawn(run(cfg, tx, crx)))
}

async fn next(rx: &mut mpsc::Receiver<Event>) -> Event {
    timeout(T, rx.recv()).await.expect("no event").unwrap()
}

fn dispatch_name(e: &Event) -> &str {
    match e {
        Event::Dispatch { t, .. } => t,
        other => panic!("expected dispatch, got {other:?}"),
    }
}

#[tokio::test]
async fn identify_ready_then_reconnect_resumes() {
    let (l, url, ready) = setup().await;
    let (mut rx, task) = start(url);

    let mut c = Conn::accept(&l).await;
    c.hello(45_000).await;
    let id = c.recv(false).await;
    assert_eq!(
        (id["op"].as_u64(), id["d"]["token"].as_str()),
        (Some(2), Some("tok"))
    );
    c.send(&ready).await;
    assert_eq!(dispatch_name(&next(&mut rx).await), "READY");

    c.send(r#"{"op":7,"d":null}"#).await;
    match next(&mut rx).await {
        Event::Reconnecting { resume, delay } => assert!(resume && delay.is_zero()),
        e => panic!("{e:?}"),
    }
    let mut c2 = Conn::accept(&l).await; // resume_gateway_url points back here
    c2.hello(45_000).await;
    let r = c2.recv(false).await;
    assert_eq!(r["op"], 6);
    assert_eq!(
        (r["d"]["session_id"].as_str(), r["d"]["seq"].as_u64()),
        (Some("sess-1"), Some(1))
    );
    c2.send(RESUMED).await;
    assert_eq!(dispatch_name(&next(&mut rx).await), "RESUMED");

    drop(rx);
    assert_eq!(timeout(T, task).await.unwrap().unwrap(), Ok(()));
}

#[tokio::test]
async fn missing_heartbeat_ack_reconnects_and_resumes() {
    let (l, url, ready) = setup().await;
    let (mut rx, _task) = start(url);

    let mut c = Conn::accept(&l).await;
    c.hello(100).await;
    c.recv(false).await;
    c.send(&ready).await;
    next(&mut rx).await;
    // Swallow beats without ACKing: client must give up on this socket.
    assert_eq!(c.recv(true).await["op"], 1);
    assert!(matches!(
        next(&mut rx).await,
        Event::Reconnecting { resume: true, .. }
    ));
    let mut c2 = Conn::accept(&l).await;
    c2.hello(45_000).await;
    assert_eq!(c2.recv(false).await["op"], 6);
}

#[tokio::test]
async fn heartbeat_is_acked_and_carries_seq() {
    let (l, url, ready) = setup().await;
    let (mut rx, _task) = start(url);

    let mut c = Conn::accept(&l).await;
    c.hello(100).await;
    c.recv(false).await;
    c.send(&ready).await;
    next(&mut rx).await;
    // The first beat may predate READY (seq still null); the client must have caught up
    // by the third beat, and a seq of anything but null/1 is wrong.
    let mut seqs = vec![];
    for _ in 0..4 {
        let hb = c.recv(true).await;
        assert_eq!(hb["op"], 1);
        assert!(
            hb["d"].is_null() || hb["d"] == 1,
            "unexpected seq {}",
            hb["d"]
        );
        seqs.push(hb["d"].as_u64());
        c.send(r#"{"op":11,"d":null}"#).await;
    }
    assert_eq!(&seqs[2..], [Some(1), Some(1)], "{seqs:?}");
    assert!(
        rx.try_recv().is_err(),
        "acked connection must not reconnect"
    );
}

#[tokio::test]
async fn auth_failure_is_fatal() {
    let (l, url, _) = setup().await;
    let (_rx, task) = start(url);

    let mut c = Conn::accept(&l).await;
    c.hello(45_000).await;
    c.recv(false).await;
    let frame = CloseFrame {
        code: CloseCode::from(4004),
        reason: "Authentication failed.".into(),
    };
    c.ws.close(Some(frame)).await.unwrap();
    assert_eq!(timeout(T, task).await.unwrap().unwrap(), Err(Fatal(4004)));
}

#[tokio::test]
async fn commands_wait_for_ready_then_go_out() {
    let (l, url, ready) = setup().await;
    let (mut rx, cmd, _task) = start_with_commands(url);
    // Queued before the session exists: must not be sent ahead of IDENTIFY.
    cmd.send(r#"{"op":3,"d":{"status":"dnd"}}"#.into()).unwrap();
    let mut c = Conn::accept(&l).await;
    c.hello(45_000).await;
    assert_eq!(c.recv(false).await["op"], 2, "IDENTIFY comes first");
    c.send(&ready).await;
    next(&mut rx).await;
    let v = c.recv(false).await;
    assert_eq!(
        (v["op"].as_u64(), v["d"]["status"].as_str()),
        (Some(3), Some("dnd"))
    );
}
