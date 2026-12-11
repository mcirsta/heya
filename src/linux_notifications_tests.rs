//! The real task against a synthetic notification service on a disposable
//! private bus. Never the owner's desktop.
use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    time::timeout,
};
use zbus::{object_server::SignalEmitter, zvariant::OwnedValue};

const WAIT: Duration = Duration::from_secs(5);

/// A click Heya reported: its chat, and the activation token.
type Click = (Option<ChatId>, Option<String>);

/// What one Notify call asked for.
#[derive(Debug, PartialEq, Eq)]
struct Shown {
    replaces: u32,
    title: String,
    body: String,
    urgency: u8,
    quiet: bool,
    actions: Vec<String>,
}

struct Service {
    markup: bool,
    next: u32,
    calls: mpsc::UnboundedSender<Shown>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Service {
    fn get_capabilities(&self) -> Vec<String> {
        let mut names = vec!["body".to_owned(), "actions".to_owned()];
        if self.markup {
            names.push("body-markup".into());
        }
        names
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &mut self,
        _application: &str,
        replaces: u32,
        _icon: &str,
        title: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _timeout: i32,
    ) -> u32 {
        let urgency = hints
            .get("urgency")
            .and_then(|value| value.downcast_ref::<u8>().ok())
            .unwrap_or(9);
        let quiet = hints
            .get("suppress-sound")
            .and_then(|value| value.downcast_ref::<bool>().ok())
            .unwrap_or(false);
        let id = if replaces == 0 {
            self.next += 1;
            self.next
        } else {
            replaces
        };
        self.calls
            .send(Shown {
                replaces,
                title,
                body,
                urgency,
                quiet,
                actions,
            })
            .unwrap();
        id
    }

    #[zbus(signal)]
    async fn action_invoked(emitter: &SignalEmitter<'_>, id: u32, key: &str) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn activation_token(
        emitter: &SignalEmitter<'_>,
        id: u32,
        token: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn notification_closed(
        emitter: &SignalEmitter<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;
}

struct Bus {
    address: String,
    _daemon: tokio::process::Child,
    _directory: tempfile::TempDir,
}

impl Bus {
    async fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let mut daemon = tokio::process::Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .arg(format!(
                "--address=unix:path={}",
                directory.path().join("bus").display()
            ))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut address = String::new();
        BufReader::new(daemon.stdout.take().unwrap())
            .read_line(&mut address)
            .await
            .unwrap();
        Self {
            address: address.trim().to_owned(),
            _daemon: daemon,
            _directory: directory,
        }
    }

    async fn service(&self, markup: bool) -> (Connection, mpsc::UnboundedReceiver<Shown>) {
        let (calls, shown) = mpsc::unbounded_channel();
        let connection = Builder::address(self.address.as_str())
            .unwrap()
            .serve_at(
                PATH,
                Service {
                    markup,
                    next: 0,
                    calls,
                },
            )
            .unwrap()
            .name(SERVICE)
            .unwrap()
            .build()
            .await
            .unwrap();
        (connection, shown)
    }

    /// Heya's task: what it sends toasts to, and the clicks it reports.
    fn heya(&self) -> (mpsc::Sender<Toast>, mpsc::UnboundedReceiver<Click>) {
        let (toasts, received) = mpsc::channel(QUEUE);
        let (clicks, reported) = mpsc::unbounded_channel();
        let address = self.address.clone();
        tokio::spawn(async move {
            let connect = || Builder::address(address.as_str());
            let clicked = move |chat, token| drop(clicks.send((chat, token)));
            serve(received, connect, clicked).await;
        });
        (toasts, reported)
    }
}

fn toast(chat: Option<ChatId>, body: &str, popup: bool) -> Toast {
    Toast {
        chat,
        title: "Synthetic chat".into(),
        body: body.into(),
        popup,
    }
}

async fn next<T>(receiver: &mut mpsc::UnboundedReceiver<T>) -> T {
    timeout(WAIT, receiver.recv()).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_burst_updates_one_notification_and_a_click_opens_its_chat() {
    let bus = Bus::start().await;
    let (service, mut shown) = bus.service(true).await;
    let (toasts, mut clicks) = bus.heya();

    toasts.try_send(toast(Some(7), "📷 Photo", true)).unwrap();
    let first = next(&mut shown).await;
    assert_eq!(
        first,
        Shown {
            replaces: 0,
            title: "Synthetic chat".into(),
            body: "📷 Photo".into(),
            urgency: 1,
            quiet: false,
            actions: vec!["default".into(), "Open".into()],
        }
    );
    // The rest of the burst replaces it with low urgency and no sound.
    toasts
        .try_send(toast(
            Some(7),
            "📷 Photo · 2 unread <messages> & more",
            false,
        ))
        .unwrap();
    let update = next(&mut shown).await;
    assert_eq!(
        (update.replaces, update.urgency, update.quiet),
        (1, 0, true)
    );
    assert_eq!(
        update.body,
        "📷 Photo · 2 unread &lt;messages&gt; &amp; more"
    );
    // Another chat and the summary have notifications of their own.
    toasts.try_send(toast(Some(8), "hi", true)).unwrap();
    assert_eq!(next(&mut shown).await.replaces, 0);
    toasts
        .try_send(toast(None, "New messages in 5 chats", true))
        .unwrap();
    assert_eq!(next(&mut shown).await.replaces, 0);

    // A click: the token arrives first, then the action.
    let signals = SignalEmitter::new(&service, PATH).unwrap();
    Service::activation_token(&signals, 1, "synthetic-token")
        .await
        .unwrap();
    Service::action_invoked(&signals, 1, "default")
        .await
        .unwrap();
    assert_eq!(
        next(&mut clicks).await,
        (Some(7), Some("synthetic-token".into()))
    );
    // The summary opens Heya without a chat; another app's notification
    // and other actions are ignored.
    Service::action_invoked(&signals, 99, "default")
        .await
        .unwrap();
    Service::action_invoked(&signals, 2, "reply").await.unwrap();
    Service::action_invoked(&signals, 3, "default")
        .await
        .unwrap();
    assert_eq!(next(&mut clicks).await, (None, None));

    // Once dismissed, a quiet update starts a new notification.
    Service::notification_closed(&signals, 1, 2).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    toasts.try_send(toast(Some(7), "later", false)).unwrap();
    let again = next(&mut shown).await;
    assert_eq!((again.replaces, again.urgency), (0, 0));
}

#[tokio::test]
async fn plain_text_services_get_the_text_unchanged() {
    let bus = Bus::start().await;
    let (_service, mut shown) = bus.service(false).await;
    let (toasts, _clicks) = bus.heya();
    toasts
        .try_send(toast(Some(1), "a <b> & c\0d", true))
        .unwrap();
    assert_eq!(next(&mut shown).await.body, "a <b> & c d");
}

#[tokio::test]
async fn a_missing_service_is_tried_again_at_the_next_toast() {
    let bus = Bus::start().await;
    let (toasts, _clicks) = bus.heya();
    toasts.try_send(toast(Some(1), "lost", true)).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_service, mut shown) = bus.service(true).await;
    toasts.try_send(toast(Some(1), "shown", true)).unwrap();
    assert_eq!(next(&mut shown).await.body, "shown");
}

#[test]
fn markup_is_escaped() {
    assert_eq!(escape("<i>&</i>\0"), "&lt;i&gt;&amp;&lt;/i&gt; ");
    assert_eq!(plain("a\0b"), "a b");
}
