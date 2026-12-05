//! Received-video playback and posters on Windows, through Media Foundation's
//! source reader. Runs only in the finite video helper, on its main thread;
//! Heya's own process never loads Media Foundation.
//!
//! One in-memory copy of the video feeds two readers: video, decoded to RGB32
//! and converted to RGBA here, and audio, decoded to float PCM and played by
//! `windows_playback`'s device, whose position is the clock. Without sound
//! (silent, muted track missing, or after the audio track ends) the clock is
//! the wall clock.
// SAFETY: COM is initialized for this thread by `Com` and Media Foundation by
// `Mf`, which outlive every interface. Locked buffers are read only within the
// start and length Media Foundation reports, and before they are unlocked.
#![allow(unsafe_code)]

use crate::{
    audio::Error as AudioError,
    photos::Pixels,
    video::{self, Error},
    video_process::{Control, Emitter, Header, Progress},
    windows_opus::PcmSource,
    windows_playback::{Device, Feed},
    windows_wasapi::{Com, remix},
};
use std::{
    io::Write,
    marker::PhantomData,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use windows::{
    Win32::{
        Foundation::HGLOBAL,
        Media::MediaFoundation::*,
        System::{
            Com::{IStream, STREAM_SEEK_SET, StructuredStorage::CreateStreamOnHGlobal},
            LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        },
    },
    core::{GUID, Interface, w},
};

/// Posters use the first non-black frame within this much of the start.
const POSTER_SECONDS: f64 = 5.;
const POSTER_EDGE: u32 = 480;
/// Frames are emitted at most this often, as GStreamer's videorate does.
const FRAME_INTERVAL: f64 = 0.04;
const TICK: Duration = Duration::from_millis(10);
const FIRST_FRAME: Duration = Duration::from_secs(15);
/// At most this much silence leads an audio track that starts after the video.
const MAX_GAP_SECONDS: u64 = 10;

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// Media Foundation, started for this thread's COM apartment.
struct Mf<'com>(PhantomData<&'com Com>);
impl<'com> Mf<'com> {
    fn start(_com: &'com Com) -> Result<Self, Error> {
        // Windows N editions lack Media Foundation unless the Media Feature
        // Pack is installed; its imports are delay-loaded, so check first.
        for library in [w!("mfplat.dll"), w!("mfreadwrite.dll")] {
            unsafe { LoadLibraryExW(library, None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|_| Error::NotBuilt)?;
        }
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(|_| Error::Playback)?;
        Ok(Self(PhantomData))
    }
}
impl Drop for Mf<'_> {
    fn drop(&mut self) {
        let _ = unsafe { MFShutdown() };
    }
}

/// The video in a memory stream that readers can share through `Clone`.
fn memory(bytes: Vec<u8>) -> Result<IStream, Error> {
    let length = u32::try_from(bytes.len()).map_err(|_| Error::TooLarge)?;
    let stream =
        unsafe { CreateStreamOnHGlobal(HGLOBAL::default(), true) }.map_err(|_| Error::Playback)?;
    let mut written = 0;
    unsafe { stream.Write(bytes.as_ptr().cast(), length, Some(&mut written)) }
        .ok()
        .map_err(|_| Error::Playback)?;
    if written != length {
        return Err(Error::Playback);
    }
    unsafe { stream.Seek(0, STREAM_SEEK_SET, None) }.map_err(|_| Error::Playback)?;
    Ok(stream)
}

/// A reader of one stream (`VIDEO` or `AUDIO`), decoding to `subtype`.
fn reader(stream: &IStream, index: u32, subtype: GUID) -> Result<IMFSourceReader, Error> {
    let bytes = unsafe { MFCreateMFByteStreamOnStream(stream) }.map_err(|_| Error::Playback)?;
    // A hint, so the MPEG-4 handler (MP4, MOV, 3GP) is chosen directly.
    if let Ok(attributes) = bytes.cast::<IMFAttributes>() {
        let _ = unsafe { attributes.SetString(&MF_BYTESTREAM_CONTENT_TYPE, w!("video/mp4")) };
    }
    let mut attributes = None;
    unsafe { MFCreateAttributes(&mut attributes, 1) }.map_err(|_| Error::Playback)?;
    let attributes = attributes.ok_or(Error::Playback)?;
    if index == VIDEO {
        unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }
            .map_err(|_| Error::Playback)?;
    }
    let codec = |_| Error::Codec;
    let reader =
        unsafe { MFCreateSourceReaderFromByteStream(&bytes, &attributes) }.map_err(codec)?;
    unsafe {
        reader
            .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
            .map_err(codec)?;
        reader.SetStreamSelection(index, true).map_err(codec)?;
        let wanted = MFCreateMediaType().map_err(|_| Error::Playback)?;
        let major = if index == VIDEO {
            MFMediaType_Video
        } else {
            MFMediaType_Audio
        };
        wanted
            .SetGUID(&MF_MT_MAJOR_TYPE, &major)
            .map_err(|_| Error::Playback)?;
        wanted
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|_| Error::Playback)?;
        // Fails for formats Windows cannot decode, such as HEVC on LTSC.
        reader
            .SetCurrentMediaType(index, None, &wanted)
            .map_err(codec)?;
    }
    Ok(reader)
}

