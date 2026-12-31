// SPDX-License-Identifier: Apache-2.0
//! macOS zero-external-crate CoreAudio HAL + AudioToolbox `AudioQueue` backend.
//!
//! - Enumeration reads CoreAudio HAL properties directly without opening any
//!   `AudioUnit`, so listing devices or checking output availability never
//!   triggers a spurious macOS microphone privacy prompt.
//! - Input and output streaming use `AudioQueueNewInput` / `AudioQueueNewOutput`
//!   in packed 32-bit float Linear PCM with synchronous `AudioQueueDispose`
//!   teardown so callbacks never race with context destruction.

use super::{
    enter_audio_callback, resolve_device, AudioDeviceInfo, AudioError, AudioStreamConfig,
    DeviceSelection, InputStream, OutputStream, StreamHandle,
};
use std::ffi::{c_char, c_void, CStr};
use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, TryLockError};
use std::thread;
use std::time::Duration;

type OSStatus = i32;
type AudioObjectID = u32;
type AudioDeviceID = AudioObjectID;
type AudioObjectPropertySelector = u32;
type AudioObjectPropertyScope = u32;
type AudioObjectPropertyElement = u32;
type AudioQueueRef = *mut c_void;
type AudioQueuePropertyID = u32;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFRunLoopRef = *const c_void;
type CFIndex = isize;
type CFStringEncoding = u32;

const fn fourcc(bytes: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*bytes)
}

const K_AUDIO_OBJECT_SYSTEM_OBJECT: AudioObjectID = 1;
const K_AUDIO_OBJECT_UNKNOWN: AudioObjectID = 0;
const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: AudioObjectPropertyScope = fourcc(b"glob");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT: AudioObjectPropertyScope = fourcc(b"inpt");
const K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT: AudioObjectPropertyScope = fourcc(b"outp");
const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: AudioObjectPropertyElement = 0;

const K_AUDIO_HARDWARE_PROPERTY_DEVICES: AudioObjectPropertySelector = fourcc(b"dev#");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE: AudioObjectPropertySelector = fourcc(b"dIn ");
const K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE: AudioObjectPropertySelector =
    fourcc(b"dOut");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_NAME_CFSTRING: AudioObjectPropertySelector = fourcc(b"lnam");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_UID: AudioObjectPropertySelector = fourcc(b"uid ");
const K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION: AudioObjectPropertySelector = fourcc(b"slay");
const K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE: AudioObjectPropertySelector = fourcc(b"nsrt");
const K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE: AudioObjectPropertySelector = fourcc(b"livn");

const K_AUDIO_FORMAT_LINEAR_PCM: u32 = fourcc(b"lpcm");
const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;

const K_AUDIO_QUEUE_PROPERTY_IS_RUNNING: AudioQueuePropertyID = fourcc(b"aqrn");
const K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE: AudioQueuePropertyID = fourcc(b"aqcd");

const K_AUDIO_QUEUE_ERR_INVALID_DEVICE: OSStatus = -66680;
const K_AUDIO_QUEUE_ERR_PERMISSIONS: OSStatus = -66676;
const K_AUDIO_QUEUE_ERR_QUEUE_INVALIDATED: OSStatus = -66671;
const K_AUDIO_HARDWARE_BAD_DEVICE_ERROR: OSStatus = fourcc(b"!dev") as i32;
const K_AUDIO_HARDWARE_NOT_RUNNING_ERROR: OSStatus = fourcc(b"stop") as i32;
const K_AUDIO_HARDWARE_UNSUPPORTED_OP_ERROR: OSStatus = fourcc(b"unop") as i32;
const K_AUDIO_FORMAT_UNSUPPORTED_DATA_FORMAT: OSStatus = fourcc(b"fmt?") as i32;

const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
const QUEUE_BUFFER_COUNT: usize = 3;

#[repr(C)]
struct AudioObjectPropertyAddress {
    m_selector: AudioObjectPropertySelector,
    m_scope: AudioObjectPropertyScope,
    m_element: AudioObjectPropertyElement,
}

#[repr(C)]
struct AudioBuffer {
    m_number_channels: u32,
    m_data_byte_size: u32,
    m_data: *mut c_void,
}

#[repr(C)]
struct AudioBufferList {
    m_number_buffers: u32,
    m_buffers: [AudioBuffer; 1],
}

#[repr(C)]
struct AudioStreamBasicDescription {
    m_sample_rate: f64,
    m_format_id: u32,
    m_format_flags: u32,
    m_bytes_per_packet: u32,
    m_frames_per_packet: u32,
    m_bytes_per_frame: u32,
    m_channels_per_frame: u32,
    m_bits_per_channel: u32,
    m_reserved: u32,
}

#[repr(C)]
struct AudioQueueBuffer {
    m_audio_data_bytes_capacity: u32,
    m_audio_data: *mut c_void,
    m_audio_data_byte_size: u32,
    m_user_data: *mut c_void,
    m_packet_description_capacity: u32,
    m_packet_descriptions: *mut c_void,
    m_packet_description_count: u32,
}

