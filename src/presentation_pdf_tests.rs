//! The real Slint callbacks and overlay geometry, with synthetic page images.
use super::*;
use crate::{fixtures, presentation};
use i_slint_backend_testing::ElementHandle;
use std::cell::Cell;

const CHAT: i32 = 11; // "Received documents"

fn press(ui: &AppWindow, label: &str) {
    settle(ui);
    ElementHandle::find_by_accessible_label(ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
        .unwrap_or_else(|| panic!("missing {label}"))
        .invoke_accessible_default_action();
    settle(ui);
}
/// What the next frame does: instantiate conditional elements, run their
/// init/change handlers.
fn settle(ui: &AppWindow) {
    for _ in 0..2 {
        let _ = ElementHandle::find_by_element_type_name(ui, "PdfViewer").count();
        slint::platform::update_timers_and_animations();
    }
}
fn element(ui: &AppWindow, id: &str) -> ElementHandle {
    ElementHandle::find_by_element_id(ui, id)
        .next()
        .unwrap_or_else(|| panic!("missing {id}"))
}
fn inside(inner: &ElementHandle, outer: &ElementHandle) -> bool {
    let (p, s, q, t) = (
        inner.absolute_position(),
        inner.size(),
        outer.absolute_position(),
        outer.size(),
    );
    p.x >= q.x - 0.5
        && p.y >= q.y - 0.5
        && p.x + s.width <= q.x + t.width + 0.5
        && p.y + s.height <= q.y + t.height + 0.5
}
fn page(width: u32, height: u32) -> Arc<Pixels> {
    Arc::new(Pixels {
        width,
        height,
        rgba: vec![255; (width * height * 4) as usize],
    })
}
fn counter(ui: &AppWindow) -> String {
    element(ui, "PdfViewer::counter")
        .accessible_label()
        .unwrap_or_default()
        .into()
}

pub(crate) fn check_ui() {
    let ui = AppWindow::new().unwrap();
    ui.set_demo_mode(true);
    ui.set_show_conversation(true);
    ui.window().set_size(slint::LogicalSize::new(1200., 800.));
    let mut demo = fixtures::demo();
    demo.select(CHAT);
    presentation::conversation(&ui, &demo.conversation(), true);
    let wants = bind(&ui);
    let downloads = Rc::new(Cell::new(None));
    ui.on_download_message({
        let downloads = downloads.clone();
        move |chat, message| downloads.set(Some((chat, message)))
    });
    ui.show().unwrap();
    ui.invoke_layout_timeline();
    let rows = ui.get_timeline_rows();
    let pdf = rows
        .iter()
        .find(|r| r.message.has_document && r.message.document_type == "PDF")
        .expect("demo PDF")
        .message;
    let sheet = rows
        .iter()
        .find(|r| r.message.has_document && r.message.document_type != "PDF")
        .expect("demo spreadsheet")
        .message;
    assert!(
        ElementHandle::find_by_accessible_label(&ui, &format!("Open {}", sheet.document_name))
            .next()
            .is_none(),
        "only PDFs open in the viewer"
    );

    // Opening goes through the card's own target and the -9 activation.
    press(&ui, &format!("Open {}", pdf.document_name));
    assert_eq!(ui.get_pdf_viewer_id(), pdf.id);
    assert_eq!(ui.get_pdf_viewer_name(), pdf.document_name);
    assert_eq!(ui.get_pdf_viewer_status(), "Opening document…");
    let want = wants.borrow().expect("an open view");
    let target = Target {
        chat: CHAT,
        message: pdf.id,
        demo: true,
    };
    assert_eq!((want.target, want.page), (target, 1));
    assert!(want.edge >= 256, "the laid-out viewer requests a real size");
    let first_edge = want.edge;
    // The composer and timeline shortcuts are blocked like the photo viewer.
    assert!(!ui.invoke_can_import());

    let mut status = Status {
        target: Some(target),
        phase: Phase::Ready,
        pages: 3,
        page: 1,
        image: Some(page(600, 800)),
        ..Default::default()
    };
    publish(&ui, &status);
    settle(&ui);
    assert!(ui.get_pdf_viewer_ready());
    assert_eq!(ui.get_pdf_viewer_status(), "");
    assert_eq!(counter(&ui), "Page 1 of 3");
    // A known portrait page needs less than the whole stage.
    assert!(wants.borrow().unwrap().edge <= first_edge);

    for (width, height) in [
        (1200., 800.),
        (520., 360.),
        (800., 1100.),
        (1920., 1080.),
        (360., 640.),
    ] {
        ui.window().set_size(slint::LogicalSize::new(width, height));
        settle(&ui);
        let viewer = element(&ui, "AppWindow::pdf-viewer");
        let page_sheet = element(&ui, "PdfViewer::sheet");
        let viewport = element(&ui, "PdfViewer::viewport");
        assert!(inside(&viewer, &element(&ui, "AppWindow::pdf-viewer")));
        assert!(
            inside(&page_sheet, &viewport),
            "page fits at {width}x{height}"
        );
        let (s, v) = (page_sheet.size(), viewport.size());
        assert!((s.width / s.height - 0.75).abs() < 0.01, "aspect kept");
        assert!(
            (s.width - v.width).abs() < 1. || (s.height - v.height).abs() < 1.,
            "page fills one dimension"
        );
        let title = element(&ui, "PdfViewer::title");
        let toolbar = element(&ui, "PdfViewer::toolbar");
        assert!(
            title.absolute_position().x + title.size().width <= toolbar.absolute_position().x,
            "title cannot run under the toolbar at {width}"
        );
        assert!(inside(&element(&ui, "PdfViewer::counter"), &viewer));
    }
    ui.window().set_size(slint::LogicalSize::new(1200., 800.));
    slint::platform::update_timers_and_animations();

    // Page navigation updates the wanted view at once; the old page stays.
    press(&ui, "Next page");
    assert_eq!(wants.borrow().unwrap().page, 2);
    status.rendering = true;
    publish(&ui, &status);
    assert_eq!(counter(&ui), "Page 2 of 3 · Loading…");
    status.page = 2;
    status.rendering = false;
    status.image = Some(page(600, 800));
    publish(&ui, &status);
    assert_eq!(counter(&ui), "Page 2 of 3");
    press(&ui, "Next page");
    press(&ui, "Next page");
    assert_eq!(wants.borrow().unwrap().page, 3, "cannot pass the last page");
    press(&ui, "Previous page");
    assert_eq!(wants.borrow().unwrap().page, 2);

    // Zoom renders a sharper page.
    let before = wants.borrow().unwrap().edge;
    press(&ui, "Zoom in");
    let zoomed = wants.borrow().unwrap().edge;
    assert!(zoomed > before && zoomed <= MAX_VIEW_EDGE);
    press(&ui, "Zoom out");
    assert_eq!(wants.borrow().unwrap().edge, before);

    // Stale results for another document never replace this one.
    let shown = ui.get_pdf_viewer_image();
    publish(
        &ui,
        &Status {
            target: Some(Target {
                message: pdf.id + 1,
                ..target
            }),
            phase: Phase::Failed,
            error: Some(pdf_viewer::Error::Offline),
            ..Default::default()
        },
    );
    assert_eq!(ui.get_pdf_viewer_image(), shown);
    assert!(!ui.get_pdf_viewer_failed());

    // A failure is visible and its message retries explicitly.
    let label = pdf_viewer::Error::Page.label();
    status.error = Some(pdf_viewer::Error::Page);
    publish(&ui, &status);
    assert_eq!(ui.get_pdf_viewer_status(), label);
    let retry = wants.borrow().unwrap().retry;
    press(&ui, label);
    assert_eq!(wants.borrow().unwrap().retry, retry + 1);

    press(&ui, "Download document");
    assert_eq!(downloads.get(), Some((CHAT, pdf.id)));

    press(&ui, "Close document");
    assert_eq!(ui.get_pdf_viewer_id(), 0);
    assert!(wants.borrow().is_none(), "closing releases the document");
    assert!(!ui.get_pdf_viewer_ready());
    assert!(
        ElementHandle::find_by_element_type_name(&ui, "PdfViewer")
            .next()
            .is_none()
    );

    // Reopening is a fresh attempt; changing chats closes the viewer.
    press(&ui, &format!("Open {}", pdf.document_name));
    assert!(wants.borrow().unwrap().retry > retry + 1);
    assert_eq!(ui.get_pdf_viewer_status(), "Opening document…");
    ui.set_selected_id(9);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_pdf_viewer_id(), 0);
    assert!(wants.borrow().is_none());
    ui.hide().unwrap();
}

#[test]
fn edges_round_up_and_stay_bounded() {
    assert_eq!(edge(0., 2.), 0);
    assert_eq!(edge(f32::NAN, 1.), 0);
    assert_eq!(edge(10., 1.), 256);
    assert_eq!(edge(700., 1.), 768);
    assert_eq!(edge(700., 2.), 1536);
    assert_eq!(edge(5000., 2.), MAX_VIEW_EDGE);
}

#[test]
#[ignore = "standalone harness; the shared UI suite runs check_ui"]
fn standalone_check_ui() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    check_ui();
}
