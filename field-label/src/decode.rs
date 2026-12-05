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
use crate::ltc::{
    FEC_HEADER, PACKET_MAGIC, PACKET_VERSION, PACKET_VERSION_FEC, PACKET_VERSION_UTC, crc32,
};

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
    /// For a version 2 or 3 packet with a clock: UTC microseconds since
    /// the Unix epoch at which `first_frame` started playing on the
    /// generator.
    pub utc_micros: Option<i64>,
    /// The frame the packet starts in (or, if that frame was lost and
    /// error correction filled it in, the packet's first frame that
    /// arrived; `utc_micros` is then `None` for this copy).
    pub first_frame: Frame,
    /// Bytes the error correction had to fill in or fix (version 3 only;
    /// 0 for a copy that arrived intact).
    pub repaired_bytes: usize,
}

/// Every valid packet in `samples`, in order.
pub fn decode_packets(samples: &[f32]) -> Vec<Packet> {
    packets_from_frames(&decode_frames(samples))
}

/// Payloads only, from [`packets_from_frames`].
pub fn payloads_from_frames(frames: &[Frame]) -> Vec<Vec<u8>> {
    packets_from_frames(frames)
        .into_iter()
        .map(|p| p.payload)
        .collect()
}

/// Longest run of missing frames bridged when laying frames out in
/// slots; a longer gap starts a separate stretch.
const MAX_GAP_FRAMES: usize = 64;

/// Empty slots put before each stretch: one 255-byte codeword's worth.
const LEAD_FRAMES: usize = 64;

/// Decoded frames laid out one slot per frame period, with a gap where
/// a frame was lost, so the user-bit bytes of lost frames can be treated
/// as erasures by the error correction.
struct Stretch {
    frames: Vec<Option<Frame>>,
}

impl Stretch {
    fn bytes(&self) -> Vec<u8> {
        self.frames
            .iter()
            .flat_map(|f| f.map(|f| f.user_bytes).unwrap_or([0; 4]))
            .collect()
    }

    fn present(&self, byte: usize) -> bool {
        self.frames.get(byte / 4).is_some_and(Option::is_some)
    }
}

/// Places frames into stretches of one-frame slots using their sample
/// offsets (the timecode's own timing), so a missing frame leaves a
/// visible hole rather than silently shifting everything after it.
fn stretches(frames: &[Frame]) -> Vec<Stretch> {
    if frames.is_empty() {
        return Vec::new();
    }
    let mut diffs: Vec<f64> = frames
        .windows(2)
        .filter(|w| w[1].follows_previous)
        .map(|w| (w[1].sample_offset - w[0].sample_offset) as f64)
        .collect();
    if diffs.is_empty() {
        diffs = frames
            .windows(2)
            .map(|w| (w[1].sample_offset - w[0].sample_offset) as f64)
            .collect();
    }
    diffs.sort_by(f64::total_cmp);
    let spacing = diffs.get(diffs.len() / 2).copied().unwrap_or(0.0);

    let start = |frame: Frame| {
        // Room before the first frame that arrived, so a copy that began
        // before the recording (or the decoder's first whole frame) can
        // still be filled in by error correction.
        let mut frames = vec![None; LEAD_FRAMES];
        frames.push(Some(frame));
        Stretch { frames }
    };
    let mut out = vec![start(frames[0])];
    for w in frames.windows(2) {
        let gap = if spacing > 0.0 {
            ((w[1].sample_offset - w[0].sample_offset) as f64 / spacing).round() as usize
        } else {
            usize::MAX
        };
        if gap == 0 {
            continue;
        }
        if gap > MAX_GAP_FRAMES {
            out.push(start(w[1]));
            continue;
        }
        let current = out.last_mut().expect("non-empty");
        current.frames.extend(std::iter::repeat_n(None, gap - 1));
        current.frames.push(Some(w[1]));
    }
    out
}

/// Finds packets in decoded frames, using error correction (version 3)
/// to fill in lost frames and fix damaged bytes.
pub fn packets_from_frames(frames: &[Frame]) -> Vec<Packet> {
    let mut found: Vec<Packet> = Vec::new();
    for stretch in stretches(frames) {
        scan_stretch(&stretch, &mut found);
    }
    found.sort_by_key(|p| p.first_frame.sample_offset);
    found
}

/// A packet's layout, as read from (or predicted for) its header.
#[derive(Clone, Copy)]
struct Layout {
    version: u8,
    payload_len: usize,
    parity: usize,
    has_utc: bool,
}

