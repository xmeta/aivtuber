//! Optional speech.cpp backend for the `local` and `hybrid` profiles:
//! Irodori-TTS (default `irodori-tts-v5-mf`) on the CPU or a Vulkan/Metal GPU,
//! Windows included.
//!
//! `AIVTUBER_TTS_BACKEND=speech-cpp` starts the TTS bridge *inside this
//! process* on an ephemeral loopback port, like the VOICEVOX and Irodori
//! backends, with a [`SpeechCppSynthesizer`] behind it. That synthesizer
//! supervises one `speech worker MODEL` child of the operator-installed
//! speech.cpp release; the app starts it at launch (the model loads while the
//! rest starts) and it ends with the app. Nothing of speech.cpp is linked,
//! bundled or downloaded by this project.
//!
//! The speaker is fixed by a self-synthesized anchor clip, as for #411: made
//! once from a fixed sentence and the configured seed, cached under
//! `AIVTUBER_AUDIO_ROOT/speech-cpp-anchor/`. There is no setting for
//! operator-supplied reference audio of any kind.
//!
//! | variable | meaning |
//! | --- | --- |
//! | `AIVTUBER_TTS_BACKEND` | `speech-cpp` (or `speechcpp`) selects this backend |
//! | `AIVTUBER_SPEECHCPP_PROGRAM` | the `speech` program, default `speech` (found on `PATH`) |
//! | `AIVTUBER_SPEECHCPP_MODEL` | `irodori-tts-v5-mf` (default), `irodori-tts-v5`, `irodori-tts-mf` or `irodori-tts` |
//! | `AIVTUBER_SPEECHCPP_SEED` | fixed seed sent with every request, default 1234 |
//! | `AIVTUBER_SPEECHCPP_DEVICE` | a device of `speech devices`, e.g. `Vulkan0` or `CPU`; the worker chooses when unset |
//! | `AIVTUBER_SPEECHCPP_THREADS` | CPU threads, 1 to 256; the worker chooses when unset |
//! | `AIVTUBER_SPEECHCPP_INSTRUCTIONS` | the way of speaking in words (v5), e.g. `明るく元気な話し方` |
//! | `AIVTUBER_SPEECHCPP_TIMEOUT_MS` | total budget for one synthesis, default 12000 |
//! | `AIVTUBER_SPEECHCPP_STARTUP_TIMEOUT_S` | time the worker may take to load the model, default 600 |
//! | `AIVTUBER_SPEECHCPP_AMPLITUDE_VISEMES` | derive a mouth track from the audio, default on |

use crate::CompositionProfile;
use crate::voicevox_bridge::{TTS_BACKEND_VAR, start_loopback_bridge};
use aivtuber_adapters::speech_tts::server::ServerHandle;
use aivtuber_adapters::speech_tts::speech_cpp::{
    SpeechCppConfig, SpeechCppConfigError, SpeechCppSynthesizer,
};
use std::path::Path;
use std::time::Duration;

pub const SPEECHCPP_PROGRAM_VAR: &str = "AIVTUBER_SPEECHCPP_PROGRAM";
pub const SPEECHCPP_MODEL_VAR: &str = "AIVTUBER_SPEECHCPP_MODEL";
pub const SPEECHCPP_SEED_VAR: &str = "AIVTUBER_SPEECHCPP_SEED";
pub const SPEECHCPP_DEVICE_VAR: &str = "AIVTUBER_SPEECHCPP_DEVICE";
pub const SPEECHCPP_THREADS_VAR: &str = "AIVTUBER_SPEECHCPP_THREADS";
pub const SPEECHCPP_INSTRUCTIONS_VAR: &str = "AIVTUBER_SPEECHCPP_INSTRUCTIONS";
pub const SPEECHCPP_TIMEOUT_VAR: &str = "AIVTUBER_SPEECHCPP_TIMEOUT_MS";
pub const SPEECHCPP_STARTUP_VAR: &str = "AIVTUBER_SPEECHCPP_STARTUP_TIMEOUT_S";
pub const SPEECHCPP_VISEMES_VAR: &str = "AIVTUBER_SPEECHCPP_AMPLITUDE_VISEMES";

