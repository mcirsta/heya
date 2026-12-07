//! Bounded app-state materialization for contacts and incoming read positions.
//! The SDK persists sync cursors, so Heya must recover events missed by old builds
//! or interrupted archive writes from a fresh snapshot.
use crate::{
    archive::{self, Archive, Contact, ReadUpdate},
    protocol_messages::{address, verify_identity},
    protocol_rebuild::{Progress, Rebuild, Remote},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Notify, watch};
use whatsapp_rust::{
    AppStateError, AppStateResyncReport, Client, ErrorChainExt, IqError,
    prelude::{Event, EventHandler, EventInterest, EventKind},
    wacore::{self, appstate_sync::AppStateSyncError, store::error::StoreError},
    wacore_binary::{Jid, JidExt},
};

#[derive(Default)]
struct Pending {
    chats: BTreeMap<(String, crate::chat_management::Setting), crate::chat_management::Update>,
    names: BTreeMap<String, Contact>,
    reads: BTreeMap<String, ReadUpdate>,
    stars: BTreeMap<(String, String, String), crate::message_actions::MarkUpdate>,
    calls: BTreeMap<(String, String), whatsapp_rust::wacore::types::events::CallLogSync>,
    aliases: BTreeMap<String, String>,
    bytes: usize,
    failed: bool,
}
#[derive(Default)]
struct Mailbox {
    pending: Mutex<Pending>,
    changed: Notify,
}
#[derive(Clone, Default)]
pub struct AppState(Arc<Mailbox>);
impl AppState {
    fn take(&self) -> archive::Result<Pending> {
        let mut pending = self
            .0
            .pending
            .lock()
            .map_err(|_| archive::Error::Database)?;
        if pending.failed {
            return Err(archive::Error::Limit);
        }
        Ok(std::mem::take(&mut pending))
    }
    pub(super) async fn flush(&self, archive: &Archive, replace: bool) -> archive::Result<()> {
        let pending = self.take()?;
        if replace || !pending.names.is_empty() || !pending.aliases.is_empty() {
            archive
                .save_contacts(
                    pending.names.into_values().collect(),
                    pending.aliases.into_iter().collect(),
                    replace,
                )
                .await?;
        }
        if !pending.reads.is_empty() {
            archive
                .read_updates(pending.reads.into_values().collect())
                .await?;
        }
        archive
            .save_chat_settings(pending.chats.into_values().collect())
            .await?;
        archive
            .save_message_marks(pending.stars.into_values().collect())
            .await?;
        crate::protocol_calls::save(archive, pending.calls.into_values().collect()).await?;
        Ok(())
    }
}

