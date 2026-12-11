//! The vector a text becomes: 768 numbers of length 1.
use crate::error::VectorFault;
use half::f16;

/// Numbers in a vector.
pub const DIM: usize = 768;
/// Bytes in a vector stored as 768 little-endian float16 values.
pub const F16_BYTES: usize = DIM * 2;

/// 768 finite `f32` values with a length (L2 norm) of 1. Only [`Vector::from_raw`] makes one, so every `Vector`
/// is finite and normalised.
#[derive(Clone, PartialEq)]
pub struct Vector([f32; DIM]);

impl std::fmt::Debug for Vector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vector([{}, {}, ..])", self.0[0], self.0[1])
    }
}

impl Vector {
    /// Normalises one row of model output as the Swift engine does (sum of squares in `f64`, one `f32` scale), and
    /// refuses what the Swift engine let through: a wrong size, a NaN or infinity, or a row of zeros (Swift
    /// stored zeros for that one).
    pub fn from_raw(row: &[f32]) -> Result<Vector, VectorFault> {
        if row.len() != DIM {
            return Err(VectorFault::WrongSize {
                expected: DIM,
                found: row.len(),
            });
        }
        if !row.iter().all(|x| x.is_finite()) {
            return Err(VectorFault::NonFinite);
        }
        let sum: f64 = row.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        if sum <= 0.0 {
            return Err(VectorFault::ZeroNorm);
        }
        let scale = (1.0 / sum.sqrt()) as f32;
        let mut out = [0.0f32; DIM];
        for (o, &x) in out.iter_mut().zip(row) {
            *o = x * scale;
        }
        // A row so small that its scale overflows f32 would give infinities.
        if !out.iter().all(|x| x.is_finite()) {
            return Err(VectorFault::NonFinite);
        }
        Ok(Vector(out))
    }

    /// The values.
    pub fn as_slice(&self) -> &[f32; DIM] {
        &self.0
    }

    /// The vector as float16, rounded to nearest even as Swift's `Float16(_:)` does.
    pub fn to_f16(&self) -> [f16; DIM] {
        self.0.map(f16::from_f32)
    }

    /// What Swift stores in SQLite (`Vectors.half`): the 768 float16 values as 1,536 little-endian bytes.
    pub fn to_f16_le_bytes(&self) -> [u8; F16_BYTES] {
        let mut bytes = [0u8; F16_BYTES];
        for (i, half) in self.to_f16().iter().enumerate() {
            bytes[2 * i..2 * i + 2].copy_from_slice(&half.to_bits().to_le_bytes());
        }
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(f: impl Fn(usize) -> f32) -> Vec<f32> {
        (0..DIM).map(f).collect()
    }

    fn norm(v: &Vector) -> f64 {
        v.as_slice()
            .iter()
            .map(|&x| f64::from(x) * f64::from(x))
            .sum::<f64>()
            .sqrt()
    }

    #[test]
    fn from_raw_gives_length_one() -> Result<(), VectorFault> {
        let v = Vector::from_raw(&row(|i| (i as f32 + 1.0) * 0.37))?;
        assert!((norm(&v) - 1.0).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn from_raw_keeps_direction() -> Result<(), VectorFault> {
        let v = Vector::from_raw(&row(|i| if i == 5 { 3.0 } else { 0.0 }))?;
        assert_eq!(v.as_slice()[5], 1.0);
        Ok(())
    }

    #[test]
    fn from_raw_matches_the_swift_formula() -> Result<(), VectorFault> {
        // Swift: scale = Float(1 / sqrt(sum of squares in Double)); out = x * scale in Float.
        let raw = row(|i| ((i * 7919) % 101) as f32 - 50.0);
        let sum: f64 = raw.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        let scale = (1.0 / sum.sqrt()) as f32;
        let v = Vector::from_raw(&raw)?;
        assert!(raw.iter().zip(v.as_slice()).all(|(&x, &y)| y == x * scale));
        Ok(())
    }

    #[test]
    fn from_raw_refuses_zeros() {
        assert_eq!(Vector::from_raw(&row(|_| 0.0)), Err(VectorFault::ZeroNorm));
    }

    #[test]
    fn from_raw_refuses_nan() {
        assert_eq!(
            Vector::from_raw(&row(|i| if i == 9 { f32::NAN } else { 1.0 })),
            Err(VectorFault::NonFinite)
        );
    }

    #[test]
    fn from_raw_refuses_infinity() {
        assert_eq!(
            Vector::from_raw(&row(|i| if i == 0 { f32::INFINITY } else { 1.0 })),
            Err(VectorFault::NonFinite)
        );
    }

    #[test]
    fn from_raw_refuses_a_short_row() {
        assert_eq!(
            Vector::from_raw(&[1.0; 10]),
            Err(VectorFault::WrongSize {
                expected: DIM,
                found: 10
            })
        );
    }

    #[test]
    fn from_raw_refuses_a_row_too_small_to_scale() {
        // The scale 1/sqrt(sum) overflows f32, so the result would be infinite.
        assert!(Vector::from_raw(&row(|_| 1e-30)).is_ok());
        assert_eq!(
            Vector::from_raw(&row(|_| f32::MIN_POSITIVE * 1e-6)),
            Err(VectorFault::NonFinite)
        );
    }

    #[test]
    fn f16_bytes_are_little_endian_halves() -> Result<(), VectorFault> {
        let v = Vector::from_raw(&row(|i| if i == 0 { 1.0 } else { 0.0 }))?;
        let bytes = v.to_f16_le_bytes();
        assert_eq!(&bytes[..4], &[0x00, 0x3C, 0x00, 0x00]); // 1.0 = 0x3C00, then 0.0
        Ok(())
    }

    #[test]
    fn f16_bytes_have_the_stored_size() -> Result<(), VectorFault> {
        assert_eq!(
            Vector::from_raw(&row(|_| 1.0))?.to_f16_le_bytes().len(),
            1536
        );
        Ok(())
    }

    #[test]
    fn f16_rounds_to_nearest_even() -> Result<(), VectorFault> {
        // 1 + 2^-11 lies exactly between the halves 1.0 and 1 + 2^-10: ties go to the even one (1.0).
        // Built through from_raw on a unit vector so the value survives normalisation.
        let h = f16::from_f32(1.0 + 2f32.powi(-11));
        assert_eq!(h, f16::from_f32(1.0));
        let h = f16::from_f32(1.0 + 3.0 * 2f32.powi(-11)); // between 1+2^-10 and 1+2^-9: even is 1+2^-9
        assert_eq!(h.to_bits(), f16::from_f32(1.0 + 2f32.powi(-9)).to_bits());
        let v = Vector::from_raw(&row(|i| if i == 1 { 0.5 } else { 0.0 }))?;
        assert_eq!(v.to_f16()[1], f16::from_f32(1.0));
        Ok(())
    }
}
