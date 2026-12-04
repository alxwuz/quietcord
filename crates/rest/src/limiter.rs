//! Discord rate limits: per-route buckets plus a global limit.
//!
//! A route key is the method plus the path with *minor* ids replaced: channel/guild/webhook ids stay
//! (limits are per major resource), message ids and emoji do not, or every message would get its own
//! bucket. After the first response a route maps to Discord's `X-RateLimit-Bucket` hash, so routes
//! that share a bucket share a limit. Pure state with explicit clocks, so it is tested without sleeping.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Cap on how long one wait may be, so a bad header cannot park a request for hours.
const MAX_WAIT: Duration = Duration::from_secs(60);

pub fn route_key(method: &str, path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let mut out = format!("{method}");
    let mut prev = "";
    for seg in path.split('/').filter(|s| !s.is_empty()) {
        out.push('/');
        let major = matches!(prev, "channels" | "guilds" | "webhooks");
        if prev == "reactions" {
            out.push_str(":emoji");
        } else if !major && seg.bytes().all(|b| b.is_ascii_digit()) {
            out.push_str(":id");
        } else {
            out.push_str(seg);
        }
        prev = seg;
    }
    out
}

struct Bucket {
    remaining: u32,
    reset_at: Instant,
}

#[derive(Default)]
pub struct Limiter {
    /// route key -> bucket hash from the server
    hashes: HashMap<String, String>,
    buckets: HashMap<String, Bucket>,
    global_until: Option<Instant>,
}

/// What a response told us.
#[derive(Default, Debug, Clone)]
pub struct Headers {
    pub bucket: Option<String>,
    pub remaining: Option<u32>,
    pub reset_after: Option<f64>,
}

impl Limiter {
    fn bucket_id(&self, route: &str) -> String {
        match self.hashes.get(route) {
            // Same hash on different channels is still a different bucket.
            Some(h) => format!("{h}|{}", major_part(route)),
            None => route.to_owned(),
        }
    }

    /// `Duration::ZERO` = send now (a slot is reserved); otherwise wait and ask again.
    pub fn acquire(&mut self, route: &str, now: Instant) -> Duration {
        if let Some(g) = self.global_until {
            if g > now {
                return (g - now).min(MAX_WAIT);
            }
            self.global_until = None;
        }
        let id = self.bucket_id(route);
        match self.buckets.get_mut(&id) {
            Some(b) if b.reset_at > now => {
                if b.remaining == 0 {
                    return (b.reset_at - now).min(MAX_WAIT);
                }
                b.remaining -= 1;
            }
            Some(_) => {
                self.buckets.remove(&id); // window elapsed: unknown again until the next response
            }
            None => {}
        }
        Duration::ZERO
    }

    pub fn update(&mut self, route: &str, now: Instant, h: &Headers) {
        if let Some(hash) = &h.bucket {
            self.hashes.insert(route.to_owned(), hash.clone());
        }
        if let (Some(remaining), Some(reset)) = (h.remaining, h.reset_after) {
            let id = self.bucket_id(route);
            let reset_at = now + Duration::from_secs_f64(reset.clamp(0.0, MAX_WAIT.as_secs_f64()));
            self.buckets.insert(
                id,
                Bucket {
                    remaining,
                    reset_at,
                },
            );
        }
    }

    /// A 429: `global` pauses everything, otherwise just this bucket.
    pub fn rate_limited(&mut self, route: &str, now: Instant, retry_after: Duration, global: bool) {
        let until = now + retry_after.min(MAX_WAIT);
        if global {
            self.global_until = Some(until);
        } else {
            let id = self.bucket_id(route);
            self.buckets.insert(
                id,
                Bucket {
                    remaining: 0,
                    reset_at: until,
                },
            );
        }
    }
}

