//! macOS (13 and later): what the computer plays, through ScreenCaptureKit, with the Screen
//! Recording permission the host already asks for. The app weak-links the framework
//! (`crates/rdesk/build.rs`), so it still opens on macOS 11 and 12; nothing here runs there
//! ([`super::why_not`] says "needs macOS 13" first).
//!
//! This file only reaches the system: it hands the samples, as they come, to the function
//! [`start`] is given, and [`super`] turns them into Opus packets.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioBufferList, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol, NSProcessInfo};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};

use super::t;

/// Interleaved samples, their number of channels and their rate (Hz).
pub type Sink = Box<dyn FnMut(&[f32], usize, u32) + Send>;

/// The running macOS version, as "major.minor.patch".
pub fn version() -> String {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    format!("{}.{}.{}", v.majorVersion, v.minorVersion, v.patchVersion)
}

/// How long the system has to answer before the sound is given up.
const WAIT: Duration = Duration::from_secs(5);

/// How long a capture being dropped waits for the system to say it stopped.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// A running capture; dropping it stops it.
pub struct Capture {
    stream: Retained<SCStream>,
    output: Retained<Output>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        // Buffers still on their way go nowhere.
        self.output.ivars().sink.lock().unwrap_or_else(|e| e.into_inner()).take();
        // SAFETY: `output` was added to this stream for audio by `start`, and is still alive.
        let removed = unsafe {
            self.stream
                .removeStreamOutput_type_error(ProtocolObject::from_ref(&*self.output), SCStreamOutputType::Audio)
        };
        if let Err(e) = removed {
            tracing::debug!("audio capture: removing the output: {}", e.localizedDescription());
        }
        let (done_tx, done_rx) = channel::<()>();
        let done = RcBlock::new(move |_error: *mut NSError| {
            let _ = done_tx.send(());
        });
        // SAFETY: the stream was made and started by `start`; the handler only sends on a
        // channel, from whatever queue the system calls it on.
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&*done)) };
        // The system is done with the stream and `output` before they are released here (a
        // bounded wait: dropping never hangs on a system that does not answer).
        if done_rx.recv_timeout(STOP_WAIT).is_err() {
            tracing::debug!("audio capture: the system did not say it stopped");
        }
    }
}

/// Start sending the computer's sound to `sink`, on a queue of its own. The sink is dropped
/// when the system stops the capture (the display went away, the permission was taken back).
pub fn start(sink: Sink) -> Result<Capture> {
    let content = shareable_content()?;
    // SAFETY: `content` is a valid SCShareableContent; `displays` returns an array it owns.
    let display = unsafe { content.displays() }.firstObject().context(t!(
        "could not reach the screen to take its sound",
        "não foi possível chegar à tela para pegar o som"
    ))?;
    // SAFETY: a display from the shareable content, and an empty array of windows to exclude.
    let filter = unsafe {
        SCContentFilter::initWithDisplay_excludingWindows(
            SCContentFilter::alloc(),
            &display,
            &NSArray::<SCWindow>::new(),
        )
    };

    // SAFETY: a new configuration; the setters only store values (sound on macOS 13+, which
    // `why_not` checked before this runs). The picture is the smallest there is, once a second:
    // it is never used, but the stream sends one.
    let config = unsafe {
        let config = SCStreamConfiguration::new();
        config.setCapturesAudio(true);
        config.setSampleRate(super::RATE as isize);
        config.setChannelCount(super::CHANNELS as isize);
        config.setExcludesCurrentProcessAudio(true);
        config.setWidth(2);
        config.setHeight(2);
        config.setMinimumFrameInterval(CMTime::new(1, 1));
        config
    };

    let output = Output::new(sink);
    // SAFETY: a valid filter and configuration; the delegate is our own object, kept alive by
    // `Capture` for as long as the stream.
    let stream = unsafe {
        SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::from_ref(&*output)),
        )
    };
    let queue = DispatchQueue::new("rdesk.sound", None);
    // SAFETY: `output` implements SCStreamOutput and lives in `Capture` with the stream; the
    // queue is a serial queue of our own, so the samples come one buffer at a time.
    unsafe {
        stream.addStreamOutput_type_sampleHandlerQueue_error(
            ProtocolObject::from_ref(&*output),
            SCStreamOutputType::Audio,
            Some(&*queue),
        )
    }
    .map_err(|e| anyhow!("{}", e.localizedDescription()))
    .context("listening to the computer's sound")?;

    let (done_tx, done_rx) = channel::<Option<String>>();
    let done = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes a valid NSError, or null when the capture started.
        let error = unsafe { error.as_ref() }.map(|e| e.localizedDescription().to_string());
        let _ = done_tx.send(error);
    });
    // SAFETY: the stream is set up; the handler only sends on a channel.
    unsafe { stream.startCaptureWithCompletionHandler(Some(&*done)) };
    let capture = Capture { stream, output };
    match done_rx.recv_timeout(WAIT) {
        Ok(None) => Ok(capture),
        Ok(Some(e)) => bail!("starting the sound capture: {e}"),
        Err(_) => bail!("starting the sound capture: no answer"),
    }
}

