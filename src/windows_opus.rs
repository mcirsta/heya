//! Voice-note codecs for Windows, in safe Rust: libopus (the copy the SDK
//! already builds) through `opus`, Ogg through `ogg`, and a RIFF WAV reader.
//! Nothing here opens a device; playback and recording feed these from the
//! audio helpers.

// The encoder is for recording, slice 4; remove this once it is used.
#![cfg_attr(not(test), allow(dead_code))]

use crate::{
    audio::Error as PlaybackError,
    voice_recorder::{Error as RecordError, MAX_BYTES, MAX_SECONDS},
};
use std::{io::Cursor, sync::Arc};

/// Opus always decodes at 48 kHz here; voice notes are recorded at it too.
pub const RATE: u32 = 48_000;
/// 20 ms frames, as WhatsApp sends.
const FRAME: usize = 960;
/// The longest audio Heya plays, as on macOS.
const MAX_PLAY_SECONDS: u64 = 6 * 3600;
/// Discarded decoding before a seek target, so the decoder has converged.
const PRE_ROLL: u64 = 3840;
/// Largest Opus frame: 120 ms at 48 kHz.
const MAX_PACKET_FRAMES: usize = 5760;

/// Encodes 48 kHz mono f32 into Ogg Opus: VoIP, 32 kbit/s VBR, 20 ms packets.
pub struct Encoder {
    opus: opus::Encoder,
    pending: Vec<f32>,
    packets: Vec<Vec<u8>>,
    bytes: usize,
    samples: u64,
    priming: u32,
}
impl Encoder {
    pub fn new() -> Result<Self, RecordError> {
        let codec = |_| RecordError::Codec;
        let mut opus = opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)
            .map_err(codec)?;
        opus.set_bitrate(opus::Bitrate::Bits(32_000))
            .map_err(codec)?;
        opus.set_vbr(true).map_err(codec)?;
        let priming = u32::try_from(opus.get_lookahead().map_err(codec)?)
            .ok()
            .filter(|priming| *priming <= u32::from(u16::MAX))
            .ok_or(RecordError::Codec)?;
        Ok(Self {
            opus,
            pending: Vec::with_capacity(FRAME),
            packets: Vec::new(),
            bytes: 0,
            samples: 0,
            priming,
        })
    }
    /// Samples accepted so far.
    pub fn samples(&self) -> u64 {
        self.samples
    }
    /// Adds samples; refuses any past the recording limit with Limit.
    pub fn push(&mut self, samples: &[f32]) -> Result<(), RecordError> {
        if self.samples + samples.len() as u64 > u64::from(MAX_SECONDS) * u64::from(RATE) {
            return Err(RecordError::Limit);
        }
        self.samples += samples.len() as u64;
        for &sample in samples {
            self.pending.push(sample);
            if self.pending.len() == FRAME {
                self.encode_pending()?;
            }
        }
        Ok(())
    }
    fn encode_pending(&mut self) -> Result<(), RecordError> {
        let packet = self
            .opus
            .encode_vec_float(&self.pending, 4000)
            .map_err(|_| RecordError::Codec)?;
        self.pending.clear();
        self.bytes += packet.len();
        if self.bytes > MAX_BYTES {
            return Err(RecordError::Limit);
        }
        self.packets.push(packet);
        Ok(())
    }
    /// Flushes the encoder's delay with zeros and packages the stream.
    /// Returns the file and its sample count, without the priming.
    pub fn finish(mut self) -> Result<(Vec<u8>, u64), RecordError> {
        if self.samples == 0 {
            return Err(RecordError::Empty);
        }
        let needed = self.samples + u64::from(self.priming);
        while (self.packets.len() as u64) * (FRAME as u64) < needed {
            self.pending.resize(FRAME, 0.);
            self.encode_pending()?;
        }
        let mut serial = [0; 4];
        getrandom::fill(&mut serial).map_err(|_| RecordError::Codec)?;
        let bytes = ogg_opus(
            &self.packets,
            self.samples,
            self.priming as u16,
            u32::from_le_bytes(serial),
        )?;
        Ok((bytes, self.samples))
    }
}

