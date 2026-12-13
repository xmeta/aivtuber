//! Optional speech.cpp backend for the local TTS bridge: Irodori-TTS on the
//! CPU or a Vulkan/Metal GPU, on Windows, macOS and Linux.
//!
//! [`SpeechCppSynthesizer`] is a [`Synthesizer`]: plugged into the existing
//! [`super::server::TtsServer`], it turns the *existing* normalized TTS
//! contract into requests to a supervised `speech worker MODEL` child (the
//! operator-installed [speech.cpp](https://github.com/nyosegawa/speech.cpp)
//! release, MIT), which keeps one model loaded and speaks JSON Lines on its
//! standard streams (worker protocol 4). This project links, bundles and
//! downloads nothing of it; every protocol detail stays in this file.
//!
//! The speaker is fixed the same way as the Irodori-TTS-Server backend
//! (issue #411): a *self-synthesized anchor*. The first time it is needed the
//! worker speaks one fixed anchor sentence with the voice `none` and the
//! configured seed; the clip is kept under a name that hashes (model, seed,
//! instructions, anchor text) and added to the worker as a named voice with
//! `add_voice`, and every later request uses that voice. The anchor file, not
//! the device, keeps the voice: a seed gives other audio on another device,
//! so a cached anchor is reused rather than remade.
//!
//! Invariants:
//! * No operator-supplied reference audio: there is no setting, path or voice
//!   name for it. The only reference ever added is the anchor this module
//!   synthesized from a fixed sentence, so there is no path to clone a real
//!   person's voice. Request lines are a fixed member set; nothing in the
//!   normalized request (`voice_model`, `style`, the text) can add one.
//! * The model is one of [`SUPPORTED_MODELS`] (the MIT-licensed Japanese
//!   Irodori-TTS models); the program, device and thread count are operator
//!   configuration, never request data.
//! * Bounded: the text length, every protocol line, the samples of one
//!   synthesis and every wait (start-up, the reply deadline, the cancel
//!   grace) are capped. A worker that breaks the protocol, exits or does not
//!   answer a cancel is killed with its whole process tree and started again
//!   on the next request.
//! * Errors never carry the spoken text: fixed strings plus the worker's error
//!   code (a short identifier) or an I/O kind. The worker's stderr is shown
//!   only with diagnostics on.
//! * The worker's output is data: every line is parsed strictly and its audio
//!   re-encoded by the bridge server, never passed through.

use super::{GenerationSettings, Pcm, SynthError, Synthesizer, wav};
use aivtuber_proctree::ProcessTree;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::{Duration, Instant};

/// `backend_name` recorded in TTS provenance for this backend.
pub const BACKEND_NAME: &str = "speech-cpp-worker";
/// The prefix of the loopback bridge's own log lines (`speech-cpp: ok ...`).
pub const LOG_NAME: &str = "speech-cpp";

/// The worker protocol this module speaks. speech.cpp raises it only when a
/// caller must change, so another value is refused rather than guessed at.
pub const WORKER_PROTOCOL: u64 = 4;

/// The default model: Irodori-TTS v5 Small MF, 4 sampler steps. In
/// speech.cpp's own benchmark it is the fastest v5 model (first audio about
/// 0.13 s on a GPU) with a character error rate of 2.9 to 3.7 %.
pub const DEFAULT_MODEL: &str = "irodori-tts-v5-mf";

/// Models this backend accepts: the Japanese Irodori-TTS models under the MIT
/// License. `irodori-tts-large` (Gemma Terms of Use) is left out.
pub const SUPPORTED_MODELS: [&str; 4] = [
    "irodori-tts-v5-mf",
    "irodori-tts-v5",
    "irodori-tts-mf",
    "irodori-tts",
];

/// The fixed sentence the anchor clip says; part of the anchor's name.
pub const ANCHOR_TEXT: &str = "こんにちは、今日も配信に来てくれてありがとう。これからいっしょに、ゆっくりお話ししていこうね。";

