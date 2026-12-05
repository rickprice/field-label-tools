//! Label QR codes in PDF documents (`pdf` feature).
//!
//! Pages are rendered to grayscale with [hayro], a pure-Rust PDF
//! rasterizer, so this needs no system libraries or external programs.
//! Both kinds of PDF work: one whose label QR is vector art (a label
//! printed to PDF from a browser) and a scan, where the QR is part of a
//! page image.
//!
//! A label usually goes at the end of a document (a cover sheet printed
//! last, or a label page added after the scan), so pages are searched
//! from the last one toward the first, stopping at the first page that
//! holds a label.
//!
//! hayro does not read encrypted (password-protected) PDFs; those come
//! back as [`PdfError::Encrypted`].

use std::fmt;
use std::path::Path;

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::{LoadPdfError, Pdf};
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

use crate::LabelPayload;

/// Resolution pages are rendered at to look for a code. Checked over 40
/// labels, short and long (up to about 70 modules), 2 and 3 inches
/// across: every one read at 300 dpi, while at 150 dpi half of the
/// 2-inch ones were missed. A Letter page is 2550 x 3300 at 300 dpi.
pub const DPI: u32 = 300;

/// How many pages, counted from the end, are looked at. A label is on a
/// form's last pages; a hundred-page scan isn't worth rendering whole.
pub const MAX_PAGES: u32 = 20;

/// Longest side, in pixels, a page is rendered at, whatever the DPI. A
/// poster-sized page is scaled down to this rather than rendered at full
/// resolution (the renderer's own limit is 65535).
pub const MAX_RENDER_SIDE: f32 = 6000.0;

/// Why a PDF could not be searched.
#[derive(Debug)]
pub enum PdfError {
    /// The file could not be read.
    Io(std::io::Error),
    /// The PDF is encrypted (password-protected).
    Encrypted,
    /// Not a PDF, or one too damaged to parse.
    Invalid,
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PdfError::Io(err) => write!(f, "could not read the PDF: {err}"),
            PdfError::Encrypted => write!(f, "the PDF is encrypted"),
            PdfError::Invalid => write!(f, "not a readable PDF"),
        }
    }
}

impl std::error::Error for PdfError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            PdfError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<LoadPdfError> for PdfError {
    fn from(err: LoadPdfError) -> Self {
        match err {
            LoadPdfError::Decryption(_) => PdfError::Encrypted,
            LoadPdfError::Invalid => PdfError::Invalid,
        }
    }
}

/// Whether `path` is named like a PDF.
pub fn is_pdf(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
}

/// The first label QR code in the PDF at `path`, looking at its last
/// [`MAX_PAGES`] pages from the end, with the page (counted from 1) it
/// was on. `None` also when the file isn't a PDF that can be read; see
/// [`try_find_label`] to tell the two apart.
pub fn find_label(path: &Path) -> Option<(u32, LabelPayload)> {
    try_find_label(path).ok().flatten()
}

/// [`find_label`], with the reason when the file can't be searched.
pub fn try_find_label(path: &Path) -> Result<Option<(u32, LabelPayload)>, PdfError> {
    find_label_in_bytes(std::fs::read(path).map_err(PdfError::Io)?)
}

/// [`try_find_label`] for a PDF already in memory, such as an upload.
pub fn find_label_in_bytes(data: Vec<u8>) -> Result<Option<(u32, LabelPayload)>, PdfError> {
    find_in_last_pages(data, MAX_PAGES)
}

fn find_in_last_pages(
    data: Vec<u8>,
    max_pages: u32,
) -> Result<Option<(u32, LabelPayload)>, PdfError> {
    Ok(pages_last_first(data, DPI)?
        .take(max_pages as usize)
        .find_map(|(page, gray)| decode_page(&gray).map(|label| (page, label))))
}

/// A rendered page is sharp, so it is read without the anti-noise blur
/// first (which misses small codes on clean renders); a scanned page
/// that only reads blurred still gets a second try.
fn decode_page(gray: &image::GrayImage) -> Option<LabelPayload> {
    crate::qr::decode_label_unblurred(gray).or_else(|| crate::qr::decode_label(gray))
}

