//! Discord voice (milestone 5): voice gateway v8, UDP transport, DAVE end-to-end encryption, audio.
//! See ARCHITECTURE.md, "Voice and DAVE", for the protocol notes and choices.
//!
//! Layers, bottom up:
//! * [`rtp`]: RTP framing and the transport AEAD (`aead_aes256_gcm_rtpsize`).
//! * [`ipdisc`]: UDP IP discovery.

pub mod ipdisc;
pub mod rtp;
