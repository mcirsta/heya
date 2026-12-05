use super::*;
use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegDeleteKeyW, RegGetValueW};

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
fn tooltips_name_counts_and_problems_only() {
    let look = |unread, connection| Look { unread, connection };
    assert_eq!(tooltip(look(0, Connection::Connected)), "Heya");
    assert_eq!(
        tooltip(look(1, Connection::Connected)),
        "Heya\n1 unread chat"
    );
    assert_eq!(
        tooltip(look(12, Connection::Offline)),
        "Heya\n12 unread chats\nOffline"
    );
    assert_eq!(
        tooltip(look(0, Connection::Unlinked)),
        "Heya\nNot linked to a phone"
    );
    assert_eq!(label(9), "9");
    assert_eq!(label(10), "9+");
    // The shell's buffer holds 127 characters and a terminator.
    let mut buffer = [1u16; 8];
    copy("Heya and more", &mut buffer);
    assert_eq!(String::from_utf16_lossy(&buffer[..7]), "Heya an");
    assert_eq!(buffer[7], 0);
}

fn pixels(look: Look, side: u32) -> image::RgbaImage {
    image::load_from_memory(&draw(look, side).unwrap())
        .unwrap()
        .to_rgba8()
}

fn colorful(pixel: &image::Rgba<u8>) -> bool {
    let [r, g, b, a] = pixel.0;
    a > 0 && r.max(g).max(b) - r.min(g).min(b) > 40
}

#[test]
fn icons_show_the_count_and_turn_grey_when_not_connected() {
    for side in [16, 20, 24, 32, 40] {
        let connected = pixels(Look::default_connected(), side);
        assert_eq!(connected.dimensions(), (side, side));
        assert!(connected.pixels().any(colorful), "{side}: Heya's colors");
        let offline = pixels(
            Look {
                unread: 0,
                connection: Connection::Offline,
            },
            side,
        );
        assert!(!offline.pixels().any(colorful), "{side}: grey when offline");
        assert!(offline.pixels().any(|p| p[3] > 0), "{side}: still visible");
        // Offline with unread chats: the count keeps its color.
        let counted = pixels(
            Look {
                unread: 3,
                connection: Connection::Offline,
            },
            side,
        );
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
    let icon = icon(Look::default_connected()).unwrap();
    unsafe { DestroyIcon(icon) }.unwrap();
}

impl Look {
    fn default_connected() -> Self {
        Self {
            unread: 0,
            connection: Connection::Connected,
        }
    }
}

#[test]
fn login_items_are_written_and_removed() {
    let key = HSTRING::from(format!(
        "Software\\org.heya.Heya.test-{}",
        std::process::id()
    ));
    let key = PCWSTR(key.as_ptr());
    let read = || {
        let mut buffer = [0u16; 260];
        let mut size = (buffer.len() * 2) as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
                LOGIN_VALUE,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        result
            .is_ok()
            .then(|| String::from_utf16_lossy(&buffer[..size as usize / 2 - 1]))
    };
    let command = r#""C:\Program Files\Heya ü\heya.exe" --background"#;
    // Removing a value that was never written succeeds.
    set_login_item(key, None).unwrap();
    set_login_item(key, Some(command)).unwrap();
    assert_eq!(read().as_deref(), Some(command));
    set_login_item(key, None).unwrap();
    assert_eq!(read(), None);
    set_login_item(key, None).unwrap();
    unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, key) }
        .ok()
        .unwrap();
}
