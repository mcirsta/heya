//! Real SQLCipher saves; the UI owns the one-pending-submission gate.
use super::*;
use crate::archive::tests::{LID, PN, fixture};

#[tokio::test]
async fn queued_typing_does_not_make_send_wait_for_every_obsolete_draft() {
    let (_temp, db) = fixture();
    let chat = db.create_chat(PN.into()).await.unwrap();
    db.blocking(|c| {
        c.execute_batch(
            "CREATE TEMP TABLE draft_writes (value TEXT);
             CREATE TEMP TRIGGER count_drafts AFTER UPDATE OF draft ON chats
             BEGIN INSERT INTO draft_writes VALUES(NEW.draft); END;",
        )?;
        Ok(())
    })
    .unwrap();
    let (archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(256);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    archives.send_replace(Some(db.clone()));
    views.changed().await.unwrap();

    // One buffered typing burst followed by Send and a genuinely newer draft.
    // These commands must keep their order without committing every prefix.
    let text = "Synthetic multiline 👩🏽‍💻\năâîșț ".repeat(120);
    for version in 1..=200 {
        commands
            .try_send(Command::Draft(chat, format!("{text}{version}"), version))
            .unwrap();
    }
    commands
        .try_send(Command::Send {
            id: crate::messaging::fresh_id().unwrap(),
            chat,
            text: text.clone(),
            request: 1,
            draft_version: 200,
        })
        .unwrap();
    commands
        .try_send(Command::Draft(chat, "Newer draft".into(), 201))
        .unwrap();
    drop(commands);
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();

    assert!(views.borrow().reply.as_ref().unwrap().saved);
    db.blocking(move |c| {
        let writes: i32 = c.query_row("SELECT count(*) FROM draft_writes", [], |r| r.get(0))?;
        let draft: String =
            c.query_row("SELECT draft FROM chats WHERE id=?1", [chat], |r| r.get(0))?;
        let sent: String =
            c.query_row("SELECT body FROM messages WHERE sender='#self'", [], |r| {
                r.get(0)
            })?;
        assert_eq!(draft, "Newer draft");
        assert_eq!(sent, text);
        assert_eq!(
            writes, 3,
            "one latest draft, the send's atomic clear, then the newer draft"
        );
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn send_without_an_archive_is_rejected_instead_of_leaving_the_ui_pending() {
    let (_archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(1);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    commands
        .send(Command::Send {
            id: crate::messaging::fresh_id().unwrap(),
            chat: 1,
            text: "Retain this synthetic draft".into(),
            request: 7,
            draft_version: 2,
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), views.changed())
        .await
        .expect("an accepted send must receive an acknowledgement even without an archive")
        .unwrap();
    let snapshot = views.borrow_and_update().clone();
    let reply = snapshot.reply.unwrap();
    assert_eq!(reply.request, 7);
    assert_eq!(reply.chat, 1);
    assert_eq!(reply.text, "Retain this synthetic draft");
    assert!(!reply.saved);
    assert!(snapshot.view.is_none());
    drop(commands);
    task.await.unwrap();
}

#[tokio::test]
async fn send_replies_report_committed_text_and_allow_retry_after_failure() {
    let (_temp, db) = fixture();
    let chat = db.create_chat(PN.into()).await.unwrap();
    let text = "A long synthetic paragraph 👩🏽‍💻 with Romanian diacritics: ăâîșț.\n".repeat(120);
    let (archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(16);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    archives.send_replace(Some(db.clone()));
    views.changed().await.unwrap();
    for request in 1..=3 {
        db.blocking(move |c| {
            c.execute(
                "UPDATE chats SET read_only=?2 WHERE id=?1",
                rusqlite::params![chat, request == 2],
            )?;
            Ok(())
        })
        .unwrap();
        commands
            .send(Command::Send {
                id: crate::messaging::fresh_id().unwrap(),
                chat,
                text: text.clone(),
                request,
                draft_version: if request == 1 { 1 } else { 2 },
            })
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if views
                    .borrow_and_update()
                    .reply
                    .as_ref()
                    .is_some_and(|r| r.request == request)
                {
                    break;
                }
                views.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let reply = views.borrow().reply.clone().unwrap();
        assert_eq!(reply.saved, request != 2);
        assert_eq!(reply.text, text);
        // A successful reply means the entire text is already durable, even
        // if a receiver has not applied the following conversation snapshot.
        let expected = if request == 3 { 2 } else { 1 };
        let body = text.clone();
        let count: i32 = db
            .call(move |c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM messages WHERE sender='#self' AND body=?1",
                    [body],
                    |r| r.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(count, expected);
    }
    drop(commands);
    tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
    // Replacing/coalescing intermediate snapshots must retain the last reply.
    let final_view = views.borrow();
    assert_eq!(final_view.reply.as_ref().unwrap().request, 3);
    assert!(final_view.reply.as_ref().unwrap().saved);
    assert!(final_view.view.is_some());
}

#[tokio::test]
async fn a_send_through_a_merged_chat_names_its_target_and_does_not_restore_the_draft() {
    let (_temp, db) = fixture();
    let old = db.create_chat(LID.into()).await.unwrap();
    let target = db.create_chat(PN.into()).await.unwrap();
    // The UI still names the LID chat after this PN/LID merge.
    db.ingest(crate::archive::Batch {
        aliases: vec![(LID.into(), PN.into())],
        ..Default::default()
    })
    .await
    .unwrap();
    let (archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(16);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    archives.send_replace(Some(db.clone()));
    views.changed().await.unwrap();
    let text = "Synthetic merged-chat text 👩🏽‍💻\năâîșț".to_owned();
    commands
        .send(Command::Draft(old, text.clone(), 4))
        .await
        .unwrap();
    commands
        .send(Command::Send {
            id: crate::messaging::fresh_id().unwrap(),
            chat: old,
            text: text.clone(),
            request: 1,
            draft_version: 4,
        })
        .await
        .unwrap();
    // The merged view can reach Slint first; its composer then names the
    // target while still holding the submitted text.
    commands
        .send(Command::Select {
            id: target,
            previous: target,
            draft: text.clone(),
            draft_version: 4,
            revision: 1,
        })
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while views.borrow_and_update().revision != 1 {
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let snapshot = views.borrow().clone();
    let reply = snapshot.reply.unwrap();
    assert!(reply.saved);
    assert_eq!((reply.chat, reply.target), (old, target));
    let conversation = snapshot.view.unwrap().conversation.clone().unwrap();
    assert_eq!(conversation.chat.id, target);
    assert!(
        conversation.draft.is_empty(),
        "the sent text is not a draft"
    );
    assert_eq!(conversation.messages.last().unwrap().text, text);
    drop(commands);
    task.await.unwrap();
}

async fn reply_for(views: &mut watch::Receiver<Snapshot>, request: i32) -> SendReply {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            if let Some(reply) = views
                .borrow_and_update()
                .reply
                .clone()
                .filter(|r| r.request == request)
            {
                return reply;
            }
            views.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn a_repeated_send_command_with_the_same_id_keeps_one_message() {
    let (_temp, db) = fixture();
    let chat = db.create_chat(PN.into()).await.unwrap();
    let (archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(16);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    archives.send_replace(Some(db.clone()));
    views.changed().await.unwrap();
    let id = fresh_id().unwrap();
    let text = "Synthetic once 👩🏽‍💻\năâîșț".to_owned();
    for request in 1..=2 {
        commands
            .send(Command::Send {
                chat,
                text: text.clone(),
                id: id.clone(),
                request,
                draft_version: 1,
            })
            .await
            .unwrap();
        assert!(reply_for(&mut views, request).await.saved);
    }
    // A distinct ID with the same text is a deliberate second message.
    commands
        .send(Command::Send {
            chat,
            text: text.clone(),
            id: fresh_id().unwrap(),
            request: 3,
            draft_version: 2,
        })
        .await
        .unwrap();
    assert!(reply_for(&mut views, 3).await.saved);
    drop(commands);
    task.await.unwrap();
    let rows: Vec<String> = db
        .call(move |c| {
            Ok(c.prepare(
                "SELECT wire_id FROM messages WHERE chat_id=?1 AND sender='#self' ORDER BY id",
            )?
            .query_map([chat], |r| r.get(0))?
            .collect::<std::result::Result<_, _>>()?)
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0], id);
    assert_ne!(rows[1], id);
}

#[tokio::test]
async fn a_failed_send_from_a_chat_left_meanwhile_is_restored_as_its_draft() {
    let (_temp, db) = fixture();
    let chat = db.create_chat(PN.into()).await.unwrap();
    let other = db.create_chat(LID.into()).await.unwrap();
    db.blocking(move |c| {
        c.execute("UPDATE chats SET read_only=1 WHERE id=?1", [chat])?;
        Ok(())
    })
    .unwrap();
    let (archives, receiver) = watch::channel(None);
    let (commands, rx) = mpsc::channel(16);
    let (updates, mut views) = watch::channel(Snapshot::empty());
    let task = tokio::spawn(run(receiver, rx, updates));
    archives.send_replace(Some(db.clone()));
    views.changed().await.unwrap();
    let text = "Synthetic unsent 👩🏽‍💻\năâîșț".to_owned();
    for (request, newer) in [(1, ""), (2, "Typed while saving")] {
        commands
            .send(Command::Draft(chat, text.clone(), request))
            .await
            .unwrap();
        commands
            .send(Command::Send {
                chat,
                text: text.clone(),
                id: fresh_id().unwrap(),
                request,
                draft_version: request,
            })
            .await
            .unwrap();
        // The UI emptied the composer on submission, then left the chat; the
        // failure arrives afterwards and is queued behind that draft save.
        commands
            .send(Command::Select {
                id: other,
                previous: chat,
                draft: newer.into(),
                draft_version: request,
                revision: request,
            })
            .await
            .unwrap();
        assert!(!reply_for(&mut views, request).await.saved);
        commands
            .send(Command::RestoreDraft(chat, text.clone()))
            .await
            .unwrap();
        commands
            .send(Command::Select {
                id: chat,
                previous: other,
                draft: String::new(),
                draft_version: request,
                revision: request + 10,
            })
            .await
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while views.borrow_and_update().revision != request + 10 {
                views.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let view = views.borrow().view.clone().unwrap();
        let conversation = view.conversation.as_ref().unwrap();
        let expected = if newer.is_empty() {
            text.clone()
        } else {
            format!("{text}\n{newer}")
        };
        assert_eq!(conversation.draft, expected);
        assert!(conversation.messages.iter().all(|m| m.text != text));
        db.blocking(move |c| {
            c.execute("UPDATE chats SET draft='' WHERE id=?1", [chat])?;
            Ok(())
        })
        .unwrap();
    }
    drop(commands);
    task.await.unwrap();
}
