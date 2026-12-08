//! Heya's menu bar icon on macOS, shown while "Keep running when the window
//! closes" is on. `tray` decides what it shows and what its menu does. Also
//! the Dock and Quit requests that matter without a window, and the login item.
//!
//! Everything but `apply_login_item` runs on the UI thread. AppKit's callbacks
//! defer work on the Slint window to the event loop, except `login_launch`,
//! which must hide the window before it exists.
// SAFETY: the strings and pixels passed outlive each synchronous call, which
// copies them. Menu pointers are used only during the callback providing them.
#![allow(unsafe_code)]

use crate::{
    AppWindow,
    preferences::Preferences,
    presentation_window_state,
    tray::{self, Command, Connection, Entry, Look},
};
use slint::{
    ComponentHandle,
    winit_031::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    },
};
use std::{
    cell::RefCell,
    ffi::{CString, c_char, c_int, c_void},
};

unsafe extern "C" {
    fn heya_status_item_show(
        png: *const u8,
        length: usize,
        tooltip: *const c_char,
        fill: extern "C" fn(*mut c_void),
        choose: extern "C" fn(u32),
    ) -> c_int;
    fn heya_status_item_remove();
    fn heya_status_menu_item(menu: *mut c_void, command: u32, title: *const c_char);
    fn heya_status_menu_separator(menu: *mut c_void);
    fn heya_status_menu_submenu(menu: *mut c_void, title: *const c_char) -> *mut c_void;
    fn heya_background_activity(active: c_int);
    fn heya_window_leave_full_screen(view: *mut c_void, left: extern "C" fn()) -> c_int;
    fn heya_login_launch_watch(launched: extern "C" fn());
    fn heya_login_item(wanted: c_int) -> c_int;
    fn heya_application_events(reopen: extern "C" fn(), quit: extern "C" fn());
}

/// The icon's pixels: 18 points on a Retina menu bar.
const SIDE: u32 = 36;

#[derive(Default)]
struct Tray {
    /// Set once the icon may appear; tests and automated runs never do.
    attached: Option<(slint::Weak<AppWindow>, presentation_window_state::State)>,
    /// "Keep running when the window closes".
    wanted: bool,
    notifications: bool,
    look: Look,
    /// What the menu bar shows, or None while there is no icon.
    shown: Option<Look>,
}

thread_local!(static TRAY: RefCell<Tray> = RefCell::default());

/// Call before the first window, whose toolkit also observes the launch.
pub fn watch_login_launch() {
    unsafe { heya_login_launch_watch(login_launch) };
}

/// Lets the icon appear, and handles Dock clicks and Quit from now on.
pub fn attach(ui: &AppWindow, window: presentation_window_state::State) {
    TRAY.with_borrow_mut(|tray| tray.attached = Some((ui.as_weak(), window)));
    unsafe { heya_application_events(reopen, quit) };
    sync();
}

/// Applies the settings that concern the icon, adding or removing it.
pub fn set_preferences(_ui: &AppWindow, preferences: &Preferences) {
    TRAY.with_borrow_mut(|tray| {
        tray.wanted = preferences.keep_running;
        tray.notifications = preferences.notifications;
    });
    sync();
}

pub fn set_unread(count: u32) {
    TRAY.with_borrow_mut(|tray| tray.look.unread = count);
    sync();
}

pub fn set_connection(connection: Connection) {
    TRAY.with_borrow_mut(|tray| tray.look.connection = connection);
    sync();
}

/// Whether the icon is in the menu bar, so Heya can run without its window.
/// If the menu bar has no room for it, the Dock still brings the window back.
pub fn is_shown() -> bool {
    TRAY.with_borrow(|tray| tray.wanted && tray.shown.is_some())
}

/// Called when the user closes the window. Returns whether Heya keeps running
/// without it; otherwise it should quit.
pub fn window_closed(ui: &AppWindow) -> bool {
    if !is_shown() {
        return false;
    }
    // Nothing is read while the window is hidden.
    ui.set_read_window_active(false);
    unsafe { heya_background_activity(1) };
    true
}

/// Whether a closing window must leave full screen first. It then closes by
/// itself.
pub fn leaves_full_screen(ui: &AppWindow) -> bool {
    is_shown()
        && ui.window().with_winit_window(|window| {
            let handle = window.window_handle().ok().map(|handle| handle.as_raw());
            let Some(RawWindowHandle::AppKit(handle)) = handle else {
                return false;
            };
            unsafe { heya_window_leave_full_screen(handle.ns_view.as_ptr(), left_full_screen) != 0 }
        }) == Some(true)
}

