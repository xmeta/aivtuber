//! ChibiTTS.synthesize for one utterance, on the weights of a layout-2 GGUF from reference/tts/convert.py.
use crate::base::gguf::{Gguf, shape_text};
use crate::base::linear::{accumulate, linear_rows};
use crate::base::ops::{gelu, layer_norm};
use crate::base::weights::Weights;

use crate::tts::config::Config;
use crate::tts::layout;
use crate::tts::ops::{convolve, depthwise, kernels, softmax, transposed};
use crate::tts::signal::{Fft, edge_gain, filter, gaussian, phase_field, pulse_train};

/// Taps of the duration predictor's convolutions.
const TAPS: usize = 3;

struct Linear<'a> {
    w: Weights<'a>,
    b: &'a [f32],
    inputs: usize,
    outputs: usize,
}

impl Linear<'_> {
    fn apply(&self, x: &[f32], rows: usize) -> Vec<f32> {
        linear_rows(x, &self.w, Some(self.b), rows, self.inputs, self.outputs)
    }
}

struct Norm<'a> {
    w: &'a [f32],
    b: &'a [f32],
}

struct Block<'a> {
    norm1: Norm<'a>,
    qkv: Linear<'a>,
    out: Linear<'a>,
    norm2: Norm<'a>,
    /// [taps, channels], turned from the file's [channels, taps] when the model is read.
    depthwise: (Vec<f32>, &'a [f32]),
    expand: Linear<'a>,
    project: Linear<'a>,
}

struct Stack<'a> {
    blocks: Vec<Block<'a>>,
    norm: Norm<'a>,
}

/// A convolution along rows, [outputs, (tap, input)] in the file.
struct Conv<'a> {
    w: Weights<'a>,
    b: &'a [f32],
    inputs: usize,
    outputs: usize,
}

pub struct Model<'a> {
    pub config: Config,
    tokens: Weights<'a>,
    stress: Weights<'a>,
    voices: Weights<'a>,
    frame_voices: Weights<'a>,
    encoder: Stack<'a>,
    duration: (Conv<'a>, Norm<'a>, Conv<'a>, Norm<'a>, Linear<'a>),
    frame_position: Linear<'a>,
    prosody_stack: Stack<'a>,
    prosody_head: Linear<'a>,
    prosody_projection: Linear<'a>,
    acoustic_stack: Stack<'a>,
    harmonic: Linear<'a>,
    noise: Linear<'a>,
    synth_fft: Fft,
    noise_fft: Fft,
}

pub struct Options {
    pub voice: usize,
    pub speed: f32,
    pub pitch_shift: f32,
    pub pitch_range: f32,
    pub seed: u32,
    // aivtuber patch: the synthesis stops between stages once this passes (see CANCELLED).
    pub deadline: Option<std::time::Instant>,
}

// aivtuber patch: the fixed error of a synthesis stopped by `Options::deadline`.
pub const CANCELLED: &str = "synthesis cancelled";

impl Options {
    fn expired(&self) -> Result<(), String> {
        match self.deadline {
            Some(at) if std::time::Instant::now() >= at => Err(CANCELLED.into()),
            _ => Ok(()),
        }
    }
}

pub struct Output {
    pub audio: Vec<f32>,
    /// The frames of each token.
    pub durations: Vec<usize>,
    /// Hz, one value a frame.
    pub f0: Vec<f32>,
}

/// The stages between the ids and the audio that `stages` records, for comparing with PyTorch's.
#[derive(Default)]
pub struct Stages {
    /// The encoder's output, [tokens, channels].
    pub hidden: Vec<f32>,
    /// The duration predictor's output, log(1 + frames) and the logit of a pause's presence, [tokens, 2].
    pub predicted: Vec<f32>,
    /// Each frame's log(F0 / reference), voicing logit and energy after the vowels' voicing and the pitch range, [frames, 3].
    pub prosody: Vec<f32>,
    /// The acoustic stack's output, which the source-filter head reads, [frames, channels].
    pub acoustic: Vec<f32>,
}

