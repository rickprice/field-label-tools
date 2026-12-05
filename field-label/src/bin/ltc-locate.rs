//! ltc-locate: where a timecode falls in a recording's audio.
//!
//!   ltc-locate FILE                 the file's timecode span
//!   ltc-locate FILE TIMECODE...     where each TIMECODE falls in FILE
//!   ltc-locate --max-seconds N ...  read at most N seconds (default 3600)
//!
//! Offsets are from the start of the file, in seconds and in samples at
//! 48kHz, and can be negative or past the end when the timecode is
//! outside the recording -- which is what an editor needs to line clips
//! up on one timeline. Needs ffmpeg/ffprobe on PATH. All the work is in
//! the field-label crate (media::audio::timecode_track, locate::Track).

use std::process::ExitCode;
use std::time::Duration;

use field_label::locate::Timecode;
use field_label::media::audio;

const USAGE: &str = "usage: ltc-locate [--max-seconds N] FILE [TIMECODE...]";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut max_seconds = 3600u64;
    if let Some(i) = args.iter().position(|a| a == "--max-seconds") {
        let Some(value) = args.get(i + 1).and_then(|v| v.parse().ok()) else {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        };
        max_seconds = value;
        args.drain(i..=i + 1);
    }
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let path = std::path::PathBuf::from(&args[0]);
    let mut timecodes = Vec::new();
    for arg in &args[1..] {
        match arg.parse::<Timecode>() {
            Ok(tc) => timecodes.push(tc),
            Err(err) => {
                eprintln!("{err}");
                return ExitCode::from(2);
            }
        }
    }

    let Some(track) = audio::timecode_track(&path, Duration::from_secs(max_seconds)) else {
        eprintln!("{}: no timecode found", path.display());
        return ExitCode::FAILURE;
    };

    let rate = format!(
        "{:.3} fps{}",
        track.fps(),
        if track.drop_frame { " drop-frame" } else { "" }
    );
    let sr = audio::SAMPLE_RATE as f64;
    if timecodes.is_empty() {
        println!("file: {}", path.display());
        println!("rate: {rate}");
        println!(
            "first: {} at {:.4}s (sample {})",
            track.first,
            track.first_sample as f64 / sr,
            track.first_sample
        );
        println!(
            "last: {} at {:.4}s (sample {})",
            track.last,
            track.last_sample as f64 / sr,
            track.last_sample
        );
        let (at_start, into) = track.timecode_at(0.0);
        println!("at file start: {at_start} + {into:.3} frame");
        return ExitCode::SUCCESS;
    }
    for tc in timecodes {
        let loc = track.locate(tc);
        println!(
            "{tc}\t{:.4}s\tsample {:.0}{}",
            loc.seconds,
            loc.sample,
            if loc.within {
                ""
            } else {
                "\t(outside recording)"
            }
        );
    }
    ExitCode::SUCCESS
}
