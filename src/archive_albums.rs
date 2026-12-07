//! Album indexing and viewer projection. No protocol decoding on a viewer click.
use super::*;
use crate::{message_content::Album, photos::Gallery};

impl Archive {
    /// Backfill only association columns: existing cached originals/previews and
    /// caption edits keep their identity. Each batch is restartable and atomic.
    pub fn repair_albums(&self, decode: impl Fn(&[u8]) -> Option<Album>) -> Result<()> {
        if self.blocking(|db| Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM metadata WHERE key='album_decoder_revision' AND value='1')", [], |r|r.get::<_,bool>(0))?))? { return Ok(()); }
        let mut after = 0;
        loop {
            let last = self.blocking(|db| {
                let tx = db.transaction()?;
                let rows = tx.prepare("SELECT id,raw FROM messages WHERE id>?1 AND length(raw)>0 AND deleted=0 AND (expires IS NULL OR expires>unixepoch()) ORDER BY id LIMIT 100")?
                    .query_map([after], |r|Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
                for (id, raw) in &rows {
                    if let Some(album) = decode(raw) {
                        tx.execute("UPDATE messages SET album=?2,album_index=?3 WHERE id=?1 AND album IS NULL",params![id,album.parent,album.index])?;
                    }
                }
                if rows.is_empty() { tx.execute("INSERT OR REPLACE INTO metadata VALUES('album_decoder_revision','1')",[])?; }
                tx.commit()?;
                Ok(rows.last().map(|r|r.0))
            })?;
            match last {
                Some(id) => after = id,
                None => return Ok(()),
            }
        }
    }

    pub async fn photo_gallery(&self, chat: i32, id: i32) -> Result<Option<Gallery>> {
        self.call(move |db| {
            let chat = local_chat(db, chat)?;
            if chat_settings::unlocked(db, chat).is_err() { return Ok(None); }
            let selected = db.query_row(&format!("SELECT m.sender,m.album,m.body,m.stamp,m.outgoing,
                coalesce(nullif(trim(n.saved_name),''),nullif(trim(n.profile_name),''),m.sender_name),
                nullif(trim(n.saved_name),'') IS NOT NULL,c.is_group,m.content,m.wire_id,m.delivery,length(m.raw)
                FROM messages m JOIN chats c ON c.id=m.chat_id LEFT JOIN contacts n ON n.jid=m.sender
                WHERE m.id=?1 AND m.chat_id=?2 AND {}",photos::ELIGIBLE), params![id,chat], |r| {
                Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,bool>(4)?,r.get::<_,String>(5)?,r.get::<_,bool>(6)?,r.get::<_,bool>(7)?,r.get::<_,String>(8)?,r.get::<_,String>(9)?,r.get::<_,String>(10)?,r.get::<_,i64>(11)?))
            }).optional()?;
            let Some((author,album,body,stamp,outgoing,name,saved,group,content,wire,delivery,raw_len))=selected else { return Ok(None); };
            let members = members(db, chat, &author, album, id, stamp)?;
            let Some(position)=members.iter().position(|&member|member==id) else { return Ok(None); };
            let mut content = serde_json::from_str::<crate::message_content::Content>(&content).unwrap_or_default();
            content.metadata = crate::message_actions::Metadata {wire:wire.clone(),stamp,delivery:delivery.clone(),..Default::default()};
            marks::project(db, chat, &author, &wire, &mut content.metadata)?;
            actions::Projection::load(db, chat, 1, (stamp,id))?.apply(db,&wire,&mut content)?;
            content.metadata.pending=controls::pending_one(db,chat,&author,&wire)?;
            content.unavailable = raw_len==0 && (!outgoing || !matches!(delivery.as_str(),"accepted"|"delivered"|"read"));
            let sender = if outgoing {"You".into()} else if group {domain::participant_name(&name,saved,&author)} else {name};
            let when=crate::message_time::local(stamp);
            let message=domain::Message {
                id,sender:sender.clone(),sender_id:author,text:body.clone(),
                time:when.map(|t|t.format("%H:%M").to_string()).unwrap_or_default(),date:when.map(|t|t.date_naive()),
                outgoing,local:false,content:Arc::new(content),
            };
            Ok(Some(Gallery {
                id,members,position,
                sender,
                date:when.map(|t|t.format("%d %b %Y, %H:%M").to_string()).unwrap_or_default(), caption:message.content.body.clone().unwrap_or(body),
                message:Some(message),
            }))
        }).await
    }

    /// The viewer's photos for `id`'s album, in album order, with send times.
    /// Explicit and inferred albums resolve exactly as in the photo viewer.
    pub async fn album_photos(&self, chat: i32, id: i32) -> Result<Vec<(i32, i64)>> {
        self.call(move |db| {
            let chat = local_chat(db, chat)?;
            if chat_settings::unlocked(db, chat).is_err() {
                return Ok(Vec::new());
            }
            let selected = db
                .query_row(
                    &format!("SELECT m.sender,m.album,m.stamp FROM messages m WHERE m.id=?1 AND m.chat_id=?2 AND {}", photos::ELIGIBLE),
                    params![id, chat],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, i64>(2)?)),
                )
                .optional()?;
            let Some((author, album, stamp)) = selected else {
                return Ok(Vec::new());
            };
            let mut when = db.prepare_cached("SELECT stamp FROM messages WHERE id=?1")?;
            members(db, chat, &author, album, id, stamp)?
                .into_iter()
                .map(|member| Ok((member, when.query_row([member], |r| r.get(0))?)))
                .collect()
        })
        .await
    }

    /// Which of `ids` already have a cached original photo (not yet verified).
    pub async fn cached_photos(&self, ids: Vec<i32>) -> Result<std::collections::HashSet<i32>> {
        self.call(move |db| {
            let mut query = db.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM message_photos WHERE message_id=?1 AND length(original)>0)",
            )?;
            let mut cached = std::collections::HashSet::new();
            for id in ids {
                if query.query_row([id], |r| r.get::<_, bool>(0))? {
                    cached.insert(id);
                }
            }
            Ok(cached)
        })
        .await
    }

    /// Only small cached/embedded previews for the bounded filmstrip. Viewing an
    /// album never queues downloads of its other full-size photos.
    pub async fn album_thumbnails(
        &self,
        ids: Vec<i32>,
        known: std::collections::BTreeMap<i32, i64>,
    ) -> Result<Vec<(i32, i64, Vec<u8>)>> {
        self.call(move |db| {
            let mut query=db.prepare_cached(&format!("SELECT coalesce(p.revision,0),coalesce(nullif(p.preview,X''),m.thumbnail) FROM messages m LEFT JOIN message_photos p ON p.message_id=m.id WHERE m.id=?1 AND {} AND coalesce(p.revision,0)<>?2",photos::ELIGIBLE))?;
            let mut rows=Vec::new();
            for id in ids.into_iter().take(crate::photos::MAX_THUMBNAILS) {
                if let Some((revision,bytes))=query.query_row(params![id,known.get(&id).copied().unwrap_or(-1)],|r|Ok((r.get(0)?,r.get(1)?))).optional()? {rows.push((id,revision,bytes));}
            }
            Ok(rows)
        }).await
    }
}

