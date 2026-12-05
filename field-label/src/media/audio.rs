//! Labels carried in a recording's timecode audio.
//!
//! label-qr-gui's (and web/index.html's) Timecode Warble repeats the
//! shoot's built-in fields (Client/Project/Location/ID/Name/timestamp --
//! never the extra fields) in the SMPTE LTC user bits; see
//! [`crate::ltc`]. A camera or recorder that had that
//! signal on one of its audio inputs therefore carries its own label, so
//! its file can be filed into the right shoot folder even with no QR
//! marker in sight -- e.g. an audio recorder's WAV files.
//!
//! Like [`super::video`], this shells out to `ffmpeg`/`ffprobe` (a runtime
//! dependency) to get raw samples: every audio stream, every channel
//! separately (LTC is usually wired into just one channel of a stereo
//! input, with a microphone on the other, so mixing them down would
//! ruin it), resampled to 48kHz. Audio is read and decoded in
//! overlapping blocks, so a long recording stops being read as soon as
//! one label has been found.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Once;
use std::time::Duration;

use crate::LabelPayload;

const AUDIO_EXTENSIONS: &[&str] = &["wav", "bwf", "flac", "mp3", "m4a", "aac", "ogg", "opus"];

/// Every file's audio is resampled to this rate before decoding, so
/// sample positions reported by [`timecode_track`] are at this rate.
pub const SAMPLE_RATE: usize = 48_000;
/// Each decode looks at this much audio...
const BLOCK_SECS: usize = 20;
/// ...overlapping the previous block by this much, so any packet up to
/// this long (a label of several hundred bytes at 24fps takes only a few
/// seconds) lies wholly inside at least one block.
const OVERLAP_SECS: usize = 10;

static FFMPEG_MISSING_WARNED: Once = Once::new();
static FFPROBE_MISSING_WARNED: Once = Once::new();

pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|ext| AUDIO_EXTENSIONS.contains(&ext.as_str()))
}

/// The first label found in the timecode of any audio channel of `path`,
/// looking at no more than `window` of it. If the label changes partway
/// through (Next pressed while recording), the first one wins: the file
/// belongs to the shoot it started in.
pub fn decode_timecode_label(path: &Path, window: Duration) -> Option<LabelPayload> {
    let streams = audio_stream_channels(path)?;
    streams
        .into_iter()
        .enumerate()
        .find_map(|(index, channels)| scan_stream(path, index, channels, window))
}

/// Channel count of each audio stream, in order. `None` if ffprobe
/// isn't available or fails; an empty list if there's no audio.
fn audio_stream_channels(path: &Path) -> Option<Vec<usize>> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "stream=channels",
            "-of",
            "csv=p=0",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output();
    let output = match output {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            FFPROBE_MISSING_WARNED.call_once(|| {
                log::error!(
                    "ffprobe not found on PATH -- recordings cannot be checked for a label in \
                     their timecode (install ffmpeg to enable this)"
                );
            });
            return None;
        }
        Err(err) => {
            log::debug!("{}: failed to run ffprobe: {err}", path.display());
            return None;
        }
    };
    if !output.status.success() {
        return None;
    }
    Some(parse_channel_counts(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

fn parse_channel_counts(text: &str) -> Vec<usize> {
    text.lines()
        .filter_map(|line| line.trim().trim_end_matches(',').parse().ok())
        .filter(|&channels| channels > 0)
        .collect()
}

/// Starts ffmpeg decoding audio stream `stream` of `path` to
/// interleaved f32le at [`SAMPLE_RATE`] on its stdout.
fn spawn_ffmpeg(path: &Path, stream: usize, window: Duration) -> Option<std::process::Child> {
    let child = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error"])
        .arg("-i")
        .arg(path)
        .args(["-t", &window.as_secs_f64().to_string()])
        .args(["-map", &format!("0:a:{stream}")])
        .args(["-ar", &SAMPLE_RATE.to_string()])
        .args(["-f", "f32le", "-acodec", "pcm_f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(child) => Some(child),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            FFMPEG_MISSING_WARNED.call_once(|| {
                log::error!(
                    "ffmpeg not found on PATH -- recordings cannot be checked for \
                     timecode (install ffmpeg to enable this)"
                );
            });
            None
        }
        Err(err) => {
            log::debug!("{}: failed to run ffmpeg: {err}", path.display());
            None
        }
    }
}