/// The whole presentation's length, if the container states it.
fn duration(reader: &IMFSourceReader) -> Option<f64> {
    let value = unsafe {
        reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
    }
    .ok()?;
    let ticks = u64::try_from(&value).ok()?;
    (ticks > 0).then_some(ticks as f64 / 1e7)
}

fn seek(reader: &IMFSourceReader, seconds: f64) -> windows::core::Result<()> {
    let position = (seconds.max(0.) * 1e7).round() as i64;
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &position.into()) }
}

/// How decoded RGB32 frames are laid out and should be shown.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    width: u32,
    height: u32,
    /// Bytes from one row to the next in a contiguous buffer; negative when
    /// rows are stored bottom-up.
    stride: i32,
    /// The displayed area: x, y, width, height.
    crop: (u32, u32, u32, u32),
    /// Pixel aspect ratio.
    par: (u32, u32),
    /// Clockwise quarter turns to show the frame upright.
    orientation: u8,
}
fn ratio(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}
fn layout(current: &IMFMediaType, native: &IMFMediaType) -> Result<Layout, Error> {
    let (width, height) =
        ratio(unsafe { current.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|_| Error::Codec)?);
    if !(1..=16_384).contains(&width) || !(1..=16_384).contains(&height) {
        return Err(Error::Codec);
    }
    let stride = unsafe { current.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
        .map_or(width as i32 * 4, |stride| stride as i32);
    // Decoders may keep these on the compressed type only, so fall back to it.
    let blob = |kind: &IMFMediaType| {
        let mut area = [0; 16];
        unsafe { kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None) }
            .ok()
            .map(|()| area)
    };
    let par = [current, native]
        .into_iter()
        .find_map(|kind| unsafe { kind.GetUINT64(&MF_MT_PIXEL_ASPECT_RATIO) }.ok())
        .map(ratio)
        .filter(|(x, y)| *x > 0 && *y > 0)
        .unwrap_or((1, 1));
    let rotation = unsafe { native.GetUINT32(&MF_MT_VIDEO_ROTATION) }.unwrap_or(0);
    Ok(Layout {
        width,
        height,
        stride,
        crop: aperture(blob(current).or_else(|| blob(native)), width, height),
        par,
        orientation: orientation(rotation),
    })
}

/// An `MFVideoArea` within the frame, or the whole frame.
pub(crate) fn aperture(area: Option<[u8; 16]>, width: u32, height: u32) -> (u32, u32, u32, u32) {
    let full = (0, 0, width, height);
    let Some(area) = area else { return full };
    let x = i64::from(i16::from_le_bytes([area[2], area[3]]));
    let y = i64::from(i16::from_le_bytes([area[6], area[7]]));
    let w = i64::from(i32::from_le_bytes([area[8], area[9], area[10], area[11]]));
    let h = i64::from(i32::from_le_bytes([area[12], area[13], area[14], area[15]]));
    if x < 0 || y < 0 || w < 1 || h < 1 || x + w > i64::from(width) || y + h > i64::from(height) {
        return full;
    }
    (x as u32, y as u32, w as u32, h as u32)
}

/// `MF_MT_VIDEO_ROTATION` degrees as `call_video::rotate` quarter turns.
fn orientation(rotation: u32) -> u8 {
    match rotation {
        90 => 1,
        180 => 2,
        270 => 3,
        _ => 0,
    }
}

