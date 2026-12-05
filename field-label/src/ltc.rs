//! SMPTE LTC (linear timecode) "warble" generator -- a native-audio port
//! of `label-qr-gui/web/index.html`'s `LTC_WORKLET_SOURCE`. Keep the two in sync if
//! either changes; see that file's module doc comment for the full
//! bit-level frame format (confirmed against SMPTE 12M's published
//! layout, then corrected against a real decode -- seconds-tens and
//! minutes-tens are 3-bit fields, not 2-bit ones, which can only
//! represent 0-3, not the 0-5 a tens digit needs. That bug produced
//! completely plausible output for any tens digit 0-3 and only
//! surfaced on a test that happened to cross a :58/:59 boundary).
//!
//! This module is deliberately independent of any audio I/O library
//! (`cpal` in label-qr-gui's main.rs is the only place that touches real
//! hardware) so its correctness can be tested in complete isolation and
//! so other programs can generate the same signal (e.g. render it to a
//! WAV file) without pulling in an audio stack.

use std::sync::{Arc, Mutex};

// ── Shoot metadata in the user bits ─────────────────────────────────────
//
// Each LTC frame has eight 4-bit user-bit groups (bits 4-7, 12-15, ...,
// 60-63), i.e. 4 bytes per frame. They carry a repeating "carousel" of
// framed packets, each holding the shoot's *built-in* fields only
// (client/project/location/id/name/timestamp_utc as compact JSON -- never
// the `extra` map, which is where personal details like People/Address/
// Phone Numbers live). photo-splitter reads these back
// from a recording's audio (via this crate's `decode` module) to file it
// into the right shoot folder.
//
// Byte order within a frame: byte j is user-bit group 2j (low nibble)
// and group 2j+1 (high nibble); each group's 4 bits go LSB first, the
// same bit order as the BCD fields. Packet layout:
//
//   "FL" magic (0x46 0x4C), version, payload length (u16 LE),
//   [version 2 only: i64 LE microseconds since the Unix epoch, UTC --
//   the moment the first frame of this packet started playing],
//   payload bytes, CRC-32/IEEE (u32 LE) over everything from the
//   version byte to the end of the payload, then 0x00 padding up to a
//   multiple of 4 so every packet starts on a frame boundary.
//
// Version 2 is what a generator with a clock anchor (see
// LtcGenerator::set_clock_anchor) sends: it pins the timecode to an
// exact UTC instant, about once a second, so recordings from different
// generators (each jam-synced to its own device's local time, with no
// date and its own drift) can still be lined up exactly. Version 1 (no
// clock) is still sent when no anchor is set, and both are read back.
//
// Version 3 (what the generator sends by default) adds Reed-Solomon
// error correction, so a copy damaged by noise or a dropout can still be
// read instead of waiting for the next one:
//
//   "FL", 3, payload length (u16 LE), parity count (u8, normally 32),
//   flags (u8: bit 0 = has UTC), [i64 LE UTC micros if flagged],
//   payload, CRC-32 (u32 LE) over version..payload, then the RS parity
//   bytes (see crate::rs) computed over everything from "F" to the CRC,
//   then 0x00 padding to a multiple of 4.
//
// The whole thing from "F" to the last parity byte is one RS codeword
// (at most 255 bytes: payloads up to 204 bytes with UTC get the full 32
// parity bytes; longer ones get fewer, down to 8 at 228 bytes; beyond
// that the packet falls back to version 1/2). 32 parity bytes repair up
// to 8 completely lost frames (4 bytes each, known lost from the gap in
// the timecode), or 16 corrupted bytes, or any mix with 2*errors +
// erasures <= 32. The CRC stays as a final check against the rare
// miscorrection.
//
// The binary group flag bits are left at 0 ("user bits unspecified"),
// which is what auto-sync tools that ignore user bits expect.
// web/index.html's LTC_WORKLET_SOURCE implements the identical format.

