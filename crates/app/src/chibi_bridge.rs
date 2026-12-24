//! Optional chibi-tts backend for the `local` and `hybrid` profiles, for
//! low-end CPUs (issue #611).
//!
//! `AIVTUBER_TTS_BACKEND=chibi` starts the TTS bridge *inside this process* on
//! an ephemeral loopback port, like the other in-process backends, with a
//! [`ChibiSynthesizer`] behind it: a reader (chibi-yomi by default, or Mecari)
//! reads each line and chibi-tts speaks it, on the CPU, with no child process and no engine to install.
//!
//! The model files are placed by the operator. They are verified and loaded at
//! start; a missing or changed file is a startup error, unlike the backends
//! whose engine runs elsewhere.
//!
//! | variable | meaning |
//! | --- | --- |
//! | `AIVTUBER_TTS_BACKEND` | `chibi` selects this backend |
//! | `AIVTUBER_CHIBI_MODEL_DIR` | required: the directory with the chibi-tts and chibi-yomi GGUF files and `words.tsv` |
//! | `AIVTUBER_CHIBI_WEIGHTS` | `int8` (default) or `int4` |
//! | `AIVTUBER_CHIBI_VOICE` | `yamato` (default) or `mio` |
//! | `AIVTUBER_CHIBI_READER` | `yomi` (default) or `mecari`: with `mecari` the model directory holds the chibi-tts GGUF, `mecari_wasm_wrapper.wasm` and `mecari_prons_pitch.bin.xz` |
//! | `AIVTUBER_CHIBI_TIMEOUT_MS` | total budget for one synthesis, default 12000 |
//! | `AIVTUBER_CHIBI_AMPLITUDE_VISEMES` | derive a mouth track from the audio, default on |
//!
//! With `AIVTUBER_TTS_SIDECAR` set as well, chibi is the voice at start and
//! Supertonic can be chosen in the panel (#625); the sidecar is not started
//! until then. With voice settings composed, a `AIVTUBER_CHIBI_MODEL_DIR`
//! without `AIVTUBER_TTS_BACKEND=chibi` makes the chibi voices choosable.

use crate::CompositionProfile;
use crate::local_voices::LocalChoice;
use crate::voicevox_bridge::{TTS_BACKEND_VAR, start_loopback_bridge};
use aivtuber_adapters::TtsTarget;
use aivtuber_adapters::speech_stt::pins::ModelPin;
use aivtuber_adapters::speech_tts::chibi::{
    CHIBI_INT4, CHIBI_INT4_MECARI, CHIBI_INT8, CHIBI_INT8_MECARI, ChibiConfig, ChibiSynthesizer,
    MECARI_LICENCE_NOTICE, VOICE_LICENCE_NOTICE, VOICES, uses_mecari,
};
use aivtuber_adapters::speech_tts::server::ServerHandle;
use aivtuber_domain::{ChibiReader, LocalVoice};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const CHIBI_MODEL_DIR_VAR: &str = "AIVTUBER_CHIBI_MODEL_DIR";
pub const CHIBI_WEIGHTS_VAR: &str = "AIVTUBER_CHIBI_WEIGHTS";
pub const CHIBI_VOICE_VAR: &str = "AIVTUBER_CHIBI_VOICE";
pub const CHIBI_READER_VAR: &str = "AIVTUBER_CHIBI_READER";
pub const CHIBI_TIMEOUT_VAR: &str = "AIVTUBER_CHIBI_TIMEOUT_MS";
pub const CHIBI_VISEMES_VAR: &str = "AIVTUBER_CHIBI_AMPLITUDE_VISEMES";

const DEFAULT_TIMEOUT_MS: u64 = 12_000;

/// Whether `AIVTUBER_TTS_BACKEND` (already trimmed and lower-cased) names this
/// backend.
pub(crate) fn is_chibi_backend_name(name: &str) -> bool {
    name == "chibi"
}