/// The `/channels/123`-style part of a route key.
fn major_part(route: &str) -> String {
    let mut parts = route.split('/').skip(1);
    let mut out = String::new();
    while let Some(p) = parts.next() {
        if matches!(p, "channels" | "guilds" | "webhooks") {
            if let Some(id) = parts.next() {
                out.push_str(p);
                out.push('/');
                out.push_str(id);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: f64) -> Duration {
        Duration::from_secs_f64(n)
    }

    #[test]
    fn route_keys_keep_major_ids_only() {
        assert_eq!(
            route_key("GET", "/channels/111/messages?limit=50"),
            "GET/channels/111/messages"
        );
        assert_eq!(
            route_key("DELETE", "/channels/111/messages/222"),
            "DELETE/channels/111/messages/:id"
        );
        assert_eq!(
            route_key("PUT", "/channels/1/messages/2/reactions/%F0%9F%91%8D/@me"),
            "PUT/channels/1/messages/:id/reactions/:emoji/@me"
        );
        assert_eq!(
            route_key("POST", "/users/@me/remote-auth/login"),
            "POST/users/@me/remote-auth/login"
        );
    }

    #[test]
    fn exhausted_bucket_waits_until_reset_then_recovers() {
        let (mut l, t0) = (Limiter::default(), Instant::now());
        let r = "POST/channels/1/messages";
        assert_eq!(l.acquire(r, t0), Duration::ZERO); // unknown bucket: go
        l.update(
            r,
            t0,
            &Headers {
                bucket: Some("h".into()),
                remaining: Some(1),
                reset_after: Some(2.0),
            },
        );
        assert_eq!(l.acquire(r, t0), Duration::ZERO); // uses the last slot
        let wait = l.acquire(r, t0 + secs(0.5));
        assert!(wait > secs(1.4) && wait <= secs(1.5), "{wait:?}");
        assert_eq!(l.acquire(r, t0 + secs(2.1)), Duration::ZERO); // window passed
    }

    #[test]
    fn different_channels_do_not_block_each_other() {
        let (mut l, t0) = (Limiter::default(), Instant::now());
        let (a, b) = ("POST/channels/1/messages", "POST/channels/2/messages");
        let h = Headers {
            bucket: Some("same-hash".into()),
            remaining: Some(0),
            reset_after: Some(5.0),
        };
        l.update(a, t0, &h);
        assert!(l.acquire(a, t0) > Duration::ZERO);
        l.acquire(b, t0); // b learns its own bucket only when it gets a response
        assert_eq!(l.acquire(b, t0), Duration::ZERO);
    }

    #[test]
    fn routes_sharing_a_hash_share_a_limit() {
        let (mut l, t0) = (Limiter::default(), Instant::now());
        let (edit, del) = (
            "PATCH/channels/1/messages/:id",
            "DELETE/channels/1/messages/:id",
        );
        let h = |r| Headers {
            bucket: Some("msg".into()),
            remaining: r,
            reset_after: Some(5.0),
        };
        l.update(edit, t0, &h(None));
        l.update(del, t0, &h(Some(0)));
        assert!(l.acquire(del, t0) > Duration::ZERO);
        // Different methods, same server hash and same channel -> same bucket id.
        assert_eq!(l.bucket_id(edit), l.bucket_id(del));
        assert!(l.acquire(edit, t0) > Duration::ZERO);
    }

    #[test]
    fn global_429_blocks_every_route() {
        let (mut l, t0) = (Limiter::default(), Instant::now());
        l.rate_limited("GET/channels/1/messages", t0, secs(3.0), true);
        assert!(l.acquire("POST/channels/9/messages", t0 + secs(1.0)) > secs(1.9));
        assert_eq!(
            l.acquire("POST/channels/9/messages", t0 + secs(3.1)),
            Duration::ZERO
        );
    }

    #[test]
    fn absurd_retry_after_is_capped() {
        let (mut l, t0) = (Limiter::default(), Instant::now());
        l.rate_limited("GET/x", t0, secs(1e9), false);
        assert_eq!(l.acquire("GET/x", t0), MAX_WAIT);
    }
}
