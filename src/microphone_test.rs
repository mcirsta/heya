//! Settings' microphone test: the call audio helper with nothing played, so the
//! level shown is what a call would send. Only levels leave this module, never
//! samples. No helper or device exists while the test is idle.
use crate::{
    audio_devices::Settings,
    call_audio,
    voice_recorder::{Error, Input},
};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// A test holds the microphone for at most this long.
const LIMIT: Duration = Duration::from_secs(60);
/// Opening includes device discovery; calls use the same deadline.
const OPENING: Duration = Duration::from_secs(8);
/// Exact silence this long means the device delivers no sound at all.
pub const SILENCE: Duration = Duration::from_millis(1500);

pub enum Command {
    Start { settings: Settings, input: Input },
    Stop,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// macOS may be asking the user; there is no deadline.
    Asking,
    Opening,
    Listening,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Stopped,
    TimedOut,
    Refused,
    Failed(Error),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    /// Peak of the latest frame on a 60 dB scale, 0 to 100.
    pub level: u8,
    /// Some sample was not exactly zero since listening started.
    pub heard: bool,
    pub listened: Duration,
    /// Why the previous test ended, until another starts.
    pub ended: Option<End>,
}
impl Snapshot {
    /// Listening long enough to know that the device sends only zeros.
    pub fn silent(&self) -> bool {
        !self.heard && self.listened >= SILENCE
    }
}

pub fn level(pcm: &[i16]) -> u8 {
    let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    if peak == 0 {
        return 0;
    }
    let decibels = 20. * (f32::from(peak) / 32768.).log10();
    ((decibels + 60.) / 60. * 100.).clamp(0., 100.).round() as u8
}

/// Ends when the command sender is dropped; a running test is stopped and its
/// helper reaped first.
pub async fn run(mut commands: mpsc::Receiver<Command>, updates: watch::Sender<Snapshot>) {
    while let Some(command) = commands.recv().await {
        let Command::Start { settings, input } = command else {
            continue;
        };
        let (end, last) = session(settings, input, &mut commands, &updates).await;
        updates.send_replace(Snapshot {
            phase: Phase::Idle,
            level: 0,
            ended: end,
            ..last
        });
        if end.is_none() {
            return;
        }
    }
}

/// Resolves with `Some(Stopped)` on Stop and `None` once the sender is gone.
/// A repeated Start while testing is ignored.
async fn stop_requested(commands: &mut mpsc::Receiver<Command>) -> Option<End> {
    loop {
        match commands.recv().await {
            Some(Command::Stop) => return Some(End::Stopped),
            Some(Command::Start { .. }) => {}
            None => return None,
        }
    }
}