pub const PACKET_MAGIC: [u8; 2] = *b"FL";
/// Packet without a UTC anchor.
pub const PACKET_VERSION: u8 = 1;
/// Packet with a UTC anchor for its first frame.
pub const PACKET_VERSION_UTC: u8 = 2;
/// Packet with Reed-Solomon error correction (and optionally UTC).
pub const PACKET_VERSION_FEC: u8 = 3;
/// Parity bytes per version 3 packet (fewer only for labels too long to
/// fit 32 in one codeword).
pub const FEC_PARITY: usize = 32;
/// Labels too long for even this much parity are sent as version 1/2.
pub const MIN_FEC_PARITY: usize = 8;
/// Bytes of a version 3 packet before the payload, without/with UTC.
pub const FEC_HEADER: usize = 7;

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Frames `payload` as one user-bits packet (see the layout above).
/// Payloads too long for the u16 length field are truncated to empty
/// rather than silently cut mid-JSON -- built-in fields alone are never
/// anywhere near that size.
pub fn encode_packet(payload: &[u8]) -> Vec<u8> {
    encode_packet_with_utc(payload, None)
}

/// Like [`encode_packet`], with `utc_micros` (microseconds since the
/// Unix epoch, UTC, of the moment the packet's first frame starts
/// playing) as a version 2 packet when given.
pub fn encode_packet_with_utc(payload: &[u8], utc_micros: Option<i64>) -> Vec<u8> {
    let payload = if payload.len() > u16::MAX as usize {
        &[][..]
    } else {
        payload
    };
    let mut packet = Vec::with_capacity(payload.len() + 12);
    packet.extend_from_slice(&PACKET_MAGIC);
    packet.push(if utc_micros.is_some() {
        PACKET_VERSION_UTC
    } else {
        PACKET_VERSION
    });
    packet.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    if let Some(utc) = utc_micros {
        packet.extend_from_slice(&utc.to_le_bytes());
    }
    packet.extend_from_slice(payload);
    let crc = crc32(&packet[2..]);
    packet.extend_from_slice(&crc.to_le_bytes());
    while packet.len() % 4 != 0 {
        packet.push(0);
    }
    packet
}

/// A version 3 (error-correcting) packet, or -- if `payload` is too long
/// to fit one 255-byte Reed-Solomon codeword -- the version 1/2 packet
/// [`encode_packet_with_utc`] makes.
pub fn encode_packet_fec(payload: &[u8], utc_micros: Option<i64>) -> Vec<u8> {
    let utc_len = if utc_micros.is_some() { 8 } else { 0 };
    let data_len = FEC_HEADER + utc_len + payload.len() + 4;
    // Full parity when it fits in one 255-byte codeword; a longer label
    // trades some parity for room (but never below MIN_FEC_PARITY).
    let parity = 255usize.saturating_sub(data_len).min(FEC_PARITY) & !1;
    if parity < MIN_FEC_PARITY {
        return encode_packet_with_utc(payload, utc_micros);
    }
    let mut packet = Vec::with_capacity(255);
    packet.extend_from_slice(&PACKET_MAGIC);
    packet.push(PACKET_VERSION_FEC);
    packet.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    packet.push(parity as u8);
    packet.push(u8::from(utc_micros.is_some()));
    if let Some(utc) = utc_micros {
        packet.extend_from_slice(&utc.to_le_bytes());
    }
    packet.extend_from_slice(payload);
    let crc = crc32(&packet[2..]);
    packet.extend_from_slice(&crc.to_le_bytes());
    packet.extend_from_slice(&crate::rs::encode(&packet, parity));
    while packet.len() % 4 != 0 {
        packet.push(0);
    }
    packet
}

/// Shared between the UI thread (which writes the current built-in-fields
/// JSON into it) and the audio thread (which snapshots it at the start
/// of every packet, so a Next press or edited field shows up within one
/// carousel cycle).
pub type MetadataSource = Arc<Mutex<Vec<u8>>>;