/// Default for [`SpeechCppConfig::seed`], the seed the #411 backend uses.
pub const DEFAULT_SEED: u32 = 1234;
/// Default for [`SpeechCppConfig::max_text_chars`].
pub const DEFAULT_MAX_TEXT_CHARS: usize = 500;
/// Default for [`SpeechCppConfig::startup_timeout`]: loading a 1.7 GB model
/// from a cold disk; a model that is not on disk yet is fetched by the worker
/// first, which can take longer (the guide says to `speech pull` it first).
pub const DEFAULT_STARTUP_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest operator instructions (the way of speaking), in characters.
pub const MAX_INSTRUCTIONS_CHARS: usize = 200;
/// Longest speech one request may return: v5 speaks up to 60 s in one pass.
const MAX_SPEECH_SECONDS: u64 = 70;
/// One protocol line: a chunk of 48 kHz PCM in base64 is well under 1 MiB.
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Lines queued from the reader thread.
const LINE_QUEUE: usize = 8;
/// How long a cancelled request is waited for before the reply returns. A
/// request still running then (one sampler step can be long on a CPU) is
/// drained by the next request, within that request's deadline.
const CANCEL_GRACE: Duration = Duration::from_secs(3);
/// Time allowed to make and add the anchor, whatever the reply's deadline.
const ANCHOR_BUDGET: Duration = Duration::from_secs(60);
/// Longest worker stderr line shown with diagnostics on.
const MAX_LOG_CHARS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeechCppConfig {
    /// The `speech` program: a path, or a name found on `PATH`.
    pub program: PathBuf,
    pub model: String,
    /// Sent on every request; with the anchor it keeps one speaker.
    pub seed: u32,
    /// speech.cpp device name (`speech devices` lists them); the worker picks
    /// one when absent.
    pub device: Option<String>,
    pub threads: Option<u16>,
    /// The way of speaking in words (v5 `instructions`), operator
    /// configuration only.
    pub instructions: Option<String>,
    /// Where the anchor clips are kept: the bridge's own directory.
    pub anchor_dir: PathBuf,
    pub startup_timeout: Duration,
    pub max_text_chars: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechCppConfigError {
    Program,
    Model(String),
    Device,
    Threads,
    Instructions,
    Bound(&'static str),
}

impl std::fmt::Display for SpeechCppConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Program => write!(f, "speech.cpp program must not be empty"),
            Self::Model(model) => write!(
                f,
                "speech.cpp model {model:?} is not supported; use one of {}",
                SUPPORTED_MODELS.join(", ")
            ),
            Self::Device => write!(
                f,
                "speech.cpp device must be 1 to 32 ASCII letters, digits, '.', '_', ':' or '-'"
            ),
            Self::Threads => write!(f, "speech.cpp threads must be 1 to 256"),
            Self::Instructions => write!(
                f,
                "speech.cpp instructions must be 1 to {MAX_INSTRUCTIONS_CHARS} characters without control characters"
            ),
            Self::Bound(name) => write!(f, "speech.cpp bound out of range: {name}"),
        }
    }
}

impl std::error::Error for SpeechCppConfigError {}

impl SpeechCppConfig {
    /// `anchor_dir` is left empty here; the bridge sets it before the
    /// synthesizer is built, which refuses an empty one.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            model: DEFAULT_MODEL.to_owned(),
            seed: DEFAULT_SEED,
            device: None,
            threads: None,
            instructions: None,
            anchor_dir: PathBuf::new(),
            startup_timeout: DEFAULT_STARTUP_TIMEOUT,
            max_text_chars: DEFAULT_MAX_TEXT_CHARS,
        }
    }

    pub fn validate(&self) -> Result<(), SpeechCppConfigError> {
        if self.program.as_os_str().is_empty() {
            return Err(SpeechCppConfigError::Program);
        }
        if !SUPPORTED_MODELS.contains(&self.model.as_str()) {
            return Err(SpeechCppConfigError::Model(self.model.clone()));
        }
        if let Some(device) = &self.device
            && (device.is_empty()
                || device.len() > 32
                || !device
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')))
        {
            return Err(SpeechCppConfigError::Device);
        }
        if self.threads.is_some_and(|n| !(1..=256).contains(&n)) {
            return Err(SpeechCppConfigError::Threads);
        }
        if let Some(text) = &self.instructions
            && (text.trim().is_empty()
                || text.chars().count() > MAX_INSTRUCTIONS_CHARS
                || text.chars().any(char::is_control))
        {
            return Err(SpeechCppConfigError::Instructions);
        }
        if self.startup_timeout < Duration::from_secs(1)
            || self.startup_timeout > Duration::from_secs(3_600)
        {
            return Err(SpeechCppConfigError::Bound("startup_timeout"));
        }
        if !(1..=2_000).contains(&self.max_text_chars) {
            return Err(SpeechCppConfigError::Bound("max_text_chars"));
        }
        Ok(())
    }
}

