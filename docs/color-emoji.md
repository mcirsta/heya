# Color emoji text rendering

Heya uses the platform emoji font through Slint/Skia for chat text, reaction
badges, previews and the composer. No emoji image overlay, extra control, timer,
or worker is created. Original UTF-8 text remains in the selectable TextInput.
The existing virtual timeline caches presentation rows and exact bubble geometry.

The macOS picker checks installed Apple Color Emoji support with CoreText once
on the startup background worker. It omits entries that fall back to LastResort
or split into multiple emoji cells, including Emoji 17 entries unavailable on
macOS 15. Joined glyphs that overlap within one cell, skin tones, flags and
keycaps remain supported. This only filters picker choices; received/stored
text is never removed or rewritten.

Linux applies the same picker filtering to installed Noto Color Emoji using
Slint's existing Parley/fontique dependencies. It shapes full sequences, rejects
missing glyphs or fallback to another font, and excludes sequences wider than
1.5 ordinary emoji cells. Coverage is cached on the startup background worker,
including skin-tone variants. Search, categories and recent/frequent choices
share this filter; no font is bundled or downloaded.
If the font is missing or unusable, the picker explains how to install it and
asks for an application restart, instead of silently showing no choices. On
Arch Linux the package is `noto-fonts-emoji`. This status uses the same startup
cache; opening the picker does not rescan fonts.

Incoming reactions preserve their original Unicode even when the local
catalogue or font does not recognize it. Short unknown sequences follow the
existing encrypted reaction storage and native text rendering paths, including
replacement and removal. They may display a missing-glyph box on older fonts;
no replacement artwork is fetched. Payloads remain bounded to 256 UTF-8 bytes
and exclude control characters. Picker filtering only controls offered choices.

The pinned ZapFast `src/markup.rs::layout` enlarges messages containing one to
three emoji to 2.4 times the body size. Heya applies the same display rule using
Unicode grapheme boundaries and the existing `emojis` database; mixed text and
four or more emoji keep normal text size. Full sequences (ZWJ, skin tone, flags,
keycaps) count as one. Whitespace does not count, and VS15 requests text style.
The visible body and both size probes share the same font size.

## Isolated text-shaper patch

Slint 1.18.1 uses Parley 0.11.1. Parley appends the generic Emoji family after
the requested text-family stack, which in Slint includes generic SansSerif and
SystemUi. On this Linux installation a monochrome fallback covers common faces;
Inter itself covers symbols such as the heart. Those fonts win before Noto Color
Emoji can be tried. The existing picker avoided this with an explicit emoji font.

