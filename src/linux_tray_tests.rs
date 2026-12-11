//! The real item and menu on a disposable private bus, with a synthetic tray.
//! Never the owner's desktop.
use super::*;
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::mpsc,
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);
/// Stands in for NO_TRAY_LIMIT.
const LIMIT: Duration = Duration::from_millis(600);

struct Bus {
    address: String,
    daemon: tokio::process::Child,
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
            daemon,
            _directory: directory,
        }
    }

    async fn connect(&self) -> Connection {
        Builder::address(self.address.as_str())
            .unwrap()
            .build()
            .await
            .unwrap()
    }

    /// A watcher with a panel, or without one if `hosted` is false.
    async fn watcher(&self, hosted: bool) -> (Connection, mpsc::UnboundedReceiver<String>) {
        let (registered, items) = mpsc::unbounded_channel();
        let connection = Builder::address(self.address.as_str())
            .unwrap()
            .serve_at(
                WATCHER_PATH,
                Watcher {
                    hosted,
                    busy: 0.into(),
                    registered,
                },
            )
            .unwrap()
            .name(WATCHER)
            .unwrap()
            .build()
            .await
            .unwrap();
        (connection, items)
    }

    /// Heya's task, with the icon wanted.
    fn heya(&self) -> Heya {
        let shared = Shared::new();
        shared.update(|state| {
            state.wanted = true;
            state.notifications = true;
        });
        let (requests, received) = mpsc::unbounded_channel();
        let address = self.address.clone();
        let task = tokio::spawn({
            let shared = shared.clone();
            async move {
                let send = move |request| drop(requests.send(request));
                let connect = || Builder::address(address.as_str());
                serve(&shared, connect, LIMIT, send).await;
            }
        });
        Heya {
            shown: shared.shown.subscribe(),
            shared,
            requests: received,
            task,
        }
    }
}

struct Heya {
    shared: Shared,
    shown: watch::Receiver<bool>,
    requests: mpsc::UnboundedReceiver<Request>,
    task: tokio::task::JoinHandle<()>,
}

impl Heya {
    async fn until_shown(&mut self, shown: bool) {
        timeout(WAIT, self.shown.wait_for(|now| *now == shown))
            .await
            .unwrap_or_else(|_| panic!("the icon should be shown: {shown}"))
            .unwrap();
    }

    async fn request(&mut self) -> Request {
        timeout(WAIT, self.requests.recv()).await.unwrap().unwrap()
    }

    async fn quiet(&mut self, duration: Duration) {
        let request = timeout(duration, self.requests.recv()).await;
        assert!(request.is_err(), "{request:?}");
    }
}

