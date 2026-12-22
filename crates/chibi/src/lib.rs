//! Native chibi-tts + chibi-yomi runtime for the `chibi` TTS backend (issue #611).
//!
//! `base`, `tts` and `yomi` are a vendored subset of
//! <https://github.com/simulacra-inc/chibi-runtime> at tag `v0.1.0` (commit
//! `a82aaf2b710fa56668dff4796886e540f068f5a6`, Apache-2.0; licence text in
//! `vendor/`). Only the files the native path needs are copied; the WebAssembly
//! bindings, the counting global allocator (`chibi-core::memory`), the
//! `serde_json` readers and the PyTorch comparison helpers are left out. The
//! files keep upstream's formatting and are not reformatted or linted here, so
//! a later diff against the tag stays readable. Local changes are marked
//! `aivtuber patch` (`tts/model.rs`: a cooperative deadline). `frontend` is a
//! Rust port of upstream's `js/frontend.js` (the only place upstream turns
//! chibi-yomi's reading into chibi-tts's input; it has no Rust form).
//!
//! The only way to speak is [`ChibiEngine`], and it cannot be built without a
//! reader: every line goes text -> reading -> chibi-tts. The reader is
//! chibi-yomi with its dictionary, or (issue #616) Google's Mecari run as
//! WebAssembly in this process (`mecari`). There is no path from raw text to
//! chibi-tts. Nothing here reads a file, opens a socket or spawns a thread.
#![deny(unsafe_op_in_unsafe_fn)]

#[rustfmt::skip]
#[allow(clippy::all, dead_code, unsafe_code, unused_imports, unused_variables, mismatched_lifetime_syntaxes)]
mod base;
#[rustfmt::skip]
#[allow(clippy::all, dead_code, unused_imports, unused_variables, mismatched_lifetime_syntaxes)]
mod tts;
#[rustfmt::skip]
#[allow(clippy::all, dead_code, unused_imports, unused_variables, mismatched_lifetime_syntaxes)]
mod yomi;

mod ages;
mod engine;
mod frontend;
mod mecari;

pub use engine::{ChibiEngine, LoadError, MAX_UTTERANCES, SynthesizeError};
pub use frontend::{Frontend, Input, PEAK, finished, limit_peak, sentences, shorter};
