//! Label QR codes, both ways.
//!
//! Encoding (`qr` feature): a label's QR code as a standalone SVG image,
//! with the same encoding (error-correction level H) label-qr-gui and
//! web/index.html draw on screen. Being SVG, it stays sharp at any size
//! on screen or paper, and a server can drop it straight into an HTML
//! page with no JavaScript.
//!
//! Decoding (`qr-decode` feature): finding label QR codes in a grayscale
//! image -- a photo, or a frame pulled from a video -- exactly the way
//! photo-splitter does. Getting the image (RAW decoding, sampling video
//! frames with ffmpeg) is left to the caller.

#[cfg(feature = "qr")]
use qrcode::render::svg;
#[cfg(feature = "qr")]
use qrcode::{EcLevel, QrCode};

use crate::LabelPayload;

/// The text of every QR code found in `gray`, in detection order.
///
/// Applies a light blur first: fine-grained sensor noise (especially in
/// dark, high-ISO frames) creates huge numbers of spurious
/// finder-pattern-like candidates for the detector to check one by one,
/// while a real QR's large, high-contrast pattern survives a mild blur
/// fine. On a real near-black ISO 12800 photo this took detection from
/// 90+ seconds to ~150ms with no change in what was found.
#[cfg(feature = "qr-decode")]
pub fn decode_texts(gray: &image::GrayImage) -> Vec<String> {
    let blurred = image::imageops::blur(gray, 1.0);
    let mut prepared = rqrr::PreparedImage::prepare(blurred);
    prepared
        .detect_grids()
        .into_iter()
        .filter_map(|grid| grid.decode().ok().map(|(_, content)| content))
        .collect()
}

/// The first QR code in `gray` that holds a label payload.
#[cfg(feature = "qr-decode")]
pub fn decode_label(gray: &image::GrayImage) -> Option<LabelPayload> {
    decode_texts(gray)
        .into_iter()
        .find_map(|text| LabelPayload::from_json(&text).ok())
}

/// [`decode_label`] without the anti-noise blur, for clean, sharp images
/// such as a rendered PDF page. On those the blur hurts: it smears small
/// modules enough that the detector misses codes it reads unblurred.
#[cfg(feature = "qr-decode")]
pub fn decode_label_unblurred(gray: &image::GrayImage) -> Option<LabelPayload> {
    let mut prepared = rqrr::PreparedImage::prepare(gray.clone());
    prepared
        .detect_grids()
        .into_iter()
        .filter_map(|grid| grid.decode().ok().map(|(_, content)| content))
        .find_map(|text| LabelPayload::from_json(&text).ok())
}

/// The full payload (built-ins and extra fields) as an SVG QR code at
/// least `min_size` pixels square.
#[cfg(feature = "qr")]
pub fn label_svg(label: &LabelPayload, min_size: u32) -> Result<String, qrcode::types::QrError> {
    text_svg(&label.to_json(), min_size)
}

/// Any text as an SVG QR code, encoded exactly the way labels are.
#[cfg(feature = "qr")]
pub fn text_svg(text: &str, min_size: u32) -> Result<String, qrcode::types::QrError> {
    let code = QrCode::with_error_correction_level(text, EcLevel::H)?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(min_size, min_size)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "qr")]
    fn label() -> LabelPayload {
        LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 3,
            name: "overview".into(),
            timestamp_utc: "2026-11-26T00:10:00Z".into(),
            extra: Default::default(),
        }
    }

    #[cfg(feature = "qr")]
    #[test]
    fn renders_an_svg_document() {
        let svg = label_svg(&label(), 300).unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    /// Encode with qrcode, rasterise, then decode -- the whole round trip
    /// a photographed screen goes through, minus the camera.
    #[cfg(all(feature = "qr", feature = "qr-decode"))]
    #[test]
    fn decodes_a_rendered_label() {
        let code = QrCode::with_error_correction_level(label().to_json(), EcLevel::H).unwrap();
        let gray = code
            .render::<image::Luma<u8>>()
            .min_dimensions(400, 400)
            .build();
        assert_eq!(decode_label(&gray), Some(label()));
    }

    #[cfg(feature = "qr-decode")]
    #[test]
    fn a_blank_image_has_no_label() {
        let gray = image::GrayImage::from_pixel(200, 200, image::Luma([255]));
        assert_eq!(decode_label(&gray), None);
    }
}
