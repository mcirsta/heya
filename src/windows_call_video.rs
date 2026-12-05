//! Camera video calls on Windows: Media Foundation's camera source reader and
//! Microsoft's software H.264 encoder and decoder transforms. Runs only in the
//! finite call-video helper. Its main thread decodes the peer's stream; one
//! `heya-call-camera` thread per camera-on period reads and encodes frames.
// SAFETY: COM is initialized on every thread that touches Media Foundation
// (`com`), and Media Foundation is started once per process (`startup`) and
// never shut down; the helper process exits instead. Locked buffers are read
// only within the start and length Media Foundation reports, and before they
// are unlocked. Output buffers handed to `ProcessOutput` are taken back out of
// their `ManuallyDrop` wrappers whatever the result.
#![allow(unsafe_code)]

use crate::{
    call_video::{Device, EDGE, Error, Packet, rotate},
    photos::Pixels,
    windows_wasapi::Com,
};
use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_ACCESSDENIED, E_UNEXPECTED},
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
            LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
            Variant::VARIANT,
        },
    },
    core::{GUID, Interface, w},
};

/// The encoded picture: at most this size, at this rate and bit rate.
const WIDTH: u32 = 640;
const HEIGHT: u32 = 480;
const FPS: u32 = 15;
const BITRATE: u32 = 700_000;
/// An IDR at least this many frames apart.
const GOP: u32 = 15;
/// One frame in Media Foundation's 100 ns units.
const FRAME: i64 = 10_000_000 / FPS as i64;
/// Camera frames closer than this are dropped (15 fps with some jitter).
const FRAME_GAP: Duration = Duration::from_millis(60);
/// Remote frames are shown at most this often.
const REMOTE_GAP: Duration = Duration::from_millis(66);
/// Encoded units waiting for the main thread; beyond this the queue restarts
/// with an IDR.
const QUEUE: usize = 4;
/// Peer streams larger than this are refused.
const MAX_SIDE: u32 = 4096;
const STOP_WAIT: Duration = Duration::from_secs(2);
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Loads and starts Media Foundation once per process. Windows N editions
/// lack it unless the Media Feature Pack is installed; its imports are
/// delay-loaded, so check first.
fn startup() -> Result<(), Error> {
    static STARTED: OnceLock<Result<(), Error>> = OnceLock::new();
    *STARTED.get_or_init(|| {
        for library in [w!("mfplat.dll"), w!("mf.dll"), w!("mfreadwrite.dll")] {
            unsafe { LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|_| Error::Codec)?;
        }
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|_| Error::Codec)
    })
}

/// COM for the calling thread, kept until the thread ends.
fn com() -> Result<(), Error> {
    thread_local!(static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !READY.get() {
        std::mem::forget(Com::new().map_err(|_| Error::Device)?);
        READY.set(true);
    }
    Ok(())
}

fn camera_error(error: windows::core::Error) -> Error {
    match error.code() {
        E_ACCESSDENIED => Error::Permission,
        MF_E_NO_CAPTURE_DEVICES_AVAILABLE => Error::NoCamera,
        _ => Error::Device,
    }
}
fn codec(_: windows::core::Error) -> Error {
    Error::Codec
}

/// A tightly packed NV12 picture with even sides.
#[derive(Clone)]
pub(crate) struct Nv12 {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) data: Vec<u8>,
}

/// Where a picture lies in locked memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Format {
    /// Rows in the luma plane; the chroma plane starts after them.
    rows: u32,
    /// Bytes per row when the buffer offers no 2D lock.
    stride: usize,
    /// The shown area: x, y, width, height.
    crop: (u32, u32, u32, u32),
}

/// The shown area of NV12 memory, repacked; None if it falls outside.
fn repack(
    memory: &[u8],
    scan0: usize,
    pitch: usize,
    rows: u32,
    crop: (u32, u32, u32, u32),
) -> Option<Nv12> {
    let (x, y) = (crop.0 & !1, crop.1 & !1);
    let (width, height) = (crop.2 & !1, crop.3 & !1);
    if width == 0 || height == 0 || pitch < (x + width) as usize {
        return None;
    }
    let mut data = Vec::with_capacity(width as usize * height as usize * 3 / 2);
    let row = |plane: usize, row: u32| {
        let start = scan0
            .checked_add(plane)?
            .checked_add((row as usize).checked_mul(pitch)?)?
            .checked_add(x as usize)?;
        memory.get(start..start.checked_add(width as usize)?)
    };
    for line in y..y + height {
        data.extend_from_slice(row(0, line)?);
    }
    let chroma = pitch.checked_mul(rows as usize)?;
    for line in y / 2..(y + height) / 2 {
        data.extend_from_slice(row(chroma, line)?);
    }
    Some(Nv12 {
        width,
        height,
        data,
    })
}

