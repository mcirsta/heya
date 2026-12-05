use super::*;

#[test]
fn pcm_applies_gain_clamps_and_rounds() {
    assert_eq!(
        to_pcm(&[0.5, -2., 2., 0.], 1.),
        [16_384, -32_767, 32_767, 0]
    );
    assert_eq!(to_pcm(&[0.5], 0.5), [8_192]);
    assert_eq!(from_pcm(&[16_384, i16::MIN], 1.), [0.5, -1.]);
    assert_eq!(from_pcm(&[i16::MAX], 4.), [1.]);
}

#[test]
fn capture_yields_whole_frames_one_at_a_time_and_keeps_the_newest() {
    let mut pending = Vec::new();
    let mut frames = Vec::new();
    let mut next = 0.;
    // Device packets of uneven sizes: 10 ms at 44.1 kHz, 10 ms, and a burst.
    for size in [441, 160, 441, 160, 441] {
        pending.extend((0..size).map(|_| {
            next += 1.;
            next
        }));
        frames.extend(next_frame(&mut pending));
    }
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0][0], 1.);
    assert_eq!(frames[0][959], 960.);
    assert_eq!(pending.len(), 1_643 - 960);
    // Never more than one per call, whatever is waiting.
    pending.extend(vec![0.; 2 * SAMPLES]);
    assert!(next_frame(&mut pending).is_some());
    assert!(pending.len() >= SAMPLES);
    // A slow SDK: only the newest 200 ms remain.
    let mut pending: Vec<f32> = (0..5_000).map(|i| i as f32).collect();
    let frame = next_frame(&mut pending).unwrap();
    assert_eq!(frame[0], (5_000 - MAX_PENDING) as f32);
    assert_eq!(pending.len(), MAX_PENDING - SAMPLES);
}

#[test]
fn playback_primes_writes_and_drops_by_queue_length() {
    for rate in [16_000, 44_100, 48_000] {
        let frame = (rate * 60 / 1_000) as usize;
        let buffer = rate / 5;
        let ms = |n: u32| rate * n / 1_000;
        assert_eq!(
            admit(0, buffer, rate, frame),
            Admit::Write {
                silence: ms(40) as usize
            }
        );
        assert_eq!(
            admit(ms(50), buffer - ms(50), rate, frame),
            Admit::Write { silence: 0 }
        );
        assert_eq!(admit(ms(101), buffer - ms(101), rate, frame), Admit::Drop);
        // Not enough room for the frame.
        assert_eq!(admit(ms(90), ms(50), rate, frame), Admit::Drop);
    }
}

#[test]
fn a_full_unchanging_queue_is_a_stall() {
    let start = Instant::now();
    let mut last = (0, start);
    assert!(!stalled(&mut last, 3_200, start));
    assert!(!stalled(&mut last, 3_200, start + Duration::from_secs(1)));
    assert!(stalled(&mut last, 3_200, start + Duration::from_secs(3)));
    // Draining, or empty (WASAPI plays silence), is not.
    assert!(!stalled(&mut last, 3_000, start + Duration::from_secs(4)));
    let mut empty = (0, start);
    assert!(!stalled(&mut empty, 0, start + Duration::from_secs(9)));
}

#[test]
fn heya_side_conversion_keeps_frame_counts() {
    let stereo_48k = Format {
        rate: 48_000,
        channels: 2,
        sample: Sample::F32,
    };
    let mut out = Converter::new(PCM, stereo_48k);
    let mut back = Converter::new(stereo_48k, PCM);
    let (mut played, mut captured) = (0, 0);
    for _ in 0..100 {
        let device = out.process(&[0.25; SAMPLES]);
        played += device.len() / 2;
        captured += back.process(&device).len();
    }
    // Each resampler holds back at most one source frame; nothing drifts.
    assert!(played.abs_diff(288_000) <= 3, "{played}");
    assert!(captured.abs_diff(96_000) <= 2, "{captured}");
}

#[test]
fn calls_and_voice_messages_are_enabled_on_windows() {
    const {
        assert!(
            crate::audio::SUPPORTED
                && crate::audio::RECORDING
                && crate::audio::PLAYBACK
                && crate::call_video::SUPPORTED
                && crate::video::SUPPORTED
        )
    };
}

/// Owner probe: opens the communications microphone and speaker for about ten
/// seconds, plays a quiet 440 Hz tone (never the microphone) and prints frame
/// rate, levels and queue lengths only; no audio is kept.
/// `cargo test --locked -- --ignored --nocapture wasapi_call_probe`
#[test]
#[ignore = "opens this machine's microphone and speakers; run deliberately"]
fn wasapi_call_probe() {
    let mut audio = match Audio::new(Settings::default()) {
        Ok(audio) => audio,
        Err(error) => return eprintln!("open failed: {error:?}"),
    };
    eprintln!(
        "Windows converts: microphone {}, speaker {}; speaker {:?}",
        audio.microphone.converts(),
        audio.speaker.stream.windows_converts,
        audio.speaker.stream.device
    );
    let started = Instant::now();
    let (mut frames, mut peak, mut padding) = (0, 0i16, (u32::MAX, 0));
    let mut phase = 0f32;
    let mut reported = Duration::ZERO;
    while started.elapsed() < Duration::from_secs(10) {
        match audio.capture() {
            Ok(Some(pcm)) => {
                frames += 1;
                peak = peak.max(pcm.iter().map(|s| s.saturating_abs()).max().unwrap_or(0));
                let tone: Vec<i16> = (0..SAMPLES)
                    .map(|_| {
                        phase += 440. / 16_000. * std::f32::consts::TAU;
                        (phase.sin() * 2_000.) as i16
                    })
                    .collect();
                if let Err(error) = audio.play(&tone) {
                    return eprintln!("play failed: {error:?}");
                }
                let now = unsafe { audio.speaker.stream.client.GetCurrentPadding() }.unwrap_or(0);
                padding = (padding.0.min(now), padding.1.max(now));
            }
            Ok(None) => {}
            Err(error) => return eprintln!("capture failed: {error:?}"),
        }
        if started.elapsed() >= reported + Duration::from_secs(2) {
            reported += Duration::from_secs(2);
            eprintln!(
                "{:5.2} s: {:.1} frames/s, microphone peak {peak}, speaker queue {}..{} frames",
                started.elapsed().as_secs_f64(),
                f64::from(frames) / started.elapsed().as_secs_f64(),
                padding.0,
                padding.1
            );
        }
    }
    eprintln!(
        "done: {:.1} frames/s (target 16.7)",
        f64::from(frames) / started.elapsed().as_secs_f64()
    );
}
