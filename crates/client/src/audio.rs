//! Playing the computer's sound: Opus packets decoded on the network thread into a small
//! jitter buffer that the speakers' callback drains.
//!
//! The buffer holds as little as it can: it watches its lowest point over each
//! [`WINDOW_MS`] and keeps that near a margin ([`Jitter::target_ms`]) that grows when the
//! sound came late and the speakers ran dry, and shrinks back when the network is calm. Sound
//! over the margin is played up to [`MAX_SPEED`] faster (under what the ear notices), or cut
//! at once with a short crossfade when it is more than [`CUT_MS`] (a burst after a stall), so
//! neither the two computers' clocks nor the network make the sound drift behind the picture.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use rdesk_core::conn::{AudioEvent, AudioSink};

/// The margin kept at the buffer's lowest point, to start with.
const TARGET_MS: u32 = 20;
/// The margin never shrinks below this, nor grows past [`MAX_TARGET_MS`]. Nor below a packet
/// and [`PACKET_EXTRA_MS`]: when a packet's arrival slips past a pull of the speakers (the
/// clocks differ), that pull finds a packet less.
const MIN_TARGET_MS: u32 = 10;
const PACKET_EXTRA_MS: u32 = 5;
const MAX_TARGET_MS: u32 = 120;
/// Each time the sound came late, the margin grows by this; after [`CALM_MS`] without, it
/// shrinks by half of it.
const TARGET_STEP_MS: u32 = 10;
const CALM_MS: u32 = 30_000;
/// Running dry for less than this, then getting sound, is sound that came late. Longer, the
/// computer went quiet (Windows sends nothing while nothing plays).
const LATE_MS: u32 = 200;
/// Playing starts (again) once the margin and one more packet are here.
const START_EXTRA_MS: u32 = 10;
/// How often the buffer's lowest point is looked at.
const WINDOW_MS: u32 = 500;
/// More than this over the margin is cut at once, crossfading over [`FADE_MS`].
const CUT_MS: u32 = 40;
const FADE_MS: u32 = 3;
/// The most the sound is played faster or slower to bring the buffer to its margin (0.5%:
/// 9 cents, which the ear does not notice), reached at [`SPEED_FULL_MS`] off the margin.
const MAX_SPEED: f64 = 0.005;
const SPEED_FULL_MS: f64 = 20.0;
/// Closer than this to the margin, the sound plays at its own speed.
const SPEED_DEADBAND_MS: f64 = 2.0;
/// Past this the speakers stopped taking: the oldest is dropped.
const MAX_BUFFER_MS: u32 = 500;
/// How often the buffer's state goes to the log.
const LOG_EVERY: Duration = Duration::from_secs(10);

/// Samples waiting for the speakers (interleaved at the speakers' rate and channel count),
/// and how fast to fill it ([`Jitter::speed`]) so it stays small.
struct Jitter {
    samples: VecDeque<f32>,
    rate: u32,
    channels: usize,
    /// Waiting for the margin before playing.
    priming: bool,
    /// The margin kept at the lowest point, in ms.
    target_ms: u32,
    /// The longest packet so far, in ms.
    packet_ms: u32,
    /// Samples played silent since running dry (`None`: not dry, or quiet since the start).
    dry: Option<usize>,
    /// The lowest the buffer was after a pull in this window, and the samples pulled in it.
    floor: usize,
    window: usize,
    /// Samples pulled since the sound last came late.
    calm: usize,
    /// How much faster than recorded the sound is played (1.0: as recorded).
    speed: f64,
    stats: Stats,
}

/// What the log says about the buffer.
#[derive(Default, Clone, Copy)]
struct Stats {
    /// The lowest point of the last window, in ms.
    lowest_ms: f64,
    /// Times the sound came late, and the excess cut at once.
    late: u32,
    cuts: u32,
    /// From the speakers' callback to the sound coming out (what the system says).
    speakers: Duration,
}

