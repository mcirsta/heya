//! Chat-list keyboard focus belongs to a chat, not to a reused row position.
use crate::{AppWindow, domain::ChatSummary, fixtures, presentation};
use i_slint_backend_testing::ElementHandle;
use slint::{
    ComponentHandle,
    platform::{Key, PointerEventButton, WindowEvent},
};
use std::{cell::RefCell, rc::Rc};

fn settle() {
    slint::platform::update_timers_and_animations();
}
fn click(ui: &AppWindow, row: &ElementHandle) {
    let (p, s) = (row.absolute_position(), row.size());
    let position = slint::LogicalPosition::new(p.x + s.width / 3., p.y + s.height / 2.);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    for event in [
        WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        },
        WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        },
    ] {
        ui.window().dispatch_event(event);
    }
    settle();
}
fn key(ui: &AppWindow, text: impl Into<slint::SharedString>) {
    let text = text.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    settle();
}
/// The visible row for `title`, in the full list or the compact one.
fn row(ui: &AppWindow, compact: bool, title: &str) -> ElementHandle {
    let rows: Vec<_> = if compact {
        ElementHandle::find_by_element_type_name(ui, "CompactChat").collect()
    } else {
        ElementHandle::find_by_element_id(ui, "AppWindow::chat-row").collect()
    };
    rows.into_iter()
        .find(|row| {
            row.accessible_label()
                .is_some_and(|label| label.starts_with(title))
        })
        .unwrap_or_else(|| panic!("missing row for {title}"))
}

fn check_list(ui: &AppWindow, compact: bool, chats: &[ChatSummary], selected: &RefCell<Vec<i32>>) {
    let (first, second) = (&chats[0], &chats[1]);
    presentation::sidebar(ui, chats.to_vec());
    settle();

    // A click selects and focuses the chat, without a keyboard focus ring.
    click(ui, &row(ui, compact, &second.title));
    assert_eq!(selected.borrow().last(), Some(&second.id));
    assert_eq!(ui.get_focused_chat(), second.id);
    assert!(!ui.get_chat_focus_visible(), "no ring after a click");

    // A new message moves the clicked chat to the top. The row that showed
    // it now shows another chat; focus moves with the chat.
    let mut reordered = chats.to_vec();
    reordered.swap(0, 1);
    presentation::sidebar(ui, reordered.clone());
    settle();
    assert_eq!(ui.get_focused_chat(), second.id);
    selected.borrow_mut().clear();
    key(ui, Key::Return);
    assert_eq!(
        *selected.borrow(),
        [second.id],
        "Enter acts on the focused chat, not on {}",
        first.title
    );

    // Tab is keyboard navigation: the ring appears, on a chat that owns it.
    key(ui, Key::Tab);
    assert!(ui.get_chat_focus_visible());
    let focused = ui.get_focused_chat();
    assert!(focused != 0 && focused != second.id);
    selected.borrow_mut().clear();
    key(ui, " ");
    assert_eq!(*selected.borrow(), [focused]);

    // Reordering keeps the keyboard ring on the same chat.
    reordered.swap(0, 1);
    presentation::sidebar(ui, reordered);
    settle();
    assert_eq!(ui.get_focused_chat(), focused);
    assert!(ui.get_chat_focus_visible());

    // Clicking again hides it.
    click(ui, &row(ui, compact, &first.title));
    assert!(!ui.get_chat_focus_visible());
    assert_eq!(ui.get_focused_chat(), first.id);
}

pub(crate) fn check_ui() {
    let ui = AppWindow::new().unwrap();
    ui.set_demo_mode(true);
    ui.window().set_size(slint::LogicalSize::new(1200., 800.));
    let selected = Rc::new(RefCell::new(Vec::new()));
    ui.on_select_chat({
        let selected = selected.clone();
        move |id| selected.borrow_mut().push(id)
    });
    ui.show().unwrap();
    let chats = fixtures::demo().sidebar();
    check_list(&ui, false, &chats, &selected);

    // The collapsed sidebar shares the same focus rules.
    ui.set_sidebar_hidden(true);
    settle();
    let compact = ElementHandle::find_by_element_type_name(&ui, "CompactChat").count();
    assert!(compact >= 2, "the compact list is shown");
    check_list(&ui, true, &chats, &selected);
    ui.hide().unwrap();
}

#[test]
#[ignore = "standalone harness; the shared UI suite runs check_ui"]
fn standalone_check_ui() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    check_ui();
}