type AudioQueueBufferRef = *mut AudioQueueBuffer;

type AudioQueueInputCallback = unsafe extern "C" fn(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
    in_start_time: *const c_void,
    in_number_packet_descriptions: u32,
    in_packet_descs: *const c_void,
);

type AudioQueueOutputCallback = unsafe extern "C" fn(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
);

type AudioQueuePropertyListenerProc = unsafe extern "C" fn(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_id: AudioQueuePropertyID,
);

#[link(name = "CoreAudio", kind = "framework")]
extern "C" {
    fn AudioObjectGetPropertyDataSize(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        out_data_size: *mut u32,
    ) -> OSStatus;
    fn AudioObjectGetPropertyData(
        in_object_id: AudioObjectID,
        in_address: *const AudioObjectPropertyAddress,
        in_qualifier_data_size: u32,
        in_qualifier_data: *const c_void,
        io_data_size: *mut u32,
        out_data: *mut c_void,
    ) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
    fn CFStringGetMaximumSizeForEncoding(length: CFIndex, encoding: CFStringEncoding) -> CFIndex;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut c_char,
        buffer_size: CFIndex,
        encoding: CFStringEncoding,
    ) -> u8;
    fn CFStringCreateWithBytes(
        alloc: CFTypeRef,
        bytes: *const u8,
        num_bytes: CFIndex,
        encoding: CFStringEncoding,
        is_external_representation: u8,
    ) -> CFStringRef;
}

#[link(name = "AudioToolbox", kind = "framework")]
extern "C" {
    fn AudioQueueNewInput(
        in_format: *const AudioStreamBasicDescription,
        in_callback_proc: AudioQueueInputCallback,
        in_user_data: *mut c_void,
        in_callback_run_loop: CFRunLoopRef,
        in_callback_run_loop_mode: CFStringRef,
        in_flags: u32,
        out_aq: *mut AudioQueueRef,
    ) -> OSStatus;
    fn AudioQueueNewOutput(
        in_format: *const AudioStreamBasicDescription,
        in_callback_proc: AudioQueueOutputCallback,
        in_user_data: *mut c_void,
        in_callback_run_loop: CFRunLoopRef,
        in_callback_run_loop_mode: CFStringRef,
        in_flags: u32,
        out_aq: *mut AudioQueueRef,
    ) -> OSStatus;
    fn AudioQueueSetProperty(
        in_aq: AudioQueueRef,
        in_id: AudioQueuePropertyID,
        in_data: *const c_void,
        in_data_size: u32,
    ) -> OSStatus;
    fn AudioQueueGetProperty(
        in_aq: AudioQueueRef,
        in_id: AudioQueuePropertyID,
        out_data: *mut c_void,
        io_data_size: *mut u32,
    ) -> OSStatus;
    fn AudioQueueAddPropertyListener(
        in_aq: AudioQueueRef,
        in_id: AudioQueuePropertyID,
        in_proc: AudioQueuePropertyListenerProc,
        in_user_data: *mut c_void,
    ) -> OSStatus;
    fn AudioQueueAllocateBuffer(
        in_aq: AudioQueueRef,
        in_buffer_byte_size: u32,
        out_buffer: *mut AudioQueueBufferRef,
    ) -> OSStatus;
    fn AudioQueueEnqueueBuffer(
        in_aq: AudioQueueRef,
        in_buffer: AudioQueueBufferRef,
        in_num_packet_descs: u32,
        in_packet_descs: *const c_void,
    ) -> OSStatus;
    fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> OSStatus;
    fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
    fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> OSStatus;
}

struct CfGuard(CFTypeRef);

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                CFRelease(self.0);
            }
        }
    }
}

fn cf_string_to_rust(cf: CFStringRef) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    unsafe {
        let len = CFStringGetLength(cf);
        let max_bytes = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
        if max_bytes <= 0 {
            return None;
        }
        let mut buf = vec![0u8; max_bytes as usize];
        let ok = CFStringGetCString(
            cf,
            buf.as_mut_ptr().cast::<c_char>(),
            max_bytes,
            K_CF_STRING_ENCODING_UTF8,
        );
        if ok == 0 {
            return None;
        }
        let text = CStr::from_ptr(buf.as_ptr().cast::<c_char>())
            .to_string_lossy()
            .into_owned();
        Some(text)
    }
}

