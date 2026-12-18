//! The computer's sound for the client ([`rdesk_proto::StreamOpen::Audio`]): what the speakers
//! play, captured on Windows with WASAPI loopback, encoded as Opus (10 ms packets at 48 kHz,
//! stereo, in its low-delay mode), like every other remote desktop. A phone app brings its own ([`set_source`]: what
//! the phone plays, already Opus). On Linux the monitor of the default output comes from
//! PulseAudio (or PipeWire's PulseAudio service), and on a Mac (macOS 13 and later) from
//! ScreenCaptureKit. Elsewhere the feature is not offered yet.

use std::sync::OnceLock;

use anyhow::Result;
use rdesk_common::t;
use tokio::sync::mpsc;

#[cfg(target_os = "macos")]
mod mac;
#[cfg(all(target_os = "linux", desktop))]
mod pulse;

/// Sound from the program the host runs in: whether it can send it now, and its packets.
#[derive(Clone, Copy)]
pub struct Source {
    pub available: fn() -> bool,
    pub start: fn() -> Result<mpsc::Receiver<Vec<u8>>>,
}

static SOURCE: OnceLock<Source> = OnceLock::new();

/// Take the sound from the program the host runs in (the phone app). Set once.
pub fn set_source(source: Source) {
    let _ = SOURCE.set(source);
}

/// Opus at 48 kHz, stereo.
pub const RATE: u32 = 48_000;
pub const CHANNELS: u8 = 2;
/// Samples per channel in a packet ([`rdesk_proto::AudioHost::FRAME_MS`]).
pub const FRAME: usize = (RATE / 1000 * rdesk_proto::AudioHost::FRAME_MS) as usize;
/// Packets waiting to be sent before new ones are dropped; the session drops the oldest first
/// ([`BEHIND`]).
const QUEUE: usize = 10;
/// More packets than this waiting (the connection stalled) are behind: the oldest are dropped,
/// so the sound that goes is the newest and does not stay late.
pub const BEHIND: usize = 4;

/// The packet to send after `next`: itself, or, with more than [`BEHIND`] waiting after it (the
/// connection stalled), a newer one, the older ones dropped.
pub fn newest(mut next: Vec<u8>, waiting: &mut mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    while waiting.len() >= BEHIND
        && let Ok(newer) = waiting.try_recv()
    {
        next = newer;
    }
    next
}

/// Why this computer cannot send its sound now (`None`: it can).
pub fn why_not() -> Option<String> {
    match SOURCE.get() {
        Some(s) if !(s.available)() => Some(t!("no sound to send now", "sem som para mandar agora").into()),
        Some(_) => None,
        None if cfg!(windows) => None,
        #[cfg(target_os = "macos")]
        None => (!macos_at_least(&mac::version(), 13)).then(|| t!("needs macOS 13", "precisa do macOS 13").into()),
        #[cfg(all(target_os = "linux", desktop))]
        None => {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from);
            // No server, or no PulseAudio client library to reach it with (loaded, not linked).
            let found =
                sound_server(std::env::var_os("PULSE_SERVER").as_deref(), runtime.as_deref()) && pulse::available();
            (!found).then(|| t!("no sound server", "sem servidor de som").into())
        }
        #[cfg(not(any(target_os = "macos", all(target_os = "linux", desktop))))]
        None => Some(t!("this system does not send sound yet", "este sistema ainda não manda som").into()),
    }
}

/// Whether a macOS version ("15.1.1") is `major` or later.
#[cfg(any(target_os = "macos", test))]
fn macos_at_least(version: &str, major: u32) -> bool {
    version.split('.').next().and_then(|m| m.parse::<u32>().ok()).is_some_and(|m| m >= major)
}

/// Whether this computer can send its sound.
pub fn supported() -> bool {
    why_not().is_none()
}

