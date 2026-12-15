//! Notifications on macOS through Apple's UserNotifications framework
//! (`src/platform/macos_notifications.m`). macOS asks the user once whether
//! Heya may notify. Only Heya's app bundle can notify; a bare executable,
//! such as a test or `cargo run`, shows nothing.
//!
//! Each chat has one notification, which news replaces; a quiet update is
//! passive from macOS 12, so it goes to the notification list without a
//! banner. A click opens its chat, also when it launched Heya.
// SAFETY: the strings passed outlive each synchronous call, which copies them.
#![allow(unsafe_code)]

use crate::{AppWindow, domain::ChatId, notifications::Toast, startup::Trace};
use std::{
    cell::RefCell,
    ffi::{CString, c_char},
    sync::OnceLock,
};

unsafe extern "C" {
    fn heya_notifications_watch(clicked: extern "C" fn(i64)) -> bool;
    fn heya_notifications_authorize(answered: extern "C" fn(bool, i64));
    fn heya_notification_show(
        identifier: *const c_char,
        title: *const c_char,
        body: *const c_char,
        chat: i64,
        popup: bool,
    ) -> bool;
}

thread_local!(static UI: RefCell<Option<slint::Weak<AppWindow>>> = const { RefCell::new(None) });
/// Where macOS's answer about notifying is recorded.
static TRACE: OnceLock<Trace> = OnceLock::new();

/// Call before the first window: a click that launched Heya arrives while
/// the application finishes launching.
pub fn watch_clicks(trace: &Trace) {
    let _ = TRACE.set(trace.clone());
    unsafe { heya_notifications_watch(clicked) };
}

/// Asks for permission and shows toasts on the UI thread; there is nothing
/// to serve.
pub fn start(
    ui: slint::Weak<AppWindow>,
) -> (
    impl Fn(Toast) -> Result<(), String> + Send + Sync + 'static,
    std::future::Ready<()>,
) {
    UI.with_borrow_mut(|shared| *shared = Some(ui));
    unsafe { heya_notifications_authorize(answered) };
    (|toast: Toast| show(&toast), std::future::ready(()))
}

/// On any thread. Without this a refused build only looks quiet.
extern "C" fn answered(granted: bool, error: i64) {
    if let Some(trace) = TRACE.get() {
        trace.record("notifications", &format!("allowed={granted} error={error}"));
    }
}

fn identifier(chat: Option<ChatId>) -> String {
    chat.map_or_else(|| "summary".into(), |chat| format!("chat-{chat}"))
}

/// The text without NUL, which C strings cannot carry.
fn text(value: &str) -> CString {
    CString::new(value.replace('\0', " ")).unwrap_or_default()
}

fn show(toast: &Toast) -> Result<(), String> {
    let shown = unsafe {
        heya_notification_show(
            text(&identifier(toast.chat)).as_ptr(),
            text(&toast.title).as_ptr(),
            text(&toast.body).as_ptr(),
            toast.chat.map_or(0, i64::from),
            toast.popup,
        )
    };
    if shown {
        Ok(())
    } else {
        Err("Heya is not running from its app bundle".into())
    }
}

/// On the main thread, which is the UI thread, but outside the event loop's own
/// turn: showing the window waits for that, as for the menu bar icon.
extern "C" fn clicked(chat: i64) {
    let chat = ChatId::try_from(chat).ok().filter(|chat| *chat > 0);
    match UI.with_borrow(Clone::clone) {
        Some(ui) => {
            let _ = ui.upgrade_in_event_loop(move |ui| {
                crate::whatsapp_link::receive(&ui, None, true);
                crate::notifications::clicked(&ui, chat);
            });
        }
        // The click launched Heya: its chat opens once the chat list shows.
        None => {
            if let Some(chat) = chat {
                crate::notifications::remember_chat(chat);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_and_text() {
        assert_eq!(identifier(Some(42)), "chat-42");
        assert_eq!(identifier(None), "summary");
        assert_eq!(text("a\0b").to_str().unwrap(), "a b");
        // A test binary is no app bundle: nothing is shown.
        let toast = Toast {
            chat: Some(1),
            title: "Synthetic chat".into(),
            body: "Synthetic message".into(),
            popup: true,
        };
        assert!(show(&toast).is_err());
    }
}
