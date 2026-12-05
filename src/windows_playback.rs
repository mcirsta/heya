//! Received audio playback on Windows: `windows_opus` decodes, `windows_tempo`
//! changes speed without changing pitch, and WASAPI renders in shared mode,
//! refilled on the audio helper's 100 ms loop. Runs only in the audio helper.
#![allow(unsafe_code)]

use crate::{
    audio::{Error, Status},
    audio_player::{Desired, Output},
    windows_opus::{self, PcmSource},
    windows_tempo::Tempo,
    windows_wasapi::{self, Com, Conversion, Converter, Format, Role, Sample, Stream},
};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use windows::Win32::Media::Audio::IAudioRenderClient;

/// Device buffering: four refill ticks, so one late tick never runs it dry.
const BUFFER: Duration = Duration::from_millis(400);
/// Fade-in after a seek or speed change, so the jump does not click.
const FADE_SECONDS: f64 = 0.005;
/// A device that stops draining its last audio for this long has finished.
const STALL: Duration = Duration::from_millis(1500);

pub fn play(
    mut desired: watch::Receiver<Desired>,
    updates: watch::Sender<Status>,
    output: Output,
) -> Status {
    let initial = desired.borrow_and_update().clone();
    let mut status = Status {
        generation: initial.generation,
        id: initial.id,
        speed: initial.speed,
        phase: 1,
        ..Default::default()
    };
    if let Err(error) = play_inner(&mut desired, &updates, output, &mut status) {
        status.fail(error);
    }
    updates.send_replace(status.clone());
    status
}

fn play_inner(
    desired: &mut watch::Receiver<Desired>,
    updates: &watch::Sender<Status>,
    output: Output,
    status: &mut Status,
) -> Result<(), Error> {
    let initial = desired.borrow().clone();
    let bytes = initial.bytes.ok_or(Error::Unavailable)?;
    if bytes.is_empty() || bytes.len() > crate::audio::MAX_BYTES {
        return Err(Error::TooLarge);
    }
    let source = windows_opus::open(bytes)?;
    status.duration = source.frames() as f64 / f64::from(source.rate());
    // COM and the stream live in this scope, released before completion.
    let com;
    let mut device = match output {
        Output::Silent => None,
        Output::Desktop(settings) => {
            if !settings.valid() {
                return Err(Error::Playback);
            }
            com = Com::new().map_err(|_| Error::Playback)?;
            Some(Device::open(
                &com,
                &settings.output.id,
                Feed::new(source),
                settings.output_volume as f32 / 100.,
            )?)
        }
    };
    let runtime = tokio::runtime::Handle::current();
    let (mut applied_playing, mut applied_seek, mut applied_speed) = (None, None, None);
    let mut last = Instant::now();
    loop {
        if desired.has_changed().is_err() {
            status.phase = 0;
            break;
        }
        let current = desired.borrow_and_update().clone();
        if current.generation != initial.generation || current.bytes.is_none() {
            status.phase = 0;
            break;
        }
        let elapsed = last.elapsed().as_secs_f64();
        last = Instant::now();
        if device.is_none() && status.phase == 2 {
            status.position += elapsed * status.speed;
        }
        if !current.speed.is_finite() || !(0.5..=2.).contains(&current.speed) {
            return Err(Error::Seek);
        }
        let seek_changed = applied_seek != current.seek;
        let speed_changed = applied_speed != Some(current.speed);
        let changed = seek_changed || speed_changed || applied_playing != Some(current.playing);
        if changed {
            if seek_changed && let Some((_, fraction)) = current.seek {
                let position = fraction * status.duration;
                if !position.is_finite() {
                    return Err(Error::Seek);
                }
                status.position = position.clamp(0., status.duration);
            }
            if let Some(device) = &mut device {
                if seek_changed || speed_changed {
                    // A speed change restarts where the listener is now, not
                    // where the last tick saw them.
                    if !seek_changed && applied_speed.is_some() {
                        status.position = device.live_position()?.min(status.duration);
                    }
                    device.reposition(status.position, current.speed)?;
                }
                device.set_playing(current.playing)?;
            }
            applied_playing = Some(current.playing);
            applied_seek = current.seek;
            applied_speed = Some(current.speed);
        }
        status.speed = current.speed;
        status.phase = if current.playing { 2 } else { 3 };
        if let Some(device) = &mut device {
            if device.refill()? {
                status.phase = 0;
                status.position = status.duration;
            } else {
                status.position = device.position().min(status.duration);
            }
        } else if status.position >= status.duration {
            status.phase = 0;
            status.position = status.duration;
        }
        if changed {
            // Every applied control gets a reply, even one that changes
            // nothing visible, such as a repeated seek while paused: the
            // helper's parent waits for one.
            updates.send_replace(status.clone());
        } else {
            updates.send_if_modified(|old| {
                if *old == *status {
                    false
                } else {
                    *old = status.clone();
                    true
                }
            });
        }
        if status.phase == 0 {
            break;
        }
        let playing = status.phase == 2;
        if runtime.block_on(async {
            tokio::select! {
                result = desired.changed() => result.is_err(),
                _ = tokio::time::sleep(Duration::from_millis(100)), if playing => false,
            }
        }) {
            status.phase = 0;
            break;
        }
    }
    // Release the stream, then COM, before the worker reports completion.
    drop(device);
    Ok(())
}

