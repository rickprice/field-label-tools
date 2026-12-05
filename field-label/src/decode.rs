//! Reads SMPTE LTC frames, and the shoot-metadata packets carried in
//! their user bits (see [`crate::ltc`]), back out of recorded audio.
//!
//! Written to cope with a real recording rather than only this crate's
//! own clean output: it removes any DC offset, uses hysteresis so low-
//! level noise near zero doesn't count as a transition, and learns the
//! bit-cell length from the audio itself (so any frame rate, any sample
//! rate, and a bit of speed drift all work) instead of being told the
//! frame rate. Biphase mark coding is polarity-independent, so an
//! inverted signal decodes the same.
//!
//! A packet only counts if its CRC-32 checks out and every frame it
//! spans was decoded back-to-back with no glitch in between; the
//! generator repeats the packet continuously, so a damaged copy is just
//! skipped in favour of the next one.

use crate::LabelPayload;
use crate::ltc::{PACKET_MAGIC, PACKET_VERSION, PACKET_VERSION_UTC, crc32};

const SYNC_WORD: [u8; 16] = [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1];

/// One decoded LTC frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    pub hours: u8,
    pub minutes: u8,
    pub seconds: u8,
    pub frames: u8,
    pub drop_frame: bool,
    /// The frame's 32 user bits as 4 bytes, in the byte order
    /// [`crate::ltc`] documents.
    pub user_bytes: [u8; 4],
    /// Sample index (in the input) where this frame's first bit started.
    pub sample_offset: usize,
    /// True when this frame directly follows the previous one in the
    /// returned list, with nothing lost in between.
    pub follows_previous: bool,
}

/// Decodes every LTC frame found in `samples` (mono, any sample rate).
pub fn decode_frames(samples: &[f32]) -> Vec<Frame> {
    let transitions = find_transitions(samples);
    if transitions.len() < 32 {
        return Vec::new();
    }
    let gaps: Vec<f64> = transitions.windows(2).map(|w| w[1] - w[0]).collect();
    let Some((short, long)) = estimate_cell_lengths(&gaps) else {
        return Vec::new();
    };
    let bits = gaps_to_bits(&transitions, &gaps, short, long);
    bits_to_frames(&bits)
}

/// Every packet payload (the raw JSON bytes) whose CRC checks out, in
/// the order they appear.
pub fn decode_payloads(samples: &[f32]) -> Vec<Vec<u8>> {
    payloads_from_frames(&decode_frames(samples))
}

/// Like [`decode_payloads`], parsed into labels, with consecutive
/// repeats of the same label collapsed into one. The timestamp in each
/// copy is when that copy started playing, so it is ignored when
/// deciding whether two copies are "the same label".
pub fn decode_labels(samples: &[f32]) -> Vec<LabelPayload> {
    let mut labels: Vec<LabelPayload> = Vec::new();
    for payload in decode_payloads(samples) {
        let Ok(text) = std::str::from_utf8(&payload) else {
            continue;
        };
        let Ok(label) = LabelPayload::from_json(text) else {
            continue;
        };
        let same_as_last = labels.last().is_some_and(|last| {
            LabelPayload {
                timestamp_utc: label.timestamp_utc.clone(),
                ..last.clone()
            } == label
        });
        if !same_as_last {
            labels.push(label);
        }
    }
    labels
}

/// One metadata packet found in the user bits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The payload (label JSON) bytes.
    pub payload: Vec<u8>,
    /// For a version 2 packet: UTC microseconds since the Unix epoch at
    /// which `first_frame` started playing on the generator.
    pub utc_micros: Option<i64>,
    /// The frame the packet starts in.
    pub first_frame: Frame,
}

/// Every CRC-valid packet in `samples`, in order.
pub fn decode_packets(samples: &[f32]) -> Vec<Packet> {
    packets_from_frames(&decode_frames(samples))
}

/// Finds packets in the user bytes of each run of back-to-back frames.
pub fn packets_from_frames(frames: &[Frame]) -> Vec<Packet> {
    let mut found = Vec::new();
    let mut run: Vec<Frame> = Vec::new();
    for frame in frames {
        if !frame.follows_previous {
            scan_packets(&run, &mut found);
            run.clear();
        }
        run.push(*frame);
    }
    scan_packets(&run, &mut found);
    found
}