/// How many pages the PDF at `path` has. `None` when it isn't a PDF that
/// can be read.
pub fn page_count(path: &Path) -> Option<u32> {
    let pdf = Pdf::new(std::fs::read(path).ok()?).ok()?;
    Some(pdf.pages().len() as u32)
}

/// Page `page` (counted from 1) of the PDF at `path`, rendered in gray at
/// `dpi` (scaled down if needed so neither side exceeds
/// [`MAX_RENDER_SIDE`]).
pub fn render_page(path: &Path, page: u32, dpi: u32) -> Option<image::GrayImage> {
    let pdf = Pdf::new(std::fs::read(path).ok()?).ok()?;
    let index = (page as usize).checked_sub(1)?;
    Some(render_gray(pdf.pages().get(index)?, dpi))
}

/// Every page of a PDF as a grayscale image, last page first, as
/// `(page counted from 1, image)`. Rendered lazily: a caller that stops
/// early (as [`find_label`] does) never pays for the pages before it.
pub fn pages_last_first(data: Vec<u8>, dpi: u32) -> Result<PagesLastFirst, PdfError> {
    let pdf = Pdf::new(data)?;
    let next = pdf.pages().len();
    Ok(PagesLastFirst { pdf, dpi, next })
}

/// Iterator returned by [`pages_last_first`].
pub struct PagesLastFirst {
    pdf: Pdf,
    dpi: u32,
    /// The page (counted from 1) to render next; 0 when done.
    next: usize,
}

impl Iterator for PagesLastFirst {
    type Item = (u32, image::GrayImage);

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == 0 {
            return None;
        }
        let page = self.next;
        self.next -= 1;
        Some((
            page as u32,
            render_gray(&self.pdf.pages()[page - 1], self.dpi),
        ))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.next, Some(self.next))
    }
}

