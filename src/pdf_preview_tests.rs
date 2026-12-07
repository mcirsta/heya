use super::*;

#[cfg(any(target_os = "macos", windows))]
#[test]
#[ignore = "subprocess fixture, invoked only by synthetic PDF tests"]
fn native_pdf_child() {
    if let Ok(job) = std::env::var("HEYA_TEST_PDF_WORKER") {
        // Never filter by value: a page number can equal any marker.
        let args = job.split(' ').skip(1).collect::<Vec<_>>();
        #[cfg(target_os = "macos")]
        crate::macos::pdf_worker(&args);
        #[cfg(windows)]
        crate::windows_native::pdf_worker(&args);
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
#[tokio::test]
async fn platforms_without_an_isolated_renderer_never_parse_pdfs() {
    let pdf = include_bytes!("../tests/fixtures/preview-portrait.pdf").to_vec();
    assert_eq!(render(pdf).await, Err(Error::Unavailable));
}

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture, invoked only by the integrity-level regression"]
fn low_integrity_child() {
    if let Some(target) = std::env::var_os("HEYA_TEST_LOW_INTEGRITY") {
        crate::windows_native::lower_integrity().unwrap();
        let blocked = std::fs::write(target, b"synthetic").is_err();
        std::process::exit(if blocked { 0 } else { 3 });
    }
}

/// The helper drops to Low integrity before reading a PDF. Afterwards it must
/// be unable to write a file in the user's medium-integrity temp directory.
#[cfg(windows)]
#[test]
fn the_windows_pdf_helper_cannot_write_user_files_after_dropping_integrity() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("low-integrity-probe");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "pdf_preview::tests::low_integrity_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HEYA_TEST_LOW_INTEGRITY", &target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{status:?}");
    assert!(!target.exists());
}

#[cfg(windows)]
#[test]
#[ignore = "subprocess fixture, invoked only by the AppContainer regression"]
fn contained_child() {
    if let (Some(file), Ok(port)) = (
        std::env::var_os("HEYA_TEST_CONTAINED_FILE"),
        std::env::var("HEYA_TEST_CONTAINED_PORT"),
    ) {
        let read = std::fs::read(file).is_err();
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], port.parse().unwrap()));
        let connect =
            std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_err();
        eprint!("read blocked {read}, connect blocked {connect}");
        std::process::exit(0);
    }
}

/// The helper runs in an AppContainer without capabilities: it cannot read a
/// file in the user's temp directory or reach a local listener.
#[cfg(windows)]
#[tokio::test]
async fn the_windows_pdf_helper_cannot_read_user_files_or_reach_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("container-probe");
    std::fs::write(&file, b"synthetic").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "pdf_preview::tests::contained_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HEYA_TEST_CONTAINED_FILE", &file)
        .env(
            "HEYA_TEST_CONTAINED_PORT",
            listener.local_addr().unwrap().port().to_string(),
        );
    let report = run(child, Vec::new(), Duration::from_secs(30), 256)
        .await
        .expect("the contained child must start and report");
    assert_eq!(
        String::from_utf8_lossy(&report),
        "read blocked true, connect blocked true"
    );
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err());
}