impl Layout {
    fn parse(h: &[u8]) -> Option<Self> {
        if h.len() < 7 || h[..2] != PACKET_MAGIC {
            return None;
        }
        let payload_len = u16::from_le_bytes([h[3], h[4]]) as usize;
        let layout = match h[2] {
            PACKET_VERSION => Self {
                version: PACKET_VERSION,
                payload_len,
                parity: 0,
                has_utc: false,
            },
            PACKET_VERSION_UTC => Self {
                version: PACKET_VERSION_UTC,
                payload_len,
                parity: 0,
                has_utc: true,
            },
            PACKET_VERSION_FEC if h[5] >= 2 && h[6] <= 1 => Self {
                version: PACKET_VERSION_FEC,
                payload_len,
                parity: h[5] as usize,
                has_utc: h[6] == 1,
            },
            _ => return None,
        };
        (layout.version != PACKET_VERSION_FEC || layout.codeword_len() <= 255).then_some(layout)
    }

    fn header_len(&self) -> usize {
        let fixed = if self.version == PACKET_VERSION_FEC {
            FEC_HEADER
        } else {
            5
        };
        fixed + if self.has_utc { 8 } else { 0 }
    }

    /// Bytes from "F" to the end of the CRC.
    fn data_len(&self) -> usize {
        self.header_len() + self.payload_len + 4
    }

    fn codeword_len(&self) -> usize {
        self.data_len() + self.parity
    }

    fn padded_len(&self) -> usize {
        self.codeword_len().div_ceil(4) * 4
    }
}

fn scan_stretch(stretch: &Stretch, found: &mut Vec<Packet>) {
    let bytes = stretch.bytes();
    // (start byte, layout, header bytes) of every version 3 header seen,
    // used afterwards to predict where neighbours with a damaged header
    // start.
    let mut headers: Vec<(usize, Layout, [u8; FEC_HEADER])> = Vec::new();
    let mut taken = vec![false; stretch.frames.len()];

    let mut i = 0;
    while i + 9 <= bytes.len() {
        let header_ok = (0..7).all(|k| stretch.present(i + k));
        let layout = if header_ok {
            Layout::parse(&bytes[i..i + 7])
        } else {
            None
        };
        if let Some(layout) = layout {
            if layout.version == PACKET_VERSION_FEC {
                // Even a copy too damaged (or cut off) to decode says
                // where its neighbours start and what their header is;
                // the neighbours' own CRC confirms it.
                let mut header = [0u8; FEC_HEADER];
                header.copy_from_slice(&bytes[i..i + FEC_HEADER]);
                headers.push((i, layout, header));
            }
            if let Some(packet) = read_packet(stretch, &bytes, i, layout, None) {
                for slot in i / 4..(i + layout.padded_len()) / 4 {
                    if let Some(t) = taken.get_mut(slot) {
                        *t = true;
                    }
                }
                found.push(packet);
                i += layout.padded_len();
                continue;
            }
        }
        i += 4; // packets always start on a frame
    }

    // Copies whose header was damaged: try where the decoded copies'
    // neighbours must start (the generator sends them back to back),
    // assuming the same header.
    let mut queue = headers;
    while let Some((start, layout, header)) = queue.pop() {
        let step = layout.padded_len();
        for candidate in [start.checked_sub(step), Some(start + step)]
            .into_iter()
            .flatten()
        {
            let slot = candidate / 4;
            if slot >= taken.len() || taken[slot] {
                continue;
            }
            if let Some(packet) = read_packet(stretch, &bytes, candidate, layout, Some(&header)) {
                for s in slot..(candidate + step) / 4 {
                    if let Some(t) = taken.get_mut(s) {
                        *t = true;
                    }
                }
                found.push(packet);
                queue.push((candidate, layout, header));
            }
        }
    }
}