/// The displayed size, square pixels, within `edge` and never upscaled
/// beyond what the pixel aspect ratio requires.
fn fit(width: u32, height: u32, par: (u32, u32), edge: u32) -> (u32, u32) {
    let shown = f64::from(width) * f64::from(par.0) / f64::from(par.1);
    let height = f64::from(height);
    let scale = (f64::from(edge) / shown.max(height)).min(1.);
    let side = |length: f64| ((length * scale).round() as u32).clamp(1, edge);
    (side(shown), side(height))
}

/// The cropped area of locked RGB32 memory as RGBA. `scan0` is where row 0
/// starts within `memory`; None if any row falls outside it.
fn crop_rows(
    memory: &[u8],
    scan0: isize,
    pitch: isize,
    crop: (u32, u32, u32, u32),
) -> Option<Vec<u8>> {
    let (x, y, width, height) = crop;
    let row_bytes = width as usize * 4;
    let mut rgba = Vec::with_capacity(row_bytes * height as usize);
    for row in y..y + height {
        let start = scan0
            .checked_add(isize::try_from(row).ok()?.checked_mul(pitch)?)?
            .checked_add(x as isize * 4)?;
        let start = usize::try_from(start).ok()?;
        let pixels = memory.get(start..start.checked_add(row_bytes)?)?;
        for bgrx in pixels.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[bgrx[2], bgrx[1], bgrx[0], 255]);
        }
    }
    Some(rgba)
}

/// A decoded frame and the layout it was decoded with.
struct Frame {
    at: f64,
    sample: IMFSample,
    layout: Layout,
}
impl Frame {
    /// Upright RGBA within `edge`.
    fn pixels(&self, edge: u32) -> Result<Pixels, Error> {
        let layout = self.layout;
        let buffer =
            unsafe { self.sample.ConvertToContiguousBuffer() }.map_err(|_| Error::Codec)?;
        let rgba = (if let Ok(two_d) = buffer.cast::<IMF2DBuffer2>() {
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
                    .map_err(|_| Error::Codec)?;
            }
            let rgba = (!start.is_null()).then(|| {
                let memory = unsafe { std::slice::from_raw_parts(start, length as usize) };
                let offset = (scan0 as isize).wrapping_sub(start as isize);
                crop_rows(memory, offset, pitch as isize, layout.crop)
            });
            let _ = unsafe { two_d.Unlock2D() };
            rgba.flatten()
        } else {
            let (mut start, mut length) = (std::ptr::null_mut(), 0);
            unsafe { buffer.Lock(&mut start, None, Some(&mut length)) }
                .map_err(|_| Error::Codec)?;
            let rgba = (!start.is_null()).then(|| {
                let memory = unsafe { std::slice::from_raw_parts(start, length as usize) };
                let pitch = layout.stride as isize;
                let scan0 = if pitch < 0 {
                    (layout.height as isize - 1) * -pitch
                } else {
                    0
                };
                crop_rows(memory, scan0, pitch, layout.crop)
            });
            let _ = unsafe { buffer.Unlock() };
            rgba.flatten()
        })
        .ok_or(Error::Codec)?;
        let (_, _, width, height) = layout.crop;
        let (shown_width, shown_height) = fit(width, height, layout.par, edge);
        let image = image::RgbaImage::from_raw(width, height, rgba).ok_or(Error::Codec)?;
        let image = if (shown_width, shown_height) == (width, height) {
            image
        } else if shown_width <= width && shown_height <= height {
            image::imageops::thumbnail(&image, shown_width, shown_height)
        } else {
            image::imageops::resize(
                &image,
                shown_width,
                shown_height,
                image::imageops::FilterType::Triangle,
            )
        };
        let pixels = Pixels {
            width: image.width(),
            height: image.height(),
            rgba: image.into_raw(),
        };
        Ok(crate::call_video::rotate(pixels, layout.orientation))
    }
}

