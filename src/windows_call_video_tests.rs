use super::*;

fn flat(width: u32, height: u32, y: u8, u: u8, v: u8) -> Nv12 {
    let luma = (width * height) as usize;
    let mut data = vec![y; luma];
    for _ in 0..luma / 4 {
        data.extend_from_slice(&[u, v]);
    }
    Nv12 {
        width,
        height,
        data,
    }
}

#[test]
fn bt601_colours_and_scaling() {
    let red = nv12_to_rgba(&flat(4, 2, 81, 90, 240), EDGE);
    assert_eq!((red.width, red.height, red.rgba.len()), (4, 2, 32));
    assert!(red.rgba[0] >= 250 && red.rgba[1] <= 3 && red.rgba[2] <= 3 && red.rgba[3] == 255);
    let white = nv12_to_rgba(&flat(2, 2, 235, 128, 128), EDGE);
    assert_eq!(&white.rgba[..4], &[255, 255, 255, 255]);
    let black = nv12_to_rgba(&flat(2, 2, 16, 128, 128), EDGE);
    assert_eq!(&black.rgba[..4], &[0, 0, 0, 255]);
    for (width, height, shown) in [
        (1280, 720, (960, 540)),
        (1920, 1080, (960, 540)),
        (640, 480, (640, 480)),
    ] {
        let pixels = nv12_to_rgba(&flat(width, height, 100, 128, 128), EDGE);
        assert_eq!((pixels.width, pixels.height), shown);
        assert_eq!(pixels.rgba.len(), (shown.0 * shown.1 * 4) as usize);
    }
}

#[test]
fn fit_keeps_aspect_never_upscales_and_stays_even() {
    assert_eq!(fit(1280, 720, 640, 480), (640, 360));
    assert_eq!(fit(640, 480, 640, 480), (640, 480));
    assert_eq!(fit(480, 640, 640, 480), (360, 480));
    assert_eq!(fit(320, 240, 640, 480), (320, 240));
    assert_eq!(fit(1366, 768, 640, 480), (640, 358));
    let (width, height) = fit(1001, 999, 640, 480);
    assert!(width % 2 == 0 && height % 2 == 0 && width <= 640 && height <= 480);
}

#[test]
fn repack_honours_pitch_crop_and_bounds() {
    // 6x4 picture in rows of 8, with a 4x2 shown area at (2, 2).
    let (pitch, rows) = (8, 4);
    let mut memory = vec![0; pitch * rows * 3 / 2];
    for y in 0..rows {
        for x in 0..6 {
            memory[y * pitch + x] = (10 * y + x) as u8;
        }
    }
    for y in 0..rows / 2 {
        for x in 0..6 {
            memory[pitch * rows + y * pitch + x] = (100 + 10 * y + x) as u8;
        }
    }
    let frame = repack(&memory, 0, pitch, rows as u32, (2, 2, 4, 2)).unwrap();
    assert_eq!((frame.width, frame.height), (4, 2));
    assert_eq!(&frame.data[..8], &[22, 23, 24, 25, 32, 33, 34, 35]);
    assert_eq!(&frame.data[8..], &[112, 113, 114, 115]);
    // Odd areas are trimmed to whole chroma samples.
    let frame = repack(&memory, 0, pitch, rows as u32, (0, 0, 5, 3)).unwrap();
    assert_eq!((frame.width, frame.height, frame.data.len()), (4, 2, 12));
    assert!(repack(&memory[..40], 0, pitch, rows as u32, (0, 0, 6, 4)).is_none());
    assert!(repack(&memory, 0, 4, rows as u32, (2, 0, 4, 2)).is_none());
    assert!(repack(&memory, usize::MAX, pitch, rows as u32, (0, 0, 2, 2)).is_none());
}

const SPS: &[u8] = &[0, 0, 0, 1, 0x67, 66, 0xc0, 30];
const PPS: &[u8] = &[0, 0, 0, 1, 0x68, 0xce];