impl Jitter {
    fn new(rate: u32, channels: usize) -> Self {
        Self {
            samples: VecDeque::new(),
            rate,
            channels: channels.max(1),
            priming: true,
            target_ms: TARGET_MS,
            packet_ms: 0,
            dry: None,
            floor: usize::MAX,
            window: 0,
            calm: 0,
            speed: 1.0,
            stats: Stats::default(),
        }
    }

    /// Whole frames' worth of samples in `ms`.
    fn ms(&self, ms: u32) -> usize {
        (ms as u64 * self.rate as u64 / 1000) as usize * self.channels
    }

    fn to_ms(&self, samples: usize) -> f64 {
        samples as f64 * 1000.0 / (self.rate as f64 * self.channels as f64)
    }

    /// The smallest margin for these packets.
    fn min_target_ms(&self) -> u32 {
        MIN_TARGET_MS.max(self.packet_ms + PACKET_EXTRA_MS)
    }

    /// The sound waiting, in ms.
    fn level_ms(&self) -> f64 {
        self.to_ms(self.samples.len())
    }

    /// Decoded sound arrived (whole frames).
    fn push(&mut self, samples: &[f32]) {
        if let Some(dry) = self.dry.take()
            && dry < self.ms(LATE_MS)
        {
            // It ran dry for a moment: a bigger margin.
            self.target_ms = (self.target_ms + TARGET_STEP_MS).min(MAX_TARGET_MS);
            self.calm = 0;
            self.stats.late += 1;
        }
        let packet_ms = self.to_ms(samples.len()).round() as u32;
        if packet_ms > self.packet_ms {
            self.packet_ms = packet_ms;
            self.target_ms = self.target_ms.max(self.min_target_ms());
        }
        self.samples.extend(samples);
        if self.samples.len() > self.ms(MAX_BUFFER_MS) {
            let drop = self.samples.len() - self.ms(self.target_ms + START_EXTRA_MS);
            self.samples.drain(..drop - drop % self.channels);
        }
    }

    /// Fill `out` (whole frames) for the speakers.
    fn pull(&mut self, out: &mut [f32]) {
        if self.priming && self.samples.len() >= self.ms(self.target_ms + START_EXTRA_MS) {
            self.priming = false;
            self.floor = usize::MAX;
            self.window = 0;
        }
        if self.priming {
            out.fill(0.0);
            if let Some(d) = &mut self.dry {
                *d += out.len();
            }
            return;
        }
        let n = out.len().min(self.samples.len());
        for (o, s) in out.iter_mut().zip(self.samples.drain(..n)) {
            *o = s;
        }
        if n < out.len() {
            out[n..].fill(0.0);
            self.priming = true;
            self.dry = Some(out.len() - n);
            self.speed = 1.0;
            return;
        }
        self.floor = self.floor.min(self.samples.len());
        self.window += n;
        self.calm += n;
        if self.window >= self.ms(WINDOW_MS) {
            self.settle();
        }
    }

    /// At the end of a window: bring the lowest point to the margin.
    fn settle(&mut self) {
        let target = self.ms(self.target_ms);
        self.stats.lowest_ms = self.to_ms(self.floor);
        if self.floor > target + self.ms(CUT_MS) {
            let excess = self.floor - target;
            self.cut(excess - excess % self.channels);
            self.stats.cuts += 1;
            self.speed = 1.0;
        } else {
            let off = self.to_ms(self.floor) - self.target_ms as f64;
            self.speed = if off.abs() < SPEED_DEADBAND_MS {
                1.0
            } else {
                1.0 + (off / SPEED_FULL_MS * MAX_SPEED).clamp(-MAX_SPEED, MAX_SPEED)
            };
        }
        if self.calm >= self.ms(CALM_MS) {
            self.target_ms = (self.target_ms - TARGET_STEP_MS / 2).max(self.min_target_ms());
            self.calm = 0;
        }
        self.floor = usize::MAX;
        self.window = 0;
    }

    /// Drop `n` samples (whole frames) from what plays next, crossfading into what follows.
    fn cut(&mut self, n: usize) {
        let c = self.channels;
        let frames = (self.ms(FADE_MS) / c).min(self.samples.len().saturating_sub(n) / c);
        for f in 0..frames {
            let t = (f + 1) as f32 / (frames + 1) as f32;
            for ch in 0..c {
                let i = f * c + ch;
                self.samples[n + i] = self.samples[i] * (1.0 - t) + self.samples[n + i] * t;
            }
        }
        self.samples.drain(..n.min(self.samples.len()));
    }
}

