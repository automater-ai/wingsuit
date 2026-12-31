// SPDX-License-Identifier: Apache-2.0
//! Windows zero-extra-dependency WASAPI COM backend (`ole32` + `kernel32`).
//!
//! Uses direct COM vtables (`IMMDeviceEnumerator`, `IMMDeviceCollection`,
//! `IMMDevice`, `IPropertyStore`, `IAudioClient`, `IAudioCaptureClient`,
//! `IAudioRenderClient`) with strict per-call/per-thread COM lifetime discipline:
//! no process-global COM pointer is ever cached, and every COM interface is
//! released strictly before `CoUninitialize`, eliminating `MMDevApi.dll`
//! unload crashes on worker thread exit.

use super::{
    f32_to_pcm_i16, f32_to_pcm_i24_le, f32_to_pcm_i32, f32_to_pcm_u8, pcm_i16_to_f32,
    pcm_i24_le_to_f32, pcm_i32_to_f32, pcm_u8_to_f32, resolve_device, AudioDeviceInfo, AudioError,
    AudioStreamConfig, DeviceSelection, InputStream, OutputStream, StreamHandle,
};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

type HResult = i32;

const S_OK: HResult = 0;
const S_FALSE: HResult = 1;
const RPC_E_CHANGED_MODE: HResult = 0x8001_0106_u32 as i32;
const E_ACCESSDENIED: HResult = 0x8007_0005_u32 as i32;
const AUDCLNT_S_BUFFER_EMPTY: HResult = 0x0889_0001_u32 as i32;
const AUDCLNT_E_DEVICE_INVALIDATED: HResult = 0x8889_0004_u32 as i32;
const AUDCLNT_E_UNSUPPORTED_FORMAT: HResult = 0x8889_0008_u32 as i32;
const AUDCLNT_E_SERVICE_NOT_RUNNING: HResult = 0x8889_0010_u32 as i32;
const AUDCLNT_E_RESOURCES_INVALIDATED: HResult = 0x8889_0026_u32 as i32;

const COINIT_MULTITHREADED: u32 = 0;
const CLSCTX_ALL: u32 = 23;
const STGM_READ: u32 = 0;
const DEVICE_STATE_ACTIVE: u32 = 1;

const E_RENDER: i32 = 0;
const E_CAPTURE: i32 = 1;
const E_CONSOLE: i32 = 0;

const AUDCLNT_SHAREMODE_SHARED: i32 = 0;
const AUDCLNT_STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const AUDCLNT_BUFFERFLAGS_SILENT: u32 = 0x0000_0002;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

const VT_LPWSTR: u16 = 31;

#[repr(C)]
#[derive(Clone, Copy, Eq, PartialEq)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const CLSID_MMDEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xBCDE_0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};
const IID_IMMDEVICE_ENUMERATOR: Guid = Guid {
    data1: 0xA956_64D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};
