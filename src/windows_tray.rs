//! Heya's notification-area icon on Windows, shown while "Keep running when
//! the window closes" is on. It shows the unread-chat count and whether Heya
//! is connected, reopens the window on a click, and its menu pauses
//! notifications or quits Heya. Also starts Heya at login through the
//! per-user Run key.
//!
//! Everything here runs on the UI thread. The icon's hidden window receives
//! the shell's callbacks through winit's message loop; it defers work on the
//! Slint window to the event loop and never holds its state while calling
//! the shell, which can deliver messages to it re-entrantly.
// SAFETY: the calls take this module's own window, menus and icons, created
// and destroyed on the UI thread, and stack buffers that outlive each call.
#![allow(unsafe_code)]

use crate::{AppWindow, preferences::Preferences};
use skia_safe::{Color, Paint, SamplingOptions, surfaces};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU32, Ordering},
};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        },
        UI::{
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
                NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
                NOTIFY_ICON_MESSAGE, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, GetSystemMetrics, HICON,
                LR_DEFAULTCOLOR, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, PostMessageW,
                RegisterClassW, RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow,
                SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
                WINDOW_EX_STYLE, WM_APP, WM_CONTEXTMENU, WM_NULL, WM_USER, WNDCLASSW,
                WS_OVERLAPPED,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

/// The message the shell sends for clicks and keys on the icon.
const CALLBACK: u32 = WM_APP + 1;
/// NIN_SELECT and NIN_KEYSELECT: a click, or Enter or Space on the icon.
const SELECT: u32 = WM_USER;
const KEY_SELECT: u32 = WM_USER + 1;
const ICON_ID: u32 = 1;

const OPEN: usize = 1;
const PAUSE_HOUR: usize = 2;
const PAUSE_EIGHT_HOURS: usize = 3;
const NOTIFICATIONS_OFF: usize = 4;
const RESUME: usize = 5;
const QUIT: usize = 6;

/// The connection as the icon shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Connecting,
    Connected,
    /// Disconnected, stopped or failed.
    Offline,
    /// Waiting for a QR code to be scanned, or needing to be linked again.
    Unlinked,
}

