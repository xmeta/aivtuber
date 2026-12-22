//! The source-filter head's signal processing: the pulse train, the per-frame filters (STFT, response
//! from a cepstrum, inverse STFT), the edge gain and the noise.
use std::f64::consts::PI;

use crate::base::fastmath::exp;

use crate::tts::fastmath::sin_cos;

const PHASE_STEPS: i64 = 1 << 24;

pub struct Fft {
    size: usize,
    /// The twiddles of each stage (span 2, 4, ..., size), contiguous so the butterflies become SIMD.
    stages: Vec<(Vec<f32>, Vec<f32>)>,
    reversed: Vec<u32>,
    window: Vec<f32>,
}

impl Fft {
    pub fn new(size: usize) -> Self {
        let bits = size.trailing_zeros();
        let stages = (1..=bits).map(|stage| {
            let span = 1usize << stage;
            let angle = |k: usize| -2.0 * PI * k as f64 / span as f64;
            ((0..span / 2).map(|k| angle(k).cos() as f32).collect(), (0..span / 2).map(|k| angle(k).sin() as f32).collect())
        }).collect();
        Fft {
            size,
            stages,
            reversed: (0..size as u32).map(|i| i.reverse_bits() >> (32 - bits)).collect(),
            // torch.hann_window (periodic)
            window: (0..size).map(|n| (0.5 - 0.5 * (2.0 * PI * n as f64 / size as f64).cos()) as f32).collect(),
        }
    }

    /// In-place forward transform.
    pub fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = self.size;
        for i in 0..n {
            let j = self.reversed[i] as usize;
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        for (cos, sin) in &self.stages {
            let half = cos.len();
            for (re, im) in re[..n].chunks_exact_mut(2 * half).zip(im[..n].chunks_exact_mut(2 * half)) {
                let (re_a, re_b) = re.split_at_mut(half);
                let (im_a, im_b) = im.split_at_mut(half);
                for k in 0..half {
                    let (c, s) = (cos[k], sin[k]);
                    let x = re_b[k] * c - im_b[k] * s;
                    let y = re_b[k] * s + im_b[k] * c;
                    re_b[k] = re_a[k] - x;
                    im_b[k] = im_a[k] - y;
                    re_a[k] += x;
                    im_a[k] += y;
                }
            }
        }
    }
}

/// `source` filtered frame by frame: frame f (centred on sample f * hop) is multiplied in the STFT by
/// exp(FFT(cepstrum)), with `cepstrum(f, buffer)` filling the coefficients and `phase(f, k)` an extra
/// rotation per bin; then overlap-added with the window and normalized by its squared sum.
#[allow(clippy::needless_range_loop)]
pub fn filter(source: &[f32], fft: &Fft, hop: usize, frames: usize, mut cepstrum: impl FnMut(usize, &mut [f32]),
              phase: Option<&dyn Fn(usize, usize) -> f32>) -> Vec<f32> {
    let size = fft.size;
    let half = size / 2;
    let (mut re, mut im, mut cr, mut ci) = (vec![0f32; size], vec![0f32; size], vec![0f32; size], vec![0f32; size]);
    let mut sum = vec![0f32; frames * hop + size];
    let mut weight = vec![0f32; frames * hop + size];
    for f in 0..frames {
        let first = (f * hop) as isize - half as isize;
        for n in 0..size {
            let at = first + n as isize;
            re[n] = if at >= 0 && (at as usize) < source.len() { source[at as usize] * fft.window[n] } else { 0.0 };
        }
        im.fill(0.0);
        fft.run(&mut re, &mut im);
        cr.fill(0.0);
        ci.fill(0.0);
        cepstrum(f, &mut cr);
        fft.run(&mut cr, &mut ci);
        if let Some(p) = phase {
            for (k, angle) in ci[..=half].iter_mut().enumerate() {
                *angle += p(f, k);
            }
        }
        for k in 0..=half {
            let gain = exp(cr[k].clamp(-14.0, 6.0));
            let (s, c) = sin_cos(ci[k]);
            let (c, s) = (gain * c, gain * s);
            let (a, b) = (re[k], im[k]);
            re[k] = a * c - b * s;
            im[k] = -(a * s + b * c);
        }
        for k in 1..half {
            re[size - k] = re[k];
            im[size - k] = -im[k];
        }
        fft.run(&mut re, &mut im);
        let scale = 1.0 / size as f32;
        for n in 0..size {
            sum[f * hop + n] += re[n] * scale * fft.window[n];
            weight[f * hop + n] += fft.window[n] * fft.window[n];
        }
    }
    (0..source.len()).map(|n| sum[n + half] / weight[n + half]).collect()
}

