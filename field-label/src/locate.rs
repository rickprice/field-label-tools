//! Where a given timecode falls in a recording, for lining up several
//! cameras/recorders that all heard the same Timecode Warble.
//!
//! Works from the frames [`crate::decode::decode_frames`] found: the
//! frame rate (nominal 24/25/30, and drop-frame) and the exact samples
//! per frame are measured from the recording itself (a least-squares fit
//! of every decoded frame's position against its frame number), so the
//! answer is sub-frame accurate and doesn't depend on any single frame
//! having decoded. The requested timecode doesn't need to be in the
//! recording at all: a time before its start or after its end comes back
//! as a negative or past-the-end offset, which is exactly what an editor
//! needs to place a clip on a shared timeline.
//!
//! With [`Track::with_packets`], a track whose timecode carried version 2
//! metadata packets (see [`crate::ltc`]) also knows the exact UTC instant
//! of every point in the file, independent of which device generated the
//! timecode -- the way to line up recordings from different generators.

use std::fmt;
use std::str::FromStr;

use crate::decode::{Frame, Packet};

/// An H:M:S:F timecode. Parses `HH:MM:SS:FF`, or `HH:MM:SS;FF` (the
/// usual drop-frame spelling); the separator doesn't change the meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timecode {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
}

impl From<&Frame> for Timecode {
    fn from(frame: &Frame) -> Self {
        Self {
            hours: frame.hours,
            minutes: frame.minutes,
            seconds: frame.seconds,
            frames: frame.frames,
        }
    }
}

impl fmt::Display for Timecode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02}:{:02}:{:02}:{:02}",
            self.hours, self.minutes, self.seconds, self.frames
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseTimecodeError(String);

impl fmt::Display for ParseTimecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "not a timecode (expected HH:MM:SS:FF): {}", self.0)
    }
}

impl std::error::Error for ParseTimecodeError {}

impl FromStr for Timecode {
    type Err = ParseTimecodeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseTimecodeError(s.to_string());
        let parts: Vec<u8> = s
            .trim()
            .split([':', ';', '.'])
            .map(|p| p.parse().map_err(|_| err()))
            .collect::<Result<_, _>>()?;
        let [hours, minutes, seconds, frames] = parts[..] else {
            return Err(err());
        };
        if hours > 23 || minutes > 59 || seconds > 59 || frames > 29 {
            return Err(err());
        }
        Ok(Self {
            hours,
            minutes,
            seconds,
            frames,
        })
    }
}

/// The recording's timecode track as measured from its decoded frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Track {
    /// Frames per second as counted (24, 25 or 30 -- 30 for 29.97).
    pub nominal_fps: u32,
    pub drop_frame: bool,
    /// Measured samples per timecode frame.
    pub samples_per_frame: f64,
    /// Fitted sample offset of frame number 0 of the day (00:00:00:00);
    /// every other frame's position follows from it.
    origin: f64,
    pub sample_rate: f64,
    pub first: Timecode,
    pub first_sample: usize,
    pub last: Timecode,
    pub last_sample: usize,
    /// UTC microseconds = `.0 + .1 * sample`, fitted from the UTC anchors
    /// in the recording's metadata packets; `None` without any.
    utc_fit: Option<(f64, f64)>,
    /// How many UTC anchors the fit used.
    pub utc_anchors: usize,
}

/// Where a timecode falls in a recording.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Location {
    /// Sample index (fractional) of the start of that timecode's frame.
    /// Negative if it is before the recording starts.
    pub sample: f64,
    /// The same, in seconds.
    pub seconds: f64,
    /// Whether the timecode lies between the first and last decoded frame.
    pub within: bool,
    /// The exact UTC instant (microseconds since the Unix epoch) that
    /// timecode played at, if the recording carried UTC anchors.
    pub utc_micros: Option<i64>,
}

