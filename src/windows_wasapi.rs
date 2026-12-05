//! WASAPI shared-mode audio for Heya's Windows helpers: device discovery,
//! selection by hashed ID, error mapping and stream setup. Windows converts
//! Heya's format to the device's when it can (AUTOCONVERTPCM); otherwise the
//! stream uses the device's mix format and `Converter` remixes and resamples in
//! Rust. Only the audio, media and call helper processes use this module, on
//! their own threads, never the Slint event loop.
//!
//! Endpoint IDs never leave the helper: settings store
//! sha256("windows:{input}:{endpoint ID}"), as macOS hashes its device UIDs.
// SAFETY: COM is initialized for the calling thread by `Com`, and every
// interface borrows that guard, so it is released first. Strings and formats
// that COM allocates are copied, then freed once with CoTaskMemFree or
// PropVariantClear. Buffers COM returns are read only within their reported
// sizes and before they are released.
#![allow(unsafe_code)]
// Heya-side conversion by choice is for the owner probe. Remove once it is used.
#![cfg_attr(not(test), allow(dead_code))]

use crate::{audio_devices::Device, voice_recorder::Error};
use sha2::{Digest, Sha256};
use std::{marker::PhantomData, time::Duration};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, E_INVALIDARG, PROPERTYKEY},
        Media::Audio::{
            AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            AudioCategory_Communications, AudioClientProperties, DEVICE_STATE_ACTIVE, EDataFlow,
            ERole, IAudioClient, IAudioClient2, IAudioSessionControl2, IAudioSessionManager2,
            IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
            WAVEFORMATEXTENSIBLE_0, eCapture, eCommunications, eConsole, eRender,
        },
        System::Com::{
            CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize, STGM_READ,
            StructuredStorage::{PropVariantClear, PropVariantToStringAlloc},
        },
    },
    core::{GUID, HRESULT, Interface, PWSTR},
};

#[cfg(test)]
#[path = "windows_wasapi_tests.rs"]
mod tests;

/// At most this many endpoints per direction are listed.
const MAX_ENDPOINTS: u32 = 64;
/// HRESULT_FROM_WIN32(ERROR_NOT_FOUND): no endpoint of that kind.
const E_NOTFOUND: HRESULT = HRESULT(0x8007_0490_u32 as i32);
/// PKEY_Device_FriendlyName, from functiondiscoverykeys_devpkey.h.
const FRIENDLY_NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
/// KSDATAFORMAT_SUBTYPE_PCM and _IEEE_FLOAT, from ksmedia.h.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const SPEAKER_FRONT_LEFT_RIGHT: u32 = 0x3;
const SPEAKER_FRONT_CENTER: u32 = 0x4;

/// COM, initialized for this thread (multithreaded apartment) until dropped.
/// Interfaces borrow it, so they are released before CoUninitialize.
pub struct Com(PhantomData<*const ()>);
impl Com {
    pub fn new() -> Result<Self, Error> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map(|()| Self(PhantomData))
            .map_err(|_| Error::Device)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Which default endpoint "System default" means for an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Media playback and voice messages.
    Console,
    /// Calls.
    Communications,
}

/// The settings ID for an endpoint.
pub fn public_id(input: bool, endpoint: &str) -> String {
    format!(
        "{:x}",
        Sha256::digest(format!("windows:{input}:{endpoint}"))
    )
}

/// A device name for display: no control characters, at most 240 characters.
pub fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).take(240).collect();
    if name.trim().is_empty() {
        "Audio device".to_owned()
    } else {
        name
    }
}

fn missing(input: bool) -> Error {
    if input {
        Error::NoInput
    } else {
        Error::Playback
    }
}

/// Every WASAPI failure becomes one of Heya's audio errors. A denied
/// microphone (Settings > Privacy > Microphone) is Permission; no endpoint is
/// NoInput or Playback; anything else, including a device that was removed,
/// is in exclusive use, or an audio service that is not running, is Device
/// for input and Playback for output.
pub fn error_for(code: HRESULT, input: bool) -> Error {
    match code {
        E_ACCESSDENIED if input => Error::Permission,
        E_NOTFOUND => missing(input),
        _ if input => Error::Device,
        _ => Error::Playback,
    }
}

