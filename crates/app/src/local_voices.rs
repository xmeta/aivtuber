//! The local voices an install has files for (#625): Supertonic (the bundled
//! sidecar) and chibi-tts `yamato` / `mio`, switched from the operation panel.
//!
//! The choice is a closed enum; every path comes from the environment. A voice
//! is loaded on its own thread ([`crate::VoiceController`] polls), so the
//! composition loop never waits for a model: a chibi voice verifies its pinned
//! files and starts a fresh in-process bridge, Supertonic spawns the supervised
//! sidecar the first time it is needed (and keeps it, as Aivis does).

use crate::chibi_bridge::{ChibiBridge, ChibiSettings};
use crate::tts_sidecar::TtsSidecarSettings;
use aivtuber_adapters::TtsTarget;
use aivtuber_adapters::speech_tts::pins::VOICE_LICENCE_NOTICE;
use aivtuber_adapters::speech_tts::supervisor::TtsSidecar;
use aivtuber_domain::{ChibiReader, LocalVoice};
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Why a voice cannot be chosen (the panel words these).
pub const NOT_CONFIGURED: &str = "not_configured";
pub const MISSING_FILES: &str = "missing_files";
/// Why a chosen voice did not load.
pub const FILES_CHANGED: &str = "files_changed";
pub const LOAD_FAILED: &str = "load_failed";
pub const START_FAILED: &str = "start_failed";

/// One local voice as it is spoken. `reader` matters to chibi voices only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalChoice {
    pub voice: LocalVoice,
    pub reader: ChibiReader,
}

/// A voice that is ready to speak.
pub struct LoadedVoice {
    /// Where the TTS adapter posts, and the identity recorded for this voice
    /// (distinct per voice and reader, so cached audio is never shared).
    pub target: TtsTarget,
    /// What must live while this voice is in use (a chibi bridge); dropped
    /// after the switch away, which frees the engine.
    pub engine: Option<Box<dyn Any + Send>>,
    /// A sidecar this load spawned.
    pub sidecar: Option<TtsSidecar>,
}

/// Loads one voice. Runs on its own thread.
pub type LoadVoice = Arc<dyn Fn(LocalChoice) -> Result<LoadedVoice, &'static str> + Send + Sync>;

/// What the environment offers.
#[derive(Clone)]
pub struct LocalVoices {
    /// The voice the environment names: the one speaking at start.
    pub default: LocalChoice,
    /// Why Supertonic cannot be chosen, if it cannot.
    pub supertonic: Option<&'static str>,
    pub yomi: Option<&'static str>,
    pub mecari: Option<&'static str>,
    /// The app supervises the Supertonic sidecar (as opposed to one started by
    /// hand), so it is started when first needed.
    pub sidecar_managed: bool,
    /// The liveness gate of the supervised sidecar.
    pub sidecar_alive: Arc<AtomicBool>,
    pub load: LoadVoice,
}

impl std::fmt::Debug for LocalVoices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalVoices")
            .field("default", &self.default)
            .finish_non_exhaustive()
    }
}

/// The Supertonic sidecar: where it is posted to and, when the app supervises
/// it, how to start it.
#[derive(Debug, Clone)]
pub struct SupertonicVoice {
    pub target: TtsTarget,
    pub sidecar: Option<TtsSidecarSettings>,
}

impl LocalVoices {
    /// `chibi` is the environment's chibi settings (voice and reader included),
    /// when `AIVTUBER_CHIBI_MODEL_DIR` is set.
    pub fn from_settings(
        default: LocalChoice,
        supertonic: Option<SupertonicVoice>,
        chibi: Option<ChibiSettings>,
        sidecar_alive: Arc<AtomicBool>,
        audio_root: PathBuf,
        pack_root: PathBuf,
    ) -> Self {
        let chibi_reason = |reader| match &chibi {
            None => Some(NOT_CONFIGURED),
            Some(settings) => (!settings
                .with(LocalVoice::ChibiYamato, reader)
                .files_present())
            .then_some(MISSING_FILES),
        };
        let supertonic_reason = match &supertonic {
            None => Some(NOT_CONFIGURED),
            // The voice already speaking is not second-guessed.
            Some(_) if default.voice == LocalVoice::Supertonic => None,
            Some(voice) => voice.sidecar.as_ref().and_then(|sidecar| {
                (!sidecar.program.is_file() || !sidecar.model_dir.is_dir()).then_some(MISSING_FILES)
            }),
        };
        let yomi = chibi_reason(ChibiReader::Yomi);
        let mecari = chibi_reason(ChibiReader::Mecari);
        let sidecar_managed = supertonic.as_ref().is_some_and(|v| v.sidecar.is_some());
        let alive = Arc::clone(&sidecar_alive);
        let load: LoadVoice = Arc::new(move |choice: LocalChoice| match choice.voice {
            LocalVoice::Supertonic => {
                let voice = supertonic.as_ref().ok_or(NOT_CONFIGURED)?;
                let sidecar = match &voice.sidecar {
                    Some(settings) if !alive.load(Ordering::Acquire) => {
                        Some(spawn_sidecar(settings)?)
                    }
                    _ => None,
                };
                Ok(LoadedVoice {
                    target: voice.target.clone(),
                    engine: None,
                    sidecar,
                })
            }
            LocalVoice::ChibiYamato | LocalVoice::ChibiMio => {
                let settings = chibi
                    .as_ref()
                    .ok_or(NOT_CONFIGURED)?
                    .with(choice.voice, choice.reader);
                let bridge =
                    ChibiBridge::start(settings, &audio_root, &pack_root).map_err(|error| {
                        eprintln!("voice: {error}");
                        if error.contains("SHA-256") || error.contains("wrong size") {
                            FILES_CHANGED
                        } else if error.contains("missing") {
                            MISSING_FILES
                        } else {
                            LOAD_FAILED
                        }
                    })?;
                for line in bridge.startup_lines() {
                    eprintln!("{line}");
                }
                Ok(LoadedVoice {
                    target: bridge.target(),
                    engine: Some(Box::new(bridge)),
                    sidecar: None,
                })
            }
        });
        Self {
            default,
            supertonic: supertonic_reason,
            yomi,
            mecari,
            sidecar_managed,
            sidecar_alive,
            load,
        }
    }

    pub fn reader_reason(&self, reader: ChibiReader) -> Option<&'static str> {
        match reader {
            ChibiReader::Yomi => self.yomi,
            ChibiReader::Mecari => self.mecari,
        }
    }

    pub fn unavailable(&self, choice: LocalChoice) -> Option<&'static str> {
        match choice.voice {
            LocalVoice::Supertonic => self.supertonic,
            LocalVoice::ChibiYamato | LocalVoice::ChibiMio => self.reader_reason(choice.reader),
        }
    }
}

fn spawn_sidecar(settings: &TtsSidecarSettings) -> Result<TtsSidecar, &'static str> {
    let config = settings.sidecar_config().map_err(|error| {
        eprintln!("tts_sidecar: unavailable: {error}");
        START_FAILED
    })?;
    eprintln!("tts_sidecar: {VOICE_LICENCE_NOTICE}");
    let child = TtsSidecar::spawn(&config).map_err(|error| {
        eprintln!("tts_sidecar: unavailable: {error}");
        START_FAILED
    })?;
    Ok(child)
}
