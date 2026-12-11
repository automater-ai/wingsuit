// SPDX-License-Identifier: MPL-2.0
//! Talk back's voice: a first-in first-out queue of lines feeding one
//! playback thread. Each line goes to the speech worker's `tts` action
//! (Kokoro: model directory, voice, text), and the PCM16 WAV it answers plays
//! on the default output device at the device's rate.
//!
//! Speech never talks over dictation: a line waits while a take is listening
//! or transcribing, and one made while a take started waits for it to end
//! before it plays. A line the worker cannot make is dropped and the next one
//! goes on. At most [`MAX_QUEUED`] lines wait; the oldest go first. The
//! spoken text is never logged.

use crate::engine::Engine;
use crate::speak::NoticeKind;
use serde_json::json;
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

/// Lines waiting at most; a burst keeps the newest.
pub const MAX_QUEUED: usize = 20;
/// What Test speak says.
pub const TEST_LINE: &str = "This is how your agents will sound.";
/// How often a waiting line looks whether the take is over.
const TAKE_POLL: Duration = Duration::from_millis(50);

/// One line to speak.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: String,
    /// A Kokoro voice id.
    pub voice: String,
    /// 0 to 1.
    pub volume: f32,
    /// `<models dir>/kokoro-multi-lang-v1_0`
    pub model_dir: PathBuf,
}

/// Plays mono samples and returns when they are done. The real one is
/// [`CpalSink`]; tests bring a fake, so no test opens an audio device.
pub trait AudioSink: Send + Sync {
    fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String>;
}

/// No output (a host built for tests).
pub struct NoSink;

impl AudioSink for NoSink {
    fn play(&self, _: &[f32], _: u32, _: f32, _: &dyn Fn()) -> Result<(), String> {
        Err("no audio output".into())
    }
}

type OnPlayed = Arc<dyn Fn(Line, u64, u64) + Send + Sync>;

pub enum Caption<'a> {
    Playing { text: &'a str, duration_ms: u64, kind: NoticeKind },
    Finished { played: bool },
}