/// model.pulse_train: a band-limited pulse train with unit power, the frequency interpolated between
/// frames in the log domain, the phase carried across frames in 24-bit fractions of a cycle.
pub fn pulse_train(f0: &[f32], sample_rate: f32, hop: usize, limit: f32) -> Vec<f32> {
    let frames = f0.len();
    let knots: Vec<f32> = (0..=frames).map(|i| f0[i.min(frames - 1)].max(1.0).ln()).collect();
    let two_pi = (2.0 * PI) as f32;
    let top = limit * sample_rate;
    let mut out = Vec::with_capacity(frames * hop);
    let mut carried: i64 = 0;
    for t in 0..frames {
        let start = carried.rem_euclid(PHASE_STEPS) as f32 / PHASE_STEPS as f32;
        // The cycles within the frame are added in f64 and each sum rounded to f32, as PyTorch's cumsum does on the CPU.
        // Added in f32, a steady F0 put each frame's end 20 to 84 of 2^24 steps off PyTorch's, the same way every frame,
        // and the audio of a monotone fell from 56 to 35 dB SNR between its first and last quarter (2026-11-24).
        let mut sum = 0f64;
        let mut within = 0f32;
        for j in 0..hop {
            let ramp = j as f32 / hop as f32;
            let frequency = exp(knots[t] * (1.0 - ramp) + knots[t + 1] * ramp);
            sum += f64::from(frequency / sample_rate);
            within = sum as f32;
            let cycles = within + start;
            let theta = two_pi * (cycles - cycles.floor());
            let harmonics = (top / frequency).max(1.0);
            let whole = harmonics.floor();
            let below = 2.0 * sin_cos(theta / 2.0).0;
            let peak = sin_cos((whole + 0.5) * theta).0 / below - 0.5;
            let core = if below.abs() < 1e-6 { whole } else { peak };
            out.push((core + (harmonics - whole) * sin_cos((whole + 1.0) * theta).1) * (2.0 / harmonics).sqrt());
        }
        carried += ((within - within.floor()) * PHASE_STEPS as f32).round_ties_even() as i64;
    }
    out
}

/// model.edge_gain for one utterance: silence in the first quarter of the leading edge token's frames
/// and a raised-cosine rise in its second, the mirror image at the end.
pub fn edge_gain(audio: &mut [f32], lead: usize, trail: usize, hop: usize) {
    let quarter_lead = (lead * hop) as f32 / 4.0;
    let quarter_trail = (trail * hop) as f32 / 4.0;
    let end = audio.len() as f32;
    let rise = |x: f32| 0.5 - 0.5 * (std::f32::consts::PI * x.clamp(0.0, 1.0)).cos();
    for (n, v) in audio.iter_mut().enumerate() {
        let position = n as f32;
        let up = if quarter_lead > 0.0 { (position - quarter_lead) / quarter_lead.max(1.0) } else { 1.0 };
        let down = if quarter_trail > 0.0 { (end - quarter_trail - position) / quarter_trail.max(1.0) } else { end - position };
        *v *= rise(up) * rise(down);
    }
}

/// Standard normal noise from a small counter-based generator (not PyTorch's).
pub fn gaussian(count: usize, seed: u32) -> Vec<f32> {
    let mut state = seed.wrapping_add(0x9E37_79B9);
    let mut uniform = || {
        state = state.wrapping_add(0x6D2B_79F5);
        let mut z = (state ^ (state >> 15)).wrapping_mul(state | 1);
        z ^= z.wrapping_add((z ^ (z >> 7)).wrapping_mul(z | 61));
        (z ^ (z >> 14)) as f64 / 4_294_967_296.0
    };
    let mut out = Vec::with_capacity(count + 1);
    while out.len() < count {
        let radius = (-2.0 * (1.0 - uniform()).ln()).sqrt();
        let angle = 2.0 * PI * uniform();
        out.push((radius * angle.cos()) as f32);
        out.push((radius * angle.sin()) as f32);
    }
    out.truncate(count);
    out
}

/// model.phase_field: white noise [steps + 2 * smooth, bins] smoothed over time with a unit-norm Hann
/// kernel, scaled by `depth` and ramped in from `start` to `full` Hz; returns [steps, bins].
#[allow(clippy::too_many_arguments)]
pub fn phase_field(white: &[f32], bins: usize, smooth: usize, depth: f32, start: f32, full: f32, sample_rate: f32, fft_size: usize) -> Vec<f32> {
    let width = 2 * smooth + 1;
    let kernel: Vec<f64> = (1..=width).map(|n| 0.5 - 0.5 * (2.0 * PI * n as f64 / (width + 2) as f64).cos()).collect();
    let norm = kernel.iter().map(|k| k * k).sum::<f64>().sqrt();
    let kernel: Vec<f32> = kernel.iter().map(|k| (k / norm) as f32).collect();
    let steps = white.len() / bins - (width - 1);
    let ramp: Vec<f32> = (0..bins).map(|k| ((k as f32 * (sample_rate / fft_size as f32) - start) / (full - start)).clamp(0.0, 1.0)).collect();
    let mut out = vec![0f32; steps * bins];
    for s in 0..steps {
        for (j, weight) in kernel.iter().enumerate() {
            for k in 0..bins {
                out[s * bins + k] += weight * white[(s + j) * bins + k];
            }
        }
        for k in 0..bins {
            out[s * bins + k] *= depth * ramp[k];
        }
    }
    out
}