/// Payloads only, from [`packets_from_frames`].
pub fn payloads_from_frames(frames: &[Frame]) -> Vec<Vec<u8>> {
    packets_from_frames(frames)
        .into_iter()
        .map(|p| p.payload)
        .collect()
}

fn scan_packets(frames: &[Frame], found: &mut Vec<Packet>) {
    let bytes: Vec<u8> = frames.iter().flat_map(|f| f.user_bytes).collect();
    let mut i = 0;
    while i + 9 <= bytes.len() {
        let version = bytes[i + 2];
        if bytes[i..i + 2] != PACKET_MAGIC
            || (version != PACKET_VERSION && version != PACKET_VERSION_UTC)
        {
            i += 1;
            continue;
        }
        let len = u16::from_le_bytes([bytes[i + 3], bytes[i + 4]]) as usize;
        let header = if version == PACKET_VERSION_UTC { 13 } else { 5 };
        let end = i + header + len;
        if end + 4 > bytes.len() {
            i += 1;
            continue;
        }
        let crc = u32::from_le_bytes([bytes[end], bytes[end + 1], bytes[end + 2], bytes[end + 3]]);
        if crc32(&bytes[i + 2..end]) == crc {
            let utc_micros = (version == PACKET_VERSION_UTC).then(|| {
                let mut raw = [0u8; 8];
                raw.copy_from_slice(&bytes[i + 5..i + 13]);
                i64::from_le_bytes(raw)
            });
            found.push(Packet {
                payload: bytes[i + header..end].to_vec(),
                utc_micros,
                first_frame: frames[i / 4],
            });
            i = end + 4;
        } else {
            i += 1;
        }
    }
}

/// Sub-sample positions where the signal changes polarity, with
/// hysteresis: a change only counts once the signal has gone past
/// `threshold` on the other side, and is placed at the zero crossing
/// that led there.
fn find_transitions(samples: &[f32]) -> Vec<f64> {
    if samples.is_empty() {
        return Vec::new();
    }
    let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / samples.len() as f64;
    let mean_abs = samples
        .iter()
        .map(|&s| (f64::from(s) - mean).abs())
        .sum::<f64>()
        / samples.len() as f64;
    if mean_abs < 1e-6 {
        return Vec::new();
    }
    let threshold = mean_abs * 0.25;

    let mut transitions = Vec::new();
    let mut state: Option<bool> = None;
    let mut last_zero_crossing = 0.0f64;
    let mut prev = f64::from(samples[0]) - mean;
    for (i, &raw) in samples.iter().enumerate().skip(1) {
        let s = f64::from(raw) - mean;
        if (prev < 0.0) != (s < 0.0) {
            let fraction = if (s - prev).abs() > f64::EPSILON {
                -prev / (s - prev)
            } else {
                0.0
            };
            last_zero_crossing = (i - 1) as f64 + fraction;
        }
        let high = if s > threshold {
            Some(true)
        } else if s < -threshold {
            Some(false)
        } else {
            None
        };
        if let Some(high) = high {
            if state.is_some_and(|current| current != high) {
                transitions.push(last_zero_crossing);
            }
            state = Some(high);
        }
        prev = s;
    }
    transitions
}

/// Two-cluster split of the gaps between transitions into half-cells
/// (a '1' bit's two halves) and full cells (a '0' bit), returning their
/// average lengths. `None` if the gaps don't look like biphase mark
/// code (the long cluster should be about twice the short one).
fn estimate_cell_lengths(gaps: &[f64]) -> Option<(f64, f64)> {
    let mut sorted = gaps.to_vec();
    sorted.sort_by(f64::total_cmp);
    let p5 = sorted[sorted.len() / 20];
    let p95 = sorted[sorted.len() * 19 / 20];
    let mut threshold = (p5 + p95) / 2.0;
    let (mut short, mut long) = (p5, p95);
    for _ in 0..16 {
        let (mut s_sum, mut s_n, mut l_sum, mut l_n) = (0.0, 0usize, 0.0, 0usize);
        for &g in &sorted {
            if g < threshold {
                s_sum += g;
                s_n += 1;
            } else {
                l_sum += g;
                l_n += 1;
            }
        }
        if s_n == 0 || l_n == 0 {
            return None;
        }
        short = s_sum / s_n as f64;
        long = l_sum / l_n as f64;
        threshold = (short + long) / 2.0;
    }
    let ratio = long / short;
    (1.6..=2.5).contains(&ratio).then_some((short, long))
}

