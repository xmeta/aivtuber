//! chibi-tts for low-end CPUs (issue #611): a [`Synthesizer`] over the native
//! [`aivtuber_chibi`] runtime (vendored chibi-runtime v0.1.0), behind the same
//! server and wire contract as every other backend.
//!
//! * Every line goes text -> reading -> chibi-tts. The reader is chibi-yomi
//!   (with `words.tsv`) by default; the `*_MECARI` pins select Google's Mecari
//!   instead (issue #616), run as WebAssembly in this process.
//! * The operator places the pin's files in one directory. All are checked at
//!   start (size before anything is read, then SHA-256 of the very bytes that
//!   are loaded) and any failure refuses the start. Nothing is downloaded.
//! * The voice is one of the two bundled ones (`yamato`, `mio`), chosen by
//!   configuration; there is no reference audio of any kind.
//! * CPU only, one synthesis at a time on the server's thread, no child
//!   process. Text length, utterances and samples are bounded, the deadline
//!   stops the synthesis between sentences and model stages, and errors are
//!   fixed strings without the text.
//! * Deterministic: seed and speed are fixed, so the same text, voice and
//!   model files give the same audio.

use super::{GenerationSettings, Pcm, SynthError, Synthesizer};
use crate::speech_stt::pins::{ModelPin, PinnedFile, bundle_sha256};
/// Part of the [`ChibiSpeaker`] contract.
pub use aivtuber_chibi::SynthesizeError;
use aivtuber_chibi::{ChibiEngine, LoadError};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// `backend_name` recorded in TTS provenance.
pub const BACKEND_NAME: &str = "chibi-tts";
/// The bundled voices. Adding one is a training run upstream and out of scope.
pub const VOICES: [&str; 2] = ["yamato", "mio"];
/// Longest text one synthesis accepts: the loopback server's own default, so
/// a buffered (unphrased) reply the server admits is not refused here.
pub const MAX_TEXT_CHARS: usize = 500;

/// Hugging Face `simulacra-inc/chibi-tts` revision the voice pins come from.
pub const CHIBI_TTS_REVISION: &str = "dbf18c4be44f3f77beb3187d861aacb60336462f";
/// Hugging Face `simulacra-inc/chibi-yomi` revision the reading pins come from.
pub const CHIBI_YOMI_REVISION: &str = "d76d99c3c193db5bdd3086cb1723e80fb70749fd";

const ROLE_TTS: &str = "tts";
const ROLE_YOMI: &str = "yomi";
const ROLE_WORDS: &str = "words";
const ROLE_MECARI_WASM: &str = "mecari-wasm";
const ROLE_MECARI_MODEL: &str = "mecari-model";

/// Hugging Face `simulacra-inc/mecari-web` revision the Mecari pins come from:
/// Google's demo build of google/mecari commit
/// `00416d6d72baf77b68d848cb88bb68dd93cab6fe` and the model of its release
/// `models-20261217`.
pub const MECARI_REVISION: &str = "41b8a8faf84375525da1f8103066c6da9a260897";

const MECARI_WASM: PinnedFile = PinnedFile {
    role: ROLE_MECARI_WASM,
    file_name: "mecari_wasm_wrapper.wasm",
    size: 3_898_491,
    sha256: "69c14d61eba02209a4a400afef22d891a5647f79cde2496fe0b2b48e3bcadc1e",
};

/// The same bytes as `mecari_prons_pitch.bin.xz` of Google's release.
const MECARI_MODEL: PinnedFile = PinnedFile {
    role: ROLE_MECARI_MODEL,
    file_name: "mecari_prons_pitch.bin.xz",
    size: 25_312_888,
    sha256: "661a8400f6e15a846ba435a8cb00023c32d87fa724ef3b0850cb06c93bcef3d8",
};

/// chibi-yomi's dictionary, the same file for both weight types.
const WORDS: PinnedFile = PinnedFile {
    role: ROLE_WORDS,
    file_name: "words.tsv",
    size: 193_974,
    sha256: "81fe65501b38d1428b8b23b721163d4cd80a2add9789f30fa1b66f799c0e5c3e",
};

