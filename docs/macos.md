# macOS development

macOS uses Apple platform services wherever an integration is available. The
application remains Rust with Slint's custom interface. Slint/Winit provides
AppKit windows, native text-input/clipboard integration and accessibility; Skia
uses Metal. This does not turn the custom Slint controls into AppKit widgets.

## Build

Testing bundles target macOS 15 or newer. Install Apple's Command Line Tools (`xcode-select --install`) and Rust 1.99 or
newer from [rustup](https://rustup.rs), and [CMake](https://cmake.org/download/),
which builds the WhatsApp SDK's Opus codec. CMake must be on `PATH`, or `CMAKE`
must name its executable (`/Applications/CMake.app/Contents/bin/cmake`). Full Xcode, Homebrew, GStreamer, GTK,
Poppler and X11 are not required for the macOS runtime.

```sh
python3 scripts/check_environment.py
cargo build --release --locked
target/release/heya
```

Normal startup resumes a saved session or presents the connection screen.
`target/release/heya --demo` uses synthetic data without opening an account.
Use `scripts/build-macos.sh` to build a local `target/macos/Heya.app` bundle.
This is an ad-hoc-signed development app, not a notarized distribution. Use this
bundle for microphone recording and video calls: its Info.plist contains the
microphone and camera permission descriptions. The unbundled Cargo executable
cannot request those permissions. Video calls use AVFoundation capture and
VideoToolbox H.264 encoding/decoding; they do not add a GStreamer dependency.

An ad hoc signature is the binary's hash, so macOS treats every rebuild as a new
app: it asks for the login password before the build reads the key an earlier
build saved, and asks again for microphone and camera access. To keep both
across rebuilds, create a self-signed code-signing certificate once: in Keychain
Access choose **Certificate Assistant → Create a Certificate…**, name it
`Heya Local Signing`, Identity Type **Self Signed Root**, Certificate Type
**Code Signing**. The build script signs with it when present (without a
timestamp server); `HEYA_SIGN_IDENTITY` names another identity, and
`HEYA_SIGN_IDENTITY=-` forces ad hoc. The first build signed this way is still
new to macOS and prompts once more; the first signing may also ask to use the
certificate's key (choose **Always Allow**). CI and published DMGs stay ad hoc.

Install the bundle in Applications to make it available to macOS as a handler
for `whatsapp:` links. macOS can open Heya or deliver the link to its running
window. Choose **Settings → System → WhatsApp links → Make default** in Heya
to change the macOS default for this scheme. CI uses Launch Services to deliver
two synthetic links to the packaged app, first with it closed and then in that
same process. The check targets the bundle by path and uses demo mode. A
browser's permission prompt is outside this check.

## Testing release

[Download v0.1.0-alpha.9](https://github.com/mcirsta/heya/releases/tag/v0.1.0-alpha.9)
for Macs running macOS 15 or newer: `macos-arm64` for M1 and later, `macos-x86_64`
for Intel (from alpha.8). Both are generic builds without CPU-specific flags, and
need neither Rosetta nor a Rust installation on the tester's Mac. See the [testing notes](releases/v0.1.0-alpha.9.md) for first launch,
pairing and checks. This beta is ad hoc signed and not notarized; a Developer ID
certificate is not configured.

On an Apple Silicon development machine, build and package with the command
below. On an Intel one use `x86_64-apple-darwin`; the results then have `x86_64`
in their names.

```sh
scripts/build-macos.sh --target aarch64-apple-darwin --package
```

The result is `target/macos-arm64/Heya.app`, plus a DMG and SHA-256 file under
`target/dist/`. The build script sets the deployment target to 15.0 throughout
the build, verifies the executable architecture and system-library dependencies,
and signs and checks the bundle. The default invocation still builds the host
architecture at `target/macos/Heya.app`. Older deployment targets are development
experiments, not supported by this release.

The macOS workflow runs native formatting, lint, synthetic tests, a check
without the Linux media feature, a generated-image native H.264 loopback and
packaged-helper checks on GitHub's macOS 15 Apple Silicon and Intel runners. It never opens an account,
camera or microphone. To check a local bundle with
real output hardware but zero app volume, explicitly run:

```sh
python3 scripts/check-macos-bundle.py target/macos-arm64/Heya.app --native-output
```

Pull requests and manual workflow runs produce testing artifacts without
publishing. For pushes to main, the macOS workflow starts after the
Linux workflow succeeds. It publishes a new `-alpha.*` package
version as a GitHub prerelease, with its matching notes from `docs/releases/`.
If only one chip's build passes, that one is published; re-running the other adds
it while the same commit is still main.
The Windows package workflow adds its x64 and Arm64 installers to the same
prerelease (`scripts/publish-testing-release.sh`). Existing assets are never
replaced. Bump Cargo.toml and
Cargo.lock together and add matching versioned notes for the next test release.

## Saved encryption key

Heya stores one random master key in one native Keychain item (`org.heya.Heya`,
account `master-v1`). It reads that item once to open both databases; separate
session and archive keys are derived with HKDF-SHA256. Linux uses the same
single-item design through Secret Service. Choosing **Always Allow** authorizes
that build to reopen its saved data. An ad-hoc-signed rebuild can require
authorization again, but session and archive access no longer cause two prompts.

This pre-release change starts a fresh `default-v2` data profile. Scan the QR
code again; existing `default` data and the former `session-v1`/`archive-v1`
keyring entries are left untouched and are not migrated or accessed.

## Native integrations

| Service | macOS implementation |
| --- | --- |
| Windowing, input, clipboard, accessibility | AppKit through Winit/Slint |
| Rendering | Skia over Metal, with Skia CPU rasterization as the software fallback |
| Fonts | System interface font by default, Apple Color Emoji |
| Keyboard shortcuts | Command for app actions, copy and send; Slint normalizes Command to its logical Control modifier |
| Archive encryption key | Apple Keychain through keyring's `apple-native` backend |
| Open/save/folder dialogs | Asynchronous NSOpenPanel/NSSavePanel sheets on the main thread |
| PDF thumbnail generation | CoreGraphics/Quartz and ImageIO in a disposable, [sandboxed](#pdf-helper-sandbox) helper process |
| URLs | Native system browser dispatch through webbrowser and AppKit handling of incoming `whatsapp:` links |
| App data and Downloads paths | Standard macOS locations through directories |
| Audio playback | Core Audio output queues, including Ogg/Opus from memory |
| Voice recording | Core Audio input queues and AudioToolbox Opus encoding |
| Video playback | Pending |
| Running without a window | NSStatusItem menu bar icon, Dock reopening |
| Start at login | Login Items through SMAppService |

GStreamer dependencies and their implementations are gated to Linux, including
when the default feature is enabled on macOS. No Mac GStreamer installation is
needed. Linux retains GStreamer audio, desktop portals, Secret Service,
sandboxed Poppler PDF previews and Skia's Vulkan/OpenGL renderers. Apple-specific
dependencies, service implementations, fonts and layout adjustments are scoped
to macOS; shared application features continue to support both platforms.
SQLCipher and the WhatsApp protocol implementation remain shared application
dependencies. Apple's ordinary SQLite cannot replace SQLCipher without losing
the encrypted archive; macOS uses Apple CommonCrypto for its encryption. Linux retains bundled OpenSSL.

On macOS, Slint's separate software renderer is not enabled in production.
Skia's built-in CPU surface remains enabled: if Metal initialization fails,
Slint falls back to it and presents CPU-rendered pixels through CoreGraphics
and Core Animation. This path needs no application Metal/OpenGL/Vulkan context.
To explicitly select it, run:

```sh
SLINT_BACKEND=winit-skia-software /Applications/Heya.app/Contents/MacOS/heya
```

An offscreen test renders the actual app through Skia's CPU surface at three
sizes, without creating a native window or graphics device. This verifies CPU
rasterization and resizing; the automatic fallback order and macOS bitmap
presentation are checked against the pinned Slint/softbuffer sources. It does
not simulate a physical driver failure or prove recovery from a GPU failure
after startup. Linux's existing renderer features are unchanged.

### Menu bar icon and Start at login

`src/macos_tray.rs` and `src/platform/macos_tray.m` provide what the
[Linux](linux-tray.md) and [Windows](windows.md) tray icons do; `src/tray.rs`
holds the shared states, drawing, menu and commands.

- With Settings → System → **Keep running when the window closes** on, Heya's
  icon is in the menu bar, with the unread-chat count and grey while not
  connected. Its menu has **Open Heya**, **Pause notifications**, **Export
  logs…** and **Quit Heya**. It is on by default,
  but a settings file saved by an earlier macOS version keeps it off.
- Closing the window then hides it. Heya stays connected and in the Dock, so
  there is no first-time notice. The Dock icon, the menu, opening Heya again, a
  WhatsApp link or an incoming call brings the window back. App Nap is held off
  while the window is hidden; the Mac can still sleep.
- Hiding a full-screen window would leave its empty space behind, so it leaves
  full screen first and returns at its normal size.
- ⌘Q and Quit in the Dock end the event loop and run Heya's bounded shutdown.
  Previously AppKit ended the process without it. Logging out, restarting and
  shutting down still do, because refusing would cancel them.
- **Start at login** is off by default, unavailable in the demo and needs macOS
  13 and the app bundle. It adds Heya to System Settings → General → Login Items.
  If the item is turned off there it stays off, and Settings says so. Heya
  removes it only when the switch is turned off. At login Heya starts without
  its window if it keeps running. macOS passes no arguments to a login item; the
  launch event identifies it, and Heya reads that before winit creates the window.

`scripts/check-macos-tray.py` starts the packaged demo with that event, opens it
again and quits it; the macOS workflow runs it. It registers no login item.
It passed on Intel macOS 15.8.3 with a debug bundle. Closing the window, full
screen, the icon's look and menu, and a real login item are not yet checked.

### Notifications

`src/macos_notifications.rs` and `src/platform/macos_notifications.m` show
new messages through Apple's UserNotifications framework. Which messages
notify, previews, bursts, unread counts and the summary for many chats are
shared with the other platforms (`src/notifications.rs`, described in
[windows.md](windows.md)).

- macOS asks once whether Heya may notify, when the live window opens;
  System Settings → Notifications → Heya changes the answer. Only the app
  bundle can notify: a bare executable, such as a test or `cargo run`, shows
  nothing and never asks.
- Each chat has one notification, which news replaces. From macOS 12 the rest
  of a burst is passive: it goes to the notification list without a banner
  or sound. On macOS 11 it shows a banner again.
- While Heya is in front, news from other chats still shows a banner.
- A click opens the chat and brings Heya forward. A click after Heya has quit
  launches it; the click is watched for before the window exists, and the
  chat opens once the chat list shows.
- The startup log's `media_permission`, `call_setup`, `call_setup_failed` and
  `call_ended` lines record permission answers, timings and fixed error categories
  for calls, never who was called.
- The startup log's `stage=notifications` line records whether macOS allows
  them and Apple's error code, 0 for none. Error 1 means not allowed, whether
  the user declined or macOS refused the build.
- Builds are ad-hoc signed. macOS normally shows notifications for such a
  bundle, but this has not been checked on a Mac yet, nor have clicks.

### GUI startup diagnostics

Normal macOS launches now write a small `startup-<timestamp>-<pid>.log` under
`~/Library/Logs/Heya`, including launches from Finder. In Finder use **Go → Go to
Folder** and enter that directory. Keep both logs if startup made a software
retry. The five newest startup logs are retained, at most 64 KiB each.
Settings → About → **Export logs** (also on Windows) asks where to save them as one
ZIP file. **Export logs…** in the menu bar icon's menu does the same if the window
does not appear; it needs "Keep running when the window closes" on. The ZIP holds
only these logs, not macOS crash reports. No log
writer, watchdog or monitoring thread is created.

The checkpoints include app version, executable architecture, macOS version,
Mac model/CPU, main-thread status, backend selection, emoji/font probing,
preferences, wallpaper decoding, component creation, window showing, presenter
attachment and entry into the native event loop. Slint's Skia surface fallback
errors are captured during startup; general toolkit debug output is excluded.
Native-window size/scale and
the first redraw's request/return are recorded separately. A Dock icon alone
does not establish any of these later steps. `window_report`
lines follow the window from the start of the event loop until macOS shows it, for
up to a minute: one for each change, and one at 1, 5, 15 and 60 s if nothing did.
`window_shown after_ms=` ends them. Each gives:

- `renderer=gpu-metal` with the GPU's name, or `renderer=cpu`;
- AppKit's view: alpha, occlusion, visible, minimized, active space, and whether
  Heya is active or hidden;
- the window server's view: `server_onscreen`, `server_alpha`, how many windows lie
  over Heya's (`windows_over`) and the most one of them covers (`largest_cover`),
  without naming any application;
- `display_asleep`, `session_locked` and `session_on_console`.

Up to alpha.7 wgpu refused the frame Slint draws before showing a window, so Slint
kept the window at alpha 0 until macOS reported it visible and a later frame
succeeded. `vendor/wgpu-hal` now has wgpu's fix. On an Intel iMac with macOS 15 a
fully transparent window was still reported visible unless other windows covered
it, so there the bug alone did not hide a window for good. Why an M4 Mac showed only
the Dock icon is not proven: no log of a failed start exists. Heya can also open
behind other windows when macOS does not activate it; that is separate.
The log excludes account data,
message content, QR payloads, arbitrary command-line arguments and panic payloads.
GUI initialization errors include their platform error; panics record the last
stage and source line/column. Rust panics still use the ordinary stderr hook,
and native crashes still need their macOS `.ips` crash report.

For backend selection, component creation or synchronous window-show errors,
an ordinary macOS launch makes one fresh-process attempt with Skia CPU rendering,
before attaching account services. Slint's own Metal-to-CPU surface fallback is
unchanged. An explicit `SLINT_BACKEND` or `--software-rendering` prevents another
automatic attempt. After entering the event loop, native errors are logged and
the app shuts down normally; account services are never blindly restarted.
Two finite startup callbacks can re-show a native window if it is invisible
before the first redraw. They do not undo minimization. A native call that hangs
cannot be interrupted by an event-loop timer; its last checkpoint remains in
the log. Close that process before retrying explicitly:

```sh
/Applications/Heya.app/Contents/MacOS/heya --software-rendering --demo
```

`--demo` isolates GUI testing from saved accounts. Omit it for an intentional
normal-session launch. `--startup-trace /path/to/file.log` chooses another log
file and also enables these diagnostics on Linux.

CI now runs `scripts/check-gui-startup.py` against the app inside the mounted DMG,
with the default renderer and Skia CPU rendering. Each synthetic invocation uses
`--demo --startup-check`, has a 45-second external process deadline, and must
create a native window, return from its first redraw and exit successfully.
Startup logs and synthetic stderr are retained as CI artifacts on failure too.
This checks native GUI startup in the runner's desktop session, not Gatekeeper,
physical M4 Air graphics, compositor presentation or live-account compatibility.
Linux checks run only on the private display:

```sh
scripts/ui-offscreen.sh --startup-check
```

The small Objective-C bridge is `src/platform/macos.m`; Rust owns cancellation
and result delivery in `src/macos.rs`. No Objective-C object or raw window pointer
crosses a worker thread. Dropping or cancelling a file-picker request schedules
closure of the native panel. PDF input and PNG output travel through pipes,
never plaintext document-cache files. The helper has an output bound and a
deadline; it runs before any account initialization.

### PDF helper sandbox

Any contact can send a PDF, and some are parsed without a click. The helper is
Heya's own executable (`--heya-pdf-worker`), started with an empty environment.
Before it reads any input it confines itself for good (`heya_pdf_confine` in
`src/platform/macos.m`); if that fails, it exits without parsing.

- A Seatbelt profile denies everything except reading `/System/Library` (fonts,
  color profiles, framework resources) and hardware/OS version values. The helper
  cannot read user files, Heya's data or its own executable, write files, use the
  network, start processes, look up Mach or XPC services, or open IOKit devices.
  PDF bytes and pixels use the pipes it already holds.
- It is limited to 5 s of CPU, with no core dumps or file output.
- macOS does not enforce an address-space limit, so Heya checks the helper's
  physical footprint every 20 ms and kills it above 512 MiB. A brief spike
  between checks can exceed that. Linux and Windows have a hard limit.

The sandbox starts inside the helper rather than before it, unlike bubblewrap
and AppContainer. Only Heya's startup code and Apple's library initializers run
earlier, without PDF data. `sandbox_init` is deprecated and its profile language
is undocumented. Apple offers no public replacement this strict for one mode of
an executable: App Sandbox needs a separately signed helper or XPC service with
its own entitlements, and gives it a writable container. If a future macOS
rejects the profile, PDF previews fail and nothing is parsed unconfined.

Synthetic tests check that the same child process can read, list and write user
files, connect and start a program before confinement and not after it, that
runaway CPU and memory use are stopped, and that fonts and JPEG images still
render. They passed on Intel macOS 15.8.1. The macOS workflow runs them on Apple
Silicon, and `check-macos-bundle.py` runs the packaged helper.

Fonts installed only for the user or in `/Library/Fonts` are not available to
the helper; a PDF that does not embed them gets a substitute.

## Native audio

Playback uses Core Audio output queues and AudioToolbox decoding from in-memory
compressed data, with pause/resume, seeking and speed control. Only three small
PCM buffers are decoded at a time. Microphone capture uses AudioQueue; AudioToolbox downmixes,
resamples and encodes 48 kHz mono Opus at 32 kbit/s. The Rust `ogg` dependency
packages the native encoded packets; it is not an audio codec. Compressed and
intermediate CAF data stay in bounded memory, with no plaintext audio files.
Recording and review playback use the existing finite helper process. Discovery
does not open the microphone, and permission is requested only when recording.
Settings → Audio uses Core Audio device identities and per-operation volume.
Explicit unavailable devices fail instead of switching to another device.

To test, launch the bundle, open a chat with an empty composer, press the
microphone and allow access. Record a few seconds, pause/resume, then Stop and
preview. Discard is sufficient to test without sending. Also try a received voice
message, seeking and playback speeds. If permission was denied, enable Heya in
System Settings → Privacy & Security → Microphone.

The native output regression is opt-in and uses synthetic Opus at zero app volume.
It exercises output preparation, pause, seek, speed and completion. This covers
the step that silent software playback tests omit. AVAudioPlayer is avoided: on
this Mac, preparing a generated Ogg/Opus file reproducibly raises SIGFPE inside
`AVAudioPlayerCpp::setPlaybackFramePos`.

## Validation

Validated on an Intel Mac running macOS 15.8.1 with Rust 1.99.1 and Apple's
Command Line Tools 16.4 (Clang 17): 194 unit/UI tests and one encrypted protocol
storage integration test passed. Four opt-in/helper tests remained ignored in
the default suite, including the desktop Keychain check. The native output test
was run explicitly at zero app volume and passed preparation, pause, seeking,
speed changes, completion, and closing both playing and paused queues.
Formatting, all-target Clippy with warnings denied, and the build check without
default features passed. The vendored Parley crate still emits its existing ICU
deprecation warning.

Native audio validation also covers in-memory Opus encode/decode, mono/stereo
44.1/48 kHz conversion, exact decoder trimming, recording pause/resume, review,
encrypted caching and helper teardown with synthetic audio. These checks never
open a real microphone or produce audible output. The Apple crash reproducer
and concise report are in [the standalone package](upstream/macos-opus-prepare-repro/REPORT.md).

The Objective-C bridge also passes Clang with `-Wall -Wextra -Werror`. The
compiled release PDF helper renders all three fixtures and rejects corrupt PDF
input. The UI suite covers Command shortcuts using Slint's normalized key
events, and a macOS-only minimum message height keeps the menu target contained
with compact Apple fonts. Linux retains its existing message sizing.
Apple emoji also have a small macOS-only baseline workaround, with real-font
regression coverage and a [draft upstream report](upstream/macos-emoji-baseline.md).
The macOS fallback prefers Apple's UI emoji face so wrapped emoji and text lines
keep the same baseline spacing; regression checks cover 1× and 2× display scales.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo check --locked --no-default-features
```

The Linux GitHub Actions workflow compiles, lints and runs the synthetic suite
both with default GStreamer audio and with `--no-default-features`. It runs on
Linux with the real Linux dependencies, including the PDF sandbox and media
plugins. Mac checks alone cannot establish Linux build or runtime compatibility.

The existing synthetic PDF fixtures cover portrait, landscape, rotated crop
boxes, invalid input, thumbnail detail, and encrypted-cache presentation. Native
file dialogs, Keychain access, IME, paste, display scaling and suspend/resume
still require deliberate desktop checks. Do not infer real-account compatibility
from a successful compile or synthetic tests. Real microphone permission, hardware capture/output, and recipient playback still
need deliberate checks, and so do real notifications and their clicks.
Signing/notarization and installer distribution remain future work.
