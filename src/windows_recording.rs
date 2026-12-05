//! Voice recording on Windows: a WASAPI shared capture stream, drained on the
//! media helper's 20 ms command cadence, encoded by `windows_opus`. Runs only
//! in the media helper; the microphone is released before encoding finishes.
#![allow(unsafe_code)]

use crate::{
    audio_devices::Settings,
    voice_recorder::{Clip, Desired, Error, Input, MAX_SECONDS, Progress},
    windows_opus::{Encoder, RATE},
    windows_wasapi::{self, Com, Conversion, Converter, Format, Role, Sample, Stream},
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use windows::Win32::Media::Audio::{AUDCLNT_BUFFERFLAGS_SILENT, IAudioCaptureClient};

/// What the encoder takes.
const MONO_48K: Format = Format {
    rate: RATE,
    channels: 1,
    sample: Sample::F32,
};
/// Capture buffering: far more than one 20 ms tick, so a late tick loses nothing.
const BUFFER: Duration = Duration::from_secs(1);
/// A microphone that delivers nothing for this long while recording has failed.
const STALL: Duration = Duration::from_secs(5);

/// One recording: gain, level bars and the encoder.
pub(crate) struct Take {
    encoder: Encoder,
    levels: Vec<u8>,
    frames: u64,
    gain: f32,
    limit: u64,
}
impl Take {
    pub(crate) fn new(gain: f32) -> Result<Self, Error> {
        Ok(Self {
            encoder: Encoder::new()?,
            levels: Vec::new(),
            frames: 0,
            gain,
            limit: u64::from(MAX_SECONDS) * u64::from(RATE),
        })
    }
    /// Adds 48 kHz mono samples up to the time limit; true once it is reached.
    fn push(&mut self, samples: &mut [f32]) -> Result<bool, Error> {
        let room = (self.limit - self.frames).min(samples.len() as u64) as usize;
        let samples = &mut samples[..room];
        for sample in samples.iter_mut() {
            *sample = (*sample * self.gain).clamp(-1., 1.);
            // A bar per 100 ms, from the loudest sample in it.
            let bucket = (self.frames / (u64::from(RATE) / 10)) as usize;
            if self.levels.len() <= bucket {
                self.levels.resize(bucket + 1, 0);
            }
            let level = (sample.abs().sqrt() * 100.).min(100.) as u8;
            self.levels[bucket] = self.levels[bucket].max(level);
            self.frames += 1;
        }
        self.encoder.push(samples)?;
        Ok(self.frames >= self.limit)
    }
    fn progress(&self) -> Progress {
        let recent = &self.levels[self.levels.len().saturating_sub(64)..];
        let mut levels = vec![0; 64 - recent.len()];
        levels.extend_from_slice(recent);
        Progress {
            seconds: self.frames as f64 / f64::from(RATE),
            levels,
        }
    }
    fn finish(self) -> Result<Clip, Error> {
        if self.frames < u64::from(RATE) / 10 {
            return Err(Error::Empty);
        }
        let (bytes, samples) = self.encoder.finish()?;
        Ok(Clip {
            bytes: bytes.into(),
            seconds: samples.div_ceil(u64::from(RATE)) as u32,
            waveform: crate::voice_recorder::compact(&self.levels),
        })
    }
}

/// One capture packet as 48 kHz mono: silent packets are zeros, and packets in
/// the device's own format go through Heya's converter.
fn packet(
    bytes: &[u8],
    frames: usize,
    device: Format,
    silent: bool,
    converter: Option<&mut Converter>,
) -> Vec<f32> {
    let samples = if silent {
        vec![0.; frames * usize::from(device.channels)]
    } else {
        windows_wasapi::decode(bytes, device.sample)
    };
    match converter {
        Some(converter) => converter.process(&samples),
        None => samples,
    }
}

/// A started capture stream.
pub(crate) struct Microphone<'com> {
    stream: Stream<'com>,
    capture: IAudioCaptureClient,
    converter: Option<Converter>,
    running: bool,
}
impl<'com> Microphone<'com> {
    pub(crate) fn open(
        com: &'com Com,
        id: &str,
        role: Role,
        format: Format,
        buffer: Duration,
    ) -> Result<Self, Error> {
        let stream =
            windows_wasapi::open(com, true, id, role, format, buffer, Conversion::Windows)?;
        let capture = unsafe { stream.client.GetService() }.map_err(Self::fail)?;
        let converter =
            (!stream.windows_converts).then(|| Converter::new(stream.device, stream.format));
        let mut microphone = Self {
            stream,
            capture,
            converter,
            running: false,
        };
        microphone.run(true)?;
        Ok(microphone)
    }
    fn fail(error: windows::core::Error) -> Error {
        windows_wasapi::error_for(error.code(), true)
    }
    /// Starts or stops the stream; stopped, the microphone indicator goes off.
    fn run(&mut self, running: bool) -> Result<(), Error> {
        if running != self.running {
            unsafe {
                if running {
                    self.stream.client.Start()
                } else {
                    self.stream.client.Stop()
                }
            }
            .map_err(Self::fail)?;
            self.running = running;
        }
        Ok(())
    }
    /// Whether Windows converts to Heya's format.
    #[cfg(test)]
    pub(crate) fn converts(&self) -> bool {
        self.stream.windows_converts
    }
    /// The next packet in the requested format, or None when none is waiting.
    pub(crate) fn read(&mut self) -> Result<Option<Vec<f32>>, Error> {
        if unsafe { self.capture.GetNextPacketSize() }.map_err(Self::fail)? == 0 {
            return Ok(None);
        }
        let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0, 0);
        unsafe {
            self.capture
                .GetBuffer(&mut data, &mut frames, &mut flags, None, None)
                .map_err(Self::fail)?;
        }
        let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
        let size = frames as usize * self.stream.device.frame_bytes();
        let bytes = if silent {
            &[][..]
        } else {
            // Valid until ReleaseBuffer, and copied before it.
            unsafe { std::slice::from_raw_parts(data, size) }
        };
        let samples = packet(
            bytes,
            frames as usize,
            self.stream.device,
            silent,
            self.converter.as_mut(),
        );
        unsafe { self.capture.ReleaseBuffer(frames) }.map_err(Self::fail)?;
        Ok(Some(samples))
    }
}

