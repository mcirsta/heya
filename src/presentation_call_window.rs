//! A connected or ringing outgoing video call in a window of its own, so the
//! chats stay usable. Only where `AudioCall.separate` is set, for now macOS;
//! elsewhere the call covers the main window. Runs on the UI thread.
//!
//! The main window's `AudioCall` remains the call's state; this window shows a
//! copy, because every Slint window has its own globals.
#![cfg_attr(target_os = "macos", allow(unsafe_code))]
use crate::{
    AppWindow,
    call_video::Frames,
    ui::{AudioCall, CallVideo, CallWindow, Theme},
};
use slint::ComponentHandle;
use std::cell::RefCell;

struct Open {
    window: CallWindow,
    connected: bool,
}
thread_local!(static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) });

fn current() -> Option<CallWindow> {
    OPEN.with_borrow(|open| open.as_ref().map(|open| open.window.clone_strong()))
}

/// Opens, refreshes or closes the window after the main window's state changed.
pub fn update(ui: &AppWindow) {
    let call = ui.global::<AudioCall>();
    if call.get_windowed() {
        if current().is_none()
            && let Err(error) = open(ui)
        {
            eprintln!("Heya: the call window could not open: {error}");
            // Show this call in the main window instead.
            call.set_separate(false);
            return;
        }
        OPEN.with_borrow_mut(|open| {
            if let Some(open) = open {
                open.connected |= call.get_phase() == 5;
                copy(&call, &open.window.global::<AudioCall>());
            }
        });
        return;
    }
    if call.get_phase() != 6 {
        call.set_finished(false);
    }
    let Some(open) = OPEN.take() else { return };
    close(open.window);
    // Nothing to report after a conversation that ended normally.
    if call.get_phase() == 6 && call.get_error().is_empty() && open.connected {
        call.set_finished(true);
        call.invoke_action(5);
        // The controls were busy: let the user dismiss it.
        if !call.get_error().is_empty() {
            call.set_finished(false);
        }
    }
}

/// Closes the window when Heya quits, while the toolkit still runs.
pub fn quit() {
    if let Some(open) = OPEN.take() {
        native::save(&open.window);
        let _ = open.window.hide();
    }
    LEAVING.take();
}

/// Whether the frames went to the call's own window.
pub fn publish_video(frames: &Frames) -> bool {
    let Some(window) = current() else {
        return false;
    };
    crate::presentation_calling::show_frames(&window.global::<CallVideo>(), frames);
    true
}

pub fn set_avatar(image: &slint::Image) {
    if let Some(window) = current() {
        window.global::<AudioCall>().set_avatar(image.clone());
    }
}

/// Brings the window back in front of the others.
pub fn raise() {
    if let Some(window) = current() {
        if !window.window().is_visible() {
            let _ = window.show();
        }
        native::raise(&window);
    }
}

fn copy(from: &AudioCall, to: &AudioCall) {
    to.set_title(from.get_title());
    to.set_initials(from.get_initials());
    to.set_time(from.get_time());
    to.set_error(from.get_error());
    to.set_muted(from.get_muted());
    to.set_can_mute(from.get_can_mute());
    to.set_camera_busy(from.get_camera_busy());
    to.set_video(from.get_video());
    to.set_phase(from.get_phase());
}

