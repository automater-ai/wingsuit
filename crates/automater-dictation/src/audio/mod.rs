// SPDX-License-Identifier: Apache-2.0
//! First-party, zero-external-crate audio I/O engine for Automater apps.
//!
//! Replaces third-party audio abstractions with direct native OS backends:
//! - **Windows**: WASAPI via direct COM vtables (`ole32` + `kernel32`), with
//!   strict per-call/per-thread COM lifetime hygiene so no global enumerator
//!   can outlive `MMDevApi.dll`.
//! - **macOS**: CoreAudio HAL property enumeration (never opens an input
//!   `AudioUnit` while listing devices or playing output) + AudioToolbox
//!   `AudioQueue` streaming.
//! - **Linux**: Dynamic `dlopen("libasound.so.2")` ALSA PCM backend, routing
//!   smoothly through PipeWire-ALSA, PulseAudio-ALSA, or raw ALSA, and
//!   degrading cleanly to `Unavailable` / empty lists on headless systems.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod stub;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
use stub as backend;
#[cfg(windows)]
use windows as backend;

/// Metadata describing an audio input or output endpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioDeviceInfo {
    /// OS-specific device identifier (WASAPI endpoint ID, CoreAudio UID, ALSA PCM name).
    pub id: String,
    /// Human-readable device name suitable for UI pickers.
    pub name: String,
    /// True when this endpoint is the current OS default for its direction.
    pub is_default: bool,
}

/// Active sample rate and channel count negotiated for an opened stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioStreamConfig {
    pub sample_rate: u32,
    pub channels: u16,
}

/// Errors produced while probing, opening, or streaming audio.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioError {
    /// No matching device exists, or the OS audio stack could not open it.
    Unavailable(String),
    /// The OS denied microphone or audio access (e.g. Windows `E_ACCESSDENIED`
    /// `0x80070005` or macOS microphone privacy refusal).
    Denied(String),
    /// An active stream lost its audio device (unplugged, driver reset, service stopped).
    DeviceLost(String),
    /// The requested sample format, sample rate, or channel layout is unsupported.
    Unsupported(String),
}

impl AudioError {
    /// Returns `true` if this error represents an OS permission/privacy refusal.
    pub fn is_denied(&self) -> bool {
        matches!(self, Self::Denied(_))
    }
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(msg) if msg.is_empty() => f.write_str("audio device unavailable"),
            Self::Unavailable(msg) => write!(f, "audio device unavailable: {msg}"),
            Self::Denied(msg) if msg.is_empty() => f.write_str("audio permission denied"),
            Self::Denied(msg) => write!(f, "audio permission denied: {msg}"),
            Self::DeviceLost(msg) if msg.is_empty() => f.write_str("audio device lost"),
            Self::DeviceLost(msg) => write!(f, "audio device lost: {msg}"),
            Self::Unsupported(msg) if msg.is_empty() => f.write_str("unsupported audio configuration"),
            Self::Unsupported(msg) => write!(f, "unsupported audio configuration: {msg}"),
        }
    }
}

impl std::error::Error for AudioError {}

thread_local! {
    static IN_AUDIO_CALLBACK: Cell<bool> = const { Cell::new(false) };
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) struct CallbackGuard {
    prev: bool,
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        IN_AUDIO_CALLBACK.with(|flag| flag.set(self.prev));
    }
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn enter_audio_callback() -> CallbackGuard {
    let prev = IN_AUDIO_CALLBACK.with(|flag| flag.replace(true));
    CallbackGuard { prev }
}

pub(crate) fn in_audio_callback() -> bool {
    IN_AUDIO_CALLBACK.with(Cell::get)
}

pub(crate) struct StreamHandle {
    config: AudioStreamConfig,
    stop_flag: Arc<AtomicBool>,
    wake: Option<Box<dyn Fn() + Send>>,
    worker: Option<JoinHandle<()>>,
}

impl StreamHandle {
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
    pub(crate) fn new(
        config: AudioStreamConfig,
        stop_flag: Arc<AtomicBool>,
        wake: Option<Box<dyn Fn() + Send>>,
        worker: JoinHandle<()>,
    ) -> Self {
        Self {
            config,
            stop_flag,
            wake,
            worker: Some(worker),
        }
    }

    pub(crate) fn config(&self) -> AudioStreamConfig {
        self.config
    }

    pub(crate) fn stop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(wake) = &self.wake {
            wake();
        }
        if let Some(worker) = self.worker.take() {
            if worker.thread().id() != thread::current().id() && !in_audio_callback() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An active audio input (microphone) stream.
///
/// `InputStream` is [`Send`]. Dropping it cleanly stops capture and joins the
/// worker thread without deadlocking.
pub struct InputStream {
    inner: StreamHandle,
}

impl InputStream {
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
    pub(crate) fn from_handle(inner: StreamHandle) -> Self {
        Self { inner }
    }

    /// Returns the negotiated sample rate and channel count of this stream.
    pub fn config(&self) -> AudioStreamConfig {
        self.inner.config()
    }

    /// Stops capture early and joins the worker thread (idempotent).
    pub fn stop(&mut self) {
        self.inner.stop();
    }
}

impl fmt::Debug for InputStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputStream")
            .field("config", &self.inner.config())
            .finish()
    }
}

