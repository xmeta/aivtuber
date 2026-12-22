//! Matrix products over row-major arrays. Weights are read as stored and expanded sixteen output columns at a time into a tile
//! that every row of the input uses. Each output adds its inputs in input order, so the result is the same whatever the
//! weights' storage or layout.
use crate::base::weights::Weights;

const ROWS: usize = 4;
const COLUMNS: usize = 16;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[allow(clippy::too_many_arguments)]
unsafe fn block(x: &[f32], xs: usize, w: &[f32], stride: usize, column: usize, r: usize, o: usize, inputs: usize, outputs: usize,
                y: &mut [f32]) {
    use core::arch::wasm32::*;
    unsafe {
        let yp = y.as_mut_ptr();
        let mut acc = [[f32x4_splat(0.0); 4]; ROWS];
        for (a, row) in acc.iter_mut().enumerate() {
            for (v, lane) in row.iter_mut().enumerate() {
                *lane = v128_load(yp.add((r + a) * outputs + o + 4 * v).cast());
            }
        }
        let (xp, wp) = (x.as_ptr(), w.as_ptr());
        for i in 0..inputs {
            let at = wp.add(i * stride + column);
            let ws = [v128_load(at.cast()), v128_load(at.add(4).cast()), v128_load(at.add(8).cast()), v128_load(at.add(12).cast())];
            for (a, row) in acc.iter_mut().enumerate() {
                let xv = f32x4_splat(*xp.add((r + a) * xs + i));
                for v in 0..4 {
                    #[cfg(target_feature = "relaxed-simd")]
                    {
                        row[v] = f32x4_relaxed_madd(xv, ws[v], row[v]);
                    }
                    #[cfg(not(target_feature = "relaxed-simd"))]
                    {
                        row[v] = f32x4_add(row[v], f32x4_mul(xv, ws[v]));
                    }
                }
            }
        }
        for (a, row) in acc.iter().enumerate() {
            for (v, lane) in row.iter().enumerate() {
                v128_store(yp.add((r + a) * outputs + o + 4 * v).cast(), *lane);
            }
        }
    }
}

/// y[rows, o..o + width] += x[rows, inputs] · w, where row r of x starts at `x[r * xs]` and the weight of input i for output
/// o + j is `w[i * stride + column + j]`.
#[allow(clippy::too_many_arguments)]
fn columns(x: &[f32], xs: usize, w: &[f32], stride: usize, column: usize, rows: usize, inputs: usize, outputs: usize, o: usize,
           width: usize, y: &mut [f32]) {
    let mut r = 0;
    while r < rows {
        let block = (rows - r).min(ROWS);
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if block == ROWS && width == COLUMNS {
            assert!(w.len() >= (inputs - 1) * stride + column + COLUMNS);
            unsafe { self::block(x, xs, w, stride, column, r, o, inputs, outputs, y) };
            r += ROWS;
            continue;
        }
        if block == ROWS && width == COLUMNS {
            let xr: [&[f32]; ROWS] = std::array::from_fn(|a| &x[(r + a) * xs..(r + a) * xs + inputs]);
            let mut sums = [[0f32; COLUMNS]; ROWS];
            for (a, sum) in sums.iter_mut().enumerate() {
                sum.copy_from_slice(&y[(r + a) * outputs + o..(r + a) * outputs + o + COLUMNS]);
            }
            for i in 0..inputs {
                let wv: &[f32; COLUMNS] = w[i * stride + column..i * stride + column + COLUMNS].try_into().unwrap();
                for a in 0..ROWS {
                    let xv = xr[a][i];
                    for j in 0..COLUMNS {
                        sums[a][j] += xv * wv[j];
                    }
                }
            }
            for (a, sum) in sums.iter().enumerate() {
                y[(r + a) * outputs + o..(r + a) * outputs + o + COLUMNS].copy_from_slice(sum);
            }
        } else {
            for a in 0..block {
                let xr = &x[(r + a) * xs..(r + a) * xs + inputs];
                let ys = &mut y[(r + a) * outputs + o..(r + a) * outputs + o + width];
                for (i, &xv) in xr.iter().enumerate() {
                    for (yv, wv) in ys.iter_mut().zip(&w[i * stride + column..i * stride + column + width]) {
                        *yv += xv * wv;
                    }
                }
            }
        }
        r += ROWS;
    }
}

