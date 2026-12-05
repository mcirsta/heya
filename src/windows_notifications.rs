//! Windows toasts for `notifications`, under the AppUserModelID that Heya's
//! Start-menu shortcut carries. Without that shortcut (a development build),
//! or with notifications turned off for Heya, Windows shows nothing.
//!
//! A click launches the chat's `org.heya.heya:` link (protocol activation)
//! instead of calling back into this process. That works after Heya has
//! closed too, which in-process activation cannot without a COM server, and
//! needs the scheme the installer registers.
use crate::notifications::{Arrival, chat_link};
use std::cell::RefCell;
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{
        NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier,
    },
    core::HSTRING,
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
        r#"<toast activationType="protocol" launch="{}"><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        escape(&chat_link(arrival.chat)),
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

/// Shows one toast per chat, replacing that chat's previous one. Errors mean
/// notifications are unavailable.
pub fn show(arrival: &Arrival) -> windows::core::Result<()> {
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
        notifier.Show(&toast)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::chat_from_link;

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
        let toast = document.DocumentElement().unwrap();
        assert_eq!(
            toast
                .GetAttribute(&HSTRING::from("activationType"))
                .unwrap(),
            "protocol"
        );
        let launch = toast.GetAttribute(&HSTRING::from("launch")).unwrap();
        assert_eq!(launch, "org.heya.heya:chat/42");
        // Windows launches the link through a Windows.Foundation.Uri; the
        // string that reaches heya.exe must still name the chat.
        let uri = windows::Foundation::Uri::CreateUri(&launch).unwrap();
        assert_eq!(
            chat_from_link(&uri.AbsoluteUri().unwrap().to_string()),
            Some(42)
        );
        assert_eq!(chat_from_link(&uri.RawUri().unwrap().to_string()), Some(42));
    }
}
