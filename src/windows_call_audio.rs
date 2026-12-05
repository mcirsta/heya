//! Call audio on Windows: duplex 16 kHz mono PCM on the communications
//! devices, as WASAPI shared streams. Runs only in the finite call helper, on
//! its main thread, polled by `call_audio`'s 10 ms loop.
#![allow(unsafe_code)]

use crate::{
    audio_devices::Settings,
    call_audio::{Device, SAMPLES},
    voice_recorder::Error,
    windows_recording::Microphone,
    windows_wasapi::{self, Com, Conversion, Converter, Format, Role, Sample, Stream},
};
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::IAudioRenderClient;

/// The SDK's PCM.
const PCM: Format = Format {
    rate: 16_000,
    channels: 1,
    sample: Sample::F32,
};
/// Device buffering for both directions.
const BUFFER: Duration = Duration::from_millis(200);
/// Captured audio kept while the SDK is slow; older samples are dropped.
const MAX_PENDING: usize = PCM.rate as usize / 5;
/// A speaker whose queue stays non-empty and unchanged this long has failed.
const STALL: Duration = Duration::from_secs(2);

pub struct Audio {
    microphone: Microphone<'static>,
    speaker: Speaker<'static>,
    pending: Vec<f32>,
    input_gain: f32,
    output_gain: f32,
}
impl Audio {
    pub fn new(settings: Settings) -> Result<Self, Error> {
        // The helper is finite and exits the process, so COM may live until then.
        let com: &'static Com = Box::leak(Box::new(Com::new()?));
        // The microphone first, so a missing or denied one is what is reported.
        let microphone =
            Microphone::open(com, &settings.input.id, Role::Communications, PCM, BUFFER)?;
        let speaker = Speaker::open(com, &settings.output.id)?;
        Ok(Self {
            microphone,
            speaker,
            pending: Vec::new(),
            input_gain: settings.input_volume as f32 / 100.,
            output_gain: settings.output_volume as f32 / 100.,
        })
    }
}
impl Device for Audio {
    fn capture(&mut self) -> Result<Option<Vec<i16>>, Error> {
        std::thread::sleep(Duration::from_millis(10));
        while let Some(samples) = self.microphone.read()? {
            self.pending.extend(samples);
        }
        Ok(next_frame(&mut self.pending).map(|frame| to_pcm(&frame, self.input_gain)))
    }
    fn play(&mut self, pcm: &[i16]) -> Result<(), Error> {
        self.speaker.play(&from_pcm(pcm, self.output_gain))
    }
}

/// Keeps the newest 200 ms, then takes one SDK frame if there is one.
fn next_frame(pending: &mut Vec<f32>) -> Option<Vec<f32>> {
    if pending.len() > MAX_PENDING {
        pending.drain(..pending.len() - MAX_PENDING);
    }
    (pending.len() >= SAMPLES).then(|| pending.drain(..SAMPLES).collect())
}

fn to_pcm(samples: &[f32], gain: f32) -> Vec<i16> {
    samples
        .iter()
        .map(|sample| ((sample * gain).clamp(-1., 1.) * 32_767.).round() as i16)
        .collect()
}

fn from_pcm(pcm: &[i16], gain: f32) -> Vec<f32> {
    pcm.iter()
        .map(|sample| (f32::from(*sample) / 32_768. * gain).clamp(-1., 1.))
        .collect()
}

/// What to do with a frame of `frames` device frames, given the queue.
#[derive(Debug, PartialEq, Eq)]
enum Admit {
    /// Write it, after this much silence.
    Write { silence: usize },
    /// The queue is long enough: dropping keeps latency bounded.
    Drop,
}
fn admit(padding: u32, free: u32, rate: u32, frames: usize) -> Admit {
    let (padding, free, rate) = (padding as usize, free as usize, rate as usize);
    // An empty queue (start, or an underrun) gets a 40 ms cushion for jitter.
    let silence = if padding == 0 { rate / 25 } else { 0 };
    if padding > rate / 10 || silence + frames > free {
        Admit::Drop
    } else {
        Admit::Write { silence }
    }
}

/// Whether a non-empty queue has stayed unchanged past `STALL`.
fn stalled(last: &mut (u32, Instant), padding: u32, now: Instant) -> bool {
    if padding != last.0 || padding == 0 {
        *last = (padding, now);
        return false;
    }
    now.duration_since(last.1) > STALL
}

/// A started render stream; an empty buffer plays silence.
struct Speaker<'com> {
    stream: Stream<'com>,
    render: IAudioRenderClient,
    converter: Option<Converter>,
    padding: (u32, Instant),
}
impl<'com> Speaker<'com> {
    fn open(com: &'com Com, id: &str) -> Result<Self, Error> {
        let stream = windows_wasapi::open(
            com,
            false,
            id,
            Role::Communications,
            PCM,
            BUFFER,
            Conversion::Windows,
        )?;
        let render = unsafe { stream.client.GetService() }.map_err(Self::fail)?;
        unsafe { stream.client.Start() }.map_err(Self::fail)?;
        let converter =
            (!stream.windows_converts).then(|| Converter::new(stream.format, stream.device));
        Ok(Self {
            stream,
            render,
            converter,
            padding: (0, Instant::now()),
        })
    }
    fn fail(error: windows::core::Error) -> Error {
        windows_wasapi::error_for(error.code(), false)
    }
    fn play(&mut self, samples: &[f32]) -> Result<(), Error> {
        // Converted even when dropped, so the resampler stays continuous.
        let samples = match &mut self.converter {
            Some(converter) => converter.process(samples),
            None => samples.to_vec(),
        };
        let device = self.stream.device;
        let channels = usize::from(device.channels);
        let frames = samples.len() / channels;
        let padding = unsafe { self.stream.client.GetCurrentPadding() }.map_err(Self::fail)?;
        if stalled(&mut self.padding, padding, Instant::now()) {
            return Err(Error::Playback);
        }
        let Admit::Write { silence } =
            admit(padding, self.stream.frames - padding, device.rate, frames)
        else {
            return Ok(());
        };
        let mut queued = vec![0.; silence * channels];
        queued.extend_from_slice(&samples[..frames * channels]);
        let mut bytes = Vec::with_capacity(queued.len() * device.sample.bytes());
        windows_wasapi::encode(&queued, device.sample, &mut bytes);
        let count = (silence + frames) as u32;
        unsafe {
            let buffer = self.render.GetBuffer(count).map_err(Self::fail)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buffer, bytes.len());
            self.render.ReleaseBuffer(count, 0).map_err(Self::fail)?;
        }
        self.padding = (padding + count, Instant::now());
        Ok(())
    }
}

#[cfg(test)]
#[path = "windows_call_audio_tests.rs"]
mod tests;
