use super::*;
use ogg::{
    reading::PacketReader,
    writing::{PacketWriteEndInfo as End, PacketWriter},
};

fn tone(samples: u32) -> Vec<f32> {
    (0..samples)
        .map(|n| (std::f32::consts::TAU * 440. * n as f32 / RATE as f32).sin() * 0.5)
        .collect()
}

fn encode(samples: &[f32]) -> (Vec<u8>, u64) {
    let mut encoder = Encoder::new().unwrap();
    // Uneven pushes, as capture delivers them.
    for chunk in samples.chunks(777) {
        encoder.push(chunk).unwrap();
    }
    encoder.finish().unwrap()
}

fn packets(bytes: &[u8]) -> Vec<ogg::Packet> {
    let mut reader = PacketReader::new(Cursor::new(bytes));
    std::iter::from_fn(|| reader.read_packet().unwrap()).collect()
}

/// Writes the stream again with `edit` applied to the OpusHead, valid CRCs included.
fn rewrite(bytes: &[u8], edit: impl Fn(&mut Vec<u8>)) -> Vec<u8> {
    rewrite_shifted(bytes, edit, 0)
}

/// `rewrite`, also adding `shift` to every audio granule, as a stream cut from a
/// longer one has.
fn rewrite_shifted(bytes: &[u8], edit: impl Fn(&mut Vec<u8>), shift: u64) -> Vec<u8> {
    let mut writer = PacketWriter::new(Vec::new());
    for (index, mut packet) in packets(bytes).into_iter().enumerate() {
        if index == 0 {
            edit(&mut packet.data);
        }
        let info = if packet.last_in_stream() {
            End::EndStream
        } else if packet.last_in_page() {
            End::EndPage
        } else {
            End::NormalPacket
        };
        let (serial, granule) = (packet.stream_serial(), packet.absgp_page());
        let granule = if index > 1 { granule + shift } else { granule };
        writer
            .write_packet(packet.data, serial, info, granule)
            .unwrap();
    }
    writer.into_inner()
}