pub(crate) fn capture(
    input: Input,
    settings: Settings,
    mut publish: impl FnMut(Progress),
    commands: mpsc::Receiver<Desired>,
) -> Result<Clip, Error> {
    if !settings.valid() {
        return Err(Error::Device);
    }
    if matches!(input, Input::Unavailable) {
        return Err(Error::NoInput);
    }
    let mut take = Take::new(settings.input_volume as f32 / 100.)?;
    // COM and the stream end before encoding finishes, releasing the microphone.
    let com = if matches!(input, Input::Microphone) {
        Some(Com::new()?)
    } else {
        None
    };
    let mut microphone = com
        .as_ref()
        .map(|com| Microphone::open(com, &settings.input.id, Role::Console, MONO_48K, BUFFER))
        .transpose()?;
    let (mut paused, mut finishing) = (false, false);
    let mut published = Instant::now();
    let mut last_input = Instant::now();
    let mut synthetic = 0u64;
    while !finishing {
        match commands.recv_timeout(Duration::from_millis(20)) {
            Ok(Desired::Cancel) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::Cancelled);
            }
            Ok(command) => {
                finishing = command == Desired::Finish;
                paused = command == Desired::Pause;
                if command == Desired::Record {
                    last_input = Instant::now();
                }
                if let Some(microphone) = &mut microphone {
                    microphone.run(command == Desired::Record)?;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        // Drain after a pause or finish too: those packets were recorded
        // before the command.
        loop {
            let mut samples = match &mut microphone {
                Some(microphone) => match microphone.read()? {
                    Some(samples) => samples,
                    None => break,
                },
                None if !paused && !finishing => {
                    let tone = synthetic_tone(synthetic, 960);
                    synthetic += 960;
                    tone
                }
                None => break,
            };
            last_input = Instant::now();
            if take.push(&mut samples)? {
                finishing = true;
                break;
            }
            if microphone.is_none() {
                break;
            }
        }
        if !paused && !finishing && last_input.elapsed() > STALL {
            return Err(Error::Device);
        }
        if published.elapsed() >= Duration::from_millis(100) {
            published = Instant::now();
            publish(take.progress());
        }
    }
    drop(microphone);
    drop(com);
    take.finish()
}

/// macOS's synthetic input: 440 Hz whose level steps every 100 ms.
fn synthetic_tone(start: u64, count: usize) -> Vec<f32> {
    (0..count as u64)
        .map(|index| {
            let t = (start + index) as f64 / f64::from(RATE);
            ((t * 440. * std::f64::consts::TAU).sin()
                * (0.04 + ((t * 10.) as u64 % 10) as f64 * 0.03)) as f32
        })
        .collect()
}

/// A microphone exists; nothing is opened.
pub(crate) fn probe_input() -> Result<(), Error> {
    windows_wasapi::devices()?
        .iter()
        .any(|device| device.input)
        .then_some(())
        .ok_or(Error::NoInput)
}

#[cfg(test)]
#[path = "windows_recording_tests.rs"]
mod tests;