impl Track {
    /// Measures the track from frames decoded from audio at
    /// `sample_rate`. `None` with fewer than two frames, or if they don't
    /// fit a steady frame rate.
    pub fn from_frames(frames: &[Frame], sample_rate: f64) -> Option<Self> {
        if frames.len() < 2 {
            return None;
        }
        let drop_frame = frames.iter().filter(|f| f.drop_frame).count() * 2 > frames.len();
        let first = &frames[0];
        let last = &frames[frames.len() - 1];

        // Nominal rate: first try the highest frame number seen; fall
        // back to the spacing between frames for short clips that never
        // reached the end of a second.
        let max_frame = frames.iter().map(|f| f.frames).max().unwrap_or(0);
        let mut nominal_fps = match max_frame {
            23 => 24,
            24 => 25,
            29 => 30,
            _ => 0,
        };
        if nominal_fps == 0 {
            // A clip too short to show a full second: if it crosses a
            // second boundary, the rate that numbers its frames most
            // consistently wins; otherwise (all within one second, where
            // every rate fits equally) the measured frame spacing decides.
            let errors: Vec<(u32, f64)> = [24, 25, 30]
                .into_iter()
                .map(|fps| (fps, fit_error(frames, fps, drop_frame)))
                .collect();
            let best = errors.iter().min_by(|a, b| a.1.total_cmp(&b.1)).copied()?;
            let all_equal = errors.iter().all(|e| (e.1 - best.1).abs() < 1e-6);
            nominal_fps = if all_equal {
                let measured = sample_rate * frames.len().saturating_sub(1) as f64
                    / (last.sample_offset - first.sample_offset).max(1) as f64;
                [24u32, 25, 30]
                    .into_iter()
                    .min_by(|a, b| {
                        (f64::from(*a) - measured)
                            .abs()
                            .total_cmp(&(f64::from(*b) - measured).abs())
                    })
                    .unwrap_or(25)
            } else {
                best.0
            };
        }

        let (samples_per_frame, origin) = fit(frames, nominal_fps, drop_frame)?;
        if samples_per_frame <= 0.0 {
            return None;
        }
        Some(Self {
            nominal_fps,
            drop_frame,
            samples_per_frame,
            origin,
            sample_rate,
            first: first.into(),
            first_sample: first.sample_offset,
            last: last.into(),
            last_sample: last.sample_offset,
            utc_fit: None,
            utc_anchors: 0,
        })
    }

    /// Adds the UTC anchors carried in `packets` (version 2 metadata
    /// packets decoded from the same audio): each pins the start of one
    /// frame to a UTC instant. With two or more, the fit also absorbs any
    /// difference between the recorder's and the generator's clocks;
    /// with one, the recording's own sample rate is trusted.
    pub fn with_packets(mut self, packets: &[Packet]) -> Self {
        let points: Vec<(f64, f64)> = packets
            .iter()
            .filter_map(|p| {
                let utc = p.utc_micros? as f64;
                let sample = self.frame_start_sample(Timecode::from(&p.first_frame));
                Some((sample, utc))
            })
            .collect();
        self.utc_anchors = points.len();
        self.utc_fit = match points.len() {
            0 => None,
            1 => {
                let slope = 1e6 / self.sample_rate;
                Some((points[0].1 - slope * points[0].0, slope))
            }
            _ => {
                let n = points.len() as f64;
                let mean_x = points.iter().map(|p| p.0).sum::<f64>() / n;
                let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n;
                let sxx: f64 = points.iter().map(|p| (p.0 - mean_x).powi(2)).sum();
                let sxy: f64 = points.iter().map(|p| (p.0 - mean_x) * (p.1 - mean_y)).sum();
                let slope = if sxx > 0.0 {
                    sxy / sxx
                } else {
                    1e6 / self.sample_rate
                };
                Some((mean_y - slope * mean_x, slope))
            }
        };
        self
    }

    /// The exact UTC instant (microseconds since the Unix epoch) at which
    /// `sample` of the file played on the generator, if known.
    pub fn utc_at(&self, sample: f64) -> Option<i64> {
        self.utc_fit
            .map(|(intercept, slope)| (intercept + slope * sample).round() as i64)
    }

    /// The sample of the file (fractional; negative or past the end if
    /// outside it) that played at UTC `utc_micros`, if known.
    pub fn sample_at_utc(&self, utc_micros: i64) -> Option<f64> {
        self.utc_fit
            .filter(|(_, slope)| *slope != 0.0)
            .map(|(intercept, slope)| (utc_micros as f64 - intercept) / slope)
    }

