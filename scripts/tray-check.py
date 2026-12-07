#!/usr/bin/env python3
"""Heya in a synthetic system tray; invoked by ui-offscreen.sh on a private bus/display.

Closing hides the window, the icon or a second launch brings it back in its
former mode, Quit and SIGTERM shut down cleanly, and Heya never stays hidden
without a tray. No account is opened and nothing connects.
"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

import gi

gi.require_version('Gio', '2.0')
from gi.repository import Gio, GLib

binary, protocol = sys.argv[1:3]
runtime = Path(os.environ['XDG_RUNTIME_DIR'])
assert runtime.parent.name.startswith('heya-offscreen.')
assert os.environ.get('DBUS_SESSION_BUS_ADDRESS')
state_file = runtime / 'synthetic-window-state.json'
env = dict(
    os.environ, HOME=str(runtime), LIBGL_ALWAYS_SOFTWARE='1',
    HEYA_TEST_WINDOW_STATE=str(state_file),
    SLINT_BACKEND=os.environ.get('HEYA_TEST_RENDERER', 'winit-skia-software'),
    QT_LOGGING_RULES='kwin_scripting.debug=true', QT_FORCE_STDERR_LOGGING='1',
    WAYLAND_DISPLAY='heya-tray-test')
env.pop('DISPLAY', None)
compositor = ['kwin_wayland', '--virtual', '--width', '1600', '--height', '1100',
              '--scale', os.environ.get('HEYA_TEST_SCALE', '1'),
              '--socket', env['WAYLAND_DISPLAY'], '--no-lockscreen',
              '--no-global-shortcuts', '--no-kactivities']
if protocol == 'x11':
    helper = runtime / 'capture-display.py'
    helper.write_text('#!/usr/bin/env python3\nimport json,os,pathlib\npathlib.Path(__file__).with_name("display.json").write_text(json.dumps({k:os.environ[k] for k in ("DISPLAY","XAUTHORITY") if k in os.environ}))\n')
    helper.chmod(0o700)
    compositor += ['--xwayland', str(helper)]
log_path = runtime / 'window-manager.log'
log = log_path.open('w')
wm = subprocess.Popen(compositor, stdout=log, stderr=log,
                      env=dict(env, QT_QPA_PLATFORM='offscreen'))
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
context = GLib.MainContext.default()
children = []
sequence = 0


def until(what, test, seconds=12):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        while context.iteration(False):
            pass
        result = test()
        if result:
            return result
        time.sleep(.05)
    raise AssertionError(f'timed out: {what}')


def pause(seconds):
    """Waits while the synthetic tray keeps answering."""
    deadline = time.monotonic() + seconds
    until('the pause ends', lambda: time.monotonic() >= deadline, seconds + 5)


class Tray:
    """The watcher and panel: one name that applications register with."""
    XML = '''<node><interface name="org.kde.StatusNotifierWatcher">
      <method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method>
      <property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
    </interface></node>'''

    def __init__(self):
        self.items = []
        info = Gio.DBusNodeInfo.new_for_xml(self.XML).interfaces[0]
        self.object = bus.register_object(
            '/StatusNotifierWatcher', info, self.call,
            lambda *_: GLib.Variant('b', True), None)
        self.name = Gio.bus_own_name_on_connection(
            bus, 'org.kde.StatusNotifierWatcher', Gio.BusNameOwnerFlags.NONE, None, None)

    def call(self, _bus, _sender, _path, _interface, _method, parameters, invocation):
        self.items.append(parameters[0])
        invocation.return_value(None)

    def item(self, pid):
        name = f'org.kde.StatusNotifierItem-{pid}-1'
        return until('the icon registers', lambda: name in self.items and name)

    def stop(self):
        Gio.bus_unown_name(self.name)
        bus.unregister_object(self.object)


def call(item, path, interface, method, arguments=None):
    # Asynchronous, so a registration can be answered while waiting.
    done = []
    bus.call(item, path, interface, method, arguments, None, Gio.DBusCallFlags.NONE, 5000,
             None, lambda _bus, result: done.append(bus.call_finish(result)))
    return until(method, lambda: done)[0]


def click(item, token=None):
    interface = 'org.kde.StatusNotifierItem'
    if token:
        call(item, '/StatusNotifierItem', interface, 'ProvideXdgActivationToken',
             GLib.Variant('(s)', (token,)))
    call(item, '/StatusNotifierItem', interface, 'Activate', GLib.Variant('(ii)', (5, 5)))


def choose(item, label):
    menu = 'com.canonical.dbusmenu'
    layout = call(item, '/MenuBar', menu, 'GetLayout', GLib.Variant('(iias)', (0, -1, [])))
    entries = layout.unpack()[1][2]
    number = next(entry[0] for entry in entries if entry[1].get('label') == label)
    call(item, '/MenuBar', menu, 'Event',
         GLib.Variant('(isvu)', (number, 'clicked', GLib.Variant('i', 0), 0)))


def kwin(*args):
    return subprocess.check_output(['qdbus6', 'org.kde.KWin', *args], text=True, env=env,
                                   stderr=subprocess.DEVNULL).strip()


def script(pid, action=''):
    """Runs `action` on the process's window `w` and returns its state, or None."""
    global sequence
    sequence += 1
    marker = f'HEYA_TRAY_{sequence}:'
    path = runtime / 'query-window.js'
    path.write_text(f'''let found = null;
for (const w of workspace.windowList()) {{
  if (w.pid !== {pid} || !w.normalWindow) continue;
  {action};
  const r = w.frameGeometry;
  found = {{size: [r.width, r.height], max: w.maximizeMode, full: w.fullScreen,
           active: workspace.activeWindow === w, attention: w.demandsAttention}};
}}
console.warn({json.dumps(marker)} + JSON.stringify(found));''')
    number = kwin('/Scripting', 'org.kde.kwin.Scripting.loadScript', str(path), 'heya-tray-check')
    try:
        kwin(f'/Scripting/Script{number}', 'org.kde.kwin.Script.run')
        for _ in range(50):
            for line in reversed(log_path.read_text(errors='replace').splitlines()):
                if marker in line:
                    return json.loads(line.split(marker, 1)[1])
            time.sleep(.02)
        raise AssertionError('the compositor script did not answer')
    finally:
        kwin('/Scripting', 'org.kde.kwin.Scripting.unloadScript', 'heya-tray-check')


