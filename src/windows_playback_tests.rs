use super::*;

/// 8 kHz mono 16-bit PCM holding `samples`.
fn wav(samples: &[i16]) -> Vec<u8> {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    bytes.extend(8_000u32.to_le_bytes());
    bytes.extend(16_000u32.to_le_bytes());
    bytes.extend([2, 0, 16, 0]);
    bytes.extend(b"data");
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(data);
    bytes
}

fn feed(bytes: Vec<u8>) -> Feed {
    Feed::new(windows_opus::open(bytes.into()).unwrap())
}

/// Fills until the end, in device-sized steps, returning every frame.
fn drain(feed: &mut Feed, gain: f32) -> Vec<f32> {
    let mut output = Vec::new();
    while feed.fill(1_600, gain, &mut output).unwrap() > 0 {}
    output
}

#[test]
fn position_counts_only_what_has_been_heard() {
    let mut feed = feed(crate::fixtures::audio_bytes());
    feed.reposition(0., 1.).unwrap();
    let mut output = Vec::new();
    assert_eq!(feed.fill(8_000, 1., &mut output).unwrap(), 8_000);
    // Half of what was produced is still queued in the device.
    assert_eq!(feed.position(4_000), 0.5);
    assert_eq!(feed.position(0), 1.);
    // At 2x each output frame covers two source frames.
    feed.reposition(1., 2.).unwrap();
    output.clear();
    feed.fill(4_000, 1., &mut output).unwrap();
    assert_eq!(feed.position(0), 2.);
    assert_eq!(feed.position(2_000), 1.5);
}

#[test]
fn a_note_plays_to_its_exact_end_at_normal_speed() {
    for (bytes, frames) in [
        (crate::fixtures::audio_bytes(), 32_000),
        (windows_opus::test_opus(1), 48_000),
    ] {
        let mut feed = feed(bytes);
        feed.reposition(0., 1.).unwrap();
        assert_eq!(drain(&mut feed, 1.).len(), frames);
        assert!(feed.exhausted);
        // Past the end: nothing more, and still finished.
        feed.reposition(1e9, 1.).unwrap();
        assert!(drain(&mut feed, 1.).is_empty());
        assert!(feed.exhausted);
    }
}

#[test]
fn other_speeds_cover_the_rest_of_the_note() {
    for speed in [0.5, 2.] {
        let mut feed = feed(crate::fixtures::audio_bytes());
        feed.reposition(2., speed).unwrap();
        let heard = drain(&mut feed, 1.).len() as f64 * speed;
        // 2 s remain; the stretcher may round by about one window.
        assert!((heard - 16_000.).abs() < 400., "{speed}x covered {heard}");
    }
}

#[test]
fn gain_applies_and_repositioning_fades_in() {
    let mut feed = feed(wav(&[16_384; 800]));
    feed.reposition(0., 1.).unwrap();
    let output = drain(&mut feed, 0.5);
    assert_eq!(output.len(), 800);
    assert_eq!(output[0], 0.);
    assert!(output[..40].windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(output[40..].iter().all(|sample| *sample == 0.25));
}

#[test]
fn loud_gain_is_clamped() {
    let mut feed = feed(wav(&[i16::MAX; 200]));
    feed.reposition(0., 1.).unwrap();
    assert!(drain(&mut feed, 4.).iter().all(|s| s.abs() <= 1.));
}

/// Owner probe: plays a quiet 440 Hz tone on the default output for about
/// eight seconds, switching to 2x at 2 s and seeking to a quarter at 0.5x at
/// 4 s. Prints position against wall-clock time; plays nothing private.
/// `cargo test --locked -- --ignored --nocapture wasapi_playback_probe`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "plays a tone on this machine's speakers; run deliberately"]
async fn wasapi_playback_probe() {
    use crate::audio_player::Worker;
    let mut desired = Desired {
        generation: 1,
        id: 1,
        bytes: Some(windows_opus::test_opus(8).into()),
        playing: true,
        seek: None,
        speed: 1.,
    };
    let (updates, status) = watch::channel(Status::default());
    let mut worker = Worker::spawn(desired.clone(), updates, |desired, updates| {
        play(
            desired,
            updates,
            Output::Desktop(crate::audio_devices::Settings::default()),
        )
    })
    .unwrap();
    let started = Instant::now();
    for tick in 1..=16 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if tick == 4 {
            desired.speed = 2.;
            worker.update(&desired);
        }
        if tick == 8 {
            desired.speed = 0.5;
            desired.seek = Some((1, 0.25));
            worker.update(&desired);
        }
        let now = status.borrow().clone();
        eprintln!(
            "{:5.2} s: phase {} position {:.2}/{:.2} at {}x {:?}",
            started.elapsed().as_secs_f64(),
            now.phase,
            now.position,
            now.duration,
            now.speed,
            now.error
        );
    }
    worker.stop();
    eprintln!("finished: {:?}", worker.finished().await.map(|s| s.phase));
}
