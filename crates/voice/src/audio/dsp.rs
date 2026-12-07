//! Platform-independent audio processing: what the capture thread does with microphone samples
//! (voice detection + Opus encoding into 20 ms frames) and what the render thread does with
//! received frames (per-speaker jitter buffer, Opus decoding with loss concealment, mixing).
//!
//! PCM everywhere is interleaved stereo `f32` at 48 kHz, the format the WASAPI streams are opened in.

use std::collections::{HashMap, VecDeque};

use rusty_opus::{Application, OpusDecoder, OpusEncoder};

use crate::call::Cmd;

pub const RATE: i32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples per channel in one 20 ms frame.
pub const FRAME: usize = 960;
/// Interleaved samples in one frame.
pub const FRAME_LEN: usize = FRAME * CHANNELS;

/// Energy-based voice detection with a hangover, so word endings and short pauses are not cut.
pub struct Vad {
    /// RMS above which a frame counts as voice (0.005 ≈ -46 dBFS).
    pub threshold: f32,
    /// Frames kept "talking" after the last voiced one (15 × 20 ms = 300 ms).
    pub hangover: u32,
    left: u32,
}

impl Default for Vad {
    fn default() -> Self {
        Self { threshold: 0.005, hangover: 15, left: 0 }
    }
}

impl Vad {
    pub fn talking(&mut self, frame: &[f32]) -> bool {
        let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32).sqrt();
        if rms >= self.threshold {
            self.left = self.hangover;
            true
        } else if self.left > 0 {
            self.left -= 1;
            true
        } else {
            false
        }
    }
}

/// Turns microphone samples into call commands: Opus frames while talking, `StopTalking` once
/// when speech ends. Silence sends nothing at all (no packets, no wake-ups on the network side).
pub struct Sender {
    enc: OpusEncoder,
    vad: Vad,
    acc: Vec<f32>,
    talking: bool,
    packet: Vec<u8>,
}

impl Sender {
    pub fn new() -> Self {
        let mut enc = OpusEncoder::new(RATE, CHANNELS, Application::Voip).expect("valid Opus config");
        enc.bitrate_bps = 64_000;
        enc.use_inband_fec = true;
        enc.packet_loss_perc = 5;
        Self { enc, vad: Vad::default(), acc: Vec::with_capacity(FRAME_LEN * 2), talking: false, packet: vec![0; 1500] }
    }

    /// Feed captured samples (any amount); `emit` gets every resulting command.
    pub fn push(&mut self, samples: &[f32], muted: bool, mut emit: impl FnMut(Cmd)) {
        self.acc.extend_from_slice(samples);
        let mut start = 0;
        while self.acc.len() - start >= FRAME_LEN {
            let frame = &self.acc[start..start + FRAME_LEN];
            start += FRAME_LEN;
            let voiced = !muted && self.vad.talking(frame);
            if voiced {
                if let Ok(n) = self.enc.encode(frame, FRAME, &mut self.packet) {
                    emit(Cmd::Opus(self.packet[..n].to_vec()));
                }
                self.talking = true;
            } else if self.talking {
                self.talking = false;
                emit(Cmd::StopTalking);
            }
        }
        self.acc.drain(..start);
    }
}

impl Default for Sender {
    fn default() -> Self {
        Self::new()
    }
}

/// Frames buffered before a speaker starts playing (absorbs network jitter: 2 × 20 ms).
const PREBUFFER: usize = 2;
/// At most this many frames wait per speaker; older ones are dropped (caps latency at ~200 ms).
const MAX_QUEUE: usize = 10;
/// Concealed (invented) frames after a speaker's packets stop, before going quiet.
const MAX_PLC: u32 = 3;
/// A speaker with no packets for this many 20 ms frames is dropped (decoder freed): 5 s.
const IDLE_FRAMES: u32 = 250;

struct Stream {
    dec: OpusDecoder,
    /// (sequence, Opus frame), in sequence order.
    queue: VecDeque<(u16, Vec<u8>)>,
    pcm: VecDeque<f32>,
    playing: bool,
    last: Option<u16>,
    concealed: u32,
    idle: u32,
}