/// int8 weights (default). Sizes and digests are those of upstream's
/// `js/catalog.mjs` at tag v0.1.0, checked against the downloaded files.
pub const CHIBI_INT8: ModelPin = ModelPin {
    model_id: "chibi-tts-int8",
    files: &[
        PinnedFile {
            role: ROLE_TTS,
            file_name: "chibi-tts-int8.gguf",
            size: 5_050_656,
            sha256: "38b778d93e4defa6567f4ecf976be129b7e39ae456b16996d4a2fe670a248b66",
        },
        PinnedFile {
            role: ROLE_YOMI,
            file_name: "chibi-yomi-int8.gguf",
            size: 11_232_544,
            sha256: "340682bf27f951d72f36e963c93589c1267a05eaee698f82f9c539dc345feebc",
        },
        WORDS,
    ],
};

/// int4 weights: smaller files and less memory, about the same speed natively.
pub const CHIBI_INT4: ModelPin = ModelPin {
    model_id: "chibi-tts-int4",
    files: &[
        PinnedFile {
            role: ROLE_TTS,
            file_name: "chibi-tts-int4.gguf",
            size: 3_100_096,
            sha256: "1679d028b8a70e3fe5838b1b96be94ec3f97dd375dfd7122b038b9cdd1004fe2",
        },
        PinnedFile {
            role: ROLE_YOMI,
            file_name: "chibi-yomi-int4.gguf",
            size: 6_764_960,
            sha256: "a3257c28c7c8666c9918bcd59e9865098d94382af58bb515198816bade85a873",
        },
        WORDS,
    ],
};

/// [`CHIBI_INT8`]'s voice with Mecari as the reader.
pub const CHIBI_INT8_MECARI: ModelPin = ModelPin {
    model_id: "chibi-tts-int8-mecari",
    files: &[CHIBI_INT8.files[0], MECARI_WASM, MECARI_MODEL],
};

/// [`CHIBI_INT4`]'s voice with Mecari as the reader.
pub const CHIBI_INT4_MECARI: ModelPin = ModelPin {
    model_id: "chibi-tts-int4-mecari",
    files: &[CHIBI_INT4.files[0], MECARI_WASM, MECARI_MODEL],
};

/// Whether `pin` reads with Mecari.
pub fn uses_mecari(pin: &ModelPin) -> bool {
    pin.files.iter().any(|f| f.role == ROLE_MECARI_MODEL)
}

/// The start notice of a Mecari pin.
pub const MECARI_LICENCE_NOTICE: &str = "voice chibi-tts (simulacra-inc, Apache-2.0) with readings by Google's Mecari (Apache-2.0, not endorsed by Google); chibi-tts is distilled from Irodori-TTS v4.1-Small; keep an \"AI-generated voice\" disclosure on stream (docs/supply-chain.adoc)";

/// One-line notice printed at start.
pub const VOICE_LICENCE_NOTICE: &str = "voice chibi-tts with readings by chibi-yomi (simulacra-inc, Apache-2.0); chibi-tts is distilled from Irodori-TTS v4.1-Small and chibi-yomi was pretrained on Wikipedia text; keep an \"AI-generated voice\" disclosure on stream (docs/supply-chain.adoc)";

/// Operator configuration. Never taken from a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChibiConfig {
    /// The directory holding the files of `pin`.
    pub model_dir: PathBuf,
    pub pin: ModelPin,
    /// One of [`VOICES`].
    pub voice: &'static str,
}

/// Why the backend refused to start. Fixed texts: no path, byte or spoken text.
/// A problem with one of Mecari's files names the variables that select it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChibiStartError {
    Voice,
    /// A pinned file is missing or unreadable.
    Missing(&'static str),
    Size(&'static str),
    Digest(&'static str),
    Load(LoadError),
}

fn file_label(role: &str) -> &'static str {
    match role {
        ROLE_TTS => "the chibi-tts model",
        ROLE_YOMI => "the chibi-yomi model",
        ROLE_MECARI_WASM => {
            "mecari_wasm_wrapper.wasm (AIVTUBER_CHIBI_READER=mecari, AIVTUBER_CHIBI_MODEL_DIR)"
        }
        ROLE_MECARI_MODEL => {
            "mecari_prons_pitch.bin.xz (AIVTUBER_CHIBI_READER=mecari, AIVTUBER_CHIBI_MODEL_DIR)"
        }
        _ => "the chibi-yomi dictionary (words.tsv)",
    }
}

impl std::fmt::Display for ChibiStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Voice => write!(f, "chibi: the voice must be yamato or mio"),
            Self::Missing(role) => {
                write!(f, "chibi: {} is missing or unreadable", file_label(role))
            }
            Self::Size(role) => write!(f, "chibi: {} has the wrong size", file_label(role)),
            Self::Digest(role) => {
                write!(
                    f,
                    "chibi: {} does not match its SHA-256 pin",
                    file_label(role)
                )
            }
            Self::Load(error) => write!(f, "chibi: {error}"),
        }
    }
}

