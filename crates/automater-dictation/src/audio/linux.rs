// SPDX-License-Identifier: Apache-2.0
//! Linux zero-external-crate ALSA backend loaded dynamically via `dlopen("libasound.so.2")`.
//!
//! Routes smoothly through PipeWire-ALSA, PulseAudio-ALSA, or raw ALSA via the
//! `"default"` PCM device and enumerated PCM hints. If `libasound.so.2` is not
//! installed (e.g. minimal headless CI containers), every call degrades cleanly
//! to empty lists / [`AudioError::Unavailable`] without panicking.

use super::{
    f32_to_pcm_i16, f32_to_pcm_i24_le, f32_to_pcm_i32, f32_to_pcm_u16, f32_to_pcm_u8,
    pcm_i16_to_f32, pcm_i24_le_to_f32, pcm_i32_to_f32, pcm_u16_to_f32, pcm_u8_to_f32,
    resolve_device, AudioDeviceInfo, AudioError, AudioStreamConfig, DeviceSelection, InputStream,
    OutputStream, StreamHandle,
};
use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CStr, CString};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread;

#[repr(C)]
struct SndPcm {
    _private: [u8; 0],
}

type SndPcmStreamT = c_int;
type SndPcmAccessT = c_int;
type SndPcmFormatT = c_int;
type SndPcmUframesT = c_ulong;
type SndPcmSframesT = c_long;

const SND_PCM_STREAM_PLAYBACK: SndPcmStreamT = 0;
const SND_PCM_STREAM_CAPTURE: SndPcmStreamT = 1;
const SND_PCM_ACCESS_RW_INTERLEAVED: SndPcmAccessT = 3;
const SND_PCM_NONBLOCK: c_int = 1;

const SND_PCM_FORMAT_U8: SndPcmFormatT = 1;
const SND_PCM_FORMAT_S16_LE: SndPcmFormatT = 2;
const SND_PCM_FORMAT_U16_LE: SndPcmFormatT = 4;
const SND_PCM_FORMAT_S32_LE: SndPcmFormatT = 10;
const SND_PCM_FORMAT_FLOAT_LE: SndPcmFormatT = 14;
const SND_PCM_FORMAT_S24_3LE: SndPcmFormatT = 32;

const CAPTURE_LATENCY_US: c_uint = 50_000;
const PLAYBACK_LATENCY_US: c_uint = 60_000;
const POLL_WAIT_MS: c_int = 20;

#[derive(Clone, Copy)]
struct AlsaApi {
    snd_pcm_open: unsafe extern "C" fn(
        *mut *mut SndPcm,
        *const c_char,
        SndPcmStreamT,
        c_int,
    ) -> c_int,
    snd_pcm_close: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    snd_pcm_set_params: unsafe extern "C" fn(
        *mut SndPcm,
        SndPcmFormatT,
        SndPcmAccessT,
        c_uint,
        c_uint,
        c_int,
        c_uint,
    ) -> c_int,
    snd_pcm_prepare: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    snd_pcm_start: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    snd_pcm_readi:
        unsafe extern "C" fn(*mut SndPcm, *mut c_void, SndPcmUframesT) -> SndPcmSframesT,
    snd_pcm_writei:
        unsafe extern "C" fn(*mut SndPcm, *const c_void, SndPcmUframesT) -> SndPcmSframesT,
    snd_pcm_recover: unsafe extern "C" fn(*mut SndPcm, c_int, c_int) -> c_int,
    snd_pcm_drain: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    snd_pcm_drop: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    snd_pcm_avail_update: unsafe extern "C" fn(*mut SndPcm) -> SndPcmSframesT,
    snd_pcm_wait: unsafe extern "C" fn(*mut SndPcm, c_int) -> c_int,
    snd_device_name_hint:
        unsafe extern "C" fn(c_int, *const c_char, *mut *mut *mut c_void) -> c_int,
    snd_device_name_get_hint: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char,
    snd_device_name_free_hint: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    snd_strerror: unsafe extern "C" fn(c_int) -> *const c_char,
}