/// The video track.
struct Video {
    reader: IMFSourceReader,
    native: IMFMediaType,
    layout: Layout,
    eos: bool,
}
impl Video {
    fn open(stream: &IStream) -> Result<Self, Error> {
        let reader = reader(stream, VIDEO, MFVideoFormat_RGB32)?;
        let native = unsafe { reader.GetNativeMediaType(VIDEO, 0) }.map_err(|_| Error::Codec)?;
        let current = unsafe { reader.GetCurrentMediaType(VIDEO) }.map_err(|_| Error::Codec)?;
        let layout = layout(&current, &native)?;
        Ok(Self {
            reader,
            native,
            layout,
            eos: false,
        })
    }
    /// The next frame, or None at the end.
    fn next(&mut self) -> Result<Option<Frame>, Error> {
        while !self.eos {
            let (mut flags, mut at, mut sample) = (0, 0, None);
            unsafe {
                self.reader.ReadSample(
                    VIDEO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut at),
                    Some(&mut sample),
                )
            }
            .map_err(|_| Error::Codec)?;
            let flags = flags as i32;
            if flags & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err(Error::Codec);
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 != 0 {
                let current =
                    unsafe { self.reader.GetCurrentMediaType(VIDEO) }.map_err(|_| Error::Codec)?;
                self.layout = layout(&current, &self.native)?;
            }
            if let Some(sample) = sample {
                return Ok(Some(Frame {
                    at: at as f64 / 1e7,
                    sample,
                    layout: self.layout,
                }));
            }
            self.eos = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0;
        }
        Ok(None)
    }
    fn seek(&mut self, seconds: f64) -> Result<(), Error> {
        seek(&self.reader, seconds).map_err(|_| Error::Seek)?;
        self.eos = false;
        Ok(())
    }
}

/// The audio track as float PCM, for `windows_playback`'s device.
pub(crate) struct Audio {
    reader: IMFSourceReader,
    rate: u32,
    source_channels: u16,
    frames: u64,
    /// After a seek: drop decoded audio before this time, in 100 ns units.
    trim: Option<i64>,
}
// SAFETY: created, used and dropped only on the helper's main thread; `Send`
// is required by `PcmSource`, and Media Foundation objects are free-threaded.
unsafe impl Send for Audio {}
impl Audio {
    /// None when there is no audio track or Windows cannot decode it; the
    /// video then plays without sound.
    fn open(stream: &IStream, duration: Option<f64>) -> Option<Self> {
        let stream = unsafe { stream.Clone() }.ok()?;
        let reader = reader(&stream, AUDIO, MFAudioFormat_Float).ok()?;
        let current = unsafe { reader.GetCurrentMediaType(AUDIO) }.ok()?;
        let rate = unsafe { current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND) }.ok()?;
        let channels = unsafe { current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS) }.ok()?;
        if !(8_000..=192_000).contains(&rate) || !(1..=8).contains(&channels) {
            return None;
        }
        Some(Self {
            reader,
            rate,
            source_channels: channels as u16,
            // Unknown length: never clamp seeks; the reader reports the end.
            frames: duration.map_or(u64::MAX / 2, |seconds| (seconds * f64::from(rate)) as u64),
            trim: None,
        })
    }
}
impl PcmSource for Audio {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.source_channels.min(2)
    }
    fn frames(&self) -> u64 {
        self.frames
    }
    fn read(&mut self, output: &mut Vec<f32>) -> Result<usize, AudioError> {
        // Zero means the end to the feed, so keep reading past empty samples
        // and buffers trimmed away entirely after a seek.
        loop {
            let (mut flags, mut at, mut sample) = (0, 0, None);
            unsafe {
                self.reader.ReadSample(
                    AUDIO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut at),
                    Some(&mut sample),
                )
            }
            .map_err(|_| AudioError::Codec)?;
            let flags = flags as i32;
            if flags & MF_SOURCE_READERF_ERROR.0 != 0 {
                return Err(AudioError::Codec);
            }
            if let Some(sample) = sample {
                let samples = pcm(&sample)?;
                let channels = usize::from(self.source_channels);
                let available = samples.len() / channels;
                let before = output.len();
                let mut skip = 0;
                // After a seek (or at the start), audio lines up with media time:
                // decoded audio before the target is cut, and a track starting
                // after it begins with silence.
                if let Some(trim) = self.trim {
                    let offset = ((trim - at) as f64 * f64::from(self.rate) / 1e7).round() as i64;
                    if offset >= available as i64 {
                        continue;
                    }
                    self.trim = None;
                    if offset >= 0 {
                        skip = offset as usize * channels;
                    } else {
                        let silence = offset
                            .unsigned_abs()
                            .min(MAX_GAP_SECONDS * u64::from(self.rate))
                            as usize;
                        output.resize(before + silence * usize::from(self.channels()), 0.);
                    }
                }
                let kept = &samples[skip..available * channels];
                if channels > 2 {
                    output.extend(remix(kept, channels, 2));
                } else {
                    output.extend_from_slice(kept);
                }
                let frames = (output.len() - before) / usize::from(self.channels());
                if frames > 0 {
                    return Ok(frames);
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 != 0 {
                return Ok(0);
            }
        }
    }
    fn seek(&mut self, frame: u64) -> Result<(), AudioError> {
        let seconds = frame as f64 / f64::from(self.rate);
        seek(&self.reader, seconds).map_err(|_| AudioError::Codec)?;
        self.trim = Some((seconds * 1e7).round() as i64);
        Ok(())
    }
}

