use super::*;

#[test]
fn labels_cap_at_ninety_nine() {
    assert_eq!(label(1), "1");
    assert_eq!(label(99), "99");
    assert_eq!(label(100), "99+");
}

#[test]
fn badges_are_round_with_light_text_and_become_icons() {
    for (count, side) in [(1, 16), (42, 20), (1000, 32)] {
        let png = draw(count, side).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.dimensions(), (side, side));
        assert_eq!(image.get_pixel(0, 0)[3], 0, "corners stay transparent");
        let opaque = image.pixels().filter(|p| p[3] == 255).count();
        let light = image
            .pixels()
            .filter(|p| p[3] == 255 && p[0] > 200 && p[1] > 200 && p[2] > 200)
            .count();
        assert!(
            opaque > (side * side / 2) as usize,
            "{count}: a filled circle"
        );
        assert!(light > 0, "{count}: the digits are drawn");
        let icon = icon(count).unwrap();
        unsafe { DestroyIcon(icon) }.unwrap();
    }
}

thread_local!(pub(super) static CREATED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });

#[test]
fn a_new_button_shows_the_wanted_count_again() {
    let mut state = State::default();
    assert_eq!(state.due(), None, "nothing to show yet");
    state.wanted = 3;
    assert_eq!(state.due(), Some(3));
    state.shown = 3;
    assert_eq!(state.due(), None, "repeats are skipped");
    // The window came back from the notification area.
    state.button_created();
    assert_eq!(state.due(), Some(3));
    state.wanted = 0;
    assert_eq!(state.due(), None, "a new button has no overlay to clear");
}

#[test]
fn the_window_watch_sees_new_buttons_and_forwards_every_message() {
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowTextW, SendMessageW, SetWindowTextW,
        WINDOW_EX_STYLE, WS_OVERLAPPED,
    };
    // Never shown.
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE::default(),
            w!("STATIC"),
            w!("before"),
            WS_OVERLAPPED,
            0,
            0,
            10,
            10,
            None,
            None,
            None,
            None,
        )
    }
    .unwrap();
    watch_button(hwnd);
    let created = BUTTON_CREATED.load(Ordering::Relaxed);
    assert_ne!(created, 0);
    unsafe { SendMessageW(hwnd, created, None, None) };
    assert_eq!(CREATED.get(), 1);
    // The control's own procedure still handles its messages.
    unsafe { SetWindowTextW(hwnd, w!("after")) }.unwrap();
    let mut text = [0u16; 16];
    let length = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
    assert_eq!(String::from_utf16_lossy(&text[..length]), "after");
    assert_eq!(CREATED.get(), 1, "other messages are not new buttons");
    unsafe { DestroyWindow(hwnd) }.unwrap();
}