/// `a` comes before `b` in RTP sequence order (wrapping).
fn before(a: u16, b: u16) -> bool {
    a != b && b.wrapping_sub(a) < 0x8000
}

/// Received audio for every speaker, mixed into the render buffer.
#[derive(Default)]
pub struct Mixer {
    streams: HashMap<u64, Stream>,
    frame: Vec<f32>,
}

impl Mixer {
    pub fn push(&mut self, user: u64, seq: u16, opus: Vec<u8>) {
        let s = self.streams.entry(user).or_insert_with(|| Stream {
            dec: OpusDecoder::new(RATE, CHANNELS).expect("valid Opus config"),
            queue: VecDeque::new(),
            pcm: VecDeque::new(),
            playing: false,
            last: None,
            concealed: 0,
            idle: 0,
        });
        s.idle = 0;
        if s.last.is_some_and(|l| !before(l, seq)) {
            return; // late or duplicate: already played past it
        }
        let at = s.queue.iter().position(|(q, _)| before(seq, *q)).unwrap_or(s.queue.len());
        if s.queue.get(at.wrapping_sub(1)).is_some_and(|(q, _)| *q == seq) {
            return; // duplicate
        }
        s.queue.insert(at, (seq, opus));
        while s.queue.len() > MAX_QUEUE {
            s.queue.pop_front();
        }
    }

    /// True while anyone is (or was just) audible; the render thread can idle otherwise.
    pub fn active(&self) -> bool {
        self.streams.values().any(|s| s.playing || !s.queue.is_empty())
    }