/// An active audio output (speaker/headphones) stream.
///
/// `OutputStream` is [`Send`]. Dropping it cleanly stops playback and joins the
/// worker thread without deadlocking.
pub struct OutputStream {
    inner: StreamHandle,
}

impl OutputStream {
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
    pub(crate) fn from_handle(inner: StreamHandle) -> Self {
        Self { inner }
    }

    /// Returns the negotiated sample rate and channel count of this stream.
    pub fn config(&self) -> AudioStreamConfig {
        self.inner.config()
    }

    /// Stops playback early and joins the worker thread (idempotent).
    pub fn stop(&mut self) {
        self.inner.stop();
    }
}

impl fmt::Debug for OutputStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputStream")
            .field("config", &self.inner.config())
            .finish()
    }
}

// Compile-time Send guarantee for both stream handles across all targets.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<InputStream>();
    assert_send::<OutputStream>();
};

/// Case-insensitive, whitespace-trimmed device name matching consistent across
/// Automater Mini and Automater Lite.
pub fn device_name_matches(preferred: &str, candidate: &str) -> bool {
    let preferred = preferred.trim();
    let candidate = candidate.trim();
    !preferred.is_empty()
        && !candidate.is_empty()
        && (preferred == candidate || preferred.eq_ignore_ascii_case(candidate))
}

pub(crate) fn sort_devices(devices: &mut Vec<AudioDeviceInfo>) {
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    // Deduplicate identical IDs while preserving the default-first ordering.
    let mut seen = Vec::with_capacity(devices.len());
    devices.retain(|dev| {
        if seen.iter().any(|id: &String| id == &dev.id) {
            false
        } else {
            seen.push(dev.id.clone());
            true
        }
    });
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum DeviceSelection {
    Default,
    Specific(AudioDeviceInfo),
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn resolve_device(
    devices: &[AudioDeviceInfo],
    requested: Option<&str>,
    allow_default_fallback: bool,
    kind: &str,
) -> Result<DeviceSelection, AudioError> {
    let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DeviceSelection::Default);
    };

    if let Some(found) = devices
        .iter()
        .find(|d| d.id == req)
        .or_else(|| devices.iter().find(|d| d.name.trim() == req))
        .or_else(|| devices.iter().find(|d| device_name_matches(req, &d.name)))
        .or_else(|| devices.iter().find(|d| device_name_matches(req, &d.id)))
    {
        return Ok(DeviceSelection::Specific(found.clone()));
    }

    if allow_default_fallback {
        Ok(DeviceSelection::Default)
    } else {
        Err(AudioError::Unavailable(format!(
            "{kind} device not found: {req}"
        )))
    }
}

/// Enumerates active audio input devices, placing the default device first when present.
pub fn list_input_devices() -> Vec<AudioDeviceInfo> {
    let mut devices = backend::list_input_devices();
    sort_devices(&mut devices);
    devices
}

/// Returns the current default audio input device, if available.
pub fn default_input_device() -> Option<AudioDeviceInfo> {
    backend::default_input_device()
}

/// Enumerates active audio output devices, placing the default device first when present.
pub fn list_output_devices() -> Vec<AudioDeviceInfo> {
    let mut devices = backend::list_output_devices();
    sort_devices(&mut devices);
    devices
}

/// Returns the current default audio output device, if available.
pub fn default_output_device() -> Option<AudioDeviceInfo> {
    backend::default_output_device()
}

/// Returns `true` when the system has an available default audio output device.
pub fn has_default_output_device() -> bool {
    backend::default_output_device().is_some()
}

/// Opens an audio input stream delivering interleaved `f32` samples in `[-1.0, 1.0]`.
///
/// When `device_name` is `Some` and does not match any active device, falls back
/// to the system default input device (matching Automater Mini & Lite preferences).
/// For strict lookup that returns [`AudioError::Unavailable`] when a requested
/// device is absent, use [`open_input_stream_with_fallback`] with
/// `allow_default_fallback = false`.
pub fn open_input_stream<F, E>(
    device_name: Option<&str>,
    on_samples: F,
    on_error: E,
) -> Result<(InputStream, AudioStreamConfig), AudioError>
where
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    open_input_stream_with_fallback(device_name, true, on_samples, on_error)
}

/// Opens an audio input stream with explicit fallback policy when `device_name`
/// does not match any currently connected device.
pub fn open_input_stream_with_fallback<F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    on_samples: F,
    on_error: E,
) -> Result<(InputStream, AudioStreamConfig), AudioError>
where
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    open_input_stream_with_config(
        device_name,
        allow_default_fallback,
        move |_cfg| on_samples,
        on_error,
    )
}

/// Opens an audio input stream where `make_samples` receives the negotiated
/// [`AudioStreamConfig`] before the first audio callback fires.
pub fn open_input_stream_with_config<M, F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    make_samples: M,
    on_error: E,
) -> Result<(InputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    backend::open_input_stream(device_name, allow_default_fallback, make_samples, on_error)
}

/// Opens an audio output stream consuming interleaved `f32` samples in `[-1.0, 1.0]`.
///
/// `preferred_rate` and `preferred_channels` are hints; callers should inspect
/// the returned [`AudioStreamConfig`] for the actual hardware rate and channel count.
/// When `device_name` is `Some` and absent, falls back to the default output device.
/// Use [`open_output_stream_with_fallback`] for strict lookup.
pub fn open_output_stream<F, E>(
    device_name: Option<&str>,
    preferred_rate: Option<u32>,
    preferred_channels: Option<u16>,
    fill_buffer: F,
    on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    open_output_stream_with_fallback(
        device_name,
        true,
        preferred_rate,
        preferred_channels,
        fill_buffer,
        on_error,
    )
}