#[cfg(target_os = "macos")]
fn confined_fixture(mode: &str) -> Command {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args([
            "--exact",
            "pdf_preview::tests::confined_child",
            "--ignored",
            "--nocapture",
        ])
        .env("HEYA_TEST_CONFINED", mode);
    child
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "subprocess fixture, invoked only by the macOS sandbox regressions"]
fn confined_child() {
    let Ok(mode) = std::env::var("HEYA_TEST_CONFINED") else {
        return;
    };
    if mode == "memory" {
        // Touched pages, so they count towards the footprint.
        let mut held = Vec::new();
        loop {
            held.push(vec![1u8; 16 * 1024 * 1024]);
            std::hint::black_box(&held);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let probe = || {
        let dir = std::path::PathBuf::from(std::env::var_os("HEYA_TEST_CONFINED_DIR").unwrap());
        let port = std::env::var("HEYA_TEST_CONFINED_PORT").unwrap();
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], port.parse().unwrap()));
        let spawned = std::process::Command::new("/usr/bin/true").status();
        [
            std::fs::read(dir.join("probe")).is_ok(),
            std::fs::read_dir(&dir).is_ok(),
            std::fs::write(dir.join("written"), b"").is_ok(),
            std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_ok(),
            spawned.is_ok_and(|status| status.success()),
            std::fs::read(std::env::current_exe().unwrap_or_default()).is_ok(),
        ]
    };
    let before = (mode == "probe").then(probe);
    assert!(crate::macos::confine_pdf_worker());
    if mode == "cpu" {
        loop {
            std::hint::spin_loop();
        }
    }
    let after = probe();
    let system = std::fs::read_dir("/System/Library/Fonts").is_ok();
    eprint!("before {before:?}, after {after:?}, system fonts {system}");
    std::process::exit(0);
}

/// The helper's sandbox blocks what the same process could do just before it:
/// reading, listing and writing user files, connecting, starting a program and
/// reading its own executable. System fonts stay readable.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_macos_pdf_helper_cannot_reach_user_files_the_network_or_processes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("probe"), b"synthetic").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut child = confined_fixture("probe");
    child.env("HEYA_TEST_CONFINED_DIR", dir.path()).env(
        "HEYA_TEST_CONFINED_PORT",
        listener.local_addr().unwrap().port().to_string(),
    );
    let report = run(child, Vec::new(), Duration::from_secs(30), 512)
        .await
        .expect("the confined child must start and report");
    assert_eq!(
        String::from_utf8_lossy(&report),
        format!(
            "before {:?}, after {:?}, system fonts true",
            Some([true; 6]),
            [false; 6]
        )
    );
}

/// A runaway helper is stopped by the 5 s CPU limit, and a growing one by the
/// parent's memory check, both well before the timeout.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_helper_limits_stop_runaway_cpu_and_memory() {
    let timeout = Duration::from_secs(60);
    let started = std::time::Instant::now();
    assert_eq!(
        run(confined_fixture("cpu"), Vec::new(), timeout, MAX_BYTES).await,
        Err(Error::Failed)
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(40),
        "CPU limit should stop the loop after about 5 s: {elapsed:?}"
    );

    let started = std::time::Instant::now();
    assert_eq!(
        run(confined_fixture("memory"), Vec::new(), timeout, MAX_BYTES).await,
        Err(Error::Failed)
    );
    assert!(started.elapsed() < Duration::from_secs(40));
}

