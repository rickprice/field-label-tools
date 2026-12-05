use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use clap::Parser;
use exif::{In, Tag, Value};
use rayon::prelude::*;

mod xmp;

use field_label::media::{audio, video};
use field_label::pdf;

/// RAW extensions matching darktable-import-xmp's supported format list.
const RAW_EXTENSIONS: &[&str] = &["cr2", "nef", "arw", "dng", "orf", "pef"];
const RASTER_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "tif", "tiff", "bmp", "webp"];

#[derive(Parser)]
#[command(
    version,
    about = "Split a directory of time-ordered photos into per-shoot folders using QR-code marker frames"
)]
struct Args {
    /// Directory containing the photos to split. Each shoot's photos are
    /// moved out of here into a new
    /// `<Client>/<Project>/<Location>/<Name>/<yyyy-mm-dd>/` directory (the date
    /// comes from the marker's embedded timestamp; `_<ID>` is appended to
    /// the date only if two shoots collide on the same day) once the next
    /// marker (or the end of the directory) is found, so partially-processed
    /// shoots are never left half-moved.
    dir: PathBuf,

    /// Show what would be grouped without moving any files or writing metadata
    #[arg(long, short = 'n')]
    dry_run: bool,

    /// Scan RAW files' embedded EXIF thumbnail for QR codes instead of
    /// running LibRaw's full demosaic pipeline. Much faster, but the
    /// thumbnail is often small and some cameras omit it entirely, so a
    /// marker frame can be missed and silently merged into the previous
    /// group. Prefer the default unless a full run is too slow.
    #[arg(long)]
    fast: bool,

    /// Write a <file>.xmp sidecar for every photo with Project, Location,
    /// Name, and any extra fields as Darktable hierarchical tags under this
    /// prefix (e.g. `--tag-prefix PricePixel` tags a photo
    /// `PricePixel|Project|...`). Overrides --config and the default
    /// config file.
    #[arg(long)]
    tag_prefix: Option<String>,

    /// TOML config file (`tag_prefix = "..."`; `default_client` /
    /// `default_project` / `default_location` / `default_name`;
    /// `video_scan_window_secs` / `video_scan_interval_secs`) to read
    /// instead of the default config file at
    /// ~/.config/photo-splitter/config.toml. Unlike the default path, a
    /// --config path that doesn't exist or doesn't parse is a hard error,
    /// since it was asked for explicitly.
    #[arg(long)]
    config: Option<PathBuf>,
}

/// The JSON payload label-qr-gui encodes into its QR code (and, built-in
/// fields only, into its timecode) -- shared with label-qr-gui through
/// the field-label crate so the two can't drift apart.
use field_label::LabelPayload;

struct Group {
    label: LabelPayload,
    /// All member files, including the marker photo itself (always first).
    members: Vec<PathBuf>,
}

impl Group {
    fn new(label: LabelPayload, marker_path: PathBuf) -> Self {
        Self {
            label,
            members: vec![marker_path],
        }
    }
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args = Args::parse();
    run(&args)
}

fn run(args: &Args) -> Result<()> {
    let tag_prefix = xmp::resolve_tag_prefix(args.tag_prefix.as_deref(), args.config.as_deref())?;
    if tag_prefix.is_none() {
        log::debug!(
            "no tag prefix configured (--tag-prefix / --config / default config file); not writing XMP sidecars"
        );
    }
    let field_defaults = xmp::resolve_field_defaults(args.config.as_deref())?;
    let video_scan_config = xmp::resolve_video_scan_config(args.config.as_deref())?;

    let mut entries: Vec<PathBuf> = fs::read_dir(&args.dir)
        .with_context(|| format!("reading directory {}", args.dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_supported(path))
        .collect();

    if entries.is_empty() {
        log::warn!("no supported photos found in {}", args.dir.display());
        return Ok(());
    }

    entries.sort_by_key(|path| (captured_at(path), path.clone()));

    // Decoding (the expensive step -- LibRaw's dcraw_process per RAW file)
    // is independent per file, so it's done in parallel across all of
    // them first. Grouping, right below, depends on seeing markers in
    // time order and stays strictly sequential.
    let decoded: Vec<Decoded> = entries
        .par_iter()
        .map(|path| {
            let mut decoded = decode_file(path, args.fast, video_scan_config);
            if let Decoded::Marker(label) | Decoded::Recording(label) | Decoded::Document(label) =
                &mut decoded
            {
                field_defaults.apply(label);
            }
            decoded
        })
        .collect();

    let mut current: Option<Group> = None;
    let mut unmatched = 0usize;
    let mut groups_written = 0usize;
    let mut recordings: Vec<(PathBuf, LabelPayload, LabelSource)> = Vec::new();
    let mut planned: Vec<(PathBuf, LabelPayload)> = Vec::new();

    for (path, decoded) in entries.into_iter().zip(decoded) {
        match decoded {
            Decoded::Marker(label) => {
                if let Some(group) = current.take() {
                    planned.push(finish_group(
                        group,
                        &args.dir,
                        args.dry_run,
                        tag_prefix.as_deref(),
                    )?);
                    groups_written += 1;
                }
                current = Some(Group::new(label, path));
            }
            Decoded::Recording(label) => recordings.push((path, label, LabelSource::Timecode)),
            Decoded::Document(label) => recordings.push((path, label, LabelSource::PdfQr)),
            Decoded::UnlabelledPdf => {
                log::info!(
                    "{}: PDF with no label QR code, leaving in place",
                    path.display()
                );
            }
            Decoded::UnlabelledAudio => {
                log::debug!(
                    "{}: audio file with no label in its timecode, leaving in place",
                    path.display()
                );
            }
            Decoded::Nothing => match current.as_mut() {
                Some(group) => group.members.push(path),
                None => {
                    log::warn!(
                        "{}: no QR marker seen yet, leaving in place",
                        path.display()
                    );
                    unmatched += 1;
                }
            },
        }
    }

    if let Some(group) = current.take() {
        planned.push(finish_group(
            group,
            &args.dir,
            args.dry_run,
            tag_prefix.as_deref(),
        )?);
        groups_written += 1;
    }

    // Recordings and PDFs that carry their own label are filed after
    // every QR group, so they can join a group folder this same run
    // created.
    let documents_filed = recordings
        .iter()
        .filter(|(_, _, source)| *source == LabelSource::PdfQr)
        .count();
    let recordings_filed = recordings.len() - documents_filed;
    for (path, label, source) in recordings {
        file_recording(
            &path,
            &label,
            source,
            &args.dir,
            args.dry_run,
            tag_prefix.as_deref(),
            &mut planned,
        )?;
    }

    log::info!(
        "{}{groups_written} group(s) written; {recordings_filed} recording(s) filed by their timecode label; \
         {documents_filed} PDF(s) filed by their QR label; \
         {unmatched} file(s) left in place (no marker seen yet)",
        if args.dry_run { "[dry run] " } else { "" }
    );
    Ok(())
}

// ── File classification & ordering ──────────────────────────────────────────

fn extension_lower(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
}

fn is_raw(path: &Path) -> bool {
    extension_lower(path).is_some_and(|ext| RAW_EXTENSIONS.contains(&ext.as_str()))
}

fn is_supported(path: &Path) -> bool {
    video::is_video(path)
        || audio::is_audio(path)
        || pdf::is_pdf(path)
        || extension_lower(path).is_some_and(|ext| {
            RAW_EXTENSIONS.contains(&ext.as_str()) || RASTER_EXTENSIONS.contains(&ext.as_str())
        })
}

/// EXIF `DateTimeOriginal` for a photo, the container's `creation_time`
/// tag for a video (see video::creation_time), otherwise the file's mtime.
fn captured_at(path: &Path) -> SystemTime {
    let embedded = if video::is_video(path) || audio::is_audio(path) {
        video::creation_time(path)
    } else {
        exif_datetime_original(path)
    };
    embedded.unwrap_or_else(|| {
        fs::metadata(path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH)
    })
}

fn exif_datetime_original(path: &Path) -> Option<SystemTime> {
    let exif = read_exif(path)?;
    let field = exif.get_field(Tag::DateTimeOriginal, In::PRIMARY)?;
    let Value::Ascii(ref v) = field.value else {
        return None;
    };
    let text = String::from_utf8_lossy(v.first()?)
        .trim_end_matches('\0')
        .to_string();
    let naive = chrono::NaiveDateTime::parse_from_str(&text, "%Y:%m:%d %H:%M:%S").ok()?;
    Some(naive.and_utc().into())
}

fn read_exif(path: &Path) -> Option<exif::Exif> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    exif::Reader::new().read_from_container(&mut reader).ok()
}

