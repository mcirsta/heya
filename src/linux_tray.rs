//! Heya's system tray icon on Linux, shown while "Keep running when the
//! window closes" is on. `tray` decides what it shows and what its menu does.
//! The desktop draws both from a StatusNotifierItem and a dbusmenu on the
//! session bus.
//!
//! One task on the application's runtime does all D-Bus work. The UI thread
//! only records the state the icon should show and whether the window is
//! hidden, and never waits for the bus.
use crate::{
    AppWindow,
    preferences::Preferences,
    presentation_window_state,
    tray::{self, Command, Connection as Link, Entry, Look},
};
use futures_util::StreamExt;
use slint::{ComponentHandle, winit_031::WinitWindowAccessor};
use std::{
    cell::RefCell,
    collections::HashMap,
    sync::LazyLock,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use zbus::{
    Connection, MatchRule, MessageStream,
    connection::Builder,
    fdo::DBusProxy,
    message::Type,
    names::{BusName, OwnedUniqueName, WellKnownName},
    object_server::SignalEmitter,
    zvariant::{ObjectPath, OwnedValue, Value},
};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
/// How long Heya stays hidden without a tray before its window returns. Panels
/// take a moment to restart, and to appear after signing in.
const NO_TRAY_LIMIT: Duration = Duration::from_secs(20);
/// Before asking a tray again that was too busy to answer.
const BUSY_TRAY_DELAY: Duration = Duration::from_secs(1);
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const HOST_PREFIX: &str = "org.kde.StatusNotifierHost-";
/// Panels draw the icon at 16 to 32 logical pixels, up to double scale.
const SIDES: [u32; 7] = [16, 22, 24, 32, 44, 48, 64];

/// What the UI thread wants the icon to be.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct State {
    /// "Keep running when the window closes".
    wanted: bool,
    notifications: bool,
    hint_shown: bool,
    look: Look,
    /// Heya runs without its window.
    hidden: bool,
    /// The window just closed for the first time; say where Heya went.
    hint: bool,
    quit: bool,
}

/// What the task asks of the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    /// A click, with the token that lets Heya take the focus on Wayland.
    Command(Command, Option<String>),
    /// There is no tray to bring the window back from.
    Reveal,
    HintShown,
}

#[derive(Clone)]
struct Shared {
    state: watch::Sender<State>,
    /// Whether a tray shows the icon.
    shown: watch::Sender<bool>,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: watch::Sender::new(State::default()),
            shown: watch::Sender::new(false),
        }
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        self.state.send_if_modified(|state| {
            let before = *state;
            change(state);
            *state != before
        });
    }

    fn set_shown(&self, shown: bool) {
        self.shown
            .send_if_modified(|current| std::mem::replace(current, shown) != shown);
    }
}

static SHARED: LazyLock<Shared> = LazyLock::new(Shared::new);

thread_local!(static WINDOW: RefCell<Option<presentation_window_state::State>> =
    const { RefCell::new(None) });

/// Applies the settings that concern the icon, adding or removing it.
pub fn set_preferences(_ui: &AppWindow, preferences: &Preferences) {
    SHARED.update(|state| {
        state.wanted = preferences.keep_running;
        state.notifications = preferences.notifications;
        state.hint_shown = preferences.tray_hint_shown;
    });
}

pub fn set_unread(count: u32) {
    SHARED.update(|state| state.look.unread = count);
}

pub fn set_connection(connection: Link) {
    SHARED.update(|state| state.look.connection = connection);
}

/// Whether a tray shows the icon, so Heya can run without its window.
pub fn is_shown() -> bool {
    SHARED.state.borrow().wanted && *SHARED.shown.borrow()
}

