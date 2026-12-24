//! Live voice settings for the `local` profile (issue #360).
//!
//! The operator picks the voice from the operation panel (or `aivtuberctl`):
//! the local voice, or Aivis Cloud with a model/speaker/style, tuning and a
//! credit line. This module owns the one piece of runtime state that follows,
//! next to [`crate::model_switch`]:
//!
//! * **One TTS wire contract, one failure path.** The app's normalized-HTTP TTS
//!   adapter keeps posting the same request; only its *target* changes
//!   ([`NormalizedHttpTtsAdapter::select_target`], shared by every clone). For
//!   the local voice the target is the supervised sidecar's endpoint, exactly as
//!   configured. For Aivis it is an in-process loopback bridge (the
//!   `local-tts-sidecar` server, the same one the `AIVTUBER_TTS_BACKEND=aivis-cloud`
//!   path uses) whose synthesizer is a [`SwapSynthesizer`], so a new model,
//!   style or tuning is a swap of the engine behind a running bridge. Failures
//!   (a bad key, no credit, no network) are the bridge's typed errors, which the
//!   adapter already maps to the generation fallback: the performer never
//!   freezes. The audio cache is keyed by the engine's identity, which holds the
//!   model, speaker, style and tuning, so audio made with one voice is never
//!   replayed for another.
//! * **Authority.** The only entry points are the `ProductionApp` methods that
//!   demand `voice.configure`, minted by `LocalControlIngress` (the same path as
//!   stop and mute, audited the same way). The bridge is started only on
//!   demand and dropped when the operator goes back to the local voice, which
//!   stops all egress.
//! * **The key.** It lives in its own file beside the settings (owner-only
//!   where the OS allows, atomic write), or in `AIVIS_API`, which wins. It is a
//!   `SecretString` from the moment it arrives: never in a response, a status,
//!   a log line or an audit record (a test drives every output with a sentinel).
//! * **Local voices (#625).** When [`LocalVoices`] are composed the operator
//!   also switches between Supertonic and the chibi voices. The voice is
//!   loaded on a thread; the old one keeps speaking until the new one is
//!   ready, and stays if it cannot be.
//! * **No blocking.** Everything here is small file I/O and in-process
//!   threads. The key check runs on its own thread and the composition loop
//!   only polls for its result; the model search never reaches this thread at
//!   all (the panel's HTTP layer proxies it).
//!
//! The preview is a one-shot override of the Thinking reply: the operator's
//! preview request arms [`PreviewSlot`] with the id of a panel chat line, and
//! [`PreviewThinking`] answers exactly that request with the fixed sentence
//! instead of calling the model. The line then takes the ordinary generation,
//! gate, TTS, scheduling and audio path, so it is audited, and mute and stop
//! apply to it like to any utterance.

use crate::local_voices::{LOAD_FAILED, LoadedVoice, LocalChoice, LocalVoices};
use aivtuber_adapters::speech_tts::aivis_cloud::{
    self, AivisCloudConfig, AivisCloudSynthesizer, DEFAULT_ENDPOINT,
};
use aivtuber_adapters::speech_tts::aivis_models::{self, KeyCheck};
use aivtuber_adapters::speech_tts::server::ServerHandle;
use aivtuber_adapters::speech_tts::supervisor::TtsSidecar;
use aivtuber_adapters::speech_tts::{SwapSynthesizer, Synthesizer};
use aivtuber_adapters::{NormalizedHttpTtsAdapter, SecretString, TtsTarget};
use aivtuber_domain::{
    BackendIdentity, ChibiReader, EngineError, EngineFuture, GeneratedReply, LocalVoice,
    ReplyDeltaSink, ThinkingEngine, ThinkingRequest, VOICE_PREVIEW_TEXT, VoiceBackend, VoicePatch,
    VoiceSettings, VoiceTuning, parse_voice_settings, render_voice_settings,
};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a replaced voice's bridge stays, for a request that already read
/// its address but has not connected. Requests it accepted finish anyway.
const RETIRE_AFTER: Duration = Duration::from_secs(2);

pub const VOICE_SETTINGS_VAR: &str = "AIVTUBER_VOICE_SETTINGS";
pub const AIVIS_KEY_FILE_VAR: &str = "AIVTUBER_AIVIS_KEY_FILE";
/// A key file larger than this is ignored, not read.
pub const MAX_KEY_FILE_BYTES: u64 = 512;
/// Longest accepted API key, in characters.
pub const MAX_KEY_CHARS: usize = 256;
const KEY_CHECK_TIMEOUT: Duration = Duration::from_secs(8);

/// Where the voice choice and the key are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoicePaths {
    pub settings: PathBuf,
    pub key_file: PathBuf,
}

/// Everything the controller needs that is neither the choice nor the key.
#[derive(Debug, Clone)]
pub struct VoiceEnvironment {
    pub paths: VoicePaths,
    /// `AIVIS_API`, when set: it wins over the key file.
    pub env_key: Option<SecretString>,
    /// Aivis Cloud origin (`AIVTUBER_AIVIS_ENDPOINT`, `https://` unless loopback).
    pub endpoint: String,
    /// Budget for one synthesis.
    pub synth_timeout: Duration,
    pub amplitude_visemes: bool,
    pub audio_root: PathBuf,
    pub pack_root: PathBuf,
}

impl VoiceEnvironment {
    pub fn default_endpoint() -> String {
        DEFAULT_ENDPOINT.to_owned()
    }
}

// ---- files ----

