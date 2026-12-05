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
            body: "Synthetic message for chat 1".into()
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
            body: "New message".into()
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
fn toast_links_name_exactly_one_chat() {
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
