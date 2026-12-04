//! Local stand-in for Discord's gateway (zlib-stream), used by the CI idle benchmark.
//! Usage: fake_gateway [addr]   (default 127.0.0.1:9100)

use flate2::{Compress, Compression, FlushCompress};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

const HELLO: &str = include_str!("../tests/fixtures/hello.json");
const READY: &str = include_str!("../tests/fixtures/ready.json");
const RESUMED: &str = include_str!("../tests/fixtures/resumed.json");

fn deflate(z: &mut Compress, json: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len() + 64);
    let start = z.total_in();
    loop {
        let done = (z.total_in() - start) as usize;
        z.compress_vec(&json.as_bytes()[done..], &mut out, FlushCompress::Sync)
            .unwrap();
        if z.total_in() - start == json.len() as u64 && out.len() < out.capacity() {
            return out;
        }
        out.reserve(out.capacity().max(4096));
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let addr = std::env::args().nth(1).unwrap_or("127.0.0.1:9100".into());
    let l = TcpListener::bind(&addr).await.unwrap();
    println!("fake gateway on ws://{addr}");
    let ready = READY.replace(
        "wss://gateway-us-east1-b.discord.gg",
        &format!("ws://{addr}"),
    );
    loop {
        let (s, _) = l.accept().await.unwrap();
        let ready = ready.clone();
        tokio::spawn(async move {
            let Ok(mut ws) = tokio_tungstenite::accept_async(s).await else {
                return;
            };
            let mut z = Compress::new(Compression::default(), true);
            let _ = ws
                .send(Message::Binary(deflate(&mut z, HELLO).into()))
                .await;
            while let Some(Ok(m)) = ws.next().await {
                let Message::Text(t) = m else { continue };
                let v: serde_json::Value = serde_json::from_str(&t).unwrap_or_default();
                let reply = match v["op"].as_u64() {
                    Some(2) => &ready[..],
                    Some(6) => RESUMED,
                    Some(1) => r#"{"op":11,"d":null}"#,
                    _ => continue,
                };
                if ws
                    .send(Message::Binary(deflate(&mut z, reply).into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
    }
}
