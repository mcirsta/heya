#!/usr/bin/env python3
"""Real WM_DELETE_WINDOW, termination-signal and process-exit check.

Run via ui-offscreen.sh only. SIGTERM, SIGINT and SIGHUP must take the same
bounded shutdown as closing the window, including before the event loop starts.
"""
import os
import ctypes
import ctypes.util
import json
import signal
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def request_close(window):
    # Xvfb has no window manager to handle xdotool windowquit's _NET_CLOSE_WINDOW
    # request. Deliver WM_DELETE_WINDOW directly to the client instead.
    class Data(ctypes.Union):
        _fields_ = [("bytes", ctypes.c_char * 20), ("longs", ctypes.c_long * 5)]

    class ClientMessage(ctypes.Structure):
        _fields_ = [
            ("type", ctypes.c_int), ("serial", ctypes.c_ulong),
            ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
            ("window", ctypes.c_ulong), ("message_type", ctypes.c_ulong),
            ("format", ctypes.c_int), ("data", Data),
        ]

    class Event(ctypes.Union):
        _fields_ = [("client", ClientMessage), ("pad", ctypes.c_long * 24)]

    x11 = ctypes.CDLL(ctypes.util.find_library("X11"))
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XInternAtom.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int]
    x11.XInternAtom.restype = ctypes.c_ulong
    x11.XSendEvent.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_long, ctypes.POINTER(Event)]
    x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    display = x11.XOpenDisplay(None)
    if not display:
        raise RuntimeError("Cannot open the private test display")
    try:
        event = Event()
        event.client.type = 33  # ClientMessage
        event.client.display = display
        event.client.window = int(window)
        event.client.message_type = x11.XInternAtom(display, b"WM_PROTOCOLS", False)
        event.client.format = 32
        event.client.data.longs[0] = x11.XInternAtom(display, b"WM_DELETE_WINDOW", False)
        if not x11.XSendEvent(display, int(window), False, 0, ctypes.byref(event)):
            raise RuntimeError("Cannot send the native close request")
        x11.XSync(display, False)
    finally:
        x11.XCloseDisplay(display)

def check_output(output, how):
    assert "Heya shutdown: finished" in output, output
    assert "shutdown was interrupted" not in output, output
    assert "did not finish" not in output, output
    assert "could not be saved" not in output, output
    if how != "close":
        assert f"received {how}; shutting down" in output, output
        assert "again; stopping" not in output, output


def early_signal(binary, env):
    """SIGTERM after the handlers exist but before the event loop runs."""
    with tempfile.TemporaryDirectory(prefix="heya-early-signal-") as directory, \
            tempfile.TemporaryFile(mode="w+") as log:
        trace = Path(directory) / "trace.log"
        args = [binary, "--demo", "--size", "800x600", "--startup-trace", str(trace)]
        proc = subprocess.Popen(args, stdout=log, stderr=log, env=env)
        try:
            deadline = time.monotonic() + 15
            while "stage=presentation_attach begin" not in (trace.read_text() if trace.exists() else ""):
                assert proc.poll() is None, "Heya exited before the early signal"
                assert time.monotonic() < deadline, "startup did not reach presentation_attach"
                time.sleep(0.005)
            proc.send_signal(signal.SIGTERM)
            code = proc.wait(timeout=10)
            log.seek(0)
            output = log.read()
            assert code == 0, f"exit {code}: {output}"
            check_output(output, "SIGTERM")
            assert "stage=shutdown_finished " in trace.read_text()
            print("early SIGTERM: bounded shutdown before the event loop", flush=True)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def main():
    # The no-session startup case exercises the real live service wiring, but must
    # never see the owner's account, keyring or desktop. The wrapper isolates all
    # of these before starting this script.
    data = Path(os.environ.get("XDG_DATA_HOME", "/"))
    assert data.parent.name.startswith("heya-offscreen.")
    assert not os.environ.get("DBUS_SESSION_BUS_ADDRESS")
    assert not os.environ.get("WAYLAND_DISPLAY")
    assert not list(data.rglob("*.db"))
    child_env = os.environ.copy()
    # Explicitly reject D-Bus autolaunch too, including in a regressed startup.
    child_env["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={os.environ['XDG_RUNTIME_DIR']}/no-keyring-bus"

    cases = [("demo", 0, "close"), ("startup", 0, "close"), ("manual", 0.5, "close"),
             ("demo", 0.5, "close"), ("startup", 0.5, "close"),
             ("demo", 0.5, "SIGTERM"), ("startup", 0.5, "SIGTERM"),
             ("demo", 0.5, "SIGINT"), ("demo", 0.5, "SIGHUP")]
    for mode, delay, how in cases:
        if mode == "manual":
            # A saved-session marker would normally trigger vault access. With
            # automatic connection off, even the session lock stays unopened.
            profile = data / "heya" / "default-v2"
            profile.mkdir(parents=True)
            marker = profile / "session.db"
            marker.write_bytes(b"Synthetic unopened session")
            settings = Path(os.environ["XDG_CONFIG_HOME"]) / "heya" / "settings.json"
            settings.parent.mkdir(parents=True, exist_ok=True)
            settings.write_text(json.dumps({"connect_automatically": False}))
        args = [sys.argv[1], "--size", "800x600"]
        if mode == "demo":
            args += ["--demo", "--demo-chat", "10"]
        with tempfile.TemporaryFile(mode="w+") as log:
            proc = subprocess.Popen(args, stdout=log, stderr=log, env=child_env)
            try:
                window = subprocess.check_output(
                    ["xdotool", "search", "--sync", "--onlyvisible", "--pid", str(proc.pid), "--name", "^Heya"],
                    timeout=15, text=True,
                ).splitlines()[0]
                time.sleep(delay)
                # Startup, including opening the audio demo, must not reserve a
                # playback thread. Only an explicit Play with ready bytes starts it.
                audio_threads = []
                for task in Path(f"/proc/{proc.pid}/task").glob("*/comm"):
                    try:
                        if task.read_text().strip() in {"heya-audio", "heya-prepare", "heya-upload", "heya-upload-io"}:
                            audio_threads.append(task.parent.name)
                    except FileNotFoundError:
                        pass  # Unrelated short-lived worker exited during enumeration.
                assert not audio_threads, f"idle startup created media threads: {audio_threads}"
                started = time.monotonic()
                if how == "close":
                    request_close(window)
                else:
                    proc.send_signal(getattr(signal, how))
                code = proc.wait(timeout=3)
                elapsed = (time.monotonic() - started) * 1000
                log.seek(0)
                output = log.read()
                assert code == 0, f"exit {code}: {output}"
                check_output(output, how)
                if mode == "manual":
                    assert "Heya connection:" not in output, output
                    assert marker.read_bytes() == b"Synthetic unopened session"
                    assert not (profile / "session.lock").exists(), "manual startup opened storage"
                    marker.unlink()
                    settings.unlink()
                print(f"{mode}: no idle media thread; {how} exited in {elapsed:.0f} ms", flush=True)
            except Exception:
                log.seek(0)
                print(log.read(), file=sys.stderr, flush=True)
                raise
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=3)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
    early_signal(sys.argv[1], child_env)
    assert not list(data.rglob("*.db")), "startup check must not create an account"


if __name__ == "__main__":
    main()