def window(child, test=lambda _: True, seconds=12):
    def check():
        assert child.poll() is None, f'Heya exited with {child.returncode}'
        state = script(child.pid)
        return state if state and test(state) else None
    state = until('the window reaches its state', check, seconds)
    pause(.3)  # Let the resize settle, as in window-state-check.py.
    return state


def hidden(child):
    def check():
        assert child.poll() is None, f'Heya exited with {child.returncode}'
        return script(child.pid) is None
    until('the window hides', check)


def launch(*args):
    output = (runtime / f'heya-{len(children)}.log').open('w')
    child = subprocess.Popen([binary, *args], env=env, stdout=output, stderr=output)
    output.close()
    children.append(child)
    return child


def exits(child, seconds=12):
    until('Heya exits', lambda: child.poll() is not None, seconds)
    assert child.returncode == 0, child.returncode


def similar(a, b):
    return abs(a[0] - b[0]) <= 2 and abs(a[1] - b[1]) <= 2


# Another application's window. GTK's launch context mints the same token that
# a panel hands over with a click.
OTHER = '''
import gi, sys
gi.require_version("Gtk", "4.0")
from gi.repository import Gio, GLib, Gtk
def token(window):
    info = Gio.AppInfo.create_from_commandline("true", "Synthetic", Gio.AppInfoCreateFlags.SUPPORTS_STARTUP_NOTIFICATION)
    print(window.get_display().get_app_launch_context().get_startup_notify_id(info, []) or "", flush=True)
Gtk.init()
window = Gtk.Window(title="Other", default_width=500, default_height=400)
window.present()
GLib.io_add_watch(sys.stdin, GLib.IO_IN, lambda *_: sys.stdin.readline() and token(window) or True)
GLib.MainLoop().run()
'''

