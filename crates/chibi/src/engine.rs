//! The only speaking entry point: text -> reading (chibi-yomi or Mecari) -> layer 1 -> chibi-tts audio.

use crate::ages::spell_twenty;
use crate::frontend::{Frontend, finished, limit_peak, sentences, shorter};
use crate::mecari::Mecari;
use crate::tts::model::{CANCELLED, Model as Tts, Options};
use crate::yomi::layer1::{Layer1, layer1};
use crate::yomi::model::Model as Yomi;
use crate::yomi::words::Words;
use icu_normalizer::ComposingNormalizerBorrowed;
use std::time::Instant;

/// Utterances one request may synthesize. Text is bounded by the caller; this bounds the split of a long sentence.
pub const MAX_UTTERANCES: usize = 32;
/// Samples one request may produce (60 s at 24 kHz): a corrupt model cannot grow the buffer without bound.
const MAX_SAMPLES: usize = 24_000 * 120;

/// Why the engine could not be built. Fixed texts: no file name, path or byte count is carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadError {
    Tts,
    Yomi,
    Words,
    /// Mecari's module or model cannot be read, or the module is not the expected build.
    Mecari,
    /// The voice model has no voice of the names this project allows, or the readings and voice model disagree.
    Voices,
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Tts => "the chibi-tts model file cannot be read",
            Self::Yomi => "the chibi-yomi model file cannot be read",
            Self::Words => "the chibi-yomi dictionary cannot be read",
            Self::Mecari => "Mecari's module or model cannot be loaded",
            Self::Voices => "the chibi-tts model does not have the expected voices",
        })
    }
}

impl std::error::Error for LoadError {}

/// Why one synthesis produced no audio. Fixed texts: the spoken text never appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SynthesizeError {
    /// The deadline passed (between stages or utterances).
    Deadline,
    /// Nothing in the text could be read aloud.
    NoSpeech,
    /// The model or the reading failed, or a bound was reached.
    Engine,
}

impl std::fmt::Display for SynthesizeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Deadline => "chibi: the synthesis passed its deadline",
            Self::NoSpeech => "chibi: nothing in the text can be read aloud",
            Self::Engine => "chibi: the synthesis failed",
        })
    }
}

impl std::error::Error for SynthesizeError {}

/// Bytes at an address aligned to 4, kept until the process ends (the models read their weights from them in place).
/// A process loads the engine once; the cost is the two model files.
fn leak_aligned(bytes: &[u8]) -> &'static [u8] {
    let mut words = vec![0_u32; bytes.len().div_ceil(4)];
    // SAFETY: `words` owns `4 * len` initialised bytes, `bytes.len() <= 4 * words.len()`, u32 -> u8 has no alignment
    // or validity requirement, and the allocation is leaked below so the slice is valid for 'static and never freed.
    let aligned: &'static mut [u8] =
        unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), bytes.len()) };
    aligned.copy_from_slice(bytes);
    std::mem::forget(words);
    aligned
}

/// Who reads the text.
enum Reader {
    Yomi {
        model: Box<Yomi<'static>>,
        words: Words,
    },
    Mecari(Box<Mecari>),
}

pub struct ChibiEngine {
    tts: Tts<'static>,
    reader: Reader,
    frontend: Frontend,
    voices: Vec<String>,
    sample_rate: u32,
}

impl ChibiEngine {
    /// Build the engine with chibi-yomi as the reader. All three files are required.
    pub fn load(tts_gguf: &[u8], yomi_gguf: &[u8], words_tsv: &str) -> Result<Self, LoadError> {
        let engine = Self::load_voice(tts_gguf)?;
        let yomi_file =
            crate::base::gguf::read(leak_aligned(yomi_gguf)).map_err(|_| LoadError::Yomi)?;
        let yomi = Yomi::new(&yomi_file).map_err(|_| LoadError::Yomi)?;
        let mut words = Words::default();
        words.load(words_tsv).map_err(|_| LoadError::Words)?;
        Ok(engine(Reader::Yomi {
            model: Box::new(yomi),
            words,
        }))
    }

    /// Build the engine with Mecari as the reader (issue #616): its WebAssembly build and its compressed model.
    pub fn load_with_mecari(
        tts_gguf: &[u8],
        mecari_wasm: &[u8],
        mecari_model_xz: Vec<u8>,
    ) -> Result<Self, LoadError> {
        let engine = Self::load_voice(tts_gguf)?;
        let mecari = Mecari::load(mecari_wasm, mecari_model_xz).map_err(|_| LoadError::Mecari)?;
        Ok(engine(Reader::Mecari(Box::new(mecari))))
    }

