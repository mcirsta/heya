# Windows port preparation

Status on 5 December 2026: **the work of every phase is in place, and CI
passes on x64 and Arm64**. CI covers the build, strict lint, the synthetic
tests, demo start-up, and installing, upgrading and uninstalling both
installers ([phased plan](#phased-plan)). The owner's live-account and
hardware checks listed under each phase are still open. This document began as
a code-reading analysis at commit `091e495`. The progress sections record what
each phase changed and what it established.

Windows is an active target, starting at Windows 10 on x64; Arm64 is
[phase 5](#phase-5-progress). It follows the macOS approach: Rust and Slint
everywhere, and native platform services behind the existing `cfg`-gated
adapters. Linux and macOS behavior must not change. Every Windows adaptation
stays scoped to `target_os = "windows"`.

## Readiness summary

The architecture already suits a third platform. Platform services sit behind
small adapters, and each one has an explicit unavailable result for
unsupported targets: `audio::Error::NotBuilt`, `calling::Error::Disabled`,
`downloads::Error::Picker` and taskbar/emoji no-ops. All Unix-only filesystem
calls (`mode`, `O_NOFOLLOW`, `exec`, inode checks, directory `fsync`) are
already inside `#[cfg(unix)]`, and the upload reader already has a Windows
`seek_read` path. `Cargo.toml` already selects keyring's `windows-native`
backend.

The first Windows build was therefore a text-only client, with the other
services reporting themselves unavailable. The phases then added them one at
a time. The Gap column lists what is still unverified or missing.

| Area | Windows today | Gap |
| --- | --- | --- |
| Window, input, clipboard, drops | winit Win32 through Slint; arboard's Windows backend, including `CF_HDROP` file lists | Verify IME, Explorer drops, clipboard images with alpha |
| Rendering | Skia over Direct3D 12 through wgpu, with Skia CPU fallback (changed below) | Verify on real GPUs and on the WARP/basic display adapter |
| Encrypted storage | SQLCipher with a Windows CNG crypto provider ([below](#sqlcipher-without-openssl)); Credential Manager through keyring | Persistence across sign-out |
| Data paths | `%LOCALAPPDATA%\heya\Heya\data\default-v2`; settings in `%APPDATA%\heya\Heya\config` | None known |
| File permissions | The storage directory has the protected access list of the user's DPAPI keys: the user, SYSTEM and Administrators ([Phase 1 progress](#phase-1-progress)) | None known |
| Open/save/folder dialogs | `IFileOpenDialog`/`IFileSaveDialog` on an STA thread, modal to Heya ([Phase 1 progress](#phase-1-progress)) | Interactive check through Heya's window |
| PDF previews, outgoing thumbnails, viewer | Built-in Windows PDF engine on WARP in a confined helper ([below](#pdf-previews)) | Real-world PDFs |
| Audio, voice, calls | WASAPI playback, recording and call audio; Opus through libopus ([Phase 2 progress](#phase-2-progress)) | Owner hardware probes and live checks |
| Video | Media Foundation playback, posters and camera video calls ([Phase 3 progress](#phase-3-progress)) | Owner checks with a real camera and a phone |
| Emoji | Bundled Noto Color Emoji for message text and the picker, including flags ([below](#emoji)) | Not yet seen in a native window |
| Taskbar badge | Unread chats as an overlay icon ([Phase 4 progress](#phase-4-progress)) | Not yet seen on a real taskbar |
| Notifications | Toasts for new messages in chats you are not reading, with an option to hide names and text ([Phase 4 progress](#phase-4-progress)) | Not yet seen with the installed build |
| Notification area | Icon with the unread count and connection state; keeps Heya running after its window closes; pauses notifications; starts at login ([Phase 4 progress](#phase-4-progress)) | Not yet seen on a real taskbar |
| Startup diagnostics | Written automatically to `%LOCALAPPDATA%\heya\Heya\logs`, as on macOS | None known |
| Accessibility | Bridge disabled in the pinned Slint snapshot | Same as Linux and macOS |

## Build prerequisites

The owner installs these tools. `python scripts/check_environment.py` now
checks them on Windows. It does not install anything.

| Tool | Why | Source |
| --- | --- | --- |
| Rust 1.99+ with the MSVC host | `rust-version`; CI uses 1.99.1 | [rustup-init.exe](https://win.rustup.rs/x86_64) |
| Visual Studio Build Tools (2022 or newer), *Desktop development with C++* (MSVC and a Windows 10/11 SDK) | Rust's MSVC linker; `cc` builds of ring, SQLCipher and libopus | [vs_BuildTools.exe](https://aka.ms/vs/17/release/vs_BuildTools.exe) |
| CMake | The SDK's `voip` feature builds libopus through `opusic-sys` | Bundled with the Build Tools' recommended components and found automatically |
| Python 3.11+ (optional) | Project scripts only | [python.org](https://www.python.org/downloads/windows/) |

Perl, NASM and OpenSSL are not needed: SQLCipher uses Windows CNG on Windows
([below](#sqlcipher-without-openssl)).

```powershell
.\vs_BuildTools.exe --passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended
.\rustup-init.exe -y --default-host x86_64-pc-windows-msvc
```

On Windows on Arm, build natively with the Arm64 tools instead. The
`windows-11-arm` CI leg builds this way.

| Tool | Why | Source |
| --- | --- | --- |
| Rust with the `aarch64-pc-windows-msvc` host | Native Arm64 build | [rustup-init.exe for Arm64](https://win.rustup.rs/aarch64) |
| Build Tools components *MSVC Arm64 build tools* (`Microsoft.VisualStudio.Component.VC.Tools.ARM64`) and *C++ Clang compiler* (`Microsoft.VisualStudio.Component.VC.Llvm.Clang`) | Arm64 linker and libraries | [vs_BuildTools.exe](https://aka.ms/vs/17/release/vs_BuildTools.exe) |
| LLVM for Windows on Arm (`LLVM-*-woa64.exe`, with *Add LLVM to the system PATH*) | `ring` compiles its C and assembly with `clang` on Arm64 only, and Visual Studio's own clang is not on `PATH` | [LLVM releases](https://github.com/llvm/llvm-project/releases) |

The Build Tools' CMake is only on `PATH` inside a Developer PowerShell, but an
ordinary shell needs no setup: the vendored `cmake` crate finds the copy bundled
with the Visual Studio installation that provides the C compiler. Upstream only
finds it through `devenv.exe`, which Build Tools lack; see
[patches/README.md](../patches/README.md#visual-studio-build-tools-cmake). A
`CMAKE` variable or a `cmake` on `PATH` still takes precedence.

This machine (Windows 10 IoT Enterprise LTSC 2021, no winget) has Rust 1.99.1
and Visual Studio 18 Build Tools with the Windows SDK 10.0.26100.

On the first build, `skia-bindings` downloads prebuilt Skia binaries from
GitHub, so network access is required. If no prebuilt binary exists for the
selected feature set, it builds Skia from source, which also needs LLVM/Clang,
Python and Ninja. Keeping Vulkan out of the Windows Skia build (below) keeps
the feature set to Slint's usual Windows one. The x64 build downloads the
prebuilt `x86_64-pc-windows-msvc-d3d-ganesh-gl-jpegd-jpege-pdf` binary, and the
same skia-binaries release has the `aarch64-pc-windows-msvc` one.

```powershell
python scripts/check_environment.py
cargo build --locked
cargo run --locked -- --demo
```

## Phase 0 results

On 2 November 2026 on this machine (Windows 10 LTSC 2021, Xeon E5-2697A v4,
Radeon RX 550), with Rust 1.99.1, Visual Studio 18 Build Tools, Windows SDK
10.0.26100 and the Build Tools' CMake set through `CMAKE`, and no Perl,
NASM or OpenSSL:

| Check | Result |
| --- | --- |
| `cargo build --all-targets` (debug) | Passed; 5 min 45 s from a clean target directory, including the prebuilt Skia download |
| `cargo fmt --check` | Passed |
| `cargo clippy --locked --all-targets -- -D warnings` | Passed after scoping four Windows-only dead-code cases (features whose producers are Linux/macOS adapters) |
| `cargo test --locked` | 315 passed, 0 failed, 10 ignored (helper-process fixtures and opt-in checks); the protocol-store integration test passed |
| SQLCipher provider | `PRAGMA cipher_provider` is `cng`; the independent page-format test passed; the passphrase (PBKDF2, 256,000 iterations) and wrong-key paths passed |
| Opt-in Credential Manager test | Passed; the disposable entry was removed |
| Storage-change restart | The new bounded wait for the exiting process's lock passed its synthetic test |

The first build failed until the working tree used LF: `vendor/wacore` hashes
`tables.proto`. The build reported nothing that needed Perl, NASM or
OpenSSL. Not yet run here: the demo window and the Windows CI job.

## Build times

Measured on 3 November 2026 on the same machine (16 cores, 32 threads), with
`cargo build --locked --timings` in a separate target directory and nothing
else compiling. Rebuilds touch one file's timestamp: `src/message_time.rs` for
a Rust change, `ui/theme.slint` for a UI change. Each figure is a single run;
the same crate varied by up to 30 s between clean runs.

Cargo already runs as many jobs as there are hardware threads. The slow parts
are serial. After the first 90 s of a clean build, `waproto`, `wacore` and
`whatsapp-rust` compile one after another. Then Heya's own crate compiles
alone: rustc's front end uses one thread, and release builds add thin LTO
across the whole program. Defender scanning and linking took little time.

The generated Slint bindings (12.9 MB of Rust) used to be part of that crate.
They are now the `heya-ui` crate ([development notes](development.md#dependency-and-build-policy)):

| Build | Before the split | After |
| --- | --- | --- |
| Clean release build | 11 min 54 s | 9 min 45 s |
| Heya's crate in that build | 388 s | 302 s, with `heya-ui` (95 s) alongside the protocol crates |
| Release rebuild after a Rust change | 388 s | 294 s |
| Release rebuild after a `.slint` change | about 395 s | 398 s (`heya-ui` 93 s, then Heya 298 s) |
| Clean dev build | 6 min 23 s | 5 min 15 s |
| Dev rebuild after a Rust change | 141 s | 77 s |
| Dev rebuild after a `.slint` change | 147 s | 155 s |

The release "before" rebuild figures are Heya's unit time from the clean build,
where it already compiled alone. The other "before" figures come from building
the previous commit the same way.

The first build after a clean one reruns `waproto`'s build script and rebuilds
the protocol crates and Heya once more. The script writes
`whatsapp.local.desc` into its output directory and also asks Cargo to watch
it, so on its first run the file is newer than the run. This is an upstream
behavior, unchanged by the split.

Adopted on 4 December 2026: Heya's own crate compiles incrementally in the dev
and test profiles (`[profile.dev.package.heya]` and `[profile.test.package.heya]`
in `Cargo.toml`); `heya-ui` and every dependency stay non-incremental. A dev
rebuild after a real edit to `src/message_time.rs` took 14 s (twice), and after
a `.slint` change 92 s, with a 1.75 GB cache. After an edit to
`src/pdf_preview.rs`, the test binary rebuilt in 18 s instead of about 116 s.
These figures come from `--config` overrides before the change.

Cargo already runs one job per logical CPU (`jobs=32 ncpu=32` in
`cargo build --timings`). Low CPU use during a rebuild comes from single
crates on the critical path: `heya-ui` (about 111 s for the test build, 71 s
of it in the single-threaded front end) before Heya, and `wacore` and
`whatsapp-rust` (about 50 s each) when the protocol crates rebuild. The
parallel front end (`-Z threads`) needs a nightly compiler. Linking the test
binary with `rust-lld` instead of `link.exe` saved about 3 s of a 20 s
rebuild, so the default linker stays.

## Phase 1 progress

Done on 2 November 2026, checked by the full suite on this machine (320
passed, 0 failed, 12 ignored, plus the protocol-store integration test) and
strict Clippy:

- **Storage-change restart race:** the restarted converter waits up to 10 s
  for the exiting process's lock (`storage_mode.rs`), with a synthetic test.
- **Credential Manager:** the opt-in keyring test passed against the real
  store.
- **Startup logs:** written to `%LOCALAPPDATA%\heya\Heya\logs`.
- **Emoji coverage:** Segoe UI Emoji is probed through the shared shaper. A
  flag must now shape to a single glyph; Segoe UI Emoji has no flag glyphs.
  Replaced on 3 November 2026 by the bundled font ([Emoji](#emoji)).
- **PDF previews:** a confined WARP helper ([PDF previews](#pdf-previews)).
- **File dialogs** (4 December 2026, `src/windows_dialogs.rs`): attachments
  (documents, or JPEG/PNG photos), Save As and the download-folder setting use
  `IFileOpenDialog`/`IFileSaveDialog`. Each dialog runs on its own STA thread,
  modal to Heya's window, so the Slint event loop keeps running. Save asks
  before overwriting. A user cancel returns no paths. Cancelling the request
  posts Cancel to the dialog, after answering No to its own prompts such as
  the overwrite confirmation, and retries until the dialog thread ends. The
  dialogs read the chosen paths only; no file is opened there.
- **Suggested filenames:** the sender's document name is sanitized for the
  save dialog (known issue 6), with tests that also run on Linux.
- **Mark of the Web** (4 December 2026): published downloads, including album
  ZIPs, carry a `Zone.Identifier` stream with only `ZoneId=3`. It is written
  on the staged file before the rename, so the file never appears without
  it. Volumes without alternate data streams (FAT32, exFAT, some network
  shares) save without it, as browsers do. A Windows test checks new and
  replaced files.
- **Executable** (4 December 2026): build.rs writes `heya.res` itself
  (`packaging/windows/resources.rs`, original code following Microsoft's
  documented `.res`, icon-group and `VS_VERSIONINFO` layouts) and link.exe
  embeds it. No resource compiler, Windows SDK lookup or new dependency is
  needed. The resources are the icon (the macOS iconset's 16 to 256 pixel
  PNGs), version information from `Cargo.toml` (`HEYA_BUILD_NUMBER` sets the
  fourth field), and `packaging/windows/heya.exe.manifest`. The manifest sets
  PerMonitorV2 DPI awareness (Windows 10 1703; older releases use the
  per-monitor fallback), long paths (1607, when the system policy is on), the
  UTF-8 code page (1903) and Common Controls 6. Release builds use the GUI
  subsystem, so Explorer opens no console. `--help`, option errors, a failed
  run and the demo automation modes attach to the parent terminal's console;
  pipes, files and NUL are kept. Debug and test builds remain console
  programs. Helpers are the same executable, so in release builds each one
  reports itself idle at start, which ends Windows' busy cursor at once
  instead of after its timeout. A test reads the built PE (subsystem, resource
  types, manifest bytes, version string) and checks `--help` and an option
  error through pipes; in release builds it also checks that a helper is idle
  within a second. cmd.exe and PowerShell do not wait for GUI programs, so
  release automation from them needs `Start-Process -Wait -PassThru` or
  `cargo run --release`; while such a run is attached, Ctrl+C in that terminal
  also ends it. Not yet seen: the icon in Explorer and the taskbar, and DPI
  behavior on a second monitor.
- **Bring-up file and process issues** (5 December 2026): links at the final
  path component are refused for uploads and the startup log, downloads
  compare file IDs, renames retry briefly past scanners, and helpers end with
  Heya. Details and limits are under known issues 2 to 5.
- **Storage access list** (5 December 2026, `windows_files::restrict_to_user`):
  in place of Unix `0700`, the storage directory gets the access list Windows
  gives the user's DPAPI keys and saved credentials. That list is protected
  from the profile's own and grants full control to the user, SYSTEM and
  Administrators, and every file and folder inside inherits it. The profile's
  list can carry grants other software added. On this machine, an
  AppContainer package has full control of all of `AppData\Local`, so a new
  storage directory would have let that app read the archive, unencrypted or
  not. The first start after an upgrade rewrites the lists of the existing
  files once. A list that is already protected, for example one the user
  edited, is kept. As with `0700`, administrators keep access. A test gives
  a synthetic profile an extra Users grant: after the call, existing and new
  files and folders inside carry only the three inherited entries, and a
  second call keeps an edited list. The storage test checks that a prepared
  session database inherits it.

The real dialogs have been built and linted, and an opt-in test
(`cancelling_closes_real_dialogs`, ignored by default because it opens
windows) checks that cancelling closes each of them. Choosing files with the
mouse, Save As over an existing file, and attaching or saving through Heya's
window have not been tried yet.

Still open in phase 1: a deliberate live check by the owner, including the
file dialogs and the executable's icon in Explorer and the taskbar.

## Phase 2 progress

Plan agreed on 5 December 2026. Windows supplies only the platform functions
macOS supplies (`audio_player::run`, `voice_recorder::capture` and
`probe_input`, `audio_devices::snapshot`, `call_audio::platform`). The
coordinator, helper protocols, archive and Slint presentation stay shared.
Audio runs only in the existing helpers (`--heya-audio-worker`,
`--heya-media-worker`, `--heya-call-audio-worker`), which end with Heya, never
on the Slint event loop. Opus uses the libopus the SDK already builds, so no
Store codec is needed (LTSC has none).

| Slice | Work | State |
| --- | --- | --- |
| 1 | WASAPI core: COM, endpoint list, hashed IDs, error mapping, streams with Windows or Heya format conversion; owner probes | Done, probes pending |
| 2 | Codecs: libopus encoder writing Ogg, Ogg Opus decoder, WAV reader; macOS untouched | Done |
| 3 | Received voice-note playback with pitch-preserving speed (0.5 to 2 times), the output device setting and a playback flag | Done, probes pending |
| 4 | Recording, review and sending voice messages, with a recording flag | Done, probes pending |
| 5 | Call audio: duplex WASAPI and the communications category; echo cancellation only if the owner hears echo | Done, probes pending |

The plan was trimmed on 5 December 2026 from ten slices to five: the flag
split and speed control are part of playback, owner checklists are part of
each slice, and macOS keeps its own Ogg writer rather than sharing one that
cannot be built here. MP3 and AAC/M4A through Media Foundation are a later
decision; voice notes are Opus.

Defaults chosen with the plan: separate flags per feature; "System default"
means the console device for playback and recording and the communications
device for calls; calls do not lower other apps' volume; volume is Heya's
own gain, never the system or per-app mixer; a saved device that is missing
is reported, never replaced; every probe that opens speakers or a
microphone, and every Heya window, is run by the owner on request.

**Slice 1** (5 December 2026, `src/windows_wasapi.rs`). Device discovery
lists active endpoints (at most 64 per direction) with cleaned friendly
names. Settings store sha256("windows:{input}:{endpoint ID}"), so endpoint IDs
never leave the helper. A stream first asks Windows to convert Heya's format
(`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`); if refused, it uses the device's mix
format and Heya remixes (front channels first) and resamples (linear, exact
across chunks, after an 8th-order Butterworth low-pass at 40% of the new rate
when downsampling, so 48 kHz capture does not alias at 16 kHz). A denied microphone maps to Permission, a missing endpoint to
NoInput or Playback, and anything else, such as an unplugged device, a device
in exclusive use or a stopped audio service, to Device or Playback. Nothing is
visible yet: `audio::SUPPORTED` is still false on Windows, so the media helper
still refuses its device mode.

Synthetic tests cover the IDs, names, selection, error mapping, format
parsing, sample encoding, remixing, resampling and anti-aliasing (a 10 kHz
tone resampled from 48 kHz to 16 kHz is at least 30 dB down; without the
filter it survives at full level). On this machine the device list returned
two endpoints in 8 ms. Still to run, by the owner:

- `cargo test --locked -- --ignored --nocapture wasapi_endpoint_probe` renders
  one second of silence for each of four format cases, then opens microphones
  three times for one second each: the default microphone twice (Windows'
  conversion, then Heya's) and the communications microphone once. Each line
  says whether Windows converts, the device's mix format needed no conversion,
  or Heya converts; failures show Heya's error and the raw HRESULT. It prints
  formats, buffer sizes and counts, never audio. Run it once normally and once
  with Settings > Privacy > Microphone > "Allow desktop apps to access your
  microphone" off.
- `cargo test --locked -- --ignored --nocapture wasapi_invalidation_probe`
  renders silence for up to a minute; let the monitor sleep or unplug the
  output while it runs. It reports the error and how long after the last
  successful refill it arrived.

The results decide whether later slices rely on Windows' conversion, how
quickly a lost device is reported, and whether a denied microphone needs a
silent-input detector.

**Slice 2** (5 December 2026, `src/windows_opus.rs`). Safe Rust over the
libopus the SDK already builds (`opus` 0.4) and `ogg` 0.9.
- The encoder takes 48 kHz mono and writes Ogg Opus as macOS does: VoIP,
  32 kbit/s VBR, 20 ms packets, pre-skip equal to the encoder's lookahead, a
  page every 50 packets and an end granule that trims the padding. It refuses
  samples past 30 minutes or 20 MiB with Limit, and an empty recording with
  Empty.
- The decoder accepts one logical Ogg Opus stream, mono or stereo (mapping
  family 0). It applies the pre-skip, output gain and end trim, including
  for streams cut from longer ones. It keeps packets compressed and seeks by
  restarting the decoder 80 ms before the target. Pages are checked to
  belong to one stream before parsing, so a file cannot make the Ogg reader
  hold state for many empty streams. Audio over 6 hours is TooLong.
- The WAV reader takes 8, 16, 24 and 32-bit PCM and 32-bit float, including
  WAVE_FORMAT_EXTENSIBLE, in place. A data size past the end of the file, as
  writers that stop early leave it, plays the samples present.
- Anything that is neither Ogg nor RIFF is Codec. macOS keeps its own Ogg
  writer.

Tests cover framing, exact lengths, level and timing, gain, stereo, seeking
against a fresh decoder, cut streams, and refusal of damaged headers,
checksums, truncation, foreign streams and malformed WAV. How fast libopus
settles after a seek is its own behaviour: after 80 ms of pre-roll a
synthetic sweep still differs early in a stream, where the codec starts in
its speech mode, and matches exactly later.

**Slice 3** (5 December 2026, `src/windows_playback.rs`,
`src/windows_tempo.rs`). Received voice notes play on Windows.
- `audio::PLAYBACK` is new and true on Windows; `audio::SUPPORTED` now means
  recording and calls and stays false there. On Linux and macOS both flags
  are equal, so nothing changes. On Windows the Audio settings show the
  speakers, playback volume and refresh rows, but no microphone yet.
- The audio helper decodes with slice 2, stretches with an in-tree WSOLA
  (10 ms hop, 20 ms Hann window, ±7.5 ms search; exactly 1x passes audio
  through unchanged) and renders through a WASAPI shared stream with about
  400 ms of buffering, refilled on the helper's 100 ms loop. Windows converts
  the format when it can; otherwise slice 1's converter does.
- A seek or speed change stops and resets the stream, so no audio at the
  old position or speed stays queued, and fades in over 5 ms (the old audio
  stops without a fade-out, which may click slightly). A speed change restarts
  from the device's current position. Position
  counts only what has left the device buffer. Playback ends when the
  decoder, stretcher and device buffer are empty, or when the device stops
  draining its last audio for 1.5 s, but only while playing: paused at the
  end stays paused, as on macOS. Every applied control gets a status reply.
- Volume is Heya's own gain. A missing saved device is a Playback error,
  never replaced. Silent output, used by tests, opens no device.

Tests: the stretcher keeps length, pitch, level and continuity at 0.5 to 2x
(48 and 8 kHz, mono and stereo), tracks source position, is independent of
chunking and stays bounded over ten minutes; position, end, gain, fade and
clamping are tested without a device; and the shared player tests (pause,
seek, speed, end, replacement, bad media and played receipts) now run on
Windows with Silent output. Still to run, by the owner:

- `cargo test --locked -- --ignored --nocapture wasapi_playback_probe` plays
  a quiet tone for about eight seconds, changing to 2x and then seeking at
  0.5x, and prints position against time.
- In Heya: play a received voice note; pause, seek and try 1.5x and 2x by
  ear; set playback volume to 50%; choose another output, then unplug it.

**Slice 4** (5 December 2026, `src/windows_recording.rs`). Voice messages
can be recorded, reviewed and sent on Windows.
- `audio::RECORDING` is new and true on Windows; `audio::SUPPORTED` now means
  call audio only and stays false there until slice 5. All three flags are
  equal on Linux and macOS. The microphone and recording volume settings and
  the record button appear on Windows.
- The media helper opens the chosen (or default console) microphone as a
  WASAPI shared stream asking for 48 kHz mono, with Windows converting when
  it can and slice 1's converter otherwise, and drains it every 20 ms. Pause
  stops the stream, so the microphone indicator goes off. Level bars, the
  30-minute limit, Empty under 0.1 s and the 5 s stall error match macOS.
  The microphone is released before encoding finishes.
- Denied access maps to Permission, with a label pointing to Settings →
  Privacy → Microphone; a missing saved microphone is NoInput, never
  replaced. Review plays through slice 3.

Tests: packet conversion, gain, level bars, the limit and Empty, synthetic
capture, and the shared recording, review, sending and helper tests now run
on Windows. Still to run, by the owner:

- `cargo test --locked -- --ignored --nocapture wasapi_recording_probe`
  records about three seconds from the default microphone and prints levels
  and lengths only. Run it normally and with microphone access for desktop
  apps off. If the second run records silence instead of an error, a
  silent-input check is needed.
- In Heya: record, pause, resume and finish; review, discard, record again
  and send to a test chat; set recording volume to 50%; unplug a chosen USB
  microphone before and during recording.

**Slice 5** (5 December 2026, `src/windows_call_audio.rs`). Audio calls
work on Windows.
- `audio::SUPPORTED` is now true on Windows, so all three audio flags are
  equal on every platform. Call buttons are enabled, and ring and ringback
  tones play through slice 3 on the playback device (the console default,
  not the communications default). Video calls stayed off until phase 3's
  second slice: they failed with "video unavailable" before any device
  opened, and incoming video calls showed that error instead of ringing.
- The call helper opens the chosen microphone and speaker, or the
  communications defaults, as WASAPI shared streams of 16 kHz mono with
  200 ms buffers. Windows converts when it can and slice 1's converter
  otherwise. The microphone opens first, so denied access or a missing
  microphone is what gets reported. Capture is drained on the helper's 10 ms
  loop into 60 ms SDK frames, keeping at most the newest 200 ms.
  Playback primes 40 ms of silence when the queue is empty and drops frames
  while more than 100 ms is queued, which bounds latency at about 160 ms. A
  speaker queue that stays non-empty and unchanged for 2 s, checked as frames
  from the other side arrive, ends the call with a playback error.
- Both streams use the communications category, so drivers that offer
  voice processing (echo cancellation, noise suppression) can apply it, and
  opt out of ducking, so other apps keep their volume. Both are best effort.
  Heya adds no echo cancellation of its own. If the other person hears echo
  from laptop speakers, Windows' Voice Capture DSP is the next step.
- Mute happens inside the SDK. The microphone keeps running, and its
  indicator stays on, as on Linux and macOS.

Tests: PCM gain and clamping, frame assembly and the 200 ms cap, the
playback queue rules at 16, 44.1 and 48 kHz, the stall timer, converter frame
counts, and the call tone tests, which no longer skip on Windows. The shared
call and calling tests use synthetic input and never open WASAPI; only the
probe below exercises the devices. Still to run, by the owner:

- `cargo test --locked -- --ignored --nocapture wasapi_call_probe` opens the
  communications microphone and speaker for about ten seconds and plays a
  quiet tone, never the microphone. It prints frames per second (target
  16.7), the microphone's peak level and the speaker queue range. Run it
  three times: normally, with microphone access for desktop apps off, and
  with music playing in another app, to check that the music keeps its
  volume.
- In Heya, a deliberate call to a test contact:
  - hear and be heard, then mute and unmute;
  - try speakers and a headset, and ask the other person whether they hear
    echo;
  - choose a non-default microphone and speaker, then unplug a USB headset
    mid-call; the call should end with an error;
  - check the incoming and outgoing tones, and a Bluetooth headset.

## Phase 3 progress

Phase 3 has two lean slices: received-video playback with posters, then
camera video calls. `video::SUPPORTED` covers playback and posters;
`call_video::SUPPORTED` covers camera calls. Both are now true on Windows, and
the two flags are equal on every platform.

**Slice 1** (`src/windows_video.rs`). Received videos play on Windows, and
posters are generated for videos without a usable thumbnail.
- The video helper loads the video into one in-memory stream and opens two
  Media Foundation source readers on it. The video reader decodes to RGB32,
  which Heya crops to the display aperture (coded 1088-line frames show
  1080), corrects for pixel aspect ratio, fits within 960 pixels and turns
  upright. The audio reader decodes to float PCM, which plays through
  phase 2's WASAPI device on the chosen output at the chosen volume.
- The audio device's position is the clock. Silent playback, a missing or
  undecodable audio track, or audio that ends before the video uses the wall
  clock instead. Frames are emitted at most 25 times a second; late frames
  are skipped before conversion. A seek, also while paused, shows the frame
  at the target. Mute drops audio queued at the old volume.
- Posters are the first non-black frame in the first 5 seconds, at most 480
  pixels.
- Errors: no Media Foundation (Windows N editions without the Media Feature
  Pack) is `NotBuilt`; `mfplat.dll` and `mfreadwrite.dll` are delay-loaded so
  Heya still starts there. A format Windows cannot decode (HEVC or VP9 on
  LTSC) is `Codec`.
- Rotation follows `MF_MT_VIDEO_ROTATION`, read as clockwise quarter turns.
  No synthetic test establishes that direction; a phone video does.

Tests generate their H.264 and AAC clips at run time with Windows' own
encoders, so the repository holds no media files. They cover cropping,
scaling, row layout, frame pacing, decoding, seeking (also after the end),
audio seeks that land on the requested sample, and malformed input. The shared helper-process test
plays two clips silently: poster, frame bounds, aspect, pause, paused seek,
mute and the end. Windows' MPEG-4 writer cannot put the index first on this
machine (finalizing fails with access denied), so the poster from a partial
download is checked only by the Linux ffmpeg clips. CI needs Media
Foundation's encoders on the runner image. Still to check, by the owner, in
Heya:

- a received video's poster, then play, pause, seek, mute and the end;
- a portrait phone video is upright, and speech stays in sync with lips;
- a chosen output device and volume are used; unplugging it shows the
  playback error;
- an HEVC video shows the format error.

**Slice 2** (`src/windows_call_video.rs`). Video calls work on Windows, in
the existing call-video helper.
- A `heya-call-camera` thread, one per camera-on period, opens the default
  camera through Media Foundation's source reader. It picks the smallest
  native mode at least 640 wide at 15 fps or more, uncompressed before MJPEG,
  and has the reader convert it to NV12 within 640x480 at the same aspect.
  Frames closer than 60 ms are dropped. Turning the camera off shuts the
  source down, which releases the camera and its light, while the decoder
  keeps showing the other side. The call's 90 kHz timeline continues across
  camera off and on.
- Microsoft's software H.264 encoder transform makes constrained baseline at
  700 kbit/s in low-latency mode, one access unit per picture, with an IDR at
  least every 15 frames and on request. SPS and PPS precede every IDR, after
  the access unit delimiter the encoder writes first.
- Microsoft's software H.264 decoder transform, in low-latency mode, turns
  the other side's stream into NV12, cropped to the display aperture and
  converted to RGBA (BT.601 limited range) within 960 pixels at most 15 times
  a second. Missing parameter sets or a decoding failure ask the other side
  for a keyframe; a resolution change is followed.
- Errors: denied camera access (Settings > Privacy > Camera, including
  desktop apps) is `Permission`; no camera is `NoCamera`; a camera that fails
  or is unplugged is `Device`; no Media Foundation or no H.264 transforms is
  `Codec`; `mf.dll` joins the delay-loaded libraries. A camera thread that
  does not stop within 2 s is `Unresponsive`. Opening never blocks the
  helper's loop, so the parent's watchdog keeps getting answers.
- Hardware encoders and decoders are not used; at 640x480 and 15 fps the
  software transforms are enough. Peers sending BT.709 video may look
  slightly off in colour.

Tests: colour conversion, scaling, row layout and bounds, parameter-set
placement, camera mode choice and RTP time, then the real transforms without
a camera: IDRs at the start, on request and every 15 frames, the baseline
profile, decoded pictures matching the source, a P-frame before any IDR
asking for a keyframe, a damaged IDR not failing the call, and 640x360 and
1280x720 streams after a format change. The call-video helper's loopback test
runs the transforms with a synthetic camera in CI. Still to run, by the
owner:

- `cargo test --locked -- --ignored --nocapture windows_camera_probe` opens
  the default camera for five seconds and prints only the size, frame rate,
  bit rate and decoded size, then releases the camera; check that its light
  goes out. Run it again with camera access for desktop apps off
  (`Permission`) and with the Camera app open.
- In Heya, a deliberate video call with a phone: your preview, the phone
  shows your video, the phone's video turns with the phone, turn the camera
  off and on, and watch CPU use in Task Manager.

## Phase 4 progress

**Runtime slice** (`src/whatsapp_link_windows.rs`, `src/windows_taskbar.rs`).
- Relaunching Heya, or opening a WhatsApp link with it, brings the running
  window forward instead of opening a second one that finds the session in
  use. It works as on Linux, with a named pipe per logon session
  (`\\.\pipe\org.heya.Heya.<session>`) in place of the session bus. The
  first Heya serves the pipe from a small thread. A later launch sends it an
  activation or its link, lets it take the foreground, and exits. A window
  that cannot accept the launch makes the new one fail with "could not accept
  this launch", as on Linux. The pipe refuses remote clients, other users
  cannot write to it, and messages are capped at the link limit. Closing Heya
  removes the pipe before shutdown finishes, so a storage-mode restart or the
  next launch becomes the primary. Demo and automation runs take no part.
- Every Heya window process sets the AppUserModelID `org.heya.Heya`, which
  the installer's Start-menu shortcut shares. It also holds the named mutex
  `org.heya.Heya.running`, which the installer checks before replacing
  files.
- The unread-chat count appears as an overlay icon on the taskbar button: a
  white number on Heya's green, "99+" above 99. It is drawn with Skia using
  the bundled Inter font at the small-icon size, and the description reads
  out the count. The badge clears when the count reaches zero and when the
  window closes. A failed update is retried at the next change. Windows drops
  the overlay whenever it recreates the button: when the window comes back
  from the notification area, and when Explorer restarts. Heya watches for
  `TaskbarButtonCreated` and shows the count again (15 December 2026).

Tests: pipe messages, forwarding of activations and links, refusal by a busy
window and of oversized links, prompt removal on stop with a new primary
afterwards, badge drawing and icon creation, and that the window watch sees
`TaskbarButtonCreated` and forwards other messages. Still to check, by the
owner, in Heya: launch it twice, including from a minimized window, and see
the first window come forward; check the badge with unread chats, at 100%
and at a higher display scale.

**Notifications slice** (`src/notifications.rs`, `src/windows_notifications.rs`).
- A new message in a chat you are not reading shows a Windows toast with the
  chat name and a one-line preview of the message (never your draft) of at
  most 200 characters. "Reading" uses the rule that marks messages read: the
  chat is open in a focused, unobscured window with no dialog over it. Muted
  and archived chats stay quiet, as they do on the taskbar badge. Each chat
  keeps one toast, replaced by the next. Clicking it opens that chat and
  brings Heya forward.
- Heya watches every chat, whatever folder, filter or search the sidebar
  shows. A chat notifies when its unread count rises together with a newer
  latest message. Messages older than ten minutes before startup never
  notify, so the first view, offline backlog and history sync stay quiet,
  including the unread counts history sync copies from the phone. A chat
  appearing in the list, newly created or unlocked, notifies only for a
  message newer than any already seen. Locked chats are absent and never
  notify.
- Settings → Notifications switches toasts off, or hides the chat name and
  text ("Heya: New message"). Linux and macOS share these rules
  ([Linux](linux-tray.md#notifications), [macOS](macos.md#notifications)).
  Other platforms keep the row marked as not yet available.
- Windows shows toasts only for an app whose Start-menu shortcut carries the
  AppUserModelID, which the installer creates. A development build without
  it may show nothing and report nothing. Heya notes the first failure to
  show a toast on standard error, without its content. Clicking one while
  the Archived folder is open returns to the chats list first.
- Clicks after Heya has closed (5 December 2026). A toast now uses protocol
  activation: a click launches `org.heya.heya:chat/<id>`, a scheme every
  install registers in HKCU and uninstalling removes. Windows starts
  `heya.exe -- <link>`. A running Heya takes the link over through the
  single-instance pipe, as with `whatsapp:` links, and opens the chat at
  once. Otherwise the new Heya keeps the chat pending until its chat list is
  shown, which needs the archive open and no pairing in progress, and then
  opens it once. A later click replaces a waiting one. In-process activation could
  not do this: once Heya has exited, Windows needs a registered COM
  activator to deliver the click. The ID is the archive's chat number, which
  stays the same across restarts. The archive checks it as for any
  selection: merged chats redirect, and a chat locked since then stays
  closed. A malformed link is ignored, and synthetic chats ignore links.
  Development builds have no registered scheme, and no toasts without the
  installer's shortcut either.
- Bursts (11 December 2026). An album of thirty photos used to pop up thirty
  toasts. Now a chat pops up for the first message of a burst; news within
  10 seconds of its previous news updates the same toast in place, even
  while it is on screen, without popping up again. A chat that keeps talking
  pops up again after a minute. With more than one unread message the text
  says how many ("📷 Photo · 12 unread messages", or "12 unread messages"
  when names and text are hidden). When more than three chats would pop up
  at once, as after reconnecting, each updates quietly and one summary,
  "New messages in 5 chats", pops up; clicking it brings Heya forward. The
  text is bound to notification data and updated with
  `ToastNotifier.Update`, available from Windows 10 1607; if that fails, or
  the user dismissed the toast, the update goes to the notification list
  only.

Tests: which messages notify (first view, newer messages, reads, history
sync and backlog, unlocked chats, muted, archived and open chats), private
mode, bounded single-line previews, unread counts, bursts that pop up once
and update quietly, reminders and quiet gaps, the summary for many chats and
its link, and toast text carried as data (never parsed as XML) by Windows.
The toast also launches its chat's link, and that link still names the chat
after a round trip through `Windows.Foundation.Uri`. Links name exactly one
chat, and junk is refused. A UI check covers a click that waits through
startup and replaces an earlier one, leaving the Archived folder first, and
a running Heya opening the chat at once. The installer check confirms the
scheme's command and its removal. Still to check, by the owner, with the
installed build: a message in another chat shows a toast; clicking it opens
that chat both while Heya runs and after it has closed; the privacy switch
hides the text; an album pops up once and its toast's count rises in place.

**Notification-area slice** (`src/windows_tray.rs`, 5 December 2026; what the
icon shows and its menu moved to `src/tray.rs`, shared with Linux).
- Settings → System → **Keep running when the window closes** (on by
  default since 6 December 2026) puts Heya's icon in the notification area. Closing the window then
  hides it; Heya stays connected, keeps the archive current and still shows
  toasts. An incoming call brings the window back so it can be answered. The
  first time, a notification says Heya is still running. Without
  the icon, for example while Explorer is not running, closing quits as
  before. Linux ([system tray](linux-tray.md)) and macOS
  ([menu bar](macos.md#menu-bar-icon-and-start-at-login)) share this behavior.
- The icon is Heya's, with the unread-chat count in its corner ("9+" above
  9), cut out from the teal so it stays readable. It turns grey while Heya is
  not connected. The tooltip gives the count and any connection problem
  (connecting, offline, not linked), never names or message text. A click
  brings the window back. The icon uses the original callback format, in
  which the shell reports mouse messages: switching to version 4
  (`NIM_SETVERSION`) timed out on the owner's Windows 10 desktop, and the
  icon then ignored every click. If Explorer restarts,
  the icon is added again.
- Its menu: **Open Heya**; **Pause notifications** for 1 hour, for 8 hours,
  or until turned back on; and **Quit Heya**, which runs the usual shutdown.
  A timed pause lasts for this run only, and messages that arrive during it
  are never announced. "Until I turn them back on" switches off the
  Notifications setting, so it lasts. While paused or off, the menu says so
  and offers **Resume notifications**.
- **Start at login** (off by default; not in the demo) writes
  `"<heya.exe>" --background` as the `org.heya.Heya` value under HKCU's
  `Run` key, and removes it when switched off. Heya rewrites it at each start,
  so it follows the program that last ran. A failure shows in Settings. With
  Keep running on, `--background` starts with only the icon; the window
  appears, and restores its saved placement, when opened from the icon, the
  Start menu, a toast or a link. Otherwise it opens the window as usual. A
  value disabled under Settings → Apps → Startup stays disabled.
- Uninstalling removes the login item, through `heya.exe --heya-uninstall`.
  The uninstaller refuses while Heya runs, including in the notification
  area; quit it from the icon first.

Tests: the connection states the icon distinguishes, tooltips, icons at
small-icon sizes from 16 to 40 pixels with the count drawn and grey when not
connected, the login item written with a quoted Unicode path and removed
under a test key, and the settings being refused elsewhere. The installer
check registers the login item before uninstalling and confirms its
removal. Still to check, by the owner, in Heya: the icon, its menu and
tooltip at 100% and a higher scale; closing and reopening the window; a
pause; and signing in with Start at login on.

**Packaging slice 1**, a per-user Inno Setup installer (`packaging/windows/heya.iss`,
Inno Setup 6.3 or later).

- Installs `heya.exe` under `%LOCALAPPDATA%\Programs\Heya` without an
  administrator prompt. Beside it go `msvcp140.dll`, `vcruntime140.dll` and
  `vcruntime140_1.dll` from Visual Studio's redist folder (a clean Windows 10
  lacks them, and `vc_redist` needs an administrator), and `licenses\` from
  `third_party/licenses`.
- A Start-menu shortcut with AppUserModelID `org.heya.Heya`, and an uninstall
  entry in HKCU (`org.heya.Heya_is1`) showing the Cargo version. The
  installer's file version adds `HEYA_BUILD_NUMBER` as its fourth number.
- `AppMutex=org.heya.Heya.running`: Setup and the uninstaller refuse to run
  while that mutex exists, which is while a Heya window process runs (runtime
  slice above).
- Uninstalling keeps `%LOCALAPPDATA%\heya\Heya`, `%APPDATA%\heya\Heya\config`
  and the Credential Manager item `org.heya.Heya`/`master-v1`.
- Unsigned. `/DArch=arm64` builds an Arm64 installer with the same AppId; the
  x64 installer also runs on Windows 11 on Arm under emulation.
- Packaging slice 2: an opt-in task, *Open WhatsApp links with Heya*, is
  unchecked by default, as on Linux and macOS. When chosen, it registers the
  `whatsapp:` URL scheme in HKCU to run `"heya.exe" -- "%1"`, and a running
  Heya takes the link over. It also registers Heya's `URLAssociations`
  capability under `RegisteredApplications`, so Heya can be picked in
  *Settings → Apps → Default apps* when another app already handles these
  links. Windows keeps a user's existing choice. Uninstalling removes all of
  it. To opt in later, run the installer again and tick the task.

To build it locally, install [Inno Setup 6](https://jrsoftware.org/isdl.php)
(the per-user install is found too, or set `ISCC` to `ISCC.exe`), then run
`cargo build --release --locked` and
`powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1` (or
`pwsh scripts\package-windows.ps1`). It writes
`dist\windows\x64\Heya-<version>-windows-x64-setup.exe` and a `.sha256`
file. `-StageOnly` only stages and lists the files, without Inno Setup.

`tests/windows_executable.rs` now also checks the executable's imports, in
every profile: each DLL is an API set, a System32 DLL other than the Visual
C++ runtime, or one of the three shipped runtime DLLs. Delay-loaded DLLs
(Media Foundation) may be absent, but must not be runtime DLLs.

`.github/workflows/windows-package.yml` runs on `windows-2025`: a release
build, packaging, the release-only executable checks on the staged
`heya.exe` (through `HEYA_CHECK_EXE`), then
`scripts/check-windows-install.ps1`. The checks come after packaging because
building the test turns on dev-dependency features (Slint's testing backend
among them) and rebuilds `target\release\heya.exe`. Until 5 December 2026 they
ran first, so the installers built in CI shipped that test build. On the Arm
runner the rebuild took 11 of the job's 31 minutes. That script refuses to run outside CI
without `-Force`, and refuses if Heya is already installed. It checks a
silent install (exit code, files, the HKCU entry and its `DisplayVersion`,
nothing in HKLM, the shortcut's target and AppUserModelID), the installed
`heya.exe --help` and PDF helper, that Setup fails while the script itself
holds `org.heya.Heya.running` and the upgrade succeeds once it is released,
that the default install registers no link handler while the upgrade with
`/TASKS=whatsapplinks` does, and a silent uninstall that removes the program,
shortcut, entry, link registration and the PDF helper's AppContainer (which
the script registers first, as Heya's first preview does) but keeps marker
files in both data folders. The installer and its checksum are kept
for 14 days as `windows-x64-testing`; nothing is published. A signing step is
in place and stays switched off: builds are unsigned by decision.

The first green run (run 47521804595, commit 5b85c3d) compiled the installer
in 28 s and passed every check above except the link checks, which came
later. Setup exited 1 while the mutex was held. The installer is 35 MB.
Run 47526007818 (commit 1e7bec2) passed the link checks too, on both
architectures. A default install leaves `whatsapp:` alone, the upgrade with
the task registers it, and uninstalling removes it.

This establishes that the x64 installer installs, upgrades and uninstalls
silently for one user on Windows Server 2025. It does not establish the
interactive wizard, SmartScreen on a downloaded unsigned installer,
a client Windows 10 machine without the Visual C++ runtime installed (the
import check covers that only statically), notifications, a running Heya
blocking Setup, or a browser or another app actually opening a `whatsapp:`
link in Heya (the owner's check: tick the task, then open a direct-chat link).
The Arm64 installer is [phase 5](#phase-5-progress).

## Phase 5 progress

Slice 1, the Arm64 CI leg. `.github/workflows/windows.yml` runs the same job
on `windows-2025` (x64) and `windows-11-arm` (Windows 11 on Arm64): build,
clippy, the synthetic tests and both demo start-ups. The Arm leg first checks
that the runner and Rust's host are native Arm64 and that `clang` is present.
Both legs now fail if the demo fell back from Direct3D 12 to Skia's CPU
renderer, or if the startup trace reports another architecture. Before this,
a Direct3D 12 failure still passed.

Native dependencies on Arm64:

- Skia: prebuilt binaries exist, so no LLVM, Python or Ninja.
- ring: compiles its C and assembly with `clang` on Windows Arm64. The Arm
  runner image includes LLVM.
- SQLCipher: the CNG provider does not depend on the architecture.
- libopus: `opusic-sys` 0.7.5 passed misnamed NEON options. libopus therefore
  kept its runtime CPU detection, whose MSVC probe emits 32-bit ARM opcodes.
  Heya now locks 0.7.7, which corrects the names and leaves the x86 options
  unchanged. On Windows Arm64 only, Heya also enables
  `no-runtime-feature-detection`, since NEON is always present there. On macOS
  arm64 the corrected names now reach libopus, and the macOS voice tests cover
  that.
- The vendored `cmake` crate passes `-Thost=x64` for Arm64 targets. libopus
  builds that way on the runner, whose Visual Studio has the x64-hosted
  tools. An Arm64 machine without them may need the crate to use the native
  Arm64 host tools.

The first Arm run (run 47518374006, commit 6bd9cb3) passed from a cold cache
in 25 minutes:

- Rust host `aarch64-pc-windows-msvc`, with clang 22.1.8;
- the app's 534 synthetic tests, including the Opus round trips, and the
  executable checks, including the import check;
- the Media Foundation camera-codec loopback;
- both demo start-ups, each tracing `arch=aarch64`, with no Direct3D 12
  fallback.

The runner's only display adapter is Microsoft Hyper-V Video, so Direct3D 12
drew without a GPU. This establishes that Heya builds natively and passes the
synthetic suite and demo start-up on Windows 11 Arm64. It does not establish
real Arm GPU drivers, audio or camera hardware, or Windows 10 on Arm.

Slice 2, the Arm64 installer. `.github/workflows/windows-package.yml` now
runs on `windows-2025` and `windows-11-arm`. Each leg builds the release
natively, packages it with `-Arch x64` or `-Arch arm64`, and runs the same
install, upgrade and uninstall checks. The Arm64 installer
(`ArchitecturesAllowed=arm64`) takes the Visual C++ runtime from the Arm64
redist folder and shares the x64 installer's AppId, so either replaces the
other. It is kept for 14 days as `windows-arm64-testing`. The x64 installer
still installs on Windows 11 on Arm, where it runs under emulation.

The first Arm64 installer run (run 47524558406, commit 966094b) passed every
install, upgrade and uninstall check. Setup exited 1 while the mutex was held,
`vcruntime140_1.dll` was staged from the Arm64 redist folder too, and the
installed PDF helper counted the fixture's pages. The cold release build took
16 minutes, and ISCC compiled the installer in 28 s. The next run, on commit
1e7bec2, also passed the `whatsapp:` link checks on Arm64. Both runs packaged
the test build described under phase 4. Not established: the interactive
wizard, SmartScreen, or an install on Arm hardware.

Releases (13 December 2026). For a push to main, both installers and their
`.sha256` files now go into the alpha version's GitHub prerelease, beside
the macOS DMG. `scripts/publish-testing-release.sh` is shared by both
workflows: whichever finishes first creates the release with the version's
notes from `docs/releases/`, and the other adds its files. It publishes only
from the commit that is still main, checks each checksum, and never
replaces a published file, so a version already released elsewhere needs a
bump. Builds stay unsigned.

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
   is now checked out with LF, and known binary types are marked binary. CRLF
   also breaks the SDK build: `vendor/wacore`'s build script hashes
   `tables.proto`. This checkout was converted on 2 November 2026. To convert
   another existing Windows checkout:

   ```bash
   git rm -r --cached -q . && git reset --hard HEAD
   ```

   This discards uncommitted changes, so commit or stash first.
3. **PDF previews** (`src/pdf_preview.rs`). The fallback for platforms other
   than Linux and macOS used to run `pdftoppm` found on `PATH`, with no
   sandbox, on PDFs any contact can send. It now returns `Unavailable`.
   `SUPPORTED` also stops the document-preview source from downloading a PDF
   of up to 16 MiB only to discard it. Windows has since gained its own
   confined renderer (phase 1); the `Unavailable` path remains for other
   platforms.
4. **Default font** (`src/preferences.rs`). Linux installs Inter as a package.
   Stock Windows has no Inter, so Windows first defaulted to **System**
   (Segoe UI), as macOS does. Windows now bundles Inter and defaults to it
   ([Text](#text)). Users can still choose either.
5. **Environment check** (`scripts/check_environment.py`). Adds Windows checks
   for the MSVC host, Build Tools, Windows SDK and CMake. This machine has no
   Python yet, so the script itself has not been run on Windows.
6. **CI** (`.github/workflows/windows.yml`). A job on `windows-2025` that
   builds, lints and tests, then starts the synthetic demo with
   `--startup-check` on both the default and the CPU renderer. Like the macOS
   workflow, it runs on pull requests, on demand, and on `main` after the
   Linux workflow passes for a push. It never publishes.

## Platform services

Proposed Windows implementations, following the macOS table:

| Service | Proposal |
| --- | --- |
| Rendering | Skia D3D12 through wgpu; Skia CPU fallback |
| Fonts | Bundled Inter by default, or Segoe UI (**System**) ([Text](#text)); bundled Noto Color Emoji ([Emoji](#emoji)) |
| Emoji coverage | The shared shaping probe in `font_emoji.rs`, run against the bundled font |
| Archive key | Credential Manager generic credential through keyring `windows-native`; the existing byte API avoids its UTF-16 password transcoding. Any process of the same user can read it, and there is no unlock prompt |
| Dialogs | `IFileOpenDialog`/`IFileSaveDialog` through the `windows` crate (0.62 is already in `Cargo.lock` through Slint), on a dedicated STA thread, owned by the Slint HWND (implemented). Cancellation posts Cancel to the dialog thread's windows instead of calling `IFileDialog::Close`, which only works from the dialog's own event callbacks. This matches the macOS adapter's asynchronous, cancellable contract. `rfd` is an alternative but lacks cancellation |
| Downloads | Mark of the Web: a `Zone.Identifier` stream with `ZoneId=3`, written before publication (implemented). The audited Windows reference applies it ([media audit](desktop-media-audit.md)) |
| PDF previews and viewer | `Windows.Data.Pdf` in an isolated helper process; see [PDF previews](#pdf-previews) |
| Audio I/O | WASAPI shared mode for playback, recording and device selection |
| Opus/Ogg | In-process libopus (`opusic-sys`, already built for the SDK) plus the `ogg` crate already used on macOS. This avoids optional Store codec packages, which LTSC editions lack |
| Video playback | Media Foundation `IMFSourceReader` (MP4/H.264/AAC) behind the existing `--heya-video-worker` protocol |
| Calls | WASAPI duplex audio; Media Foundation camera capture and H.264 encoder/decoder transforms behind the existing `call_audio`/`call_video` `Device` traits |
| Taskbar badge | `ITaskbarList3::SetOverlayIcon` with a generated count icon |
| Notifications, single instance | An AppUserModelID with a Start-menu shortcut, or MSIX identity, for toasts. Activate the existing window over a named pipe or window message (roadmap priority 5) |
| Executable | Icon, version resource and manifest (PerMonitorV2 DPI, UTF-8 code page, long paths) from a `.res` file written by build.rs; `windows_subsystem = "windows"` for release builds, with `AttachConsole` for `--help`, option errors, failed runs and automation modes (implemented, [Phase 1 progress](#phase-1-progress)) |
| Logs | Write startup diagnostics automatically under `%LOCALAPPDATA%\Heya\Logs`, as macOS does under `~/Library/Logs/Heya` |

## SQLCipher without OpenSSL

The owner does not want Perl as a build dependency. Perl was needed only
because libsqlite3-sys builds OpenSSL from source for SQLCipher's crypto, and
libsqlite3-sys is the only crate in the dependency tree that uses OpenSSL.

On Windows, SQLCipher now uses the operating system's CNG (bcrypt.dll), just as
macOS uses CommonCrypto. SQLCipher 4.14.0 has an official
`SQLCIPHER_CRYPTO_CUSTOM` provider hook. `vendor/libsqlite3-sys` carries a
193-line provider modeled on SQLCipher's own CommonCrypto provider. It covers
AES-256-CBC without padding, HMAC-SHA1/256/512, PBKDF2 and the system RNG,
using Windows 10 predefined algorithm handles. It is compiled in the
amalgamation's translation unit, so the provider structure always matches the
bundled SQLCipher.

The build-script change applies only to Windows MSVC builds with
`bundled-sqlcipher` and no configured OpenSSL. Linux keeps its vendored
OpenSSL; macOS keeps CommonCrypto. Provenance, reproduction and status are in
[the patch queue](../patches/README.md#windows-sqlcipher-crypto).

Databases keep the standard SQLCipher 4 format. A cross-platform test reads a
Heya-keyed database without SQLCipher: it verifies every page's HMAC-SHA512
with an independently computed PBKDF2 key, decrypts with AES-256-CBC, and
checks the SQLite header and a row marker.

## PDF previews

Implemented on 2 November 2026 (phase 1) for received-card strips; whole pages
for outgoing thumbnails and the in-app viewer followed on 4 December 2026. The
helper takes the macOS worker's arguments (`--heya-pdf-worker` and a mode) and
returns the same output as Linux and macOS:

- **Strip:** page one at the strip's full width, top-aligned on white,
  768×320 px, as PNG of at most 1 MiB. Only received PDFs without a usable
  supplied preview image are rendered.
- **Page:** an outgoing PDF's whole first page, longest edge 480 px, preceded
  by its page count, for the two thumbnails WhatsApp Web sends.
- **Count** and **view:** the page count, and one whole page for the
  [viewer](pdf-viewer.md), longest edge up to 3,200 px, for documents of up to
  64 MiB. Like Poppler's `-scale-to`, small pages are scaled up as well as
  down, so the viewer stays sharp on HiDPI displays.

**Engine.** The PDF engine built into Windows 10 and 11 (`Windows.Data.Pdf`),
with no Store package or bundled PDF library. The helper loads the document
from an `InMemoryRandomAccessStream`, so no plaintext file is ever written. It
renders through `IPdfRendererNative::RenderPageToDeviceContext` into a Direct2D
context that the helper creates on **WARP**, Windows' software rasterizer.

**Why WARP, not `PdfPage.RenderToStreamAsync`.** The simpler stream API
creates its own hardware GPU device. On this machine every process that
rendered through it faulted at exit inside the AMD Radeon D3D11 driver
(`atidxx64.dll` 31.0.12029.10015, offset `0x3be36`). Windows Error Reporting
recorded the same fault in `powershell.exe` during the first API probe, before
any Heya helper existed. It occurred deterministically, with Medium or Low
integrity and with implicit or explicit COM initialization. WARP avoids it at
the source. It also keeps GPU driver code out of the process that parses
untrusted PDFs, and its 96 DPI context renders at exact pixel sizes; the
stream API's output followed the 150% display scale. With WARP, every helper
run exits normally and no faults are recorded.

**Isolation.** Each helper run is confined as follows:

- Heya starts the helper itself (`windows_native::spawn_pdf_helper`), suspended,
  in an AppContainer without capabilities, so it has no network and cannot
  read the user's files, which grant AppContainers nothing. Only its two pipe
  ends are inherited. std cannot set the AppContainer attribute on stable
  Rust, hence the direct CreateProcessW call.
- The container (`Heya.PdfPreview`) is registered for the user on first use:
  a mapping under HKCU and an empty folder in `AppData\Local\Packages`. The
  uninstaller removes both (`heya.exe --heya-uninstall`). Heya also grants the
  container read and run access to its own executable, which a per-user
  install or build directory does not give AppContainers; Program Files does.
- The helper is placed in a Job Object before it runs. Closing the job kills
  the helper, including after a Heya crash.
- While CreateProcessW runs, the two pipe ends are inheritable, so a media
  helper that std starts at that instant could also inherit them. That PDF
  exchange then waits for its timeout and fails; nothing else leaks.
- The job limits it to 512 MiB of memory and 5 s of CPU (the Linux sandbox
  values) and one active process, and blocks the desktop, clipboard and
  other windows.
- The helper drops itself to Low integrity before reading input.
- `pdf_preview::run`'s timeouts (8 s for strips, 3 s for outgoing thumbnails,
  10 s for viewer pages), kill-on-drop and output bounds apply as on the other
  platforms.
- The helper drops its copy of the PDF once the engine has loaded it, so a
  64 MiB viewer document is not held twice for the render.

| Test (Windows) | Establishes |
| --- | --- |
| `actual_pdf_renders_first_page_at_card_resolution_without_plaintext_files` | Portrait, landscape and rotated fixtures produce 768×320 strips with text, one-pixel rules and no lower-page content; the archive and presenter retain them; non-PDF, oversized and corrupt input fail |
| `windows_helper_jobs_block_child_processes_and_runaway_cpu` | A confined helper cannot start another process; a busy loop stops at the CPU limit |
| `the_windows_pdf_helper_cannot_write_user_files_after_dropping_integrity` | After lowering itself, the helper cannot write in the user's temp directory |
| `the_windows_pdf_helper_cannot_read_user_files_or_reach_the_network` | A contained child cannot read a file in the user's temp directory or connect to a listener on 127.0.0.1 |
| `actual_pdfs_yield_both_thumbnails_at_whatsapp_web_sizes` | An outgoing portrait, landscape or rotated PDF yields a 360×480 or 480×360 page with ink, its page count, and an embedded JPEG under 1,300 bytes |
| `invalid_and_cancelled_pdfs_yield_no_thumbnails` | Non-PDF and corrupt input give no thumbnail; cancellation stops the helper |
| `the_real_helper_renders_any_page_sharply_and_counts_pages` | The viewer gets the page count, page one scaled up to 1200×1600, page two (the red page) at 600×800, and failures for a missing page and an oversized edge |

Debug-build render time on this machine is about 350 ms per strip, including
process start, when one test runs alone. With the three fixture tests running at
once, each helper run took 0.5–0.9 s, and the viewer's count plus two pages
took 1.4 s, inside the 3 s thumbnail and 10 s page budgets. Real-world PDFs,
large documents near the 64 MiB and 3,200 px limits, password-protected files
and Windows 11 have not been checked.

### Isolation on each platform

Any contact can send a PDF, and a PDF without a usable preview image is parsed
without a click. The platforms differ in what a compromised parser could do:

| | Linux | macOS | Windows |
| --- | --- | --- | --- |
| Parser | Poppler `pdftoppm` | Quartz (CoreGraphics) | Windows PDF engine on WARP |
| Separate process, timeout, output bound | Yes | Yes | Yes |
| Memory and CPU limits | 512 MiB, 5 s (`prlimit`) | 512 MiB (checked by Heya), 5 s (`setrlimit`) | 512 MiB, 5 s (Job Object) |
| Read user files and Heya's data | No (bubblewrap mounts only `/usr`, `/lib`, fonts) | No (Seatbelt allows only `/System/Library`) | No (AppContainer) |
| Network | No (`--unshare-all`) | No (Seatbelt) | No (AppContainer without capabilities) |
| Write user files | No | No | No |
| Start other processes | Yes, inside the sandbox | No | No |
| Kernel attack surface | No seccomp filter | No Mach services or IOKit; system calls not filtered | Not reduced |

CoreGraphics' PDF decoders have been exploited without a click (FORCEDENTRY), so
the macOS helper enters a Seatbelt sandbox before it reads a PDF
([details](macos.md#pdf-helper-sandbox)). On Linux, a seccomp filter would narrow the kernel surface.

## Text

Windows text now follows WhatsApp for Windows more closely than the toolkit
defaults. WhatsApp Desktop 2.2641.101.0 draws its chat as WhatsApp Web in
WebView2, with 15 px text and 20 px emoji. Each change below is Windows-only;
Linux and macOS keep their sizes, fonts, emoji and text rendering.

- **Size.** Body text is 15 px instead of 14.5 px (`Metrics.body` in
  `ui/theme.slint`): messages, the composer, chat-list titles, contact info and
  the sign-in and storage screens.
- **Font.** The Windows build embeds Inter 4.1's upright variable font
  (`ui/assets/InterVariable.ttf`, 880 KB;
  [notices](../THIRD_PARTY_NOTICES.md#inter-on-windows)). `font_emoji.rs`
  registers it as "Inter" alongside Noto Color Emoji. Inter is the default, as
  on Linux; Settings → Appearance → Font still offers System (Segoe UI).
  Weights come from the font's weight axis. The one italic label
  ("Forwarded") uses Skia's synthesized slant rather than a second 890 KB file.
- **Emoji.** Emoji that text falls back to (in messages, previews, titles,
  reactions and the composer) draw 1.15 times the text size: about 17 px in
  15 px text ([docs/color-emoji.md](color-emoji.md#windows-inline-emoji-size)).
  Lines keep the text's height and baseline, and the emoji fit inside them.
  Until 16 December 2026 they drew at WhatsApp's 4/3 (20 px), which reached
  past the line: every text box sized to its text, such as the composer, cut
  them. The picker and the message menu's reactions name the emoji font and
  keep their size. Messages of one to three emoji keep their 2.4× size, because
  the UI divides their font size by the same factor (`Metrics.emoji-scale`).
- **ClearType.** When Windows' font smoothing is set to ClearType, Skia draws
  subpixel text in the system's stripe order (RGB or BGR) on the Direct3D 12
  and CPU surfaces (`patches/slint-skia-cleartype.patch`). With standard
  smoothing, or none, text stays grayscale. The setting is read whenever a
  surface is created, so a change applies from the next frame. Contrast and
  gamma remain Skia's defaults; ClearType Text Tuner values are not read.
  Skia's DirectWrite scaler draws text of about 56 physical px or more in
  grayscale. Emoji are always in color.

| Test (Windows) | Establishes |
| --- | --- |
| `bundled_inter_serves_the_theme_family` | "Inter" resolves to the bundled font at weights 400 and 600 through its weight axis, and synthesizes italic |
| `inline_emoji_draw_larger_on_the_text_line_grid` | At 15 and 36 px, emoji in Inter text are 1.15 times larger with matching advances, centred, on the text's line height and baseline grid, including wrapped lines; an explicit emoji family keeps its size |
| `inline_emoji_fit_inside_their_text_line` | On Skia's CPU surface, with Inter and Segoe UI at 12, 14, 15 and 17 px and display scales from 1× to 2×, an emoji in a text box exactly as tall as its line keeps at least 99% of its ink, in text and alone (at 4/3 every case lost 3–6%) |
| `text_follows_the_system_cleartype_setting` | On Skia's CPU surface, from 16 to 32 physical px, black stems tint in the system's stripe order when ClearType is on, and stay grayscale when it is off |
| `presentation_text::check_ui` (all platforms) | The UI's `Metrics.emoji-scale` equals the shaper's factor |

Not yet checked: a native window on Direct3D 12 (the CPU surface shares the
text code, but not the GPU glyph atlas), how Inter, the emoji size and
ClearType look on the owner's display, and BGR or vertical-stripe displays.

## Emoji

Windows 10's Segoe UI Emoji has no flags, lacks recent emoji such as the
Emoji 14 sequences, and looks unlike WhatsApp's own emoji. WhatsApp Desktop
does not use it: it ships its own proprietary "WhatsApp Color Emoji" font, which
Heya cannot redistribute. The Windows build therefore embeds the unmodified
Noto Color Emoji 2.051 from Google Fonts (SIL OFL 1.1;
[notices](../THIRD_PARTY_NOTICES.md#noto-color-emoji-on-windows)), which Linux
already uses as a system package. The font adds 10.7 MB to the Windows
executable and nothing to the Linux and macOS builds.

`font_emoji.rs` registers it in Slint's shared font collection when the main
window is created, and makes it the first family of the generic emoji family,
ahead of Segoe UI Emoji. Message text reaches it through the existing emoji
fallback ([docs/color-emoji.md](color-emoji.md)); the picker and the message
menu's reaction row name it through the theme's `emoji-font`. The picker's coverage
probe shapes against the same font, so flags and recent emoji are now offered.
Skia draws its PNG bitmap glyphs through DirectWrite's `IDWriteFontFace4`,
which needs Windows 10 version 1607 ([minimum version](#decisions-for-the-owner)).

Measured on 3 November 2026 on this machine (Windows 10 21H2, build 19044):
registration takes about 0.15 ms on the UI thread. The first emoji drawn costs
a further 14 ms once per run, while Skia copies the font and DirectWrite loads
it; later glyphs take well under a millisecond.

| Test (Windows) | Establishes |
| --- | --- |
| `bundled_font_leads_the_windows_emoji_family` | The bundled font comes first in the emoji family, once, with Segoe UI Emoji kept behind it |
| `retains_complete_sequences_and_rejects_missing_or_split_glyphs` | The picker offers flags, skin tones, ZWJ and Emoji 14 sequences, and rejects split or missing glyphs |
| `emoji_fallback_does_not_replace_numbers_or_text_presentation` | With Segoe UI text, emoji, flags and keycaps use the bundled font; digits, `#`, `*` and text-style symbols do not, and those symbols draw without missing glyphs, alone and inside Latin text |
| `bundled_color_emoji_draws_in_color_inside_its_text_box` | On Skia's CPU surface at 1× and 2×, a picker emoji draws in color, about one em high and centred in its box; a flag in message text draws in color, 1.15 times the height of the same flag in the emoji family, centred on the text ([Text](#text)) |

The UI tests also lay out with the bundled font. Not yet checked: a native
window on Direct3D 12, other display scales, and Windows releases other than
21H2. A symbol with a text-style selector, such as ❤ followed by U+FE0E, stays
in the text font. Segoe UI has no ❤ and the system offers no fallback for it,
so Heya appends Segoe UI Symbol to the fallback for common and Latin text.

## Known issues to address during bring-up

Found by code reading; none has been reproduced yet. All eight are now
addressed.

1. **Storage-change restart race.** On Unix the restart `exec`s; on Windows
   it `spawn`s a child ([main.rs:512](../src/main.rs#L512)-[526](../src/main.rs#L526))
   while the parent is still exiting. The child's `--change-storage` takes
   `session.lock` immediately ([storage.rs:238](../src/storage.rs#L238)), and
   pooled SQLite connections can close asynchronously after drop
   ([protocol.rs:1148](../src/protocol.rs#L1148)). Expect intermittent
   `AlreadyRunning` or sharing violations. Done on 2 November 2026
   (`storage_mode.rs`): conversion only runs in the freshly restarted process,
   so it retries a held lock every 50 ms for up to 10 s instead of passing
   the parent's PID. A real second instance still fails after that wait. A
   synthetic test covers it.
2. **Following reparse points.** The Unix `O_NOFOLLOW` opens
   ([protocol_uploads.rs](../src/protocol_uploads.rs) `prepare`,
   [startup.rs](../src/startup.rs) `open_log`) had no Windows equivalent. Do
   not simply add `FILE_FLAG_OPEN_REPARSE_POINT`: OneDrive Files On-Demand
   placeholders are reparse points and would stop uploading. Done on 5
   December 2026 (`src/windows_files.rs`): at the final path component Heya
   refuses name-surrogate reparse points (symlinks, junctions, mount points)
   and follows all others (cloud placeholders, deduplicated and compressed
   files). Parent folders are followed, as with `O_NOFOLLOW`. The name is
   opened without following reparse points and checked, then opened normally
   so a placeholder can download; both handles must be the same file. The
   upload pre-check through `symlink_metadata` already refused links at the
   name; this closes the gap between that check and the open, and adds the
   missing check for the startup log. A plain open already fails on a
   junction, so the junction tests guard against regressions; the symlink
   tests are the discriminating ones and need Developer Mode or
   administrator rights, so they skip on this machine and run on the GitHub
   runner. No test can swap a name between the two opens. OneDrive
   placeholders, including offline ones, still need a manual check. Like
   `O_NOFOLLOW`, this is defense in depth against links planted by another
   program of the same user or a synced folder, not a sandbox boundary.
3. **Download identity check.** `same()` ([downloads_file.rs](../src/downloads_file.rs))
   compared device and inode only on Unix; Windows fell back to size and
   modification time. Done on 5 December 2026: the destination's volume and
   file ID (FileIdInfo, else the older file index) are compared too, taken
   from one attribute-only handle that does not follow links, download a
   placeholder or wait for other programs' handles. Volumes that report no
   ID keep the size and time check. A test renames a different file with the
   same size and time over the destination; it failed before this change.
   The gap between the final check and the rename remains, as on Unix. No
   real network share was tried.
4. **Atomic replacement.** Settings, `storage.json`, window state and
   downloads publish through `persist`/`MoveFileExW`, which antivirus and
   indexer handles can fail. Done on 5 December 2026
   (`src/atomic_replace.rs`): on Windows, access, sharing and lock violations
   are retried for up to about one second, starting at 5 ms. All four callers
   run on workers, never on the Slint event loop. A download checks its
   destination again before each retry and is not published over a file that
   changed. Other errors, and every error on Unix, fail at once. Files a
   program keeps open, such as a document open in an editor, still fail
   after the retries. Tests hold the destination or the staged file for
   100 ms; they failed before this change.
5. **Helper lifetime.** tokio's `kill_on_drop` covers cancellation, but not a
   crashed parent. Done on 5 December 2026: every media, audio, video and
   call helper joins one kill-on-close job right after it starts (the PDF
   helper has its own, joined before it runs), so it ends with Heya however Heya ends. The
   job sets no UI limits, so it nests in a terminal's or cargo's job. The
   storage restart's successor is deliberately left out. A test terminates a
   parent with two helpers that never read stdin and checks that both end;
   without the job they survive. No Windows media helper does device or
   decoder work yet; helpers added in phases 2 and 3 must call
   `windows_native::tie_helper_to_heya` after spawning.
6. **Suggested filenames.** The sender's document name is passed straight to
   the save dialog ([downloads.rs:248](../src/downloads.rs#L248)). Windows
   rejects `<>:"/\|?*`, control characters, reserved device names (`CON`,
   `NUL`, `COM1`…) and trailing dots or spaces, and `:` names an alternate data
   stream. Sanitize in the Windows picker adapter. Done on 4 December 2026:
   `downloads_picker::windows_file_name` replaces those characters with `_`,
   prefixes reserved names with `_` and keeps at most 255 UTF-16 units.
7. **Credential failures.** `keyring_failure` ([storage.rs:50](../src/storage.rs#L50))
   classifies typed causes only on Linux and macOS. Only `KeyringUnavailable`
   is retried automatically, and Windows never produces it, so a Credential
   Manager failure is shown once and waits for **Connect**. That matches
   Credential Manager, which has no locked or still-starting state. Real
   Credential Manager behavior still needs the opt-in keyring test.
8. **Console window.** No `windows_subsystem` attribute was set, so a release
   build started from Explorer also opened a console. Done on 4 December
   2026: release builds use the GUI subsystem and attach to the parent console
   only to print ([Phase 1 progress](#phase-1-progress)); debug builds keep the
   console.

## Phased plan

Each phase ends with recorded evidence, as on the other platforms.

| Phase | Work | Done when |
| --- | --- | --- |
| 0. Bring-up | Install the toolchain; run the Windows workflow; fix compile, lint and test failures without changing Linux/macOS behavior; run `--demo` locally | CI passes; the demo starts on this machine's Radeon RX 550 with D3D12 and with `--software-rendering`; Linux and macOS CI unchanged |
| 1. Text client | Opt-in Credential Manager test; restart race; dialogs and filename sanitization; Mark of the Web; manifest, icon, subsystem and logs; emoji coverage; isolated PDF helper | The owner deliberately pairs, resumes, sends and receives on Windows; attachment send and download work; the PDF fixture, rejection and cancellation tests pass on Windows |
| 2. Audio | WASAPI playback, Opus/Ogg, voice recording, device settings, call audio | The voice-message and call checks from [voice messages](voice-messages.md) and [audio calling](audio-calling.md), on Windows hardware |
| 3. Video | Media Foundation playback; video calls | Synthetic video fixtures play; the cancellation and teardown tests pass |
| 4. Desktop integration | Taskbar badge, notifications, single-instance activation, installer and signing | A clean install passes smoke tests and uninstalls cleanly |
| 5. ARM64 | `aarch64-pc-windows-msvc` builds of Heya, SQLCipher, libopus and Skia; an ARM64 package | The synthetic suite and the demo pass on Windows on Arm hardware. The owner has none, so this needs an Arm CI runner or a borrowed device; until then ARM64 stays unvalidated |

State on 5 December 2026: the work in every row is implemented. CI meets
phase 4's condition on both architectures. It meets phase 5's with the
`windows-11-arm` runner standing in for Arm hardware: the suite, demo start-up
and installer pass there. Phase 3's synthetic clips play in CI. The other
conditions need the owner on real hardware: the local demo, pairing and
messaging, the audio and camera checks, and the installed build's
notifications, badge and links. Echo cancellation waits for the owner's test
call; builds stay unsigned (decision 3).

Windows 11 on Arm can also run the x64 build under emulation. Windows 10 on
Arm cannot: it emulates only 32-bit x86.

## Decisions for the owner

1. **Media stack: decided on 2 November 2026, native.** WASAPI, Media
   Foundation and in-process libopus, as in the table above. GStreamer stays
   Linux-only, as it is for macOS.
2. **Minimum version and architecture: decided on 2 November 2026.** Windows
   10 or later on x64, with no specific Windows 10 release. Rust's
   `x86_64-pc-windows-msvc` target and Direct3D 12 set the Windows 10 floor.
   Nothing used so far needs a later release: CNG's predefined algorithm
   handles shipped with the first Windows 10 release, and Windows.Data.Pdf,
   Direct2D on WARP and Job Objects are older. Raise the minimum only when a
   needed API requires it, and record which. ARM64 is phase 5. Exception, on
   3 November 2026: color emoji need version 1607, because Skia draws the
   bundled font's PNG glyphs through `IDWriteFontFace4`. Earlier releases
   would draw them blank; the rest of Heya does not depend on 1607.
3. **Packaging: decided on 5 December 2026.** An Inno Setup installer,
   installed per user under `%LOCALAPPDATA%\Programs` without an
   administrator prompt. Notifications get their identity from the Start-menu
   shortcut's AppUserModelID. Builds are unsigned, decided on 5 December
   2026; the switched-off signing step stays only in case that changes.
   On the same day: ARM64 (phase 5) is validated on a GitHub Windows Arm
   runner, and echo cancellation for calls waits for the owner's test call.
4. **Native bindings.** The `windows` crate (already locked) is proposed,
   with `#![allow(unsafe_code)]` limited to a `windows*` module as in
   `macos.rs`. New native dependencies change `Cargo.lock`; update it with
   Cargo on a development machine.
5. **Project guidance: done on 2 November 2026.** `AGENTS.md` lists Windows
   as an active target, with native services scoped to Windows and no
   regressions on Linux or macOS.

## What validation will and will not establish

The CI job establishes compilation, lint and synthetic tests on a hosted
Windows Server VM, plus demo startup on its virtual display adapter. It does
not establish real-GPU D3D12 behavior, DPI or scale changes, IME, clipboard
exchange with other applications, Explorer drops, Credential Manager
persistence across sign-out, sleep/resume, or live-account compatibility.
Those need deliberate checks on Windows hardware.