/// The picture in `sample`, laid out as `format` says.
fn nv12(sample: &IMFSample, format: Format) -> Option<Nv12> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
        let (mut scan0, mut pitch) = (std::ptr::null_mut(), 0);
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        unsafe {
            two_d
                .Lock2DSize(
                    MF2DBuffer_LockFlags_Read,
                    &mut scan0,
                    &mut pitch,
                    &mut start,
                    &mut length,
                )
                .ok()?;
        }
        let picture = (!start.is_null() && pitch > 0)
            .then(|| {
                let memory = unsafe { std::slice::from_raw_parts(start, length as usize) };
                let offset = usize::try_from((scan0 as isize).wrapping_sub(start as isize)).ok()?;
                repack(memory, offset, pitch as usize, format.rows, format.crop)
            })
            .flatten();
        let _ = unsafe { two_d.Unlock2D() };
        picture
    } else {
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        unsafe { buffer.Lock(&mut start, None, Some(&mut length)) }.ok()?;
        let picture = (!start.is_null())
            .then(|| {
                let memory = unsafe { std::slice::from_raw_parts(start, length as usize) };
                repack(memory, 0, format.stride, format.rows, format.crop)
            })
            .flatten();
        let _ = unsafe { buffer.Unlock() };
        picture
    }
}

/// The largest even size within `max_width` x `max_height` with the aspect
/// ratio of `width` x `height`, never larger than it.
fn fit(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let scale = (f64::from(max_width) / f64::from(width))
        .min(f64::from(max_height) / f64::from(height))
        .min(1.);
    let side = |length: u32| (((f64::from(length) * scale) as u32) & !1).max(2);
    (side(width), side(height))
}

/// RGBA within `edge`, BT.601 limited range, nearest-neighbour scaling.
fn nv12_to_rgba(frame: &Nv12, edge: u32) -> Pixels {
    let (source_width, source_height) = (frame.width as usize, frame.height as usize);
    let (width, height) = fit(frame.width, frame.height, edge, edge);
    let (luma, chroma) = frame.data.split_at(source_width * source_height);
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for out_y in 0..height as usize {
        let y = out_y * source_height / height as usize;
        for out_x in 0..width as usize {
            let x = out_x * source_width / width as usize;
            let c = i32::from(luma[y * source_width + x]) - 16;
            let at = (y / 2) * source_width + (x & !1);
            let d = i32::from(chroma[at]) - 128;
            let e = i32::from(chroma[at + 1]) - 128;
            let clamp = |value: i32| ((value + 128) >> 8).clamp(0, 255) as u8;
            rgba.extend_from_slice(&[
                clamp(298 * c + 409 * e),
                clamp(298 * c - 100 * d - 208 * e),
                clamp(298 * c + 516 * d),
                255,
            ]);
        }
    }
    Pixels {
        width,
        height,
        rgba,
    }
}

/// NAL unit types after each start code (3 or 4 bytes), as `pump` reads them.
fn nal_types(unit: &[u8]) -> impl Iterator<Item = u8> + '_ {
    unit.windows(4)
        .filter(|w| w[..3] == [0, 0, 1])
        .map(|w| w[3] & 31)
}

/// An IDR with SPS and PPS in front, after an access unit delimiter if any.
fn with_parameter_sets(unit: Vec<u8>, header: &[u8]) -> Vec<u8> {
    let types: Vec<u8> = nal_types(&unit).collect();
    if header.is_empty() || !types.contains(&5) || types.contains(&7) {
        return unit;
    }
    let at = if types.first() == Some(&9) {
        // The delimiter must stay first: insert before the next start code.
        let mut codes = (0..unit.len().saturating_sub(2)).filter(|&i| unit[i..i + 3] == [0, 0, 1]);
        codes.nth(1).map_or(unit.len(), |i| {
            if i > 0 && unit[i - 1] == 0 { i - 1 } else { i }
        })
    } else {
        0
    };
    let mut joined = Vec::with_capacity(unit.len() + header.len());
    joined.extend_from_slice(&unit[..at]);
    joined.extend_from_slice(header);
    joined.extend_from_slice(&unit[at..]);
    joined
}

