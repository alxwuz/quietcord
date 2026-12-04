//! QR login against a local fake remote-auth server.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use gateway::remote_auth::{self, Error, Step, encrypt_for};
use rsa::sha2::{Digest, Sha256};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn full_qr_login() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());

    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        let send = |v: Value| Message::Text(v.to_string().into());
        let recv = async move |ws: &mut tokio_tungstenite::WebSocketStream<_>| -> Value {
            loop {
                if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    if v["op"] != "heartbeat" {
                        return v;
                    }
                }
            }
        };
        ws.send(send(
            json!({"op":"hello","heartbeat_interval":41250,"timeout_ms":120000}),
        ))
        .await
        .unwrap();
        let init = recv(&mut ws).await;
        let spki = init["encoded_public_key"].as_str().unwrap().to_owned();
        let enc = |d: &[u8]| STANDARD.encode(encrypt_for(&spki, d));

        ws.send(send(
            json!({"op":"nonce_proof","encrypted_nonce": enc(b"n0nce")}),
        ))
        .await
        .unwrap();
        let proof = recv(&mut ws).await;
        assert_eq!(
            proof["proof"],
            URL_SAFE_NO_PAD.encode(Sha256::digest(b"n0nce"))
        );

        ws.send(send(json!({"op":"pending_remote_init","fingerprint":"FP"})))
            .await
            .unwrap();
        ws.send(send(
            json!({"op":"pending_ticket","encrypted_user_payload": enc(b"42:0:hash:alice")}),
        ))
        .await
        .unwrap();
        ws.send(send(json!({"op":"pending_login","ticket":"TICKET"})))
            .await
            .unwrap();
        enc(b"the.token") // what REST would return as encrypted_token
    });

    let mut steps = Vec::new();
    let ticket = remote_auth::run(&url, None, |s| steps.push(s))
        .await
        .unwrap();
    let encrypted_token = server.await.unwrap();

    assert!(matches!(&steps[0], Step::Qr(u) if u == "https://discord.com/ra/FP"));
    assert!(
        matches!(&steps[1], Step::Scanned { user_id, username } if user_id == "42" && username == "alice")
    );
    assert_eq!(ticket.ticket, "TICKET");
    assert_eq!(ticket.decrypt_token(&encrypted_token).unwrap(), "the.token");
}

#[tokio::test]
async fn cancel_from_phone() {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(s).await.unwrap();
        ws.send(Message::Text(r#"{"op":"cancel"}"#.into()))
            .await
            .unwrap();
        let _ = ws.next().await;
    });
    assert!(matches!(
        remote_auth::run(&url, None, |_| {}).await,
        Err(Error::Cancelled)
    ));
}