const IID_IAUDIO_CLIENT: Guid = Guid {
    data1: 0x1CB9_AD4C,
    data2: 0xDBFA,
    data3: 0x4C32,
    data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
};
const IID_IAUDIO_RENDER_CLIENT: Guid = Guid {
    data1: 0xF294_ACFC,
    data2: 0x3146,
    data3: 0x4483,
    data4: [0xA7, 0xBF, 0xAD, 0xDC, 0xA7, 0xC2, 0x60, 0xE2],
};
const IID_IAUDIO_CAPTURE_CLIENT: Guid = Guid {
    data1: 0xC8AD_BD64,
    data2: 0xE71E,
    data3: 0x48A0,
    data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
};
const KSDATAFORMAT_SUBTYPE_PCM: Guid = Guid {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: Guid = Guid {
    data1: 0x0000_0003,
    data2: 0x0000,
    data3: 0x0010,
    data4: [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
};

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyKey {
    fmtid: Guid,
    pid: u32,
}

const PKEY_DEVICE_FRIENDLY_NAME: PropertyKey = PropertyKey {
    fmtid: Guid {
        data1: 0xA45C_254E,
        data2: 0xDF1C,
        data3: 0x4EFD,
        data4: [0x80, 0x20, 0x67, 0xD1, 0x46, 0xA8, 0x50, 0xE0],
    },
    pid: 14,
};

#[repr(C, align(8))]
struct PropVariant {
    vt: u16,
    w_reserved1: u16,
    w_reserved2: u16,
    w_reserved3: u16,
    val1: usize,
    val2: usize,
}

impl PropVariant {
    fn zeroed() -> Self {
        Self {
            vt: 0,
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            val1: 0,
            val2: 0,
        }
    }
}

impl Drop for PropVariant {
    fn drop(&mut self) {
        unsafe {
            let _ = PropVariantClear(self);
        }
    }
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct WaveFormatEx {
    w_format_tag: u16,
    n_channels: u16,
    n_samples_per_sec: u32,
    n_avg_bytes_per_sec: u32,
    n_block_align: u16,
    w_bits_per_sample: u16,
    cb_size: u16,
}

#[repr(C, packed(1))]
#[derive(Clone, Copy)]
struct WaveFormatExtensible {
    format: WaveFormatEx,
    w_valid_bits_per_sample: u16,
    dw_channel_mask: u32,
    sub_format: Guid,
}

#[repr(C)]
struct IUnknownVtbl {
    _query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
    _add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IMMDeviceEnumeratorVtbl {
    base: IUnknownVtbl,
    enum_audio_endpoints:
        unsafe extern "system" fn(*mut c_void, i32, u32, *mut *mut c_void) -> HResult,
    get_default_audio_endpoint:
        unsafe extern "system" fn(*mut c_void, i32, i32, *mut *mut c_void) -> HResult,
    get_device: unsafe extern "system" fn(*mut c_void, *const u16, *mut *mut c_void) -> HResult,
    _register_endpoint_notification_callback:
        unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    _unregister_endpoint_notification_callback:
        unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
}

#[repr(C)]
struct IMMDeviceCollectionVtbl {
    base: IUnknownVtbl,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
}

#[repr(C)]
struct IMMDeviceVtbl {
    base: IUnknownVtbl,
    activate: unsafe extern "system" fn(
        *mut c_void,
        *const Guid,
        u32,
        *const PropVariant,
        *mut *mut c_void,
    ) -> HResult,
    open_property_store: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    get_id: unsafe extern "system" fn(*mut c_void, *mut *mut u16) -> HResult,
    _get_state: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    base: IUnknownVtbl,
    _get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    _get_at: unsafe extern "system" fn(*mut c_void, u32, *mut PropertyKey) -> HResult,
    get_value: unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropVariant) -> HResult,
    _set_value:
        unsafe extern "system" fn(*mut c_void, *const PropertyKey, *const PropVariant) -> HResult,
    _commit: unsafe extern "system" fn(*mut c_void) -> HResult,
}

#[repr(C)]
struct IAudioClientVtbl {
    base: IUnknownVtbl,
    initialize: unsafe extern "system" fn(
        *mut c_void,
        i32,
        u32,
        i64,
        i64,
        *const WaveFormatEx,
        *const Guid,
    ) -> HResult,
    get_buffer_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    _get_stream_latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> HResult,
    get_current_padding: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    _is_format_supported: unsafe extern "system" fn(
        *mut c_void,
        i32,
        *const WaveFormatEx,
        *mut *mut WaveFormatEx,
    ) -> HResult,
    get_mix_format: unsafe extern "system" fn(*mut c_void, *mut *mut WaveFormatEx) -> HResult,
    get_device_period: unsafe extern "system" fn(*mut c_void, *mut i64, *mut i64) -> HResult,
    start: unsafe extern "system" fn(*mut c_void) -> HResult,
    stop: unsafe extern "system" fn(*mut c_void) -> HResult,
    _reset: unsafe extern "system" fn(*mut c_void) -> HResult,
    set_event_handle: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    get_service: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> HResult,
}

#[repr(C)]
struct IAudioCaptureClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut u8,
        *mut u32,
        *mut u32,
        *mut u64,
        *mut u64,
    ) -> HResult,
    release_buffer: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    get_next_packet_size: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
}

#[repr(C)]
struct IAudioRenderClientVtbl {
    base: IUnknownVtbl,
    get_buffer: unsafe extern "system" fn(*mut c_void, u32, *mut *mut u8) -> HResult,
    release_buffer: unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult,
}

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> HResult;
    fn CoUninitialize();
    fn CoCreateInstance(
        rclsid: *const Guid,
        p_unk_outer: *mut c_void,
        dw_cls_context: u32,
        riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> HResult;
    fn CoTaskMemFree(pv: *mut c_void);
    fn PropVariantClear(pvar: *mut PropVariant) -> HResult;
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn SetEvent(h_event: *mut c_void) -> i32;
    fn WaitForSingleObject(h_handle: *mut c_void, dw_milliseconds: u32) -> u32;
    fn WaitForMultipleObjects(
        n_count: u32,
        lp_handles: *const *mut c_void,
        b_wait_all: i32,
        dw_milliseconds: u32,
    ) -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self, AudioError> {
        let hr = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
        if hr == S_OK || hr == S_FALSE {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Calling thread is already STA (e.g. UI/WebView thread); MMDeviceEnumerator
            // is ThreadingModel=Both so COM calls succeed, and we must not call CoUninitialize.
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(classify_hresult(hr, "CoInitializeEx"))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

trait ComVtbl {
    fn release_fn(&self) -> unsafe extern "system" fn(*mut c_void) -> u32;
}

macro_rules! impl_com_vtbl {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ComVtbl for $ty {
                fn release_fn(&self) -> unsafe extern "system" fn(*mut c_void) -> u32 {
                    self.base.release
                }
            }
        )+
    };
}

impl_com_vtbl!(
    IMMDeviceEnumeratorVtbl,
    IMMDeviceCollectionVtbl,
    IMMDeviceVtbl,
    IPropertyStoreVtbl,
    IAudioClientVtbl,
    IAudioCaptureClientVtbl,
    IAudioRenderClientVtbl,
);

struct ComPtr<V: ComVtbl> {
    ptr: NonNull<*const V>,
}

impl<V: ComVtbl> ComPtr<V> {
    unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
        NonNull::new(raw.cast::<*const V>()).map(|ptr| Self { ptr })
    }

    fn raw(&self) -> *mut c_void {
        self.ptr.as_ptr().cast()
    }

    unsafe fn vtbl(&self) -> &V {
        &**self.ptr.as_ptr()
    }
}

impl<V: ComVtbl> Drop for ComPtr<V> {
    fn drop(&mut self) {
        unsafe {
            let release = self.vtbl().release_fn();
            release(self.raw());
        }
    }
}

struct CoTaskMemGuard<T>(*mut T);

impl<T> Drop for CoTaskMemGuard<T> {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CoTaskMemFree(self.0.cast());
            }
        }
    }
}