type OnCaption = Arc<dyn Fn(Caption<'_>, u64) + Send + Sync>;

struct QueuedLine {
    line: Line,
    agent: Option<(u64, NoticeKind)>,
}

struct Queue {
    lines: VecDeque<QueuedLine>,
    stop: bool,
}

struct Inner {
    queue: Mutex<Queue>,
    wake: Condvar,
    on_played: Mutex<Option<OnPlayed>>,
    on_caption: Mutex<Option<OnCaption>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The queue and its playback thread; dropping it stops the thread.
pub struct Speech {
    inner: Arc<Inner>,
}

impl Speech {
    /// `busy` is the dictation flag: set while a take is listening or
    /// transcribing.
    pub fn start(engine: Arc<Engine>, sink: Arc<dyn AudioSink>, busy: Arc<AtomicBool>) -> Self {
        let inner = Arc::new(Inner {
            queue: Mutex::new(Queue { lines: VecDeque::new(), stop: false }),
            wake: Condvar::new(),
            on_played: Mutex::default(),
            on_caption: Mutex::default(),
        });
        let thread_inner = Arc::clone(&inner);
        let spawned = thread::Builder::new()
            .name("mini-speech".into())
            .spawn(move || run(&thread_inner, &engine, &*sink, &busy));
        if let Err(error) = spawned {
            eprintln!("[mini] talk back: the playback thread did not start: {error}");
        }
        Self { inner }
    }

    /// Queues a line behind the others, dropping the oldest past the cap.
    pub fn say(&self, line: Line) {
        self.enqueue(line, None);
    }

    pub fn say_agent(&self, line: Line, generation: u64, kind: NoticeKind) {
        self.enqueue(line, Some((generation, kind)));
    }

    pub fn on_caption(&self, callback: OnCaption) {
        *lock(&self.inner.on_caption) = Some(callback);
    }

    pub fn on_played(&self, callback: OnPlayed) {
        *lock(&self.inner.on_played) = Some(callback);
    }

    fn enqueue(&self, line: Line, agent: Option<(u64, NoticeKind)>) {
        let mut queue = lock(&self.inner.queue);
        queue.lines.push_back(QueuedLine { line, agent });
        while queue.lines.len() > MAX_QUEUED {
            queue.lines.pop_front();
        }
        self.inner.wake.notify_all();
    }

    /// Drops every line still waiting (the one playing finishes).
    pub fn clear(&self) {
        lock(&self.inner.queue).lines.clear();
    }

    #[cfg(test)]
    pub fn queued(&self) -> usize {
        lock(&self.inner.queue).lines.len()
    }
}

impl Drop for Speech {
    fn drop(&mut self) {
        lock(&self.inner.queue).stop = true;
        self.inner.wake.notify_all();
    }
}

fn run(inner: &Inner, engine: &Engine, sink: &dyn AudioSink, busy: &AtomicBool) {
    while let Some(queued) = next(inner, busy) {
        match speak(inner, engine, sink, busy, &queued) {
            Ok(Some(duration_ms)) => {
                let callback = lock(&inner.on_played).clone();
                if let (Some((generation, _)), Some(callback)) = (queued.agent, callback) {
                    callback(queued.line, duration_ms, generation);
                }
            }
            Ok(None) => {}
            Err(_) => eprintln!("[mini] talk back: a line was not spoken"),
        }
    }
}

/// The oldest line once no take is running; `None` once stopped.
fn next(inner: &Inner, busy: &AtomicBool) -> Option<QueuedLine> {
    let mut queue = lock(&inner.queue);
    loop {
        if queue.stop {
            return None;
        }
        if !busy.load(Ordering::SeqCst) {
            if let Some(line) = queue.lines.pop_front() {
                return Some(line);
            }
        }
        queue = inner.wake.wait_timeout(queue, TAKE_POLL).unwrap_or_else(PoisonError::into_inner).0;
    }
}

fn speak(inner: &Inner, engine: &Engine, sink: &dyn AudioSink, busy: &AtomicBool, queued: &QueuedLine) -> Result<Option<u64>, String> {
    let line = &queued.line;
    let reply = engine
        .request(json!({
            "action": "tts",
            "modelDir": line.model_dir.to_string_lossy(),
            "voice": line.voice,
            "text": line.text,
        }))
        .map_err(|error| error.code().to_string())?;
    let wav = reply["wavBase64"].as_str().ok_or("the worker sent no audio")?;
    let wav = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, wav).map_err(|_| "the audio is not base64")?;
    let (samples, rate) = decode_wav(&wav)?;
    if samples.is_empty() {
        return Err("the worker sent empty audio".into());
    }
    // A take that started while the line was made goes first.
    while busy.load(Ordering::SeqCst) {
        if lock(&inner.queue).stop {
            return Ok(None);
        }
        thread::sleep(TAKE_POLL);
    }
    if lock(&inner.queue).stop {
        return Ok(None);
    }
    let duration_ms = samples.len() as u64 * 1_000 / u64::from(rate);
    let observer = queued.agent.zip(lock(&inner.on_caption).clone());
    let played = sink.play(&samples, rate, line.volume, &|| {
        if let Some(((generation, kind), callback)) = &observer {
            callback(Caption::Playing { text: &line.text, duration_ms, kind: *kind }, *generation);
        }
    });
    if let Some(((generation, _), callback)) = observer {
        callback(Caption::Finished { played: played.is_ok() }, generation);
    }
    played.map(|()| Some(duration_ms))
}

/// A PCM16 WAV as mono samples (channels averaged) and its sample rate.
pub(crate) fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, u32), &'static str> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("the audio is not a WAV");
    }
    let (mut format, mut data) = (None, None);
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]]) as usize;
        let body = &bytes[at + 8..(at + 8).saturating_add(size).min(bytes.len())];
        match &bytes[at..at + 4] {
            b"fmt " => format = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        at = at.saturating_add(8).saturating_add(size).saturating_add(size & 1);
    }
    let (Some(format), Some(data)) = (format.filter(|format| format.len() >= 16), data) else {
        return Err("the WAV has no format or data");
    };
    let word = |at: usize| u16::from_le_bytes([format[at], format[at + 1]]);
    let (tag, channels, bits) = (word(0), word(2) as usize, word(14));
    let rate = u32::from_le_bytes([format[4], format[5], format[6], format[7]]);
    if tag != 1 || bits != 16 || channels == 0 || rate == 0 {
        return Err("the WAV is not 16-bit PCM");
    }
    let samples = data
        .chunks_exact(2 * channels)
        .map(|frame| {
            let sum: f32 = frame.chunks_exact(2).map(|pcm| f32::from(i16::from_le_bytes([pcm[0], pcm[1]])) / 32_768.0).sum();
            sum / channels as f32
        })
        .collect();
    Ok((samples, rate))
}