// All fields are immutable C function pointers from a permanently loaded shared object.
unsafe impl Send for AlsaApi {}
unsafe impl Sync for AlsaApi {}

static ALSA_API: OnceLock<Result<AlsaApi, String>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    let ptr = libc::dlsym(handle, name.as_ptr());
    if ptr.is_null() {
        return Err(format!(
            "missing ALSA symbol {}",
            name.to_string_lossy()
        ));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

fn alsa() -> Result<&'static AlsaApi, AudioError> {
    ALSA_API
        .get_or_init(|| unsafe {
            let mut handle = libc::dlopen(
                c"libasound.so.2".as_ptr(),
                libc::RTLD_LAZY | libc::RTLD_LOCAL,
            );
            if handle.is_null() {
                handle = libc::dlopen(
                    c"libasound.so".as_ptr(),
                    libc::RTLD_LAZY | libc::RTLD_LOCAL,
                );
            }
            if handle.is_null() {
                return Err("libasound.so.2 not available".into());
            }
            Ok(AlsaApi {
                snd_pcm_open: load_sym(handle, c"snd_pcm_open")?,
                snd_pcm_close: load_sym(handle, c"snd_pcm_close")?,
                snd_pcm_set_params: load_sym(handle, c"snd_pcm_set_params")?,
                snd_pcm_prepare: load_sym(handle, c"snd_pcm_prepare")?,
                snd_pcm_start: load_sym(handle, c"snd_pcm_start")?,
                snd_pcm_readi: load_sym(handle, c"snd_pcm_readi")?,
                snd_pcm_writei: load_sym(handle, c"snd_pcm_writei")?,
                snd_pcm_recover: load_sym(handle, c"snd_pcm_recover")?,
                snd_pcm_drain: load_sym(handle, c"snd_pcm_drain")?,
                snd_pcm_drop: load_sym(handle, c"snd_pcm_drop")?,
                snd_pcm_avail_update: load_sym(handle, c"snd_pcm_avail_update")?,
                snd_pcm_wait: load_sym(handle, c"snd_pcm_wait")?,
                snd_device_name_hint: load_sym(handle, c"snd_device_name_hint")?,
                snd_device_name_get_hint: load_sym(handle, c"snd_device_name_get_hint")?,
                snd_device_name_free_hint: load_sym(handle, c"snd_device_name_free_hint")?,
                snd_strerror: load_sym(handle, c"snd_strerror")?,
            })
        })
        .as_ref()
        .map_err(|msg| AudioError::Unavailable(msg.clone()))
}

#[cfg(test)]
pub(crate) fn probe_alsa_loaded() -> bool {
    alsa().is_ok()
}