fn decode_all(source: &mut dyn PcmSource) -> Vec<f32> {
    let mut output = Vec::new();
    while source.read(&mut output).unwrap() > 0 {}
    output
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

#[test]
fn voice_notes_are_framed_as_ogg_opus() {
    let (bytes, samples) = encode(&tone(RATE * 3 / 2));
    assert_eq!(samples, u64::from(RATE) * 3 / 2);
    let priming = u64::try_from(opus_lookahead()).unwrap();
    let packets = packets(&bytes);
    let head = &packets[0].data;
    assert!(head.starts_with(b"OpusHead") && packets[0].first_in_stream());
    assert_eq!((head[8], head[9], head[18]), (1, 1, 0));
    assert_eq!(u64::from(u16::from_le_bytes([head[10], head[11]])), priming);
    assert_eq!(u32::from_le_bytes(head[12..16].try_into().unwrap()), RATE);
    assert!(packets[1].data.starts_with(b"OpusTags") && packets[1].last_in_page());
    let audio = &packets[2..];
    assert_eq!(
        audio.len() as u64,
        (samples + priming).div_ceil(FRAME as u64)
    );
    let mut previous = 0;
    for (index, packet) in audio.iter().enumerate() {
        let last = index + 1 == audio.len();
        assert_eq!(packet.last_in_stream(), last);
        // A page every 50 packets, so the granule advances by whole pages.
        assert_eq!(packet.last_in_page(), last || (index + 1) % 50 == 0);
        if packet.last_in_page() {
            assert!(packet.absgp_page() > previous);
            previous = packet.absgp_page();
            if !last {
                assert_eq!(previous, (index as u64 + 1) * FRAME as u64);
            }
        }
    }
    assert_eq!(previous, samples + priming);
}

fn opus_lookahead() -> i32 {
    opus::Encoder::new(RATE, opus::Channels::Mono, opus::Application::Voip)
        .unwrap()
        .get_lookahead()
        .unwrap()
}

fn sweep(samples: u32) -> Vec<f32> {
    (0..samples)
        .map(|n| {
            let t = n as f32 / RATE as f32;
            (std::f32::consts::TAU * (200. * t + 400. * t * t)).sin() * 0.5
        })
        .collect()
}

/// The offset in -50..=50 at which `output` best matches `input`, over `range`.
fn best_lag(output: &[f32], input: &[f32], range: std::ops::Range<usize>) -> isize {
    let difference = |lag: isize| {
        let pairs = range
            .clone()
            .map(|i| output[i] - input[(i as isize + lag) as usize]);
        rms(&pairs.collect::<Vec<_>>())
    };
    (-50..=50)
        .min_by(|a, b| difference(*a).total_cmp(&difference(*b)))
        .unwrap()
}

#[test]
fn encoded_notes_decode_to_their_exact_length_level_and_timing() {
    for count in [1_000, RATE, RATE + 123] {
        // A sweep matches itself only at the right offset.
        let input = sweep(count);
        let (bytes, _) = encode(&input);
        let mut source = open(bytes.into()).unwrap();
        assert_eq!((source.rate(), source.channels()), (RATE, 1));
        assert_eq!(source.frames(), u64::from(count));
        let output = decode_all(source.as_mut());
        assert_eq!(output.len(), count as usize);
        // Lossy, but the level survives once the codec has settled, and the
        // pre-skip removes exactly the encoder's delay.
        let settled = 480..count as usize - 50;
        let ratio = rms(&output[settled.clone()]) / rms(&input[settled.clone()]);
        assert!((0.8..1.2).contains(&ratio), "level ratio {ratio}");
        if count >= RATE {
            // Past the start-up transient. The codec itself shifts phase by a
            // sample or two; mishandling the pre-skip would shift by 312.
            let lag = best_lag(&output, &input, 4_800..settled.end);
            assert!(lag.abs() <= 3, "{count} samples shifted by {lag}");
        }
    }
}

#[test]
fn stereo_streams_decode_interleaved() {
    let (bytes, samples) = encode(&tone(RATE / 2));
    // Mono packets decode to identical left and right channels.
    let mut source = open(rewrite(&bytes, |head| head[9] = 2).into()).unwrap();
    assert_eq!((source.channels(), source.frames()), (2, samples));
    let output = decode_all(source.as_mut());
    assert_eq!(output.len() as u64, samples * 2);
    assert!(
        output
            .as_chunks::<2>()
            .0
            .iter()
            .all(|[left, right]| left == right)
    );
    source.seek(samples - 100).unwrap();
    assert_eq!(decode_all(source.as_mut()).len(), 200);
}

#[test]
fn streams_cut_from_longer_ones_keep_their_end_trim() {
    let (bytes, samples) = encode(&tone(RATE * 2));
    let shifted = rewrite_shifted(&bytes, |_| {}, 10 * u64::from(RATE));
    let mut source = open(shifted.into()).unwrap();
    assert_eq!(source.frames(), samples);
    assert_eq!(decode_all(source.as_mut()).len() as u64, samples);
}

#[test]
fn other_logical_streams_are_refused_before_parsing() {
    let (bytes, _) = encode(&tone(RATE / 2));
    // An empty page that begins another stream, as many as a file could hold.
    let foreign = |serial: u32| {
        let mut page = b"OggS\0\x02".to_vec();
        page.extend([0; 8]);
        page.extend(serial.to_le_bytes());
        page.extend([0; 9]);
        page
    };
    let refused = |bytes: Vec<u8>| matches!(open(bytes.into()), Err(PlaybackError::Codec));
    let mut flood = bytes.clone();
    (1..1_000).for_each(|serial| flood.extend(foreign(serial)));
    assert!(refused(flood));
    assert!(refused([foreign(7), bytes.clone()].concat()));
    // Bytes between pages are not skipped over.
    assert!(refused([bytes.clone(), b"junk".to_vec()].concat()));
}
#[test]
fn recording_limits_are_enforced() {
    assert!(matches!(
        Encoder::new().unwrap().finish(),
        Err(RecordError::Empty)
    ));
    let mut encoder = Encoder::new().unwrap();
    encoder.samples = u64::from(MAX_SECONDS) * u64::from(RATE) - 10;
    assert!(encoder.push(&[0.; 10]).is_ok());
    assert!(matches!(encoder.push(&[0.]), Err(RecordError::Limit)));
    // The refused samples were not taken.
    assert_eq!(encoder.samples(), u64::from(MAX_SECONDS) * u64::from(RATE));
}

#[test]
fn output_gain_is_applied() {
    let (bytes, _) = encode(&tone(RATE));
    let plain = decode_all(open(bytes.clone().into()).unwrap().as_mut());
    // +6.02 dB in Q7.8 doubles the level.
    let louder = rewrite(&bytes, |head| {
        head[16..18].copy_from_slice(&1541i16.to_le_bytes())
    });
    let doubled = decode_all(open(louder.into()).unwrap().as_mut());
    let ratio = rms(&doubled) / rms(&plain);
    assert!((ratio - 2.).abs() < 0.01, "gain ratio {ratio}");
}

/// Decodes `packets` from `first` with a fresh decoder, as after a reset.
fn decode_from(audio: &[ogg::Packet], first: usize) -> Vec<f32> {
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
    let mut output = Vec::new();
    let mut buffer = vec![0f32; MAX_PACKET_FRAMES];
    for packet in &audio[first..] {
        let frames = decoder
            .decode_float(&packet.data, &mut buffer, false)
            .unwrap();
        output.extend_from_slice(&buffer[..frames]);
    }
    output
}

/// Seeking resets the decoder at least 80 ms before the target and starts
/// output exactly on it. (How quickly libopus converges after a reset is
/// its own behaviour; the result must equal a fresh decoder from there.)
#[test]
fn seeking_restarts_decoding_before_the_target_and_lands_on_it() {
    let (bytes, samples) = encode(&tone(RATE * 2));
    let audio = &packets(&bytes)[2..];
    let pre_skip = u64::try_from(opus_lookahead()).unwrap();
    let end = (pre_skip + samples) as usize;
    let mut source = open(bytes.into()).unwrap();
    for target in [24_000u64, 5_000, 70_001, 0, 3_000, 95_999, 96_000, u64::MAX] {
        source.seek(target).unwrap();
        let rest = decode_all(source.as_mut());
        let at = (pre_skip + target.min(samples)) as usize;
        let first = at.saturating_sub(PRE_ROLL as usize) / FRAME;
        let expected = &decode_from(audio, first)[at - first * FRAME..end - first * FRAME];
        assert_eq!(rest, expected, "after seeking to {target}");
    }
}

#[test]
fn malformed_ogg_is_refused_without_panicking() {
    let (bytes, _) = encode(&tone(RATE));
    let refused = |bytes: Vec<u8>| matches!(open(bytes.into()), Err(PlaybackError::Codec));
    assert!(refused(Vec::new()));
    assert!(refused(b"OggS".to_vec()));
    assert!(refused(b"ID3\x04 not audio".to_vec()));
    for edit in [
        (|head: &mut Vec<u8>| head[9] = 0) as fn(&mut Vec<u8>),
        |head| head[9] = 3,
        |head| head[8] = 0x10,
        |head| head[18] = 1,
        |head| head.truncate(18),
        |head| head[..8].copy_from_slice(b"OpusHeaX"),
    ] {
        assert!(refused(rewrite(&bytes, edit)));
    }
    // A damaged audio page fails its checksum.
    let mut damaged = bytes.clone();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 0x55;
    assert!(refused(damaged));
    // Cut anywhere: refused or shorter, never a panic or a longer stream.
    for cut in (0..bytes.len()).step_by(97) {
        if let Ok(mut source) = open(bytes[..cut].to_vec().into()) {
            assert!(source.frames() <= u64::from(RATE));
            decode_all(source.as_mut());
        }
    }
}

fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
    let align = channels * bits / 8;
    let mut bytes = b"RIFF\0\0\0\0WAVE".to_vec();
    // An odd-sized chunk before fmt, padded, which readers must skip.
    bytes.extend(b"LIST\x03\0\0\0abc\0");
    bytes.extend(b"fmt \x10\0\0\0");
    bytes.extend(tag.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * u32::from(align)).to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((data.len() as u32).to_le_bytes());
    bytes.extend(data);
    let size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    bytes
}