/// Opens an audio output stream with explicit fallback policy when `device_name`
/// does not match any active output device.
pub fn open_output_stream_with_fallback<F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    preferred_rate: Option<u32>,
    preferred_channels: Option<u16>,
    fill_buffer: F,
    on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    open_output_stream_with_config(
        device_name,
        allow_default_fallback,
        preferred_rate,
        preferred_channels,
        move |_cfg| fill_buffer,
        on_error,
    )
}

/// Opens an audio output stream where `make_fill` receives the negotiated
/// [`AudioStreamConfig`] before the first hardware buffer is filled.
pub fn open_output_stream_with_config<M, F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    preferred_rate: Option<u32>,
    preferred_channels: Option<u16>,
    make_fill: M,
    on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    backend::open_output_stream(
        device_name,
        allow_default_fallback,
        preferred_rate,
        preferred_channels,
        make_fill,
        on_error,
    )
}

/// Plays interleaved `f32` audio on the default output device and blocks until
/// playback finishes. Automatically resamples and adapts channel count to the
/// hardware output configuration.
pub fn play_f32_blocking(
    samples: &[f32],
    sample_rate: u32,
    channels: u16,
) -> Result<(), AudioError> {
    let never_cancel = AtomicBool::new(false);
    play_f32_cancellable(samples, sample_rate, channels, &never_cancel)
}

fn build_playback_feeder(
    source: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    cfg: AudioStreamConfig,
    started: Instant,
    drain_end_us: Arc<AtomicU64>,
    empty_prepared: Arc<AtomicBool>,
) -> impl FnMut(&mut [f32]) + Send + 'static {
    let prepared = prepare_playback_samples(&source, sample_rate, channels, cfg);
    let mut cursor = 0usize;
    let total_samples = prepared.len();
    let rate = cfg.sample_rate.max(1);
    let out_ch = usize::from(cfg.channels.max(1));

    if total_samples == 0 {
        empty_prepared.store(true, Ordering::Release);
        drain_end_us.store(1, Ordering::Release);
    }

    move |out: &mut [f32]| {
        if total_samples == 0 {
            out.fill(0.0);
            drain_end_us.store(1, Ordering::Release);
            return;
        }
        if cursor >= total_samples {
            out.fill(0.0);
            return;
        }
        let remaining = total_samples - cursor;
        let to_copy = out.len().min(remaining);
        out[..to_copy].copy_from_slice(&prepared[cursor..cursor + to_copy]);
        if to_copy < out.len() {
            out[to_copy..].fill(0.0);
        }
        cursor += to_copy;
        if cursor >= total_samples {
            let chunk_frames = to_copy / out_ch;
            let chunk_dur = Duration::from_secs_f64(chunk_frames as f64 / f64::from(rate));
            // Cover typical shared-mode OS buffer tail (WASAPI / CoreAudio / ALSA).
            let tail = Duration::from_millis(120);
            let end = started.elapsed() + chunk_dur + tail;
            let end_us = end.as_micros().min(u128::from(u64::MAX)) as u64;
            drain_end_us.store(end_us.max(1), Ordering::Release);
        }
    }
}

/// Plays interleaved `f32` audio on the default output device, stopping promptly
/// and returning `Ok(())` if `cancel` becomes `true`.
pub fn play_f32_cancellable(
    samples: &[f32],
    sample_rate: u32,
    channels: u16,
    cancel: &AtomicBool,
) -> Result<(), AudioError> {
    if sample_rate == 0 || channels == 0 {
        return Err(AudioError::Unsupported(format!(
            "invalid playback parameters: sample_rate={sample_rate}, channels={channels}"
        )));
    }
    if cancel.load(Ordering::Acquire) || samples.len() < usize::from(channels) {
        return Ok(());
    }

    let source = samples.to_vec();
    let started = Instant::now();
    // Microseconds since `started` after which the final audio frame has cleared
    // the hardware output buffer (`0` until the last sample is queued).
    let drain_end_us = Arc::new(AtomicU64::new(0));
    let empty_prepared = Arc::new(AtomicBool::new(false));
    let stream_error: Arc<Mutex<Option<AudioError>>> = Arc::new(Mutex::new(None));

    let drain_for_cb = Arc::clone(&drain_end_us);
    let empty_for_cb = Arc::clone(&empty_prepared);
    let err_for_cb = Arc::clone(&stream_error);

    let (mut stream, actual_cfg) = open_output_stream_with_config(
        None,
        true,
        Some(sample_rate),
        Some(channels),
        move |cfg| {
            build_playback_feeder(
                source,
                sample_rate,
                channels,
                cfg,
                started,
                drain_for_cb,
                empty_for_cb,
            )
        },
        move |err| {
            if let Ok(mut slot) = err_for_cb.lock() {
                if slot.is_none() {
                    *slot = Some(err);
                }
            }
        },
    )?;

    if empty_prepared.load(Ordering::Acquire) {
        stream.stop();
        return Ok(());
    }

    let input_frames = samples.len() / usize::from(channels);
    let audio_dur = Duration::from_secs_f64(input_frames as f64 / f64::from(sample_rate));
    let _ = actual_cfg;
    let deadline = Instant::now() + audio_dur + Duration::from_secs(3);

    let result = loop {
        if cancel.load(Ordering::Acquire) || empty_prepared.load(Ordering::Acquire) {
            break Ok(());
        }
        if let Ok(mut slot) = stream_error.lock() {
            if let Some(err) = slot.take() {
                break Err(err);
            }
        }
        let end_us = drain_end_us.load(Ordering::Acquire);
        if end_us > 0 && started.elapsed() >= Duration::from_micros(end_us) {
            break Ok(());
        }
        if Instant::now() >= deadline {
            break Err(AudioError::DeviceLost(
                "audio output playback timed out waiting for hardware drain".into(),
            ));
        }
        thread::sleep(Duration::from_millis(8));
    };

    stream.stop();
    result
}