fn rust_to_cf_string(text: &str) -> Option<CfGuard> {
    let cf = unsafe {
        CFStringCreateWithBytes(
            ptr::null(),
            text.as_ptr(),
            text.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    if cf.is_null() {
        None
    } else {
        Some(CfGuard(cf))
    }
}

fn classify_osstatus(status: OSStatus, context: &str) -> AudioError {
    if status == K_AUDIO_QUEUE_ERR_PERMISSIONS {
        AudioError::Denied(format!("CoreAudio permission denied ({status}): {context}"))
    } else if status == K_AUDIO_QUEUE_ERR_INVALID_DEVICE
        || status == K_AUDIO_QUEUE_ERR_QUEUE_INVALIDATED
        || status == K_AUDIO_HARDWARE_BAD_DEVICE_ERROR
        || status == K_AUDIO_HARDWARE_NOT_RUNNING_ERROR
    {
        AudioError::DeviceLost(format!("CoreAudio device lost ({status}): {context}"))
    } else if status == K_AUDIO_HARDWARE_UNSUPPORTED_OP_ERROR
        || status == K_AUDIO_FORMAT_UNSUPPORTED_DATA_FORMAT
    {
        AudioError::Unsupported(format!("CoreAudio unsupported ({status}): {context}"))
    } else {
        AudioError::Unavailable(format!("CoreAudio error {status}: {context}"))
    }
}

fn query_device_cf_string(
    device_id: AudioDeviceID,
    selector: AudioObjectPropertySelector,
    scope: AudioObjectPropertyScope,
) -> Option<String> {
    let addr = AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: scope,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut cf: CFStringRef = ptr::null();
    let mut size = size_of::<CFStringRef>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut size,
            ptr::addr_of_mut!(cf).cast(),
        )
    };
    if status != 0 || cf.is_null() {
        return None;
    }
    let _guard = CfGuard(cf);
    cf_string_to_rust(cf)
}

fn device_channel_count(device_id: AudioDeviceID, scope: AudioObjectPropertyScope) -> u16 {
    let addr = AudioObjectPropertyAddress {
        m_selector: K_AUDIO_DEVICE_PROPERTY_STREAM_CONFIGURATION,
        m_scope: scope,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    let status =
        unsafe { AudioObjectGetPropertyDataSize(device_id, &addr, 0, ptr::null(), &mut size) };
    if status != 0 || (size as usize) < size_of::<AudioBufferList>() {
        return 0;
    }
    let words = (size as usize).div_ceil(size_of::<u64>());
    let mut storage = vec![0u64; words];
    let mut io_size = size;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut io_size,
            storage.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return 0;
    }

    let abl = storage.as_ptr().cast::<AudioBufferList>();
    let num_buffers = unsafe { (*abl).m_number_buffers as usize };
    let buf_offset = offset_of!(AudioBufferList, m_buffers);
    let max_buffers = (io_size as usize)
        .saturating_sub(buf_offset)
        / size_of::<AudioBuffer>();
    let count = num_buffers.min(max_buffers);
    let buffers = unsafe {
        let base = storage.as_ptr().cast::<u8>().add(buf_offset).cast::<AudioBuffer>();
        std::slice::from_raw_parts(base, count)
    };
    let total: u32 = buffers.iter().map(|b| b.m_number_channels).sum();
    total.min(u32::from(u16::MAX)) as u16
}

fn device_nominal_sample_rate(device_id: AudioDeviceID, scope: AudioObjectPropertyScope) -> u32 {
    let addr = AudioObjectPropertyAddress {
        m_selector: K_AUDIO_DEVICE_PROPERTY_NOMINAL_SAMPLE_RATE,
        m_scope: scope,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut rate: f64 = 0.0;
    let mut size = size_of::<f64>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut size,
            ptr::addr_of_mut!(rate).cast(),
        )
    };
    if status == 0 && rate.is_finite() && (8_000.0..=384_000.0).contains(&rate) {
        rate.round() as u32
    } else {
        48_000
    }
}

fn device_is_alive(device_id: AudioDeviceID) -> bool {
    if device_id == K_AUDIO_OBJECT_UNKNOWN {
        return false;
    }
    let addr = AudioObjectPropertyAddress {
        m_selector: K_AUDIO_DEVICE_PROPERTY_DEVICE_IS_ALIVE,
        m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut alive: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            device_id,
            &addr,
            0,
            ptr::null(),
            &mut size,
            ptr::addr_of_mut!(alive).cast(),
        )
    };
    status == 0 && alive != 0
}

fn default_device_id(selector: AudioObjectPropertySelector) -> Option<AudioDeviceID> {
    let addr = AudioObjectPropertyAddress {
        m_selector: selector,
        m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut device_id: AudioDeviceID = K_AUDIO_OBJECT_UNKNOWN;
    let mut size = size_of::<AudioDeviceID>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            0,
            ptr::null(),
            &mut size,
            ptr::addr_of_mut!(device_id).cast(),
        )
    };
    if status == 0 && device_id != K_AUDIO_OBJECT_UNKNOWN {
        Some(device_id)
    } else {
        None
    }
}