fn pin_for(int4: bool, mecari: bool) -> ModelPin {
    match (int4, mecari) {
        (false, false) => CHIBI_INT8,
        (true, false) => CHIBI_INT4,
        (false, true) => CHIBI_INT8_MECARI,
        (true, true) => CHIBI_INT4_MECARI,
    }
}

/// A typed startup error: every misconfiguration names the variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChibiSettingsError {
    NotLocalProfile,
    GenerativeDisabled,
    /// Another TTS selection is also set.
    Conflict(&'static str),
    MissingModelDir,
    InvalidWeights,
    InvalidVoice,
    InvalidReader,
    InvalidTimeout,
    InvalidFlag,
}

impl std::fmt::Display for ChibiSettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotLocalProfile => write!(
                f,
                "{TTS_BACKEND_VAR}=chibi is supported with AIVTUBER_MODE=local or hybrid only"
            ),
            Self::GenerativeDisabled => write!(
                f,
                "{TTS_BACKEND_VAR}=chibi requires AIVTUBER_GENERATIVE_ENABLED=true"
            ),
            Self::Conflict(name) => write!(
                f,
                "{name} must not be set with {TTS_BACKEND_VAR}=chibi: the bridge supplies the TTS endpoint"
            ),
            Self::MissingModelDir => write!(
                f,
                "{CHIBI_MODEL_DIR_VAR} is required with {TTS_BACKEND_VAR}=chibi (the directory holding the chibi-tts and chibi-yomi model files and words.tsv)"
            ),
            Self::InvalidWeights => write!(f, "{CHIBI_WEIGHTS_VAR} must be int8 or int4"),
            Self::InvalidVoice => write!(f, "{CHIBI_VOICE_VAR} must be yamato or mio"),
            Self::InvalidReader => write!(f, "{CHIBI_READER_VAR} must be yomi or mecari"),
            Self::InvalidTimeout => {
                write!(f, "{CHIBI_TIMEOUT_VAR} must be 1 to 120000 milliseconds")
            }
            Self::InvalidFlag => write!(
                f,
                "{CHIBI_VISEMES_VAR} must be true/false, 1/0, yes/no, or on/off"
            ),
        }
    }
}

impl std::error::Error for ChibiSettingsError {}

/// The operator's chibi settings, already validated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChibiSettings {
    pub config: ChibiConfig,
    /// Total budget for one synthesis.
    pub synth_timeout: Duration,
    pub amplitude_visemes: bool,
}

impl ChibiSettings {
    /// `Ok(None)` unless `AIVTUBER_TTS_BACKEND=chibi`. `get` returns a
    /// variable's non-blank value.
    pub fn resolve(
        get: &dyn Fn(&str) -> Option<String>,
        profile: CompositionProfile,
        generative_enabled: bool,
    ) -> Result<Option<Self>, ChibiSettingsError> {
        let lower = |name: &str| get(name).map(|value| value.trim().to_ascii_lowercase());
        if !lower(TTS_BACKEND_VAR).is_some_and(|name| is_chibi_backend_name(&name)) {
            return Ok(None);
        }
        if !profile.local_stack() {
            return Err(ChibiSettingsError::NotLocalProfile);
        }
        if !generative_enabled {
            return Err(ChibiSettingsError::GenerativeDisabled);
        }
        // The sidecar lines (with their endpoint) mean "Supertonic can be
        // chosen"; an endpoint alone would be a second voice with no owner.
        if get("AIVTUBER_TTS_SIDECAR").is_none() && get("AIVTUBER_TTS_ENDPOINT").is_some() {
            return Err(ChibiSettingsError::Conflict("AIVTUBER_TTS_ENDPOINT"));
        }
        Self::from_vars(get).map(Some)
    }