pub(crate) fn prepare_playback_samples(
    samples: &[f32],
    from_rate: u32,
    from_channels: u16,
    target: AudioStreamConfig,
) -> Vec<f32> {
    let sanitized: Vec<f32> = samples
        .iter()
        .map(|&s| if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 })
        .collect();
    let resampled = if from_channels <= 1 {
        linear_resample(&sanitized, from_rate, target.sample_rate)
    } else {
        linear_resample_interleaved(&sanitized, from_channels, from_rate, target.sample_rate)
    };
    let mut adapted = adapt_channels(&resampled, from_channels.max(1), target.channels.max(1));
    for sample in &mut adapted {
        *sample = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
    }
    adapted
}

// ---------------------------------------------------------------------------
// Pure Sample Conversion & DSP Helpers
// ---------------------------------------------------------------------------

/// Converts an unsigned 8-bit PCM sample (`0..=255`, center `128`) to `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn pcm_u8_to_f32(sample: u8) -> f32 {
    (f32::from(sample) - 128.0) / 128.0
}

/// Converts a signed 16-bit PCM sample to `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn pcm_i16_to_f32(sample: i16) -> f32 {
    f32::from(sample) / 32_768.0
}

/// Converts a signed 24-bit little-endian PCM sample (`[u8; 3]`) to `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn pcm_i24_le_to_f32(bytes: [u8; 3]) -> f32 {
    let raw = i32::from(bytes[0]) | (i32::from(bytes[1]) << 8) | (i32::from(bytes[2]) << 16);
    // Arithmetic shift right sign-extends bit 23 through bit 31.
    let signed = (raw << 8) >> 8;
    signed as f32 / 8_388_608.0
}

/// Converts a signed 32-bit PCM sample to `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn pcm_i32_to_f32(sample: i32) -> f32 {
    (f64::from(sample) / 2_147_483_648.0) as f32
}

/// Converts an unsigned 16-bit PCM sample (`0..=65535`, center `32768`) to `f32` in `[-1.0, 1.0]`.
#[inline]
pub fn pcm_u16_to_f32(sample: u16) -> f32 {
    (f32::from(sample) - 32_768.0) / 32_768.0
}

/// Converts an `f32` sample in `[-1.0, 1.0]` to unsigned 8-bit PCM (NaN/inf -> `128`).
#[inline]
pub fn f32_to_pcm_u8(sample: f32) -> u8 {
    if !sample.is_finite() {
        return 128;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 127.0 + 128.0).round().clamp(0.0, 255.0) as u8
}

/// Converts an `f32` sample in `[-1.0, 1.0]` to signed 16-bit PCM (NaN/inf -> `0`).
#[inline]
pub fn f32_to_pcm_i16(sample: f32) -> i16 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32_767.0).round() as i16
}

/// Converts an `f32` sample in `[-1.0, 1.0]` to signed 24-bit little-endian PCM (NaN/inf -> `[0, 0, 0]`).
#[inline]
pub fn f32_to_pcm_i24_le(sample: f32) -> [u8; 3] {
    if !sample.is_finite() {
        return [0, 0, 0];
    }
    let clamped = f64::from(sample.clamp(-1.0, 1.0));
    let val = (clamped * 8_388_607.0).round() as i32;
    let le = val.to_le_bytes();
    [le[0], le[1], le[2]]
}

/// Converts an `f32` sample in `[-1.0, 1.0]` to signed 32-bit PCM (NaN/inf -> `0`).
#[inline]
pub fn f32_to_pcm_i32(sample: f32) -> i32 {
    if !sample.is_finite() {
        return 0;
    }
    let clamped = f64::from(sample.clamp(-1.0, 1.0));
    (clamped * 2_147_483_647.0).round() as i32
}

/// Converts an `f32` sample in `[-1.0, 1.0]` to unsigned 16-bit PCM (NaN/inf -> `32768`).
#[inline]
pub fn f32_to_pcm_u16(sample: f32) -> u16 {
    if !sample.is_finite() {
        return 32_768;
    }
    let clamped = sample.clamp(-1.0, 1.0);
    (clamped * 32_767.0 + 32_768.0).round().clamp(0.0, 65_535.0) as u16
}

/// Folds interleaved multi-channel `f32` samples down to mono by averaging each frame.
pub fn mix_to_mono(interleaved: &[f32], channels: u16) -> Vec<f32> {
    if channels == 0 || interleaved.is_empty() {
        return Vec::new();
    }
    if channels == 1 {
        return interleaved.to_vec();
    }
    let ch = usize::from(channels);
    let mut out = Vec::with_capacity(interleaved.len().div_ceil(ch));
    for frame in interleaved.chunks(ch) {
        let sum: f32 = frame.iter().copied().sum();
        out.push(sum / frame.len() as f32);
    }
    out
}

