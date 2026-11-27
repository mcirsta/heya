//! Synthetic renderer/source timing, plus the real helper on synthetic PDFs.
use super::*;
use crate::{
    archive::{
        Batch,
        tests::{fixture, record},
    },
    downloads::Kind,
    protocol_downloads::tests::attachment,
};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

const DEMO: Target = Target {
    chat: 9,
    message: 77,
    demo: true,
};

struct Fake {
    pages: u32,
    delay: Mutex<Duration>,
    fail: Mutex<Option<u32>>,
    calls: Mutex<Vec<(u32, u32)>>,
    dropped: AtomicUsize,
}
impl Fake {
    fn new(pages: u32) -> Arc<Self> {
        Arc::new(Self {
            pages,
            delay: Mutex::new(Duration::ZERO),
            fail: Mutex::new(None),
            calls: Mutex::new(Vec::new()),
            dropped: AtomicUsize::new(0),
        })
    }
    fn calls(&self) -> Vec<(u32, u32)> {
        self.calls.lock().unwrap().clone()
    }
}
struct Unfinished<'a>(&'a AtomicUsize, bool);
impl Drop for Unfinished<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}
fn png(width: u32, height: u32) -> Vec<u8> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    image::codecs::png::PngEncoder::new(&mut out)
        .write_image(
            &vec![255; (width * height * 4) as usize],
            width,
            height,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    out
}
#[async_trait::async_trait]
impl Renderer for Fake {
    async fn pages(&self, _: Arc<[u8]>) -> Result<u32, pdf_preview::Error> {
        Ok(self.pages)
    }
    async fn page(
        &self,
        _: Arc<[u8]>,
        page: u32,
        edge: u32,
    ) -> Result<Vec<u8>, pdf_preview::Error> {
        self.calls.lock().unwrap().push((page, edge));
        let mut guard = Unfinished(&self.dropped, false);
        let delay = *self.delay.lock().unwrap();
        tokio::time::sleep(delay).await;
        guard.1 = true;
        if *self.fail.lock().unwrap() == Some(page) {
            return Err(pdf_preview::Error::Failed);
        }
        // The page number is the width, so tests can tell pages apart.
        Ok(png(page, 2))
    }
}