    /// Mix everyone into `out` (interleaved stereo), overwriting it. `deafened` = silence (still drains).
    pub fn fill(&mut self, out: &mut [f32], deafened: bool) {
        out.fill(0.0);
        self.frame.resize(FRAME_LEN, 0.0);
        self.streams.retain(|_, s| s.idle < IDLE_FRAMES);
        for s in self.streams.values_mut() {
            while s.pcm.len() < out.len() {
                if !s.playing {
                    if s.queue.len() < PREBUFFER {
                        break;
                    }
                    s.playing = true;
                }
                let got = match s.queue.pop_front() {
                    Some((seq, opus)) => {
                        s.last = Some(seq);
                        s.concealed = 0;
                        s.dec.decode(&opus, FRAME, &mut self.frame)
                    }
                    None if s.concealed < MAX_PLC => {
                        s.concealed += 1;
                        s.idle += 1;
                        s.dec.decode(&[], FRAME, &mut self.frame) // loss concealment
                    }
                    None => {
                        s.playing = false;
                        s.idle += 1;
                        break;
                    }
                };
                match got {
                    Ok(n) => s.pcm.extend(&self.frame[..n * CHANNELS]),
                    Err(_) => s.pcm.extend(std::iter::repeat_n(0.0, FRAME_LEN)),
                }
            }
            let n = s.pcm.len().min(out.len());
            for (o, x) in out.iter_mut().zip(s.pcm.drain(..n)) {
                *o += x;
            }
        }
        if deafened {
            out.fill(0.0);
        }
        for o in out.iter_mut() {
            *o = o.clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(frames: usize, amp: f32, phase0: usize) -> Vec<f32> {
        (0..frames * FRAME)
            .flat_map(|i| {
                let v = amp * (((phase0 + i) as f32) * 440.0 * std::f32::consts::TAU / RATE as f32).sin();
                [v, v]
            })
            .collect()
    }

    #[test]
    fn vad_hangover() {
        let mut v = Vad { threshold: 0.01, hangover: 2, left: 0 };
        let loud = vec![0.1; FRAME_LEN];
        let quiet = vec![0.0; FRAME_LEN];
        assert!(!v.talking(&quiet));
        assert!(v.talking(&loud));
        assert!(v.talking(&quiet) && v.talking(&quiet), "two frames of hangover");
        assert!(!v.talking(&quiet));
    }

    #[test]
    fn sender_frames_speech_and_stops_once() {
        let mut s = Sender::new();
        let mut cmds = vec![];
        // 50 ms of speech in odd-sized chunks: two whole frames, the rest waits.
        let speech = tone(2, 0.3, 0);
        s.push(&speech[..1000], false, |c| cmds.push(c));
        s.push(&speech[1000..], false, |c| cmds.push(c));
        s.push(&tone(1, 0.3, 1920)[..FRAME_LEN / 2], false, |c| cmds.push(c));
        assert_eq!(cmds.len(), 2);
        assert!(cmds.iter().all(|c| matches!(c, Cmd::Opus(p) if !p.is_empty() && p.len() < 400)));
        // Silence: hangover frames still sent, then exactly one StopTalking, then nothing.
        cmds.clear();
        s.push(&vec![0.0; FRAME_LEN * 30], false, |c| cmds.push(c));
        let stops = cmds.iter().filter(|c| **c == Cmd::StopTalking).count();
        assert_eq!(stops, 1);
        assert_eq!(cmds.last(), Some(&Cmd::StopTalking));
        cmds.clear();
        s.push(&vec![0.0; FRAME_LEN * 10], false, |c| cmds.push(c));
        assert!(cmds.is_empty(), "silence sends nothing");
        // Muted: speech is not sent.
        s.push(&tone(3, 0.3, 0), true, |c| cmds.push(c));
        assert!(cmds.is_empty());
    }

    #[test]
    fn mixer_prebuffers_reorders_conceals_and_mixes() {
        let mut enc = OpusEncoder::new(RATE, CHANNELS, Application::Voip).unwrap();
        let mut pkt = vec![0u8; 1500];
        let mut frames = vec![];
        for i in 0..6 {
            let n = enc.encode(&tone(1, 0.4, i * FRAME), FRAME, &mut pkt).unwrap();
            frames.push(pkt[..n].to_vec());
        }
        let mut m = Mixer::default();
        let mut out = vec![0.0f32; FRAME_LEN];
        // One frame is not enough to start (prebuffer of two).
        m.push(7, 100, frames[0].clone());
        m.fill(&mut out, false);
        assert!(out.iter().all(|&x| x == 0.0));
        // Out of order arrival is put back in order; a duplicate is ignored.
        m.push(7, 102, frames[2].clone());
        m.push(7, 101, frames[1].clone());
        m.push(7, 101, frames[1].clone());
        assert_eq!(m.streams[&7].queue.iter().map(|(s, _)| *s).collect::<Vec<_>>(), [100, 101, 102]);
        let mut energy = 0.0;
        for _ in 0..3 {
            m.fill(&mut out, false);
            energy += out.iter().map(|x| x * x).sum::<f32>();
        }
        assert!(energy > 1.0, "audible after prebuffering");
        // A packet older than what was played is dropped.
        m.push(7, 101, frames[1].clone());
        assert!(m.streams[&7].queue.is_empty());
        // Packets stop: a few concealed frames, then the stream goes quiet.
        for _ in 0..(MAX_PLC as usize + 2) {
            m.fill(&mut out, false);
        }
        assert!(!m.active());
        // Deafened: silence even with audio queued.
        m.push(7, 103, frames[3].clone());
        m.push(7, 104, frames[4].clone());
        m.fill(&mut out, true);
        assert!(out.iter().all(|&x| x == 0.0));
        // Two speakers sum (clamped).
        let mut two = Mixer::default();
        for (u, s) in [(1u64, 0u16), (1, 1), (2, 0), (2, 1)] {
            two.push(u, s, frames[s as usize].clone());
        }
        two.fill(&mut out, false);
        assert!(out.iter().all(|x| (-1.0..=1.0).contains(x)));
    }

    #[test]
    fn sequence_order_wraps() {
        assert!(before(65_535, 0));
        assert!(before(1, 2));
        assert!(!before(2, 1));
        assert!(!before(5, 5));
    }
}