struct Tensors<'g, 'a> {
    g: &'g Gguf<'a>,
}

impl<'a> Tensors<'_, 'a> {
    fn stored(&self, name: &str, shape: &[usize]) -> Result<Weights<'a>, String> {
        let t = self.g.tensors.get(name).ok_or_else(|| format!("the model has no {name}"))?;
        if t.shape != shape {
            return Err(format!("{name} is {}, expected {}", shape_text(&t.shape), shape_text(shape)));
        }
        Ok(t.weights)
    }

    /// A tensor that every format keeps as float32 (biases, norms and kernels).
    fn get(&self, name: &str, shape: &[usize]) -> Result<&'a [f32], String> {
        self.stored(name, shape)?.as_f32().ok_or_else(|| format!("{name} is not stored as float32"))
    }

    /// A matrix stored as [outputs, inputs], and its bias.
    fn linear(&self, name: &str, inputs: usize, outputs: usize) -> Result<Linear<'a>, String> {
        Ok(Linear { w: self.stored(&format!("{name}.weight"), &[outputs, inputs])?, b: self.get(&format!("{name}.bias"), &[outputs])?, inputs, outputs })
    }

    fn norm(&self, name: &str, width: usize) -> Result<Norm<'a>, String> {
        Ok(Norm { w: self.get(&format!("{name}.weight"), &[width])?, b: self.get(&format!("{name}.bias"), &[width])? })
    }

    fn conv(&self, name: &str, inputs: usize, outputs: usize) -> Result<Conv<'a>, String> {
        Ok(Conv { w: self.stored(&format!("{name}.weight"), &[outputs, TAPS * inputs])?, b: self.get(&format!("{name}.bias"), &[outputs])?, inputs, outputs })
    }

    fn stack(&self, name: &str, layers: usize, c: &Config) -> Result<Stack<'a>, String> {
        let blocks = (0..layers).map(|k| {
            let at = format!("{name}.blocks.{k}");
            Ok(Block {
                norm1: self.norm(&format!("{at}.norm1"), c.channels)?,
                qkv: self.linear(&format!("{at}.attention.qkv"), c.channels, 3 * c.channels)?,
                out: self.linear(&format!("{at}.attention.out"), c.channels, c.channels)?,
                norm2: self.norm(&format!("{at}.norm2"), c.channels)?,
                depthwise: (transposed(self.get(&format!("{at}.depthwise.weight"), &[c.channels, c.kernel])?, c.channels, c.kernel),
                            self.get(&format!("{at}.depthwise.bias"), &[c.channels])?),
                expand: self.linear(&format!("{at}.expand"), c.channels, c.feedforward)?,
                project: self.linear(&format!("{at}.project"), c.feedforward, c.channels)?,
            })
        }).collect::<Result<Vec<_>, String>>()?;
        Ok(Stack { blocks, norm: self.norm(&format!("{name}.norm"), c.channels)? })
    }
}