/// Adapts interleaved `f32` audio from `from_channels` to `to_channels`.
pub fn adapt_channels(interleaved: &[f32], from_channels: u16, to_channels: u16) -> Vec<f32> {
    if from_channels == 0 || to_channels == 0 || interleaved.is_empty() {
        return Vec::new();
    }
    if from_channels == to_channels {
        return interleaved.to_vec();
    }
    if to_channels == 1 {
        return mix_to_mono(interleaved, from_channels);
    }
    let src_ch = usize::from(from_channels);
    let dst_ch = usize::from(to_channels);
    let frames = interleaved.len() / src_ch;
    let mut out = Vec::with_capacity(frames * dst_ch);
    if src_ch == 1 {
        for &sample in interleaved {
            out.extend(std::iter::repeat_n(sample, dst_ch));
        }
    } else {
        let copy_ch = src_ch.min(dst_ch);
        let pad = dst_ch.saturating_sub(copy_ch);
        for frame in interleaved.chunks_exact(src_ch) {
            out.extend_from_slice(&frame[..copy_ch]);
            if pad > 0 {
                out.extend(std::iter::repeat_n(0.0, pad));
            }
        }
    }
    out
}

/// Linearly resamples mono `f32` audio from `from_rate` Hz to `to_rate` Hz.
pub fn linear_resample(samples: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    if from_rate == to_rate || from_rate == 0 || to_rate == 0 {
        return samples.to_vec();
    }
    let out_len = (samples.len() as u64 * u64::from(to_rate) / u64::from(from_rate)) as usize;
    if out_len == 0 {
        return Vec::new();
    }
    let step = f64::from(from_rate) / f64::from(to_rate);
    let last = samples.len() - 1;
    let mut out = Vec::with_capacity(out_len);
    for index in 0..out_len {
        let pos = index as f64 * step;
        let whole = pos as usize;
        let frac = pos.fract() as f32;
        let a = samples[whole.min(last)];
        if frac == 0.0 {
            out.push(a);
        } else {
            let b = samples[(whole + 1).min(last)];
            out.push(a + (b - a) * frac);
        }
    }
    out
}

