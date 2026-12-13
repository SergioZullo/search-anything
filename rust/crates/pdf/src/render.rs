//! A rendered page as the file a preview shows.

use jpeg_encoder::{ColorType, Encoder};

use crate::error::PdfError;
use crate::limits::MAX_JPEG_BYTES;
use crate::types::Bitmap;

/// The page as a baseline JPEG of `quality` (1 to 100). An error, not a cut file, when the result passes `MAX_JPEG_BYTES`
/// (the encoder is given a writer that refuses more, so a huge picture is not built in memory first).
pub fn jpeg_of(bitmap: &Bitmap, quality: u8) -> Result<Vec<u8>, PdfError> {
    let too_big = || PdfError::Unreadable("the page's picture is too large".to_string());
    let (Ok(width), Ok(height)) = (
        u16::try_from(bitmap.width()),
        u16::try_from(bitmap.height()),
    ) else {
        return Err(too_big());
    };
    let mut out = Capped {
        bytes: Vec::new(),
        most: MAX_JPEG_BYTES,
    };
    Encoder::new(&mut out, quality.clamp(1, 100))
        .encode(bitmap.rgb(), width, height, ColorType::Rgb)
        .map_err(|_| too_big())?;
    Ok(out.bytes)
}

/// A writer that takes at most `most` bytes and then fails.
struct Capped {
    bytes: Vec<u8>,
    most: usize,
}

impl std::io::Write for Capped {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len() + buf.len() > self.most {
            return Err(std::io::Error::other("too large"));
        }
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bitmap_comes_out_as_a_jpeg_of_its_size() {
        let bitmap = Bitmap::new(40, 30, vec![200; 40 * 30 * 3]).unwrap();
        let jpeg = jpeg_of(&bitmap, 80).unwrap();
        assert_eq!(&jpeg[..2], [0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], [0xFF, 0xD9]);
    }

    #[test]
    fn noise_that_does_not_fit_the_cap_is_an_error_and_not_a_cut_file() {
        // Noise is the worst case for a JPEG: 2048 x 2048 of it at quality 100 is far over 4 MiB.
        let mut state = 1u32;
        let rgb: Vec<u8> = (0..2048 * 2048 * 3)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 24) as u8
            })
            .collect();
        let bitmap = Bitmap::new(2048, 2048, rgb).unwrap();
        assert!(jpeg_of(&bitmap, 100).is_err());
    }
}
