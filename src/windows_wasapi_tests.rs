use super::*;
use std::time::Instant;

const STEREO_48K: Format = Format {
    rate: 48_000,
    channels: 2,
    sample: Sample::F32,
};

#[test]
fn settings_ids_are_stable_hashes_that_hide_endpoint_ids() {
    let endpoint = r"{0.0.0.00000000}.{6d1f6d5c-synthetic}";
    let id = public_id(false, endpoint);
    assert_eq!(id, public_id(false, endpoint));
    assert_ne!(id, public_id(true, endpoint));
    assert_ne!(id, public_id(false, "{0.0.0.00000000}.{other}"));
    assert_eq!(id.len(), 64);
    assert!(!id.contains("synthetic"));
    assert!(id.len() <= 128, "fits audio_devices::Settings::valid");
}

#[test]
fn device_names_are_cleaned_for_display() {
    assert_eq!(
        clean_name("Speakers (Realtek\u{7} Audio)\n"),
        "Speakers (Realtek Audio)"
    );
    assert_eq!(clean_name("Микрофон 🎤"), "Микрофон 🎤");
    assert_eq!(clean_name(&"x".repeat(500)).chars().count(), 240);
    assert_eq!(clean_name(" \t"), "Audio device");
}

#[test]
fn a_saved_device_is_found_by_its_id_and_never_replaced() {
    let list = || vec!["first", "second"];
    let second = public_id(true, "second");
    assert_eq!(select(list(), true, &second, |raw| raw), Ok("second"));
    // The same endpoint as an output is a different device.
    assert_eq!(
        select(list(), false, &second, |raw| raw),
        Err(Error::Playback)
    );
    assert_eq!(
        select(list(), true, &public_id(true, "gone"), |raw| raw),
        Err(Error::NoInput)
    );
    assert_eq!(
        select(Vec::<&str>::new(), true, &second, |raw| raw),
        Err(Error::NoInput)
    );
}

#[test]
fn wasapi_failures_map_to_heya_errors() {
    use windows::Win32::Media::Audio::{
        AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_SERVICE_NOT_RUNNING,
    };
    assert_eq!(error_for(E_ACCESSDENIED, true), Error::Permission);
    assert_eq!(error_for(E_ACCESSDENIED, false), Error::Playback);
    assert_eq!(error_for(E_NOTFOUND, true), Error::NoInput);
    assert_eq!(error_for(E_NOTFOUND, false), Error::Playback);
    for code in [
        AUDCLNT_E_DEVICE_INVALIDATED,
        AUDCLNT_E_DEVICE_IN_USE,
        AUDCLNT_E_SERVICE_NOT_RUNNING,
        E_INVALIDARG,
    ] {
        assert_eq!(error_for(code, true), Error::Device);
        assert_eq!(error_for(code, false), Error::Playback);
    }
}

#[test]
fn device_formats_are_parsed_or_refused() {
    let parse = |tag, channels, rate, bits, sub| parse_format(tag, channels, rate, bits, sub);
    assert_eq!(
        parse(WAVE_FORMAT_EXTENSIBLE, 2, 48_000, 32, Some(SUBTYPE_FLOAT)),
        Some(STEREO_48K)
    );
    for (tag, bits, sub, sample) in [
        (WAVE_FORMAT_PCM, 16, None, Sample::I16),
        (WAVE_FORMAT_PCM, 24, None, Sample::I24),
        (WAVE_FORMAT_EXTENSIBLE, 32, Some(SUBTYPE_PCM), Sample::I32),
        (WAVE_FORMAT_IEEE_FLOAT, 32, None, Sample::F32),
    ] {
        assert_eq!(
            parse(tag, 8, 44_100, bits, sub),
            Some(Format {
                rate: 44_100,
                channels: 8,
                sample
            })
        );
    }
    assert_eq!(parse(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 64, None), None);
    assert_eq!(parse(WAVE_FORMAT_PCM, 2, 48_000, 8, None), None);
    assert_eq!(parse(WAVE_FORMAT_EXTENSIBLE, 2, 48_000, 32, None), None);
    assert_eq!(
        parse(WAVE_FORMAT_EXTENSIBLE, 2, 48_000, 32, Some(GUID::zeroed())),
        None
    );
    assert_eq!(parse(WAVE_FORMAT_PCM, 0, 48_000, 16, None), None);
    assert_eq!(parse(WAVE_FORMAT_PCM, 2, 0, 16, None), None);
    assert_eq!(parse(0x55, 2, 48_000, 16, None), None);
}