/// Linear interpolation from `from` Hz to `to` Hz.
pub(crate) fn resample(samples: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || samples.is_empty() || from == 0 || to == 0 {
        return samples.to_vec();
    }
    let length = (samples.len() as u64 * u64::from(to) / u64::from(from)) as usize;
    let step = f64::from(from) / f64::from(to);
    let last = samples.len() - 1;
    (0..length)
        .map(|index| {
            let position = index as f64 * step;
            let (whole, part) = (position as usize, position.fract() as f32);
            let (a, b) = (samples[whole.min(last)], samples[(whole + 1).min(last)]);
            a + (b - a) * part
        })
        .collect()
}

/// The default output device through cpal (WASAPI, CoreAudio, ALSA),
/// forked from Lite's cue player. The stream is built, played and dropped on
/// the calling thread (`cpal::Stream` is not `Send` on Windows).
pub struct CpalSink;

impl AudioSink for CpalSink {
    fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let device = cpal::default_host().default_output_device().ok_or("no output device")?;
        let config = device.default_output_config().map_err(|error| format!("output config: {error}"))?;
        let rate = config.sample_rate().0;
        let channels = usize::from(config.channels().max(1));
        let volume = volume.clamp(0.0, 1.0);
        let samples: Arc<Vec<f32>> =
            Arc::new(resample(samples, sample_rate, rate).into_iter().map(|sample| (sample * volume).clamp(-1.0, 1.0)).collect());

        if samples.is_empty() {
            return Err("no output samples".into());
        }
        let playback = Arc::new(Playback {
            started: Instant::now(), ends_us: AtomicU64::new(0), failed: AtomicBool::new(false),
        });
        let stream_config = config.config();
        let (feed, state) = (Arc::clone(&samples), Arc::clone(&playback));
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => output::<f32>(&device, &stream_config, channels, feed, state, |value| value),
            cpal::SampleFormat::I16 => {
                output::<i16>(&device, &stream_config, channels, feed, state, |value| (value * 32_767.0) as i16)
            }
            cpal::SampleFormat::U16 => {
                output::<u16>(&device, &stream_config, channels, feed, state, |value| (value * 32_767.0 + 32_768.0) as u16)
            }
            other => Err(format!("unsupported output format {other:?}")),
        }?;
        stream.play().map_err(|error| format!("output start: {error}"))?;
        started();
        let length = Duration::from_secs_f64(samples.len() as f64 / f64::from(rate.max(1)));
        let deadline = Instant::now() + length + Duration::from_secs(2);
        while !playback.failed.load(Ordering::Relaxed) && Instant::now() < deadline {
            let ends_us = playback.ends_us.load(Ordering::Acquire);
            if ends_us > 0 && playback.started.elapsed() >= Duration::from_micros(ends_us) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("output did not finish".into())
    }
}

struct Playback {
    started: Instant,
    /// Microseconds from `started` to the estimated end on the output device.
    /// Zero until the callback that sends the final sample.
    ends_us: AtomicU64,
    failed: AtomicBool,
}

