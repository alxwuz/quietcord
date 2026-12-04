//! Discord REST (API v9).
//!
//! Milestone 1 makes one call (QR ticket exchange), so rate limiting is limited
//! to honouring 429 `retry_after`. Per-route buckets + global limit land with
//! messaging (milestone 3), when the client starts making repeated calls.

use std::any::Any;
use std::time::Duration;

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

pub struct Rest {
    http: reqwest::Client,
    base: String,
}

impl Rest {
    /// `tls` is a `rustls::ClientConfig`, shared with the gateway.
    pub fn new(base: &str, tls: impl Any) -> Result<Self, Error> {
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
        Ok(Self {
            http,
            base: base.trim_end_matches('/').to_owned(),
        })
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
                None,
                Some(json!({ "ticket": ticket })),
            )
            .await?;
        let r: R = serde_json::from_slice(&body)
            .map_err(|_| Error::Status(200, String::from_utf8_lossy(&body).into()))?;
        Ok(r.encrypted_token)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Result<Vec<u8>, Error> {
        let mut tries = 0;
        loop {
            let mut rb = self
                .http
                .request(method.clone(), format!("{}{path}", self.base));
            if let Some(t) = token {
                rb = rb.header(header::AUTHORIZATION, t);
            }
            if let Some(b) = &body {
                rb = rb.json(b);
            }
            let res = rb.send().await?;
            let status = res.status();
            let retry_header = res
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<f64>().ok());
            let bytes = res.bytes().await?.to_vec();
            if status == StatusCode::TOO_MANY_REQUESTS && tries < MAX_429_RETRIES {
                tries += 1;
                tokio::time::sleep(retry_after(&bytes, retry_header)).await;
                continue;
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
        let rest = Rest::new(&base, tls()).unwrap();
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
        let rest = Rest::new(&base, tls()).unwrap();
        assert!(matches!(
            rest.remote_auth_login("T").await,
            Err(Error::Captcha)
        ));
    }
}