/// Builds the 64 BCD/flag/user-bit bits plus the 16-bit sync word for
/// one LTC frame (bits 0-79; see the web version's doc comment for the
/// full field table). `user_bytes` fills the eight user-bit groups.
fn build_frame_bits(h: u8, m: u8, s: u8, f: u8, drop_frame: bool, user_bytes: [u8; 4]) -> [u8; 80] {
    let mut bits = [0u8; 80];
    for (group, start) in (4..64).step_by(8).enumerate() {
        let byte = user_bytes[group / 2];
        let nibble = if group % 2 == 0 {
            byte & 0x0F
        } else {
            byte >> 4
        };
        set_bcd(&mut bits, start, 4, nibble);
    }
    set_bcd(&mut bits, 0, 4, f % 10);
    set_bcd(&mut bits, 8, 2, f / 10);
    bits[10] = u8::from(drop_frame);
    set_bcd(&mut bits, 16, 4, s % 10);
    set_bcd(&mut bits, 24, 3, s / 10);
    set_bcd(&mut bits, 32, 4, m % 10);
    set_bcd(&mut bits, 40, 3, m / 10);
    set_bcd(&mut bits, 48, 4, h % 10);
    set_bcd(&mut bits, 56, 2, h / 10);
    const SYNC: [u8; 16] = [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1];
    bits[64..80].copy_from_slice(&SYNC);
    bits
}

fn set_bcd(bits: &mut [u8; 80], start: usize, width: usize, value: u8) {
    for i in 0..width {
        bits[start + i] = (value >> i) & 1;
    }
}

/// Drop-frame skips displayed frame *numbers* 0 and 1 at the start of
/// every minute except ones divisible by 10. Only ever nudges `f` from
/// 0/1 up to 2 -- a no-op for every other `f` -- so it's safe to call
/// unconditionally right after `f` is set to 0 at a minute boundary.
pub fn first_valid_frame(f: u8, m: u8, drop_frame: bool) -> u8 {
    if drop_frame && m % 10 != 0 && f < 2 {
        2
    } else {
        f
    }
}

/// Live H:M:S:F readout, shared between the audio callback thread (which
/// writes it once per generated frame) and the UI thread (which reads it
/// once per repaint) -- see main.rs's `ltc_readout` field.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Timecode {
    pub h: u8,
    pub m: u8,
    pub s: u8,
    pub f: u8,
}

/// Stateful BMC (biphase mark coding) sample generator: call
/// [`Self::next_sample`] once per output sample, continuously, from
/// whatever's producing real audio (a `cpal` stream callback in
/// main.rs). Advances its own H:M:S:F; read it back via
/// [`Self::timecode`] rather than tracking it separately.
pub struct LtcGenerator {
    frame_bits: [u8; 80],
    bit_index: usize,
    in_second_half: bool,
    polarity: f32,
    samples_per_bit: f64,
    samples_left_in_segment: f64,
    nominal_frame_count: u8,
    drop_frame: bool,
    metadata: Option<MetadataSource>,
    packet: Vec<u8>,
    packet_pos: usize,
    sample_rate: f64,
    /// Samples returned by next_sample so far.
    samples_emitted: u64,
    /// Where (in samples since the generator started, fractional) the
    /// frame being built starts.
    frame_start: f64,
    /// `(sample position, UTC microseconds when it plays)`.
    clock_anchor: Option<(f64, i64)>,
    h: u8,
    m: u8,
    s: u8,
    f: u8,
}

impl LtcGenerator {
    /// `fps` is the nominal frame rate (24.0, 25.0, 29.97, or 30.0);
    /// `(h, m, s, f)` is the starting timecode -- typically read from the
    /// wall clock at the moment generation starts (jam-sync), with `f`
    /// already passed through [`first_valid_frame`] if `drop_frame`.
    pub fn new(sample_rate: f64, fps: f64, drop_frame: bool, h: u8, m: u8, s: u8, f: u8) -> Self {
        let nominal_frame_count = fps.round() as u8;
        let samples_per_bit = sample_rate / (fps * 80.0);
        let mut generator = Self {
            frame_bits: [0; 80],
            bit_index: 0,
            in_second_half: false,
            polarity: 1.0,
            samples_per_bit,
            samples_left_in_segment: 0.0,
            nominal_frame_count,
            drop_frame,
            metadata: None,
            packet: Vec::new(),
            packet_pos: 0,
            sample_rate,
            samples_emitted: 0,
            frame_start: 0.0,
            clock_anchor: None,
            h,
            m,
            s,
            f,
        };
        generator.rebuild_frame();
        generator.samples_left_in_segment = generator.segment_duration();
        generator
    }

