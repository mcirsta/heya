# Windows port preparation

Status on 2 November 2026: **no Windows build has been produced or tested.**
This document records a code-reading analysis at commit `091e495`, the small
preparatory changes made with it, and a proposed plan. Statements about how
Windows code paths behave come from reading the source and pinned
dependencies, not from running them. The first manual run of the Windows
workflow is the first real evidence.

Windows follows the macOS approach: Rust and Slint everywhere, and native
platform services behind the existing `cfg`-gated adapters. Linux and macOS
behavior must not change. Every Windows adaptation stays scoped to
`target_os = "windows"`.

## Readiness summary

The architecture already suits a third platform. Platform services sit behind
small adapters, and each one has an explicit unavailable result for
unsupported targets: `audio::Error::NotBuilt`, `calling::Error::Disabled`,
`downloads::Error::Picker` and taskbar/emoji no-ops. All Unix-only filesystem
calls (`mode`, `O_NOFOLLOW`, `exec`, inode checks, directory `fsync`) are
already inside `#[cfg(unix)]`, and the upload reader already has a Windows
`seek_read` path. `Cargo.toml` already selects keyring's `windows-native`
backend.

A Windows build is therefore expected to compile into a text-only client:
live pairing, archive and messaging work, while dialogs, PDF rendering, audio,
video, calls and the badge report themselves unavailable. This is roughly
Linux with `--no-default-features` and no file chooser. The expectation is
unverified.

| Area | Windows today (code reading) | Gap |
| --- | --- | --- |
| Window, input, clipboard, drops | winit Win32 through Slint; arboard's Windows backend, including `CF_HDROP` file lists | Verify IME, Explorer drops, clipboard images with alpha |
| Rendering | Skia over Direct3D 12 through wgpu, with Skia CPU fallback (changed below) | Verify on real GPUs and on the WARP/basic display adapter |
| Encrypted storage | SQLCipher with vendored OpenSSL; Credential Manager through keyring | Opt-in keyring test; storage-change restart race (below) |
| Data paths | `%LOCALAPPDATA%\heya\Heya\data\default-v2`; settings in `%APPDATA%\heya\Heya\config` | None known |
| File permissions | Unix `0600`/`0700` steps skipped; files inherit the profile ACL | Consider an explicit owner-only DACL, mainly for unencrypted storage |
| Open/save/folder dialogs | `Error::Picker` | Native adapter required for attachments and downloads |
| PDF first-page previews | Unavailable (changed below) | Isolated native renderer |
| Audio, voice, video, calls | `Disabled` / `NotBuilt` | Native media adapters |
| Emoji availability | Every emoji reported available | Coverage probe against Segoe UI Emoji |
| Taskbar badge | No-op | `ITaskbarList3` overlay icon |
| Startup diagnostics | Only with `--startup-trace` | Automatic log directory |
| Accessibility | Bridge disabled in the pinned Slint snapshot | Same as Linux and macOS |

## Build prerequisites

The owner installs these tools. `python scripts/check_environment.py` now
checks them on Windows. It does not install anything.

