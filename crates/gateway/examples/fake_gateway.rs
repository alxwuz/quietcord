//! Local stand-in for Discord's gateway (zlib-stream) and, on the same port, the REST message
//! endpoints and generated PNGs for the CDN (QUIETCORD_CDN), used by the CI benchmark and screenshot.
//! Usage: fake_gateway [addr [servers]]   (defaults: 127.0.0.1:9100, 5 servers)
//! READY is the fixture with `guilds`/`private_channels`/`read_state` replaced by generated data
//! (per server: 4 categories x 8 text + 2 voice channels; plus 30 DMs; some unread, some mentions).

use flate2::{Compress, Compression, FlushCompress};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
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
    // Every third DM contact is online, idle or busy.
    let presences: Vec<Value> = (0..30u64)
        .filter(|d| d % 3 == 0)
        .map(|d| {
            json!({"user": {"id": (400 + d).to_string()},
        "status": (["online", "idle", "dnd"][(d / 3 % 3) as usize])})
        })
        .collect();
    v["d"]["presences"] = presences.into();
    v.to_string()
}

/// One page of channel history, newest first. Includes a hostile message, a rich one and plain ones.
/// A `w`×`h` RGBA gradient PNG, coloured by `seed`.
fn png(w: u32, h: u32, seed: u8) -> Vec<u8> {
    use std::io::Write;
    let mut raw = Vec::with_capacity(((w * 4 + 1) * h) as usize);
    for y in 0..h {
        raw.push(0); // filter: none
        for x in 0..w {
            let t = ((x + y) * 255 / (w + h).max(1)) as u8;
            raw.extend_from_slice(&[seed, t, 255 - t, 255]);
        }
    }
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&raw).unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |ty: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(ty);
        out.extend_from_slice(data);
        let mut c = flate2::Crc::new();
        c.update(ty);
        c.update(data);
        out.extend_from_slice(&c.sum().to_be_bytes());
    };
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z.finish().unwrap());
    chunk(b"IEND", &[]);
    out
}

fn messages_json(channel: &str, before: Option<u64>, host: &str) -> String {
    use serde_json::{Value, json};
    const BASE: u64 = 500_000_000_000_000_000;
    let top = before.unwrap_or(BASE + 1000);
    let msgs: Vec<Value> = (0..50u64)
        .filter(|i| top > BASE + *i + 1)
        .map(|i| {
            let id = top - 1 - i;
            let n = id - BASE;
            let (author, mut content) = match n % 3 {
                0 => ("alice", format!("message {n}: hello **bold** _it_ ~~del~~ `code` https://example.com/a_b_c")),
                1 => ("bob", format!("message {n}: a longer one that wraps when the window is narrow, with enough words to need a second line at least")),
                _ => ("carol", format!("message {n}")),
            };
            let mut m = json!({"id": id.to_string(), "channel_id": channel, "timestamp": format!("2026-12-04T15:{:02}:00.000000+00:00", n % 60),
                "author": {"id": (400 + n % 3).to_string(), "username": author}});
            if author == "alice" {
                m["author"]["avatar"] = "a1ice".into();
            }
            if n == 997 {
                // Hostile: link masking, mentions, unclosed markup, block syntax, raw HTML, a huge run.
                content = format!("[click](https://evil.example) @everyone <@123> ||spoiler|| ```\ncode block\n``` **unclosed ***__ <font color=\"red\">x</font> ![img](https://x/y.png)\n# heading\n> quote\n{}", "a".repeat(3000));
            }
            if n == 995 {
                m["attachments"] = json!([{"filename": "report.pdf", "size": 12_345, "url": "https://cdn.example/report.pdf", "content_type": "application/pdf"},
                    {"filename": "photo.png", "size": 80_000, "url": format!("http://{host}/attachments/photo.png"),
                     "proxy_url": format!("http://{host}/attachments/photo.png"), "content_type": "image/png", "width": 1280, "height": 720}]);
                m["embeds"] = json!([{"title": "An embed title", "url": "https://example.com"}]);
                m["reactions"] = json!([{"emoji": {"id": null, "name": "👍"}, "count": 2, "me": true}]);
                m["type"] = 19.into();
                m["referenced_message"] = json!({"id": (id - 1).to_string(), "channel_id": channel, "author": {"id": "400", "username": "alice"}, "content": "the message being replied to"});
            }
            m["content"] = content.into();
            m
        })
        .collect();
    Value::Array(msgs).to_string()
}

/// The fake member list: 40 online, 960 offline (1 002 rows with the two group headers).
const ONLINE: usize = 40;
const OFFLINE: usize = 960;