/// Called when the user closes the window. Returns whether Heya keeps running
/// in the tray; otherwise it should quit. The first time, a notification says
/// where Heya went.
pub fn window_closed(ui: &AppWindow) -> bool {
    if !is_shown() {
        return false;
    }
    // Nothing is read while the window is hidden.
    ui.set_read_window_active(false);
    if let Some(window) = WINDOW.with_borrow(Clone::clone) {
        window.close(ui);
    }
    SHARED.update(|state| {
        state.hidden = true;
        state.hint = !state.hint_shown;
    });
    true
}

/// Keeps the state that a closed window's successor restores.
pub fn attach_window(window: presentation_window_state::State) {
    WINDOW.set(Some(window));
}

/// Starting without the window. It appears if no tray does.
pub fn start_hidden() {
    SHARED.update(|state| state.hidden = true);
}

/// Shows the window if it is hidden in the tray.
pub fn reveal(ui: &AppWindow) {
    if ui.window().is_visible() {
        return;
    }
    let window = WINDOW.with_borrow(Clone::clone);
    // Wayland cannot hide a window: closing destroyed it, without the events
    // that end its focus, held keys and obscured state.
    let _ = ui
        .window()
        .dispatch_event_with_result(slint::platform::WindowEvent::WindowActiveChanged(false));
    ui.set_read_window_occluded(false);
    if let Some(window) = &window {
        window.reopen(ui);
    }
    if ui.show().is_err() {
        return;
    }
    if let Some(window) = &window {
        window.shown(ui);
    }
    SHARED.update(|state| {
        state.hidden = false;
        state.hint = false;
    });
}

/// Removes the icon when Heya quits.
pub fn remove() {
    SHARED.update(|state| state.quit = true);
}

/// Owns the icon until Heya quits.
pub async fn run(ui: slint::Weak<AppWindow>) {
    let send = move |request| match request {
        Request::Command(Command::Open, Some(token)) => {
            let _ = ui.upgrade_in_event_loop(move |ui| open(&ui, token));
        }
        Request::Command(command, _) => tray::act(&ui, command),
        Request::Reveal => {
            eprintln!("Heya tray: no system tray; showing the window.");
            let _ = ui.upgrade_in_event_loop(|ui| reveal(&ui));
        }
        Request::HintShown => {
            let _ = ui.upgrade_in_event_loop(|ui| {
                ui.invoke_preference_changed("tray_hint_shown".into(), 1);
            });
        }
    };
    serve(&SHARED, Builder::session, NO_TRAY_LIMIT, send).await;
}

/// Opens or raises the window with the desktop's permission to focus it.
pub(crate) fn open(ui: &AppWindow, token: String) {
    reveal(ui);
    let weak = ui.as_weak();
    // A window that was hidden on Wayland exists once the event loop made it.
    let _ = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        let Ok(window) = ui.window().winit_window().await else {
            return;
        };
        if !crate::wayland_activation::activate(&*window, token) {
            crate::whatsapp_link::receive(&ui, None, true);
        }
    });
}

async fn serve<S>(
    shared: &Shared,
    connect: impl Fn() -> zbus::Result<Builder<'static>>,
    no_tray_limit: Duration,
    send: S,
) where
    S: Fn(Request) + Clone + Send + Sync + 'static,
{
    tokio::select! {
        () = keep_icon(shared, connect, send.clone()) => {}
        () = keep_reachable(shared, no_tray_limit, send) => {}
    }
}

/// Brings the window back when Heya is hidden and no tray shows its icon for
/// `limit`, whatever the reason.
async fn keep_reachable(shared: &Shared, limit: Duration, send: impl Fn(Request)) {
    let (mut state, mut shown) = (shared.state.subscribe(), shared.shown.subscribe());
    let mut since = None;
    loop {
        let stranded = state.borrow_and_update().hidden && !*shown.borrow_and_update();
        // Unrelated changes, such as new messages, do not extend the wait.
        since = stranded.then(|| since.unwrap_or_else(Instant::now));
        let left = since.map_or(limit, |since| limit.saturating_sub(since.elapsed()));
        tokio::select! {
            Ok(()) = state.changed() => {}
            Ok(()) = shown.changed() => {}
            () = tokio::time::sleep(left), if stranded => {
                since = None;
                send(Request::Reveal);
            }
            else => return,
        }
    }
}

