//! Desktop notifications for new incoming messages. This decides which chats
//! get one; a platform backend shows them (`windows_notifications`,
//! `linux_notifications`, `macos_notifications`). Chats come from the
//! archive's unfiltered list, which omits locked chats, so those never notify.
// Toast links exist only on Windows, where a click launches Heya with one.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::domain::{ChatId, ChatSummary, single_line_summary};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Longest preview shown; the archive keeps the whole message.
const PREVIEW_CHARS: usize = 200;
/// Messages older than this before startup are backlog, never news. The
/// margin allows for a computer clock that runs ahead of the sender's.
const STARTUP_MARGIN_SECONDS: i64 = 600;
/// News this soon after a chat's previous news belongs to the same burst,
/// such as an album of photos, and updates its notification quietly.
const BURST: Duration = Duration::from_secs(10);
/// A chat that keeps talking pops up again after this long.
const REMIND: Duration = Duration::from_secs(60);
/// More chats than this popping up at once, as after reconnecting, show one
/// summary instead.
const SUMMARY_AFTER: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub chat: ChatId,
    pub title: String,
    pub body: String,
}

/// One notification to show. Each chat has one, which news replaces; `chat`
/// is None for the summary of several chats. Without `popup` it changes in
/// the notification list without appearing on screen again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toast {
    pub chat: Option<ChatId>,
    pub title: String,
    pub body: String,
    pub popup: bool,
}

/// Per chat, when news last arrived and when it last popped up.
#[derive(Default)]
pub struct Bursts {
    chats: HashMap<ChatId, (Instant, Instant)>,
}

impl Bursts {
    /// A chat pops up for the first news of a burst and at most once every
    /// `REMIND` while the burst lasts; later news only updates it.
    pub fn toasts(&mut self, arrivals: Vec<Arrival>, now: Instant) -> Vec<Toast> {
        self.chats
            .retain(|_, (news, _)| now.saturating_duration_since(*news) < REMIND);
        let chats = arrivals.len();
        let mut toasts: Vec<Toast> = arrivals
            .into_iter()
            .map(|arrival| {
                let popup = match self.chats.get(&arrival.chat) {
                    Some(&(news, popped)) => {
                        now.saturating_duration_since(news) >= BURST
                            || now.saturating_duration_since(popped) >= REMIND
                    }
                    None => true,
                };
                let entry = self.chats.entry(arrival.chat).or_insert((now, now));
                entry.0 = now;
                if popup {
                    entry.1 = now;
                }
                Toast {
                    chat: Some(arrival.chat),
                    title: arrival.title,
                    body: arrival.body,
                    popup,
                }
            })
            .collect();
        if toasts.iter().filter(|toast| toast.popup).count() > SUMMARY_AFTER {
            for toast in &mut toasts {
                toast.popup = false;
            }
            toasts.push(Toast {
                chat: None,
                title: "Heya".into(),
                body: format!("New messages in {chats} chats"),
                popup: true,
            });
        }
        toasts
    }
}

/// Per-chat unread counts and latest message times already seen. The first
/// view only records them, so starting Heya never announces old messages.
pub struct Tracker {
    seen: Option<HashMap<ChatId, (usize, i64)>>,
    /// The newest message time seen in any chat.
    latest: i64,
    cutoff: i64,
}

impl Tracker {
    /// `cutoff` is the oldest message time, in seconds, that may notify.
    pub fn new(cutoff: i64) -> Self {
        Self {
            seen: None,
            latest: cutoff,
            cutoff,
        }
    }

