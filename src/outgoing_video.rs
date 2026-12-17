//! Decides whether a chosen file can be sent as a playable video: an MP4 with
//! H.264 and at most AAC sound, which phones and WhatsApp Web play without
//! conversion. Anything else is sent unchanged as a file.
#[cfg(test)]
#[path = "outgoing_video_tests.rs"]
mod tests;
use crate::{downloads::Control, photos::Pixels, video};

pub struct Clip {
    pub seconds: u32,
    pub width: u32,
    pub height: u32,
    /// A first frame; absent only where this build has no video decoder.
    pub poster: Option<Pixels>,
}
#[derive(Debug, PartialEq, Eq)]
struct Info {
    seconds: u32,
    width: u32,
    height: u32,
}

/// By name only; `prepare` decides from the contents.
pub fn candidate(extension: &str) -> bool {
    matches!(extension, "mp4" | "m4v" | "mov")
}

/// Blocking: called on the attachment preparation thread, which has no Tokio
/// runtime. Cancellation drops the decoder, killing its process.
pub fn prepare(bytes: &[u8], control: &Control) -> Option<Clip> {
    if bytes.len() > video::MAX_BYTES {
        return None;
    }
    let info = inspect(bytes)?;
    let poster = if video::SUPPORTED {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?;
        let source = bytes.to_vec();
        // A video this decoder cannot open may not play for the recipient.
        Some(runtime.block_on(async {
            tokio::select! {
                biased;
                _ = control.cancelled() => None,
                frame = crate::video_process::poster(source) => frame,
            }
        })?)
    } else {
        None
    };
    Some(Clip {
        seconds: info.seconds,
        width: info.width,
        height: info.height,
        poster,
    })
}

/// The contents of each direct child box, stopping at the first malformed one.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let size = u64::from(u32_at(data, 0)?);
        let name = data.get(4..8)?;
        let (header, size) = match size {
            0 => (8, data.len() as u64),
            1 => (16, u64_at(data, 8)?),
            size => (8, size),
        };
        let size = usize::try_from(size).ok()?;
        let body = data.get(header..size)?;
        data = &data[size..];
        Some((name, body))
    })
}
fn child<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, name| {
        boxes(data).find(|(n, _)| n == name).map(|(_, body)| body)
    })
}
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}
fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(bytes.try_into().ok()?))
}

fn inspect(file: &[u8]) -> Option<Info> {
    // QuickTime movies use the same boxes but are not MP4 files.
    let brand = child(file, &[b"ftyp"])?.get(..4)?;
    if brand == b"qt  " {
        return None;
    }
    let movie = child(file, &[b"moov"])?;
    let header = child(movie, &[b"mvhd"])?;
    let (scale, duration) = if *header.first()? == 1 {
        (u32_at(header, 20)?, u64_at(header, 24)?)
    } else {
        (u32_at(header, 12)?, u64::from(u32_at(header, 16)?))
    };
    let seconds = duration as f64 / f64::from(scale);
    if !seconds.is_finite() || seconds <= 0. || seconds > video::MAX_SECONDS {
        return None;
    }
    let mut size = None;
    for (_, track) in boxes(movie).filter(|(name, _)| *name == b"trak") {
        let kind = child(track, &[b"mdia", b"hdlr"])?.get(8..12)?;
        if kind != b"vide" && kind != b"soun" {
            continue;
        }
        let samples = child(track, &[b"mdia", b"minf", b"stbl", b"stsd"])?;
        let mut codecs = boxes(samples.get(8..)?).map(|(codec, _)| codec).peekable();
        codecs.peek()?;
        if kind == b"soun" {
            if !codecs.all(|codec| codec == b"mp4a") {
                return None;
            }
            continue;
        }
        if size.is_some() || !codecs.all(|codec| codec == b"avc1" || codec == b"avc3") {
            return None;
        }
        let header = child(track, &[b"tkhd"])?;
        let at = if *header.first()? == 1 { 52 } else { 40 };
        // A quarter turn leaves nothing on the matrix diagonal.
        let turned = u32_at(header, at)? == 0 && u32_at(header, at + 4)? != 0;
        let (width, height) = (
            u32_at(header, at + 36)? >> 16,
            u32_at(header, at + 40)? >> 16,
        );
        if width == 0 || height == 0 {
            return None;
        }
        size = Some(if turned {
            (height, width)
        } else {
            (width, height)
        });
    }
    let (width, height) = size?;
    Some(Info {
        seconds: (seconds.round() as u32).max(1),
        width,
        height,
    })
}
