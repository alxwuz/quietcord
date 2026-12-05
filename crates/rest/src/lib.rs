//! Discord REST (API v9).
//!
//! Every request goes through [`limiter::Limiter`] (per-route buckets + global limit) before it is
//! sent, and every response teaches it. `Rest` is cheap to clone: spawned tasks share one client.

mod limiter;

use std::any::Any;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use model::message::Message;
use model::props;
use reqwest::{Method, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};

pub const API: &str = "https://discord.com/api/v9";
const MAX_429_RETRIES: u32 = 3;

#[derive(Debug)]
pub enum Error {
    Http(reqwest::Error),
    /// Discord wants an hCaptcha solved; we cannot do that without a browser.
    Captcha,
    Status(u16, String),
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e)
    }
}

#[derive(Clone)]
pub struct Rest(Arc<Inner>);

struct Inner {
    http: reqwest::Client,
    base: String,
    token: Option<String>,
    limiter: Mutex<limiter::Limiter>,
}

impl Rest {
    /// `tls` is a `rustls::ClientConfig`, shared with the gateway. `token` is sent as `Authorization`.
    pub fn new(base: &str, tls: impl Any, token: Option<String>) -> Result<Self, Error> {
        let mut h = header::HeaderMap::new();
        h.insert(
            "X-Super-Properties",
            header::HeaderValue::from_str(&props::super_properties()).unwrap(),
        );
        h.insert(
            "X-Discord-Locale",
            header::HeaderValue::from_static("en-US"),
        );
        let http = reqwest::Client::builder()
            .use_preconfigured_tls(tls)
            .user_agent(props::user_agent())
            .default_headers(h)
            // One idle connection is plenty, and it is closed when quiet.
            .pool_max_idle_per_host(1)
            .pool_idle_timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self(Arc::new(Inner {
            http,
            base: base.trim_end_matches('/').to_owned(),
            token,
            limiter: Mutex::default(),
        })))
    }

    /// Exchange an approved QR-login ticket for the RSA-encrypted token.
    pub async fn remote_auth_login(&self, ticket: &str) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct R {
            encrypted_token: String,
        }
        let body = self
            .send(
                Method::POST,
                "/users/@me/remote-auth/login",
                Some(json!({ "ticket": ticket })),
            )
            .await?;
        let r: R = serde_json::from_slice(&body)
            .map_err(|_| Error::Status(200, String::from_utf8_lossy(&body).into()))?;
        Ok(r.encrypted_token)
    }

    /// Newest-first page of history; `before` pages backwards. Returned in the API's order (newest first).
    pub async fn messages(
        &self,
        channel: u64,
        before: Option<u64>,
        limit: u8,
    ) -> Result<Vec<Message>, Error> {
        let mut path = format!("/channels/{channel}/messages?limit={limit}");
        if let Some(b) = before {
            path += &format!("&before={b}");
        }
        parse(&self.send(Method::GET, &path, None).await?)
    }

    /// `nonce` is echoed in the gateway's MESSAGE_CREATE so the caller can match it with this reply.
    pub async fn send_message(
        &self,
        channel: u64,
        content: &str,
        reply_to: Option<u64>,
        nonce: &str,
    ) -> Result<Message, Error> {
        let mut body = json!({ "content": content, "nonce": nonce, "tts": false });
        if let Some(id) = reply_to {
            body["message_reference"] =
                json!({ "message_id": id.to_string(), "channel_id": channel.to_string() });
        }
        parse(
            &self
                .send(
                    Method::POST,
                    &format!("/channels/{channel}/messages"),
                    Some(body),
                )
                .await?,
        )
    }

    pub async fn edit_message(
        &self,
        channel: u64,
        id: u64,
        content: &str,
    ) -> Result<Message, Error> {
        let path = format!("/channels/{channel}/messages/{id}");
        parse(
            &self
                .send(Method::PATCH, &path, Some(json!({ "content": content })))
                .await?,
        )
    }

    pub async fn delete_message(&self, channel: u64, id: u64) -> Result<(), Error> {
        self.send(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{id}"),
            None,
        )
        .await
        .map(drop)
    }

    pub async fn typing(&self, channel: u64) -> Result<(), Error> {
        self.send(Method::POST, &format!("/channels/{channel}/typing"), None)
            .await
            .map(drop)
    }

    // shortcut: the body shape of the user-account ack is from community docs and unverified; verify on a real account.
    pub async fn ack(&self, channel: u64, message: u64) -> Result<(), Error> {
        let path = format!("/channels/{channel}/messages/{message}/ack");
        self.send(Method::POST, &path, Some(json!({ "token": null })))
            .await
            .map(drop)
    }

    /// A user's profile (bio, pronouns, ...) as raw JSON: the shape is unverified, so the caller
    /// picks out what it needs and tolerates anything missing.
    pub async fn user_profile(&self, user: u64, guild: Option<u64>) -> Result<Value, Error> {
        let mut path =
            format!("/users/{user}/profile?with_mutual_guilds=false&with_mutual_friends=false");
        if let Some(g) = guild {
            path += &format!("&guild_id={g}");
        }
        parse(&self.send(Method::GET, &path, None).await?)
    }

    /// `emoji` is a unicode emoji, or `name:id` for a custom one.
    pub async fn react(
        &self,
        channel: u64,
        message: u64,
        emoji: &str,
        add: bool,
    ) -> Result<(), Error> {
        let path = format!(
            "/channels/{channel}/messages/{message}/reactions/{}/@me",
            percent_encode(emoji)
        );
        self.send(if add { Method::PUT } else { Method::DELETE }, &path, None)
            .await
            .map(drop)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Vec<u8>, Error> {
        let inner = &*self.0;
        let route = limiter::route_key(method.as_str(), path);
        let mut tries = 0;
        loop {
            // Wait for a slot; the lock is never held across an await.
            loop {
                let wait = inner
                    .limiter
                    .lock()
                    .unwrap()
                    .acquire(&route, Instant::now());
                if wait.is_zero() {
                    break;
                }
                tokio::time::sleep(wait).await;
            }
            let mut rb = inner
                .http
                .request(method.clone(), format!("{}{path}", inner.base));
            if let Some(t) = &inner.token {
                rb = rb.header(header::AUTHORIZATION, t);
            }
            if let Some(b) = &body {
                rb = rb.json(b);
            }
            let res = rb.send().await?;
            let status = res.status();
            let hdr = |n: &str| {
                res.headers()
                    .get(n)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned)
            };
            let learned = limiter::Headers {
                bucket: hdr("x-ratelimit-bucket"),
                remaining: hdr("x-ratelimit-remaining").and_then(|v| v.parse().ok()),
                reset_after: hdr("x-ratelimit-reset-after").and_then(|v| v.parse().ok()),
            };
            let retry_header = hdr("retry-after").and_then(|v| v.parse::<f64>().ok());
            let bytes = res.bytes().await?.to_vec();
            {
                let mut l = inner.limiter.lock().unwrap();
                l.update(&route, Instant::now(), &learned);
                if status == StatusCode::TOO_MANY_REQUESTS {
                    let global =
                        serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v["global"] == true);
                    l.rate_limited(
                        &route,
                        Instant::now(),
                        retry_after(&bytes, retry_header),
                        global,
                    );
                }
            }
            if status == StatusCode::TOO_MANY_REQUESTS && tries < MAX_429_RETRIES {
                tries += 1;
                continue; // the limiter now holds the wait
            }
            if status.is_success() {
                return Ok(bytes);
            }
            if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v.get("captcha_key").is_some())
            {
                return Err(Error::Captcha);
            }
            return Err(Error::Status(
                status.as_u16(),
                String::from_utf8_lossy(&bytes).into(),
            ));
        }
    }
}

