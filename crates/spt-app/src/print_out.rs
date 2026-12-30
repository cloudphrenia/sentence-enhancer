use std::ptr;

use carbon_shim::{PrintJob, PrintedPage};
use objc2::rc::Retained;
use objc2::ClassType;
use objc2_app_kit::{
    NSBitmapImageRep, NSDeviceRGBColorSpace, NSImage, NSImageScaling, NSImageView,
    NSPaperOrientation, NSPrintInfo, NSPrintOperation, NSPrintingPaginationMode, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};

fn make_nsimage_from_page(page: &PrintedPage) -> Option<Retained<NSImage>> {
    let w = page.width as isize;
    let h = page.height as isize;
    if w <= 0 || h <= 0 || page.rgba.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }

    unsafe {
        let rep = NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            ptr::null_mut(),
            w,
            h,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            w * 4,
            32,
        )?;

        let dst = rep.bitmapData();
        if dst.is_null() {
            return None;
        }
        let byte_len = (w as usize) * (h as usize) * 4;
        ptr::copy_nonoverlapping(page.rgba.as_ptr(), dst, byte_len);

        let size = NSSize::new(page.width as f64, page.height as f64);
        let img = NSImage::initWithSize(NSImage::alloc(), size);
        img.addRepresentation(&rep);
        Some(img)
    }
}

/// Present the native macOS Print dialog (`NSPrintOperation` / `NSPrintPanel`) for `job`.
///
/// Must be called on the main AppKit thread (e.g. from `winit`'s `user_event` handler).
pub fn run_macos_print_dialog(job: PrintJob) {
    if job.pages.is_empty() {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("[Print] Cannot open macOS Print dialog off the main thread");
        return;
    };

    let landscape = job.pages[0].landscape;
    let page_count = job.pages.len();

    unsafe {
        let print_info = NSPrintInfo::new();
        print_info.setOrientation(if landscape {
            NSPaperOrientation::Landscape
        } else {
            NSPaperOrientation::Portrait
        });
        print_info.setTopMargin(18.0);
        print_info.setBottomMargin(18.0);
        print_info.setLeftMargin(18.0);
        print_info.setRightMargin(18.0);
        print_info.setHorizontallyCentered(true);
        print_info.setVerticallyCentered(page_count == 1);
        print_info.setHorizontalPagination(NSPrintingPaginationMode::Fit);
        print_info.setVerticalPagination(if page_count == 1 {
            NSPrintingPaginationMode::Fit
        } else {
            NSPrintingPaginationMode::Automatic
        });

        // Compute printable content area in points so multi-page jobs paginate cleanly per page.
        let paper = print_info.paperSize();
        let content_w = (paper.width - 36.0).max(200.0);
        let content_h = (paper.height - 36.0).max(200.0);

        let print_view: Retained<NSView> = if page_count == 1 {
            let page = &job.pages[0];
            let Some(img) = make_nsimage_from_page(page) else {
                eprintln!("[Print] Failed to build NSImage for page 1");
                return;
            };
            let frame = NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(page.width as f64, page.height as f64),
            );
            let iv = NSImageView::initWithFrame(mtm.alloc(), frame);
            iv.setImage(Some(&img));
            iv.setImageScaling(NSImageScaling::NSImageScaleProportionallyUpOrDown);
            Retained::into_super(Retained::into_super(iv))
        } else {
            // Stack pages top-to-bottom in AppKit's bottom-up coordinate system (page 0 at top).
            let total_h = content_h * (page_count as f64);
            let container = NSView::initWithFrame(
                mtm.alloc(),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(content_w, total_h)),
            );
            for (i, page) in job.pages.iter().enumerate() {
                if let Some(img) = make_nsimage_from_page(page) {
                    let y = ((page_count - 1 - i) as f64) * content_h;
                    let frame = NSRect::new(
                        NSPoint::new(0.0, y),
                        NSSize::new(content_w, content_h),
                    );
                    let iv = NSImageView::initWithFrame(mtm.alloc(), frame);
                    iv.setImage(Some(&img));
                    iv.setImageScaling(NSImageScaling::NSImageScaleProportionallyUpOrDown);
                    container.addSubview(&iv);
                }
            }
            container
        };

        let op = NSPrintOperation::printOperationWithView_printInfo(&print_view, &print_info);
        let title = NSString::from_str(&job.title);
        op.setJobTitle(Some(&title));
        op.setShowsPrintPanel(true);
        op.setShowsProgressPanel(true);

        eprintln!(
            "[Print] Opening native macOS Print dialog ({page_count} page(s), {})...",
            if landscape { "Landscape" } else { "Portrait" }
        );
        let ok = op.runOperation();
        eprintln!(
            "[Print] macOS Print dialog finished ({})",
            if ok { "printed/saved" } else { "cancelled" }
        );
    }
}