/// One demodulated bit, tagged with where it started and which unbroken
/// stretch of signal it belongs to (a glitch starts a new stretch, so
/// frames on either side of it are never treated as back-to-back).
#[derive(Clone, Copy)]
struct Bit {
    value: u8,
    sample_offset: usize,
    stretch: usize,
}

fn gaps_to_bits(transitions: &[f64], gaps: &[f64], short: f64, long: f64) -> Vec<Bit> {
    let threshold = (short + long) / 2.0;
    let too_short = short * 0.5;
    let too_long = long * 1.5;

    let mut bits = Vec::new();
    let mut stretch = 0usize;
    let mut i = 0;
    while i < gaps.len() {
        let g = gaps[i];
        if !(too_short..=too_long).contains(&g) {
            stretch += 1;
            i += 1;
            continue;
        }
        let offset = transitions[i].max(0.0) as usize;
        if g >= threshold {
            bits.push(Bit {
                value: 0,
                sample_offset: offset,
                stretch,
            });
            i += 1;
        } else if i + 1 < gaps.len() && (too_short..threshold).contains(&gaps[i + 1]) {
            bits.push(Bit {
                value: 1,
                sample_offset: offset,
                stretch,
            });
            i += 2;
        } else {
            // A lone half-cell: we were out of step with the cell
            // boundaries. Drop it and resynchronise from the next one.
            stretch += 1;
            i += 1;
        }
    }
    bits
}

