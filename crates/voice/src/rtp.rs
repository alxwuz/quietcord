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
    /// RTP payload type (Opus 120, video per the negotiated codecs).
    pub payload_type: u8,
    /// Last packet of a video frame.
    pub marker: bool,
    /// Header extension elements (decrypted), without the 4-byte preamble; empty if none.
    pub extension: &'a [u8],
    /// The Opus frame or video payload (still DAVE-encrypted in an E2EE call).
    pub payload: &'a [u8],
}

/// Fields of an outgoing RTP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
    pub payload_type: u8,
    pub marker: bool,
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
        let h = Header { ssrc, sequence, timestamp, payload_type: PAYLOAD_TYPE, marker: false };
        self.seal_ext(h, &[], payload, out);
    }

    /// Like [`seal`](Self::seal) with any payload type / marker and an optional header extension.
    /// `extension` holds one-byte-header elements (RFC 8285), padded here to 32-bit words; its preamble
    /// (`BE DE` + length) is authenticated in clear, the elements are encrypted with the payload
    /// (Discord's rtpsize rule, as on receive).
    pub fn seal_ext(&mut self, h: Header, extension: &[u8], payload: &[u8], out: &mut Vec<u8>) {
        out.clear();
        let words = extension.len().div_ceil(4);
        out.reserve(HEADER + 4 + 4 * words + payload.len() + TAG + NONCE);
        out.push(if words > 0 { FIRST_BYTE | 0x10 } else { FIRST_BYTE });
        out.push(h.payload_type & 0x7F | if h.marker { 0x80 } else { 0 });
        out.extend_from_slice(&h.sequence.to_be_bytes());
        out.extend_from_slice(&h.timestamp.to_be_bytes());
        out.extend_from_slice(&h.ssrc.to_be_bytes());
        let mut clear = HEADER;
        if words > 0 {
            out.extend_from_slice(&[0xBE, 0xDE]);
            out.extend_from_slice(&(words as u16).to_be_bytes());
            clear += 4;
            out.extend_from_slice(extension);
            out.resize(clear + 4 * words, 0); // padding
        }
        out.extend_from_slice(payload);
        let counter = self.counter.to_be_bytes();
        self.counter = self.counter.wrapping_add(1);
        let (header, body) = out.split_at_mut(clear);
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
        let payload_type = packet[1] & 0x7F;
        let marker = packet[1] & 0x80 != 0;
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
            payload_type,
            marker,
            extension: &plain[..ext_body],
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

    /// Video packets: payload type, marker bit, and a header extension (preamble clear, elements
    /// encrypted) survive a round trip, and the elements are exposed on receive.
    #[test]
    fn video_packet_with_extension_and_marker() {
        let mut t = Transport::with_counter(&KEY, 1);
        let ext = [0x52, 0x00, 0x00, 0x00]; // one-byte element: id 5, len 3 (playout delay 0/0)
        let h = Header { ssrc: 9, sequence: 7, timestamp: 90_000, payload_type: 103, marker: true };
        let mut out = vec![];
        t.seal_ext(h, &ext, b"nal", &mut out);
        assert_eq!(out[0], 0x90, "extension bit");
        assert_eq!(out[1], 0x80 | 103, "marker + payload type");
        assert_eq!(&out[12..16], &[0xBE, 0xDE, 0, 1], "preamble in clear, one word");
        assert_ne!(&out[16..20], &ext, "elements encrypted");
        let p = t.open(&mut out).unwrap();
        assert_eq!((p.payload_type, p.marker, p.extension, p.payload), (103, true, &ext[..], &b"nal"[..]));
        // Audio path unchanged: no extension, no marker.
        let mut a = vec![];
        t.seal(1, 1, 1, b"op", &mut a);
        let p = t.open(&mut a).unwrap();
        assert_eq!((p.payload_type, p.marker, p.extension.len()), (PAYLOAD_TYPE, false, 0));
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