    /// Chats whose unread count rose with a message no older than the last
    /// one seen there, except muted and archived ones and the chat the user is
    /// reading. History sync raises counts with old messages, and unlocking a
    /// chat reveals old ones; neither is newer than what was seen, or than the
    /// cutoff. Without `previews`, a notification names neither the chat nor
    /// the message.
    pub fn update(
        &mut self,
        chats: &[(ChatSummary, i64)],
        looking_at: Option<ChatId>,
        previews: bool,
    ) -> Vec<Arrival> {
        let first = self.seen.is_none();
        // Chats that left the list (locked, merged or removed) are forgotten,
        // so one that returns counts as new.
        let before = self.seen.replace(HashMap::new()).unwrap_or_default();
        let seen = self.seen.get_or_insert_with(HashMap::new);
        let mut arrivals = Vec::new();
        for (chat, stamp) in chats {
            let (unread, stamp) = (chat.unread, *stamp);
            seen.insert(chat.id, (unread, stamp));
            // Seconds are coarse: a second message in the same second counts.
            let news = match before.get(&chat.id) {
                Some(&(count, last)) => unread > count && stamp >= last,
                // A chat new to the list (just created, or unlocked) must also
                // be as new as every message already seen.
                None => !first && unread > 0 && stamp >= self.latest,
            };
            if !news
                || stamp < self.cutoff
                || chat.muted
                || chat.archived
                || looking_at == Some(chat.id)
            {
                continue;
            }
            // A burst updates one notification, so it says how many wait.
            let count = (unread > 1).then(|| format!("{unread} unread messages"));
            arrivals.push(if previews {
                let body = preview(&chat.preview);
                Arrival {
                    chat: chat.id,
                    title: chat.title.clone(),
                    body: count.map_or_else(|| body.clone(), |count| format!("{body} · {count}")),
                }
            } else {
                Arrival {
                    chat: chat.id,
                    title: "Heya".into(),
                    body: count.unwrap_or_else(|| "New message".into()),
                }
            });
        }
        let newest = chats.iter().map(|(_, stamp)| *stamp).max();
        self.latest = self.latest.max(newest.unwrap_or(i64::MIN));
        arrivals
    }
}

fn preview(text: &str) -> String {
    let line = single_line_summary(text);
    if line.chars().count() <= PREVIEW_CHARS {
        return line;
    }
    let mut short: String = line.chars().take(PREVIEW_CHARS - 1).collect();
    short.push('…');
    short
}

/// Whether this platform shows notifications; elsewhere the setting stays
/// marked as not yet available.
pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

/// Heya's own URL scheme. Clicking a toast launches `org.heya.heya:chat/ID`,
/// which reaches a running Heya through the usual single-instance handoff, or
/// starts Heya after it has closed.
pub const SCHEME: &str = "org.heya.heya";

/// The link a toast for `chat` launches.
pub fn chat_link(chat: ChatId) -> String {
    format!("{SCHEME}:chat/{chat}")
}

/// The link the summary of several chats launches: it names no chat, so it
/// only brings Heya forward.
pub fn open_link() -> String {
    format!("{SCHEME}:open")
}

/// The chat a toast's link names, or None for anything else. The scheme is
/// compared without case, which URIs allow; the rest must match exactly.
pub fn chat_from_link(raw: &str) -> Option<ChatId> {
    let (scheme, rest) = raw.split_once(':')?;
    let digits = rest.strip_prefix("chat/")?;
    if !scheme.eq_ignore_ascii_case(SCHEME)
        || digits.is_empty()
        || digits.starts_with('0')
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    digits.parse().ok()
}

thread_local!(static PENDING_CHAT: std::cell::Cell<ChatId> = const { std::cell::Cell::new(0) });

/// Opens `chat` as soon as saved chats are shown: at once in a running Heya,
/// or once startup has opened the archive. A later click replaces an earlier
/// one that is still waiting.
pub fn open_chat(ui: &crate::AppWindow, chat: ChatId) {
    PENDING_CHAT.set(chat);
    open_pending_chat(ui);
}

/// Opens `chat` once the window exists and the chat list is shown, after a
/// click that launched Heya.
#[cfg(target_os = "macos")]
pub fn remember_chat(chat: ChatId) {
    PENDING_CHAT.set(chat);
}