#[test]
fn parameter_sets_precede_idrs_after_any_delimiter() {
    let header = [SPS, PPS].concat();
    let idr = vec![0, 0, 1, 0x65, 0x88, 0x84];
    assert_eq!(
        with_parameter_sets(idr.clone(), &header),
        [&header[..], &idr].concat()
    );
    let delimited = [&[0, 0, 0, 1, 0x09, 0xf0][..], &[0, 0, 0, 1, 0x65, 0x88]].concat();
    let joined = with_parameter_sets(delimited, &header);
    assert_eq!(nal_types(&joined).collect::<Vec<_>>(), [9, 7, 8, 5]);
    assert_eq!(&joined[..6], &[0, 0, 0, 1, 0x09, 0xf0]);
    let complete = [&header[..], &idr].concat();
    assert_eq!(with_parameter_sets(complete.clone(), &header), complete);
    let predicted = vec![0, 0, 0, 1, 0x41, 0x9a];
    assert_eq!(with_parameter_sets(predicted.clone(), &header), predicted);
    assert_eq!(with_parameter_sets(idr.clone(), &[]), idr);
}

#[test]
fn camera_modes_prefer_small_fast_uncompressed() {
    assert_eq!(choose(&[]), None);
    assert_eq!(choose(&[(true, 1280, 720, 30.)]), Some(0));
    let modes = [
        (false, 1920, 1080, 5.),
        (true, 1280, 720, 30.),
        (false, 640, 480, 30.),
        (true, 640, 480, 30.),
        (false, 320, 240, 30.),
    ];
    assert_eq!(choose(&modes), Some(2));
    // Too slow modes are skipped while a fast one exists.
    assert_eq!(
        choose(&[(false, 640, 480, 7.5), (false, 1280, 720, 15.)]),
        Some(1)
    );
    // Equal sizes: the faster mode.
    assert_eq!(
        choose(&[(false, 640, 480, 15.), (false, 640, 480, 30.)]),
        Some(1)
    );
    // Only small modes: the largest.
    assert_eq!(
        choose(&[(false, 160, 120, 30.), (false, 320, 240, 30.)]),
        Some(1)
    );
}

#[test]
fn rtp_time_and_synthetic_frames() {
    assert_eq!(rtp(10_000_000), 90_000);
    assert_eq!(rtp(-5), 0);
    let (a, b) = (synthetic_frame(1), synthetic_frame(2));
    assert_eq!(
        (a.width, a.height, a.data.len()),
        (640, 480, 640 * 480 * 3 / 2)
    );
    assert_ne!(a.data, b.data);
}

fn luma_difference(a: &Nv12, b: &Nv12) -> f64 {
    let pixels = (a.width * a.height) as usize;
    let total: u64 = a.data[..pixels]
        .iter()
        .zip(&b.data[..pixels])
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f64 / pixels as f64
}

