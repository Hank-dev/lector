# Changelog

## Unreleased

- Native GTK4 PDF reading with continuous, single, and dual-page layouts.
- Search, outlines, thumbnails, page labels, navigation history, and rotation.
- Local highlights, notes, and persistent reading positions.
- Interactive form filling, added text, ink drawings, and Save a Copy.
- Printing, presentation mode, encrypted PDFs, and file-change detection.
- Live Omarchy themes and normal, inverted, or theme-following PDF colors.
- Public contribution and security documentation, GitHub issue templates,
  automated regression/security checks, and staged installation support.
- Sign… (Ctrl+Shift+S): a signature drawn once on a pad, optionally saved in
  a private file, and placed with a click, with a live preview, resizing and
  whole-signature undo.
- Draw: a click leaves a dot, and the page is re-rendered when the pen rests
  instead of after every stroke.
- Rendering: recolouring for Follow Omarchy and Inverted colours is 25 to
  40 times faster on text pages (about 540 ms to 15 to 28 ms for a HiDPI
  page); the next page is rendered while the view rests; pen, selection and
  typing repaint only their own page.
- Start-up no longer runs `omarchy font current` (about 60 ms); the font
  comes from the fontconfig `monospace` alias.
- Find: Enter and Shift+Enter step through matches; the result list shows
  the first 400 matches instead of one row per match.
- Thumbnail rows keep their size while thumbnails fill in.
- Letter keys no longer run reader shortcuts while Draw, Sign or Add Text is
  active.

The package currently identifies itself as 0.1.0. This changelog does not
imply that a tagged release or prebuilt binary has been published.