/// Refuses writes past the voice-message size limit.
struct LimitedBytes(Vec<u8>);
impl std::io::Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.len().saturating_add(bytes.len()) > MAX_BYTES {
            return Err(std::io::Error::other("audio limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Packages 20 ms mono packets as Ogg Opus (RFC 7845): a page each for the
/// headers, then a page every 50 packets, the last granule trimming the end.
fn ogg_opus(
    packets: &[Vec<u8>],
    samples: u64,
    priming: u16,
    serial: u32,
) -> Result<Vec<u8>, RecordError> {
    use ogg::writing::{PacketWriteEndInfo as End, PacketWriter};
    let end = samples + u64::from(priming);
    if packets.is_empty() || end > packets.len() as u64 * FRAME as u64 {
        return Err(RecordError::Codec);
    }
    let limit = |_| RecordError::Limit;
    let mut writer = PacketWriter::new(LimitedBytes(Vec::new()));
    let mut head = b"OpusHead".to_vec();
    head.extend([1, 1]);
    head.extend(priming.to_le_bytes());
    head.extend(RATE.to_le_bytes());
    head.extend([0, 0, 0]);
    writer
        .write_packet(head, serial, End::EndPage, 0)
        .map_err(limit)?;
    let vendor = b"Heya Windows audio";
    let mut tags = b"OpusTags".to_vec();
    tags.extend((vendor.len() as u32).to_le_bytes());
    tags.extend(vendor);
    tags.extend(0u32.to_le_bytes());
    writer
        .write_packet(tags, serial, End::EndPage, 0)
        .map_err(limit)?;
    for (index, packet) in packets.iter().enumerate() {
        let count = index as u64 + 1;
        let (granule, info) = if count == packets.len() as u64 {
            (end, End::EndStream)
        } else if count.is_multiple_of(50) {
            (count * FRAME as u64, End::EndPage)
        } else {
            (count * FRAME as u64, End::NormalPacket)
        };
        writer
            .write_packet(packet.as_slice(), serial, info, granule)
            .map_err(limit)?;
    }
    Ok(writer.into_inner().0)
}

/// Decoded audio, read in order, with seeking by frame.
pub trait PcmSource: Send {
    fn rate(&self) -> u32;
    fn channels(&self) -> u16;
    /// Playable frames.
    fn frames(&self) -> u64;
    /// Appends the next interleaved f32 frames, returning how many; 0 at the end.
    fn read(&mut self, output: &mut Vec<f32>) -> Result<usize, PlaybackError>;
    /// The next `read` starts at `frame`, clamped to the end.
    fn seek(&mut self, frame: u64) -> Result<(), PlaybackError>;
}

/// Opens Ogg Opus or WAV by their magic bytes; anything else is Codec.
pub fn open(bytes: Arc<[u8]>) -> Result<Box<dyn PcmSource>, PlaybackError> {
    if bytes.starts_with(b"OggS") {
        Ok(Box::new(OpusSource::new(&bytes)?))
    } else if bytes.starts_with(b"RIFF") {
        Ok(Box::new(WavSource::new(bytes)?))
    } else {
        Err(PlaybackError::Codec)
    }
}

fn playback_codec<E>(_: E) -> PlaybackError {
    PlaybackError::Codec
}

/// Requires back-to-back Ogg pages of one logical stream, before the packet
/// reader sees them: it keeps state for every stream that begins, even one
/// without packets, so a file of empty foreign pages could cost far more
/// memory than its size. Checksums are left to the packet reader.
fn single_stream(bytes: &[u8]) -> Result<(), PlaybackError> {
    let mut offset = 0;
    let mut serial = None;
    while offset < bytes.len() {
        let header = bytes.get(offset..offset + 27).ok_or(PlaybackError::Codec)?;
        let segments = usize::from(header[26]);
        let lacing = bytes
            .get(offset + 27..offset + 27 + segments)
            .ok_or(PlaybackError::Codec)?;
        let page = u32::from_le_bytes(header[14..18].try_into().unwrap());
        let begins = header[5] & 2 != 0;
        if &header[..4] != b"OggS"
            || begins != serial.is_none()
            || *serial.get_or_insert(page) != page
        {
            return Err(PlaybackError::Codec);
        }
        offset += 27 + segments + lacing.iter().map(|&n| usize::from(n)).sum::<usize>();
    }
    Ok(())
}

/// A checkpoint every this many packets bounds seeking work.
const CHECKPOINT: usize = 64;

/// Ogg Opus, mapping family 0 (mono or stereo), with pre-skip, output gain
/// and end trimming. The packets are kept compressed; decoding is per read.
pub struct OpusSource {
    /// Every audio packet, back to back.
    data: Vec<u8>,
    /// Where each packet ends in `data`.
    ends: Vec<u32>,
    /// Decoded position (with pre-skip) at the start of every CHECKPOINT-th packet.
    checkpoints: Vec<u64>,
    channels: u16,
    pre_skip: u64,
    gain: f32,
    /// Decoded position where playable audio ends.
    end: u64,
    decoder: opus::Decoder,
    /// The next packet to decode, and the decoded position at its start.
    next: usize,
    position: u64,
    /// Decoded output before this position is discarded.
    from: u64,
    scratch: Vec<f32>,
}
impl OpusSource {
    pub fn new(bytes: &[u8]) -> Result<Self, PlaybackError> {
        single_stream(bytes)?;
        let mut reader = ogg::reading::PacketReader::new(Cursor::new(bytes));
        let head = reader
            .read_packet()
            .map_err(playback_codec)?
            .ok_or(PlaybackError::Codec)?;
        let serial = head.stream_serial();
        let fields = &head.data;
        if !head.first_in_stream()
            || fields.len() < 19
            || !fields.starts_with(b"OpusHead")
            || fields[8] >> 4 != 0
            || !(1..=2).contains(&fields[9])
            || fields[18] != 0
        {
            return Err(PlaybackError::Codec);
        }
        let channels = u16::from(fields[9]);
        let pre_skip = u64::from(u16::from_le_bytes([fields[10], fields[11]]));
        let gain_q8 = i16::from_le_bytes([fields[16], fields[17]]);
        let gain = 10f32.powf(f32::from(gain_q8) / (20. * 256.));
        let tags = reader
            .read_packet()
            .map_err(playback_codec)?
            .ok_or(PlaybackError::Codec)?;
        if tags.stream_serial() != serial || !tags.data.starts_with(b"OpusTags") {
            return Err(PlaybackError::Codec);
        }
        let mut data = Vec::new();
        let mut ends = Vec::new();
        let mut checkpoints = Vec::new();
        let mut decoded = 0u64;
        let mut granule = None;
        // Where the stream starts: non-zero for streams cut from a longer one.
        let mut start = None;
        let limit = (MAX_PLAY_SECONDS + 1) * u64::from(RATE) + pre_skip;
        while let Some(packet) = reader.read_packet().map_err(playback_codec)? {
            if packet.stream_serial() != serial {
                return Err(PlaybackError::Codec);
            }
            let frames =
                opus::packet::get_nb_samples(&packet.data, RATE).map_err(playback_codec)?;
            if frames == 0 || frames > MAX_PACKET_FRAMES {
                return Err(PlaybackError::Codec);
            }
            if ends.len() % CHECKPOINT == 0 {
                checkpoints.push(decoded);
            }
            decoded += frames as u64;
            if decoded > limit {
                return Err(PlaybackError::TooLong);
            }
            data.extend_from_slice(&packet.data);
            ends.push(u32::try_from(data.len()).map_err(|_| PlaybackError::TooLarge)?);
            // -1 marks a page on which no packet ends.
            if packet.last_in_page() && packet.absgp_page() != u64::MAX {
                granule = Some(packet.absgp_page());
                // The end page also carries the end trim, so it cannot say.
                if !packet.last_in_stream() {
                    start.get_or_insert(packet.absgp_page().saturating_sub(decoded));
                }
            }
        }
        let end = granule.map_or(decoded, |granule| {
            granule.saturating_sub(start.unwrap_or(0)).min(decoded)
        });
        data.shrink_to_fit();
        ends.shrink_to_fit();
        if end <= pre_skip {
            return Err(PlaybackError::Codec);
        }
        if end - pre_skip > MAX_PLAY_SECONDS * u64::from(RATE) {
            return Err(PlaybackError::TooLong);
        }
        let opus_channels = if channels == 1 {
            opus::Channels::Mono
        } else {
            opus::Channels::Stereo
        };
        Ok(Self {
            data,
            ends,
            checkpoints,
            channels,
            pre_skip,
            gain,
            end,
            decoder: opus::Decoder::new(RATE, opus_channels).map_err(playback_codec)?,
            next: 0,
            position: 0,
            from: pre_skip,
            scratch: vec![0.; MAX_PACKET_FRAMES * usize::from(channels)],
        })
    }
    fn packet(&self, index: usize) -> &[u8] {
        let start = index
            .checked_sub(1)
            .map_or(0, |previous| self.ends[previous] as usize);
        &self.data[start..self.ends[index] as usize]
    }
}
impl PcmSource for OpusSource {
    fn rate(&self) -> u32 {
        RATE
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn frames(&self) -> u64 {
        self.end - self.pre_skip
    }
    fn read(&mut self, output: &mut Vec<f32>) -> Result<usize, PlaybackError> {
        let channels = usize::from(self.channels);
        while self.next < self.ends.len() && self.position < self.end {
            let start = self.position;
            let bytes = self
                .next
                .checked_sub(1)
                .map_or(0, |i| self.ends[i] as usize)
                ..self.ends[self.next] as usize;
            let frames = self
                .decoder
                .decode_float(&self.data[bytes], &mut self.scratch, false)
                .map_err(|_| PlaybackError::Codec)? as u64;
            self.next += 1;
            self.position += frames;
            let first = self.from.max(start);
            let last = self.end.min(self.position);
            if first < last {
                let range = (first - start) as usize * channels..(last - start) as usize * channels;
                output.extend(self.scratch[range].iter().map(|sample| sample * self.gain));
                return Ok((last - first) as usize);
            }
        }
        Ok(0)
    }
    fn seek(&mut self, frame: u64) -> Result<(), PlaybackError> {
        let target = self.pre_skip.saturating_add(frame).min(self.end);
        let wanted = target.saturating_sub(PRE_ROLL);
        let checkpoint = self
            .checkpoints
            .partition_point(|position| *position <= wanted)
            .saturating_sub(1);
        let mut index = checkpoint * CHECKPOINT;
        let mut position = self.checkpoints.get(checkpoint).copied().unwrap_or(0);
        while index + 1 < self.ends.len() {
            let frames = opus::packet::get_nb_samples(self.packet(index), RATE)
                .map_err(|_| PlaybackError::Seek)? as u64;
            if position + frames > wanted {
                break;
            }
            position += frames;
            index += 1;
        }
        self.decoder
            .reset_state()
            .map_err(|_| PlaybackError::Seek)?;
        self.next = index;
        self.position = position;
        self.from = target.max(self.pre_skip);
        Ok(())
    }
}

/// RIFF WAV: 8, 16, 24 or 32-bit integer PCM, or 32-bit float, read in place.
pub struct WavSource {
    bytes: Arc<[u8]>,
    /// The data chunk's byte range.
    start: usize,
    frames: u64,
    rate: u32,
    channels: u16,
    sample: WavSample,
    next: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WavSample {
    U8,
    I16,
    I24,
    I32,
    F32,
}
impl WavSample {
    fn bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::I16 => 2,
            Self::I24 => 3,
            Self::I32 | Self::F32 => 4,
        }
    }
    fn decode(self, bytes: &[u8]) -> f32 {
        match self {
            Self::U8 => (f32::from(bytes[0]) - 128.) / 128.,
            Self::I16 => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.,
            Self::I24 => {
                i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) as f32 / 2_147_483_648.
            }
            Self::I32 => {
                i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32 / 2_147_483_648.
            }
            Self::F32 => {
                let value = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if value.is_finite() {
                    value.clamp(-1., 1.)
                } else {
                    0.
                }
            }
        }
    }
}
/// Frames per read: 20 ms at 48 kHz.
const WAV_CHUNK: u64 = 960;

impl WavSource {
    pub fn new(bytes: Arc<[u8]>) -> Result<Self, PlaybackError> {
        let codec = PlaybackError::Codec;
        if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err(codec);
        }
        let mut offset = 12;
        let mut format = None;
        let mut data = None;
        while offset + 8 <= bytes.len() && data.is_none() {
            let id = &bytes[offset..offset + 4];
            let size = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
            let body = offset + 8;
            // Writers that stop early leave the data size too large or
            // unset; the samples present are still good.
            let after = match body.checked_add(size as usize) {
                Some(after) if id == b"data" => after.min(bytes.len()),
                Some(after) if after <= bytes.len() => after,
                _ => return Err(codec),
            };
            match id {
                b"fmt " => format = Some(parse_wav_format(&bytes[body..after])?),
                b"data" => data = Some((body, after)),
                _ => {}
            }
            // Chunks are padded to even sizes.
            offset = after + (size as usize & 1);
        }
        let ((rate, channels, sample), (start, end)) = format.zip(data).ok_or(codec)?;
        let frame = usize::from(channels) * sample.bytes();
        let frames = ((end - start) / frame) as u64;
        if frames == 0 {
            return Err(codec);
        }
        if frames > MAX_PLAY_SECONDS * u64::from(rate) {
            return Err(PlaybackError::TooLong);
        }
        Ok(Self {
            bytes,
            start,
            frames,
            rate,
            channels,
            sample,
            next: 0,
        })
    }
}
fn parse_wav_format(body: &[u8]) -> Result<(u32, u16, WavSample), PlaybackError> {
    let codec = PlaybackError::Codec;
    if body.len() < 16 {
        return Err(codec);
    }
    let field = |at: usize| u16::from_le_bytes([body[at], body[at + 1]]);
    let mut tag = field(0);
    let channels = field(2);
    let rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
    let align = field(12);
    let bits = field(14);
    if tag == 0xFFFE {
        // WAVE_FORMAT_EXTENSIBLE: the real tag starts the subformat GUID.
        if body.len() < 40 {
            return Err(codec);
        }
        tag = field(24);
    }
    let sample = match (tag, bits) {
        (1, 8) => WavSample::U8,
        (1, 16) => WavSample::I16,
        (1, 24) => WavSample::I24,
        (1, 32) => WavSample::I32,
        (3, 32) => WavSample::F32,
        _ => return Err(codec),
    };
    if !(1..=8).contains(&channels)
        || !(8_000..=192_000).contains(&rate)
        || usize::from(align) != usize::from(channels) * sample.bytes()
    {
        return Err(codec);
    }
    Ok((rate, channels, sample))
}
impl PcmSource for WavSource {
    fn rate(&self) -> u32 {
        self.rate
    }
    fn channels(&self) -> u16 {
        self.channels
    }
    fn frames(&self) -> u64 {
        self.frames
    }
    fn read(&mut self, output: &mut Vec<f32>) -> Result<usize, PlaybackError> {
        let count = WAV_CHUNK.min(self.frames - self.next);
        let size = self.sample.bytes();
        let frame = usize::from(self.channels) * size;
        let start = self.start + self.next as usize * frame;
        let bytes = &self.bytes[start..start + count as usize * frame];
        output.extend(
            bytes
                .chunks_exact(size)
                .map(|sample| self.sample.decode(sample)),
        );
        self.next += count;
        Ok(count as usize)
    }
    fn seek(&mut self, frame: u64) -> Result<(), PlaybackError> {
        self.next = frame.min(self.frames);
        Ok(())
    }
}

/// A test tone voice note: `seconds` of 440 Hz at 48 kHz mono.
#[cfg(test)]
pub(crate) fn test_opus(seconds: u32) -> Vec<u8> {
    let mut encoder = Encoder::new().expect("libopus encoder");
    let samples: Vec<f32> = (0..seconds * RATE)
        .map(|n| (std::f32::consts::TAU * 440. * n as f32 / RATE as f32).sin() * 0.2)
        .collect();
    encoder.push(&samples).expect("encoding");
    encoder.finish().expect("Ogg Opus packaging").0
}

#[cfg(test)]
#[path = "windows_opus_tests.rs"]
mod tests;
