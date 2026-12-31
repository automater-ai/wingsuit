// SPDX-License-Identifier: MPL-2.0
//! The microphone: the input device list, the native input stream, mono
//! mixdown, resampling to 16 kHz and PCM16. Uses Automater's first-party audio
//! engine (`automater_dictation::audio`: WASAPI, CoreAudio, ALSA) alongside
//! Mini's averaged resampler, resample-with-carry, and PCM16 encoder, without
//! Lite's mic arbitration or always-on mode.
//!
//! The real-time callback only folds each frame to mono, pushes it into a
//! lock-free single-producer ring and stores the block's level in an atomic:
//! no lock, no allocation, no I/O. The take thread drains the ring and does
//! everything else.

use crate::state::Mic;
use automater_dictation::audio::{
    list_input_devices, open_input_stream_with_config, AudioError, InputStream,
};
use automater_std::base64;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    Arc, Mutex,
};

/// What the speech worker wants: 16 kHz mono.
pub const STT_SAMPLE_RATE: u32 = 16_000;
/// Per drain pass, in device-rate samples (~170 ms at 48 kHz).
const DRAIN_SCRATCH_SAMPLES: usize = 8192;

/// The open microphone's level, 0..=1000, for the Windows pill's meter.
static LEVEL_X1000: AtomicU32 = AtomicU32::new(0);

/// The live input level, 0.0..=1.0 (0 with no microphone open).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn level() -> f32 {
    LEVEL_X1000.load(Ordering::Relaxed).min(1000) as f32 / 1000.0
}

/// Lite's meter curve (`note_capture_level_rms`): floor 0.008, ceiling 0.2,
/// square root, and a slow fall so the bars do not flicker.
fn next_level(previous: u32, rms: f32) -> u32 {
    let (floor, ceiling) = (0.008_f32, 0.2_f32);
    let linear = if !rms.is_finite() || rms <= floor {
        0.0
    } else if rms >= ceiling {
        1.0
    } else {
        (rms - floor) / (ceiling - floor)
    };
    let level = (linear.clamp(0.0, 1.0).sqrt() * 1000.0).round() as u32;
    if level >= previous {
        level
    } else {
        previous.saturating_sub(40).max(level)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureError {
    /// No input device, or it would not open (`mic_unavailable`).
    Unavailable,
    /// The OS refused the microphone (`mic_denied`).
    Denied,
}

impl CaptureError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Unavailable => "mic_unavailable",
            Self::Denied => "mic_denied",
        }
    }
}

/// Where a take's audio comes from. The dictation flow only sees this, so
/// tests feed it synthetic samples.
pub trait AudioSource: Send + Sync {
    /// The input devices, the default first.
    fn devices(&self) -> Vec<Mic>;
    /// Opens `device_id` (a name from [`AudioSource::devices`]), or the
    /// default device when it is `None` or gone. Called on the take thread,
    /// which owns the result.
    fn open(&self, device_id: Option<&str>) -> Result<Box<dyn Capture>, CaptureError>;
}

/// An open input. Dropping it closes the microphone.
pub trait Capture {
    /// Appends the 16 kHz mono audio captured since the last call.
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), CaptureError>;
}

