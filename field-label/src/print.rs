//! A label laid out for printing on paper (`print` feature).
//!
//! [`Layout`] places the QR code and its caption on a page of any size,
//! in PDF points (1/72 inch, origin at the top left), so every printing
//! path puts them in the same place: [`label_pdf`] writes the page as a
//! one-page PDF (for print systems that take a document, such as the
//! Linux print portal or macOS), and a program that draws straight onto
//! a printer (Windows GDI) can scale the same numbers to device pixels.
//!
//! The layout matches the page label-qr-gui opens in a browser: the QR
//! code centred near the top, 80% of the page width but at most 5
//! inches across, with the caption centred below it.

use qrcode::types::QrError;

/// Points per inch.
pub const POINTS_PER_INCH: f32 = 72.0;

const TOP_MARGIN: f32 = 0.5 * POINTS_PER_INCH;
const SIDE_MARGIN: f32 = 0.5 * POINTS_PER_INCH;
const MAX_QR_SIDE: f32 = 5.0 * POINTS_PER_INCH;
const CAPTION_GAP: f32 = 12.0;
const CAPTION_SIZE: f32 = 14.0;
const MIN_CAPTION_SIZE: f32 = 6.0;

/// Light modules around the code, the margin QR readers expect.
pub const QUIET_ZONE: usize = 4;

/// A label's QR code as a square grid of modules, encoded exactly the way
/// [`crate::qr::text_svg`] and the on-screen code are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Modules {
    /// Modules per side, without the quiet zone.
    pub width: usize,
    /// Row by row from the top: `true` is a dark module.
    pub dark: Vec<bool>,
}

impl Modules {
    pub fn new(text: &str) -> Result<Self, QrError> {
        let code = qrcode::QrCode::with_error_correction_level(text, qrcode::EcLevel::H)?;
        Ok(Self {
            width: code.width(),
            dark: code
                .to_colors()
                .into_iter()
                .map(|c| c == qrcode::Color::Dark)
                .collect(),
        })
    }

    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.width + x]
    }
}

/// Where everything goes on one page, in points from the top left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Left edge of the QR code's first module (inside the quiet zone).
    pub qr_x: f32,
    /// Top edge of the QR code's first module.
    pub qr_y: f32,
    /// Side of one module.
    pub module: f32,
    /// Top of the caption's line.
    pub caption_top: f32,
    /// Caption font size (Helvetica or the system's sans serif), shrunk
    /// from 14 pt when needed so the caption fits on one line.
    pub caption_size: f32,
}

impl Layout {
    pub fn new(modules: &Modules, caption: &str, page_width: f32, page_height: f32) -> Self {
        let available_height = page_height - TOP_MARGIN - CAPTION_GAP - 2.0 * CAPTION_SIZE;
        let side = (page_width * 0.8)
            .min(MAX_QR_SIDE)
            .min(available_height)
            .max(0.0);
        let module = side / (modules.width + 2 * QUIET_ZONE) as f32;
        let left = (page_width - side) / 2.0;
        let quiet = QUIET_ZONE as f32 * module;

        let line_width = page_width - 2.0 * SIDE_MARGIN;
        let em_width = helvetica_width(caption);
        let caption_size = if em_width * CAPTION_SIZE > line_width && em_width > 0.0 {
            (line_width / em_width).max(MIN_CAPTION_SIZE)
        } else {
            CAPTION_SIZE
        };

        Self {
            qr_x: left + quiet,
            qr_y: TOP_MARGIN + quiet,
            module,
            caption_top: TOP_MARGIN + side + CAPTION_GAP,
            caption_size,
        }
    }
}

/// A one-page PDF of the label's QR code for `text`, with `caption` below
/// it, on a page `page_width` x `page_height` points (Letter is 612 x
/// 792, A4 595 x 842). The QR is vector squares, so it prints sharp at
/// any resolution. The caption uses the standard Helvetica font, which
/// every PDF reader has, so nothing is embedded: characters outside
/// Latin-1 print as `?`.
pub fn label_pdf(
    text: &str,
    caption: &str,
    page_width: f32,
    page_height: f32,
) -> Result<Vec<u8>, QrError> {
    use pdf_writer::{Content, Finish, Name, Pdf, Rect, Ref, Str};

    let modules = Modules::new(text)?;
    let layout = Layout::new(&modules, caption, page_width, page_height);

    let mut content = Content::new();
    content.set_fill_gray(0.0);
    for y in 0..modules.width {
        for x in 0..modules.width {
            if modules.is_dark(x, y) {
                let top = layout.qr_y + y as f32 * layout.module;
                content.rect(
                    layout.qr_x + x as f32 * layout.module,
                    page_height - top - layout.module,
                    layout.module,
                    layout.module,
                );
            }
        }
    }
    content.fill_nonzero();

    let encoded = win_ansi(caption);
    if !encoded.is_empty() {
        let width = helvetica_width(caption) * layout.caption_size;
        let baseline = layout.caption_top + layout.caption_size;
        content.begin_text();
        content.set_font(Name(b"F1"), layout.caption_size);
        content.next_line((page_width - width) / 2.0, page_height - baseline);
        content.show(Str(&encoded));
        content.end_text();
    }

    let catalog_id = Ref::new(1);
    let tree_id = Ref::new(2);
    let page_id = Ref::new(3);
    let content_id = Ref::new(4);
    let font_id = Ref::new(5);

    let mut pdf = Pdf::new();
    pdf.catalog(catalog_id).pages(tree_id);
    pdf.pages(tree_id).kids([page_id]).count(1);
    let mut page = pdf.page(page_id);
    page.media_box(Rect::new(0.0, 0.0, page_width, page_height))
        .parent(tree_id)
        .contents(content_id);
    page.resources().fonts().pair(Name(b"F1"), font_id);
    page.finish();
    pdf.type1_font(font_id)
        .base_font(Name(b"Helvetica"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));
    pdf.stream(content_id, &content.finish());
    Ok(pdf.finish())
}