fn all_device_ids() -> Vec<AudioDeviceID> {
    let addr = AudioObjectPropertyAddress {
        m_selector: K_AUDIO_HARDWARE_PROPERTY_DEVICES,
        m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
    };
    let mut size = 0u32;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(K_AUDIO_OBJECT_SYSTEM_OBJECT, &addr, 0, ptr::null(), &mut size)
    };
    if status != 0 || size == 0 {
        return Vec::new();
    }
    let count = (size as usize) / size_of::<AudioDeviceID>();
    let mut ids = vec![K_AUDIO_OBJECT_UNKNOWN; count];
    let mut io_size = size;
    let status = unsafe {
        AudioObjectGetPropertyData(
            K_AUDIO_OBJECT_SYSTEM_OBJECT,
            &addr,
            0,
            ptr::null(),
            &mut io_size,
            ids.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    ids.truncate((io_size as usize) / size_of::<AudioDeviceID>());
    ids
}

fn device_info_from_id(
    device_id: AudioDeviceID,
    scope: AudioObjectPropertyScope,
    is_default: bool,
) -> Option<AudioDeviceInfo> {
    if device_channel_count(device_id, scope) == 0 {
        return None;
    }
    let uid = query_device_cf_string(
        device_id,
        K_AUDIO_DEVICE_PROPERTY_DEVICE_UID,
        K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
    )
    .unwrap_or_else(|| format!("coreaudio-{device_id}"));
    let name = query_device_cf_string(device_id, K_AUDIO_DEVICE_PROPERTY_DEVICE_NAME_CFSTRING, scope)
        .or_else(|| {
            query_device_cf_string(
                device_id,
                K_AUDIO_DEVICE_PROPERTY_DEVICE_NAME_CFSTRING,
                K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            )
        })
        .unwrap_or_else(|| uid.clone());
    Some(AudioDeviceInfo {
        id: uid,
        name,
        is_default,
    })
}

fn list_devices_for_scope(
    scope: AudioObjectPropertyScope,
    default_selector: AudioObjectPropertySelector,
) -> Vec<AudioDeviceInfo> {
    let default_id = default_device_id(default_selector);
    all_device_ids()
        .into_iter()
        .filter_map(|id| device_info_from_id(id, scope, Some(id) == default_id))
        .collect()
}

pub(crate) fn list_input_devices() -> Vec<AudioDeviceInfo> {
    list_devices_for_scope(
        K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT,
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
    )
}

pub(crate) fn default_input_device() -> Option<AudioDeviceInfo> {
    let id = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE)?;
    device_info_from_id(id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT, true)
}

pub(crate) fn list_output_devices() -> Vec<AudioDeviceInfo> {
    list_devices_for_scope(
        K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT,
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
    )
}

pub(crate) fn default_output_device() -> Option<AudioDeviceInfo> {
    let id = default_device_id(K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE)?;
    device_info_from_id(id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT, true)
}

fn find_device_id_by_uid(uid: &str) -> Option<AudioDeviceID> {
    all_device_ids().into_iter().find(|&id| {
        query_device_cf_string(
            id,
            K_AUDIO_DEVICE_PROPERTY_DEVICE_UID,
            K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
        )
        .as_deref()
            == Some(uid)
    })
}

fn linear_pcm_f32_asbd(sample_rate: u32, channels: u16) -> AudioStreamBasicDescription {
    let ch = u32::from(channels.max(1));
    let bytes_per_frame = ch * 4;
    AudioStreamBasicDescription {
        m_sample_rate: f64::from(sample_rate.max(1)),
        m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
        m_format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
        m_bytes_per_packet: bytes_per_frame,
        m_frames_per_packet: 1,
        m_bytes_per_frame: bytes_per_frame,
        m_channels_per_frame: ch,
        m_bits_per_channel: 32,
        m_reserved: 0,
    }
}

struct WakeSignal {
    lock: Mutex<bool>,
    cvar: Condvar,
}

impl WakeSignal {
    fn new() -> Self {
        Self {
            lock: Mutex::new(false),
            cvar: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut woken = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        *woken = true;
        self.cvar.notify_all();
    }

    fn wait_timeout(&self, dur: Duration) {
        let mut woken = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if !*woken {
            let (mut guard, _) = self
                .cvar
                .wait_timeout(woken, dur)
                .unwrap_or_else(|e| e.into_inner());
            *guard = false;
        } else {
            *woken = false;
        }
    }
}

fn record_stream_error(
    stop: &AtomicBool,
    lost: &AtomicBool,
    pending_error: &Mutex<Option<AudioError>>,
    wake: &WakeSignal,
    err: AudioError,
) {
    if stop.load(Ordering::Acquire) {
        return;
    }
    let recorded = {
        let mut slot = pending_error.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(err);
            true
        } else {
            false
        }
    };
    if recorded {
        lost.store(true, Ordering::Release);
        wake.notify();
    }
}

unsafe fn teardown_queue_on_startup_err<T>(
    stop: &AtomicBool,
    queue: AudioQueueRef,
    ctx_ptr: *mut T,
) {
    stop.store(true, Ordering::Release);
    if !queue.is_null() {
        let _ = AudioQueueStop(queue, 1);
        let _ = AudioQueueDispose(queue, 1);
    }
    drop(Box::from_raw(ctx_ptr));
}

struct InputContext<F> {
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    wake: Arc<WakeSignal>,
    pending_error: Mutex<Option<AudioError>>,
    on_samples: Mutex<F>,
}