/// The anchor's name: it hashes everything that decides which speaker it is.
fn anchor_id(config: &SpeechCppConfig) -> String {
    let mut hasher = Sha256::new();
    for part in [
        "speech-cpp",
        config.model.as_str(),
        &config.seed.to_string(),
        config.instructions.as_deref().unwrap_or("-"),
        ANCHOR_TEXT,
    ] {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("aivtuber-anchor-{hex}")
}

/// What one line from the worker is, as far as this module cares.
type Line = Result<Map<String, Value>, &'static str>;

/// A running worker. Dropping it ends its whole process tree.
struct Worker {
    tree: ProcessTree,
    stdin: ChildStdin,
    lines: Receiver<Line>,
    sample_rate: u32,
    next_id: u64,
    anchor_added: bool,
    /// A cancelled request whose terminal message has not arrived yet: the
    /// next request waits for it first, within its own deadline.
    pending_cancel: Option<String>,
    /// Set when the worker broke the protocol, exited, or a cancelled
    /// request did not end within the next request's deadline: it is killed
    /// and replaced.
    broken: bool,
}

impl Worker {
    fn spawn(config: &SpeechCppConfig) -> Result<Self, SynthError> {
        let mut command = Command::new(&config.program);
        command.arg("worker").arg(&config.model);
        if let Some(device) = &config.device {
            command.arg("--device").arg(device);
        }
        if let Some(threads) = config.threads {
            command.arg("--threads").arg(threads.to_string());
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // A third-party program has no use for the app's credentials or
        // configuration, as for every other child of the app.
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("AIVTUBER_") {
                command.env_remove(key);
            }
        }
        for key in ["AIVIS_API", "YOUTUBE_API_KEY", "OPENROUTER_API_KEY"] {
            command.env_remove(key);
        }
        crate::log_verbosity::forward_to_child(&mut command);
        let mut tree = ProcessTree::spawn(&mut command).map_err(|error| {
            SynthError::Engine(format!(
                "speech-cpp: cannot start the worker ({:?})",
                error.kind()
            ))
        })?;
        let (stdin, stdout, stderr) = tree.take_stdio();
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else {
            return Err(SynthError::Engine(
                "speech-cpp: the worker's streams are not piped".to_owned(),
            ));
        };
        let (sender, lines) = sync_channel(LINE_QUEUE);
        std::thread::Builder::new()
            .name("speech-cpp-out".to_owned())
            .spawn(move || read_lines(stdout, &sender))
            .map_err(|_| SynthError::Engine("speech-cpp: cannot start a reader".to_owned()))?;
        if let Some(stderr) = stderr {
            let _ = std::thread::Builder::new()
                .name("speech-cpp-err".to_owned())
                .spawn(move || relay_stderr(stderr));
        }
        let mut worker = Self {
            tree,
            stdin,
            lines,
            sample_rate: 0,
            next_id: 0,
            anchor_added: false,
            pending_cancel: None,
            broken: false,
        };
        worker.wait_ready(Instant::now() + config.startup_timeout)?;
        Ok(worker)
    }

    fn alive(&mut self) -> bool {
        !self.broken && self.tree.is_running()
    }

    fn wait_ready(&mut self, deadline: Instant) -> Result<(), SynthError> {
        let message = match self.recv(deadline) {
            Ok(message) => message,
            Err(SynthError::DeadlineExceeded) => {
                return Err(SynthError::Engine(
                    "speech-cpp: the worker did not become ready in time".to_owned(),
                ));
            }
            Err(error) => return Err(error),
        };
        match message.get("type").and_then(Value::as_str) {
            Some("ready") => {}
            Some("fatal") => {
                return Err(SynthError::Engine(format!(
                    "speech-cpp: the worker cannot start ({})",
                    error_code(&message)
                )));
            }
            _ => return Err(self.protocol_error("the first line is not ready")),
        }
        if message.get("protocol").and_then(Value::as_u64) != Some(WORKER_PROTOCOL) {
            return Err(SynthError::Engine(format!(
                "speech-cpp: unsupported worker protocol (this build speaks {WORKER_PROTOCOL}; update speech.cpp or aivtuber)"
            )));
        }
        let rate = message
            .get("model")
            .and_then(|model| model.get("sample_rate"))
            .and_then(Value::as_u64)
            .filter(|rate| (8_000..=192_000).contains(rate));
        let Some(rate) = rate else {
            return Err(self.protocol_error("ready has no usable sample rate"));
        };
        self.sample_rate = rate as u32;
        Ok(())
    }

    fn protocol_error(&mut self, what: &str) -> SynthError {
        self.broken = true;
        SynthError::Engine(format!("speech-cpp: protocol error: {what}"))
    }

    /// The next line, or `DeadlineExceeded` once `deadline` passes.
    fn recv(&mut self, deadline: Instant) -> Result<Map<String, Value>, SynthError> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(remaining) {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(what)) => Err(self.protocol_error(what)),
            Err(RecvTimeoutError::Timeout) => Err(SynthError::DeadlineExceeded),
            Err(RecvTimeoutError::Disconnected) => {
                self.broken = true;
                Err(SynthError::Engine(
                    "speech-cpp: the worker exited".to_owned(),
                ))
            }
        }
    }

    fn send(&mut self, message: &Value) -> Result<(), SynthError> {
        let mut line = serde_json::to_vec(message)
            .map_err(|_| SynthError::Engine("speech-cpp: cannot encode a request".to_owned()))?;
        line.push(b'\n');
        let written = self
            .stdin
            .write_all(&line)
            .and_then(|()| self.stdin.flush());
        if let Err(error) = written {
            self.broken = true;
            return Err(SynthError::Engine(format!(
                "speech-cpp: cannot write to the worker ({:?})",
                error.kind()
            )));
        }
        Ok(())
    }

    fn new_id(&mut self) -> String {
        self.next_id += 1;
        format!("a{}", self.next_id)
    }

    /// Wait for the terminal message of a request cancelled earlier. A worker
    /// that does not end it by `deadline` is marked broken.
    fn drain_pending(&mut self, deadline: Instant) -> Result<(), SynthError> {
        let Some(old) = self.pending_cancel.clone() else {
            return Ok(());
        };
        loop {
            match self.recv(deadline) {
                Ok(message) => {
                    if is_terminal_for(&message, &old) {
                        self.pending_cancel = None;
                        return Ok(());
                    }
                }
                Err(SynthError::DeadlineExceeded) => {
                    self.broken = true;
                    return Err(SynthError::DeadlineExceeded);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Send one request and wait for its terminal message, collecting the
    /// audio of its chunks. On the deadline the request is cancelled.
    fn call(&mut self, mut request: Value, deadline: Instant) -> Result<Vec<f32>, SynthError> {
        self.drain_pending(deadline)?;
        let id = self.new_id();
        request["id"] = json!(id);
        self.send(&request)?;
        let max_samples = (MAX_SPEECH_SECONDS * u64::from(self.sample_rate)) as usize;
        let mut samples = Vec::new();
        loop {
            let message = match self.recv(deadline) {
                Ok(message) => message,
                Err(SynthError::DeadlineExceeded) => {
                    self.cancel(&id);
                    return Err(SynthError::DeadlineExceeded);
                }
                Err(error) => return Err(error),
            };
            let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
            let for_us = message.get("id").and_then(Value::as_str) == Some(id.as_str());
            if !for_us {
                // A member set to null counts as left out (worker protocol).
                let no_id = message.get("id").is_none_or(Value::is_null);
                if kind == "error" && no_id {
                    // An error that names no request: the worker could not
                    // read our line.
                    return Err(self.protocol_error("the worker refused a request line"));
                }
                // A late line of an earlier, already ended request.
                continue;
            }
            match kind {
                "chunk" => {
                    let pcm = message
                        .get("pcm")
                        .and_then(Value::as_str)
                        .and_then(|text| BASE64.decode(text).ok())
                        .filter(|bytes| bytes.len() % 2 == 0);
                    let Some(pcm) = pcm else {
                        return Err(self.protocol_error("a chunk is not 16-bit PCM in base64"));
                    };
                    if samples.len() + pcm.len() / 2 > max_samples {
                        self.cancel(&id);
                        return Err(SynthError::Engine(format!(
                            "speech-cpp: speech exceeds {MAX_SPEECH_SECONDS} s"
                        )));
                    }
                    samples.extend(
                        pcm.as_chunks::<2>()
                            .0
                            .iter()
                            .map(|pair| f32::from(i16::from_le_bytes(*pair)) / 32768.0),
                    );
                }
                "progress" => {}
                "end" => return Ok(samples),
                "cancelled" => return Err(SynthError::DeadlineExceeded),
                "error" => {
                    return Err(SynthError::Engine(format!(
                        "speech-cpp: the worker answered {}",
                        error_code(&message)
                    )));
                }
                // A message type added in a later release does not raise the
                // protocol number: ignore it, as `progress` is ignored.
                _ => {}
            }
        }
    }

    /// Cancel request `id` and wait, bounded, for its terminal message; if
    /// it has not come, the next request waits for it first.
    fn cancel(&mut self, id: &str) {
        if self.send(&json!({"type": "cancel", "id": id})).is_err() {
            return;
        }
        let grace = Instant::now() + CANCEL_GRACE;
        loop {
            match self.recv(grace) {
                Ok(message) if is_terminal_for(&message, id) => return,
                Ok(_) => {}
                Err(SynthError::DeadlineExceeded) => {
                    self.pending_cancel = Some(id.to_owned());
                    return;
                }
                Err(_) => return,
            }
        }
    }
}

fn is_terminal_for(message: &Map<String, Value>, id: &str) -> bool {
    message.get("id").and_then(Value::as_str) == Some(id)
        && matches!(
            message.get("type").and_then(Value::as_str),
            Some("end" | "error" | "cancelled")
        )
}

/// The worker's error code: a short identifier from its fixed vocabulary,
/// never its message (which may quote input).
fn error_code(message: &Map<String, Value>) -> String {
    let code = message
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let clean: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .take(48)
        .collect();
    if clean.is_empty() {
        "unknown".to_owned()
    } else {
        clean
    }
}

/// Reader thread: one bounded line at a time, each a JSON object.
fn read_lines(stdout: impl Read, sender: &std::sync::mpsc::SyncSender<Line>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = Vec::new();
        let read = (&mut reader)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line);
        match read {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line.len() > MAX_LINE_BYTES {
            let _ = sender.send(Err("a line exceeds the size limit"));
            return;
        }
        let parsed = match serde_json::from_slice::<Value>(&line) {
            Ok(Value::Object(map)) if map.get("type").is_some_and(Value::is_string) => Ok(map),
            _ => Err("a line is not a JSON object with a type"),
        };
        let stop = parsed.is_err();
        if sender.send(parsed).is_err() || stop {
            return;
        }
    }
}

/// The worker logs (model loading, downloads) to stderr. Shown with
/// diagnostics on, dropped otherwise; always drained so it cannot block.
fn relay_stderr(stderr: impl Read) {
    let reader = BufReader::new(stderr.take(u64::MAX));
    for line in reader.split(b'\n') {
        let Ok(line) = line else { return };
        if crate::log_verbosity::diagnostics_enabled() {
            let text = String::from_utf8_lossy(&line);
            let text: String = text
                .trim_end()
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_LOG_CHARS)
                .collect();
            if !text.is_empty() {
                eprintln!("speech-cpp: {text}");
            }
        }
    }
}

struct Inner {
    config: SpeechCppConfig,
    identity: String,
    anchor_id: String,
    anchor_path: PathBuf,
    worker: Mutex<Option<Worker>>,
    /// A background warm-up is running; at most one at a time.
    warming: AtomicBool,
}

/// Cheap to clone: clones share one worker.
#[derive(Clone)]
pub struct SpeechCppSynthesizer {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SpeechCppSynthesizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeechCppSynthesizer")
            .field("model", &self.inner.config.model)
            .field("seed", &self.inner.config.seed)
            .field("anchor", &self.inner.anchor_id)
            .finish()
    }
}