/// Inline, bounded, coalesced by contact identity. Full address-book snapshots
/// must not overflow the small receipt mailbox or enqueue thousands of UI jobs.
/// This callback never does I/O, logs data or waits on a database operation.
impl EventHandler for AppState {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[
            EventKind::ContactUpdate,
            EventKind::ContactRemoved,
            EventKind::MarkChatAsReadUpdate,
            EventKind::MuteUpdate,
            EventKind::ArchiveUpdate,
            EventKind::LockChatUpdate,
            EventKind::CallLogSync,
            EventKind::StarUpdate,
        ])
    }
    fn handle_event(&self, event: Arc<Event>) {
        if let Event::StarUpdate(update) = event.as_ref() {
            let Some(starred) = update.action.starred else {
                return;
            };
            if !(update.chat_jid.is_pn() || update.chat_jid.is_lid() || update.chat_jid.is_group())
                || update.message_id.is_empty()
            {
                return;
            }
            let jid = address(&update.chat_jid);
            let sender = if update.from_me {
                "#self".into()
            } else if let Some(participant) = &update.participant_jid {
                address(participant)
            } else if !update.chat_jid.is_group() {
                jid.clone()
            } else {
                return;
            };
            let key = (jid.clone(), sender.clone(), update.message_id.clone());
            let next = crate::message_actions::MarkUpdate {
                jid,
                sender,
                wire: update.message_id.clone(),
                starred: Some(starred),
                pinned_until: None,
                stamp: update.action_timestamp.map(|t| t.as_millis()),
            };
            let mut pending = self.0.pending.lock().expect("app-state mailbox poisoned");
            if pending.failed {
                return;
            }
            let old = pending.stars.get(&key);
            let size = key.0.len() + key.1.len() + key.2.len();
            if (pending.stars.len() >= 100_000 && old.is_none())
                || pending
                    .bytes
                    .saturating_add(if old.is_none() { size } else { 0 })
                    > 32 * 1024 * 1024
            {
                pending.failed = true;
            } else if old.is_none_or(|old| {
                old.stamp.is_none() || next.stamp.is_some() && next.stamp >= old.stamp
            }) {
                if old.is_none() {
                    pending.bytes = pending.bytes.saturating_add(size);
                }
                pending.stars.insert(key, next);
            }
            drop(pending);
            self.0.changed.notify_one();
            return;
        }
        if let Event::CallLogSync(call) = event.as_ref() {
            use whatsapp_rust::waproto::protobuf::Message as _;
            let mut pending = self.0.pending.lock().expect("app-state mailbox poisoned");
            let key = (address(&call.call_creator_jid), call.call_id.clone());
            let size = call.record.encoded_len() as usize + key.0.len() + key.1.len();
            if pending.failed {
                return;
            }
            let previous = pending.calls.get(&key);
            if previous.is_some_and(|old| call.timestamp < old.timestamp) {
                return;
            }
            let bytes = pending
                .bytes
                .saturating_sub(previous.map_or(0, |old| {
                    old.record.encoded_len() as usize + key.0.len() + key.1.len()
                }))
                .saturating_add(size);
            if (pending.calls.len() >= 100_000 && previous.is_none()) || bytes > 32 * 1024 * 1024 {
                pending.failed = true;
            } else {
                pending.calls.insert(key, call.clone());
                pending.bytes = bytes;
            }
            drop(pending);
            self.0.changed.notify_one();
            return;
        }
        if let Some(next) = chat_update(&event) {
            let mut pending = self.0.pending.lock().expect("app-state mailbox poisoned");
            let key = (next.jid.clone(), next.setting);
            if pending.failed {
                return;
            }
            if pending.chats.len() >= 100_000 && !pending.chats.contains_key(&key) {
                pending.failed = true;
            } else if pending
                .chats
                .get(&key)
                .is_none_or(|old| next.supersedes(old))
            {
                pending.chats.insert(key, next);
            }
            drop(pending);
            self.0.changed.notify_one();
            return;
        }
        if let Event::MarkChatAsReadUpdate(update) = event.as_ref() {
            if !(update.jid.is_pn() || update.jid.is_lid() || update.jid.is_group()) {
                return;
            }
            let Some(read) = update.action.read else {
                return;
            };
            let through = read
                .then(|| update.action.message_range.as_option())
                .flatten()
                .and_then(|range| {
                    range
                        .last_message_timestamp
                        .or_else(|| range.messages.iter().filter_map(|m| m.timestamp).max())
                })
                .map(crate::protocol_messages::seconds);
            let message = update.action.message_range.as_option().and_then(|range| {
                range
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.timestamp.map(crate::protocol_messages::seconds) == through)
                    .and_then(|m| {
                        let key = m.key.as_option()?;
                        Some(crate::archive::ReadMessage {
                            wire: key.id.clone()?,
                            sender: key.participant.clone().unwrap_or_default(),
                            outgoing: key.from_me?,
                        })
                    })
            });
            let next = ReadUpdate {
                message,
                jid: address(&update.jid),
                through,
                marked: !read,
                version: update.action_timestamp.map(|t| t.as_millis()),
            };
            let mut pending = self.0.pending.lock().expect("app-state mailbox poisoned");
            if pending.failed {
                return;
            }
            if pending.reads.len() >= 100_000 && !pending.reads.contains_key(&next.jid) {
                pending.failed = true;
            } else if let Some(old) = pending.reads.get_mut(&next.jid) {
                old.coalesce(next);
            } else {
                pending.reads.insert(next.jid.clone(), next);
            }
            drop(pending);
            self.0.changed.notify_one();
            return;
        }
        let (jid, name, timestamp, others) = match event.as_ref() {
            Event::ContactUpdate(update) => {
                let name = update
                    .action
                    .full_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .or(update.action.first_name.as_deref())
                    .unwrap_or_default();
                (
                    &update.jid,
                    name,
                    update.action_timestamp,
                    [
                        update.action.pn_jid.as_deref(),
                        update.action.lid_jid.as_deref(),
                    ],
                )
            }
            Event::ContactRemoved(update) => {
                (&update.jid, "", update.action_timestamp, [None, None])
            }
            _ => return,
        };
        if !jid.is_pn() && !jid.is_lid() {
            return;
        }
        let mut pending = self.0.pending.lock().expect("contact mailbox poisoned");
        if pending.failed {
            return;
        }
        // Explicit bound for an unexpectedly large/untrusted sync response.
        if pending.names.len() >= 100_000
            || pending.bytes.saturating_add(name.len()) > 32 * 1024 * 1024
        {
            pending.failed = true;
            self.0.changed.notify_one();
            return;
        }
        let mut pn = jid.is_pn().then(|| address(jid));
        let mut lid = jid.is_lid().then(|| address(jid));
        for other in others
            .into_iter()
            .flatten()
            .filter_map(|s| s.parse::<Jid>().ok())
        {
            if other.is_pn() {
                pn = Some(address(&other));
            } else if other.is_lid() {
                lid = Some(address(&other));
            }
        }
        if let (Some(lid), Some(pn)) = (lid, pn)
            && let Some(old) = pending.aliases.insert(lid, pn.clone())
            && old != pn
        {
            pending.failed = true;
        }
        let next = Contact {
            jid: address(jid),
            name: name.to_owned(),
            timestamp: timestamp.map(|t| t.as_millis()),
        };
        if pending
            .names
            .get(&next.jid)
            .is_none_or(|old| next.supersedes(old))
        {
            let old = pending.names.insert(next.jid.clone(), next);
            pending.bytes = pending
                .bytes
                .saturating_sub(old.map_or(0, |c| c.name.len()))
                + name.len();
        }
        drop(pending);
        self.0.changed.notify_one();
    }
}