const DEFAULT_PROGRAM: &str = "speech";
const DEFAULT_TIMEOUT_MS: u64 = 12_000;
/// Under `AIVTUBER_AUDIO_ROOT`, beside `generated/`.
const ANCHOR_DIR: &str = "speech-cpp-anchor";

/// Whether `AIVTUBER_TTS_BACKEND` (already trimmed and lower-cased) names this
/// backend. The VOICEVOX settings use it to stay out of the way.
pub(crate) fn is_speechcpp_backend_name(name: &str) -> bool {
    matches!(name, "speech-cpp" | "speechcpp" | "speech.cpp")
}

/// A typed startup error: every misconfiguration names the variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechCppSettingsError {
    NotLocalProfile,
    GenerativeDisabled,
    /// Another TTS selection is also set.
    Conflict(&'static str),
    InvalidNumber(&'static str, String),
    InvalidFlag(&'static str),
    Config(&'static str, SpeechCppConfigError),
}

impl std::fmt::Display for SpeechCppSettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLocalProfile => write!(
                f,
                "{TTS_BACKEND_VAR}=speech-cpp is supported with AIVTUBER_MODE=local or hybrid only"
            ),
            Self::GenerativeDisabled => write!(
                f,
                "{TTS_BACKEND_VAR}=speech-cpp requires AIVTUBER_GENERATIVE_ENABLED=true"
            ),
            Self::Conflict(name) => write!(
                f,
                "{name} must not be set with {TTS_BACKEND_VAR}=speech-cpp: the bridge supplies the TTS endpoint"
            ),
            Self::InvalidNumber(name, value) => {
                write!(
                    f,
                    "{name} is out of range or not a whole number (got {value:?})"
                )
            }
            Self::InvalidFlag(name) => {
                write!(f, "{name} must be true/false, 1/0, yes/no, or on/off")
            }
            Self::Config(name, error) => write!(f, "{name}: {error}"),
        }
    }
}

impl std::error::Error for SpeechCppSettingsError {}

/// The operator's speech.cpp settings, already validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechCppSettings {
    pub config: SpeechCppConfig,
    /// Total budget for one synthesis.
    pub synth_timeout: Duration,
    pub amplitude_visemes: bool,
}

fn number(
    get: &dyn Fn(&str) -> Option<String>,
    name: &'static str,
    range: std::ops::RangeInclusive<u64>,
) -> Result<Option<u64>, SpeechCppSettingsError> {
    match get(name) {
        None => Ok(None),
        Some(value) => value
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| range.contains(n))
            .map(Some)
            .ok_or(SpeechCppSettingsError::InvalidNumber(name, value)),
    }
}