#[test]
fn wav_samples_decode_in_every_supported_encoding() {
    let cases: [(u16, u16, Vec<u8>, [f32; 2]); 5] = [
        (1, 8, vec![0x80, 0xFF], [0., 127. / 128.]),
        (
            1,
            16,
            [i16::MIN, 16_384].map(i16::to_le_bytes).concat(),
            [-1., 0.5],
        ),
        (1, 24, vec![0, 0, 0x80, 0, 0, 0x40], [-1., 0.5]),
        (
            1,
            32,
            [i32::MIN, 1 << 30].map(i32::to_le_bytes).concat(),
            [-1., 0.5],
        ),
        (
            3,
            32,
            [f32::NAN, 2.].map(f32::to_le_bytes).concat(),
            [0., 1.],
        ),
    ];
    for (tag, bits, data, expected) in cases {
        let mut source = open(wav(tag, 1, 8_000, bits, &data).into()).unwrap();
        assert_eq!(
            (source.rate(), source.channels(), source.frames()),
            (8_000, 1, 2)
        );
        assert_eq!(decode_all(source.as_mut()), expected, "{tag}/{bits}");
    }
    // WAVE_FORMAT_EXTENSIBLE carries the tag in its subformat.
    let mut extensible = wav(0xFFFE, 2, 48_000, 16, &[0; 8]);
    let fmt = extensible.windows(4).position(|w| w == b"fmt ").unwrap();
    let mut body = extensible[fmt + 8..fmt + 24].to_vec();
    body.extend(22u16.to_le_bytes());
    body.extend(16u16.to_le_bytes());
    body.extend(3u32.to_le_bytes());
    body.extend(1u16.to_le_bytes());
    body.extend([0; 14]);
    extensible.splice(
        fmt + 4..fmt + 24,
        [40u32.to_le_bytes().to_vec(), body].concat(),
    );
    let mut source = open(extensible.into()).unwrap();
    assert_eq!((source.channels(), source.frames()), (2, 2));
    assert_eq!(decode_all(source.as_mut()).len(), 4);
}