/// A 640x480 gradient with a moving bar, so frames differ.
pub(crate) fn synthetic_frame(tick: u32) -> Nv12 {
    let (width, height) = (WIDTH as usize, HEIGHT as usize);
    let bar = (tick as usize * 8) % width;
    let mut data = vec![128; width * height * 3 / 2];
    for y in 0..height {
        for x in 0..width {
            data[y * width + x] = if x.abs_diff(bar) < 16 {
                235
            } else {
                16 + ((x + y) * 219 / (width + height)) as u8
            };
        }
    }
    Nv12 {
        width: WIDTH,
        height: HEIGHT,
        data,
    }
}

fn attributes(count: u32) -> Result<IMFAttributes, Error> {
    let mut attributes = None;
    unsafe { MFCreateAttributes(&mut attributes, count) }.map_err(|_| Error::Device)?;
    attributes.ok_or(Error::Device)
}

fn pair(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

fn video_type(subtype: GUID, width: u32, height: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(kind)
    }
}

/// A blob attribute, or None if it is absent.
fn blob(attributes: &IMFAttributes, key: &GUID) -> Option<Vec<u8>> {
    let size = unsafe { attributes.GetBlobSize(key) }.ok()?;
    let mut bytes = vec![0; size as usize];
    unsafe { attributes.GetBlob(key, &mut bytes, None) }.ok()?;
    Some(bytes)
}

/// A sample holding a copy of `bytes`.
fn sample(bytes: &[u8], time: i64, duration: i64) -> Result<IMFSample, Error> {
    let length = u32::try_from(bytes.len()).map_err(|_| Error::Device)?;
    unsafe {
        let buffer = MFCreateMemoryBuffer(length.max(1)).map_err(|_| Error::Device)?;
        let mut start = std::ptr::null_mut();
        buffer
            .Lock(&mut start, None, None)
            .map_err(|_| Error::Device)?;
        if !start.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
        }
        let _ = buffer.Unlock();
        if start.is_null() {
            return Err(Error::Device);
        }
        buffer.SetCurrentLength(length).map_err(|_| Error::Device)?;
        let sample = MFCreateSample().map_err(|_| Error::Device)?;
        sample.AddBuffer(&buffer).map_err(|_| Error::Device)?;
        let _ = sample.SetSampleTime(time);
        let _ = sample.SetSampleDuration(duration);
        Ok(sample)
    }
}

/// The bytes of a compressed sample.
fn contiguous(sample: &IMFSample) -> Option<Vec<u8>> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let (mut start, mut length) = (std::ptr::null_mut(), 0);
    unsafe { buffer.Lock(&mut start, None, Some(&mut length)) }.ok()?;
    let bytes = (!start.is_null())
        .then(|| unsafe { std::slice::from_raw_parts(start, length as usize) }.to_vec());
    let _ = unsafe { buffer.Unlock() };
    bytes
}