/// The endpoint whose settings ID is `id`. A saved device that is gone is an
/// error, never replaced by another one.
fn select<T>(
    endpoints: Vec<T>,
    input: bool,
    id: &str,
    raw: impl Fn(&T) -> &str,
) -> Result<T, Error> {
    endpoints
        .into_iter()
        .find(|endpoint| public_id(input, raw(endpoint)) == id)
        .ok_or(missing(input))
}

fn flow(input: bool) -> EDataFlow {
    if input { eCapture } else { eRender }
}

fn enumerator(_com: &Com) -> Result<IMMDeviceEnumerator, Error> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(|_| Error::Device)
}

/// Copies and frees a string COM allocated.
fn take_string(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    let value = String::from_utf16_lossy(unsafe { text.as_wide() });
    unsafe { CoTaskMemFree(Some(text.0.cast_const().cast())) };
    Some(value)
}

fn friendly_name(device: &IMMDevice) -> Option<String> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(&FRIENDLY_NAME).ok()?;
        let text = PropVariantToStringAlloc(&value).ok();
        let _ = PropVariantClear(&mut value);
        take_string(text?)
    }
}

struct Endpoint<'com> {
    device: IMMDevice,
    raw: String,
    name: String,
    _com: PhantomData<&'com Com>,
}

/// Active endpoints of one direction. One that disappears while listing is
/// skipped.
fn endpoints(com: &Com, input: bool) -> Result<Vec<Endpoint<'_>>, Error> {
    let collection =
        unsafe { enumerator(com)?.EnumAudioEndpoints(flow(input), DEVICE_STATE_ACTIVE) }
            .map_err(|e| error_for(e.code(), input))?;
    let count = unsafe { collection.GetCount() }
        .map_err(|e| error_for(e.code(), input))?
        .min(MAX_ENDPOINTS);
    Ok((0..count)
        .filter_map(|index| {
            let device = unsafe { collection.Item(index) }.ok()?;
            let raw = take_string(unsafe { device.GetId() }.ok()?)?;
            let name = friendly_name(&device).unwrap_or_default();
            Some(Endpoint {
                device,
                raw,
                name,
                _com: PhantomData,
            })
        })
        .collect())
}

/// Every active input, then every active output, for the settings lists.
pub fn devices() -> Result<Vec<Device>, Error> {
    let com = Com::new()?;
    let mut result = Vec::new();
    for input in [true, false] {
        result.extend(endpoints(&com, input)?.into_iter().map(|endpoint| Device {
            id: public_id(input, &endpoint.raw),
            name: clean_name(&endpoint.name),
            input,
        }));
    }
    Ok(result)
}

/// The endpoint to open: the role's default for an empty `id`, resolved now.
fn endpoint(
    com: &Com,
    input: bool,
    id: &str,
    role: Role,
) -> Result<IMMDevice, (Error, Option<HRESULT>)> {
    if id.is_empty() {
        let role: ERole = match role {
            Role::Console => eConsole,
            Role::Communications => eCommunications,
        };
        let enumerator = enumerator(com).map_err(|error| (error, None))?;
        return unsafe { enumerator.GetDefaultAudioEndpoint(flow(input), role) }
            .map_err(|e| (error_for(e.code(), input), Some(e.code())));
    }
    endpoints(com, input)
        .and_then(|list| select(list, input, id, |e| &e.raw))
        .map(|e| e.device)
        .map_err(|error| (error, None))
}