/// Replaces `path` with `text` (temp file in the same directory, then rename,
/// so a crash leaves the old or the new file, never half of one).
pub(crate) fn write_atomic(path: &Path, text: &str, owner_only: bool) -> std::io::Result<()> {
    let mut temp = path.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    let result = (|| {
        create_private(&temp, owner_only)?;
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// Creates (truncates) `path`; with `owner_only` it is restricted to the owner
/// *before* any content is written, so the secret never sits in a file others
/// can read.
fn create_private(path: &Path, owner_only: bool) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        if owner_only {
            options.mode(0o600);
        }
        options.open(path).map(drop)
    }
    #[cfg(not(unix))]
    {
        std::fs::File::create(path)?;
        if owner_only {
            restrict_to_owner(path);
        }
        Ok(())
    }
}

/// Windows: drop the inherited permissions and grant the owner alone (the
/// well-known `OWNER RIGHTS` identity), through the system `icacls`, by absolute
/// path (never a PATH lookup). Best effort: a failure is reported, not fatal.
#[cfg(not(unix))]
fn restrict_to_owner(path: &Path) {
    if !cfg!(windows) {
        return;
    }
    let root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("C:\\Windows"), PathBuf::from);
    let status = std::process::Command::new(root.join("System32").join("icacls.exe"))
        .arg(path)
        .args(["/inheritance:r", "/grant:r", "*S-1-3-4:(F)"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if !status.is_ok_and(|s| s.success()) {
        eprintln!("voice: could not restrict the API key file to its owner; check its permissions");
    }
}

pub(crate) fn write_voice_settings(path: &Path, settings: &VoiceSettings) -> std::io::Result<()> {
    let text = render_voice_settings(settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    write_atomic(path, &text, false)
}

/// The saved settings, or `None` when the file is missing, too large or not
/// exactly the documented shape.
pub fn read_voice_settings(path: &Path) -> Option<VoiceSettings> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(aivtuber_domain::MAX_VOICE_SETTINGS_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    parse_voice_settings(&bytes)
}

/// A key: 1..=[`MAX_KEY_CHARS`] characters, no whitespace or control characters.
pub fn is_valid_key(key: &str) -> bool {
    !key.is_empty()
        && key.chars().count() <= MAX_KEY_CHARS
        && !key.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The key stored in `path`, if the file holds a valid one.
pub fn read_key_file(path: &Path) -> Option<SecretString> {
    let file = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_KEY_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_KEY_FILE_BYTES {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let key = text.trim();
    is_valid_key(key).then(|| SecretString::new(key))
}

pub(crate) fn write_key_file(path: &Path, key: &str) -> std::io::Result<()> {
    write_atomic(path, &format!("{key}\n"), true)
}

// ---- preview ----

/// Which panel chat line, if any, the preview has armed.
#[derive(Debug, Clone, Default)]
pub struct PreviewSlot(Arc<Mutex<Option<String>>>);

impl PreviewSlot {
    fn arm(&self, event_id: &str) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(event_id.to_owned());
    }

    fn disarm(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// True exactly once, for the armed event id.
    fn take_if(&self, event_id: Option<&str>) -> bool {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match (slot.as_deref(), event_id) {
            (Some(armed), Some(id)) if armed == id => {
                *slot = None;
                true
            }
            _ => false,
        }
    }
}

/// Answers the armed preview request with the fixed sentence and everything
/// else with the wrapped engine. The decision is data the operator armed: the
/// request's text, a viewer's chat or a model never selects it.
pub struct PreviewThinking {
    inner: Arc<dyn ThinkingEngine>,
    slot: PreviewSlot,
}

impl PreviewThinking {
    pub fn new(inner: Arc<dyn ThinkingEngine>, slot: PreviewSlot) -> Self {
        Self { inner, slot }
    }

    fn reply() -> GeneratedReply {
        GeneratedReply {
            text: VOICE_PREVIEW_TEXT.to_owned(),
            usage: None,
        }
    }
}

impl ThinkingEngine for PreviewThinking {
    fn generate<'a>(&'a self, request: &'a ThinkingRequest) -> EngineFuture<'a, GeneratedReply> {
        if self.slot.take_if(request.input.event_id.as_deref()) {
            return Box::pin(async { Ok(Self::reply()) });
        }
        self.inner.generate(request)
    }

    fn streams(&self) -> bool {
        self.inner.streams()
    }

    fn generate_streaming(
        &self,
        request: &ThinkingRequest,
        timeout: Duration,
        sink: &mut dyn ReplyDeltaSink,
    ) -> Option<Result<GeneratedReply, EngineError>> {
        if self.slot.take_if(request.input.event_id.as_deref()) {
            let _ = sink.push(VOICE_PREVIEW_TEXT);
            return Some(Ok(Self::reply()));
        }
        self.inner.generate_streaming(request, timeout, sink)
    }

    fn generate_with_timeout<'a>(
        &'a self,
        request: &'a ThinkingRequest,
        timeout: Duration,
    ) -> EngineFuture<'a, GeneratedReply> {
        if self.slot.take_if(request.input.event_id.as_deref()) {
            return Box::pin(async { Ok(Self::reply()) });
        }
        self.inner.generate_with_timeout(request, timeout)
    }

    fn identity(&self) -> BackendIdentity {
        self.inner.identity()
    }
}

// ---- status ----

/// What the operator sees (panel and `aivtuberctl status`). No key, ever.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceStatus {
    /// The voice that is speaking now: `local` or `aivis`.
    pub backend: String,
    pub model_uuid: Option<String>,
    pub model_name: Option<String>,
    pub speaker_uuid: Option<String>,
    pub style_id: Option<u8>,
    pub tuning: VoiceTuning,
    pub credit: Option<String>,
    pub key: VoiceKeyStatus,
    /// The most recent Aivis failure (a status code or an I/O kind), until the
    /// next success or change.
    pub last_error: Option<String>,
    /// Why the last change could not be saved, if it could not.
    pub save_error: Option<String>,
    pub preview_text: String,
    /// The local voices; absent when they cannot be switched (#625).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local: Option<LocalVoiceStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalVoiceStatus {
    /// The local voice in use (speaking now unless the backend is `aivis`).
    pub active: LocalVoice,
    pub reader: ChibiReader,
    pub loading: Option<LocalVoice>,
    pub voices: Vec<LocalOption<LocalVoice>>,
    pub readers: Vec<LocalOption<ChibiReader>>,
    /// Why the last switch (or the saved choice at start) did not happen.
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalOption<T> {
    pub id: T,
    /// Why it cannot be chosen; `None` when it can.
    pub unavailable: Option<String>,
}

/// A voice being loaded.
struct Pending {
    want: LocalChoice,
    /// The operator's request; `None` for the saved choice restored at start.
    patch: Option<VoicePatch>,
    receiver: Receiver<Result<LoadedVoice, &'static str>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceKeyStatus {
    pub set: bool,
    /// `environment` (AIVIS_API, wins) or `file`.
    pub source: Option<String>,
    /// `unchecked`, `checking`, `valid`, `rejected`, `network_error` or `unexpected`.
    pub check: String,
}

enum CheckState {
    Unchecked,
    Checking(Receiver<KeyCheck>),
    Done(KeyCheck),
}

/// The running in-process bridge to Aivis Cloud. Dropping it stops the listener.
struct Bridge {
    _handle: ServerHandle,
    endpoint: String,
    synth: SwapSynthesizer,
}

pub struct VoiceController {
    env: VoiceEnvironment,
    adapter: NormalizedHttpTtsAdapter,
    local_target: TtsTarget,
    /// Opens the supervised-sidecar liveness gate while Aivis is speaking.
    bypass: Arc<AtomicBool>,
    preview: PreviewSlot,
    settings: VoiceSettings,
    file_key: Option<SecretString>,
    check: CheckState,
    bridge: Option<Bridge>,
    save_error: Option<String>,
    preview_seq: u64,
    pending_preview: Option<String>,
    local: Option<LocalVoices>,
    active: LocalChoice,
    pending: Option<Pending>,
    engine: Option<Box<dyn Any + Send>>,
    retired: Option<(Instant, Box<dyn Any + Send>)>,
    sidecar: Option<TtsSidecar>,
    local_error: Option<&'static str>,
}

impl fmt::Debug for VoiceController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceController")
            .field("backend", &self.settings.backend)
            .finish_non_exhaustive()
    }
}

fn aivis_target(bridge_endpoint: &str, settings: &VoiceSettings) -> TtsTarget {
    TtsTarget {
        endpoint: bridge_endpoint.to_owned(),
        backend_name: aivis_cloud::BACKEND_NAME.to_owned(),
        model_alias: settings
            .model_uuid
            .as_deref()
            .map(|model| aivis_cloud::model_alias(model, settings.style_id)),
        model_version: Some(settings.tuning.identity()),
    }
}

impl VoiceController {
    /// `adapter` is a clone of the one the pipeline owns; its current target is
    /// the local voice. `initial` is what the settings file said (or the
    /// default); an Aivis choice that cannot start (no key) begins on the local
    /// voice and says so.
    pub fn new(
        env: VoiceEnvironment,
        adapter: NormalizedHttpTtsAdapter,
        bypass: Arc<AtomicBool>,
        preview: PreviewSlot,
        initial: VoiceSettings,
    ) -> Self {
        let file_key = read_key_file(&env.paths.key_file);
        let local_target = adapter.target();
        let mut controller = Self {
            env,
            adapter,
            local_target,
            bypass,
            preview,
            settings: VoiceSettings {
                backend: VoiceBackend::Local,
                ..initial.clone()
            },
            file_key,
            check: CheckState::Unchecked,
            bridge: None,
            save_error: None,
            preview_seq: 0,
            pending_preview: None,
            local: None,
            active: LocalChoice {
                voice: LocalVoice::Supertonic,
                reader: ChibiReader::Yomi,
            },
            pending: None,
            engine: None,
            retired: None,
            sidecar: None,
            local_error: None,
        };
        if initial.backend == VoiceBackend::Aivis {
            match controller.activate(&initial) {
                Ok(()) => {
                    controller.settings = initial;
                    eprintln!(
                        "voice: aivis-cloud active ({}); reply text is sent to Aivis Cloud",
                        controller.settings.audit_summary()
                    );
                }
                Err(reason) => eprintln!(
                    "voice: the saved Aivis Cloud voice is not started ({reason}); using the local voice"
                ),
            }
        }
        controller
    }

    /// Compose local voice switching (#625). The adapter is on
    /// `local.default`, and `engine` is what that voice needs alive. A saved
    /// choice that differs is loaded now, in the background.
    pub fn with_local_voices(
        mut self,
        local: LocalVoices,
        engine: Option<Box<dyn Any + Send>>,
    ) -> Self {
        self.active = local.default;
        let want = LocalChoice {
            voice: self.settings.local_voice.unwrap_or(self.active.voice),
            reader: self.settings.chibi_reader.unwrap_or(self.active.reader),
        };
        let unavailable = local.unavailable(want);
        self.local = Some(local);
        self.engine = engine;
        if self.settings.backend == VoiceBackend::Local {
            self.bypass.store(self.local_bypass(), Ordering::Release);
        }
        if self.needs_load(want) {
            match unavailable {
                None => {
                    if let Err(reason) = self.start_load(want, None) {
                        eprintln!("voice: {reason}");
                    }
                }
                Some(reason) => {
                    self.local_error = Some("saved_unavailable");
                    eprintln!(
                        "voice: the saved voice {} is not available ({reason}); using {}",
                        want.voice.as_str(),
                        self.active.voice.as_str()
                    );
                }
            }
        } else {
            self.active = want;
        }
        self
    }

    /// The sidecar's state is irrelevant while another local voice speaks.
    fn local_bypass(&self) -> bool {
        self.local.is_some() && self.active.voice != LocalVoice::Supertonic
    }

    /// Whether `want` sounds different from the voice in use (the reader does
    /// not matter to Supertonic).
    fn needs_load(&self, want: LocalChoice) -> bool {
        want.voice != self.active.voice
            || (want.voice != LocalVoice::Supertonic && want.reader != self.active.reader)
    }

    /// The supervised sidecar should be running for Supertonic and is not.
    fn sidecar_down(&self) -> bool {
        self.local.as_ref().is_some_and(|local| {
            local.sidecar_managed && !local.sidecar_alive.load(Ordering::Acquire)
        })
    }

    fn start_load(&mut self, want: LocalChoice, patch: Option<VoicePatch>) -> Result<(), String> {
        let local = self.local.as_ref().ok_or("no local voices")?;
        let load = Arc::clone(&local.load);
        let (sender, receiver) = channel();
        std::thread::Builder::new()
            .name("voice-load".to_owned())
            .spawn(move || {
                let _ = sender.send(load(want));
            })
            .map_err(|_| "cannot start loading the voice".to_owned())?;
        self.local_error = None;
        self.pending = Some(Pending {
            want,
            patch,
            receiver,
        });
        Ok(())
    }

    fn finish_load(&mut self, pending: Pending, result: Result<LoadedVoice, &'static str>) {
        let Pending { want, patch, .. } = pending;
        let name = want.voice.as_str();
        let failed = |controller: &mut Self, reason: &'static str| {
            controller.local_error = Some(reason);
            eprintln!("voice: could not switch to {name} ({reason}); the voice is unchanged");
        };
        let loaded = match result {
            Ok(loaded) => loaded,
            Err(reason) => return failed(self, reason),
        };
        if let Some(child) = loaded.sidecar {
            self.sidecar = Some(child);
            if let Some(local) = &self.local {
                local.sidecar_alive.store(true, Ordering::Release);
            }
        }
        let next = match &patch {
            Some(patch) => match self.settings.apply(patch) {
                Ok(next) => Some(next),
                Err(_) => return failed(self, LOAD_FAILED),
            },
            None => None,
        };
        // A restored choice leaves a saved Aivis voice speaking.
        let speaks = next.is_some() || self.settings.backend == VoiceBackend::Local;
        if speaks && self.adapter.select_target(loaded.target.clone()).is_err() {
            return failed(self, LOAD_FAILED);
        }
        self.local_target = loaded.target;
        self.active = want;
        self.retired =
            std::mem::replace(&mut self.engine, loaded.engine).map(|old| (Instant::now(), old));
        if speaks {
            self.bridge = None;
            self.bypass.store(self.local_bypass(), Ordering::Release);
        }
        if let Some(next) = next {
            eprintln!("voice: applied: {}", next.audit_summary());
            self.settings = next;
            self.save();
        }
        eprintln!(
            "voice: local voice is now {name} (reader {})",
            want.reader.as_str()
        );
    }

    /// Finished loads, a sidecar that exited and engines due to be dropped.
    fn poll_local(&mut self) -> bool {
        if self
            .retired
            .as_ref()
            .is_some_and(|(since, _)| since.elapsed() >= RETIRE_AFTER)
        {
            self.retired = None;
        }
        if let Some(child) = self.sidecar.as_mut()
            && (!child.is_alive() || !child.output_open())
        {
            self.sidecar = None;
            if let Some(local) = &self.local {
                local.sidecar_alive.store(false, Ordering::Release);
            }
            self.local_error = Some("sidecar_exited");
            eprintln!("tts_sidecar: exited; choose Supertonic again to restart it");
        }
        let Some(pending) = &self.pending else {
            return false;
        };
        let result = match pending.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Err(LOAD_FAILED),
        };
        if let Some(pending) = self.pending.take() {
            self.finish_load(pending, result);
        }
        true
    }

    pub fn endpoint(&self) -> &str {
        &self.env.endpoint
    }

    fn effective_key(&self) -> Option<(SecretString, &'static str)> {
        match (&self.env.env_key, &self.file_key) {
            (Some(key), _) => Some((key.clone(), "environment")),
            (None, Some(key)) => Some((key.clone(), "file")),
            (None, None) => None,
        }
    }

    /// Point the TTS path at Aivis Cloud with `settings` (a model and the
    /// credit line were checked by the caller). Starts the bridge on first use
    /// and swaps the engine behind it afterwards. Nothing changes on failure.
    fn activate(&mut self, settings: &VoiceSettings) -> Result<(), String> {
        let (key, _) = self
            .effective_key()
            .ok_or_else(|| "set the Aivis API key first".to_owned())?;
        let model = settings
            .model_uuid
            .clone()
            .ok_or_else(|| "choose a model first".to_owned())?;
        let mut config = AivisCloudConfig::new(self.env.endpoint.clone(), key, model);
        config.speaker_uuid = settings.speaker_uuid.clone();
        config.style_id = settings.style_id;
        config.tuning = settings.tuning;
        let synth: Arc<dyn Synthesizer> =
            Arc::new(AivisCloudSynthesizer::new(&config).map_err(|error| error.to_string())?);
        let endpoint = match &self.bridge {
            Some(bridge) => {
                bridge.synth.swap(synth);
                bridge.endpoint.clone()
            }
            None => {
                let swap = SwapSynthesizer::new(synth);
                let (handle, endpoint) = crate::voicevox_bridge::start_loopback_bridge(
                    aivtuber_adapters::speech_tts::aivis_cloud::LOG_NAME,
                    swap.clone(),
                    self.env.synth_timeout,
                    self.env.amplitude_visemes,
                    &self.env.audio_root,
                    &self.env.pack_root,
                )?;
                self.bridge = Some(Bridge {
                    _handle: handle,
                    endpoint: endpoint.clone(),
                    synth: swap,
                });
                endpoint
            }
        };
        self.adapter
            .select_target(aivis_target(&endpoint, settings))
            .map_err(|error| error.to_string())?;
        self.bypass.store(true, Ordering::Release);
        Ok(())
    }

    /// Back to the local voice: the next request goes to the sidecar again and
    /// the bridge (and with it all egress) is gone.
    fn deactivate(&mut self) {
        let _ = self.adapter.select_target(self.local_target.clone());
        self.bypass.store(self.local_bypass(), Ordering::Release);
        self.bridge = None;
    }

    fn save(&mut self) {
        self.save_error = write_voice_settings(&self.env.paths.settings, &self.settings)
            .err()
            .map(|error| format!("could not save the voice settings ({:?})", error.kind()));
        if let Some(message) = &self.save_error {
            eprintln!("voice: {message}");
        }
    }

    /// Apply a patch (the JSON text of a [`VoicePatch`]). Returns a short
    /// outcome for the operator and the audit record: no key and no free text.
    pub fn apply(&mut self, patch_json: &str) -> Result<String, String> {
        let patch = VoicePatch::parse(patch_json).map_err(|e| format!("refused: {e}"))?;
        // Only another voice waits for a load. Going back to local (which
        // stops egress) and tuning never do.
        if self.pending.is_some()
            && (patch.local_voice.is_some()
                || patch.chibi_reader.is_some()
                || patch.backend == Some(VoiceBackend::Aivis))
        {
            return Err("refused: a voice is still loading".to_owned());
        }
        let next = self
            .settings
            .apply(&patch)
            .map_err(|e| format!("refused: {e}"))?;
        if next.backend == VoiceBackend::Local
            && let Some(local) = &self.local
        {
            // What the request does not name stays as it is now, so a saved
            // voice that is unavailable never blocks the way back to local.
            let want = LocalChoice {
                voice: patch.local_voice.unwrap_or(self.active.voice),
                reader: patch.chibi_reader.unwrap_or(self.active.reader),
            };
            // Choosing Supertonic by name also restarts a stopped sidecar.
            let restart = patch.local_voice == Some(LocalVoice::Supertonic) && self.sidecar_down();
            if let Some(reader) = patch.chibi_reader
                && let Some(reason) = local.reader_reason(reader)
            {
                return Err(format!("refused: that reader is not available ({reason})"));
            }
            if self.needs_load(want) || restart {
                if let Some(reason) = local.unavailable(want) {
                    return Err(format!("refused: that voice is not available ({reason})"));
                }
                self.start_load(want, Some(patch))
                    .map_err(|reason| format!("refused: {reason}"))?;
                return Ok(format!(
                    "loading: local={} reader={}",
                    want.voice.as_str(),
                    want.reader.as_str()
                ));
            }
            self.active = want;
            self.local_error = None;
        }
        match next.backend {
            VoiceBackend::Aivis => self
                .activate(&next)
                .map_err(|reason| format!("refused: {reason}"))?,
            VoiceBackend::Local => {
                if self.settings.backend == VoiceBackend::Aivis {
                    self.deactivate();
                }
            }
        }
        let detail = format!("applied: {}", next.audit_summary());
        eprintln!("voice: {detail}");
        self.settings = next;
        self.save();
        Ok(detail)
    }

    /// Store the key in its own file. `AIVIS_API`, when set, still wins; the
    /// stored key is used once that variable is gone.
    pub fn set_key(&mut self, key: &str) -> Result<String, String> {
        let key = key.trim();
        if !is_valid_key(key) {
            return Err("refused: the key is empty, too long or has whitespace".to_owned());
        }
        write_key_file(&self.env.paths.key_file, key)
            .map_err(|error| format!("refused: cannot store the key ({:?})", error.kind()))?;
        self.file_key = Some(SecretString::new(key));
        // The key in use may have changed (the environment still wins): a new
        // check is what tells the operator whether it works.
        if self.env.env_key.is_none() {
            self.rebuild_active_engine();
            let _ = self.check_key();
            Ok("key set; checking it".to_owned())
        } else {
            self.check = CheckState::Unchecked;
            Ok(
                "key set (the AIVIS_API environment variable is in use and takes precedence)"
                    .to_owned(),
            )
        }
    }

    /// The active Aivis engine holds the old key; build it again with the new.
    fn rebuild_active_engine(&mut self) {
        if self.settings.backend == VoiceBackend::Aivis {
            let current = self.settings.clone();
            if let Err(reason) = self.activate(&current) {
                eprintln!("voice: could not apply the new key to the running voice ({reason})");
            }
        }
    }

    /// Forget the stored key. Without a key (and no `AIVIS_API`) Aivis cannot
    /// speak, so it goes back to the local voice.
    pub fn remove_key(&mut self) -> Result<String, String> {
        match std::fs::remove_file(&self.env.paths.key_file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "refused: cannot remove the key ({:?})",
                    error.kind()
                ));
            }
        }
        self.file_key = None;
        self.check = CheckState::Unchecked;
        if self.env.env_key.is_some() {
            return Ok("key removed (the AIVIS_API environment variable is still set)".to_owned());
        }
        if self.settings.backend == VoiceBackend::Aivis {
            self.deactivate();
            self.settings.backend = VoiceBackend::Local;
            self.save();
            return Ok("key removed; back on the local voice".to_owned());
        }
        Ok("key removed".to_owned())
    }

    /// Ask the service whether the key works, on a background thread.
    pub fn check_key(&mut self) -> Result<String, String> {
        self.poll();
        if matches!(self.check, CheckState::Checking(_)) {
            return Err("refused: a key check is already running".to_owned());
        }
        let (key, _) = self
            .effective_key()
            .ok_or_else(|| "refused: no key is set".to_owned())?;
        let endpoint = self.env.endpoint.clone();
        let (sender, receiver) = channel();
        let spawned = std::thread::Builder::new()
            .name("aivis-key-check".to_owned())
            .spawn(move || {
                let outcome = aivis_models::check_api_key(&endpoint, &key, KEY_CHECK_TIMEOUT)
                    .unwrap_or(KeyCheck::NetworkError);
                let _ = sender.send(outcome);
            });
        if spawned.is_err() {
            return Err("refused: cannot start the key check".to_owned());
        }
        self.check = CheckState::Checking(receiver);
        Ok("checking the key".to_owned())
    }

    /// Collect a finished key check; `true` when a result was applied (the
    /// published panel state is then stale). Never blocks.
    pub fn poll(&mut self) -> bool {
        let loaded = self.poll_local();
        let CheckState::Checking(receiver) = &self.check else {
            return loaded;
        };
        let outcome = match receiver.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return loaded,
            Err(TryRecvError::Disconnected) => KeyCheck::NetworkError,
        };
        eprintln!("voice: key check {}", check_name(Some(outcome)));
        self.check = CheckState::Done(outcome);
        true
    }

    /// Arm the preview for the next panel line and return its event id and
    /// sequence. `None` if one is already waiting to be submitted.
    pub fn request_preview(&mut self) -> Result<String, String> {
        if self.pending_preview.is_some() {
            return Err("refused: a preview is already waiting".to_owned());
        }
        self.preview_seq += 1;
        let event_id = format!("voice-preview-{}", self.preview_seq);
        self.pending_preview = Some(event_id);
        Ok("preview queued".to_owned())
    }

    /// The preview waiting to be submitted as a panel chat line: its event id
    /// and sequence. Armed here, so the Thinking override and the line it
    /// answers are decided in one place.
    pub fn take_pending_preview(&mut self) -> Option<(String, u64)> {
        let event_id = self.pending_preview.take()?;
        self.preview.arm(&event_id);
        Some((event_id, self.preview_seq))
    }

    /// The line was not admitted: nothing will consume the override.
    pub fn cancel_preview(&mut self) {
        self.preview.disarm();
    }

    pub fn status(&self) -> VoiceStatus {
        let key = self.effective_key();
        let check = match &self.check {
            CheckState::Unchecked => "unchecked",
            CheckState::Checking(_) => "checking",
            CheckState::Done(outcome) => check_name(Some(*outcome)),
        };
        VoiceStatus {
            backend: self.settings.backend.as_str().to_owned(),
            model_uuid: self.settings.model_uuid.clone(),
            model_name: self.settings.model_name.clone(),
            speaker_uuid: self.settings.speaker_uuid.clone(),
            style_id: self.settings.style_id,
            tuning: self.settings.tuning,
            credit: self.settings.credit.clone(),
            key: VoiceKeyStatus {
                set: key.is_some(),
                source: key.map(|(_, source)| source.to_owned()),
                check: check.to_owned(),
            },
            last_error: self
                .bridge
                .as_ref()
                .and_then(|bridge| bridge.synth.last_error()),
            save_error: self.save_error.clone(),
            preview_text: VOICE_PREVIEW_TEXT.to_owned(),
            local: self.local.as_ref().map(|local| LocalVoiceStatus {
                active: self.active.voice,
                reader: self.active.reader,
                loading: self.pending.as_ref().map(|p| p.want.voice),
                voices: LocalVoice::ALL
                    .into_iter()
                    .map(|voice| LocalOption {
                        id: voice,
                        unavailable: local
                            .unavailable(LocalChoice {
                                voice,
                                reader: self.active.reader,
                            })
                            .map(str::to_owned),
                    })
                    .collect(),
                readers: ChibiReader::ALL
                    .into_iter()
                    .map(|reader| LocalOption {
                        id: reader,
                        unavailable: local.reader_reason(reader).map(str::to_owned),
                    })
                    .collect(),
                error: self.local_error.map(str::to_owned),
            }),
        }
    }

    /// Stop the bridge (all egress) at shutdown.
    pub fn shutdown(&mut self) {
        self.deactivate();
        self.pending = None;
        self.engine = None;
        self.retired = None;
        self.sidecar = None;
    }
}