/// One `ProcessOutput` call, with a buffer of at least `size` bytes unless
/// the transform supplies its own.
fn pull(
    mft: &IMFTransform,
    info: &MFT_OUTPUT_STREAM_INFO,
    size: u32,
) -> windows::core::Result<IMFSample> {
    let provides =
        (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
    let sample = if info.dwFlags & provides == 0 {
        let buffer = unsafe {
            MFCreateAlignedMemoryBuffer(
                info.cbSize.max(size).max(1),
                info.cbAlignment.saturating_sub(1),
            )?
        };
        let sample = unsafe { MFCreateSample()? };
        unsafe { sample.AddBuffer(&buffer)? };
        Some(sample)
    } else {
        None
    };
    let mut output = [MFT_OUTPUT_DATA_BUFFER {
        dwStreamID: 0,
        pSample: ManuallyDrop::new(sample),
        dwStatus: 0,
        pEvents: ManuallyDrop::new(None),
    }];
    let mut status = 0;
    let result = unsafe { mft.ProcessOutput(0, &mut output, &mut status) };
    let [mut output] = output;
    let sample = unsafe { ManuallyDrop::take(&mut output.pSample) };
    drop(unsafe { ManuallyDrop::take(&mut output.pEvents) });
    result?;
    sample.ok_or_else(|| E_UNEXPECTED.into())
}

fn begin(mft: &IMFTransform) -> windows::core::Result<()> {
    unsafe {
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
    }
}

/// Microsoft's software H.264 encoder: constrained baseline, low latency,
/// one access unit out per picture in.
pub(crate) struct Encoder {
    mft: IMFTransform,
    codec: ICodecAPI,
    /// SPS and PPS, put in front of IDRs that lack them.
    header: Vec<u8>,
    info: MFT_OUTPUT_STREAM_INFO,
    /// Parameter sets the encoder sent without a picture.
    pending: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}
impl Encoder {
    pub(crate) fn new(width: u32, height: u32) -> Result<Self, Error> {
        let mft: IMFTransform =
            unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(codec)?;
        let api: ICodecAPI = mft.cast().map_err(codec)?;
        unsafe {
            api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true))
                .map_err(codec)?;
            // Best effort: the profile and frame interval below are what count.
            let _ = api.SetValue(
                &CODECAPI_AVEncCommonRateControlMode,
                &VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
            );
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(BITRATE));
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(GOP));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
            // The output type goes first for this encoder.
            let output = video_type(MFVideoFormat_H264, width, height).map_err(codec)?;
            output
                .SetUINT32(&MF_MT_AVG_BITRATE, BITRATE)
                .map_err(codec)?;
            let accepted = [eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_Base]
                .into_iter()
                .any(|profile| {
                    output
                        .SetUINT32(&MF_MT_MPEG2_PROFILE, profile.0 as u32)
                        .is_ok()
                        && mft.SetOutputType(0, &output, 0).is_ok()
                });
            if !accepted {
                return Err(Error::Codec);
            }
            let input = video_type(MFVideoFormat_NV12, width, height).map_err(codec)?;
            mft.SetInputType(0, &input, 0).map_err(codec)?;
            let header = mft
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|kind| blob(&kind, &MF_MT_MPEG_SEQUENCE_HEADER))
                .filter(|header| {
                    header.starts_with(&[0, 0, 1]) || header.starts_with(&[0, 0, 0, 1])
                })
                .unwrap_or_default();
            let info = mft.GetOutputStreamInfo(0).map_err(codec)?;
            begin(&mft).map_err(codec)?;
            Ok(Self {
                mft,
                codec: api,
                header,
                info,
                pending: Vec::new(),
                width,
                height,
            })
        }
    }

    /// Annex B access units for one picture, with their sample times.
    pub(crate) fn encode(
        &mut self,
        frame: &Nv12,
        time: i64,
        keyframe: bool,
    ) -> Result<Vec<(Vec<u8>, i64)>, Error> {
        if keyframe {
            let _ = unsafe {
                self.codec
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))
            };
        }
        let input = sample(&frame.data, time, FRAME)?;
        let mut units = Vec::new();
        if let Err(error) = unsafe { self.mft.ProcessInput(0, &input, 0) } {
            if error.code() != MF_E_NOTACCEPTING {
                return Err(Error::Device);
            }
            self.drain(time, &mut units)?;
            unsafe { self.mft.ProcessInput(0, &input, 0) }.map_err(|_| Error::Device)?;
        }
        self.drain(time, &mut units)?;
        Ok(units)
    }

    fn drain(&mut self, time: i64, units: &mut Vec<(Vec<u8>, i64)>) -> Result<(), Error> {
        let size = self.width * self.height * 3 / 2;
        loop {
            let sample = match pull(&self.mft, &self.info, size) {
                Ok(sample) => sample,
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(_) => return Err(Error::Device),
            };
            let at = unsafe { sample.GetSampleTime() }.unwrap_or(time);
            let mut unit = std::mem::take(&mut self.pending);
            unit.extend(contiguous(&sample).ok_or(Error::Device)?);
            if !nal_types(&unit).any(|kind| (1..=5).contains(&kind)) {
                self.pending = unit;
                continue;
            }
            units.push((with_parameter_sets(unit, &self.header), at));
        }
    }
}

