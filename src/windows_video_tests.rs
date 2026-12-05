use super::*;
use windows::core::HSTRING;

#[test]
fn frames_fit_the_edge_in_display_aspect() {
    assert_eq!(fit(1920, 1080, (1, 1), 960), (960, 540));
    assert_eq!(fit(720, 1280, (1, 1), 960), (540, 960));
    assert_eq!(fit(2, 2, (1, 1), 960), (2, 2));
    // Anamorphic 720x480 shown as 16:9.
    assert_eq!(fit(720, 480, (32, 27), 960), (853, 480));
    assert_eq!(fit(1920, 1080, (1, 1), 480), (480, 270));
    assert_eq!(fit(10_000, 1, (1, 1), 960), (960, 1));
}

#[test]
fn apertures_crop_coded_padding_and_ignore_nonsense() {
    let area = |x: i16, y: i16, w: i32, h: i32| {
        let mut blob = [0; 16];
        blob[2..4].copy_from_slice(&x.to_le_bytes());
        blob[6..8].copy_from_slice(&y.to_le_bytes());
        blob[8..12].copy_from_slice(&w.to_le_bytes());
        blob[12..16].copy_from_slice(&h.to_le_bytes());
        Some(blob)
    };
    assert_eq!(
        aperture(area(0, 0, 1920, 1080), 1920, 1088),
        (0, 0, 1920, 1080)
    );
    assert_eq!(aperture(area(8, 4, 16, 8), 32, 16), (8, 4, 16, 8));
    assert_eq!(aperture(None, 32, 16), (0, 0, 32, 16));
    assert_eq!(
        aperture(area(0, 0, 1920, 1090), 1920, 1088),
        (0, 0, 1920, 1088)
    );
    assert_eq!(aperture(area(-1, 0, 4, 4), 8, 8), (0, 0, 8, 8));
    assert_eq!(aperture(area(0, 0, 0, 4), 8, 8), (0, 0, 8, 8));
}

#[test]
fn rows_become_rgba_within_the_locked_memory() {
    // 2x2 BGRX with 4 bytes of padding per row.
    let memory = [
        1, 2, 3, 0, 4, 5, 6, 0, 9, 9, 9, 9, //
        7, 8, 9, 0, 10, 11, 12, 0, 9, 9, 9, 9,
    ];
    assert_eq!(
        crop_rows(&memory, 0, 12, (0, 0, 2, 2)).unwrap(),
        [3, 2, 1, 255, 6, 5, 4, 255, 9, 8, 7, 255, 12, 11, 10, 255]
    );
    assert_eq!(
        crop_rows(&memory, 0, 12, (1, 1, 1, 1)).unwrap(),
        [12, 11, 10, 255]
    );
    // Bottom-up: row 0 is stored last.
    assert_eq!(
        crop_rows(&memory, 12, -12, (0, 0, 1, 2)).unwrap(),
        [9, 8, 7, 255, 3, 2, 1, 255]
    );
    assert!(crop_rows(&memory, 0, 12, (0, 0, 2, 3)).is_none());
    assert!(crop_rows(&memory, 0, -12, (0, 0, 1, 2)).is_none());
    assert!(crop_rows(&memory, 4, 12, (1, 1, 2, 1)).is_none());
}

#[test]
fn rotations_and_frame_rate_caps() {
    assert_eq!([0, 90, 180, 270, 45].map(orientation), [0, 1, 2, 3, 0]);
    for (fps, expected) in [(30., 25), (25., 25), (60., 25), (10., 10)] {
        let mut pace = Pace::new();
        let admitted = (0..fps as usize)
            .filter(|frame| pace.admit(*frame as f64 / fps))
            .count();
        assert!(admitted.abs_diff(expected) <= 1, "{fps} fps: {admitted}");
    }
}

/// A synthetic clip written with Windows' own H.264 and AAC encoders.
#[derive(Clone, Copy)]
pub(crate) struct Clip {
    pub width: u32,
    pub height: u32,
    pub seconds: u32,
    pub audio: bool,
}
const FPS: u32 = 15;

/// Frame `index`'s red level, kept after lossy coding: steps of 8 repeating
/// every 25 frames. A white square marks the top-left quarter.
fn red(index: u32) -> u8 {
    40 + 8 * (index % 25) as u8
}

fn media_type(major: GUID, subtype: GUID, values: &[(GUID, u64)]) -> IMFMediaType {
    let kind = unsafe { MFCreateMediaType() }.unwrap();
    unsafe {
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &major).unwrap();
        kind.SetGUID(&MF_MT_SUBTYPE, &subtype).unwrap();
        for (key, value) in values {
            if *value > u64::from(u32::MAX) {
                kind.SetUINT64(key, *value).unwrap();
            } else {
                kind.SetUINT32(key, *value as u32).unwrap();
            }
        }
    }
    kind
}