unsafe extern "C" fn input_callback<F>(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
    _in_start_time: *const c_void,
    _in_number_packet_descriptions: u32,
    _in_packet_descs: *const c_void,
) where
    F: FnMut(&[f32]) + Send + 'static,
{
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    // SAFETY: Only construct a shared `&InputContext` because `input_running_listener`
    // and the worker thread concurrently observe `stop`/`lost`/`pending_error` via `&`.
    let ctx = &*(in_user_data as *const InputContext<F>);
    if ctx.stop.load(Ordering::Acquire) {
        return;
    }
    let byte_size = (*in_buffer).m_audio_data_byte_size as usize;
    let data_ptr = (*in_buffer).m_audio_data;
    if byte_size >= size_of::<f32>() && !data_ptr.is_null() {
        let count = byte_size / size_of::<f32>();
        let samples = std::slice::from_raw_parts(data_ptr.cast::<f32>(), count);
        match ctx.on_samples.try_lock() {
            Ok(mut on_samples) => {
                let _cb_guard = enter_audio_callback();
                on_samples(samples);
            }
            Err(TryLockError::Poisoned(err)) => {
                let mut on_samples = err.into_inner();
                let _cb_guard = enter_audio_callback();
                on_samples(samples);
            }
            Err(TryLockError::WouldBlock) => {
                // Drop this single buffer rather than blocking CoreAudio's realtime thread;
                // the buffer is still re-enqueued below.
            }
        }
    }
    if !ctx.stop.load(Ordering::Acquire) {
        let status = AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, ptr::null());
        if status != 0 {
            record_stream_error(
                &ctx.stop,
                &ctx.lost,
                &ctx.pending_error,
                &ctx.wake,
                classify_osstatus(status, "AudioQueueEnqueueBuffer(input)"),
            );
        }
    }
}

unsafe extern "C" fn input_running_listener<F>(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_id: AudioQueuePropertyID,
) where
    F: FnMut(&[f32]) + Send + 'static,
{
    if in_user_data.is_null() || in_id != K_AUDIO_QUEUE_PROPERTY_IS_RUNNING {
        return;
    }
    let ctx = &*(in_user_data as *const InputContext<F>);
    if ctx.stop.load(Ordering::Acquire) {
        return;
    }
    let mut running: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let status = AudioQueueGetProperty(
        in_aq,
        K_AUDIO_QUEUE_PROPERTY_IS_RUNNING,
        ptr::addr_of_mut!(running).cast(),
        &mut size,
    );
    if status == 0 && running == 0 {
        record_stream_error(
            &ctx.stop,
            &ctx.lost,
            &ctx.pending_error,
            &ctx.wake,
            AudioError::DeviceLost(
                "CoreAudio input queue stopped unexpectedly".into(),
            ),
        );
    }
}

struct OutputContext<F> {
    stop: Arc<AtomicBool>,
    lost: Arc<AtomicBool>,
    wake: Arc<WakeSignal>,
    pending_error: Mutex<Option<AudioError>>,
    fill_buffer: Mutex<F>,
}

unsafe fn fill_output_buffer<F>(ctx: &OutputContext<F>, in_buffer: AudioQueueBufferRef)
where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let capacity = (*in_buffer).m_audio_data_bytes_capacity as usize;
    let data_ptr = (*in_buffer).m_audio_data;
    if capacity >= size_of::<f32>() && !data_ptr.is_null() {
        let count = capacity / size_of::<f32>();
        let slice = std::slice::from_raw_parts_mut(data_ptr.cast::<f32>(), count);
        slice.fill(0.0);
        match ctx.fill_buffer.try_lock() {
            Ok(mut fill_buffer) => {
                let _cb_guard = enter_audio_callback();
                fill_buffer(slice);
            }
            Err(TryLockError::Poisoned(err)) => {
                let mut fill_buffer = err.into_inner();
                let _cb_guard = enter_audio_callback();
                fill_buffer(slice);
            }
            Err(TryLockError::WouldBlock) => {
                // Leave buffer zero-filled (silence) instead of blocking CoreAudio's realtime thread.
            }
        }
        (*in_buffer).m_audio_data_byte_size = (count * size_of::<f32>()) as u32;
    }
}

unsafe extern "C" fn output_callback<F>(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
) where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    if in_user_data.is_null() || in_buffer.is_null() {
        return;
    }
    // SAFETY: Only construct a shared `&OutputContext` because `output_running_listener`
    // and the worker thread concurrently observe `stop`/`lost`/`pending_error` via `&`.
    let ctx = &*(in_user_data as *const OutputContext<F>);
    if ctx.stop.load(Ordering::Acquire) {
        return;
    }
    fill_output_buffer(ctx, in_buffer);
    if !ctx.stop.load(Ordering::Acquire) {
        let status = AudioQueueEnqueueBuffer(in_aq, in_buffer, 0, ptr::null());
        if status != 0 {
            record_stream_error(
                &ctx.stop,
                &ctx.lost,
                &ctx.pending_error,
                &ctx.wake,
                classify_osstatus(status, "AudioQueueEnqueueBuffer(output)"),
            );
        }
    }
}