struct WinEvent {
    handle: isize,
}

unsafe impl Send for WinEvent {}
unsafe impl Sync for WinEvent {}

impl WinEvent {
    fn new(manual_reset: bool) -> Result<Self, AudioError> {
        let h = unsafe { CreateEventW(ptr::null(), i32::from(manual_reset), 0, ptr::null()) };
        if h.is_null() {
            return Err(AudioError::Unavailable("CreateEventW failed".into()));
        }
        Ok(Self { handle: h as isize })
    }

    fn raw(&self) -> *mut c_void {
        self.handle as *mut c_void
    }

    fn set(&self) {
        unsafe {
            let _ = SetEvent(self.raw());
        }
    }
}

impl Drop for WinEvent {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                let _ = CloseHandle(self.raw());
            }
        }
    }
}

fn classify_hresult(hr: HResult, context: &str) -> AudioError {
    let hex = format!("0x{:08X}", hr as u32);
    if hr == E_ACCESSDENIED {
        AudioError::Denied(format!("WASAPI access denied ({hex}): {context}"))
    } else if hr == AUDCLNT_E_DEVICE_INVALIDATED
        || hr == AUDCLNT_E_RESOURCES_INVALIDATED
        || hr == AUDCLNT_E_SERVICE_NOT_RUNNING
    {
        AudioError::DeviceLost(format!("WASAPI device lost ({hex}): {context}"))
    } else if hr == AUDCLNT_E_UNSUPPORTED_FORMAT {
        AudioError::Unsupported(format!("WASAPI unsupported format ({hex}): {context}"))
    } else {
        AudioError::Unavailable(format!("WASAPI error {hex}: {context}"))
    }
}

unsafe fn wide_ptr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

fn create_enumerator() -> Result<ComPtr<IMMDeviceEnumeratorVtbl>, AudioError> {
    let mut raw: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        CoCreateInstance(
            &CLSID_MMDEVICE_ENUMERATOR,
            ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMMDEVICE_ENUMERATOR,
            &mut raw,
        )
    };
    if hr < 0 {
        return Err(classify_hresult(hr, "CoCreateInstance(MMDeviceEnumerator)"));
    }
    unsafe { ComPtr::from_raw(raw) }
        .ok_or_else(|| AudioError::Unavailable("null IMMDeviceEnumerator".into()))
}

fn get_device_id(device: &ComPtr<IMMDeviceVtbl>) -> Option<String> {
    let mut wide: *mut u16 = ptr::null_mut();
    let hr = unsafe { (device.vtbl().get_id)(device.raw(), &mut wide) };
    if hr < 0 || wide.is_null() {
        return None;
    }
    let _guard = CoTaskMemGuard(wide);
    Some(unsafe { wide_ptr_to_string(wide) })
}

fn get_device_friendly_name(device: &ComPtr<IMMDeviceVtbl>) -> Option<String> {
    let mut raw_store: *mut c_void = ptr::null_mut();
    let hr =
        unsafe { (device.vtbl().open_property_store)(device.raw(), STGM_READ, &mut raw_store) };
    if hr < 0 {
        return None;
    }
    let store = unsafe { ComPtr::<IPropertyStoreVtbl>::from_raw(raw_store) }?;
    let mut pv = PropVariant::zeroed();
    let hr =
        unsafe { (store.vtbl().get_value)(store.raw(), &PKEY_DEVICE_FRIENDLY_NAME, &mut pv) };
    if hr < 0 || pv.vt != VT_LPWSTR {
        return None;
    }
    let wide = pv.val1 as *const u16;
    if wide.is_null() {
        return None;
    }
    let name = unsafe { wide_ptr_to_string(wide) };
    if name.trim().is_empty() {
        None
    } else {
        Some(name)
    }
}

