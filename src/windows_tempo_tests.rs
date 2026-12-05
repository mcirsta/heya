use super::Tempo;
use std::f64::consts::TAU;

const SPEEDS: [f64; 4] = [0.5, 0.75, 1.5, 2.0];

/// A sine per channel, the second one quieter and phase-shifted.
fn sine(channels: usize, rate: u32, frequency: f64, frames: usize) -> Vec<f32> {
    (0..frames)
        .flat_map(|frame| {
            let phase = TAU * frequency * frame as f64 / f64::from(rate);
            (0..channels).map(move |channel| {
                (0.5 / (channel + 1) as f64 * (phase + channel as f64).sin()) as f32
            })
        })
        .collect()
}

/// Deterministic noise plus two tones, so the search has real choices.
fn speech_like(channels: usize, rate: u32, frames: usize) -> Vec<f32> {
    let mut state = 0x2545_f491_u32;
    (0..frames * channels)
        .map(|index| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 8) as f32 / (1 << 24) as f32 - 0.5;
            let time = (index / channels) as f64 / f64::from(rate);
            let tones = 0.3 * (TAU * 180. * time).sin() + 0.2 * (TAU * 1_130. * time).sin();
            tones as f32 + 0.1 * noise
        })
        .collect()
}

/// Pushes `chunk` frames at a time, pulling `pull` frames after each, then
/// finishes and drains.
fn run(tempo: &mut Tempo, input: &[f32], channels: usize, chunk: usize, pull: usize) -> Vec<f32> {
    let mut output = Vec::new();
    for piece in input.chunks(chunk * channels) {
        tempo.push(piece);
        tempo.pull(&mut output, pull);
    }
    tempo.finish();
    while tempo.pull(&mut output, pull) > 0 {}
    output
}

fn stretch(channels: usize, rate: u32, speed: f64, input: &[f32]) -> Vec<f32> {
    let mut tempo = Tempo::new(channels, rate);
    tempo.reset(speed);
    run(&mut tempo, input, channels, input.len().max(1), usize::MAX)
}

fn channel(samples: &[f32], channels: usize, index: usize) -> Vec<f32> {
    samples
        .iter()
        .skip(index)
        .step_by(channels)
        .copied()
        .collect()
}

fn max_step(samples: &[f32]) -> f32 {
    samples
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).abs())
        .fold(0., f32::max)
}

fn rms(samples: &[f32]) -> f64 {
    (samples.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
}

/// Frequency from the rate of upward zero crossings.
fn frequency(samples: &[f32], rate: u32) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|pair| pair[0] < 0. && pair[1] >= 0.)
        .count();
    crossings as f64 * f64::from(rate) / samples.len() as f64
}

#[test]
fn normal_speed_is_bit_exact_in_any_chunking() {
    let input = speech_like(2, 48_000, 20_000);
    for chunk in [1, 7, 960, 5760, 20_000] {
        let mut tempo = Tempo::new(2, 48_000);
        let output = run(&mut tempo, &input, 2, chunk, 333);
        assert_eq!(output.len(), input.len(), "chunk {chunk}");
        assert!(
            output
                .iter()
                .zip(&input)
                .all(|(a, b)| a.to_bits() == b.to_bits()),
            "chunk {chunk}"
        );
    }
}

#[test]
fn stretches_sines_keeping_length_pitch_level_and_continuity() {
    for rate in [48_000, 8_000] {
        let hop = rate as usize / 100;
        let frames = 3 * rate as usize;
        for channels in [1, 2] {
            let input = sine(channels, rate, 440., frames);
            for speed in SPEEDS {
                let label = format!("{rate} Hz, {channels} ch, speed {speed}");
                let output = stretch(channels, rate, speed, &input);
                assert_eq!(output.len() % channels, 0, "{label}");
                let length = (output.len() / channels) as f64;
                let expected = frames as f64 / speed;
                assert!(
                    (length - expected).abs() <= 3. * hop as f64,
                    "{label}: {length} frames, expected {expected}"
                );
                for index in 0..channels {
                    let source = channel(&input, channels, index);
                    let result = channel(&output, channels, index);
                    // Skip the flushed end: the input stops abruptly, then silence.
                    let body = &result[..result.len() - 4 * hop];
                    let pitch = frequency(body, rate);
                    assert!((pitch - 440.).abs() < 440. * 0.01, "{label}: {pitch} Hz");
                    let level = rms(body) / rms(&source);
                    assert!((level - 1.).abs() < 0.05, "{label}: level {level}");
                    let (step, limit) = (max_step(body), max_step(&source));
                    assert!(step <= 1.2 * limit, "{label}: step {step} vs {limit}");
                }
            }
        }
    }
}

