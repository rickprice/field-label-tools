# Field Label Tools

A small toolchain for labeling field photo shoots with a QR code at
capture time, then splitting and organizing the resulting photos
afterward.

## Workflow

1. **`label-qr-gui`** ("QR Field Data") — a fullscreen appliance (meant to
   run under a tiling WM like XMonad) with a metadata form on the left
   and a large, high-contrast QR code on the right. Fill in Client /
   Project / Location / ID / Name, photograph the screen as the first
   frame of a shoot, then press **Next** (or hit Enter in the Name
   field) to bump the ID and clear the Name for the next shoot while
   keeping Client/Project/Location. **Print** opens your system's own print
   dialog, where you pick the printer, and prints the current QR code
   with its caption (as vector graphics, so it stays crisp at any size).
   On Linux that is the desktop's print dialog through the XDG desktop
   portal (GNOME, KDE and most other desktops run it); without a portal,
   Print falls back to opening the label in your default web browser to
   print from there. This is for printing a physical card on paper that can
   be held up to a camera instead of (or alongside) the on-screen
   appliance — handy for handing the same label to several cameras in
   turn. Extra, project-specific fields are grouped into named
   **Metadata Sets**, picked from a dropdown, configured with `--config
   fields.json` — **the exact same JSON sidecar file format** (and, if
   you point both tools at the same path, the exact same file) the web
   page below uses; see
   [`fields.example.json`](label-qr-gui/web/fields.example.json), which
   includes a "Church Photos" example with multiline People/Address/
   Phone Numbers fields. Their values are embedded in the QR's JSON
   payload alongside the built-in fields, under `"extra"`. A "Plain" set
   (no extra fields) is always available even if you don't define one
   yourself. ✅ implemented.

   **[`web/index.html`](label-qr-gui/web/index.html)** is a browser-based
   alternative to the native GUI — a single self-contained HTML file (no
   build step, no server, no network access required) with the same five
   built-in fields, the same JSON payload shape, and the same "Next"
   semantics, so `photo-splitter` can't tell which one produced a given
   QR code. Open it directly from a phone's local storage (`file://`,
   fully offline) or host it anywhere static (e.g. GitHub Pages) and "Add
   to Home Screen." Extra fields are grouped into named **metadata sets**
   picked from a "Metadata Set" dropdown (a project with more than one
   kind of shoot — survey vs. inspection, say — can define one field set
   per kind instead of a single fixed list) via the same JSON sidecar
   file format the native GUI's `--config` takes: copy
   [`fields.example.json`](label-qr-gui/web/fields.example.json) to
   `fields.json` next to `index.html` (only takes effect when the page is
   fetched over http(s) — some browsers block `fetch()` of local files
   opened via `file://`) or edit the `DEFAULT_FIELD_SETS` object near
   the bottom of `index.html` directly, which works either way. A "Plain"
   set (no extra fields) is always available even if it isn't explicitly
   listed. Any field can set `"multiline": true` for a bigger text area
   instead of a single-line box (see fields.example.json's "Church
   Photos" set: People/Address/Phone Numbers). QR
   encoding is handled by a vendored, unmodified copy of Kazuhiko Arase's
   MIT-licensed [qrcode-generator](https://github.com/kazuhikoarase/qrcode-generator)
   — see the license comment at the top of its embedded `<script>` block.
   Installed via `cargo install`/crates.io rather than a GitHub checkout?
   `label-qr-gui --export-web <DIR>` writes `index.html` and
   `fields.example.json` into `DIR` (both are embedded in the binary via
   `include_str!`) instead of launching the GUI. ✅ implemented.

   Both the web page and the native GUI have a **Timecode Warble**
   section, independent of the QR code — a "Start Timecode" button plays
   a continuous SMPTE LTC audio signal (24/25/29.97-Non-Drop/29.97-Drop-
   Frame/30fps) through the device's audio output (the Web Audio API on
   the page, [`cpal`](https://crates.io/crates/cpal) in the native GUI —
   same bit-generation logic ported between the two, see the
   `field-label` crate's `ltc.rs`). Feed
   that into a camera or audio recorder's mic input to help auto-sync
   tools (DaVinci Resolve, PluralEyes, etc.) align multiple cameras/audio
   recordings afterward. It jam-syncs to the device's own clock when
   started and then free-runs — there's no external time reference, so
   how well multiple devices line up depends on how well their clocks
   already agree. The timecode's user bits also repeat the shoot's
   built-in fields (Client / Project / Location / ID / Name and the
   time), so `photo-splitter` can file a recording from its audio alone
   (see below). Extra fields are **never** put in the audio: that's
   where personal details like names, addresses and phone numbers go,
   and an audio track gets passed around far more than a QR photo.
   Pressing **Next** while the timecode plays switches the audio to the
   new shoot within a second or two. ✅ implemented.

   **Opening the web page pre-filled.** Another app can link to the
   page with the built-in fields already set, e.g.
   `index.html?client=Acme%20Co&project=P1&location=North%20Ridge&id=7&name=intro`
   (the same parameters after `#` also work, for a copy opened from a
   local file). The `field-label` crate's `link::Prefill` builds these
   links. ✅ implemented.
2. **`photo-splitter`** — a CLI that walks a directory of time-ordered
   photos, treats each QR-code frame as the start of a new group, and
   moves everything up to the next QR frame into
   `<Client>/<Project>/<Location>/<Name>/<yyyy-mm-dd>/`, writing a
   `metadata.yaml` file (the decoded QR payload verbatim) inside each
   folder. The date comes from the marker's embedded `timestamp_utc`,
   not the photo's own EXIF capture time. The exact same QR code
   photographed more than once (e.g. a printed copy shown to several
   cameras in turn, or an on-screen one re-photographed by mistake) just
   merges all of that marker's files into the one directory, rather than
   erroring or creating duplicates. If two *different* shoots share
   Client/Project/Location/Name *and* land on the same day, the second
   one's ID is appended to the date (`<yyyy-mm-dd>_<ID>/`) to
   disambiguate — ID stays invisible in the common case, only showing up
   when it's actually needed. Photos themselves are ordered by EXIF
   `DateTimeOriginal` (falling back to file mtime), and each group is
   only moved once its boundary is known — i.e. once the next marker (or
   the end of the directory) is found — so an interrupted run never
   leaves a group half-moved. Any files before the first marker are left
   in place with a warning rather than guessed at. A blank built-in
   field (e.g. a QR payload captured before `client` existed) can be
   filled in with a configured default — see "Configurable field
   defaults" below — and if no default is configured, it's left blank:
   `sanitize`d to `_` in the folder path, and omitted entirely from the
   XMP sidecar rather than appearing as an empty tag. ✅ implemented.

   **Recordings labelled by their timecode.** Video and audio files
   (WAV/BWF/FLAC/MP3/M4A/AAC/OGG/Opus) whose audio carries the Timecode
   Warble are filed by the label in it: into the folder of the same
   shoot (same Client/Project/Location/ID/Name and date) if there is
   one, keeping that folder's `metadata.yaml`, or into a new one
   otherwise. Every channel of every audio stream is checked
   separately, so timecode on one channel of a stereo input with a mic
   on the other works. A recording never starts or splits a photo
   group, since a recorder's files can land in the middle of another
   camera's photos. Videos are still checked for a QR marker first,
   exactly as before; an audio file with no timecode label is left in
   place. Needs `ffmpeg`/`ffprobe` on PATH. ✅ implemented.

   **PDFs labelled by a QR code.** A PDF (a signed release, a scanned
   form, a label printed to PDF from the web page) with a label QR code
   on one of its pages is filed by that label, the same way as a
   recording: into the folder of the same shoot if there is one, or a
   new one otherwise. Pages are searched from the **last page toward
   the first** (the last 20 pages at most), stopping at the first page with a label on it, so put
   the label at the end of a document. Both vector QR codes and scanned
   pages work. A PDF never starts or splits a photo group (its file time
   says nothing about where it belongs among the photos), and a PDF with
   no label is left in place. Pages are rendered with
   [hayro](https://github.com/LaurenzV/hayro), a pure-Rust renderer, so
   there is nothing extra to install; encrypted PDFs can't be read and
   are left in place with a warning. ✅ implemented.

   RAW files (CR2/NEF/ARW/DNG/ORF/PEF, matching `darktable-import-xmp`'s
   supported list) are the primary target; JPEG/PNG/TIFF/BMP/WebP are
   also supported. By default, RAW files are decoded with LibRaw's
   `dcraw_process` pipeline, run in `half_size` mode (block-average
   demosaic — quarter resolution, much faster than full AHD/VNG
   interpolation, and QR detection doesn't need photo-quality output)
   with default white balance and LibRaw's default gamma/brightness
   curve — the same kind of default rendering most RAW viewers,
   including Darktable itself, produce. This is slower per file than
   reading the embedded EXIF thumbnail, but much more reliably
   bright/contrasty enough to find the QR regardless of the as-shot
   exposure. Files are decoded in parallel across all available CPU
   cores (`rayon`); real-world testing against 21 Canon CR2 files
   (~40MB each) found the whole batch decodes in well under 15 seconds
   on a 12-core machine. Before detection, the image is given a light
   blur — a dark, high-ISO photo's sensor noise can otherwise produce
   huge numbers of spurious QR-candidate matches (one real test file
   went from 90+ seconds to ~150ms once this was added, with no change
   in which markers were found). Pass `--fast` to scan
   the EXIF thumbnail instead (much faster, but thumbnails are often
   small — commonly ~160×120, sometimes framing far too little of the
   scene to resolve the QR even at that resolution — and some cameras
   omit one entirely, so a marker frame scanned this way can be missed
   and silently merged into the previous group; confirmed in practice,
   not just in theory). Run with `--dry-run` first and check the log
   output (`RUST_LOG=debug` for more detail) before trusting either
   mode on a real shoot, especially the first time with a new camera.

   **If you build/run outside the `flake.nix` package or dev shell**,
   set `OMP_NUM_THREADS=1` yourself. `libraw_r` links `libgomp`
   (OpenMP), and without this, each of rayon's per-file worker threads
   spawns its own OpenMP thread team internally — e.g. 12 rayon workers
   × ~12 OpenMP threads each can oversubscribe a 12-core machine ~12x,
   turning the intended parallel speedup into thread-contention
   thrashing instead. The Nix package and dev shell both set this for
   you already.

   To see *why* a particular marker frame wasn't recognized, run with
   `RUST_LOG=trace`: every photo's exact QR-scan image (the LibRaw
   output, EXIF thumbnail, or plain decoded raster, whichever applies)
   is saved into a `_qr_debug/` folder next to it, named
   `<original filename>.jpg`. This writes one JPEG per photo, so it's
   gated behind `trace` rather than `debug`.

   **Darktable XMP sidecars.** If a tag prefix is configured (see
   below), every photo also gets a `<filename>.xmp` sidecar with
   Client/Project/Location/Name (and any `extra` fields) written as
   Darktable hierarchical tags under that prefix — e.g.
   `PricePixel|Project|...`, `PricePixel|Location|...`. This mirrors the
   two XMP fields Darktable itself writes for hierarchical tags
   (confirmed against a real Darktable-generated sidecar): `dc:subject`
   (a flat, deduplicated set of every tag-tree segment) and
   `lr:hierarchicalSubject` (the actual pipe-joined paths). A blank
   field (no value, and no configured default — see below) is omitted
   from both entirely, rather than appearing as an empty tag. ID and
   `timestamp_utc` are deliberately *not* tagged — they're bookkeeping,
   not something you'd browse photos by — but both are still in
   `metadata.yaml`. No `darktable:*` processing-history fields are
   written, since these sidecars are for photos Darktable has never
   seen; this relies on Darktable's import reading foreign/minimal XMP
   for metadata the same way it does for e.g. Lightroom-originated
   sidecars (no edit history, since there isn't any) — **verify this
   against a real Darktable import** before relying on it, since it
   isn't something testable without a running Darktable instance.

   The tag prefix resolves, in order: `--tag-prefix <value>` >
   `--config <path>` (a path given explicitly this way is a hard error
   if missing/invalid) > the default config file at
   `~/.config/photo-splitter/config.toml` (silently skipped if absent —
   no prefix configured means no XMP sidecars are written at all,
   everything else works the same).

   **Configurable field defaults.** The same config file can also set
   `default_client`, `default_project`, `default_location`, and/or
   `default_name` — fallback values filled into a photo's Client /
   Project / Location / Name whenever that field comes out blank from
   the QR payload (e.g. an older payload from before `client` existed,
   or simply an unset field). There's no `--default-client`-style CLI
   flag for these, unlike `--tag-prefix`; they're meant to be set once
   per install (e.g. "I'm always shooting for Acme Co") rather than
   vary per run. A field with no configured default is left blank:
   `sanitize`d to `_` in the folder path (as always), and omitted
   entirely from the XMP sidecar — see above.

   ```toml
   tag_prefix = "PricePixel"
   default_client = "Acme Co"
   ```

   A separate import step for grouping isn't part of this repo — see
   [`darktable-import-xmp`](../darktable-import-xmp), a sibling tool that
   sets Darktable's `group_id` directly (not something storable in a
   portable sidecar), for how that would be done if it turns out to
   matter.

## Configurable metadata

Client / Project / Location / ID / Name are built in and always present.
Additional fields are grouped into named Metadata Sets (selectable from a
dropdown) and configured per project with a JSON file — **the same one
file works for both the native GUI and the web page** (see
[`fields.example.json`](label-qr-gui/web/fields.example.json)):

```json
{
  "Survey": [
    { "name": "Surveyor" },
    { "name": "Notes", "reset_on_next": true }
  ],
  "Church Photos": [
    { "name": "People", "multiline": true },
    { "name": "Address", "multiline": true }
  ]
}
```

`reset_on_next` clears a field on "Next", like Name; default is to
persist, like Project/Location. `multiline` gets a bigger text area
instead of a single-line box.

Pass it to the GUI with `label-qr-gui --config fields.json`. A "Plain"
set (no extra fields) is always available even if you don't define one
yourself — and a project's Metadata Sets only need to be written once,
in one file, for both front ends. Each configured field's value ends up
in the QR's JSON payload under `"extra"` (empty values are omitted),
e.g.:

```json
{"client":"Acme Co","project":"P1","location":"North Ridge","id":3,"name":"overview","timestamp_utc":"2026-11-26T00:10:00Z","extra":{"Surveyor":"J. Price"}}
```

The QR also always embeds `timestamp_utc` (RFC 3339, UTC, second
precision) — the time the QR was last redrawn, not shown on the form
itself. The app forces a repaint at least once a second so this stays
current even if the form sits idle before the screen is photographed.

`photo-splitter` treats `"extra"` as an open map (field names it's
never seen are still valid) rather than a fixed schema, since the set
of extra fields varies per project/config file, and writes it into
`metadata.yaml` verbatim.

## Shared library: `field-label`

Everything about the label format lives in one library crate that
other programs can depend on too (e.g. a scheduling app that wants to
show a shoot's slate or match footage to shoots):

- `LabelPayload`: the QR JSON, and `timecode_json()` (built-ins only).
- `ltc`: an SMPTE LTC sample generator with the label in its user bits.
- `decode`: timecode frames and labels from recorded audio samples.
- `qr`: a label's QR code as SVG (feature `qr`, on by default); label
  QR codes from a photo or video frame (feature `qr-decode`).
- `link`: links that open the web page with the fields pre-filled.
- `locate`: where a given timecode falls in a recording (see
  `ltc-locate` below).
- `media` (feature `media`): labels from video and audio files via
  ffmpeg, QR codes in video frames first, then audio timecode.
- `pdf` (feature `pdf`): label QR codes in PDF documents, searching
  the last 20 pages from the last one back (`pdf::find_label(path)`
  gives the page, counted from 1, and the label; `try_find_label` says
  why a file couldn't be read; `find_label_in_bytes` takes a PDF
  already in memory, such as an upload). Pure Rust, no system
  libraries or programs; needs Rust 1.92+.
- `raw` (feature `raw`): camera RAW photos as grayscale images to find a
  label QR code in, via the system's LibRaw.

```toml
field-label = { git = "https://github.com/rickprice/field-label-tools", features = ["media"] }
```

### `ltc-locate`: exact time and position of any moment in a recording

Every metadata packet in the timecode also carries the exact UTC time
(to the microsecond) at which its first frame played, read from the
generating device's clock with the audio output latency added. So
from any recording of it you can get the exact UTC time of every point
in the file, and the point in the file of any timecode or UTC time --
which lines up recordings from *different* devices, as long as each
device's clock is internet-synced (phones and most computers are).

```sh
cargo install --path field-label --features media   # needs ffmpeg at run time

ltc-locate clip.wav
#   rate: 29.970 fps drop-frame
#   first: 10:04:58:03 at 0.033354s (sample 1601)
#   last: 10:05:04:02 at 5.939271s (sample 285085)
#   file start: 10:04:58:02 + 0.000 frame
#   file start UTC: 2026-12-05T04:00:00.100010Z (5 anchor(s))
ltc-locate clip.wav 10:05:00:00 2026-12-05T04:00:03.5Z
#   10:05:00:00  2026-12-05T04:00:01.968535Z  1.868525s  sample 89689
#   10:05:01:15  2026-12-05T04:00:03.500000Z  3.399990s  sample 163200
```

Each line is the moment's timecode, its exact UTC time, and where it
starts in the file (seconds, and samples at 48kHz). Offsets can be
negative or past the end when the moment is outside the recording
(marked "outside recording"). Every channel of every audio stream is
checked. How exact the UTC time is depends on the generating device's
clock and its reported output latency, usually a few milliseconds. The
timecode itself lines up recordings of the *same* generator to
well under a millisecond.

The same is available as a library: `media::audio::timecode_track(path,
window)` returns a `locate::Track` with `locate(timecode)` (sample,
seconds, UTC), `timecode_at(sample)`, `utc_at(sample)` and
`sample_at_utc(utc)`; `locate::Track::from_frames(..).with_packets(..)`
does the same for samples you decoded yourself.

## How long to record

**Timecode audio.** The label in the timecode repeats back to back,
each copy protected by Reed-Solomon error correction (up to 32 parity
bytes): a decoder fills in frames it lost or misread, a copy whose
start was cut off is rebuilt from its neighbour, and two damaged copies
are combined into one good one. Each copy's CRC still has to check out,
so a repaired label is never a wrong one. Measured with the decoder in
this repo, worst case over every starting point, shortest clip that
still gives the label:

| Label (JSON bytes) | Signal | 24 fps | 25 fps | 29.97 / 30 fps |
|---|---|---|---|---|
| typical, 124 | clean | 3.0 s | 2.9 s | 2.4 s |
| long, 210 | clean | 4.8 s | 4.5 s | 3.8 s |
| typical, 124 | 120 ms dropout every second | 5.0 s | 3.0 s | 2.7 s |
| long, 210 | 120 ms dropout every second | 4.9 s | 4.7 s | 6.4 s |

So **record at least 5 seconds of timecode, 10 to be safe**, and keep
the built-in fields short: a longer label takes longer to send and gets
less parity (a label over about 230 bytes gets none, and falls back to
the older unprotected packet). Only the first 5 minutes of a file
(`video_scan_window_secs`) are searched. `ltc-locate` needs one packet
with a clock for UTC times and two for a reliable frame rate, so give it
10 seconds too.

**QR code in a video.** Frames are checked every
`video_scan_interval_secs` (default 5 s) within the first
`video_scan_window_secs` (default 300 s) of the file, so **hold the QR
code steady and in focus for at least 6 seconds** (the interval plus a
second), within the first 5 minutes. Lower the interval in
photo-splitter's config file for shorter holds; scanning gets slower.

**QR code in a photo.** One sharp photo of it is enough.

## Project layout

```
field-label/       shared library (format, timecode, decoding, QR)
label-qr-gui/      GUI appliance (egui/eframe) — crate implemented
  web/             browser-based alternative, no build/install needed
photo-splitter/    CLI — crate implemented
```

This is a Cargo workspace; shared package metadata (version, edition,
license, repository) lives in the top-level `Cargo.toml`'s
`[workspace.package]`.

## Pre-built binaries

Every [release](https://github.com/rickprice/field-label-tools/releases)
has archives of `label-qr-gui`, `photo-splitter` and `ltc-locate` (plus
the browser version in `web/`) for:

| Platform | Archive |
| --- | --- |
| Linux x86-64 (glibc 2.35+, e.g. Ubuntu 22.04 or newer) | `…-x86_64-unknown-linux-gnu.tar.gz` |
| Linux ARM64 | `…-aarch64-unknown-linux-gnu.tar.gz` |
| macOS Apple silicon | `…-aarch64-apple-darwin.tar.gz` |
| macOS Intel | `…-x86_64-apple-darwin.tar.gz` |
| Windows x86-64 | `…-x86_64-pc-windows-msvc.zip` |

LibRaw is built in, so nothing needs installing to run them, except
ffmpeg if you work with video or audio files: see [ffmpeg](#ffmpeg)
below. `SHA256SUMS` lists
each archive's checksum. The binaries are not signed, so macOS may
refuse to open them at first: run `xattr -d com.apple.quarantine` on each,
or allow it under System Settings, Privacy & Security. Windows SmartScreen
may ask too ("More info", then "Run anyway").

They are built by `.github/workflows/release.yml` when a release is
published. To add them to an older release, run that workflow from the
Actions tab with the release's tag.

## ffmpeg

`photo-splitter` and `ltc-locate` run the `ffmpeg` and `ffprobe`
programs to read video and audio files. They aren't built in, so install
ffmpeg (which includes both) when you need any of these:

- **`photo-splitter` with videos** (`.mp4`, `.mov`, `.m4v`, `.avi`,
  `.mts`): looking for a QR label in the video's frames, reading a label
  from its audio timecode, and ordering it by the creation time recorded
  in the file.
- **`photo-splitter` with audio recordings** (`.wav`, `.bwf`, `.flac`,
  `.mp3`, `.m4a`, `.aac`, `.ogg`, `.opus`): reading a label from the
  timecode in the audio.
- **`ltc-locate`**, always: it only works on recordings.

Not needed for photos (JPEG and camera RAW), PDFs, `label-qr-gui`, or the
web page. Without ffmpeg, `photo-splitter` still sorts photos and PDFs;
it logs one error saying ffmpeg is missing, can't read labels from videos
or recordings, orders videos by file modification time, and leaves
recordings where they are.

Install it with your system's package manager:

| System | Command |
| --- | --- |
| Debian, Ubuntu, Mint | `sudo apt install ffmpeg` |
| Fedora | `sudo dnf install ffmpeg-free` (or `ffmpeg` from [RPM Fusion](https://rpmfusion.org/) for codecs like HEVC that some cameras record in) |
| Arch | `sudo pacman -S ffmpeg` |
| NixOS | nothing for `nix build .#photo-splitter` or `nix develop`, which include it; otherwise add `pkgs.ffmpeg` |
| macOS ([Homebrew](https://brew.sh/)) | `brew install ffmpeg` |
| Windows | `winget install Gyan.FFmpeg`, then open a new terminal so `PATH` picks it up |

Other builds are listed at <https://ffmpeg.org/download.html>; any of
them works as long as `ffmpeg` and `ffprobe` are on `PATH`. Check with:

```sh
ffmpeg -version
ffprobe -version
```

## Building

```sh
cargo build --release
```

Rust 1.92 or later is needed for `photo-splitter` (its PDF support);
the rest of the workspace builds on 1.85.

Binaries land in `target/release/`.

### NixOS

```sh
nix build .#label-qr-gui
nix build .#photo-splitter
nix run .#label-qr-gui
nix develop        # dev shell with rustc/cargo/clippy/rustfmt, the
                    # GUI's runtime libraries on LD_LIBRARY_PATH, and
                    # libraw + bindgenHook for field-label's `raw` feature (photo-splitter)
```

`photo-splitter` links against the system `libraw_r` library via
`bindgen` (see `field-label/build.rs`, `raw` feature); on NixOS this is handled by
`pkgs.libraw` + `pkgs.rustPlatform.bindgenHook` in `flake.nix`. On other
platforms, install LibRaw's dev package (e.g. `libraw-dev` on
Debian/Ubuntu) and a libclang (e.g. `libclang-dev`) before building.

`label-qr-gui`'s Timecode Warble feature links ALSA via `cpal` on Linux
(see `flake.nix`'s `alsa-lib`); on other platforms, install ALSA's dev
package (e.g. `libasound2-dev` on Debian/Ubuntu) before building.

## License

MIT — see [LICENSE](LICENSE).