/// ImageIO decodes JPEGs, as in scanned documents, and needs more than plain
/// drawing does: it once crashed in the sandbox without a cached main bundle.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_confined_macos_helper_renders_jpeg_images() {
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&image::RgbImage::from_pixel(
            64,
            64,
            image::Rgb([20, 60, 220]),
        ))
        .unwrap();
    let draw = b"q 300 0 0 300 0 0 cm /I Do Q";
    let stream = |entries: &str, data: &[u8]| {
        let mut object = format!("<< {entries} /Length {} >>\nstream\n", data.len()).into_bytes();
        object.extend_from_slice(data);
        object.extend_from_slice(b"\nendstream");
        object
    };
    let objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R \
          /Resources << /XObject << /I 5 0 R >> >> >>"
            .to_vec(),
        stream("", draw),
        stream(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /BitsPerComponent 8 \
             /ColorSpace /DeviceRGB /Filter /DCTDecode",
            &jpeg,
        ),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut table = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (index, object) in objects.iter().enumerate() {
        table.push_str(&format!("{:010} 00000 n \n", pdf.len()));
        pdf.extend_from_slice(format!("{} 0 obj\n", index + 1).as_bytes());
        pdf.extend_from_slice(object);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    let start = pdf.len();
    pdf.extend_from_slice(table.as_bytes());
    pdf.extend_from_slice(
        format!(
            "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    let png = view(pdf.into(), 1, 600).await.unwrap();
    let page = image::load_from_memory(&png).unwrap().to_rgb8();
    assert_eq!(page.dimensions(), (600, 600));
    let pixel = page.get_pixel(300, 300).0;
    assert!(
        pixel[2] > 150 && pixel[0] < 100,
        "the JPEG must be drawn: {pixel:?}"
    );
}

/// Each helper runs alone in a Job Object: it cannot start another process,
/// and a runaway helper is stopped by the 5 s CPU limit, not only the timeout.
#[cfg(windows)]
#[tokio::test]
async fn windows_helper_jobs_block_child_processes_and_runaway_cpu() {
    // cmd waits for its stdin line (sent after confinement), then tries ping.
    let mut spawner = Command::new("cmd");
    spawner.args(["/d", "/c", "set /p ready= & ping -n 30 127.0.0.1"]);
    let started = std::time::Instant::now();
    assert_eq!(
        run(
            spawner,
            b"go\r\n".to_vec(),
            Duration::from_secs(20),
            MAX_BYTES
        )
        .await,
        Err(Error::Failed)
    );
    assert!(started.elapsed() < Duration::from_secs(10));

    let mut busy = Command::new("cmd");
    busy.args(["/d", "/c", "set /p ready= & for /l %i in (0,0,1) do @rem"]);
    let started = std::time::Instant::now();
    assert_eq!(
        run(busy, b"go\r\n".to_vec(), Duration::from_secs(30), MAX_BYTES).await,
        Err(Error::Failed)
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_secs(4) && elapsed < Duration::from_secs(20),
        "CPU limit should stop the loop after about 5 s: {elapsed:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[tokio::test]
async fn actual_pdf_renders_first_page_at_card_resolution_without_plaintext_files() {
    for (name, pdf) in [
        (
            "portrait",
            include_bytes!("../tests/fixtures/preview-portrait.pdf").as_slice(),
        ),
        (
            "landscape",
            include_bytes!("../tests/fixtures/preview-landscape.pdf").as_slice(),
        ),
        (
            "rotated",
            include_bytes!("../tests/fixtures/preview-rotated.pdf").as_slice(),
        ),
    ] {
        let started = std::time::Instant::now();
        let png = render(pdf.to_vec())
            .await
            .expect("the platform PDF renderer must be available");
        let pixels = crate::document_previews::decode(&png).unwrap();
        assert_eq!((pixels.width, pixels.height), (WIDTH, HEIGHT), "{name}");
        assert!(crate::document_previews::sharp_enough(&png));
        assert!(
            pixels
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] < 40 && p[1] < 40 && p[2] < 40),
            "text must be rendered"
        );
        if name != "rotated" {
            assert!(
                !pixels
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .any(|p| p[0] > 200 && p[1] < 30 && p[2] < 30),
                "lower page/second page must not be rasterized into the strip"
            );
        }
        if name == "portrait" {
            // The page's one-point alternating black/white rules are one pixel
            // at the target width. A stretched 51px thumbnail cannot pass this.
            let row = &pixels.rgba[(230 * WIDTH * 4) as usize..(231 * WIDTH * 4) as usize];
            let transitions = row
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0] < 128)
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|p| p[0] != p[1])
                .count();
            assert!(transitions > 400, "fine vector detail lost: {transitions}");
            verify_archive_and_presenter(&png).await;
        }
        eprintln!(
            "Synthetic PDF {name}: {}x{}, {} bytes, {} ms",
            pixels.width,
            pixels.height,
            png.len(),
            started.elapsed().as_millis()
        );
        if let Some(dir) = std::env::var_os("HEYA_PDF_TEST_OUTPUT") {
            std::fs::write(std::path::Path::new(&dir).join(format!("{name}.png")), png).unwrap();
        }
    }
    assert_eq!(render(b"not a PDF".to_vec()).await, Err(Error::Invalid));
    assert_eq!(
        render(vec![0; MAX_PDF_BYTES + 1]).await,
        Err(Error::Invalid)
    );
    assert!(
        render(b"%PDF-1.7 corrupt synthetic file".to_vec())
            .await
            .is_err()
    );
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
async fn verify_archive_and_presenter(png: &[u8]) {
    use crate::archive::{
        Batch,
        tests::{fixture, record},
    };
    use tokio::sync::watch;
    let (_temp, db) = fixture();
    let mut message = record("synthetic-rendered-document");
    message.content.document = Some(crate::message_content::Document {
        file_name: "Synthetic.pdf".into(),
        mime_type: "application/pdf".into(),
        size: None,
        pages: Some(2),
        has_thumbnail: true,
    });
    db.ingest(Batch {
        messages: vec![message],
        ..Default::default()
    })
    .await
    .unwrap();
    let id = db
        .blocking(|c| Ok(c.query_row("SELECT id FROM messages", [], |r| r.get::<_, i32>(0))?))
        .unwrap();
    let request = db
        .document_preview_request(vec![id])
        .await
        .unwrap()
        .unwrap();
    assert!(
        db.save_document_preview(&request, Some(png.to_vec()))
            .await
            .unwrap()
    );
    let (_archives, archives) = watch::channel(Some(db));
    let (demand, requests) = watch::channel(vec![id]);
    let (updates, mut images) = watch::channel(crate::message_thumbnails::Snapshot::default());
    let worker = tokio::spawn(crate::message_thumbnails::present(
        archives, requests, updates,
    ));
    tokio::time::timeout(Duration::from_secs(5), images.changed())
        .await
        .unwrap()
        .unwrap();
    let expected = crate::document_previews::decode(png).unwrap();
    assert_eq!(
        images.borrow()[&id].rgba,
        expected.rgba,
        "encrypted cache/presentation must retain rendered detail"
    );
    drop(demand);
    worker.await.unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn renderer_timeout_output_limits_and_cancellation_reap_the_process() {
    // Controlled helpers exercise the same process/pipe lifecycle as Poppler.
    let mut stalled = Command::new("/usr/bin/sleep");
    stalled.arg("30");
    let started = std::time::Instant::now();
    assert_eq!(
        run(stalled, Vec::new(), Duration::from_millis(80), MAX_BYTES).await,
        Err(Error::Timeout)
    );
    assert!(started.elapsed() < Duration::from_secs(2));

    let mut flood = Command::new("/usr/bin/head");
    flood.args(["-c", "2097152", "/dev/zero"]);
    assert_eq!(
        run(flood, Vec::new(), TIMEOUT, MAX_BYTES).await,
        Err(Error::Failed)
    );

    let temp = tempfile::tempdir().unwrap();
    let pidfile = temp.path().join("pid");
    let mut sleeper = Command::new("/usr/bin/python3");
    sleeper
        .args([
            "-c",
            "import os,sys,time; open(sys.argv[1],'w').write(str(os.getpid())); time.sleep(30)",
        ])
        .arg(&pidfile);
    let job = tokio::spawn(run(sleeper, Vec::new(), TIMEOUT, MAX_BYTES));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !pidfile.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let pid = std::fs::read_to_string(pidfile).unwrap();
    job.abort();
    assert!(job.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), async {
        while std::path::Path::new(&format!("/proc/{pid}")).exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("cancelled renderer must not linger or remain a zombie");
}

#[cfg(not(any(target_os = "macos", windows)))]
#[test]
fn page_count_reads_only_a_positive_pages_line() {
    let mut info = b"Title:           Synthetic \xff\xfe metadata\n".to_vec();
    info.extend_from_slice(b"Pages:           12\nPage size:       612 x 792 pts\n");
    assert_eq!(page_count(&info), Some(12));
    assert_eq!(page_count(b"Pages:           0\n"), None);
    assert_eq!(page_count(b"Title: Pages: 4\n"), None);
    assert_eq!(page_count(b""), None);
}