/// Connects while the icon is wanted. The item has no request to remove it:
/// the tray drops it when its connection closes.
async fn keep_icon<S>(
    shared: &Shared,
    connect: impl Fn() -> zbus::Result<Builder<'static>>,
    send: S,
) where
    S: Fn(Request) + Clone + Send + Sync + 'static,
{
    let mut state = shared.state.subscribe();
    loop {
        let Ok(now) = state.wait_for(|s| s.wanted || s.quit).await.map(|s| *s) else {
            return;
        };
        if now.quit {
            return;
        }
        match connection(&connect, now, send.clone()).await {
            Ok(connection) => {
                if show_icon(shared, &connection, &send).await.is_err() {
                    eprintln!("Heya tray: the session bus did not respond.");
                }
                shared.set_shown(false);
                let _ = tokio::time::timeout(IO_TIMEOUT, connection.close()).await;
            }
            Err(_) => eprintln!("Heya tray: session bus unavailable"),
        }
        // After a failure, only switching the setting off and on tries again.
        if state.wait_for(|s| !s.wanted || s.quit).await.is_err() {
            return;
        }
    }
}

/// The name the specification gives an application's only icon.
fn item_name() -> String {
    format!("org.kde.StatusNotifierItem-{}-1", std::process::id())
}

async fn connection<S>(
    connect: impl Fn() -> zbus::Result<Builder<'static>>,
    state: State,
    send: S,
) -> zbus::Result<Connection>
where
    S: Fn(Request) + Clone + Send + Sync + 'static,
{
    let build = connect()?
        .method_timeout(IO_TIMEOUT)
        .serve_at(
            ITEM_PATH,
            Item {
                look: state.look,
                icons: icons(state.look),
                token: None,
                send: send.clone(),
            },
        )?
        .serve_at(
            MENU_PATH,
            Menu {
                notifications: state.notifications,
                send,
            },
        )?
        .name(item_name())?
        .build();
    tokio::time::timeout(IO_TIMEOUT, build)
        .await
        .map_err(|_| zbus::Error::Failure("timed out".into()))?
}