/// The real Media Foundation transforms, without a camera.
#[test]
fn mft_codec_roundtrip() {
    startup().unwrap();
    com().unwrap();
    let mut encoder = Encoder::new(640, 480).unwrap();
    let mut units = Vec::new();
    for i in 0..30 {
        let encoded = encoder
            .encode(&synthetic_frame(i), i64::from(i) * FRAME, i == 10)
            .unwrap();
        assert_eq!(encoded.len(), 1, "low latency: one unit per picture");
        units.extend(encoded.into_iter().map(|(unit, _)| unit));
    }
    let idrs: Vec<usize> = (0..units.len())
        .filter(|&i| nal_types(&units[i]).any(|kind| kind == 5))
        .collect();
    let first: Vec<u8> = nal_types(&units[0]).collect();
    println!("first unit NAL types {first:?}, IDRs at {idrs:?}");
    // Forced at 10, then the encoder's own 15-frame interval.
    assert!(
        idrs.contains(&0) && idrs.contains(&10) && idrs.contains(&25),
        "IDRs at {idrs:?}"
    );
    for &i in &idrs {
        let types: Vec<u8> = nal_types(&units[i]).collect();
        let sets = types.iter().position(|&kind| kind == 7).unwrap();
        assert!(types[sets + 1] == 8 && types.iter().position(|&kind| kind == 5) > Some(sets + 1));
        assert!(!types.contains(&9) || types[0] == 9);
    }
    let sps = units[0]
        .windows(5)
        .find(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 7)
        .unwrap();
    assert_eq!(sps[4], 66, "baseline profile");
    assert!(
        units
            .iter()
            .all(|unit| unit.len() <= crate::call_video::MAX_UNIT)
    );

    let mut decoder = Decoder::new().unwrap();
    assert!(matches!(
        decoder.decode(&units[1]).unwrap(),
        Decoded::NeedKeyframe
    ));
    let mut decoded = 0;
    for (i, unit) in units.iter().enumerate() {
        let Decoded::Frames(frames) = decoder.decode(unit).unwrap() else {
            panic!("unit {i} lost");
        };
        for frame in frames {
            assert_eq!((frame.width, frame.height), (640, 480));
            let difference = luma_difference(&frame, &synthetic_frame(i as u32));
            assert!(difference < 8., "unit {i}: mean luma error {difference}");
            decoded += 1;
        }
    }
    assert!(
        decoded >= units.len() - 1,
        "{decoded} of {} decoded",
        units.len()
    );
    // After the readiness probe the decoder forgets this camera's stream.
    decoder.reset();
    assert!(matches!(
        decoder.decode(&units[11]).unwrap(),
        Decoded::NeedKeyframe
    ));

    // A damaged IDR never fails the call, and the next whole one decodes.
    let _ = decoder.decode(&units[0][..units[0].len() / 2]).unwrap();
    let mut recovered = false;
    for _ in 0..3 {
        if let Decoded::Frames(frames) = decoder.decode(&units[0]).unwrap() {
            recovered |= frames.iter().any(|frame| frame.width == 640);
        }
    }
    assert!(recovered);

    // Format changes: cropped 640x360, then 1280x720 shown within EDGE.
    for (width, height, shown) in [(640, 360, (640, 360)), (1280, 720, (960, 540))] {
        let mut encoder = Encoder::new(width, height).unwrap();
        let mut frames = Vec::new();
        for i in 0..3 {
            for (unit, _) in encoder
                .encode(
                    &flat(width, height, 60 + 40 * i as u8, 128, 128),
                    i * FRAME,
                    false,
                )
                .unwrap()
            {
                if let Decoded::Frames(more) = decoder.decode(&unit).unwrap() {
                    frames.extend(more);
                }
            }
        }
        let frame = frames.last().expect("decoded after a format change");
        assert_eq!((frame.width, frame.height), (width, height));
        let pixels = nv12_to_rgba(frame, EDGE);
        assert_eq!((pixels.width, pixels.height), shown);
    }
}

/// Owner probe: opens the default camera for about five seconds, encodes and
/// decodes what it sees and prints sizes, rates and timings only; no picture
/// is kept. Then it releases the camera, whose light should go out.
/// `cargo test --locked -- --ignored --nocapture windows_camera_probe`
#[test]
#[ignore = "opens this machine's camera; run deliberately"]
fn windows_camera_probe() {
    startup().unwrap();
    com().unwrap();
    let began = Instant::now();
    let mut camera = match Camera::open() {
        Ok(camera) => camera,
        Err(error) => return eprintln!("open failed after {:?}: {error:?}", began.elapsed()),
    };
    let (width, height) = camera.size;
    eprintln!("opened in {:?} at {width}x{height}", began.elapsed());
    let mut encoder = Encoder::new(width, height).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let (mut frames, mut bytes, mut decoded) = (0, 0, None);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        let Some(frame) = camera.read().unwrap() else {
            continue;
        };
        for (unit, _) in encoder.encode(&frame, frames * FRAME, frames == 0).unwrap() {
            bytes += unit.len();
            if let Decoded::Frames(pictures) = decoder.decode(&unit).unwrap() {
                decoded = pictures.last().map(|p| (p.width, p.height)).or(decoded);
            }
        }
        frames += 1;
    }
    let seconds = start.elapsed().as_secs_f64();
    eprintln!(
        "{frames} frames at {:.1} fps; {:.0} kbit/s encoded at the camera's rate; decoded {decoded:?}",
        frames as f64 / seconds,
        bytes as f64 * 8. / seconds / 1000.
    );
    drop(camera);
    eprintln!("camera released: its light should now be off");
    std::thread::sleep(Duration::from_secs(3));
}