// ── QR decoding ──────────────────────────────────────────────────────────────

/// What a file turned out to be. Video and audio go through the
/// field-label crate's `media` module; only photos (RAW via LibRaw) are
/// read here.
#[derive(Debug)]
enum Decoded {
    /// A QR marker frame: starts a new group of the files after it.
    Marker(LabelPayload),
    /// A video or audio recording whose timecode carries its own label
    /// (see audio.rs): filed on its own, never starting or joining a
    /// time-ordered group, since a recorder's files can interleave with
    /// another camera's photos.
    Recording(LabelPayload),
    /// A PDF with a label QR code on one of its pages (searched from the
    /// last page toward the first). Filed on its own like a recording:
    /// a document's file time says nothing about where it belongs among
    /// the photos.
    Document(LabelPayload),
    /// An audio file with no label in its timecode: left in place, as
    /// audio files always were before timecode labels existed.
    UnlabelledAudio,
    /// A PDF with no label QR code: left in place, for the same reason a
    /// labelled one doesn't join a time-ordered group.
    UnlabelledPdf,
    /// Anything else: joins the current group.
    Nothing,
}

fn decode_file(path: &Path, fast: bool, video_scan: video::ScanConfig) -> Decoded {
    if pdf::is_pdf(path) {
        return match pdf::try_find_label(path) {
            Ok(Some((page, label))) => {
                log::debug!("{}: label QR code on page {page}", path.display());
                Decoded::Document(label)
            }
            Ok(None) => Decoded::UnlabelledPdf,
            Err(err) => {
                log::warn!("{}: {err}, leaving in place", path.display());
                Decoded::UnlabelledPdf
            }
        };
    }
    if audio::is_audio(path) {
        return match audio::decode_timecode_label(path, video_scan.window) {
            Some(label) => Decoded::Recording(label),
            None => Decoded::UnlabelledAudio,
        };
    }
    if let Some(label) = decode_qr(path, fast, video_scan) {
        return Decoded::Marker(label);
    }
    if video::is_video(path)
        && let Some(label) = audio::decode_timecode_label(path, video_scan.window)
    {
        return Decoded::Recording(label);
    }
    Decoded::Nothing
}

fn decode_qr(path: &Path, fast: bool, video_scan: video::ScanConfig) -> Option<LabelPayload> {
    if video::is_video(path) {
        // Lazy iterator -- stops calling ffmpeg for further samples as
        // soon as one decodes, so a real marker video (where the QR is
        // usually found in the first sample or two) is cheap even though
        // scanning a non-marker video all the way through isn't (see
        // video.rs's module doc).
        return video::frames_in_window(path, video_scan).find_map(|(offset, gray)| {
            dump_qr_debug_image(path, &gray, Some(&format!("{}s", offset.as_secs())));
            decode_label_from_gray(&gray, &format!("{} @ {offset:?}", path.display()))
        });
    }

    let gray = load_grayscale_for_qr(path, fast)?;
    dump_qr_debug_image(path, &gray, None);
    decode_label_from_gray(&gray, &path.display().to_string())
}

/// Detection itself (with the light blur that keeps noisy, high-ISO
/// frames fast) lives in the field-label crate, so other programs read
/// QR labels exactly the way photo-splitter does.
fn decode_label_from_gray(gray: &image::GrayImage, context: &str) -> Option<LabelPayload> {
    for content in field_label::qr::decode_texts(gray) {
        match LabelPayload::from_json(&content) {
            Ok(label) => return Some(label),
            Err(err) => {
                log::debug!("{context}: found a QR code but it isn't a label payload ({err})")
            }
        }
    }
    None
}

/// With `RUST_LOG=trace`, save the exact image handed to the QR detector
/// for each photo into a `_qr_debug/` folder next to it -- useful for
/// seeing *why* a marker frame wasn't found (e.g. a RAW thumbnail too dark
/// or small to read, or a libraw decode that came out looking wrong).
/// Gated behind trace rather than debug since, unlike a log line, this
/// writes a file per photo.
fn dump_qr_debug_image(path: &Path, image: &image::GrayImage, frame_suffix: Option<&str>) {
    if !log::log_enabled!(log::Level::Trace) {
        return;
    }
    match write_qr_debug_image(path, image, frame_suffix) {
        Ok(dump_path) => log::trace!(
            "{}: wrote the image scanned for a QR code to {}",
            path.display(),
            dump_path.display()
        ),
        Err(err) => log::debug!("{}: could not write QR debug dump: {err}", path.display()),
    }
}

/// `frame_suffix` distinguishes multiple sampled frames from the same
/// video file (e.g. `Some("10s")`), which would otherwise all collide on
/// the same dump path and overwrite each other -- `None` for a photo,
/// which only ever has the one image to dump.
fn write_qr_debug_image(
    path: &Path,
    image: &image::GrayImage,
    frame_suffix: Option<&str>,
) -> Result<PathBuf> {
    let parent = path
        .parent()
        .with_context(|| format!("{} has no parent directory", path.display()))?;
    let file_name = path
        .file_name()
        .with_context(|| format!("{} has no file name", path.display()))?;

    let debug_dir = parent.join("_qr_debug");
    fs::create_dir_all(&debug_dir).with_context(|| format!("creating {}", debug_dir.display()))?;

    let file_name = file_name.to_string_lossy();
    let dump_name = match frame_suffix {
        Some(suffix) => format!("{file_name}.{suffix}.jpg"),
        None => format!("{file_name}.jpg"),
    };
    let dump_path = debug_dir.join(dump_name);
    image
        .save(&dump_path)
        .with_context(|| format!("writing {}", dump_path.display()))?;
    Ok(dump_path)
}