fn member_row(i: usize) -> serde_json::Value {
    use serde_json::json;
    let group = |id: &str, count: usize| json!({"group": {"id": id, "count": count}});
    let member = |n: usize, status: &str| {
        let activities = if n % 4 == 1 {
            json!([{"type": 0, "name": "Factorio"}])
        } else if n % 4 == 2 {
            json!([{"type": 4, "name": "Custom Status", "state": "away from keyboard"}])
        } else {
            json!([])
        };
        json!({"member": {"user": {"id": (600 + n).to_string(), "username": format!("member{n}")}, "roles": [],
            "presence": {"status": status, "activities": activities}}})
    };
    match i {
        0 => group("online", ONLINE),
        i if i <= ONLINE => member(i, ["online", "idle", "dnd"][i % 3]),
        i if i == ONLINE + 1 => group("offline", OFFLINE),
        i => member(i, "offline"),
    }
}

/// GUILD_MEMBER_LIST_UPDATE with a SYNC per subscribed range.
fn member_list(guild: &str, ranges: &[serde_json::Value]) -> String {
    use serde_json::json;
    let total = ONLINE + OFFLINE + 2;
    let ops: Vec<_> = ranges
        .iter()
        .filter_map(|r| Some((r[0].as_u64()? as usize, r[1].as_u64()? as usize)))
        .filter(|(a, _)| *a < total)
        .map(|(a, b)| json!({"op": "SYNC", "range": [a, b], "items": (a..=b.min(total - 1)).map(member_row).collect::<Vec<_>>()}))
        .collect();
    json!({"op": 0, "t": "GUILD_MEMBER_LIST_UPDATE", "d": {"guild_id": guild, "id": "everyone", "member_count": total - 2,
        "online_count": ONLINE, "groups": [{"id": "online", "count": ONLINE}, {"id": "offline", "count": OFFLINE}], "ops": ops}}).to_string()
}

fn http_response(ctype: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!("HTTP/1.1 200 OK\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len()).into_bytes();
    r.extend_from_slice(body);
    r
}

/// Minimal HTTP/1.1: one request per connection.
async fn http(mut s: TcpStream) {
    let mut buf = vec![];
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..end]).to_string();
    let len = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < end + len {
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body = String::from_utf8_lossy(&buf[end..end + len]).to_string();
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    let param = |k: &str| {
        query
            .split('&')
            .find_map(|kv| kv.strip_prefix(k)?.strip_prefix('='))
            .and_then(|v| v.parse::<u32>().ok())
    };
    if method == "GET" && matches!(segs.first(), Some(&"avatars" | &"embed" | &"attachments")) {
        let seed = path
            .bytes()
            .fold(7u8, |a, b| a.wrapping_mul(31).wrapping_add(b));
        let size = param("size").unwrap_or(128).min(1024);
        let (w, h) = (
            param("width").unwrap_or(size).min(2048),
            param("height").unwrap_or(size).min(2048),
        );
        let _ = s
            .write_all(&http_response("image/png", &png(w, h, seed)))
            .await;
        return;
    }
    let host = head
        .lines()
        .find_map(|l| l.strip_prefix("host: ").or(l.strip_prefix("Host: ")))
        .unwrap_or("127.0.0.1:9100")
        .trim()
        .to_owned();
    let json = match (method, segs.as_slice()) {
        ("GET", ["api", "v9", "channels", ch, "messages"])
        | ("GET", ["channels", ch, "messages"]) => {
            let before = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("before="))
                .and_then(|v| v.parse().ok());
            messages_json(ch, before, &host)
        }
        ("POST", ["api", "v9", "channels", ch, "messages"])
        | ("POST", ["channels", ch, "messages"]) => {
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            serde_json::json!({"id": "500000000000009999", "channel_id": ch, "timestamp": "2026-12-04T16:00:00.000000+00:00",
                "author": {"id": "100000000000000001", "username": "me"}, "content": v["content"], "nonce": v["nonce"]}).to_string()
        }
        _ => "{}".into(),
    };
    let _ = s
        .write_all(&http_response("application/json", json.as_bytes()))
        .await;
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
            let mut head = [0u8; 1024];
            let n = s.peek(&mut head).await.unwrap_or(0);
            if !String::from_utf8_lossy(&head[..n])
                .to_ascii_lowercase()
                .contains("upgrade: websocket")
            {
                return http(s).await;
            }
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
                let list;
                let reply = match v["op"].as_u64() {
                    Some(2) => &ready[..],
                    Some(6) => RESUMED,
                    Some(1) => r#"{"op":11,"d":null}"#,
                    Some(37) => {
                        // one guild, one channel per subscription in practice
                        let Some((g, sub)) = v["d"]["subscriptions"]
                            .as_object()
                            .and_then(|m| m.iter().next())
                        else {
                            continue;
                        };
                        let Some(ranges) = sub["channels"]
                            .as_object()
                            .and_then(|c| c.values().next())
                            .and_then(|r| r.as_array())
                        else {
                            continue;
                        };
                        list = member_list(g, ranges);
                        &list[..]
                    }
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
