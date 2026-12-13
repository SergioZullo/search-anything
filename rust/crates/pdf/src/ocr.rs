//! Apple Vision text recognition on a rendered page (macOS). Elsewhere there is none and pages are not OCR'd, as in
//! Swift's portable path.

#[cfg(target_os = "macos")]
mod vision {
    use std::sync::OnceLock;

    use objc2::AnyThread;
    use objc2::rc::autoreleasepool;
    use objc2_core_foundation::CFData;
    use objc2_core_graphics::{
        CGBitmapInfo, CGColorRenderingIntent, CGColorSpace, CGDataProvider, CGImage,
        CGImageAlphaInfo,
    };
    use objc2_foundation::NSDictionary;
    use objc2_vision::{
        VNImageRequestHandler, VNRecognizeTextRequest, VNRequestTextRecognitionLevel,
    };

    use crate::decide::Recognizer;
    use crate::types::Bitmap;

    /// Apple Vision, `.accurate`, language correction on, language detected, the top candidate of each observation
    /// joined by newlines (Extractors+Apple.swift:90-97).
    pub(crate) struct Vision;

    /// A CGImage over a copy of the pixels (CoreGraphics keeps its own, so the bitmap can be dropped right after).
    fn image(bitmap: &Bitmap) -> Result<objc2_core_foundation::CFRetained<CGImage>, String> {
        let (width, height) = (bitmap.width() as usize, bitmap.height() as usize);
        // `Bitmap::new` already guarantees this; checked again here because the `unsafe` below depends on it.
        let size = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(3));
        if width == 0 || height == 0 || size != Some(bitmap.rgb().len()) {
            return Err("bitmap size does not match its pixels".to_string());
        }
        let data = CFData::from_bytes(bitmap.rgb());
        let provider = CGDataProvider::with_cf_data(Some(&data)).ok_or("no data provider")?;
        let space = CGColorSpace::new_device_rgb().ok_or("no color space")?;
        // SAFETY: `decode` is null, which CGImageCreate allows (default decode array); the other arguments are plain
        // values, and 8 bits x 3 components, 24 bits a pixel, `width * 3` bytes a row, no alpha is exactly how
        // `Bitmap::rgb` is laid out (checked just above), so the provider holds every byte the image reads.
        let image = unsafe {
            CGImage::new(
                width,
                height,
                8,
                24,
                width * 3,
                Some(&space),
                CGBitmapInfo(CGImageAlphaInfo::None.0),
                Some(&provider),
                std::ptr::null(),
                false,
                CGColorRenderingIntent::RenderingIntentDefault,
            )
        };
        image.ok_or_else(|| "CGImageCreate failed".to_string())
    }

    impl Recognizer for Vision {
        fn reads_arabic(&self) -> bool {
            reads_arabic()
        }

        fn recognize(&self, bitmap: &Bitmap) -> Result<String, String> {
            // Vision hands back autoreleased objects; a pool per page keeps a long file from collecting them.
            autoreleasepool(|_| {
                let image = image(bitmap)?;
                let request = VNRecognizeTextRequest::new();
                request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
                request.setUsesLanguageCorrection(true);
                request.setAutomaticallyDetectsLanguage(true);
                let options = NSDictionary::new();
                // SAFETY: `options` is an empty dictionary, so its key and value types hold trivially.
                let handler = unsafe {
                    VNImageRequestHandler::initWithCGImage_options(
                        VNImageRequestHandler::alloc(),
                        &image,
                        &options,
                    )
                };
                let requests =
                    objc2_foundation::NSArray::from_slice(&[&*request as &objc2_vision::VNRequest]);
                handler
                    .performRequests_error(&requests)
                    .map_err(|error| error.localizedDescription().to_string())?;
                let mut lines = Vec::new();
                if let Some(results) = request.results() {
                    for observation in results.iter() {
                        if let Some(top) = observation.topCandidates(1).iter().next() {
                            lines.push(top.string().to_string());
                        }
                    }
                }
                Ok(lines.join("\n"))
            })
        }
    }

    /// Accurate recognition reads Arabic on this system (macOS 15 and later): the supported languages say so.
    fn reads_arabic() -> bool {
        static READS: OnceLock<bool> = OnceLock::new();
        *READS.get_or_init(|| {
            autoreleasepool(|_| {
                let request = VNRecognizeTextRequest::new();
                request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
                // SAFETY: the method takes no arguments and reports failure through the Result; it exists since macOS 12,
                // and the app's minimum is macOS 14 (Package.swift `.macOS(.v14)`).
                let languages = unsafe { request.supportedRecognitionLanguagesAndReturnError() };
                languages.is_ok_and(|list| {
                    list.iter()
                        .any(|language| language.to_string().starts_with("ar"))
                })
            })
        })
    }
}

#[cfg(target_os = "macos")]
pub(crate) use vision::Vision;

/// The recognizer of this system, or none.
pub(crate) fn recognizer() -> Option<&'static dyn crate::decide::Recognizer> {
    #[cfg(target_os = "macos")]
    {
        static VISION: Vision = Vision;
        Some(&VISION)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Whether pages can be OCR'd on this system.
pub fn available() -> bool {
    recognizer().is_some()
}

/// The words Apple Vision reads in a rendered page, one line per observation. `Err` when OCR is not available here
/// (`available()`), or when the read failed.
pub fn text(image: &crate::types::Bitmap) -> Result<String, String> {
    match recognizer() {
        Some(engine) => engine.recognize(image),
        None => Err("OCR is not available on this system".to_string()),
    }
}
