//! PDF viewer overlay. The UI publishes the wanted view as coalesced state;
//! downloading, rendering and decoding happen in `pdf_viewer`, off the event loop.
use crate::{
    AppWindow,
    archive::Archive,
    downloads::Sources,
    pdf_preview::MAX_VIEW_EDGE,
    pdf_viewer::{self, Phase, Status, Target, Want},
    photos::Pixels,
};
use slint::{ComponentHandle, Model};
use std::{cell::RefCell, rc::Rc, sync::Arc};
use tokio::sync::watch;

#[cfg(test)]
#[path = "presentation_pdf_tests.rs"]
pub(crate) mod tests;

/// Pixels for a displayed edge, rounded up so small resizes reuse the page.
pub(crate) fn edge(logical: f32, scale: f32) -> u32 {
    let pixels = (logical * scale).ceil();
    if !pixels.is_finite() || pixels <= 0. {
        return 0; // Not laid out yet.
    }
    (((pixels as u32).saturating_add(255)) / 256 * 256).clamp(256, MAX_VIEW_EDGE)
}

pub fn bind(ui: &AppWindow) -> watch::Receiver<Option<Want>> {
    let (wants, receiver) = watch::channel(None::<Want>);
    let wants = Rc::new(wants);
    // Monotonic, so a quick close/reopen of a failed document still retries
    // even if the service never observed the close.
    let attempts = Rc::new(std::cell::Cell::new(0_u32));
    let weak = ui.as_weak();
    let tx = wants.clone();
    let opens = attempts.clone();
    ui.on_activate_document(move |id| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_pdf_viewer_id() != 0
            || (!ui.get_demo_mode() && ui.get_live_revision() != ui.get_live_shown_revision())
        {
            return;
        }
        let Some(row) = ui
            .get_timeline_rows()
            .iter()
            .find(|r| r.message.id == id && r.message.has_document)
        else {
            return;
        };
        if row.message.document_type != "PDF" {
            return;
        }
        let chat = ui.get_selected_id();
        // Each open is a fresh attempt; the viewer never caches a document.
        opens.set(opens.get().wrapping_add(1));
        tx.send_replace(Some(Want {
            target: Target {
                chat,
                message: id,
                demo: ui.get_demo_mode(),
            },
            page: 1,
            edge: 0,
            retry: opens.get(),
        }));
        show(&ui, None);
        ui.set_pdf_viewer_pages(0);
        ui.set_pdf_viewer_failed(false);
        ui.set_pdf_viewer_busy(true);
        ui.set_pdf_viewer_status("Opening document…".into());
        ui.set_pdf_viewer_page(1);
        ui.set_pdf_viewer_chat(chat);
        ui.set_pdf_viewer_name(row.message.document_name.clone());
        ui.set_pdf_viewer_details(row.message.document_details.clone());
        ui.set_pdf_viewer_id(id);
    });
    let weak = ui.as_weak();
    let tx = wants.clone();
    ui.on_pdf_view(move |page, logical| {
        let Some(ui) = weak.upgrade() else { return };
        let (page, edge) = (
            page.max(1) as u32,
            edge(logical, ui.window().scale_factor()),
        );
        tx.send_if_modified(|want| match want {
            Some(want) if (want.page, want.edge) != (page, edge) => {
                (want.page, want.edge) = (page, edge);
                true
            }
            _ => false,
        });
    });
    let tx = wants.clone();
    ui.on_pdf_retry(move || {
        tx.send_if_modified(|want| {
            if let Some(want) = want {
                attempts.set(attempts.get().wrapping_add(1));
                want.retry = attempts.get();
            }
            want.is_some()
        });
    });
    let weak = ui.as_weak();
    ui.on_pdf_closed(move || {
        wants.send_replace(None);
        if let Some(ui) = weak.upgrade() {
            show(&ui, None);
        }
    });
    receiver
}

thread_local! {
    /// The pixels on screen, so unchanged snapshots do not copy them again.
    static SHOWN: RefCell<Option<Arc<Pixels>>> = const { RefCell::new(None) };
}
fn show(ui: &AppWindow, pixels: Option<&Arc<Pixels>>) {
    SHOWN.with_borrow_mut(|shown| {
        if shown.as_ref().map(Arc::as_ptr) == pixels.map(Arc::as_ptr) {
            return;
        }
        ui.set_pdf_viewer_image(pixels.map_or_else(Default::default, |p| {
            slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                &p.rgba, p.width, p.height,
            ))
        }));
        ui.set_pdf_viewer_ready(pixels.is_some());
        *shown = pixels.cloned();
    });
}

pub fn publish(ui: &AppWindow, status: &Status) {
    let id = ui.get_pdf_viewer_id();
    // Results for a closed or different document are stale.
    if status
        .target
        .is_none_or(|t| t.message != id || t.chat != ui.get_pdf_viewer_chat())
    {
        return;
    }
    show(ui, status.image.as_ref());
    ui.set_pdf_viewer_shown_page(status.page as i32);
    ui.set_pdf_viewer_pages(status.pages as i32);
    ui.set_pdf_viewer_busy(status.phase == Phase::Loading || status.rendering);
    ui.set_pdf_viewer_failed(status.error.is_some());
    ui.set_pdf_viewer_status(
        match (status.phase, status.error) {
            (_, Some(error)) => error.label(),
            (Phase::Loading, _) => "Opening document…",
            _ => "",
        }
        .into(),
    );
}

pub fn attach(
    ui: &AppWindow,
    archives: watch::Receiver<Option<Archive>>,
    sources: watch::Receiver<Sources>,
) -> impl std::future::Future<Output = ()> + Send + use<> {
    let wants = bind(ui);
    let (updates, snapshots) = watch::channel(Status::default());
    let weak = ui.as_weak();
    async move {
        tokio::join!(
            pdf_viewer::run(
                archives,
                sources,
                Arc::new(pdf_viewer::Helper),
                wants,
                updates
            ),
            crate::live_presentation::present_latest(weak, snapshots, publish)
        );
    }
}
