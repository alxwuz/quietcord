//! RTP packets and Discord's transport encryption, mode `aead_aes256_gcm_rtpsize`.
//!
//! Wire layout (Discord docs + songbird's implementation, see ARCHITECTURE.md):
//!
//! ```text
//! [RTP header: 12 B + 4 B per CSRC (+ 4 B extension preamble if X)]  authenticated, clear
//! [extension body (if X)][Opus payload]                              encrypted
//! [16 B GCM tag][4 B counter, big-endian]
//! ```
//!
//! The AES-GCM nonce is the 4 counter bytes followed by 8 zero bytes. The counter starts at a random
//! value per connection and increments per packet. Encryption is `ring`'s AES-256-GCM, already
//! compiled for TLS.

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

/// Fixed RTP header size.
pub const HEADER: usize = 12;
/// GCM tag.
pub const TAG: usize = 16;
/// Wire nonce (the counter).
pub const NONCE: usize = 4;
/// Version 2, no padding, no extension, no CSRC.
const FIRST_BYTE: u8 = 0x80;
/// Discord's dynamic payload type for Opus.
pub const PAYLOAD_TYPE: u8 = 0x78;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Too short, wrong RTP version, or RTCP (not audio).
    NotAudio,
    /// The tag did not verify (wrong key, tampered or truncated packet).
    Decrypt,
}

/// One received audio packet after decryption.
#[derive(Debug, PartialEq, Eq)]
pub struct Packet<'a> {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
    /// The Opus frame (still DAVE-encrypted in an E2EE call).
    pub payload: &'a [u8],
}

/// Transport crypto for one voice session (`secret_key` from Session Description).
pub struct Transport {
    key: LessSafeKey,
    counter: u32,
}

impl Transport {
    pub fn new(secret_key: &[u8; 32]) -> Self {
        Self::with_counter(secret_key, fastrand::u32(..))
    }

    fn with_counter(secret_key: &[u8; 32], counter: u32) -> Self {
        let key = UnboundKey::new(&AES_256_GCM, secret_key).expect("32-byte AES-256 key");
        Self {
            key: LessSafeKey::new(key),
            counter,
        }
    }

    /// Build one encrypted packet into `out` (cleared first): header, sealed payload, tag, counter.
    pub fn seal(
        &mut self,
        ssrc: u32,
        sequence: u16,
        timestamp: u32,
        payload: &[u8],
        out: &mut Vec<u8>,
    ) {
        out.clear();
        out.reserve(HEADER + payload.len() + TAG + NONCE);
        out.push(FIRST_BYTE);
        out.push(PAYLOAD_TYPE);
        out.extend_from_slice(&sequence.to_be_bytes());
        out.extend_from_slice(&timestamp.to_be_bytes());
        out.extend_from_slice(&ssrc.to_be_bytes());
        out.extend_from_slice(payload);
        let counter = self.counter.to_be_bytes();
        self.counter = self.counter.wrapping_add(1);
        let (header, body) = out.split_at_mut(HEADER);
        let tag = self
            .key
            .seal_in_place_separate_tag(nonce(counter), Aad::from(&*header), body)
            .expect("AES-GCM seal cannot fail for packet-sized input");
        out.extend_from_slice(tag.as_ref());
        out.extend_from_slice(&counter);
    }

    /// Decrypt a received datagram in place and return its audio payload.
    pub fn open<'a>(&self, packet: &'a mut [u8]) -> Result<Packet<'a>, Error> {
        if packet.len() < HEADER + TAG + NONCE || packet[0] >> 6 != 2 {
            return Err(Error::NotAudio);
        }
        // RTCP shares the socket; its packet types 200-204 sit where RTP has marker + payload type.
        if (200..=204).contains(&packet[1]) {
            return Err(Error::NotAudio);
        }
        let padded = packet[0] & 0x20 != 0;
        let has_ext = packet[0] & 0x10 != 0;
        let csrcs = usize::from(packet[0] & 0x0f);
        let header_len = HEADER + 4 * csrcs;
        // The extension preamble (profile + length in 32-bit words) is authenticated but clear;
        // its body is encrypted together with the audio.
        let (aad_len, ext_body) = if has_ext {
            let p = header_len;
            if packet.len() < p + 4 + TAG + NONCE {
                return Err(Error::NotAudio);
            }
            let words = u16::from_be_bytes([packet[p + 2], packet[p + 3]]);
            (p + 4, 4 * usize::from(words))
        } else {
            (header_len, 0)
        };
        if packet.len() < aad_len + TAG + NONCE {
            return Err(Error::NotAudio);
        }
        let ssrc = u32::from_be_bytes(packet[8..12].try_into().unwrap());
        let sequence = u16::from_be_bytes([packet[2], packet[3]]);
        let timestamp = u32::from_be_bytes(packet[4..8].try_into().unwrap());
        let len = packet.len();
        let counter: [u8; 4] = packet[len - NONCE..].try_into().unwrap();
        let (aad, rest) = packet.split_at_mut(aad_len);
        let sealed = &mut rest[..len - aad_len - NONCE]; // ciphertext + tag
        let plain = self
            .key
            .open_in_place(nonce(counter), Aad::from(&*aad), sealed)
            .map_err(|_| Error::Decrypt)?;
        // Strip the extension body, then RTP padding (its last byte counts the padding bytes).
        let mut end = plain.len();
        if padded {
            let pad = usize::from(*plain.last().ok_or(Error::NotAudio)?);
            end = end.checked_sub(pad).ok_or(Error::NotAudio)?;
        }
        if ext_body > end {
            return Err(Error::NotAudio);
        }
        let plain: &'a [u8] = plain;
        Ok(Packet {
            ssrc,
            sequence,
            timestamp,
            payload: &plain[ext_body..end],
        })
    }
}