fn alsa_strerror(api: &AlsaApi, err: c_int) -> String {
    unsafe {
        let ptr = (api.snd_strerror)(err);
        if ptr.is_null() {
            format!("ALSA error {err}")
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

fn classify_open_err(api: &AlsaApi, err: c_int, context: &str) -> AudioError {
    let msg = alsa_strerror(api, err);
    let errno = -err;
    if errno == libc::EACCES || errno == libc::EPERM {
        AudioError::Denied(format!("{context}: {msg}"))
    } else if errno == libc::EINVAL || errno == libc::ENOTSUP {
        AudioError::Unsupported(format!("{context}: {msg}"))
    } else {
        AudioError::Unavailable(format!("{context}: {msg}"))
    }
}

fn classify_io_err(api: &AlsaApi, err: c_int, context: &str) -> AudioError {
    let msg = alsa_strerror(api, err);
    let errno = -err;
    if errno == libc::EACCES || errno == libc::EPERM {
        AudioError::Denied(format!("{context}: {msg}"))
    } else {
        AudioError::DeviceLost(format!("{context}: {msg}"))
    }
}

fn get_hint_string(api: &AlsaApi, hint: *const c_void, field: &CStr) -> Option<String> {
    unsafe {
        let raw = (api.snd_device_name_get_hint)(hint, field.as_ptr());
        if raw.is_null() {
            return None;
        }
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        libc::free(raw.cast());
        Some(text)
    }
}

fn can_open_pcm(api: &AlsaApi, pcm_name: &str, stream: SndPcmStreamT) -> bool {
    let Ok(c_name) = CString::new(pcm_name) else {
        return false;
    };
    let mut pcm: *mut SndPcm = ptr::null_mut();
    let rc = unsafe { (api.snd_pcm_open)(&mut pcm, c_name.as_ptr(), stream, SND_PCM_NONBLOCK) };
    if rc >= 0 {
        if !pcm.is_null() {
            unsafe {
                (api.snd_pcm_close)(pcm);
            }
        }
        true
    } else {
        // EBUSY means the endpoint exists and is currently held by another stream.
        rc == -libc::EBUSY
    }
}

fn list_devices_for_stream(stream: SndPcmStreamT) -> Vec<AudioDeviceInfo> {
    let Ok(api) = alsa() else {
        return Vec::new();
    };
    let default_openable = can_open_pcm(api, "default", stream);
    let mut hints: *mut *mut c_void = ptr::null_mut();
    let rc = unsafe { (api.snd_device_name_hint)(-1, c"pcm".as_ptr(), &mut hints) };
    let mut out = Vec::new();

    if rc == 0 && !hints.is_null() {
        let mut cur = hints;
        unsafe {
            while !(*cur).is_null() {
                let hint = *cur;
                cur = cur.add(1);

                let Some(id) = get_hint_string(api, hint, c"NAME") else {
                    continue;
                };
                if id.is_empty() || id == "null" || id == "discard" {
                    continue;
                }
                if let Some(ioid) = get_hint_string(api, hint, c"IOID") {
                    if stream == SND_PCM_STREAM_CAPTURE && ioid.eq_ignore_ascii_case("Output") {
                        continue;
                    }
                    if stream == SND_PCM_STREAM_PLAYBACK && ioid.eq_ignore_ascii_case("Input") {
                        continue;
                    }
                }
                if id == "default" && !default_openable {
                    continue;
                }
                let desc = get_hint_string(api, hint, c"DESC");
                let name = desc
                    .as_deref()
                    .and_then(|d| d.lines().map(str::trim).find(|line| !line.is_empty()))
                    .map(str::to_string)
                    .unwrap_or_else(|| id.clone());
                let is_default = id == "default";
                out.push(AudioDeviceInfo {
                    id,
                    name,
                    is_default,
                });
            }
            (api.snd_device_name_free_hint)(hints);
        }
    }

    if default_openable && !out.iter().any(|d| d.is_default) {
        out.push(AudioDeviceInfo {
            id: "default".into(),
            name: "Default Audio Device".into(),
            is_default: true,
        });
    }

    out
}

pub(crate) fn list_input_devices() -> Vec<AudioDeviceInfo> {
    list_devices_for_stream(SND_PCM_STREAM_CAPTURE)
}

pub(crate) fn default_input_device() -> Option<AudioDeviceInfo> {
    let api = alsa().ok()?;
    if !can_open_pcm(api, "default", SND_PCM_STREAM_CAPTURE) {
        return None;
    }
    list_input_devices()
        .into_iter()
        .find(|d| d.is_default)
        .or_else(|| {
            Some(AudioDeviceInfo {
                id: "default".into(),
                name: "Default Audio Device".into(),
                is_default: true,
            })
        })
}

pub(crate) fn list_output_devices() -> Vec<AudioDeviceInfo> {
    list_devices_for_stream(SND_PCM_STREAM_PLAYBACK)
}

pub(crate) fn default_output_device() -> Option<AudioDeviceInfo> {
    let api = alsa().ok()?;
    if !can_open_pcm(api, "default", SND_PCM_STREAM_PLAYBACK) {
        return None;
    }
    list_output_devices()
        .into_iter()
        .find(|d| d.is_default)
        .or_else(|| {
            Some(AudioDeviceInfo {
                id: "default".into(),
                name: "Default Audio Device".into(),
                is_default: true,
            })
        })
}

#[derive(Clone, Copy, Debug)]
enum AlsaFormat {
    F32,
    I16,
    I32,
    I24Le,
    U16,
    U8,
}

impl AlsaFormat {
    const ALL: [Self; 6] = [
        Self::F32,
        Self::I16,
        Self::I32,
        Self::I24Le,
        Self::U16,
        Self::U8,
    ];

    fn alsa_const(self) -> SndPcmFormatT {
        match self {
            Self::F32 => SND_PCM_FORMAT_FLOAT_LE,
            Self::I16 => SND_PCM_FORMAT_S16_LE,
            Self::I32 => SND_PCM_FORMAT_S32_LE,
            Self::I24Le => SND_PCM_FORMAT_S24_3LE,
            Self::U16 => SND_PCM_FORMAT_U16_LE,
            Self::U8 => SND_PCM_FORMAT_U8,
        }
    }

    fn sample_bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24Le => 3,
            Self::I16 | Self::U16 => 2,
            Self::U8 => 1,
        }
    }

    fn decode_to_f32(self, raw: &[u8], out: &mut Vec<f32>) {
        out.clear();
        match self {
            Self::F32 => {
                for chunk in raw.chunks_exact(4) {
                    out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
                }
            }
            Self::I16 => {
                for chunk in raw.chunks_exact(2) {
                    out.push(pcm_i16_to_f32(i16::from_le_bytes([chunk[0], chunk[1]])));
                }
            }
            Self::I32 => {
                for chunk in raw.chunks_exact(4) {
                    out.push(pcm_i32_to_f32(i32::from_le_bytes([
                        chunk[0], chunk[1], chunk[2], chunk[3],
                    ])));
                }
            }
            Self::I24Le => {
                for chunk in raw.chunks_exact(3) {
                    out.push(pcm_i24_le_to_f32([chunk[0], chunk[1], chunk[2]]));
                }
            }
            Self::U16 => {
                for chunk in raw.chunks_exact(2) {
                    out.push(pcm_u16_to_f32(u16::from_le_bytes([chunk[0], chunk[1]])));
                }
            }
            Self::U8 => {
                for &b in raw {
                    out.push(pcm_u8_to_f32(b));
                }
            }
        }
    }

    fn encode_from_f32(self, samples: &[f32], raw: &mut Vec<u8>) {
        raw.clear();
        match self {
            Self::F32 => {
                for &s in samples {
                    let v = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                    raw.extend_from_slice(&v.to_le_bytes());
                }
            }
            Self::I16 => {
                for &s in samples {
                    raw.extend_from_slice(&f32_to_pcm_i16(s).to_le_bytes());
                }
            }
            Self::I32 => {
                for &s in samples {
                    raw.extend_from_slice(&f32_to_pcm_i32(s).to_le_bytes());
                }
            }
            Self::I24Le => {
                for &s in samples {
                    raw.extend_from_slice(&f32_to_pcm_i24_le(s));
                }
            }
            Self::U16 => {
                for &s in samples {
                    raw.extend_from_slice(&f32_to_pcm_u16(s).to_le_bytes());
                }
            }
            Self::U8 => {
                for &s in samples {
                    raw.push(f32_to_pcm_u8(s));
                }
            }
        }
    }
}

struct PcmGuard {
    api: &'static AlsaApi,
    pcm: *mut SndPcm,
    drain_on_drop: bool,
}

impl Drop for PcmGuard {
    fn drop(&mut self) {
        if !self.pcm.is_null() {
            unsafe {
                if self.drain_on_drop {
                    let _ = (self.api.snd_pcm_drain)(self.pcm);
                } else {
                    let _ = (self.api.snd_pcm_drop)(self.pcm);
                }
                let _ = (self.api.snd_pcm_close)(self.pcm);
            }
            self.pcm = ptr::null_mut();
        }
    }
}

fn negotiate_params(
    api: &AlsaApi,
    pcm: *mut SndPcm,
    rates: &[u32],
    channels_list: &[u16],
    latency_us: c_uint,
) -> Result<(AlsaFormat, AudioStreamConfig), AudioError> {
    let mut last_err = -libc::EINVAL;
    for &fmt in &AlsaFormat::ALL {
        for &rate in rates {
            for &ch in channels_list {
                let rc = unsafe {
                    (api.snd_pcm_set_params)(
                        pcm,
                        fmt.alsa_const(),
                        SND_PCM_ACCESS_RW_INTERLEAVED,
                        c_uint::from(ch),
                        rate,
                        1,
                        latency_us,
                    )
                };
                if rc == 0 {
                    return Ok((
                        fmt,
                        AudioStreamConfig {
                            sample_rate: rate,
                            channels: ch,
                        },
                    ));
                }
                last_err = rc;
            }
        }
    }
    Err(classify_open_err(api, last_err, "snd_pcm_set_params"))
}

fn resolve_pcm_id(
    stream: SndPcmStreamT,
    device_name: Option<&str>,
    allow_default_fallback: bool,
    kind: &str,
) -> Result<String, AudioError> {
    let devices = list_devices_for_stream(stream);
    match resolve_device(&devices, device_name, allow_default_fallback, kind)? {
        DeviceSelection::Default => Ok("default".into()),
        DeviceSelection::Specific(dev) => Ok(dev.id),
    }
}

pub(crate) fn open_input_stream<M, F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    make_samples: M,
    mut on_error: E,
) -> Result<(InputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    let api = alsa()?;
    let pcm_id = resolve_pcm_id(
        SND_PCM_STREAM_CAPTURE,
        device_name,
        allow_default_fallback,
        "input",
    )?;
    let c_id = CString::new(pcm_id.clone())
        .map_err(|_| AudioError::Unavailable(format!("invalid ALSA device name: {pcm_id}")))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-in".into())
        .spawn(move || {
            let mut raw_pcm: *mut SndPcm = ptr::null_mut();
            let open_rc = unsafe {
                (api.snd_pcm_open)(
                    &mut raw_pcm,
                    c_id.as_ptr(),
                    SND_PCM_STREAM_CAPTURE,
                    SND_PCM_NONBLOCK,
                )
            };
            if open_rc < 0 || raw_pcm.is_null() {
                let _ = ready_tx.send(Err(classify_open_err(api, open_rc, "snd_pcm_open capture")));
                return;
            }
            let guard = PcmGuard {
                api,
                pcm: raw_pcm,
                drain_on_drop: false,
            };

            let (fmt, config) = match negotiate_params(
                api,
                guard.pcm,
                &[48_000, 44_100, 16_000],
                &[1, 2],
                CAPTURE_LATENCY_US,
            ) {
                Ok(v) => v,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };

            let prep_rc = unsafe { (api.snd_pcm_prepare)(guard.pcm) };
            if prep_rc < 0 {
                let _ = ready_tx.send(Err(classify_open_err(api, prep_rc, "snd_pcm_prepare")));
                return;
            }

            let start_rc = unsafe { (api.snd_pcm_start)(guard.pcm) };
            if start_rc < 0 && start_rc != -libc::EBADFD && start_rc != -libc::EAGAIN {
                let _ = ready_tx.send(Err(classify_open_err(api, start_rc, "snd_pcm_start")));
                return;
            }

            let mut on_samples = make_samples(config);
            if ready_tx.send(Ok(config)).is_err() {
                return;
            }

            let channels = usize::from(config.channels.max(1));
            let chunk_frames = ((config.sample_rate as usize) / 50).clamp(128, 2048);
            let frame_bytes = channels * fmt.sample_bytes();
            let mut raw_buf = vec![0u8; chunk_frames * frame_bytes];
            let mut f32_buf = Vec::with_capacity(chunk_frames * channels);

            while !worker_stop.load(Ordering::Acquire) {
                let read = unsafe {
                    (api.snd_pcm_readi)(
                        guard.pcm,
                        raw_buf.as_mut_ptr().cast(),
                        chunk_frames as SndPcmUframesT,
                    )
                };
                if read > 0 {
                    let bytes = (read as usize) * frame_bytes;
                    fmt.decode_to_f32(&raw_buf[..bytes], &mut f32_buf);
                    if !f32_buf.is_empty() {
                        on_samples(&f32_buf);
                    }
                } else if read == 0 || read == -c_long::from(libc::EAGAIN) {
                    let _ = unsafe { (api.snd_pcm_wait)(guard.pcm, POLL_WAIT_MS) };
                } else {
                    let err = read as c_int;
                    if err == -libc::EPIPE || err == -libc::ESTRPIPE || err == -libc::EINTR {
                        let rec = unsafe { (api.snd_pcm_recover)(guard.pcm, err, 1) };
                        if rec < 0 {
                            on_error(classify_io_err(api, rec, "capture recover"));
                            break;
                        }
                        if err == -libc::EPIPE || err == -libc::ESTRPIPE {
                            let _ = unsafe { (api.snd_pcm_start)(guard.pcm) };
                        }
                    } else {
                        on_error(classify_io_err(api, err, "capture read"));
                        break;
                    }
                }
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio capture thread: {err}")))?;

    match ready_rx.recv() {
        Ok(Ok(config)) => Ok((
            InputStream::from_handle(StreamHandle::new(config, stop_flag, None, worker)),
            config,
        )),
        Ok(Err(err)) => {
            let _ = worker.join();
            Err(err)
        }
        Err(_) => {
            let _ = worker.join();
            Err(AudioError::Unavailable(
                "audio capture worker exited during startup".into(),
            ))
        }
    }
}

pub(crate) fn open_output_stream<M, F, E>(
    device_name: Option<&str>,
    allow_default_fallback: bool,
    preferred_rate: Option<u32>,
    preferred_channels: Option<u16>,
    make_fill: M,
    mut on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    let api = alsa()?;
    let pcm_id = resolve_pcm_id(
        SND_PCM_STREAM_PLAYBACK,
        device_name,
        allow_default_fallback,
        "output",
    )?;
    let c_id = CString::new(pcm_id.clone())
        .map_err(|_| AudioError::Unavailable(format!("invalid ALSA device name: {pcm_id}")))?;

    let mut rates = Vec::with_capacity(5);
    if let Some(r) = preferred_rate.filter(|&r| (8_000..=384_000).contains(&r)) {
        rates.push(r);
    }
    for r in [48_000, 44_100, 24_000, 16_000] {
        if !rates.contains(&r) {
            rates.push(r);
        }
    }

    let mut channels_list = Vec::with_capacity(3);
    if let Some(c) = preferred_channels.filter(|&c| (1..=8).contains(&c)) {
        channels_list.push(c);
    }
    for c in [2u16, 1u16] {
        if !channels_list.contains(&c) {
            channels_list.push(c);
        }
    }

    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = Arc::clone(&stop_flag);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-out".into())
        .spawn(move || {
            let mut raw_pcm: *mut SndPcm = ptr::null_mut();
            let open_rc = unsafe {
                (api.snd_pcm_open)(
                    &mut raw_pcm,
                    c_id.as_ptr(),
                    SND_PCM_STREAM_PLAYBACK,
                    SND_PCM_NONBLOCK,
                )
            };
            if open_rc < 0 || raw_pcm.is_null() {
                let _ =
                    ready_tx.send(Err(classify_open_err(api, open_rc, "snd_pcm_open playback")));
                return;
            }
            let guard = PcmGuard {
                api,
                pcm: raw_pcm,
                drain_on_drop: false,
            };

            let (fmt, config) =
                match negotiate_params(api, guard.pcm, &rates, &channels_list, PLAYBACK_LATENCY_US)
                {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };

            let prep_rc = unsafe { (api.snd_pcm_prepare)(guard.pcm) };
            if prep_rc < 0 {
                let _ = ready_tx.send(Err(classify_open_err(api, prep_rc, "snd_pcm_prepare")));
                return;
            }

            let start_rc = unsafe { (api.snd_pcm_start)(guard.pcm) };
            if start_rc < 0 && start_rc != -libc::EBADFD && start_rc != -libc::EAGAIN {
                let _ = ready_tx.send(Err(classify_open_err(api, start_rc, "snd_pcm_start")));
                return;
            }

            let mut fill_buffer = make_fill(config);
            if ready_tx.send(Ok(config)).is_err() {
                return;
            }

            let channels = usize::from(config.channels.max(1));
            let chunk_frames = ((config.sample_rate as usize) / 50).clamp(128, 2048);
            let frame_bytes = channels * fmt.sample_bytes();
            let mut f32_buf = vec![0.0f32; chunk_frames * channels];
            let mut raw_buf = Vec::with_capacity(chunk_frames * frame_bytes);

            'outer: while !worker_stop.load(Ordering::Acquire) {
                let avail = unsafe { (api.snd_pcm_avail_update)(guard.pcm) };
                if avail < 0 {
                    let rec = unsafe { (api.snd_pcm_recover)(guard.pcm, avail as c_int, 1) };
                    if rec < 0 {
                        on_error(classify_io_err(api, rec, "playback avail recover"));
                        break;
                    }
                    continue;
                }
                if avail == 0 {
                    let _ = unsafe { (api.snd_pcm_wait)(guard.pcm, POLL_WAIT_MS) };
                    continue;
                }

                let frames = (avail as usize).min(chunk_frames);
                let sample_count = frames * channels;
                f32_buf[..sample_count].fill(0.0);
                fill_buffer(&mut f32_buf[..sample_count]);
                fmt.encode_from_f32(&f32_buf[..sample_count], &mut raw_buf);

                let mut written_frames = 0usize;
                while written_frames < frames && !worker_stop.load(Ordering::Acquire) {
                    let offset = written_frames * frame_bytes;
                    let remaining = (frames - written_frames) as SndPcmUframesT;
                    let n = unsafe {
                        (api.snd_pcm_writei)(
                            guard.pcm,
                            raw_buf.as_ptr().add(offset).cast(),
                            remaining,
                        )
                    };
                    if n > 0 {
                        written_frames += n as usize;
                    } else if n == 0 || n == -c_long::from(libc::EAGAIN) {
                        let _ = unsafe { (api.snd_pcm_wait)(guard.pcm, POLL_WAIT_MS) };
                    } else {
                        let err = n as c_int;
                        let rec = unsafe { (api.snd_pcm_recover)(guard.pcm, err, 1) };
                        if rec < 0 {
                            on_error(classify_io_err(api, rec, "playback write"));
                            break 'outer;
                        }
                    }
                }
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio playback thread: {err}")))?;

    match ready_rx.recv() {
        Ok(Ok(config)) => Ok((
            OutputStream::from_handle(StreamHandle::new(config, stop_flag, None, worker)),
            config,
        )),
        Ok(Err(err)) => {
            let _ = worker.join();
            Err(err)
        }
        Err(_) => {
            let _ = worker.join();
            Err(AudioError::Unavailable(
                "audio playback worker exited during startup".into(),
            ))
        }
    }
}
