//! The unread-chat count as an overlay icon on Heya's taskbar button. Runs on
//! the UI thread, where winit has initialized COM.
// SAFETY: every call takes a live window handle from Slint on the UI thread
// and owned icons that are destroyed once the taskbar has its own copy.
#![allow(unsafe_code)]

use crate::{AppWindow, tray::draw_count};
use skia_safe::{Color, surfaces};
use slint::ComponentHandle;
use slint::winit_031::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use std::{
    cell::RefCell,
    sync::atomic::{AtomicIsize, AtomicU32, Ordering},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::{ITaskbarList3, TaskbarList},
            WindowsAndMessaging::{
                CallWindowProcW, CreateIconFromResourceEx, DestroyIcon, GWLP_WNDPROC,
                GetSystemMetrics, HICON, LR_DEFAULTCOLOR, RegisterWindowMessageW, SM_CXSMICON,
                SetWindowLongPtrW, WNDPROC,
            },
        },
    },
    core::{HSTRING, PCWSTR, w},
};

struct Badge {
    taskbar: ITaskbarList3,
    window: HWND,
    state: State,
}

thread_local!(static BADGE: RefCell<Option<Badge>> = const { RefCell::new(None) });

fn window(ui: &AppWindow) -> Option<HWND> {
    ui.window()
        .with_winit_window(|window| match window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
            _ => None,
        })
        .flatten()
}

/// The text shown for `count` unread chats.
fn label(count: u32) -> String {
    if count > 99 {
        "99+".into()
    } else {
        count.to_string()
    }
}

/// A `side`-pixel PNG: the count in white on an accent circle.
fn draw(count: u32, side: u32) -> Option<Vec<u8>> {
    let edge = i32::try_from(side).ok()?;
    let mut surface = surfaces::raster_n32_premul((edge, edge))?;
    surface.canvas().clear(Color::TRANSPARENT);
    let middle = side as f32 / 2.;
    draw_count(surface.canvas(), (middle, middle), middle, &label(count))?;
    let image = surface.image_snapshot();
    let pixels = image.encode(None, skia_safe::EncodedImageFormat::PNG, None)?;
    Some(pixels.as_bytes().to_vec())
}

fn icon(count: u32) -> Option<HICON> {
    let side = u32::try_from(unsafe { GetSystemMetrics(SM_CXSMICON) })
        .ok()
        .filter(|side| (16..=256).contains(side))
        .unwrap_or(16);
    let png = draw(count, side)?;
    let edge = side as i32;
    unsafe { CreateIconFromResourceEx(&png, true, 0x0003_0000, edge, edge, LR_DEFAULTCOLOR) }.ok()
}

/// Shows `count` on the taskbar button, or nothing for zero. A failure leaves
/// the previous state, so the next change tries again.
///
/// Windows drops the overlay whenever it recreates the button: each time the
/// window comes back from the notification area, and after Explorer restarts.
/// It then sends `TaskbarButtonCreated`, and the wanted count is shown again.
pub fn set_badge(ui: &AppWindow, count: u32) {
    let Some(hwnd) = window(ui) else { return };
    BADGE.with_borrow_mut(|badge| {
        if badge.is_none() {
            let Ok(taskbar) = (unsafe {
                CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            }) else {
                return;
            };
            if unsafe { taskbar.HrInit() }.is_err() {
                return;
            }
            watch_button(hwnd);
            *badge = Some(Badge {
                taskbar,
                window: hwnd,
                state: State::default(),
            });
        }
        let Some(badge) = badge else { return };
        badge.state.wanted = count;
        badge.apply();
    });
}

/// The count Heya wants on the button and the one Windows last accepted.
#[derive(Default)]
struct State {
    shown: u32,
    wanted: u32,
}

impl State {
    /// The count to send, if the button doesn't show it already.
    fn due(&self) -> Option<u32> {
        (self.shown != self.wanted).then_some(self.wanted)
    }

    /// A new button starts without an overlay.
    fn button_created(&mut self) {
        self.shown = 0;
    }
}

impl Badge {
    fn apply(&mut self) {
        let Some(count) = self.state.due() else {
            return;
        };
        let shown = if count == 0 {
            unsafe {
                self.taskbar
                    .SetOverlayIcon(self.window, HICON::default(), PCWSTR::null())
            }
        } else {
            let Some(icon) = icon(count) else { return };
            let description = HSTRING::from(if count == 1 {
                "1 unread chat".to_owned()
            } else {
                format!("{count} unread chats")
            });
            let shown = unsafe { self.taskbar.SetOverlayIcon(self.window, icon, &description) };
            let _ = unsafe { DestroyIcon(icon) };
            shown
        };
        if shown.is_ok() {
            self.state.shown = count;
        }
    }
}

static BUTTON_CREATED: AtomicU32 = AtomicU32::new(0);
static PREVIOUS: AtomicIsize = AtomicIsize::new(0);

/// Chains a window procedure in front of winit's to see `TaskbarButtonCreated`.
fn watch_button(hwnd: HWND) {
    if PREVIOUS.load(Ordering::Relaxed) != 0 {
        return;
    }
    let message = unsafe { RegisterWindowMessageW(w!("TaskbarButtonCreated")) };
    if message == 0 {
        return;
    }
    BUTTON_CREATED.store(message, Ordering::Relaxed);
    let previous =
        unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, button_watch as *const () as isize) };
    PREVIOUS.store(previous, Ordering::Relaxed);
}

unsafe extern "system" fn button_watch(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == BUTTON_CREATED.load(Ordering::Relaxed) {
        button_created();
    }
    let previous = PREVIOUS.load(Ordering::Relaxed);
    // SAFETY: PREVIOUS holds the procedure this one replaced. Both were set on
    // the window's own thread, which dispatched no message in between.
    let previous: WNDPROC = unsafe { std::mem::transmute(previous) };
    unsafe { CallWindowProcW(previous, hwnd, message, wparam, lparam) }
}

fn button_created() {
    #[cfg(test)]
    tests::CREATED.set(tests::CREATED.get() + 1);
    // Setting the overlay may send messages to this window; a nested call
    // finds the badge borrowed and only forwards them.
    BADGE.with(|badge| {
        if let Ok(mut badge) = badge.try_borrow_mut()
            && let Some(badge) = badge.as_mut()
        {
            // A restarted Explorer has a new taskbar to find.
            let _ = unsafe { badge.taskbar.HrInit() };
            badge.state.button_created();
            badge.apply();
        }
    });
}

#[cfg(test)]
#[path = "windows_taskbar_tests.rs"]
mod tests;