impl<'a> Model<'a> {
    pub fn new(g: &Gguf<'a>) -> Result<Self, String> {
        g.require_layout(layout::ARCH, layout::LAYOUT)?;
        let c = Config::read(g)?;
        g.require_tensors(&layout::tensors(c.encoder_layers, c.prosody_layers, c.acoustic_layers))?;
        layout::require_fixed(g)?;
        let w = Tensors { g };
        let (channels, predictor, voices) = (c.channels, c.predictor, c.voices.len());
        Ok(Model {
            tokens: w.stored("tokens.weight", &[c.symbols.len(), channels])?,
            stress: w.stored("stress.weight", &[c.pitch_values, channels])?,
            voices: w.stored("voices.weight", &[voices, channels])?,
            frame_voices: w.stored("frame_voices.weight", &[voices, channels])?,
            encoder: w.stack("encoder", c.encoder_layers, &c)?,
            duration: (w.conv("duration.conv1", channels, predictor)?, w.norm("duration.norm1", predictor)?,
                       w.conv("duration.conv2", predictor, predictor)?, w.norm("duration.norm2", predictor)?,
                       w.linear("duration.out", predictor, 2)?),
            frame_position: w.linear("frame_position", 3, channels)?,
            prosody_stack: w.stack("prosody_stack", c.prosody_layers, &c)?,
            prosody_head: w.linear("prosody_head", channels, 3)?,
            prosody_projection: w.linear("prosody_projection", 3, channels)?,
            acoustic_stack: w.stack("acoustic_stack", c.acoustic_layers, &c)?,
            harmonic: w.linear("vocoder.harmonic", channels, c.cep_causal + c.cep_anti + c.hop / c.synth_hop)?,
            noise: w.linear("vocoder.noise", channels, c.noise_cep + c.hop / c.noise_hop)?,
            synth_fft: Fft::new(c.synth_fft),
            noise_fft: Fft::new(c.noise_fft),
            config: c,
        })
    }

    pub fn voices(&self) -> usize {
        self.config.voices.len()
    }

    fn attention(&self, x: &[f32], rows: usize, block: &Block, table: &(Vec<f32>, Vec<f32>)) -> Vec<f32> {
        let (channels, heads) = (self.config.channels, self.config.heads);
        let width = channels / heads;
        let qkv = block.qkv.apply(x, rows);
        let scale = 1.0 / (width as f32).sqrt();
        let mut mixed = vec![0f32; rows * channels];
        let (mut q, mut kt, mut v) = (vec![0f32; rows * width], vec![0f32; width * rows], vec![0f32; rows * width]);
        let mut scores = vec![0f32; rows * rows];
        for h in 0..heads {
            for t in 0..rows {
                let base = t * 3 * channels + h * width;
                for i in 0..width / 2 {
                    let (cos, sin) = (table.0[t * width / 2 + i], table.1[t * width / 2 + i]);
                    let (qa, qb) = (qkv[base + 2 * i], qkv[base + 2 * i + 1]);
                    let (ka, kb) = (qkv[base + channels + 2 * i], qkv[base + channels + 2 * i + 1]);
                    q[t * width + 2 * i] = qa * cos - qb * sin;
                    q[t * width + 2 * i + 1] = qa * sin + qb * cos;
                    kt[2 * i * rows + t] = ka * cos - kb * sin;
                    kt[(2 * i + 1) * rows + t] = ka * sin + kb * cos;
                }
                v[t * width..(t + 1) * width].copy_from_slice(&qkv[base + 2 * channels..base + 2 * channels + width]);
            }
            scores.fill(0.0);
            accumulate(&q, &kt, rows, width, rows, &mut scores);
            for row in scores.chunks_exact_mut(rows) {
                softmax(row, scale);
            }
            let mut out = vec![0f32; rows * width];
            accumulate(&scores, &v, rows, rows, width, &mut out);
            for t in 0..rows {
                mixed[t * channels + h * width..t * channels + (h + 1) * width].copy_from_slice(&out[t * width..(t + 1) * width]);
            }
        }
        block.out.apply(&mixed, rows)
    }

    fn stack(&self, stack: &Stack, mut x: Vec<f32>, rows: usize) -> Vec<f32> {
        let channels = self.config.channels;
        let width = channels / self.config.heads;
        // model.rotary_table, in float32 as PyTorch computes it.
        let mut table = (Vec::with_capacity(rows * width / 2), Vec::with_capacity(rows * width / 2));
        let inverse: Vec<f32> = (0..width / 2).map(|i| 1.0 / 10000f32.powf((2 * i) as f32 / width as f32)).collect();
        for t in 0..rows {
            for inv in &inverse {
                let angle = t as f32 * inv;
                table.0.push(angle.cos());
                table.1.push(angle.sin());
            }
        }
        for block in &stack.blocks {
            let mut y = x.clone();
            layer_norm(&mut y, block.norm1.w, block.norm1.b);
            for (a, b) in x.iter_mut().zip(self.attention(&y, rows, block, &table)) {
                *a += b;
            }
            let mut y = x.clone();
            layer_norm(&mut y, block.norm2.w, block.norm2.b);
            let near = depthwise(&y, &block.depthwise.0, block.depthwise.1, rows, channels, self.config.kernel);
            let mut wide = block.expand.apply(&near, rows);
            gelu(&mut wide);
            for (a, b) in x.iter_mut().zip(block.project.apply(&wide, rows)) {
                *a += b;
            }
        }
        layer_norm(&mut x, stack.norm.w, stack.norm.b);
        x
    }

