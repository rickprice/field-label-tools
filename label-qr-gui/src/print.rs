//! Printing a label through the operating system's own print dialog, where
//! the printer is chosen.
//!
//! Each platform uses its native print system, with the page laid out by
//! [`field_label::print`] so the label looks the same everywhere:
//!
//! - **Linux and the BSDs**: the XDG desktop portal's Print interface over
//!   D-Bus (via `ashpd`, pure Rust). The portal shows the desktop's own
//!   dialog (GNOME's or KDE's) and prints a one-page PDF of the label at the
//!   paper size picked there. Runs on a background thread so the window
//!   keeps drawing.
//! - **Windows**: the Win32 Print dialog (`PrintDlgW`), then the label is
//!   drawn straight onto the chosen printer with GDI.
//! - **macOS**: AppKit's print panel, printing the same one-page PDF via
//!   PDFKit.
//!
//! When no native dialog can be shown (no portal running, for example) the
//! caller's fallback runs instead; cancelling the dialog is not an error.

/// Document name shown in the dialog and the print queue.
#[cfg_attr(
    not(any(windows, all(unix, not(target_os = "macos")))),
    allow(dead_code)
)]
const TITLE: &str = "QR Field Data label";

/// Shows the system print dialog for a label holding `payload`, with
/// `caption` printed under the code. If the dialog can't be shown,
/// `fallback(payload, caption)` runs instead (possibly on another thread).
pub fn print_label(payload: String, caption: String, fallback: fn(&str, &str)) {
    platform::print_label(payload, caption, fallback);
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use super::TITLE;
    use anyhow::Context;
    use ashpd::desktop::ResponseError;
    use ashpd::desktop::print::{Orientation, PageSetup, PrintProxy, Settings};
    use std::io::Write;

    pub fn print_label(payload: String, caption: String, fallback: fn(&str, &str)) {
        std::thread::spawn(
            move || match pollster::block_on(portal_print(&payload, &caption)) {
                Ok(()) => {}
                Err(err) if is_cancelled(&err) => {}
                Err(err) => {
                    log::warn!(
                        "system print dialog unavailable, opening the browser instead: {err:#}"
                    );
                    fallback(&payload, &caption);
                }
            },
        );
    }

    fn is_cancelled(err: &anyhow::Error) -> bool {
        matches!(
            err.downcast_ref::<ashpd::Error>(),
            Some(ashpd::Error::Response(ResponseError::Cancelled))
        )
    }

    async fn portal_print(payload: &str, caption: &str) -> anyhow::Result<()> {
        let proxy = PrintProxy::new().await?;
        let prepared = proxy
            .prepare_print(
                None,
                TITLE,
                Settings::default(),
                PageSetup::default(),
                None,
                true,
            )
            .await?
            .response()?;

        let (width, height) = page_points(&prepared.page_setup);
        let pdf = field_label::print::label_pdf(payload, caption, width, height)
            .map_err(|err| anyhow::anyhow!("encoding QR payload: {err}"))?;

        // The portal reads the document from a file descriptor.
        let path = std::env::temp_dir().join("label-qr-gui-print.pdf");
        std::fs::File::create(&path)
            .and_then(|mut file| file.write_all(&pdf))
            .with_context(|| format!("writing {}", path.display()))?;
        let file =
            std::fs::File::open(&path).with_context(|| format!("opening {}", path.display()))?;

        proxy
            .print(None, TITLE, &file, Some(prepared.token), true)
            .await?
            .response()?;
        Ok(())
    }

    /// The chosen paper's size in points, turned for landscape; Letter if
    /// the dialog didn't say.
    fn page_points(setup: &PageSetup) -> (f32, f32) {
        const POINTS_PER_MM: f64 = 72.0 / 25.4;
        let (width, height) = match (setup.width, setup.height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
                ((w * POINTS_PER_MM) as f32, (h * POINTS_PER_MM) as f32)
            }
            _ => (612.0, 792.0),
        };
        match setup.orientation {
            Some(Orientation::Landscape | Orientation::ReverseLandscape) => (height, width),
            _ => (width, height),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::TITLE;
    use field_label::print::{Layout, Modules, POINTS_PER_INCH};
    use windows_sys::Win32::Foundation::{GlobalFree, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BLACK_BRUSH, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DEFAULT_QUALITY, DT_CENTER,
        DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC, DeleteObject, DrawTextW, FF_SWISS, FW_NORMAL,
        FillRect, GetDeviceCaps, GetStockObject, HDC, LOGPIXELSX, LOGPIXELSY, OUT_DEFAULT_PRECIS,
        PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY, PHYSICALWIDTH, SelectObject, SetBkMode,
        TRANSPARENT, VARIABLE_PITCH,
    };
    use windows_sys::Win32::Storage::Xps::{DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
    use windows_sys::Win32::UI::Controls::Dialogs::{
        CommDlgExtendedError, PD_NOPAGENUMS, PD_NOSELECTION, PD_RETURNDC,
        PD_USEDEVMODECOPIESANDCOLLATE, PRINTDLGW, PrintDlgW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

    pub fn print_label(payload: String, caption: String, fallback: fn(&str, &str)) {
        if let Err(err) = print_with_dialog(&payload, &caption) {
            log::warn!("system print dialog failed, opening the browser instead: {err:#}");
            fallback(&payload, &caption);
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn print_with_dialog(payload: &str, caption: &str) -> anyhow::Result<()> {
        let modules =
            Modules::new(payload).map_err(|err| anyhow::anyhow!("encoding QR payload: {err}"))?;

        // SAFETY: plain Win32 calls on a zeroed, correctly sized struct; the
        // handles the dialog returns are freed below.
        let hdc = unsafe {
            let mut dialog: PRINTDLGW = std::mem::zeroed();
            dialog.lStructSize = std::mem::size_of::<PRINTDLGW>() as u32;
            dialog.hwndOwner = GetActiveWindow();
            dialog.Flags =
                PD_RETURNDC | PD_NOPAGENUMS | PD_NOSELECTION | PD_USEDEVMODECOPIESANDCOLLATE;
            dialog.nCopies = 1;
            let chosen = PrintDlgW(&mut dialog);
            if !dialog.hDevMode.is_null() {
                GlobalFree(dialog.hDevMode);
            }
            if !dialog.hDevNames.is_null() {
                GlobalFree(dialog.hDevNames);
            }
            if chosen == 0 {
                return match CommDlgExtendedError() {
                    0 => Ok(()), // cancelled
                    code => Err(anyhow::anyhow!("PrintDlgW failed with error {code:#x}")),
                };
            }
            dialog.hDC
        };
        if hdc.is_null() {
            anyhow::bail!("the print dialog returned no printer");
        }

        // SAFETY: `hdc` is the printer device context the dialog created;
        // it is deleted once the document is done.
        let result = unsafe { print_page(hdc, &modules, caption) };
        unsafe { DeleteDC(hdc) };
        result
    }

    /// Draws the label on one page of `hdc`.
    unsafe fn print_page(hdc: HDC, modules: &Modules, caption: &str) -> anyhow::Result<()> {
        unsafe {
            let dpi_x = GetDeviceCaps(hdc, LOGPIXELSX as _) as f32;
            let dpi_y = GetDeviceCaps(hdc, LOGPIXELSY as _) as f32;
            let page_w = GetDeviceCaps(hdc, PHYSICALWIDTH as _) as f32;
            let page_h = GetDeviceCaps(hdc, PHYSICALHEIGHT as _) as f32;
            let offset_x = GetDeviceCaps(hdc, PHYSICALOFFSETX as _) as f32;
            let offset_y = GetDeviceCaps(hdc, PHYSICALOFFSETY as _) as f32;
            if dpi_x <= 0.0 || dpi_y <= 0.0 || page_w <= 0.0 || page_h <= 0.0 {
                anyhow::bail!("the printer reported no page size");
            }

            // Points on the whole sheet to device pixels, whose origin is
            // the corner of the printable area.
            let to_x = |pt: f32| (pt * dpi_x / POINTS_PER_INCH - offset_x).round() as i32;
            let to_y = |pt: f32| (pt * dpi_y / POINTS_PER_INCH - offset_y).round() as i32;
            let layout = Layout::new(
                modules,
                caption,
                page_w * POINTS_PER_INCH / dpi_x,
                page_h * POINTS_PER_INCH / dpi_y,
            );

            let doc_name = wide(TITLE);
            let doc = DOCINFOW {
                cbSize: std::mem::size_of::<DOCINFOW>() as i32,
                lpszDocName: doc_name.as_ptr(),
                lpszOutput: std::ptr::null(),
                lpszDatatype: std::ptr::null(),
                fwType: 0,
            };
            if StartDocW(hdc, &doc) <= 0 {
                anyhow::bail!("StartDoc failed");
            }
            if StartPage(hdc) <= 0 {
                EndDoc(hdc);
                anyhow::bail!("StartPage failed");
            }

            let black = GetStockObject(BLACK_BRUSH);
            for y in 0..modules.width {
                for x in 0..modules.width {
                    if modules.is_dark(x, y) {
                        // Round each edge, not each size, so neighbouring
                        // modules meet with no hairline gaps.
                        let rect = RECT {
                            left: to_x(layout.qr_x + x as f32 * layout.module),
                            top: to_y(layout.qr_y + y as f32 * layout.module),
                            right: to_x(layout.qr_x + (x + 1) as f32 * layout.module),
                            bottom: to_y(layout.qr_y + (y + 1) as f32 * layout.module),
                        };
                        FillRect(hdc, &rect, black);
                    }
                }
            }

            let face = wide("Arial");
            let font = CreateFontW(
                -((layout.caption_size * dpi_y / POINTS_PER_INCH).round() as i32),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                DEFAULT_QUALITY as u32,
                (VARIABLE_PITCH | FF_SWISS) as u32,
                face.as_ptr(),
            );
            let old_font = SelectObject(hdc, font);
            SetBkMode(hdc, TRANSPARENT as _);
            let text: Vec<u16> = caption.encode_utf16().collect();
            let mut rect = RECT {
                left: to_x(0.0),
                top: to_y(layout.caption_top),
                right: to_x(page_w * POINTS_PER_INCH / dpi_x),
                bottom: to_y(layout.caption_top + 3.0 * layout.caption_size),
            };
            DrawTextW(
                hdc,
                text.as_ptr(),
                text.len() as i32,
                &mut rect,
                DT_CENTER | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(hdc, old_font);
            DeleteObject(font);

            let page_ok = EndPage(hdc) > 0;
            let doc_ok = EndDoc(hdc) > 0;
            if !(page_ok && doc_ok) {
                anyhow::bail!("the printer did not accept the page");
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use anyhow::Context;
    use objc2::AllocAnyThread;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSPrintInfo;
    use objc2_foundation::NSData;
    use objc2_pdf_kit::{PDFDocument, PDFPrintScalingMode};

    pub fn print_label(payload: String, caption: String, fallback: fn(&str, &str)) {
        if let Err(err) = print_with_panel(&payload, &caption) {
            log::warn!("system print dialog failed, opening the browser instead: {err:#}");
            fallback(&payload, &caption);
        }
    }

    fn print_with_panel(payload: &str, caption: &str) -> anyhow::Result<()> {
        let mtm = MainThreadMarker::new().context("printing must start on the main thread")?;
        let info = NSPrintInfo::sharedPrintInfo();
        let paper = info.paperSize();
        let (width, height) = if paper.width > 0.0 && paper.height > 0.0 {
            (paper.width as f32, paper.height as f32)
        } else {
            (612.0, 792.0)
        };
        let pdf = field_label::print::label_pdf(payload, caption, width, height)
            .map_err(|err| anyhow::anyhow!("encoding QR payload: {err}"))?;
        let data = NSData::with_bytes(&pdf);

        // SAFETY: PDFKit calls with valid objects, on the main thread
        // (`mtm`), as AppKit printing requires.
        let operation = unsafe {
            let document = PDFDocument::initWithData(PDFDocument::alloc(), &data)
                .context("PDFKit could not read the label PDF")?;
            document
                .printOperationForPrintInfo_scalingMode_autoRotate(
                    Some(&info),
                    PDFPrintScalingMode::PageScaleDownToFit,
                    true,
                    mtm,
                )
                .context("PDFKit could not set up printing")?
        };
        // Shows the print panel (printer choice, copies, preview) and runs
        // the job; returns false if cancelled, which is not an error.
        operation.runOperation();
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub fn print_label(payload: String, caption: String, fallback: fn(&str, &str)) {
        fallback(&payload, &caption);
    }
}