    fn frame_start_sample(&self, timecode: Timecode) -> f64 {
        let day = frames_per_day(self.nominal_fps, self.drop_frame) as f64;
        let mut index = frame_index(timecode, self.nominal_fps, self.drop_frame) as f64;
        let first_index = (self.first_sample as f64 - self.origin) / self.samples_per_frame;
        if index - first_index > day / 2.0 {
            index -= day;
        } else if first_index - index > day / 2.0 {
            index += day;
        }
        self.origin + index * self.samples_per_frame
    }

    /// The measured frame rate (e.g. 29.97 for 29.97 drop- or non-drop).
    pub fn fps(&self) -> f64 {
        self.sample_rate / self.samples_per_frame
    }

    /// The timecode playing at `sample`, plus how far into that frame it
    /// is (0.0 to 1.0) -- e.g. the timecode at a file's first sample.
    /// Extrapolates outside the recording the same way [`Self::locate`]
    /// does.
    pub fn timecode_at(&self, sample: f64) -> (Timecode, f64) {
        let index = (sample - self.origin) / self.samples_per_frame;
        let whole = index.floor();
        (
            timecode_from_index(whole as i64, self.nominal_fps, self.drop_frame),
            index - whole,
        )
    }

    /// Where `timecode` falls. A timecode that would be more than 12
    /// hours from the recording is taken to be on the other side of
    /// midnight.
    pub fn locate(&self, timecode: Timecode) -> Location {
        let sample = self.frame_start_sample(timecode);
        let within =
            sample >= self.first_sample as f64 - 0.5 && sample <= self.last_sample as f64 + 0.5;
        Location {
            sample,
            seconds: sample / self.sample_rate,
            within,
            utc_micros: self.utc_at(sample),
        }
    }
}

/// The inverse of [`frame_index`], wrapping at 24 hours.
pub fn timecode_from_index(index: i64, nominal_fps: u32, drop_frame: bool) -> Timecode {
    let fps = i64::from(nominal_fps);
    let mut n = index.rem_euclid(frames_per_day(nominal_fps, drop_frame));
    if drop_frame {
        // 10-minute blocks hold 10*60*fps - 9*2 frames; within a block the
        // first minute keeps all its numbers, each later one drops two.
        let per_ten = 10 * 60 * fps - 18;
        let per_minute = 60 * fps - 2;
        let tens = n / per_ten;
        let rem = n % per_ten;
        let extra_minutes = if rem < 60 * fps {
            0
        } else {
            (rem - 60 * fps) / per_minute + 1
        };
        n += 18 * tens + 2 * extra_minutes;
    }
    let frames = n % fps;
    let total_seconds = n / fps;
    Timecode {
        hours: (total_seconds / 3600) as u8,
        minutes: (total_seconds / 60 % 60) as u8,
        seconds: (total_seconds % 60) as u8,
        frames: frames as u8,
    }
}

/// Frame number since 00:00:00:00, counting only frames that exist
/// (drop-frame skips numbers 0 and 1 at each minute not divisible by 10).
pub fn frame_index(tc: Timecode, nominal_fps: u32, drop_frame: bool) -> i64 {
    let fps = i64::from(nominal_fps);
    let total_minutes = i64::from(tc.hours) * 60 + i64::from(tc.minutes);
    let raw = (total_minutes * 60 + i64::from(tc.seconds)) * fps + i64::from(tc.frames);
    if drop_frame {
        raw - 2 * (total_minutes - total_minutes / 10)
    } else {
        raw
    }
}

fn frames_per_day(nominal_fps: u32, drop_frame: bool) -> i64 {
    frame_index(
        Timecode {
            hours: 23,
            minutes: 59,
            seconds: 59,
            frames: (nominal_fps - 1) as u8,
        },
        nominal_fps,
        drop_frame,
    ) + 1
}