/// One page as a grayscale image on a white background, at `dpi` (PDF
/// units are 1/72 inch), scaled down if needed so neither side exceeds
/// [`MAX_RENDER_SIDE`].
fn render_gray(page: &hayro::hayro_syntax::page::Page<'_>, dpi: u32) -> image::GrayImage {
    let (width, height) = page.render_dimensions();
    let mut scale = dpi as f32 / 72.0;
    let longest = width.max(height) * scale;
    if longest > MAX_RENDER_SIDE {
        scale *= MAX_RENDER_SIDE / longest;
    }
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings {
            // No anti-aliasing: hard module edges read more reliably than
            // gray ones.
            aliasing_threshold: Some(128),
            ..Default::default()
        },
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    // The background is opaque white, so every pixel is opaque and the
    // premultiplied colour is the plain colour.
    let luma = pixmap
        .data_as_u8_slice()
        .chunks_exact(4)
        .map(|p| ((299 * p[0] as u32 + 587 * p[1] as u32 + 114 * p[2] as u32) / 1000) as u8)
        .collect();
    image::GrayImage::from_raw(pixmap.width() as u32, pixmap.height() as u32, luma)
        .expect("pixmap is width * height RGBA pixels")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pdf_writer::{Content, Filter, Finish, Name, Pdf as PdfWriter, Rect, Ref};
    use qrcode::{EcLevel, QrCode};

    /// What to put on one page of a test PDF.
    pub enum TestPage<'a> {
        Blank,
        /// The QR code of this text drawn as vector squares, 3 inches
        /// across.
        VectorQr(&'a str),
        /// The same, 2 inches across (quiet zone included), near the
        /// bottom right the way a printed form carries it.
        SmallVectorQr(&'a str),
        /// The QR code of this text as a JPEG image, like a scan.
        ScannedQr(&'a str),
    }

    /// A Letter-size PDF with the given pages, made the way a browser's
    /// "Save as PDF" (vector) or a scanner (JPEG per page) would make one.
    pub fn make_pdf(pages: &[TestPage<'_>]) -> Vec<u8> {
        let mut pdf = PdfWriter::new();
        let catalog_id = Ref::new(1);
        let tree_id = Ref::new(2);
        let mut next = 3;
        let mut alloc = || {
            let r = Ref::new(next);
            next += 1;
            r
        };
        let page_ids: Vec<Ref> = pages.iter().map(|_| alloc()).collect();
        pdf.catalog(catalog_id).pages(tree_id);
        pdf.pages(tree_id)
            .kids(page_ids.iter().copied())
            .count(pages.len() as i32);

        for (page, &page_id) in pages.iter().zip(&page_ids) {
            let content_id = alloc();
            let mut content = Content::new();
            let mut image = None;
            match page {
                TestPage::Blank => {}
                TestPage::VectorQr(text) | TestPage::SmallVectorQr(text) => {
                    let code = QrCode::with_error_correction_level(*text, EcLevel::H).unwrap();
                    let n = code.width();
                    let (size, x, y) = match page {
                        TestPage::SmallVectorQr(_) => (144.0, 420.0, 48.0),
                        _ => (216.0, 100.0, 400.0),
                    };
                    let module = size / (n as f32 + 8.0);
                    let (x0, y0) = (x + 4.0 * module, y + 4.0 * module);
                    content.set_fill_gray(0.0);
                    for y in 0..n {
                        for x in 0..n {
                            if code[(x, y)] == qrcode::Color::Dark {
                                content.rect(
                                    x0 + x as f32 * module,
                                    y0 + (n - 1 - y) as f32 * module,
                                    module,
                                    module,
                                );
                            }
                        }
                    }
                    content.fill_nonzero();
                }
                TestPage::ScannedQr(text) => {
                    let code = QrCode::with_error_correction_level(*text, EcLevel::H).unwrap();
                    let gray = code
                        .render::<image::Luma<u8>>()
                        .min_dimensions(600, 600)
                        .build();
                    let mut jpeg = Vec::new();
                    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
                        .encode_image(&gray)
                        .unwrap();
                    let image_id = alloc();
                    let mut xobject = pdf.image_xobject(image_id, &jpeg);
                    xobject.filter(Filter::DctDecode);
                    xobject.width(gray.width() as i32);
                    xobject.height(gray.height() as i32);
                    xobject.color_space().device_gray();
                    xobject.bits_per_component(8);
                    xobject.finish();
                    content.save_state();
                    content.transform([288.0, 0.0, 0.0, 288.0, 162.0, 300.0]);
                    content.x_object(Name(b"Im1"));
                    content.restore_state();
                    image = Some(image_id);
                }
            }
            let mut writer = pdf.page(page_id);
            writer
                .media_box(Rect::new(0.0, 0.0, 612.0, 792.0))
                .parent(tree_id)
                .contents(content_id);
            if let Some(image_id) = image {
                writer.resources().x_objects().pair(Name(b"Im1"), image_id);
            }
            writer.finish();
            pdf.stream(content_id, &content.finish());
        }
        pdf.finish()
    }

    fn label(name: &str) -> LabelPayload {
        LabelPayload {
            client: "Acme Co".into(),
            project: "P1".into(),
            location: "North Ridge".into(),
            id: 3,
            name: name.into(),
            timestamp_utc: "2026-11-26T00:10:00Z".into(),
            extra: [("Notes".to_string(), "signed release".to_string())].into(),
        }
    }

    fn find(pdf: Vec<u8>) -> Option<(u32, LabelPayload)> {
        find_label_in_bytes(pdf).unwrap()
    }

    #[test]
    fn finds_a_vector_label_on_a_single_page() {
        let json = label("cover").to_json();
        let pdf = make_pdf(&[TestPage::VectorQr(&json)]);
        assert_eq!(find(pdf), Some((1, label("cover"))));
    }

    #[test]
    fn finds_a_scanned_label() {
        let json = label("scan").to_json();
        let pdf = make_pdf(&[TestPage::Blank, TestPage::ScannedQr(&json)]);
        assert_eq!(find(pdf), Some((2, label("scan"))));
    }

    /// A 2-inch code holding a long label (about 70 modules) still reads
    /// at the default resolution.
    #[test]
    fn finds_a_small_code_with_a_long_payload() {
        let mut long = label("long");
        long.extra.insert(
            "People".into(),
            "Jane Doe, John Roe, Ann Example, Bob Sample, Carol Placeholder".into(),
        );
        long.extra.insert(
            "Address".into(),
            "123 Example Street, Springfield, ON A1A 1A1".into(),
        );
        let json = long.to_json();
        let code = QrCode::with_error_correction_level(&json, EcLevel::H).unwrap();
        assert!(
            code.width() >= 65,
            "payload should need ~70 modules, got {}",
            code.width()
        );
        let pdf = make_pdf(&[TestPage::SmallVectorQr(&json)]);
        assert_eq!(find(pdf), Some((1, long)));
    }

    #[test]
    fn prefers_the_last_page_with_a_label() {
        let first = label("first").to_json();
        let last = label("last").to_json();
        let pdf = make_pdf(&[
            TestPage::VectorQr(&first),
            TestPage::Blank,
            TestPage::VectorQr(&last),
            TestPage::Blank,
        ]);
        let (page, found) = find(pdf).unwrap();
        assert_eq!(page, 3);
        assert_eq!(found.name, "last");
    }

    #[test]
    fn falls_back_to_earlier_pages() {
        let json = label("front").to_json();
        let pdf = make_pdf(&[TestPage::VectorQr(&json), TestPage::Blank, TestPage::Blank]);
        assert_eq!(find(pdf).unwrap().0, 1);
    }

    #[test]
    fn looks_only_at_the_last_max_pages() {
        // MAX_PAGES itself is 20; rendering 21 pages in a debug build is
        // slow, so the limit is checked at 2.
        let json = label("front").to_json();
        let pdf = make_pdf(&[TestPage::VectorQr(&json), TestPage::Blank, TestPage::Blank]);
        assert_eq!(find_in_last_pages(pdf.clone(), 2).unwrap(), None);
        assert_eq!(find_in_last_pages(pdf, 3).unwrap().unwrap().0, 1);
    }

    #[test]
    fn ignores_a_qr_code_that_is_not_a_label() {
        let pdf = make_pdf(&[TestPage::VectorQr("https://example.com/")]);
        assert_eq!(find(pdf), None);
    }

    #[test]
    fn path_functions_read_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("form.pdf");
        let json = label("file").to_json();
        std::fs::write(
            &path,
            make_pdf(&[TestPage::VectorQr(&json), TestPage::Blank]),
        )
        .unwrap();
        assert_eq!(page_count(&path), Some(2));
        assert_eq!(find_label(&path), Some((1, label("file"))));
        let page = render_page(&path, 2, 72).unwrap();
        assert_eq!(page.dimensions(), (612, 792));
        assert!(render_page(&path, 0, 72).is_none());
        assert!(render_page(&path, 3, 72).is_none());

        let broken = dir.path().join("broken.pdf");
        std::fs::write(&broken, b"not a pdf").unwrap();
        assert_eq!(find_label(&broken), None);
        assert!(matches!(try_find_label(&broken), Err(PdfError::Invalid)));
        assert!(matches!(
            try_find_label(&dir.path().join("missing.pdf")),
            Err(PdfError::Io(_))
        ));
    }

    #[test]
    fn renders_pages_last_first() {
        let pdf = make_pdf(&[TestPage::Blank, TestPage::Blank, TestPage::Blank]);
        let pages: Vec<u32> = pages_last_first(pdf, 72)
            .unwrap()
            .map(|(page, gray)| {
                assert_eq!(gray.dimensions(), (612, 792));
                page
            })
            .collect();
        assert_eq!(pages, [3, 2, 1]);
    }

    #[test]
    fn caps_the_render_size() {
        let pdf = make_pdf(&[TestPage::Blank]);
        let (_, gray) = pages_last_first(pdf, 2000).unwrap().next().unwrap();
        assert!(gray.height() as f32 <= MAX_RENDER_SIDE);
    }

    #[test]
    fn is_pdf_checks_the_extension() {
        assert!(is_pdf(Path::new("scan.pdf")));
        assert!(is_pdf(Path::new("SCAN.PDF")));
        assert!(!is_pdf(Path::new("photo.jpg")));
        assert!(!is_pdf(Path::new("pdf")));
    }
}
