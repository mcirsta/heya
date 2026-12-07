//! Why a collection could not be read, from the only place the SDK says so: its
//! log. Those lines also carry key-derived hashes, and others nearby identifiers,
//! so nothing is passed on. Known lines are written anew from collection names,
//! counts and fixed words; every other line is dropped.
use log::{Level, LevelFilter, Log, Metadata, Record};
use whatsapp_rust::WAPatchName;

struct Diagnostics;
static DIAGNOSTICS: Diagnostics = Diagnostics;

/// Installs the filter once per process. The details of a failed snapshot are
/// computed only while a logger accepts them.
pub fn install() {
    if log::set_logger(&DIAGNOSTICS).is_ok() {
        log::set_max_level(LevelFilter::Debug);
    }
}

impl Log for Diagnostics {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        match metadata.target() {
            "AppState" => metadata.level() <= Level::Debug,
            "Client/AppState" | "whatsapp_rust::pdo" => metadata.level() <= Level::Info,
            _ => false,
        }
    }
    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata())
            && let Some(line) = describe(&record.args().to_string())
        {
            #[cfg(test)]
            tests::SEEN.lock().unwrap().push(line.clone());
            eprintln!("Heya: {line}");
        }
    }
    fn flush(&self) {}
}

fn describe(message: &str) -> Option<String> {
    let has = |text| message.contains(text);
    let count = |before, after| number(message, before, after);
    let text = if has(" MAC mismatch: computed=") {
        let probe = if has("key probe says the snapshot's key decodes its own record") {
            "its key decodes a record"
        } else if has("key probe says the snapshot's key failed on its own record") {
            "its key does not decode a record"
        } else if has("key probe says inconclusive") {
            "no record uses its key"
        } else {
            "its key was not checked"
        };
        format!(
            "server snapshot rejected: {} of {} records counted, {} without an index, {probe}",
            count("the fold folded ", " of ")?,
            count(" of ", " records (")?,
            count(" records (", " carrying no index)")?
        )
    } else if has("Asking the primary device to send back ") {
        "asking the phone for its copy".into()
    } else if has("the account has peer snapshot recovery turned off") {
        "this account does not allow asking the phone for its copy".into()
    } else if has("Could not ask the primary to rebuild ") {
        "the phone could not be asked for its copy".into()
    } else if has("Recovered the ") && has(" collection from the primary device: ") {
        format!(
            "the phone's copy was applied: {} records",
            count("primary device: ", " record(s)")?
        )
    } else if has("Snapshot recovery for ") && has(" allowed; refusing it") {
        format!(
            "the phone's copy was refused: {} records, {} allowed",
            count(" carries ", " records, over the ")?,
            count(" records, over the ", " allowed")?
        )
    } else if has("Failed to apply the snapshot recovery for ") {
        // Fixed SDK error texts only; anything else stays unnamed.
        let cause = [
            "mismatching content MAC",
            "mismatching index MAC",
            "mismatching LTHash",
            "snapshot MAC mismatch",
            "snapshot MAC missing",
            "decryption failed",
            "failed to decode protobuf",
        ]
        .into_iter()
        .find(|cause| has(cause))
        .unwrap_or("unnamed error");
        format!("the phone's copy could not be applied ({cause})")
    } else if has(" recovery needs are still missing") {
        "the phone's copy needs keys that did not arrive".into()
    } else if has("Discarding the primary's ") && has("this side already holds ") {
        "the phone's copy was older than the stored one".into()
    } else if has("Discarding the primary's ") {
        "the connection changed before the phone's copy was applied".into()
    } else if has("Snapshot recovery response for ") && has(" carries no collection") {
        "the phone answered without a copy".into()
    } else if has("Snapshot recovery response for ") {
        "the phone's copy could not be decoded".into()
    } else {
        return None;
    };
    Some(format!("app-state {}: {text}", collection(message)))
}

