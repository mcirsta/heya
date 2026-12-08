use super::*;

fn look(unread: u32, connection: Connection) -> Look {
    Look { unread, connection }
}

#[test]
fn connection_states_map_to_what_the_icon_shows() {
    assert_eq!(Connection::from_state(5, false), Connection::Connected);
    for state in [0, 1, 2, 6] {
        assert_eq!(Connection::from_state(state, false), Connection::Connecting);
    }
    for state in [3, 4] {
        assert_eq!(Connection::from_state(state, false), Connection::Unlinked);
    }
    assert_eq!(Connection::from_state(9, true), Connection::Unlinked);
    for state in [7, 8, 9] {
        assert_eq!(Connection::from_state(state, false), Connection::Offline);
    }
}

#[test]
fn status_names_counts_and_problems_only() {
    assert!(status(look(0, Connection::Connected)).is_empty());
    assert_eq!(status(look(1, Connection::Connected)), ["1 unread chat"]);
    assert_eq!(
        status(look(12, Connection::Offline)),
        ["12 unread chats", "Offline"]
    );
    assert_eq!(
        status(look(0, Connection::Unlinked)),
        ["Not linked to a phone"]
    );
    assert_eq!(label(9), "9");
    assert_eq!(label(10), "9+");
}

fn pixels(look: Look, side: u32) -> image::RgbaImage {
    let image = draw(look, side).unwrap();
    let png = image
        .encode(None, skia_safe::EncodedImageFormat::PNG, None)
        .unwrap();
    image::load_from_memory(png.as_bytes()).unwrap().to_rgba8()
}

fn colorful(pixel: &image::Rgba<u8>) -> bool {
    let [r, g, b, a] = pixel.0;
    a > 0 && r.max(g).max(b) - r.min(g).min(b) > 40
}

#[test]
fn icons_show_the_count_and_turn_grey_when_not_connected() {
    for side in [16, 20, 22, 24, 32, 40, 64] {
        let connected = pixels(look(0, Connection::Connected), side);
        assert_eq!(connected.dimensions(), (side, side));
        assert!(connected.pixels().any(colorful), "{side}: Heya's colors");
        let offline = pixels(look(0, Connection::Offline), side);
        assert!(!offline.pixels().any(colorful), "{side}: grey when offline");
        assert!(offline.pixels().any(|p| p[3] > 0), "{side}: still visible");
        // Offline with unread chats: the count keeps its color.
        let counted = pixels(look(3, Connection::Offline), side);
        assert!(
            counted.pixels().any(colorful),
            "{side}: the count stays teal"
        );
        let white = counted
            .pixels()
            .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
            .count();
        assert!(white > 0, "{side}: the digit is drawn");
    }
}

#[test]
fn the_menu_opens_quits_and_offers_what_notifications_allow() {
    let plain = menu(true, None);
    assert_eq!(plain[0], Entry::Item(Command::Open, "Open Heya"));
    assert_eq!(plain.last(), Some(&Entry::Item(Command::Quit, "Quit Heya")));
    let exports = plain.contains(&Entry::Item(Command::ExportLogs, "Export logs…"));
    assert_eq!(exports, cfg!(target_os = "macos"));
    let pauses = plain.iter().any(|e| matches!(e, Entry::Submenu(..)));
    assert_eq!(pauses, crate::notifications::SUPPORTED);
    // Each state of the notification entries, also where none are shown yet.
    let [Entry::Submenu(_, items)] = &notification_entries(true, None)[..] else {
        panic!("one submenu pauses");
    };
    assert_eq!(items.len(), 3);
    let paused = notification_entries(true, Some(1_700_000_000));
    assert!(matches!(&paused[0], Entry::Note(text)
        if text.starts_with("Notifications paused until ")));
    assert_eq!(
        paused[1],
        Entry::Item(Command::Resume, "Resume notifications")
    );
    for paused in [None, Some(1_700_000_000)] {
        let off = notification_entries(false, paused);
        assert_eq!(off[0], Entry::Note("Notifications are off".into()));
    }
}

#[test]
fn menu_numbers_name_their_commands() {
    for command in [
        Command::Open,
        Command::PauseHour,
        Command::PauseEightHours,
        Command::NotificationsOff,
        Command::Resume,
        Command::Quit,
        Command::ExportLogs,
    ] {
        assert_eq!(Command::from_id(command as usize), Some(command));
    }
    assert_eq!(Command::from_id(0), None);
    assert_eq!(Command::from_id(8), None);
}