/// Resamples mono audio from `from_rate` to `to_rate`:
/// - Downsampling (`from_rate > to_rate`): Lite's anti-aliased area average
///   (point sampling would fold 8-24 kHz content into the speech band).
/// - Upsampling (`from_rate < to_rate`, e.g., 8 kHz Bluetooth HFP/SCO headsets):
///   linear interpolation using an exact rational phase accumulator.
/// - Equal rates (`from_rate == to_rate`) or empty input: passthrough.
pub fn resample_mono_averaged(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if from_rate == to_rate || from_rate == 0 || to_rate == 0 || samples.is_empty() {
        return samples.to_vec();
    }
    if from_rate < to_rate {
        let g = gcd(from_rate, to_rate);
        let from_step = u64::from(from_rate / g);
        let to_step = u64::from(to_rate / g);
        let mut last_sample = None;
        let mut phase_num = from_step;
        let mut out = Vec::new();
        upsample_mono_linear(
            samples,
            from_step,
            to_step,
            &mut last_sample,
            &mut phase_num,
            &mut out,
        );
        return out;
    }
    let ratio = from_rate as f64 / to_rate as f64;
    // Integer length, so a whole block (441 in at 44.1 kHz) is exactly 160 out.
    let out_len = (samples.len() as u64 * to_rate as u64 / from_rate as u64) as usize;
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let start = index as f64 * ratio;
        let end = (start + ratio).min(samples.len() as f64);
        let first = start.floor() as usize;
        let last = (end.ceil() as usize).min(samples.len());
        let (mut total, mut weight) = (0.0f64, 0.0f64);
        for (source, sample) in samples.iter().enumerate().take(last).skip(first) {
            let cover = (((source + 1) as f64).min(end) - (source as f64).max(start)).max(0.0);
            total += *sample as f64 * cover;
            weight += cover;
        }
        out.push(if weight > 0.0 { (total / weight) as f32 } else { 0.0 });
    }
    out
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 {
        a
    } else {
        gcd(b, a % b)
    }
}

/// Streaming phase-continuous linear upsampler using an exact rational phase
/// accumulator (`phase_num / to_step` in `(0, 1]`, advancing by `from_step` per
/// output sample). Emits `floor(N * to_rate / from_rate)` samples across any
/// chunking with bit-for-bit identical output and zero boundary clicks.
fn upsample_mono_linear(
    samples: &[f32],
    from_step: u64,
    to_step: u64,
    last_sample: &mut Option<f32>,
    phase_num: &mut u64,
    out: &mut Vec<f32>,
) {
    if samples.is_empty() {
        return;
    }
    let expected = ((samples.len() as u64).saturating_mul(to_step) / from_step) as usize + 1;
    out.reserve(expected);
    let denom = to_step as f64;
    for &curr in samples {
        let prev = last_sample.unwrap_or(curr);
        while *phase_num <= to_step {
            let alpha = *phase_num as f64 / denom;
            out.push((prev as f64 + (curr as f64 - prev as f64) * alpha) as f32);
            *phase_num += from_step;
        }
        *phase_num -= to_step;
        *last_sample = Some(curr);
    }
}

/// Streaming mono resampler to [`STT_SAMPLE_RATE`] (16 kHz):
/// - Downsampling (`from_rate > 16 kHz`): consumes whole `from/gcd` blocks via
///   [`resample_mono_averaged`] (48 kHz: 3 in, 1 out; 44.1 kHz: 441 in, 160 out)
///   with bounded carry across chunks.
/// - Upsampling (`from_rate < 16 kHz`, e.g., 8 kHz Bluetooth HFP/SCO headsets):
///   linearly interpolates with a continuous rational phase accumulator and
///   carried previous sample so chunk boundaries have zero clicks.
/// - Passthrough (`from_rate == 16 kHz`): copies input directly.
pub struct Resampler {
    from_rate: u32,
    carry: Vec<f32>,
    up_phase_num: u64,
    up_last_sample: Option<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32) -> Self {
        let from_rate = from_rate.max(1);
        let up_phase_num = if from_rate < STT_SAMPLE_RATE {
            u64::from(from_rate / gcd(from_rate, STT_SAMPLE_RATE))
        } else {
            0
        };
        Self {
            from_rate,
            carry: Vec::new(),
            up_phase_num,
            up_last_sample: None,
        }
    }

    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.from_rate == STT_SAMPLE_RATE {
            out.extend_from_slice(input);
            return;
        }
        if self.from_rate < STT_SAMPLE_RATE {
            let g = gcd(self.from_rate, STT_SAMPLE_RATE);
            let from_step = u64::from(self.from_rate / g);
            let to_step = u64::from(STT_SAMPLE_RATE / g);
            upsample_mono_linear(
                input,
                from_step,
                to_step,
                &mut self.up_last_sample,
                &mut self.up_phase_num,
                out,
            );
            return;
        }
        self.carry.extend_from_slice(input);
        let step = (self.from_rate / gcd(self.from_rate, STT_SAMPLE_RATE)) as usize;
        let aligned = self.carry.len() / step * step;
        if aligned > 0 {
            out.extend(resample_mono_averaged(&self.carry[..aligned], self.from_rate, STT_SAMPLE_RATE));
            self.carry.drain(..aligned);
        }
    }
}

