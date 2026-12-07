//! Audio devices for a call: one capture thread (microphone → Opus → call) and one render thread
//! (call → jitter buffer → mix → speakers), created when a call starts and joined when it ends.
//! See [`dsp`] for the processing; the device side is WASAPI on Windows.

pub mod dsp;
#[cfg(windows)]
mod wasapi;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::thread::JoinHandle;

use tokio::sync::mpsc;

use crate::call::Cmd;

/// One received frame for playback.
pub struct Frame {
    pub user: u64,
    pub sequence: u16,
    pub opus: Vec<u8>,
}

/// Mute/deafen and the stop request, shared with the audio threads.
#[derive(Default)]
pub struct Flags {
    pub muted: AtomicBool,
    pub deafened: AtomicBool,
    pub stop: AtomicBool,
}

/// The audio side of one call. Dropping it stops and joins both threads.
pub struct Engine {
    flags: Arc<Flags>,
    play: SyncSender<Frame>,
    threads: Vec<JoinHandle<()>>,
    #[cfg(windows)]
    wake: wasapi::Wake,
}

/// Frames waiting for the render thread; beyond this they are dropped rather than queued.
const PLAY_QUEUE: usize = 256;

impl Engine {
    /// Open the default communications microphone and speakers. Encoded frames go to `call`.
    pub fn start(call: mpsc::Sender<Cmd>) -> Result<Self, String> {
        let flags = Arc::new(Flags::default());
        let (play, rx) = sync_channel(PLAY_QUEUE);
        #[cfg(windows)]
        {
            let wake = wasapi::Wake::new()?;
            let mut threads = vec![];
            let (f, w) = (flags.clone(), wake.clone());
            threads.push(
                std::thread::Builder::new()
                    .name("audio-capture".into())
                    .spawn(move || wasapi::capture(call, f, w))
                    .map_err(|e| e.to_string())?,
            );
            let (f, w) = (flags.clone(), wake.clone());
            threads.push(
                std::thread::Builder::new()
                    .name("audio-render".into())
                    .spawn(move || wasapi::render(rx, f, w))
                    .map_err(|e| e.to_string())?,
            );
            Ok(Self { flags, play, threads, wake })
        }
        #[cfg(not(windows))]
        {
            let _ = (call, rx);
            Ok(Self { flags, play, threads: vec![] })
        }
    }

    /// Hand one received frame to playback (dropped if playback is backed up; never blocks).
    pub fn play(&self, frame: Frame) {
        let _ = self.play.try_send(frame);
    }

    /// A cloneable handle for the task that forwards received frames.
    pub fn player(&self) -> SyncSender<Frame> {
        self.play.clone()
    }

    pub fn set_muted(&self, on: bool) {
        self.flags.muted.store(on, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, on: bool) {
        self.flags.deafened.store(on, Ordering::Relaxed);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.flags.stop.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        self.wake.signal();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