impl Connection {
    /// From the window's connection state (live_presentation::publish).
    pub fn from_state(state: i32, relink: bool) -> Self {
        match state {
            5 => Self::Connected,
            _ if relink => Self::Unlinked,
            3 | 4 => Self::Unlinked,
            0..=2 | 6 => Self::Connecting,
            _ => Self::Offline,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Look {
    unread: u32,
    connection: Connection,
}

struct Tray {
    ui: slint::Weak<AppWindow>,
    /// The hidden window that receives the icon's callbacks.
    window: Option<HWND>,
    /// "Keep running when the window closes".
    wanted: bool,
    notifications: bool,
    hint_shown: bool,
    look: Look,
    /// What the shell shows, or None while there is no icon.
    shown: Option<Look>,
}

/// Finishes the window's first appearance after a hidden start.
type FirstShow = Box<dyn FnOnce(&AppWindow)>;

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
    static FIRST_SHOW: RefCell<Option<FirstShow>> = const { RefCell::new(None) };
}
/// Explorer broadcasts this after it restarts; the icon must be added again.
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

/// Applies the settings that concern the icon, adding or removing it.
pub fn set_preferences(ui: &AppWindow, preferences: &Preferences) {
    TRAY.with_borrow_mut(|tray| {
        let tray = tray.get_or_insert_with(|| Tray {
            ui: ui.as_weak(),
            window: None,
            wanted: false,
            notifications: true,
            hint_shown: false,
            look: Look::default(),
            shown: None,
        });
        tray.wanted = preferences.keep_running;
        tray.notifications = preferences.notifications;
        tray.hint_shown = preferences.tray_hint_shown;
    });
    sync();
}

pub fn set_unread(count: u32) {
    update(|look| look.unread = count);
}

pub fn set_connection(connection: Connection) {
    update(|look| look.connection = connection);
}

fn update(change: impl FnOnce(&mut Look)) {
    let changed = TRAY.with_borrow_mut(|tray| {
        let Some(tray) = tray else { return false };
        let before = tray.look;
        change(&mut tray.look);
        tray.look != before
    });
    if changed {
        sync();
    }
}

/// Whether the icon is in the notification area, so Heya can run without
/// its window.
pub fn is_shown() -> bool {
    TRAY.with_borrow(|tray| tray.as_ref().is_some_and(|t| t.wanted && t.shown.is_some()))
}

/// Called when the user closes the window. Returns whether Heya keeps
/// running in the notification area; otherwise it should quit. The first
/// time, a notification says where Heya went.
pub fn window_closed(ui: &AppWindow) -> bool {
    if !is_shown() {
        return false;
    }
    // Nothing is read while the window is hidden.
    ui.set_read_window_active(false);
    let hint = TRAY.with_borrow(|tray| {
        tray.as_ref()
            .filter(|t| !t.hint_shown)
            .and_then(|t| Some((t.window?, t.look)))
    });
    if let Some((window, look)) = hint {
        let info = (
            "Heya is still running",
            "It keeps receiving messages. Quit Heya from this icon's menu.",
        );
        if notify(NIM_MODIFY, window, None, &tooltip(look), Some(info)) {
            ui.invoke_preference_changed("tray_hint_shown".into(), 1);
        }
    }
    true
}

/// Starting hidden: `finish` runs when the window first appears.
pub fn start_hidden(finish: impl FnOnce(&AppWindow) + 'static) {
    FIRST_SHOW.set(Some(Box::new(finish)));
}

/// Shows the window if it is hidden in the notification area.
pub fn reveal(ui: &AppWindow) {
    if ui.window().is_visible() || ui.show().is_err() {
        return;
    }
    if let Some(finish) = FIRST_SHOW.take() {
        finish(ui);
    }
}

/// Removes the icon and its window when Heya quits.
pub fn remove() {
    let window = TRAY.with_borrow_mut(|tray| {
        let tray = tray.take()?;
        let window = tray.window?;
        Some((window, tray.shown.is_some()))
    });
    if let Some((window, shown)) = window {
        if shown {
            notify(NIM_DELETE, window, None, "", None);
        }
        let _ = unsafe { DestroyWindow(window) };
    }
}

/// Brings the shell's icon in line with the settings and the latest look.
fn sync() {
    enum Step {
        Add(HWND, Look),
        Modify(HWND, Look),
        Delete(HWND),
    }
    // The shell is called outside the borrow: it can deliver messages to the
    // icon's window, whose handler reads this state.
    let step = TRAY.with_borrow_mut(|tray| {
        let tray = tray.as_mut()?;
        if tray.wanted && tray.window.is_none() {
            tray.window = create_window();
        }
        let window = tray.window?;
        match (tray.wanted, tray.shown) {
            (true, None) => Some(Step::Add(window, tray.look)),
            (true, Some(shown)) if shown != tray.look => Some(Step::Modify(window, tray.look)),
            (false, Some(_)) => Some(Step::Delete(window)),
            _ => None,
        }
    });
    let shown = match step {
        None => return,
        Some(Step::Delete(window)) => {
            notify(NIM_DELETE, window, None, "", None);
            None
        }
        Some(Step::Add(window, look) | Step::Modify(window, look)) => {
            let adding = matches!(step, Some(Step::Add(..)));
            let Some(icon) = icon(look) else { return };
            let action = if adding { NIM_ADD } else { NIM_MODIFY };
            let done = notify(action, window, Some(icon), &tooltip(look), None);
            let _ = unsafe { DestroyIcon(icon) };
            if !done {
                // Explorer may not be running yet; TaskbarCreated retries.
                return;
            }
            if adding {
                let mut data = data(window);
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
            }
            Some(look)
        }
    };
    TRAY.with_borrow_mut(|tray| {
        if let Some(tray) = tray {
            tray.shown = shown;
        }
    });
    // A change that arrived while the shell was busy.
    let behind = TRAY.with_borrow(|tray| {
        tray.as_ref()
            .is_some_and(|t| t.wanted != t.shown.is_some() || t.shown.is_some_and(|s| s != t.look))
    });
    if behind && shown.is_some() {
        sync();
    }
}

fn create_window() -> Option<HWND> {
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance.into(),
        lpszClassName: w!("HeyaNotificationArea"),
        ..Default::default()
    };
    // Zero when already registered by an earlier window, which is fine.
    unsafe { RegisterClassW(&class) };
    TASKBAR_CREATED.store(
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        Ordering::Relaxed,
    );
    // A hidden top-level window: message-only windows miss TaskbarCreated.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("HeyaNotificationArea"),
            w!("Heya"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .ok()
}

fn data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: ICON_ID,
        ..Default::default()
    }
}