async fn session(
    settings: Settings,
    input: Input,
    commands: &mut mpsc::Receiver<Command>,
    updates: &watch::Sender<Snapshot>,
) -> (Option<End>, Snapshot) {
    let mut snapshot = Snapshot {
        phase: Phase::Asking,
        ..Snapshot::default()
    };
    updates.send_replace(snapshot.clone());
    let permitted = tokio::select! {
        result = crate::media_permission::request(input, false) => result,
        end = stop_requested(commands) => return (end, snapshot),
    };
    if permitted.is_err() {
        return (Some(End::Refused), snapshot);
    }
    snapshot.phase = Phase::Opening;
    updates.send_replace(snapshot.clone());
    let (mut worker, ports) = match call_audio::Worker::start(settings, input) {
        Ok(started) => started,
        Err(error) => return (Some(End::Failed(error)), snapshot),
    };
    // Nothing is played, but the helper ends when its speaker port closes.
    let call_audio::Ports {
        microphone,
        speaker: _speaker,
    } = ports;
    let ready = worker.ready();
    let opened = tokio::select! {
        result = tokio::time::timeout(OPENING, ready) => {
            result.unwrap_or(Err(Error::Unresponsive))
        }
        end = stop_requested(commands) => {
            worker.stop().await;
            return (end, snapshot);
        }
    };
    if let Err(error) = opened {
        worker.stop().await;
        return (Some(End::Failed(error)), snapshot);
    }
    snapshot.phase = Phase::Listening;
    updates.send_replace(snapshot.clone());
    let started = Instant::now();
    let limit = tokio::time::sleep(LIMIT);
    tokio::pin!(limit);
    let end = loop {
        tokio::select! {
            frame = microphone.recv() => {
                let Ok(pcm) = frame else {
                    break Some(End::Failed(worker.finished().await.err().unwrap_or(Error::Device)));
                };
                snapshot.level = level(&pcm);
                snapshot.heard |= snapshot.level > 0;
                snapshot.listened = started.elapsed();
                updates.send_replace(snapshot.clone());
            }
            result = worker.finished() => {
                break Some(End::Failed(result.err().unwrap_or(Error::Device)));
            }
            end = stop_requested(commands) => break end,
            _ = &mut limit => break Some(End::TimedOut),
        }
    };
    worker.stop().await;
    (end, snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(
        input: Input,
    ) -> (
        mpsc::Sender<Command>,
        watch::Receiver<Snapshot>,
        tokio::task::JoinHandle<()>,
    ) {
        let (commands, receiver) = mpsc::channel(4);
        let (updates, snapshots) = watch::channel(Snapshot::default());
        let task = tokio::spawn(run(receiver, updates));
        commands
            .try_send(Command::Start {
                settings: Settings::default(),
                input,
            })
            .unwrap();
        (commands, snapshots, task)
    }
    async fn until(
        snapshots: &mut watch::Receiver<Snapshot>,
        done: impl Fn(&Snapshot) -> bool,
    ) -> Snapshot {
        // Longer than the opening deadline, so a stalled device fails first.
        tokio::time::timeout(Duration::from_secs(12), snapshots.wait_for(|s| done(s)))
            .await
            .expect("the test reaches the expected state")
            .unwrap()
            .clone()
    }

    #[test]
    fn level_spans_sixty_decibels_and_zero_is_silence() {
        assert_eq!(level(&[0; 960]), 0);
        assert_eq!(level(&[]), 0);
        assert_eq!(level(&[1]), 0, "below -60 dBFS");
        assert_eq!(level(&[i16::MIN]), 100);
        assert_eq!(level(&[i16::MAX, 0]), 100);
        assert_eq!(level(&[-3277]), 67, "-20 dBFS");
        assert_eq!(level(&[33]), 0);
        assert!(level(&[40]) > 0);
    }

    /// The synthetic device sends exact zeros, as the broken macOS conversion did.
    #[tokio::test]
    async fn exact_silence_is_reported_and_stop_reaps_the_helper() {
        let (commands, mut snapshots, task) = start(Input::Synthetic);
        let silent = until(&mut snapshots, Snapshot::silent).await;
        assert_eq!(silent.phase, Phase::Listening);
        assert_eq!(silent.level, 0);
        commands.send(Command::Stop).await.unwrap();
        let ended = until(&mut snapshots, |s| s.phase == Phase::Idle).await;
        assert_eq!(ended.ended, Some(End::Stopped));
        assert!(ended.silent(), "the result stays visible after stopping");
        drop(commands);
        tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_missing_microphone_ends_the_test_with_its_error() {
        let (_commands, mut snapshots, _task) = start(Input::Unavailable);
        let ended = until(&mut snapshots, |s| s.ended.is_some()).await;
        assert_eq!(ended.phase, Phase::Idle);
        assert_eq!(ended.ended, Some(End::Failed(Error::NoInput)));
    }

    #[tokio::test]
    async fn repeated_start_is_ignored_and_closing_stops_the_test() {
        let (commands, mut snapshots, task) = start(Input::Synthetic);
        until(&mut snapshots, |s| s.phase == Phase::Listening).await;
        commands
            .send(Command::Start {
                settings: Settings::default(),
                input: Input::Synthetic,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(snapshots.borrow().phase, Phase::Listening);
        drop(commands);
        tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .expect("closing Heya ends a running test")
            .unwrap();
        assert_eq!(snapshots.borrow().phase, Phase::Idle);
        assert_eq!(snapshots.borrow().ended, None);
    }

    /// A stalled device is the helper's deadline, not the test's.
    #[tokio::test]
    async fn a_stalled_device_fails_instead_of_listening_forever() {
        let (_commands, mut snapshots, _task) = start(Input::Stalled);
        let ended = until(&mut snapshots, |s| s.ended.is_some()).await;
        assert!(matches!(ended.ended, Some(End::Failed(_))));
    }
}