    /// Speech for one utterance of token ids and pitch marks, edge tokens included. `noise` and `phase_white` replace the
    /// generated noise, for comparing with PyTorch.
    pub fn synthesize(&self, ids: &[usize], stress: &[usize], o: &Options, noise: Option<&[f32]>, phase_white: Option<&[f32]>) -> Result<Output, String> {
        self.run(ids, stress, o, noise, phase_white, None, None)
    }

    /// `synthesize` with its stages. Given `durations`, the frames take them in place of the predicted ones, so that the
    /// later stages can be compared with PyTorch's where a duration rounds otherwise; `predicted` stays the model's.
    pub fn stages(&self, ids: &[usize], stress: &[usize], o: &Options, noise: Option<&[f32]>, phase_white: Option<&[f32]>,
                  durations: Option<&[usize]>) -> Result<(Output, Stages), String> {
        let mut stages = Stages::default();
        let out = self.run(ids, stress, o, noise, phase_white, durations, Some(&mut stages))?;
        Ok((out, stages))
    }

    // Inlined into each caller, so that the wasm, which never records, keeps no recording: 784 bytes of its 177 KB
    // (2026-11-24).
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn run(&self, ids: &[usize], stress: &[usize], o: &Options, noise: Option<&[f32]>, phase_white: Option<&[f32]>,
           fixed: Option<&[usize]>, record: Option<&mut Stages>) -> Result<Output, String> {
        let c = &self.config;
        let (n, channels) = (ids.len(), c.channels);
        if n == 0 || n > c.max_tokens || stress.len() != n || o.voice >= self.voices() {
            return Err("expected 1 to max_tokens ids, as many pitch marks, and a known voice".into());
        }
        if ids.iter().any(|&i| i >= c.symbols.len()) || stress.iter().any(|&s| s >= c.pitch_values) {
            return Err("an id or a pitch mark is out of range".into());
        }
        if !(0.25..=4.0).contains(&o.speed) || !o.pitch_shift.is_finite() || !(0.0..=3.0).contains(&o.pitch_range) {
            return Err("speed must be between 0.25 and 4, pitch_shift finite and pitch_range between 0 and 3".into());
        }
        let mut x = vec![0f32; n * channels];
        let (mut token, mut pitch, mut voice) = (vec![0f32; channels], vec![0f32; channels], vec![0f32; channels]);
        self.voices.values(o.voice * channels, channels, &mut voice);
        for t in 0..n {
            self.tokens.values(ids[t] * channels, channels, &mut token);
            self.stress.values(stress[t] * channels, channels, &mut pitch);
            for i in 0..channels {
                x[t * channels + i] = token[i] + pitch[i] + voice[i];
            }
        }
        o.expired()?;
        let hidden = self.stack(&self.encoder, x, n);
        o.expired()?;
        let predicted = self.predict_durations(&hidden, n);
        let durations = match fixed {
            Some(given) if given.len() == n => given.to_vec(),
            Some(_) => return Err("expected a duration for each token".into()),
            None => self.durations(&predicted, ids, o.speed),
        };
        let frames: usize = durations.iter().sum();
        if frames == 0 || frames > c.max_frames {
            return Err("the utterance has no frames or more than max_frames: split the text".into());
        }
        let mut owner = Vec::with_capacity(frames);
        let mut place = Vec::with_capacity(frames * 3);
        for (t, &count) in durations.iter().enumerate() {
            for k in 0..count {
                owner.push(t);
                let relative = (k as f32 + 0.5) / count as f32;
                place.extend_from_slice(&[relative, 1.0 - relative, (count as f32).ln_1p() / 4.0]);
            }
        }
        let mut x = self.frame_position.apply(&place, frames);
        let mut frame_voice = vec![0f32; channels];
        self.frame_voices.values(o.voice * channels, channels, &mut frame_voice);
        for t in 0..frames {
            for i in 0..channels {
                x[t * channels + i] += hidden[owner[t] * channels + i] + frame_voice[i];
            }
        }
        // Each frame's log(F0 / reference), voicing and energy.
        o.expired()?;
        let melody = self.stack(&self.prosody_stack, x, frames);
        o.expired()?;
        let mut prosody = self.prosody_head.apply(&melody, frames);
        for t in 0..frames {
            if c.vowels[ids[owner[t]]] {
                prosody[3 * t + 1] = prosody[3 * t + 1].max(2.0);
            }
        }
        if o.pitch_range != 1.0 {
            let voiced: Vec<usize> = (0..frames).filter(|&t| prosody[3 * t + 1] > 0.0).collect();
            let mean = voiced.iter().map(|&t| prosody[3 * t]).sum::<f32>() / voiced.len().max(1) as f32;
            for t in 0..frames {
                prosody[3 * t] = mean + (prosody[3 * t] - mean) * o.pitch_range;
            }
        }
        let told: Vec<f32> = (0..frames).flat_map(|t| [prosody[3 * t].clamp(-2.0, 1.8), if prosody[3 * t + 1] > 0.0 { 1.0 } else { 0.0 },
                                                         prosody[3 * t + 2].clamp(-4.5, 3.0)]).collect();
        let f0: Vec<f32> = (0..frames).map(|t| (c.pitch_reference * (prosody[3 * t] + o.pitch_shift).exp()).clamp(c.f0_min, c.f0_max)).collect();
        let mut x = self.prosody_projection.apply(&told, frames);
        for (a, b) in x.iter_mut().zip(&melody) {
            *a += b;
        }
        o.expired()?;
        let acoustic = self.stack(&self.acoustic_stack, x, frames);
        o.expired()?;
        let mut audio = self.vocode(&acoustic, &f0, o, noise, phase_white)?;
        let lead = if c.edges[ids[0]] { durations[0] } else { 0 };
        let trail = if c.edges[ids[n - 1]] { durations[n - 1] } else { 0 };
        edge_gain(&mut audio, lead, trail, c.hop);
        if let Some(stages) = record {
            *stages = Stages { hidden, predicted, prosody, acoustic };
        }
        Ok(Output { audio, durations, f0 })
    }