/// Encoded packets of what the computer plays, until the receiver is dropped.
pub fn start() -> Result<mpsc::Receiver<Vec<u8>>> {
    if let Some(s) = SOURCE.get() {
        return (s.start)();
    }
    let (tx, rx) = mpsc::channel(QUEUE);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    std::thread::Builder::new().name("rdesk-audio".into()).spawn(move || {
        if let Err(e) = capture(tx, &ready_tx) {
            let _ = ready_tx.send(Err(e));
        }
    })?;
    ready_rx.recv().map_err(|_| anyhow::anyhow!("audio capture thread ended"))??;
    Ok(rx)
}

/// Turn interleaved samples of `channels` channels into stereo.
pub fn to_stereo(data: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => {
            for &s in data {
                out.extend_from_slice(&[s, s]);
            }
        }
        2 => out.extend_from_slice(data),
        n => {
            for f in data.chunks_exact(n) {
                out.extend_from_slice(&[f[0], f[1]]);
            }
        }
    }
}

/// Linear resampling of stereo samples from `from` Hz to `to` Hz, keeping the position across
/// calls in `pos` (the fractional index into the next input).
pub struct Resampler {
    from: u32,
    to: u32,
    pos: f64,
    last: [f32; 2],
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self { from, to, pos: 0.0, last: [0.0; 2] }
    }

    pub fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.from == self.to {
            out.extend_from_slice(input);
            return;
        }
        let frames = input.len() / 2;
        let step = self.from as f64 / self.to as f64;
        // Frame -1 is the last one of the previous call.
        let at = |i: isize, c: usize| if i < 0 { self.last[c] } else { input[i as usize * 2 + c] };
        while self.pos < frames as f64 {
            let i = self.pos.floor() as isize;
            let t = (self.pos - i as f64) as f32;
            for c in 0..2 {
                let a = at(i - 1, c);
                let b = at(i, c);
                out.push(a + (b - a) * t);
            }
            self.pos += step;
        }
        self.pos -= frames as f64;
        if frames > 0 {
            self.last = [input[(frames - 1) * 2], input[(frames - 1) * 2 + 1]];
        }
    }
}

/// Opus encoding of 48 kHz stereo samples into [`FRAME`] packets, in the low-delay mode (2.5 ms
/// of look-ahead instead of 6.5 ms; music only, which is what a computer plays).
#[cfg(desktop)]
pub struct Encoder {
    enc: opus::Encoder,
    pending: Vec<f32>,
    out: Vec<u8>,
}

#[cfg(desktop)]
impl Encoder {
    pub fn new() -> Result<Self> {
        let mut enc = opus::Encoder::new(RATE, opus::Channels::Stereo, opus::Application::LowDelay)?;
        enc.set_bitrate(opus::Bitrate::Bits(96_000))?;
        Ok(Self { enc, pending: Vec::with_capacity(FRAME * 4), out: vec![0; 4000] })
    }

    /// Add samples; returns the packets they complete.
    pub fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>> {
        self.pending.extend_from_slice(samples);
        let mut packets = Vec::new();
        let n = FRAME * CHANNELS as usize;
        while self.pending.len() >= n {
            let len = self.enc.encode_float(&self.pending[..n], &mut self.out)?;
            packets.push(self.out[..len].to_vec());
            self.pending.drain(..n);
        }
        Ok(packets)
    }
}