fn parse<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(bytes).map_err(|e| {
        Error::Status(
            200,
            format!(
                "unexpected response ({e}): {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(200)])
            ),
        )
    })
}

fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Body `retry_after` (seconds, float) wins over the header; capped so a bad value cannot hang us.
fn retry_after(body: &[u8], header: Option<f64>) -> Duration {
    let body = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["retry_after"].as_f64());
    Duration::from_secs_f64(body.or(header).unwrap_or(1.0).clamp(0.0, 60.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn retry_after_sources() {
        assert_eq!(
            retry_after(br#"{"retry_after":0.25,"global":false}"#, Some(9.0)),
            Duration::from_millis(250)
        );
        assert_eq!(retry_after(b"", Some(2.0)), Duration::from_secs(2));
        assert_eq!(retry_after(b"", None), Duration::from_secs(1));
        assert_eq!(
            retry_after(br#"{"retry_after":1e9}"#, None),
            Duration::from_secs(60)
        );
    }

    #[allow(deprecated)] // ring provider: see ARCHITECTURE.md (TLS)
    fn tls() -> rustls::ClientConfig {
        rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth()
    }

    /// Minimal HTTP/1.1 server: one canned response per connection.
    async fn serve(responses: Vec<&'static str>) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let h = tokio::spawn(async move {
            let mut seen = Vec::new();
            for r in responses {
                let (mut s, _) = l.accept().await.unwrap();
                let mut buf = vec![0; 8192];
                let n = s.read(&mut buf).await.unwrap();
                seen.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                s.write_all(r.as_bytes()).await.unwrap();
            }
            seen
        });
        (base, h)
    }

    fn json_response(status: &str, body: &str) -> &'static str {
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .leak()
    }

    #[tokio::test]
    async fn ticket_exchange_retries_429() {
        let (base, srv) = serve(vec![
            json_response(
                "429 Too Many Requests",
                r#"{"retry_after":0.05,"global":false}"#,
            ),
            json_response("200 OK", r#"{"encrypted_token":"ENC=="}"#),
        ])
        .await;
        let rest = Rest::new(&base, tls(), None).unwrap();
        assert_eq!(rest.remote_auth_login("T").await.unwrap(), "ENC==");
        let reqs = srv.await.unwrap();
        assert!(reqs[1].starts_with("POST /users/@me/remote-auth/login"));
        assert!(reqs[1].to_lowercase().contains("x-super-properties:"));
        assert!(reqs[1].ends_with(r#"{"ticket":"T"}"#));
    }

    #[tokio::test]
    async fn captcha_is_reported() {
        let (base, _srv) = serve(vec![json_response(
            "400 Bad Request",
            r#"{"captcha_key":["captcha-required"]}"#,
        )])
        .await;
        let rest = Rest::new(&base, tls(), None).unwrap();
        assert!(matches!(
            rest.remote_auth_login("T").await,
            Err(Error::Captcha)
        ));
    }

    fn json_with(headers: &str, body: &str) -> &'static str {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .leak()
    }

    #[tokio::test]
    async fn exhausted_bucket_delays_the_next_request_and_token_is_sent() {
        let limited = "X-RateLimit-Bucket: b1\r\nX-RateLimit-Remaining: 0\r\nX-RateLimit-Reset-After: 0.4\r\n";
        let (base, srv) = serve(vec![json_with(limited, "[]"), json_with("", "[]")]).await;
        let rest = Rest::new(&base, tls(), Some("tok123".into())).unwrap();
        let t0 = Instant::now();
        rest.messages(7, None, 50).await.unwrap();
        assert!(
            t0.elapsed() < Duration::from_millis(300),
            "first request must not wait"
        );
        rest.messages(7, Some(5), 50).await.unwrap();
        assert!(
            t0.elapsed() >= Duration::from_millis(350),
            "second waited for reset_after, took {:?}",
            t0.elapsed()
        );
        let reqs = srv.await.unwrap();
        assert!(reqs[0].starts_with("GET /channels/7/messages?limit=50 "));
        assert!(reqs[1].contains("before=5"));
        assert!(reqs[0].to_lowercase().contains("authorization: tok123"));
    }

    #[tokio::test]
    async fn send_message_body_has_nonce_and_reply_reference() {
        let msg = r#"{"id":"9","channel_id":"7","author":{"id":"1","username":"me"},"content":"hi","nonce":"n1"}"#;
        let (base, srv) = serve(vec![json_with("", msg)]).await;
        let rest = Rest::new(&base, tls(), Some("t".into())).unwrap();
        let m = rest.send_message(7, "hi", Some(5), "n1").await.unwrap();
        assert_eq!((m.id, m.nonce_str().as_deref()), (9, Some("n1")));
        let req = &srv.await.unwrap()[0];
        assert!(
            req.contains(r#""nonce":"n1""#) && req.contains(r#""message_id":"5""#),
            "{req}"
        );
    }
}