impl std::error::Error for ChibiStartError {}

/// Read one pinned file: the length is checked before anything is read, the
/// digest over the returned bytes, so what is checked is what is loaded.
fn read_pinned(dir: &Path, pinned: &PinnedFile) -> Result<Vec<u8>, ChibiStartError> {
    let missing = |_| ChibiStartError::Missing(pinned.role);
    let path = dir.join(pinned.file_name);
    // Not a FIFO or device, which could block the open.
    if !std::fs::metadata(&path).map_err(missing)?.is_file() {
        return Err(ChibiStartError::Missing(pinned.role));
    }
    let file = File::open(&path).map_err(missing)?;
    if file.metadata().map_err(missing)?.len() != pinned.size {
        return Err(ChibiStartError::Size(pinned.role));
    }
    let mut bytes = Vec::with_capacity(pinned.size as usize);
    file.take(pinned.size + 1)
        .read_to_end(&mut bytes)
        .map_err(missing)?;
    if bytes.len() as u64 != pinned.size {
        return Err(ChibiStartError::Size(pinned.role));
    }
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != pinned.sha256 {
        return Err(ChibiStartError::Digest(pinned.role));
    }
    Ok(bytes)
}

/// What the synthesizer needs from the engine; tests use a model-free double.
pub trait ChibiSpeaker: Send + Sync + 'static {
    fn speak(&self, text: &str, deadline: Instant) -> Result<Vec<f32>, SynthesizeError>;
    fn sample_rate(&self) -> u32;
}

struct EngineSpeaker {
    engine: ChibiEngine,
    voice: usize,
}

impl ChibiSpeaker for EngineSpeaker {
    fn speak(&self, text: &str, deadline: Instant) -> Result<Vec<f32>, SynthesizeError> {
        self.engine.synthesize(text, self.voice, deadline)
    }

    fn sample_rate(&self) -> u32 {
        self.engine.sample_rate()
    }
}

#[derive(Clone)]
pub struct ChibiSynthesizer {
    speaker: Arc<dyn ChibiSpeaker>,
    identity: String,
}

impl ChibiSynthesizer {
    /// Verify all the pin's files and load them. Synchronous: a bad or missing file
    /// is a refusal to start, never a degraded run.
    pub fn load(config: &ChibiConfig) -> Result<Self, ChibiStartError> {
        if !VOICES.contains(&config.voice) {
            return Err(ChibiStartError::Voice);
        }
        let file = |role: &'static str| {
            config
                .pin
                .files
                .iter()
                .find(|f| f.role == role)
                .ok_or(ChibiStartError::Missing(role))
                .and_then(|f| read_pinned(&config.model_dir, f))
        };
        let tts = file(ROLE_TTS)?;
        let engine = if uses_mecari(&config.pin) {
            let (wasm, model) = (file(ROLE_MECARI_WASM)?, file(ROLE_MECARI_MODEL)?);
            ChibiEngine::load_with_mecari(&tts, &wasm, model)
        } else {
            let (yomi, words) = (file(ROLE_YOMI)?, file(ROLE_WORDS)?);
            let words =
                String::from_utf8(words).map_err(|_| ChibiStartError::Load(LoadError::Words))?;
            ChibiEngine::load(&tts, &yomi, &words)
        }
        .map_err(ChibiStartError::Load)?;
        let voice = engine
            .voice_index(config.voice)
            .ok_or(ChibiStartError::Load(LoadError::Voices))?;
        Ok(Self::with_speaker(
            config,
            Arc::new(EngineSpeaker { engine, voice }),
        ))
    }

    /// A synthesizer over an already built speaker (the test double).
    pub fn with_speaker(config: &ChibiConfig, speaker: Arc<dyn ChibiSpeaker>) -> Self {
        // The server's content address does not know this backend's voice, so
        // it is part of the model identity. Bump `v2` when the front end or the
        // runtime changes the audio.
        let mut hasher = Sha256::new();
        hasher.update(b"aivtuber-chibi-v2\0");
        hasher.update(bundle_sha256(&config.pin).as_bytes());
        hasher.update(config.voice.as_bytes());
        let identity = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Self { speaker, identity }
    }
}