fn output<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    samples: Arc<Vec<f32>>,
    playback: Arc<Playback>,
    convert: fn(f32) -> T,
) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + Send + 'static,
{
    use cpal::traits::DeviceTrait;
    let rate = config.sample_rate.0;
    let error_state = Arc::clone(&playback);
    let mut cursor = 0;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let before = cursor;
                for frame in data.chunks_mut(channels) {
                    let value = convert(samples.get(cursor).copied().unwrap_or(0.0));
                    frame.fill(value);
                    cursor += usize::from(cursor < samples.len());
                }
                if before < samples.len() && cursor == samples.len() {
                    let timestamp = info.timestamp();
                    let lead = timestamp.playback.duration_since(&timestamp.callback)
                        .unwrap_or(Duration::from_millis(80));
                    let audio = Duration::from_secs_f64((cursor - before) as f64 / f64::from(rate));
                    let end = playback.started.elapsed() + lead + audio;
                    playback.ends_us.store(end.as_micros() as u64, Ordering::Release);
                }
            },
            move |_| error_state.failed.store(true, Ordering::Relaxed),
            None,
        )
        .map_err(|error| format!("output stream: {error}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        engine::tests::fake_engine,
        engine::{IDLE_STOP, REPLY_TIMEOUT},
        paths::tests::Scratch,
    };
    use serde_json::Value;
    use std::fs;

    /// Records what it would play; never opens a device.
    #[derive(Default)]
    pub(crate) struct FakeSink {
        pub played: Mutex<Vec<(usize, u32, f32)>>,
    }

    impl FakeSink {
        pub(crate) fn played(&self) -> Vec<(usize, u32, f32)> {
            lock(&self.played).clone()
        }

        pub(crate) fn wait_for(&self, count: usize) -> Vec<(usize, u32, f32)> {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let played = self.played();
                if played.len() >= count {
                    return played;
                }
                assert!(Instant::now() < deadline, "only {} of {count} lines played", played.len());
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl AudioSink for FakeSink {
        fn play(&self, samples: &[f32], sample_rate: u32, volume: f32, started: &dyn Fn()) -> Result<(), String> {
            started();
            lock(&self.played).push((samples.len(), sample_rate, volume));
            Ok(())
        }
    }

    struct Rig {
        _scratch: Scratch,
        log: PathBuf,
        speech: Speech,
        sink: Arc<FakeSink>,
        busy: Arc<AtomicBool>,
    }

    impl Rig {
        fn new(label: &str, env: &[(&str, &str)]) -> Self {
            let scratch = Scratch::new(label);
            let log = scratch.0.join("engine.jsonl");
            let mut worker_env = vec![("FAKE_VOICE_LOG", log.to_str().expect("utf-8"))];
            worker_env.extend_from_slice(env);
            let engine = Arc::new(fake_engine(&worker_env, IDLE_STOP, REPLY_TIMEOUT));
            let (sink, busy) = (Arc::new(FakeSink::default()), Arc::new(AtomicBool::new(false)));
            let speech = Speech::start(engine, Arc::clone(&sink) as Arc<dyn AudioSink>, Arc::clone(&busy));
            Self { _scratch: scratch, log, speech, sink, busy }
        }

        fn requests(&self) -> Vec<Value> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).expect("log line"))
                .collect()
        }
    }

    /// The fake worker answers 100 samples a character at 24 kHz.
    fn line(text: &str, volume: f32) -> Line {
        Line { text: text.into(), voice: "bf_emma".into(), volume, model_dir: PathBuf::from("/models/kokoro-multi-lang-v1_0") }
    }

    #[test]
    fn lines_play_in_order_through_the_worker() {
        let rig = Rig::new("speech-order", &[]);
        rig.speech.say(line("one", 1.0));
        rig.speech.say(line("three", 0.5));
        rig.speech.say(line("seventeen", 0.0));
        assert_eq!(rig.sink.wait_for(3), [(300, 24_000, 1.0), (500, 24_000, 0.5), (900, 24_000, 0.0)]);
        let requests = rig.requests();
        assert!(requests.iter().all(|request| request["action"] == "tts"
            && request["voice"] == "bf_emma"
            && request["modelDir"] == "/models/kokoro-multi-lang-v1_0"));
        assert_eq!(requests.len(), 3);
    }

    #[test]
    fn speech_waits_while_a_take_runs_and_starts_after_it() {
        let rig = Rig::new("speech-take", &[("FAKE_VOICE_TTS_MS", "300")]);
        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.say(line("hello", 1.0));
        thread::sleep(Duration::from_millis(400));
        assert!(rig.requests().is_empty(), "the worker is not even asked during a take");
        rig.busy.store(false, Ordering::SeqCst);
        assert_eq!(rig.sink.wait_for(1), [(500, 24_000, 1.0)]);

        // A take that starts while a line is being made: the line waits for it.
        rig.speech.say(line("again", 1.0));
        let deadline = Instant::now() + Duration::from_secs(5);
        while rig.requests().len() < 2 {
            assert!(Instant::now() < deadline, "the second line never reached the worker");
            thread::sleep(Duration::from_millis(5));
        }
        rig.busy.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(rig.sink.played().len(), 1, "made, but not played over the take");
        rig.busy.store(false, Ordering::SeqCst);
        assert_eq!(rig.sink.wait_for(2).len(), 2);
    }

    #[test]
    fn a_line_the_worker_cannot_make_is_dropped_and_the_next_one_plays() {
        let rig = Rig::new("speech-fail", &[]);
        let (completion, played) = std::sync::mpsc::channel();
        let (caption, captions) = std::sync::mpsc::channel();
        rig.speech.on_caption(Arc::new(move |event, _| {
            let text = match event {
                Caption::Playing { text, kind: NoticeKind::Message, .. } => text.to_owned(),
                Caption::Finished { played: true } => "finished".to_owned(),
                _ => panic!("unexpected playback event"),
            };
            caption.send(text).expect("caption");
        }));
        rig.speech.on_played(Arc::new(move |line, _, _| completion.send(line.text).expect("completion")));
        rig.speech.say_agent(line("one", 1.0), 0, NoticeKind::Message);
        rig.speech.say_agent(line("[fail] two", 1.0), 0, NoticeKind::Message);
        rig.speech.say_agent(line("three", 1.0), 0, NoticeKind::Message);
        assert_eq!(rig.sink.wait_for(2), [(300, 24_000, 1.0), (500, 24_000, 1.0)]);
        assert_eq!(played.recv_timeout(Duration::from_secs(5)).expect("first line"), "one");
        assert_eq!(played.recv_timeout(Duration::from_secs(5)).expect("next line"), "three");
        assert_eq!(captions.try_iter().collect::<Vec<_>>(), ["one", "finished", "three", "finished"]);
        assert_eq!(rig.sink.played().len(), 2);
        assert_eq!(rig.requests().len(), 3);
    }

    #[test]
    fn only_the_newest_twenty_lines_wait() {
        let rig = Rig::new("speech-cap", &[]);
        rig.busy.store(true, Ordering::SeqCst);
        for length in 1..=25 {
            rig.speech.say(line(&"x".repeat(length), 1.0));
        }
        assert_eq!(rig.speech.queued(), MAX_QUEUED);
        rig.busy.store(false, Ordering::SeqCst);
        let played: Vec<usize> = rig.sink.wait_for(20).into_iter().map(|(samples, _, _)| samples).collect();
        assert_eq!(played, (6..=25).map(|length| length * 100).collect::<Vec<_>>());

        rig.busy.store(true, Ordering::SeqCst);
        rig.speech.say(line("dropped", 1.0));
        rig.speech.clear();
        rig.busy.store(false, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(rig.sink.played().len(), 20, "a cleared line never plays");
    }

    #[test]
    fn a_pcm16_wav_decodes_to_mono_and_anything_else_is_refused() {
        let wav = |channels: u16, bits: u16, frames: &[i16]| {
            let data: Vec<u8> = frames.iter().flat_map(|sample| sample.to_le_bytes()).collect();
            let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
            bytes.extend_from_slice(b"LIST\x03\0\0\0abc\0"); // an odd-sized chunk to skip
            bytes.extend_from_slice(b"fmt \x10\0\0\0\x01\0");
            bytes.extend_from_slice(&channels.to_le_bytes());
            bytes.extend_from_slice(&22_050u32.to_le_bytes());
            bytes.extend_from_slice(&0u32.to_le_bytes());
            bytes.extend_from_slice(&0u16.to_le_bytes());
            bytes.extend_from_slice(&bits.to_le_bytes());
            bytes.extend_from_slice(b"data");
            bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
            bytes.extend_from_slice(&data);
            bytes
        };
        let (mono, rate) = decode_wav(&wav(1, 16, &[0, 16_384, -32_768])).expect("mono");
        assert_eq!((mono, rate), (vec![0.0, 0.5, -1.0], 22_050));
        let (stereo, _) = decode_wav(&wav(2, 16, &[16_384, 0, -16_384, -16_384])).expect("stereo");
        assert_eq!(stereo, [0.25, -0.5]);
        assert!(decode_wav(&wav(1, 8, &[0])).is_err());
        assert!(decode_wav(b"RIFF\0\0\0\0WAVE").is_err());
        assert!(decode_wav(b"not a wav at all").is_err());
        assert!(decode_wav(b"").is_err());
    }

    #[test]
    fn resampling_keeps_the_ends_and_scales_the_length() {
        let up = resample(&[0.0, 1.0, 0.0], 24_000, 48_000);
        assert_eq!(up, [0.0, 0.5, 1.0, 0.5, 0.0, 0.0]);
        assert_eq!(resample(&[0.1, 0.2], 48_000, 48_000), [0.1, 0.2]);
        assert_eq!(resample(&vec![0.0; 24_000], 24_000, 44_100).len(), 44_100);
        assert!(resample(&[], 24_000, 48_000).is_empty());
    }
}