impl SpeechCppSynthesizer {
    pub fn new(config: &SpeechCppConfig) -> Result<Self, SpeechCppConfigError> {
        config.validate()?;
        if config.anchor_dir.as_os_str().is_empty() {
            return Err(SpeechCppConfigError::Bound("anchor_dir"));
        }
        // The worker is told the anchor's path: make it absolute so the
        // worker's working directory cannot change what it reads.
        let anchor_dir = std::path::absolute(&config.anchor_dir)
            .map_err(|_| SpeechCppConfigError::Bound("anchor_dir"))?;
        let id = anchor_id(config);
        let instructions_hash = match &config.instructions {
            None => "-".to_owned(),
            Some(text) => Sha256::digest(text.as_bytes())
                .iter()
                .take(4)
                .map(|b| format!("{b:02x}"))
                .collect(),
        };
        Ok(Self {
            inner: Arc::new(Inner {
                identity: format!(
                    "speech-cpp-worker;model={};seed={};instructions={instructions_hash};anchor={id}",
                    config.model, config.seed,
                ),
                anchor_path: anchor_dir.join(format!("{id}.wav")),
                anchor_id: id,
                config: SpeechCppConfig {
                    anchor_dir,
                    ..config.clone()
                },
                worker: Mutex::new(None),
                warming: AtomicBool::new(false),
            }),
        })
    }

