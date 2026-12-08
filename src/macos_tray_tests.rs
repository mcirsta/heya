use super::*;

#[test]
fn the_tooltip_names_heya_and_its_state() {
    let look = Look {
        unread: 2,
        connection: Connection::Offline,
    };
    assert_eq!(tooltip(look), "Heya\n2 unread chats\nOffline");
}

/// The window's side, without putting an icon in the menu bar: closing hides
/// it only while the icon is shown.
pub(crate) fn check_ui() {
    let ui = AppWindow::new().unwrap();
    let keep = Preferences::default();
    set_preferences(&ui, &keep);
    ui.show().unwrap();
    ui.set_read_window_active(true);
    assert!(
        TRAY.with_borrow(|tray| tray.shown.is_none()),
        "tests add no icon"
    );
    assert!(!window_closed(&ui), "no icon: closing quits");
    assert!(ui.get_read_window_active());
    hide(&ui);
    assert!(ui.window().is_visible());

    TRAY.with_borrow_mut(|tray| tray.shown = Some(tray.look));
    let off = Preferences {
        keep_running: false,
        ..Preferences::default()
    };
    set_preferences(&ui, &off);
    assert!(!window_closed(&ui), "switched off: closing quits");
    set_preferences(&ui, &keep);
    hide(&ui);
    assert!(!ui.window().is_visible());
    assert!(!ui.get_read_window_active(), "hidden messages stay unread");
    // The Dock, the menu, a link or an incoming call arrives through `receive`.
    crate::whatsapp_link::receive(&ui, None, true);
    assert!(ui.window().is_visible());
    ui.hide().unwrap();
    TRAY.with_borrow_mut(|tray| *tray = Tray::default());
}