/// Reads the packet with `layout` starting at byte `start`. For a
/// version 3 packet, lost frames (and anything past the end of the
/// recording) are erasures; `assumed_header` replaces the header bytes
/// when predicting a copy whose own header was damaged.
fn read_packet(
    stretch: &Stretch,
    bytes: &[u8],
    start: usize,
    layout: Layout,
    assumed_header: Option<&[u8; FEC_HEADER]>,
) -> Option<Packet> {
    let n = layout.codeword_len();
    // The packet's own first frame, or (when that one was lost and the
    // error correction fills it in) the first frame of it that arrived.
    let first_slot = stretch.frames.get(start / 4).copied().flatten();
    let first_frame = match first_slot {
        Some(frame) => frame,
        None => stretch.frames[start / 4..(start + n).div_ceil(4).min(stretch.frames.len())]
            .iter()
            .find_map(|f| *f)?,
    };
    let mut codeword: Vec<u8> = (start..start + n)
        .map(|b| bytes.get(b).copied().unwrap_or(0))
        .collect();
    let mut repaired_bytes = 0;

    if layout.version == PACKET_VERSION_FEC {
        let mut erasures: Vec<usize> = (0..n).filter(|&k| !stretch.present(start + k)).collect();
        if let Some(header) = assumed_header {
            codeword[..FEC_HEADER].copy_from_slice(header);
            erasures.retain(|&k| k >= FEC_HEADER);
        }
        let (fixed, repaired) = repair(&codeword, layout, &erasures).or_else(|| {
            // Too much lost for this copy alone: the payload is the same
            // in every copy, so take lost payload bytes from the copies
            // either side of it (the CRC rejects the result if the label
            // changed in between).
            let step = layout.padded_len();
            let mut merged = codeword.clone();
            let mut left = Vec::new();
            for &k in &erasures {
                let in_payload = (layout.header_len()..layout.data_len() - 4).contains(&k);
                let other = [1, 2]
                    .into_iter()
                    .flat_map(|m| {
                        [
                            (start + k).checked_sub(m * step),
                            Some(start + k + m * step),
                        ]
                    })
                    .flatten()
                    .find(|&b| stretch.present(b));
                match other {
                    Some(b) if in_payload => merged[k] = bytes[b],
                    _ => left.push(k),
                }
            }
            repair(&merged, layout, &left)
        })?;
        codeword = fixed;
        repaired_bytes = repaired;
    } else if (start / 4..(start + n).div_ceil(4)).any(|slot| match stretch.frames.get(slot) {
        Some(Some(frame)) => slot != start / 4 && !frame.follows_previous,
        _ => true,
    }) {
        // Versions 1 and 2 have no error correction: every frame must
        // have arrived, back to back.
        return None;
    }

    let data_len = layout.data_len();
    let crc = u32::from_le_bytes([
        codeword[data_len - 4],
        codeword[data_len - 3],
        codeword[data_len - 2],
        codeword[data_len - 1],
    ]);
    if crc32(&codeword[2..data_len - 4]) != crc {
        return None;
    }
    // The clock reading belongs to the packet's first frame; if that
    // frame was lost, this copy can't anchor it (its neighbours will).
    let utc_micros = (layout.has_utc && first_slot.is_some()).then(|| {
        let utc_start = layout.header_len() - 8;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&codeword[utc_start..utc_start + 8]);
        i64::from_le_bytes(raw)
    });
    Some(Packet {
        payload: codeword[layout.header_len()..data_len - 4].to_vec(),
        utc_micros,
        first_frame,
        repaired_bytes,
    })
}