| Tool | Why | Source |
| --- | --- | --- |
| Rust 1.99+ with the MSVC host | `rust-version`; CI uses 1.99.1 | [rustup-init.exe](https://win.rustup.rs/x86_64) |
| Visual Studio 2022 Build Tools, *Desktop development with C++* (MSVC v143 and a Windows 10/11 SDK) | Rust's MSVC linker; `cc` builds of ring, SQLCipher and libopus; OpenSSL's `nmake` | [vs_BuildTools.exe](https://aka.ms/vs/17/release/vs_BuildTools.exe) |
| CMake on `PATH` | The SDK's `voip` feature builds libopus through `opusic-sys` | [cmake.org](https://cmake.org/download/) (choose *Add CMake to the system PATH*) |
| Strawberry Perl | OpenSSL `Configure` for SQLCipher. Git for Windows' MSYS perl does not work for MSVC builds | [strawberryperl.com](https://strawberryperl.com/) |
| NASM (optional) | Without it OpenSSL builds with `no-asm`, so SQLCipher page encryption runs without assembly | [nasm.us](https://www.nasm.us/) (add its folder to `PATH`) |
| Python 3.11+ (optional) | Project scripts only | [python.org](https://www.python.org/downloads/windows/) |

This development machine runs Windows 10 IoT Enterprise LTSC 2021 without
winget. Git is installed; none of the tools above are present yet. After
downloading the installers:

```powershell
.\vs_BuildTools.exe --passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended
.\rustup-init.exe -y --default-host x86_64-pc-windows-msvc
```

The Build Tools' bundled CMake is only on `PATH` inside a Developer
PowerShell, so install CMake separately (or set the `CMAKE` environment
variable to its path). If another `perl` appears earlier on `PATH`, set
`OPENSSL_SRC_PERL` to Strawberry's `perl.exe`. openssl-src reads that variable
first, then `PERL`.

On the first build, `skia-bindings` downloads prebuilt Skia binaries from
GitHub, so network access is required. If no prebuilt binary exists for the
selected feature set, it builds Skia from source, which also needs LLVM/Clang,
Python and Ninja. Keeping Vulkan out of the Windows Skia build (below) keeps
the feature set to Slint's usual Windows one. Whether a prebuilt binary exists
for it has not been checked.

```powershell
python scripts/check_environment.py
cargo build --locked
cargo run --locked -- --demo
```

## Changes made in this preparation

All of these leave Linux and macOS builds unchanged.

1. **Renderer selection** (`Cargo.toml`). Windows previously inherited Linux's
   `renderer-skia-vulkan`/`renderer-skia-opengl`/`renderer-software`. In the
   pinned Skia renderer, the `vulkan` feature puts wgpu/Vulkan *ahead* of
   Direct3D 12 and adds Skia's Vulkan backend to the build. Windows now uses
   `renderer-skia`, matching macOS. That selects D3D12 through wgpu by
   default, with Skia's CPU surface as the fallback, which `--software-rendering`
   also selects. Slint's separate software renderer was never used directly.
2. **Line endings** (`.gitattributes`). This checkout has
   `core.autocrlf=true`, so all 780 text files were checked out with CRLF.
   Git also classified `tests/fixtures/preview-*.pdf` as text, and the CRLF
   conversion corrupted those PDFs, which `include_bytes!` embeds. Every file
   is now checked out with LF, and known binary types are marked binary. The
   three fixtures were restored from the index. To convert the remaining
   working-tree files after committing:

   ```bash
   git rm -r --cached -q . && git reset --hard HEAD
   ```

   This discards uncommitted changes, so commit or stash first.
3. **PDF previews** (`src/pdf_preview.rs`). The fallback for platforms other
   than Linux and macOS used to run `pdftoppm` found on `PATH`, with no
   sandbox, on PDFs any contact can send. It now returns `Unavailable`.
   `SUPPORTED` also stops the document-preview source from downloading a PDF
   of up to 16 MiB only to discard it. Sender-supplied thumbnails still work.
   A Windows-only test asserts that the renderer is unavailable. The rendering
   test is limited to Linux and macOS.
4. **Default font** (`src/preferences.rs`). Inter is not bundled; Linux
   installs it as a package. Windows now defaults to **System** (Segoe UI),
   as macOS does, instead of a font missing on a stock install. Users can
   still choose Inter.
5. **Environment check** (`scripts/check_environment.py`). Adds Windows checks
   for the MSVC host, Build Tools, Windows SDK, native Perl, CMake and NASM.
   This machine has no Python yet, so the script itself has not been run on
   Windows.
6. **CI** (`.github/workflows/windows.yml`). A manual (`workflow_dispatch`)
   job on `windows-2025` that builds, lints and tests, then starts the
   synthetic demo with `--startup-check` on both the default and the CPU
   renderer. Add push/pull-request triggers once it passes. It never publishes.

## Platform services

Proposed Windows implementations, following the macOS table:

| Service | Proposal |
| --- | --- |
| Rendering | Skia D3D12 through wgpu; Skia CPU fallback |
| Fonts | Segoe UI (**System**), Segoe UI Emoji. The emoji family is already configured in `presentation_preferences.rs` |
| Emoji coverage | Read the `cmap` of `seguiemj.ttf` with `read-fonts`, which is already in the dependency tree, so `presentation_emoji` hides emoji the installed font lacks. Windows 10's font predates recent emoji |
| Archive key | Credential Manager generic credential through keyring `windows-native`; the existing byte API avoids its UTF-16 password transcoding. Any process of the same user can read it, and there is no unlock prompt |
| Dialogs | `IFileOpenDialog`/`IFileSaveDialog` through the `windows` crate (0.62 is already in `Cargo.lock` through Slint), on a dedicated STA thread, parented to the Slint HWND, with `IFileDialog::Close` for cancellation. This matches the macOS adapter's asynchronous, cancellable contract. `rfd` is an alternative but lacks cancellation |
| Downloads | Add Mark of the Web (a `Zone.Identifier` stream with `ZoneId=3`, or `IAttachmentExecute`) after publication. The audited Windows reference applies it ([media audit](desktop-media-audit.md)) |
| PDF previews | `Windows.Data.Pdf` in an isolated helper process; see [PDF previews](#pdf-previews) |
| Audio I/O | WASAPI shared mode for playback, recording and device selection |
| Opus/Ogg | In-process libopus (`opusic-sys`, already built for the SDK) plus the `ogg` crate already used on macOS. This avoids optional Store codec packages, which LTSC editions lack |
| Video playback | Media Foundation `IMFSourceReader` (MP4/H.264/AAC) behind the existing `--heya-video-worker` protocol |
| Calls | WASAPI duplex audio; Media Foundation camera capture and H.264 encoder/decoder transforms behind the existing `call_audio`/`call_video` `Device` traits |
| Taskbar badge | `ITaskbarList3::SetOverlayIcon` with a generated count icon |
| Notifications, single instance | An AppUserModelID with a Start-menu shortcut, or MSIX identity, for toasts. Activate the existing window over a named pipe or window message (roadmap priority 5) |
| Executable | Icon, version resource and manifest (PerMonitorV2 DPI, UTF-8 code page, long paths); `windows_subsystem = "windows"` for release builds, with `AttachConsole` for `--help` |
| Logs | Write startup diagnostics automatically under `%LOCALAPPDATA%\Heya\Logs`, as macOS does under `~/Library/Logs/Heya` |

## PDF previews

Until a Windows renderer exists, Heya does not render first pages there.
Document cards behave as an unrenderable PDF does on Linux:

- A supplied preview image of sufficient resolution looks the same as on the
  other platforms.
- A low-resolution supplied thumbnail is shown as supplied.
- A PDF without a preview image keeps its file icon.

No PDF is downloaded just for a preview. Only PDFs without a usable supplied
image are affected.

Proposed renderer: `Windows.Data.Pdf`, the PDF API built into Windows 10 and
11. It needs neither a Store package nor a bundled PDF library.

Checked on this machine on 2 November 2026 (Windows 10 IoT Enterprise LTSC
2021, build 19044.7807) through Windows PowerShell's WinRT projection, not Heya
code:

- `Windows.Data.Pdf.dll` 10.0.19041 is installed.
- The three synthetic fixtures loaded from an in-memory stream and rendered
  page one to PNG: 243 ms for the first call, 44–64 ms afterwards.
- The landscape page rendered as expected, and the rotated fixture's 90°
  rotation was applied. The existing test exempts rotated pages from the
  red-area check.
- At exactly 768 px, the portrait page's one-point rules produced 576
  transitions on row 230. The existing test requires more than 400.
- The corrupt synthetic PDF was rejected with an error.

This establishes that the API is available here and renders at the needed
quality. It does not establish Heya's helper, its isolation or its timings.

- **Same contract as the macOS helper.** A `--heya-pdf-worker` child reads at
  most `MAX_PDF_BYTES` from stdin and writes one PNG strip to stdout. The
  bytes go through an `InMemoryRandomAccessStream`, never a plaintext
  temporary file. `pdf_preview::run` keeps its 8-second timeout,
  kill-on-drop and output bounds unchanged.
- **Rendering.** Render page one with `PdfPage.RenderToStreamAsync` at the card
  width, then produce the existing `document_previews::WIDTH`×`HEIGHT` strip.
  The portrait, landscape and rotated fixtures define the expected cropping.
- **Display scaling.** `DestinationWidth` is in device-independent pixels, and
  the output follows the display scale. This machine runs at 150% (144 DPI):
  requesting 768 returned 1152 px, while requesting 512 returned 768 px. The
  calling process still reported 96 DPI from `GetDpiForSystem`, so the helper
  cannot derive the factor that way. Measure the scale from an actual render
  and request exactly `WIDTH` device pixels. Resampling afterwards would blur
  the one-pixel detail the test checks.
- **Isolation.** Run the helper in a Job Object that kills it when Heya's
  handle closes. Limit it to 512 MiB of memory and 5 seconds of CPU, as on
  Linux, allow one active process, and apply UI restrictions. Add a
  low-integrity token; evaluate AppContainer afterwards. No account files,
  network or window are needed.
- **Tests.** Re-enable the fixture rendering test on Windows. Add rejection
  of non-PDF and corrupt input, plus stalled-helper timeout and cancellation
  checks, as the Linux test does.
- **Dependency.** This needs the `windows` crate as a direct dependency (PDF,
  stream, WinRT and job-object features), which changes `Cargo.lock`. It
  therefore waits for a working Windows toolchain.

PDFium (a bundled `pdfium.dll` through `pdfium-render`) would also work, but it
adds a native library to ship and update. That conflicts with the native
direction used on macOS.

The helper does not depend on the media work, so it is part of phase 1
(decided 2 November 2026).

## Known issues to address during bring-up

Found by code reading; none has been reproduced yet.

1. **Storage-change restart race.** On Unix the restart `exec`s; on Windows
   it `spawn`s a child ([main.rs:512](../src/main.rs#L512)-[526](../src/main.rs#L526))
   while the parent is still exiting. The child's `--change-storage` takes
   `session.lock` immediately ([storage.rs:238](../src/storage.rs#L238)), and
   pooled SQLite connections can close asynchronously after drop
   ([protocol.rs:1148](../src/protocol.rs#L1148)). Expect intermittent
   `AlreadyRunning` or sharing violations. Pass the parent PID and wait for it
   to exit, with a time limit, before opening storage.
2. **Following reparse points.** The Unix `O_NOFOLLOW` opens
   ([protocol_uploads.rs:130](../src/protocol_uploads.rs#L130),
   [startup.rs:135](../src/startup.rs#L135)) have no Windows equivalent yet.
   Do not simply add `FILE_FLAG_OPEN_REPARSE_POINT`: OneDrive Files On-Demand
   placeholders are reparse points and would stop uploading. Decide a policy
   and test it with OneDrive files, junctions and symlinks.
3. **Download identity check.** `same()` ([downloads_file.rs:97](../src/downloads_file.rs#L97))
   compares device/inode only on Unix. Windows falls back to size and mtime.
   Use the volume serial number and file index (`GetFileInformationByHandle`,
   or the `same-file` crate).
4. **Atomic replacement.** Settings, `storage.json` and downloads publish
   through `persist`/`MoveFileExW`. Antivirus and indexer handles can cause
   transient sharing violations, so add a bounded Windows retry.
5. **Helper lifetime.** tokio's `kill_on_drop` covers cancellation, but a
   crashed parent leaves its helpers running unless each one exits when its
   stdin reaches EOF. Verify that, and put all helpers in a kill-on-close Job
   Object.
6. **Suggested filenames.** The sender's document name is passed straight to
   the save dialog ([downloads.rs:248](../src/downloads.rs#L248)). Windows
   rejects `<>:"/\|?*`, control characters, reserved device names (`CON`,
   `NUL`, `COM1`…) and trailing dots or spaces, and `:` names an alternate data
   stream. Sanitize in the Windows picker adapter.
7. **Credential failures.** `keyring_failure` ([storage.rs:50](../src/storage.rs#L50))
   classifies typed causes only on Linux and macOS. On Windows every failure is
   retryable; confirm that no permanent Credential Manager error retries
   forever.
8. **Console window.** No `windows_subsystem` attribute is set, so a release
   build started from Explorer also opens a console.

## Phased plan

Each phase ends with recorded evidence, as on the other platforms.

| Phase | Work | Done when |
| --- | --- | --- |
| 0. Bring-up | Install the toolchain; run the Windows workflow; fix compile, lint and test failures without changing Linux/macOS behavior; run `--demo` locally | CI passes; the demo starts on this machine's Radeon RX 550 with D3D12 and with `--software-rendering`; Linux and macOS CI unchanged |
| 1. Text client | Opt-in Credential Manager test; restart race; dialogs and filename sanitization; Mark of the Web; manifest, icon, subsystem and logs; emoji coverage; isolated PDF helper | The owner deliberately pairs, resumes, sends and receives on Windows; attachment send and download work; the PDF fixture, rejection and cancellation tests pass on Windows |
| 2. Audio | WASAPI playback, Opus/Ogg, voice recording, device settings, call audio | The voice-message and call checks from [voice messages](voice-messages.md) and [audio calling](audio-calling.md), on Windows hardware |
| 3. Video | Media Foundation playback; video calls | Synthetic video fixtures play; the cancellation and teardown tests pass |
| 4. Desktop integration | Taskbar badge, notifications, single-instance activation, installer and signing | A clean install passes smoke tests and uninstalls cleanly |

## Decisions for the owner

1. **Media stack: decided on 2 November 2026, native.** WASAPI, Media
   Foundation and in-process libopus, as in the table above. GStreamer stays
   Linux-only, as it is for macOS.
2. **Minimum version and architecture.** Windows 10 21H2 x64 is proposed (this
   machine's LTSC 2021 baseline), with ARM64 later.
3. **Packaging.** MSIX gives package identity for notifications and clean
   uninstall. MSI or Inno Setup avoids sideloading policy but needs an
   AppUserModelID shortcut. Code signing affects SmartScreen either way.
4. **Native bindings.** The `windows` crate (already locked) is proposed,
   with `#![allow(unsafe_code)]` limited to a `windows*` module as in
   `macos.rs`. New native dependencies change `Cargo.lock`; update it with
   Cargo on a development machine.
5. **Project guidance.** Once agreed, add Windows to `AGENTS.md`'s active
   targets and technical direction (native services scoped to Windows, with
   no regressions on Linux/macOS).

## What validation will and will not establish

The CI job establishes compilation, lint and synthetic tests on a hosted
Windows Server VM, plus demo startup on its virtual display adapter. It does
not establish real-GPU D3D12 behavior, DPI or scale changes, IME, clipboard
exchange with other applications, Explorer drops, Credential Manager
persistence across sign-out, sleep/resume, or live-account compatibility.
Those need deliberate checks on Windows hardware.
