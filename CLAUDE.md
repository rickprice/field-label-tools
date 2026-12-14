# CLAUDE.md

Guidance for Claude Code (or any AI coding assistant) working in this
repository.

## Architecture

```
label-qr-gui/      egui/eframe appliance (window title/heading "QR Field
                    Data" -- renamed from "Field Label" 2026-11-26,
                    distinct from "Field Label Tools" the overall repo/
                    project name, which didn't change). LabelApp holds
                    the five built-in fields (Client/Project/Location/
                    ID/Name) plus `field_sets: Vec<FieldSet>` (named
                    Metadata Sets, each with its own `field:
                    Vec<ExtraFieldDef>`, loaded from an optional
                    `--config` JSON file -- see fields.example.json) and
                    `selected_set_index`; `extra: Vec<(ExtraFieldDef,
                    String)>` is rebuilt from
                    `field_sets[selected_set_index]` whenever the
                    "Metadata Set" ComboBox selection changes (losing
                    whatever was typed for the previously-selected set,
                    same as web/index.html's buildExtraFieldInputs()).
                    The JSON shape (`{"SetName": [{name, reset_on_next,
                    multiline}, ...], ...}`) is the exact same sidecar
                    format web/index.html's fetch()-based loader uses --
                    point both tools at the same file and they read
                    identically. Serde's default JSON map type doesn't
                    preserve key order, so `FieldSetsFile`'s hand-written
                    `Deserialize` (a `Visitor` implementing `visit_map`
                    that collects into a `Vec` instead of a `Map`)
                    preserves the file's own set ordering without
                    pulling in `preserve_order`. ensure_plain_field_set()
                    guarantees a no-extra-fields "Plain" set always
                    exists (checked case-insensitively against
                    "Plain"/"Default", or any set that's already empty),
                    the same guarantee web/index.html's
                    ensurePlainFieldSet() makes. A field's `multiline:
                    bool` swaps `text_edit_singleline` for
                    `egui::TextEdit::multiline` -- see
                    fields.example.json's "Church Photos" set (People/
                    Address/Phone Numbers, all multiline) for the
                    motivating real-world example. `payload()`
                    serializes everything as JSON for the QR code
                    (always including a `timestamp_utc` captured fresh
                    on each draw), `folder_name()` previews a
                    `<Client>-<Project>-<Location>-<ID>-<Name>` string
                    from the five built-in fields only -- extra fields
                    never affect it, only the QR's "extra" map. This is
                    just a human-readable on-screen hint, not literally
                    photo-splitter's output path (see below) -- the two
                    deliberately aren't kept in lockstep; if
                    photo-splitter's directory scheme changes again,
                    there's no requirement to update this string to
                    match. Client, like Project/Location, is NOT cleared
                    on "Next" (only Name and reset_on_next-flagged extra
                    fields are) -- it's meant to stay put across a whole
                    engagement the same way Project/Location do.
                    draw_qr() renders QR modules directly with
                    egui::Painter (no image/raster step) so the code
                    stays crisp and purely black/white at any window
                    size. The "Print" button (src/print.rs) shows the
                    OS's native print dialog (Frederick asked for this
                    2026-12-14; the printer is picked there), with the
                    page laid out by field-label's `print` feature
                    (Layout: QR centred near the top, 80% of the page
                    width, max 5 in, caption below in Helvetica/Arial):
                    Linux/BSD = XDG desktop portal Print over D-Bus
                    (ashpd 0.12, async-io + pollster on a background
                    thread; PreparePrint gives the paper size, then a
                    one-page label_pdf() is handed over by fd); Windows =
                    PrintDlgW + GDI drawing of print::Modules (GetActiveWindow
                    as owner, runs inside ui()); macOS = PDFKit's
                    printOperationForPrintInfo + runOperation on the main
                    thread. No new system libraries on any platform. Only
                    compile-checked for Windows/macOS from Linux, and the
                    portal path not run against a real desktop, as of
                    2026-12-14. If the dialog can't be shown (no portal,
                    say), the old path runs as a fallback
                    (print_in_browser/build_print_html): the QR as SVG in
                    a minimal HTML page with the folder_name()-style
                    caption, opened in the default browser with
                    xdg-open/open/explorer. Exists so a label can be
                    printed on paper and held up to a camera, same as the
                    on-screen appliance -- including, deliberately, to
                    *multiple* cameras in turn (see photo-splitter's
                    duplicate-marker merge entry below, which this
                    motivated).
  web/index.html     Browser-based alternative front end, independent of
                    the Rust binary -- a single self-contained HTML file
                    (no build step/server/network access needed) that
                    reimplements LabelApp's logic directly in vanilla JS:
                    same five fields, same JSON payload shape/field
                    order/omit-when-empty rules as payload() above, same
                    Next semantics, same once-a-second repaint for
                    timestamp_utc. QR encoding is a vendored, unmodified
                    copy of Kazuhiko Arase's MIT-licensed qrcode-generator
                    (js/dist/qrcode.js from
                    github.com/kazuhikoarase/qrcode-generator), inlined
                    in its own <script> block rather than hand-written --
                    QR encoding (Reed-Solomon ECC, mask selection, format/
                    version info) is exactly the kind of thing worth
                    getting from a well-tested existing implementation
                    rather than reproducing from memory, given how easy a
                    subtle bug would be to miss until a real decode fails
                    in the field. Verified end-to-end (2026-11-26): a
                    payload generated by this page, round-tripped through
                    a hand-rolled PNG encoder in Node and decoded with
                    photo-splitter's actual decode_qr (rqrr + image, same
                    code path used for real photographed screens) via a
                    temporary test, came back byte-for-byte correct
                    including the `extra` map; the temporary test and its
                    fixture were removed afterward once confirmed, rather
                    than left in the suite (it depended on Node to
                    generate its fixture, which the Rust test suite has
                    no other reason to require). Extra fields are grouped
                    into named metadata sets (a project with more than one
                    kind of shoot can have one field list per kind rather
                    than a single fixed one) picked via the "Metadata Set"
                    dropdown; customization works via the same JSON
                    sidecar label-qr-gui's --config takes
                    (fields.example.json -> fields.json, `{"SetName":
                    [{name, reset_on_next, multiline}, ...], ...}`),
                    loaded with fetch() -- falls back to the
                    DEFAULT_FIELD_SETS object hardcoded near the bottom of
                    the file if that fetch fails, e.g. opened via file://
                    in a browser that blocks fetch() of local files) or by
                    editing DEFAULT_FIELD_SETS directly, which works
                    regardless of how the file was opened.
                    ensurePlainFieldSet() guarantees a no-extra-fields
                    "Plain" option always exists in the dropdown even if
                    the loaded config doesn't define one (checked
                    case-insensitively against "Plain"/"Default", or any
                    set that's already empty) -- there should always be a
                    quick way to skip extra fields entirely, the same as
                    not passing --config to label-qr-gui. A field's
                    `multiline: true` renders a `<textarea>` instead of a
                    single-line `<input>` in buildExtraFieldInputs() --
                    see fields.example.json's "Church Photos" set
                    (People/Address/Phone Numbers), mirrored in the native
                    GUI by ExtraFieldDef::multiline.

                    Separately from the QR code, the page also has an
                    SMPTE LTC ("timecode warble") generator for jam-
                    syncing a camera/recorder's audio input, toggled by
                    its own Start/Stop button and independent of
                    everything else on the page (the two features don't
                    interact). Bit-level frame format (which bits hold
                    frame/seconds/minutes/hours BCD fields, the 16-bit
                    sync word, biphase mark coding's transition rule) was
                    confirmed against SMPTE 12M's published layout, not
                    written from memory -- see the long comment directly
                    above `LTC_WORKLET_SOURCE` for the full bit table.
                    Seconds-tens and minutes-tens are **3-bit** fields
                    (24-26, 40-42; a 1-bit flag follows each, at 27/43) --
                    initially written as 2-bit fields (which can only
                    represent 0-3, not the 0-5 a tens digit needs), a bug
                    that produced completely plausible-looking output for
                    any tens digit 0-3 and only surfaced once a test
                    happened to start at :58 and decode back as :18 (see
                    the verification note below -- this is exactly the
                    kind of error a real decode catches that eyeballing a
                    waveform or counting total bits never would, since
                    2-bit-tens-plus-2-bit-flag and 3-bit-tens-plus-1-bit-
                    flag both sum to the same 64 bits). 29.97 Drop-Frame
                    is implemented (skips displayed frame numbers 0/1 at
                    the start of every minute not divisible by 10, sets
                    bit 10) alongside a separate 29.97 Non-Drop option
                    (simpler, drifts ~3.6s/hour from true wall-clock
                    time) -- see `firstValidFrame()`. Flag bits other than
                    drop-frame are left at 0. The **user bits** carry a
                    repeating packet of the built-in fields only
                    (timecodePayload(); never `extra`, which is where
                    personal details live -- a deliberate decision, see
                    field-label/'s entry below), byte-for-byte the same
                    format as the field-label crate's ltc.rs (verified
                    2026-12-05 by running this worklet in Node and
                    decoding its output with field_label::decode). The
                    page also prefills its built-in fields from
                    `?client=..&project=..&location=..&id=..&name=..`
                    (or the same after `#`) -- see applyPrefillFromUrl()
                    and field-label's link.rs, which builds such links
                    for other apps (e.g. media-calendar-manager).

                    Runs inside an AudioWorklet (loaded from a Blob URL,
                    not a second file, to keep this page single-file) --
                    a dedicated real-time-safe audio thread, chosen
                    specifically so ordinary page activity (typing,
                    layout, GC pauses) can never glitch the bit timing
                    the way running this on the main thread could.
                    Jam-syncs to the device's wall-clock time of day when
                    "Start Timecode" is pressed, then free-runs from
                    there using the AudioContext's own sample clock --
                    see the module comment for why that's the realistic
                    limit of "sync" without a hardware reference.

                    Verified by two independent means (2026-11-26), since
                    this is bit-level protocol code where a subtle error
                    could look fine on a waveform but decode wrong: (1)
                    ran the exact AudioWorkletProcessor source (extracted
                    from this file) in Node by stubbing `sampleRate`/
                    `AudioWorkletProcessor`/`registerProcessor`, driving
                    `process()` in a loop to generate real audio, written
                    to a WAV file; (2) decoded that WAV with an
                    independently-written Python biphase demodulator (reads
                    transition timings directly from the PCM samples,
                    estimating bit-cell duration from the data itself
                    rather than reusing any constant from the generator)
                    -- decoded frame numbers incremented by exactly 1 and
                    rolled over correctly across all four fps options, a
                    drop-frame minute boundary both where the skip should
                    (non-tens minute) and shouldn't (tens minute) happen,
                    and an hour/midnight rollover -- using starting values
                    that specifically exercise every tens digit 0-5 (not
                    just the first test's :20/:30, which is what let the
                    3-bit-field bug above slip past initially). Neither
                    harness is part of this repo. Separately confirmed via
                    a real headless-Chrome click on the Start Timecode
                    button that the whole pipeline (AudioContext creation,
                    worklet loading, message passing, readout update)
                    wires up and produces a correctly wall-clock-jam-
                    synced first tick -- continuous real-time playback
                    through actual audio hardware could not be verified in
                    this sandbox (no real audio output device, so headless
                    Chrome's audio render graph only processes an initial
                    burst rather than pacing in real time) and is worth a
                    quick manual check in an actual browser before relying
                    on this for a real multi-camera shoot.
                    `label-qr-gui --export-web <DIR>` (main.rs, not part
                    of web/index.html itself) embeds both files via
                    `include_str!` and writes them out verbatim instead of
                    launching the GUI -- exists so a `cargo
                    install`/crates.io install (no GitHub checkout) can
                    still get this page; see export_web()'s tests for the
                    byte-identity check against the embedded strings.
  (ltc.rs)           The timecode generator lives in the field-label crate
                    now (see below); main.rs's `start_ltc_stream` is the
                    only place that touches `cpal` (ALSA on Linux, via
                    flake.nix's `alsa-lib` -- a *build-time* dependency
                    here, unlike photo-splitter's ffmpeg). Each repaint
                    while the timecode plays writes timecode_payload()
                    (built-ins only) into the shared `ltc_metadata`
                    buffer the audio thread snapshots per packet.
field-label/        Shared library: everything about the label format
                    that more than one program needs, kept free of GUI
                    and CLI concerns so other apps (media-calendar-
                    manager) can use it too -- Frederick wants as much
                    as possible here, with the binaries kept thin.
                    `LabelPayload` (the QR JSON; `timecode_json()` = the
                    built-ins-only subset), `ltc` (LtcGenerator -- a
                    line-by-line port of web/index.html's
                    LTC_WORKLET_SOURCE, keep the two in sync -- plus the
                    user-bits packet: "FL", version, u16 LE length,
                    [v2: i64 LE UTC micros when the packet's first frame
                    played], payload, CRC-32 LE over version..payload,
                    zero-padded to 4 bytes so each packet starts on a
                    frame; v2 is sent once the host sets a clock anchor
                    -- label-qr-gui from cpal's playback timestamp, the
                    web page from getOutputTimestamp() -- so recordings
                    from different generators line up on exact UTC;
                    verified 2026-12-05 to ~10us from the web worklet;
                    the generators actually send v3 (encode_packet_fec /
                    the worklet's encodePacket): "FL", 3, u16 len,
                    parity count, flags (bit0 = has UTC), [UTC], payload,
                    CRC-32 over version..payload, then Reed-Solomon
                    parity over everything from "F" (`rs`: GF(256),
                    0x11d, alpha 2, fcr 0, systematic; errors+erasures
                    decode). Parity = min(32, 255 - data) rounded down
                    to even; under 8 falls back to v1/v2. The worklet's
                    rsEncode was checked byte-identical to rs.rs over
                    payload sizes 0-300 with and without UTC
                    (2026-12-05)), `decode`
                    (a real-recording LTC reader: DC removal, hysteresis,
                    cell length learned from the audio, polarity-
                    independent. Frames are laid into per-frame slots by
                    sample offset (a stretch, with 64 empty lead slots),
                    so lost frames are known erasures; v3 copies are
                    repaired by RS, a copy with a lost header is read
                    using a neighbour's header at +-padded length, and a
                    copy too damaged alone borrows lost *payload* bytes
                    from the copies 1-2 packets either side. The CRC
                    must still pass after any repair. v1/v2 need every
                    frame, back to back. A copy whose own first frame was
                    lost reports the first frame that arrived and no
                    UTC. Measured minimum clip lengths are in README's
                    "How long to record"), `qr` (SVG encode, feature `qr`;
                    QR-from-grayscale decode with the anti-noise blur
                    described below, feature `qr-decode`), `link`
                    (prefill links to web/index.html), `locate` (Track:
                    least-squares fit of decoded frames' sample offsets
                    vs frame index -> nominal fps, drop-frame, samples
                    per frame; locate(timecode)/timecode_at(sample),
                    extrapolating outside the clip and across midnight;
                    the thin `ltc-locate` bin, feature `media`, wraps
                    media::audio::timecode_track -- verified 2026-12-05
                    on an AAC MP4 with LTC on channel 2 and a tone on
                    channel 1, delayed 1.5s: located to 1.5000s), and `media`
                    (feature `media`: ffmpeg/ffprobe-based video frame
                    sampling, creation time, and timecode labels from
                    every audio channel separately -- LTC is often on one
                    channel with a mic on the other, so never downmix).
                    ltc.rs's tests include the original from-scratch
                    biphase demodulator round-tripping all four fps
                    options, drop-frame skip/no-skip boundaries and
                    midnight rollover -- the check that caught the web
                    version's 2-bit-vs-3-bit tens-field bug.
photo-splitter/     scans a directory of time-ordered photos (EXIF
                    DateTimeOriginal, falling back to mtime), decodes
                    each QR-marker frame via rqrr, applies configured
                    field defaults to any still-blank built-in field
                    (xmp::FieldDefaults::apply, see src/xmp.rs entry
                    below), and moves each group's files into
                    `<Client>/<Project>/<Location>/<Name>/<yyyy-mm-dd>/`
                    (`group_dir`), where the date is parsed from the
                    marker's `timestamp_utc`, not the photo's own EXIF
                    capture time (`group_date`). If that plain date path
                    is already taken, `resolve_group_dest` first checks
                    whether the existing directory's metadata.yaml is
                    byte-for-byte identical to this group's label
                    (`existing_metadata_matches`) -- if so, this is a
                    duplicate marker (the same printed/on-screen QR code
                    photographed again, e.g. to start a second camera, or
                    a printed card shown to several cameras in turn: see
                    label-qr-gui's Print feature) and `finish_group`
                    merges this group's files straight into that existing
                    directory rather than erroring. Only when it's *not*
                    a match (a genuinely different shoot that happens to
                    share Client/Project/Location/Name on the same day --
                    a real case, not just hypothetical, see below) does
                    `finish_group` retry at `<yyyy-mm-dd>_<ID>/`, itself
                    first checked the same way for a match before falling
                    back to a fresh directory there too; only a collision
                    at *that* path that *also* doesn't match is a genuine
                    `bail!`. A metadata.yaml (the decoded LabelPayload,
                    serde_yaml) goes in the leaf directory alongside the
                    photos. Each group is buffered in `Group` and only
                    moved (`finish_group`) once the *next* marker or
                    end-of-directory is reached -- never move a file
                    before you know the group is complete. With
                    RUST_LOG=trace, dump_qr_debug_image() saves the exact
                    image handed to the QR detector for every photo into
                    a `_qr_debug/` folder next to it. Decoding all files
                    (the expensive part) and applying field defaults to
                    each happens in one
                    `entries.par_iter().map(|path| decode_qr(path,
                    ...).map(|mut label| { field_defaults.apply(&mut
                    label); label })).collect()` BEFORE the grouping
                    loop -- grouping itself must stay strictly
                    sequential (it depends on seeing markers in time
                    order), so it's cheap pure bookkeeping once `decoded`
                    already holds every file's (defaulted) result.
                    Videos are checked for a QR marker first (as always),
                    then their audio timecode; audio files only for
                    timecode. A file labelled by its timecode is a
                    *recording* (Decoded::Recording), filed on its own
                    after all QR groups (`file_recording`) rather than
                    starting or joining a time-ordered group -- a
                    recorder's files interleave with other cameras'
                    photos. It joins the folder of the same shoot
                    (`same_shoot`: built-ins + date, ignoring timestamp
                    and extras) without rewriting its metadata.yaml, or
                    creates one from the timecode label. Audio with no
                    timecode label is left in place, as before. PDFs
                    (field-label's `pdf` feature, hayro, pure Rust) are
                    searched for a label QR last page first; a labelled
                    one is filed exactly like a recording
                    (Decoded::Document, LabelSource::PdfQr), an
                    unlabelled or unreadable one is left in place. If a
                    tag prefix resolves (xmp::resolve_tag_prefix), every
                    moved file also gets a <file>.xmp sidecar
                    (xmp::write_xmp_sidecar) written right after its
                    fs::rename, inside the same per-member loop in
                    finish_group.
  src/xmp.rs         Config loading (tag_prefix and FieldDefaults, from
                    --tag-prefix / --config / ~/.config/photo-splitter/
                    config.toml, in that precedence -- FieldDefaults has
                    no CLI-flag equivalent of its own, only the --config/
                    default-path path) and XMP sidecar generation.
                    Darktable hierarchical tags need TWO xmp fields
                    together -- confirmed against a real
                    Darktable-written sidecar, not guessed: dc:subject
                    (flat_tags -- every unique path *segment* across all
                    tags, deduplicated) and lr:hierarchicalSubject
                    (hierarchical_tags -- the actual pipe-joined
                    "prefix|Field|value" paths). hierarchical_tags skips
                    any built-in or extra field whose value is blank
                    (empty or whitespace-only) after FieldDefaults has
                    already had a chance to fill it in -- so "no default
                    configured for this field" and "omitted from the
                    sidecar" fall out of the exact same blank check, no
                    separate bookkeeping needed. ID and timestamp_utc are
                    deliberately not tagged (bookkeeping, not something
                    you'd browse by; still in metadata.yaml). Writes no
                    darktable:* processing-history attributes at all,
                    since these sidecars are for photos Darktable has
                    never seen -- this assumes Darktable's import reads
                    foreign/minimal XMP for metadata the way it does for
                    e.g. Lightroom sidecars, which hasn't been confirmed
                    against a real Darktable import (no Darktable
                    instance available to test with here), only against
                    the on-disk XMP format itself.
  field-label/src/raw/ (was photo-splitter's src/raw_decode.rs +
  libraw_sys.rs; moved into field-label's `raw` feature 2026-12-05 so
  media-calendar-manager reads RAW slates the same way; build.rs moved
  with it and does nothing without that feature)
                     Two ways to get a grayscale image out of a RAW file
                    to scan for a QR code. `decode_default` (the
                    default) runs LibRaw's dcraw_process pipeline with
                    `params.half_size = 1` (block-average demosaic --
                    quarter resolution, skips the expensive AHD/VNG
                    interpolation entirely, since QR detection doesn't
                    need photo-quality output) via FFI bindings
                    generated in raw/sys.rs -- this is the
                    "default light leveling and contrast" path, chosen
                    over the cheap EXIF-thumbnail route specifically
                    because thumbnails are often too small/absent (or
                    just frame too little of the QR within the shot),
                    and getting QR detection wrong silently merges two
                    shoots together. Confirmed against 21 real Canon CR2
                    files (2026-11-26): the EXIF-thumbnail path (--fast)
                    found zero markers; decode_default found them all.
                    `decode_thumbnail` (`--fast`) is the old cheap
                    fallback, kept for when a full LibRaw decode per
                    photo is too slow. See raw/sys.rs's module
                    doc for why this is hand-bound via bindgen rather
                    than an existing crate (both `rawler` and the
                    published LibRaw Rust bindings were unsuitable --
                    checked 2026-11-26, worth re-checking if revisiting
                    this).
```

There is no `darktable-export` crate -- a stub was scaffolded early on
for what turned out to be XMP sidecar generation, but that job was
absorbed into `photo-splitter` directly (see `src/xmp.rs` above), and
the never-implemented stub was removed from the workspace entirely
(2026-11-26) rather than kept around undecided. If a separate import
step is ever needed (e.g. for Darktable grouping, which is `library.db`-
only and can't live in a sidecar -- see below), that's `darktable-
import-xmp`'s job, not something to re-add here.

## Grouping is library.db-only, not something a sidecar can carry

Confirmed via a still-open darktable issue (#16827) asking for exactly
this feature: Darktable's image grouping (`group_id`, where an image is
a group's representative iff `id == group_id`) lives only in
`library.db` -- rebuilding the library from XMP loses all manually-made
groups, because there's no stable way to encode "these N images are one
group" in a single image's own sidecar file. (A community Lua script,
`group_persistence`, works around this with specially-named tags, but
only while that exact script is installed/running in Darktable --
not something to build a tool's compatibility around.) If
`photo-splitter`'s output ever needs grouping in Darktable, the
reliable path is extending `darktable-import-xmp` to set `group_id`
directly when importing (it already sets `group_id = own id` for every
image today, i.e. explicitly ungrouped) -- not trying to encode it into
`xmp.rs`'s sidecars.

## The QR payload is JSON, not the dash-joined string

`label-qr-gui` encodes the QR as a JSON object (`{"client":...,
"project":..., "location":..., "id":..., "name":..., "timestamp_utc":...,
"extra":{...}}`), not as the
`<Client>-<Project>-<Location>-<ID>-<Name>` string shown in the UI
preview. JSON round-trips safely even if a field itself contains a dash,
and the `"extra"` map is open-ended (field names come from whatever
config file was used at capture time). Keep this split (JSON on the
wire, dash-joined string only as a human-readable on-screen hint -- not
a preview of photo-splitter's actual output path, which is a nested
`<Client>/<Project>/<Location>/<Name>/<yyyy-mm-dd>/` directory, not this
flat string; see photo-splitter's entry above).
`photo-splitter`'s `LabelPayload.extra` is a plain
`BTreeMap<String, String>` deliberately -- it must treat keys as
unknown/arbitrary, never assume a fixed schema -- and the field is
absent entirely when no extra fields were configured, not just empty
(`#[serde(default, skip_serializing_if = "BTreeMap::is_empty")]`
mirrors that on both sides).

`timestamp_utc` is not stored as app state -- it's computed fresh with
`Utc::now()` every time `payload()` runs. `ui()` calls
`ctx.request_repaint_after(Duration::from_secs(1))` unconditionally so
egui keeps redrawing (and thus recomputing the timestamp) even when the
form is left idle with no input, since the point is for the embedded
time to reflect whenever the screen is actually photographed, not
whenever it was last edited.

## Workflow notes

- MSRV: the workspace is 1.85, but photo-splitter is 1.92 because
  field-label's `pdf` feature uses hayro (MSRV 1.92). Keep field-label
  itself building on 1.85 without `pdf`. photo-splitter may use
  let-chains; field-label may not.

- `cargo fmt --all`, `cargo clippy --all-targets --all-features -- -D
  warnings`, and `cargo test` must all pass before committing. CI
  enforces the same three.
- `xmp::FieldDefaults` (`default_client`/`default_project`/
  `default_location`/`default_name` in the same config file as
  `tag_prefix`) exists so a missing/blank field doesn't produce an
  inconsistent `_`-sanitized path component across a whole client's
  shoots when the real value is actually always the same (e.g. one
  `photo-splitter` install that only ever processes one client's
  photos). It's deliberately config-file-only, with no `--default-client`
  CLI flag -- unlike `tag_prefix`, these aren't expected to vary
  per-invocation. Applied once per decoded label, inside the same
  `par_iter` pass as `decode_qr` (before grouping), so both `group_dir`
  and `xmp::write_xmp_sidecar` see the already-defaulted value; a field
  still blank after that (no default configured) flows through
  unchanged -- `sanitize` turns it into `_` in the path exactly as
  before, and `hierarchical_tags`'s existing blank-skip omits it from
  the XMP sidecar, so "no default" and "omit from the sidecar" require
  no separate logic.
- `xmp.rs`'s two-field hierarchical-tag structure (`dc:subject` +
  `lr:hierarchicalSubject`) isn't from Darktable's docs -- it's reverse
  engineered from a real Darktable-written sidecar the user pointed at
  directly (`~/Documents/Personal/Dropbox/Pictures/CanonRawPhotos/.../
  *.xmp`, a Dropbox sync mount -- keep any future look there to a
  single targeted file read, not a recursive grep/glob, it can be slow
  to materialize files). If revisiting this format, prefer checking
  another real sidecar over trusting written docs on the subject; the
  two don't agree on everything (e.g. docs suggested dc:subject might
  hold full hierarchical paths -- it doesn't, just flat segments).
- The same-day ID-disambiguation path (`group_dir`'s
  `disambiguate_with_id`) isn't just defensive coding -- it was added
  after hitting the exact collision for real during the first proper
  (non-dry-run) run against real camera files: two separate shoots both
  decoded to Project/Location/Name "Test2", on the same day, and the
  second one failed with `destination already exists` before this
  existed. The failing marker photo was identified by copying candidate
  files into an empty scratch dir one at a time and re-running
  `--dry-run` on each until the duplicate's group name showed up --
  simple and reliable when `RUST_LOG=trace`'s `_qr_debug/` dump doesn't
  immediately make it obvious which specific file is the culprit.
- `nix build .#label-qr-gui` / `.#photo-splitter` / `nix develop`
  should keep working; if you add a Cargo dependency, make sure
  `Cargo.lock` is committed so the Nix build stays reproducible. A new
  source file is invisible to a flake-from-git-checkout build until
  it's at least `git add`ed (staged, not necessarily committed) --
  this bit twice while building `raw_decode.rs`/`libraw_sys.rs`.
- `photo-splitter`'s `metadata.yaml` mirrors the decoded QR payload
  verbatim (same `LabelPayload` struct, serialized with `serde_yaml`)
  rather than inventing a second schema for the same data.
- `photo-splitter` moves files with `fs::rename`, which only works
  within a single filesystem -- it does not fall back to copy+delete
  across filesystem boundaries. The destination folders are always
  created as siblings inside the same directory being scanned, so this
  is a non-issue unless that assumption changes.
- `photo-splitter/tests/fixtures/` holds two real-camera files (Canon
  EOS 5D Mark IV, privacy-reviewed before committing -- see the comment
  above `fixture_path()` in main.rs's test module for what each one is
  and why): `near-black-no-marker.CR2` (a genuine RAW decode + the
  half_size+blur speed fix, regression-tested with a 15s time bound)
  and `real-camera-marker.jpg` (a real photographed-and-cropped QR,
  giving lens/lighting/JPEG-artifact coverage a synthetically rendered
  QR doesn't). Only these two, not the full 21-file set used to find
  and fix the issues below -- keep it that way; more fixtures means
  more repo weight (no Git LFS here) and more real-photo content
  permanently in git history, both deliberately kept minimal. Before
  trusting `photo-splitter` on a real shoot with a *new* camera,
  though, still repeat that kind of manual check against a handful of
  its actual RAW files -- these two fixtures don't cover every
  camera/sensor's quirks.
- **libraw_r links libgomp (OpenMP).** Combining rayon's per-file
  parallelism with LibRaw's own internal OpenMP parallelism
  oversubscribes badly -- confirmed in practice: 12 rayon workers each
  spawning their own ~12-thread OpenMP team produced 145 OS threads on
  a 12-core machine, all contending rather than working (CPU usage
  stuck around 150%, i.e. ~1.2 cores' worth of real work, the entire
  time). `OMP_NUM_THREADS=1` fixes this by leaving rayon as the only
  parallelism layer; both the Nix package (`postFixup` wrapProgram
  `--set-default`) and the dev shell set this already, so it only
  bites if you build/run outside of Nix entirely. Verify empirically,
  don't guess, if you ever revisit this: check `ldd` on the actual
  `libraw_r.so` being linked (there can be multiple outputs/paths for
  the same nixpkgs attribute -- `nix build nixpkgs#libraw` alone
  pointed at a `bin`-only output with no `.so` in it at all; the
  shared libraries were in `nixpkgs#libraw.lib`), and watch
  `/proc/<pid>/task/*/wchan` for `futex_do_wait` plus total CPU-time
  (sum of utime+stime across threads) vs wall-clock elapsed as the
  simplest way to confirm whether real parallelism is happening at
  all, before assuming code is at fault.
- A single file can make the whole batch look broken even when
  parallelism is working correctly -- observed: one 36MB file took
  10+ minutes alone while twenty 36-44MB files from the same camera,
  same session, each took 5-22 seconds, dominating a parallel batch's
  tail. **Root cause, confirmed by per-stage timing (2026-11-26): not
  LibRaw.** All four libraw_* calls (open_file/unpack/dcraw_process/
  make_mem_image) finished in ~1.3s combined even on the slow file --
  the cost was entirely in `rqrr::detect_grids()` afterward. The file
  was a near-black, ISO-12800 shot (ended up being this repo's
  `near-black-no-marker.CR2` fixture); heavy sensor noise in a dark
  frame creates huge numbers of spurious finder-pattern-like
  candidates for rqrr to individually check and reject, where a
  cleaner or brighter frame doesn't. **Fix:** `decode_qr` now runs
  `image::imageops::blur(&gray, 1.0)` immediately before
  `rqrr::PreparedImage::prepare` -- real QR patterns (large,
  high-contrast, structured) survive a mild blur fine, fine-grained
  noise doesn't. This took that file from 90+s to ~150ms with no
  change in detection results across all 21 real test photos.
  Tried first and rejected: `half_size` downscaling further (real risk
  -- these photos frame the whole desk, not a tight crop of the QR, so
  the QR's pixel margin isn't huge to begin with; shrinking it further
  risks reintroducing the exact too-small-to-read failure the
  EXIF-thumbnail path already has) and LibRaw's own `fbdd_noiserd`
  pre-demosaic denoise (tested at the max setting, zero measurable
  effect on this file -- whatever rqrr is reacting to isn't fixed by
  denoising the Bayer data pre-demosaic). If a future pathological file
  isn't fixed by the existing blur, re-run the same per-stage timing
  method before guessing: it's what found the real bottleneck here
  after an initial wrong guess (busy/detailed scene content) that
  didn't hold up.
- `RUST_LOG=trace` makes `decode_qr` dump the exact grayscale image it
  fed to `rqrr` into a `_qr_debug/` folder next to each source photo
  (`dump_qr_debug_image`/`write_qr_debug_image`), for diagnosing why a
  marker frame wasn't recognized. This is deliberately gated behind
  `trace`, not `debug`, since it writes a file per photo rather than
  just a log line -- don't lower that threshold without good reason.
  Note for tests: `log::log_enabled!` consults the *installed logger's*
  `enabled()`, not just `log::set_max_level` -- the default no-op
  logger (when nothing has called `set_logger`/`env_logger::init`)
  always reports disabled regardless of max level, so a test
  exercising this path needs a real logger installed (e.g.
  `env_logger::Builder::new().filter_level(..).is_test(true).try_init()`),
  not just `log::set_max_level`.
- `raw/sys.rs`'s bindings are regenerated by field-label's `build.rs` (with the `raw` feature) on every
  build (not checked in), via `bindgen` against whatever `libraw_r`
  pkg-config resolves to. If a field/function name changes (e.g. after
  bumping the LibRaw version in `flake.nix`), the fix is almost always
  in `raw/mod.rs`'s call sites, not in the generated bindings.
