use super::*;

fn chat(id: ChatId, unread: usize, stamp: i64) -> (ChatSummary, i64) {
    (
        ChatSummary {
            id,
            title: format!("Synthetic chat {id}"),
            initials: "SC".into(),
            tint: 0,
            preview: format!("Synthetic message for chat {id}"),
            call_kind: 0,
            time: "12:00".into(),
            unread,
            marked_unread: false,
            muted: false,
            archived: false,
        },
        stamp,
    )
}

#[test]
fn only_newer_messages_after_the_first_view_notify() {
    let mut tracker = Tracker::new(0);
    assert!(
        tracker
            .update(&[chat(1, 3, 10), chat(2, 0, 5)], None, true)
            .is_empty()
    );
    assert!(
        tracker
            .update(&[chat(1, 3, 10), chat(2, 0, 5)], None, true)
            .is_empty()
    );
    let arrivals = tracker.update(&[chat(1, 4, 11), chat(2, 0, 5)], None, true);
    assert_eq!(
        arrivals,
        [Arrival {
            chat: 1,
            title: "Synthetic chat 1".into(),
            body: "Synthetic message for chat 1 · 4 unread messages".into()
        }]
    );
    // Reading lowers the count; that is not news, and neither is the next
    // view at the same count.
    assert!(tracker.update(&[chat(1, 0, 11)], None, true).is_empty());
    assert!(tracker.update(&[chat(1, 0, 11)], None, true).is_empty());
    assert_eq!(tracker.update(&[chat(1, 1, 12)], None, true).len(), 1);
}

#[test]
fn history_sync_and_backlog_stay_quiet() {
    // A freshly linked account starts with no chats.
    let mut tracker = Tracker::new(1_000);
    assert!(tracker.update(&[], None, true).is_empty());
    // History sync adds chats with old unread messages, and later raises a
    // count with another old message.
    assert!(tracker.update(&[chat(1, 3, 400)], None, true).is_empty());
    assert!(tracker.update(&[chat(1, 5, 500)], None, true).is_empty());
    // The phone's count rises without a newer message.
    assert!(tracker.update(&[chat(1, 6, 500)], None, true).is_empty());
    // A message arriving now notifies, also in a chat seen for the first time.
    assert_eq!(tracker.update(&[chat(1, 7, 1_200)], None, true).len(), 1);
    assert_eq!(
        tracker.update(&[chat(1, 7, 1_200), chat(2, 1, 1_300)], None, true)[0].chat,
        2
    );
}

#[test]
fn unlocked_chats_announce_only_new_messages() {
    let mut tracker = Tracker::new(1_000);
    tracker.update(&[chat(1, 0, 1_100)], None, true);
    // A locked chat is absent; unlocking reveals unread messages from before
    // startup, or from while it was locked.
    assert!(
        tracker
            .update(&[chat(1, 0, 1_100), chat(2, 4, 900)], None, true)
            .is_empty()
    );
    let mut tracker = Tracker::new(1_000);
    tracker.update(&[chat(1, 0, 1_100)], None, true);
    assert!(
        tracker
            .update(&[chat(1, 0, 1_100), chat(2, 4, 1_050)], None, true)
            .is_empty()
    );
    assert_eq!(
        tracker.update(&[chat(1, 0, 1_100), chat(2, 5, 1_150)], None, true)[0].chat,
        2
    );
}

#[test]
fn muted_archived_open_and_private_chats() {
    let mut tracker = Tracker::new(0);
    tracker.update(
        &[chat(1, 0, 1), chat(2, 0, 1), chat(3, 0, 1), chat(4, 0, 1)],
        None,
        true,
    );
    let mut muted = chat(2, 1, 2);
    muted.0.muted = true;
    let mut archived = chat(4, 1, 2);
    archived.0.archived = true;
    let arrivals = tracker.update(
        &[chat(1, 1, 2), muted, chat(3, 2, 2), archived],
        Some(1),
        false,
    );
    assert_eq!(
        arrivals,
        [Arrival {
            chat: 3,
            title: "Heya".into(),
            body: "2 unread messages".into()
        }]
    );
    // Messages that arrived while muted or open are not announced later.
    assert!(
        tracker
            .update(&[chat(1, 1, 2), chat(2, 1, 2), chat(3, 2, 2)], None, true)
            .is_empty()
    );
}

#[test]
fn previews_are_one_bounded_line() {
    let mut tracker = Tracker::new(0);
    tracker.update(&[chat(1, 0, 1)], None, true);
    let mut long = chat(1, 1, 2);
    long.0.preview = format!("first line\nsecond {}", "é".repeat(400));
    let body = &tracker.update(&[long], None, true)[0].body;
    assert!(!body.contains('\n') && body.chars().count() == PREVIEW_CHARS && body.ends_with('…'));
}