fn load_grayscale_for_qr(path: &Path, fast: bool) -> Option<image::GrayImage> {
    if is_raw(path) {
        let image = if fast {
            field_label::raw::decode_thumbnail(path)
        } else {
            field_label::raw::decode_default(path)
        };
        if image.is_none() {
            log::warn!(
                "{}: could not get an image to scan for a QR code ({})",
                path.display(),
                if fast {
                    "no usable EXIF thumbnail"
                } else {
                    "libraw decode failed"
                }
            );
        }
        image
    } else {
        match image::open(path) {
            Ok(img) => Some(img.to_luma8()),
            Err(err) => {
                log::debug!("{}: could not decode image: {err}", path.display());
                None
            }
        }
    }
}

// ── Grouping & moving ────────────────────────────────────────────────────────

fn sanitize(s: &str) -> String {
    let cleaned: String = s
        .trim()
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        "_".to_string()
    } else {
        cleaned
    }
}

/// The date portion of `timestamp_utc` (the embedded QR timestamp, not the
/// photo's own EXIF capture time), formatted `yyyy-mm-dd`. Falls back to a
/// clearly-labeled placeholder rather than panicking if a payload somehow
/// carries a malformed timestamp.
fn group_date(label: &LabelPayload) -> String {
    chrono::DateTime::parse_from_rfc3339(&label.timestamp_utc)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| "unknown-date".to_string())
}

/// `<dir>/<Client>/<Project>/<Location>/<Name>/<yyyy-mm-dd>`, optionally
/// with the group's ID appended to the date component (`<yyyy-mm-dd>_<ID>`)
/// to disambiguate two shoots that share Client/Project/Location/Name and
/// fall on the same day -- see `finish_group`, which only adds the suffix
/// when the plain date path is already taken. Underscore rather than
/// hyphen so it doesn't read as part of the date itself.
fn group_dir(dir: &Path, label: &LabelPayload, disambiguate_with_id: bool) -> PathBuf {
    let date = group_date(label);
    let date_component = if disambiguate_with_id {
        format!("{date}_{}", label.id)
    } else {
        date
    };
    dir.join(sanitize(&label.client))
        .join(sanitize(&label.project))
        .join(sanitize(&label.location))
        .join(sanitize(&label.name))
        .join(date_component)
}

/// Does `dest` already hold a `metadata.yaml` for the exact same label?
/// Used to tell a genuine duplicate marker (the same printed/on-screen QR
/// code photographed again -- e.g. to start a second camera, or because
/// a printed card gets shown to several cameras in turn) apart from an
/// unrelated different shoot that just happens to share Client/Project/
/// Location/Name/date. Anything short of an exact match (missing/
/// unreadable/different metadata.yaml) is treated conservatively as "not
/// a match" -- never merge into a directory without being sure.
fn existing_metadata_matches(dest: &Path, label: &LabelPayload) -> bool {
    fs::read_to_string(dest.join("metadata.yaml"))
        .ok()
        .and_then(|text| serde_yaml::from_str::<LabelPayload>(&text).ok())
        .is_some_and(|existing| existing == *label)
}

/// Picks `finish_group`'s destination directory, and whether it's a
/// fresh one or an existing one being merged into (a duplicate marker).
/// Checks the plain date path first, then the ID-disambiguated one,
/// since either could already hold a match (the first occurrence of
/// this exact label might itself have needed disambiguating, if it
/// collided with a genuinely different shoot).
fn resolve_group_dest(dir: &Path, label: &LabelPayload) -> (PathBuf, bool) {
    let plain_dest = group_dir(dir, label, false);
    if existing_metadata_matches(&plain_dest, label) {
        return (plain_dest, true);
    }
    if !plain_dest.exists() {
        return (plain_dest, false);
    }

    let id_dest = group_dir(dir, label, true);
    if existing_metadata_matches(&id_dest, label) {
        return (id_dest, true);
    }
    (id_dest, false)
}

/// Returns the group's destination and label, so recordings filed later
/// in the same run (see `file_recording`) can find it even on a dry run,
/// where nothing is actually created.
fn finish_group(
    group: Group,
    dir: &Path,
    dry_run: bool,
    tag_prefix: Option<&str>,
) -> Result<(PathBuf, LabelPayload)> {
    let (dest, merging) = resolve_group_dest(dir, &group.label);

    if dry_run {
        log::info!(
            "[dry run] would {} {} with {} file(s)",
            if merging { "merge into" } else { "create" },
            dest.display(),
            group.members.len()
        );
        return Ok((dest, group.label));
    }

    if dest.exists() && !merging {
        bail!(
            "destination {} already exists, refusing to merge/overwrite",
            dest.display()
        );
    }

    fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;

    for member in &group.members {
        let file_name = member
            .file_name()
            .with_context(|| format!("{} has no file name", member.display()))?;
        let target = dest.join(file_name);
        fs::rename(member, &target)
            .with_context(|| format!("moving {} to {}", member.display(), target.display()))?;

        if let Some(prefix) = tag_prefix {
            xmp::write_xmp_sidecar(&target, &group.label, prefix)
                .with_context(|| format!("writing XMP sidecar for {}", target.display()))?;
        }
    }

    // Re-written unconditionally even when merging -- harmless, since
    // `merging` only happens when it's already byte-for-byte identical.
    let yaml = serde_yaml::to_string(&group.label)?;
    fs::write(dest.join("metadata.yaml"), yaml)
        .with_context(|| format!("writing metadata.yaml in {}", dest.display()))?;

    if merging {
        log::info!(
            "{} ({} file(s) merged in -- duplicate marker)",
            dest.display(),
            group.members.len()
        );
    } else {
        log::info!("{} ({} file(s))", dest.display(), group.members.len());
    }
    Ok((dest, group.label))
}

// ── Recordings labelled by their timecode ───────────────────────────────────

/// Same shoot, judged only by what a timecode label carries: the
/// built-in fields and the date. Its timestamp is when that copy of the
/// label played, not when the QR was photographed, and it never has the
/// extra fields, so a QR group's metadata.yaml can't be compared exactly.
fn same_shoot(a: &LabelPayload, b: &LabelPayload) -> bool {
    a.client == b.client
        && a.project == b.project
        && a.location == b.location
        && a.id == b.id
        && a.name == b.name
        && group_date(a) == group_date(b)
}

