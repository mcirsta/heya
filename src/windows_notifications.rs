//! Windows toasts for `notifications`, under the AppUserModelID that Heya's
//! Start-menu shortcut carries. Without that shortcut (a development build),
//! or with notifications turned off for Heya, Windows shows nothing.
use crate::{domain::ChatId, notifications::Arrival};
use std::cell::RefCell;
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{
        NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
    },
    core::{HSTRING, IInspectable},
};

thread_local!(static NOTIFIER: RefCell<Option<ToastNotifier>> = const { RefCell::new(None) });

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            // XML 1.0 cannot carry other control characters or these two.
            c if c.is_control() || c == '\u{FFFE}' || c == '\u{FFFF}' => escaped.push(' '),
            c => escaped.push(c),
        }
    }
    escaped
}

fn content(arrival: &Arrival) -> String {
    format!(
        r#"<toast launch="chat={}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        arrival.chat,
        escape(&arrival.title),
        escape(&arrival.body)
    )
}

/// Whether Windows lets Heya notify; None if it cannot say.
fn allowed(notifier: &ToastNotifier) -> Option<bool> {
    notifier
        .Setting()
        .ok()
        .map(|setting| setting == NotificationSetting::Enabled)
}

/// Shows one toast per chat, replacing that chat's previous one. Clicking it
/// calls `open` on a Windows thread. Errors mean notifications are unavailable.
pub fn show(
    arrival: &Arrival,
    open: impl Fn(ChatId) + Send + Sync + 'static,
) -> windows::core::Result<()> {
    NOTIFIER.with_borrow_mut(|notifier| {
        if notifier.is_none() {
            *notifier = Some(ToastNotificationManager::CreateToastNotifierWithId(
                &HSTRING::from(crate::windows_native::APP_ID),
            )?);
        }
        let Some(notifier) = notifier else {
            unreachable!()
        };
        if allowed(notifier) == Some(false) {
            return Err(windows::Win32::Foundation::E_ACCESSDENIED.into());
        }
        let document = XmlDocument::new()?;
        document.LoadXml(&HSTRING::from(content(arrival)))?;
        let toast = ToastNotification::CreateToastNotification(&document)?;
        toast.SetTag(&HSTRING::from(arrival.chat.to_string()))?;
        let chat = arrival.chat;
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                open(chat);
                Ok(())
            },
        ))?;
        notifier.Show(&toast)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_text_is_escaped_and_parses() {
        let arrival = Arrival {
            chat: 42,
            title: "Synthetic <chat> & \"friends\"".into(),
            body: "a'b\u{7}c 😀\u{FFFF}".into(),
        };
        let xml = content(&arrival);
        assert!(xml.contains("Synthetic &lt;chat&gt; &amp; &quot;friends&quot;"));
        assert!(xml.contains("a&apos;b c 😀 "));
        let document = XmlDocument::new().unwrap();
        document.LoadXml(&HSTRING::from(xml)).unwrap();
        ToastNotification::CreateToastNotification(&document).unwrap();
    }
}