/// Explicit albums: every eligible photo with the same album key from the same
/// author. Otherwise the inferred run containing `id`.
fn members(
    db: &Connection,
    chat: i32,
    author: &str,
    album: Option<String>,
    id: i32,
    stamp: i64,
) -> Result<Vec<i32>> {
    if let Some(album) = album {
        Ok(db.prepare_cached(&format!("SELECT m.id FROM messages m WHERE m.chat_id=?1 AND m.sender=?2 AND m.album=?3 AND {} ORDER BY m.album_index IS NULL,m.album_index,m.stamp,m.id", photos::ELIGIBLE))?
            .query_map(params![chat,author,album],|r|r.get::<_,i32>(0))?.collect::<std::result::Result<Vec<_>,_>>()?)
    } else {
        photo_groups::members(db, chat, id, stamp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::tests::{PN, fixture, record};
    use whatsapp_rust::{
        prelude::wa,
        waproto::{codec, protobuf::MessageField},
    };

    fn album_photos(count: i32) -> Vec<Record> {
        (0..count)
            .map(|i| {
                let mut m = record(&format!("grid-{i}"));
                m.timestamp += i64::from(i);
                m.album = Some(Album {
                    parent: "grid-parent".into(),
                    index: Some(i as u32),
                });
                m.content = crate::message_content::Content {
                    body: Some(String::new()),
                    photo: Some(crate::message_content::Photo {
                        width: 900,
                        height: 1200,
                        size: Some(1),
                    }),
                    ..Default::default()
                };
                m
            })
            .collect()
    }

    fn album_parent() -> Record {
        let mut album = wa::message::AlbumMessage::default();
        album.expected_image_count = Some(38);
        let mut message = wa::Message::default();
        message.album_message = MessageField::some(album);
        let mut parent = record("grid-parent");
        parent.visible = false;
        parent.text = String::new();
        parent.raw = codec::message_to_vec(&message);
        parent
    }

    #[tokio::test]
    async fn an_album_reaction_is_one_message_to_the_album_and_shows_on_every_photo() {
        let (_temp, db) = fixture();
        db.bind_account("15550000009@s.whatsapp.net".into(), "Owner".into())
            .await
            .unwrap();
        let mut messages = album_photos(38);
        messages.push(album_parent());
        // A contact reacts to the album, and separately to one photo.
        for (id, target, emoji) in [
            ("parent-like", "grid-parent", "❤️"),
            ("photo-like", "grid-5", "😮"),
        ] {
            let mut event = record(id);
            event.visible = false;
            event.content.reaction = Some(crate::message_content::ReactionEvent {
                target: target.into(),
                emoji: emoji.into(),
                at: 10,
            });
            messages.push(event);
        }
        db.ingest(Batch {
            messages,
            ..Default::default()
        })
        .await
        .unwrap();
        let chat = db.create_chat(PN.into()).await.unwrap();
        let page = db
            .view(chat, 100, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(page.messages.len(), 38, "the album message stays hidden");
        // Like WhatsApp's album bubble, the card totals album and photo reactions.
        assert!(
            page.messages
                .iter()
                .all(|m| m.content.album_reaction_summary == "❤️  😮")
        );
        assert!(
            page.messages
                .iter()
                .all(|m| m.content.album_own_reaction.is_empty())
        );
        let reacted = page
            .messages
            .iter()
            .find(|m| m.content.reaction_summary == "😮");
        assert!(reacted.is_some(), "photo reactions stay on their photo");
        assert_eq!(
            crate::photo_albums::Layout::new(&page.messages, true).grids[&0]
                .members
                .len(),
            38,
            "a reacted photo stays in an explicit album card"
        );

        db.queue_album_reaction(
            chat,
            page.messages[20].id,
            "album-reaction".into(),
            "👍".into(),
        )
        .await
        .unwrap();
        let queued = db.claim_next().await.unwrap().unwrap();
        assert!(
            db.claim_next().await.unwrap().is_none(),
            "one reaction, not one per photo"
        );
        let reaction = codec::message_decode(&queued.raw).unwrap();
        let key = reaction.reaction_message.key.as_option().unwrap();
        assert_eq!(key.id.as_deref(), Some("grid-parent"));
        assert_eq!(key.from_me, Some(false));
        assert_eq!(reaction.reaction_message.text.as_deref(), Some("👍"));
        let page = db
            .view(chat, 100, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert!(
            page.messages
                .iter()
                .all(|m| m.content.album_own_reaction == "👍")
        );
        assert!(
            page.messages
                .iter()
                .all(|m| m.content.album_reaction_summary == "❤️  👍  😮"),
            "your queued album reaction joins the total"
        );
        assert!(
            page.messages
                .iter()
                .all(|m| m.content.own_reaction.is_empty())
        );
    }

    #[tokio::test]
    async fn an_album_reaction_without_its_album_message_is_refused() {
        let (_temp, db) = fixture();
        db.bind_account("15550000009@s.whatsapp.net".into(), "Owner".into())
            .await
            .unwrap();
        let mut messages = album_photos(3);
        messages.push(record("plain"));
        db.ingest(Batch {
            messages,
            ..Default::default()
        })
        .await
        .unwrap();
        let chat = db.create_chat(PN.into()).await.unwrap();
        let page = db
            .view(chat, 100, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        for message in page.messages.iter() {
            assert!(
                db.queue_album_reaction(chat, message.id, format!("r-{}", message.id), "👍".into())
                    .await
                    .is_err()
            );
        }
        assert!(db.claim_next().await.unwrap().is_none());
    }
    #[tokio::test]
    async fn timeline_album_counts_cover_other_pages_and_refresh_after_changes() {
        let (_temp, db) = fixture();
        let records = album_photos(38);
        db.ingest(Batch {
            messages: records,
            ..Default::default()
        })
        .await
        .unwrap();
        let chat = db.create_chat(PN.into()).await.unwrap();
        let page = db
            .view(chat, 2, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(page.messages.len(), 2);
        assert!(page.messages.iter().all(|m| m.content.album_count == 38));
        assert_eq!(
            crate::photo_albums::Layout::new(&page.messages, true).grids[&0].total,
            38
        );
        let gallery = db
            .photo_gallery(chat, page.messages[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gallery.members.len(), 38);
        db.call(|c| {
            c.execute(
                "UPDATE messages SET deleted=1,content='' WHERE wire_id='grid-0'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let page = db
            .view(chat, 2, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert!(page.messages.iter().all(|m| m.content.album_count == 37));
        // Album-only association repair must invalidate an already cached view.
        db.call(|c| {
            c.execute(
                "UPDATE messages SET album='another-parent' WHERE wire_id='grid-37'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
        let page = db
            .view(chat, 2, String::new(), false, false)
            .await
            .unwrap()
            .conversation
            .unwrap();
        assert_eq!(
            page.messages[1].content.album.as_ref().unwrap().key,
            crate::photo_albums::Key::Explicit("another-parent".into())
        );
        assert!(
            crate::photo_albums::Layout::new(&page.messages, true)
                .grids
                .is_empty()
        );
    }
}
