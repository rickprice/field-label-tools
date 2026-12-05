//! ltc-locate: where a timecode (or an exact UTC moment) falls in a
//! recording, and the exact UTC time of the recording.
//!
//!   ltc-locate FILE                 rate, first/last timecode, and the
//!                                   timecode and exact UTC time at the
//!                                   file's first sample
//!   ltc-locate FILE WHEN...         for each WHEN -- a timecode
//!                                   (HH:MM:SS:FF) or a UTC time
//!                                   (2026-12-05T04:18:27.120Z) -- its
//!                                   exact UTC time and where it starts
//!                                   in FILE
//!   ltc-locate --max-seconds N ...  read at most N seconds (default 3600)
//!
//! Offsets are from the start of the file, in seconds and in samples at
//! 48kHz, and can be negative or past the end when the moment is outside
//! the recording -- which is what an editor needs to line clips up on
//! one timeline. UTC times need timecode from a generator that sends
//! UTC anchors (label-qr-gui / web/index.html from this version on).
//! Needs ffmpeg/ffprobe on PATH. All the work is in the field-label
//! crate (media::audio::timecode_track, locate::Track).

use std::process::ExitCode;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use field_label::locate::{Timecode, Track};
use field_label::media::audio;

const USAGE: &str = "usage: ltc-locate [--max-seconds N] FILE [TIMECODE | UTC-TIME]...";

enum When {
    Timecode(Timecode),
    Utc(i64),
}

fn parse_when(arg: &str) -> Option<When> {
    if let Ok(tc) = arg.parse::<Timecode>() {
        return Some(When::Timecode(tc));
    }
    DateTime::parse_from_rfc3339(arg)
        .ok()
        .map(|dt| When::Utc(dt.timestamp_micros()))
}

fn format_utc(micros: Option<i64>) -> String {
    micros
        .and_then(DateTime::<Utc>::from_timestamp_micros)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Micros, true))
        .unwrap_or_else(|| "(no UTC in this timecode)".to_string())
}

fn offset(track: &Track, sample: f64) -> String {
    let within =
        sample >= track.first_sample as f64 - 0.5 && sample <= track.last_sample as f64 + 0.5;
    format!(
        "{:.6}s\tsample {:.0}{}",
        sample / audio::SAMPLE_RATE as f64,
        sample,
        if within { "" } else { "\t(outside recording)" }
    )
}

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
    let mut whens = Vec::new();
    for arg in &args[1..] {
        match parse_when(arg) {
            Some(when) => whens.push(when),
            None => {
                eprintln!("not a timecode (HH:MM:SS:FF) or UTC time (RFC 3339): {arg}");
                return ExitCode::from(2);
            }
        }
    }

    let Some(track) = audio::timecode_track(&path, Duration::from_secs(max_seconds)) else {
        eprintln!("{}: no timecode found", path.display());
        return ExitCode::FAILURE;
    };

    if whens.is_empty() {
        let sr = audio::SAMPLE_RATE as f64;
        println!("file: {}", path.display());
        println!(
            "rate: {:.3} fps{}",
            track.fps(),
            if track.drop_frame { " drop-frame" } else { "" }
        );
        println!(
            "first: {} at {:.6}s (sample {})",
            track.first,
            track.first_sample as f64 / sr,
            track.first_sample
        );
        println!(
            "last: {} at {:.6}s (sample {})",
            track.last,
            track.last_sample as f64 / sr,
            track.last_sample
        );
        let (at_start, into) = track.timecode_at(0.0);
        println!("file start: {at_start} + {into:.3} frame");
        println!(
            "file start UTC: {} ({} anchor(s))",
            format_utc(track.utc_at(0.0)),
            track.utc_anchors
        );
        return ExitCode::SUCCESS;
    }

    for when in whens {
        match when {
            When::Timecode(tc) => {
                let loc = track.locate(tc);
                println!(
                    "{tc}\t{}\t{}",
                    format_utc(loc.utc_micros),
                    offset(&track, loc.sample)
                );
            }
            When::Utc(micros) => match track.sample_at_utc(micros) {
                Some(sample) => {
                    let (tc, _) = track.timecode_at(sample);
                    println!(
                        "{tc}\t{}\t{}",
                        format_utc(Some(micros)),
                        offset(&track, sample)
                    );
                }
                None => {
                    eprintln!("{}: this timecode carries no UTC time", path.display());
                    return ExitCode::FAILURE;
                }
            },
        }
    }
    ExitCode::SUCCESS
}