struct Watcher {
    hosted: bool,
    /// Too busy to answer this many questions in time.
    busy: std::sync::atomic::AtomicU32,
    registered: mpsc::UnboundedSender<String>,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        self.registered.send(service).unwrap();
    }
    #[zbus(property)]
    async fn is_status_notifier_host_registered(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.busy.load(Relaxed) > 0 {
            self.busy.fetch_sub(1, Relaxed);
            tokio::time::sleep(IO_TIMEOUT * 2).await;
        }
        self.hosted
    }
    #[zbus(signal)]
    async fn status_notifier_host_registered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_host_unregistered(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

/// A panel appears at, or leaves, a watcher that keeps count.
async fn set_hosted(watcher: &Connection, hosted: bool) {
    let server = watcher.object_server();
    let watcher = server.interface::<_, Watcher>(WATCHER_PATH).await.unwrap();
    watcher.get_mut().await.hosted = hosted;
    if hosted {
        watcher.status_notifier_host_registered().await.unwrap();
    } else {
        watcher.status_notifier_host_unregistered().await.unwrap();
    }
}

async fn registration(items: &mut mpsc::UnboundedReceiver<String>) -> String {
    timeout(WAIT, items.recv()).await.unwrap().unwrap()
}

async fn proxy(panel: &Connection, item: &str, path: &'static str) -> zbus::Proxy<'static> {
    let interface = if path == ITEM_PATH {
        "org.kde.StatusNotifierItem"
    } else {
        "com.canonical.dbusmenu"
    };
    zbus::proxy::Builder::<zbus::Proxy<'_>>::new(panel)
        .destination(item.to_owned())
        .unwrap()
        .path(path)
        .unwrap()
        .interface(interface)
        .unwrap()
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap()
}

#[tokio::test]
async fn the_icon_shows_its_state_and_reports_clicks() {
    let bus = Bus::start().await;
    let (panel, mut items) = bus.watcher(true).await;
    let mut heya = bus.heya();
    let name = registration(&mut items).await;
    heya.until_shown(true).await;
    let item = proxy(&panel, &name, ITEM_PATH).await;
    let tooltip = async || {
        let (icon, pixmaps, title, text): (String, Vec<Pixmap>, String, String) =
            item.get_property("ToolTip").await.unwrap();
        assert!(icon.is_empty() && pixmaps.is_empty());
        (title, text)
    };
    assert_eq!(tooltip().await, ("Heya".into(), "Connecting…".into()));
    assert_eq!(
        item.get_property::<String>("Status").await.unwrap(),
        "Active"
    );
    assert!(!item.get_property::<bool>("ItemIsMenu").await.unwrap());
    let icons = async || {
        item.get_property::<Vec<Pixmap>>("IconPixmap")
            .await
            .unwrap()
    };
    let connecting = icons().await;
    assert_eq!(connecting.len(), SIDES.len());
    for ((width, height, pixels), side) in connecting.iter().zip(SIDES) {
        assert_eq!((*width, *height), (side as i32, side as i32));
        assert_eq!(pixels.len(), (side * side * 4) as usize);
    }

    // A burst of changes settles on the last one.
    let mut changes = item.receive_signal("NewIcon").await.unwrap();
    for unread in 1..=100 {
        heya.shared.update(|state| state.look.unread = unread);
    }
    heya.shared
        .update(|state| state.look.connection = Link::Connected);
    timeout(WAIT, async {
        while tooltip().await.1 != "100 unread chats" {
            changes.next().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_ne!(icons().await, connecting);

    // A token belongs to the click that follows it, and to no other.
    let _: () = item
        .call("ProvideXdgActivationToken", &("synthetic-token",))
        .await
        .unwrap();
    let _: () = item.call("Activate", &(10i32, 20i32)).await.unwrap();
    assert_eq!(
        heya.request().await,
        Request::Command(Command::Open, Some("synthetic-token".into()))
    );
    let _: () = item.call("Activate", &(10i32, 20i32)).await.unwrap();
    assert_eq!(heya.request().await, Request::Command(Command::Open, None));

    // Quitting removes the icon and ends the task.
    heya.shared.update(|state| state.quit = true);
    timeout(WAIT, heya.task).await.unwrap().unwrap();
    let bus = DBusProxy::new(&panel).await.unwrap();
    let name = BusName::try_from(name).unwrap();
    assert!(!bus.name_has_owner(name).await.unwrap());
}

#[tokio::test]
async fn pixels_are_big_endian_argb() {
    // Fully transparent corners, and an opaque teal count below and right.
    let (_, _, pixels) = pixmap(
        Look {
            unread: 1,
            connection: Link::Connected,
        },
        64,
    )
    .unwrap();
    assert_eq!(pixels[0], 0);
    let teal = [0xff, 0x00, 0x80, 0x69];
    assert!(pixels.as_chunks::<4>().0.contains(&teal));
}

#[tokio::test]
async fn the_menu_opens_and_quits() {
    let bus = Bus::start().await;
    let (panel, mut items) = bus.watcher(true).await;
    let mut heya = bus.heya();
    let name = registration(&mut items).await;
    let item = proxy(&panel, &name, ITEM_PATH).await;
    let path: zbus::zvariant::OwnedObjectPath = item.get_property("Menu").await.unwrap();
    assert_eq!(path.as_str(), MENU_PATH);
    let menu = proxy(&panel, &name, MENU_PATH).await;
    assert!(
        menu.call::<_, _, bool>("AboutToShow", &(0i32,))
            .await
            .unwrap()
    );
    let no_names = Vec::<String>::new();
    let (_, (root, _, children)): (u32, Layout) = menu
        .call("GetLayout", &(0i32, -1i32, &no_names))
        .await
        .unwrap();
    assert_eq!(root, 0);
    let labels: Vec<(i32, Option<String>)> = children
        .into_iter()
        .map(|child| {
            let (id, mut properties, _): Layout = zbus::zvariant::Structure::try_from(child)
                .unwrap()
                .try_into()
                .unwrap();
            let label = properties.remove("label");
            (id, label.map(|label| label.try_into().unwrap()))
        })
        .collect();
    let quit = Command::Quit as i32;
    assert_eq!(
        labels,
        [
            (1, Some("Open Heya".into())),
            (101, None),
            (102, Some("Pause notifications".into())),
            (103, None),
            (quit, Some("Quit Heya".into()))
        ]
    );
    let shallow: (u32, Layout) = menu
        .call("GetLayout", &(0i32, 0i32, &no_names))
        .await
        .unwrap();
    assert!(shallow.1.2.is_empty());
    let all: Vec<(i32, Properties)> = menu
        .call("GetGroupProperties", &(vec![quit, 9999], &no_names))
        .await
        .unwrap();
    assert_eq!(all.len(), 1);
    let unknown = menu
        .call_method("GetLayout", &(9999i32, -1i32, &no_names))
        .await;
    assert!(unknown.is_err());

    let event = async |id: i32, event: &str| {
        let _: () = menu
            .call("Event", &(id, event, Value::from(0i32), 0u32))
            .await
            .unwrap();
    };
    event(quit, "hovered").await;
    event(101, "clicked").await;
    event(-5, "clicked").await;
    event(1, "clicked").await;
    event(quit, "clicked").await;
    assert_eq!(heya.request().await, Request::Command(Command::Open, None));
    assert_eq!(heya.request().await, Request::Command(Command::Quit, None));
}

#[test]
fn menus_describe_notes_and_submenus() {
    let root = Node::root(vec![
        Entry::Submenu("Pause", vec![(Command::PauseHour, "For_1 hour")]),
        Entry::Note("Off".into()),
    ]);
    let (_, _, children) = root.layout(-1, &[]);
    assert_eq!(children.len(), 2);
    let pause = root.find(Command::PauseHour as i32).unwrap();
    let label = pause.properties(&["label".into()]).remove("label").unwrap();
    assert_eq!(String::try_from(label).unwrap(), "For__1 hour");
    let note = root.find(101).unwrap().properties(&[]);
    assert!(!bool::try_from(note["enabled"].try_clone().unwrap()).unwrap());
    // One level: the submenu's own items are left out.
    let (_, _, children) = root.layout(1, &[]);
    let submenu = zbus::zvariant::Structure::try_from(children[0].try_clone().unwrap()).unwrap();
    let (_, _, items): Layout = submenu.try_into().unwrap();
    assert!(items.is_empty());
}

#[tokio::test]
async fn a_restarted_tray_gets_the_icon_again() {
    let bus = Bus::start().await;
    // Heya can start before the tray.
    let mut heya = bus.heya();
    let (panel, mut items) = bus.watcher(true).await;
    let name = registration(&mut items).await;
    heya.until_shown(true).await;
    heya.shared.update(|state| state.hidden = true);
    panel.close().await.unwrap();
    heya.until_shown(false).await;
    let (_panel, mut items) = bus.watcher(true).await;
    assert_eq!(registration(&mut items).await, name);
    heya.until_shown(true).await;
    // A short absence does not bring the hidden window back.
    heya.quiet(LIMIT * 2).await;
    assert!(items.try_recv().is_err(), "registered once per tray");
}

#[tokio::test]
async fn a_busy_tray_is_asked_again() {
    let bus = Bus::start().await;
    let (panel, mut items) = bus.watcher(true).await;
    let server = panel.object_server();
    let watcher = server.interface::<_, Watcher>(WATCHER_PATH).await.unwrap();
    watcher
        .get()
        .await
        .busy
        .store(1, std::sync::atomic::Ordering::Relaxed);
    let mut heya = bus.heya();
    registration(&mut items).await;
    timeout(WAIT * 2, heya.shown.wait_for(|shown| *shown))
        .await
        .unwrap()
        .unwrap();
    assert!(items.try_recv().is_err(), "registered once");
    // Later silence does not take back what is known.
    watcher
        .get()
        .await
        .busy
        .store(1, std::sync::atomic::Ordering::Relaxed);
    watcher.status_notifier_host_registered().await.unwrap();
    assert!(
        timeout(IO_TIMEOUT * 2, heya.shown.wait_for(|shown| !*shown))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_hidden_window_returns_when_no_tray_does() {
    let bus = Bus::start().await;
    let mut heya = bus.heya();
    // With the window open, a missing tray changes nothing.
    heya.quiet(LIMIT * 2).await;
    // Messages that arrive meanwhile do not postpone the window.
    let started = Instant::now();
    heya.shared.update(|state| state.hidden = true);
    let updates = tokio::spawn({
        let shared = heya.shared.clone();
        async move {
            for unread in 1..=u32::MAX {
                shared.update(|state| state.look.unread = unread);
                tokio::time::sleep(LIMIT / 10).await;
            }
        }
    });
    assert_eq!(heya.request().await, Request::Reveal);
    updates.abort();
    assert!(started.elapsed() >= LIMIT);
    heya.shared.update(|state| state.hidden = false);
    heya.quiet(LIMIT * 2).await;

    // The same when the panel goes but its watcher stays.
    let (panel, _items) = bus.watcher(true).await;
    heya.until_shown(true).await;
    heya.shared.update(|state| state.hidden = true);
    heya.quiet(LIMIT * 2).await;
    set_hosted(&panel, false).await;
    heya.until_shown(false).await;
    assert_eq!(heya.request().await, Request::Reveal);
    heya.shared.update(|state| state.hidden = false);
    set_hosted(&panel, true).await;
    heya.until_shown(true).await;
}

#[tokio::test]
async fn plasma_needs_a_system_tray_widget() {
    let bus = Bus::start().await;
    // Plasma's watcher runs in kded and always reports a panel.
    let (kded, mut items) = bus.watcher(true).await;
    kded.request_name("org.kde.kded6").await.unwrap();
    let mut heya = bus.heya();
    registration(&mut items).await;
    heya.shared.update(|state| state.hidden = true);
    assert_eq!(heya.request().await, Request::Reveal);
    assert!(!*heya.shown.borrow());
    let plasmashell = bus.connect().await;
    let host = format!("{HOST_PREFIX}1234");
    plasmashell.request_name(host.as_str()).await.unwrap();
    heya.until_shown(true).await;
    plasmashell.close().await.unwrap();
    heya.until_shown(false).await;
    let plasmashell = bus.connect().await;
    plasmashell.request_name(host.as_str()).await.unwrap();
    heya.until_shown(true).await;
    assert!(items.try_recv().is_err(), "registered once per watcher");
}

#[tokio::test]
async fn switching_the_setting_removes_and_returns_the_icon() {
    let bus = Bus::start().await;
    let (panel, mut items) = bus.watcher(true).await;
    let mut heya = bus.heya();
    for _ in 0..2 {
        let name = registration(&mut items).await;
        heya.until_shown(true).await;
        heya.shared.update(|state| state.wanted = false);
        heya.until_shown(false).await;
        let names = DBusProxy::new(&panel).await.unwrap();
        timeout(WAIT, async {
            let name = || BusName::try_from(name.clone()).unwrap();
            while names.name_has_owner(name()).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        heya.shared.update(|state| state.wanted = true);
    }
}

#[tokio::test]
async fn losing_the_bus_brings_the_window_back_and_still_quits() {
    let mut bus = Bus::start().await;
    let (_panel, _items) = bus.watcher(true).await;
    let mut heya = bus.heya();
    heya.until_shown(true).await;
    heya.shared.update(|state| state.hidden = true);
    bus.daemon.kill().await.unwrap();
    heya.until_shown(false).await;
    assert_eq!(heya.request().await, Request::Reveal);
    heya.shared.update(|state| state.quit = true);
    timeout(WAIT, heya.task).await.unwrap().unwrap();
    // Without any bus from the start, too.
    let mut heya = bus.heya();
    heya.shared.update(|state| state.hidden = true);
    assert_eq!(heya.request().await, Request::Reveal);
}

struct Notifications(mpsc::UnboundedSender<(String, String)>);

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _application: &str,
        _replaces: u32,
        _icon: &str,
        title: String,
        text: String,
        _actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        _timeout: i32,
    ) -> u32 {
        self.0.send((title, text)).unwrap();
        1
    }
}

#[tokio::test]
async fn the_first_close_says_where_heya_went_once() {
    let bus = Bus::start().await;
    let (_panel, _items) = bus.watcher(true).await;
    let mut heya = bus.heya();
    heya.until_shown(true).await;
    // Without a notification service the hint is not counted as shown.
    let close = |state: &mut State| (state.hidden, state.hint) = (true, true);
    heya.shared.update(close);
    heya.quiet(Duration::from_millis(200)).await;
    heya.shared
        .update(|state| (state.hidden, state.hint) = (false, false));
    let (sender, mut notes) = mpsc::unbounded_channel();
    let _service = Builder::address(bus.address.as_str())
        .unwrap()
        .serve_at("/org/freedesktop/Notifications", Notifications(sender))
        .unwrap()
        .name("org.freedesktop.Notifications")
        .unwrap()
        .build()
        .await
        .unwrap();
    heya.shared.update(close);
    assert_eq!(heya.request().await, Request::HintShown);
    let (title, _) = notes.recv().await.unwrap();
    assert_eq!(title, "Heya is still running");
    heya.shared.update(|state| state.look.unread = 4);
    heya.quiet(Duration::from_millis(200)).await;
    assert!(notes.try_recv().is_err());
}

/// The window's side: closing hides it only while a tray shows the icon.
pub(crate) fn check_ui() {
    let ui = AppWindow::new().unwrap();
    let (changes, keys) = std::sync::mpsc::channel();
    ui.on_preference_changed(move |key, _| changes.send(key).unwrap());
    set_preferences(&ui, &Preferences::default());
    ui.show().unwrap();
    ui.set_read_window_active(true);
    assert!(!window_closed(&ui), "no tray: closing quits");
    assert!(ui.get_read_window_active());
    SHARED.set_shown(true);
    let off = Preferences {
        keep_running: false,
        ..Preferences::default()
    };
    set_preferences(&ui, &off);
    assert!(!window_closed(&ui), "switched off: closing quits");

    set_preferences(&ui, &Preferences::default());
    assert!(window_closed(&ui));
    ui.hide().unwrap();
    assert!(!ui.get_read_window_active(), "hidden messages stay unread");
    let state = *SHARED.state.borrow();
    assert!(state.hidden && state.hint);
    // Obscured when closed; the next window starts uncovered.
    ui.set_read_window_occluded(true);
    // A second launch, a link or an incoming call arrives through `receive`.
    crate::whatsapp_link::receive(&ui, None, true);
    assert!(ui.window().is_visible());
    assert!(!ui.get_read_window_occluded());
    let state = *SHARED.state.borrow();
    assert!(!state.hidden && !state.hint);

    // The hint comes once.
    let hinted = Preferences {
        tray_hint_shown: true,
        ..Preferences::default()
    };
    set_preferences(&ui, &hinted);
    assert!(window_closed(&ui));
    assert!(!SHARED.state.borrow().hint);
    ui.hide().unwrap();
    reveal(&ui);
    ui.hide().unwrap();
    assert!(keys.try_recv().is_err());
    SHARED.set_shown(false);
}