fn open(ui: &AppWindow) -> Result<(), slint::PlatformError> {
    let window = CallWindow::new()?;
    window
        .global::<Theme>()
        .set_font_family(ui.global::<Theme>().get_font_family());
    let call = window.global::<AudioCall>();
    call.set_avatar(ui.global::<AudioCall>().get_avatar());
    copy(&ui.global::<AudioCall>(), &call);
    let weak = ui.as_weak();
    call.on_action(move |action| {
        if let Some(ui) = weak.upgrade() {
            ui.global::<AudioCall>().invoke_action(action);
        }
    });
    // The main window held the pictures while the call was being prepared.
    let (held, video) = (ui.global::<CallVideo>(), window.global::<CallVideo>());
    video.set_local(held.get_local());
    video.set_local_number(held.get_local_number());
    video.set_remote(held.get_remote());
    video.set_remote_number(held.get_remote_number());
    video.set_camera_on(held.get_camera_on());
    video.set_peer_on(held.get_peer_on());
    held.set_local(Default::default());
    held.set_remote(Default::default());
    let weak = ui.as_weak();
    let closing = window.as_weak();
    window.window().on_close_requested(move || {
        if let Some(ui) = weak.upgrade() {
            ui.global::<AudioCall>().invoke_action(3);
        }
        if let Some(window) = closing.upgrade() {
            native::save(&window);
            if native::leaves_full_screen(&window) {
                return slint::CloseRequestResponse::KeepWindowShown;
            }
        }
        slint::CloseRequestResponse::HideWindow
    });
    window.show()?;
    native::prepare(&window);
    OPEN.set(Some(Open {
        window,
        connected: false,
    }));
    Ok(())
}

fn close(window: CallWindow) {
    if window.window().is_visible() {
        native::save(&window);
        if native::leaves_full_screen(&window) {
            // It hides once macOS has left full screen.
            LEAVING.set(Some(window));
            return;
        }
        let _ = window.hide();
    }
}

thread_local!(static LEAVING: RefCell<Option<CallWindow>> = const { RefCell::new(None) });

#[cfg(target_os = "macos")]
mod native {
    use super::*;
    use slint::winit_031::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    use std::ffi::{c_int, c_void};
    // SAFETY: each call is synchronous, on the main thread, with a live NSView.
    unsafe extern "C" {
        fn heya_call_window_prepare(view: *mut c_void, size: *mut f64) -> c_int;
        fn heya_call_window_save(view: *mut c_void);
        fn heya_call_window_raise(view: *mut c_void);
        fn heya_window_leave_full_screen(view: *mut c_void, left: extern "C" fn()) -> c_int;
    }
    fn with_view<T>(window: &CallWindow, act: impl FnOnce(*mut c_void) -> T) -> Option<T> {
        window
            .window()
            .with_winit_window(|native| match native.window_handle().ok()?.as_raw() {
                RawWindowHandle::AppKit(handle) => Some(act(handle.ns_view.as_ptr())),
                _ => None,
            })
            .flatten()
    }
    /// Restores the last size and place once the native window exists.
    pub fn prepare(window: &CallWindow) {
        let weak = window.as_weak();
        let _ = slint::spawn_local(async move {
            let Some(window) = weak.upgrade() else { return };
            if window.window().winit_window().await.is_err() {
                return;
            }
            let mut size = [0.; 2];
            let restored = with_view(&window, |view| unsafe {
                heya_call_window_prepare(view, size.as_mut_ptr())
            });
            if restored == Some(1) && size[0] >= 300. && size[1] >= 260. {
                window
                    .window()
                    .set_size(slint::LogicalSize::new(size[0] as f32, size[1] as f32));
            }
        });
    }
    pub fn save(window: &CallWindow) {
        with_view(window, |view| unsafe { heya_call_window_save(view) });
    }
    pub fn raise(window: &CallWindow) {
        with_view(window, |view| unsafe { heya_call_window_raise(view) });
    }
    pub fn leaves_full_screen(window: &CallWindow) -> bool {
        with_view(window, |view| unsafe {
            heya_window_leave_full_screen(view, left) != 0
        }) == Some(true)
    }
    extern "C" fn left() {
        // AppKit is still notifying; let it finish before the window goes.
        slint::Timer::single_shot(std::time::Duration::ZERO, || {
            if let Some(window) = LEAVING.take().or_else(current) {
                let _ = window.hide();
            }
        });
    }
}
#[cfg(not(target_os = "macos"))]
mod native {
    use super::CallWindow;
    pub fn prepare(_: &CallWindow) {}
    pub fn save(_: &CallWindow) {}
    pub fn raise(_: &CallWindow) {}
    pub fn leaves_full_screen(_: &CallWindow) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "presentation_call_window_tests.rs"]
pub(crate) mod tests;