#[test]
fn output_tracks_source_position() {
    // A ramp makes each output sample name its source frame; it may lag or
    // lead by up to a window (search radius plus a hop of overlap).
    let (rate, hop, radius) = (48_000, 480, 360);
    let frames = 3 * rate as usize;
    let input: Vec<f32> = (0..frames).map(|frame| frame as f32).collect();
    for speed in SPEEDS {
        let output = stretch(1, rate, speed, &input);
        let last = frames - radius - 2 * hop;
        for (index, &value) in output.iter().enumerate() {
            let source = index as f64 * speed;
            if source >= last as f64 {
                break;
            }
            let error = (f64::from(value) - source).abs();
            assert!(
                error <= (2 * hop) as f64,
                "speed {speed}: output {index} plays {value}, expected about {source}"
            );
        }
    }
}

#[test]
fn chunking_does_not_change_the_output() {
    let input = speech_like(2, 48_000, 2 * 48_000);
    for speed in [0.75, 2.0] {
        let whole = stretch(2, 48_000, speed, &input);
        for (chunk, pull) in [(1, 37), (7, 1), (960, 4_800), (5760, 19_200)] {
            let mut tempo = Tempo::new(2, 48_000);
            tempo.reset(speed);
            let output = run(&mut tempo, &input, 2, chunk, pull);
            assert!(output == whole, "speed {speed}, chunk {chunk}, pull {pull}");
        }
    }
}

#[test]
fn reset_starts_over() {
    let input = speech_like(2, 48_000, 48_000);
    let fresh = stretch(2, 48_000, 0.75, &input);
    let mut tempo = Tempo::new(2, 48_000);
    tempo.reset(1.5);
    tempo.push(&input[..30_000]);
    tempo.pull(&mut Vec::new(), 1_000);
    tempo.reset(0.75);
    assert_eq!(tempo.buffered(), 0);
    assert!(run(&mut tempo, &input, 2, 5760, 4_800) == fresh);
}

#[test]
fn short_inputs_flush_to_their_stretched_length() {
    for speed in SPEEDS {
        for frames in [0, 1, 100, 479, 480, 1_000, 1_700] {
            let input = sine(2, 48_000, 440., frames);
            let output = stretch(2, 48_000, speed, &input);
            let expected = (frames as f64 / speed).round() as usize;
            assert_eq!(output.len(), 2 * expected, "speed {speed}, {frames} frames");
        }
    }
    let mut tempo = Tempo::new(1, 8_000);
    tempo.reset(2.0);
    tempo.finish();
    tempo.push(&[1.; 100]);
    assert_eq!(tempo.pull(&mut Vec::new(), 100), 0);
}

#[test]
fn silence_stays_silent() {
    let input = vec![0.; 2 * 48_000];
    for speed in SPEEDS {
        let output = stretch(2, 48_000, speed, &input);
        assert!(output.iter().all(|&sample| sample == 0.), "speed {speed}");
        assert_eq!(output.len(), 2 * (48_000. / speed).round() as usize);
    }
}

#[test]
fn buffers_stay_bounded_over_a_long_stream() {
    // Ten minutes at 8 kHz, fed as playback does: 5760-frame chunks while
    // fewer than two are buffered, pulling 100 ms at a time.
    let (rate, chunk) = (8_000, 5760);
    let piece = speech_like(1, rate, chunk);
    let mut tempo = Tempo::new(1, rate);
    tempo.reset(2.0);
    let (mut pushed, mut pulled) = (0, 0);
    let mut output = Vec::new();
    while pushed < 600 * rate as usize {
        while tempo.buffered() < 2 * chunk {
            tempo.push(&piece);
            pushed += chunk;
        }
        output.clear();
        pulled += tempo.pull(&mut output, 800);
        let bound = 4 * chunk;
        assert!(
            tempo.input.capacity() <= bound,
            "{}",
            tempo.input.capacity()
        );
        assert!(tempo.mono.capacity() <= bound, "{}", tempo.mono.capacity());
        assert!(tempo.ready.capacity() <= tempo.hop);
    }
    let expected = pushed as f64 / 2.;
    assert!((pulled as f64 - expected).abs() <= 3. * chunk as f64);
}

#[test]
fn stretches_faster_than_real_time() {
    let input = speech_like(2, 48_000, 10 * 48_000);
    let started = std::time::Instant::now();
    let output = stretch(2, 48_000, 2.0, &input);
    let elapsed = started.elapsed();
    eprintln!("10 s of 48 kHz stereo at 2.0 in {elapsed:?}");
    assert_eq!(output.len(), input.len() / 2);
    assert!(elapsed.as_secs_f64() < 10.);
}