/// Called whenever the chat list may have appeared. The archive checks the
/// chat as for any selection: merged chats redirect, locked ones stay closed.
pub fn open_pending_chat(ui: &crate::AppWindow) {
    let chat = PENDING_CHAT.get();
    if chat == 0 || !ui.get_archive_ready() || !ui.get_live_chat_view() {
        return;
    }
    PENDING_CHAT.set(0);
    // Toasts come only from unarchived chats, which the Archived folder
    // cannot show.
    if ui.get_archived_only() {
        ui.invoke_change_chat_folder(false);
    }
    ui.invoke_select_chat(chat);
}

/// When a pause from the tray icon ends, in Unix seconds; zero when none was
/// set. It lasts for this run only; turning notifications off lasts longer.
static PAUSED_UNTIL: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);

/// Holds back notifications until `deadline`, in Unix seconds, or ends a
/// pause with zero. Messages that arrive meanwhile are never announced.
pub fn pause_until(deadline: i64) {
    PAUSED_UNTIL.store(deadline, std::sync::atomic::Ordering::Relaxed);
}

/// The end of the current pause, if one is still running at `now`.
pub fn paused_until(now: i64) -> Option<i64> {
    let deadline = PAUSED_UNTIL.load(std::sync::atomic::Ordering::Relaxed);
    (deadline > now).then_some(deadline)
}

#[cfg(target_os = "linux")]
use crate::linux_notifications as backend;
#[cfg(target_os = "macos")]
use crate::macos_notifications as backend;
#[cfg(windows)]
use crate::windows_notifications as backend;

/// Opens `chat`, if any, after a click on its notification and brings Heya
/// forward. Synthetic chats ignore clicks.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn clicked(ui: &crate::AppWindow, chat: Option<ChatId>) {
    if let Some(chat) = chat.filter(|_| !ui.get_demo_mode()) {
        open_chat(ui, chat);
    }
}

/// Notifies for new messages while the live window is open. The tracker keeps
/// counting while notifications are off, so turning them on announces only
/// messages that arrive afterwards. The platform's backend starts at once,
/// before the event loop runs.
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub fn run(
    ui: slint::Weak<crate::AppWindow>,
    snapshots: tokio::sync::watch::Receiver<crate::messaging::Snapshot>,
    preferences: tokio::sync::watch::Receiver<crate::preferences::Preferences>,
) -> impl std::future::Future<Output = ()> {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let (show, serve) = backend::start(ui.clone());
    let tracker = Mutex::new(Tracker::new(
        chrono::Utc::now().timestamp() - STARTUP_MARGIN_SECONDS,
    ));
    let bursts = Mutex::new(Bursts::default());
    let reported = AtomicBool::new(false);
    let present = crate::live_presentation::present_latest(ui, snapshots, move |ui, snapshot| {
        let Some(view) = &snapshot.view else { return };
        let (enabled, previews) = {
            let preferences = preferences.borrow();
            (preferences.notifications, preferences.notification_previews)
        };
        // The same rule that marks the open chat read: its messages are on
        // screen in a focused, unobscured window with nothing over them.
        let looking = ui.get_read_visible_message() != 0;
        let arrivals = tracker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .update(
                &view.all_chats,
                looking.then(|| ui.get_selected_id()),
                previews,
            );
        if !enabled || paused_until(chrono::Utc::now().timestamp()).is_some() {
            return;
        }
        let toasts = bursts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .toasts(arrivals, std::time::Instant::now());
        for toast in toasts {
            if let Err(error) = show(toast)
                && !reported.swap(true, Ordering::Relaxed)
            {
                eprintln!("Heya notifications: could not show a notification: {error}");
            }
        }
    });
    async move {
        tokio::join!(present, serve);
    }
}

/// Elsewhere there is nothing to show.
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub async fn run(
    _ui: slint::Weak<crate::AppWindow>,
    _snapshots: tokio::sync::watch::Receiver<crate::messaging::Snapshot>,
    _preferences: tokio::sync::watch::Receiver<crate::preferences::Preferences>,
) {
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
pub(crate) mod tests;