try:
    until('the compositor starts', lambda: subprocess.run(
        ['qdbus6', 'org.kde.KWin', '/Scripting'], env=env, capture_output=True).returncode == 0)
    if protocol == 'x11':
        display = runtime / 'display.json'
        until('Xwayland starts', display.exists)
        time.sleep(.2)
        env.update(json.loads(display.read_text()))
        env.pop('WAYLAND_DISPLAY')
    demo = ('--demo', '--demo-chat', '7')

    # Without a tray, closing quits as before.
    child = launch(*demo)
    window(child)
    script(child.pid, 'w.closeWindow()')
    exits(child)

    tray = Tray()
    child = launch(*demo)
    item = tray.item(child.pid)
    window(child)
    script(child.pid, 'w.setMaximize(false, false); w.frameGeometry = {x: 130, y: 90, width: 960, height: 740}')
    before = window(child, lambda w: similar(w['size'], (960, 740)))
    for _ in range(3):
        script(child.pid, 'w.closeWindow()')
        hidden(child)
        click(item)
        after = window(child, lambda w: w['active'])
        assert similar(before['size'], after['size']), (before, after)
    script(child.pid, 'w.setMaximize(true, true)')
    window(child, lambda w: w['max'] == 3)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    click(item)
    window(child, lambda w: w['max'] == 3 and w['active'])
    script(child.pid, 'w.setMaximize(false, false)')
    window(child, lambda w: w['max'] == 0 and similar(w['size'], before['size']))
    script(child.pid, 'w.fullScreen = true')
    window(child, lambda w: w['full'])
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    click(item)
    window(child, lambda w: w['full'])
    script(child.pid, 'w.fullScreen = false')
    window(child, lambda w: not w['full'] and similar(w['size'], before['size']))
    # A minimized window that is closed returns visibly.
    script(child.pid, 'w.minimized = true; w.closeWindow()')
    hidden(child)
    click(item)
    window(child, lambda w: w['active'])
    print('Tray: closing hides; a click restores size, maximized and fullscreen', flush=True)

    # A click raises an open window that is behind another.
    other = subprocess.Popen([sys.executable, '-c', OTHER], env=dict(env, GTK_A11Y='none'), text=True,
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    children.append(other)
    window(other, lambda w: w['active'])
    assert not script(child.pid)['active']
    other.stdin.write('token\n')
    other.stdin.flush()
    click(item, other.stdout.readline().strip())
    if protocol == 'x11':
        # winit cannot pass the click's permission on, so KWin only marks it.
        window(child, lambda w: w['attention'])
        print('Tray: a click marks an open window for attention', flush=True)
    else:
        window(child, lambda w: w['active'])
        print('Tray: a click raises an open window', flush=True)
    other.kill()

    # SIGTERM while hidden: clean exit, keeping the mode the window closed in.
    script(child.pid, 'w.setMaximize(true, true)')
    window(child, lambda w: w['max'] == 3)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    child.send_signal(signal.SIGTERM)
    exits(child)
    saved = json.loads(state_file.read_text())
    assert saved['maximized'] and not saved['fullscreen'], saved
    child = launch(*demo)
    item = tray.item(child.pid)
    window(child, lambda w: w['max'] == 3)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    choose(item, 'Quit Heya')
    exits(child)
    print('Tray: SIGTERM and Quit exit cleanly while hidden', flush=True)

    # The tray restarts while Heya is hidden, then goes for good.
    child = launch(*demo)
    tray.item(child.pid)
    window(child)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    tray.stop()
    pause(1)
    tray = Tray()
    click(tray.item(child.pid))
    window(child)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    tray.stop()
    window(child, seconds=30)
    script(child.pid, 'w.closeWindow()')
    exits(child)
    print('Tray: the icon survives a restart; the window returns without a tray', flush=True)

    # The ordinary application without an account, started at login.
    config = Path(os.environ['XDG_CONFIG_HOME'])
    (config / 'heya').mkdir(exist_ok=True)
    (config / 'heya/settings.json').write_text(json.dumps(
        {'start_at_login': True, 'connect_automatically': False}))
    tray = Tray()
    child = launch('--offline', '--background')
    item = tray.item(child.pid)
    pause(2)
    assert script(child.pid) is None, 'starting at login opens no window'
    entry = until('the login entry', lambda: next((config / 'autostart').glob('*.desktop'), None))
    assert f'{os.path.realpath(binary)} --background' in entry.read_text()
    second = launch('--offline', '--background')
    exits(second)
    pause(.5)
    assert script(child.pid) is None, 'a second start at login leaves Heya hidden'
    second = launch('--offline')
    exits(second)
    window(child)
    script(child.pid, 'w.closeWindow()')
    hidden(child)
    second = launch('--offline')
    exits(second)
    window(child)
    choose(item, 'Quit Heya')
    exits(child, 40)
    print('Tray: starts hidden at login; a second launch shows the window', flush=True)

    # Started at login on a desktop without a tray: the window appears.
    tray.stop()
    child = launch('--offline', '--background')
    window(child, seconds=35)
    script(child.pid, 'w.closeWindow()')
    exits(child, 40)
    print(f'Tray check ({protocol}) passed', flush=True)
except Exception:
    print('synthetic diagnostics:', log_path.read_text(errors='replace')[-1500:], flush=True)
    for path in sorted(runtime.glob('heya-*.log'))[-3:]:
        print(path.name, path.read_text(errors='replace')[-1500:], flush=True)
    raise
finally:
    for child in children:
        if child.poll() is None:
            child.kill()
            child.wait()
    wm.terminate()
    try:
        wm.wait(timeout=5)
    except subprocess.TimeoutExpired:
        wm.kill()
        wm.wait()
    log.close()
