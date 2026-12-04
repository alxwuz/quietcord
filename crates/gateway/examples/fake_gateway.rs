//! Local stand-in for Discord's gateway (zlib-stream), used by the CI idle benchmark.
//! Usage: fake_gateway [addr [servers]]   (defaults: 127.0.0.1:9100, 5 servers)
//! READY is the fixture with `guilds`/`private_channels`/`read_state` replaced by generated data
//! (per server: 4 categories x 8 text + 2 voice channels; plus 30 DMs; some unread, some mentions).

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

fn generated_ready(base: &str, servers: u32) -> String {
    use serde_json::{Value, json};
    let mut v: Value = serde_json::from_str(base).unwrap();
    let (mut guilds, mut entries, mut members) = (vec![], vec![], vec![]);
    for g in 0..servers {
        let gid = 200_000_000_000_000_000u64 + g as u64 * 1000;
        let mut channels = vec![];
        for c in 0..4u64 {
            let cat = gid + c * 100;
            channels.push(json!({"id": cat.to_string(), "type": 4, "name": format!("Category {c}"), "position": c}));
            for k in 0..10u64 {
                let id = cat + k + 1;
                let voice = k >= 8;
                channels.push(json!({"id": id.to_string(), "type": if voice {2} else {0}, "name": format!("channel-{c}-{k}"),
                    "parent_id": cat.to_string(), "position": k, "last_message_id": (id + 5_000).to_string()}));
                if !voice && k % 3 == 0 {
                    entries.push(json!({"id": id.to_string(), "last_message_id": (id + if k % 2 == 0 { 5_000 } else { 1 }).to_string(), "mention_count": (k % 2) * 2}));
                }
            }
        }
        guilds.push(json!({"id": gid.to_string(), "properties": {"name": format!("Server {g}"), "owner_id": "1"},
            "roles": [{"id": gid.to_string(), "permissions": "3072"}], "channels": channels}));
        members.push(json!([{"user_id": "100000000000000001", "roles": []}]));
    }
    let dms: Vec<Value> = (0..30u64).map(|d| json!({"id": (300_000_000_000_000_000u64 + d).to_string(), "type": 1,
        "recipients": [{"id": (400 + d).to_string(), "username": format!("friend{d}")}], "last_message_id": (1000 + d).to_string()})).collect();
    v["d"]["guilds"] = guilds.into();
    v["d"]["private_channels"] = dms.into();
    v["d"]["read_state"] = json!({"entries": entries});
    v["d"]["merged_members"] = members.into();
    v.to_string()
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let addr = std::env::args().nth(1).unwrap_or("127.0.0.1:9100".into());
    let l = TcpListener::bind(&addr).await.unwrap();
    println!("fake gateway on ws://{addr}");
    let servers = std::env::args()
        .nth(2)
        .and_then(|n| n.parse().ok())
        .unwrap_or(5);
    let ready = generated_ready(READY, servers).replace(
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
