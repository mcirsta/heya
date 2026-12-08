#!/usr/bin/env python3
"""Check a bundled Heya without its window, in a disposable macOS session.

Starts the demo as macOS starts a login item, opens it again and quits it. It
uses synthetic data, registers no login item and needs no permission. It briefly
shows a window and a menu bar icon, so ask before running it on a working desktop.
"""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import time

# Launches with the event macOS sends to login items (keyAELaunchedAsLogInItem).
LAUNCH = """
ObjC.import('AppKit');
function run(argv) {
  const code = text => [...text].reduce((value, c) => value * 256 + c.charCodeAt(0), 0);
  const event = $.NSAppleEventDescriptor.appleEventWithEventClassEventIDTargetDescriptorReturnIDTransactionID(
    code('aevt'), code('oapp'), $(), -1, 0);
  event.setParamDescriptorForKeyword(
    $.NSAppleEventDescriptor.descriptorWithEnumCode(code('lgit')), code('prdt'));
  const options = $.NSWorkspaceOpenConfiguration.configuration;
  options.appleEvent = event;
  options.arguments = $(argv.slice(1));
  $.NSWorkspace.sharedWorkspace.openApplicationAtURLConfigurationCompletionHandler(
    $.NSURL.fileURLWithPath(argv[0]), options, $());
  $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(2));
}
"""
# Sizes of the process's ordinary windows on screen; no titles or pixels.
WINDOWS = """
ObjC.import('CoreGraphics');
function run(argv) {
  const list = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(1, 0)));
  return JSON.stringify(list.filter(w => w.kCGWindowOwnerPID == Number(argv[0])
    && w.kCGWindowLayer == 0).map(w => [w.kCGWindowBounds.Width, w.kCGWindowBounds.Height]));
}
"""
# The same request as Quit in the Dock.
QUIT = """
ObjC.import('AppKit');
function run(argv) {
  $.NSRunningApplication.runningApplicationWithProcessIdentifier(Number(argv[0])).terminate;
}
"""


def script(source, *arguments):
    return subprocess.run(
        ["/usr/bin/osascript", "-l", "JavaScript", "-e", source, *map(str, arguments)],
        check=True, capture_output=True, text=True, timeout=30).stdout.strip()


def windows(pid):
    return json.loads(script(WINDOWS, pid))


def wait(what, condition, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if value := condition():
            return value
        time.sleep(0.2)
    raise AssertionError(f"Timed out: {what}")


def check(bundle, trace):
    trace.unlink(missing_ok=True)
    binary = bundle / "Contents/MacOS/heya"

    def running():
        found = subprocess.run(["/usr/bin/pgrep", "-f", f"^{binary} "],
                               capture_output=True, text=True).stdout.split()
        return int(found[0]) if found else None

    def traced(marker):
        return trace.exists() and marker in trace.read_text()

    assert not running(), "Close the test bundle before starting the check"
    try:
        script(LAUNCH, bundle, "--demo", "--startup-trace", trace)
        pid = wait("login launch", running)
        wait("native window", lambda: traced("stage=native_window "))
        for _ in range(10):
            assert not windows(pid), "A login launch must not show the window"
            time.sleep(0.2)
        assert running() == pid, "Heya must keep running without its window"
        print("Login launch: running without a window.", flush=True)

        subprocess.run(["/usr/bin/open", "-a", str(bundle)], check=True, timeout=20)
        sizes = wait("window after opening Heya again", lambda: windows(pid))
        assert any(width >= 520 and height >= 480 for width, height in sizes), sizes
        assert running() == pid, "Opening again must reuse the running Heya"
        print("Opening again showed the window of the same process.", flush=True)

        script(QUIT, pid)
        wait("exit after Quit", lambda: not running())
        assert traced("stage=shutdown_finished ") and traced("stage=process_exit ok")
        print("Quit finished Heya's own shutdown.", flush=True)
    finally:
        if pid := running():
            subprocess.run(["/bin/kill", str(pid)])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--log-dir", required=True, type=Path)
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("This check needs a macOS desktop session.")
    directory = args.log_dir.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    check(args.bundle.resolve(strict=True), directory / "login-launch.log")


if __name__ == "__main__":
    main()
