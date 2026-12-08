#!/usr/bin/env python3
"""Check a bundled Heya without its window, in a disposable macOS session.

Starts the demo as macOS starts a login item, opens it again and quits it. It
uses synthetic data, registers no login item and needs no permission. It briefly
shows a window and a menu bar icon, so ask before running it on a working desktop.
"""
import argparse
from pathlib import Path
import subprocess
import sys
import tempfile
import time

# Compiled for the check: the osascript version failed on the Apple Silicon runner.
HELPER = r"""
#import <AppKit/AppKit.h>
int main(int argc, const char **argv) { @autoreleasepool {
    NSArray<NSString *> *arguments = NSProcessInfo.processInfo.arguments;
    if (argc < 3) return 2;
    NSString *action = arguments[1];
    if ([action isEqual:@"launch"]) {
        // The event macOS sends to login items.
        NSAppleEventDescriptor *event = [NSAppleEventDescriptor
            appleEventWithEventClass:kCoreEventClass eventID:kAEOpenApplication
            targetDescriptor:nil returnID:kAutoGenerateReturnID
            transactionID:kAnyTransactionID];
        [event setParamDescriptor:[NSAppleEventDescriptor
            descriptorWithEnumCode:keyAELaunchedAsLogInItem] forKeyword:keyAEPropData];
        NSWorkspaceOpenConfiguration *options = NSWorkspaceOpenConfiguration.configuration;
        options.appleEvent = event;
        options.arguments = [arguments subarrayWithRange:NSMakeRange(3, argc - 3)];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block int status = 1;
        [NSWorkspace.sharedWorkspace openApplicationAtURL:[NSURL fileURLWithPath:arguments[2]]
            configuration:options completionHandler:^(NSRunningApplication *app, NSError *error) {
                if (app) status = 0;
                else fprintf(stderr, "%s\n", error.description.UTF8String);
                dispatch_semaphore_signal(done);
            }];
        if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 20 * NSEC_PER_SEC))) {
            fprintf(stderr, "Launch Services did not answer\n");
            return 1;
        }
        return status;
    }
    pid_t pid = arguments[2].intValue;
    if ([action isEqual:@"windows"]) {
        // Sizes of the process's ordinary windows on screen; no titles or pixels.
        NSArray *list = CFBridgingRelease(CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly, kCGNullWindowID));
        if (!list) { fprintf(stderr, "No window list\n"); return 1; }
        for (NSDictionary *window in list) {
            if ([window[(id)kCGWindowOwnerPID] intValue] != pid
                || [window[(id)kCGWindowLayer] intValue] != 0) continue;
            NSDictionary *bounds = window[(id)kCGWindowBounds];
            printf("%d %d\n", [bounds[@"Width"] intValue], [bounds[@"Height"] intValue]);
        }
        return 0;
    }
    if ([action isEqual:@"quit"]) {
        // The same request as Quit in the Dock.
        if ([[NSRunningApplication runningApplicationWithProcessIdentifier:pid] terminate]) return 0;
        fprintf(stderr, "The quit request was not sent\n");
        return 1;
    }
    return 2;
} }
"""


def run(*command, **options):
    result = subprocess.run(list(map(str, command)), capture_output=True, text=True, **options)
    assert result.returncode == 0, f"{command[:2]} failed: {result.stderr.strip()}"
    return result.stdout


def windows(helper, pid):
    return [tuple(map(int, line.split()))
            for line in run(helper, "windows", pid, timeout=30).splitlines()]


def wait(what, condition, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if value := condition():
            return value
        time.sleep(0.2)
    raise AssertionError(f"Timed out: {what}")


def check(helper, bundle, trace):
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
        run(helper, "launch", bundle, "--demo", "--startup-trace", trace, timeout=30)
        pid = wait("login launch", running)
        wait("native window", lambda: traced("stage=native_window "))
        for _ in range(10):
            assert not windows(helper, pid), "A login launch must not show the window"
            time.sleep(0.2)
        assert running() == pid, "Heya must keep running without its window"
        print("Login launch: running without a window.", flush=True)

        subprocess.run(["/usr/bin/open", "-a", str(bundle)], check=True, timeout=20)
        sizes = wait("window after opening Heya again", lambda: windows(helper, pid))
        assert any(width >= 520 and height >= 480 for width, height in sizes), sizes
        assert running() == pid, "Opening again must reuse the running Heya"
        print("Opening again showed the window of the same process.", flush=True)

        run(helper, "quit", pid, timeout=30)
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
    with tempfile.TemporaryDirectory() as build:
        helper = Path(build) / "helper"
        run("/usr/bin/xcrun", "clang", "-fobjc-arc", "-Wall", "-Werror", "-framework", "AppKit",
            "-x", "objective-c", "-", "-o", helper, input=HELPER, timeout=120)
        check(helper, args.bundle.resolve(strict=True), directory / "login-launch.log")


if __name__ == "__main__":
    main()