    /// The chibi variables alone, whatever voice is selected.
    pub fn from_vars(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, ChibiSettingsError> {
        let lower = |name: &str| get(name).map(|value| value.trim().to_ascii_lowercase());
        let model_dir = get(CHIBI_MODEL_DIR_VAR).ok_or(ChibiSettingsError::MissingModelDir)?;
        let int4 = match lower(CHIBI_WEIGHTS_VAR).as_deref() {
            None | Some("int8") => false,
            Some("int4") => true,
            Some(_) => return Err(ChibiSettingsError::InvalidWeights),
        };
        let mecari = match lower(CHIBI_READER_VAR).as_deref() {
            None | Some("yomi") => false,
            Some("mecari") => true,
            Some(_) => return Err(ChibiSettingsError::InvalidReader),
        };
        let pin = pin_for(int4, mecari);
        let voice = match lower(CHIBI_VOICE_VAR) {
            None => VOICES[0],
            Some(name) => VOICES
                .into_iter()
                .find(|voice| *voice == name)
                .ok_or(ChibiSettingsError::InvalidVoice)?,
        };
        let synth_timeout_ms = match get(CHIBI_TIMEOUT_VAR) {
            None => DEFAULT_TIMEOUT_MS,
            Some(value) => value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|ms| (1..=120_000).contains(ms))
                .ok_or(ChibiSettingsError::InvalidTimeout)?,
        };
        let amplitude_visemes = match lower(CHIBI_VISEMES_VAR).as_deref() {
            None | Some("1" | "true" | "yes" | "on") => true,
            Some("0" | "false" | "no" | "off") => false,
            Some(_) => return Err(ChibiSettingsError::InvalidFlag),
        };
        Ok(Self {
            config: ChibiConfig {
                model_dir: PathBuf::from(model_dir.trim()),
                pin,
                voice,
            },
            synth_timeout: Duration::from_millis(synth_timeout_ms),
            amplitude_visemes,
        })
    }

    /// These settings for another of the two voices and either reader (the
    /// weights and the directory stay). `voice` must be a chibi voice.
    pub fn with(&self, voice: LocalVoice, reader: ChibiReader) -> Self {
        let int4 = self.config.pin.model_id.contains("int4");
        let mut next = self.clone();
        next.config.pin = pin_for(int4, reader == ChibiReader::Mecari);
        next.config.voice = VOICES[usize::from(voice == LocalVoice::ChibiMio)];
        next
    }

    /// The environment's voice and reader.
    pub fn choice(&self) -> LocalChoice {
        LocalChoice {
            voice: if self.config.voice == VOICES[1] {
                LocalVoice::ChibiMio
            } else {
                LocalVoice::ChibiYamato
            },
            reader: if uses_mecari(&self.config.pin) {
                ChibiReader::Mecari
            } else {
                ChibiReader::Yomi
            },
        }
    }

    /// Whether every pinned file is there with the pinned size. The digests
    /// are checked when the voice is loaded.
    pub fn files_present(&self) -> bool {
        self.config.pin.files.iter().all(|file| {
            std::fs::metadata(self.config.model_dir.join(file.file_name))
                .is_ok_and(|meta| meta.is_file() && meta.len() == file.size)
        })
    }

    /// `model_alias` recorded in TTS provenance.
    pub fn model_alias(&self) -> String {
        format!("{}-{}", self.config.pin.model_id, self.config.voice)
    }
}

/// The running in-process bridge. Dropping it stops the listener.
pub struct ChibiBridge {
    handle: ServerHandle,
    tts_endpoint: String,
    settings: ChibiSettings,
}