fn copy(text: &str, into: &mut [u16]) {
    let wide: Vec<u16> = text.encode_utf16().take(into.len() - 1).collect();
    into[..wide.len()].copy_from_slice(&wide);
    into[wide.len()] = 0;
}

fn notify(
    action: NOTIFY_ICON_MESSAGE,
    window: HWND,
    icon: Option<HICON>,
    tip: &str,
    info: Option<(&str, &str)>,
) -> bool {
    let mut data = data(window);
    if action != NIM_DELETE {
        data.uFlags = NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK;
        copy(tip, &mut data.szTip);
    }
    if let Some(icon) = icon {
        data.uFlags |= NIF_ICON;
        data.hIcon = icon;
    }
    if let Some((title, text)) = info {
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
        copy(title, &mut data.szInfoTitle);
        copy(text, &mut data.szInfo);
    }
    unsafe { Shell_NotifyIconW(action, &data) }.as_bool()
}

/// The icon's tooltip: Heya's name, the unread chats and any connection
/// problem. Never chat names or message text.
fn tooltip(look: Look) -> String {
    let mut text = String::from("Heya");
    match look.unread {
        0 => {}
        1 => text.push_str("\n1 unread chat"),
        count => text.push_str(&format!("\n{count} unread chats")),
    }
    text.push_str(match look.connection {
        Connection::Connected => "",
        Connection::Connecting => "\nConnecting…",
        Connection::Offline => "\nOffline",
        Connection::Unlinked => "\nNot linked to a phone",
    });
    text
}

/// The count on the small icon, which has room for one digit.
fn label(count: u32) -> String {
    if count > 9 {
        "9+".into()
    } else {
        count.to_string()
    }
}