/// A sample's encoding in a stream buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample {
    F32,
    I16,
    /// 24 bits in three bytes.
    I24,
    /// 32-bit containers, including 24 valid bits stored in the high bytes.
    I32,
}
impl Sample {
    pub fn bytes(self) -> usize {
        match self {
            Self::I16 => 2,
            Self::I24 => 3,
            Self::F32 | Self::I32 => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub rate: u32,
    pub channels: u16,
    pub sample: Sample,
}
impl Format {
    pub fn frame_bytes(self) -> usize {
        usize::from(self.channels) * self.sample.bytes()
    }
    /// The format as WAVE_FORMAT_EXTENSIBLE, for Heya's own 1- and 2-channel
    /// streams.
    fn wave(self) -> WAVEFORMATEXTENSIBLE {
        let bits = (self.sample.bytes() * 8) as u16;
        let block = self.frame_bytes() as u16;
        WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: self.channels,
                nSamplesPerSec: self.rate,
                nAvgBytesPerSec: self.rate * u32::from(block),
                nBlockAlign: block,
                wBitsPerSample: bits,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 {
                wValidBitsPerSample: bits,
            },
            dwChannelMask: if self.channels == 1 {
                SPEAKER_FRONT_CENTER
            } else {
                SPEAKER_FRONT_LEFT_RIGHT
            },
            SubFormat: if self.sample == Sample::F32 {
                SUBTYPE_FLOAT
            } else {
                SUBTYPE_PCM
            },
        }
    }
}

/// A device format Heya can convert to and from, or None.
pub fn parse_format(
    tag: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    subformat: Option<GUID>,
) -> Option<Format> {
    if !(1..=32).contains(&channels) || !(8_000..=768_000).contains(&rate) {
        return None;
    }
    let float = match (tag, subformat) {
        (WAVE_FORMAT_IEEE_FLOAT, _) => true,
        (WAVE_FORMAT_PCM, _) => false,
        (WAVE_FORMAT_EXTENSIBLE, Some(SUBTYPE_FLOAT)) => true,
        (WAVE_FORMAT_EXTENSIBLE, Some(SUBTYPE_PCM)) => false,
        _ => return None,
    };
    let sample = match (float, bits) {
        (true, 32) => Sample::F32,
        (false, 16) => Sample::I16,
        (false, 24) => Sample::I24,
        (false, 32) => Sample::I32,
        _ => return None,
    };
    Some(Format {
        rate,
        channels,
        sample,
    })
}

/// Reads a format COM returned, including its extensible part.
unsafe fn read_format(format: *const WAVEFORMATEX) -> Option<Format> {
    if format.is_null() {
        return None;
    }
    let basic = unsafe { format.read_unaligned() };
    let subformat = (basic.wFormatTag == WAVE_FORMAT_EXTENSIBLE && basic.cbSize >= 22)
        .then(|| unsafe { format.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() }.SubFormat);
    parse_format(
        basic.wFormatTag,
        basic.nChannels,
        basic.nSamplesPerSec,
        basic.wBitsPerSample,
        subformat,
    )
}

/// Who converts between Heya's format and the device's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    /// Windows, if it accepts Heya's format; otherwise Heya.
    Windows,
    /// Heya, always: the stream uses the device's mix format.
    Heya,
}

/// An initialized, stopped shared-mode stream.
pub struct Stream<'com> {
    pub client: IAudioClient,
    /// What Heya reads or writes.
    pub format: Format,
    /// What the buffer holds: `format` when Windows converts, otherwise the
    /// device's mix format, converted by `Converter`.
    pub device: Format,
    /// Whether Windows accepted `format` and converts it. When false, Heya
    /// converts, even if the mix format happens to equal `format`.
    pub windows_converts: bool,
    /// Buffer size in device frames.
    pub frames: u32,
    _com: PhantomData<&'com Com>,
}

/// Opens the endpoint `id` (or the role's default) for `format`, with about
/// `buffer` of buffering.
pub fn open<'com>(
    com: &'com Com,
    input: bool,
    id: &str,
    role: Role,
    format: Format,
    buffer: Duration,
    conversion: Conversion,
) -> Result<Stream<'com>, Error> {
    open_detailed(com, input, id, role, format, buffer, conversion).map_err(|(error, _)| error)
}

/// `open`, also returning the failing Windows call's HRESULT, if one failed.
pub fn open_detailed<'com>(
    com: &'com Com,
    input: bool,
    id: &str,
    role: Role,
    format: Format,
    buffer: Duration,
    conversion: Conversion,
) -> Result<Stream<'com>, (Error, Option<HRESULT>)> {
    let device = endpoint(com, input, id, role)?;
    if role == Role::Communications {
        keep_others_volume(&device);
    }
    let fail = |e: windows::core::Error| (error_for(e.code(), input), Some(e.code()));
    let activate = || {
        let client = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.map_err(fail)?;
        if role == Role::Communications {
            communications(&client);
        }
        Ok(client)
    };
    let duration = i64::try_from(buffer.as_nanos() / 100).unwrap_or(i64::MAX);
    let stream = |client: IAudioClient, device: Format, windows_converts: bool| {
        let frames = unsafe { client.GetBufferSize() }.map_err(fail)?;
        Ok(Stream {
            client,
            format,
            device,
            windows_converts,
            frames,
            _com: PhantomData,
        })
    };
    if conversion == Conversion::Windows {
        let client = activate()?;
        let wave = format.wave();
        let initialized = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                duration,
                0,
                (&raw const wave).cast(),
                None,
            )
        };
        match initialized {
            Ok(()) => return stream(client, format, true),
            Err(e) if ![AUDCLNT_E_UNSUPPORTED_FORMAT, E_INVALIDARG].contains(&e.code()) => {
                return Err(fail(e));
            }
            Err(_) => {}
        }
    }
    // A fresh client: a failed Initialize leaves the first one unusable.
    let client = activate()?;
    let mix = unsafe { client.GetMixFormat() }.map_err(fail)?;
    let initialized = match unsafe { read_format(mix) } {
        Some(device) => {
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, duration, 0, mix, None) }
                .map(|()| device)
                .map_err(fail)
        }
        None => Err((
            if input {
                Error::Device
            } else {
                Error::Playback
            },
            None,
        )),
    };
    unsafe { CoTaskMemFree(Some(mix.cast_const().cast())) };
    stream(client, initialized?, false)
}