fn scan_stream(
    path: &Path,
    stream: usize,
    channels: usize,
    window: Duration,
) -> Option<LabelPayload> {
    let mut child = spawn_ffmpeg(path, stream, window)?;
    let mut stdout = child.stdout.take()?;
    let found = scan_reader(&mut stdout, channels);
    drop(stdout);
    if found.is_some() {
        let _ = child.kill();
    }
    let _ = child.wait();
    if let Some(label) = &found {
        log::debug!(
            "{}: label found in the timecode of audio stream {stream}: {label:?}",
            path.display()
        );
    }
    found
}

/// Reads interleaved f32le samples with `channels` channels from
/// `reader`, decoding each channel in overlapping blocks.
fn scan_reader(reader: &mut impl Read, channels: usize) -> Option<LabelPayload> {
    let block = BLOCK_SECS * SAMPLE_RATE;
    let keep = OVERLAP_SECS * SAMPLE_RATE;
    let frame_bytes = channels * 4;

    let mut per_channel: Vec<Vec<f32>> = vec![Vec::with_capacity(block); channels];
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut fresh = 0usize;
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        pending.extend_from_slice(&buf[..n]);
        let whole = pending.len() / frame_bytes * frame_bytes;
        for frame in pending[..whole].chunks_exact(frame_bytes) {
            for (channel, sample) in frame.chunks_exact(4).enumerate() {
                per_channel[channel].push(f32::from_le_bytes([
                    sample[0], sample[1], sample[2], sample[3],
                ]));
            }
            fresh += 1;
        }
        pending.drain(..whole);

        if per_channel[0].len() >= block {
            if let Some(label) = decode_channels(&per_channel) {
                return Some(label);
            }
            for samples in &mut per_channel {
                samples.drain(..samples.len() - keep);
            }
            fresh = 0;
        }
    }
    // Whatever arrived since the last full block (the whole recording, if
    // it was shorter than one block).
    if fresh > 0 {
        decode_channels(&per_channel)
    } else {
        None
    }
}

/// The timecode track of `path`: every channel of every audio stream is
/// decoded (up to `window` of it) and the one with the most timecode
/// frames is used, along with any UTC anchors its metadata packets
/// carry ([`crate::locate::Track::utc_at`]). Positions are samples at [`SAMPLE_RATE`] from the
/// start of the file. `None` if there's no timecode, or ffmpeg is
/// missing.
pub fn timecode_track(path: &Path, window: Duration) -> Option<crate::locate::Track> {
    let streams = audio_stream_channels(path)?;
    let mut best: Option<Vec<crate::decode::Frame>> = None;
    for (stream, channels) in streams.into_iter().enumerate() {
        let Some(mut child) = spawn_ffmpeg(path, stream, window) else {
            continue;
        };
        let mut bytes = Vec::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_end(&mut bytes);
        }
        let _ = child.wait();
        for channel in deinterleave(&bytes, channels) {
            let frames = crate::decode::decode_frames(&channel);
            if best.as_ref().is_none_or(|b| frames.len() > b.len()) {
                best = Some(frames);
            }
        }
    }
    let frames = best?;
    let packets = crate::decode::packets_from_frames(&frames);
    Some(crate::locate::Track::from_frames(&frames, SAMPLE_RATE as f64)?.with_packets(&packets))
}

fn deinterleave(bytes: &[u8], channels: usize) -> Vec<Vec<f32>> {
    let mut out = vec![Vec::with_capacity(bytes.len() / 4 / channels.max(1)); channels];
    for frame in bytes.chunks_exact(channels * 4) {
        for (channel, sample) in frame.chunks_exact(4).enumerate() {
            out[channel].push(f32::from_le_bytes([
                sample[0], sample[1], sample[2], sample[3],
            ]));
        }
    }
    out
}

