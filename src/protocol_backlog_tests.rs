//! Offline backlogs of receipts: none may be lost while the archive is busy,
//! when a save fails, or when the session ends with receipts still queued.
use super::*;
use crate::{
    archive::tests::{LID, PN, fixture, record},
    protocol_calling::Calling,
};
use chrono::Utc;
use whatsapp_rust::{
    prelude::Bot,
    wacore::{
        store::in_memory::InMemoryBackend,
        types::{
            events::{DeleteMessageForMeUpdate, Receipt},
            message::MessageSource,
        },
    },
};

fn receipt(chat: &str, own: bool, kind: ReceiptType, id: String) -> Arc<Event> {
    let source = MessageSource {
        chat: chat.parse().unwrap(),
        sender: chat.parse().unwrap(),
        is_from_me: own,
        ..Default::default()
    };
    Arc::new(Event::Receipt(
        Receipt::builder()
            .source(source)
            .message_ids(vec![id.as_str().into()])
            .timestamp(whatsapp_rust::time::now_utc())
            .r#type(kind)
            .offline(true)
            .build(),
    ))
}
fn read(id: String) -> Arc<Event> {
    receipt(PN, true, ReceiptType::ReadSelf, id)
}
fn unread(archive: &Archive) -> i64 {
    archive
        .blocking(|db| {
            Ok(
                db.query_row("SELECT count(*) FROM messages WHERE unread=1", [], |r| {
                    r.get(0)
                })?,
            )
        })
        .unwrap()
}
async fn receive(archive: &Archive, prefix: &str, count: i64) {
    let messages = (0..count)
        .map(|i| {
            let mut message = record(&format!("{prefix}{i}"));
            message.timestamp += i;
            message
        })
        .collect();
    archive
        .ingest(Batch {
            messages,
            live: true,
            ..Default::default()
        })
        .await
        .unwrap();
}
async fn session(archive: &Archive) -> (Arc<Client>, Calling) {
    let bot = Bot::builder()
        .with_backend(InMemoryBackend::new())
        .build()
        .await
        .unwrap();
    let client = bot.client();
    (client.clone(), Calling::new(client, archive.clone()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_backlog_is_saved_in_groups_while_the_archive_is_busy() {
    const COUNT: i64 = 3000;
    let (_temp, archive) = fixture();
    let (client, calling) = session(&archive).await;
    receive(&archive, "m", COUNT).await;
    assert_eq!(unread(&archive), COUNT);
    let (sender, mut received) = mpsc::channel(QUEUE);
    let (overflow, overflowed) = watch::channel(false);
    let handler = MessageEvents { sender, overflow };
    let busy = {
        let archive = archive.clone();
        tokio::task::spawn_blocking(move || {
            archive.blocking(|_| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                Ok(())
            })
        })
    };
    // Reversed: one receipt must not depend on an earlier one being saved.
    for i in (0..COUNT).rev() {
        handler.handle_event(read(format!("m{i}")));
    }
    drop(handler);
    assert!(!*overflowed.borrow());
    let before = *archive.subscribe().borrow();
    let mut queue = Vec::new();
    while received.recv_many(&mut queue, GROUP).await > 0 {
        while !queue.is_empty() {
            save_next(&archive, &client, &calling, &mut queue)
                .await
                .unwrap();
        }
    }
    busy.await.unwrap().unwrap();
    assert_eq!(unread(&archive), 0);
    let notices = *archive.subscribe().borrow() - before;
    assert!(notices <= COUNT as u64 / GROUP as u64 + 1, "{notices}");
}

#[tokio::test]
async fn receipts_survive_a_failed_save_and_the_end_of_the_session() {
    let (_temp, archive) = fixture();
    let (client, calling) = session(&archive).await;
    receive(&archive, "m", 600).await;
    let mut queue: Vec<_> = (0..600).map(|i| read(format!("m{i}"))).collect();
    let sql = |sql: &'static str| archive.blocking(move |db| Ok(db.execute_batch(sql)?));
    sql("CREATE TRIGGER fail_read BEFORE INSERT ON pending_reads WHEN NEW.wire_id='m100' BEGIN SELECT RAISE(ABORT,'synthetic disk failure'); END;").unwrap();
    assert_eq!(
        save_next(&archive, &client, &calling, &mut queue).await,
        Err(archive::Error::Database)
    );
    assert_eq!(queue.len(), 600, "a failed group stays queued");
    assert_eq!(unread(&archive), 600, "and is not partly applied");
    sql("DROP TRIGGER fail_read;").unwrap();
    assert!(save_rest(&archive, queue).await.unwrap());
    assert_eq!(unread(&archive), 0);

    receive(&archive, "later", 1).await;
    let deleted = DeleteMessageForMeUpdate::builder()
        .chat_jid(PN.parse().unwrap())
        .message_id("later0".into())
        .from_me(false)
        .timestamp(whatsapp_rust::time::now_utc())
        .action(Default::default())
        .from_full_sync(false)
        .build();
    let queue = vec![
        Arc::new(Event::DeleteMessageForMeUpdate(deleted)),
        read("later0".into()),
    ];
    assert!(
        !save_rest(&archive, queue).await.unwrap(),
        "an unsaved event asks the next connection for the full state"
    );
    assert_eq!(unread(&archive), 0);
}

#[tokio::test]
async fn one_group_mixes_reads_deliveries_and_receipts_that_precede_their_message() {
    let (_temp, archive) = fixture();
    let (client, calling) = session(&archive).await;
    client
        .persistence_manager()
        .modify_device(|d| d.pn = Some("15550000999@s.whatsapp.net".parse().unwrap()))
        .await;
    receive(&archive, "m", 2).await;
    let chat = archive.create_chat(PN.into()).await.unwrap();
    archive
        .queue(chat, "reply".into(), "Synthetic reply".into())
        .await
        .unwrap();
    let mut queue = vec![
        receipt(PN, false, ReceiptType::Read, "reply".into()),
        read("m1".into()),
        receipt(PN, false, ReceiptType::Delivered, "reply".into()),
        read("early".into()),
        // Not evidence about any message: ignored without failing the group.
        receipt(PN, true, ReceiptType::Delivered, "m0".into()),
    ];
    save_next(&archive, &client, &calling, &mut queue)
        .await
        .unwrap();
    assert!(queue.is_empty());
    assert_eq!(unread(&archive), 0);
    let delivery: String = archive
        .blocking(|db| {
            Ok(db.query_row(
                "SELECT delivery FROM messages WHERE wire_id='reply'",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(delivery, "read", "a later delivery never downgrades a read");
    // Newer than the confirmed reply, which already reads everything before it.
    let mut early = record("early");
    early.timestamp = Utc::now().timestamp() + 100;
    archive
        .ingest(Batch {
            messages: vec![early],
            live: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(unread(&archive), 0);

    // At the end of a session there is no client to resolve a hidden number;
    // learning it later moves the read to the right chat.
    let mut last = record("last");
    last.timestamp = Utc::now().timestamp() + 200;
    archive
        .ingest(Batch {
            messages: vec![last],
            live: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let hidden = receipt(LID, true, ReceiptType::ReadSelf, "last".into());
    assert!(save_rest(&archive, vec![hidden]).await.unwrap());
    assert_eq!(unread(&archive), 1);
    archive
        .save_receipts(vec![(LID.into(), PN.into())], Vec::new())
        .await
        .unwrap();
    assert_eq!(unread(&archive), 0);
}
