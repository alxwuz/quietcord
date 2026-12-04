//! QR-code login ("remote auth", v2), the flow the official desktop client uses.
//! No password, MFA prompt or captcha: the phone app approves the login.
//!
//! 1. Generate an RSA-2048 key; send the public key (`init`).
//! 2. Server sends a nonce encrypted to our key; reply with SHA-256(nonce) (`nonce_proof`).
//! 3. Server sends a fingerprint; the QR code is `https://discord.com/ra/<fingerprint>`.
//! 4. Phone scans: `pending_ticket` carries the encrypted user preview.
//! 5. Phone approves: `pending_login` carries a ticket. The app exchanges it over
//!    REST (`POST /users/@me/remote-auth/login`) for an encrypted token, which
//!    [`Ticket::decrypt_token`] opens.
//!
//! Protocol details come from community reverse-engineering, not an official spec.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use rsa::pkcs8::EncodePublicKey;
use rsa::sha2::{Digest, Sha256};
use rsa::{PrivateKey, PublicKey};
use serde::Deserialize;
use tokio::time::{Instant, sleep_until};
use tokio_tungstenite::Connector;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};

pub const REMOTE_AUTH_URL: &str = "wss://remote-auth-gateway.discord.gg/?v=2";

#[derive(Debug)]
pub enum Step {
    /// Show this URL as a QR code.
    Qr(String),
    /// Scanned; waiting for the user to approve on the phone.
    Scanned { user_id: String, username: String },
}

#[derive(Debug)]
pub enum Error {
    Connect(String),
    Closed,
    Cancelled,
    Crypto,
    Protocol,
}

/// Approved login: exchange `ticket` via REST, then decrypt the result here.
pub struct Ticket {
    pub ticket: String,
    key: PrivateKey,
}

impl Ticket {
    pub fn decrypt_token(&self, encrypted_b64: &str) -> Result<String, Error> {
        String::from_utf8(decrypt(&self.key, encrypted_b64)?).map_err(|_| Error::Crypto)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Server {
    Hello {
        heartbeat_interval: u64,
    },
    NonceProof {
        encrypted_nonce: String,
    },
    PendingRemoteInit {
        fingerprint: String,
    },
    PendingTicket {
        encrypted_user_payload: String,
    },
    PendingLogin {
        ticket: String,
    },
    Cancel,
    #[serde(other)]
    Other,
}

pub async fn run(
    url: &str,
    connector: Option<Connector>,
    mut on_step: impl FnMut(Step),
) -> Result<Ticket, Error> {
    // ~100 ms in release; the socket is not open yet, so blocking here starves nothing.
    let key = PrivateKey::new(&mut getrandom::SysRng, 2048).map_err(|_| Error::Crypto)?;
    let spki = key
        .to_public_key()
        .to_public_key_der()
        .map_err(|_| Error::Crypto)?;

    let mut req = url
        .into_client_request()
        .map_err(|e| Error::Connect(e.to_string()))?;
    // The server answers 403 without the web origin and a User-Agent.
    req.headers_mut()
        .insert("Origin", HeaderValue::from_static("https://discord.com"));
    if let Ok(ua) = HeaderValue::from_str(&model::props::user_agent()) {
        req.headers_mut().insert("User-Agent", ua);
    }
    let (ws, _) = tokio_tungstenite::connect_async_tls_with_config(req, None, true, connector)
        .await
        .map_err(|e| Error::Connect(e.to_string()))?;
    let (mut tx, mut rx) = ws.split();

    let hb = sleep_until(Instant::now() + Duration::from_secs(3600));
    tokio::pin!(hb);
    let mut interval = Duration::from_secs(3600);

    loop {
        tokio::select! {
            msg = rx.next() => {
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return Err(Error::Closed),
                    Some(Ok(_)) => continue,
                };
                let Ok(m) = serde_json::from_str::<Server>(&text) else { continue };
                let reply = match m {
                    Server::Hello { heartbeat_interval } => {
                        interval = Duration::from_millis(heartbeat_interval);
                        hb.as_mut().reset(Instant::now() + interval);
                        Some(serde_json::json!({ "op": "init", "encoded_public_key": STANDARD.encode(spki.as_bytes()) }))
                    }
                    Server::NonceProof { encrypted_nonce } => {
                        Some(serde_json::json!({ "op": "nonce_proof", "proof": nonce_proof(&key, &encrypted_nonce)? }))
                    }
                    Server::PendingRemoteInit { fingerprint } => {
                        on_step(Step::Qr(format!("https://discord.com/ra/{fingerprint}")));
                        None
                    }
                    Server::PendingTicket { encrypted_user_payload } => {
                        let raw = String::from_utf8(decrypt(&key, &encrypted_user_payload)?).map_err(|_| Error::Crypto)?;
                        let (user_id, username) = parse_user(&raw).ok_or(Error::Protocol)?;
                        on_step(Step::Scanned { user_id, username });
                        None
                    }
                    Server::PendingLogin { ticket } => return Ok(Ticket { ticket, key }),
                    Server::Cancel => return Err(Error::Cancelled),
                    Server::Other => None,
                };
                if let Some(r) = reply {
                    tx.send(Message::Text(r.to_string().into())).await.map_err(|_| Error::Closed)?;
                }
            }
            _ = &mut hb => {
                tx.send(Message::Text(r#"{"op":"heartbeat"}"#.into())).await.map_err(|_| Error::Closed)?;
                hb.as_mut().reset(Instant::now() + interval);
            }
        }
    }
}

fn decrypt(key: &PrivateKey, b64: &str) -> Result<Vec<u8>, Error> {
    let ct = STANDARD.decode(b64).map_err(|_| Error::Crypto)?;
    key.oaep_decrypt::<Sha256>(&ct).map_err(|_| Error::Crypto)
}

fn nonce_proof(key: &PrivateKey, encrypted_nonce: &str) -> Result<String, Error> {
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(decrypt(key, encrypted_nonce)?)))
}

/// `"<id>:<discriminator>:<avatar hash>:<username>"`; username may contain ':'.
fn parse_user(raw: &str) -> Option<(String, String)> {
    let mut it = raw.splitn(4, ':');
    let id = it.next()?;
    let (_discrim, _avatar) = (it.next()?, it.next()?);
    Some((id.to_owned(), it.next()?.to_owned()))
}

/// Encrypt to a public key the way the server does. Used by tests and the fake server.
#[doc(hidden)]
pub fn encrypt_for(spki_b64: &str, data: &[u8]) -> Vec<u8> {
    use rsa::pkcs8::DecodePublicKey;
    let der = STANDARD.decode(spki_b64).unwrap();
    let pk = PublicKey::from_public_key_der(&der).unwrap();
    pk.oaep_encrypt::<Sha256>(data).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_and_user_payload() {
        let key = PrivateKey::new(&mut getrandom::SysRng, 2048).unwrap();
        let spki = STANDARD.encode(key.to_public_key().to_public_key_der().unwrap().as_bytes());

        let nonce = b"some-random-nonce";
        let enc = STANDARD.encode(encrypt_for(&spki, nonce));
        assert_eq!(
            nonce_proof(&key, &enc).unwrap(),
            URL_SAFE_NO_PAD.encode(Sha256::digest(nonce))
        );

        let enc = STANDARD.encode(encrypt_for(&spki, b"123:0:abc:we:ird"));
        let raw = String::from_utf8(decrypt(&key, &enc).unwrap()).unwrap();
        assert_eq!(parse_user(&raw), Some(("123".into(), "we:ird".into())));
        assert!(nonce_proof(&key, "not base64!").is_err());
    }
}
