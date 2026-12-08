//! What Heya's notification-area icon shows and does, whatever the desktop:
//! the unread-chat count and connection state, its menu, and starting Heya at
//! login. `windows_tray`, `linux_tray` and `macos_tray` put the icon on screen.
use crate::{AppWindow, preferences::Preferences};
use skia_safe::{Color, Font, FontMgr, Paint, SamplingOptions, surfaces};

#[cfg(target_os = "linux")]
pub use crate::linux_tray::{
    remove, reveal, set_connection, set_preferences, set_unread, window_closed,
};
#[cfg(target_os = "macos")]
pub use crate::macos_tray::{
    remove, reveal, set_connection, set_preferences, set_unread, window_closed,
};
#[cfg(windows)]
pub use crate::windows_tray::{
    is_shown, remove, reveal, set_connection, set_preferences, set_unread, window_closed,
};

/// Heya's light-theme accent, legible on light and dark panels.
const BACKGROUND: Color = Color::from_rgb(0x00, 0x80, 0x69);

/// The one-time notification after the window first closes. On macOS the Dock
/// shows that Heya still runs.
#[cfg(not(target_os = "macos"))]
pub const HINT: (&str, &str) = (
    "Heya is still running",
    if cfg!(windows) {
        "It keeps receiving messages. Quit Heya from this icon's menu."
    } else {
        "It keeps receiving messages. Quit Heya from its system tray icon's menu."
    },
);

/// The connection as the icon shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Connection {
    #[default]
    Connecting,
    Connected,
    /// Disconnected, stopped or failed.
    Offline,
    /// Waiting for a QR code to be scanned, or needing to be linked again.
    Unlinked,
}