fn signals(rule: zbus::match_rule::Builder<'static>) -> MatchRule<'static> {
    rule.msg_type(Type::Signal).build()
}

/// Registers the icon with the tray and again whenever the tray restarts, and
/// keeps it current. Returns once it is no longer wanted.
async fn show_icon<S>(shared: &Shared, connection: &Connection, send: &S) -> zbus::Result<()>
where
    S: Fn(Request) + Clone + Send + Sync + 'static,
{
    let mut state = shared.state.subscribe();
    // Subscribe before looking, so no change falls between. Panels' names
    // differ by process, so this covers every org.kde name.
    let names = MatchRule::builder()
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .arg0ns("org.kde")?;
    let mut names = MessageStream::for_match_rule(signals(names), connection, Some(256)).await?;
    // The watcher's own news that a panel came or went.
    let hosts = MatchRule::builder()
        .interface(WATCHER)?
        .path(WATCHER_PATH)?;
    let mut hosts = MessageStream::for_match_rule(signals(hosts), connection, Some(64)).await?;
    let bus = DBusProxy::new(connection).await?;
    let mut registered = None;
    let mut look_for_tray = true;
    let mut ask_again = None;
    let mut hinted = false;
    loop {
        if std::mem::take(&mut look_for_tray) {
            let found = find_tray(connection, &bus, &mut registered).await;
            let later = || tokio::time::Instant::now() + BUSY_TRAY_DELAY;
            ask_again = found.is_err().then(later);
            // Silence says nothing new about a tray that has the icon.
            if let Some(shown) = found.ok().or(registered.is_none().then_some(false)) {
                shared.set_shown(shown);
            }
        }
        let now = *state.borrow_and_update();
        if !now.wanted || now.quit {
            return Ok(());
        }
        update::<S>(connection, now).await?;
        // Once per close, also if the desktop has no notifications.
        if now.hint && !hinted && show_hint(connection).await.is_ok() {
            send(Request::HintShown);
        }
        hinted = now.hint;
        // Never waited for unless set.
        let retry = tokio::time::sleep_until(ask_again.unwrap_or_else(tokio::time::Instant::now));
        tokio::select! {
            changed = state.changed() => if changed.is_err() { return Ok(()) },
            () = retry, if ask_again.is_some() => look_for_tray = true,
            message = names.next() => {
                let message = message.ok_or(zbus::Error::InputOutput(
                    std::io::Error::from(std::io::ErrorKind::BrokenPipe).into(),
                ))??;
                let body = message.body();
                let (name, _, _): (&str, &str, &str) = body.deserialize()?;
                look_for_tray = name == WATCHER || name.starts_with(HOST_PREFIX);
            }
            Some(Ok(message)) = hosts.next() => {
                look_for_tray = message.header().member().is_some_and(|member| {
                    member.starts_with("StatusNotifierHost")
                });
            }
        }
    }
}

/// Registers with the current watcher, unless already done, and returns
/// whether a panel shows the icons it knows. An error means it did not answer.
async fn find_tray(
    connection: &Connection,
    bus: &DBusProxy<'_>,
    registered: &mut Option<OwnedUniqueName>,
) -> Result<bool, ()> {
    let owner = async |name: &'static str| {
        let name = BusName::from(WellKnownName::from_static_str_unchecked(name));
        bus.get_name_owner(name).await.ok()
    };
    let Some(watcher) = owner(WATCHER).await else {
        *registered = None;
        return Ok(false);
    };
    if registered.as_ref() != Some(&watcher) {
        *registered = None;
        let reply = connection
            .call_method(
                Some(&watcher),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &item_name(),
            )
            .await;
        if answer(reply)?.is_none() {
            eprintln!("Heya tray: the system tray refused the icon");
            return Ok(false);
        }
        *registered = Some(watcher.clone());
    }
    let reply = connection
        .call_method(
            Some(&watcher),
            WATCHER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(WATCHER, "IsStatusNotifierHostRegistered"),
        )
        .await;
    let hosted = answer(reply)?
        .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
        .and_then(|value| bool::try_from(value).ok());
    if hosted != Some(true) {
        return Ok(false);
    }
    // Plasma's watcher runs in kded and always answers yes, also without a
    // panel or with no System Tray widget in it. The widget owns a name.
    for kded in ["org.kde.kded6", "org.kde.kded5"] {
        if owner(kded).await.as_ref() == Some(&watcher) {
            let names = bus.list_names().await.map_err(|_| ())?;
            return Ok(names.iter().any(|name| name.starts_with(HOST_PREFIX)));
        }
    }
    Ok(true)
}

/// The reply, None for a refusal, or an error when there was no answer.
fn answer(reply: zbus::Result<zbus::Message>) -> Result<Option<zbus::Message>, ()> {
    match reply {
        Ok(reply) => Ok(Some(reply)),
        Err(zbus::Error::MethodError(..)) => Ok(None),
        Err(_) => Err(()),
    }
}

/// Publishes a changed look or menu.
async fn update<S>(connection: &Connection, state: State) -> zbus::Result<()>
where
    S: Fn(Request) + Clone + Send + Sync + 'static,
{
    let server = connection.object_server();
    let item = server.interface::<_, Item<S>>(ITEM_PATH).await?;
    if item.get().await.look != state.look {
        let icons = icons(state.look);
        {
            let mut item = item.get_mut().await;
            item.look = state.look;
            item.icons = icons;
        }
        item.new_icon().await?;
        item.new_tool_tip().await?;
    }
    // The menu is built when the desktop asks for it.
    let menu = server.interface::<_, Menu<S>>(MENU_PATH).await?;
    if menu.get().await.notifications != state.notifications {
        menu.get_mut().await.notifications = state.notifications;
    }
    Ok(())
}

