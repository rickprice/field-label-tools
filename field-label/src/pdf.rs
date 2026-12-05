//! Finding a label QR code in a PDF (`pdf` feature): scanned paperwork
//! with a printed label on one of its pages, by running poppler's
//! `pdfinfo` and `pdftoppm`, which must be on PATH at run time.
//!
//! Pages are looked at last first: a label printed on a form usually sits
//! at its end, under the signatures, and a cover sheet scanned behind a
//! stack of paper ends up last too. The first page holding a label wins.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Once;

use crate::LabelPayload;

/// How finely pages are rendered to look for a code: a typical office
/// scan's resolution. A label 2 inches across with a full payload (about
/// 70 modules) then gets 8 or 9 pixels a module. Measured over 39
/// different labels drawn that size: none was read at 200 dpi, all were
/// at 300 and 400. A page takes a fraction of a second in a release build.
pub const DPI: u32 = 300;

/// How many pages, counted from the end, are looked at. A label is on a
/// form's last pages; a hundred-page scan isn't worth rendering whole.
pub const MAX_PAGES: u32 = 20;

static POPPLER_MISSING_WARNED: Once = Once::new();

/// Whether `path` is named like a PDF.
pub fn is_pdf(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// How many pages the PDF at `path` has, from `pdfinfo`. `None` when it
/// isn't a PDF poppler can open, or poppler isn't installed.
pub fn page_count(path: &Path) -> Option<u32> {
    let output = run(Command::new("pdfinfo").arg(path))?;
    pages_in_info(&String::from_utf8_lossy(&output))
}

/// The `Pages:` line of `pdfinfo`'s output.
fn pages_in_info(info: &str) -> Option<u32> {
    info.lines()
        .find_map(|line| line.strip_prefix("Pages:"))
        .and_then(|n| n.trim().parse().ok())
}

/// Page `page` (counted from 1) of the PDF at `path`, rendered in gray at
/// `dpi`.
pub fn render_page(path: &Path, page: u32, dpi: u32) -> Option<image::GrayImage> {
    let page = page.to_string();
    let png = run(Command::new("pdftoppm")
        .args(["-f", &page, "-l", &page, "-r", &dpi.to_string()])
        .args(["-gray", "-png"])
        // No output root: the one page goes to stdout.
        .arg(path))?;
    image::load_from_memory_with_format(&png, image::ImageFormat::Png)
        .ok()
        .map(|img| img.to_luma8())
}

/// The first label QR code in the PDF at `path`, looking at its last
/// [`MAX_PAGES`] pages from the end, with the page (counted from 1) it
/// was on.
pub fn find_label(path: &Path) -> Option<(u32, LabelPayload)> {
    let pages = page_count(path)?;
    let first = pages.saturating_sub(MAX_PAGES - 1).max(1);
    (first..=pages).rev().find_map(|page| {
        let gray = render_page(path, page, DPI)?;
        decode_page(&gray).map(|label| (page, label))
    })
}

/// The label on a rendered page. The detector's usual light blur (against
/// camera noise) now and then loses a crisp printed code that it reads
/// unblurred, and the other way round: over 30 payload sizes rendered at
/// 250-400 dpi, each missed some the other read, and together they missed
/// none. A scanned page has little noise, so the second try is cheap.
fn decode_page(gray: &image::GrayImage) -> Option<LabelPayload> {
    crate::qr::decode_label(gray).or_else(|| {
        let mut prepared = rqrr::PreparedImage::prepare(gray.clone());
        prepared
            .detect_grids()
            .into_iter()
            .filter_map(|grid| grid.decode().ok().map(|(_, text)| text))
            .find_map(|text| LabelPayload::from_json(&text).ok())
    })
}

/// Runs a poppler tool and gives back what it wrote, or `None` if it
/// failed (warning once if poppler isn't installed at all).
fn run(command: &mut Command) -> Option<Vec<u8>> {
    let output = command.stdin(Stdio::null()).output();
    match output {
        Ok(output) if output.status.success() && !output.stdout.is_empty() => Some(output.stdout),
        Ok(_) => None,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            POPPLER_MISSING_WARNED.call_once(|| {
                log::error!(
                    "pdfinfo/pdftoppm not found on PATH -- PDFs cannot be scanned for labels \
                     (install poppler's utilities to enable this)"
                );
            });
            None
        }
        Err(err) => {
            log::debug!("failed to run a poppler tool: {err}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn page_count_comes_from_pdfinfo() {
        let info = "Title:           scan\nPages:           12\nEncrypted:       no\n";
        assert_eq!(pages_in_info(info), Some(12));
        assert_eq!(pages_in_info("Title: x\n"), None);
    }

    #[test]
    fn only_pdf_names_are_pdfs() {
        assert!(is_pdf(Path::new("scan/2026-12-05.PDF")));
        assert!(is_pdf(Path::new("form.pdf")));
        assert!(!is_pdf(Path::new("form.pdf.jpg")));
        assert!(!is_pdf(Path::new("pdf")));
    }

    fn label() -> LabelPayload {
        LabelPayload {
            client: "Paperwork".into(),
            project: "Location release".into(),
            location: "Cafe on King St".into(),
            id: 41,
            name: "Cafe on King St".into(),
            timestamp_utc: "2026-12-05T10:00:00Z".into(),
            extra: [("paperwork".to_string(), "location_release".to_string())]
                .into_iter()
                .collect(),
        }
    }

    /// A PDF of letter-size pages whose content streams are given, with
    /// a correct cross-reference table.
    fn pdf(contents: &[String]) -> Vec<u8> {
        let n = contents.len();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!(
                "<< /Type /Pages /Count {n} /Kids [{}] >>",
                (0..n)
                    .map(|i| format!("{} 0 R", 3 + 2 * i))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ];
        for (i, content) in contents.iter().enumerate() {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 R >>",
                4 + 2 * i
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            writeln!(out, "{} 0 obj\n{object}\nendobj", i + 1).unwrap();
        }
        let xref = out.len();
        writeln!(out, "xref\n0 {}\n0000000000 65535 f ", objects.len() + 1).unwrap();
        for offset in offsets {
            writeln!(out, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            out,
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .unwrap();
        out.into_bytes()
    }

    /// A page with the label's QR code drawn as filled squares, 2 inches
    /// across, near the bottom right, the way a printed form carries it.
    fn qr_page(label: &LabelPayload) -> String {
        let code = qrcode::QrCode::with_error_correction_level(label.to_json(), qrcode::EcLevel::H)
            .unwrap();
        let width = code.width();
        let module = 144.0 / width as f64;
        let mut page = String::from("0 g\n");
        for (i, color) in code.to_colors().iter().enumerate() {
            if *color == qrcode::Color::Dark {
                let (x, y) = (i % width, i / width);
                writeln!(
                    page,
                    "{:.3} {:.3} {module:.3} {module:.3} re",
                    400.0 + x as f64 * module,
                    200.0 - (y + 1) as f64 * module
                )
                .unwrap();
            }
        }
        page.push_str("f\n");
        page
    }

    fn poppler() -> bool {
        Command::new("pdftoppm").arg("-v").output().is_ok()
    }

    #[test]
    fn finds_a_label_on_the_last_page() {
        if !poppler() {
            eprintln!("skipping: poppler's pdftoppm isn't installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("signed.pdf");
        let text = "BT /F1 12 Tf 72 700 Td (I agree) Tj ET".to_string();
        std::fs::write(&path, pdf(&[text.clone(), text, qr_page(&label())])).unwrap();
        assert_eq!(page_count(&path), Some(3));
        assert_eq!(find_label(&path), Some((3, label())));
    }

    #[test]
    fn reads_a_code_the_blur_loses() {
        if !poppler() {
            eprintln!("skipping: poppler's pdftoppm isn't installed");
            return;
        }
        // This payload's code, 2 inches across at 300 dpi, isn't found
        // after the blur, only without it.
        let mut label = label();
        label.location = String::new();
        label.name = "x".repeat(10);
        label.id = 10;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("crisp.pdf");
        std::fs::write(&path, pdf(&[qr_page(&label)])).unwrap();
        let gray = render_page(&path, 1, DPI).unwrap();
        assert_eq!(crate::qr::decode_label(&gray), None);
        assert_eq!(find_label(&path), Some((1, label)));
    }

    #[test]
    fn finds_a_label_on_an_earlier_page_and_none_without_one() {
        if !poppler() {
            eprintln!("skipping: poppler's pdftoppm isn't installed");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("cover-sheet-first.pdf");
        std::fs::write(&first, pdf(&[qr_page(&label()), String::new()])).unwrap();
        assert_eq!(find_label(&first), Some((1, label())));

        let none = dir.path().join("no-label.pdf");
        std::fs::write(&none, pdf(&[String::new()])).unwrap();
        assert_eq!(find_label(&none), None);

        let broken = dir.path().join("not-a.pdf");
        std::fs::write(&broken, b"not a pdf").unwrap();
        assert_eq!(find_label(&broken), None);
    }
}