    /// Carries shoot metadata in the user bits from the next frame on
    /// (see this module's "Shoot metadata in the user bits" section).
    /// Without this, the user bits stay all-zero, as before.
    pub fn with_metadata(mut self, source: MetadataSource) -> Self {
        self.metadata = Some(source);
        self.packet_pos = 0;
        self.packet.clear();
        // Only frame *bits* change, never bit 0's value (frame units BCD),
        // so samples_left_in_segment computed in new() stays correct.
        self.rebuild_frame();
        self
    }

    /// Ties the generator's sample count to real time: sample number
    /// `sample` (as counted by [`Self::samples_emitted`]) plays at
    /// `utc_micros` (microseconds since the Unix epoch, UTC). Call it as
    /// often as convenient -- e.g. once per audio callback with the
    /// system clock plus the output latency the audio API reports -- and
    /// every packet started afterwards carries the exact UTC time of its
    /// first frame (a version 2 packet).
    pub fn set_clock_anchor(&mut self, sample: u64, utc_micros: i64) {
        self.clock_anchor = Some((sample as f64, utc_micros));
    }

    /// How many samples [`Self::next_sample`] has returned.
    pub fn samples_emitted(&self) -> u64 {
        self.samples_emitted
    }

    fn utc_at(&self, sample: f64) -> Option<i64> {
        self.clock_anchor.map(|(anchor_sample, anchor_utc)| {
            anchor_utc + ((sample - anchor_sample) / self.sample_rate * 1e6).round() as i64
        })
    }