fn chat_update(event: &Event) -> Option<crate::chat_management::Update> {
    use crate::chat_management::{Setting, Update};
    let (jid, setting, value, stamp) = match event {
        Event::MuteUpdate(u) => (
            &u.jid,
            Setting::Mute,
            if u.action.muted? {
                u.action.mute_end_timestamp.unwrap_or(-1)
            } else {
                0
            },
            u.action_timestamp,
        ),
        Event::ArchiveUpdate(u) => (
            &u.jid,
            Setting::Archive,
            i64::from(u.action.archived?),
            u.action_timestamp,
        ),
        Event::LockChatUpdate(u) => (
            &u.jid,
            Setting::Lock,
            i64::from(u.action.locked?),
            u.action_timestamp,
        ),
        _ => return None,
    };
    if !(jid.is_pn() || jid.is_lid() || jid.is_group()) || value < -1 {
        return None;
    }
    Some(Update {
        jid: address(jid),
        setting,
        value,
        stamp: stamp.map(|t| t.as_millis()),
    })
}

#[cfg(test)]
#[path = "protocol_chat_settings_tests.rs"]
mod chat_settings_tests;
#[cfg(test)]
#[path = "protocol_mark_tests.rs"]
mod mark_tests;

/// Why a request was incomplete, as fixed names and numbers. SDK error
/// text can contain account identifiers, so only known kinds are described.
fn unsynced(result: &Result<AppStateResyncReport, AppStateError>) -> String {
    let error = match result {
        Ok(report) => {
            let mut parts = Vec::new();
            for (label, names) in [
                ("refused", &report.fatal),
                ("not yet synced", &report.retryable),
                ("skipped", &report.skipped),
            ] {
                if !names.is_empty() {
                    let names: Vec<_> = names.iter().map(|name| name.as_str()).collect();
                    parts.push(format!("{label}: {}", names.join(", ")));
                }
            }
            return if parts.is_empty() {
                "a collection was missing from the report".into()
            } else {
                parts.join("; ")
            };
        }
        Err(AppStateError::NotConnected) => return "not connected".into(),
        Err(AppStateError::InvalidRequest(_)) => return "invalid request".into(),
        Err(error @ AppStateError::Internal(_)) => error,
        Err(_) => return "unknown error".into(),
    };
    for cause in error.sources() {
        if let Some(error) = cause.downcast_ref::<wacore::appstate::AppStateError>() {
            return error.to_string();
        }
        match cause.downcast_ref::<IqError>() {
            Some(IqError::Timeout) => return "request timed out".into(),
            Some(IqError::ServerError { code, .. }) => return format!("server error {code}"),
            Some(_) => return "request failed".into(),
            None => {}
        }
        match cause.downcast_ref::<AppStateSyncError>() {
            Some(AppStateSyncError::KeyNotFound(_)) => return "missing decryption key".into(),
            Some(AppStateSyncError::Store(_)) => return "session storage error".into(),
            _ => {}
        }
        if cause.downcast_ref::<StoreError>().is_some() {
            return "session storage error".into();
        }
        if cause
            .downcast_ref::<wacore::appstate::validation::ValidationError>()
            .is_some()
        {
            return "malformed server data".into();
        }
    }
    "unclassified error".into()
}