#[test]
fn heya_formats_round_trip_through_wave_format_extensible() {
    for format in [
        STEREO_48K,
        Format {
            rate: 16_000,
            channels: 1,
            sample: Sample::I16,
        },
    ] {
        let wave = format.wave();
        assert_eq!(
            unsafe { read_format((&raw const wave).cast()) },
            Some(format)
        );
        let basic = wave.Format;
        assert_eq!({ basic.nBlockAlign } as usize, format.frame_bytes());
    }
}

#[test]
fn samples_encode_and_decode_within_their_precision() {
    let values = [0., 0.5, -0.5, 0.999, -1., 1.];
    for sample in [Sample::F32, Sample::I16, Sample::I24, Sample::I32] {
        let mut bytes = Vec::new();
        encode(&values, sample, &mut bytes);
        assert_eq!(bytes.len(), values.len() * sample.bytes());
        for (a, b) in values.iter().zip(decode(&bytes, sample)) {
            assert!((a - b).abs() < 1e-4, "{sample:?}: {a} vs {b}");
        }
    }
    let mut bytes = Vec::new();
    encode(&[2., -3., f32::NAN], Sample::I16, &mut bytes);
    assert_eq!(
        decode(&bytes, Sample::I16)[..2],
        [32767. / 32768., -32767. / 32768.]
    );
    assert_eq!(decode(&bytes, Sample::I16)[2], 0.);
    let infinite = f32::INFINITY.to_le_bytes();
    assert_eq!(decode(&infinite, Sample::F32), [0.]);
}

#[test]
fn channels_map_front_first() {
    assert_eq!(remix(&[0.25, -0.5], 1, 2), [0.25, 0.25, -0.5, -0.5]);
    assert_eq!(
        remix(&[0.25], 1, 6),
        [0.25, 0.25, 0., 0., 0., 0.],
        "mono feeds both front speakers of 5.1"
    );
    assert_eq!(
        remix(&[0.2, 0.4, 0.9, 0.9, 0.9, 0.9], 6, 1),
        [(0.2 + 0.4) / 2.]
    );
    assert_eq!(remix(&[0.2, 0.4], 2, 1), [(0.2 + 0.4) / 2.]);
    assert_eq!(
        remix(&[0.1, 0.2, 0.3, 0.4], 2, 4),
        [0.1, 0.2, 0., 0., 0.3, 0.4, 0., 0.]
    );
}

