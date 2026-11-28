pub mod bench;
pub mod daemon;
pub mod eval;
pub mod fulltext;
pub mod ingest;
pub mod model;
pub mod names;
pub mod search;
pub mod setup;
pub mod snapshot;
pub mod store;
pub mod tui;
pub mod walk;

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
/// Symmetric per-vector int8 codes: `x ≈ code * scale`.
pub fn quantize(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs()));
    let scale = if max > 0. { max / 127. } else { 1. };
    (
        v.iter()
            .map(|x| (x / scale).round().clamp(-127., 127.) as i8)
            .collect(),
        scale,
    )
}
/// Integer dot product of int8 codes over the common length.
pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    let len = a.len().min(b.len());
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        // SAFETY: NEON is baseline on aarch64. Loads stay within `len`. Each i16
        // product is at most 127², and pairwise accumulation into i32 cannot overflow
        // for vectors shorter than 2^16 elements.
        unsafe {
            let (mut x0, mut x1) = (vdupq_n_s32(0), vdupq_n_s32(0));
            let mut i = 0;
            while i + 16 <= len {
                let p = vld1q_s8(a.as_ptr().add(i));
                let q = vld1q_s8(b.as_ptr().add(i));
                x0 = vpadalq_s16(x0, vmull_s8(vget_low_s8(p), vget_low_s8(q)));
                x1 = vpadalq_s16(x1, vmull_high_s8(p, q));
                i += 16;
            }
            vaddvq_s32(vaddq_s32(x0, x1))
                + a[i..len]
                    .iter()
                    .zip(&b[i..len])
                    .map(|(&x, &y)| i32::from(x) * i32::from(y))
                    .sum::<i32>()
        }
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        a[..len]
            .iter()
            .zip(&b[..len])
            .map(|(&x, &y)| i32::from(x) * i32::from(y))
            .sum()
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn int8_dot_matches_reference_and_approximates_f32() {
        for n in [0, 1, 15, 16, 17, 383, 384] {
            let a: Vec<i8> = (0..n).map(|i| (i * 37 % 255 - 127) as i8).collect();
            let b: Vec<i8> = (0..n).map(|i| (i * 91 % 255 - 127) as i8).collect();
            let expected: i32 = a.iter().zip(&b).map(|(&x, &y)| x as i32 * y as i32).sum();
            assert_eq!(super::dot_i8(&a, &b), expected);
        }
        let a: Vec<f32> = (0..384)
            .map(|i| ((i * 37 % 97) as f32 / 97. - 0.5) / 10.)
            .collect();
        let b: Vec<f32> = (0..384)
            .map(|i| ((i * 13 % 89) as f32 / 89. - 0.5) / 10.)
            .collect();
        let ((qa, sa), (qb, sb)) = (super::quantize(&a), super::quantize(&b));
        let approx = super::dot_i8(&qa, &qb) as f32 * sa * sb;
        assert!((approx - super::dot(&a, &b)).abs() < 2e-3);
    }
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