impl ChibiBridge {
    /// Verify and load the models, then bind the bridge on an ephemeral
    /// loopback port. Either failure is a startup error.
    pub fn start(
        settings: ChibiSettings,
        audio_root: &Path,
        pack_root: &Path,
    ) -> Result<Self, String> {
        let synth = ChibiSynthesizer::load(&settings.config).map_err(|e| e.to_string())?;
        let (handle, tts_endpoint) = start_loopback_bridge(
            "chibi",
            synth,
            settings.synth_timeout,
            settings.amplitude_visemes,
            audio_root,
            pack_root,
        )?;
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

    pub fn settings(&self) -> &ChibiSettings {
        &self.settings
    }

    /// The adapter target of this voice.
    pub fn target(&self) -> TtsTarget {
        TtsTarget {
            endpoint: self.tts_endpoint.clone(),
            backend_name: aivtuber_adapters::speech_tts::chibi::BACKEND_NAME.to_owned(),
            model_alias: Some(self.settings.model_alias()),
            model_version: None,
        }
    }

    pub fn stats(&self) -> aivtuber_adapters::speech_tts::server::ServerStats {
        self.handle.stats()
    }

    /// Non-secret startup lines. The spoken text never appears.
    pub fn startup_lines(&self) -> Vec<String> {
        vec![
            format!(
                "chibi: model={} bridge={} visemes={} (CPU, in this process)",
                self.settings.model_alias(),
                aivtuber_adapters::endpoint_origin(&self.tts_endpoint),
                if self.settings.amplitude_visemes {
                    "amplitude"
                } else {
                    "off"
                },
            ),
            format!(
                "chibi: {}",
                if uses_mecari(&self.settings.config.pin) {
                    MECARI_LICENCE_NOTICE
                } else {
                    VOICE_LICENCE_NOTICE
                }
            ),
        ]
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

    fn resolve(pairs: &[(&str, &str)]) -> Result<Option<ChibiSettings>, ChibiSettingsError> {
        ChibiSettings::resolve(&lookup(pairs), CompositionProfile::Local, true)
    }

    const BASE: [(&str, &str); 2] = [
        (TTS_BACKEND_VAR, "chibi"),
        (CHIBI_MODEL_DIR_VAR, "models/chibi"),
    ];

    fn with(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        BASE.iter().chain(extra).copied().collect()
    }

    #[test]
    fn only_chibi_selects_this_backend_and_voicevox_stays_out_of_the_way() {
        assert_eq!(resolve(&[]), Ok(None));
        assert_eq!(resolve(&[(TTS_BACKEND_VAR, "voicevox")]), Ok(None));
        assert_eq!(resolve(&[(CHIBI_MODEL_DIR_VAR, "x")]), Ok(None));
        let pairs = [(TTS_BACKEND_VAR, " Chibi ")];
        assert_eq!(
            crate::VoicevoxSettings::resolve(&lookup(&pairs), CompositionProfile::Local, true),
            Ok(None)
        );
    }

    #[test]
    fn defaults_are_int8_yamato_with_visemes_and_every_variable_applies() {
        let settings = resolve(&BASE).unwrap().unwrap();
        assert_eq!(settings.config.model_dir, PathBuf::from("models/chibi"));
        assert_eq!(settings.synth_timeout, Duration::from_millis(12_000));
        assert!(settings.amplitude_visemes);
        assert_eq!(settings.model_alias(), "chibi-tts-int8-yamato");
        let settings = resolve(&with(&[
            (CHIBI_WEIGHTS_VAR, "INT4"),
            (CHIBI_VOICE_VAR, "Mio"),
            (CHIBI_TIMEOUT_VAR, "9000"),
            (CHIBI_VISEMES_VAR, "off"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(settings.model_alias(), "chibi-tts-int4-mio");
        assert_eq!(settings.synth_timeout, Duration::from_millis(9_000));
        assert!(!settings.amplitude_visemes);
        assert_eq!(
            resolve(&with(&[(CHIBI_READER_VAR, "yomi")]))
                .unwrap()
                .unwrap()
                .config
                .pin,
            CHIBI_INT8,
            "yomi is the unset default"
        );
        let settings = resolve(&with(&[(CHIBI_READER_VAR, "Mecari")]))
            .unwrap()
            .unwrap();
        assert_eq!(settings.model_alias(), "chibi-tts-int8-mecari-yamato");
    }

    #[test]
    fn misconfiguration_is_a_typed_error_naming_the_variable() {
        assert_eq!(
            ChibiSettings::resolve(&lookup(&BASE), CompositionProfile::Cached, true),
            Err(ChibiSettingsError::NotLocalProfile)
        );
        assert_eq!(
            ChibiSettings::resolve(&lookup(&BASE), CompositionProfile::Local, false),
            Err(ChibiSettingsError::GenerativeDisabled)
        );
        assert_eq!(
            resolve(&with(&[("AIVTUBER_TTS_ENDPOINT", "x")])),
            Err(ChibiSettingsError::Conflict("AIVTUBER_TTS_ENDPOINT"))
        );
        // The sidecar lines beside chibi mean Supertonic can be chosen (#625).
        assert!(
            resolve(&with(&[
                ("AIVTUBER_TTS_SIDECAR", "x"),
                ("AIVTUBER_TTS_ENDPOINT", "y"),
            ]))
            .is_ok()
        );
        assert_eq!(
            resolve(&[(TTS_BACKEND_VAR, "chibi")]),
            Err(ChibiSettingsError::MissingModelDir)
        );
        for (name, bad) in [
            (CHIBI_WEIGHTS_VAR, "f32"),
            (CHIBI_VOICE_VAR, "someone.wav"),
            (CHIBI_READER_VAR, "haqumei"),
            (CHIBI_TIMEOUT_VAR, "0"),
            (CHIBI_VISEMES_VAR, "maybe"),
        ] {
            let error = resolve(&with(&[(name, bad)])).unwrap_err().to_string();
            assert!(error.contains(name), "{name}={bad}: {error}");
        }
    }

    #[test]
    fn missing_model_files_refuse_the_start() {
        let root =
            std::env::temp_dir().join(format!("aivtuber-chibi-bridge-{}", std::process::id()));
        let settings = resolve(&[
            (TTS_BACKEND_VAR, "chibi"),
            (CHIBI_MODEL_DIR_VAR, "aivtuber-no-such-directory"),
        ])
        .unwrap()
        .unwrap();
        let error = ChibiBridge::start(settings, &root.join("audio"), &root)
            .err()
            .unwrap();
        assert_eq!(error, "chibi: the chibi-tts model is missing or unreadable");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Real weights through the bridge's own HTTP server, as the app uses it:
    /// `AIVTUBER_CHIBI_MODEL_DIR=... cargo test --release -p aivtuber-app chibi_live -- --ignored`
    #[test]
    #[ignore = "needs the chibi model files named by AIVTUBER_CHIBI_MODEL_DIR"]
    fn chibi_live_bridge_answers_with_a_24khz_mono_wav() {
        use std::io::{Read, Write};
        let dir = std::env::var(CHIBI_MODEL_DIR_VAR).expect("AIVTUBER_CHIBI_MODEL_DIR");
        let root = std::env::temp_dir().join(format!("aivtuber-chibi-live-{}", std::process::id()));
        let get = |name: &str| match name {
            TTS_BACKEND_VAR => Some("chibi".to_owned()),
            CHIBI_MODEL_DIR_VAR => Some(dir.clone()),
            _ => None,
        };
        let settings = ChibiSettings::resolve(&get, CompositionProfile::Local, true)
            .unwrap()
            .unwrap();
        let audio = root.join("audio");
        let bridge = ChibiBridge::start(settings, &audio, &root).unwrap();

        let (authority, path) = bridge
            .tts_endpoint()
            .strip_prefix("http://")
            .and_then(|rest| rest.split_once('/'))
            .unwrap();
        let body = r#"{"text":"こんにちは、今日もよろしくお願いします。","style":null,"voice_model":"v","viseme_mapping":"m"}"#;
        let mut stream = std::net::TcpStream::connect(authority).unwrap();
        write!(
            stream,
            "POST /{path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        assert!(reply.contains("\"duration_ms\""), "{reply}");

        let mut pending = vec![audio];
        let mut wavs = Vec::new();
        while let Some(next) = pending.pop() {
            for entry in std::fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else if path.extension().is_some_and(|e| e == "wav") {
                    wavs.push(path);
                }
            }
        }
        assert_eq!(wavs.len(), 1);
        let wav = std::fs::read(&wavs[0]).unwrap();
        assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "mono");
        assert_eq!(
            u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
            24_000
        );
        assert!(wav.len() > 24_000, "at least half a second of audio");
        drop(bridge);
        let _ = std::fs::remove_dir_all(&root);
    }
}