/// A `side`-pixel PNG: Heya's icon, grey while not connected, with the
/// unread count in its lower right corner.
fn draw(look: Look, side: u32) -> Option<Vec<u8>> {
    static ICONS: [(u32, &[u8]); 3] = [
        (
            16,
            include_bytes!("../packaging/macos/Heya.iconset/icon_16x16.png"),
        ),
        (
            32,
            include_bytes!("../packaging/macos/Heya.iconset/icon_32x32.png"),
        ),
        (
            64,
            include_bytes!("../packaging/macos/Heya.iconset/icon_32x32@2x.png"),
        ),
    ];
    let source = ICONS
        .iter()
        .find(|(edge, _)| *edge >= side)
        .unwrap_or(&ICONS[2])
        .1;
    let base = skia_safe::Image::from_encoded(skia_safe::Data::new_copy(source))?;
    let edge = i32::try_from(side).ok()?;
    let mut surface = surfaces::raster_n32_premul((edge, edge))?;
    let canvas = surface.canvas();
    canvas.clear(Color::TRANSPARENT);
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    if look.connection != Connection::Connected {
        // Luminance into every channel, at reduced opacity.
        #[rustfmt::skip]
        let grey = [
            0.2126, 0.7152, 0.0722, 0., 0.,
            0.2126, 0.7152, 0.0722, 0., 0.,
            0.2126, 0.7152, 0.0722, 0., 0.,
            0., 0., 0., 0.6, 0.,
        ];
        paint.set_color_filter(skia_safe::color_filters::matrix_row_major(&grey, None));
    }
    let bounds = skia_safe::Rect::from_wh(side as f32, side as f32);
    canvas.draw_image_rect_with_sampling_options(
        &base,
        None,
        bounds,
        SamplingOptions::from(skia_safe::CubicResampler::mitchell()),
        &paint,
    );
    if look.unread > 0 {
        let radius = side as f32 * 0.34;
        let center = side as f32 - radius;
        // A transparent gap separates the count from the icon's own teal.
        let mut gap = Paint::default();
        gap.set_anti_alias(true);
        gap.set_blend_mode(skia_safe::BlendMode::Clear);
        let width = (side as f32 / 12.).max(1.);
        canvas.draw_circle((center, center), radius + width, &gap);
        crate::windows_taskbar::draw_count(canvas, (center, center), radius, &label(look.unread))?;
    }
    let image = surface.image_snapshot();
    let pixels = image.encode(None, skia_safe::EncodedImageFormat::PNG, None)?;
    Some(pixels.as_bytes().to_vec())
}

