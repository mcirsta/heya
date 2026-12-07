use super::*;
use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegDeleteKeyW, RegGetValueW};

#[test]
fn tooltips_have_one_line_per_status_and_fit_the_shells_buffer() {
    let look = Look {
        unread: 12,
        connection: Connection::Offline,
    };
    assert_eq!(tooltip(look), "Heya\n12 unread chats\nOffline");
    // The shell's buffer holds 127 characters and a terminator.
    let mut buffer = [1u16; 8];
    copy("Heya and more", &mut buffer);
    assert_eq!(String::from_utf16_lossy(&buffer[..7]), "Heya an");
    assert_eq!(buffer[7], 0);
}

#[test]
fn looks_become_native_icons() {
    let icon = icon(Look::default()).unwrap();
    unsafe { DestroyIcon(icon) }.unwrap();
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
