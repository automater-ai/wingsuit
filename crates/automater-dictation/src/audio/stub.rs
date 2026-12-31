// SPDX-License-Identifier: Apache-2.0
//! Fallback audio backend for unsupported targets.

use super::{AudioDeviceInfo, AudioError, AudioStreamConfig, InputStream, OutputStream};

pub(crate) fn list_input_devices() -> Vec<AudioDeviceInfo> {
    Vec::new()
}

pub(crate) fn default_input_device() -> Option<AudioDeviceInfo> {
    None
}

pub(crate) fn list_output_devices() -> Vec<AudioDeviceInfo> {
    Vec::new()
}

pub(crate) fn default_output_device() -> Option<AudioDeviceInfo> {
    None
}

pub(crate) fn open_input_stream<M, F, E>(
    _device_name: Option<&str>,
    _allow_default_fallback: bool,
    _make_samples: M,
    _on_error: E,
) -> Result<(InputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&[f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    Err(AudioError::Unsupported(
        "native audio capture is unsupported on this target".into(),
    ))
}

pub(crate) fn open_output_stream<M, F, E>(
    _device_name: Option<&str>,
    _allow_default_fallback: bool,
    _preferred_rate: Option<u32>,
    _preferred_channels: Option<u16>,
    _make_fill: M,
    _on_error: E,
) -> Result<(OutputStream, AudioStreamConfig), AudioError>
where
    M: FnOnce(AudioStreamConfig) -> F + Send + 'static,
    F: FnMut(&mut [f32]) + Send + 'static,
    E: FnMut(AudioError) + Send + 'static,
{
    Err(AudioError::Unsupported(
        "native audio playback is unsupported on this target".into(),
    ))
}