#[test]
fn returning_chats_count_as_new_and_seconds_are_coarse() {
    let mut tracker = Tracker::new(1_000);
    tracker.update(&[chat(1, 0, 1_100), chat(2, 0, 1_100)], None, true);
    // Chat 2 is locked; a message reaches it, then chat 1 hears later news.
    tracker.update(&[chat(1, 0, 1_100)], None, true);
    assert_eq!(tracker.update(&[chat(1, 1, 1_300)], None, true).len(), 1);
    // Unlocked, chat 2's message is older than news already announced.
    assert!(
        tracker
            .update(&[chat(1, 1, 1_300), chat(2, 1, 1_200)], None, true)
            .is_empty()
    );
    // A second message within the same second still notifies.
    assert_eq!(
        tracker
            .update(&[chat(1, 2, 1_300), chat(2, 1, 1_200)], None, true)
            .len(),
        1
    );
}

#[test]
fn notifications_say_how_many_messages_wait() {
    let mut tracker = Tracker::new(0);
    tracker.update(&[chat(1, 0, 1), chat(2, 0, 1)], None, true);
    let arrivals = tracker.update(&[chat(1, 12, 2), chat(2, 1, 2)], None, true);
    assert_eq!(
        arrivals[0].body,
        "Synthetic message for chat 1 · 12 unread messages"
    );
    assert_eq!(arrivals[1].body, "Synthetic message for chat 2");
    let arrivals = tracker.update(&[chat(1, 13, 3), chat(2, 2, 3)], None, false);
    assert_eq!(arrivals[0].body, "13 unread messages");
    assert_eq!(arrivals[1].body, "2 unread messages");
    let mut long = chat(1, 14, 4);
    long.0.preview = "é".repeat(400);
    let body = &tracker.update(&[long], None, true)[0].body;
    assert!(body.ends_with("… · 14 unread messages"));
}

fn arrival(chat: ChatId, body: &str) -> Arrival {
    Arrival {
        chat,
        title: format!("Synthetic chat {chat}"),
        body: body.into(),
    }
}

fn popups(toasts: &[Toast]) -> Vec<Option<ChatId>> {
    toasts
        .iter()
        .filter(|toast| toast.popup)
        .map(|toast| toast.chat)
        .collect()
}

#[test]
fn an_album_pops_up_once_and_updates_quietly() {
    let start = Instant::now();
    let at = |seconds: u64| start + Duration::from_secs(seconds);
    let mut bursts = Bursts::default();
    // Thirty photos, one every two seconds: one popup, then quiet updates
    // that keep the latest text.
    for (i, second) in (0..60).step_by(2).enumerate() {
        let body = format!("📷 Photo · {} unread messages", i + 1);
        let toasts = bursts.toasts(vec![arrival(1, &body)], at(second));
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].body, body);
        assert_eq!(toasts[0].popup, second == 0, "at {second} s");
    }
    // A chat that keeps talking pops up again after a minute.
    assert!(bursts.toasts(vec![arrival(1, "more")], at(60))[0].popup);
    assert!(!bursts.toasts(vec![arrival(1, "more")], at(62))[0].popup);
    // Another chat is a burst of its own.
    assert!(bursts.toasts(vec![arrival(2, "hello")], at(63))[0].popup);
    // After a quiet gap, news pops up again.
    assert!(bursts.toasts(vec![arrival(1, "later")], at(72))[0].popup);
    assert!(!bursts.toasts(vec![arrival(1, "later")], at(81))[0].popup);
    assert!(bursts.toasts(vec![arrival(1, "later")], at(91))[0].popup);
    // Chats quiet for a minute are forgotten.
    bursts.toasts(Vec::new(), at(200));
    assert!(bursts.chats.is_empty());
}

#[test]
fn many_chats_at_once_pop_up_one_summary() {
    let start = Instant::now();
    let mut bursts = Bursts::default();
    let three: Vec<_> = (1..=3).map(|chat| arrival(chat, "hi")).collect();
    assert_eq!(
        popups(&bursts.toasts(three, start)),
        [Some(1), Some(2), Some(3)]
    );
    // Five chats, three of them still in their burst: two pop up.
    let later = start + Duration::from_secs(1);
    let five: Vec<_> = (1..=5).map(|chat| arrival(chat, "hi")).collect();
    assert_eq!(popups(&bursts.toasts(five, later)), [Some(4), Some(5)]);
    // Later, all five at once: each updates quietly, one summary pops up.
    let reconnect = start + Duration::from_secs(30);
    let five: Vec<_> = (1..=5).map(|chat| arrival(chat, "hi")).collect();
    let toasts = bursts.toasts(five, reconnect);
    assert_eq!(toasts.len(), 6);
    assert_eq!(popups(&toasts), [None]);
    assert_eq!(toasts[5].body, "New messages in 5 chats");
    assert_eq!(toasts[5].title, "Heya");
    // The summary counted as their popup: more news stays quiet.
    let soon = reconnect + Duration::from_secs(2);
    assert!(popups(&bursts.toasts(vec![arrival(4, "hi")], soon)).is_empty());
}