/// Frame indices unwrapped across midnight, so a recording that runs
/// through 00:00:00:00 still increases monotonically.
fn indices(frames: &[Frame], nominal_fps: u32, drop_frame: bool) -> Vec<f64> {
    let day = frames_per_day(nominal_fps, drop_frame);
    let mut out = Vec::with_capacity(frames.len());
    let mut offset = 0i64;
    let mut prev: Option<i64> = None;
    for frame in frames {
        let index = frame_index(frame.into(), nominal_fps, drop_frame);
        if let Some(p) = prev {
            if index + offset < p - day / 2 {
                offset += day;
            }
        }
        prev = Some(index + offset);
        out.push((index + offset) as f64);
    }
    out
}

/// Least-squares line through (frame index, sample offset):
/// (samples per frame, sample offset at index 0).
fn fit(frames: &[Frame], nominal_fps: u32, drop_frame: bool) -> Option<(f64, f64)> {
    let xs = indices(frames, nominal_fps, drop_frame);
    let n = xs.len() as f64;
    let mean_x = xs.iter().sum::<f64>() / n;
    let mean_y = frames.iter().map(|f| f.sample_offset as f64).sum::<f64>() / n;
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for (x, f) in xs.iter().zip(frames) {
        sxx += (x - mean_x) * (x - mean_x);
        sxy += (x - mean_x) * (f.sample_offset as f64 - mean_y);
    }
    if sxx == 0.0 {
        return None;
    }
    let slope = sxy / sxx;
    Some((slope, mean_y - slope * mean_x))
}