    /// The next 4 user-bit bytes of the carousel, starting a fresh packet
    /// (re-reading `metadata`) whenever the previous one has been sent in
    /// full. `try_lock` rather than `lock`: this runs on the real-time
    /// audio thread, so if the UI happens to hold the lock it just
    /// resends the previous packet rather than blocking.
    fn next_user_bytes(&mut self) -> [u8; 4] {
        let Some(source) = &self.metadata else {
            return [0; 4];
        };
        if self.packet_pos >= self.packet.len() {
            let utc = self.utc_at(self.frame_start);
            if let Ok(payload) = source.try_lock() {
                self.packet = if payload.is_empty() {
                    Vec::new()
                } else {
                    encode_packet_fec(&payload, utc)
                };
            }
            self.packet_pos = 0;
        }
        if self.packet.is_empty() {
            return [0; 4];
        }
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&self.packet[self.packet_pos..self.packet_pos + 4]);
        self.packet_pos += 4;
        bytes
    }

    fn rebuild_frame(&mut self) {
        let user_bytes = self.next_user_bytes();
        self.frame_bits =
            build_frame_bits(self.h, self.m, self.s, self.f, self.drop_frame, user_bytes);
    }

    pub fn timecode(&self) -> Timecode {
        Timecode {
            h: self.h,
            m: self.m,
            s: self.s,
            f: self.f,
        }
    }

    /// A '1' bit is two half-length segments (an extra transition at the
    /// cell's midpoint); a '0' bit is one full-length segment.
    fn segment_duration(&self) -> f64 {
        if self.frame_bits[self.bit_index] == 1 {
            self.samples_per_bit / 2.0
        } else {
            self.samples_per_bit
        }
    }

    fn advance(&mut self) {
        let bit = self.frame_bits[self.bit_index];
        if bit == 1 && !self.in_second_half {
            self.in_second_half = true;
        } else {
            self.in_second_half = false;
            self.bit_index += 1;
            if self.bit_index >= 80 {
                self.bit_index = 0;
                self.f += 1;
                if self.f >= self.nominal_frame_count {
                    self.f = 0;
                    self.s += 1;
                    if self.s >= 60 {
                        self.s = 0;
                        self.m += 1;
                        if self.m >= 60 {
                            self.m = 0;
                            self.h = (self.h + 1) % 24;
                        }
                        self.f = first_valid_frame(self.f, self.m, self.drop_frame);
                    }
                }
                // The frame boundary fell `samples_left_in_segment` (<= 0)
                // samples before the end of the sample just returned.
                self.frame_start = self.samples_emitted as f64 + self.samples_left_in_segment;
                self.rebuild_frame();
            }
        }
        // += (not =) carries over any fractional remainder from the
        // previous segment, so a non-integer samples-per-bit rate (e.g.
        // 29.97fps at 48kHz) stays accurate on average instead of
        // drifting -- the same idea as Bresenham's line algorithm.
        self.samples_left_in_segment += self.segment_duration();
        self.polarity = -self.polarity;
    }

    /// Returns the next bipolar sample (roughly [-1.0, 1.0]); call this
    /// once per audio sample, continuously, while the generator is
    /// active.
    pub fn next_sample(&mut self) -> f32 {
        let sample = self.polarity * 0.8;
        self.samples_emitted += 1;
        self.samples_left_in_segment -= 1.0;
        if self.samples_left_in_segment <= 0.0 {
            self.advance();
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_valid_frame_only_nudges_01_at_non_tens_minutes() {
        assert_eq!(first_valid_frame(0, 1, true), 2);
        assert_eq!(first_valid_frame(1, 1, true), 2);
        assert_eq!(first_valid_frame(5, 1, true), 5); // already >= 2, untouched
        assert_eq!(first_valid_frame(0, 10, true), 0); // tens minute, no skip
        assert_eq!(first_valid_frame(0, 1, false), 0); // non-drop, no skip ever
    }

    #[test]
    fn build_frame_bits_sync_word_is_always_present() {
        let bits = build_frame_bits(12, 34, 56, 7, false, [0; 4]);
        assert_eq!(
            &bits[64..80],
            &[0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1]
        );
    }

    #[test]
    fn build_frame_bits_drop_frame_flag_bit_matches_the_argument() {
        assert_eq!(build_frame_bits(0, 0, 0, 0, false, [0; 4])[10], 0);
        assert_eq!(build_frame_bits(0, 0, 0, 0, true, [0; 4])[10], 1);
    }

    // ── independent decode validation ───────────────────────────────────
    //
    // A from-scratch biphase demodulator, reading transition timings out
    // of generated samples the way a real hardware LTC reader would --
    // not reusing LtcGenerator's own bit-stepping assumptions. This is
    // exactly the kind of test that caught the 2-bit-vs-3-bit tens-field
    // bug in the web version (see this module's doc comment): any test
    // using only a 0-3 tens digit would have looked completely fine.

    fn find_transitions(samples: &[f32]) -> Vec<usize> {
        let mut transitions = Vec::new();
        let mut prev_sign = samples[0] >= 0.0;
        for (i, &sample) in samples.iter().enumerate().skip(1) {
            let sign = sample >= 0.0;
            if sign != prev_sign {
                transitions.push(i);
                prev_sign = sign;
            }
        }
        transitions
    }

    fn gaps_to_bits(gaps: &[usize]) -> Vec<u8> {
        let mut sorted = gaps.to_vec();
        sorted.sort_unstable();
        let baseline = sorted[sorted.len() / 4] as f64;
        let threshold = baseline * 1.5;

        let mut bits = Vec::new();
        let mut i = 0;
        while i < gaps.len() {
            if gaps[i] as f64 > threshold {
                bits.push(0);
                i += 1;
            } else if i + 1 < gaps.len() && (gaps[i + 1] as f64) <= threshold {
                bits.push(1);
                i += 2;
            } else {
                i += 1;
            }
        }
        bits
    }

    const SYNC_WORD: [u8; 16] = [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 1];

    fn bcd(bits: &[u8]) -> u8 {
        bits.iter()
            .enumerate()
            .fold(0u8, |acc, (i, &b)| acc | (b << i))
    }

    fn decode_frames(bits: &[u8]) -> Vec<(u8, u8, u8, u8, u8)> {
        let mut out = Vec::new();
        let mut last_start: Option<usize> = None;
        let mut start = 0;
        while start + 80 <= bits.len() {
            if bits[start + 64..start + 80] == SYNC_WORD
                && last_start.is_none_or(|prev| start - prev >= 70)
            {
                let fb = &bits[start..start + 64];
                let f = bcd(&fb[0..4]) + bcd(&fb[8..10]) * 10;
                let drop_frame_flag = fb[10];
                let s = bcd(&fb[16..20]) + bcd(&fb[24..27]) * 10;
                let m = bcd(&fb[32..36]) + bcd(&fb[40..43]) * 10;
                let h = bcd(&fb[48..52]) + bcd(&fb[56..58]) * 10;
                out.push((h, m, s, f, drop_frame_flag));
                last_start = Some(start);
            }
            start += 1;
        }
        out
    }

    fn generate_samples(generator: &mut LtcGenerator, seconds: f64, sample_rate: f64) -> Vec<f32> {
        let total = (sample_rate * seconds) as usize;
        (0..total).map(|_| generator.next_sample()).collect()
    }

    fn decode(samples: &[f32]) -> Vec<(u8, u8, u8, u8, u8)> {
        let transitions = find_transitions(samples);
        let gaps: Vec<usize> = transitions.windows(2).map(|w| w[1] - w[0]).collect();
        let bits = gaps_to_bits(&gaps);
        decode_frames(&bits)
    }

    /// Asserts a decoded frame sequence is internally consistent: frame
    /// increments by 1 within a second, resets to 0 (or jumps to 2, at a
    /// drop-frame non-tens-minute boundary) when the second advances by
    /// exactly 1, and the drop-frame flag bit matches throughout.
    fn assert_sequential(frames: &[(u8, u8, u8, u8, u8)], expect_drop_frame: bool) {
        assert!(
            frames.len() >= 2,
            "expected at least 2 decoded frames, got {}",
            frames.len()
        );
        for w in frames.windows(2) {
            let (ph, pm, ps, pf, pdf) = w[0];
            let (ch, cm, cs, cf, cdf) = w[1];
            assert_eq!(pdf, u8::from(expect_drop_frame), "prev frame {:?}", w[0]);
            assert_eq!(cdf, u8::from(expect_drop_frame), "cur frame {:?}", w[1]);
            let prev_total = (ph as u32 * 60 + pm as u32) * 60 + ps as u32;
            let cur_total = (ch as u32 * 60 + cm as u32) * 60 + cs as u32;
            if cur_total == prev_total {
                assert_eq!(
                    cf,
                    pf + 1,
                    "frame should increment within the same second: {:?} -> {:?}",
                    w[0],
                    w[1]
                );
            } else if cur_total == prev_total + 1 || (prev_total == 86399 && cur_total == 0) {
                let minute_changed = (ch as u32 * 60 + cm as u32) != (ph as u32 * 60 + pm as u32);
                if minute_changed && expect_drop_frame && cm % 10 != 0 {
                    assert_eq!(
                        cf, 2,
                        "drop-frame should skip 0/1 at non-tens minute {cm}: {:?} -> {:?}",
                        w[0], w[1]
                    );
                } else {
                    assert_eq!(
                        cf, 0,
                        "frame should reset to 0 on a new second: {:?} -> {:?}",
                        w[0], w[1]
                    );
                }
            } else {
                panic!(
                    "seconds did not advance by exactly 1: {:?} -> {:?}",
                    w[0], w[1]
                );
            }
        }
    }

    #[test]
    fn round_trip_all_fps_options_crossing_a_tens_digit_5_boundary() {
        // Starting at :58 specifically exercises the tens digit that
        // exposed the original 2-bit-field bug.
        for fps in [24.0, 25.0, 29.97, 30.0] {
            let mut generator = LtcGenerator::new(48_000.0, fps, false, 10, 4, 58, 0);
            let samples = generate_samples(&mut generator, 3.0, 48_000.0);
            let frames = decode(&samples);
            assert_sequential(&frames, false);
        }
    }

    #[test]
    fn round_trip_drop_frame_skips_at_a_non_tens_minute_boundary() {
        let mut generator = LtcGenerator::new(48_000.0, 29.97, true, 10, 4, 58, 0);
        let samples = generate_samples(&mut generator, 4.0, 48_000.0);
        let frames = decode(&samples);
        assert_sequential(&frames, true);
        // Confirm the skip actually happened somewhere in this run.
        assert!(
            frames
                .iter()
                .any(|&(h, m, s, f, _)| (h, m, s, f) == (10, 5, 0, 2)),
            "expected to see 10:05:00;02 (the post-skip frame) somewhere in {frames:?}"
        );
    }

    #[test]
    fn round_trip_drop_frame_does_not_skip_at_a_tens_minute_boundary() {
        let mut generator = LtcGenerator::new(48_000.0, 29.97, true, 10, 9, 58, 0);
        let samples = generate_samples(&mut generator, 4.0, 48_000.0);
        let frames = decode(&samples);
        assert_sequential(&frames, true);
        assert!(
            frames
                .iter()
                .any(|&(h, m, s, f, _)| (h, m, s, f) == (10, 10, 0, 0)),
            "expected to see 10:10:00;00 (unskipped) somewhere in {frames:?}"
        );
    }

    #[test]
    fn crc32_matches_the_standard_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn encode_packet_layout_and_padding() {
        let packet = encode_packet(b"abc");
        assert_eq!(&packet[..5], &[b'F', b'L', 1, 3, 0]);
        assert_eq!(&packet[5..8], b"abc");
        let crc = crc32(&packet[2..8]).to_le_bytes();
        assert_eq!(&packet[8..12], &crc);
        assert_eq!(packet.len() % 4, 0);
    }

    #[test]
    fn user_bits_do_not_disturb_the_timecode_fields() {
        let bits = build_frame_bits(12, 34, 56, 7, true, [0xFF; 4]);
        let plain = build_frame_bits(12, 34, 56, 7, true, [0; 4]);
        for (i, (a, b)) in bits.iter().zip(plain.iter()).enumerate() {
            let is_user_bit = i < 64 && (i % 8) >= 4;
            if is_user_bit {
                assert_eq!(*a, 1, "user bit {i}");
            } else {
                assert_eq!(a, b, "non-user bit {i} changed");
            }
        }
    }

    #[test]
    fn round_trip_metadata_through_user_bits_at_every_fps() {
        let json = br#"{"client":"Acme Co","project":"P1","location":"North Ridge","id":3,"name":"overview","timestamp_utc":"2026-11-26T00:10:00Z"}"#;
        for (fps, drop_frame) in [(24.0, false), (25.0, false), (29.97, true), (30.0, false)] {
            let source: MetadataSource = Arc::new(Mutex::new(json.to_vec()));
            let mut generator =
                LtcGenerator::new(48_000.0, fps, drop_frame, 10, 4, 58, 2).with_metadata(source);
            let samples = generate_samples(&mut generator, 4.0, 48_000.0);
            let frames = decode(&samples);
            assert_sequential(&frames, drop_frame);

            let payloads = crate::decode::decode_payloads(&samples);
            assert!(!payloads.is_empty(), "no packet decoded at {fps} fps");
            assert!(
                payloads.iter().all(|p| p == json),
                "at {fps} fps: {payloads:?}"
            );
        }
    }

    #[test]
    fn metadata_changes_take_effect_at_the_next_packet() {
        let source: MetadataSource = Arc::new(Mutex::new(br#"{"id":1}"#.to_vec()));
        let mut generator =
            LtcGenerator::new(48_000.0, 25.0, false, 1, 2, 3, 0).with_metadata(Arc::clone(&source));
        let mut samples = generate_samples(&mut generator, 1.0, 48_000.0);
        *source.lock().unwrap() = br#"{"id":2}"#.to_vec();
        samples.extend(generate_samples(&mut generator, 1.0, 48_000.0));

        let payloads = crate::decode::decode_payloads(&samples);
        assert!(payloads.contains(&br#"{"id":1}"#.to_vec()));
        assert!(payloads.contains(&br#"{"id":2}"#.to_vec()));
    }

    #[test]
    fn round_trip_hour_and_midnight_rollover() {
        let mut generator = LtcGenerator::new(48_000.0, 25.0, false, 23, 59, 59, 0);
        let samples = generate_samples(&mut generator, 2.0, 48_000.0);
        let frames = decode(&samples);
        assert!(
            frames.iter().any(|&(h, m, s, _, _)| (h, m, s) == (0, 0, 0)),
            "expected to see 00:00:00 after midnight rollover in {frames:?}"
        );
    }
}