fn nonce(counter: [u8; 4]) -> Nonce {
    let mut n = [0u8; 12];
    n[..4].copy_from_slice(&counter);
    Nonce::assume_unique_for_key(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    #[test]
    fn seal_layout_and_round_trip() {
        let mut t = Transport::with_counter(&KEY, 0xFFFF_FFFF);
        let mut out = vec![];
        t.seal(0x0102_0304, 9, 48_000, b"opus!", &mut out);
        assert_eq!(out.len(), HEADER + 5 + TAG + NONCE);
        assert_eq!(&out[..HEADER], &[0x80, 0x78, 0, 9, 0, 0, 0xBB, 0x80, 1, 2, 3, 4]);
        assert_ne!(&out[HEADER..HEADER + 5], b"opus!", "payload is encrypted");
        assert_eq!(&out[out.len() - NONCE..], &[0xFF; 4], "counter appended big-endian");
        let p = t.open(&mut out).unwrap();
        assert_eq!(
            (p.ssrc, p.sequence, p.timestamp, p.payload),
            (0x0102_0304, 9, 48_000, &b"opus!"[..])
        );
        // The counter wraps and moves on per packet.
        let mut next = vec![];
        t.seal(1, 10, 0, b"x", &mut next);
        assert_eq!(&next[next.len() - NONCE..], &[0, 0, 0, 0]);
    }

    #[test]
    fn tampering_and_wrong_key_fail() {
        let mut t = Transport::with_counter(&KEY, 5);
        let mut out = vec![];
        t.seal(1, 1, 1, b"hello", &mut out);
        let mut bad = out.clone();
        bad[2] ^= 1; // header is authenticated
        assert_eq!(t.open(&mut bad), Err(Error::Decrypt));
        let other = Transport::with_counter(&[8; 32], 5);
        assert_eq!(other.open(&mut out.clone()), Err(Error::Decrypt));
    }

    /// What Discord sends: CSRCs, a one-byte-header extension (preamble clear, body encrypted), padding.
    #[test]
    fn opens_packets_with_csrc_extension_and_padding() {
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &KEY).unwrap());
        let mut pkt = vec![0x80 | 0x20 | 0x10 | 1, 0x78, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3];
        pkt.extend_from_slice(&[9, 9, 9, 9]); // one CSRC
        pkt.extend_from_slice(&[0xBE, 0xDE, 0, 1]); // extension preamble: 1 word
        let aad_len = pkt.len();
        let mut body = vec![0x10, 0x55, 0, 0]; // extension body (audio level), 4 bytes
        body.extend_from_slice(b"frame");
        body.extend_from_slice(&[0, 0, 3]); // 3 bytes of RTP padding, last byte = count
        let counter = 42u32.to_be_bytes();
        let tag = key
            .seal_in_place_separate_tag(nonce(counter), Aad::from(&pkt[..aad_len]), &mut body)
            .unwrap();
        pkt.extend_from_slice(&body);
        pkt.extend_from_slice(tag.as_ref());
        pkt.extend_from_slice(&counter);

        let t = Transport::with_counter(&KEY, 0);
        let p = t.open(&mut pkt).unwrap();
        assert_eq!((p.ssrc, p.payload), (3, &b"frame"[..]));
    }

    #[test]
    fn rejects_rtcp_and_runts() {
        let t = Transport::with_counter(&KEY, 0);
        let mut rtcp = vec![0x80, 200, 0, 6];
        rtcp.resize(40, 0);
        assert_eq!(t.open(&mut rtcp), Err(Error::NotAudio));
        assert_eq!(t.open(&mut [0x80, 0x78, 0]), Err(Error::NotAudio));
        assert_eq!(t.open(&mut [0u8; 40]), Err(Error::NotAudio), "RTP version 0");
    }
}