    /// The duration predictor's output for each token: log(1 + frames) and the logit of a pause's presence.
    fn predict_durations(&self, hidden: &[f32], n: usize) -> Vec<f32> {
        let (conv1, norm1, conv2, norm2, out) = &self.duration;
        let mut d = convolve(hidden, &kernels(&conv1.w, conv1.outputs, TAPS, conv1.inputs), conv1.b, n, conv1.inputs, conv1.outputs, TAPS);
        gelu(&mut d);
        layer_norm(&mut d, norm1.w, norm1.b);
        let mut d = convolve(&d, &kernels(&conv2.w, conv2.outputs, TAPS, conv2.inputs), conv2.b, n, conv2.inputs, conv2.outputs, TAPS);
        gelu(&mut d);
        layer_norm(&mut d, norm2.w, norm2.b);
        out.apply(&d, n)
    }

    /// The frames of each token. A token that is neither a phone nor an edge is dropped unless the model keeps it.
    fn durations(&self, d: &[f32], ids: &[usize], speed: f32) -> Vec<usize> {
        let c = &self.config;
        (0..ids.len()).map(|t| {
            let frames = ((d[2 * t].clamp(0.0, 400f32.ln_1p()).exp_m1()) / speed).round_ties_even().max(1.0) as usize;
            if c.phones[ids[t]] || c.edges[ids[t]] || d[2 * t + 1] > 0.0 { frames } else { 0 }
        }).collect()
    }