impl SpeechCppSettings {
    /// `Ok(None)` unless `AIVTUBER_TTS_BACKEND` names this backend. `get`
    /// returns a variable's non-blank value.
    pub fn resolve(
        get: &dyn Fn(&str) -> Option<String>,
        profile: CompositionProfile,
        generative_enabled: bool,
    ) -> Result<Option<Self>, SpeechCppSettingsError> {
        let selected = get(TTS_BACKEND_VAR)
            .map(|value| value.trim().to_ascii_lowercase())
            .is_some_and(|name| is_speechcpp_backend_name(&name));
        if !selected {
            return Ok(None);
        }
        if !profile.local_stack() {
            return Err(SpeechCppSettingsError::NotLocalProfile);
        }
        if !generative_enabled {
            return Err(SpeechCppSettingsError::GenerativeDisabled);
        }
        for name in ["AIVTUBER_TTS_SIDECAR", "AIVTUBER_TTS_ENDPOINT"] {
            if get(name).is_some() {
                return Err(SpeechCppSettingsError::Conflict(name));
            }
        }
        let program = get(SPEECHCPP_PROGRAM_VAR)
            .map(|v| v.trim().to_owned())
            .unwrap_or_else(|| DEFAULT_PROGRAM.to_owned());
        let mut config = SpeechCppConfig::new(program);
        if let Some(model) = get(SPEECHCPP_MODEL_VAR) {
            config.model = model.trim().to_ascii_lowercase();
        }
        if let Some(seed) = number(get, SPEECHCPP_SEED_VAR, 0..=u64::from(u32::MAX))? {
            config.seed = seed as u32;
        }
        config.device = get(SPEECHCPP_DEVICE_VAR).map(|v| v.trim().to_owned());
        config.threads = number(get, SPEECHCPP_THREADS_VAR, 1..=256)?.map(|n| n as u16);
        config.instructions = get(SPEECHCPP_INSTRUCTIONS_VAR).map(|v| v.trim().to_owned());
        if let Some(seconds) = number(get, SPEECHCPP_STARTUP_VAR, 1..=3_600)? {
            config.startup_timeout = Duration::from_secs(seconds);
        }
        let synth_timeout_ms =
            number(get, SPEECHCPP_TIMEOUT_VAR, 1..=120_000)?.unwrap_or(DEFAULT_TIMEOUT_MS);
        let amplitude_visemes = match get(SPEECHCPP_VISEMES_VAR)
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("1" | "true" | "yes" | "on") => true,
            Some("0" | "false" | "no" | "off") => false,
            Some(_) => return Err(SpeechCppSettingsError::InvalidFlag(SPEECHCPP_VISEMES_VAR)),
        };
        config.validate().map_err(|error| {
            let name = match error {
                SpeechCppConfigError::Program => SPEECHCPP_PROGRAM_VAR,
                SpeechCppConfigError::Model(_) => SPEECHCPP_MODEL_VAR,
                SpeechCppConfigError::Device => SPEECHCPP_DEVICE_VAR,
                SpeechCppConfigError::Threads => SPEECHCPP_THREADS_VAR,
                SpeechCppConfigError::Instructions => SPEECHCPP_INSTRUCTIONS_VAR,
                SpeechCppConfigError::Bound(_) => SPEECHCPP_STARTUP_VAR,
            };
            SpeechCppSettingsError::Config(name, error)
        })?;
        Ok(Some(Self {
            config,
            synth_timeout: Duration::from_millis(synth_timeout_ms),
            amplitude_visemes,
        }))
    }

    /// `model_alias` recorded in TTS provenance.
    pub fn model_alias(&self) -> String {
        format!("{}-seed-{}", self.config.model, self.config.seed)
    }
}

/// The running in-process bridge. Dropping it stops the listener and, with
/// the last clone of the synthesizer, the worker.
pub struct SpeechCppBridge {
    handle: ServerHandle,
    tts_endpoint: String,
    settings: SpeechCppSettings,
}

impl SpeechCppBridge {
    /// Bind the bridge on an ephemeral loopback port and start loading the
    /// model in the background. A failure to bind is a startup error; a
    /// worker that cannot start is not (every synthesis then fails like any
    /// TTS failure and the reply degrades visibly, and the next one retries).
    pub fn start(
        settings: SpeechCppSettings,
        audio_root: &Path,
        pack_root: &Path,
    ) -> Result<Self, String> {
        let mut settings = settings;
        settings.config.anchor_dir = audio_root.join(ANCHOR_DIR);
        let synth = SpeechCppSynthesizer::new(&settings.config).map_err(|e| e.to_string())?;
        let warming = synth.clone();
        let (handle, tts_endpoint) = start_loopback_bridge(
            synth,
            settings.synth_timeout,
            settings.amplitude_visemes,
            audio_root,
            pack_root,
        )?;
        let model = settings.config.model.clone();
        std::thread::Builder::new()
            .name("speech-cpp-warm-up".to_owned())
            .spawn(move || match warming.warm_up() {
                Ok(rate) => eprintln!("speech-cpp: worker ready model={model} rate={rate}"),
                Err(error) => eprintln!(
                    "speech-cpp: the worker is not ready ({error:?}); the voice falls back until it is, and the next reply retries"
                ),
            })
            .map_err(|_| "cannot start the speech.cpp warm-up".to_owned())?;
        Ok(Self {
            handle,
            tts_endpoint,
            settings,
        })
    }

