//! Opt-in protocol trace for verifying payload shapes against real Discord.
//! `QUIETCORD_TRACE=<dir>` saves the first few payloads of each gateway event / REST route as
//! pretty JSON (keys containing token, email, phone, password or secret removed) and logs every
//! REST status to stderr. Off (one cached env lookup) when unset. Never enable in a benchmark run.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

const PER_KIND: u32 = 3;

fn dir() -> Option<&'static str> {
    static DIR: OnceLock<Option<String>> = OnceLock::new();
    DIR.get_or_init(|| std::env::var("QUIETCORD_TRACE").ok().filter(|d| !d.is_empty()))
        .as_deref()
}

pub fn enabled() -> bool {
    dir().is_some()
}

/// Remove credential-like keys anywhere in the tree.
pub fn scrub(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|k, _| {
                let k = k.to_ascii_lowercase();
                !(k.contains("token")
                    || k.contains("email")
                    || k.contains("phone")
                    || k.contains("password")
                    || k.contains("secret"))
            });
            m.values_mut().for_each(scrub);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(scrub),
        _ => {}
    }
}

/// Save `body` as `<dir>/<kind>-<n>.json` for the first few of each kind.
pub fn save(kind: &str, body: &[u8]) {
    let Some(dir) = dir() else { return };
    static SEEN: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    let n = {
        let mut seen = SEEN.get_or_init(Default::default).lock().unwrap();
        let n = seen.entry(kind.to_owned()).or_insert(0);
        *n += 1;
        *n
    };
    if n > PER_KIND {
        return;
    }
    let text = match serde_json::from_slice::<serde_json::Value>(body) {
        Ok(mut v) => {
            scrub(&mut v);
            serde_json::to_string_pretty(&v).unwrap_or_default()
        }
        Err(_) => format!("(not JSON, {} bytes)", body.len()),
    };
    let name: String = kind
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(format!("{dir}/{name}-{n}.json"), text);
}

/// One stderr line per gateway dispatch (for counting what an idle client receives).
pub fn event(t: &str, len: usize) {
    if enabled() {
        eprintln!("[trace] event {t} ({len} bytes)");
    }
}

/// One stderr line per REST call (route, status, size); the body only for failures.
pub fn rest(route: &str, status: u16, body: &[u8]) {
    if !enabled() {
        return;
    }
    if (200..300).contains(&status) {
        eprintln!("[trace] {route} -> {status} ({} bytes)", body.len());
    } else {
        let text = String::from_utf8_lossy(&body[..body.len().min(400)]);
        eprintln!("[trace] {route} -> {status}: {text}");
    }
    save(&format!("REST {route}"), body);
}