#[test]
fn the_demo_wav_plays_and_seeks() {
    let mut source = open(crate::fixtures::audio_bytes().into()).unwrap();
    assert_eq!(
        (source.rate(), source.channels(), source.frames()),
        (8_000, 1, 32_000)
    );
    assert_eq!(decode_all(source.as_mut()).len(), 32_000);
    source.seek(31_000).unwrap();
    assert_eq!(decode_all(source.as_mut()).len(), 1_000);
}

#[test]
fn malformed_wav_is_refused() {
    let good = wav(1, 1, 8_000, 16, &[0; 4]);
    let refused = |bytes: Vec<u8>| matches!(open(bytes.into()), Err(PlaybackError::Codec));
    let edited = |at: usize, value: &[u8]| {
        let mut bytes = good.clone();
        bytes[at..at + value.len()].copy_from_slice(value);
        bytes
    };
    let fmt = good.windows(4).position(|w| w == b"fmt ").unwrap() + 8;
    let data = good.windows(4).position(|w| w == b"data").unwrap();
    assert!(refused(good[..11].to_vec()));
    assert!(refused(edited(8, b"AVI ")));
    // A chunk before the data running past the end of the file.
    assert!(refused(edited(16, &100u32.to_le_bytes())));
    // A data size past the end, as writers that stop early leave it: the
    // samples present play.
    for bytes in [
        edited(data + 4, &u32::MAX.to_le_bytes()),
        good[..good.len() - 1].to_vec(),
    ] {
        let frames = (bytes.len() - data - 8) as u64 / 2;
        assert_eq!(open(bytes.into()).unwrap().frames(), frames);
    }
    // Unsupported encodings, layouts and rates.
    assert!(refused(edited(fmt, &2u16.to_le_bytes())));
    assert!(refused(edited(fmt + 2, &0u16.to_le_bytes())));
    assert!(refused(edited(fmt + 2, &9u16.to_le_bytes())));
    assert!(refused(edited(fmt + 4, &4_000u32.to_le_bytes())));
    assert!(refused(edited(fmt + 12, &4u16.to_le_bytes())));
    assert!(refused(edited(fmt + 14, &12u16.to_le_bytes())));
    // No data chunk, or an empty one.
    assert!(refused(good[..data].to_vec()));
    assert!(refused(wav(1, 1, 8_000, 16, &[])));
}