/// Linearly resamples interleaved multi-channel `f32` audio from `from_rate` Hz to `to_rate` Hz.
pub fn linear_resample_interleaved(
    interleaved: &[f32],
    channels: u16,
    from_rate: u32,
    to_rate: u32,
) -> Vec<f32> {
    if channels == 0 || interleaved.is_empty() {
        return Vec::new();
    }
    if channels == 1 {
        return linear_resample(interleaved, from_rate, to_rate);
    }
    if from_rate == to_rate || from_rate == 0 || to_rate == 0 {
        return interleaved.to_vec();
    }
    let ch = usize::from(channels);
    let in_frames = interleaved.len() / ch;
    if in_frames == 0 {
        return Vec::new();
    }
    let out_frames = (in_frames as u64 * u64::from(to_rate) / u64::from(from_rate)) as usize;
    if out_frames == 0 {
        return Vec::new();
    }
    let step = f64::from(from_rate) / f64::from(to_rate);
    let last_frame = in_frames - 1;
    let mut out = Vec::with_capacity(out_frames * ch);
    for index in 0..out_frames {
        let pos = index as f64 * step;
        let f0 = (pos as usize).min(last_frame);
        let f1 = (f0 + 1).min(last_frame);
        let frac = pos.fract() as f32;
        let base0 = f0 * ch;
        let base1 = f1 * ch;
        for c in 0..ch {
            let a = interleaved[base0 + c];
            if frac == 0.0 {
                out.push(a);
            } else {
                let b = interleaved[base1 + c];
                out.push(a + (b - a) * frac);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_error_display_preserves_denied_keywords() {
        let denied = AudioError::Denied("0x80070005".into());
        let text = denied.to_string().to_ascii_lowercase();
        assert!(text.contains("permission"), "{text}");
        assert!(text.contains("denied"), "{text}");
        assert!(text.contains("0x80070005"), "{text}");
        assert!(denied.is_denied());

        let denied_empty = AudioError::Denied(String::new());
        let empty_text = denied_empty.to_string().to_ascii_lowercase();
        assert!(empty_text.contains("permission") && empty_text.contains("denied"));

        assert!(!AudioError::Unavailable("missing".into()).is_denied());
        assert!(AudioError::DeviceLost("unplugged".into())
            .to_string()
            .contains("unplugged"));
        assert!(AudioError::Unsupported("bad rate".into())
            .to_string()
            .contains("bad rate"));
    }

    #[test]
    fn pcm_i16_round_trip_and_clamping() {
        assert_eq!(pcm_i16_to_f32(0), 0.0);
        assert_eq!(pcm_i16_to_f32(i16::MIN), -1.0);
        assert!((pcm_i16_to_f32(i16::MAX) - (32_767.0 / 32_768.0)).abs() < 1e-7);
        assert!((pcm_i16_to_f32(16_384) - 0.5).abs() < 1e-7);

        assert_eq!(f32_to_pcm_i16(0.0), 0);
        assert_eq!(f32_to_pcm_i16(1.0), 32_767);
        assert_eq!(f32_to_pcm_i16(-1.0), -32_767);
        assert_eq!(f32_to_pcm_i16(0.5), 16_384);
        assert_eq!(f32_to_pcm_i16(2.5), 32_767);
        assert_eq!(f32_to_pcm_i16(-3.0), -32_767);
        assert_eq!(f32_to_pcm_i16(f32::NAN), 0);
        assert_eq!(f32_to_pcm_i16(f32::INFINITY), 0);
        assert_eq!(f32_to_pcm_i16(f32::NEG_INFINITY), 0);
    }

    #[test]
    fn pcm_i24_le_sign_extension_and_round_trip() {
        // 0 -> 0.0
        assert_eq!(pcm_i24_le_to_f32([0x00, 0x00, 0x00]), 0.0);
        // -2^23 (0x800000 little-endian = [0x00, 0x00, 0x80]) -> -1.0
        assert_eq!(pcm_i24_le_to_f32([0x00, 0x00, 0x80]), -1.0);
        // +2^23 - 1 (0x7FFFFF little-endian = [0xFF, 0xFF, 0x7F]) -> ~1.0
        let pos_max = pcm_i24_le_to_f32([0xFF, 0xFF, 0x7F]);
        assert!((pos_max - (8_388_607.0 / 8_388_608.0)).abs() < 1e-7);
        // -1 (0xFFFFFF) -> -1 / 2^23
        let neg_one = pcm_i24_le_to_f32([0xFF, 0xFF, 0xFF]);
        assert!((neg_one - (-1.0 / 8_388_608.0)).abs() < 1e-9);
        // +0.5 -> 0x400000 -> [0x00, 0x00, 0x40]
        assert_eq!(pcm_i24_le_to_f32([0x00, 0x00, 0x40]), 0.5);

        assert_eq!(f32_to_pcm_i24_le(0.0), [0, 0, 0]);
        assert_eq!(f32_to_pcm_i24_le(1.0), [0xFF, 0xFF, 0x7F]);
        assert_eq!(f32_to_pcm_i24_le(f32::NAN), [0, 0, 0]);
        let rt = pcm_i24_le_to_f32(f32_to_pcm_i24_le(-0.5));
        assert!((rt + 0.5).abs() < 1e-6, "got {rt}");
    }

    #[test]
    fn pcm_i32_and_u16_and_u8_conversions() {
        assert_eq!(pcm_i32_to_f32(0), 0.0);
        assert_eq!(pcm_i32_to_f32(i32::MIN), -1.0);
        assert!((pcm_i32_to_f32(i32::MAX) - 1.0).abs() < 1e-6);
        assert!((pcm_i32_to_f32(1 << 30) - 0.5).abs() < 1e-7);

        assert_eq!(f32_to_pcm_i32(0.0), 0);
        assert_eq!(f32_to_pcm_i32(1.0), i32::MAX);
        assert_eq!(f32_to_pcm_i32(-1.0), -i32::MAX);
        assert_eq!(f32_to_pcm_i32(f32::NAN), 0);

        assert_eq!(pcm_u16_to_f32(32_768), 0.0);
        assert_eq!(pcm_u16_to_f32(0), -1.0);
        assert!((pcm_u16_to_f32(65_535) - (32_767.0 / 32_768.0)).abs() < 1e-7);

        assert_eq!(f32_to_pcm_u16(0.0), 32_768);
        assert_eq!(f32_to_pcm_u16(1.0), 65_535);
        assert_eq!(f32_to_pcm_u16(-1.0), 1);
        assert_eq!(f32_to_pcm_u16(f32::NAN), 32_768);
        assert_eq!(f32_to_pcm_u16(5.0), 65_535);
        assert_eq!(f32_to_pcm_u16(-5.0), 1);

        assert_eq!(pcm_u8_to_f32(128), 0.0);
        assert_eq!(pcm_u8_to_f32(0), -1.0);
        assert_eq!(f32_to_pcm_u8(0.0), 128);
        assert_eq!(f32_to_pcm_u8(1.0), 255);
        assert_eq!(f32_to_pcm_u8(-1.0), 1);
        assert_eq!(f32_to_pcm_u8(f32::NAN), 128);
    }

    #[test]
    fn mix_to_mono_and_adapt_channels_handle_all_layouts() {
        assert!(mix_to_mono(&[], 2).is_empty());
        assert!(mix_to_mono(&[0.5, -0.5], 0).is_empty());
        assert_eq!(mix_to_mono(&[0.25, -0.75], 1), vec![0.25, -0.75]);
        assert_eq!(mix_to_mono(&[1.0, 0.0, -0.5, -0.5], 2), vec![0.5, -0.5]);
        let tri = mix_to_mono(&[0.3, 0.6, 0.9], 3);
        assert_eq!(tri.len(), 1);
        assert!((tri[0] - 0.6).abs() < 1e-6, "got {}", tri[0]);

        // Mono -> stereo duplicates cleanly.
        assert_eq!(adapt_channels(&[0.25, -0.5], 1, 2), vec![0.25, 0.25, -0.5, -0.5]);
        // Stereo -> mono averages cleanly.
        assert_eq!(adapt_channels(&[0.2, 0.6, -0.4, 0.0], 2, 1), vec![0.4, -0.2]);
        // Stereo -> 4ch zero-fills extra channels.
        assert_eq!(
            adapt_channels(&[0.5, -0.5], 2, 4),
            vec![0.5, -0.5, 0.0, 0.0]
        );

        // prepare_playback_samples sanitizes NaN, clamps, resamples, and adapts channels.
        // Input `[0.0, 2.0, NaN]` sanitizes to `[0.0, 1.0, 0.0]` before 2x upsampling to
        // `[0.0, 0.5, 1.0, 0.5, 0.0, 0.0]`, then expands 1ch -> 2ch (12 samples).
        let prepared = prepare_playback_samples(
            &[0.0, 2.0, f32::NAN],
            24_000,
            1,
            AudioStreamConfig {
                sample_rate: 48_000,
                channels: 2,
            },
        );
        assert_eq!(prepared.len(), 12);
        assert!(prepared.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));
        assert_eq!(&prepared[0..2], &[0.0, 0.0]);
        assert_eq!(&prepared[2..4], &[0.5, 0.5]);
        assert_eq!(&prepared[4..6], &[1.0, 1.0]);
        assert_eq!(&prepared[6..8], &[0.5, 0.5]);
        assert_eq!(&prepared[8..12], &[0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn linear_resample_scales_and_interpolates_accurately() {
        assert!(linear_resample(&[], 24_000, 48_000).is_empty());
        assert_eq!(linear_resample(&[0.1, 0.2], 48_000, 48_000), vec![0.1, 0.2]);
        assert_eq!(linear_resample(&[0.1, 0.2], 0, 48_000), vec![0.1, 0.2]);

        // Exact match with speech.rs linear interpolation contract:
        assert_eq!(
            linear_resample(&[0.0, 1.0, 0.0], 24_000, 48_000),
            vec![0.0, 0.5, 1.0, 0.5, 0.0, 0.0]
        );
        assert_eq!(linear_resample(&vec![0.0; 24_000], 24_000, 44_100).len(), 44_100);
        assert_eq!(linear_resample(&vec![0.25; 48_000], 48_000, 16_000).len(), 16_000);

        // Interleaved stereo resampling keeps channels independent.
        let stereo_in = [0.0, 1.0, 1.0, 0.0];
        let stereo_out = linear_resample_interleaved(&stereo_in, 2, 24_000, 48_000);
        assert_eq!(stereo_out, vec![0.0, 1.0, 0.5, 0.5, 1.0, 0.0, 1.0, 0.0]);
    }

    #[test]
    fn device_sorting_matching_and_resolution_rules() {
        let mut list = vec![
            AudioDeviceInfo { id: "usb-2".into(), name: "USB Mic B".into(), is_default: false },
            AudioDeviceInfo { id: "def".into(), name: "Built-in Mic".into(), is_default: true },
            AudioDeviceInfo { id: "usb-1".into(), name: "Array Mic".into(), is_default: false },
            AudioDeviceInfo { id: "usb-1".into(), name: "Array Mic".into(), is_default: false },
        ];
        sort_devices(&mut list);
        assert_eq!(list.len(), 3);
        assert!(list[0].is_default);
        assert_eq!(list[0].id, "def");
        assert_eq!(list[1].name, "Array Mic");
        assert_eq!(list[2].name, "USB Mic B");

        assert!(device_name_matches(" USB Mic B ", "usb mic b"));
        assert!(!device_name_matches("", "usb mic b"));
        assert!(!device_name_matches("   ", "usb mic b"));

        // Exact ID, case-insensitive name, fallback vs strict.
        assert_eq!(
            resolve_device(&list, Some("usb-2"), false, "input").unwrap(),
            DeviceSelection::Specific(list[2].clone())
        );
        assert_eq!(
            resolve_device(&list, Some("array mic"), false, "input").unwrap(),
            DeviceSelection::Specific(list[1].clone())
        );
        assert_eq!(
            resolve_device(&list, None, false, "input").unwrap(),
            DeviceSelection::Default
        );
        assert_eq!(
            resolve_device(&list, Some("  "), false, "input").unwrap(),
            DeviceSelection::Default
        );
        assert_eq!(
            resolve_device(&list, Some("missing mic"), true, "input").unwrap(),
            DeviceSelection::Default
        );
        assert!(matches!(
            resolve_device(&list, Some("missing mic"), false, "input"),
            Err(AudioError::Unavailable(_))
        ));
    }

    #[test]
    fn play_f32_validates_inputs_and_respects_early_cancel() {
        assert!(matches!(
            play_f32_blocking(&[0.0], 0, 1),
            Err(AudioError::Unsupported(_))
        ));
        assert!(matches!(
            play_f32_blocking(&[0.0], 48_000, 0),
            Err(AudioError::Unsupported(_))
        ));
        // Empty audio and incomplete sub-frame inputs succeed immediately without opening hardware.
        assert!(play_f32_blocking(&[], 48_000, 1).is_ok());
        assert!(play_f32_blocking(&[0.5], 48_000, 2).is_ok());
        // Already-cancelled playback succeeds immediately without opening hardware.
        let cancelled = AtomicBool::new(true);
        assert!(play_f32_cancellable(&[0.1; 480], 48_000, 1, &cancelled).is_ok());
    }

    #[test]
    fn playback_feeder_marks_drained_immediately_for_empty_or_sub_sample_prepared_buffers() {
        // 0-sample input marks drained immediately and fills silence.
        let drain_zero = Arc::new(AtomicU64::new(0));
        let empty_zero = Arc::new(AtomicBool::new(false));
        let mut cb_zero = build_playback_feeder(
            Vec::new(),
            48_000,
            1,
            AudioStreamConfig {
                sample_rate: 48_000,
                channels: 2,
            },
            Instant::now(),
            Arc::clone(&drain_zero),
            Arc::clone(&empty_zero),
        );
        assert!(empty_zero.load(Ordering::Acquire));
        assert_eq!(drain_zero.load(Ordering::Acquire), 1);
        let mut out = [1.0f32; 8];
        cb_zero(&mut out);
        assert!(out.iter().all(|&s| s == 0.0));
        assert_eq!(drain_zero.load(Ordering::Acquire), 1);

        // 1 sample at 48 kHz downsampled to 8 kHz produces 0 output samples (`1 * 8000 / 48000 == 0`).
        // The feeder must signal drain immediately instead of leaving `drain_end_us == 0` to time out.
        let drain_sub = Arc::new(AtomicU64::new(0));
        let empty_sub = Arc::new(AtomicBool::new(false));
        let mut cb_sub = build_playback_feeder(
            vec![0.75],
            48_000,
            1,
            AudioStreamConfig {
                sample_rate: 8_000,
                channels: 1,
            },
            Instant::now(),
            Arc::clone(&drain_sub),
            Arc::clone(&empty_sub),
        );
        assert!(empty_sub.load(Ordering::Acquire));
        assert_eq!(drain_sub.load(Ordering::Acquire), 1);
        let mut out_sub = [0.5f32; 4];
        cb_sub(&mut out_sub);
        assert!(out_sub.iter().all(|&s| s == 0.0));
        assert_eq!(drain_sub.load(Ordering::Acquire), 1);

        // Non-empty prepared buffer streams samples, zero-fills remainder, and sets drain deadline.
        let drain_ok = Arc::new(AtomicU64::new(0));
        let empty_ok = Arc::new(AtomicBool::new(false));
        let mut cb_ok = build_playback_feeder(
            vec![0.25, -0.5],
            48_000,
            1,
            AudioStreamConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            Instant::now(),
            Arc::clone(&drain_ok),
            Arc::clone(&empty_ok),
        );
        assert!(!empty_ok.load(Ordering::Acquire));
        assert_eq!(drain_ok.load(Ordering::Acquire), 0);
        let mut out_ok = [9.0f32; 4];
        cb_ok(&mut out_ok);
        assert_eq!(out_ok, [0.25, -0.5, 0.0, 0.0]);
        assert!(drain_ok.load(Ordering::Acquire) >= 120_000);
    }

    #[test]
    fn enumeration_and_strict_missing_device_never_panic_or_hang() {
        let inputs = list_input_devices();
        if let Some(first) = inputs.first() {
            // Default device, if present in the list, must come first.
            let any_later_default = inputs.iter().skip(1).any(|d| d.is_default);
            assert!(!any_later_default, "default device was not sorted first: {inputs:?}");
            let _ = first;
        }
        let _ = default_input_device();
        let outputs = list_output_devices();
        if outputs.len() > 1 {
            assert!(!outputs.iter().skip(1).any(|d| d.is_default));
        }
        let _ = has_default_output_device();

        // Strict lookup for a guaranteed non-existent device fails quickly with Unavailable.
        let err = open_input_stream_with_fallback(
            Some("__automater_nonexistent_audio_device_9f8e7d__"),
            false,
            |_samples| {},
            |_err| {},
        )
        .expect_err("missing strict device must return error");
        assert!(matches!(err, AudioError::Unavailable(_) | AudioError::Unsupported(_)));
    }

    #[test]
    fn callback_guard_nests_and_prevents_reentrant_stream_stop_deadlock() {
        assert!(!in_audio_callback());
        {
            let _outer = enter_audio_callback();
            assert!(in_audio_callback());
            {
                let _inner = enter_audio_callback();
                assert!(in_audio_callback());
            }
            assert!(in_audio_callback());
        }
        assert!(!in_audio_callback());

        // Simulate CoreAudio teardown: worker waits for both `stop_flag` and
        // `callback_exited` before finishing (mirroring `AudioQueueDispose` waiting
        // for an in-flight CoreAudio callback on another OS thread). Dropping the
        // stream from inside `enter_audio_callback()` must skip `worker.join()` so
        // the callback can return and let the worker finish without deadlocking.
        let stop_flag = Arc::new(AtomicBool::new(false));
        let callback_exited = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let worker_stop = Arc::clone(&stop_flag);
        let worker_cb_exited = Arc::clone(&callback_exited);
        let worker = thread::spawn(move || {
            while !worker_stop.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            while !worker_cb_exited.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(1));
            }
            let _ = done_tx.send(());
        });

        let mut handle = StreamHandle::new(
            AudioStreamConfig {
                sample_rate: 48_000,
                channels: 1,
            },
            Arc::clone(&stop_flag),
            None,
            worker,
        );

        {
            let _guard = enter_audio_callback();
            handle.stop();
        }
        callback_exited.store(true, Ordering::Release);
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker thread must exit cleanly after callback returns");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_alsa_dynamic_symbol_probe_does_not_hang() {
        // On systems with libasound.so.2 installed this resolves all ALSA symbols cleanly;
        // on minimal headless containers without libasound.so.2 it returns false cleanly.
        let _loaded = linux::probe_alsa_loaded();
    }
}