/// Where a timecode-labelled recording goes: the folder of the same
/// shoot if one exists (from an earlier run, or planned/created earlier
/// in this one), else a new one -- using the plain date path when it's
/// free and the `_<ID>` path otherwise, exactly like a QR group. Returns
/// the destination and, when joining an existing shoot folder, that
/// folder's label (which may have extra fields the recording's lacks).
fn resolve_recording_dest(
    dir: &Path,
    label: &LabelPayload,
    planned: &[(PathBuf, LabelPayload)],
) -> Result<(PathBuf, Option<LabelPayload>)> {
    for disambiguate in [false, true] {
        let dest = group_dir(dir, label, disambiguate);
        let existing = planned
            .iter()
            .find(|(path, _)| *path == dest)
            .map(|(_, existing)| existing.clone())
            .or_else(|| {
                fs::read_to_string(dest.join("metadata.yaml"))
                    .ok()
                    .and_then(|text| serde_yaml::from_str::<LabelPayload>(&text).ok())
            });
        match existing {
            Some(existing) if same_shoot(&existing, label) => return Ok((dest, Some(existing))),
            None if !dest.exists() => return Ok((dest, None)),
            _ => continue,
        }
    }
    bail!(
        "{} already exists and holds a different shoot, refusing to merge/overwrite",
        group_dir(dir, label, true).display()
    )
}

/// Where a self-labelled file's label came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelSource {
    /// The timecode in a recording's audio.
    Timecode,
    /// A QR code on one of a PDF's pages.
    PdfQr,
}

impl LabelSource {
    fn describe(self, path: &Path) -> String {
        match self {
            LabelSource::Timecode => {
                format!("recording {} filed by its timecode label", path.display())
            }
            LabelSource::PdfQr => format!("PDF {} filed by its QR label", path.display()),
        }
    }
}

