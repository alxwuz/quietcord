//! WASAPI capture and render for a call (Windows).
//!
//! Both streams: shared mode, event-driven (the thread sleeps in `WaitForMultipleObjects` until the
//! device wants data or the call ends; no timers, no polling), opened on the default
//! *communications* endpoints with `AudioCategory_Communications` so Windows applies its own
//! echo cancellation / noise suppression where the device supports it, converted by the audio
//! engine to 48 kHz stereo `f32` (`AUTOCONVERTPCM`). Threads are registered with MMCSS "Pro Audio".

use std::ptr::null_mut;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;

use tokio::sync::mpsc;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDCLNT_STREAMOPTIONS_NONE,
    AudioCategory_Communications, AudioClientProperties, EDataFlow, IAudioCaptureClient, IAudioClient,
    IAudioClient2, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eCommunications, eRender,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, INFINITE, SetEvent,
    WaitForMultipleObjects,
};
use windows::core::{Interface, w};

use super::dsp::{self, CHANNELS, Mixer};
use super::{Flags, Frame};
use crate::call::Cmd;

struct Handle(HANDLE);
// SAFETY: a Win32 event handle may be waited on and signalled from any thread.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// The "call is over" event both threads also wait on.
#[derive(Clone)]
pub struct Wake(Arc<Handle>);

impl Wake {
    pub fn new() -> Result<Self, String> {
        let h = unsafe { CreateEventW(None, true, false, None) }.map_err(|e| e.to_string())?;
        Ok(Self(Arc::new(Handle(h))))
    }
    pub fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.0.0);
        }
    }
}

fn trace(msg: &str) {
    if model::trace::enabled() {
        eprintln!("[audio] {msg}");
    }
}

/// MMCSS registration for the current thread, undone on drop.
struct ProAudio(Option<HANDLE>);
impl ProAudio {
    fn enter() -> Self {
        let mut index = 0u32;
        Self(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.ok())
    }
}
impl Drop for ProAudio {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

/// COM for this thread, released on drop.
struct Com;
impl Com {
    fn enter() -> Self {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        Com
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// 48 kHz, stereo, 32-bit float.
fn format() -> WAVEFORMATEXTENSIBLE {
    let block = (CHANNELS * 4) as u16;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: CHANNELS as u16,
            nSamplesPerSec: dsp::RATE as u32,
            nAvgBytesPerSec: dsp::RATE as u32 * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: 0x3, // front left | front right
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

/// Open the default communications endpoint for `flow` as an event-driven shared stream.
unsafe fn open(flow: EDataFlow) -> windows::core::Result<(IAudioClient, Handle)> {
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(flow, eCommunications)?;
        let client: IAudioClient2 = device.Activate(CLSCTX_ALL, None)?;
        let props = AudioClientProperties {
            cbSize: size_of::<AudioClientProperties>() as u32,
            bIsOffload: false.into(),
            eCategory: AudioCategory_Communications,
            Options: AUDCLNT_STREAMOPTIONS_NONE,
        };
        client.SetClientProperties(&props)?;
        let fmt = format();
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            0,
            0,
            &fmt.Format,
            None,
        )?;
        let event = Handle(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(event.0)?;
        Ok((client.cast()?, event))
    }
}

/// Wait for the device or the stop event; `false` once the call is over.
fn wait(device: &Handle, wake: &Wake, flags: &Flags) -> bool {
    unsafe { WaitForMultipleObjects(&[device.0, wake.0.0], false, INFINITE) };
    !flags.stop.load(Ordering::Relaxed)
}

/// Microphone → voice detection → Opus → the call.
pub fn capture(call: mpsc::Sender<Cmd>, flags: Arc<Flags>, wake: Wake) {
    let _com = Com::enter();
    let _mm = ProAudio::enter();
    if let Err(e) = unsafe { capture_loop(&call, &flags, &wake) } {
        trace(&format!("capture stopped: {e}"));
    }
}

unsafe fn capture_loop(call: &mpsc::Sender<Cmd>, flags: &Flags, wake: &Wake) -> windows::core::Result<()> {
    unsafe {
        let (client, event) = open(eCapture)?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        trace("capture started");
        let mut sender = dsp::Sender::new();
        let mut samples: Vec<f32> = Vec::new();
        while wait(&event, wake, flags) {
            loop {
                if cap.GetNextPacketSize()? == 0 {
                    break;
                }
                let mut data: *mut u8 = null_mut();
                let mut frames = 0u32;
                let mut bflags = 0u32;
                cap.GetBuffer(&mut data, &mut frames, &mut bflags, None, None)?;
                let n = frames as usize * CHANNELS;
                samples.clear();
                if bflags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data.is_null() {
                    samples.resize(n, 0.0);
                } else {
                    samples.extend_from_slice(std::slice::from_raw_parts(data as *const f32, n));
                }
                cap.ReleaseBuffer(frames)?;
                let muted = flags.muted.load(Ordering::Relaxed);
                sender.push(&samples, muted, |c| {
                    let _ = call.try_send(c); // never block the audio thread
                });
            }
        }
        let _ = client.Stop();
        Ok(())
    }
}

/// Received frames → per-speaker jitter buffers → mix → speakers.
pub fn render(frames: Receiver<Frame>, flags: Arc<Flags>, wake: Wake) {
    let _com = Com::enter();
    let _mm = ProAudio::enter();
    if let Err(e) = unsafe { render_loop(&frames, &flags, &wake) } {
        trace(&format!("render stopped: {e}"));
    }
}

unsafe fn render_loop(frames: &Receiver<Frame>, flags: &Flags, wake: &Wake) -> windows::core::Result<()> {
    unsafe {
        let (client, event) = open(eRender)?;
        let out: IAudioRenderClient = client.GetService()?;
        let size = client.GetBufferSize()?;
        // Start from a buffer of silence so the first period does not glitch.
        out.GetBuffer(size)?;
        out.ReleaseBuffer(size, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        client.Start()?;
        trace(&format!("render started ({size} frames buffer)"));
        let mut mixer = Mixer::default();
        let mut mix: Vec<f32> = Vec::new();
        while wait(&event, wake, flags) {
            while let Ok(f) = frames.try_recv() {
                mixer.push(f.user, f.sequence, f.opus);
            }
            let free = size - client.GetCurrentPadding()?;
            if free == 0 {
                continue;
            }
            mix.resize(free as usize * CHANNELS, 0.0);
            mixer.fill(&mut mix, flags.deafened.load(Ordering::Relaxed));
            let p = out.GetBuffer(free)?;
            std::ptr::copy_nonoverlapping(mix.as_ptr(), p as *mut f32, mix.len());
            out.ReleaseBuffer(free, 0)?;
        }
        let _ = client.Stop();
        Ok(())
    }
}
