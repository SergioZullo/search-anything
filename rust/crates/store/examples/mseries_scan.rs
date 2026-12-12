//! Dot-product variants for the exact vector scan, on synthetic rows, for the Apple-silicon report (docs/BASELINE.md).
//! A bench only: `scan.rs` is not changed. Prints, for each variant, the time of one pass over the rows on one thread,
//! the bytes read a second, and how far its scores are from the current scan's.
//!   mseries_scan [rows]   (default 200000: 307 MB of float16)
#![allow(clippy::unwrap_used, clippy::expect_used)]

use half::f16;
use half::slice::HalfFloatSliceExt;
use std::time::Instant;

const DIM: usize = 768;

/// The scan's own dot product (`scan.rs`), copied.
fn current(row: &[f16], query: &[f32; DIM], scratch: &mut [f32; DIM]) -> f32 {
    row.convert_to_f32_slice(scratch);
    let mut acc = [0f32; 8];
    let (rows, _) = scratch.as_chunks::<8>();
    let (queries, _) = query.as_chunks::<8>();
    for (r, q) in rows.iter().zip(queries) {
        for lane in 0..8 {
            acc[lane] += r[lane] * q[lane];
        }
    }
    ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]))
}

/// Four rows at once against one query: the query is read once for four rows, and the four conversions overlap.
fn four_rows(rows: &[f16], query: &[f32; DIM], scratch: &mut [[f32; DIM]; 4]) -> [f32; 4] {
    for (i, s) in scratch.iter_mut().enumerate() {
        rows[i * DIM..(i + 1) * DIM].convert_to_f32_slice(s);
    }
    let mut out = [0f32; 4];
    for (i, s) in scratch.iter().enumerate() {
        let mut acc = [0f32; 16];
        let (rs, _) = s.as_chunks::<16>();
        let (qs, _) = query.as_chunks::<16>();
        for (r, q) in rs.iter().zip(qs) {
            for lane in 0..16 {
                acc[lane] += r[lane] * q[lane];
            }
        }
        let mut sum = 0f32;
        for pair in acc.chunks(2) {
            sum += pair[0] + pair[1];
        }
        out[i] = sum;
    }
    out
}

/// No scratch: the half-precision numbers are widened to f32 lane by lane while they are multiplied.
fn fused(row: &[f16], query: &[f32; DIM]) -> f32 {
    let mut acc = [0f32; 16];
    let (rs, _) = row.as_chunks::<16>();
    let (qs, _) = query.as_chunks::<16>();
    for (r, q) in rs.iter().zip(qs) {
        for lane in 0..16 {
            acc[lane] += r[lane].to_f32() * q[lane];
        }
    }
    let mut sum = 0f32;
    for pair in acc.chunks(2) {
        sum += pair[0] + pair[1];
    }
    sum
}

fn main() {
    let rows: usize = std::env::args()
        .nth(1)
        .map_or(200_000, |v| v.parse().unwrap());
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1u64 << 23) as f32 - 1.0
    };
    let data: Vec<f16> = (0..rows * DIM)
        .map(|_| f16::from_f32(next() * 0.06))
        .collect();
    let mut query = [0f32; DIM];
    for q in &mut query {
        *q = next() * 0.06;
    }
    let bytes = (rows * DIM * 2) as f64;
    let mut scratch = [0f32; DIM];
    let mut base = vec![0f32; rows];
    let report = |name: &str, f: &mut dyn FnMut(&mut Vec<f32>), base: &[f32]| {
        let mut out = vec![0f32; rows];
        let mut best = f64::MAX;
        for _ in 0..7 {
            let t = Instant::now();
            f(&mut out);
            best = best.min(t.elapsed().as_secs_f64());
        }
        let worst = out
            .iter()
            .zip(base)
            .map(|(a, b)| f64::from((a - b).abs()))
            .fold(0.0, f64::max);
        let diff = if base.iter().all(|x| *x == 0.0) {
            "the reference".to_owned()
        } else {
            format!("largest score difference from the current scan {worst:.2e}")
        };
        println!(
            "{name}: {:.1} ms, {:.1} GB/s, {diff}",
            best * 1e3,
            bytes / best / 1e9
        );
        out
    };
    base = report(
        "current (convert, 8 sums)",
        &mut |out| {
            for r in 0..rows {
                out[r] = current(&data[r * DIM..(r + 1) * DIM], &query, &mut scratch);
            }
        },
        &base,
    );
    let mut sc4 = [[0f32; DIM]; 4];
    report(
        "four rows, 16 sums",
        &mut |out| {
            for r in (0..rows - rows % 4).step_by(4) {
                let s = four_rows(&data[r * DIM..(r + 4) * DIM], &query, &mut sc4);
                out[r..r + 4].copy_from_slice(&s);
            }
        },
        &base,
    );
    report(
        "fused widen and multiply, 16 sums",
        &mut |out| {
            for r in 0..rows {
                out[r] = fused(&data[r * DIM..(r + 1) * DIM], &query);
            }
        },
        &base,
    );
}
