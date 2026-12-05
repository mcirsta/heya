use super::*;

#[test]
fn packets_become_48k_mono() {
    let stereo_44k = Format {
        rate: 44_100,
        channels: 2,
        sample: Sample::I16,
    };
    // Silent packets carry no data, only a length.
    assert_eq!(packet(&[], 480, MONO_48K, true, None), vec![0.; 480]);
    let bytes: Vec<u8> = [16_384i16, -16_384]
        .iter()
        .cycle()
        .take(441 * 2)
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let mut converter = Converter::new(stereo_44k, MONO_48K);
    let mono = packet(&bytes, 441, stereo_44k, false, Some(&mut converter));
    // 10 ms either way, give or take the resampler's one held frame.
    assert!((479..=481).contains(&mono.len()), "{}", mono.len());
    // Opposite channels average to silence.
    assert!(mono.iter().all(|s| s.abs() < 1e-3));
    let float: Vec<u8> = [0.25f32, -0.5]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    assert_eq!(packet(&float, 2, MONO_48K, false, None), vec![0.25, -0.5]);
}

#[test]
fn takes_apply_gain_level_bars_and_the_limit() {
    let mut take = Take::new(0.5).unwrap();
    take.limit = 12_000;
    let mut loud = vec![1.; 4_800];
    assert!(!take.push(&mut loud).unwrap());
    // Half volume, shown on the square-root scale the bars use.
    assert_eq!(take.levels, vec![70]);
    assert_eq!(loud[0], 0.5);
    let mut quiet = vec![0.; 4_800];
    take.push(&mut quiet).unwrap();
    let progress = take.progress();
    assert_eq!(progress.seconds, 0.2);
    assert_eq!(progress.levels.len(), 64);
    assert_eq!(progress.levels[62..], [70, 0]);
    // The limit truncates and finishes.
    assert!(take.push(&mut vec![0.1; 4_800]).unwrap());
    assert_eq!(take.frames, 12_000);
    assert!(matches!(take.push(&mut [0.1; 10]), Ok(true)));
    assert_eq!(take.frames, 12_000);
    let clip = take.finish().unwrap();
    assert_eq!(clip.seconds, 1);
    let source = crate::windows_opus::open(clip.bytes).unwrap();
    assert_eq!(source.frames(), 12_000);
}

#[test]
fn takes_under_a_tenth_of_a_second_are_empty() {
    let mut take = Take::new(1.).unwrap();
    take.push(&mut vec![0.1; 4_799]).unwrap();
    assert!(matches!(take.finish(), Err(Error::Empty)));
}

fn record(input: Input, script: &[(u64, Desired)]) -> (Result<Clip, Error>, Vec<Progress>) {
    let (commands, received) = mpsc::channel();
    let script = script.to_vec();
    let sender = std::thread::spawn(move || {
        for (after, command) in script {
            std::thread::sleep(Duration::from_millis(after));
            let _ = commands.send(command);
        }
    });
    let mut progress = Vec::new();
    let result = capture(input, Settings::default(), |p| progress.push(p), received);
    sender.join().unwrap();
    (result, progress)
}

#[test]
fn synthetic_recordings_finish_cancel_and_report_missing_input() {
    let (clip, progress) = record(Input::Synthetic, &[(400, Desired::Finish)]);
    let clip = clip.unwrap();
    let frames = crate::windows_opus::open(clip.bytes).unwrap().frames();
    // About 20 ms per tick; the exact count depends on scheduling.
    assert!(frames >= 4_800 && frames.is_multiple_of(960), "{frames}");
    assert!(clip.waveform.iter().any(|level| *level > 0));
    assert!(progress.iter().any(|p| p.levels.iter().any(|l| *l > 0)));

    let (cancelled, _) = record(Input::Synthetic, &[(100, Desired::Cancel)]);
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    let (missing, _) = record(Input::Unavailable, &[]);
    assert!(matches!(missing, Err(Error::NoInput)));
    // Paused at once, nothing is recorded.
    let (empty, _) = record(
        Input::Synthetic,
        &[(0, Desired::Pause), (200, Desired::Finish)],
    );
    assert!(matches!(empty, Err(Error::Empty)));
}

/// Owner probe: records about three seconds from the default microphone and
/// prints levels and lengths only; the audio is dropped, never stored or played.
/// `cargo test --locked -- --ignored --nocapture wasapi_recording_probe`
#[test]
#[ignore = "opens this machine's microphone; run deliberately"]
fn wasapi_recording_probe() {
    let started = Instant::now();
    let (clip, progress) = record(Input::Microphone, &[(3_000, Desired::Finish)]);
    for (index, p) in progress.iter().enumerate().filter(|(i, _)| i % 5 == 4) {
        eprintln!(
            "{index:3}: {:.2} s recorded, loudest recent bar {}",
            p.seconds,
            p.levels.iter().max().unwrap_or(&0)
        );
    }
    match clip {
        Ok(clip) => eprintln!(
            "clip: {} s, {} bytes, waveform peak {}, after {:?}",
            clip.seconds,
            clip.bytes.len(),
            clip.waveform.iter().max().unwrap_or(&0),
            started.elapsed()
        ),
        Err(error) => eprintln!("error: {error:?} after {:?}", started.elapsed()),
    }
}