/// Files a recording or PDF that carries its own label into its shoot's
/// folder (see resolve_recording_dest).
fn file_recording(
    path: &Path,
    label: &LabelPayload,
    source: LabelSource,
    dir: &Path,
    dry_run: bool,
    tag_prefix: Option<&str>,
    planned: &mut Vec<(PathBuf, LabelPayload)>,
) -> Result<()> {
    let (dest, existing) = resolve_recording_dest(dir, label, planned)?;
    let joining = existing.is_some();

    if dry_run {
        log::info!(
            "[dry run] would {} {} ({})",
            if joining { "file into" } else { "create" },
            dest.display(),
            source.describe(path)
        );
    } else {
        fs::create_dir_all(&dest).with_context(|| format!("creating {}", dest.display()))?;
        let file_name = path
            .file_name()
            .with_context(|| format!("{} has no file name", path.display()))?;
        let target = dest.join(file_name);
        if target.exists() {
            bail!(
                "{} already exists, refusing to overwrite it with {}",
                target.display(),
                path.display()
            );
        }
        fs::rename(path, &target)
            .with_context(|| format!("moving {} to {}", path.display(), target.display()))?;

        let tag_label = existing.as_ref().unwrap_or(label);
        if let Some(prefix) = tag_prefix {
            xmp::write_xmp_sidecar(&target, tag_label, prefix)
                .with_context(|| format!("writing XMP sidecar for {}", target.display()))?;
        }
        if !joining {
            // A shoot folder made from a recording or PDF alone: its
            // metadata is only what that file's label carried (a
            // timecode label has no extra fields).
            let yaml = serde_yaml::to_string(label)?;
            fs::write(dest.join("metadata.yaml"), yaml)
                .with_context(|| format!("writing metadata.yaml in {}", dest.display()))?;
        }
        log::info!("{} ({})", dest.display(), source.describe(path));
    }

    if !joining {
        planned.push((dest, label.clone()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Cursor;

    // ── sanitize / group_dir ──────────────────────────────────────────────

    #[test]
    fn sanitize_leaves_plain_text_alone() {
        assert_eq!(sanitize("North Ridge"), "North Ridge");
    }

    #[test]
    fn sanitize_replaces_path_separators() {
        assert_eq!(sanitize("a/b\\c"), "a_b_c");
    }

    #[test]
    fn sanitize_empty_becomes_underscore() {
        assert_eq!(sanitize("   "), "_");
    }

    fn sample_label() -> LabelPayload {
        LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 3,
            name: "overview".into(),
            timestamp_utc: "2026-11-26T14:30:00Z".into(),
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn group_date_takes_just_the_date_portion_of_timestamp_utc() {
        assert_eq!(group_date(&sample_label()), "2026-11-26");
    }

    #[test]
    fn group_date_falls_back_for_a_malformed_timestamp() {
        let mut label = sample_label();
        label.timestamp_utc = "not a timestamp".into();
        assert_eq!(group_date(&label), "unknown-date");
    }

    #[test]
    fn group_dir_nests_by_client_project_location_name_then_date() {
        let dir = Path::new("/photos");
        assert_eq!(
            group_dir(dir, &sample_label(), false),
            dir.join("Acme Co")
                .join("P1")
                .join("North Ridge")
                .join("overview")
                .join("2026-11-26")
        );
    }

    #[test]
    fn group_dir_appends_id_to_the_date_only_when_disambiguating() {
        let dir = Path::new("/photos");
        assert_eq!(
            group_dir(dir, &sample_label(), true),
            dir.join("Acme Co")
                .join("P1")
                .join("North Ridge")
                .join("overview")
                .join("2026-11-26_3")
        );
    }

    // ── real-camera fixtures (tests/fixtures/) ────────────────────────────
    //
    // Two files from an actual Canon EOS 5D Mark IV, kept deliberately
    // minimal and privacy-reviewed before committing:
    //   - near-black-no-marker.CR2: a genuine RAW file, confirmed to have no
    //     identifiable content (a near-black closet shot), used to regression
    //     -test both correctness (no marker) and the half_size+blur speed fix
    //     -- this exact file took 90+ seconds to decode before the blur was
    //     added (see decode_qr's comment), because its heavy ISO-12800 sensor
    //     noise produced huge numbers of spurious QR-candidate matches.
    //   - real-camera-marker.jpg: a genuine label-qr-gui QR code, as actually
    //     photographed and demosaiced, cropped down to just the QR + monitor
    //     bezel (desk/screen content removed) -- gives real-world lens
    //     distortion/lighting/JPEG-artifact coverage a synthetically
    //     rendered QR (see make_qr_jpeg below) doesn't.

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")).join(name)
    }

    /// `Cargo.toml`'s `exclude` leaves these two real-camera fixtures out of
    /// the crates.io package (see its comment -- a `cargo publish`'d photo-
    /// splitter shouldn't carry real camera photos or ~34MB of RAW data).
    /// `cargo test` against a repo checkout still has them and should run
    /// these tests for real; `cargoCheckHook` building from the published,
    /// fixture-less package should skip them rather than fail on a file
    /// that was deliberately never shipped.
    macro_rules! skip_if_fixture_missing {
        ($path:expr) => {
            if !$path.is_file() {
                eprintln!(
                    "skipping: fixture {} not present (expected outside a repo checkout, e.g. \
                     building the published crate, which excludes tests/fixtures/)",
                    $path.display()
                );
                return;
            }
        };
    }

    #[test]
    fn decode_qr_on_real_near_black_raw_finds_no_marker_quickly() {
        let path = fixture_path("near-black-no-marker.CR2");
        skip_if_fixture_missing!(path);
        let start = std::time::Instant::now();
        let result = decode_qr(&path, false, video::ScanConfig::default());
        let elapsed = start.elapsed();

        assert_eq!(result, None);
        assert!(
            elapsed < std::time::Duration::from_secs(15),
            "decode took {elapsed:?}, expected well under 15s -- the whole point of \
             this fixture is to catch a regression back to the 90+s this used to take"
        );
    }

    #[test]
    fn decode_qr_reads_a_real_camera_captured_marker() {
        let path = fixture_path("real-camera-marker.jpg");
        skip_if_fixture_missing!(path);
        let label = decode_qr(&path, false, video::ScanConfig::default())
            .expect("real camera marker must decode");

        assert_eq!(label.project, "Test QR Code generation");
        assert_eq!(label.location, "Home Office");
        assert_eq!(label.id, 1);
        assert_eq!(label.name, "Testing");
        assert_eq!(label.timestamp_utc, "2026-11-26T02:09:58Z");
        assert!(label.extra.is_empty());
    }

    // ── decode_qr end-to-end against a real generated QR+JPEG ────────────

    fn make_qr_jpeg(payload: &LabelPayload) -> Vec<u8> {
        let json = serde_json::to_string(payload).unwrap();
        let code = qrcode::QrCode::with_error_correction_level(&json, qrcode::EcLevel::H).unwrap();
        let image = code
            .render::<image::Luma<u8>>()
            .min_dimensions(400, 400)
            .build();
        let mut buf = Vec::new();
        image::DynamicImage::ImageLuma8(image)
            .write_to(&mut Cursor::new(&mut buf), image::ImageFormat::Jpeg)
            .unwrap();
        buf
    }

    #[test]
    fn decode_qr_reads_back_a_real_label_payload() {
        let label = LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 7,
            name: "overview".into(),
            timestamp_utc: "2026-11-26T00:00:00Z".into(),
            extra: BTreeMap::from([("Surveyor".to_string(), "J. Price".to_string())]),
        };

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("marker.jpg");
        fs::write(&path, make_qr_jpeg(&label)).unwrap();

        assert_eq!(
            decode_qr(&path, false, video::ScanConfig::default()),
            Some(label)
        );
    }

    #[test]
    fn decode_qr_returns_none_for_a_photo_without_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("plain.jpg");
        let image = image::RgbImage::new(64, 64);
        image.save(&path).unwrap();

        assert_eq!(decode_qr(&path, false, video::ScanConfig::default()), None);
    }

    // ── video marker decoding ──────────────────────────────────────────────
    //
    // Needs real ffmpeg/ffprobe binaries on PATH (the Nix dev shell and CI
    // both provide these) -- skip gracefully rather than fail if they're
    // not available, same spirit as skip_if_fixture_missing! above.

    fn ffmpeg_available() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    macro_rules! skip_if_ffmpeg_missing {
        () => {
            if !ffmpeg_available() {
                eprintln!("skipping: ffmpeg not found on PATH");
                return;
            }
        };
    }

    /// Builds `out_path` by concatenating `frames` back-to-back via
    /// ffmpeg's concat filter -- `None` is a solid black segment, `Some`
    /// is a still JPEG held for that many seconds. Used to construct a
    /// clip where a QR marker frame only appears partway through, not at
    /// offset zero.
    fn make_test_video(out_path: &Path, frames: &[(Option<&[u8]>, u32)]) {
        let dir = out_path.parent().unwrap();
        let mut cmd = std::process::Command::new("ffmpeg");
        cmd.args(["-y", "-v", "error"]);

        for (i, (content, seconds)) in frames.iter().enumerate() {
            match content {
                None => {
                    cmd.args([
                        "-f",
                        "lavfi",
                        "-i",
                        &format!("color=c=black:s=400x400:d={seconds}"),
                    ]);
                }
                Some(bytes) => {
                    let frame_path = dir.join(format!("frame_{i}.jpg"));
                    fs::write(&frame_path, bytes).unwrap();
                    cmd.args(["-loop", "1", "-t", &seconds.to_string(), "-i"]);
                    cmd.arg(&frame_path);
                }
            }
        }

        let filter = (0..frames.len())
            // The QR JPEG's actual size isn't exactly 800x800 (qrcode's
            // min_dimensions rounds up to fit whole modules, e.g. 414x414
            // for some payloads), so force every segment to a common
            // resolution before concat -- it refuses to join segments of
            // different sizes. flags=neighbor (nearest-neighbor, not the
            // default bilinear) matters here: a QR's hard module edges
            // need to stay crisp, not get blurred across a boundary that
            // no longer lines up pixel-for-pixel after an arbitrary
            // resize -- confirmed by hand (2026-11-26): the default
            // bilinear scale from 414x414 down to 400x400 blurred this
            // exact test payload's QR just enough that rqrr failed to
            // detect it at all, despite looking fine to the eye.
            .map(|i| format!("[{i}:v]scale=800:800:flags=neighbor,format=yuv420p[v{i}]"))
            .chain(std::iter::once(format!(
                "{}concat=n={}:v=1:a=0[v]",
                (0..frames.len())
                    .map(|i| format!("[v{i}]"))
                    .collect::<String>(),
                frames.len()
            )))
            .collect::<Vec<_>>()
            .join(";");
        cmd.args(["-filter_complex", &filter, "-map", "[v]", "-r", "2"]);
        cmd.arg(out_path);

        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "ffmpeg failed to build the test video: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn decode_qr_finds_a_marker_video_whose_qr_frame_is_the_only_content() {
        skip_if_ffmpeg_missing!();

        let dir = tempfile::tempdir().unwrap();
        let label = sample_label();
        let qr_jpeg = make_qr_jpeg(&label);

        let video_path = dir.path().join("marker.mp4");
        make_test_video(&video_path, &[(Some(&qr_jpeg), 2)]);

        assert_eq!(
            decode_qr(&video_path, false, video::ScanConfig::default()),
            Some(label)
        );
    }

    #[test]
    fn decode_qr_finds_a_marker_video_whose_qr_frame_appears_partway_through() {
        skip_if_ffmpeg_missing!();

        let dir = tempfile::tempdir().unwrap();
        let label = sample_label();
        let qr_jpeg = make_qr_jpeg(&label);

        // 12s of black, then the QR for 6s. Sampling the real 5-minute/
        // 5-second-interval default would make this test itself take
        // minutes, so exercise a short ScanConfig directly instead of
        // going through decode_qr's production defaults.
        let video_path = dir.path().join("marker.mp4");
        make_test_video(&video_path, &[(None, 12), (Some(&qr_jpeg), 6)]);

        let scan_config = video::ScanConfig {
            window: std::time::Duration::from_secs(20),
            interval: std::time::Duration::from_secs(5),
        };
        let found = video::frames_in_window(&video_path, scan_config).find_map(|(offset, gray)| {
            decode_label_from_gray(&gray, &format!("{offset:?}")).map(|found| (offset, found))
        });

        let (offset, found_label) = found.expect("QR must be found somewhere in the window");
        assert_eq!(found_label, label);
        assert!(
            offset >= std::time::Duration::from_secs(12),
            "the QR shouldn't be found before it actually appears in the clip (at 12s), \
             was found at {offset:?}"
        );
    }

    #[test]
    fn frames_in_window_finds_nothing_in_a_video_with_no_marker() {
        skip_if_ffmpeg_missing!();

        let dir = tempfile::tempdir().unwrap();
        let video_path = dir.path().join("plain.mp4");
        make_test_video(&video_path, &[(None, 6)]);

        let scan_config = video::ScanConfig {
            window: std::time::Duration::from_secs(10),
            interval: std::time::Duration::from_secs(5),
        };
        let found = video::frames_in_window(&video_path, scan_config)
            .find_map(|(_, gray)| decode_label_from_gray(&gray, "test"));
        assert_eq!(found, None);
    }

    // ── QR debug dump ────────────────────────────────────────────────────

    #[test]
    fn write_qr_debug_image_writes_into_a_sibling_qr_debug_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("IMG_0001.CR2");
        fs::write(&path, b"not a real raw file").unwrap();
        let image = image::GrayImage::new(8, 8);

        let dump_path = write_qr_debug_image(&path, &image, None).unwrap();

        assert_eq!(
            dump_path,
            dir.path().join("_qr_debug").join("IMG_0001.CR2.jpg")
        );
        assert!(dump_path.is_file());
    }

    #[test]
    fn write_qr_debug_image_reuses_an_existing_qr_debug_dir() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("_qr_debug")).unwrap();
        let path = dir.path().join("IMG_0002.CR2");
        fs::write(&path, b"not a real raw file").unwrap();
        let image = image::GrayImage::new(8, 8);

        assert!(write_qr_debug_image(&path, &image, None).is_ok());
    }

    #[test]
    fn write_qr_debug_image_distinguishes_video_frames_by_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clip.mp4");
        fs::write(&path, b"not a real video file").unwrap();
        let image = image::GrayImage::new(8, 8);

        let dump_path = write_qr_debug_image(&path, &image, Some("10s")).unwrap();

        assert_eq!(
            dump_path,
            dir.path().join("_qr_debug").join("clip.mp4.10s.jpg")
        );
    }

    // ── grouping/moving ────────────────────────────────────────────────────

    #[test]
    fn finish_group_moves_members_and_writes_metadata_yaml() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.jpg");
        let member = dir.path().join("member.jpg");
        fs::write(&marker, b"marker").unwrap();
        fs::write(&member, b"member").unwrap();

        let label = sample_label();
        let mut group = Group::new(label.clone(), marker.clone());
        group.members.push(member.clone());

        finish_group(group, dir.path(), false, None).unwrap();

        let dest = group_dir(dir.path(), &label, false);
        assert!(dest.join("marker.jpg").is_file());
        assert!(dest.join("member.jpg").is_file());
        assert!(!marker.exists());
        assert!(!member.exists());

        let yaml = fs::read_to_string(dest.join("metadata.yaml")).unwrap();
        let roundtripped: LabelPayload = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(roundtripped, label);
    }

    #[test]
    fn finish_group_dry_run_does_not_touch_the_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.jpg");
        fs::write(&marker, b"marker").unwrap();

        let label = sample_label();
        let group = Group::new(label.clone(), marker.clone());

        finish_group(group, dir.path(), true, None).unwrap();

        assert!(marker.exists());
        assert!(!group_dir(dir.path(), &label, false).exists());
    }

    #[test]
    fn finish_group_disambiguates_with_id_when_the_plain_date_is_taken() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.jpg");
        fs::write(&marker, b"marker").unwrap();

        let label = sample_label();
        // Simulate an earlier, unrelated shoot already occupying the plain
        // <project>/<location>/<name>/<yyyy-mm-dd> path.
        fs::create_dir_all(group_dir(dir.path(), &label, false)).unwrap();

        let group = Group::new(label.clone(), marker.clone());
        finish_group(group, dir.path(), false, None).unwrap();

        let dest = group_dir(dir.path(), &label, true);
        assert!(dest.join("marker.jpg").is_file());
    }

    #[test]
    fn finish_group_refuses_to_overwrite_when_both_plain_and_id_suffixed_exist() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker.jpg");
        fs::write(&marker, b"marker").unwrap();

        let label = sample_label();
        fs::create_dir_all(group_dir(dir.path(), &label, false)).unwrap();
        fs::create_dir_all(group_dir(dir.path(), &label, true)).unwrap();

        let group = Group::new(label, marker.clone());

        assert!(finish_group(group, dir.path(), false, None).is_err());
        assert!(marker.exists(), "marker must not be moved on failure");
    }

    #[test]
    fn finish_group_merges_into_an_existing_directory_with_an_identical_label() {
        // The same printed/on-screen QR code photographed twice (e.g. to
        // start a second camera) decodes to the exact same LabelPayload
        // -- this must merge into the first occurrence's directory, not
        // error out the way a genuinely different same-day shoot would.
        let dir = tempfile::tempdir().unwrap();
        let label = sample_label();

        let first_marker = dir.path().join("camera1_marker.jpg");
        fs::write(&first_marker, b"marker1").unwrap();
        finish_group(
            Group::new(label.clone(), first_marker),
            dir.path(),
            false,
            None,
        )
        .unwrap();

        let dest = group_dir(dir.path(), &label, false);
        assert!(dest.join("camera1_marker.jpg").is_file());

        let second_marker = dir.path().join("camera2_marker.jpg");
        fs::write(&second_marker, b"marker2").unwrap();
        let second_member = dir.path().join("camera2_member.jpg");
        fs::write(&second_member, b"member2").unwrap();
        let mut group2 = Group::new(label.clone(), second_marker);
        group2.members.push(second_member);
        finish_group(group2, dir.path(), false, None).unwrap();

        // Both occurrences' files ended up in the same single directory.
        assert!(dest.join("camera1_marker.jpg").is_file());
        assert!(dest.join("camera2_marker.jpg").is_file());
        assert!(dest.join("camera2_member.jpg").is_file());
        assert!(
            !group_dir(dir.path(), &label, true).exists(),
            "a duplicate marker must not get disambiguated into a second directory"
        );

        let yaml = fs::read_to_string(dest.join("metadata.yaml")).unwrap();
        let roundtripped: LabelPayload = serde_yaml::from_str(&yaml).unwrap();
        assert_eq!(roundtripped, label);
    }

    #[test]
    fn finish_group_still_disambiguates_when_the_plain_path_is_a_genuinely_different_shoot() {
        let dir = tempfile::tempdir().unwrap();
        let label = sample_label();

        let other_marker = dir.path().join("other_marker.jpg");
        fs::write(&other_marker, b"other").unwrap();
        let mut other_label = label.clone();
        other_label.id = label.id + 1; // a different shoot, not a duplicate
        finish_group(
            Group::new(other_label, other_marker),
            dir.path(),
            false,
            None,
        )
        .unwrap();

        let marker = dir.path().join("marker.jpg");
        fs::write(&marker, b"marker").unwrap();
        finish_group(Group::new(label.clone(), marker), dir.path(), false, None).unwrap();

        let dest = group_dir(dir.path(), &label, true);
        assert!(dest.join("marker.jpg").is_file());
    }

    // ── full pipeline ────────────────────────────────────────────────────

    fn write_with_mtime(path: &Path, bytes: &[u8], seconds_from_epoch: u64) {
        fs::write(path, bytes).unwrap();
        let time = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds_from_epoch);
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    fn label(id: u64, name: &str) -> LabelPayload {
        LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id,
            name: name.into(),
            timestamp_utc: "2026-11-26T00:00:00Z".into(),
            extra: BTreeMap::new(),
        }
    }

    #[test]
    fn run_splits_a_directory_into_multiple_time_ordered_groups() {
        let dir = tempfile::tempdir().unwrap();

        // Deliberately out-of-alphabetical-order filenames, with explicit
        // mtimes, so the test actually proves time-based ordering rather
        // than coincidentally matching a lexical sort.
        write_with_mtime(&dir.path().join("z_stray.jpg"), b"stray", 0);
        write_with_mtime(
            &dir.path().join("a_marker1.jpg"),
            &make_qr_jpeg(&label(1, "first")),
            10,
        );
        write_with_mtime(&dir.path().join("y_member1a.jpg"), b"member", 20);
        write_with_mtime(&dir.path().join("x_member1b.jpg"), b"member", 30);
        write_with_mtime(
            &dir.path().join("b_marker2.jpg"),
            &make_qr_jpeg(&label(2, "second")),
            40,
        );
        write_with_mtime(&dir.path().join("w_member2a.jpg"), b"member", 50);

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: None,
        })
        .unwrap();

        // Stray file before the first marker is left untouched.
        assert!(dir.path().join("z_stray.jpg").is_file());

        let group1 = group_dir(dir.path(), &label(1, "first"), false);
        assert!(group1.join("a_marker1.jpg").is_file());
        assert!(group1.join("y_member1a.jpg").is_file());
        assert!(group1.join("x_member1b.jpg").is_file());
        assert!(!group1.join("w_member2a.jpg").exists());
        let yaml1: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(group1.join("metadata.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml1, label(1, "first"));

        let group2 = group_dir(dir.path(), &label(2, "second"), false);
        assert!(group2.join("b_marker2.jpg").is_file());
        assert!(group2.join("w_member2a.jpg").is_file());
        let yaml2: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(group2.join("metadata.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml2, label(2, "second"));
    }

    #[test]
    fn run_disambiguates_same_day_same_name_groups_with_id() {
        let dir = tempfile::tempdir().unwrap();

        // Two markers sharing Project/Location/Name and the same day --
        // exactly the real-world case (two "Test2" shoots minutes apart)
        // that motivated appending the ID only when it's actually needed.
        write_with_mtime(
            &dir.path().join("a_marker1.jpg"),
            &make_qr_jpeg(&label(1, "same-name")),
            10,
        );
        write_with_mtime(
            &dir.path().join("b_marker2.jpg"),
            &make_qr_jpeg(&label(2, "same-name")),
            20,
        );

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: None,
        })
        .unwrap();

        let group1 = group_dir(dir.path(), &label(1, "same-name"), false);
        let group2 = group_dir(dir.path(), &label(2, "same-name"), true);
        assert!(group1.join("a_marker1.jpg").is_file());
        assert!(group2.join("b_marker2.jpg").is_file());
    }

    #[test]
    fn run_merges_a_duplicate_marker_shown_to_a_second_camera_into_one_directory() {
        let dir = tempfile::tempdir().unwrap();

        // Same exact label decoded twice -- e.g. a printed QR card shown
        // to a second camera, or the on-screen label re-photographed by
        // mistake -- with a real member file after each occurrence.
        write_with_mtime(
            &dir.path().join("a_camera1_marker.jpg"),
            &make_qr_jpeg(&label(1, "dup")),
            10,
        );
        write_with_mtime(&dir.path().join("b_camera1_member.jpg"), b"member", 20);
        write_with_mtime(
            &dir.path().join("c_camera2_marker.jpg"),
            &make_qr_jpeg(&label(1, "dup")),
            30,
        );
        write_with_mtime(&dir.path().join("d_camera2_member.jpg"), b"member", 40);

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: None,
        })
        .unwrap();

        let dest = group_dir(dir.path(), &label(1, "dup"), false);
        assert!(dest.join("a_camera1_marker.jpg").is_file());
        assert!(dest.join("b_camera1_member.jpg").is_file());
        assert!(dest.join("c_camera2_marker.jpg").is_file());
        assert!(dest.join("d_camera2_member.jpg").is_file());
        assert!(
            !group_dir(dir.path(), &label(1, "dup"), true).exists(),
            "a duplicate marker must not produce a second, ID-disambiguated directory"
        );
    }

    #[test]
    fn run_applies_configured_field_defaults_and_omits_fields_with_no_default_from_xmp() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        fs::write(
            &config_path,
            "tag_prefix = \"PricePixel\"\ndefault_client = \"Acme Co\"\n",
        )
        .unwrap();

        // Client is blank (as if captured before label-qr-gui had the
        // field) and should pick up the configured default. Location is
        // also blank but has no configured default, so it should stay
        // blank -- `sanitize`d to "_" in the path, and omitted entirely
        // from the XMP sidecar rather than showing up as an empty tag.
        let mut blank_label = label(1, "overview");
        blank_label.client = String::new();
        blank_label.location = String::new();
        write_with_mtime(
            &dir.path().join("a_marker1.jpg"),
            &make_qr_jpeg(&blank_label),
            10,
        );

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: Some(config_path),
        })
        .unwrap();

        let mut expected = blank_label.clone();
        expected.client = "Acme Co".into();
        let dest = group_dir(dir.path(), &expected, false);
        assert!(
            dest.join("a_marker1.jpg").is_file(),
            "group dir should use the defaulted client, not a blank/sanitized path"
        );

        let yaml: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(dest.join("metadata.yaml")).unwrap()).unwrap();
        assert_eq!(yaml.client, "Acme Co");
        assert_eq!(yaml.location, "", "no default configured, so left blank");

        let xmp = fs::read_to_string(dest.join("a_marker1.jpg.xmp")).unwrap();
        assert!(xmp.contains("PricePixel|Client|Acme Co"));
        assert!(
            !xmp.contains("PricePixel|Location|"),
            "a field with no configured default must not appear in the sidecar at all"
        );
    }

    /// A mono 16-bit 48kHz WAV of label-qr-gui's timecode carrying
    /// `label`'s built-in fields in its user bits.
    fn timecode_wav(label: &LabelPayload, seconds: f64) -> Vec<u8> {
        use field_label::ltc::{LtcGenerator, MetadataSource};
        use std::sync::{Arc, Mutex};

        let source: MetadataSource = Arc::new(Mutex::new(label.timecode_json().into_bytes()));
        let mut generator =
            LtcGenerator::new(48_000.0, 25.0, false, 9, 0, 0, 0).with_metadata(source);
        let samples: Vec<i16> = (0..(48_000.0 * seconds) as usize)
            .map(|_| (generator.next_sample() * 20_000.0) as i16)
            .collect();
        wav_bytes(&samples)
    }

    fn wav_bytes(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&96_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        wav
    }

    #[test]
    fn run_files_recordings_by_their_timecode_label() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            eprintln!("ffmpeg not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();

        // A QR group whose marker has an extra (personal) field...
        let mut marker_label = label(1, "first");
        marker_label
            .extra
            .insert("People".into(), "J. Price".into());
        write_with_mtime(
            &dir.path().join("a_marker1.jpg"),
            &make_qr_jpeg(&marker_label),
            10,
        );
        // ...a recorder's file of the same shoot, timestamped later and
        // landing *between* the marker and the next photo...
        let mut recorder_label = label(1, "first");
        recorder_label.timestamp_utc = "2026-11-26T00:05:00Z".into();
        write_with_mtime(
            &dir.path().join("ZOOM0001.WAV"),
            &timecode_wav(&recorder_label, 4.0),
            15,
        );
        write_with_mtime(&dir.path().join("b_member1.jpg"), b"member", 20);
        // ...a recording of a shoot with no QR marker at all...
        write_with_mtime(
            &dir.path().join("ZOOM0002.WAV"),
            &timecode_wav(&label(5, "solo"), 4.0),
            30,
        );
        // ...and plain audio with no timecode.
        let silence = vec![0i16; 48_000];
        write_with_mtime(&dir.path().join("ZOOM0003.WAV"), &wav_bytes(&silence), 40);

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: None,
        })
        .unwrap();

        let group1 = group_dir(dir.path(), &marker_label, false);
        assert!(group1.join("a_marker1.jpg").is_file());
        assert!(
            group1.join("b_member1.jpg").is_file(),
            "a recording must not split the photo group it lands inside"
        );
        assert!(group1.join("ZOOM0001.WAV").is_file());
        let yaml1: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(group1.join("metadata.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml1, marker_label, "joining must keep the QR's metadata");

        let solo = group_dir(dir.path(), &label(5, "solo"), false);
        assert!(solo.join("ZOOM0002.WAV").is_file());
        let yaml_solo: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(solo.join("metadata.yaml")).unwrap()).unwrap();
        assert_eq!(yaml_solo, label(5, "solo"));

        assert!(dir.path().join("ZOOM0003.WAV").is_file());
    }

    /// A Letter-size PDF of `pages` pages, with `label`'s QR code drawn
    /// as vector squares on page `qr_page` (from 0), if given.
    fn make_label_pdf(pages: usize, qr: Option<(usize, &LabelPayload)>) -> Vec<u8> {
        use pdf_writer::{Content, Finish, Pdf, Rect, Ref};
        let mut pdf = Pdf::new();
        let (catalog_id, tree_id) = (Ref::new(1), Ref::new(2));
        let page_ids: Vec<Ref> = (0..pages).map(|i| Ref::new(3 + 2 * i as i32)).collect();
        pdf.catalog(catalog_id).pages(tree_id);
        pdf.pages(tree_id)
            .kids(page_ids.iter().copied())
            .count(pages as i32);
        for (index, &page_id) in page_ids.iter().enumerate() {
            let content_id = Ref::new(page_id.get() + 1);
            let mut content = Content::new();
            if let Some((_, label)) = qr.filter(|(qr_page, _)| *qr_page == index) {
                let code = qrcode::QrCode::with_error_correction_level(
                    label.to_json(),
                    qrcode::EcLevel::H,
                )
                .unwrap();
                let n = code.width();
                let module = 216.0 / n as f32;
                for y in 0..n {
                    for x in 0..n {
                        if code[(x, y)] == qrcode::Color::Dark {
                            content.rect(
                                150.0 + x as f32 * module,
                                400.0 + (n - 1 - y) as f32 * module,
                                module,
                                module,
                            );
                        }
                    }
                }
                content.fill_nonzero();
            }
            pdf.page(page_id)
                .media_box(Rect::new(0.0, 0.0, 612.0, 792.0))
                .parent(tree_id)
                .contents(content_id)
                .finish();
            pdf.stream(content_id, &content.finish());
        }
        pdf.finish()
    }

    #[test]
    fn run_files_pdfs_by_the_qr_label_on_their_last_pages() {
        let dir = tempfile::tempdir().unwrap();

        // A QR group from a photo marker...
        let mut marker_label = label(1, "first");
        marker_label
            .extra
            .insert("People".into(), "J. Price".into());
        write_with_mtime(
            &dir.path().join("a_marker1.jpg"),
            &make_qr_jpeg(&marker_label),
            10,
        );
        // ...a signed form for the same shoot, its label on the last of
        // three pages and its file time between the marker and the next
        // photo...
        write_with_mtime(
            &dir.path().join("release.pdf"),
            &make_label_pdf(3, Some((2, &marker_label))),
            15,
        );
        write_with_mtime(&dir.path().join("b_member1.jpg"), b"member", 20);
        // ...a scanned document of another shoot, label on its first page
        // only...
        write_with_mtime(
            &dir.path().join("invoice.PDF"),
            &make_label_pdf(2, Some((0, &label(7, "office")))),
            30,
        );
        // ...and a PDF with no label at all.
        write_with_mtime(&dir.path().join("manual.pdf"), &make_label_pdf(2, None), 40);

        run(&Args {
            dir: dir.path().to_path_buf(),
            dry_run: false,
            fast: false,
            tag_prefix: None,
            config: None,
        })
        .unwrap();

        let group1 = group_dir(dir.path(), &marker_label, false);
        assert!(group1.join("a_marker1.jpg").is_file());
        assert!(
            group1.join("b_member1.jpg").is_file(),
            "a PDF must not split the photo group it lands inside"
        );
        assert!(group1.join("release.pdf").is_file());
        let yaml1: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(group1.join("metadata.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml1, marker_label);

        let office = group_dir(dir.path(), &label(7, "office"), false);
        assert!(office.join("invoice.PDF").is_file());
        let yaml_office: LabelPayload =
            serde_yaml::from_str(&fs::read_to_string(office.join("metadata.yaml")).unwrap())
                .unwrap();
        assert_eq!(yaml_office, label(7, "office"));

        assert!(dir.path().join("manual.pdf").is_file());
    }
}