#[cfg(windows)]
fn capture(tx: mpsc::Sender<Vec<u8>>, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    use anyhow::Context;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let host = cpal::default_host();
    let device = host.default_output_device().context("no speakers to listen to")?;
    // cpal opens "the default speakers" with ActivateAudioInterfaceAsync (Windows 8 and newer);
    // the build for Windows 7 opens the speakers that are the default now instead.
    #[cfg(target_vendor = "win7")]
    let device = {
        let id = device.id().context("the default speakers")?;
        host.device_by_id(&id).context("the default speakers")?
    };
    let config = device.default_output_config().context("speaker format")?;
    let (rate, channels, format) = (config.sample_rate(), config.channels() as usize, config.sample_format());
    let (raw_tx, raw_rx) = std::sync::mpsc::channel::<Vec<f32>>();
    let err = |e| tracing::debug!("audio capture: {e}");
    // A speaker used as an input is captured in loopback mode by WASAPI.
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_input_stream::<f32, _, _>(
            config.into(),
            move |d: &[f32], _: &_| {
                let _ = raw_tx.send(d.to_vec());
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => device.build_input_stream::<i16, _, _>(
            config.into(),
            move |d: &[i16], _: &_| {
                let _ = raw_tx.send(d.iter().map(|&s| s as f32 / 32768.0).collect());
            },
            err,
            None,
        ),
        f => anyhow::bail!("speaker sample format {f:?}"),
    }
    .context("listening to the speakers")?;
    stream.play().context("starting audio capture")?;
    let _ = ready.send(Ok(()));
    tracing::info!("sending sound ({rate} Hz, {channels} channels)");

    let mut enc = Encoder::new()?;
    let mut resampler = Resampler::new(rate, RATE);
    let (mut stereo, mut resampled) = (Vec::new(), Vec::new());
    loop {
        if tx.is_closed() {
            return Ok(());
        }
        let data = match raw_rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(d) => d,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Ok(()),
        };
        stereo.clear();
        to_stereo(&data, channels, &mut stereo);
        resampled.clear();
        resampler.run(&stereo, &mut resampled);
        for p in enc.push(&resampled)? {
            // Full: the session is not taking them; this one is dropped rather than delayed.
            if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(p) {
                return Ok(());
            }
        }
    }
}

/// Whether a PulseAudio server can be reached: `PULSE_SERVER` names one, or the user's runtime
/// directory has its socket.
#[cfg(all(target_os = "linux", desktop))]
fn sound_server(pulse_server: Option<&std::ffi::OsStr>, runtime_dir: Option<&std::path::Path>) -> bool {
    pulse_server.is_some() || runtime_dir.is_some_and(|d| d.join("pulse/native").exists())
}

/// The monitor of the default output, a packet at a time. PulseAudio converts to the format asked.
#[cfg(all(target_os = "linux", desktop))]
fn capture(tx: mpsc::Sender<Vec<u8>>, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    use anyhow::Context;

    let bytes = FRAME * CHANNELS as usize * 4;
    let mut stream = pulse::Record::new("rdesk", "@DEFAULT_MONITOR@", "rdesk sound", RATE, CHANNELS, bytes as u32)
        .context("listening to the default output")?;
    let _ = ready.send(Ok(()));
    tracing::info!("sending sound (PulseAudio)");

    let mut enc = Encoder::new()?;
    let mut buf = vec![0u8; bytes];
    let mut samples = vec![0f32; FRAME * CHANNELS as usize];
    loop {
        if tx.is_closed() {
            return Ok(());
        }
        if let Err(e) = stream.read(&mut buf) {
            tracing::debug!("audio capture: {e}");
            return Ok(());
        }
        for (s, b) in samples.iter_mut().zip(buf.as_chunks::<4>().0) {
            *s = f32::from_le_bytes(*b);
        }
        for p in enc.push(&samples)? {
            // Full: the session is not taking them; this one is dropped rather than delayed.
            if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(p) {
                return Ok(());
            }
        }
    }
}

