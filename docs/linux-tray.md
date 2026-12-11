# System tray on Linux

Heya keeps running in the system tray after its window closes, as it does on
Windows. `src/tray.rs` holds what the platforms share: the connection states, unread
count, drawing, status text, menu and commands, and the Start at login loop.
`src/linux_tray.rs` puts the icon on the desktop; `src/windows_tray.rs` does so
on Windows ([details](windows.md)).

## Behavior

- Settings → System → **Keep running when the window closes** is on by
  default. Closing the window then hides it; Heya stays connected and keeps
  the archive current. The first time, a desktop notification says so.
- The icon is Heya's, with the unread-chat count in its corner ("9+" above 9),
  and grey while Heya is not connected. The tooltip gives the count and any
  connection problem, never names or message text.
- A click opens the window or raises it. The menu has **Open Heya**,
  **Pause notifications** (for 1 hour, for 8 hours, or until turned back on;
  then **Resume notifications**) and **Quit Heya**.
- A second launch, a WhatsApp link or an incoming call brings a hidden window
  back. It keeps its size and maximized or fullscreen mode.
- **Start at login** is off by default and unavailable in the demo. It writes
  `~/.config/autostart/org.heya.Heya.desktop` with `--background` and removes
  it when switched off. Heya rewrites it at each start, so it follows the
  program that last ran. An entry disabled with `Hidden=true` or
  `X-GNOME-Autostart-enabled=false` stays disabled; one deleted in System
  Settings returns at the next start unless the switch is off too. With Keep
  running on, Heya starts with only the icon. If Heya already runs, starting it
  at login leaves it as it is.
- Quit, SIGTERM, SIGINT and SIGHUP run the bounded shutdown in
  [architecture](architecture.md), hidden or not.

## Without a tray

Closing quits Heya while no tray shows its icon: no session bus, no tray
program, or Plasma without a System Tray widget. If the tray disappears while
Heya is hidden, or never appears after `--background`, the window returns after
20 seconds. A tray that restarts sooner gets the icon again. If the session bus
itself is lost, the icon stays away until the setting is switched off and on.

## Notifications

New messages notify through the desktop's notification service
(`org.freedesktop.Notifications`), from `src/linux_notifications.rs`. Which
messages notify, previews, bursts, unread counts and the summary for many
chats are shared with Windows (`src/notifications.rs`, described in
[windows.md](windows.md)). Settings → Notifications switches them off or
hides the chat name and text.

- Each chat has one notification, which news replaces. The rest of a burst
  replaces it with low urgency and no sound: GNOME Shell and Plasma add those
  to their notification list without a popup. Other services may show them.
- A click opens the chat and raises Heya with the activation token the
  service sends. Notifications live in the service only while Heya runs, so a
  click after quitting does nothing.
- Text is escaped when the service reads markup. One task on the
  application's runtime connects at the first notification; the UI thread
  only queues it. Without a service Heya notes it once on standard error and
  tries again at the next notification.

## How it works

The icon is a [StatusNotifierItem](https://www.freedesktop.org/wiki/Specifications/StatusNotifierItem/)
with a `com.canonical.dbusmenu` menu, on its own session-bus connection through
the zbus version Heya already uses. Plasma supports both; GNOME needs an
extension such as AppIndicator. One task on the application's runtime does all
D-Bus work. The UI thread only updates the wanted state, and the task acts on
the latest one, so bursts coalesce. Nothing is polled, except that a tray which
is present but does not answer is asked again every second. Until it answers,
an icon it already accepted counts as shown.

A tray counts as present when `org.kde.StatusNotifierWatcher` accepts the item
and reports a host. Plasma's watcher lives in kded and always reports one, so
there Heya also requires an `org.kde.StatusNotifierHost-*` name, which the
System Tray widget owns.

Wayland cannot hide a window, so Slint destroys it and creates another. Heya
clears the focus and held keys the old one never reported losing, and restores
the mode as at startup ([window state](window-state.md)). To raise a window
that is open behind others, the tray passes an activation token with the click.
winit accepts a token only while creating a window, and Slint passes none, so
`src/wayland_activation.rs` makes that one request on winit's connection. It
uses the `wayland-client` and `wayland-protocols` versions winit already locks.

X11 window managers forget a hidden window's mode, which Slint and winit still
remember, so Heya leaves it before hiding and asks again after showing. winit
cannot pass on the click's permission to focus there: KWin marks a window that
is open behind others for attention instead of raising it. Hiding a minimized
window needs a [small winit patch](../patches/README.md).

## Checks

```sh
cargo test --locked --bin heya tray
cargo test --locked --bin heya linux_notifications
HEYA_TEST_RENDERER=winit-skia-opengl scripts/ui-offscreen.sh --wayland-tray-check
HEYA_TEST_RENDERER=winit-skia-opengl scripts/ui-offscreen.sh --tray-check
```

The unit tests run the real item and menu against a synthetic tray on a private
bus: properties, pixels, clicks, menu, a tray that starts late, restarts,
leaves or is too busy to answer, Plasma's watcher without a widget, a lost bus, and the one-time
notification. The two offscreen checks (Python GObject and GTK 4 are needed)
drive the real program on a private headless KWin, on Wayland and Xwayland:
closing and reopening in each mode, a click while the window is covered, SIGTERM and Quit
while hidden, a restarted and a lost tray, and starting at login with a second
launch. They use the demo, or an empty profile with `--offline`, and never the
owner's account, desktop or tray. `HEYA_TEST_SCALE` sets the display scale.