    pub fn anchor_id(&self) -> &str {
        &self.inner.anchor_id
    }

    pub fn anchor_path(&self) -> &Path {
        &self.inner.anchor_path
    }

    pub fn config(&self) -> &SpeechCppConfig {
        &self.inner.config
    }

    /// Start the worker and make the anchor now, so the first reply does not
    /// pay for loading the model. Replies that arrive meanwhile fail fast
    /// (see [`Synthesizer::synthesize`]). Returns the worker's sample rate.
    pub fn warm_up(&self) -> Result<u32, SynthError> {
        let mut slot = self.inner.worker.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + ANCHOR_BUDGET;
        let worker = self.ready_worker(&mut slot, deadline)?;
        Ok(worker.sample_rate)
    }

    /// [`Self::warm_up`] on a thread of its own, unless one is already
    /// running; it prints one line with the outcome. Returns whether a
    /// warm-up was started.
    pub fn warm_up_in_background(&self) -> bool {
        if self.inner.warming.swap(true, Ordering::AcqRel) {
            return false;
        }
        let synth = self.clone();
        let spawned = std::thread::Builder::new()
            .name("speech-cpp-warm-up".to_owned())
            .spawn(move || {
                match synth.warm_up() {
                    Ok(rate) => eprintln!(
                        "speech-cpp: worker ready model={} rate={rate}",
                        synth.inner.config.model
                    ),
                    Err(error) => eprintln!(
                        "speech-cpp: the worker is not ready ({error:?}); replies fall back until it is, and the next one starts it again"
                    ),
                }
                synth.inner.warming.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.inner.warming.store(false, Ordering::Release);
            return false;
        }
        true
    }

    /// A live worker with the anchor voice added, started if needed.
    fn ready_worker<'a>(
        &self,
        slot: &'a mut Option<Worker>,
        deadline: Instant,
    ) -> Result<&'a mut Worker, SynthError> {
        if slot.as_mut().is_some_and(|worker| !worker.alive()) {
            // Dropping it ends the whole tree.
            *slot = None;
        }
        if slot.is_none() {
            *slot = Some(Worker::spawn(&self.inner.config)?);
        }
        let worker = slot.as_mut().expect("worker just set");
        if !worker.anchor_added {
            let result = self.add_anchor(worker, deadline.max(Instant::now() + ANCHOR_BUDGET));
            if let Err(error) = result {
                if worker.broken {
                    *slot = None;
                }
                return Err(error);
            }
        }
        Ok(slot.as_mut().expect("worker kept"))
    }

    /// The anchor clip (from disk when a valid one is cached, otherwise
    /// synthesized now) added to the worker as a named voice.
    fn add_anchor(&self, worker: &mut Worker, deadline: Instant) -> Result<(), SynthError> {
        let path = &self.inner.anchor_path;
        // A clip this module wrote, whole; anything else is remade.
        let cached = std::fs::read(path)
            .ok()
            .and_then(|bytes| wav::parse_header(bytes.len() as u64, &bytes))
            .is_some();
        if !cached {
            let mut request = self.request_base(ANCHOR_TEXT);
            request["voice"] = json!("none");
            let samples = worker.call(request, deadline)?;
            if samples.is_empty() {
                return Err(SynthError::Engine(
                    "speech-cpp: the anchor clip is empty".to_owned(),
                ));
            }
            let bytes = wav::encode_pcm16(&samples, worker.sample_rate).ok_or_else(|| {
                SynthError::Engine("speech-cpp: cannot encode the anchor clip".to_owned())
            })?;
            write_atomically(path, &bytes).map_err(|error| {
                SynthError::Engine(format!(
                    "speech-cpp: cannot keep the anchor clip ({:?})",
                    error.kind()
                ))
            })?;
        }
        let request = json!({
            "type": "add_voice",
            "name": self.inner.anchor_id,
            "path": path.to_string_lossy(),
        });
        if let Err(error) = worker.call(request, deadline) {
            if cached && !worker.broken {
                // The worker refused the clip on disk: make a new one next
                // time rather than refuse every reply.
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
        worker.anchor_added = true;
        Ok(())
    }

    /// The fixed member set of a synthesis line, without its voice.
    fn request_base(&self, text: &str) -> Value {
        let mut request = json!({
            "type": "synthesize",
            "text": text,
            "seed": self.inner.config.seed,
        });
        if let Some(instructions) = &self.inner.config.instructions {
            request["instructions"] = json!(instructions);
        }
        request
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("wav.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

impl Synthesizer for SpeechCppSynthesizer {
    fn synthesize(
        &self,
        text: &str,
        _settings: &GenerationSettings,
        deadline: Instant,
    ) -> Result<Pcm, SynthError> {
        if text.chars().count() > self.inner.config.max_text_chars {
            return Err(SynthError::Engine(
                "text exceeds the bridge limit".to_owned(),
            ));
        }
        if deadline.saturating_duration_since(Instant::now()).is_zero() {
            return Err(SynthError::DeadlineExceeded);
        }
        // The server runs one synthesis at a time, so the only other holder
        // is the warm-up: fail fast rather than wait out a model load.
        let mut slot = match self.inner.worker.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {
                return Err(SynthError::Engine(
                    "speech-cpp: the worker is still loading the model".to_owned(),
                ));
            }
        };
        // A reply never waits for a model load or an anchor: without a ready
        // worker it starts one in the background and fails at once.
        if !slot.as_mut().is_some_and(Worker::alive) {
            // Dropping it ends the whole tree.
            *slot = None;
        }
        let Some(worker) = slot.as_mut().filter(|worker| worker.anchor_added) else {
            drop(slot);
            self.warm_up_in_background();
            return Err(SynthError::Engine(
                "speech-cpp: the worker is still loading the model".to_owned(),
            ));
        };
        let mut request = self.request_base(text);
        request["voice"] = json!(self.inner.anchor_id);
        let result = worker.call(request, deadline);
        let sample_rate = worker.sample_rate;
        if worker.broken {
            *slot = None;
        }
        let samples = result?;
        if samples.is_empty() {
            return Err(SynthError::Engine(
                "speech-cpp: the worker returned no audio".to_owned(),
            ));
        }
        Ok(Pcm {
            samples,
            sample_rate,
        })
    }

    /// Not a digest: a stable identity string (backend, model, seed,
    /// instructions hash and anchor) that the server mixes into the content
    /// address and records as the model version.
    fn bundle_sha256(&self) -> &str {
        &self.inner.identity
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SpeechCppConfig {
        let mut config = SpeechCppConfig::new("speech");
        config.anchor_dir = std::env::temp_dir().join("aivtuber-speech-cpp-unit");
        config
    }

    #[test]
    fn the_default_model_is_v5_small_mf_and_validates() {
        let config = config();
        assert_eq!(config.model, "irodori-tts-v5-mf");
        assert!(config.validate().is_ok());
    }

    #[test]
    fn misconfiguration_is_refused() {
        let bad = [
            SpeechCppConfig {
                program: PathBuf::new(),
                ..config()
            },
            SpeechCppConfig {
                model: "qwen3-tts-0.6b".to_owned(),
                ..config()
            },
            SpeechCppConfig {
                model: "irodori-tts-large".to_owned(),
                ..config()
            },
            SpeechCppConfig {
                device: Some("Vulkan0 --x".to_owned()),
                ..config()
            },
            SpeechCppConfig {
                threads: Some(0),
                ..config()
            },
            SpeechCppConfig {
                instructions: Some("a\nb".to_owned()),
                ..config()
            },
            SpeechCppConfig {
                instructions: Some("あ".repeat(201)),
                ..config()
            },
            SpeechCppConfig {
                max_text_chars: 0,
                ..config()
            },
        ];
        for config in bad {
            assert!(config.validate().is_err(), "{config:?}");
        }
        let mut empty_dir = config();
        empty_dir.anchor_dir = PathBuf::new();
        assert!(SpeechCppSynthesizer::new(&empty_dir).is_err());
    }

    #[test]
    fn the_anchor_name_tracks_what_decides_the_speaker() {
        let base = anchor_id(&config());
        assert!(base.starts_with("aivtuber-anchor-"));
        assert_eq!(base, anchor_id(&config()));
        for other in [
            SpeechCppConfig {
                seed: 7,
                ..config()
            },
            SpeechCppConfig {
                model: "irodori-tts-v5".to_owned(),
                ..config()
            },
            SpeechCppConfig {
                instructions: Some("明るく元気な話し方".to_owned()),
                ..config()
            },
        ] {
            assert_ne!(base, anchor_id(&other));
        }
        // The device and threads do not change the speaker: the cached anchor
        // file keeps it.
        assert_eq!(
            base,
            anchor_id(&SpeechCppConfig {
                device: Some("Vulkan0".to_owned()),
                threads: Some(4),
                ..config()
            })
        );
    }

    #[test]
    fn error_codes_are_short_identifiers() {
        let message = |code: Value| {
            json!({"type": "error", "error": {"code": code, "message": "秘密のテキスト"}})
                .as_object()
                .cloned()
                .unwrap()
        };
        assert_eq!(error_code(&message(json!("out_of_range"))), "out_of_range");
        assert_eq!(error_code(&message(json!("a b/c"))), "abc");
        assert_eq!(error_code(&message(json!(5))), "unknown");
        assert_eq!(error_code(&message(json!("!!"))), "unknown");
    }
}
