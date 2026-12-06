//! Receipts from WhatsApp: reads on the owner's other devices and the delivery
//! state of sent messages. A backlog is saved many receipts at a time.
use super::*;

pub enum ReceiptUpdate {
    /// The owner read or played these incoming messages on another device.
    Own { jid: String, wires: Vec<String> },
    /// Another account's evidence for messages the owner sent. `recipient` is
    /// absent when the server only confirms acceptance.
    Sent {
        jid: String,
        wires: Vec<String>,
        recipient: Option<(String, &'static str, i64)>,
        status: &'static str,
    },
}

impl Archive {
    /// Saves every update or none, with one commit and one change notice.
    pub async fn save_receipts(
        &self,
        aliases: Vec<(String, String)>,
        updates: Vec<ReceiptUpdate>,
    ) -> Result<()> {
        if aliases.is_empty() && updates.is_empty() {
            return Ok(());
        }
        self.call(move |db| {
            let tx = db.transaction()?;
            for (lid, pn) in aliases {
                merge_alias(&tx, &lid, &pn)?;
            }
            // Reads settle once per chat: each settle looks up every
            // unresolved receipt of that chat.
            let mut read = std::collections::BTreeSet::new();
            for update in updates {
                match update {
                    ReceiptUpdate::Own { jid, wires } => {
                        let chat = reads::ensure(&tx, &jid)?;
                        for wire in wires.iter().filter(|wire| !wire.is_empty()) {
                            tx.execute(
                                "INSERT OR IGNORE INTO pending_reads(chat_id,wire_id) VALUES(?1,?2)",
                                params![chat, wire],
                            )?;
                        }
                        read.insert(chat);
                    }
                    ReceiptUpdate::Sent {
                        jid,
                        wires,
                        recipient,
                        status,
                    } => {
                        if let Some((recipient, kind, at)) = recipient {
                            controls::recipient_receipt(&tx, &jid, &wires, &recipient, kind, at)?;
                        }
                        for wire in &wires {
                            delivery_in(&tx, &jid, wire, status, None)?;
                        }
                    }
                }
            }
            for chat in read {
                reads::settle(&tx, chat)?;
                reads::recount(&tx, chat)?;
            }
            tx.commit()?;
            Ok(())
        })
        .await?;
        self.changed();
        Ok(())
    }
    #[cfg(test)]
    pub async fn read_receipts(&self, jid: String, wires: Vec<String>) -> Result<()> {
        self.save_receipts(Vec::new(), vec![ReceiptUpdate::Own { jid, wires }])
            .await
    }
}