struct Playing {
    decoder: opus::Decoder,
    in_rate: u32,
    in_channels: usize,
    out_rate: u32,
    out_channels: usize,
    resampler: Resampler,
    buf: Arc<Mutex<Jitter>>,
    pcm: Vec<f32>,
    logged: Instant,
    /// Dropping it ends the thread that holds the speakers' stream.
    _stop: std::sync::mpsc::Sender<()>,
}

/// The sound player of a session window.
#[derive(Default)]
pub struct Player {
    playing: Mutex<Option<Playing>>,
}

impl Player {
    pub fn sink(self: &Arc<Self>) -> AudioSink {
        let me = self.clone();
        Arc::new(move |e| me.event(e))
    }

    fn event(&self, e: AudioEvent) {
        match e {
            AudioEvent::Start { sample_rate, channels } => match Playing::start(sample_rate, channels as usize) {
                Ok(p) => *self.playing.lock().unwrap() = Some(p),
                Err(e) => tracing::warn!("cannot play the computer's sound: {e:#}"),
            },
            AudioEvent::Packet(p) => {
                if let Some(pl) = self.playing.lock().unwrap().as_mut()
                    && let Err(e) = pl.packet(&p)
                {
                    tracing::debug!("sound packet: {e:#}");
                }
            }
            AudioEvent::Stop => *self.playing.lock().unwrap() = None,
            // The listener's page says why; a player has nothing to do.
            AudioEvent::Error(_) => {}
        }
    }
}