/// A sample's float PCM.
fn pcm(sample: &IMFSample) -> Result<Vec<f32>, AudioError> {
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|_| AudioError::Codec)?;
    let (mut start, mut length) = (std::ptr::null_mut(), 0);
    unsafe { buffer.Lock(&mut start, None, Some(&mut length)) }.map_err(|_| AudioError::Codec)?;
    let samples = if start.is_null() {
        Vec::new()
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(start, length as usize) };
        bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| {
                let sample = f32::from_le_bytes(*bytes);
                if sample.is_finite() { sample } else { 0. }
            })
            .collect()
    };
    let _ = unsafe { buffer.Unlock() };
    Ok(samples)
}

/// Caps emitted frames at one per `FRAME_INTERVAL` of media time.
struct Pace {
    next: f64,
}
impl Pace {
    fn new() -> Self {
        Self {
            next: f64::NEG_INFINITY,
        }
    }
    fn admit(&mut self, at: f64) -> bool {
        if at < self.next - 1e-6 {
            return false;
        }
        self.next = (self.next + FRAME_INTERVAL).max(at);
        true
    }
}

/// Playback position: the audio device's while it plays the audio track,
/// otherwise wall-clock time from where the audio (or a seek) left off.
struct Clock<'com> {
    device: Option<Device<'com>>,
    gain: f32,
    audio_done: bool,
    playing: bool,
    /// Position, and since when it has advanced in real time.
    wall: (f64, Option<Instant>),
}
impl Clock<'_> {
    fn audio(&self) -> Option<&Device<'_>> {
        self.device.as_ref().filter(|_| !self.audio_done)
    }
    fn position(&self) -> f64 {
        match self.audio() {
            Some(device) => device.position(),
            None => {
                self.wall.0
                    + self
                        .wall
                        .1
                        .map_or(0., |since| since.elapsed().as_secs_f64())
            }
        }
    }
    fn set_playing(&mut self, playing: bool) -> Result<(), Error> {
        self.wall = (self.position(), playing.then(Instant::now));
        self.playing = playing;
        if let Some(device) = &mut self.device {
            device.set_playing(playing).map_err(sound)?;
        }
        Ok(())
    }
    fn set_muted(&mut self, muted: bool) -> Result<(), Error> {
        let gain = if muted { 0. } else { self.gain };
        if let Some(device) = &mut self.device
            && device.gain() != gain
        {
            device.set_gain(gain);
            // Drops audio queued at the old volume.
            let at = device.live_position().map_err(sound)?;
            device.reposition(at, 1.).map_err(sound)?;
        }
        Ok(())
    }
    fn seek(&mut self, seconds: f64) -> Result<(), Error> {
        if let Some(device) = &mut self.device {
            device.reposition(seconds, 1.).map_err(sound)?;
        }
        self.audio_done = false;
        self.wall = (seconds, self.playing.then(Instant::now));
        Ok(())
    }
    /// Tops up the audio device; when the audio track ends, time continues
    /// on the wall clock.
    fn tick(&mut self) -> Result<(), Error> {
        if let Some(device) = &mut self.device
            && !self.audio_done
            && device.refill().map_err(sound)?
        {
            self.wall = (device.position(), self.playing.then(Instant::now));
            self.audio_done = true;
        }
        Ok(())
    }
    /// Nothing left to hear.
    fn audio_finished(&self) -> bool {
        self.audio().is_none()
    }
}
fn sound(error: AudioError) -> Error {
    match error {
        AudioError::Codec => Error::Codec,
        _ => Error::Playback,
    }
}

