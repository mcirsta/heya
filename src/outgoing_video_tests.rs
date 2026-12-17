use super::*;

fn mp4_box(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = (body.len() as u32 + 8).to_be_bytes().to_vec();
    out.extend(name);
    out.extend(body);
    out
}
fn track(kind: &[u8; 4], codec: &[u8; 4], size: (u32, u32), turned: bool) -> Vec<u8> {
    let mut header = vec![0; 84];
    let one = 0x0001_0000u32.to_be_bytes();
    header[if turned { 44 } else { 40 }..][..4].copy_from_slice(&one);
    header[76..80].copy_from_slice(&(size.0 << 16).to_be_bytes());
    header[80..84].copy_from_slice(&(size.1 << 16).to_be_bytes());
    let mut handler = vec![0; 24];
    handler[8..12].copy_from_slice(kind);
    let mut samples = vec![0, 0, 0, 0, 0, 0, 0, 1];
    samples.extend(mp4_box(codec, &[0; 70]));
    let table = mp4_box(b"stbl", &mp4_box(b"stsd", &samples));
    let media = [mp4_box(b"hdlr", &handler), mp4_box(b"minf", &table)].concat();
    mp4_box(
        b"trak",
        &[mp4_box(b"tkhd", &header), mp4_box(b"mdia", &media)].concat(),
    )
}
/// Structurally valid boxes without any decodable picture.
pub(crate) fn file(brand: &[u8; 4], milliseconds: u32, tracks: &[Vec<u8>]) -> Vec<u8> {
    let mut header = vec![0; 100];
    header[12..16].copy_from_slice(&1000u32.to_be_bytes());
    header[16..20].copy_from_slice(&milliseconds.to_be_bytes());
    let movie = [mp4_box(b"mvhd", &header), tracks.concat()].concat();
    [
        mp4_box(b"ftyp", &[brand.as_slice(), &[0; 4]].concat()),
        mp4_box(b"mdat", b"synthetic"),
        mp4_box(b"moov", &movie),
    ]
    .concat()
}

#[test]
fn h264_mp4_reports_duration_and_displayed_size() {
    let sound = || track(b"soun", b"mp4a", (0, 0), false);
    let picture = |turned| track(b"vide", b"avc1", (1920, 1080), turned);
    let info = |width, height, seconds| {
        Some(Info {
            seconds,
            width,
            height,
        })
    };
    assert_eq!(
        inspect(&file(b"isom", 12_600, &[sound(), picture(false)])),
        info(1920, 1080, 13)
    );
    assert_eq!(
        inspect(&file(b"mp42", 200, &[picture(true)])),
        info(1080, 1920, 1)
    );
}
#[test]
fn other_containers_codecs_and_damaged_files_are_not_videos() {
    let picture = |codec| track(b"vide", codec, (640, 360), false);
    assert_eq!(inspect(&file(b"qt  ", 5000, &[picture(b"avc1")])), None);
    assert_eq!(inspect(&file(b"isom", 5000, &[picture(b"hvc1")])), None);
    assert_eq!(inspect(&file(b"isom", 0, &[picture(b"avc1")])), None);
    assert_eq!(inspect(&file(b"isom", 5000, &[])), None);
    let opus = track(b"soun", b"Opus", (0, 0), false);
    assert_eq!(
        inspect(&file(b"isom", 5000, &[picture(b"avc1"), opus])),
        None
    );
    assert_eq!(inspect(b"not a video"), None);
    let whole = file(b"isom", 5000, &[picture(b"avc1")]);
    for length in 0..whole.len() {
        assert_eq!(inspect(&whole[..length]), None, "truncated at {length}");
    }
    // Oversized and 64-bit sizes must not overflow or loop.
    for size in [u64::MAX, 0, 1, 15, 16] {
        let mut bad = vec![0, 0, 0, 1];
        bad.extend(b"ftyp");
        bad.extend(size.to_be_bytes());
        assert_eq!(inspect(&bad), None);
    }
}
