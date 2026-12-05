//! The unread-chat count as an overlay icon on Heya's taskbar button. Runs on
//! the UI thread, where winit has initialized COM.
// SAFETY: every call takes a live window handle from Slint on the UI thread
// and owned icons that are destroyed once the taskbar has its own copy.
#![allow(unsafe_code)]

use crate::AppWindow;
use skia_safe::{Color, Font, FontMgr, Paint, surfaces};
use slint::ComponentHandle;
use slint::winit_031::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use std::cell::RefCell;
use windows::{
    Win32::{
        Foundation::HWND,
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{
            Shell::{ITaskbarList3, TaskbarList},
            WindowsAndMessaging::{
                CreateIconFromResourceEx, DestroyIcon, GetSystemMetrics, HICON, LR_DEFAULTCOLOR,
                SM_CXSMICON,
            },
        },
    },
    core::{HSTRING, PCWSTR},
};

/// Heya's light-theme accent, legible on light and dark taskbars.
const BACKGROUND: Color = Color::from_rgb(0x00, 0x80, 0x69);

struct Badge {
    taskbar: ITaskbarList3,
    shown: u32,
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

/// `text` in bold white, fitted inside an accent circle. Shared with the
/// notification-area icon (windows_tray.rs).
pub(crate) fn draw_count(
    canvas: &skia_safe::Canvas,
    center: (f32, f32),
    radius: f32,
    text: &str,
) -> Option<()> {
    static INTER: &[u8] = include_bytes!("../ui/assets/InterVariable.ttf");
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_color(BACKGROUND);
    canvas.draw_circle(center, radius, &paint);
    let typeface = FontMgr::new().new_from_data(skia_safe::Data::new_copy(INTER), None)?;
    let mut font = Font::from_typeface(typeface, radius * 1.44);
    font.set_embolden(true);
    let (width, _) = font.measure_str(text, None);
    let room = radius * 1.6;
    if width > room {
        font.set_size(font.size() * room / width);
    }
    let (width, bounds) = font.measure_str(text, None);
    paint.set_color(Color::WHITE);
    let origin = (center.0 - width / 2., center.1 - bounds.center_y());
    canvas.draw_str(text, origin, &font, &paint);
    Some(())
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
            *badge = Some(Badge { taskbar, shown: 0 });
        }
        let Some(badge) = badge else { return };
        if badge.shown == count {
            return;
        }
        let shown = if count == 0 {
            unsafe {
                badge
                    .taskbar
                    .SetOverlayIcon(hwnd, HICON::default(), PCWSTR::null())
            }
        } else {
            let Some(icon) = icon(count) else { return };
            let description = HSTRING::from(if count == 1 {
                "1 unread chat".to_owned()
            } else {
                format!("{count} unread chats")
            });
            let shown = unsafe { badge.taskbar.SetOverlayIcon(hwnd, icon, &description) };
            let _ = unsafe { DestroyIcon(icon) };
            shown
        };
        if shown.is_ok() {
            badge.shown = count;
        }
    });
}

#[cfg(test)]
#[path = "windows_taskbar_tests.rs"]
mod tests;