/// Microsoft's software H.264 decoder in low-latency mode, producing NV12.
pub(crate) struct Decoder {
    mft: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    format: Option<Format>,
    /// Whether parameter sets have arrived since the last loss.
    synced: bool,
    time: i64,
}
pub(crate) enum Decoded {
    Frames(Vec<Nv12>),
    NeedKeyframe,
}
impl Decoder {
    pub(crate) fn new() -> Result<Self, Error> {
        let mft: IMFTransform =
            unsafe { CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(codec)?;
        unsafe {
            // Without it the decoder holds pictures back for reordering.
            mft.GetAttributes()
                .and_then(|attributes| attributes.SetUINT32(&MF_LOW_LATENCY, 1))
                .map_err(codec)?;
            let input = MFCreateMediaType().map_err(codec)?;
            input
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(codec)?;
            input
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(codec)?;
            mft.SetInputType(0, &input, 0).map_err(codec)?;
        }
        let mut decoder = Self {
            mft,
            info: MFT_OUTPUT_STREAM_INFO::default(),
            format: None,
            synced: false,
            time: 0,
        };
        decoder.set_output().map_err(|_| Error::Codec)?;
        begin(&decoder.mft).map_err(codec)?;
        Ok(decoder)
    }

    /// Forgets the stream so far; the next picture must bring parameter sets.
    fn reset(&mut self) {
        let _ = unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
        self.synced = false;
    }

    /// Chooses NV12 output and records its layout and buffer size.
    fn set_output(&mut self) -> Result<(), ()> {
        let kind = (0..64)
            .map_while(|index| unsafe { self.mft.GetOutputAvailableType(0, index) }.ok())
            .find(|kind| unsafe { kind.GetGUID(&MF_MT_SUBTYPE) } == Ok(MFVideoFormat_NV12))
            .ok_or(())?;
        unsafe { self.mft.SetOutputType(0, &kind, 0) }.map_err(|_| ())?;
        let current = unsafe { self.mft.GetOutputCurrentType(0) }.map_err(|_| ())?;
        let size = unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|_| ())?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        if !(2..=MAX_SIDE).contains(&width) || !(2..=MAX_SIDE).contains(&height) {
            return Err(());
        }
        let stride = unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
            .map_or(width as usize, |stride| {
                (stride as i32).unsigned_abs() as usize
            });
        let area = blob(&current, &MF_MT_MINIMUM_DISPLAY_APERTURE)
            .and_then(|area| <[u8; 16]>::try_from(area).ok());
        self.format = Some(Format {
            rows: height,
            stride: stride.max(width as usize),
            crop: crate::windows_video::aperture(area, width, height),
        });
        self.info = unsafe { self.mft.GetOutputStreamInfo(0) }.map_err(|_| ())?;
        Ok(())
    }

    /// Decodes one access unit. Damaged or out-of-order input asks for a
    /// keyframe rather than failing the call.
    pub(crate) fn decode(&mut self, unit: &[u8]) -> Result<Decoded, Error> {
        if nal_types(unit).any(|kind| kind == 7) {
            self.synced = true;
        }
        if !self.synced {
            return Ok(Decoded::NeedKeyframe);
        }
        let input = sample(unit, self.time, FRAME)?;
        self.time += FRAME;
        let mut frames = Vec::new();
        let result = match unsafe { self.mft.ProcessInput(0, &input, 0) } {
            Ok(()) => self.drain(&mut frames),
            Err(error) if error.code() == MF_E_NOTACCEPTING => {
                self.drain(&mut frames).and_then(|()| {
                    unsafe { self.mft.ProcessInput(0, &input, 0) }.map_err(|_| ())?;
                    self.drain(&mut frames)
                })
            }
            Err(_) => Err(()),
        };
        if result.is_err() {
            self.reset();
            return Ok(Decoded::NeedKeyframe);
        }
        Ok(Decoded::Frames(frames))
    }

    fn drain(&mut self, frames: &mut Vec<Nv12>) -> Result<(), ()> {
        // Bounded: each picture or format change is one round.
        for _ in 0..16 {
            let format = self.format.ok_or(())?;
            let size =
                u32::try_from(format.stride * format.rows as usize * 3 / 2).map_err(|_| ())?;
            match pull(&self.mft, &self.info, size) {
                Ok(sample) => frames.push(nv12(&sample, format).ok_or(())?),
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.set_output()?,
                Err(_) => return Err(()),
            }
        }
        Err(())
    }
}

