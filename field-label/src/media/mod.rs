//! Reading labels out of video and audio files (`media` feature), by
//! running `ffmpeg`/`ffprobe`, which must be on PATH at run time.
//!
//! - [`video`]: sample frames from the start of a clip (to look for a QR
//!   marker) and read a clip's embedded creation time.
//! - [`audio`]: read every audio channel of a file and find the label
//!   repeated in its timecode's user bits.
//! - [`find_label`]: both, in the order a shoot's files need them.

pub mod audio;
pub mod video;

use std::path::Path;
use std::time::Duration;

use crate::LabelPayload;

/// Where a media file's label came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FoundLabel {
    /// A QR code in a video frame, this far into the clip. The clip is a
    /// marker for the shoot.
    Qr(Duration, LabelPayload),
    /// The timecode in the file's audio: the recording carries its own
    /// shoot's label.
    Timecode(LabelPayload),
}

impl FoundLabel {
    pub fn label(&self) -> &LabelPayload {
        match self {
            Self::Qr(_, label) | Self::Timecode(label) => label,
        }
    }
}

/// The label of a video or audio file: for a video, a QR code in its
/// frames first (as photo-splitter always did), then its audio
/// timecode; for an audio file, its timecode. `None` for anything else,
/// or if there's no label.
pub fn find_label(path: &Path, config: video::ScanConfig) -> Option<FoundLabel> {
    if video::is_video(path) {
        if let Some((offset, label)) = video::find_qr_label(path, config) {
            return Some(FoundLabel::Qr(offset, label));
        }
    } else if !audio::is_audio(path) {
        return None;
    }
    audio::decode_timecode_label(path, config.window).map(FoundLabel::Timecode)
}

/// How far into a file to look, for callers that only want the timecode.
pub fn default_window() -> Duration {
    video::ScanConfig::default().window
}