/// What may be captured, asked of the system (which asks the person for Screen Recording the
/// first time).
fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let unreachable = || {
        anyhow!(t!("could not reach the screen to take its sound", "não foi possível chegar à tela para pegar o som"))
    };
    let (tx, rx) = channel::<std::result::Result<Content, String>>();
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes a valid object or null in each; `retain` keeps the
        // content past the handler.
        let (content, error) = unsafe { (Retained::retain(content), error.as_ref()) };
        let answer = match content {
            Some(c) => Ok(Content(c)),
            None => Err(error.map(|e| e.localizedDescription().to_string()).unwrap_or_default()),
        };
        let _ = tx.send(answer);
    });
    // SAFETY: the handler only sends on a channel, from whatever queue the system calls it on.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    match rx.recv_timeout(WAIT) {
        Ok(Ok(Content(c))) => Ok(c),
        Ok(Err(e)) => {
            tracing::debug!("audio capture: shareable content: {e}");
            Err(unreachable())
        }
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => Err(unreachable()),
    }
}

/// The shareable content, taken from the system's queue to the capture thread.
struct Content(Retained<SCShareableContent>);

// SAFETY: an SCShareableContent is immutable once made (Swift marks it Sendable); it is only
// read on the capture thread, after the handler that made it is done with it.
unsafe impl Send for Content {}

/// Where ScreenCaptureKit hands the sound, on the queue given to `addStreamOutput`.
struct Ivars {
    sink: Mutex<Option<Sink>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Output` does not implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "RdeskSoundOutput"]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample_buffer: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            let mut sink = self.ivars().sink.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sink) = sink.as_mut() {
                // SAFETY: a sample buffer the system hands us for the length of this call.
                if let Some((samples, channels, rate)) = unsafe { samples(sample_buffer) } {
                    sink(&samples, channels, rate);
                }
            }
        }
    }

    unsafe impl SCStreamDelegate for Output {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            tracing::info!("sound capture stopped: {}", error.localizedDescription());
            // Dropping the sink tells the capture thread there is no more sound.
            self.ivars().sink.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
    }
);

impl Output {
    fn new(sink: Sink) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { sink: Mutex::new(Some(sink)) });
        // SAFETY: NSObject's `init`, on an object whose ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

/// An audio sample buffer as interleaved f32 samples, with its channels and rate. ScreenCaptureKit
/// sends 32-bit float, usually one buffer per channel (planar); those are interleaved here.
///
/// # Safety
///
/// `buffer` must be a valid sample buffer, for the length of the call.
unsafe fn samples(buffer: &CMSampleBuffer) -> Option<(Vec<f32>, usize, u32)> {
    // SAFETY: the format description belongs to the buffer; the basic description it points
    // to lives as long as the format description, which is kept until the end of the block.
    let (rate, channels, bits, flags) = unsafe {
        let format = buffer.format_description()?;
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&format).as_ref()?;
        (asbd.mSampleRate, asbd.mChannelsPerFrame as usize, asbd.mBitsPerChannel, asbd.mFormatFlags)
    };
    if flags & kAudioFormatFlagIsFloat == 0 || bits != 32 || channels == 0 || rate < 1.0 {
        // Once: otherwise the listener just hears nothing, with no word why.
        static TOLD: AtomicBool = AtomicBool::new(false);
        if !TOLD.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                "audio capture: unexpected format ({bits}-bit, flags {flags:#x}, {channels} channels, {rate} Hz): no sound is sent"
            );
        }
        return None;
    }

    // The list's size depends on its number of buffers (AudioBufferList ends in a
    // variable-length array): asked first, then given as 8-byte-aligned memory.
    let mut needed = 0usize;
    // SAFETY: only the size is asked; the other outputs are null, as the API allows.
    let status = unsafe {
        buffer.audio_buffer_list_with_retained_block_buffer(
            &raw mut needed,
            std::ptr::null_mut(),
            0,
            None,
            None,
            0,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || needed < size_of::<AudioBufferList>() {
        return None;
    }
    let mut storage = vec![0u64; needed.div_ceil(8)];
    let list = storage.as_mut_ptr().cast::<AudioBufferList>();
    let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
    // SAFETY: `list` points to `needed` zeroed bytes, aligned for AudioBufferList; `block`
    // receives a retained block buffer that owns the data the list points to.
    let status = unsafe {
        buffer.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            list,
            needed,
            None,
            None,
            0,
            &raw mut block,
        )
    };
    // SAFETY: on success the block buffer is retained for us (+1); `from_raw` releases it when
    // `_block` is dropped, after the samples are copied out.
    let _block = std::ptr::NonNull::new(block).map(|b| unsafe { CFRetained::from_raw(b) });
    if status != 0 {
        return None;
    }

    // SAFETY: the system filled the list: `mNumberBuffers` buffers, all inside the `needed`
    // bytes it asked for (checked against them anyway).
    let buffers = unsafe {
        let first = (&raw const (*list).mBuffers).cast::<AudioBuffer>();
        let room = (needed - (first as usize - list as usize)) / size_of::<AudioBuffer>();
        std::slice::from_raw_parts(first, ((*list).mNumberBuffers as usize).min(room))
    };
    let slice = |b: &AudioBuffer| -> &[f32] {
        if b.mData.is_null() {
            return &[];
        }
        // SAFETY: `mData` holds `mDataByteSize` bytes of f32 samples, alive while `_block` is.
        unsafe { std::slice::from_raw_parts(b.mData as *const f32, b.mDataByteSize as usize / 4) }
    };

    if flags & kAudioFormatFlagIsNonInterleaved != 0 {
        // One buffer per channel.
        let planes: Vec<&[f32]> = buffers.iter().map(slice).collect();
        let frames = planes.iter().map(|p| p.len()).min()?;
        let mut out = Vec::with_capacity(frames * planes.len());
        for i in 0..frames {
            out.extend(planes.iter().map(|p| p[i]));
        }
        Some((out, planes.len(), rate as u32))
    } else {
        Some((slice(buffers.first()?).to_vec(), channels, rate as u32))
    }
}