    /// The voice model; the returned function completes the engine with a reader.
    fn load_voice(tts_gguf: &[u8]) -> Result<impl FnOnce(Reader) -> Self + use<>, LoadError> {
        let tts_file =
            crate::base::gguf::read(leak_aligned(tts_gguf)).map_err(|_| LoadError::Tts)?;
        let tts = Tts::new(&tts_file).map_err(|_| LoadError::Tts)?;
        let sample_rate = tts.config.sample_rate;
        if !sample_rate.is_finite() || sample_rate < 8_000.0 || sample_rate > 96_000.0 {
            return Err(LoadError::Tts);
        }
        let frontend = Frontend::new(&tts.config.symbols, tts.config.pitch_values);
        let voices = tts.config.voices.clone();
        Ok(move |reader| Self {
            sample_rate: sample_rate as u32,
            tts,
            reader,
            frontend,
            voices,
        })
    }

    /// Layer 1 of one utterance in NFKC; an error asks the caller to read it in pieces.
    fn read(&self, text: &str) -> Result<Result<Layer1, String>, SynthesizeError> {
        Ok(match &self.reader {
            Reader::Yomi { model, words } => {
                let reading = words.substitute(&spell_twenty(text));
                model
                    .read(&reading)
                    .and_then(|out| layer1(&reading, &out.tokens, &out.long))
            }
            Reader::Mecari(mecari) => {
                let kana = mecari.reading(text).map_err(|_| SynthesizeError::Engine)?;
                if kana.is_empty() {
                    Ok(Layer1 {
                        symbols: Vec::new(),
                        pitch: Vec::new(),
                    })
                } else {
                    layer1(text, &kana, &[])
                }
            }
        })
    }

    /// The voice names of the model, by the index `synthesize` takes.
    pub fn voices(&self) -> &[String] {
        &self.voices
    }

    pub fn voice_index(&self, name: &str) -> Option<usize> {
        self.voices.iter().position(|v| v == name)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Speak `text` in voice `voice`. Deterministic: the same text, voice and model give the same samples (seed and
    /// speed are fixed; the runtime has no randomness and no threads). `deadline` is checked between sentences and
    /// between model stages.
    pub fn synthesize(
        &self,
        text: &str,
        voice: usize,
        deadline: Instant,
    ) -> Result<Vec<f32>, SynthesizeError> {
        if voice >= self.voices.len() {
            return Err(SynthesizeError::Engine);
        }
        let options = Options {
            voice,
            speed: 1.0,
            pitch_shift: 0.0,
            pitch_range: 1.0,
            seed: 0,
            deadline: Some(deadline),
        };
        let normalizer = ComposingNormalizerBorrowed::new_nfkc();
        let mut audio: Vec<f32> = Vec::new();
        let mut utterances = 0_usize;
        for sentence in sentences(&finished(text)) {
            // Depth-first, in reading order: a sentence the models cannot take whole is split and its parts follow.
            let mut pending = vec![sentence];
            while let Some(part) = pending.pop() {
                if Instant::now() >= deadline {
                    return Err(SynthesizeError::Deadline);
                }
                let normalized = normalizer.normalize(&part);
                let normalized = normalized.trim();
                // Every utterance goes through the reader: this is the only place a reading is made.
                let input = match self.read(normalized)? {
                    Ok(layer) if !layer.symbols.is_empty() => {
                        self.frontend.from_layer1(&layer.symbols, &layer.pitch)
                    }
                    Ok(_) => None,
                    // A sentence longer than chibi-yomi's positions, or a reading that is not kana: read it in pieces.
                    Err(_) => {
                        pending.extend(shorter(&part).into_iter().rev());
                        continue;
                    }
                };
                // Unreadable (punctuation only, unknown symbols only): skipped, as upstream's Speaker does.
                let Some(input) = input else { continue };
                if input.ids.len() > self.tts.config.max_tokens.saturating_sub(12) {
                    pending.extend(shorter(&part).into_iter().rev());
                    continue;
                }
                utterances += 1;
                if utterances > MAX_UTTERANCES {
                    return Err(SynthesizeError::Engine);
                }
                let spoken =
                    match self
                        .tts
                        .synthesize(&input.ids, &input.stress, &options, None, None)
                    {
                        Ok(spoken) => spoken,
                        Err(error) if error == CANCELLED => return Err(SynthesizeError::Deadline),
                        Err(_) => return Err(SynthesizeError::Engine),
                    };
                audio.extend_from_slice(&spoken.audio);
                if audio.len() > MAX_SAMPLES {
                    return Err(SynthesizeError::Engine);
                }
            }
        }
        if audio.is_empty() {
            return Err(SynthesizeError::NoSpeech);
        }
        limit_peak(&mut audio);
        Ok(audio)
    }
}