fn fit_error(frames: &[Frame], nominal_fps: u32, drop_frame: bool) -> f64 {
    let Some((slope, intercept)) = fit(frames, nominal_fps, drop_frame) else {
        return f64::INFINITY;
    };
    indices(frames, nominal_fps, drop_frame)
        .iter()
        .zip(frames)
        .map(|(x, f)| (f.sample_offset as f64 - (intercept + slope * x)).powi(2))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_frames;
    use crate::ltc::LtcGenerator;

    fn track(
        fps: f64,
        drop_frame: bool,
        start: (u8, u8, u8, u8),
        seconds: f64,
    ) -> (Track, Vec<f32>) {
        let mut generator = LtcGenerator::new(
            48_000.0, fps, drop_frame, start.0, start.1, start.2, start.3,
        );
        let samples: Vec<f32> = (0..(48_000.0 * seconds) as usize)
            .map(|_| generator.next_sample())
            .collect();
        (
            Track::from_frames(&decode_frames(&samples), 48_000.0).unwrap(),
            samples,
        )
    }

    fn tc(s: &str) -> Timecode {
        s.parse().unwrap()
    }

    #[test]
    fn parses_and_prints_timecodes() {
        assert_eq!(tc("10:04:58;02").to_string(), "10:04:58:02");
        assert!("10:04:58".parse::<Timecode>().is_err());
        assert!("24:00:00:00".parse::<Timecode>().is_err());
    }

    #[test]
    fn drop_frame_index_skips_two_numbers_per_non_tens_minute() {
        let a = frame_index(tc("00:00:59:29"), 30, true);
        assert_eq!(frame_index(tc("00:01:00:02"), 30, true), a + 1);
        let b = frame_index(tc("00:09:59:29"), 30, true);
        assert_eq!(frame_index(tc("00:10:00:00"), 30, true), b + 1);
    }

    #[test]
    fn locates_a_timecode_to_within_a_sample_at_every_rate() {
        for (fps, drop_frame, nominal) in [
            (24.0, false, 24),
            (25.0, false, 25),
            (29.97, true, 30),
            (29.97, false, 30),
            (30.0, false, 30),
        ] {
            let (track, _) = track(fps, drop_frame, (10, 4, 58, 2), 4.0);
            assert_eq!(track.nominal_fps, nominal);
            assert_eq!(track.drop_frame, drop_frame);
            // Frame k after the start begins exactly k * samples-per-frame in.
            let spf = 48_000.0 / fps;
            assert!(
                (track.samples_per_frame - spf).abs() < 0.01,
                "{fps}: {}",
                track.samples_per_frame
            );
            let start = track.locate(tc("10:04:58:02"));
            // Within 2 samples (~40us at 48kHz): transitions are placed
            // by interpolated zero crossings, then rounded down.
            assert!(start.sample.abs() < 2.0, "{fps}: start at {}", start.sample);
            let later = track.locate(track.last);
            assert!(later.within);
            assert!((later.sample - track.last_sample as f64).abs() < 2.0);
        }
    }

    #[test]
    fn timecode_from_index_inverts_frame_index() {
        for (fps, drop_frame) in [(24, false), (25, false), (30, false), (30, true)] {
            for step in [1, 7, 997, 17_983] {
                let mut i = 0;
                while i < frames_per_day(fps, drop_frame) {
                    let tc = timecode_from_index(i, fps, drop_frame);
                    assert_eq!(
                        frame_index(tc, fps, drop_frame),
                        i,
                        "{fps} {drop_frame} {tc}"
                    );
                    i += step * 101;
                }
            }
        }
        assert_eq!(timecode_from_index(1800, 30, true), tc("00:01:00:02"));
    }

    #[test]
    fn reports_the_timecode_at_the_first_sample() {
        let (track, _) = track(29.97, true, (10, 4, 58, 2), 2.0);
        let (at_start, into) = track.timecode_at(0.0);
        assert_eq!(at_start, tc("10:04:58:02"));
        assert!(!(0.05..0.95).contains(&into), "{into}");
        assert!((track.fps() - 29.97).abs() < 0.001);
    }

    #[test]
    fn maps_file_positions_to_exact_utc_and_back() {
        use crate::decode::packets_from_frames;
        use crate::ltc::MetadataSource;
        use std::sync::{Arc, Mutex};

        for (fps, drop_frame) in [(25.0, false), (29.97, true)] {
            let source: MetadataSource = Arc::new(Mutex::new(br#"{"id":1}"#.to_vec()));
            let mut generator = LtcGenerator::new(48_000.0, fps, drop_frame, 10, 4, 58, 2);
            let t0 = 1_764_907_200_000_000i64; // sample 0 plays at this UTC
            generator.set_clock_anchor(0, t0);
            let mut generator = generator.with_metadata(source);
            let samples: Vec<f32> = (0..48_000 * 5).map(|_| generator.next_sample()).collect();
            let frames = decode_frames(&samples);
            let track = Track::from_frames(&frames, 48_000.0)
                .unwrap()
                .with_packets(&packets_from_frames(&frames));
            assert!(
                track.utc_anchors >= 2,
                "{fps}: {} anchors",
                track.utc_anchors
            );

            // File start, and 3s in, to within 50us.
            for (sample, expect) in [(0.0, t0), (144_000.0, t0 + 3_000_000)] {
                let utc = track.utc_at(sample).unwrap();
                assert!((utc - expect).abs() < 50, "{fps}: {utc} vs {expect}");
                let back = track.sample_at_utc(expect).unwrap();
                assert!((back - sample).abs() < 3.0, "{fps}: {back} vs {sample}");
            }
            // A timecode's location carries its UTC too.
            let loc = track.locate(tc("10:04:58:02"));
            assert!((loc.utc_micros.unwrap() - t0).abs() < 50);
        }
    }

    #[test]
    fn no_anchors_means_no_utc() {
        let (track, _) = track(25.0, false, (10, 0, 0, 0), 2.0);
        assert_eq!(track.utc_at(0.0), None);
        assert_eq!(track.locate(tc("10:00:01:00")).utc_micros, None);
    }

    #[test]
    fn times_outside_the_recording_extrapolate() {
        let (track, _) = track(25.0, false, (10, 0, 0, 0), 2.0);
        let before = track.locate(tc("09:59:59:00"));
        assert!(!before.within);
        assert!((before.seconds + 1.0).abs() < 0.001, "{}", before.seconds);
        let after = track.locate(tc("10:00:10:00"));
        assert!((after.seconds - 10.0).abs() < 0.001);
    }

    #[test]
    fn works_across_midnight() {
        let (track, _) = track(25.0, false, (23, 59, 59, 0), 3.0);
        let loc = track.locate(tc("00:00:01:00"));
        assert!(loc.within);
        assert!((loc.seconds - 2.0).abs() < 0.001, "{}", loc.seconds);
    }

    #[test]
    fn a_short_clip_still_finds_its_rate() {
        // Under a second, never reaching frame 23/24/29.
        let (track, _) = track(30.0, false, (1, 0, 0, 0), 0.6);
        assert_eq!(track.nominal_fps, 30);
    }
}
