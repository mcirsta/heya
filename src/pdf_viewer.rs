//! One in-app PDF view at a time. The verified original stays in RAM while the
//! viewer is open; pages are rendered on demand by the isolated PDF helper and
//! only the current page's pixels are retained. No toolkit or SDK types here.
//!
//! The presenter publishes the wanted view (document, page, size) as coalesced
//! state. Navigation and resizing therefore never queue work: a superseded
//! render is dropped, which kills its helper.
use crate::{
    archive::Archive,
    downloads::{self, Sources},
    pdf_preview::{self, MAX_VIEW_BYTES, MAX_VIEW_EDGE},
    photos::Pixels,
};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{sync::watch, time::Instant};

/// Resizing or zooming waits this long before the sharper page is rendered.
/// A new page renders at once.
const SETTLE: Duration = Duration::from_millis(150);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unavailable,
    Offline,
    TooLarge,
    Network,
    Integrity,
    Invalid,
    Renderer,
    Page,
    Archive,
}
impl Error {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unavailable => {
                "This document is unavailable. Try again or ask the sender to resend it."
            }
            Self::Offline => "Connect to open this document.",
            Self::TooLarge => "This PDF is larger than 64 MiB. Download it to open it elsewhere.",
            Self::Network => "The document could not be downloaded. Click to retry.",
            Self::Integrity => "The document could not be verified.",
            Self::Invalid => "This file is not a readable PDF.",
            Self::Renderer => {
                if cfg!(target_os = "macos") {
                    "The PDF could not be opened."
                } else {
                    "The PDF could not be opened. Viewing PDFs needs Poppler and Bubblewrap."
                }
            }
            Self::Page => "This page could not be displayed. Click to retry.",
            Self::Archive => "The encrypted document could not be read.",
        }
    }
}
impl From<downloads::Error> for Error {
    fn from(error: downloads::Error) -> Self {
        use downloads::Error as E;
        match error {
            E::Offline => Self::Offline,
            E::TooLarge => Self::TooLarge,
            E::Network | E::Cancelled => Self::Network,
            E::Integrity => Self::Integrity,
            E::Archive | E::Storage => Self::Archive,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub chat: i32,
    pub message: i32,
    /// The synthetic fixture document, for demo mode.
    pub demo: bool,
}
/// What the viewer currently shows. `retry` changes only on an explicit retry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Want {
    pub target: Target,
    pub page: u32,
    pub edge: u32,
    pub retry: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Hidden,
    Loading,
    Ready,
    Failed,
}
#[derive(Clone, Default)]
pub struct Status {
    pub target: Option<Target>,
    pub phase: Phase,
    pub pages: u32,
    /// The page `image` shows; it may lag behind the wanted page.
    pub page: u32,
    pub image: Option<Arc<Pixels>>,
    pub rendering: bool,
    pub error: Option<Error>,
}

#[async_trait::async_trait]
pub trait Renderer: Send + Sync {
    async fn pages(&self, pdf: Arc<[u8]>) -> Result<u32, pdf_preview::Error>;
    async fn page(&self, pdf: Arc<[u8]>, page: u32, edge: u32)
    -> Result<Vec<u8>, pdf_preview::Error>;
}
pub struct Helper;
#[async_trait::async_trait]
impl Renderer for Helper {
    async fn pages(&self, pdf: Arc<[u8]>) -> Result<u32, pdf_preview::Error> {
        pdf_preview::pages(pdf).await
    }
    async fn page(
        &self,
        pdf: Arc<[u8]>,
        page: u32,
        edge: u32,
    ) -> Result<Vec<u8>, pdf_preview::Error> {
        pdf_preview::view(pdf, page, edge).await
    }
}

/// Bounded PNG decode, off the event loop.
pub fn decode(png: &[u8]) -> Option<Pixels> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(png));
    reader.set_format(image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_VIEW_EDGE);
    limits.max_image_height = Some(MAX_VIEW_EDGE);
    limits.max_alloc = Some(4 * MAX_VIEW_EDGE as u64 * MAX_VIEW_EDGE as u64 + (1 << 20));
    reader.limits(limits);
    let page = reader.decode().ok()?.into_rgba8();
    (page.width() > 0 && page.height() > 0).then(|| Pixels {
        width: page.width(),
        height: page.height(),
        rgba: page.into_raw(),
    })
}

