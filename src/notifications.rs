//! Desktop notifications for new incoming messages. This decides which chats
//! get one; a platform backend shows them (Windows toasts so far). Chats come
//! from the archive's unfiltered list, which omits locked chats, so those
//! never notify.
// The decisions are tested everywhere; only Windows shows notifications yet.
#![cfg_attr(not(windows), allow(dead_code))]
use crate::domain::{ChatId, ChatSummary, single_line_summary};
use std::collections::HashMap;

/// Longest preview shown; the archive keeps the whole message.
const PREVIEW_CHARS: usize = 200;
/// Messages older than this before startup are backlog, never news. The
/// margin allows for a computer clock that runs ahead of the sender's.
const STARTUP_MARGIN_SECONDS: i64 = 600;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arrival {
    pub chat: ChatId,
    pub title: String,
    pub body: String,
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
            arrivals.push(if previews {
                Arrival {
                    chat: chat.id,
                    title: chat.title.clone(),
                    body: preview(&chat.preview),
                }
            } else {
                Arrival {
                    chat: chat.id,
                    title: "Heya".into(),
                    body: "New message".into(),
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
pub const SUPPORTED: bool = cfg!(windows);

/// Heya's own URL scheme. Clicking a toast launches `org.heya.heya:chat/ID`,
/// which reaches a running Heya through the usual single-instance handoff, or
/// starts Heya after it has closed.
pub const SCHEME: &str = "org.heya.heya";

/// The link a toast for `chat` launches.
pub fn chat_link(chat: ChatId) -> String {
    format!("{SCHEME}:chat/{chat}")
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

/// Notifies for new messages while the live window is open. The tracker keeps
/// counting while notifications are off, so turning them on announces only
/// messages that arrive afterwards.
#[cfg(windows)]
pub async fn run(
    ui: slint::Weak<crate::AppWindow>,
    snapshots: tokio::sync::watch::Receiver<crate::messaging::Snapshot>,
    preferences: tokio::sync::watch::Receiver<crate::preferences::Preferences>,
) {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let tracker = Mutex::new(Tracker::new(
        chrono::Utc::now().timestamp() - STARTUP_MARGIN_SECONDS,
    ));
    let reported = AtomicBool::new(false);
    crate::live_presentation::present_latest(ui, snapshots, move |ui, snapshot| {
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
        for arrival in arrivals {
            if let Err(error) = crate::windows_notifications::show(&arrival)
                && !reported.swap(true, Ordering::Relaxed)
            {
                eprintln!("Heya notifications: could not show a notification: {error}");
            }
        }
    })
    .await;
}

/// Elsewhere there is nothing to show yet.
#[cfg(not(windows))]
pub async fn run(
    _ui: slint::Weak<crate::AppWindow>,
    _snapshots: tokio::sync::watch::Receiver<crate::messaging::Snapshot>,
    _preferences: tokio::sync::watch::Receiver<crate::preferences::Preferences>,
) {
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
pub(crate) mod tests;