/// y[rows, outputs] += x[rows, inputs] · w[inputs, outputs].
pub fn accumulate(x: &[f32], w: &[f32], rows: usize, inputs: usize, outputs: usize, y: &mut [f32]) {
    assert!(x.len() >= rows * inputs && w.len() >= inputs * outputs && y.len() >= rows * outputs);
    let mut o = 0;
    while o < outputs {
        let width = (outputs - o).min(COLUMNS);
        columns(x, inputs, w, outputs, o, rows, inputs, outputs, o, width, y);
        o += COLUMNS;
    }
}

fn repeated(bias: Option<&[f32]>, rows: usize, outputs: usize) -> Vec<f32> {
    match bias {
        Some(b) => {
            let mut y = Vec::with_capacity(rows * outputs);
            for _ in 0..rows {
                y.extend_from_slice(b);
            }
            y
        }
        None => vec![0f32; rows * outputs],
    }
}

/// Inputs per tile: 256 inputs by 16 outputs (16 KB) stay in the first-level cache while the tile is filled and used. One
/// tile over all the inputs made a one-row product, such as a language model's step, about 1.5 times as slow (2026-11-24).
const SPAN: usize = 256;

/// tile[i * 16 + j] = lines[j * span + i] for the 16 rows j and the inputs i < n, n a multiple of 4, moved four by four.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn transposed(lines: &[f32], span: usize, n: usize, tile: &mut [f32]) {
    use core::arch::wasm32::*;
    assert!(lines.len() >= COLUMNS * span && tile.len() >= n * COLUMNS && n % 4 == 0 && n <= span);
    unsafe {
        let (lp, tp) = (lines.as_ptr(), tile.as_mut_ptr());
        for j in (0..COLUMNS).step_by(4) {
            for i in (0..n).step_by(4) {
                let r0 = v128_load(lp.add(j * span + i).cast());
                let r1 = v128_load(lp.add((j + 1) * span + i).cast());
                let r2 = v128_load(lp.add((j + 2) * span + i).cast());
                let r3 = v128_load(lp.add((j + 3) * span + i).cast());
                let (a, b) = (i32x4_shuffle::<0, 4, 1, 5>(r0, r1), i32x4_shuffle::<2, 6, 3, 7>(r0, r1));
                let (c, d) = (i32x4_shuffle::<0, 4, 1, 5>(r2, r3), i32x4_shuffle::<2, 6, 3, 7>(r2, r3));
                v128_store(tp.add(i * COLUMNS + j).cast(), i32x4_shuffle::<0, 1, 4, 5>(a, c));
                v128_store(tp.add((i + 1) * COLUMNS + j).cast(), i32x4_shuffle::<2, 3, 6, 7>(a, c));
                v128_store(tp.add((i + 2) * COLUMNS + j).cast(), i32x4_shuffle::<0, 1, 4, 5>(b, d));
                v128_store(tp.add((i + 3) * COLUMNS + j).cast(), i32x4_shuffle::<2, 3, 6, 7>(b, d));
            }
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn transposed(lines: &[f32], span: usize, n: usize, tile: &mut [f32]) {
    for j in 0..COLUMNS {
        for i in 0..n {
            tile[i * COLUMNS + j] = lines[j * span + i];
        }
    }
}

/// x[rows, inputs] · w[outputs, inputs]ᵀ + bias. The inputs go through in spans; y holds each output's sum between spans, so
/// each output still adds its inputs in input order.
pub fn linear_rows(x: &[f32], w: &Weights, bias: Option<&[f32]>, rows: usize, inputs: usize, outputs: usize) -> Vec<f32> {
    assert!(x.len() >= rows * inputs);
    let mut y = repeated(bias, rows, outputs);
    let span = SPAN.min(inputs);
    let mut tile = vec![0f32; span * COLUMNS];
    let mut lines = vec![0f32; COLUMNS * span];
    let mut o = 0;
    while o < outputs {
        let width = (outputs - o).min(COLUMNS);
        let mut i0 = 0;
        while i0 < inputs {
            let n = (inputs - i0).min(span);
            for j in 0..width {
                let start = (o + j) * inputs + i0;
                let line = &mut lines[j * span..j * span + n];
                if start.is_multiple_of(COLUMNS) && n.is_multiple_of(COLUMNS) {
                    for k in (0..n).step_by(COLUMNS) {
                        w.values16(start + k, &mut line[k..]);
                    }
                } else {
                    w.values(start, n, line);
                }
            }
            if width == COLUMNS && n.is_multiple_of(4) {
                transposed(&lines, span, n, &mut tile);
            } else {
                for j in 0..width {
                    for i in 0..n {
                        tile[i * COLUMNS + j] = lines[j * span + i];
                    }
                }
            }
            columns(&x[i0..], inputs, &tile, COLUMNS, 0, rows, n, outputs, o, width, &mut y);
            i0 += n;
        }
        o += COLUMNS;
    }
    y
}

/// Row `row` of a [rows, width] matrix.
pub fn row_of(w: &Weights, row: usize, width: usize, out: &mut [f32]) {
    if width.is_multiple_of(COLUMNS) {
        for k in (0..width).step_by(COLUMNS) {
            w.values16(row * width + k, &mut out[k..]);
        }
    } else {
        w.values(row * width, width, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixed pseudo-random sequence in -1..1.
    fn values(count: usize, seed: u64) -> Vec<f32> {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        (0..count).map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 40) as f32 / (1u64 << 23) as f32 - 1.0
        }).collect()
    }

    /// linear_rows on a matrix kept [outputs, inputs] must give, bit for bit, what accumulate gives on the same values kept
    /// [inputs, outputs]: both add each output's inputs in input order, whatever the spans and the tile.
    fn same_as_columns(w: &Weights, rows: usize, inputs: usize, outputs: usize) {
        let x = values(rows * inputs, 7);
        let bias = values(outputs, 11);
        let mut dense = vec![0f32; outputs * inputs];
        w.values(0, outputs * inputs, &mut dense);
        let mut by_inputs = vec![0f32; inputs * outputs];
        for o in 0..outputs {
            for i in 0..inputs {
                by_inputs[i * outputs + o] = dense[o * inputs + i];
            }
        }
        let mut want = repeated(Some(&bias), rows, outputs);
        accumulate(&x, &by_inputs, rows, inputs, outputs, &mut want);
        let got = linear_rows(&x, w, Some(&bias), rows, inputs, outputs);
        assert!(got.iter().zip(&want).all(|(a, b)| a.to_bits() == b.to_bits()), "{rows} x {inputs} -> {outputs}");
    }

    #[test]
    fn rows_add_inputs_in_order_for_float32() {
        for (rows, inputs, outputs) in [(1, 2048, 512), (3, 1152, 128), (5, 300, 37), (4, 3, 192), (1, 256, 16)] {
            let w = values(outputs * inputs, 3);
            same_as_columns(&Weights::F32(&w), rows, inputs, outputs);
        }
    }

    #[test]
    fn rows_add_inputs_in_order_for_q8_0() {
        for (rows, inputs, outputs) in [(1, 2048, 512), (6, 576, 128)] {
            let blocks = outputs * inputs / 32;
            let q = values(blocks * 32, 5);
            let mut raw = Vec::with_capacity(blocks * 34);
            for b in 0..blocks {
                raw.extend_from_slice(&[0x00, 0x24]);     // a float16 scale of 0.015625
                raw.extend(q[b * 32..(b + 1) * 32].iter().map(|v| ((v * 127.0) as i8) as u8));
            }
            same_as_columns(&Weights::Q8(&raw), rows, inputs, outputs);
        }
    }
}
