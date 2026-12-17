//! Waiting for the system's permission question, without opening a device.
use super::*;

#[tokio::test(start_paused = true)]
async fn a_slow_answer_is_awaited_and_a_refusal_names_its_device() {
    let (_tx, mut commands) = mpsc::channel(4);
    let (_stop, mut stopped) = watch::channel(false);
    let (_online, mut sources) = watch::channel(None);
    for (answer, expected) in [
        (Ok(()), Permission::Granted),
        (
            Err(Device::Microphone),
            Permission::Refused(Error::Audio(AudioError::Permission)),
        ),
        (
            Err(Device::Camera),
            Permission::Refused(Error::Video(call_video::Error::Permission)),
        ),
    ] {
        // Longer than every deadline of the device helpers.
        let request = async {
            tokio::time::sleep(Duration::from_secs(40)).await;
            answer
        };
        assert_eq!(
            permission(request, &mut commands, &mut stopped, &mut sources, None).await,
            expected
        );
    }
}

#[tokio::test(start_paused = true)]
async fn allowing_a_forgotten_question_saves_the_permission_without_dialling() {
    let (_tx, mut commands) = mpsc::channel(4);
    let (_stop, mut stopped) = watch::channel(false);
    let (_online, mut sources) = watch::channel(None);
    for (offer, expected) in [
        (None, Permission::Refused(Error::PermissionSaved)),
        // Answering is still wanted; signaling reports an offer that has ended.
        (Some("this"), Permission::Granted),
    ] {
        let request = async {
            tokio::time::sleep(Duration::from_secs(20 * 60)).await;
            Ok(())
        };
        assert_eq!(
            permission(request, &mut commands, &mut stopped, &mut sources, offer).await,
            expected
        );
    }
}

#[tokio::test]
async fn an_unanswered_question_never_holds_up_declining_closing_or_disconnecting() {
    let pending = std::future::pending::<Result<(), Device>>;
    let cancelled = |open, offline| Permission::Cancelled { open, offline };
    let (tx, mut commands) = mpsc::channel(4);
    let (stop, mut stopped) = watch::channel(false);
    let (online, mut sources) = watch::channel(None);

    // Another offer's button, and repeated starts, change nothing.
    tx.send(Command::Start(1)).await.unwrap();
    tx.send(Command::Decline("other".into())).await.unwrap();
    tx.send(Command::Decline("this".into())).await.unwrap();
    assert_eq!(
        permission(
            pending(),
            &mut commands,
            &mut stopped,
            &mut sources,
            Some("this")
        )
        .await,
        cancelled(true, false)
    );
    online.send_replace(None);
    assert_eq!(
        permission(pending(), &mut commands, &mut stopped, &mut sources, None).await,
        cancelled(true, true)
    );
    stop.send_replace(true);
    assert_eq!(
        permission(pending(), &mut commands, &mut stopped, &mut sources, None).await,
        cancelled(true, false)
    );
    drop(tx);
    assert_eq!(
        permission(pending(), &mut commands, &mut stopped, &mut sources, None).await,
        cancelled(false, true)
    );
}