/// Opts Heya's audio session out of ducking, before any client of it is
/// activated, so other apps keep their volume during calls. Best effort.
fn keep_others_volume(device: &IMMDevice) {
    let manager = unsafe { device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) };
    if let Ok(session) =
        manager.and_then(|manager| unsafe { manager.GetAudioSessionControl(None, 0) })
        && let Ok(session) = session.cast::<IAudioSessionControl2>()
    {
        let _ = unsafe { session.SetDuckingPreference(true) };
    }
}

/// Marks a fresh client as call audio, before Initialize, so Windows can apply
/// its voice processing (echo cancellation, where the driver offers it).
/// Best effort: Windows plays the stream either way.
fn communications(client: &IAudioClient) {
    let properties = AudioClientProperties {
        cbSize: size_of::<AudioClientProperties>() as u32,
        eCategory: AudioCategory_Communications,
        ..Default::default()
    };
    if let Ok(client) = client.cast::<IAudioClient2>() {
        let _ = unsafe { client.SetClientProperties(&raw const properties) };
    }
}

/// Remixes and resamples interleaved f32 frames between two layouts, for
/// streams that Windows does not convert. Channels map front-first: mono
/// feeds both front speakers, and a mono destination averages the front pair.
pub struct Converter {
    from: usize,
    to: usize,
    resampler: Resampler,
}
impl Converter {
    pub fn new(from: Format, to: Format) -> Self {
        Self {
            from: usize::from(from.channels),
            to: usize::from(to.channels),
            resampler: Resampler::new(usize::from(to.channels), from.rate, to.rate),
        }
    }
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        self.resampler.process(&remix(input, self.from, self.to))
    }
}

pub fn remix(input: &[f32], from: usize, to: usize) -> Vec<f32> {
    if from == to {
        return input.to_vec();
    }
    let mut output = Vec::with_capacity(input.len() / from * to);
    for frame in input.chunks_exact(from) {
        if to == 1 {
            let front = &frame[..from.min(2)];
            output.push(front.iter().sum::<f32>() / front.len() as f32);
            continue;
        }
        for channel in 0..to {
            output.push(match (from, channel) {
                (1, 0 | 1) => frame[0],
                (_, 0 | 1) if channel < from => frame[channel],
                _ => 0.,
            });
        }
    }
    output
}

