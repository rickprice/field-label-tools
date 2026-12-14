//! The shared field-label format, used by `label-qr-gui` (which shows it
//! as a QR code and plays it as timecode), `photo-splitter` (which reads
//! it back to file photos and recordings), and any other program that
//! wants to produce or read the same labels.
//!
//! - [`LabelPayload`]: the JSON carried in the QR code, and its
//!   built-in-fields-only subset carried in the timecode
//!   ([`LabelPayload::timecode_json`]).
//! - [`ltc`]: an SMPTE LTC sample generator whose user bits repeat a
//!   framed copy of that subset ([`ltc::encode_packet`]).
//! - [`decode`]: reads timecode frames and those packets back out of
//!   recorded audio samples.
//! - [`locate`]: where a given timecode falls in a recording, for
//!   lining up several cameras/recorders.
//! - [`qr`]: the label's QR code as SVG (default `qr` feature), and
//!   finding label QR codes in a photo or video frame (`qr-decode`).
//! - [`media`] (`media` feature): labels from video and audio files, via
//!   ffmpeg -- QR codes in video frames and timecode labels in audio.
//! - [`raw`] (`raw` feature): camera RAW photos as grayscale images to find
//!   a label QR code in, via the system's LibRaw.
//! - [`pdf`] (`pdf` feature): label QR codes in PDF documents, searched
//!   from the last page toward the first, with a pure-Rust renderer.
//! - [`link`]: a link to label-qr-gui's web page with the built-in
//!   fields filled in, for apps that want to hand off to it.
//!
//! Apart from the optional `media` module, nothing here touches audio
//! hardware, files or external programs: callers bring their own samples
//! in and take samples out.

pub mod decode;
pub mod link;
pub mod locate;
pub mod ltc;
#[cfg(feature = "media")]
pub mod media;
mod payload;
#[cfg(feature = "pdf")]
pub mod pdf;
#[cfg(feature = "print")]
pub mod print;
#[cfg(any(feature = "qr", feature = "qr-decode"))]
pub mod qr;
#[cfg(feature = "raw")]
pub mod raw;
mod rs;

pub use payload::LabelPayload;