pub async fn run(
    archive: Archive,
    client: Arc<Client>,
    contacts: AppState,
    mut online: watch::Receiver<bool>,
    mut stop: watch::Receiver<bool>,
    rebuild: bool,
) -> archive::Result<bool> {
    let mut verified = false;
    let mut rebuild = rebuild.then(Rebuild::new);
    let mut retry = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            biased;
            _ = stop.changed() => {
                if verified {
                    contacts.flush(&archive, false).await?;
                }
                return Ok(verified && rebuild.is_none());
            }
            result = online.changed() => { if result.is_err() { return Ok(false); } },
            _ = contacts.0.changed.notified() => {},
            _ = retry.tick() => {},
        }
        if !*online.borrow() {
            continue;
        }
        if !verified {
            verify_identity(&client, &archive).await?;
            verified = true;
            let own = client.persistence_manager().get_device_snapshot();
            if let Some(pn) = &own.pn {
                let mut batch = crate::archive::Batch::default();
                batch.profiles.push((address(pn), own.push_name.clone()));
                if let Some(lid) = &own.lid {
                    batch.aliases.push((address(lid), address(pn)));
                }
                archive.ingest(batch).await?;
            }
            if archive.needs_call_snapshot().await?
                || archive.needs_message_marks_snapshot().await?
            {
                rebuild.get_or_insert_with(Rebuild::new);
            }
        }
        contacts.flush(&archive, false).await?;
        let Some(parts) = &mut rebuild else { continue };
        while *online.borrow()
            && let Some(request) = parts.due(&client).await
        {
            // with_event_handler is synchronous: a successful report means all
            // replayed events have reached this mailbox. Names stay staged
            // during the request, then replace the saved ones atomically,
            // including removal of contacts absent from the snapshot. Changes
            // interleaved with the replay are folded by mutation timestamp.
            let result = tokio::select! {
                biased;
                _ = stop.changed() => return Ok(false), // dirty mark survives cancellation
                result = client.request(request.name, request.mode) => result,
            };
            let progress = parts.record(&client, request, &result).await;
            let replace = progress == Progress::Synced { replace: true };
            contacts.flush(&archive, replace).await?;
            let name = request.name.as_str();
            match progress {
                Progress::Synced { .. } => {}
                Progress::Refused => eprintln!(
                    "Heya: app-state {name} was refused by the server; saved state retained"
                ),
                Progress::Waiting { phone, pause } => eprintln!(
                    "Heya: app-state {name} incomplete ({}); saved state retained, {}next request in {} s",
                    unsynced(&result),
                    if phone { "waiting for the phone, " } else { "" },
                    pause.as_secs()
                ),
            }
        }
        if parts.complete() {
            archive.finish_call_snapshot().await?;
            archive.finish_message_marks_snapshot().await?;
            eprintln!("Heya: contacts, calls and read state synchronized");
            rebuild = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{
        Batch, ChatMeta,
        tests::{LID, PN, fixture, record},
    };
    use whatsapp_rust::{
        WAPatchName,
        prelude::wa,
        wacore::types::events::{ContactRemoved, ContactUpdate},
    };

    fn update(jid: &str, name: &str, stamp: i64, pn: Option<&str>) -> Arc<Event> {
        let mut action = wa::sync_action_value::ContactAction::default();
        action.full_name = Some(name.into());
        action.first_name = Some("Synthetic first name".into());
        action.pn_jid = pn.map(str::to_owned);
        let stamp = whatsapp_rust::Timestamp::from_millis(stamp).unwrap();
        Arc::new(Event::ContactUpdate(
            ContactUpdate::builder()
                .jid(jid.parse().unwrap())
                .timestamp(stamp)
                .action_timestamp(stamp)
                .action(Box::new(action))
                .from_full_sync(true)
                .build(),
        ))
    }
    async fn title(archive: &Archive, chat: i32) -> String {
        archive
            .view(chat, 100, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap()
            .chat
            .title
    }

    #[test]
    fn an_incomplete_sync_names_its_cause_without_private_details() {
        let mut report = AppStateResyncReport::default();
        report.synced = vec![WAPatchName::Regular];
        report.fatal = vec![WAPatchName::RegularHigh];
        report.retryable = vec![WAPatchName::RegularLow, WAPatchName::CriticalUnblockLow];
        assert_eq!(
            unsynced(&Ok(report)),
            "refused: regular_high; not yet synced: regular_low, critical_unblock_low"
        );
        // As the SDK does: the concrete error is boxed, at any depth.
        #[derive(Debug)]
        struct Outer(IqError);
        impl std::fmt::Display for Outer {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("private 15550000001")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let internal = |error: Box<dyn std::error::Error + Send + Sync>| {
            unsynced(&Err(AppStateError::Internal(error)))
        };
        assert_eq!(
            internal(Box::new(
                wacore::appstate::AppStateError::SnapshotMACMismatch
            )),
            "snapshot MAC mismatch"
        );
        assert_eq!(
            internal(Box::new(Outer(IqError::Timeout))),
            "request timed out"
        );
        assert_eq!(
            internal(Box::new(AppStateSyncError::KeyNotFound(
                "private key".into()
            ))),
            "missing decryption key"
        );
        assert_eq!(internal("private 15550000001".into()), "unclassified error");
        assert_eq!(unsynced(&Err(AppStateError::NotConnected)), "not connected");
    }

    #[tokio::test]
    async fn read_echo_keeps_the_own_message_boundary_with_same_second_arrivals() {
        use whatsapp_rust::wacore::types::events::MarkChatAsReadUpdate;
        let (_temp, archive) = fixture();
        let mut old = record("old");
        old.timestamp = 100;
        let mut own = record("own");
        own.timestamp = 200;
        own.outgoing = true;
        let mut newer = record("newer");
        newer.timestamp = 200;
        archive
            .ingest(Batch {
                messages: vec![old, own, newer],
                live: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let jid = PN.parse().unwrap();
        let reference = whatsapp_rust::MessageRef::new(
            &jid,
            whatsapp_rust::MessageId::new("own").unwrap(),
            None,
            true,
        )
        .unwrap();
        let mut action = wa::sync_action_value::MarkChatAsReadAction::default();
        action.read = Some(true);
        action.message_range = whatsapp_rust::waproto::protobuf::MessageField::some(
            whatsapp_rust::message_range(200, None, [(reference, 200)]),
        );
        let stamp = whatsapp_rust::time::now_utc();
        let state = AppState::default();
        state.handle_event(Arc::new(Event::MarkChatAsReadUpdate(
            MarkChatAsReadUpdate::builder()
                .jid(jid)
                .timestamp(stamp)
                .action_timestamp(stamp)
                .action(Box::new(action))
                .from_full_sync(false)
                .build(),
        )));
        state.flush(&archive, false).await.unwrap();
        let view = archive
            .view(0, 100, String::new(), false, false)
            .await
            .unwrap();
        assert_eq!(
            view.chats[0].unread, 1,
            "an echo must not round a keyed read up to the whole second"
        );
    }

    #[tokio::test]
    async fn read_snapshot_bursts_coalesce_and_never_create_phantom_sidebar_chats() {
        use whatsapp_rust::wacore::types::events::MarkChatAsReadUpdate;
        use whatsapp_rust::waproto::protobuf::MessageField;
        let (_temp, archive) = fixture();
        let state = AppState::default();
        for i in 0..2048 {
            let stamp = whatsapp_rust::Timestamp::from_secs(1_700_000_000).unwrap();
            let mut action = wa::sync_action_value::MarkChatAsReadAction::default();
            action.read = Some(true);
            action.message_range = MessageField::some(whatsapp_rust::message_range(
                1_700_000_000,
                None,
                Vec::new(),
            ));
            let event = Arc::new(Event::MarkChatAsReadUpdate(
                MarkChatAsReadUpdate::builder()
                    .jid(format!("155501{i:05}@s.whatsapp.net").parse().unwrap())
                    .timestamp(stamp)
                    .action_timestamp(stamp)
                    .action(Box::new(action))
                    .from_full_sync(true)
                    .build(),
            ));
            state.handle_event(event.clone());
            state.handle_event(event);
        }
        assert_eq!(state.0.pending.lock().unwrap().reads.len(), 2048);
        state.flush(&archive, false).await.unwrap();
        assert!(
            archive
                .view(0, 100, String::new(), false, false)
                .await
                .unwrap()
                .chats
                .is_empty()
        );
        let mut message = record("late-offline");
        message.chat = "15550100000@s.whatsapp.net".into();
        archive
            .ingest(Batch {
                messages: vec![message.clone()],
                live: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            archive
                .view(0, 100, String::new(), false, false)
                .await
                .unwrap()
                .chats[0]
                .unread,
            0
        );
        message.id = "new".into();
        message.timestamp += 1;
        archive
            .ingest(Batch {
                messages: vec![message],
                live: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            archive
                .view(0, 100, String::new(), false, false)
                .await
                .unwrap()
                .chats[0]
                .unread,
            1
        );
    }

    #[tokio::test]
    async fn phonebook_names_cover_self_new_chats_aliases_and_group_senders() {
        let (_temp, archive) = fixture();
        let contacts = AppState::default();
        // Arrival before any message must not create a phantom conversation.
        contacts.handle_event(update(LID, "Saved 👩🏽‍💻 contact", 20, Some(PN)));
        contacts.flush(&archive, false).await.unwrap();
        assert!(
            archive
                .view(0, 100, String::new(), false, false)
                .await
                .unwrap()
                .chats
                .is_empty()
        );
        let chat = archive.create_chat(LID.into()).await.unwrap();
        assert_eq!(title(&archive, chat).await, "Saved 👩🏽‍💻 contact");
        let mut message = record("self-echo");
        message.outgoing = true;
        message.sender_name = String::new();
        archive
            .ingest(Batch {
                messages: vec![message],
                profiles: vec![(PN.into(), "Profile name".into())],
                chats: vec![ChatMeta {
                    jid: PN.into(),
                    name: "History name".into(),
                    ..Default::default()
                }],
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(title(&archive, chat).await, "Saved 👩🏽‍💻 contact");
        let mut message = record("group-inbound");
        message.chat = "15550000001-42@g.us".into();
        message.sender = LID.into();
        message.sender_name = "Profile name".into();
        archive
            .ingest(Batch {
                messages: vec![message],
                ..Default::default()
            })
            .await
            .unwrap();
        let group = archive
            .create_chat("15550000001-42@g.us".into())
            .await
            .unwrap();
        let view = archive
            .view(group, 100, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(view.messages[0].sender, "Saved 👩🏽‍💻 contact");
        // A rename applies to already archived messages and sidebar/header alike.
        contacts.handle_event(update(PN, "Renamed contact", 30, None));
        contacts.handle_event(update(PN, "Stale replay", 10, None));
        contacts.flush(&archive, false).await.unwrap();
        assert_eq!(title(&archive, chat).await, "Renamed contact");
        let stamp = whatsapp_rust::Timestamp::from_millis(40).unwrap();
        contacts.handle_event(Arc::new(Event::ContactRemoved(
            ContactRemoved::builder()
                .jid(PN.parse().unwrap())
                .timestamp(stamp)
                .action_timestamp(stamp)
                .from_full_sync(false)
                .build(),
        )));
        contacts.flush(&archive, false).await.unwrap();
        assert_eq!(
            title(&archive, chat).await,
            "Profile name",
            "removal must not resurrect the historical saved name"
        );
        contacts.handle_event(update(PN, "Stale replay after remove", 30, None));
        contacts.flush(&archive, false).await.unwrap();
        assert_eq!(title(&archive, chat).await, "Profile name");
    }

    #[tokio::test]
    async fn contact_snapshot_bursts_coalesce_and_replace_atomically() {
        let (_temp, archive) = fixture();
        let contacts = AppState::default();
        let chat = archive.create_chat(PN.into()).await.unwrap();
        contacts.handle_event(update(PN, "Saved contact", 1, None));
        contacts.flush(&archive, false).await.unwrap();
        for i in 0..2048 {
            let jid = format!("155501{i:05}@s.whatsapp.net");
            contacts.handle_event(update(&jid, "Old synthetic name", 1, None));
            contacts.handle_event(update(&jid, "New synthetic name", 2, None));
        }
        assert_eq!(contacts.0.pending.lock().unwrap().names.len(), 2048);
        contacts.flush(&archive, false).await.unwrap();
        archive
            .blocking(|db| {
                let count: i64 = db.query_row(
                    "SELECT count(*) FROM contacts WHERE saved_name='New synthetic name'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(count, 2048);
                Ok(())
            })
            .unwrap();
        assert_eq!(
            archive
                .view(0, 10, String::new(), false, false)
                .await
                .unwrap()
                .chats
                .len(),
            1
        );
        contacts.handle_event(update(PN, "Must roll back", 2, None));
        archive.blocking(|db| {
            db.execute_batch("CREATE TRIGGER fail_contacts BEFORE INSERT ON contacts BEGIN SELECT RAISE(ABORT,'synthetic disk full'); END;")?;
            Ok(())
        }).unwrap();
        assert!(contacts.flush(&archive, true).await.is_err());
        assert_eq!(
            title(&archive, chat).await,
            "Saved contact",
            "failed replacement rolls back removal"
        );
        archive
            .blocking(|db| {
                db.execute_batch("DROP TRIGGER fail_contacts")?;
                Ok(())
            })
            .unwrap();
        // Full snapshot excludes this contact: only its saved name is removed.
        contacts.flush(&archive, true).await.unwrap();
        assert_eq!(title(&archive, chat).await, "15550000001");
        contacts.handle_event(update(PN, "   ", 50, None));
        contacts.flush(&archive, false).await.unwrap();
        assert_eq!(title(&archive, chat).await, "Synthetic first name");
    }
}