fn bits_to_frames(bits: &[Bit]) -> Vec<Frame> {
    let field = |frame: &[Bit], start: usize, width: usize| -> u8 {
        (0..width).fold(0u8, |acc, i| acc | (frame[start + i].value << i))
    };

    let mut frames: Vec<Frame> = Vec::new();
    let mut last_start: Option<usize> = None;
    let mut start = 0;
    while start + 80 <= bits.len() {
        let window = &bits[start..start + 80];
        let is_sync = window[64..80]
            .iter()
            .zip(SYNC_WORD.iter())
            .all(|(bit, &expected)| bit.value == expected);
        if !is_sync || window[0].stretch != window[79].stretch {
            start += 1;
            continue;
        }

        let frame_units = field(window, 0, 4);
        let seconds_units = field(window, 16, 4);
        let minutes_units = field(window, 32, 4);
        let hours_units = field(window, 48, 4);
        let frames_value = frame_units + field(window, 8, 2) * 10;
        let seconds = seconds_units + field(window, 24, 3) * 10;
        let minutes = minutes_units + field(window, 40, 3) * 10;
        let hours = hours_units + field(window, 56, 2) * 10;
        if frame_units > 9
            || seconds_units > 9
            || minutes_units > 9
            || hours_units > 9
            || frames_value > 29
            || seconds > 59
            || minutes > 59
            || hours > 23
        {
            start += 1;
            continue;
        }

        let mut user_bytes = [0u8; 4];
        for (group, bit_start) in (4..64).step_by(8).enumerate() {
            let nibble = field(window, bit_start, 4);
            user_bytes[group / 2] |= if group % 2 == 0 { nibble } else { nibble << 4 };
        }

        let follows_previous = last_start
            .is_some_and(|prev| start - prev == 80 && bits[prev].stretch == window[0].stretch);
        frames.push(Frame {
            hours,
            minutes,
            seconds,
            frames: frames_value,
            drop_frame: window[10].value == 1,
            user_bytes,
            sample_offset: window[0].sample_offset,
            follows_previous,
        });
        last_start = Some(start);
        start += 80;
    }
    frames
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::ltc::{LtcGenerator, MetadataSource};

    const JSON: &str = r#"{"client":"Acme Co","project":"P1","location":"North Ridge","id":3,"name":"overview","timestamp_utc":"2026-11-26T00:10:00Z"}"#;

    fn generate(
        fps: f64,
        drop_frame: bool,
        sample_rate: f64,
        seconds: f64,
        json: &str,
    ) -> Vec<f32> {
        let source: MetadataSource = Arc::new(Mutex::new(json.as_bytes().to_vec()));
        let mut generator =
            LtcGenerator::new(sample_rate, fps, drop_frame, 10, 4, 58, 2).with_metadata(source);
        (0..(sample_rate * seconds) as usize)
            .map(|_| generator.next_sample())
            .collect()
    }

    #[test]
    fn decodes_timecode_and_labels_at_every_rate() {
        for (fps, drop_frame) in [
            (24.0, false),
            (25.0, false),
            (29.97, true),
            (29.97, false),
            (30.0, false),
        ] {
            for sample_rate in [44_100.0, 48_000.0, 96_000.0] {
                let samples = generate(fps, drop_frame, sample_rate, 4.0, JSON);
                let frames = decode_frames(&samples);
                assert!(
                    frames.len() as f64 >= fps * 3.5,
                    "{fps}@{sample_rate}: {} frames",
                    frames.len()
                );
                assert!(frames.iter().all(|f| f.drop_frame == drop_frame));
                assert_eq!((frames[0].hours, frames[0].minutes), (10, 4));

                let labels = decode_labels(&samples);
                assert_eq!(labels.len(), 1, "{fps}@{sample_rate}: {labels:?}");
                assert_eq!(labels[0].name, "overview");
                assert_eq!(labels[0].id, 3);
            }
        }
    }

    #[test]
    fn survives_inversion_dc_offset_gain_and_noise() {
        let clean = generate(25.0, false, 48_000.0, 4.0, JSON);
        // Deterministic pseudo-noise, so the test is repeatable.
        let mut seed = 0x1234_5678u32;
        let noisy: Vec<f32> = clean
            .iter()
            .map(|&s| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
                -s * 0.1 + 0.05 + noise * 0.02
            })
            .collect();
        let labels = decode_labels(&noisy);
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].location, "North Ridge");
    }

    #[test]
    fn a_corrupted_copy_is_skipped_and_a_later_one_used() {
        let mut samples = generate(25.0, false, 48_000.0, 6.0, JSON);
        // Flatten 50 ms in the first second: whatever packet spans it is lost.
        for s in &mut samples[30_000..32_400] {
            *s = 0.0;
        }
        let labels = decode_labels(&samples);
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].project, "P1");
    }

    #[test]
    fn silence_and_plain_ltc_yield_no_labels() {
        assert!(decode_labels(&vec![0.0; 48_000]).is_empty());
        let mut generator = LtcGenerator::new(48_000.0, 25.0, false, 1, 2, 3, 0);
        let samples: Vec<f32> = (0..96_000).map(|_| generator.next_sample()).collect();
        assert!(!decode_frames(&samples).is_empty());
        assert!(decode_labels(&samples).is_empty());
    }

    #[test]
    fn utc_anchors_come_back_with_the_frame_they_start_on() {
        let source: MetadataSource = Arc::new(Mutex::new(JSON.as_bytes().to_vec()));
        let mut generator = LtcGenerator::new(48_000.0, 25.0, false, 10, 0, 0, 0);
        // Sample 0 plays at 2026-12-05T04:00:00Z.
        let t0 = 1_764_907_200_000_000i64;
        generator.set_clock_anchor(0, t0);
        let mut generator = generator.with_metadata(source);
        let samples: Vec<f32> = (0..48_000 * 6).map(|_| generator.next_sample()).collect();
        let packets = decode_packets(&samples);
        assert!(packets.len() >= 2, "{}", packets.len());
        for packet in &packets {
            let utc = packet.utc_micros.expect("version 2 packet");
            // The packet's first frame starts at frame k = k * 1920 samples
            // = k * 40ms; its UTC must match to the microsecond.
            let frame = &packet.first_frame;
            assert_eq!((frame.hours, frame.minutes), (10, 0));
            let k = i64::from(frame.seconds) * 25 + i64::from(frame.frames);
            assert_eq!(utc, t0 + k * 40_000, "{frame:?}");
            assert_eq!(packet.payload, JSON.as_bytes());
        }
    }

    #[test]
    fn a_changed_label_is_reported_separately() {
        let source: MetadataSource = Arc::new(Mutex::new(JSON.as_bytes().to_vec()));
        let mut generator =
            LtcGenerator::new(48_000.0, 25.0, false, 1, 2, 3, 0).with_metadata(Arc::clone(&source));
        let mut samples: Vec<f32> = (0..144_000).map(|_| generator.next_sample()).collect();
        *source.lock().unwrap() = JSON.replace(r#""id":3"#, r#""id":4"#).into_bytes();
        samples.extend((0..144_000).map(|_| generator.next_sample()));
        let ids: Vec<u64> = decode_labels(&samples).iter().map(|l| l.id).collect();
        assert_eq!(ids, vec![3, 4]);
    }
}
