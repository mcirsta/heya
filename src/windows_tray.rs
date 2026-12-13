//! Heya's notification-area icon on Windows, shown while "Keep running when
//! the window closes" is on. `tray` decides what it shows and what its menu
//! does. Also starts Heya at login through the per-user Run key.
//!
//! Everything here runs on the UI thread. The icon's hidden window receives
//! the shell's callbacks through winit's message loop; it defers work on the
//! Slint window to the event loop and never holds its state while calling
//! the shell, which can deliver messages to it re-entrantly.
// SAFETY: the calls take this module's own window, menus and icons, created
// and destroyed on the UI thread, and stack buffers that outlive each call.
#![allow(unsafe_code)]

use crate::{
    AppWindow,
    preferences::Preferences,
    tray::{self, Command, Connection, Entry, Look},
};
use slint::{ComponentHandle, winit_031::WinitWindowAccessor};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicU32, Ordering},
};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::{
            LibraryLoader::GetModuleHandleW,
            Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW},
        },
        UI::{
            Shell::{
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO,
                NIIF_RESPECT_QUIET_TIME, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_MESSAGE,
                NOTIFYICONDATAW, Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, GetCursorPos,
                GetSystemMetrics, HICON, LR_DEFAULTCOLOR, MF_GRAYED, MF_POPUP, MF_SEPARATOR,
                MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
                SetForegroundWindow, SetMenuDefaultItem, TPM_NONOTIFY, TPM_RETURNCMD,
                TPM_RIGHTBUTTON, TrackPopupMenuEx, WINDOW_EX_STYLE, WM_APP, WM_LBUTTONUP, WM_NULL,
                WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

/// The message the shell sends for clicks and keys on the icon.
const CALLBACK: u32 = WM_APP + 1;
const ICON_ID: u32 = 1;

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
    if let Some((window, look)) = hint
        && notify(NIM_MODIFY, window, None, &tooltip(look), Some(tray::HINT))
    {
        ui.invoke_preference_changed("tray_hint_shown".into(), 1);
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
    // Closing cleared the read check's focus. Windows reports focus again
    // only if it changed, so ask the window: a chat open in front of the
    // user is then marked read without switching away and back.
    let focused = ui
        .window()
        .with_winit_window(|window| window.has_focus())
        .unwrap_or(false);
    ui.set_read_window_active(focused);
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

/// The icon's tooltip: Heya's name, then its status.
fn tooltip(look: Look) -> String {
    let mut lines = vec!["Heya".to_owned()];
    lines.extend(tray::status(look));
    lines.join("\n")
}

/// The icon as a `side`-pixel PNG.
fn draw(look: Look, side: u32) -> Option<Vec<u8>> {
    let image = tray::draw(look, side)?;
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
        // The original callback format: lParam is the mouse message. The
        // newer one (NIM_SETVERSION 4) timed out on a Windows 10 desktop and
        // left the icon sending these anyway.
        match lparam.0 as u32 {
            WM_LBUTTONUP => act(Command::Open),
            WM_RBUTTONUP => {
                let mut point = POINT::default();
                if unsafe { GetCursorPos(&mut point) }.is_ok()
                    && let Some(command) = menu(window, point.x, point.y)
                {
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
fn menu(window: HWND, x: i32, y: i32) -> Option<Command> {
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
        for entry in tray::menu(notifications, paused) {
            let _ = match entry {
                Entry::Item(command, label) => {
                    AppendMenuW(menu, MF_STRING, command as usize, &HSTRING::from(label))
                }
                Entry::Note(text) => {
                    AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, &HSTRING::from(text))
                }
                Entry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
                Entry::Submenu(label, items) => CreatePopupMenu().and_then(|submenu| {
                    for (command, label) in items {
                        let label = HSTRING::from(label);
                        let _ = AppendMenuW(submenu, MF_STRING, command as usize, &label);
                    }
                    AppendMenuW(menu, MF_POPUP, submenu.0 as usize, &HSTRING::from(label))
                }),
            };
        }
        let _ = SetMenuDefaultItem(menu, Command::Open as u32, 0);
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
        usize::try_from(chosen.0).ok().and_then(Command::from_id)
    }
}

/// Runs a menu command from the event loop, outside the shell's callback.
fn act(command: Command) {
    let ui = TRAY
        .try_with(|tray| {
            tray.try_borrow()
                .ok()
                .and_then(|tray| tray.as_ref().map(|t| t.ui.clone()))
        })
        .ok()
        .flatten();
    if let Some(ui) = ui {
        tray::act(&ui, command);
    }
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

/// Starts `program` at login, or nothing.
pub fn apply_login_item(program: Option<&std::path::Path>) -> Option<()> {
    let command = program.map(|program| format!("\"{}\" --background", program.display()));
    set_login_item(RUN, command.as_deref()).ok()
}

#[cfg(test)]
#[path = "windows_tray_tests.rs"]
mod tests;