    /// Where the normalized TTS adapter posts. Loopback.
    pub fn tts_endpoint(&self) -> &str {
        &self.tts_endpoint
    }

    pub fn settings(&self) -> &SpeechCppSettings {
        &self.settings
    }

    pub fn stats(&self) -> aivtuber_adapters::speech_tts::server::ServerStats {
        self.handle.stats()
    }

    /// Non-secret startup lines. The spoken text never appears.
    pub fn startup_lines(&self) -> Vec<String> {
        let config = &self.settings.config;
        vec![format!(
            "speech-cpp: program={} model={} seed={} device={} anchor={} bridge={} visemes={} (the worker loads the model in the background; until it is ready replies fall back visibly)",
            config.program.display(),
            config.model,
            config.seed,
            config.device.as_deref().unwrap_or("auto"),
            config.anchor_dir.display(),
            aivtuber_adapters::endpoint_origin(&self.tts_endpoint),
            if self.settings.amplitude_visemes {
                "amplitude"
            } else {
                "off"
            },
        )]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn resolve(
        pairs: &[(&str, &str)],
    ) -> Result<Option<SpeechCppSettings>, SpeechCppSettingsError> {
        SpeechCppSettings::resolve(&lookup(pairs), CompositionProfile::Local, true)
    }

    const BASE: [(&str, &str); 1] = [(TTS_BACKEND_VAR, "speech-cpp")];

    fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        BASE.iter().chain(extra).copied().collect()
    }

    #[test]
    fn another_backend_or_none_selects_nothing() {
        assert_eq!(resolve(&[]), Ok(None));
        assert_eq!(resolve(&[(TTS_BACKEND_VAR, "irodori")]), Ok(None));
        assert_eq!(resolve(&[(SPEECHCPP_MODEL_VAR, "irodori-tts")]), Ok(None));
        for name in ["speech-cpp", "speechcpp", " Speech.cpp "] {
            assert_eq!(
                crate::VoicevoxSettings::resolve(
                    &lookup(&[(TTS_BACKEND_VAR, name)]),
                    CompositionProfile::Local,
                    true
                ),
                Ok(None),
                "{name}"
            );
            assert!(
                resolve(&[(TTS_BACKEND_VAR, name)]).unwrap().is_some(),
                "{name}"
            );
        }
    }

    #[test]
    fn defaults_are_v5_small_mf_on_path_with_visemes() {
        let settings = resolve(&BASE).unwrap().unwrap();
        assert_eq!(settings.config.program, std::path::PathBuf::from("speech"));
        assert_eq!(settings.config.model, "irodori-tts-v5-mf");
        assert_eq!(settings.config.seed, 1234);
        assert_eq!(settings.config.device, None);
        assert_eq!(settings.synth_timeout, Duration::from_millis(12_000));
        assert!(settings.amplitude_visemes);
        assert_eq!(settings.model_alias(), "irodori-tts-v5-mf-seed-1234");
    }

    #[test]
    fn every_variable_is_applied() {
        let settings = resolve(&with(&[
            (SPEECHCPP_PROGRAM_VAR, r"C:\Users\me\.speech\bin\speech.exe"),
            (SPEECHCPP_MODEL_VAR, "irodori-tts-v5"),
            (SPEECHCPP_SEED_VAR, "42"),
            (SPEECHCPP_DEVICE_VAR, "Vulkan0"),
            (SPEECHCPP_THREADS_VAR, "6"),
            (SPEECHCPP_INSTRUCTIONS_VAR, "明るく元気な話し方"),
            (SPEECHCPP_TIMEOUT_VAR, "9000"),
            (SPEECHCPP_STARTUP_VAR, "120"),
            (SPEECHCPP_VISEMES_VAR, "off"),
        ]))
        .unwrap()
        .unwrap();
        let config = &settings.config;
        assert_eq!(
            config.program,
            std::path::PathBuf::from(r"C:\Users\me\.speech\bin\speech.exe")
        );
        assert_eq!(config.model, "irodori-tts-v5");
        assert_eq!(config.seed, 42);
        assert_eq!(config.device.as_deref(), Some("Vulkan0"));
        assert_eq!(config.threads, Some(6));
        assert_eq!(config.instructions.as_deref(), Some("明るく元気な話し方"));
        assert_eq!(config.startup_timeout, Duration::from_secs(120));
        assert_eq!(settings.synth_timeout, Duration::from_millis(9_000));
        assert!(!settings.amplitude_visemes);
    }