fn icon(look: Look) -> Option<HICON> {
    let side = u32::try_from(unsafe { GetSystemMetrics(SM_CXSMICON) })
        .ok()
        .filter(|side| (16..=256).contains(side))
        .unwrap_or(16);
    let png = draw(look, side)?;
    let edge = side as i32;
    unsafe { CreateIconFromResourceEx(&png, true, 0x0003_0000, edge, edge, LR_DEFAULTCOLOR) }.ok()
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == CALLBACK {
        match lparam.0 as u32 & 0xffff {
            SELECT | KEY_SELECT => act(OPEN),
            WM_CONTEXTMENU => {
                // Version 4 passes the anchor point in wParam.
                let x = (wparam.0 & 0xffff) as u16 as i16 as i32;
                let y = ((wparam.0 >> 16) & 0xffff) as u16 as i16 as i32;
                if let Some(command) = menu(window, x, y) {
                    act(command);
                }
            }
            _ => {}
        }
        return LRESULT(0);
    }
    let created = TASKBAR_CREATED.load(Ordering::Relaxed);
    if created != 0 && message == created {
        let restarted = TRAY
            .try_with(|tray| {
                tray.try_borrow_mut()
                    .is_ok_and(|mut tray| tray.as_mut().map(|t| t.shown = None).is_some())
            })
            .unwrap_or(false);
        if restarted {
            sync();
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Shows the icon's menu at `x`, `y` and returns the chosen command.
fn menu(window: HWND, x: i32, y: i32) -> Option<usize> {
    let notifications = TRAY
        .try_with(|tray| {
            tray.try_borrow()
                .ok()
                .and_then(|tray| tray.as_ref().map(|t| t.notifications))
        })
        .ok()
        .flatten()?;
    let paused = crate::notifications::paused_until(chrono::Utc::now().timestamp());
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let _ = AppendMenuW(menu, MF_STRING, OPEN, w!("Open Heya"));
        let _ = SetMenuDefaultItem(menu, OPEN as u32, 0);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        if notifications && paused.is_none() {
            if let Ok(pause) = CreatePopupMenu() {
                let _ = AppendMenuW(pause, MF_STRING, PAUSE_HOUR, w!("For 1 hour"));
                let _ = AppendMenuW(pause, MF_STRING, PAUSE_EIGHT_HOURS, w!("For 8 hours"));
                let _ = AppendMenuW(
                    pause,
                    MF_STRING,
                    NOTIFICATIONS_OFF,
                    w!("Until I turn them back on"),
                );
                let _ = AppendMenuW(menu, MF_POPUP, pause.0 as usize, w!("Pause notifications"));
            }
        } else {
            let state = match paused.and_then(|until| chrono::DateTime::from_timestamp(until, 0)) {
                Some(until) if notifications => format!(
                    "Notifications paused until {}",
                    until.with_timezone(&chrono::Local).format("%H:%M")
                ),
                _ => "Notifications are off".into(),
            };
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(state));
            let _ = AppendMenuW(menu, MF_STRING, RESUME, w!("Resume notifications"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, QUIT, w!("Quit Heya"));
        // Without this the menu does not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
            x,
            y,
            window,
            None,
        );
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        // Also destroys the submenu.
        let _ = DestroyMenu(menu);
        usize::try_from(chosen.0)
            .ok()
            .filter(|&command| command != 0)
    }
}

/// Runs a menu command from the event loop, outside the shell's callback.
fn act(command: usize) {
    let now = chrono::Utc::now().timestamp();
    match command {
        PAUSE_HOUR => return crate::notifications::pause_until(now + 3600),
        PAUSE_EIGHT_HOURS => return crate::notifications::pause_until(now + 8 * 3600),
        _ => {}
    }
    let Some(ui) = TRAY
        .try_with(|tray| {
            tray.try_borrow()
                .ok()
                .and_then(|tray| tray.as_ref().map(|t| t.ui.clone()))
        })
        .ok()
        .flatten()
    else {
        return;
    };
    let _ = ui.upgrade_in_event_loop(move |ui| match command {
        OPEN => {
            crate::whatsapp_link::receive(&ui, None, true);
        }
        NOTIFICATIONS_OFF => {
            crate::notifications::pause_until(0);
            ui.invoke_preference_changed("notifications".into(), 0);
        }
        RESUME => {
            crate::notifications::pause_until(0);
            ui.invoke_preference_changed("notifications".into(), 1);
        }
        QUIT => {
            let _ = slint::quit_event_loop();
        }
        _ => {}
    });
}

const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const LOGIN_VALUE: PCWSTR = w!("org.heya.Heya");

/// Sets or removes Heya's value under `key` in HKEY_CURRENT_USER.
fn set_login_item(key: PCWSTR, command: Option<&str>) -> windows::core::Result<()> {
    match command {
        Some(command) => {
            let wide: Vec<u16> = command.encode_utf16().chain([0]).collect();
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key,
                    LOGIN_VALUE,
                    REG_SZ.0,
                    Some(wide.as_ptr().cast()),
                    (wide.len() * 2) as u32,
                )
            }
            .ok()
        }
        None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, LOGIN_VALUE) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            result => result.ok(),
        },
    }
}

/// Stops Heya from starting at login; used when it is uninstalled.
pub fn remove_login_item() {
    let _ = set_login_item(RUN, None);
}

/// Keeps the Run key in line with "Start at login", from startup on, so the
/// entry follows the program if it moves. A failure is shown in Settings.
pub async fn keep_login_item(
    mut preferences: tokio::sync::watch::Receiver<Preferences>,
    ui: slint::Weak<AppWindow>,
) {
    let mut applied = None;
    loop {
        let wanted = preferences.borrow_and_update().start_at_login;
        if applied != Some(wanted) {
            applied = Some(wanted);
            let result = crate::local_worker::run(move || {
                let command = if wanted {
                    let program = std::env::current_exe().map_err(|_| ())?;
                    Some(format!("\"{}\" --background", program.display()))
                } else {
                    None
                };
                set_login_item(RUN, command.as_deref()).map_err(|_| ())
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                let _ = ui.upgrade_in_event_loop(|ui| {
                    ui.set_settings_status(
                        "Windows could not change whether Heya starts at login.".into(),
                    );
                });
            }
        }
        if preferences.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
#[path = "windows_tray_tests.rs"]
mod tests;