/// 16-bit little-endian PCM; out-of-range samples clamp, NaN is silence.
pub fn pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for sample in samples {
        let clamped = if sample.is_finite() { sample.clamp(-1.0, 1.0) } else { 0.0 };
        bytes.extend_from_slice(&((clamped * 32_767.0).round() as i16).to_le_bytes());
    }
    bytes
}

/// The worker's `pcm16` field: base64 of [`pcm16_le`].
pub fn pcm16_base64(samples: &[f32]) -> String {
    base64::encode_standard(pcm16_le(samples))
}

/// A lock-free single-producer, single-consumer ring of f32 samples (bit
/// patterns in atomic cells). A full ring drops the newest samples and counts
/// them; the producer never waits.
struct Ring {
    cells: Box<[AtomicU32]>,
    mask: usize,
    /// Free-running cursors: the consumer owns `read`, the producer `write`.
    read: AtomicUsize,
    write: AtomicUsize,
    dropped: AtomicUsize,
}

/// The producer half, moved into the one audio callback. Not `Clone`.
pub struct RingWriter(Arc<Ring>);
/// The consumer half, owned by the take thread.
pub struct RingReader(Arc<Ring>);

pub fn ring(min_capacity: usize) -> (RingWriter, RingReader) {
    let capacity = min_capacity.max(2).next_power_of_two();
    let ring = Arc::new(Ring {
        cells: (0..capacity).map(|_| AtomicU32::new(0)).collect(),
        mask: capacity - 1,
        read: AtomicUsize::new(0),
        write: AtomicUsize::new(0),
        dropped: AtomicUsize::new(0),
    });
    (RingWriter(Arc::clone(&ring)), RingReader(ring))
}

impl RingWriter {
    /// Real-time safe: atomics only.
    pub fn push(&self, samples: impl Iterator<Item = f32>) {
        let ring = &*self.0;
        // Acquire pairs with the reader's Release: cells below `read` are free.
        let read = ring.read.load(Ordering::Acquire);
        let mut write = ring.write.load(Ordering::Relaxed);
        let mut dropped = 0;
        for sample in samples {
            if write.wrapping_sub(read) >= ring.cells.len() {
                dropped += 1;
                continue;
            }
            ring.cells[write & ring.mask].store(sample.to_bits(), Ordering::Relaxed);
            write = write.wrapping_add(1);
        }
        ring.write.store(write, Ordering::Release);
        if dropped > 0 {
            ring.dropped.fetch_add(dropped, Ordering::Relaxed);
        }
    }
}

impl RingReader {
    /// Moves up to `out.len()` of the oldest samples into `out`.
    pub fn drain(&self, out: &mut [f32]) -> usize {
        let ring = &*self.0;
        // Acquire pairs with the writer's Release: cells below `write` are written.
        let write = ring.write.load(Ordering::Acquire);
        let read = ring.read.load(Ordering::Relaxed);
        let count = write.wrapping_sub(read).min(out.len());
        for (offset, slot) in out[..count].iter_mut().enumerate() {
            *slot = f32::from_bits(ring.cells[read.wrapping_add(offset) & ring.mask].load(Ordering::Relaxed));
        }
        ring.read.store(read.wrapping_add(count), Ordering::Release);
        count
    }