    /// The source-filter head: a pulse train through each frame's harmonic filter, plus noise through its noise filter.
    fn vocode(&self, acoustic: &[f32], f0: &[f32], o: &Options, noise: Option<&[f32]>, phase_white: Option<&[f32]>) -> Result<Vec<f32>, String> {
        let c = &self.config;
        let frames = f0.len();
        let samples = frames * c.hop;
        let h = self.harmonic.apply(acoustic, frames);
        let (hw, h_steps, split) = (self.harmonic.outputs, c.hop / c.synth_hop, c.cep_causal + c.cep_anti);
        let lifter = |i: usize| if i == 0 { 2.0 } else { 1.0 / (1.0 + i as f32 / 4.0) };
        let harmonic_frames = h_steps * frames + 3;
        let field = match c.phase_noise.get(o.voice).copied().filter(|depth| *depth > 0.0) {
            Some(depth) => {
                let bins = c.synth_fft / 2 + 1;
                let rows = harmonic_frames + 2 * c.phase_smooth;
                let generated;
                let white = match phase_white {
                    Some(white) => white.get(..rows * bins).ok_or("the phase noise given is shorter than the utterance needs")?,
                    None => { generated = gaussian(rows * bins, o.seed.wrapping_add(104_729)); &generated[..] }
                };
                Some(phase_field(white, bins, c.phase_smooth, depth, c.phase_start, c.phase_full, c.sample_rate, c.synth_fft))
            }
            None => None,
        };
        let bins = c.synth_fft / 2 + 1;
        let rotate = field.as_ref().map(|f| move |frame: usize, k: usize| f[frame * bins + k]);
        let pulses = pulse_train(f0, c.sample_rate, c.hop, c.harmonic_limit);
        let voiced = filter(&pulses, &self.synth_fft, c.synth_hop, harmonic_frames, |f, cepstrum| {
            let sub = f.min(h_steps * frames - 1);
            let (here, next) = (sub / h_steps, ((sub + 1) / h_steps).min(frames - 1));
            for i in 0..c.cep_causal {
                cepstrum[i] = 0.5 * (h[here * hw + i] + h[next * hw + i]) * lifter(i);
            }
            for i in 0..c.cep_anti {
                let at = c.cep_causal + i;
                cepstrum[c.synth_fft - 1 - i] = 0.5 * (h[here * hw + at] + h[next * hw + at]) * lifter(i + 1);
            }
            cepstrum[0] += h[here * hw + split + sub % h_steps];
        }, rotate.as_ref().map(|r| r as &dyn Fn(usize, usize) -> f32));
        let g = self.noise.apply(acoustic, frames);
        let (gw, g_steps) = (self.noise.outputs, c.hop / c.noise_hop);
        let generated;
        let noise = match noise {
            Some(noise) => noise.get(..samples).ok_or("the noise given is shorter than the utterance's samples")?,
            None => { generated = gaussian(samples, o.seed); &generated[..] }
        };
        let unvoiced = filter(noise, &self.noise_fft, c.noise_hop, g_steps * frames + 3, |f, cepstrum| {
            let sub = f.min(g_steps * frames - 1);
            let here = sub / g_steps;
            for i in 0..c.noise_cep {
                cepstrum[i] = g[here * gw + i] * lifter(i);
            }
            cepstrum[0] += g[here * gw + c.noise_cep + sub % g_steps];
        }, None);
        Ok(voiced.iter().zip(&unvoiced).map(|(a, b)| a + b).collect())
    }
}