struct Viewer {
    wants: watch::Sender<Option<Want>>,
    status: watch::Receiver<Status>,
    task: tokio::task::JoinHandle<()>,
    _sources: watch::Sender<Sources>,
}
fn start(archive: Option<Archive>, sources: Sources, renderer: Arc<dyn Renderer>) -> Viewer {
    let (wants, wants_rx) = watch::channel(None);
    let (updates, status) = watch::channel(Status::default());
    let (source_tx, source_rx) = watch::channel(sources);
    let task = tokio::spawn(run(
        watch::channel(archive).1,
        source_rx,
        renderer,
        wants_rx,
        updates,
    ));
    Viewer {
        wants,
        status,
        task,
        _sources: source_tx,
    }
}
fn want(target: Target, page: u32, edge: u32, retry: u32) -> Option<Want> {
    Some(Want {
        target,
        page,
        edge,
        retry,
    })
}
async fn until(rx: &mut watch::Receiver<Status>, done: impl Fn(&Status) -> bool) -> Status {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            {
                let status = rx.borrow_and_update();
                if done(&status) {
                    return status.clone();
                }
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .expect("viewer status")
}
fn shown(status: &Status, page: u32) -> bool {
    status.page == page && status.image.as_ref().is_some_and(|i| i.width == page)
}

#[tokio::test]
async fn navigation_renders_the_wanted_page_and_drops_superseded_helpers() {
    let fake = Fake::new(3);
    let mut v = start(None, None, fake.clone());
    v.wants.send_replace(want(DEMO, 1, 1000, 0));
    let status = until(&mut v.status, |s| shown(s, 1)).await;
    assert_eq!((status.phase, status.pages), (Phase::Ready, 3));
    assert_eq!(status.target, Some(DEMO));
    assert_eq!(fake.calls(), [(1, 1000)]);

    // Quick Next/Previous: the page-2 helper is dropped (killed), not queued.
    *fake.delay.lock().unwrap() = Duration::from_millis(400);
    v.wants.send_replace(want(DEMO, 2, 1000, 0));
    until(&mut v.status, |s| s.rendering).await;
    v.wants.send_replace(want(DEMO, 1, 1000, 0));
    let status = until(&mut v.status, |s| !s.rendering).await;
    assert!(shown(&status, 1), "page 1 is already sharp");
    assert_eq!(fake.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(fake.calls(), [(1, 1000), (2, 1000)]);

    // Out-of-range pages clamp to the document.
    *fake.delay.lock().unwrap() = Duration::ZERO;
    v.wants.send_replace(want(DEMO, 40, 1000, 0));
    until(&mut v.status, |s| shown(s, 3)).await;
    assert_eq!(fake.calls().last(), Some(&(3, 1000)));

    // Closing releases the document and stops an in-flight helper.
    *fake.delay.lock().unwrap() = Duration::from_millis(400);
    v.wants.send_replace(want(DEMO, 2, 2000, 0));
    until(&mut v.status, |s| s.rendering).await;
    v.wants.send_replace(None);
    let status = until(&mut v.status, |s| s.phase == Phase::Hidden).await;
    assert!(status.image.is_none() && status.target.is_none());
    assert_eq!(fake.dropped.load(Ordering::SeqCst), 2);
    drop(v.wants);
    tokio::time::timeout(Duration::from_secs(1), v.task)
        .await
        .expect("the service ends with its presenter")
        .unwrap();
}

#[tokio::test]
async fn resizing_settles_once_and_never_rerenders_for_a_smaller_view() {
    let fake = Fake::new(2);
    let mut v = start(None, None, fake.clone());
    v.wants.send_replace(want(DEMO, 1, 1024, 0));
    until(&mut v.status, |s| shown(s, 1)).await;
    for edge in (1100..=1600).step_by(50) {
        v.wants.send_replace(want(DEMO, 1, edge, 0));
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.calls(), [(1, 1024)], "still resizing");
    until(&mut v.status, |s| s.rendering).await;
    until(&mut v.status, |s| !s.rendering).await;
    assert_eq!(fake.calls(), [(1, 1024), (1, 1600)]);
    v.wants.send_replace(want(DEMO, 1, 700, 0));
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(fake.calls().len(), 2, "a sharper page is reused");
    assert!(!v.status.borrow().rendering);
    // Edges are bounded before reaching the helper.
    v.wants.send_replace(want(DEMO, 1, u32::MAX, 0));
    until(&mut v.status, |s| s.rendering).await;
    until(&mut v.status, |s| !s.rendering).await;
    assert_eq!(fake.calls().last(), Some(&(1, MAX_VIEW_EDGE)));
}

#[tokio::test]
async fn a_failed_page_shows_an_error_until_an_explicit_retry() {
    let fake = Fake::new(2);
    *fake.fail.lock().unwrap() = Some(2);
    let mut v = start(None, None, fake.clone());
    v.wants.send_replace(want(DEMO, 1, 900, 0));
    until(&mut v.status, |s| shown(s, 1)).await;
    v.wants.send_replace(want(DEMO, 2, 900, 0));
    let status = until(&mut v.status, |s| s.error.is_some()).await;
    assert_eq!(status.error, Some(Error::Page));
    assert_eq!(status.phase, Phase::Ready);
    assert!(shown(&status, 1), "the last good page stays visible");
    // Resizing does not loop on a broken page.
    v.wants.send_replace(want(DEMO, 2, 1400, 0));
    tokio::time::sleep(SETTLE * 2).await;
    assert_eq!(fake.calls().iter().filter(|c| c.0 == 2).count(), 1);
    *fake.fail.lock().unwrap() = None;
    v.wants.send_replace(want(DEMO, 2, 1400, 1));
    let status = until(&mut v.status, |s| shown(s, 2)).await;
    assert_eq!(status.error, None);
    // Leaving the failed page clears its error too.
    *fake.fail.lock().unwrap() = Some(1);
    v.wants.send_replace(want(DEMO, 1, 1400, 1));
    until(&mut v.status, |s| s.error == Some(Error::Page)).await;
    v.wants.send_replace(want(DEMO, 2, 1400, 1));
    let status = until(&mut v.status, |s| s.error.is_none() && !s.rendering).await;
    assert!(shown(&status, 2));
}

struct Original {
    bytes: Vec<u8>,
    calls: AtomicUsize,
    hold: tokio::sync::Notify,
    held: std::sync::atomic::AtomicBool,
}
#[async_trait::async_trait]
impl downloads::Source for Original {
    async fn fetch(
        &self,
        _: &[u8],
        _: crate::downloads_file::Sink,
    ) -> Result<crate::downloads_file::Sink, downloads::Error> {
        panic!("viewing must not write a file")
    }
    async fn document(&self, _: &[u8], limit: usize) -> Result<Vec<u8>, downloads::Error> {
        assert_eq!(limit, MAX_VIEW_BYTES);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.held.load(Ordering::SeqCst) {
            self.hold.notified().await;
        }
        Ok(self.bytes.clone())
    }
}
async fn seed(bytes: &[u8]) -> (tempfile::TempDir, Archive, Target) {
    let (dir, archive) = fixture();
    let (raw, content) = attachment(Kind::Document, bytes);
    let mut row = record("synthetic-pdf-view");
    row.raw = raw;
    row.content = content;
    archive
        .ingest(Batch {
            messages: vec![row],
            ..Default::default()
        })
        .await
        .unwrap();
    let chat = archive
        .view(0, 100, String::new(), false, false)
        .await
        .unwrap()
        .chats[0]
        .id;
    let message = archive
        .view(chat, 100, String::new(), false, false)
        .await
        .unwrap()
        .conversation
        .unwrap()
        .messages[0]
        .id;
    (
        dir,
        archive,
        Target {
            chat,
            message,
            demo: false,
        },
    )
}

#[tokio::test]
async fn archived_document_downloads_once_into_memory_and_rechecks_access() {
    let pdf = demo_pdf();
    let (_dir, archive, target) = seed(&pdf).await;
    let fake = Fake::new(2);
    let original = Arc::new(Original {
        bytes: pdf,
        calls: AtomicUsize::new(0),
        hold: tokio::sync::Notify::new(),
        held: false.into(),
    });

    // Offline first: a visible failure; Retry after connecting succeeds.
    let mut v = start(Some(archive.clone()), None, fake.clone());
    v.wants.send_replace(want(target, 1, 800, 0));
    let status = until(&mut v.status, |s| s.phase == Phase::Failed).await;
    assert_eq!(status.error, Some(Error::Offline));
    assert_eq!(status.target, Some(target));
    v._sources
        .send_replace(Some(original.clone() as Arc<dyn downloads::Source>));
    tokio::time::sleep(SETTLE).await;
    assert_eq!(
        original.calls.load(Ordering::SeqCst),
        0,
        "no automatic retry"
    );
    v.wants.send_replace(want(target, 1, 800, 1));
    until(&mut v.status, |s| shown(s, 1)).await;
    v.wants.send_replace(want(target, 2, 800, 1));
    until(&mut v.status, |s| shown(s, 2)).await;
    assert_eq!(original.calls.load(Ordering::SeqCst), 1);

    // A message is only reachable through its own chat.
    v.wants.send_replace(want(
        Target {
            chat: target.chat + 1000,
            ..target
        },
        1,
        800,
        1,
    ));
    let status = until(&mut v.status, |s| s.phase == Phase::Failed).await;
    assert_eq!(status.error, Some(Error::Unavailable));
    assert!(status.image.is_none());

    // Disconnecting during the download fails it rather than hanging.
    original.held.store(true, Ordering::SeqCst);
    v.wants.send_replace(want(target, 1, 800, 2));
    until(&mut v.status, |s| s.phase == Phase::Loading).await;
    while original.calls.load(Ordering::SeqCst) < 2 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    v._sources.send_replace(None);
    let status = until(&mut v.status, |s| s.phase == Phase::Failed).await;
    assert_eq!(status.error, Some(Error::Offline));
}

#[tokio::test]
async fn a_document_that_is_not_a_pdf_is_rejected_before_rendering() {
    let (_dir, archive, target) = seed(b"synthetic plain text, not a PDF").await;
    let fake = Fake::new(2);
    let original = Arc::new(Original {
        bytes: b"synthetic plain text, not a PDF".to_vec(),
        calls: AtomicUsize::new(0),
        hold: tokio::sync::Notify::new(),
        held: false.into(),
    });
    let mut v = start(Some(archive), Some(original), fake.clone());
    v.wants.send_replace(want(target, 1, 800, 0));
    let status = until(&mut v.status, |s| s.phase == Phase::Failed).await;
    assert_eq!(status.error, Some(Error::Invalid));
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn the_real_helper_renders_any_page_sharply_and_counts_pages() {
    let pdf: Arc<[u8]> = demo_pdf().into();
    let started = std::time::Instant::now();
    assert_eq!(Helper.pages(pdf.clone()).await, Ok(2));
    let first = decode(&Helper.page(pdf.clone(), 1, 1600).await.unwrap()).unwrap();
    // The 768x1024-point page is scaled up for a HiDPI view.
    assert_eq!((first.width, first.height), (1200, 1600));
    let pixel = |p: &Pixels, x: u32, y: u32| {
        let i = ((y * p.width + x) * 4) as usize;
        [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2]]
    };
    assert!(
        first
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] < 40 && p[1] < 40 && p[2] < 40),
        "page one has black text"
    );
    let second = decode(&Helper.page(pdf.clone(), 2, 800).await.unwrap()).unwrap();
    assert_eq!((second.width, second.height), (600, 800));
    let [r, g, b] = pixel(&second, 300, 400);
    assert!(r > 200 && g < 40 && b < 40, "page two is the red page");
    assert!(Helper.page(pdf.clone(), 3, 800).await.is_err());
    assert_eq!(
        Helper.page(pdf, 1, MAX_VIEW_EDGE + 1).await,
        Err(pdf_preview::Error::Invalid)
    );
    eprintln!(
        "Synthetic PDF view: count and two pages in {} ms",
        started.elapsed().as_millis()
    );
}