/// The default camera, delivering NV12 within 640x480.
struct Camera {
    reader: IMFSourceReader,
    size: (u32, u32),
    _source: Source,
}
/// Shutting the source down releases the camera and its privacy light.
struct Source {
    source: IMFMediaSource,
    activate: IMFActivate,
}
impl Drop for Source {
    fn drop(&mut self) {
        unsafe {
            let _ = self.source.Shutdown();
            let _ = self.activate.ShutdownObject();
        }
    }
}

/// A camera format: whether compressed, width, height and frames per second.
type Mode = (bool, u32, u32, f64);

/// The smallest mode at least 640 wide at 15 fps or more, else the largest;
/// uncompressed before MJPEG at the same size.
fn choose(modes: &[Mode]) -> Option<usize> {
    let fast: Vec<usize> = (0..modes.len())
        .filter(|&i| modes[i].3 >= f64::from(FPS) - 0.5)
        .collect();
    let pool = if fast.is_empty() {
        (0..modes.len()).collect()
    } else {
        fast
    };
    let area = |i: usize| u64::from(modes[i].1) * u64::from(modes[i].2);
    let large: Vec<usize> = pool
        .iter()
        .copied()
        .filter(|&i| modes[i].1 >= WIDTH)
        .collect();
    if large.is_empty() {
        pool.into_iter().max_by_key(|&i| (area(i), !modes[i].0))
    } else {
        // Faster first among equals: frames come at least 60 ms apart.
        large
            .into_iter()
            .min_by_key(|&i| (area(i), modes[i].0, std::cmp::Reverse(modes[i].3 as u32)))
    }
}

fn size_of(kind: &IMFMediaType) -> Option<(u32, u32)> {
    let size = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?;
    let (width, height) = ((size >> 32) as u32, size as u32);
    ((2..=MAX_SIDE).contains(&width) && (2..=MAX_SIDE).contains(&height))
        .then_some((width & !1, height & !1))
}

impl Camera {
    fn open() -> Result<Self, Error> {
        let search = attributes(1)?;
        let mut array: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0;
        unsafe {
            search
                .SetGUID(
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
                    &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
                )
                .map_err(|_| Error::Device)?;
            MFEnumDeviceSources(&search, &mut array, &mut count).map_err(camera_error)?;
        }
        let devices: Vec<IMFActivate> = if array.is_null() {
            Vec::new()
        } else {
            let devices = (0..count as usize)
                .filter_map(|i| unsafe { std::ptr::read(array.add(i)) })
                .collect();
            unsafe { CoTaskMemFree(Some(array as *const _)) };
            devices
        };
        let activate = devices.into_iter().next().ok_or(Error::NoCamera)?;
        let source: IMFMediaSource = unsafe { activate.ActivateObject() }.map_err(camera_error)?;
        let source = Source { source, activate };
        let options = attributes(2)?;
        let reader = unsafe {
            options
                .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                .map_err(|_| Error::Device)?;
            options
                .SetUINT32(&MF_LOW_LATENCY, 1)
                .map_err(|_| Error::Device)?;
            MFCreateSourceReaderFromMediaSource(&source.source, &options).map_err(camera_error)?
        };
        let natives: Vec<IMFMediaType> = (0..256)
            .map_while(|i| unsafe { reader.GetNativeMediaType(VIDEO, i) }.ok())
            .collect();
        let modes: Vec<Mode> = natives
            .iter()
            .map(|kind| {
                let compressed = unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.is_ok_and(|subtype| {
                    subtype == MFVideoFormat_MJPG || subtype == MFVideoFormat_H264
                });
                let (width, height) = size_of(kind).unwrap_or((0, 0));
                let rate = unsafe { kind.GetUINT64(&MF_MT_FRAME_RATE) }.map_or(0., |rate| {
                    f64::from((rate >> 32) as u32) / f64::from((rate as u32).max(1))
                });
                (compressed, width, height, rate)
            })
            .collect();
        let native = choose(&modes)
            .and_then(|i| natives.get(i))
            .ok_or(Error::Device)?;
        unsafe { reader.SetCurrentMediaType(VIDEO, None, native) }.map_err(camera_error)?;
        let (width, height) = size_of(native).ok_or(Error::Device)?;
        let (width, height) = fit(width, height, WIDTH, HEIGHT);
        let rate = unsafe { native.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(pair(FPS, 1));
        let output = |width, height| -> windows::core::Result<()> {
            let kind = video_type(MFVideoFormat_NV12, width, height)?;
            unsafe {
                kind.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
                reader.SetCurrentMediaType(VIDEO, None, &kind)
            }
        };
        if let Err(error) = output(width, height) {
            if error.code() == E_ACCESSDENIED {
                return Err(Error::Permission);
            }
            // Some drivers refuse scaling; their own size is fine if small.
            let (width, height) = size_of(native).ok_or(Error::Device)?;
            if width > WIDTH || height > HEIGHT {
                return Err(Error::Device);
            }
            output(width, height).map_err(camera_error)?;
        }
        let current = unsafe { reader.GetCurrentMediaType(VIDEO) }.map_err(camera_error)?;
        let size = size_of(&current).ok_or(Error::Device)?;
        Ok(Self {
            reader,
            size,
            _source: source,
        })
    }

    /// The next picture, or None if the camera sent only a gap marker.
    fn read(&mut self) -> Result<Option<Nv12>, Error> {
        let (mut flags, mut sample) = (0, None);
        unsafe {
            self.reader
                .ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))
        }
        .map_err(camera_error)?;
        let failed = (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32;
        if flags & failed != 0 {
            return Err(Error::Device);
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            let current =
                unsafe { self.reader.GetCurrentMediaType(VIDEO) }.map_err(camera_error)?;
            self.size = size_of(&current).ok_or(Error::Device)?;
        }
        let Some(sample) = sample else {
            return Ok(None);
        };
        let (width, height) = self.size;
        let format = Format {
            rows: height,
            stride: width as usize,
            crop: (0, 0, width, height),
        };
        nv12(&sample, format).map(Some).ok_or(Error::Device)
    }
}

