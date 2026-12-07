# Viewing PDF documents

Clicking a received or sent PDF card opens it in Heya, in a full-window viewer
styled like the photo viewer. It shows one page at a time with **Previous page /
Next page** (also Left/Right, Page Up/Page Down, Home/End), **Zoom in / Zoom
out** (1×, 2×, 4×; also `+`, `-` and Space), **Download document** (the ordinary
Save As flow) and **Close document** (or Escape). Changing chats closes it.
Other document types keep their card without opening.

## Data path

- The presenter publishes the wanted view (chat, message, page, pixel size and
  an attempt counter) through a coalescing watch channel. Navigation, zooming and
  resizing never queue work, and stale results for another document are ignored.
- `pdf_viewer` looks the message up in the archive, accepts only a document of at
  most 64 MiB, and downloads the original through the protocol adapter into RAM.
  The SDK checks its MAC and declared hashes; the length is checked as well. The
  viewer has its own transport permit, so it waits neither for automatic
  previews nor for a large Save As. Nothing is written to disk, and the document
  is not cached: closing releases it, and reopening downloads it again.
- Pages are rendered by the existing isolated helper (`pdf_preview`): sandboxed
  Poppler (`pdftoppm`/`pdfinfo` in Bubblewrap with resource limits) on Linux,
  Quartz in a [sandboxed](macos.md#pdf-helper-sandbox) Heya worker process on
  macOS, and the built-in Windows PDF engine in a confined, Low-integrity worker process on Windows
  ([details](windows.md#pdf-previews)). The PDF goes in over a pipe,
  a PNG of one page comes back, with a ten-second limit. PNG decoding runs on the
  bounded decode pool. Only the current page's pixels are retained.
- The render size follows the fitted page size × zoom × the display scale,
  rounded up to 256 pixels and capped at 3,200. A new page renders at once.
  A sharper copy after resizing or zooming waits until changes have settled for
  150 ms; a smaller view reuses the existing page. A superseded render's helper
  is killed rather than awaited.
- Before each page, the archive must still return the same envelope for that
  chat and message, so a deleted, expired or otherwise unavailable message stops
  serving pages.

## Failures

Offline, unavailable, oversized, unverifiable and non-PDF documents show a
message in the viewer. A failed download or page is not retried automatically:
clicking the message retries. A page failure keeps the last good page visible,
and resizing does not loop on it. On Linux, viewing needs `poppler` and
`bubblewrap` (`sudo pacman -S poppler bubblewrap`), as the received-card previews
already do.

## Validation

Synthetic tests cover page navigation superseding and killing in-flight renders,
page clamping, resize settling into one render, reuse for smaller views, size
bounds, failed pages awaiting an explicit retry, close releasing the document,
offline/retry, disconnect during download, non-PDF rejection, one download per
open, and the real sandboxed Poppler helper rendering both pages of the synthetic
fixture at upscaled HiDPI sizes. The same real-helper test passes with the
confined Windows worker on Windows 10. The Slint check opens the viewer through the
card's own target and checks containment and aspect at five window sizes,
navigation, zoom, stale results, retry, Download, Close and chat changes.

The real-helper test also passes with the sandboxed Quartz worker on an Intel Mac
running macOS 15.8.1.

These do not establish live-account downloads of real documents.