/// Decoded, stretched audio and where it stands in the source. Needs no
/// device, so the accounting is tested directly.
pub(crate) struct Feed {
    source: Box<dyn PcmSource>,
    tempo: Tempo,
    speed: f64,
    /// The source frame the current segment started from.
    base: u64,
    /// Frames produced since then, at the source rate.
    written: u64,
    /// The source is exhausted, and so, once `pull` returns nothing, is the tempo.
    drained: bool,
    exhausted: bool,
    /// The fade-in length, and how far into it the next frame is.
    fade: (usize, usize),
    decoded: Vec<f32>,
}
impl Feed {
    pub(crate) fn new(source: Box<dyn PcmSource>) -> Self {
        let tempo = Tempo::new(usize::from(source.channels()), source.rate());
        Self {
            source,
            tempo,
            speed: 1.,
            base: 0,
            written: 0,
            drained: false,
            exhausted: false,
            fade: (0, 0),
            decoded: Vec::new(),
        }
    }
    fn rate(&self) -> f64 {
        f64::from(self.source.rate())
    }
    fn channels(&self) -> usize {
        usize::from(self.source.channels())
    }
    /// Restarts at `seconds`, at `speed`.
    fn reposition(&mut self, seconds: f64, speed: f64) -> Result<(), Error> {
        let frame = ((seconds * self.rate()).round() as u64).min(self.source.frames());
        self.source.seek(frame)?;
        self.tempo.reset(speed);
        self.speed = speed;
        self.base = frame;
        self.written = 0;
        self.drained = false;
        self.exhausted = false;
        self.fade = ((FADE_SECONDS * self.rate()) as usize, 0);
        Ok(())
    }
    /// Appends up to `frames` frames scaled by `gain`; fewer only at the end.
    fn fill(&mut self, frames: usize, gain: f32, output: &mut Vec<f32>) -> Result<usize, Error> {
        let start = output.len();
        let mut produced = 0;
        while produced < frames && !self.exhausted {
            let pulled = self.tempo.pull(output, frames - produced);
            produced += pulled;
            if pulled > 0 {
                continue;
            }
            if self.drained {
                self.exhausted = true;
            } else {
                self.decoded.clear();
                if self.source.read(&mut self.decoded)? == 0 {
                    self.tempo.finish();
                    self.drained = true;
                } else {
                    self.tempo.push(&self.decoded);
                }
            }
        }
        let channels = self.channels();
        let (length, done) = self.fade;
        for (index, frame) in output[start..].chunks_exact_mut(channels).enumerate() {
            let fade = (done + index).min(length) as f32 / length.max(1) as f32;
            let scale = if length == 0 { gain } else { gain * fade };
            for sample in frame {
                *sample = (*sample * scale).clamp(-1., 1.);
            }
        }
        self.fade.1 = (done + produced).min(length);
        self.written += produced as u64;
        Ok(produced)
    }
    /// Source seconds heard, with `pending` produced frames not yet played.
    fn position(&self, pending: u64) -> f64 {
        let heard = self.written.saturating_sub(pending) as f64 * self.speed;
        (self.base as f64 + heard) / self.rate()
    }
}