impl Connection {
    /// From the window's connection state (live_presentation::publish).
    pub fn from_state(state: i32, relink: bool) -> Self {
        match state {
            5 => Self::Connected,
            _ if relink => Self::Unlinked,
            3 | 4 => Self::Unlinked,
            0..=2 | 6 => Self::Connecting,
            _ => Self::Offline,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub unread: u32,
    pub connection: Connection,
}

/// The tooltip's lines below Heya's name: the unread chats and any connection
/// problem. Never chat names or message text.
pub fn status(look: Look) -> Vec<String> {
    let mut lines = Vec::new();
    match look.unread {
        0 => {}
        1 => lines.push("1 unread chat".into()),
        count => lines.push(format!("{count} unread chats")),
    }
    match look.connection {
        Connection::Connected => {}
        Connection::Connecting => lines.push("Connecting…".into()),
        Connection::Offline => lines.push("Offline".into()),
        Connection::Unlinked => lines.push("Not linked to a phone".into()),
    }
    lines
}

/// The count on the small icon, which has room for one digit.
fn label(count: u32) -> String {
    if count > 9 {
        "9+".into()
    } else {
        count.to_string()
    }
}

/// `text` in bold white, fitted inside an accent circle. Shared with the
/// Windows taskbar badge (windows_taskbar.rs).
pub fn draw_count(
    canvas: &skia_safe::Canvas,
    center: (f32, f32),
    radius: f32,
    text: &str,
) -> Option<()> {
    static INTER: &[u8] = include_bytes!("../ui/assets/InterVariable.ttf");
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    paint.set_color(BACKGROUND);
    canvas.draw_circle(center, radius, &paint);
    let typeface = FontMgr::new().new_from_data(skia_safe::Data::new_copy(INTER), None)?;
    let mut font = Font::from_typeface(typeface, radius * 1.44);
    font.set_embolden(true);
    let (width, _) = font.measure_str(text, None);
    let room = radius * 1.6;
    if width > room {
        font.set_size(font.size() * room / width);
    }
    let (width, bounds) = font.measure_str(text, None);
    paint.set_color(Color::WHITE);
    let origin = (center.0 - width / 2., center.1 - bounds.center_y());
    canvas.draw_str(text, origin, &font, &paint);
    Some(())
}

/// `side` pixels square: Heya's icon, grey while not connected, with the
/// unread count in its lower right corner.
pub fn draw(look: Look, side: u32) -> Option<skia_safe::Image> {
    static ICONS: [(u32, &[u8]); 3] = [
        (
            16,
            include_bytes!("../packaging/macos/Heya.iconset/icon_16x16.png"),
        ),
        (
            32,
            include_bytes!("../packaging/macos/Heya.iconset/icon_32x32.png"),
        ),
        (
            64,
            include_bytes!("../packaging/macos/Heya.iconset/icon_32x32@2x.png"),
        ),
    ];
    let source = ICONS
        .iter()
        .find(|(edge, _)| *edge >= side)
        .unwrap_or(&ICONS[2])
        .1;
    let base = skia_safe::Image::from_encoded(skia_safe::Data::new_copy(source))?;
    let edge = i32::try_from(side).ok()?;
    let mut surface = surfaces::raster_n32_premul((edge, edge))?;
    let canvas = surface.canvas();
    canvas.clear(Color::TRANSPARENT);
    let mut paint = Paint::default();
    paint.set_anti_alias(true);
    if look.connection != Connection::Connected {
        // Luminance into every channel, at reduced opacity.
        #[rustfmt::skip]
        let grey = [
            0.2126, 0.7152, 0.0722, 0., 0.,
            0.2126, 0.7152, 0.0722, 0., 0.,
            0.2126, 0.7152, 0.0722, 0., 0.,
            0., 0., 0., 0.6, 0.,
        ];
        paint.set_color_filter(skia_safe::color_filters::matrix_row_major(&grey, None));
    }
    let bounds = skia_safe::Rect::from_wh(side as f32, side as f32);
    canvas.draw_image_rect_with_sampling_options(
        &base,
        None,
        bounds,
        SamplingOptions::from(skia_safe::CubicResampler::mitchell()),
        &paint,
    );
    if look.unread > 0 {
        let radius = side as f32 * 0.34;
        let center = side as f32 - radius;
        // A transparent gap separates the count from the icon's own teal.
        let mut gap = Paint::default();
        gap.set_anti_alias(true);
        gap.set_blend_mode(skia_safe::BlendMode::Clear);
        let width = (side as f32 / 12.).max(1.);
        canvas.draw_circle((center, center), radius + width, &gap);
        draw_count(canvas, (center, center), radius, &label(look.unread))?;
    }
    Some(surface.image_snapshot())
}

/// What a click on the icon or an item of its menu asks for. The numbers
/// identify the items to the desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Open = 1,
    PauseHour = 2,
    PauseEightHours = 3,
    NotificationsOff = 4,
    Resume = 5,
    Quit = 6,
    ExportLogs = 7,
}

impl Command {
    pub fn from_id(id: usize) -> Option<Self> {
        [
            Self::Open,
            Self::PauseHour,
            Self::PauseEightHours,
            Self::NotificationsOff,
            Self::Resume,
            Self::Quit,
            Self::ExportLogs,
        ]
        .into_iter()
        .find(|command| *command as usize == id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item(Command, &'static str),
    /// Text that cannot be chosen.
    Note(String),
    Submenu(&'static str, Vec<(Command, &'static str)>),
    Separator,
}

/// The icon's menu, with `notifications` on or off and `paused` until then.
/// Platforms that show no notifications have nothing to pause.
pub fn menu(notifications: bool, paused: Option<i64>) -> Vec<Entry> {
    let mut entries = vec![Entry::Item(Command::Open, "Open Heya"), Entry::Separator];
    if crate::notifications::SUPPORTED {
        entries.extend(notification_entries(notifications, paused));
        entries.push(Entry::Separator);
    }
    // Within reach if Heya's window does not appear.
    if cfg!(target_os = "macos") {
        entries.push(Entry::Item(Command::ExportLogs, "Export logs…"));
        entries.push(Entry::Separator);
    }
    entries.push(Entry::Item(Command::Quit, "Quit Heya"));
    entries
}

fn notification_entries(notifications: bool, paused: Option<i64>) -> Vec<Entry> {
    if notifications && paused.is_none() {
        return vec![Entry::Submenu(
            "Pause notifications",
            vec![
                (Command::PauseHour, "For 1 hour"),
                (Command::PauseEightHours, "For 8 hours"),
                (Command::NotificationsOff, "Until I turn them back on"),
            ],
        )];
    }
    let state = match paused.and_then(|until| chrono::DateTime::from_timestamp(until, 0)) {
        Some(until) if notifications => format!(
            "Notifications paused until {}",
            until.with_timezone(&chrono::Local).format("%H:%M")
        ),
        _ => "Notifications are off".into(),
    };
    vec![
        Entry::Note(state),
        Entry::Item(Command::Resume, "Resume notifications"),
    ]
}

/// Runs `command` on the UI thread, from the event loop.
pub fn act(ui: &slint::Weak<AppWindow>, command: Command) {
    let now = chrono::Utc::now().timestamp();
    match command {
        Command::PauseHour => return crate::notifications::pause_until(now + 3600),
        Command::PauseEightHours => return crate::notifications::pause_until(now + 8 * 3600),
        _ => {}
    }
    let _ = ui.upgrade_in_event_loop(move |ui| match command {
        Command::Open => {
            crate::whatsapp_link::receive(&ui, None, true);
        }
        Command::NotificationsOff | Command::Resume => {
            crate::notifications::pause_until(0);
            let on = i32::from(command == Command::Resume);
            ui.invoke_preference_changed("notifications".into(), on);
        }
        Command::ExportLogs => ui.invoke_preference_changed("export_logs".into(), 0),
        Command::Quit => {
            let _ = slint::quit_event_loop();
        }
        Command::PauseHour | Command::PauseEightHours => {}
    });
}

/// Keeps the desktop's login item in line with "Start at login", from startup
/// on, so the entry follows the program if it moves. A failure is shown in
/// Settings.
pub async fn keep_login_item(
    mut preferences: tokio::sync::watch::Receiver<Preferences>,
    ui: slint::Weak<AppWindow>,
) {
    // Once: on Linux the path changes if the running program is replaced.
    let program = std::env::current_exe().ok();
    let mut applied = None;
    loop {
        let wanted = preferences.borrow_and_update().start_at_login;
        // macOS shares the item with one the user adds in System Settings, so
        // only switching the setting off removes it.
        if cfg!(target_os = "macos") && applied.is_none() && !wanted {
            applied = Some(false);
        }
        if applied != Some(wanted) {
            applied = Some(wanted);
            let program = program.clone();
            let result = crate::local_worker::run(move || {
                #[cfg(target_os = "linux")]
                use crate::linux_login::apply_login_item;
                #[cfg(target_os = "macos")]
                use crate::macos_tray::apply_login_item;
                #[cfg(windows)]
                use crate::windows_tray::apply_login_item;
                if wanted {
                    apply_login_item(Some(program.as_deref()?))
                } else {
                    apply_login_item(None)
                }
            })
            .await;
            if !matches!(result, Ok(Some(()))) {
                let _ = ui.upgrade_in_event_loop(|ui| {
                    ui.set_settings_status(
                        if cfg!(windows) {
                            "Windows could not change whether Heya starts at login."
                        } else if cfg!(target_os = "macos") {
                            "macOS did not change whether Heya opens at login. Check System Settings → General → Login Items."
                        } else {
                            "Heya could not change whether it starts at login."
                        }
                        .into(),
                    );
                });
            }
        }
        if preferences.changed().await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
#[path = "tray_tests.rs"]
mod tests;