    pub fn dropped(&self) -> usize {
        self.0.dropped.load(Ordering::Relaxed)
    }
}

/// Lite's match of a saved device name against an enumerated one.
#[cfg(test)]
fn device_name_matches(preferred: &str, name: &str) -> bool {
    automater_dictation::audio::device_name_matches(preferred, name)
}

/// OS refusals read as "access denied" in the backend's message (WASAPI
/// `E_ACCESSDENIED` when microphone privacy is off); anything else is a
/// device that is gone or will not open.
fn classify(error: impl std::fmt::Display) -> CaptureError {
    let message = error.to_string().to_ascii_lowercase();
    eprintln!("[mini] capture: {message}");
    if ["denied", "permission", "0x80070005", "not authorized"].iter().any(|needle| message.contains(needle)) {
        CaptureError::Denied
    } else {
        CaptureError::Unavailable
    }
}

fn classify_audio_error(error: AudioError) -> CaptureError {
    match error {
        AudioError::Denied(message) => {
            eprintln!("[mini] capture: audio permission denied: {message}");
            CaptureError::Denied
        }
        other => classify(other),
    }
}

/// The system's microphones through Automater's first-party native audio engine
/// (WASAPI on Windows, CoreAudio on macOS, ALSA on Linux).
pub struct CpalSource;

struct NativeCapture {
    // Held for its Drop, which stops and closes the stream.
    stream: InputStream,
    reader: RingReader,
    failed: Arc<AtomicBool>,
    resampler: Resampler,
    scratch: Vec<f32>,
    reported_drops: usize,
}

impl AudioSource for CpalSource {
    fn devices(&self) -> Vec<Mic> {
        list_input_devices()
            .into_iter()
            .map(|device| Mic { id: device.name.clone(), label: device.name })
            .collect()
    }

    fn open(&self, device_id: Option<&str>) -> Result<Box<dyn Capture>, CaptureError> {
        let reader_slot: Arc<Mutex<Option<RingReader>>> = Arc::new(Mutex::new(None));
        let reader_for_init = Arc::clone(&reader_slot);
        let failed = Arc::new(AtomicBool::new(false));
        let failed_for_err = Arc::clone(&failed);

        let (stream, config) = open_input_stream_with_config(
            device_id,
            true,
            move |cfg| {
                let sample_rate = cfg.sample_rate.max(1);
                let channels = usize::from(cfg.channels.max(1));
                // Two seconds at the device rate: the take thread drains every 100 ms.
                let (writer, reader) = ring(sample_rate as usize * 2);
                if let Ok(mut slot) = reader_for_init.lock() {
                    *slot = Some(reader);
                }
                // Real-time: fold each frame to mono, push, note the level; nothing else.
                move |data: &[f32]| {
                    let (mut squares, mut frames) = (0.0f32, 0usize);
                    writer.push(data.chunks(channels).map(|frame| {
                        let mono = frame.iter().copied().sum::<f32>() / frame.len() as f32;
                        squares += mono * mono;
                        frames += 1;
                        mono
                    }));
                    if frames > 0 {
                        let rms = (squares / frames as f32).sqrt();
                        LEVEL_X1000.store(
                            next_level(LEVEL_X1000.load(Ordering::Relaxed), rms),
                            Ordering::Relaxed,
                        );
                    }
                }
            },
            move |error| {
                failed_for_err.store(true, Ordering::SeqCst);
                eprintln!("[mini] capture: stream error: {error}");
            },
        )
        .map_err(classify_audio_error)?;

        let reader = reader_slot
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .ok_or(CaptureError::Unavailable)?;

        Ok(Box::new(NativeCapture {
            stream,
            reader,
            failed,
            resampler: Resampler::new(config.sample_rate),
            scratch: vec![0.0; DRAIN_SCRATCH_SAMPLES],
            reported_drops: 0,
        }))
    }
}