fn device_to_info(device: &ComPtr<IMMDeviceVtbl>, is_default: bool) -> Option<AudioDeviceInfo> {
    let id = get_device_id(device)?;
    let name = get_device_friendly_name(device).unwrap_or_else(|| id.clone());
    Some(AudioDeviceInfo {
        id,
        name,
        is_default,
    })
}

fn default_device_for_flow(
    enumerator: &ComPtr<IMMDeviceEnumeratorVtbl>,
    flow: i32,
) -> Result<ComPtr<IMMDeviceVtbl>, AudioError> {
    let mut raw: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        (enumerator.vtbl().get_default_audio_endpoint)(enumerator.raw(), flow, E_CONSOLE, &mut raw)
    };
    if hr < 0 {
        return Err(classify_hresult(hr, "GetDefaultAudioEndpoint"));
    }
    unsafe { ComPtr::from_raw(raw) }
        .ok_or_else(|| AudioError::Unavailable("null default audio endpoint".into()))
}

fn list_devices_with_enumerator(
    enumerator: &ComPtr<IMMDeviceEnumeratorVtbl>,
    flow: i32,
) -> Vec<AudioDeviceInfo> {
    let default_id = default_device_for_flow(enumerator, flow)
        .ok()
        .and_then(|dev| get_device_id(&dev));

    let mut raw_col: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        (enumerator.vtbl().enum_audio_endpoints)(
            enumerator.raw(),
            flow,
            DEVICE_STATE_ACTIVE,
            &mut raw_col,
        )
    };
    if hr < 0 {
        return Vec::new();
    }
    let Some(collection) = (unsafe { ComPtr::<IMMDeviceCollectionVtbl>::from_raw(raw_col) }) else {
        return Vec::new();
    };

    let mut count = 0u32;
    let hr = unsafe { (collection.vtbl().get_count)(collection.raw(), &mut count) };
    if hr < 0 {
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let mut raw_dev: *mut c_void = ptr::null_mut();
        let hr = unsafe { (collection.vtbl().item)(collection.raw(), idx, &mut raw_dev) };
        if hr < 0 {
            continue;
        }
        let Some(dev) = (unsafe { ComPtr::<IMMDeviceVtbl>::from_raw(raw_dev) }) else {
            continue;
        };
        let Some(id) = get_device_id(&dev) else {
            continue;
        };
        let is_default = default_id.as_deref() == Some(id.as_str());
        let name = get_device_friendly_name(&dev).unwrap_or_else(|| id.clone());
        out.push(AudioDeviceInfo {
            id,
            name,
            is_default,
        });
    }
    out
}

pub(crate) fn list_input_devices() -> Vec<AudioDeviceInfo> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    let Ok(enumerator) = create_enumerator() else {
        return Vec::new();
    };
    list_devices_with_enumerator(&enumerator, E_CAPTURE)
}

pub(crate) fn default_input_device() -> Option<AudioDeviceInfo> {
    let _com = ComGuard::init().ok()?;
    let enumerator = create_enumerator().ok()?;
    let dev = default_device_for_flow(&enumerator, E_CAPTURE).ok()?;
    device_to_info(&dev, true)
}

pub(crate) fn list_output_devices() -> Vec<AudioDeviceInfo> {
    let Ok(_com) = ComGuard::init() else {
        return Vec::new();
    };
    let Ok(enumerator) = create_enumerator() else {
        return Vec::new();
    };
    list_devices_with_enumerator(&enumerator, E_RENDER)
}

pub(crate) fn default_output_device() -> Option<AudioDeviceInfo> {
    let _com = ComGuard::init().ok()?;
    let enumerator = create_enumerator().ok()?;
    let dev = default_device_for_flow(&enumerator, E_RENDER).ok()?;
    device_to_info(&dev, true)
}

#[derive(Clone, Copy, Debug)]
enum WasapiFormat {
    F32,
    I16,
    I24Le,
    I32,
    U8,
}