/// Closes the window, or never shows it if it does not exist yet.
pub fn hide(ui: &AppWindow) {
    if window_closed(ui) {
        let _ = ui.hide();
    }
}

/// Shows the window if it is hidden.
pub fn reveal(ui: &AppWindow) {
    if ui.window().is_visible() || ui.show().is_err() {
        return;
    }
    unsafe { heya_background_activity(0) };
    let window = TRAY.with_borrow(|tray| tray.attached.as_ref().map(|(_, w)| w.clone()));
    // Restores the saved frame if the window has not been on screen yet.
    if let Some(window) = window {
        window.shown(ui);
    }
}

/// Removes the icon when Heya quits.
pub fn remove() {
    TRAY.with_borrow_mut(|tray| *tray = Tray::default());
    unsafe {
        heya_status_item_remove();
        heya_background_activity(0);
    }
}

/// Brings the menu bar in line with the settings and the latest look.
fn sync() {
    TRAY.with_borrow_mut(|tray| {
        if tray.attached.is_none() {
            return;
        }
        if !tray.wanted {
            if tray.shown.take().is_some() {
                unsafe { heya_status_item_remove() };
            }
        } else if tray.shown != Some(tray.look) && show(tray.look).is_some() {
            tray.shown = Some(tray.look);
        }
    });
}

fn show(look: Look) -> Option<()> {
    let png = tray::draw(look, SIDE)?.encode(None, skia_safe::EncodedImageFormat::PNG, None)?;
    let tooltip = text(&tooltip(look));
    let png = png.as_bytes();
    let shown =
        unsafe { heya_status_item_show(png.as_ptr(), png.len(), tooltip.as_ptr(), fill, choose) };
    (shown != 0).then_some(())
}

/// Heya's name, then its status.
fn tooltip(look: Look) -> String {
    let mut lines = vec!["Heya".to_owned()];
    lines.extend(tray::status(look));
    lines.join("\n")
}

fn text(value: &str) -> CString {
    CString::new(value).expect("Heya's own texts contain no NUL bytes")
}

/// The menu is opening.
extern "C" fn fill(menu: *mut c_void) {
    let notifications = TRAY.with_borrow(|tray| tray.notifications);
    let paused = crate::notifications::paused_until(chrono::Utc::now().timestamp());
    let add = |menu, command: u32, title: &str| unsafe {
        heya_status_menu_item(menu, command, text(title).as_ptr());
    };
    for entry in tray::menu(notifications, paused) {
        match entry {
            Entry::Item(command, label) => add(menu, command as u32, label),
            Entry::Note(note) => add(menu, 0, &note),
            Entry::Separator => unsafe { heya_status_menu_separator(menu) },
            Entry::Submenu(label, items) => {
                let submenu = unsafe { heya_status_menu_submenu(menu, text(label).as_ptr()) };
                for (command, label) in items {
                    add(submenu, command as u32, label);
                }
            }
        }
    }
}

fn window() -> Option<slint::Weak<AppWindow>> {
    TRAY.with_borrow(|tray| tray.attached.as_ref().map(|(ui, _)| ui.clone()))
}

extern "C" fn choose(id: u32) {
    if let (Some(ui), Some(command)) = (window(), Command::from_id(id as usize)) {
        tray::act(&ui, command);
    }
}

/// The Dock icon was clicked, or Heya opened again, without a visible window.
extern "C" fn reopen() {
    choose(Command::Open as u32);
}

/// Quit from the application menu, the Dock or another application.
extern "C" fn quit() {
    choose(Command::Quit as u32);
}

extern "C" fn left_full_screen() {
    if let Some(ui) = window() {
        let _ = ui.upgrade_in_event_loop(|ui| hide(&ui));
    }
}

/// macOS started Heya at login. The window does not exist yet.
extern "C" fn login_launch() {
    if let Some(ui) = window().and_then(|ui| ui.upgrade()) {
        hide(&ui);
    }
}

/// Opens this application at login, or not. macOS opens the bundle itself, so
/// the program's path is not needed. It asks macOS's service and may block.
pub fn apply_login_item(program: Option<&std::path::Path>) -> Option<()> {
    (unsafe { heya_login_item(c_int::from(program.is_some())) } != 0).then_some(())
}

#[cfg(test)]
#[path = "macos_tray_tests.rs"]
pub(crate) mod tests;
