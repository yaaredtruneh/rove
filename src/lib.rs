pub mod bench;
pub mod daemon;
pub mod eval;
pub mod ingest;
pub mod model;
pub mod search;
pub mod store;
pub mod tui;

/// Dot product over the common slice length. Four independent NEON accumulators
/// avoid the serial floating-point reduction that dominated the measured exact scan.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    let len = a.len().min(b.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // SAFETY: NEON is baseline on our aarch64 targets. Each iteration loads
        // 16 elements from both slices only while those elements are in bounds.
        unsafe {
            let (mut x0, mut x1, mut x2, mut x3) = (
                vdupq_n_f32(0.),
                vdupq_n_f32(0.),
                vdupq_n_f32(0.),
                vdupq_n_f32(0.),
            );
            let mut i = 0;
            while i + 16 <= len {
                x0 = vfmaq_f32(
                    x0,
                    vld1q_f32(a.as_ptr().add(i)),
                    vld1q_f32(b.as_ptr().add(i)),
                );
                x1 = vfmaq_f32(
                    x1,
                    vld1q_f32(a.as_ptr().add(i + 4)),
                    vld1q_f32(b.as_ptr().add(i + 4)),
                );
                x2 = vfmaq_f32(
                    x2,
                    vld1q_f32(a.as_ptr().add(i + 8)),
                    vld1q_f32(b.as_ptr().add(i + 8)),
                );
                x3 = vfmaq_f32(
                    x3,
                    vld1q_f32(a.as_ptr().add(i + 12)),
                    vld1q_f32(b.as_ptr().add(i + 12)),
                );
                i += 16;
            }
            vaddvq_f32(vaddq_f32(vaddq_f32(x0, x1), vaddq_f32(x2, x3)))
                + a[i..len]
                    .iter()
                    .zip(&b[i..len])
                    .map(|(x, y)| x * y)
                    .sum::<f32>()
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        a[..len].iter().zip(&b[..len]).map(|(x, y)| x * y).sum()
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn dot_matches_reference_including_tails_and_unequal_lengths() {
        for n in [0, 1, 3, 15, 16, 17, 31, 32, 383, 384, 385, 1024] {
            let a: Vec<_> = (0..n).map(|i| (i * 37 % 97) as f32 / 97. - 0.5).collect();
            let b: Vec<_> = (0..n + 3)
                .map(|i| (i * 13 % 89) as f32 / 89. - 0.5)
                .collect();
            let expected: f64 = a
                .iter()
                .zip(&b)
                .map(|(&x, &y)| f64::from(x) * f64::from(y))
                .sum();
            assert!(
                (f64::from(super::dot(&a, &b)) - expected).abs() < 1e-5 * expected.abs().max(1.)
            );
            assert!(
                (f64::from(super::dot(&b, &a)) - expected).abs() < 1e-5 * expected.abs().max(1.)
            );
        }
    }
}