impl Synthesizer for ChibiSynthesizer {
    fn synthesize(
        &self,
        text: &str,
        _settings: &GenerationSettings,
        deadline: Instant,
    ) -> Result<Pcm, SynthError> {
        if text.chars().count() > MAX_TEXT_CHARS {
            return Err(SynthError::Engine(
                "chibi: text exceeds the backend limit".to_owned(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(SynthError::DeadlineExceeded);
        }
        // A panic in the vendored kernels (a shape the checks missed) is a
        // failed reply with a fixed message.
        let spoken = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.speaker.speak(text, deadline)
        }))
        .unwrap_or(Err(SynthesizeError::Engine));
        let samples = spoken.map_err(|error| match error {
            SynthesizeError::Deadline => SynthError::DeadlineExceeded,
            other => SynthError::Engine(other.to_string()),
        })?;
        Ok(Pcm {
            samples,
            sample_rate: self.speaker.sample_rate(),
        })
    }

    fn bundle_sha256(&self) -> &str {
        &self.identity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speech_tts::VoiceConfig;
    use crate::speech_tts::server::{DEFAULT_PATH, ServerConfig, TtsServer};
    use std::time::Duration;

    /// SHA-256 of the bytes `abc`.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const FAKE: ModelPin = ModelPin {
        model_id: "fake",
        files: &[
            PinnedFile {
                role: ROLE_TTS,
                file_name: "tts",
                size: 3,
                sha256: ABC,
            },
            PinnedFile {
                role: ROLE_YOMI,
                file_name: "yomi",
                size: 3,
                sha256: ABC,
            },
            PinnedFile {
                role: ROLE_WORDS,
                file_name: "words",
                size: 3,
                sha256: ABC,
            },
        ],
    };

    struct Double(Result<Vec<f32>, SynthesizeError>);

    impl ChibiSpeaker for Double {
        fn speak(&self, _: &str, _: Instant) -> Result<Vec<f32>, SynthesizeError> {
            self.0.clone()
        }
        fn sample_rate(&self) -> u32 {
            24_000
        }
    }

    fn config(dir: &Path, pin: ModelPin, voice: &'static str) -> ChibiConfig {
        ChibiConfig {
            model_dir: dir.to_path_buf(),
            pin,
            voice,
        }
    }