/// What the camera thread hands to the main thread.
#[derive(Default)]
struct Shared {
    slots: Mutex<Slots>,
    keyframe: AtomicBool,
    stop: AtomicBool,
}
#[derive(Default)]
struct Slots {
    encoded: VecDeque<(Vec<u8>, u32)>,
    local: Option<Pixels>,
    error: Option<Error>,
}
impl Shared {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Media Foundation time (100 ns) as the call's 90 kHz RTP time.
fn rtp(time: i64) -> u32 {
    (time.max(0) as u64 * 9 / 1000) as u32
}

/// Reads, encodes and hands over pictures until told to stop.
fn capture(synthetic: bool, clock: Instant, shared: &Shared) -> Result<(), Error> {
    com()?;
    let mut camera = if synthetic {
        None
    } else {
        Some(Camera::open()?)
    };
    let mut encoder: Option<Encoder> = None;
    let mut last: Option<Instant> = None;
    let (mut tick, mut since_idr) = (0, 0);
    while !shared.stop.load(Ordering::Acquire) {
        let frame = match &mut camera {
            Some(camera) => match camera.read()? {
                Some(frame) => frame,
                None => continue,
            },
            None => {
                if let Some(last) = last {
                    let next = last + Duration::from_nanos(1_000_000_000 / u64::from(FPS));
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
                tick += 1;
                synthetic_frame(tick)
            }
        };
        let now = Instant::now();
        if last.is_some_and(|last| now - last < FRAME_GAP) {
            continue;
        }
        last = Some(now);
        let encoder = match &mut encoder {
            Some(encoder) if (encoder.width, encoder.height) == (frame.width, frame.height) => {
                encoder
            }
            slot => slot.insert(Encoder::new(frame.width, frame.height)?),
        };
        let time = i64::try_from(clock.elapsed().as_nanos() / 100).unwrap_or(i64::MAX);
        let keyframe = shared.keyframe.swap(false, Ordering::AcqRel) || since_idr + 1 >= GOP;
        let units = encoder.encode(&frame, time, keyframe)?;
        let local = nv12_to_rgba(&frame, EDGE);
        let mut slots = shared.slots();
        for (unit, at) in units {
            if nal_types(&unit).any(|kind| kind == 5) {
                since_idr = 0;
            } else {
                since_idr += 1;
            }
            if slots.encoded.len() >= QUEUE {
                slots.encoded.clear();
                shared.keyframe.store(true, Ordering::Release);
            }
            slots.encoded.push_back((unit, rtp(at)));
        }
        slots.local = Some(local);
    }
    Ok(())
}

/// One camera-on period's thread.
struct Capture {
    shared: Arc<Shared>,
    done: mpsc::Receiver<()>,
}
impl Capture {
    /// Returns at once; opening errors arrive through `poll`.
    fn start(synthetic: bool, clock: Instant) -> Result<Self, Error> {
        let shared = Arc::new(Shared::default());
        let (finished, done) = mpsc::channel();
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("heya-call-camera".into())
            .spawn(move || {
                if let Err(error) = capture(synthetic, clock, &worker) {
                    worker.slots().error = Some(error);
                }
                let _ = finished.send(());
            })
            .map_err(|_| Error::Device)?;
        Ok(Self { shared, done })
    }

    /// Stops the thread; a camera stuck in a read is left behind.
    fn stop(self) -> Result<(), Error> {
        self.shared.stop.store(true, Ordering::Release);
        match self.done.recv_timeout(STOP_WAIT) {
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Unresponsive),
            _ => Ok(()),
        }
    }
}

pub struct Video {
    synthetic: bool,
    /// The call's timeline; it continues across camera off and on.
    clock: Instant,
    capture: Option<Capture>,
    decoder: Decoder,
    orientation: u8,
    /// The newest decoded picture not yet shown.
    remote: Option<Nv12>,
    shown: Option<Instant>,
    lost: bool,
}
impl Video {
    pub fn new(synthetic: bool) -> Result<Self, Error> {
        startup()?;
        com()?;
        let clock = Instant::now();
        Ok(Self {
            synthetic,
            clock,
            decoder: Decoder::new()?,
            capture: Some(Capture::start(synthetic, clock)?),
            orientation: 0,
            remote: None,
            shown: None,
            lost: false,
        })
    }
}
impl Device for Video {
    fn poll(&mut self) -> Result<Vec<Packet>, Error> {
        let mut packets = Vec::new();
        // Before any encoded unit, so the helper ends its readiness probe
        // before feeding this camera's later units to the decoder.
        if self.shown.is_none_or(|shown| shown.elapsed() >= REMOTE_GAP)
            && let Some(frame) = self.remote.take()
        {
            if self.shown.is_none() {
                // The probe decoded this camera's own stream; the other
                // side's must start from its own parameter sets.
                self.decoder.reset();
            }
            self.shown = Some(Instant::now());
            let pixels = nv12_to_rgba(&frame, EDGE);
            packets.push(Packet::Remote(rotate(pixels, self.orientation)));
        }
        if let Some(capture) = &self.capture {
            let mut slots = capture.shared.slots();
            if let Some(error) = slots.error.take() {
                return Err(error);
            }
            packets.extend(
                slots
                    .encoded
                    .drain(..)
                    .map(|(unit, at)| Packet::Encoded(unit, at)),
            );
            packets.extend(slots.local.take().map(Packet::Local));
        }
        if std::mem::take(&mut self.lost) {
            packets.push(Packet::NeedKeyframe);
        }
        Ok(packets)
    }

    fn receive(&mut self, data: &[u8], orientation: u8) -> Result<(), Error> {
        self.orientation = orientation;
        match self.decoder.decode(data)? {
            Decoded::Frames(frames) => {
                if let Some(frame) = frames.into_iter().last() {
                    self.remote = Some(frame);
                }
            }
            Decoded::NeedKeyframe => self.lost = true,
        }
        Ok(())
    }

    fn camera(&mut self, enabled: bool) -> Result<(), Error> {
        if enabled {
            if self.capture.is_none() {
                self.capture = Some(Capture::start(self.synthetic, self.clock)?);
            }
            Ok(())
        } else {
            self.capture.take().map_or(Ok(()), Capture::stop)
        }
    }

    fn keyframe(&mut self) {
        if let Some(capture) = &self.capture {
            capture.shared.keyframe.store(true, Ordering::Release);
        }
    }
}
impl Drop for Video {
    fn drop(&mut self) {
        if let Some(capture) = self.capture.take() {
            let _ = capture.stop();
        }
    }
}

#[cfg(test)]
#[path = "windows_call_video_tests.rs"]
mod tests;