impl WasapiFormat {
    fn parse(fmt_ptr: *const WaveFormatEx) -> Result<(Self, AudioStreamConfig), AudioError> {
        if fmt_ptr.is_null() {
            return Err(AudioError::Unsupported("null WAVEFORMATEX".into()));
        }
        let fmt = unsafe { ptr::read_unaligned(fmt_ptr) };
        let tag = fmt.w_format_tag;
        let channels = fmt.n_channels;
        let sample_rate = fmt.n_samples_per_sec;
        let bits = fmt.w_bits_per_sample;
        let cb_size = fmt.cb_size;

        if channels == 0 || sample_rate == 0 {
            return Err(AudioError::Unsupported(format!(
                "invalid WASAPI mix format: rate={sample_rate}, channels={channels}"
            )));
        }

        let sample_fmt = match tag {
            WAVE_FORMAT_IEEE_FLOAT if bits == 32 => Self::F32,
            WAVE_FORMAT_PCM => match bits {
                8 => Self::U8,
                16 => Self::I16,
                24 => Self::I24Le,
                32 => Self::I32,
                other => {
                    return Err(AudioError::Unsupported(format!(
                        "unsupported WASAPI PCM bit depth {other}"
                    )))
                }
            },
            WAVE_FORMAT_EXTENSIBLE if cb_size >= 22 => {
                let ext = unsafe { ptr::read_unaligned(fmt_ptr.cast::<WaveFormatExtensible>()) };
                let sub = ext.sub_format;
                if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                    Self::F32
                } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                    match bits {
                        8 => Self::U8,
                        16 => Self::I16,
                        24 => Self::I24Le,
                        // Includes 24-in-32 MSB-aligned valid bits in 32-bit containers.
                        32 => Self::I32,
                        other => {
                            return Err(AudioError::Unsupported(format!(
                                "unsupported WASAPI extensible PCM bit depth {other}"
                            )))
                        }
                    }
                } else {
                    return Err(AudioError::Unsupported(format!(
                        "unsupported WASAPI extensible subformat (bits={bits})"
                    )));
                }
            }
            other => {
                return Err(AudioError::Unsupported(format!(
                    "unsupported WASAPI format tag 0x{other:04X} (bits={bits})"
                )))
            }
        };

        Ok((
            sample_fmt,
            AudioStreamConfig {
                sample_rate,
                channels,
            },
        ))
    }

    fn sample_bytes(self) -> usize {
        match self {
            Self::F32 | Self::I32 => 4,
            Self::I24Le => 3,
            Self::I16 => 2,
            Self::U8 => 1,
        }
    }

    unsafe fn decode_to_f32(self, data: *const u8, sample_count: usize, out: &mut Vec<f32>) {
        out.clear();
        let raw = std::slice::from_raw_parts(data, sample_count * self.sample_bytes());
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
            Self::I24Le => {
                for chunk in raw.chunks_exact(3) {
                    out.push(pcm_i24_le_to_f32([chunk[0], chunk[1], chunk[2]]));
                }
            }
            Self::I32 => {
                for chunk in raw.chunks_exact(4) {
                    out.push(pcm_i32_to_f32(i32::from_le_bytes([
                        chunk[0], chunk[1], chunk[2], chunk[3],
                    ])));
                }
            }
            Self::U8 => {
                for &b in raw {
                    out.push(pcm_u8_to_f32(b));
                }
            }
        }
    }

    unsafe fn encode_from_f32(self, samples: &[f32], dst: *mut u8) {
        let out = std::slice::from_raw_parts_mut(dst, samples.len() * self.sample_bytes());
        match self {
            Self::F32 => {
                for (i, &s) in samples.iter().enumerate() {
                    let v = if s.is_finite() { s.clamp(-1.0, 1.0) } else { 0.0 };
                    out[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
                }
            }
            Self::I16 => {
                for (i, &s) in samples.iter().enumerate() {
                    out[i * 2..i * 2 + 2].copy_from_slice(&f32_to_pcm_i16(s).to_le_bytes());
                }
            }
            Self::I24Le => {
                for (i, &s) in samples.iter().enumerate() {
                    out[i * 3..i * 3 + 3].copy_from_slice(&f32_to_pcm_i24_le(s));
                }
            }
            Self::I32 => {
                for (i, &s) in samples.iter().enumerate() {
                    out[i * 4..i * 4 + 4].copy_from_slice(&f32_to_pcm_i32(s).to_le_bytes());
                }
            }
            Self::U8 => {
                for (i, &s) in samples.iter().enumerate() {
                    out[i] = f32_to_pcm_u8(s);
                }
            }
        }
    }
}

fn resolve_endpoint(
    enumerator: &ComPtr<IMMDeviceEnumeratorVtbl>,
    flow: i32,
    requested: Option<&str>,
    allow_default_fallback: bool,
    kind: &str,
) -> Result<ComPtr<IMMDeviceVtbl>, AudioError> {
    let devices = list_devices_with_enumerator(enumerator, flow);
    match resolve_device(&devices, requested, allow_default_fallback, kind)? {
        DeviceSelection::Default => default_device_for_flow(enumerator, flow),
        DeviceSelection::Specific(dev) => {
            let mut wide: Vec<u16> = dev.id.encode_utf16().collect();
            wide.push(0);
            let mut raw: *mut c_void = ptr::null_mut();
            let hr =
                unsafe { (enumerator.vtbl().get_device)(enumerator.raw(), wide.as_ptr(), &mut raw) };
            if hr < 0 {
                if allow_default_fallback {
                    return default_device_for_flow(enumerator, flow);
                }
                return Err(classify_hresult(hr, "IMMDeviceEnumerator::GetDevice"));
            }
            unsafe { ComPtr::from_raw(raw) }
                .ok_or_else(|| AudioError::Unavailable("null IMMDevice".into()))
        }
    }
}