fn decode_channels(per_channel: &[Vec<f32>]) -> Option<LabelPayload> {
    per_channel
        .iter()
        .find_map(|samples| crate::decode::decode_labels(samples).into_iter().next())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::ltc::{LtcGenerator, MetadataSource};

    const JSON: &str = r#"{"client":"Acme Co","project":"P1","location":"North Ridge","id":3,"name":"overview","timestamp_utc":"2026-11-26T00:10:00Z"}"#;

    fn ltc_samples(seconds: f64) -> Vec<f32> {
        let source: MetadataSource = Arc::new(Mutex::new(JSON.as_bytes().to_vec()));
        let mut generator =
            LtcGenerator::new(SAMPLE_RATE as f64, 25.0, false, 9, 0, 0, 0).with_metadata(source);
        (0..(SAMPLE_RATE as f64 * seconds) as usize)
            .map(|_| generator.next_sample())
            .collect()
    }

    /// Interleaves `ltc` onto channel `ltc_channel` of a stereo stream,
    /// with a "microphone" (a quiet sine) on the other.
    fn stereo_bytes(ltc: &[f32], ltc_channel: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(ltc.len() * 8);
        for (i, &sample) in ltc.iter().enumerate() {
            let mic = (i as f32 * 0.05).sin() * 0.3;
            let frame = if ltc_channel == 0 {
                [sample, mic]
            } else {
                [mic, sample]
            };
            for s in frame {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn finds_a_label_on_either_channel_of_a_short_recording() {
        let ltc = ltc_samples(3.0);
        for channel in [0, 1] {
            let bytes = stereo_bytes(&ltc, channel);
            let label = scan_reader(&mut bytes.as_slice(), 2).expect("label");
            assert_eq!(label.name, "overview");
        }
    }

    #[test]
    fn finds_a_label_that_only_starts_after_the_first_block() {
        let mut mono = vec![0.0f32; SAMPLE_RATE * 25];
        mono.extend(ltc_samples(4.0));
        let bytes: Vec<u8> = mono.iter().flat_map(|s| s.to_le_bytes()).collect();
        let label = scan_reader(&mut bytes.as_slice(), 1).expect("label");
        assert_eq!(label.id, 3);
    }

    #[test]
    fn plain_audio_has_no_label() {
        let mono: Vec<f32> = (0..SAMPLE_RATE * 3)
            .map(|i| (i as f32 * 0.01).sin())
            .collect();
        let bytes: Vec<u8> = mono.iter().flat_map(|s| s.to_le_bytes()).collect();
        assert!(scan_reader(&mut bytes.as_slice(), 1).is_none());
    }

    #[test]
    fn parses_ffprobe_channel_counts() {
        assert_eq!(parse_channel_counts("2\n1,\n\n"), vec![2, 1]);
    }

    #[test]
    fn recognises_audio_extensions() {
        assert!(is_audio(Path::new("a/ZOOM0001.WAV")));
        assert!(is_audio(Path::new("take.flac")));
        assert!(!is_audio(Path::new("clip.mp4")));
    }

    /// End to end through real ffmpeg/ffprobe, when they're installed:
    /// writes the generated timecode to a WAV file and reads it back.
    #[test]
    fn decodes_a_real_wav_file_through_ffmpeg() {
        if Command::new("ffmpeg").arg("-version").output().is_err() {
            eprintln!("ffmpeg not installed; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let raw = dir.path().join("ltc.f32");
        let wav = dir.path().join("ZOOM0001.WAV");
        std::fs::write(&raw, stereo_bytes(&ltc_samples(4.0), 1)).unwrap();
        let status = Command::new("ffmpeg")
            .args([
                "-nostdin", "-v", "error", "-f", "f32le", "-ar", "48000", "-ac", "2", "-i",
            ])
            .arg(&raw)
            .args(["-c:a", "pcm_s16le"])
            .arg(&wav)
            .status()
            .unwrap();
        assert!(status.success());
        let label = decode_timecode_label(&wav, Duration::from_secs(60)).expect("label");
        assert_eq!(label.location, "North Ridge");

        // The same file's timecode track: 09:00:00:00 starts the file.
        let track = timecode_track(&wav, Duration::from_secs(60)).expect("track");
        assert_eq!(track.nominal_fps, 25);
        let start = track.locate("09:00:00:00".parse().unwrap());
        assert!(start.seconds.abs() < 0.001, "{}", start.seconds);
        let two = track.locate("09:00:02:00".parse().unwrap());
        assert!((two.seconds - 2.0).abs() < 0.001, "{}", two.seconds);
    }
}