impl Playing {
    fn start(in_rate: u32, in_channels: usize) -> Result<Self> {
        let channels = match in_channels {
            1 => opus::Channels::Mono,
            2 => opus::Channels::Stereo,
            n => return Err(anyhow!("{n} channels")),
        };
        let decoder = opus::Decoder::new(in_rate, channels)?;
        // Made again for the speakers' rate and channels once they are open.
        let buf = Arc::new(Mutex::new(Jitter::new(in_rate, 2)));
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(u32, usize)>>();
        let b = buf.clone();
        // The speakers' stream lives on its own thread (it may not move between threads).
        std::thread::Builder::new().name("rdesk-sound".into()).spawn(move || {
            match open_speakers(b) {
                Ok((stream, rate, ch)) => {
                    let _ = ready_tx.send(Ok((rate, ch)));
                    // Until the sender is dropped.
                    let _ = stopped.recv();
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })?;
        let (out_rate, out_channels) = ready_rx.recv().map_err(|_| anyhow!("sound thread ended"))??;
        Ok(Self {
            decoder,
            in_rate,
            in_channels,
            out_rate,
            out_channels,
            resampler: Resampler::new(in_rate, out_rate, out_channels),
            buf,
            pcm: vec![0.0; 5760 * 2],
            logged: Instant::now(),
            _stop: stop,
        })
    }

    fn packet(&mut self, p: &[u8]) -> Result<()> {
        let n = self.decoder.decode_float(p, &mut self.pcm, false)?;
        // To the speakers' channels: stereo (or mono) in, as many as they have out.
        let mut frames = Vec::with_capacity(n * self.out_channels);
        for i in 0..n {
            let (l, r) =
                if self.in_channels == 2 { (self.pcm[i * 2], self.pcm[i * 2 + 1]) } else { (self.pcm[i], self.pcm[i]) };
            match self.out_channels {
                1 => frames.push((l + r) / 2.0),
                c => {
                    frames.extend_from_slice(&[l, r]);
                    frames.extend(std::iter::repeat_n(0.0, c - 2));
                }
            }
        }
        let speed = self.buf.lock().unwrap().speed;
        self.resampler.set_speed(speed);
        let mut out = Vec::with_capacity(frames.len() * self.out_rate as usize / self.in_rate as usize + 16);
        self.resampler.run(&frames, &mut out);
        let mut j = self.buf.lock().unwrap();
        j.push(&out);
        if self.logged.elapsed() >= LOG_EVERY {
            self.logged = Instant::now();
            let s = j.stats;
            tracing::debug!(
                "sound: {:.0} ms waiting (lowest {:.0} ms, margin {} ms), speed {:.4}, came late {}x, cut {}x; \
                 speakers {} ms",
                j.level_ms(),
                s.lowest_ms,
                j.target_ms,
                j.speed,
                s.late,
                s.cuts,
                s.speakers.as_millis(),
            );
        }
        Ok(())
    }
}

/// Open the default speakers; their callback plays from `buf`, which is made for their rate
/// and channels.
fn open_speakers(buf: Arc<Mutex<Jitter>>) -> Result<(cpal::Stream, u32, usize)> {
    let device = cpal::default_host().default_output_device().context("no speakers")?;
    let config = device.default_output_config().context("speaker format")?;
    let (rate, channels, format) = (config.sample_rate(), config.channels() as usize, config.sample_format());
    *buf.lock().unwrap() = Jitter::new(rate, channels);
    let pull = move |out: &mut [f32], info: &cpal::OutputCallbackInfo| {
        let t = info.timestamp();
        let mut j = buf.lock().unwrap();
        j.stats.speakers = t.playback.duration_since(t.callback);
        j.pull(out);
    };
    let err = |e| tracing::debug!("speakers: {e}");
    let stream = match format {
        cpal::SampleFormat::F32 => device.build_output_stream::<f32, _, _>(config.into(), pull, err, None),
        cpal::SampleFormat::I16 => {
            let mut scratch = Vec::new();
            device.build_output_stream::<i16, _, _>(
                config.into(),
                move |d: &mut [i16], info: &_| {
                    scratch.resize(d.len(), 0.0);
                    pull(&mut scratch, info);
                    for (o, &s) in d.iter_mut().zip(&scratch) {
                        *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                err,
                None,
            )
        }
        f => anyhow::bail!("speaker sample format {f:?}"),
    }
    .context("opening the speakers")?;
    stream.play().context("starting the speakers")?;
    Ok((stream, rate, channels))
}

/// Linear resampling of interleaved samples, keeping its place across calls; a speed over 1
/// makes less sound of the same (played faster).
struct Resampler {
    base: f64,
    step: f64,
    channels: usize,
    pos: f64,
    last: Vec<f32>,
}

impl Resampler {
    fn new(from: u32, to: u32, channels: usize) -> Self {
        let base = from as f64 / to as f64;
        Self { base, step: base, channels, pos: 0.0, last: vec![0.0; channels] }
    }

    fn set_speed(&mut self, speed: f64) {
        self.step = self.base * speed;
    }

    fn run(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let c = self.channels;
        let frames = input.len() / c;
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
        } else {
            while self.pos < frames as f64 {
                let i = self.pos.floor() as isize;
                let t = (self.pos - i as f64) as f32;
                for ch in 0..c {
                    let a = if i < 1 { self.last[ch] } else { input[(i as usize - 1) * c + ch] };
                    let b = if i < 0 { self.last[ch] } else { input[i as usize * c + ch] };
                    out.push(a + (b - a) * t);
                }
                self.pos += self.step;
            }
            self.pos -= frames as f64;
        }
        if frames > 0 {
            self.last.copy_from_slice(&input[(frames - 1) * c..frames * c]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_to_44_1_khz_keeps_the_duration() {
        let mut r = Resampler::new(48_000, 44_100, 2);
        let mut out = Vec::new();
        for _ in 0..50 {
            r.run(&vec![0.5; 960 * 2], &mut out);
        }
        let frames = out.len() / 2;
        assert!((44_090..=44_110).contains(&frames), "{frames}");
    }

    #[test]
    fn playing_faster_makes_less_sound() {
        let mut r = Resampler::new(48_000, 48_000, 2);
        r.set_speed(1.005);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.run(&vec![0.5; 480 * 2], &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_755..=47_765).contains(&frames), "{frames}");
    }

    /// What the listener's buffer went through.
    struct Run {
        j: Jitter,
        /// The sound waiting after each pull, in ms.
        levels: Vec<f64>,
        /// Pulls that came out (partly) silent while sound was still to come.
        gaps: usize,
    }

    /// Ten-millisecond packets from a computer whose clock runs `ppm` fast, each arriving
    /// `delay(n)` ms late (in order, as on one stream; `None`: nothing playing there, not
    /// sent), played by speakers that take 10 ms at a time, for `secs` seconds.
    fn simulate(secs: u32, ppm: f64, delay: impl Fn(usize) -> Option<f64>) -> Run {
        simulate_packets(10, secs, ppm, delay)
    }

    /// [`simulate`] with packets `packet_ms` long.
    fn simulate_packets(packet_ms: usize, secs: u32, ppm: f64, delay: impl Fn(usize) -> Option<f64>) -> Run {
        let (rate, c) = (48_000, 2);
        let mut j = Jitter::new(rate, c);
        let mut r = Resampler::new(rate, rate, c);
        let packet = vec![0.25f32; 48 * packet_ms * c];
        let mut out = vec![0f32; 480 * c];
        let (mut levels, mut gaps) = (Vec::new(), 0);
        // The sender's packet in the listener's time.
        let period = packet_ms as f64 / (1.0 + ppm / 1e6);
        let mut arrivals = Vec::new();
        let mut last = 0f64;
        for n in 0..secs as usize * 1000 / packet_ms + 100 {
            if let Some(d) = delay(n) {
                last = last.max(n as f64 * period + d);
                arrivals.push(last);
            }
        }
        let mut next = arrivals.into_iter().peekable();
        for pull in 0..secs as usize * 100 {
            // Pulls fall between packets.
            let now = pull as f64 * 10.0 + 3.0;
            while next.next_if(|&t| t <= now).is_some() {
                r.set_speed(j.speed);
                let mut o = Vec::new();
                r.run(&packet, &mut o);
                j.push(&o);
            }
            let was_playing = !j.priming;
            j.pull(&mut out);
            if was_playing && j.priming {
                gaps += 1;
            }
            levels.push(j.level_ms());
        }
        Run { j, levels, gaps }
    }

    fn max_after(levels: &[f64], secs: usize) -> f64 {
        levels[secs * 100..].iter().cloned().fold(0.0, f64::max)
    }

    #[test]
    fn a_faster_clock_does_not_pile_up_sound() {
        // 0.05% (500 ppm) is far more than two computers' clocks differ: an hour of it is
        // 1.8 s that the buffer would hold.
        let run = simulate(600, 500.0, |_| Some(1.0));
        let worst = max_after(&run.levels, 5);
        assert!(worst <= 45.0, "{worst:.1} ms waiting");
        assert_eq!(run.gaps, 0);
        assert_eq!(run.j.stats.cuts, 0, "made up by playing faster, not cut");
    }

    #[test]
    fn a_slower_clock_does_not_run_dry() {
        let run = simulate(600, -500.0, |_| Some(1.0));
        assert_eq!(run.gaps, 0, "the margin is kept by playing slower");
        let worst = max_after(&run.levels, 5);
        assert!(worst <= 45.0, "{worst:.1} ms waiting");
    }

    #[test]
    fn a_phones_longer_packets_keep_a_margin_that_fits() {
        // A phone sends 20 ms packets.
        for ppm in [-500.0, 500.0] {
            let run = simulate_packets(20, 600, ppm, |_| Some(1.0));
            assert_eq!(run.gaps, 0, "{ppm} ppm");
            let worst = max_after(&run.levels, 5);
            assert!(worst <= 60.0, "{ppm} ppm: {worst:.1} ms waiting");
        }
    }

    /// The sound waiting in a few cases, to compare (`--ignored --nocapture`).
    #[test]
    #[ignore = "prints numbers"]
    fn latency_report() {
        let show = |name: &str, run: Run, from: usize| {
            let l = &run.levels[from * 100..];
            let mean = l.iter().sum::<f64>() / l.len() as f64;
            let worst = max_after(&run.levels, from);
            println!(
                "{name}: {mean:.0} ms waiting, at most {worst:.0}, {} gaps, margin {} ms",
                run.gaps, run.j.target_ms
            );
        };
        show("steady", simulate(60, 0.0, |_| Some(1.0)), 5);
        show("clock 100 ppm fast, 40 min", simulate(2400, 100.0, |_| Some(1.0)), 5);
        show("clock 100 ppm slow, 40 min", simulate(2400, -100.0, |_| Some(1.0)), 5);
        let stall = |n| Some(if (1000..1020).contains(&n) { (1020 - n) as f64 * 10.0 } else { 1.0 });
        show("a second after a 200 ms stall", simulate(60, 0.0, stall), 11);
        show("a phone's 20 ms packets", simulate_packets(20, 60, 0.0, |_| Some(1.0)), 5);
    }

    #[test]
    fn sound_after_a_stall_is_cut_back() {
        // The network stalls for 200 ms at 10 s; the sound held up arrives at once.
        let run = simulate(30, 0.0, |n| Some(if (1000..1020).contains(&n) { (1020 - n) as f64 * 10.0 } else { 1.0 }));
        assert!(run.levels[1021] > 150.0, "the burst is in: {:.1} ms", run.levels[1021]);
        // Within a window it is back near the margin (grown once, for coming late).
        let worst = max_after(&run.levels, 11);
        assert!(worst <= 55.0, "{worst:.1} ms waiting a second after");
        assert_eq!(run.j.stats.late, 1);
        assert_eq!(run.j.stats.cuts, 1);
    }

    #[test]
    fn late_sound_grows_the_margin_and_calm_shrinks_it() {
        // Every second, one packet comes 40 ms late (those after it wait for it).
        let jittery = |n: usize| Some(if n % 100 == 50 { 40.0 } else { 1.0 });
        let run = simulate(20, 0.0, jittery);
        let target = run.j.target_ms;
        assert!(target > TARGET_MS, "{target} ms");
        // The margin settles where the late packets no longer run it dry.
        let late = run.j.stats.late;
        let later = simulate(60, 0.0, jittery);
        assert_eq!(later.j.stats.late, late, "no more gaps once the margin fits");
        // A calm minute later it is smaller again.
        let calm = simulate(120, 0.0, |n| Some(if n < 2000 && n % 100 == 50 { 40.0 } else { 1.0 }));
        assert!(calm.j.target_ms < target, "{} ms", calm.j.target_ms);
    }

    #[test]
    fn a_quiet_computer_is_not_late_sound() {
        // Nothing for two seconds (nothing playing there), then sound again.
        let run = simulate(10, 0.0, |n| (!(300..500).contains(&n)).then_some(1.0));
        assert_eq!(run.j.stats.late, 0);
        assert_eq!(run.j.target_ms, TARGET_MS);
        assert!(max_after(&run.levels, 6) <= 45.0);
    }

    #[test]
    fn a_cut_crossfades() {
        let mut j = Jitter::new(1000, 1);
        // 1 ms is one sample: ones, then the tail to keep at 0.
        j.samples.extend(std::iter::repeat_n(1.0, 50).chain(std::iter::repeat_n(0.0, 50)));
        j.cut(50);
        assert_eq!(j.samples.len(), 50);
        // FADE_MS samples go from what was next towards what follows.
        let fade: Vec<f32> = j.samples.iter().take(FADE_MS as usize + 1).cloned().collect();
        assert!(fade.windows(2).all(|w| w[0] > w[1]), "{fade:?}");
        assert!(fade[0] > 0.5 && fade[FADE_MS as usize] == 0.0, "{fade:?}");
    }

    /// The speakers' own delay here, as the system reports it.
    #[test]
    #[ignore = "plays silence through this computer's speakers"]
    fn the_speakers_delay_here() {
        let buf = Arc::new(Mutex::new(Jitter::new(48_000, 2)));
        let (stream, rate, channels) = open_speakers(buf.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let speakers = buf.lock().unwrap().stats.speakers;
        drop(stream);
        println!("speakers: {rate} Hz, {channels} channels, {} ms", speakers.as_millis());
    }
}
