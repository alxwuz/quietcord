//! `compress=zlib-stream` transport: one zlib context for the whole connection;
//! each gateway message ends with a sync flush (`00 00 FF FF`) and may span
//! several WebSocket frames.
//!
//! zlib over zstd: miniz_oxide is pure Rust and tiny; zstd needs the C library
//! (~1 MB). Idle gateway traffic is a heartbeat every ~41 s, so the faster
//! zstd decode would not show up in idle CPU.

use flate2::{Decompress, FlushDecompress};

const SUFFIX: [u8; 4] = [0, 0, 0xff, 0xff];
/// READY for a large account can be several MB; keep that much only briefly.
const KEEP: usize = 64 * 1024;
/// Refuse anything absurd rather than grow without bound.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;

pub struct Inflater {
    z: Decompress,
    input: Vec<u8>,
    out: Vec<u8>,
}

#[derive(Debug)]
pub struct InflateError;

impl Inflater {
    pub fn new() -> Self {
        Self {
            z: Decompress::new(true),
            input: Vec::new(),
            out: Vec::new(),
        }
    }

    /// Feed one binary frame. Returns the decompressed message once complete.
    pub fn push(&mut self, frame: &[u8]) -> Result<Option<&[u8]>, InflateError> {
        // Release a big buffer left by the previous message (e.g. READY).
        if self.out.capacity() > KEEP {
            self.out = Vec::with_capacity(KEEP);
        }
        if self.input.capacity() > KEEP && self.input.is_empty() {
            self.input = Vec::new();
        }
        self.input.extend_from_slice(frame);
        if !self.input.ends_with(&SUFFIX) {
            return if self.input.len() > MAX_MESSAGE {
                Err(InflateError)
            } else {
                Ok(None)
            };
        }
        self.out.clear();
        let mut pos = 0;
        loop {
            if self.out.capacity() - self.out.len() < 4096 {
                self.out.reserve(self.out.capacity().max(4096));
            }
            let before = self.z.total_in();
            self.z
                .decompress_vec(&self.input[pos..], &mut self.out, FlushDecompress::Sync)
                .map_err(|_| InflateError)?;
            pos += (self.z.total_in() - before) as usize;
            // Done when input is used up and the output was not the limit.
            if pos == self.input.len() && self.out.len() < self.out.capacity() {
                break;
            }
            if self.out.len() > MAX_MESSAGE {
                return Err(InflateError);
            }
        }
        self.input.clear();
        Ok(Some(&self.out))
    }

    /// Uncompressed text frame (server may send these, e.g. on errors).
    pub fn passthrough(&mut self, text: &str) -> &[u8] {
        self.out.clear();
        self.out.extend_from_slice(text.as_bytes());
        &self.out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compress, Compression, FlushCompress};

    /// Server side of zlib-stream: shared context, sync flush per message.
    struct Deflater(Compress);
    impl Deflater {
        fn new() -> Self {
            Self(Compress::new(Compression::default(), true))
        }
        fn msg(&mut self, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(data.len() + 64);
            let start = self.0.total_in();
            loop {
                let done = (self.0.total_in() - start) as usize;
                self.0
                    .compress_vec(&data[done..], &mut out, FlushCompress::Sync)
                    .unwrap();
                if self.0.total_in() - start == data.len() as u64 && out.len() < out.capacity() {
                    return out;
                }
                out.reserve(out.capacity().max(4096));
            }
        }
    }

    #[test]
    fn messages_share_context_and_may_split() {
        let mut d = Deflater::new();
        let mut i = Inflater::new();
        let a = d.msg(br#"{"op":10}"#);
        assert_eq!(i.push(&a).unwrap().unwrap(), br#"{"op":10}"#);
        // second message depends on the first's dictionary; split across frames
        let b = d.msg(br#"{"op":11,"d":null}"#);
        let (x, y) = b.split_at(b.len() / 2);
        assert!(i.push(x).unwrap().is_none());
        assert_eq!(i.push(y).unwrap().unwrap(), br#"{"op":11,"d":null}"#);
    }

    #[test]
    fn large_message_then_buffer_shrinks() {
        let mut d = Deflater::new();
        let mut i = Inflater::new();
        let big: Vec<u8> = (0..3_000_000u32)
            .map(|n| b"abcdefghij"[(n % 10) as usize])
            .collect();
        assert_eq!(i.push(&d.msg(&big)).unwrap().unwrap().len(), big.len());
        i.push(&d.msg(b"{}")).unwrap();
        assert!(i.out.capacity() <= KEEP);
    }

    #[test]
    fn garbage_is_error() {
        let mut i = Inflater::new();
        assert!(i.push(&[1, 2, 3, 0, 0, 0xff, 0xff]).is_err());
    }
}