`vendor/parley` is the unmodified crates.io 0.11.1 source except for
`patches/parley-color-emoji.patch` and, on top of it, the Windows-only
[inline emoji size](#windows-inline-emoji-size) patch. The first patch prefers
the platform's generic Emoji family for emoji clusters, retaining the original
stack if the emoji font lacks a glyph.
An explicit VS15 text selector retains ordinary text-family priority. Digits, #
and * only prefer the emoji font inside a keycap sequence. Latin text,
numbers, punctuation and other scripts retain their existing font stack.
No font paths, Fontconfig changes, bundled font, or renderer changes are needed.

- Base crate SHA256: `22d2ff88bd3f7d68d1d9b09c7e6209f9a8e8c05088295140a2bcf2e9b17038c5`
- Patch SHA256: `e9c1c2c123ae657252b2882664e7264624e667e03c611430f398f9dc5fe5143e`
- Upstream: <https://github.com/linebender/parley>
- Retain the upstream Apache-2.0/MIT notices in `vendor/parley`.
- Candidate upstream fix: emoji-family priority plus explicit text presentation;
  no upstream submission has been made.

On macOS the patch prefers Apple's UI emoji face, which matches the system text
font's ascent and descent, before the generic emoji family. The ordinary Apple
emoji face has different line metrics: with Slint's fixed line height, inserting
an emoji moved the line's baseline up by about 0.5 points at 14.5-point text.
The UI face keeps plain text, mixed text and emoji-only wrapped lines on the same
baseline grid. The generic family remains a fallback if the UI face is absent.

The same patch also contains a macOS-only visual workaround: positioned Apple
Color Emoji glyphs move down by 0.125 em, leaving text, advances and line metrics
unchanged. This applies to both mixed text and emoji-only messages. All added
fields and positioning code are gated by `target_os = "macos"`; Linux's emoji
selection and positioning remain unchanged. The small adjustment compensates
for the elevated baseline observed with Skia's byte-loaded Apple emoji font.
See the [upstream report and standalone reproduction](upstream/macos-emoji-baseline.md)
for evidence and the limits of this workaround.

## Windows inline emoji size

On Windows only, `patches/parley-inline-emoji-size.patch` (applied after the
color-emoji patch) draws an emoji cluster 1.15 times larger when the shaper reaches its font by falling
back from the requested text families (`parley::INLINE_EMOJI_SCALE`). A Text
that names the emoji family itself, such as the picker, keeps its size.

The scaled run is shaped and drawn at 1.15 times the font size, so advances,
caret positions and hit testing follow the larger glyphs. Its line metrics (ascent,
descent and line height) stay at the text size, so lines keep their height and
baseline grid. The glyphs move down by 0.15 of the distance from the
baseline to the centre of the emoji font's box, which centres the enlarged box
on the unscaled one. macOS's Apple emoji offset uses the same per-run field and
is unchanged; on Linux and macOS the scale is 1.

Messages of one to three emoji divide their 2.4× font size by
`Metrics.emoji-scale` and multiply their line height by it, so their emoji and
lines keep the size they had. A UI test checks that `Metrics.emoji-scale`
equals the shaper's factor. Tests and limits are listed under
[Text in docs/windows.md](windows.md#text).

The factor is the largest that keeps the emoji inside its line. Text items
clip to their box, and the composer, message text, captions and other boxes
are exactly as tall as their lines. WhatsApp for Windows draws 20 px emoji in
15 px text (4/3), which Heya matched until 16 December 2026; that size reached
about 0.6 px above and 1.9 px below an 18 px Inter line, and a tight box cut
3–6% of each emoji. Message text hid this with 3 px of unseen room; the
composer and the other boxes did not. At 1.15 the room is gone and
`inline_emoji_fit_inside_their_text_line` checks the fit. A larger emoji would
need taller lines, not more room around single boxes.

## Validation

Pure tests cover sizing of complete sequences, text, punctuation and selectors.
The shared Slint test checks original text, narrow/wide resizing, both themes,
measurement and containment. Native pixel checks and optimized timings are kept
in `.prep/validation/color-emoji-20261017/`; these exercise synthetic data on a
private Xvfb display, not the owner's account or compositor.

On 19 October 2026, the optimized default-feature suite passed 202 tests
(three deliberate skips), including unknown reaction Unicode across encrypted
reopen, replacement and removal, malformed payload limits and wide/narrow
missing-font notice containment. Clippy passed with and without GStreamer.
A native offscreen check with only Inter available confirmed the missing-font
guidance. No fonts or desktop settings were changed.

Sequential optimized comparisons against the previous installed Linux binary
used Xvfb and Skia/OpenGL with 10,000 synthetic emoji-heavy messages. These are
single-run render CPU/layout measurements, not evidence of a speedup or desktop
compositor/GPU presentation performance:

| Workload | Render CPU p95, previous → fixed | Timeline layout p95, previous → fixed |
| --- | --- | --- |
| Chat scrolling | 14.66 → 14.13 ms | 0.22 → 0.21 ms |
| Scrolling with picker/category activity | 24.20 → 21.56 ms | 0.24 → 0.23 ms |

To retain Slint's element metadata for optimized headless UI assertions, use
`cargo test --release --locked --config 'profile.release.build-override.debug-assertions=true'`.
Normal `cargo test --locked` already includes this metadata.

Linux uses the installed Noto Color Emoji. macOS uses Apple's UI emoji face, with
synthetic checks for mixed text, standalone emoji, sequences, ordinary text and
horizontal spacing, plus wrapped-line baseline checks at 1×/2× display scales
and an offscreen Skia font-loading comparison. Windows bundles Noto Color
Emoji and puts it first in the generic emoji family; Skia CPU tests check its
color, size and baseline, but not yet in a native window
([docs/windows.md](windows.md#emoji)).

To reproduce the synthetic display and emoji-heavy timing workload after an
optimized build:

```sh
cargo build --release --locked
HEYA_TEST_RENDERER=winit-skia-opengl scripts/ui-offscreen.sh --framebuffer /tmp/heya-emoji.png --demo-chat 13 --size 1200x800
HEYA_BENCHMARK_CHAT_EMOJI=1 HEYA_TEST_RENDERER=winit-skia-opengl scripts/ui-offscreen.sh --ui-benchmark
```
