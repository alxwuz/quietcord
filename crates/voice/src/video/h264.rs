//! H.264 over RTP (RFC 6184, packetization mode 1): what goes in and out of the RTP payload.
//!
//! The encoder and decoder speak Annex B (NAL units separated by `00 00 01` / `00 00 00 01` start codes).
//! Sending: each NAL unit becomes one RTP payload if it fits, else FU-A fragments; the frame's last packet
//! carries the RTP marker bit. Receiving: single NAL units, STAP-A aggregates and FU-A fragments are put back
//! into an Annex B frame; a sequence gap inside a frame drops it and asks for a keyframe.

/// Largest RTP payload we produce (Discord's transport adds header, tag and nonce; stays well under 1200).
pub const MAX_PAYLOAD: usize = 1100;
const FU_A: u8 = 28;
const STAP_A: u8 = 24;
const START: [u8; 4] = [0, 0, 0, 1];

/// NAL units of an Annex B frame (start codes removed).
pub fn split_annexb(frame: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![]; // (start code position, payload position)
    let mut i = 0;
    while i + 3 <= frame.len() {
        if frame[i] == 0 && frame[i + 1] == 0 && frame[i + 2] == 1 {
            let code = if i > 0 && frame[i - 1] == 0 { i - 1 } else { i };
            starts.push((code, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut out = vec![];
    for (k, &(_, from)) in starts.iter().enumerate() {
        let to = starts.get(k + 1).map_or(frame.len(), |&(code, _)| code);
        if to > from {
            out.push(&frame[from..to]);
        }
    }
    out
}

/// RTP payloads for one encoded frame, in order; the caller sets the marker bit on the last one.
pub fn packetize(frame: &[u8], max: usize) -> Vec<Vec<u8>> {
    let mut out = vec![];
    for nal in split_annexb(frame) {
        if nal.len() <= max {
            out.push(nal.to_vec());
            continue;
        }
        let (hdr, body) = (nal[0], &nal[1..]);
        let indicator = (hdr & 0xE0) | FU_A;
        let chunks: Vec<&[u8]> = body.chunks(max - 2).collect();
        for (k, chunk) in chunks.iter().enumerate() {
            let mut fu = hdr & 0x1F;
            if k == 0 {
                fu |= 0x80; // start
            }
            if k == chunks.len() - 1 {
                fu |= 0x40; // end
            }
            let mut p = Vec::with_capacity(2 + chunk.len());
            p.extend_from_slice(&[indicator, fu]);
            p.extend_from_slice(chunk);
            out.push(p);
        }
    }
    out
}

/// What [`Depacketizer::push`] produced.
#[derive(Debug, PartialEq, Eq)]
pub enum Got {
    /// Nothing complete yet.
    Pending,
    /// A whole Annex B frame.
    Frame(Vec<u8>),
    /// A frame was lost or broken: drop it and request a keyframe (PLI).
    NeedKeyframe,
}

/// Reassembles one sender's packets into frames. Packets are expected in sequence order
/// (the jitter buffer in front of it reorders).
#[derive(Default)]
pub struct Depacketizer {
    frame: Vec<u8>,
    last_seq: Option<u16>,
    broken: bool,
    in_fu: bool,
}

impl Depacketizer {
    pub fn push(&mut self, seq: u16, marker: bool, payload: &[u8]) -> Got {
        if let Some(l) = self.last_seq
            && seq != l.wrapping_add(1)
        {
            self.broken = true; // a packet is missing somewhere in this frame
            self.in_fu = false;
        }
        self.last_seq = Some(seq);
        match self.add(payload) {
            Ok(()) => {}
            Err(()) => self.broken = true,
        }
        if !marker {
            return Got::Pending;
        }
        let frame = std::mem::take(&mut self.frame);
        let broken = std::mem::replace(&mut self.broken, false) || self.in_fu;
        self.in_fu = false;
        if broken || frame.is_empty() { Got::NeedKeyframe } else { Got::Frame(frame) }
    }

    fn add(&mut self, p: &[u8]) -> Result<(), ()> {
        let (&first, rest) = p.split_first().ok_or(())?;
        match first & 0x1F {
            1..=23 => {
                self.frame.extend_from_slice(&START);
                self.frame.extend_from_slice(p);
            }
            STAP_A => {
                let mut r = rest;
                while r.len() >= 2 {
                    let n = usize::from(u16::from_be_bytes([r[0], r[1]]));
                    let nal = r.get(2..2 + n).ok_or(())?;
                    self.frame.extend_from_slice(&START);
                    self.frame.extend_from_slice(nal);
                    r = &r[2 + n..];
                }
            }
            FU_A => {
                let (&fu, data) = rest.split_first().ok_or(())?;
                let (start, end) = (fu & 0x80 != 0, fu & 0x40 != 0);
                if start {
                    self.frame.extend_from_slice(&START);
                    self.frame.push((first & 0xE0) | (fu & 0x1F));
                    self.in_fu = true;
                } else if !self.in_fu {
                    return Err(()); // middle of a fragment we never saw start
                }
                self.frame.extend_from_slice(data);
                if end {
                    self.in_fu = false;
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Vec<u8> {
        let mut f = vec![0, 0, 0, 1, 0x67, 1, 2, 3]; // SPS
        f.extend_from_slice(&[0, 0, 1, 0x68, 4]); // PPS, 3-byte start code
        f.extend_from_slice(&[0, 0, 0, 1, 0x65]); // IDR slice, large
        f.extend((0..3000u32).map(|i| (i % 251) as u8 | 1));
        f
    }

    #[test]
    fn splits_both_start_code_lengths() {
        let f = frame();
        let n = split_annexb(&f);
        assert_eq!(n.len(), 3);
        assert_eq!((n[0], n[1]), (&[0x67u8, 1, 2, 3][..], &[0x68u8, 4][..]));
        assert_eq!(n[2].len(), 3001);
    }

    #[test]
    fn round_trip_with_fragmentation() {
        let f = frame();
        let pkts = packetize(&f, MAX_PAYLOAD);
        assert_eq!(pkts.len(), 2 + 3, "SPS, PPS, then the IDR in three FU-A fragments");
        assert!(pkts.iter().all(|p| p.len() <= MAX_PAYLOAD));
        assert_eq!(pkts[2][0] & 0x1F, FU_A);
        assert_eq!((pkts[2][1] & 0xC0, pkts[4][1] & 0xC0), (0x80, 0x40), "start and end bits");
        let mut d = Depacketizer::default();
        let last = pkts.len() - 1;
        let mut got = Got::Pending;
        for (i, p) in pkts.iter().enumerate() {
            got = d.push(1000 + i as u16, i == last, p);
        }
        // Normalised to 4-byte start codes.
        let mut want = vec![];
        for nal in split_annexb(&f) {
            want.extend_from_slice(&START);
            want.extend_from_slice(nal);
        }
        assert_eq!(got, Got::Frame(want));
    }

    #[test]
    fn loss_inside_a_frame_asks_for_a_keyframe_then_recovers() {
        let f = frame();
        let pkts = packetize(&f, MAX_PAYLOAD);
        let mut d = Depacketizer::default();
        d.push(1, false, &pkts[0]);
        d.push(2, false, &pkts[1]);
        // seq 3 (first FU-A) lost
        d.push(4, false, &pkts[3]);
        assert_eq!(d.push(5, true, &pkts[4]), Got::NeedKeyframe);
        // The next frame arrives whole.
        let small = [0, 0, 0, 1, 0x41, 9, 9];
        assert!(matches!(d.push(6, true, &packetize(&small, MAX_PAYLOAD)[0]), Got::Frame(_)));
    }

    #[test]
    fn stap_a_is_unpacked_and_sequence_wraps() {
        let mut d = Depacketizer::default();
        d.push(65_535, false, &[0x41, 1]);
        let stap = [STAP_A, 0, 2, 0x67, 7, 0, 1, 0x68];
        assert_eq!(d.push(0, true, &stap), Got::Frame(vec![0, 0, 0, 1, 0x41, 1, 0, 0, 0, 1, 0x67, 7, 0, 0, 0, 1, 0x68]));
        assert_eq!(d.push(1, true, &[]), Got::NeedKeyframe, "empty payload");
    }
}