/// What a Mac plays (macOS 13 and later; [`why_not`] says so before), through ScreenCaptureKit.
#[cfg(target_os = "macos")]
fn capture(tx: mpsc::Sender<Vec<u8>>, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    let (raw_tx, raw_rx) = std::sync::mpsc::channel::<(Vec<f32>, usize, u32)>();
    // Stopped when dropped, on return; it stays on this thread until then.
    let _capture = mac::start(Box::new(move |data: &[f32], channels, rate| {
        let _ = raw_tx.send((data.to_vec(), channels, rate));
    }))?;
    let _ = ready.send(Ok(()));
    tracing::info!("sending sound (ScreenCaptureKit)");

    let mut enc = Encoder::new()?;
    let mut resampler = Resampler::new(RATE, RATE);
    let (mut stereo, mut resampled) = (Vec::new(), Vec::new());
    loop {
        if tx.is_closed() {
            return Ok(());
        }
        let (data, channels, rate) = match raw_rx.recv_timeout(std::time::Duration::from_millis(200)) {
            Ok(d) => d,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            // The system stopped the capture.
            Err(_) => return Ok(()),
        };
        if rate != resampler.from {
            resampler = Resampler::new(rate, RATE);
        }
        stereo.clear();
        to_stereo(&data, channels, &mut stereo);
        resampled.clear();
        resampler.run(&stereo, &mut resampled);
        for p in enc.push(&resampled)? {
            // Full: the session is not taking them; this one is dropped rather than delayed.
            if let Err(mpsc::error::TrySendError::Closed(_)) = tx.try_send(p) {
                return Ok(());
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", all(target_os = "linux", desktop))))]
fn capture(_: mpsc::Sender<Vec<u8>>, _: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
    anyhow::bail!("sound is only sent from Windows computers for now")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_become_stereo() {
        let mut out = Vec::new();
        to_stereo(&[0.5, -0.5], 1, &mut out);
        assert_eq!(out, [0.5, 0.5, -0.5, -0.5]);
        out.clear();
        to_stereo(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, &mut out);
        assert_eq!(out, [1.0, 2.0, 4.0, 5.0]);
    }

    #[test]
    fn resampling_keeps_the_duration() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        // One second in chunks of 441 frames.
        for _ in 0..100 {
            r.run(&vec![0.25; 441 * 2], &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_990..=48_010).contains(&frames), "{frames} frames");
        assert!(out[100..].iter().all(|&s| (s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn encodes_ten_millisecond_packets() {
        let mut e = Encoder::new().unwrap();
        let tone: Vec<f32> = (0..FRAME * 3)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32).sin() * 0.3;
                [s, s]
            })
            .collect();
        let packets = e.push(&tone).unwrap();
        assert_eq!(packets.len(), 3);
        let mut d = opus::Decoder::new(RATE, opus::Channels::Stereo).unwrap();
        let mut pcm = vec![0f32; FRAME * 2];
        assert_eq!(d.decode_float(&packets[1], &mut pcm, false).unwrap(), FRAME);
    }

    #[test]
    fn a_stalled_connection_skips_to_the_newest_sound() {
        let (tx, mut rx) = mpsc::channel(QUEUE);
        // Keeping up: one waiting at most, nothing dropped.
        tx.try_send(vec![1]).unwrap();
        assert_eq!(newest(vec![0], &mut rx), [0]);
        assert_eq!(newest(rx.try_recv().unwrap(), &mut rx), [1]);
        // Stalled: ten waiting; what goes on is the newest few.
        for i in 0..QUEUE as u8 {
            tx.try_send(vec![i]).unwrap();
        }
        let next = rx.try_recv().unwrap();
        assert_eq!(newest(next, &mut rx), [QUEUE as u8 - BEHIND as u8]);
        assert_eq!(rx.len(), BEHIND - 1);
    }

    #[test]
    fn the_mac_version_is_read() {
        assert!(!macos_at_least("12.7.4", 13));
        assert!(macos_at_least("13.0", 13));
        assert!(macos_at_least("15.1.1", 13));
        assert!(!macos_at_least("", 13));
    }

    #[cfg(all(target_os = "linux", desktop))]
    #[test]
    fn a_sound_server_is_found() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!sound_server(None, Some(dir.path())));
        std::fs::create_dir_all(dir.path().join("pulse")).unwrap();
        std::fs::write(dir.path().join("pulse/native"), b"").unwrap();
        assert!(sound_server(None, Some(dir.path())));
        assert!(sound_server(Some("tcp:localhost".as_ref()), None));
        assert!(!sound_server(None, None));
    }

    #[cfg(all(target_os = "linux", desktop))]
    #[test]
    #[ignore = "needs a PulseAudio server (Docker: pulseaudio -D with a null sink)"]
    fn linux_sends_what_the_speakers_play() {
        assert_eq!(why_not(), None);
        let mut rx = start().unwrap();
        assert!(rx.blocking_recv().is_some());
    }
}