/// A WASAPI render stream fed from a `Feed`.
pub(crate) struct Device<'com> {
    stream: Stream<'com>,
    render: IAudioRenderClient,
    feed: Feed,
    converter: Option<Converter>,
    gain: f32,
    /// Converted samples not yet written to the device.
    queued: Vec<f32>,
    playing: bool,
    /// Padding last seen, and since when, to notice a device that stops draining.
    padding: (u32, Instant),
}
impl<'com> Device<'com> {
    pub(crate) fn open(com: &'com Com, id: &str, feed: Feed, gain: f32) -> Result<Self, Error> {
        let format = Format {
            rate: feed.source.rate(),
            channels: feed.source.channels(),
            sample: Sample::F32,
        };
        let stream = windows_wasapi::open(
            com,
            false,
            id,
            Role::Console,
            format,
            BUFFER,
            Conversion::Windows,
        )
        .map_err(|_| Error::Playback)?;
        let render = unsafe { stream.client.GetService() }.map_err(|_| Error::Playback)?;
        let converter = (!stream.windows_converts).then(|| Converter::new(format, stream.device));
        Ok(Self {
            stream,
            render,
            feed,
            converter,
            gain,
            queued: Vec::new(),
            playing: false,
            padding: (0, Instant::now()),
        })
    }
    fn fail(_: windows::core::Error) -> Error {
        Error::Playback
    }
    /// Drops queued audio and restarts at `seconds`, so no audio at the old
    /// speed or position stays buffered.
    pub(crate) fn reposition(&mut self, seconds: f64, speed: f64) -> Result<(), Error> {
        unsafe {
            self.stream.client.Stop().map_err(Self::fail)?;
            self.stream.client.Reset().map_err(Self::fail)?;
        }
        self.queued.clear();
        if let Some(converter) = &mut self.converter {
            *converter = Converter::new(self.stream.format, self.stream.device);
        }
        self.feed.reposition(seconds, speed)?;
        self.refill()?;
        if self.playing {
            unsafe { self.stream.client.Start() }.map_err(Self::fail)?;
        }
        Ok(())
    }
    pub(crate) fn set_playing(&mut self, playing: bool) -> Result<(), Error> {
        if playing != self.playing {
            unsafe {
                if playing {
                    self.stream.client.Start()
                } else {
                    self.stream.client.Stop()
                }
            }
            .map_err(Self::fail)?;
            self.playing = playing;
            self.padding.1 = Instant::now();
        }
        Ok(())
    }
    fn device_channels(&self) -> usize {
        usize::from(self.stream.device.channels)
    }
    /// Tops the device buffer up; true once everything has been played.
    pub(crate) fn refill(&mut self) -> Result<bool, Error> {
        let padding = unsafe { self.stream.client.GetCurrentPadding() }.map_err(Self::fail)?;
        let free = (self.stream.frames - padding) as usize;
        let channels = self.device_channels();
        let mut produced = Vec::new();
        while self.queued.len() / channels < free && !self.feed.exhausted {
            produced.clear();
            let wanted = free - self.queued.len() / channels;
            self.feed.fill(wanted.max(480), self.gain, &mut produced)?;
            match &mut self.converter {
                Some(converter) => self.queued.extend(converter.process(&produced)),
                None => self.queued.extend_from_slice(&produced),
            }
        }
        let count = free.min(self.queued.len() / channels);
        if count > 0 {
            let mut bytes =
                Vec::with_capacity(count * channels * self.stream.device.sample.bytes());
            windows_wasapi::encode(
                &self.queued[..count * channels],
                self.stream.device.sample,
                &mut bytes,
            );
            unsafe {
                let buffer = self.render.GetBuffer(count as u32).map_err(Self::fail)?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
                self.render
                    .ReleaseBuffer(count as u32, 0)
                    .map_err(Self::fail)?;
            }
            self.queued.drain(..count * channels);
        }
        let padding = padding + count as u32;
        if padding != self.padding.0 || !self.playing {
            self.padding = (padding, Instant::now());
        }
        let finished = self.feed.exhausted && self.queued.is_empty();
        // Paused at the end stays paused, as on macOS; play then finishes.
        Ok(self.playing && finished && (padding == 0 || self.padding.1.elapsed() > STALL))
    }
    /// Source seconds heard right now, from the device.
    pub(crate) fn live_position(&mut self) -> Result<f64, Error> {
        self.padding.0 = unsafe { self.stream.client.GetCurrentPadding() }.map_err(Self::fail)?;
        Ok(self.position())
    }
    pub(crate) fn gain(&self) -> f32 {
        self.gain
    }
    pub(crate) fn set_gain(&mut self, gain: f32) {
        self.gain = gain;
    }
    /// Source seconds heard at the last refill.
    pub(crate) fn position(&self) -> f64 {
        let device = self.padding.0 as f64 + (self.queued.len() / self.device_channels()) as f64;
        let ratio = f64::from(self.stream.format.rate) / f64::from(self.stream.device.rate);
        self.feed.position((device * ratio).round() as u64)
    }
}

#[cfg(test)]
#[path = "windows_playback_tests.rs"]
mod tests;