fn activate_audio_client(device: &ComPtr<IMMDeviceVtbl>) -> Result<ComPtr<IAudioClientVtbl>, AudioError> {
    let mut raw: *mut c_void = ptr::null_mut();
    let hr = unsafe {
        (device.vtbl().activate)(
            device.raw(),
            &IID_IAUDIO_CLIENT,
            CLSCTX_ALL,
            ptr::null(),
            &mut raw,
        )
    };
    if hr < 0 {
        return Err(classify_hresult(hr, "IMMDevice::Activate(IAudioClient)"));
    }
    unsafe { ComPtr::from_raw(raw) }
        .ok_or_else(|| AudioError::Unavailable("null IAudioClient".into()))
}

fn initialize_shared_client(
    device: &ComPtr<IMMDeviceVtbl>,
    client: ComPtr<IAudioClientVtbl>,
    mix_fmt: *const WaveFormatEx,
    audio_event: &WinEvent,
) -> Result<(ComPtr<IAudioClientVtbl>, bool), AudioError> {
    let mut default_period: i64 = 0;
    let mut min_period: i64 = 0;
    let _ = unsafe {
        (client.vtbl().get_device_period)(client.raw(), &mut default_period, &mut min_period)
    };
    let buffer_hns = if default_period > 0 {
        (default_period.saturating_mul(4)).clamp(400_000, 1_000_000)
    } else {
        500_000
    };

    let hr = unsafe {
        (client.vtbl().initialize)(
            client.raw(),
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            buffer_hns,
            0,
            mix_fmt,
            ptr::null(),
        )
    };
    if hr >= 0 {
        let ev_hr = unsafe { (client.vtbl().set_event_handle)(client.raw(), audio_event.raw()) };
        if ev_hr >= 0 {
            return Ok((client, true));
        }
        return Err(classify_hresult(ev_hr, "IAudioClient::SetEventHandle"));
    }
    // Preserve permission denial immediately without retrying.
    if hr == E_ACCESSDENIED {
        return Err(classify_hresult(hr, "IAudioClient::Initialize"));
    }

    // Release the failed IAudioClient and re-activate a fresh instance before falling back
    // to polling mode, because WASAPI leaves a failed IAudioClient in a tainted state.
    drop(client);
    let poll_client = activate_audio_client(device)?;

    // Fallback to polling mode for virtual drivers that reject event-driven shared mode.
    let hr_poll = unsafe {
        (poll_client.vtbl().initialize)(
            poll_client.raw(),
            AUDCLNT_SHAREMODE_SHARED,
            0,
            buffer_hns,
            0,
            mix_fmt,
            ptr::null(),
        )
    };
    if hr_poll < 0 {
        return Err(classify_hresult(hr_poll, "IAudioClient::Initialize"));
    }
    Ok((poll_client, false))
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
    let requested = device_name.map(str::to_string);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_event = Arc::new(WinEvent::new(true)?);
    let worker_stop = Arc::clone(&stop_flag);
    let worker_stop_event = Arc::clone(&stop_event);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-in".into())
        .spawn(move || {
            let _com = match ComGuard::init() {
                Ok(g) => g,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            // Nested block guarantees every COM pointer drops strictly before `_com`.
            {
                let enumerator = match create_enumerator() {
                    Ok(e) => e,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let device = match resolve_endpoint(
                    &enumerator,
                    E_CAPTURE,
                    requested.as_deref(),
                    allow_default_fallback,
                    "input",
                ) {
                    Ok(d) => d,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let client = match activate_audio_client(&device) {
                    Ok(c) => c,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let mut mix_ptr: *mut WaveFormatEx = ptr::null_mut();
                let hr = unsafe { (client.vtbl().get_mix_format)(client.raw(), &mut mix_ptr) };
                if hr < 0 || mix_ptr.is_null() {
                    let _ = ready_tx.send(Err(classify_hresult(hr, "IAudioClient::GetMixFormat")));
                    return;
                }
                let mix_guard = CoTaskMemGuard(mix_ptr);
                let (sample_fmt, config) = match WasapiFormat::parse(mix_guard.0) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let audio_event = match WinEvent::new(false) {
                    Ok(ev) => ev,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let (client, event_driven) =
                    match initialize_shared_client(&device, client, mix_guard.0, &audio_event) {
                        Ok(v) => v,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };
                drop(mix_guard);

                let mut raw_cap: *mut c_void = ptr::null_mut();
                let hr = unsafe {
                    (client.vtbl().get_service)(
                        client.raw(),
                        &IID_IAUDIO_CAPTURE_CLIENT,
                        &mut raw_cap,
                    )
                };
                if hr < 0 {
                    let _ = ready_tx.send(Err(classify_hresult(
                        hr,
                        "IAudioClient::GetService(IAudioCaptureClient)",
                    )));
                    return;
                }
                let Some(capture) =
                    (unsafe { ComPtr::<IAudioCaptureClientVtbl>::from_raw(raw_cap) })
                else {
                    let _ = ready_tx.send(Err(AudioError::Unavailable(
                        "null IAudioCaptureClient".into(),
                    )));
                    return;
                };

                let mut on_samples = make_samples(config);
                let start_hr = unsafe { (client.vtbl().start)(client.raw()) };
                if start_hr < 0 {
                    let _ = ready_tx.send(Err(classify_hresult(start_hr, "IAudioClient::Start")));
                    return;
                }

                if ready_tx.send(Ok(config)).is_err() {
                    let _ = unsafe { (client.vtbl().stop)(client.raw()) };
                    return;
                }

                let channels = usize::from(config.channels.max(1));
                let mut f32_buf = Vec::<f32>::with_capacity(2048 * channels);
                let handles = [worker_stop_event.raw(), audio_event.raw()];

                'capture: while !worker_stop.load(Ordering::Acquire) {
                    if event_driven {
                        let _ = unsafe {
                            WaitForMultipleObjects(2, handles.as_ptr(), 0, 100)
                        };
                    } else {
                        let _ = unsafe { WaitForSingleObject(worker_stop_event.raw(), 10) };
                    }
                    if worker_stop.load(Ordering::Acquire) {
                        break;
                    }

                    loop {
                        let mut packet_frames = 0u32;
                        let hr = unsafe {
                            (capture.vtbl().get_next_packet_size)(capture.raw(), &mut packet_frames)
                        };
                        if hr < 0 {
                            on_error(classify_hresult(hr, "IAudioCaptureClient::GetNextPacketSize"));
                            break 'capture;
                        }
                        if packet_frames == 0 {
                            break;
                        }

                        let mut data_ptr: *mut u8 = ptr::null_mut();
                        let mut num_frames = 0u32;
                        let mut flags = 0u32;
                        let hr = unsafe {
                            (capture.vtbl().get_buffer)(
                                capture.raw(),
                                &mut data_ptr,
                                &mut num_frames,
                                &mut flags,
                                ptr::null_mut(),
                                ptr::null_mut(),
                            )
                        };
                        if hr == AUDCLNT_S_BUFFER_EMPTY {
                            break;
                        }
                        if hr < 0 {
                            on_error(classify_hresult(hr, "IAudioCaptureClient::GetBuffer"));
                            break 'capture;
                        }

                        let sample_count = (num_frames as usize) * channels;
                        if sample_count > 0 {
                            if (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0 || data_ptr.is_null() {
                                f32_buf.clear();
                                f32_buf.resize(sample_count, 0.0);
                            } else {
                                unsafe {
                                    sample_fmt.decode_to_f32(data_ptr, sample_count, &mut f32_buf);
                                }
                            }
                        }

                        let rel_hr =
                            unsafe { (capture.vtbl().release_buffer)(capture.raw(), num_frames) };
                        if rel_hr < 0 {
                            on_error(classify_hresult(rel_hr, "IAudioCaptureClient::ReleaseBuffer"));
                            break 'capture;
                        }

                        if sample_count > 0 {
                            on_samples(&f32_buf);
                        }
                    }
                }

                let _ = unsafe { (client.vtbl().stop)(client.raw()) };
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio capture thread: {err}")))?;

    let wake_event = Arc::clone(&stop_event);
    let wake: Box<dyn Fn() + Send> = Box::new(move || wake_event.set());

    match ready_rx.recv() {
        Ok(Ok(config)) => Ok((
            InputStream::from_handle(StreamHandle::new(config, stop_flag, Some(wake), worker)),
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
    _preferred_rate: Option<u32>,
    _preferred_channels: Option<u16>,
    make_fill: M,
    mut on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    let requested = device_name.map(str::to_string);
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_event = Arc::new(WinEvent::new(true)?);
    let worker_stop = Arc::clone(&stop_flag);
    let worker_stop_event = Arc::clone(&stop_event);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-out".into())
        .spawn(move || {
            let _com = match ComGuard::init() {
                Ok(g) => g,
                Err(err) => {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            };
            {
                let enumerator = match create_enumerator() {
                    Ok(e) => e,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let device = match resolve_endpoint(
                    &enumerator,
                    E_RENDER,
                    requested.as_deref(),
                    allow_default_fallback,
                    "output",
                ) {
                    Ok(d) => d,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let client = match activate_audio_client(&device) {
                    Ok(c) => c,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let mut mix_ptr: *mut WaveFormatEx = ptr::null_mut();
                let hr = unsafe { (client.vtbl().get_mix_format)(client.raw(), &mut mix_ptr) };
                if hr < 0 || mix_ptr.is_null() {
                    let _ = ready_tx.send(Err(classify_hresult(hr, "IAudioClient::GetMixFormat")));
                    return;
                }
                let mix_guard = CoTaskMemGuard(mix_ptr);
                let (sample_fmt, config) = match WasapiFormat::parse(mix_guard.0) {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let audio_event = match WinEvent::new(false) {
                    Ok(ev) => ev,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let (client, event_driven) =
                    match initialize_shared_client(&device, client, mix_guard.0, &audio_event) {
                        Ok(v) => v,
                        Err(err) => {
                            let _ = ready_tx.send(Err(err));
                            return;
                        }
                    };
                drop(mix_guard);

                let mut buffer_frames = 0u32;
                let hr =
                    unsafe { (client.vtbl().get_buffer_size)(client.raw(), &mut buffer_frames) };
                if hr < 0 || buffer_frames == 0 {
                    let _ =
                        ready_tx.send(Err(classify_hresult(hr, "IAudioClient::GetBufferSize")));
                    return;
                }

                let mut raw_render: *mut c_void = ptr::null_mut();
                let hr = unsafe {
                    (client.vtbl().get_service)(
                        client.raw(),
                        &IID_IAUDIO_RENDER_CLIENT,
                        &mut raw_render,
                    )
                };
                if hr < 0 {
                    let _ = ready_tx.send(Err(classify_hresult(
                        hr,
                        "IAudioClient::GetService(IAudioRenderClient)",
                    )));
                    return;
                }
                let Some(render) =
                    (unsafe { ComPtr::<IAudioRenderClientVtbl>::from_raw(raw_render) })
                else {
                    let _ = ready_tx.send(Err(AudioError::Unavailable(
                        "null IAudioRenderClient".into(),
                    )));
                    return;
                };

                let channels = usize::from(config.channels.max(1));
                let mut f32_buf = vec![0.0f32; (buffer_frames as usize) * channels];
                let mut fill_buffer = make_fill(config);

                // Pre-fill initial buffer before starting the WASAPI render engine.
                {
                    let mut dst: *mut u8 = ptr::null_mut();
                    let hr = unsafe {
                        (render.vtbl().get_buffer)(render.raw(), buffer_frames, &mut dst)
                    };
                    if hr < 0 || dst.is_null() {
                        let _ = ready_tx.send(Err(classify_hresult(
                            hr,
                            "IAudioRenderClient::GetBuffer(prime)",
                        )));
                        return;
                    }
                    f32_buf.fill(0.0);
                    fill_buffer(&mut f32_buf);
                    unsafe {
                        sample_fmt.encode_from_f32(&f32_buf, dst);
                    }
                    let rel_hr =
                        unsafe { (render.vtbl().release_buffer)(render.raw(), buffer_frames, 0) };
                    if rel_hr < 0 {
                        let _ = ready_tx.send(Err(classify_hresult(
                            rel_hr,
                            "IAudioRenderClient::ReleaseBuffer(prime)",
                        )));
                        return;
                    }
                }

                let start_hr = unsafe { (client.vtbl().start)(client.raw()) };
                if start_hr < 0 {
                    let _ = ready_tx.send(Err(classify_hresult(start_hr, "IAudioClient::Start")));
                    return;
                }

                if ready_tx.send(Ok(config)).is_err() {
                    let _ = unsafe { (client.vtbl().stop)(client.raw()) };
                    return;
                }

                let handles = [worker_stop_event.raw(), audio_event.raw()];
                while !worker_stop.load(Ordering::Acquire) {
                    if event_driven {
                        let _ = unsafe {
                            WaitForMultipleObjects(2, handles.as_ptr(), 0, 100)
                        };
                    } else {
                        let _ = unsafe { WaitForSingleObject(worker_stop_event.raw(), 10) };
                    }
                    if worker_stop.load(Ordering::Acquire) {
                        break;
                    }

                    let mut padding = 0u32;
                    let hr =
                        unsafe { (client.vtbl().get_current_padding)(client.raw(), &mut padding) };
                    if hr < 0 {
                        on_error(classify_hresult(hr, "IAudioClient::GetCurrentPadding"));
                        break;
                    }
                    let avail = buffer_frames.saturating_sub(padding);
                    if avail == 0 {
                        continue;
                    }

                    let mut dst: *mut u8 = ptr::null_mut();
                    let hr = unsafe { (render.vtbl().get_buffer)(render.raw(), avail, &mut dst) };
                    if hr < 0 || dst.is_null() {
                        on_error(classify_hresult(hr, "IAudioRenderClient::GetBuffer"));
                        break;
                    }
                    let sample_count = (avail as usize) * channels;
                    f32_buf[..sample_count].fill(0.0);
                    fill_buffer(&mut f32_buf[..sample_count]);
                    unsafe {
                        sample_fmt.encode_from_f32(&f32_buf[..sample_count], dst);
                    }
                    let rel_hr = unsafe { (render.vtbl().release_buffer)(render.raw(), avail, 0) };
                    if rel_hr < 0 {
                        on_error(classify_hresult(rel_hr, "IAudioRenderClient::ReleaseBuffer"));
                        break;
                    }
                }

                let _ = unsafe { (client.vtbl().stop)(client.raw()) };
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio playback thread: {err}")))?;

    let wake_event = Arc::clone(&stop_event);
    let wake: Box<dyn Fn() + Send> = Box::new(move || wake_event.set());

    match ready_rx.recv() {
        Ok(Ok(config)) => Ok((
            OutputStream::from_handle(StreamHandle::new(config, stop_flag, Some(wake), worker)),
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