/// Runs the error correction on a version 3 codeword; `None` if it
/// can't be repaired or no longer has the header it was read with.
fn repair(codeword: &[u8], layout: Layout, erasures: &[usize]) -> Option<(Vec<u8>, usize)> {
    if erasures.len() > layout.parity {
        return None;
    }
    let mut fixed = codeword.to_vec();
    let repaired = crate::rs::decode(&mut fixed, layout.parity, erasures).ok()?;
    // The header is part of the codeword: it must still say what we
    // assumed it said.
    let n = layout.codeword_len();
    (Layout::parse(&fixed[..7]).map(|l| l.codeword_len()) == Some(n)).then_some((fixed, repaired))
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
        // A copy whose first frame was lost (here, the recording's very
        // first frame) still yields its label, just without a clock.
        let anchored: Vec<_> = packets.iter().filter(|p| p.utc_micros.is_some()).collect();
        assert!(anchored.len() >= 2, "{}", anchored.len());
        for packet in anchored {
            let utc = packet.utc_micros.unwrap();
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

    /// Frames carrying `bytes` (repeated `copies` times), 1920 samples
    /// apart, with the frames whose index is in `drop` left out entirely.
    fn synthetic_frames(packet: &[u8], copies: usize, drop: &[usize]) -> Vec<Frame> {
        let stream: Vec<u8> = packet.repeat(copies);
        let mut out: Vec<Frame> = Vec::new();
        for (index, chunk) in stream.chunks(4).enumerate() {
            if drop.contains(&index) {
                continue;
            }
            let follows_previous = out
                .last()
                .is_some_and(|prev| prev.sample_offset + 1920 == index * 1920);
            out.push(Frame {
                hours: 1,
                minutes: 0,
                seconds: (index / 25) as u8,
                frames: (index % 25) as u8,
                drop_frame: false,
                user_bytes: chunk.try_into().unwrap(),
                sample_offset: index * 1920,
                follows_previous,
            });
        }
        out
    }

    #[test]
    fn a_dropout_inside_the_only_copy_is_repaired() {
        let packet = crate::ltc::encode_packet_fec(JSON.as_bytes(), Some(42));
        // One copy, with 4 frames (16 bytes) missing from its middle.
        let middle = packet.len() / 8;
        let frames = synthetic_frames(&packet, 1, &[middle, middle + 1, middle + 2, middle + 3]);
        let packets = packets_from_frames(&frames);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].payload, JSON.as_bytes());
        assert_eq!(packets[0].utc_micros, Some(42));
        assert!(
            packets[0].repaired_bytes >= 16,
            "{}",
            packets[0].repaired_bytes
        );
    }

    #[test]
    fn a_damaged_header_is_recovered_from_a_neighbouring_copy() {
        let packet = crate::ltc::encode_packet_fec(JSON.as_bytes(), None);
        let frames_per_copy = packet.len() / 4;
        // Lose the first frame (magic + version + half the length) of the
        // second copy; the first copy tells the decoder where and what it is.
        let frames = synthetic_frames(&packet, 2, &[frames_per_copy]);
        let packets = packets_from_frames(&frames);
        assert_eq!(packets.len(), 2, "{packets:?}");
        assert!(packets.iter().all(|p| p.payload == JSON.as_bytes()));
        // Its own first frame never arrived; the next one stands in.
        assert_eq!(
            packets[1].first_frame.sample_offset,
            (frames_per_copy + 1) * 1920
        );
    }

    #[test]
    fn a_partial_copy_at_the_end_of_a_recording_still_decodes() {
        let packet = crate::ltc::encode_packet_fec(JSON.as_bytes(), None);
        let frames_per_copy = packet.len() / 4;
        // The recording stops 3 frames before the only copy ends.
        let mut frames = synthetic_frames(&packet, 1, &[]);
        frames.truncate(frames_per_copy - 3);
        let packets = packets_from_frames(&frames);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].payload, JSON.as_bytes());
    }

    #[test]
    fn copies_too_damaged_alone_are_repaired_together() {
        let packet = crate::ltc::encode_packet_fec(JSON.as_bytes(), Some(7));
        let per_copy = packet.len() / 4;
        // 12 frames (48 bytes, more than the 32 parity bytes) lost from
        // each copy, in different places.
        let first: Vec<usize> = (10..22).collect();
        let second: Vec<usize> = (per_copy + 24..per_copy + 36).collect();
        let lost: Vec<usize> = first.iter().chain(&second).copied().collect();
        let packets = packets_from_frames(&synthetic_frames(&packet, 2, &lost));
        assert_eq!(packets.len(), 2, "{packets:?}");
        assert!(packets.iter().all(|p| p.payload == JSON.as_bytes()));
        assert_eq!(packets[0].utc_micros, Some(7));
    }

    #[test]
    fn older_packet_versions_still_decode() {
        for utc in [None, Some(1_764_907_200_000_000)] {
            let packet = crate::ltc::encode_packet_with_utc(JSON.as_bytes(), utc);
            let packets = packets_from_frames(&synthetic_frames(&packet, 2, &[]));
            assert_eq!(packets.len(), 2);
            assert_eq!(packets[0].payload, JSON.as_bytes());
            assert_eq!(packets[0].utc_micros, utc);
            assert_eq!(packets[0].repaired_bytes, 0);
            // Without parity, a lost frame loses that copy.
            let frames = synthetic_frames(&packet, 2, &[1]);
            assert_eq!(packets_from_frames(&frames).len(), 1);
        }
    }

    #[test]
    fn long_payloads_trade_parity_for_room_then_fall_back() {
        let long = "x".repeat(220);
        let packet = crate::ltc::encode_packet_fec(long.as_bytes(), None);
        assert_eq!(packet[2], crate::ltc::PACKET_VERSION_FEC);
        let parity = usize::from(packet[5]);
        assert!((crate::ltc::MIN_FEC_PARITY..crate::ltc::FEC_PARITY).contains(&parity));
        let packets = packets_from_frames(&synthetic_frames(&packet, 1, &[3]));
        assert_eq!(packets[0].payload, long.as_bytes());

        let too_long = "x".repeat(300);
        let packet = crate::ltc::encode_packet_fec(too_long.as_bytes(), None);
        assert_eq!(packet[2], crate::ltc::PACKET_VERSION);
        let packets = packets_from_frames(&synthetic_frames(&packet, 1, &[]));
        assert_eq!(packets[0].payload, too_long.as_bytes());
    }
}
