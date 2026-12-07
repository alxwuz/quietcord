//! Discord voice (milestone 5): voice gateway v8, UDP transport, DAVE end-to-end encryption, audio.
//! See ARCHITECTURE.md, "Voice and DAVE", for the protocol notes and choices.
//!
//! Layers, bottom up:
//! * [`rtp`]: RTP framing and the transport AEAD (`aead_aes256_gcm_rtpsize`).
//! * [`ipdisc`]: UDP IP discovery.
//! * [`proto`]: voice gateway v8 messages, JSON and binary (DAVE).
//! * [`conn`]: the voice gateway connection task (heartbeat, resume, close codes).
//! * [`dave`]: DAVE end-to-end encryption state for a call (on `davey`).
//! * [`call`]: one call: gateway + UDP media + transport crypto + DAVE; Opus frames in and out.

pub use tokio_tungstenite::Connector;

pub mod audio;
pub mod call;
pub mod conn;
pub mod dave;
pub mod ipdisc;
pub mod proto;
pub mod rtp;
pub mod video;