unsafe extern "C" fn output_running_listener<F>(
    in_user_data: *mut c_void,
    in_aq: AudioQueueRef,
    in_id: AudioQueuePropertyID,
) where
    F: FnMut(&mut [f32]) + Send + 'static,
{
    if in_user_data.is_null() || in_id != K_AUDIO_QUEUE_PROPERTY_IS_RUNNING {
        return;
    }
    let ctx = &*(in_user_data as *const OutputContext<F>);
    if ctx.stop.load(Ordering::Acquire) {
        return;
    }
    let mut running: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    let status = AudioQueueGetProperty(
        in_aq,
        K_AUDIO_QUEUE_PROPERTY_IS_RUNNING,
        ptr::addr_of_mut!(running).cast(),
        &mut size,
    );
    if status == 0 && running == 0 {
        record_stream_error(
            &ctx.stop,
            &ctx.lost,
            &ctx.pending_error,
            &ctx.wake,
            AudioError::DeviceLost(
                "CoreAudio output queue stopped unexpectedly".into(),
            ),
        );
    }
}

fn resolve_coreaudio_device(
    selection: DeviceSelection,
    allow_default_fallback: bool,
    default_selector: AudioObjectPropertySelector,
    kind: &str,
) -> Result<(AudioDeviceID, Option<String>), AudioError> {
    match selection {
        DeviceSelection::Default => {
            let id = default_device_id(default_selector).ok_or_else(|| {
                AudioError::Unavailable(format!("no default CoreAudio {kind} device"))
            })?;
            Ok((id, None))
        }
        DeviceSelection::Specific(info) => match find_device_id_by_uid(&info.id) {
            Some(id) => Ok((id, Some(info.id))),
            None if allow_default_fallback => {
                let id = default_device_id(default_selector).ok_or_else(|| {
                    AudioError::Unavailable(format!("CoreAudio {kind} device gone: {}", info.name))
                })?;
                // Clear `target_uid` so we bind the fallback default instead of the vanished UID.
                Ok((id, None))
            }
            None => Err(AudioError::Unavailable(format!(
                "CoreAudio {kind} device gone: {}",
                info.name
            ))),
        },
    }
}