/// The digits between two fixed words, or nothing when anything else is there.
fn number(message: &str, before: &str, after: &str) -> Option<u64> {
    message.split(before).skip(1).find_map(|rest| {
        let digits = rest.split(after).next()?;
        digits.bytes().all(|b| b.is_ascii_digit()).then_some(())?;
        digits.parse().ok()
    })
}

/// The SDK prints either the wire name or the variant name.
fn collection(message: &str) -> &'static str {
    let words = || message.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    [
        WAPatchName::CriticalBlock,
        WAPatchName::CriticalUnblockLow,
        WAPatchName::RegularLow,
        WAPatchName::RegularHigh,
        WAPatchName::Regular,
    ]
    .into_iter()
    .find(|name| {
        let variant = format!("{name:?}");
        words().any(|word| word == name.as_str() || word == variant)
    })
    .map_or("collection", |name| name.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use whatsapp_rust::{
        prelude::wa,
        wacore::appstate::{
            AppStateError, encode_record, expand_app_state_keys, hash::HashState, process_snapshot,
        },
        waproto::protobuf::MessageField,
    };

    pub static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn rejected(name: &str, snapshot_key: &[u8; 32]) {
        let id = b"synthetic-key";
        let (mutation, _) = encode_record(
            wa::syncd_mutation::SyncdOperation::SET,
            br#"["contact","15550000001@s.whatsapp.net"]"#,
            &wa::SyncActionValue::default(),
            &expand_app_state_keys(&[7; 32]),
            id,
            &[3; 16],
            1,
        );
        let mut snapshot = wa::SyncdSnapshot::default();
        let mut version = wa::SyncdVersion::default();
        version.version = Some(9);
        snapshot.version = MessageField::some(version);
        snapshot.records = vec![mutation.record.as_option().unwrap().clone()];
        snapshot.mac = Some(vec![0xAB; 32]);
        let mut key = wa::KeyId::default();
        key.id = Some(id.to_vec());
        snapshot.key_id = MessageField::some(key);
        let keys = Arc::new(expand_app_state_keys(snapshot_key));
        let result = process_snapshot(
            &snapshot,
            &mut HashState::default(),
            |_| Ok(keys.clone()),
            true,
            name,
        );
        assert!(matches!(result, Err(AppStateError::SnapshotMACMismatch)));
    }

    #[test]
    fn a_rejected_snapshot_says_whether_its_key_works_and_nothing_private() {
        install();
        rejected("regular_low", &[7; 32]);
        rejected("regular_high", &[8; 32]);
        let seen = SEEN.lock().unwrap();
        for expected in [
            "app-state regular_low: server snapshot rejected: 1 of 1 records counted, 0 without an index, its key decodes a record",
            "app-state regular_high: server snapshot rejected: 1 of 1 records counted, 0 without an index, its key does not decode a record",
        ] {
            assert!(seen.iter().any(|line| line == expected), "{seen:?}");
        }
        assert!(!seen.iter().any(|line| line.contains("abab")));
    }

    #[test]
    fn recovery_lines_are_rewritten_and_other_lines_dropped() {
        for (line, expected) in [
            (
                "Snapshot recovery for regular_low carries 2310 records, over the 2000 allowed; refusing it",
                "app-state regular_low: the phone's copy was refused: 2310 records, 2000 allowed",
            ),
            (
                "Recovered the critical_unblock_low collection from the primary device: 412 record(s)",
                "app-state critical_unblock_low: the phone's copy was applied: 412 records",
            ),
            (
                "Failed to apply the snapshot recovery for regular: private 15550000001",
                "app-state regular: the phone's copy could not be applied (unnamed error)",
            ),
            (
                "Could not ask the primary to rebuild RegularHigh: private 15550000001",
                "app-state regular_high: the phone could not be asked for its copy",
            ),
        ] {
            assert_eq!(describe(line).as_deref(), Some(expected));
        }
        for line in [
            "Asking 15550000001@s.whatsapp.net to send back the regular collection after a snapshot we could not validate",
            "Snapshot regular v9: 4 records, ltHash ends with ...abab",
            "Recovered the regular collection from the primary device: private record(s)",
        ] {
            assert_eq!(describe(line), None);
        }
    }
}