struct Document {
    pdf: Arc<[u8]>,
    pages: u32,
    /// The archived envelope it came from; rechecked before each page.
    request: Option<downloads::Request>,
}
type Load = Pin<Box<dyn Future<Output = Result<Document, Error>> + Send>>;
type Render = Pin<Box<dyn Future<Output = Result<Pixels, Error>> + Send>>;

async fn load(
    archive: Option<Archive>,
    mut sources: watch::Receiver<Sources>,
    renderer: Arc<dyn Renderer>,
    target: Target,
) -> Result<Document, Error> {
    let (pdf, request): (Arc<[u8]>, _) = if target.demo {
        (demo_pdf().into(), None)
    } else {
        let archive = archive.ok_or(Error::Archive)?;
        let request = archive
            .download_request(target.chat, target.message)
            .await
            .map_err(|_| Error::Archive)?
            .ok_or(Error::Unavailable)?;
        let info = crate::protocol_downloads::info(&request.raw)?;
        if info.kind != downloads::Kind::Document {
            return Err(Error::Unavailable);
        }
        if info.size.is_some_and(|n| n > MAX_VIEW_BYTES as u64) {
            return Err(Error::TooLarge);
        }
        let source = sources.borrow_and_update().clone().ok_or(Error::Offline)?;
        let bytes = tokio::select! {
            biased;
            _ = sources.changed() => return Err(Error::Offline),
            result = tokio::time::timeout(DOWNLOAD_TIMEOUT, source.document(&request.raw, MAX_VIEW_BYTES)) => {
                result.map_err(|_| Error::Network)??
            }
        };
        (bytes.into(), Some(request))
    };
    if !pdf.starts_with(b"%PDF-") {
        return Err(Error::Invalid);
    }
    let pages = renderer.pages(pdf.clone()).await.map_err(|e| match e {
        pdf_preview::Error::Invalid => Error::Invalid,
        _ => Error::Renderer,
    })?;
    Ok(Document {
        pdf,
        pages,
        request,
    })
}

fn render(
    archive: Option<Archive>,
    renderer: Arc<dyn Renderer>,
    document: &Document,
    page: u32,
    edge: u32,
) -> Render {
    let pdf = document.pdf.clone();
    let request = document.request.clone();
    Box::pin(async move {
        // Deletion, expiry or a revoked envelope closes access to the bytes too.
        if let Some(request) = request {
            let current = archive
                .ok_or(Error::Archive)?
                .download_request(request.chat, request.id)
                .await
                .map_err(|_| Error::Archive)?;
            if current.as_ref() != Some(&request) {
                return Err(Error::Unavailable);
            }
        }
        let png = renderer
            .page(pdf, page, edge)
            .await
            .map_err(|_| Error::Page)?;
        crate::photos::blocking(move || decode(&png))
            .await
            .flatten()
            .ok_or(Error::Page)
    })
}