    #[test]
    fn misconfiguration_is_a_typed_error_naming_the_variable() {
        assert_eq!(
            SpeechCppSettings::resolve(&lookup(&BASE), CompositionProfile::Cached, true),
            Err(SpeechCppSettingsError::NotLocalProfile)
        );
        assert_eq!(
            SpeechCppSettings::resolve(&lookup(&BASE), CompositionProfile::Local, false),
            Err(SpeechCppSettingsError::GenerativeDisabled)
        );
        assert_eq!(
            resolve(&with(&[("AIVTUBER_TTS_SIDECAR", "x")])),
            Err(SpeechCppSettingsError::Conflict("AIVTUBER_TTS_SIDECAR"))
        );
        for (name, bad) in [
            (SPEECHCPP_SEED_VAR, "-1"),
            (SPEECHCPP_SEED_VAR, "4294967296"),
            (SPEECHCPP_THREADS_VAR, "0"),
            (SPEECHCPP_TIMEOUT_VAR, "120001"),
            (SPEECHCPP_STARTUP_VAR, "x"),
        ] {
            let error = resolve(&with(&[(name, bad)])).unwrap_err();
            assert!(error.to_string().contains(name), "{name}={bad}: {error}");
        }
        for (name, bad) in [
            (SPEECHCPP_MODEL_VAR, "qwen3-tts-0.6b"),
            (SPEECHCPP_MODEL_VAR, "irodori-tts-large"),
            (SPEECHCPP_DEVICE_VAR, "Vulkan0 --add-voice x=y.wav"),
        ] {
            assert!(
                matches!(resolve(&with(&[(name, bad)])), Err(SpeechCppSettingsError::Config(n, _)) if n == name),
                "{name}={bad}"
            );
        }
        assert_eq!(
            resolve(&with(&[(SPEECHCPP_VISEMES_VAR, "maybe")])),
            Err(SpeechCppSettingsError::InvalidFlag(SPEECHCPP_VISEMES_VAR))
        );
    }

    #[test]
    fn there_is_no_setting_for_reference_audio() {
        let settings = resolve(&with(&[
            ("AIVTUBER_SPEECHCPP_VOICE", "someone"),
            ("AIVTUBER_SPEECHCPP_ADD_VOICE", "me=/x/y.wav"),
            ("AIVTUBER_SPEECHCPP_REFERENCE", "/x/y.voice.gguf"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(settings, resolve(&BASE).unwrap().unwrap());
    }

    #[test]
    fn the_bridge_binds_loopback_even_without_speech_cpp() {
        let root =
            std::env::temp_dir().join(format!("aivtuber-speechcpp-bridge-{}", std::process::id()));
        let settings = resolve(&with(&[(
            SPEECHCPP_PROGRAM_VAR,
            "aivtuber-no-such-speech-program",
        )]))
        .unwrap()
        .unwrap();
        let bridge = SpeechCppBridge::start(settings, &root.join("audio"), &root).unwrap();
        assert!(bridge.tts_endpoint().starts_with("http://127.0.0.1:"));
        let lines = bridge.startup_lines().join("\n");
        assert!(lines.contains("model=irodori-tts-v5-mf"), "{lines}");
        assert!(lines.contains("seed=1234"), "{lines}");
        drop(bridge);
        let _ = std::fs::remove_dir_all(&root);
    }
}