/// Streaming linear-interpolation resampler. Chunks join seamlessly: the
/// output equals that of the concatenated input, apart from rounding.
pub struct Resampler {
    channels: usize,
    from: i64,
    to: i64,
    /// Next output position times `to`, in input frames from the current
    /// chunk's start. Exact integers, so chunking never changes the output;
    /// -`to` to 0 interpolates from the previous chunk's last frame.
    position: i64,
    previous: Option<Vec<f32>>,
    /// Anti-aliasing before downsampling: interpolation alone folds content
    /// above the new Nyquist frequency back into the audible band.
    low_pass: Option<LowPass>,
}
impl Resampler {
    pub fn new(channels: usize, from: u32, to: u32) -> Self {
        Self {
            channels,
            from: i64::from(from),
            to: i64::from(to),
            position: 0,
            previous: None,
            low_pass: (to < from)
                .then(|| LowPass::new(channels, 0.4 * f64::from(to) / f64::from(from))),
        }
    }
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let channels = self.channels;
        let frames = input.len() / channels;
        if frames == 0 {
            return Vec::new();
        }
        if self.from == self.to {
            return input[..frames * channels].to_vec();
        }
        let filtered;
        let input = match &mut self.low_pass {
            Some(low_pass) => {
                filtered = low_pass.process(&input[..frames * channels]);
                &filtered[..]
            }
            None => input,
        };
        let previous = self
            .previous
            .take()
            .unwrap_or_else(|| input[..channels].to_vec());
        let frame = |index: i64| -> &[f32] {
            if index < 0 {
                &previous
            } else {
                let start = index as usize * channels;
                &input[start..start + channels]
            }
        };
        let last = (frames as i64 - 1) * self.to;
        let mut output =
            Vec::with_capacity((frames * self.to as usize / self.from as usize + 1) * channels);
        while self.position < last {
            let base = self.position.div_euclid(self.to);
            let weight = self.position.rem_euclid(self.to) as f32 / self.to as f32;
            let (a, b) = (frame(base), frame(base + 1));
            output.extend(a.iter().zip(b).map(|(a, b)| a + (b - a) * weight));
            self.position += self.from;
        }
        self.position -= frames as i64 * self.to;
        self.previous = Some(frame(frames as i64 - 1).to_vec());
        output
    }
}
/// An 8th-order Butterworth low-pass: four biquad sections in transposed
/// direct form II, with per-channel state carried across chunks.
pub struct LowPass {
    channels: usize,
    /// b0, b1, b2, a1, a2 for each section.
    sections: Vec<[f64; 5]>,
    /// Two state values per section per channel.
    state: Vec<[f64; 2]>,
}
impl LowPass {
    /// `cutoff` is a fraction of the input sample rate, below 0.5.
    pub fn new(channels: usize, cutoff: f64) -> Self {
        const ORDER: usize = 8;
        let (sin, cos) = (2. * std::f64::consts::PI * cutoff).sin_cos();
        let sections: Vec<[f64; 5]> = (1..=ORDER / 2)
            .map(|k| {
                let angle = (2 * k - 1) as f64 * std::f64::consts::PI / (2 * ORDER) as f64;
                let alpha = sin * angle.cos();
                let a0 = 1. + alpha;
                let b1 = (1. - cos) / a0;
                [b1 / 2., b1, b1 / 2., -2. * cos / a0, (1. - alpha) / a0]
            })
            .collect();
        let state = vec![[0.; 2]; channels * sections.len()];
        Self {
            channels,
            sections,
            state,
        }
    }
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        let count = self.sections.len();
        input
            .iter()
            .enumerate()
            .map(|(index, &sample)| {
                let channel = index % self.channels;
                let mut value = f64::from(sample);
                for (section, &[b0, b1, b2, a1, a2]) in self.sections.iter().enumerate() {
                    let state = &mut self.state[channel * count + section];
                    let out = b0 * value + state[0];
                    state[0] = b1 * value - a1 * out + state[1];
                    state[1] = b2 * value - a2 * out;
                    value = out;
                }
                value as f32
            })
            .collect()
    }
}

/// Appends f32 samples to a device buffer in `sample` encoding, clamped.
pub fn encode(samples: &[f32], sample: Sample, output: &mut Vec<u8>) {
    for value in samples {
        let value = if value.is_nan() {
            0.
        } else {
            value.clamp(-1., 1.)
        };
        match sample {
            Sample::F32 => output.extend_from_slice(&value.to_le_bytes()),
            Sample::I16 => output.extend_from_slice(&((value * 32767.) as i16).to_le_bytes()),
            Sample::I24 => {
                output.extend_from_slice(&((value * 8_388_607.) as i32).to_le_bytes()[..3])
            }
            Sample::I32 => output
                .extend_from_slice(&((f64::from(value) * 2_147_483_647.) as i32).to_le_bytes()),
        }
    }
}

/// f32 samples from a device buffer in `sample` encoding.
pub fn decode(bytes: &[u8], sample: Sample) -> Vec<f32> {
    bytes
        .chunks_exact(sample.bytes())
        .map(|b| match sample {
            Sample::F32 => {
                let value = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                if value.is_finite() {
                    value.clamp(-1., 1.)
                } else {
                    0.
                }
            }
            Sample::I16 => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.,
            Sample::I24 => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.,
            Sample::I32 => {
                (f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) / 2_147_483_648.) as f32
            }
        })
        .collect()
}