pub async fn run(
    archives: watch::Receiver<Option<Archive>>,
    sources: watch::Receiver<Sources>,
    renderer: Arc<dyn Renderer>,
    mut wants: watch::Receiver<Option<Want>>,
    updates: watch::Sender<Status>,
) {
    // Identity of the loaded/loading document, and of a failed load.
    let mut opened: Option<(Target, u32)> = None;
    let mut document: Option<Document> = None;
    let mut loading: Option<Load> = None;
    // (page, edge, retry) of the render in flight, of the shown image and of
    // a failed render. A failed page is retried only on an explicit retry.
    let mut rendering: Option<((u32, u32, u32), Render)> = None;
    let mut shown: Option<(u32, u32)> = None;
    let mut failed_page: Option<(u32, u32)> = None;
    let mut changed_at = Instant::now();
    loop {
        let want = *wants.borrow_and_update();
        let Some(want) = want else {
            // Closing releases the document and pixels and kills any helper.
            (opened, document, loading, rendering, shown, failed_page) =
                (None, None, None, None, None, None);
            updates.send_if_modified(|status| {
                let hidden = status.phase == Phase::Hidden;
                *status = Status::default();
                !hidden
            });
            if wants.changed().await.is_err() {
                return;
            }
            changed_at = Instant::now();
            continue;
        };
        let failed = updates.borrow().phase == Phase::Failed;
        let identity = (want.target, want.retry);
        if opened.map(|(target, _)| target) != Some(want.target)
            || (failed && opened != Some(identity))
        {
            (document, rendering, shown, failed_page) = (None, None, None, None);
            opened = Some(identity);
            loading = Some(Box::pin(load(
                archives.borrow().clone(),
                sources.clone(),
                renderer.clone(),
                want.target,
            )));
            updates.send_replace(Status {
                target: Some(want.target),
                phase: Phase::Loading,
                ..Default::default()
            });
        }
        let mut settle = None;
        // Edge 0: the viewer has not been laid out yet.
        if let Some(doc) = document.as_ref().filter(|_| want.edge > 0) {
            let page = want.page.clamp(1, doc.pages);
            let edge = want.edge.clamp(1, MAX_VIEW_EDGE);
            let sharp = shown.is_some_and(|(p, e)| p == page && e >= edge);
            let wanted = (page, edge, want.retry);
            if rendering.as_ref().is_some_and(|(r, _)| *r != wanted) {
                rendering = None; // Kill-on-drop stops the superseded helper.
            }
            let failed_here = failed_page.is_some_and(|f| f == (page, want.retry));
            if sharp || failed_here {
                rendering = None;
            } else if rendering.is_none() {
                // A different page renders immediately; a sharper copy of the
                // shown page waits until resizing or zooming has settled.
                let due = if shown.is_some_and(|(p, _)| p == page) {
                    changed_at + SETTLE
                } else {
                    changed_at
                };
                if Instant::now() >= due {
                    failed_page = None;
                    rendering = Some((
                        wanted,
                        render(
                            archives.borrow().clone(),
                            renderer.clone(),
                            doc,
                            page,
                            edge,
                        ),
                    ));
                } else {
                    settle = Some(due);
                }
            }
            let busy = rendering.is_some();
            updates.send_if_modified(|status| {
                let error = if failed_here { Some(Error::Page) } else { None };
                let modified = status.rendering != busy || status.error != error;
                status.rendering = busy;
                status.error = error;
                modified
            });
        }
        tokio::select! {
            changed = wants.changed() => {
                if changed.is_err() {
                    return;
                }
                changed_at = Instant::now();
            }
            result = async { loading.as_mut().unwrap().await }, if loading.is_some() => {
                loading = None;
                match result {
                    Ok(doc) => {
                        updates.send_replace(Status {
                            target: Some(want.target),
                            phase: Phase::Ready,
                            pages: doc.pages,
                            ..Default::default()
                        });
                        document = Some(doc);
                    }
                    Err(error) => {
                        updates.send_replace(Status {
                            target: Some(want.target),
                            phase: Phase::Failed,
                            error: Some(error),
                            ..Default::default()
                        });
                    }
                }
            }
            result = async { rendering.as_mut().unwrap().1.as_mut().await }, if rendering.is_some() => {
                let ((page, edge, retry), _) = rendering.take().unwrap();
                match result {
                    Ok(pixels) => {
                        shown = Some((page, edge));
                        updates.send_modify(|status| {
                            status.page = page;
                            status.image = Some(Arc::new(pixels));
                            status.error = None;
                        });
                    }
                    Err(Error::Page) => failed_page = Some((page, retry)),
                    Err(error) => {
                        // The message itself is gone: drop the document too.
                        (document, shown) = (None, None);
                        updates.send_replace(Status {
                            target: Some(want.target),
                            phase: Phase::Failed,
                            error: Some(error),
                            ..Default::default()
                        });
                    }
                }
            }
            _ = async { tokio::time::sleep_until(settle.unwrap()).await }, if settle.is_some() => {}
        }
    }
}

/// The synthetic two-page fixture; no account content.
pub fn demo_pdf() -> Vec<u8> {
    include_bytes!("../tests/fixtures/preview-portrait.pdf").to_vec()
}

#[cfg(test)]
#[path = "pdf_viewer_tests.rs"]
mod tests;