/// `text` in WinAnsiEncoding, which matches Latin-1 for every character
/// this keeps; anything else becomes `?`.
fn win_ansi(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| match c as u32 {
            0x20..=0x7e | 0xa0..=0xff => c as u8,
            _ => b'?',
        })
        .collect()
}

/// Width of `text` in Helvetica at a font size of 1, from the font's
/// standard metrics (characters past ASCII are counted as a digit's
/// width, close enough to centre the line).
fn helvetica_width(text: &str) -> f32 {
    // Advance widths of ASCII 0x20..=0x7e, in 1/1000 em (Adobe's
    // Helvetica AFM, as WinAnsiEncoding maps them).
    const WIDTHS: [u16; 95] = [
        278, 278, 355, 556, 556, 889, 667, 191, 333, 333, 389, 584, 278, 333, 278,
        278, // ' '../
        556, 556, 556, 556, 556, 556, 556, 556, 556, 556, // 0..9
        278, 278, 584, 584, 584, 556, 1015, // :..@
        667, 667, 722, 722, 667, 611, 778, 722, 278, 500, 667, 556, 833, // A..M
        722, 778, 667, 778, 722, 667, 611, 722, 667, 944, 667, 667, 611, // N..Z
        278, 278, 278, 469, 556, 333, // [..`
        556, 556, 500, 556, 556, 278, 556, 556, 222, 222, 500, 222, 833, // a..m
        556, 556, 556, 556, 333, 500, 278, 556, 500, 722, 500, 500, 500, // n..z
        334, 260, 334, 584, // {..~
    ];
    text.chars()
        .map(|c| match c as u32 {
            n @ 0x20..=0x7e => WIDTHS[(n - 0x20) as usize],
            _ => 556,
        })
        .map(|w| w as f32 / 1000.0)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LETTER: (f32, f32) = (612.0, 792.0);

    #[test]
    fn modules_match_the_svg_encoding() {
        let modules = Modules::new("hello").unwrap();
        let code =
            qrcode::QrCode::with_error_correction_level("hello", qrcode::EcLevel::H).unwrap();
        assert_eq!(modules.width, code.width());
        assert_eq!(modules.dark.len(), code.width() * code.width());
        assert_eq!(modules.is_dark(0, 0), code[(0, 0)] == qrcode::Color::Dark);
    }

    #[test]
    fn layout_is_centred_and_at_most_five_inches() {
        let modules = Modules::new("hello").unwrap();
        let layout = Layout::new(&modules, "caption", LETTER.0, LETTER.1);
        let side = layout.module * (modules.width + 2 * QUIET_ZONE) as f32;
        assert!((side - 360.0).abs() < 0.01);
        let left = layout.qr_x - QUIET_ZONE as f32 * layout.module;
        assert!((left + side / 2.0 - LETTER.0 / 2.0).abs() < 0.01);
        assert!(layout.caption_top > layout.qr_y + modules.width as f32 * layout.module);
        assert_eq!(layout.caption_size, 14.0);
    }

    #[test]
    fn a_long_caption_shrinks_to_fit() {
        let modules = Modules::new("hello").unwrap();
        let caption = "W".repeat(200);
        let layout = Layout::new(&modules, &caption, LETTER.0, LETTER.1);
        assert!(layout.caption_size < 14.0);
    }

    #[test]
    fn label_pdf_is_a_one_page_pdf_with_the_caption() {
        let pdf = label_pdf("hello", "Acme Co-P1", LETTER.0, LETTER.1).unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Helvetica"));
        assert!(text.contains("(Acme Co-P1)"));
    }

    #[test]
    fn non_latin1_caption_characters_become_question_marks() {
        assert_eq!(win_ansi("café ✓"), b"caf\xe9 ?".to_vec());
    }

    #[cfg(feature = "pdf")]
    #[test]
    fn label_pdf_decodes_back_to_the_label() {
        let label = crate::LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 3,
            name: "overview".into(),
            timestamp_utc: "2026-11-26T00:10:00Z".into(),
            extra: Default::default(),
        };
        let pdf = label_pdf(&label.to_json(), "Acme Co-P1", LETTER.0, LETTER.1).unwrap();
        let (_, found) = crate::pdf::find_label_in_bytes(pdf).unwrap().unwrap();
        assert_eq!(found, label);
    }
}
