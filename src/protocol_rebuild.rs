//! Progress of one app-state rebuild. Each collection is requested on its own,
//! so one that cannot be read neither hides its name nor blocks the others.
//!
//! A `Snapshot` request discards the SDK's stored copy first. When the server's
//! snapshot does not validate, the SDK asks the phone for the collection and
//! stores the reply whenever it arrives, so repeating `Snapshot` would discard
//! that reply. Once a collection is known to be without a stored copy, any later
//! copy must have been replayed to Heya's handler, and `Incremental` is enough:
//! it still asks for a snapshot while nothing is stored.
use std::{future::Future, sync::Arc, time::Duration};
use tokio::time::Instant;
use whatsapp_rust::{
    AppStateError, AppStateResyncMode, AppStateResyncReport, Client, ErrorChainExt, WAPatchName,
    wacore::appstate::AppStateError as Invalid,
};

pub type Outcome = Result<AppStateResyncReport, AppStateError>;

/// Pauses between requests for one collection. The SDK repeats its question to
/// the phone only after two minutes, so a mismatch starts at the second pause.
const PAUSES: [Duration; 6] = [
    Duration::from_secs(30),
    Duration::from_secs(180),
    Duration::from_secs(300),
    Duration::from_secs(900),
    Duration::from_secs(1800),
    Duration::from_secs(3600),
];

pub trait Remote {
    fn request(
        &self,
        name: WAPatchName,
        mode: AppStateResyncMode,
    ) -> impl Future<Output = Outcome> + Send;
    /// Whether the SDK holds a usable copy; `None` when that cannot be read.
    fn stored(&self, name: WAPatchName) -> impl Future<Output = Option<bool>> + Send;
}

impl Remote for Arc<Client> {
    async fn request(&self, name: WAPatchName, mode: AppStateResyncMode) -> Outcome {
        self.resync_app_state([name], mode).await
    }
    async fn stored(&self, name: WAPatchName) -> Option<bool> {
        let version = self
            .persistence_manager()
            .backend()
            .get_version(name.as_str())
            .await
            .ok()?;
        Some(version.is_some_and(|state| state.has_baseline()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Needed,
    Done,
    Refused,
}

struct Part {
    name: WAPatchName,
    state: State,
    /// Nothing was stored at some point during this rebuild, so whatever is
    /// stored later has passed through Heya's event handler.
    replayed: bool,
    /// Nothing is stored yet: a copy from the phone ends the pause early.
    waiting: bool,
    failures: usize,
    next: Instant,
}

/// One request to make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request {
    index: usize,
    pub name: WAPatchName,
    pub mode: AppStateResyncMode,
}

#[derive(PartialEq, Eq, Debug)]
pub enum Progress {
    /// `replace`: the replayed contacts are the whole address book.
    Synced {
        replace: bool,
    },
    Refused,
    Waiting {
        phone: bool,
        pause: Duration,
    },
}

pub struct Rebuild(Vec<Part>);

impl Rebuild {
    pub fn new() -> Self {
        let next = Instant::now();
        Self(
            [
                WAPatchName::CriticalUnblockLow,
                WAPatchName::RegularLow,
                WAPatchName::RegularHigh,
                WAPatchName::Regular,
            ]
            .map(|name| Part {
                name,
                state: State::Needed,
                replayed: false,
                waiting: false,
                failures: 0,
                next,
            })
            .into(),
        )
    }

    pub fn complete(&self) -> bool {
        self.0.iter().all(|part| part.state == State::Done)
    }

    pub async fn due(&self, remote: &impl Remote) -> Option<Request> {
        for (index, part) in self.0.iter().enumerate() {
            if part.state != State::Needed {
                continue;
            }
            if Instant::now() >= part.next
                || part.waiting && remote.stored(part.name).await == Some(true)
            {
                return Some(Request {
                    index,
                    name: part.name,
                    mode: if part.replayed {
                        AppStateResyncMode::Incremental
                    } else {
                        AppStateResyncMode::Snapshot
                    },
                });
            }
        }
        None
    }

    pub async fn record(
        &mut self,
        remote: &impl Remote,
        request: Request,
        outcome: &Outcome,
    ) -> Progress {
        let part = &mut self.0[request.index];
        if let Ok(report) = outcome {
            if report.synced.contains(&part.name) && report.all_synced() {
                part.state = State::Done;
                return Progress::Synced {
                    // A copy from the phone can be saved in several steps, so
                    // only a replay within one request may remove contacts.
                    replace: part.name == WAPatchName::CriticalUnblockLow
                        && request.mode == AppStateResyncMode::Snapshot,
                };
            }
            if report.fatal.contains(&part.name) {
                part.state = State::Refused;
                return Progress::Refused;
            }
        }
        let invalid = invalid(outcome);
        // The snapshot was checked only after the old copy had been discarded.
        let mismatch = matches!(
            invalid,
            Some(Invalid::SnapshotMACMismatch | Invalid::SnapshotMACMissing)
        );
        let stored = remote.stored(part.name).await;
        part.waiting = mismatch || stored == Some(false);
        part.replayed |= part.waiting;
        // A stored copy that later changes do not fit must be fetched again.
        if stored == Some(true)
            && matches!(
                invalid,
                Some(
                    Invalid::PatchSnapshotMACMismatch
                        | Invalid::PatchMACMismatch
                        | Invalid::PatchVersionMismatch { .. }
                        | Invalid::MismatchingLTHash
                        | Invalid::MissingPreviousSetValueOperation
                )
            )
        {
            part.replayed = false;
        }
        // Being offline says nothing about the collection.
        if matches!(outcome, Err(AppStateError::NotConnected)) {
            part.next = Instant::now() + PAUSES[0];
            return Progress::Waiting {
                phone: false,
                pause: PAUSES[0],
            };
        }
        let step = part.failures.max(usize::from(mismatch));
        let pause = PAUSES[step.min(PAUSES.len() - 1)];
        part.failures = step + 1;
        part.next = Instant::now() + pause;
        Progress::Waiting {
            phone: mismatch,
            pause,
        }
    }
}

fn invalid(outcome: &Outcome) -> Option<&Invalid> {
    outcome
        .as_ref()
        .err()?
        .sources()
        .find_map(|cause| cause.downcast_ref::<Invalid>())
}

#[cfg(test)]
#[path = "protocol_rebuild_tests.rs"]
mod tests;