fn write_sample(writer: &IMFSinkWriter, stream: u32, bytes: &[u8], at: i64, length: i64) {
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len() as u32).unwrap();
        let mut data = std::ptr::null_mut();
        buffer.Lock(&mut data, None, None).unwrap();
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
        buffer.Unlock().unwrap();
        buffer.SetCurrentLength(bytes.len() as u32).unwrap();
        let sample = MFCreateSample().unwrap();
        sample.AddBuffer(&buffer).unwrap();
        sample.SetSampleTime(at).unwrap();
        sample.SetSampleDuration(length).unwrap();
        writer.WriteSample(stream, &sample).unwrap();
    }
}

pub(crate) fn synthetic_mp4(clip: Clip) -> Vec<u8> {
    let com = Com::new().unwrap();
    let _mf = Mf::start(&com).unwrap();
    let size = (u64::from(clip.width) << 32) | u64::from(clip.height);
    let rate = (u64::from(FPS) << 32) | 1;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("clip.mp4");
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 3).unwrap();
        let attributes = attributes.unwrap();
        attributes
            .SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)
            .unwrap();
        let writer = MFCreateSinkWriterFromURL(
            &HSTRING::from(path.as_os_str()),
            None::<&IMFByteStream>,
            &attributes,
        )
        .unwrap();
        let picture = [
            (MF_MT_FRAME_SIZE, size),
            (MF_MT_FRAME_RATE, rate),
            (MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1),
            (MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u64),
        ];
        let mut encoded = picture.to_vec();
        encoded.push((MF_MT_AVG_BITRATE, 2_000_000));
        let video = writer
            .AddStream(&media_type(MFMediaType_Video, MFVideoFormat_H264, &encoded))
            .unwrap();
        let mut raw = picture.to_vec();
        raw.push((MF_MT_DEFAULT_STRIDE, u64::from(clip.width * 4)));
        writer
            .SetInputMediaType(
                video,
                &media_type(MFMediaType_Video, MFVideoFormat_RGB32, &raw),
                None,
            )
            .unwrap();
        let sound = [
            (MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000),
            (MF_MT_AUDIO_NUM_CHANNELS, 2),
            (MF_MT_AUDIO_BITS_PER_SAMPLE, 16),
        ];
        let audio = clip.audio.then(|| {
            let mut encoded = sound.to_vec();
            encoded.push((MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 24_000));
            let audio = writer
                .AddStream(&media_type(MFMediaType_Audio, MFAudioFormat_AAC, &encoded))
                .expect("Windows' AAC encoder");
            let mut pcm = sound.to_vec();
            pcm.push((MF_MT_AUDIO_BLOCK_ALIGNMENT, 4));
            pcm.push((MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000));
            writer
                .SetInputMediaType(
                    audio,
                    &media_type(MFMediaType_Audio, MFAudioFormat_PCM, &pcm),
                    None,
                )
                .unwrap();
            audio
        });
        writer.BeginWriting().unwrap();
        let length = 10_000_000 / i64::from(FPS);
        let per_frame = 48_000 / FPS as usize;
        for index in 0..clip.seconds * FPS {
            let mut frame = Vec::with_capacity((clip.width * clip.height * 4) as usize);
            for y in 0..clip.height {
                for x in 0..clip.width {
                    let marker = x < clip.width / 4 && y < clip.height / 4;
                    frame.extend_from_slice(&if marker {
                        [255, 255, 255, 0]
                    } else {
                        [64, 128, red(index), 0]
                    });
                }
            }
            let at = i64::from(index) * length;
            write_sample(&writer, video, &frame, at, length);
            if let Some(audio) = audio {
                let start = index as usize * per_frame;
                let pcm: Vec<u8> = (start..start + per_frame)
                    .flat_map(|n| {
                        let t = n as f64 / 48_000.;
                        let s = ((t * 440. * std::f64::consts::TAU).sin() * 16_000.) as i16;
                        [s.to_le_bytes(), s.to_le_bytes()].concat()
                    })
                    .collect();
                write_sample(&writer, audio, &pcm, at, length);
            }
        }
        writer.Finalize().unwrap();
        drop(writer);
    }
    // The sink may release the file a moment after the writer.
    for _ in 0..100 {
        if let Ok(bytes) = std::fs::read(&path) {
            return bytes;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the synthetic clip stayed locked");
}

fn mean_red(pixels: &Pixels) -> f64 {
    // The bottom half, away from the white marker.
    let half = pixels.rgba.len() / 2 / 4 * 4;
    let reds: Vec<f64> = pixels.rgba[half..]
        .iter()
        .step_by(4)
        .map(|r| f64::from(*r))
        .collect();
    reds.iter().sum::<f64>() / reds.len() as f64
}

#[test]
fn video_decodes_crops_seeks_and_restarts_after_the_end() {
    let com = Com::new().unwrap();
    let _mf = Mf::start(&com).unwrap();
    let hd = synthetic_mp4(Clip {
        width: 1920,
        height: 1080,
        seconds: 1,
        audio: false,
    });
    let mut video = Video::open(&memory(hd).unwrap()).unwrap();
    let frame = video.next().unwrap().unwrap();
    assert!(frame.at.abs() < 0.01, "{}", frame.at);
    // Coded as 1088 lines; only the 1080 shown ones are kept.
    let pixels = frame.pixels(video::EDGE).unwrap();
    assert_eq!((pixels.width, pixels.height), (960, 540));
    assert!((mean_red(&pixels) - f64::from(red(0))).abs() < 12.);
    // The marker sits top-left: no rotation, no flip.
    assert!(pixels.rgba[..4].iter().take(3).all(|c| *c > 200));
    let poster = frame.pixels(POSTER_EDGE).unwrap();
    assert_eq!((poster.width, poster.height), (480, 270));

    let clip = synthetic_mp4(Clip {
        width: 640,
        height: 360,
        seconds: 4,
        audio: false,
    });
    let mut video = Video::open(&memory(clip).unwrap()).unwrap();
    assert!((duration(&video.reader).unwrap() - 4.).abs() < 0.1);
    video.seek(2.).unwrap();
    let frame = std::iter::from_fn(|| video.next().unwrap())
        .find(|frame| frame.at >= 2. - 0.001)
        .unwrap();
    assert!(frame.at < 2. + 1. / f64::from(FPS) + 0.01, "{}", frame.at);
    let pixels = frame.pixels(video::EDGE).unwrap();
    assert_eq!((pixels.width, pixels.height), (640, 360));
    assert!((mean_red(&pixels) - f64::from(red(30))).abs() < 12.);
    while video.next().unwrap().is_some() {}
    assert!(video.eos);
    video.seek(1.).unwrap();
    let frame = video.next().unwrap().unwrap();
    assert!(frame.at <= 1.001, "{}", frame.at);
}

#[test]
fn audio_decodes_and_seeks_land_on_the_requested_sample() {
    let com = Com::new().unwrap();
    let _mf = Mf::start(&com).unwrap();
    let bytes = synthetic_mp4(Clip {
        width: 320,
        height: 240,
        seconds: 4,
        audio: true,
    });
    let stream = memory(bytes).unwrap();
    let length = duration(&Video::open(&stream).unwrap().reader);
    let mut audio = Audio::open(&stream, length).unwrap();
    assert_eq!((audio.rate(), audio.channels()), (48_000, 2));
    let mut all = Vec::new();
    while audio.read(&mut all).unwrap() > 0 {}
    let total = all.len() / 2;
    assert!(total.abs_diff(4 * 48_000) <= 2_200, "{total}");
    let rms = (all.iter().map(|s| s * s).sum::<f32>() / all.len() as f32).sqrt();
    assert!(rms > 0.2, "{rms}");
    // Seeks just after AAC frame boundaries trim whole decoded buffers.
    for frame in [96_000, 51_200, 51_201, 1_024, 0] {
        audio.seek(frame).unwrap();
        let mut rest = Vec::new();
        assert!(
            audio.read(&mut rest).unwrap() > 0,
            "after seeking to {frame}"
        );
        while audio.read(&mut rest).unwrap() > 0 {}
        let left = rest.len() / 2;
        assert!(
            left.abs_diff(total - frame as usize) <= 2,
            "{frame}: {left} of {total}"
        );
        // Past the decoder's restart, the same samples as decoding from the start.
        let (from, to) = (frame as usize + 2_048, frame as usize + 2_560);
        if to < total {
            let drift = all[from * 2..to * 2]
                .iter()
                .zip(&rest[2_048 * 2..2_560 * 2])
                .map(|(a, b)| (a - b).abs())
                .fold(0f32, f32::max);
            assert!(drift < 0.02, "{frame}: off by {drift}");
        }
    }
}

#[test]
fn malformed_and_soundless_inputs() {
    let com = Com::new().unwrap();
    let _mf = Mf::start(&com).unwrap();
    assert!(matches!(
        Video::open(&memory(b"invalid MP4".to_vec()).unwrap()),
        Err(Error::Codec)
    ));
    let silent = synthetic_mp4(Clip {
        width: 160,
        height: 120,
        seconds: 1,
        audio: false,
    });
    assert!(Audio::open(&memory(silent).unwrap(), Some(1.)).is_none());
}

#[test]
fn posters_come_from_the_first_frame_in_process() {
    let bytes = synthetic_mp4(Clip {
        width: 1280,
        height: 720,
        seconds: 1,
        audio: true,
    });
    let header = Header {
        demo: false,
        silent: true,
        poster: true,
        settings: Default::default(),
    };
    let (_control, mut controls) = watch::channel(Control::default());
    let mut output = Emitter(Vec::new());
    play(bytes, header, &mut controls, &mut output).unwrap();
    // One frame message: tag, width, height, then 480x270 RGBA.
    let written = output.0;
    assert_eq!(written[0], 1);
    assert_eq!(written[1..5], 480u32.to_le_bytes());
    assert_eq!(written[5..9], 270u32.to_le_bytes());
    assert_eq!(written.len(), 9 + 480 * 270 * 4);
}
