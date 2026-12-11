//! Windows toasts for `notifications`, under the AppUserModelID that Heya's
//! Start-menu shortcut carries. Without that shortcut (a development build),
//! or with notifications turned off for Heya, Windows shows nothing.
//!
//! A click launches the chat's `org.heya.heya:` link (protocol activation)
//! instead of calling back into this process. That works after Heya has
//! closed too, which in-process activation cannot without a COM server, and
//! needs the scheme the installer registers.
//!
//! The text is bound to notification data, so news within a burst updates
//! the toast in place, even while it is on screen, without popping up again.
use crate::notifications::{Toast, chat_link, open_link};
use std::cell::RefCell;
use windows::{
    Data::Xml::Dom::XmlDocument,
    UI::Notifications::{
        NotificationData, NotificationSetting, NotificationUpdateResult, ToastNotification,
        ToastNotificationManager, ToastNotifier,
    },
    core::HSTRING,
};

thread_local!(static NOTIFIER: RefCell<Option<ToastNotifier>> = const { RefCell::new(None) });

/// The summary's tag; chat tags are decimal chat IDs.
const SUMMARY_TAG: &str = "summary";

/// XML 1.0 carries neither other control characters nor these two.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || c == '\u{FFFE}' || c == '\u{FFFF}' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in printable(text).chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    escaped
}

fn link(toast: &Toast) -> String {
    toast.chat.map_or_else(open_link, chat_link)
}

fn tag(toast: &Toast) -> HSTRING {
    HSTRING::from(
        toast
            .chat
            .map_or_else(|| SUMMARY_TAG.into(), |chat| chat.to_string()),
    )
}

/// The text comes from `data`, so it is never parsed as XML.
fn content(toast: &Toast) -> String {
    format!(
        r#"<toast activationType="protocol" launch="{}"><visual><binding template="ToastGeneric"><text>{{title}}</text><text>{{body}}</text></binding></visual></toast>"#,
        escape(&link(toast))
    )
}

fn data(toast: &Toast) -> windows::core::Result<NotificationData> {
    let data = NotificationData::new()?;
    let values = data.Values()?;
    values.Insert(
        &HSTRING::from("title"),
        &HSTRING::from(printable(&toast.title)),
    )?;
    values.Insert(
        &HSTRING::from("body"),
        &HSTRING::from(printable(&toast.body)),
    )?;
    Ok(data)
}

fn create(toast: &Toast) -> windows::core::Result<ToastNotification> {
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(content(toast)))?;
    let notification = ToastNotification::CreateToastNotification(&document)?;
    notification.SetTag(&tag(toast))?;
    notification.SetData(&data(toast)?)?;
    notification.SetSuppressPopup(!toast.popup)?;
    Ok(notification)
}

/// Toasts are shown on the UI thread; clicks arrive as links, so there is
/// nothing to serve.
pub fn start(
    _ui: slint::Weak<crate::AppWindow>,
) -> (
    impl Fn(Toast) -> Result<(), String> + Send + Sync + 'static,
    std::future::Ready<()>,
) {
    (
        |toast: Toast| show(&toast).map_err(|error| error.to_string()),
        std::future::ready(()),
    )
}

/// Whether Windows lets Heya notify; None if it cannot say.
fn allowed(notifier: &ToastNotifier) -> Option<bool> {
    notifier
        .Setting()
        .ok()
        .map(|setting| setting == NotificationSetting::Enabled)
}

/// Shows one toast per chat, replacing that chat's previous one. A toast
/// without `popup` updates the one already there in place; if the user has
/// dismissed it, a new one goes only to the notification list. Errors mean
/// notifications are unavailable.
fn show(toast: &Toast) -> windows::core::Result<()> {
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
        if !toast.popup
            && notifier.UpdateWithTag(&data(toast)?, &tag(toast))?
                == NotificationUpdateResult::Succeeded
        {
            return Ok(());
        }
        notifier.Show(&create(toast)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::chat_from_link;

    #[test]
    fn toast_text_is_bound_data_and_parses() {
        let mut toast = Toast {
            chat: Some(42),
            title: "Synthetic <chat> & \"friends\" {body}".into(),
            body: "a'b\u{7}c 😀\u{FFFF}".into(),
            popup: false,
        };
        let xml = content(&toast);
        assert!(!xml.contains("Synthetic") && !xml.contains("😀"));
        let notification = create(&toast).unwrap();
        assert!(notification.SuppressPopup().unwrap());
        assert_eq!(notification.Tag().unwrap(), "42");
        let values = notification.Data().unwrap().Values().unwrap();
        let value = |key: &str| values.Lookup(&HSTRING::from(key)).unwrap();
        assert_eq!(value("title"), "Synthetic <chat> & \"friends\" {body}");
        assert_eq!(value("body"), "a'b c 😀 ");
        toast.popup = true;
        assert!(!create(&toast).unwrap().SuppressPopup().unwrap());
        let document = XmlDocument::new().unwrap();
        document.LoadXml(&HSTRING::from(xml)).unwrap();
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

    /// The summary has its own tag and a link that names no chat.
    #[test]
    fn summary_toast_opens_heya_without_a_chat() {
        let summary = Toast {
            chat: None,
            title: "Heya".into(),
            body: "New messages in 5 chats".into(),
            popup: true,
        };
        let notification = create(&summary).unwrap();
        assert_eq!(notification.Tag().unwrap(), SUMMARY_TAG);
        let launch = notification
            .Content()
            .unwrap()
            .DocumentElement()
            .unwrap()
            .GetAttribute(&HSTRING::from("launch"))
            .unwrap();
        let uri = windows::Foundation::Uri::CreateUri(&launch).unwrap();
        assert_eq!(uri.AbsoluteUri().unwrap(), "org.heya.heya:open");
        assert_eq!(chat_from_link(&launch.to_string()), None);
    }
}
