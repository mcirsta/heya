use super::*;
use std::{collections::VecDeque, sync::Mutex};
use whatsapp_rust::IqError;

/// Scripted server answers plus the SDK's stored copy of each collection.
#[derive(Default)]
struct Fake {
    answers: Mutex<VecDeque<Outcome>>,
    stored: Mutex<Vec<WAPatchName>>,
    asked: Mutex<Vec<(WAPatchName, AppStateResyncMode)>>,
}
impl Fake {
    fn answer(&self, outcome: Outcome) {
        self.answers.lock().unwrap().push_back(outcome);
    }
    fn store(&self, name: WAPatchName) {
        self.stored.lock().unwrap().push(name);
    }
}
impl Remote for Fake {
    async fn request(&self, name: WAPatchName, mode: AppStateResyncMode) -> Outcome {
        self.asked.lock().unwrap().push((name, mode));
        let answer = self.answers.lock().unwrap().pop_front();
        let outcome = answer.unwrap_or_else(|| Ok(synced(name)));
        // As the SDK does: a rebuild discards the old copy before asking.
        if mode == AppStateResyncMode::Snapshot
            && !matches!(outcome, Err(AppStateError::NotConnected))
        {
            self.stored.lock().unwrap().retain(|n| *n != name);
        }
        if outcome.as_ref().is_ok_and(|r| r.synced.contains(&name)) {
            self.store(name);
        }
        outcome
    }
    async fn stored(&self, name: WAPatchName) -> Option<bool> {
        Some(self.stored.lock().unwrap().contains(&name))
    }
}
fn synced(name: WAPatchName) -> AppStateResyncReport {
    let mut report = AppStateResyncReport::default();
    report.synced = vec![name];
    report
}
fn invalid_data(error: Invalid) -> Outcome {
    Err(AppStateError::Internal(Box::new(error)))
}
async fn step(rebuild: &mut Rebuild, remote: &Fake) -> Option<(Request, Progress)> {
    let request = rebuild.due(remote).await?;
    let outcome = remote.request(request.name, request.mode).await;
    Some((request, rebuild.record(remote, request, &outcome).await))
}
fn only(name: WAPatchName) -> Rebuild {
    let mut rebuild = Rebuild::new();
    rebuild.0.retain(|part| part.name == name);
    rebuild
}

#[tokio::test(start_paused = true)]
async fn one_unreadable_collection_does_not_hold_back_the_others() {
    let remote = Fake::default();
    let mut rebuild = Rebuild::new();
    remote.answer(Ok(synced(WAPatchName::CriticalUnblockLow)));
    remote.answer(invalid_data(Invalid::SnapshotMACMismatch));
    let (_, contacts) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(contacts, Progress::Synced { replace: true });
    let (failed, progress) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(failed.name, WAPatchName::RegularLow);
    assert_eq!(
        progress,
        Progress::Waiting {
            phone: true,
            pause: PAUSES[1]
        }
    );
    for name in [WAPatchName::RegularHigh, WAPatchName::Regular] {
        let (request, progress) = step(&mut rebuild, &remote).await.unwrap();
        assert_eq!(request.name, name);
        assert_eq!(progress, Progress::Synced { replace: false });
    }
    assert!(step(&mut rebuild, &remote).await.is_none());
    assert!(!rebuild.complete());
}

#[tokio::test(start_paused = true)]
async fn a_copy_from_the_phone_ends_the_wait_and_is_never_discarded() {
    let remote = Fake::default();
    let name = WAPatchName::CriticalUnblockLow;
    let mut rebuild = only(name);
    remote.store(name);
    remote.answer(invalid_data(Invalid::SnapshotMACMismatch));
    step(&mut rebuild, &remote).await.unwrap();
    assert!(step(&mut rebuild, &remote).await.is_none(), "nothing yet");
    remote.store(name);
    let (request, progress) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(request.mode, AppStateResyncMode::Incremental);
    assert_eq!(
        progress,
        Progress::Synced { replace: false },
        "a piecemeal replay must not remove saved contacts"
    );
    assert!(rebuild.complete());
}