fn tone(rate: u32, hz: f32, seconds: f32) -> Vec<f32> {
    (0..(rate as f32 * seconds) as usize)
        .map(|i| (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin() * 0.5)
        .collect()
}

/// Rising zero crossings per second.
fn frequency(samples: &[f32], rate: u32) -> f32 {
    let crossings = samples
        .windows(2)
        .filter(|w| w[0] < 0. && w[1] >= 0.)
        .count();
    crossings as f32 * rate as f32 / samples.len() as f32
}

/// RMS of a 48 kHz tone after resampling to 16 kHz, past the filter's settling.
fn downsampled_rms(frequency: f32) -> f32 {
    let tone: Vec<f32> = (0..48_000)
        .map(|n| (std::f32::consts::TAU * frequency * n as f32 / 48_000.).sin())
        .collect();
    let mut resampler = Resampler::new(1, 48_000, 16_000);
    let output: Vec<f32> = tone
        .chunks(480)
        .flat_map(|c| resampler.process(c))
        .collect();
    let settled = &output[1_600..];
    (settled.iter().map(|s| s * s).sum::<f32>() / settled.len() as f32).sqrt()
}

/// A 10 kHz tone cannot exist at 16 kHz; without filtering it would fold
/// back as an audible 6 kHz tone. Speech-band content passes.
#[test]
fn downsampling_removes_content_above_the_new_nyquist_frequency() {
    let full = std::f32::consts::FRAC_1_SQRT_2;
    let speech = downsampled_rms(1_000.);
    assert!((speech / full - 1.).abs() < 0.05, "1 kHz RMS {speech}");
    let folded = downsampled_rms(10_000.);
    // At least 30 dB down.
    assert!(folded / full < 0.032, "10 kHz RMS {folded}");
}

#[test]
fn resampling_keeps_length_pitch_and_chunk_joins() {
    for (from, to) in [
        (44_100, 48_000),
        (48_000, 16_000),
        (16_000, 48_000),
        (96_000, 44_100),
    ] {
        let input = tone(from, 440., 1.);
        let whole = Resampler::new(1, from, to).process(&input);
        // The fraction after the last input frame waits for the next chunk.
        let held = i64::from(to.div_ceil(from)) + 1;
        assert!(
            (whole.len() as i64 - i64::from(to)).abs() <= held,
            "{from}->{to}: {} frames",
            whole.len()
        );
        assert!((frequency(&whole, to) - 440.).abs() < 5., "{from}->{to}");
        // Odd chunk sizes give the same output as one call.
        let mut chunked = Resampler::new(1, from, to);
        let pieces: Vec<f32> = input
            .chunks(441)
            .chain(std::iter::once(&[][..]))
            .flat_map(|chunk| chunked.process(chunk))
            .collect();
        assert_eq!(pieces.len(), whole.len(), "{from}->{to}");
        assert!(pieces == whole, "{from}->{to}: chunk joins");
    }
}

#[test]
fn conversion_remixes_then_resamples_interleaved_frames() {
    let mono = tone(16_000, 300., 0.5);
    let device = Format {
        rate: 44_100,
        channels: 6,
        sample: Sample::I24,
    };
    let mono_16k = Format {
        rate: 16_000,
        channels: 1,
        sample: Sample::I16,
    };
    let output = Converter::new(mono_16k, device).process(&mono);
    assert_eq!(output.len() % 6, 0);
    let frames = output.len() / 6;
    assert!((frames as i64 - 22_050).abs() <= 2, "{frames}");
    let (frames, _) = output.as_chunks::<6>();
    let left: Vec<f32> = frames.iter().map(|f| f[0]).collect();
    assert!(frames.iter().all(|f| f[0] == f[1] && f[2..] == [0.; 4]));
    assert!((frequency(&left, 44_100) - 300.).abs() < 5.);
    // And back to mono 16 kHz for capture.
    let back = Converter::new(device, mono_16k).process(&output);
    assert!((back.len() as i64 - 8_000).abs() <= 2);
}

/// Device discovery on this machine: any endpoint list, or Device when the
/// audio service is unavailable, quickly. Opens no stream.
#[test]
#[ignore = "lists this machine's audio endpoints; run deliberately"]
fn devices_are_listed_quickly() {
    let started = Instant::now();
    let result = devices();
    eprintln!(
        "{} endpoints in {:?}",
        result.as_ref().map_or(0, Vec::len),
        started.elapsed()
    );
    assert!(matches!(result, Ok(_) | Err(Error::Device)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// What a probe saw on one stream: formats, sizes and counts, never audio.
fn describe(stream: &Stream) -> String {
    let mut period = 0;
    let _ = unsafe { stream.client.GetDevicePeriod(Some(&mut period), None) };
    format!(
        "{:?} -> {}, device {:?}, buffer {} frames, period {} ms",
        stream.format,
        if stream.windows_converts {
            "converted by Windows"
        } else if stream.format == stream.device {
            "device mix format, no conversion needed"
        } else {
            "converted by Heya"
        },
        stream.device,
        stream.frames,
        period as f64 / 10_000.
    )
}

/// Renders digital silence for `duration`, or until the device fails; a
/// failure comes with when the last refill succeeded.
fn render_silence(
    stream: &Stream,
    duration: Duration,
) -> Result<(), (windows::core::Error, Instant)> {
    use windows::Win32::Media::Audio::{AUDCLNT_BUFFERFLAGS_SILENT, IAudioRenderClient};
    let mut good = Instant::now();
    unsafe {
        let render: IAudioRenderClient = stream.client.GetService().map_err(|e| (e, good))?;
        stream.client.Start().map_err(|e| (e, good))?;
        let end = Instant::now() + duration;
        let refill = || -> windows::core::Result<()> {
            let free = stream.frames - stream.client.GetCurrentPadding()?;
            if free > 0 {
                render.GetBuffer(free)?;
                render.ReleaseBuffer(free, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            }
            Ok(())
        };
        let result = (|| {
            while Instant::now() < end {
                refill().map_err(|e| (e, good))?;
                good = Instant::now();
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })();
        let _ = stream.client.Stop();
        result
    }
}

/// Captures for `duration` and counts what arrived: frames, packets marked
/// silent, frames that were all digital zero, and discontinuities. The audio
/// itself is discarded.
fn capture_counts(stream: &Stream, duration: Duration) -> Result<String, windows::core::Error> {
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT, IAudioCaptureClient,
    };
    let (mut frames, mut silent, mut zero, mut gaps) = (0u64, 0u32, 0u64, 0u32);
    unsafe {
        let capture: IAudioCaptureClient = stream.client.GetService()?;
        stream.client.Start()?;
        let end = Instant::now() + duration;
        let result = (|| {
            while Instant::now() < end {
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut count, mut flags) = (std::ptr::null_mut(), 0, 0);
                    capture.GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
                    frames += u64::from(count);
                    if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        silent += 1;
                        zero += u64::from(count);
                    } else if !data.is_null() {
                        let bytes = std::slice::from_raw_parts(
                            data,
                            count as usize * stream.device.frame_bytes(),
                        );
                        zero += bytes
                            .chunks_exact(stream.device.frame_bytes())
                            .filter(|frame| frame.iter().all(|b| *b == 0))
                            .count() as u64;
                    }
                    if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                        gaps += 1;
                    }
                    capture.ReleaseBuffer(count)?;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })();
        let _ = stream.client.Stop();
        result.map(|()| {
            format!(
                "{frames} frames, {zero} all-zero, {silent} silent packets, {gaps} discontinuities"
            )
        })
    }
}

/// Owner probe: which formats Windows converts on this machine's default
/// endpoints, and what Heya's own conversion would use instead. Renders one
/// second of digital silence per case and opens the default and
/// communications microphones for one second each; nothing is recorded,
/// stored or sent. Run deliberately:
/// `cargo test --locked -- --ignored --nocapture wasapi_endpoint_probe`
/// With Settings > Privacy > Microphone > "Allow desktop apps" off, the
/// capture lines show how Windows reports a denied microphone.
#[test]
#[ignore = "opens this machine's speakers (silence) and microphone; run deliberately"]
fn wasapi_endpoint_probe() {
    let com = Com::new().unwrap();
    let mono_16k = Format {
        rate: 16_000,
        channels: 1,
        sample: Sample::I16,
    };
    let mono_48k = Format {
        channels: 1,
        ..STEREO_48K
    };
    for (format, conversion) in [
        (STEREO_48K, Conversion::Windows),
        (mono_48k, Conversion::Windows),
        (mono_16k, Conversion::Windows),
        (STEREO_48K, Conversion::Heya),
    ] {
        let stream = open_detailed(
            &com,
            false,
            "",
            Role::Console,
            format,
            Duration::from_millis(200),
            conversion,
        );
        match stream {
            Ok(stream) => {
                let rendered = render_silence(&stream, Duration::from_secs(1));
                eprintln!(
                    "render {}: {:?}",
                    describe(&stream),
                    rendered.map_err(|(e, _)| e.code())
                );
            }
            Err((error, code)) => eprintln!("render {format:?} {conversion:?}: {error:?} {code:?}"),
        }
    }
    for (role, format, conversion) in [
        (Role::Console, mono_48k, Conversion::Windows),
        (Role::Communications, mono_16k, Conversion::Windows),
        (Role::Console, mono_48k, Conversion::Heya),
    ] {
        match open_detailed(
            &com,
            true,
            "",
            role,
            format,
            Duration::from_secs(1),
            conversion,
        ) {
            Ok(stream) => {
                let counts = capture_counts(&stream, Duration::from_secs(1));
                eprintln!(
                    "capture {role:?} {}: {:?}",
                    describe(&stream),
                    counts.map_err(|e| e.code())
                );
            }
            Err((error, code)) => {
                eprintln!("capture {role:?} {format:?} {conversion:?}: {error:?} {code:?}")
            }
        }
    }
}

/// Owner probe: renders silence for up to 60 s on the default output. While
/// it runs, let the monitor sleep or unplug the output device; the probe
/// reports the error and how long after the last good refill it arrived.
/// `cargo test --locked -- --ignored --nocapture wasapi_invalidation_probe`
#[test]
#[ignore = "opens this machine's speakers (silence) for a minute; run deliberately"]
fn wasapi_invalidation_probe() {
    let com = Com::new().unwrap();
    let stream = open(
        &com,
        false,
        "",
        Role::Console,
        STEREO_48K,
        Duration::from_millis(200),
        Conversion::Windows,
    )
    .unwrap();
    eprintln!("render {}", describe(&stream));
    let started = Instant::now();
    match render_silence(&stream, Duration::from_secs(60)) {
        Ok(()) => eprintln!("no device change in 60 s"),
        Err((error, good)) => eprintln!(
            "{:?} -> {:?} after {:?}, {:?} after the last good refill",
            error.code(),
            error_for(error.code(), false),
            started.elapsed(),
            good.elapsed()
        ),
    }
}