#[test]
fn toast_links_name_exactly_one_chat() {
    assert_eq!(chat_from_link(&open_link()), None);
    assert_eq!(chat_link(42), "org.heya.heya:chat/42");
    assert_eq!(chat_from_link(&chat_link(42)), Some(42));
    assert_eq!(chat_from_link(&chat_link(ChatId::MAX)), Some(ChatId::MAX));
    assert_eq!(chat_from_link("ORG.Heya.Heya:chat/7"), Some(7));
    for junk in [
        "",
        "chat/1",
        "org.heya.heya:",
        "org.heya.heya:chat/",
        "org.heya.heya:chat/0",
        "org.heya.heya:chat/007",
        "org.heya.heya:chat/-1",
        "org.heya.heya:chat/+1",
        "org.heya.heya:chat/1/",
        "org.heya.heya:chat/1?x=2",
        "org.heya.heya:chat/1#x",
        "org.heya.heya:chat/ 1",
        "org.heya.heya:chat/2147483648",
        "org.heya.heya:chat/\u{0661}",
        "org.heya.heya://chat/1",
        "org.heya.heya:Chat/1",
        "org.heya.heyax:chat/1",
        "whatsapp:chat/1",
    ] {
        assert_eq!(chat_from_link(junk), None, "{junk:?}");
    }
}

/// A toast click while Heya starts waits until the chat list is shown, then
/// opens its chat once, outside the Archived folder; in a running Heya it
/// opens at once.
pub(crate) fn check_ui() {
    use crate::{
        live_presentation,
        messaging::{self, Command},
    };
    let ui = crate::AppWindow::new().unwrap();
    ui.set_demo_mode(false);
    let (tx, mut commands) = tokio::sync::mpsc::channel(4);
    live_presentation::bind_messages(&ui, tx);
    let publish = |archived_view: bool| {
        live_presentation::publish_messages(
            &ui,
            &messaging::Snapshot {
                revision: ui.get_live_revision(),
                view: Some(std::sync::Arc::new(crate::archive::View {
                    archived_view,
                    ..Default::default()
                })),
                ..messaging::Snapshot::empty()
            },
        )
    };

    // Two clicks before the archive opens; the second replaces the first.
    open_chat(&ui, 41);
    #[cfg(windows)]
    {
        let link = Some("ORG.HEYA.HEYA:chat/42".to_owned());
        assert!(!crate::whatsapp_link::receive(&ui, link, false));
        // A malformed link is ignored without an error dialog.
        let junk = Some("org.heya.heya:chat/0042".to_owned());
        assert!(!crate::whatsapp_link::receive(&ui, junk, false));
        assert_eq!(ui.get_error_message(), "");
    }
    #[cfg(not(windows))]
    open_chat(&ui, 42);
    assert!(commands.try_recv().is_err(), "nothing is open yet");

    // The archive opens before the account connects: no chat list yet.
    publish(true);
    assert!(ui.get_archive_ready() && !ui.get_live_chat_view());
    assert!(
        commands.try_recv().is_err(),
        "the chat list is not shown yet"
    );

    // Connected while the Archived folder is open.
    ui.set_connection_state(5);
    publish(true);
    assert!(matches!(
        commands.try_recv().unwrap(),
        Command::Folder {
            archived: false,
            ..
        }
    ));
    assert!(matches!(
        commands.try_recv().unwrap(),
        Command::Select { id: 42, .. }
    ));
    publish(false);
    assert!(commands.try_recv().is_err(), "a click opens its chat once");

    // A running Heya opens the chat at once.
    open_chat(&ui, 7);
    assert!(matches!(
        commands.try_recv().unwrap(),
        Command::Select { id: 7, .. }
    ));
    assert!(commands.try_recv().is_err());

    #[cfg(windows)]
    {
        ui.set_demo_mode(true);
        let link = Some(chat_link(9));
        assert!(!crate::whatsapp_link::receive(&ui, link, false));
        assert!(
            commands.try_recv().is_err(),
            "synthetic chats ignore toasts"
        );
    }
}