fn check_name(check: Option<KeyCheck>) -> &'static str {
    match check {
        None => "unchecked",
        Some(KeyCheck::Valid) => "valid",
        Some(KeyCheck::Rejected) => "rejected",
        Some(KeyCheck::NetworkError) => "network_error",
        Some(KeyCheck::Unexpected) => "unexpected",
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use aivtuber_adapters::NormalizedHttpTtsConfig;
    use aivtuber_adapters::speech_tts::ToneSynthesizer;
    use aivtuber_adapters::speech_tts::aivis_cloud_fake::{FakeAivisBehaviour, FakeAivisCloud};
    use aivtuber_adapters::speech_tts::server::{DEFAULT_PATH, ServerConfig, TtsServer};
    use aivtuber_domain::SpeechRequest;

    const MODEL: &str = "a59cb814-0083-4369-8542-f51a29e72af7";
    const SPEAKER: &str = "e756b8e4-b606-4e15-99b1-3f9c6a1b2317";
    const KEY: &str = "sk-voice-SENTINEL-KEY-0123456789";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aivtuber-360-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A local sidecar double (the `local-tts-sidecar` server with a tone
    /// engine) and the adapter that posts to it: the local voice.
    struct SidecarDouble {
        _server: ServerHandle,
        adapter: NormalizedHttpTtsAdapter,
    }

    fn local_voice(root: &Path) -> SidecarDouble {
        std::fs::create_dir_all(root.join("local-audio")).unwrap();
        let server = TtsServer::bind(
            ServerConfig::new("127.0.0.1:0".parse().unwrap(), root.join("local-audio")),
            Arc::new(ToneSynthesizer::default()),
        )
        .expect("local sidecar double")
        .spawn();
        let adapter = NormalizedHttpTtsAdapter::new(
            NormalizedHttpTtsConfig {
                endpoint: format!("http://{}{DEFAULT_PATH}", server.local_addr()),
                backend_name: "local-tts-sidecar".to_owned(),
                model_alias: Some("supertonic".to_owned()),
                model_version: None,
                voice_model: Some("example-voice-v1".to_owned()),
                viseme_mapping: Some("ja-5vowel-v1".to_owned()),
                timeout: Duration::from_secs(10),
            },
            None,
        )
        .expect("adapter");
        SidecarDouble {
            _server: server,
            adapter,
        }
    }

    fn environment(root: &Path, endpoint: &str, env_key: Option<&str>) -> VoiceEnvironment {
        VoiceEnvironment {
            paths: VoicePaths {
                settings: root.join("local-voice.json"),
                key_file: root.join("local-aivis-key.txt"),
            },
            env_key: env_key.map(SecretString::new),
            endpoint: endpoint.to_owned(),
            synth_timeout: Duration::from_secs(5),
            amplitude_visemes: false,
            audio_root: root.join("audio"),
            pack_root: root.to_path_buf(),
        }
    }

    fn controller(
        root: &Path,
        local: &SidecarDouble,
        endpoint: &str,
        key: Option<&str>,
    ) -> VoiceController {
        VoiceController::new(
            environment(root, endpoint, key),
            local.adapter.clone(),
            Arc::new(AtomicBool::new(false)),
            PreviewSlot::default(),
            VoiceSettings::default(),
        )
    }

    fn aivis_patch() -> String {
        format!(
            r#"{{"backend":"aivis","model_uuid":"{MODEL}","model_name":"まお","speaker_uuid":"{SPEAKER}","style_id":2,"credit":"AivisSpeech: まお","confirm_egress":true}}"#
        )
    }

    fn speak(adapter: &NormalizedHttpTtsAdapter, text: &str) -> Result<String, EngineError> {
        adapter
            .synthesize_sync(&SpeechRequest {
                text: text.to_owned(),
                style: None,
            })
            .map(|artifact| artifact.audio_ref)
    }

    fn wait_for_check(c: &mut VoiceController, want: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while c.status().key.check != want {
            assert!(std::time::Instant::now() < deadline, "{:?}", c.status());
            c.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_key_file_is_bounded_validated_and_atomic() {
        let root = scratch("keyfile");
        let path = root.join("k.txt");
        assert!(read_key_file(&path).is_none(), "missing");
        write_key_file(&path, KEY).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{KEY}\n"));
        assert!(!root.join("k.txt.tmp").exists());
        assert_eq!(read_key_file(&path), Some(SecretString::new(KEY)));
        // Replaced, not appended.
        write_key_file(&path, "second-key").unwrap();
        assert_eq!(read_key_file(&path), Some(SecretString::new("second-key")));
        for bad in [
            "".to_owned(),
            "two words".to_owned(),
            "ctrl\u{0007}char".to_owned(),
            "k".repeat(MAX_KEY_CHARS + 1),
            "k".repeat(MAX_KEY_FILE_BYTES as usize + 10),
        ] {
            std::fs::write(&path, &bad).unwrap();
            assert!(read_key_file(&path).is_none(), "{} bytes", bad.len());
        }
        assert!(is_valid_key("sk-abc") && !is_valid_key("a b") && !is_valid_key(""));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write_key_file(&path, KEY).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "owner only");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_settings_file_round_trips_and_a_bad_one_is_ignored() {
        let root = scratch("settings");
        let path = root.join("voice.json");
        assert!(read_voice_settings(&path).is_none(), "missing");
        let on = VoiceSettings::default()
            .apply(&VoicePatch::parse(&aivis_patch()).unwrap())
            .unwrap();
        write_voice_settings(&path, &on).unwrap();
        assert_eq!(read_voice_settings(&path), Some(on));
        assert!(!root.join("voice.json.tmp").exists());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.to_lowercase().contains("key"), "{text}");
        for bad in [
            "not json".to_owned(),
            r#"{"schema":"local-voice-settings/1","settings":{"backend":"aivis"}}"#.to_owned(),
            "x".repeat(10_000),
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(read_voice_settings(&path).is_none());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_voice_switches_live_between_local_and_aivis_and_stops_egress() {
        let root = scratch("switch");
        let local = local_voice(&root);
        let local_target = local.adapter.target();
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let mut c = controller(&root, &local, &api.endpoint(), Some(KEY));
        assert_eq!(c.status().backend, "local");
        assert!(speak(&local.adapter, "ローカル").unwrap().ends_with(".wav"));
        assert!(api.requests().is_empty(), "nothing left the machine");

        let detail = c.apply(&aivis_patch()).unwrap();
        assert!(detail.contains(MODEL) && !detail.contains(KEY), "{detail}");
        assert_eq!(c.status().backend, "aivis");
        assert_eq!(local.adapter.target().backend_name, "aivis-cloud");
        assert!(
            local
                .adapter
                .target()
                .endpoint
                .starts_with("http://127.0.0.1:")
        );
        speak(&local.adapter, "クラウド").unwrap();
        let sent = &api.requests()[0];
        let body: serde_json::Value = serde_json::from_slice(&sent.body).unwrap();
        assert_eq!(body["model_uuid"], MODEL);
        assert_eq!(body["speaker_uuid"], SPEAKER);
        assert_eq!(body["style_id"], 2);
        assert_eq!(body["speaking_rate"], 1.0);
        assert_eq!(
            sent.header("authorization").as_deref(),
            Some(format!("Bearer {KEY}").as_str())
        );
        assert_eq!(api.spoken_texts(), ["クラウド"]);
        // The provenance names the Aivis voice and its tuning.
        let target = local.adapter.target();
        assert_eq!(
            target.model_alias.as_deref(),
            Some(format!("{MODEL}/style-2").as_str())
        );
        assert!(target.model_version.unwrap().contains("rate=1"));
        let bridge_endpoint = local.adapter.target().endpoint;

        // A style and a tuning change apply to the next utterance; the same
        // text is not replayed from the other voice's cache.
        c.apply(r#"{"style_id":5,"speaking_rate":1.4,"emotional_intensity":0.5}"#)
            .unwrap();
        speak(&local.adapter, "クラウド").unwrap();
        assert_eq!(
            api.spoken_texts().len(),
            2,
            "synthesized again, not replayed"
        );
        let body: serde_json::Value = serde_json::from_slice(&api.requests()[1].body).unwrap();
        assert_eq!(body["style_id"], 5);
        // An f32 on the wire: compare with the tolerance of one.
        assert!((body["speaking_rate"].as_f64().unwrap() - 1.4).abs() < 1e-6);
        assert_eq!(body["emotional_intensity"], 0.5);
        assert_eq!(
            local.adapter.target().endpoint,
            bridge_endpoint,
            "the bridge stays up while Aivis is on"
        );
        // The same voice again is a cache hit: no second request.
        speak(&local.adapter, "クラウド").unwrap();
        assert_eq!(api.spoken_texts().len(), 2);

        // Back to local: the sidecar answers, nothing more is sent, and the
        // bridge (the only egress path) is gone.
        c.apply(r#"{"backend":"local"}"#).unwrap();
        assert_eq!(c.status().backend, "local");
        assert_eq!(local.adapter.target(), local_target);
        let before = api.requests().len();
        assert!(speak(&local.adapter, "また").is_ok());
        assert_eq!(api.requests().len(), before);
        assert!(
            std::net::TcpStream::connect(
                bridge_endpoint
                    .trim_start_matches("http://")
                    .split('/')
                    .next()
                    .unwrap()
            )
            .is_err(),
            "the bridge listener is gone"
        );
        // It was remembered, and the choice survives for the next enable.
        let saved = read_voice_settings(&root.join("local-voice.json")).unwrap();
        assert_eq!(saved.backend, VoiceBackend::Local);
        assert_eq!(saved.model_uuid.as_deref(), Some(MODEL));
        assert_eq!(saved.style_id, Some(5));
        c.apply(r#"{"backend":"aivis","confirm_egress":true}"#)
            .unwrap();
        assert_eq!(c.status().backend, "aivis");
        c.shutdown();
        assert_eq!(local.adapter.target(), local_target);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enabling_needs_the_key_the_credit_the_model_and_the_confirmation() {
        let root = scratch("refusals");
        let local = local_voice(&root);
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let mut c = controller(&root, &local, &api.endpoint(), None);
        let local_target = local.adapter.target();
        // No key: refused, and nothing changed.
        let error = c.apply(&aivis_patch()).unwrap_err();
        assert!(error.contains("API key"), "{error}");
        assert_eq!(c.status().backend, "local");
        assert_eq!(local.adapter.target(), local_target);
        assert!(
            read_voice_settings(&root.join("local-voice.json")).is_none(),
            "not saved"
        );
        c.set_key(KEY).unwrap();
        for (patch, needle) in [
            (
                r#"{"backend":"aivis","confirm_egress":true}"#.to_owned(),
                "choose a model",
            ),
            (
                format!(r#"{{"backend":"aivis","model_uuid":"{MODEL}","confirm_egress":true}}"#),
                "credit line",
            ),
            (
                aivis_patch().replace(r#","confirm_egress":true"#, ""),
                "confirm",
            ),
            (r#"{"style_id":99}"#.to_owned(), "style"),
            (r#"{"pitch":3}"#.to_owned(), "out of range"),
            ("nonsense".to_owned(), "not a voice settings"),
        ] {
            let error = c.apply(&patch).unwrap_err();
            assert!(error.contains(needle), "{patch}: {error}");
            assert_eq!(c.status().backend, "local");
            assert_eq!(local.adapter.target(), local_target);
        }
        assert!(
            api.requests()
                .iter()
                .all(|r| r.route() != "/v1/tts/synthesize")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_key_is_stored_checked_and_removed_and_the_environment_wins() {
        let root = scratch("key");
        let local = local_voice(&root);
        let api = FakeAivisCloud::start(FakeAivisBehaviour {
            accept_key: Some(KEY.to_owned()),
            ..FakeAivisBehaviour::default()
        });
        let mut c = controller(&root, &local, &api.endpoint(), None);
        let status = c.status();
        assert!(!status.key.set && status.key.source.is_none() && status.key.check == "unchecked");
        assert!(c.check_key().is_err(), "no key to check");
        assert!(c.set_key("has space").is_err());
        assert!(c.set_key("").is_err());
        c.set_key(KEY).unwrap();
        assert!(root.join("local-aivis-key.txt").is_file());
        wait_for_check(&mut c, "valid");
        let status = c.status();
        assert_eq!(status.key.source.as_deref(), Some("file"));
        // A wrong key is reported as rejected, not as a crash.
        c.set_key("a-wrong-key").unwrap();
        wait_for_check(&mut c, "rejected");
        // The stored key survives a restart.
        let again = controller(&root, &local, &api.endpoint(), None);
        assert!(again.status().key.set);
        // Removing it deletes the file.
        c.remove_key().unwrap();
        assert!(!root.join("local-aivis-key.txt").exists());
        assert!(!c.status().key.set);
        c.remove_key().unwrap();
        // The environment key wins and is reported as such.
        let mut e = controller(&root, &local, &api.endpoint(), Some(KEY));
        e.set_key("file-key").unwrap();
        let status = e.status();
        assert_eq!(status.key.source.as_deref(), Some("environment"));
        let (key, source) = e.effective_key().unwrap();
        assert_eq!((key, source), (SecretString::new(KEY), "environment"));
        e.remove_key().unwrap();
        assert!(e.status().key.set, "the environment key stays");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn removing_the_key_while_aivis_speaks_returns_to_the_local_voice() {
        let root = scratch("key-removed");
        let local = local_voice(&root);
        let local_target = local.adapter.target();
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let mut c = controller(&root, &local, &api.endpoint(), None);
        c.set_key(KEY).unwrap();
        c.apply(&aivis_patch()).unwrap();
        assert_eq!(c.status().backend, "aivis");
        let detail = c.remove_key().unwrap();
        assert!(detail.contains("local voice"), "{detail}");
        assert_eq!(c.status().backend, "local");
        assert_eq!(local.adapter.target(), local_target);
        assert_eq!(
            read_voice_settings(&root.join("local-voice.json"))
                .unwrap()
                .backend,
            VoiceBackend::Local
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_new_key_reaches_the_running_voice() {
        let root = scratch("rekey");
        let local = local_voice(&root);
        let api = FakeAivisCloud::start(FakeAivisBehaviour {
            accept_key: Some(KEY.to_owned()),
            ..FakeAivisBehaviour::default()
        });
        let mut c = controller(&root, &local, &api.endpoint(), None);
        c.set_key("old-wrong-key").unwrap();
        c.apply(&aivis_patch()).unwrap();
        assert!(
            speak(&local.adapter, "あ").is_err(),
            "the service rejects it"
        );
        let reported = c.status().last_error.expect("reported");
        assert!(
            reported.contains("HTTP 401") && !reported.contains("wrong"),
            "{reported}"
        );
        c.set_key(KEY).unwrap();
        assert!(c.status().last_error.is_none(), "forgotten with the swap");
        assert!(speak(&local.adapter, "あ").is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_saved_aivis_choice_starts_only_when_it_can() {
        let root = scratch("restart");
        let local = local_voice(&root);
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let on = VoiceSettings::default()
            .apply(&VoicePatch::parse(&aivis_patch()).unwrap())
            .unwrap();
        let start = |key: Option<&str>| {
            VoiceController::new(
                environment(&root, &api.endpoint(), key),
                local.adapter.clone(),
                Arc::new(AtomicBool::new(false)),
                PreviewSlot::default(),
                on.clone(),
            )
        };
        let local_target = local.adapter.target();
        // No key: the local voice, the choice kept in memory for later.
        let c = start(None);
        assert_eq!(c.status().backend, "local");
        assert_eq!(c.status().model_uuid.as_deref(), Some(MODEL));
        assert_eq!(local.adapter.target(), local_target);
        // A key: Aivis comes up as it was left.
        let c = start(Some(KEY));
        assert_eq!(c.status().backend, "aivis");
        assert_eq!(c.status().style_id, Some(2));
        assert_eq!(c.status().credit.as_deref(), Some("AivisSpeech: まお"));
        assert_eq!(local.adapter.target().backend_name, "aivis-cloud");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_sentinel_key_appears_in_no_status_debug_or_saved_settings() {
        let root = scratch("sentinel");
        let local = local_voice(&root);
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let mut c = controller(&root, &local, &api.endpoint(), None);
        let mut outputs = vec![c.set_key(KEY).unwrap()];
        outputs.push(c.apply(&aivis_patch()).unwrap());
        outputs.push(c.apply(r#"{"style_id":4}"#).unwrap());
        outputs.push(format!("{c:?}"));
        outputs.push(format!("{:?}", c.status()));
        outputs.push(serde_json::to_string(&c.status()).unwrap());
        outputs.push(format!("{:?}", c.env));
        outputs.push(format!("{:?}", local.adapter));
        // A failing synthesis (the bridge's typed error) reports no key either.
        let failing = FakeAivisCloud::start(FakeAivisBehaviour {
            status: 401,
            body: Some(format!("{{\"detail\":\"echo {KEY}\"}}").into_bytes()),
            ..FakeAivisBehaviour::default()
        });
        let mut d = controller(&root, &local, &failing.endpoint(), Some(KEY));
        d.apply(&aivis_patch()).unwrap();
        let error = speak(&local.adapter, "あ").unwrap_err();
        outputs.push(error.to_string());
        outputs.push(format!("{:?}", d.status()));
        outputs.push(d.status().last_error.unwrap_or_default());
        outputs.push(std::fs::read_to_string(root.join("local-voice.json")).unwrap());
        for (index, output) in outputs.iter().enumerate() {
            assert!(!output.contains("SENTINEL"), "output {index}: {output}");
        }
        // The one place it lives is the key file.
        assert!(
            std::fs::read_to_string(root.join("local-aivis-key.txt"))
                .unwrap()
                .contains("SENTINEL")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_preview_is_armed_once_for_one_event_and_a_viewer_cannot_use_it() {
        let slot = PreviewSlot::default();
        assert!(!slot.take_if(Some("x")));
        slot.arm("voice-preview-1");
        assert!(!slot.take_if(None));
        assert!(!slot.take_if(Some("viewer-chat-1")), "another event");
        assert!(slot.take_if(Some("voice-preview-1")));
        assert!(!slot.take_if(Some("voice-preview-1")), "one shot");
        slot.arm("voice-preview-2");
        slot.disarm();
        assert!(!slot.take_if(Some("voice-preview-2")));
    }

    // ---- local voices (#625) ----

    use aivtuber_adapters::speech_tts::chibi::{
        CHIBI_INT8, ChibiConfig, ChibiSpeaker, ChibiSynthesizer,
    };
    use std::sync::atomic::AtomicUsize;

    /// A chibi engine double: counts what it speaks, can be held mid-line and
    /// records when it is freed.
    struct Speaker {
        spoken: Arc<AtomicUsize>,
        freed: Arc<AtomicUsize>,
        hold: Arc<Mutex<()>>,
    }

    impl ChibiSpeaker for Speaker {
        fn speak(
            &self,
            _: &str,
            _: std::time::Instant,
        ) -> Result<Vec<f32>, aivtuber_adapters::speech_tts::chibi::SynthesizeError> {
            self.spoken.fetch_add(1, Ordering::SeqCst);
            drop(self.hold.lock().unwrap());
            Ok(vec![0.25; 2400])
        }

        fn sample_rate(&self) -> u32 {
            24_000
        }
    }

    impl Drop for Speaker {
        fn drop(&mut self) {
            self.freed.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default, Clone)]
    struct Fakes {
        spoken: Arc<AtomicUsize>,
        freed: Arc<AtomicUsize>,
        hold: Arc<Mutex<()>>,
        /// Held to keep a load from finishing.
        load: Arc<Mutex<()>>,
        fail: Arc<AtomicBool>,
    }

    fn choice(voice: LocalVoice) -> LocalChoice {
        LocalChoice {
            voice,
            reader: ChibiReader::Yomi,
        }
    }

    fn chibi_voice(root: &Path, fakes: &Fakes, voice: LocalVoice) -> LoadedVoice {
        let name = if voice == LocalVoice::ChibiMio {
            "mio"
        } else {
            "yamato"
        };
        let synth = ChibiSynthesizer::with_speaker(
            &ChibiConfig {
                model_dir: root.to_path_buf(),
                pin: CHIBI_INT8,
                voice: name,
            },
            Arc::new(Speaker {
                spoken: fakes.spoken.clone(),
                freed: fakes.freed.clone(),
                hold: fakes.hold.clone(),
            }),
        );
        let (handle, endpoint) = crate::voicevox_bridge::start_loopback_bridge(
            "chibi",
            synth,
            Duration::from_secs(5),
            false,
            &root.join("local-audio"),
            root,
        )
        .expect("bridge");
        LoadedVoice {
            target: TtsTarget {
                endpoint,
                backend_name: "chibi-tts".to_owned(),
                model_alias: Some(format!("chibi-{name}")),
                model_version: None,
            },
            engine: Some(Box::new(handle)),
            sidecar: None,
        }
    }

    /// The `local` adapter double is the Supertonic sidecar; the app starts on
    /// `default`, as an environment naming that voice would.
    fn switchable(
        root: &Path,
        fakes: &Fakes,
        default: LocalVoice,
        aivis: &str,
        initial: VoiceSettings,
    ) -> (VoiceController, SidecarDouble, Arc<AtomicBool>) {
        let sidecar = local_voice(root);
        let supertonic = sidecar.adapter.target();
        let engine = (default != LocalVoice::Supertonic).then(|| {
            let loaded = chibi_voice(root, fakes, default);
            sidecar.adapter.select_target(loaded.target).unwrap();
            loaded.engine.unwrap()
        });
        let bypass = Arc::new(AtomicBool::new(false));
        let controller = VoiceController::new(
            environment(root, aivis, Some(KEY)),
            sidecar.adapter.clone(),
            bypass.clone(),
            PreviewSlot::default(),
            initial,
        );
        let load: crate::local_voices::LoadVoice = {
            let (fakes, root) = (fakes.clone(), root.to_path_buf());
            Arc::new(move |want: LocalChoice| {
                drop(fakes.load.lock().unwrap());
                if fakes.fail.load(Ordering::SeqCst) {
                    return Err(crate::local_voices::FILES_CHANGED);
                }
                Ok(match want.voice {
                    LocalVoice::Supertonic => LoadedVoice {
                        target: supertonic.clone(),
                        engine: None,
                        sidecar: None,
                    },
                    voice => chibi_voice(&root, &fakes, voice),
                })
            })
        };
        let voices = LocalVoices {
            default: choice(default),
            supertonic: None,
            yomi: None,
            mecari: Some(crate::local_voices::MISSING_FILES),
            sidecar_managed: false,
            sidecar_alive: Arc::new(AtomicBool::new(false)),
            load,
        };
        (
            controller.with_local_voices(voices, engine),
            sidecar,
            bypass,
        )
    }

    fn wait_for_load(c: &mut VoiceController) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while c.status().local.unwrap().loading.is_some() {
            assert!(std::time::Instant::now() < deadline, "{:?}", c.status());
            c.poll();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_for_count(count: &AtomicUsize, want: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while count.load(Ordering::SeqCst) < want {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn drop_retired(c: &mut VoiceController) {
        if let Some((since, _)) = &mut c.retired {
            *since -= RETIRE_AFTER;
        }
        c.poll();
    }

    #[test]
    fn local_voices_switch_when_ready_and_never_replay_each_others_audio() {
        let root = scratch("local-switch");
        let fakes = Fakes::default();
        let (mut c, sidecar, bypass) = switchable(
            &root,
            &fakes,
            LocalVoice::ChibiYamato,
            "http://127.0.0.1:1",
            VoiceSettings::default(),
        );
        let adapter = &sidecar.adapter;
        assert!(bypass.load(Ordering::SeqCst), "the sidecar is not needed");
        let yamato = speak(adapter, "おなじ文").unwrap();
        assert_eq!(speak(adapter, "おなじ文").unwrap(), yamato);
        assert_eq!(fakes.spoken.load(Ordering::SeqCst), 1, "cached");

        // While the next voice loads, the old one keeps speaking and nothing
        // is saved; a second change waits.
        let loading = fakes.load.lock().unwrap();
        let detail = c.apply(r#"{"local_voice":"supertonic"}"#).unwrap();
        assert!(detail.starts_with("loading"), "{detail}");
        c.poll();
        let status = c.status().local.unwrap();
        assert_eq!(
            (status.active, status.loading),
            (LocalVoice::ChibiYamato, Some(LocalVoice::Supertonic))
        );
        assert_eq!(adapter.target().backend_name, "chibi-tts");
        assert!(read_voice_settings(&root.join("local-voice.json")).is_none());
        assert!(c.apply(r#"{"local_voice":"chibi-mio"}"#).is_err());
        drop(loading);
        wait_for_load(&mut c);
        assert_eq!(adapter.target().backend_name, "local-tts-sidecar");
        assert!(!bypass.load(Ordering::SeqCst), "gated on the sidecar again");
        let supertonic = speak(adapter, "おなじ文").unwrap();
        assert_ne!(supertonic, yamato);
        assert_eq!(fakes.freed.load(Ordering::SeqCst), 0, "not yet retired");
        drop_retired(&mut c);
        wait_for_count(&fakes.freed, 1);

        c.apply(r#"{"backend":"local","local_voice":"chibi-mio"}"#)
            .unwrap();
        wait_for_load(&mut c);
        let mio = speak(adapter, "おなじ文").unwrap();
        assert!(mio != yamato && mio != supertonic);
        assert_eq!(fakes.spoken.load(Ordering::SeqCst), 2, "mio spoke it anew");
        assert_eq!(
            read_voice_settings(&root.join("local-voice.json"))
                .unwrap()
                .local_voice,
            Some(LocalVoice::ChibiMio)
        );
        // An unavailable reader is refused and changes nothing.
        let error = c.apply(r#"{"chibi_reader":"mecari"}"#).unwrap_err();
        assert!(error.contains("missing_files"), "{error}");
        assert_eq!(c.status().local.unwrap().reader, ChibiReader::Yomi);
        // Also while Supertonic speaks, where the reader alone loads nothing.
        c.apply(r#"{"local_voice":"supertonic"}"#).unwrap();
        wait_for_load(&mut c);
        assert!(c.apply(r#"{"chibi_reader":"mecari"}"#).is_err());
        c.apply(r#"{"local_voice":"chibi-mio"}"#).unwrap();
        wait_for_load(&mut c);
        c.shutdown();
        wait_for_count(&fakes.freed, 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_line_in_flight_finishes_while_the_voice_changes() {
        let root = scratch("local-inflight");
        let fakes = Fakes::default();
        let (mut c, sidecar, _) = switchable(
            &root,
            &fakes,
            LocalVoice::ChibiYamato,
            "http://127.0.0.1:1",
            VoiceSettings::default(),
        );
        let held = fakes.hold.lock().unwrap();
        let adapter = sidecar.adapter.clone();
        let line = std::thread::spawn(move || speak(&adapter, "はなし中"));
        wait_for_count(&fakes.spoken, 1);
        c.apply(r#"{"local_voice":"supertonic"}"#).unwrap();
        wait_for_load(&mut c);
        drop_retired(&mut c);
        assert_eq!(fakes.freed.load(Ordering::SeqCst), 0, "still speaking");
        drop(held);
        assert!(line.join().unwrap().is_ok());
        wait_for_count(&fakes.freed, 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_load_keeps_the_voice_and_the_saved_choice_is_restored() {
        let root = scratch("local-fail");
        let fakes = Fakes::default();
        let start = |initial: VoiceSettings| {
            switchable(
                &root,
                &fakes,
                LocalVoice::Supertonic,
                "http://127.0.0.1:1",
                initial,
            )
        };
        let (mut c, sidecar, _) = start(VoiceSettings::default());
        let before = sidecar.adapter.target();
        fakes.fail.store(true, Ordering::SeqCst);
        c.apply(r#"{"local_voice":"chibi-mio"}"#).unwrap();
        wait_for_load(&mut c);
        let status = c.status().local.unwrap();
        assert_eq!(status.active, LocalVoice::Supertonic);
        assert_eq!(status.error.as_deref(), Some("files_changed"));
        assert_eq!(sidecar.adapter.target(), before);
        assert!(read_voice_settings(&root.join("local-voice.json")).is_none());

        fakes.fail.store(false, Ordering::SeqCst);
        c.apply(r#"{"local_voice":"chibi-mio"}"#).unwrap();
        wait_for_load(&mut c);
        assert!(c.status().local.unwrap().error.is_none());
        // The next start loads the saved choice over the environment's.
        let saved = read_voice_settings(&root.join("local-voice.json")).unwrap();
        let (mut again, sidecar, _) = start(saved.clone());
        wait_for_load(&mut again);
        assert_eq!(again.status().local.unwrap().active, LocalVoice::ChibiMio);
        assert_eq!(sidecar.adapter.target().backend_name, "chibi-tts");

        // A saved choice whose files are gone falls back and says so, and
        // "local" still works.
        let gone = VoiceSettings {
            chibi_reader: Some(ChibiReader::Mecari),
            ..saved
        };
        let (mut c, _sidecar, _) = start(gone);
        let status = c.status().local.unwrap();
        assert_eq!(status.active, LocalVoice::Supertonic);
        assert_eq!(status.error.as_deref(), Some("saved_unavailable"));
        assert!(c.apply(r#"{"backend":"local"}"#).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn aivis_keeps_speaking_until_the_chosen_local_voice_is_ready() {
        let root = scratch("local-aivis");
        let fakes = Fakes::default();
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let (mut c, sidecar, bypass) = switchable(
            &root,
            &fakes,
            LocalVoice::ChibiYamato,
            &api.endpoint(),
            VoiceSettings::default(),
        );
        let adapter = &sidecar.adapter;
        c.apply(&aivis_patch()).unwrap();
        let loading = fakes.load.lock().unwrap();
        c.apply(r#"{"backend":"local","local_voice":"chibi-mio"}"#)
            .unwrap();
        assert_eq!(c.status().backend, "aivis");
        assert_eq!(adapter.target().backend_name, "aivis-cloud");
        drop(loading);
        wait_for_load(&mut c);
        assert_eq!(c.status().backend, "local");
        assert_eq!(adapter.target().model_alias.as_deref(), Some("chibi-mio"));
        assert!(bypass.load(Ordering::SeqCst));
        // Aivis and back, without naming a voice: the same one, no reload.
        c.apply(r#"{"backend":"aivis","confirm_egress":true}"#)
            .unwrap();
        c.apply(r#"{"backend":"local"}"#).unwrap();
        assert!(c.status().local.unwrap().loading.is_none());
        assert_eq!(adapter.target().backend_name, "chibi-tts");
        assert!(bypass.load(Ordering::SeqCst), "not the sidecar");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn going_back_to_local_stops_egress_while_another_voice_is_still_loading() {
        let root = scratch("local-egress");
        let fakes = Fakes::default();
        let api = FakeAivisCloud::start(FakeAivisBehaviour::default());
        let (mut c, sidecar, _) = switchable(
            &root,
            &fakes,
            LocalVoice::ChibiYamato,
            &api.endpoint(),
            VoiceSettings::default(),
        );
        let adapter = &sidecar.adapter;
        c.apply(&aivis_patch()).unwrap();
        let loading = fakes.load.lock().unwrap();
        c.apply(r#"{"local_voice":"chibi-mio"}"#).unwrap();
        // The pending request already asked for local; ask again while Aivis
        // still speaks.
        assert_eq!(c.status().backend, "aivis");
        assert!(c.apply(r#"{"backend":"aivis"}"#).is_err());
        c.apply(r#"{"backend":"local"}"#).unwrap();
        assert_eq!(c.status().backend, "local");
        assert_eq!(
            adapter.target().model_alias.as_deref(),
            Some("chibi-yamato")
        );
        speak(adapter, "ローカル").unwrap();
        assert!(api.spoken_texts().is_empty());
        drop(loading);
        wait_for_load(&mut c);
        assert_eq!(adapter.target().model_alias.as_deref(), Some("chibi-mio"));
        assert_eq!(c.status().backend, "local");
        let _ = std::fs::remove_dir_all(&root);
    }
}