async fn show_hint(connection: &Connection) -> zbus::Result<()> {
    let (title, text) = tray::HINT;
    let hints = HashMap::from([("desktop-entry", Value::from("org.heya.Heya"))]);
    let actions: [&str; 0] = [];
    connection
        .call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "Heya",
                0u32,
                "org.heya.Heya",
                title,
                text,
                &actions[..],
                hints,
                -1i32,
            ),
        )
        .await
        .map(|_| ())
}

/// Width, height and big-endian ARGB pixels.
type Pixmap = (i32, i32, Vec<u8>);

fn icons(look: Look) -> Vec<Pixmap> {
    SIDES
        .iter()
        .filter_map(|&side| pixmap(look, side))
        .collect()
}

fn pixmap(look: Look, side: u32) -> Option<Pixmap> {
    let image = tray::draw(look, side)?;
    let edge = i32::try_from(side).ok()?;
    let info = skia_safe::ImageInfo::new(
        (edge, edge),
        skia_safe::ColorType::RGBA8888,
        skia_safe::AlphaType::Unpremul,
        None,
    );
    let row = side as usize * 4;
    let mut pixels = vec![0; row * side as usize];
    if !image.read_pixels(
        &info,
        &mut pixels,
        row,
        (0, 0),
        skia_safe::image::CachingHint::Disallow,
    ) {
        return None;
    }
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    Some((edge, edge, pixels))
}

struct Item<S> {
    look: Look,
    icons: Vec<Pixmap>,
    /// Comes before the click it belongs to.
    token: Option<String>,
    send: S,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem", spawn = false)]
impl<S: Fn(Request) + Clone + Send + Sync + 'static> Item<S> {
    #[zbus(property(emits_changed_signal = "const"))]
    fn category(&self) -> &str {
        "Communications"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> &str {
        "org.heya.Heya"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn title(&self) -> &str {
        "Heya"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn window_id(&self) -> i32 {
        0
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }
    /// Empty, so the drawn icon is used rather than the theme's.
    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_name(&self) -> &str {
        ""
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        self.icons.clone()
    }
    /// Icon name and pixmaps, title and text. Never chat names or messages.
    #[zbus(property(emits_changed_signal = "false"))]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let text = tray::status(self.look).join(" · ");
        (String::new(), Vec::new(), "Heya".into(), text)
    }

    fn provide_xdg_activation_token(&mut self, token: String) {
        self.token = Some(token).filter(|token| !token.is_empty());
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.send)(Request::Command(Command::Open, self.token.take()));
    }
    fn secondary_activate(&self, _x: i32, _y: i32) {}
    /// Trays show the menu themselves, from its object.
    fn context_menu(&self, _x: i32, _y: i32) {}
    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

type Properties = HashMap<String, OwnedValue>;
/// An entry's ID and properties, with its submenu in the same form.
type Layout = (i32, Properties, Vec<OwnedValue>);

/// A menu item as dbusmenu numbers and describes it.
struct Node {
    id: i32,
    properties: Vec<(&'static str, Value<'static>)>,
    children: Vec<Node>,
}

impl Node {
    fn labelled(id: i32, label: &str, children: Vec<Node>) -> Self {
        // An underscore would mark the next letter as a shortcut.
        let label = label.replace('_', "__");
        Self {
            id,
            properties: vec![("label", label.into())],
            children,
        }
    }

    fn root(entries: Vec<Entry>) -> Self {
        let children = entries
            .into_iter()
            // Commands keep their own numbers; other entries need some too.
            .zip(100..)
            .map(|(entry, id)| match entry {
                Entry::Item(command, label) => Self::labelled(command as i32, label, Vec::new()),
                Entry::Note(text) => {
                    let mut node = Self::labelled(id, &text, Vec::new());
                    node.properties.push(("enabled", false.into()));
                    node
                }
                Entry::Submenu(label, items) => {
                    let items = items
                        .into_iter()
                        .map(|(command, label)| Self::labelled(command as i32, label, Vec::new()));
                    let mut node = Self::labelled(id, label, items.collect());
                    node.properties.push(("children-display", "submenu".into()));
                    node
                }
                Entry::Separator => Self {
                    id,
                    properties: vec![("type", "separator".into())],
                    children: Vec::new(),
                },
            })
            .collect();
        Self {
            id: 0,
            properties: vec![("children-display", "submenu".into())],
            children,
        }
    }

    fn find(&self, id: i32) -> Option<&Self> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(id))
    }