#[tokio::test(start_paused = true)]
async fn a_reply_that_beats_the_failed_request_is_kept() {
    let remote = Fake::default();
    let name = WAPatchName::RegularLow;
    let mut rebuild = only(name);
    let request = rebuild.due(&remote).await.unwrap();
    remote.store(name);
    let outcome = invalid_data(Invalid::SnapshotMACMismatch);
    rebuild.record(&remote, request, &outcome).await;
    let next = rebuild.due(&remote).await.expect("no pause is needed");
    assert_eq!(next.mode, AppStateResyncMode::Incremental);
}

#[tokio::test(start_paused = true)]
async fn an_absent_phone_is_asked_less_and_less_often() {
    let remote = Fake::default();
    let mut rebuild = only(WAPatchName::RegularLow);
    let mut pauses = Vec::new();
    for _ in 0..7 {
        remote.answer(invalid_data(Invalid::SnapshotMACMismatch));
        let (_, Progress::Waiting { pause, .. }) = step(&mut rebuild, &remote).await.unwrap()
        else {
            panic!("the collection cannot be complete");
        };
        tokio::time::advance(pause - Duration::from_secs(1)).await;
        assert!(rebuild.due(&remote).await.is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        pauses.push(pause.as_secs());
    }
    assert_eq!(pauses, [180, 300, 900, 1800, 3600, 3600, 3600]);
    let asked = remote.asked.lock().unwrap();
    assert_eq!(asked[0].1, AppStateResyncMode::Snapshot);
    assert!(
        asked[1..]
            .iter()
            .all(|(_, mode)| *mode == AppStateResyncMode::Incremental)
    );
}

#[tokio::test(start_paused = true)]
async fn a_failure_that_left_the_old_copy_still_replays_everything() {
    let remote = Fake::default();
    let name = WAPatchName::Regular;
    let mut rebuild = only(name);
    remote.store(name);
    for _ in 0..3 {
        remote.answer(Err(AppStateError::NotConnected));
        let (_, progress) = step(&mut rebuild, &remote).await.unwrap();
        assert_eq!(
            progress,
            Progress::Waiting {
                phone: false,
                pause: PAUSES[0]
            },
            "being offline does not lengthen the pause"
        );
        assert!(
            rebuild.due(&remote).await.is_none(),
            "the old copy is not news"
        );
        tokio::time::advance(PAUSES[0]).await;
    }
    let (request, _) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(request.mode, AppStateResyncMode::Snapshot);
    assert!(rebuild.complete());
}

#[tokio::test(start_paused = true)]
async fn changes_that_do_not_fit_the_stored_copy_start_over() {
    let remote = Fake::default();
    let name = WAPatchName::RegularLow;
    let mut rebuild = only(name);
    remote.answer(invalid_data(Invalid::SnapshotMACMismatch));
    step(&mut rebuild, &remote).await.unwrap();
    remote.store(name);
    remote.answer(invalid_data(Invalid::PatchSnapshotMACMismatch));
    let (request, progress) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(request.mode, AppStateResyncMode::Incremental);
    let Progress::Waiting {
        phone: false,
        pause,
    } = progress
    else {
        panic!("unexpected {progress:?}");
    };
    assert!(rebuild.due(&remote).await.is_none(), "no tight loop");
    tokio::time::advance(pause).await;
    assert_eq!(
        rebuild.due(&remote).await.unwrap().mode,
        AppStateResyncMode::Snapshot
    );
}

#[tokio::test(start_paused = true)]
async fn a_refused_collection_is_left_alone_and_a_timeout_is_retried() {
    let remote = Fake::default();
    let mut rebuild = Rebuild::new();
    let mut refused = AppStateResyncReport::default();
    refused.fatal = vec![WAPatchName::CriticalUnblockLow];
    remote.answer(Ok(refused));
    remote.answer(Err(AppStateError::Internal(Box::new(IqError::Timeout))));
    let (_, progress) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(progress, Progress::Refused);
    while step(&mut rebuild, &remote).await.is_some() {}
    tokio::time::advance(PAUSES[0]).await;
    let (request, _) = step(&mut rebuild, &remote).await.unwrap();
    assert_eq!(request.name, WAPatchName::RegularLow);
    tokio::time::advance(PAUSES[5]).await;
    assert!(rebuild.due(&remote).await.is_none());
    assert!(!rebuild.complete(), "the next start tries again");
}