pub fn play(
    bytes: Vec<u8>,
    header: Header,
    control: &mut watch::Receiver<Control>,
    output: &mut Emitter<impl Write>,
) -> Result<(), Error> {
    // Dropped in reverse: the device and readers, then MFShutdown, then COM.
    let com = Com::new().map_err(|_| Error::Playback)?;
    let _mf = Mf::start(&com)?;
    let stream = memory(bytes)?;
    let mut video = Video::open(&stream)?;
    if header.poster {
        return poster(&mut video, output);
    }
    let duration = duration(&video.reader);
    if duration.is_some_and(|seconds| seconds > video::MAX_SECONDS) {
        return Err(Error::TooLarge);
    }
    let gain = header.settings.output_volume.min(100) as f32 / 100.;
    let device = match (header.silent, Audio::open(&stream, duration)) {
        (false, Some(audio)) => {
            if !header.settings.valid() {
                return Err(Error::Playback);
            }
            let mut device = Device::open(
                &com,
                &header.settings.output.id,
                Feed::new(Box::new(audio)),
                gain,
            )
            .map_err(sound)?;
            device.reposition(0., 1.).map_err(sound)?;
            Some(device)
        }
        _ => None,
    };
    let mut clock = Clock {
        device,
        gain,
        audio_done: false,
        playing: false,
        wall: (0., None),
    };
    let mut applied: Option<Control> = None;
    let mut pace = Pace::new();
    let mut pending: Option<Frame> = None;
    // Shown even while paused: the first frame, and the frame after a seek.
    let mut forced = Some(0.);
    let (mut saw_frame, mut last) = (false, 0.);
    let started = Instant::now();
    let mut reported = started - Duration::from_secs(1);
    loop {
        let tick = Instant::now();
        let c = control.borrow_and_update().clone();
        if c.stop || control.has_changed().is_err() {
            return Ok(());
        }
        let first = applied.is_none();
        let before = applied.replace(c.clone()).unwrap_or_default();
        if first || c.muted != before.muted {
            clock.set_muted(c.muted)?;
        }
        if first || c.playing != before.playing {
            clock.set_playing(c.playing)?;
        }
        if c.seek != before.seek
            && let Some((_, seconds)) = c.seek
        {
            let seconds = duration.map_or(seconds, |length| seconds.min(length));
            video.seek(seconds)?;
            clock.seek(seconds)?;
            pending = None;
            pace = Pace::new();
            forced = Some(seconds);
        }
        clock.tick()?;
        let now = clock.position();
        // Bounded work per tick; late frames are skipped unconverted.
        let mut candidate = None;
        for _ in 0..8 {
            if pending.is_none() {
                pending = video.next()?;
            }
            let Some(frame) = &pending else { break };
            match forced {
                Some(target) if frame.at < target - 0.001 => pending = None,
                Some(_) => {
                    candidate = pending.take();
                    break;
                }
                None if frame.at <= now => candidate = pending.take(),
                None => break,
            }
        }
        if let Some(frame) = candidate {
            if forced.take().is_some() || pace.admit(frame.at) {
                let pixels = frame.pixels(video::EDGE)?;
                output.frame(pixels.width, pixels.height, &pixels.rgba)?;
                saw_frame = true;
            }
            last = frame.at;
        }
        if video.eos && pending.is_none() {
            // A seek past the last frame shows nothing new.
            forced = None;
            if c.playing && clock.audio_finished() && now >= last {
                return if saw_frame { Ok(()) } else { Err(Error::Codec) };
            }
        }
        if !saw_frame && started.elapsed() > FIRST_FRAME {
            return Err(Error::Codec);
        }
        if reported.elapsed() >= Duration::from_millis(100) {
            output.progress(&Progress {
                phase: match (saw_frame, c.playing) {
                    (false, _) => 1,
                    (true, true) => 2,
                    (true, false) => 3,
                },
                position: duration.map_or(now, |length| now.min(length)).max(0.),
                duration: duration.unwrap_or(0.),
                muted: c.muted,
                error: None,
            })?;
            reported = Instant::now();
        }
        std::thread::sleep(TICK.saturating_sub(tick.elapsed()));
    }
}

/// The first non-black frame near the start, at most 480 pixels.
fn poster(video: &mut Video, output: &mut Emitter<impl Write>) -> Result<(), Error> {
    for _ in 0..150 {
        let Some(frame) = video.next()? else { break };
        if frame.at > POSTER_SECONDS {
            break;
        }
        let pixels = frame.pixels(POSTER_EDGE)?;
        if output.poster_frame(pixels.width, pixels.height, &pixels.rgba)? {
            return Ok(());
        }
    }
    Err(Error::Codec)
}

#[cfg(test)]
#[path = "windows_video_tests.rs"]
pub(crate) mod tests;