    /// The properties named, or all for none.
    fn properties(&self, names: &[String]) -> Properties {
        self.properties
            .iter()
            .filter(|(name, _)| names.is_empty() || names.iter().any(|n| n == name))
            .filter_map(|(name, value)| Some(((*name).to_owned(), value.try_to_owned().ok()?)))
            .collect()
    }

    /// Down to `depth` levels of children, or all of them for a negative one.
    fn layout(&self, depth: i32, names: &[String]) -> Layout {
        let children = if depth == 0 { &[][..] } else { &self.children };
        let children = children
            .iter()
            .filter_map(|child| Value::from(child.layout(depth - 1, names)).try_into().ok())
            .collect();
        (self.id, self.properties(names), children)
    }
}

struct Menu<S> {
    notifications: bool,
    send: S,
}

impl<S: Fn(Request)> Menu<S> {
    fn root(&self) -> Node {
        let paused = crate::notifications::paused_until(chrono::Utc::now().timestamp());
        Node::root(tray::menu(self.notifications, paused))
    }

    fn chosen(&self, id: i32, event: &str) {
        if event == "clicked"
            && let Some(command) = usize::try_from(id).ok().and_then(Command::from_id)
        {
            (self.send)(Request::Command(command, None));
        }
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu", spawn = false)]
impl<S: Fn(Request) + Clone + Send + Sync + 'static> Menu<S> {
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        3
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "normal"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn text_direction(&self) -> &str {
        "ltr"
    }
    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        names: Vec<String>,
    ) -> zbus::fdo::Result<(u32, Layout)> {
        let root = self.root();
        let node = root.find(parent).ok_or_else(unknown)?;
        Ok((1, node.layout(depth, &names)))
    }
    fn get_group_properties(&self, ids: Vec<i32>, names: Vec<String>) -> Vec<(i32, Properties)> {
        fn collect(node: &Node, ids: &[i32], names: &[String], found: &mut Vec<(i32, Properties)>) {
            if ids.is_empty() || ids.contains(&node.id) {
                found.push((node.id, node.properties(names)));
            }
            for child in &node.children {
                collect(child, ids, names, found);
            }
        }
        let mut found = Vec::new();
        collect(&self.root(), &ids, &names, &mut found);
        found
    }
    fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
        let root = self.root();
        let node = root.find(id).ok_or_else(unknown)?;
        let mut properties = node.properties(std::slice::from_ref(&name));
        properties.remove(&name).ok_or_else(unknown)
    }
    fn event(&self, id: i32, event: &str, _data: Value<'_>, _timestamp: u32) {
        self.chosen(id, event);
    }
    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        for (id, event, _, _) in events {
            self.chosen(id, &event);
        }
        Vec::new()
    }
    /// Asks for the menu again each time: a pause may have ended.
    fn about_to_show(&self, id: i32) -> bool {
        id == 0
    }
    #[zbus(out_args("updates_needed", "errors"))]
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        (ids.into_iter().filter(|&id| id == 0).collect(), Vec::new())
    }
}

fn unknown() -> zbus::fdo::Error {
    zbus::fdo::Error::InvalidArgs("No such menu item or property".into())
}

#[cfg(test)]
#[path = "linux_tray_tests.rs"]
pub(crate) mod tests;
