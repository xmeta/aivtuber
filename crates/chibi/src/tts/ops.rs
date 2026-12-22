//! Convolutions along rows and the attention's softmax, over row-major [rows, width] arrays.
use crate::base::linear::{accumulate, row_of};
use crate::base::weights::Weights;

/// A [rows, columns] float32 matrix as [columns, rows].
pub fn transposed(m: &[f32], rows: usize, columns: usize) -> Vec<f32> {
    let mut out = vec![0f32; m.len()];
    for r in 0..rows {
        for c in 0..columns {
            out[c * rows + r] = m[r * columns + c];
        }
    }
    out
}

/// A convolution's [outputs, (tap, input)] matrix as `convolve` reads it, [taps, inputs, outputs] in float32.
pub fn kernels(w: &Weights, outputs: usize, taps: usize, inputs: usize) -> Vec<f32> {
    let mut out = vec![0f32; taps * inputs * outputs];
    let mut line = vec![0f32; taps * inputs];
    for o in 0..outputs {
        row_of(w, o, taps * inputs, &mut line);
        for (j, v) in line.iter().enumerate() {
            out[j * outputs + o] = *v;
        }
    }
    out
}

/// Depthwise convolution along rows with w[taps, channels], zero padded to keep the length.
pub fn depthwise(x: &[f32], w: &[f32], bias: &[f32], rows: usize, channels: usize, taps: usize) -> Vec<f32> {
    let reach = taps / 2;
    let mut y = Vec::with_capacity(rows * channels);
    for _ in 0..rows {
        y.extend_from_slice(bias);
    }
    for (k, wk) in w.chunks_exact(channels).enumerate() {
        for t in 0..rows {
            let Some(s) = (t + k).checked_sub(reach).filter(|s| *s < rows) else { continue };
            let (ys, xs) = (&mut y[t * channels..(t + 1) * channels], &x[s * channels..(s + 1) * channels]);
            for ((yv, xv), wv) in ys.iter_mut().zip(xs).zip(wk) {
                *yv += xv * wv;
            }
        }
    }
    y
}

/// Convolution along rows with w[taps, inputs, outputs], zero padded to keep the length. It makes one product per tap, not
/// one over patches of all taps: the relaxed SIMD build fuses a multiply and an add only inside whole blocks of four rows,
/// and patches would put rows in other blocks than these products do, which can change the values in the last bit and, on
/// a rounding edge, a duration.
pub fn convolve(x: &[f32], w: &[f32], bias: &[f32], rows: usize, inputs: usize, outputs: usize, taps: usize) -> Vec<f32> {
    let reach = taps / 2;
    let mut y = Vec::with_capacity(rows * outputs);
    for _ in 0..rows {
        y.extend_from_slice(bias);
    }
    for (k, wk) in w.chunks_exact(inputs * outputs).enumerate() {
        // Output row t reads input row t + k - reach.
        let (first_out, first_in) = if k < reach { (reach - k, 0) } else { (0, k - reach) };
        let count = rows.saturating_sub(first_out.max(first_in));
        if count > 0 {
            accumulate(&x[first_in * inputs..], wk, count, inputs, outputs, &mut y[first_out * outputs..]);
        }
    }
    y
}

/// exp(x) for x <= 0, within about 2 ulp and without branches.
#[inline(always)]
fn exp_negative(x: f32) -> f32 {
    let x = x.max(-87.0);
    let n = (x * std::f32::consts::LOG2_E).round_ties_even();
    let r = x - n * 0.693_145_75 - n * 1.428_606_8e-6;
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (0.166_666_67 + r * (0.041_666_42 + r * (0.008_333_45 + r * 0.001_391_7)))));
    p * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn exp_negative4(x: core::arch::wasm32::v128) -> core::arch::wasm32::v128 {
    use core::arch::wasm32::*;
    let x = f32x4_max(x, f32x4_splat(-87.0));
    let n = f32x4_nearest(f32x4_mul(x, f32x4_splat(std::f32::consts::LOG2_E)));
    let r = f32x4_sub(f32x4_sub(x, f32x4_mul(n, f32x4_splat(0.693_145_75))), f32x4_mul(n, f32x4_splat(1.428_606_8e-6)));
    let mut p = f32x4_splat(0.001_391_7);
    for c in [0.008_333_45, 0.041_666_42, 0.166_666_67, 0.5, 1.0, 1.0] {
        p = f32x4_add(f32x4_mul(p, r), f32x4_splat(c));
    }
    let scale = i32x4_shl(i32x4_add(i32x4_trunc_sat_f32x4(n), i32x4_splat(127)), 23);
    f32x4_mul(p, scale)
}

/// The softmax of row · scale, in place. Unlike crate::base::ops::softmax, the SIMD build divides the values past the
/// last whole group of four by the sum instead of multiplying them by its inverse, which can differ in the last bit.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub fn softmax(row: &mut [f32], scale: f32) {
    use core::arch::wasm32::*;
    let lanes = row.len() / 4 * 4;
    let p = row.as_mut_ptr();
    unsafe {
        let mut top = f32x4_splat(f32::NEG_INFINITY);
        for i in (0..lanes).step_by(4) {
            top = f32x4_pmax(top, v128_load(p.add(i).cast()));
        }
        let mut most = [0f32; 4];
        v128_store(most.as_mut_ptr().cast(), top);
        let top = row[lanes..].iter().copied().chain(most).fold(f32::NEG_INFINITY, f32::max);
        let (shift, factor) = (f32x4_splat(top), f32x4_splat(scale));
        let mut sum = f32x4_splat(0.0);
        for i in (0..lanes).step_by(4) {
            let e = exp_negative4(f32x4_mul(f32x4_sub(v128_load(p.add(i).cast()), shift), factor));
            v128_store(p.add(i).cast(), e);
            sum = f32x4_add(sum, e);
        }
        let mut parts = [0f32; 4];
        v128_store(parts.as_mut_ptr().cast(), sum);
        let mut total: f32 = parts.iter().sum();
        for v in row[lanes..].iter_mut() {
            *v = exp_negative((*v - top) * scale);
            total += *v;
        }
        let inverse = f32x4_splat(1.0 / total);
        for i in (0..lanes).step_by(4) {
            v128_store(p.add(i).cast(), f32x4_mul(v128_load(p.add(i).cast()), inverse));
        }
        for v in row[lanes..].iter_mut() {
            *v /= total;
        }
    }
}

/// The softmax of row · scale, in place.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
pub fn softmax(row: &mut [f32], scale: f32) {
    let top = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut total = 0.0;
    for v in row.iter_mut() {
        *v = exp_negative((*v - top) * scale);
        total += *v;
    }
    let inverse = 1.0 / total;
    for v in row.iter_mut() {
        *v *= inverse;
    }
}