    fn run(synth: &ChibiSynthesizer, text: &str) -> Result<Pcm, SynthError> {
        let settings = GenerationSettings::for_text(text, VoiceConfig::default());
        synth.synthesize(text, &settings, Instant::now() + Duration::from_secs(5))
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("aivtuber-chibi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn each_of_the_three_files_is_required_and_checked_before_loading() {
        for (name, role) in [
            ("tts", ROLE_TTS),
            ("yomi", ROLE_YOMI),
            ("words", ROLE_WORDS),
        ] {
            let dir = temp_dir(name);
            for other in ["tts", "yomi", "words"] {
                std::fs::write(dir.join(other), "abc").unwrap();
            }
            let load = || {
                ChibiSynthesizer::load(&config(&dir, FAKE, "mio"))
                    .err()
                    .unwrap()
            };
            // All three pass: the refusal is now that `abc` is not a model.
            assert_eq!(load(), ChibiStartError::Load(LoadError::Tts));
            std::fs::write(dir.join(name), "abd").unwrap();
            assert_eq!(load(), ChibiStartError::Digest(role));
            std::fs::write(dir.join(name), "abcd").unwrap();
            assert_eq!(load(), ChibiStartError::Size(role));
            std::fs::remove_file(dir.join(name)).unwrap();
            assert_eq!(load(), ChibiStartError::Missing(role));
            let message = load().to_string();
            assert!(message.starts_with("chibi: "), "{message}");
            assert!(!message.contains(&*dir.to_string_lossy()), "{message}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn only_the_two_bundled_voices_load_and_each_is_its_own_audio_identity() {
        let dir = Path::new("unused");
        assert_eq!(
            ChibiSynthesizer::load(&config(dir, CHIBI_INT8, "someone")).err(),
            Some(ChibiStartError::Voice)
        );
        let identity = |pin, voice| {
            let double = Arc::new(Double(Ok(vec![0.0])));
            ChibiSynthesizer::with_speaker(&config(dir, pin, voice), double)
                .bundle_sha256()
                .to_owned()
        };
        assert_eq!(identity(CHIBI_INT8, "mio"), identity(CHIBI_INT8, "mio"));
        assert_ne!(identity(CHIBI_INT8, "mio"), identity(CHIBI_INT8, "yamato"));
        assert_ne!(identity(CHIBI_INT8, "mio"), identity(CHIBI_INT4, "mio"));
    }

    #[test]
    fn failures_are_typed_bounded_and_carry_no_text() {
        let synth = |result| {
            ChibiSynthesizer::with_speaker(
                &config(Path::new("unused"), CHIBI_INT8, "mio"),
                Arc::new(Double(result)),
            )
        };
        let pcm = run(&synth(Ok(vec![0.5; 24])), "やあ").unwrap();
        assert_eq!((pcm.samples.len(), pcm.sample_rate), (24, 24_000));
        let long = "あ".repeat(MAX_TEXT_CHARS + 1);
        assert!(matches!(
            run(&synth(Ok(vec![0.5])), &long),
            Err(SynthError::Engine(m)) if !m.contains('あ')
        ));
        assert_eq!(
            run(&synth(Err(SynthesizeError::Deadline)), "やあ"),
            Err(SynthError::DeadlineExceeded)
        );
        for error in [SynthesizeError::Engine, SynthesizeError::NoSpeech] {
            assert_eq!(
                run(&synth(Err(error)), "ひみつ"),
                Err(SynthError::Engine(error.to_string()))
            );
            assert!(!error.to_string().contains("ひみつ"));
        }
        let ok = synth(Ok(vec![0.5]));
        let settings = GenerationSettings::for_text("やあ", VoiceConfig::default());
        assert_eq!(
            ok.synthesize("やあ", &settings, Instant::now()),
            Err(SynthError::DeadlineExceeded)
        );
    }

    /// Panics or overruns when the text asks for it.
    struct Moody;

    impl ChibiSpeaker for Moody {
        fn speak(&self, text: &str, _: Instant) -> Result<Vec<f32>, SynthesizeError> {
            assert!(!text.starts_with("panic"), "a kernel panic");
            if text.starts_with("slow") {
                std::thread::sleep(Duration::from_millis(1_500));
            }
            Ok(vec![0.5; 2_400])
        }
        fn sample_rate(&self) -> u32 {
            24_000
        }
    }

    #[test]
    fn the_bridge_survives_a_panic_and_an_overrun_without_queueing() {
        use std::io::{Read, Write};
        let root = temp_dir("server");
        let synth = ChibiSynthesizer::with_speaker(
            &config(Path::new("unused"), CHIBI_INT8, "mio"),
            Arc::new(Moody),
        );
        let mut server = ServerConfig::new("127.0.0.1:0".parse().unwrap(), &root);
        server.synth_deadline = Duration::from_millis(400);
        let server = TtsServer::bind(server, Arc::new(synth)).unwrap();
        let addr = server.local_addr();
        let handle = server.spawn();
        let post = |text: &str| {
            let body = format!(
                r#"{{"text":"{text}","style":null,"voice_model":"v","viseme_mapping":"m"}}"#
            );
            let mut stream = std::net::TcpStream::connect(addr).unwrap();
            write!(
                stream,
                "POST {DEFAULT_PATH} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            let mut reply = String::new();
            stream.read_to_string(&mut reply).unwrap();
            reply[9..12].to_owned()
        };
        assert_eq!(post("panic"), "500");
        assert_eq!(post("after the panic"), "200");
        // The overrun is answered at the deadline; until its thread ends,
        // the next request is refused at once rather than queued.
        assert_ne!(post("slow"), "200");
        assert_eq!(post("while still busy"), "503");
        std::thread::sleep(Duration::from_millis(1_500));
        assert_eq!(post("afterwards"), "200");
        drop(handle);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn mecari_pins_are_their_own_identity_and_a_bad_file_names_the_variable() {
        for (mecari, yomi) in [
            (CHIBI_INT8_MECARI, CHIBI_INT8),
            (CHIBI_INT4_MECARI, CHIBI_INT4),
        ] {
            assert!(uses_mecari(&mecari) && !uses_mecari(&yomi));
            assert_eq!(mecari.files[0], yomi.files[0], "the same voice file");
            let identity = |pin| {
                let double = Arc::new(Double(Ok(vec![0.0])));
                ChibiSynthesizer::with_speaker(&config(Path::new("unused"), pin, "mio"), double)
                    .bundle_sha256()
                    .to_owned()
            };
            assert_ne!(identity(mecari), identity(yomi));
        }
        for role in [ROLE_MECARI_WASM, ROLE_MECARI_MODEL] {
            for error in [
                ChibiStartError::Missing(role),
                ChibiStartError::Size(role),
                ChibiStartError::Digest(role),
            ] {
                let message = error.to_string();
                assert!(message.contains("AIVTUBER_CHIBI_READER"), "{message}");
                assert!(message.contains("AIVTUBER_CHIBI_MODEL_DIR"), "{message}");
            }
        }
    }

    #[test]
    fn the_pins_are_well_formed_and_name_both_revisions() {
        for pin in [CHIBI_INT8, CHIBI_INT4] {
            let roles: Vec<_> = pin.files.iter().map(|f| f.role).collect();
            assert_eq!(roles, [ROLE_TTS, ROLE_YOMI, ROLE_WORDS]);
        }
        for pin in [CHIBI_INT8_MECARI, CHIBI_INT4_MECARI] {
            let roles: Vec<_> = pin.files.iter().map(|f| f.role).collect();
            assert_eq!(roles, [ROLE_TTS, ROLE_MECARI_WASM, ROLE_MECARI_MODEL]);
        }
        for pin in [CHIBI_INT8, CHIBI_INT4, CHIBI_INT8_MECARI, CHIBI_INT4_MECARI] {
            for file in pin.files {
                assert_eq!(file.sha256.len(), 64);
                assert!(file.size > 0 && file.size < 32 * 1024 * 1024);
            }
        }
        for revision in [CHIBI_TTS_REVISION, CHIBI_YOMI_REVISION, MECARI_REVISION] {
            assert_eq!(revision.len(), 40);
        }
    }

    /// The only test that runs real weights:
    /// `AIVTUBER_CHIBI_MODEL_DIR=<dir> cargo test -p aivtuber-adapters --release chibi_real -- --ignored`
    #[test]
    #[ignore = "needs the operator's chibi model files (AIVTUBER_CHIBI_MODEL_DIR)"]
    fn chibi_real_weights_speak_deterministically_and_honour_the_deadline() {
        let dir = PathBuf::from(std::env::var("AIVTUBER_CHIBI_MODEL_DIR").expect("model dir"));
        // The directory also needs Mecari's two files.
        for pin in [CHIBI_INT8, CHIBI_INT4, CHIBI_INT8_MECARI] {
            for voice in VOICES {
                let synth = ChibiSynthesizer::load(&config(&dir, pin, voice)).unwrap();
                let text = "今日はいい天気ですね。OBSで配信を始めます！";
                let pcm = run(&synth, text).unwrap();
                assert_eq!(pcm.sample_rate, 24_000);
                let seconds = pcm.samples.len() as f32 / 24_000.0;
                assert!((1.5..12.0).contains(&seconds), "{seconds}");
                let peak = pcm.samples.iter().fold(0.0_f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.05 && peak <= 0.991, "{peak}");
                assert_eq!(run(&synth, text).unwrap(), pcm);
                assert_eq!(
                    run(&synth, "。！？"),
                    Err(SynthError::Engine(SynthesizeError::NoSpeech.to_string()))
                );
                if uses_mecari(&pin) {
                    // Mecari logs a warning about this number; the host must take the log imports.
                    run(&synth, "999999999999999999999円です").unwrap();
                }
                let settings = GenerationSettings::for_text(text, VoiceConfig::default());
                let soon = Instant::now() + Duration::from_millis(20);
                assert_eq!(
                    synth.synthesize(text, &settings, soon),
                    Err(SynthError::DeadlineExceeded)
                );
            }
        }
    }
}