impl Drop for NativeCapture {
    fn drop(&mut self) {
        self.stream.stop();
        LEVEL_X1000.store(0, Ordering::Relaxed);
    }
}

impl Capture for NativeCapture {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), CaptureError> {
        if self.failed.load(Ordering::SeqCst) {
            return Err(CaptureError::Unavailable);
        }
        loop {
            let count = self.reader.drain(&mut self.scratch);
            if count == 0 {
                break;
            }
            self.resampler.push(&self.scratch[..count], out);
        }
        let dropped = self.reader.dropped();
        if dropped > self.reported_drops {
            eprintln!("[mini] capture: {} samples dropped (the take thread fell behind)", dropped - self.reported_drops);
            self.reported_drops = dropped;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A synthetic microphone: 100 ms of a quiet tone per read, at 16 kHz.
    pub(crate) struct FakeSource {
        pub(crate) mics: Vec<Mic>,
        pub(crate) open_error: Option<CaptureError>,
        /// Reads after this many fail, like an unplugged device.
        pub(crate) fail_after_reads: Option<usize>,
        /// The device id each open asked for.
        pub(crate) opened: Mutex<Vec<Option<String>>>,
        /// Captures dropped so far (the microphone closed).
        pub(crate) closed: Arc<AtomicUsize>,
    }

    impl FakeSource {
        pub(crate) fn new() -> Self {
            Self {
                mics: vec![Mic { id: "Fake USB mic".into(), label: "Fake USB mic".into() }],
                open_error: None,
                fail_after_reads: None,
                opened: Mutex::new(Vec::new()),
                closed: Arc::new(AtomicUsize::new(0)),
            }
        }
    }

    struct FakeCapture {
        reads: usize,
        fail_after_reads: Option<usize>,
        closed: Arc<AtomicUsize>,
    }

    impl AudioSource for FakeSource {
        fn devices(&self) -> Vec<Mic> {
            self.mics.clone()
        }

        fn open(&self, device_id: Option<&str>) -> Result<Box<dyn Capture>, CaptureError> {
            self.opened.lock().expect("opened").push(device_id.map(str::to_string));
            if let Some(error) = self.open_error {
                return Err(error);
            }
            Ok(Box::new(FakeCapture { reads: 0, fail_after_reads: self.fail_after_reads, closed: Arc::clone(&self.closed) }))
        }
    }

    impl Capture for FakeCapture {
        fn read(&mut self, out: &mut Vec<f32>) -> Result<(), CaptureError> {
            if self.fail_after_reads.is_some_and(|limit| self.reads >= limit) {
                return Err(CaptureError::Unavailable);
            }
            self.reads += 1;
            out.extend((0..1_600).map(|n| 0.1 * (n as f32 / 8.0).sin()));
            Ok(())
        }
    }

    impl Drop for FakeCapture {
        fn drop(&mut self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn resample_in_chunks(input: &[f32], from_rate: u32, chunk: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(from_rate);
        let mut out = Vec::new();
        for part in input.chunks(chunk) {
            resampler.push(part, &mut out);
        }
        out
    }

    #[test]
    fn repeated_recorded_chunks_keep_a_bounded_carry_and_a_stable_ring() {
        let mut resampler = Resampler::new(48_000);
        let mut decoded = Vec::new();
        let chunk: Vec<f32> = (0..480)
            .map(|n| (n as f32 / 48.0).sin())
            .collect();
        let started = std::time::Instant::now();
        for _ in 0..2_000 {
            resampler.push(&chunk, &mut decoded);
        }
        let elapsed = started.elapsed();
        let step = (48_000 / gcd(48_000, STT_SAMPLE_RATE)) as usize;
        assert!(
            resampler.carry.len() < step,
            "carry grew to {} (step {step})",
            resampler.carry.len()
        );
        assert_eq!(decoded.len(), 16_000 * 20);
        assert!(elapsed < std::time::Duration::from_secs(2), "resample soak took {elapsed:?}");

        let (writer, reader) = ring(16_000);
        let mut window = [0.0f32; 480];
        let dropped_at_start = reader.dropped();
        for _ in 0..2_000 {
            writer.push(chunk.iter().copied());
            while reader.drain(&mut window) == window.len() {}
        }
        assert_eq!(
            reader.dropped(),
            dropped_at_start,
            "a drained ring dropped samples across the soak"
        );
    }

    #[test]
    fn resampling_to_16k_keeps_exact_lengths_across_chunks() {
        let second_48k = vec![0.5f32; 48_000];
        for chunk in [1, 7, 480, 1000, 48_000] {
            let out = resample_in_chunks(&second_48k, 48_000, chunk);
            assert_eq!(out.len(), 16_000, "48 kHz in chunks of {chunk}");
            assert!(out.iter().all(|sample| (sample - 0.5).abs() < 1e-6));
        }
        let second_44k = vec![-0.25f32; 44_100];
        for chunk in [441, 512, 1024, 44_100] {
            assert_eq!(resample_in_chunks(&second_44k, 44_100, chunk).len(), 16_000, "44.1 kHz in chunks of {chunk}");
        }
        assert_eq!(resample_mono_averaged(&[0.0; 441], 44_100, 16_000).len(), 160);
        let already = [0.1f32, -0.2, 0.3];
        assert_eq!(resample_in_chunks(&already, 16_000, 2), already);
        assert_eq!(resample_mono_averaged(&already, 16_000, 16_000), already);
        assert_eq!(resample_mono_averaged(&already, 8_000, 16_000).len(), 6);
    }

    #[test]
    fn upsampling_8k_to_16k_preserves_length_dc_ramp_sine_and_chunk_continuity() {
        // 1. Exact output length & DC accuracy across arbitrary chunk sizes.
        let second_8k_dc = vec![0.42f32; 8_000];
        let single_dc = resample_mono_averaged(&second_8k_dc, 8_000, 16_000);
        assert_eq!(single_dc.len(), 16_000);
        assert!(single_dc.iter().all(|s| (s - 0.42).abs() < 1e-6));
        for chunk in [1, 7, 13, 160, 480, 1_000, 8_000] {
            let chunked = resample_in_chunks(&second_8k_dc, 8_000, chunk);
            assert_eq!(chunked.len(), 16_000, "8 kHz DC in chunks of {chunk}");
            assert_eq!(chunked, single_dc, "DC bit-exact across chunk size {chunk}");
        }

        // 2. Linear ramp accuracy: exact interpolated midpoints and exact chunk equivalence.
        let ramp: Vec<f32> = (0..100).map(|n| n as f32 * 0.01).collect();
        let up_ramp = resample_mono_averaged(&ramp, 8_000, 16_000);
        assert_eq!(up_ramp.len(), 200);
        // After the leading hold on sample 0, every sample k >= 1 follows 0.005 * (k - 1).
        assert!((up_ramp[0] - 0.0).abs() < 1e-6);
        for (k, &sample) in up_ramp.iter().enumerate().skip(1) {
            let expected = (k - 1) as f32 * 0.005;
            assert!(
                (sample - expected).abs() < 1e-5,
                "ramp sample {k}: got {sample}, expected {expected}"
            );
        }
        for chunk in [1, 3, 7, 17, 64, 100] {
            let chunked = resample_in_chunks(&ramp, 8_000, chunk);
            assert_eq!(chunked, up_ramp, "ramp continuity failed for chunk size {chunk}");
        }

        // 3. Sine wave accuracy (400 Hz at 8 kHz -> 400 Hz at 16 kHz, NOT 800 Hz chipmunk)
        //    plus multi-chunk boundary continuity (zero clicks/jumps across chunk edges).
        let freq = 400.0f32;
        let sine_8k: Vec<f32> = (0..8_000)
            .map(|n| (2.0 * std::f32::consts::PI * freq * n as f32 / 8_000.0).sin())
            .collect();
        let sine_16k = resample_mono_averaged(&sine_8k, 8_000, 16_000);
        assert_eq!(sine_16k.len(), 16_000);
        // Analytic comparison (accounting for the constant 1-sample causal linear-phase delay).
        let max_err = sine_16k
            .iter()
            .enumerate()
            .skip(1)
            .map(|(k, &s)| {
                let expected = (2.0 * std::f32::consts::PI * freq * (k - 1) as f32 / 16_000.0).sin();
                (s - expected).abs()
            })
            .fold(0.0f32, f32::max);
        assert!(max_err < 0.015, "400 Hz upsampled sine error too high: {max_err}");

        // Verify frequency via positive-going zero crossings (~400 crossings/sec, NOT ~800).
        let crossings = sine_16k.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!(
            (395..=405).contains(&crossings),
            "expected ~400 Hz zero crossings at 16 kHz, got {crossings}"
        );

        // Multi-chunk streaming MUST be bit-for-bit identical to single-shot (zero boundary click)
        // and consecutive deltas must stay bounded by the smooth sine slope.
        let max_slope = 2.0 * std::f32::consts::PI * freq / 16_000.0 + 1e-4;
        for chunk in [1, 7, 13, 160, 480, 1_000] {
            let chunked = resample_in_chunks(&sine_8k, 8_000, chunk);
            assert_eq!(chunked, sine_16k, "sine chunk continuity mismatch for chunk size {chunk}");
            let max_delta = chunked
                .windows(2)
                .map(|w| (w[1] - w[0]).abs())
                .fold(0.0f32, f32::max);
            assert!(
                max_delta <= max_slope,
                "chunk boundary click detected for chunk {chunk}: max_delta={max_delta} > {max_slope}"
            );
        }
    }

    #[test]
    fn upsampling_non_integer_ratio_11025_to_16k_preserves_exact_length_and_continuity() {
        let input: Vec<f32> = (0..11_025)
            .map(|n| (2.0 * std::f32::consts::PI * 500.0 * n as f32 / 11_025.0).sin())
            .collect();
        let whole = resample_mono_averaged(&input, 11_025, 16_000);
        assert_eq!(whole.len(), 16_000);
        for chunk in [1, 19, 256, 441, 1_024] {
            let chunked = resample_in_chunks(&input, 11_025, chunk);
            assert_eq!(chunked.len(), 16_000, "11.025 kHz -> 16 kHz in chunks of {chunk}");
            assert_eq!(chunked, whole, "11.025 kHz chunk continuity mismatch for chunk {chunk}");
        }
    }

    #[test]
    fn passthrough_16k_preserves_exact_samples_across_chunks() {
        let signal: Vec<f32> = (0..3_200)
            .map(|n| (2.0 * std::f32::consts::PI * 750.0 * n as f32 / 16_000.0).sin())
            .collect();
        assert_eq!(resample_mono_averaged(&signal, 16_000, 16_000), signal);
        for chunk in [1, 17, 160, 1_024, 3_200] {
            assert_eq!(resample_in_chunks(&signal, 16_000, chunk), signal);
        }
    }

    #[test]
    fn resampling_averages_away_content_above_8k() {
        // A 24 kHz tone at 48 kHz: point sampling would keep it at full scale.
        let tone: Vec<f32> = (0..4_800).map(|n| if n % 2 == 0 { 1.0 } else { -1.0 }).collect();
        let out = resample_mono_averaged(&tone, 48_000, 16_000);
        assert_eq!(out.len(), 1_600);
        assert!(out.iter().all(|sample| sample.abs() <= 0.34), "aliasing left in: {:?}", &out[..4]);
        // A 1 kHz tone (well inside speech) survives.
        let speech: Vec<f32> = (0..48_000)
            .map(|n| (2.0 * std::f32::consts::PI * 1_000.0 * n as f32 / 48_000.0).sin())
            .collect();
        let peak = resample_mono_averaged(&speech, 48_000, 16_000).into_iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.9, "1 kHz peak {peak}");
    }

    #[test]
    fn pcm16_is_little_endian_clamped_and_base64() {
        let bytes = pcm16_le(&[0.0, 1.0, -1.0, 0.5, 2.0, -3.0, f32::NAN, f32::INFINITY]);
        let values: Vec<i16> = bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect();
        assert_eq!(values, [0, 32_767, -32_767, 16_384, 32_767, -32_767, 0, 0]);
        assert_eq!(&bytes[2..4], &[0xff, 0x7f]);
        assert_eq!(pcm16_base64(&[0.0, 1.0]), "AAD/fw==");
        assert_eq!(pcm16_base64(&[]), "");
    }

    #[test]
    fn the_ring_keeps_order_across_wrap_and_drops_the_newest_when_full() {
        let (writer, reader) = ring(8);
        let mut out = [0.0f32; 8];
        writer.push([1.0, 2.0, 3.0, 4.0, 5.0].into_iter());
        assert_eq!(reader.drain(&mut out[..3]), 3);
        assert_eq!(&out[..3], &[1.0, 2.0, 3.0]);
        writer.push((6..=12).map(|n| n as f32));
        assert_eq!(reader.drain(&mut out), 8);
        assert_eq!(out, [4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]);
        assert_eq!(reader.dropped(), 1, "12.0 did not fit");
        assert_eq!(reader.drain(&mut out), 0);

        // Producer and consumer on two threads: every sample once, in order.
        let (writer, reader) = ring(64);
        let producer = std::thread::spawn(move || {
            for block in 0..200 {
                writer.push((0..16).map(|n| (block * 16 + n) as f32));
                std::thread::yield_now();
            }
        });
        let mut seen = Vec::new();
        let mut buffer = [0.0f32; 32];
        while seen.len() + reader.dropped() < 3_200 {
            let count = reader.drain(&mut buffer);
            seen.extend_from_slice(&buffer[..count]);
        }
        producer.join().expect("producer");
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "out of order");
        assert_eq!(seen.len() + reader.dropped(), 3_200);
    }

    #[test]
    fn the_level_follows_lites_meter_curve_and_falls_slowly() {
        assert_eq!(next_level(0, 0.0), 0);
        assert_eq!(next_level(0, 0.008), 0, "the floor is silence");
        assert_eq!(next_level(0, f32::NAN), 0);
        assert_eq!(next_level(0, 0.5), 1000, "the ceiling is full scale");
        let mid = next_level(0, 0.104);
        assert!((700..=710).contains(&mid), "{mid}: square root of a half");
        assert_eq!(next_level(1000, 0.0), 960, "it falls 40 a block");
        assert_eq!(next_level(1000, 0.104), 960);
        assert_eq!(next_level(500, 0.5), 1000, "it rises at once");
        assert_eq!(level(), 0.0, "no microphone open in tests");
    }

    #[test]
    fn capture_errors_name_their_codes() {
        assert_eq!(classify("Access is denied. (0x80070005)"), CaptureError::Denied);
        assert_eq!(classify("The requested device is no longer available."), CaptureError::Unavailable);
        assert_eq!(classify_audio_error(AudioError::Denied("privacy off".into())), CaptureError::Denied);
        assert_eq!(classify_audio_error(AudioError::Unavailable("missing".into())), CaptureError::Unavailable);
        assert_eq!(classify_audio_error(AudioError::DeviceLost("unplugged".into())), CaptureError::Unavailable);
        assert_eq!(classify_audio_error(AudioError::Unsupported("bad rate".into())), CaptureError::Unavailable);
        assert_eq!(CaptureError::Denied.code(), "mic_denied");
        assert_eq!(CaptureError::Unavailable.code(), "mic_unavailable");
        assert!(device_name_matches(" USB Headset ", "usb headset"));
        assert!(!device_name_matches("", "usb headset"));
    }
}
