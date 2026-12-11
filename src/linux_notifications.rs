//! Notifications on Linux through the desktop's notification service
//! (`org.freedesktop.Notifications`) on the session bus.
//!
//! The UI thread only queues toasts; one task on the application's runtime
//! does all D-Bus work, connecting at the first toast. Each chat has one
//! notification, which news replaces. A quiet update has low urgency, which
//! GNOME Shell and Plasma add to their notification list without a popup.
//! Clicking a notification opens its chat in the running Heya; the service
//! forgets Heya's notifications once Heya has quit.
use crate::{AppWindow, domain::ChatId, notifications::Toast};
use futures_util::StreamExt;
use std::{collections::HashMap, time::Duration};
use tokio::sync::mpsc;
use zbus::{
    Connection, MatchRule, MessageStream, Result, connection::Builder, message::Type,
    zvariant::Value,
};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// Toasts waiting for the bus. Each carries its chat's current text, so
/// dropping some of a burst loses nothing that a later one does not show.
const QUEUE: usize = 64;
/// Heya's desktop entry and icon name.
const APP_ID: &str = "org.heya.Heya";

/// What shows toasts, and the task that does so.
pub fn start(
    ui: slint::Weak<AppWindow>,
) -> (
    impl Fn(Toast) -> std::result::Result<(), String> + Send + Sync + 'static,
    impl Future<Output = ()>,
) {
    let (sender, toasts) = mpsc::channel(QUEUE);
    let clicked = move |chat: Option<ChatId>, token: Option<String>| {
        let _ = ui.upgrade_in_event_loop(move |ui| {
            match token {
                Some(token) => crate::linux_tray::open(&ui, token),
                None => {
                    crate::whatsapp_link::receive(&ui, None, true);
                }
            }
            crate::notifications::clicked(&ui, chat);
        });
    };
    let show = move |toast| {
        sender
            .try_send(toast)
            .map_err(|_| "too many notifications are waiting".to_owned())
    };
    (show, serve(toasts, Builder::session, clicked))
}

/// Shows toasts until Heya quits. After the bus fails, the next toast
/// connects again.
async fn serve(
    mut toasts: mpsc::Receiver<Toast>,
    connect: impl Fn() -> Result<Builder<'static>>,
    clicked: impl Fn(Option<ChatId>, Option<String>),
) {
    let mut reported = false;
    while let Some(toast) = toasts.recv().await {
        let result = match open(&connect).await {
            Ok((connection, signals)) => {
                Session::new(&connection)
                    .await
                    .run(signals, toast, &mut toasts, &clicked)
                    .await
            }
            Err(error) => Err(error),
        };
        if result.is_err() && !std::mem::replace(&mut reported, true) {
            eprintln!("Heya notifications: the desktop's notification service is unavailable.");
        }
    }
}

async fn open(
    connect: &impl Fn() -> Result<Builder<'static>>,
) -> Result<(Connection, MessageStream)> {
    let build = connect()?.method_timeout(IO_TIMEOUT).build();
    let connection = tokio::time::timeout(IO_TIMEOUT, build)
        .await
        .map_err(|_| zbus::Error::Failure("timed out".into()))??;
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(SERVICE)?
        .path(PATH)?
        .build();
    let signals = MessageStream::for_match_rule(rule, &connection, None).await?;
    Ok((connection, signals))
}

/// One connection's notifications.
struct Session<'a> {
    connection: &'a Connection,
    /// The service reads markup in the text, so it needs escaping.
    markup: bool,
    /// Each chat's notification, and the summary's under None.
    shown: HashMap<Option<ChatId>, u32>,
    /// Tokens that let Heya take the focus on Wayland, by notification.
    tokens: HashMap<u32, String>,
}

impl<'a> Session<'a> {
    async fn new(connection: &'a Connection) -> Self {
        let capabilities = connection
            .call_method(Some(SERVICE), PATH, Some(SERVICE), "GetCapabilities", &())
            .await
            .ok()
            .and_then(|reply| reply.body().deserialize::<Vec<String>>().ok())
            .unwrap_or_default();
        Self {
            connection,
            markup: capabilities.iter().any(|name| name == "body-markup"),
            shown: HashMap::new(),
            tokens: HashMap::new(),
        }
    }

    async fn run(
        mut self,
        mut signals: MessageStream,
        first: Toast,
        toasts: &mut mpsc::Receiver<Toast>,
        clicked: &impl Fn(Option<ChatId>, Option<String>),
    ) -> Result<()> {
        self.notify(first).await?;
        loop {
            tokio::select! {
                toast = toasts.recv() => match toast {
                    Some(toast) => self.notify(toast).await?,
                    None => return Ok(()),
                },
                signal = signals.next() => match signal {
                    Some(Ok(message)) => self.signal(&message, clicked),
                    Some(Err(_)) => {}
                    None => return Err(zbus::Error::Failure("the bus closed".into())),
                },
            }
        }
    }

    async fn notify(&mut self, toast: Toast) -> Result<()> {
        let replaces = self.shown.get(&toast.chat).copied().unwrap_or(0);
        let mut hints = HashMap::from([
            ("desktop-entry", Value::from(APP_ID)),
            ("urgency", Value::from(u8::from(toast.popup))),
        ]);
        if !toast.popup {
            hints.insert("suppress-sound", Value::from(true));
        }
        let body = if self.markup {
            escape(&toast.body)
        } else {
            plain(&toast.body)
        };
        let actions = ["default", "Open"];
        let id: u32 = self
            .connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    "Heya",
                    replaces,
                    APP_ID,
                    plain(&toast.title),
                    body,
                    &actions[..],
                    hints,
                    -1i32,
                ),
            )
            .await?
            .body()
            .deserialize()?;
        if id != replaces {
            self.tokens.remove(&replaces);
        }
        self.shown.insert(toast.chat, id);
        Ok(())
    }

    fn signal(
        &mut self,
        message: &zbus::Message,
        clicked: &impl Fn(Option<ChatId>, Option<String>),
    ) {
        let header = message.header();
        let body = message.body();
        let owner = |id: u32| {
            self.shown
                .iter()
                .find(|(_, shown)| **shown == id)
                .map(|(chat, _)| *chat)
        };
        match header.member().map(|member| member.as_str()) {
            // Sent just before the click it belongs to.
            Some("ActivationToken") => {
                if let Ok((id, token)) = body.deserialize::<(u32, String)>()
                    && owner(id).is_some()
                {
                    self.tokens.insert(id, token);
                }
            }
            Some("ActionInvoked") => {
                if let Ok((id, action)) = body.deserialize::<(u32, String)>()
                    && action == "default"
                    && let Some(chat) = owner(id)
                {
                    clicked(chat, self.tokens.remove(&id));
                }
            }
            // Dismissed, expired or clicked: news starts a new one.
            Some("NotificationClosed") => {
                if let Ok((id, _reason)) = body.deserialize::<(u32, u32)>() {
                    self.shown.retain(|_, shown| *shown != id);
                    self.tokens.remove(&id);
                }
            }
            _ => {}
        }
    }
}

/// D-Bus strings cannot carry NUL.
fn plain(text: &str) -> String {
    text.replace('\0', " ")
}

/// The text as markup that shows it literally.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in plain(text).chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            c => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
#[path = "linux_notifications_tests.rs"]
mod tests;