fn bind_queue_device(queue: AudioQueueRef, uid: &str) -> Result<(), AudioError> {
    let cf_uid = rust_to_cf_string(uid)
        .ok_or_else(|| AudioError::Unavailable("failed to create CFString for device UID".into()))?;
    let raw_cf = cf_uid.0;
    let status = unsafe {
        AudioQueueSetProperty(
            queue,
            K_AUDIO_QUEUE_PROPERTY_CURRENT_DEVICE,
            ptr::addr_of!(raw_cf).cast(),
            size_of::<CFStringRef>() as u32,
        )
    };
    if status != 0 {
        return Err(classify_osstatus(status, "AudioQueueSetProperty(CurrentDevice)"));
    }
    Ok(())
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
    let devices = list_input_devices();
    let selection = resolve_device(&devices, device_name, allow_default_fallback, "input")?;
    let (target_device_id, target_uid) = resolve_coreaudio_device(
        selection,
        allow_default_fallback,
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_INPUT_DEVICE,
        "input",
    )?;

    let sample_rate = device_nominal_sample_rate(target_device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT);
    let channels = device_channel_count(target_device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_INPUT).clamp(1, 2);
    let config = AudioStreamConfig {
        sample_rate,
        channels,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let wake_signal = Arc::new(WakeSignal::new());
    let worker_stop = Arc::clone(&stop_flag);
    let worker_wake = Arc::clone(&wake_signal);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-in".into())
        .spawn(move || {
            let lost = Arc::new(AtomicBool::new(false));
            let ctx = Box::new(InputContext {
                stop: Arc::clone(&worker_stop),
                lost: Arc::clone(&lost),
                wake: Arc::clone(&worker_wake),
                pending_error: Mutex::new(None),
                on_samples: Mutex::new(make_samples(config)),
            });
            let ctx_ptr = Box::into_raw(ctx);

            let asbd = linear_pcm_f32_asbd(config.sample_rate, config.channels);
            let mut queue: AudioQueueRef = ptr::null_mut();
            let status = unsafe {
                AudioQueueNewInput(
                    &asbd,
                    input_callback::<F>,
                    ctx_ptr.cast(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    &mut queue,
                )
            };
            if status != 0 || queue.is_null() {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, ptr::null_mut(), ctx_ptr);
                }
                let _ = ready_tx.send(Err(classify_osstatus(status, "AudioQueueNewInput")));
                return;
            }

            if let Some(uid) = target_uid.as_deref() {
                if let Err(err) = bind_queue_device(queue, uid) {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            }

            let _ = unsafe {
                AudioQueueAddPropertyListener(
                    queue,
                    K_AUDIO_QUEUE_PROPERTY_IS_RUNNING,
                    input_running_listener::<F>,
                    ctx_ptr.cast(),
                )
            };

            let frames_per_buf = ((config.sample_rate as usize) / 50).clamp(128, 2048);
            let buf_bytes = (frames_per_buf * usize::from(config.channels) * size_of::<f32>()) as u32;
            for _ in 0..QUEUE_BUFFER_COUNT {
                let mut buf: AudioQueueBufferRef = ptr::null_mut();
                let alloc_st = unsafe { AudioQueueAllocateBuffer(queue, buf_bytes, &mut buf) };
                if alloc_st != 0 || buf.is_null() {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(classify_osstatus(
                        alloc_st,
                        "AudioQueueAllocateBuffer(input)",
                    )));
                    return;
                }
                let enq_st = unsafe { AudioQueueEnqueueBuffer(queue, buf, 0, ptr::null()) };
                if enq_st != 0 {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(classify_osstatus(
                        enq_st,
                        "AudioQueueEnqueueBuffer(input prime)",
                    )));
                    return;
                }
            }

            let start_st = unsafe { AudioQueueStart(queue, ptr::null()) };
            if start_st != 0 {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                }
                let _ = ready_tx.send(Err(classify_osstatus(start_st, "AudioQueueStart(input)")));
                return;
            }

            if ready_tx.send(Ok(config)).is_err() {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                }
                return;
            }

            while !worker_stop.load(Ordering::Acquire) && !lost.load(Ordering::Acquire) {
                worker_wake.wait_timeout(Duration::from_millis(200));
                // Only poll `device_is_alive` when explicitly bound to a specific device UID.
                // Default-device streams (`target_uid.is_none()`) rely on CoreAudio's automatic
                // route migration and `K_AUDIO_QUEUE_PROPERTY_IS_RUNNING` / `lost` notifications.
                if target_uid.is_some()
                    && !worker_stop.load(Ordering::Acquire)
                    && !lost.load(Ordering::Acquire)
                    && !device_is_alive(target_device_id)
                {
                    let ctx_ref = unsafe { &*(ctx_ptr as *const InputContext<F>) };
                    record_stream_error(
                        &ctx_ref.stop,
                        &ctx_ref.lost,
                        &ctx_ref.pending_error,
                        &ctx_ref.wake,
                        AudioError::DeviceLost(
                            "CoreAudio input device disconnected".into(),
                        ),
                    );
                    break;
                }
            }

            // Synchronous immediate teardown waits for any in-flight AudioQueue callback
            // before we reclaim `ctx_ptr` and deliver any pending error on this worker thread.
            let stopped_by_caller = worker_stop.load(Ordering::Acquire);
            worker_stop.store(true, Ordering::Release);
            unsafe {
                let _ = AudioQueueStop(queue, 1);
                let _ = AudioQueueDispose(queue, 1);
            }
            let ctx = unsafe { Box::from_raw(ctx_ptr) };
            if !stopped_by_caller {
                let pending = ctx
                    .pending_error
                    .into_inner()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(err) = pending {
                    let _cb_guard = enter_audio_callback();
                    on_error(err);
                }
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio capture thread: {err}")))?;

    let wake_ref = Arc::clone(&wake_signal);
    let wake: Box<dyn Fn() + Send> = Box::new(move || wake_ref.notify());

    match ready_rx.recv() {
        Ok(Ok(cfg)) => Ok((
            InputStream::from_handle(StreamHandle::new(cfg, stop_flag, Some(wake), worker)),
            cfg,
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
    let devices = list_output_devices();
    let selection = resolve_device(&devices, device_name, allow_default_fallback, "output")?;
    let (target_device_id, target_uid) = resolve_coreaudio_device(
        selection,
        allow_default_fallback,
        K_AUDIO_HARDWARE_PROPERTY_DEFAULT_OUTPUT_DEVICE,
        "output",
    )?;

    let hw_rate = device_nominal_sample_rate(target_device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT);
    let hw_channels =
        device_channel_count(target_device_id, K_AUDIO_OBJECT_PROPERTY_SCOPE_OUTPUT).clamp(1, 2);
    let sample_rate = preferred_rate
        .filter(|&r| (8_000..=384_000).contains(&r))
        .unwrap_or(hw_rate);
    let channels = preferred_channels
        .filter(|&c| (1..=2).contains(&c))
        .unwrap_or(hw_channels);
    let config = AudioStreamConfig {
        sample_rate,
        channels,
    };

    let stop_flag = Arc::new(AtomicBool::new(false));
    let wake_signal = Arc::new(WakeSignal::new());
    let worker_stop = Arc::clone(&stop_flag);
    let worker_wake = Arc::clone(&wake_signal);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<AudioStreamConfig, AudioError>>(1);

    let worker = thread::Builder::new()
        .name("automater-audio-out".into())
        .spawn(move || {
            let lost = Arc::new(AtomicBool::new(false));
            let ctx = Box::new(OutputContext {
                stop: Arc::clone(&worker_stop),
                lost: Arc::clone(&lost),
                wake: Arc::clone(&worker_wake),
                pending_error: Mutex::new(None),
                fill_buffer: Mutex::new(make_fill(config)),
            });
            let ctx_ptr = Box::into_raw(ctx);

            let asbd = linear_pcm_f32_asbd(config.sample_rate, config.channels);
            let mut queue: AudioQueueRef = ptr::null_mut();
            let status = unsafe {
                AudioQueueNewOutput(
                    &asbd,
                    output_callback::<F>,
                    ctx_ptr.cast(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    &mut queue,
                )
            };
            if status != 0 || queue.is_null() {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, ptr::null_mut(), ctx_ptr);
                }
                let _ = ready_tx.send(Err(classify_osstatus(status, "AudioQueueNewOutput")));
                return;
            }

            if let Some(uid) = target_uid.as_deref() {
                if let Err(err) = bind_queue_device(queue, uid) {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(err));
                    return;
                }
            }

            let _ = unsafe {
                AudioQueueAddPropertyListener(
                    queue,
                    K_AUDIO_QUEUE_PROPERTY_IS_RUNNING,
                    output_running_listener::<F>,
                    ctx_ptr.cast(),
                )
            };

            let frames_per_buf = ((config.sample_rate as usize) / 50).clamp(128, 2048);
            let buf_bytes = (frames_per_buf * usize::from(config.channels) * size_of::<f32>()) as u32;
            for _ in 0..QUEUE_BUFFER_COUNT {
                let mut buf: AudioQueueBufferRef = ptr::null_mut();
                let alloc_st = unsafe { AudioQueueAllocateBuffer(queue, buf_bytes, &mut buf) };
                if alloc_st != 0 || buf.is_null() {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(classify_osstatus(
                        alloc_st,
                        "AudioQueueAllocateBuffer(output)",
                    )));
                    return;
                }
                let enq_st = unsafe {
                    fill_output_buffer(&*(ctx_ptr as *const OutputContext<F>), buf);
                    AudioQueueEnqueueBuffer(queue, buf, 0, ptr::null())
                };
                if enq_st != 0 {
                    unsafe {
                        teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                    }
                    let _ = ready_tx.send(Err(classify_osstatus(
                        enq_st,
                        "AudioQueueEnqueueBuffer(output prime)",
                    )));
                    return;
                }
            }

            let start_st = unsafe { AudioQueueStart(queue, ptr::null()) };
            if start_st != 0 {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                }
                let _ = ready_tx.send(Err(classify_osstatus(start_st, "AudioQueueStart(output)")));
                return;
            }

            if ready_tx.send(Ok(config)).is_err() {
                unsafe {
                    teardown_queue_on_startup_err(&worker_stop, queue, ctx_ptr);
                }
                return;
            }

            while !worker_stop.load(Ordering::Acquire) && !lost.load(Ordering::Acquire) {
                worker_wake.wait_timeout(Duration::from_millis(200));
                // Only poll `device_is_alive` when explicitly bound to a specific device UID.
                // Default-device streams (`target_uid.is_none()`) rely on CoreAudio's automatic
                // route migration and `K_AUDIO_QUEUE_PROPERTY_IS_RUNNING` / `lost` notifications.
                if target_uid.is_some()
                    && !worker_stop.load(Ordering::Acquire)
                    && !lost.load(Ordering::Acquire)
                    && !device_is_alive(target_device_id)
                {
                    let ctx_ref = unsafe { &*(ctx_ptr as *const OutputContext<F>) };
                    record_stream_error(
                        &ctx_ref.stop,
                        &ctx_ref.lost,
                        &ctx_ref.pending_error,
                        &ctx_ref.wake,
                        AudioError::DeviceLost(
                            "CoreAudio output device disconnected".into(),
                        ),
                    );
                    break;
                }
            }

            let stopped_by_caller = worker_stop.load(Ordering::Acquire);
            worker_stop.store(true, Ordering::Release);
            unsafe {
                let _ = AudioQueueStop(queue, 1);
                let _ = AudioQueueDispose(queue, 1);
            }
            let ctx = unsafe { Box::from_raw(ctx_ptr) };
            if !stopped_by_caller {
                let pending = ctx
                    .pending_error
                    .into_inner()
                    .unwrap_or_else(|e| e.into_inner());
                if let Some(err) = pending {
                    let _cb_guard = enter_audio_callback();
                    on_error(err);
                }
            }
        })
        .map_err(|err| AudioError::Unavailable(format!("spawn audio playback thread: {err}")))?;

    let wake_ref = Arc::clone(&wake_signal);
    let wake: Box<dyn Fn() + Send> = Box::new(move || wake_ref.notify());

    match ready_rx.recv() {
        Ok(Ok(cfg)) => Ok((
            OutputStream::from_handle(StreamHandle::new(cfg, stop_flag, Some(wake), worker)),
            cfg,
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
