//! Authenticated local operator control transport (issue #56).
//!
//! The daemon binds a local-socket endpoint (Windows named pipe / Unix domain
//! socket) that terminates in the existing `LocalControlIngress` /
//! authenticated capability boundary. Operator commands never share the
//! untrusted content queue: they are applied directly through
//! `ProductionApp::handle_control`, the same emergency path used by operator
//! hotkeys, so control stays responsive while content ingress, model
//! services, or adapters are degraded or saturated.
//!
//! Security properties implemented here:
//! - the transport is local-machine scope by default (named pipe / Unix
//!   socket, never TCP) so accidental network exposure is not possible,
//! - authentication is required before any `AuthenticatedControl` is minted
//!   (constant-time secret comparison inside `LocalControlIngress`),
//! - every privileged action is capability-checked by
//!   `SecurityRuntime::handle_control_with_scheduler`,
//! - the connection secret is never written to logs or status output,
//! - requests are rate-limited with a token bucket; the control endpoint has
//!   its own bounded queue and does not contend with content ingress,
//! - accepted and rejected operator actions are audited.
//!
//! Unmute semantics (issue #56 acceptance): `unmute` is intentionally NOT
//! supported. Mute is a latching emergency state — resuming output requires
//! restarting the daemon with a verified configuration. This is documented in
//! `docs/production-runtime.adoc`.

use crate::{
    AdapterHealth, ProductionApp, RoutePlanner, SupportBundle, SupportBundleBuilder,
    SupportBundleProvenance,
};
use aivtuber_domain::{LocalControlIngress, OperatorCommandInput};
use aivtuber_runtime::ControlOutcome;
use interprocess::local_socket::traits::tokio::Listener as _;
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::timeout,
};
use uuid::Uuid;

/// One line-delimited JSON request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorRequest {
    /// One of `status`, `stop`, `mute`, `diagnose`, `perception.enable`,
    /// `perception.disable`, `memory.export`, `model.select`, `voice.apply`,
    /// `voice.key.remove`, `voice.key.check`, `voice.preview` (the voice
    /// settings of #360; the key itself is entered in the panel only),
    /// `ingress.connect`, `ingress.disconnect`, `ingress.key.remove` (the
    /// stream-chat connections of #361; the YouTube key is entered in the
    /// panel only),
    /// `avatar.confirm`, `avatar.select`, `avatar.delete`, `avatar.discard`
    /// (the avatar choice of #362; the upload itself is panel-only),
    /// `avatar.captions` (`on` or `off`: subtitles on the avatar page, #631),
    /// `speech_input.enable`, `speech_input.disable` (voice input, #400),
    /// `speech_input.device`, `speech_input.duplex` (the capture device and the
    /// half/full duplex choice, #396),
    /// `persona.set`, `persona.get` (the character sheet, #401),
    /// `topics.set`, `topics.get` (the operator topic list, #87 S2; also
    /// `persona.configure`),
    /// `initiative.enable`, `initiative.disable` (speak on its own when no
    /// chat arrives, #87),
    /// `session_log.enable`, `session_log.disable`, `session_log.delete` (the
    /// opt-in local session conversation log and deleting its files, #463),
    /// `memory.seed.get`, `memory.seed.set` (the operator memory seed, #402),
    /// `panel.url` (show the operation panel URL again, #388),
    /// `app.shutdown` (stop everything, answer, then end the app, #449).
    pub action: String,
    /// Opaque session secret presented by the operator client.
    pub secret: String,
    /// Optional client-provided id; the server assigns one when absent.
    #[serde(default)]
    pub request_id: Option<String>,
    /// The one argument an action may take: the model alias for
    /// `model.select`, the settings patch (JSON text) for `voice.apply`, the
    /// `{"platform","target"}` / `{"platform"}` JSON for `ingress.connect` /
    /// `ingress.disconnect`, a model hash (or hash prefix, or `sample`) for the
    /// `avatar.*` actions, the whole new character sheet for `persona.set`
    /// (empty clears it), the whole seed document for `memory.seed.set`, the
    /// capture device name (empty is the system default) for
    /// `speech_input.device` and `half` or `full` for `speech_input.duplex`.
    /// Ignored by every other action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<String>,
}

/// One line-delimited JSON response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorResponse {
    pub request_id: String,
    pub ok: bool,
    /// Human-readable outcome. Never contains secret material.
    pub detail: String,
    /// Machine-readable snapshot for `status`; absent for other actions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<OperatorStatusSnapshot>,
    /// The memory seed export (#321); present only for a successful
    /// `memory.export`, and for a successful `memory.seed.get` (#402, the
    /// operator's own seed, `skipped` 0). The daemon returns it and writes
    /// nothing for an export: the client chooses the destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_export: Option<OperatorMemoryExport>,
    /// The character sheet text (#401); present only for a successful
    /// `persona.get` (and the topic list text for `topics.get`, #87 S2), to the
    /// authenticated caller. Never logged or audited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<String>,
    /// The operation panel's launch URL (#388); present only for a successful
    /// `panel.url`, to the authenticated caller. It carries the per-launch
    /// panel secret: never logged or audited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_url: Option<String>,
}

/// A memory seed export in seed-file format (`schemas/memory-seed.schema.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorMemoryExport {
    /// The seed-format JSON document, ready to write byte for byte.
    pub seed_json: String,
    pub entries: usize,
    /// Live writer entries left out because they do not meet the seed bounds.
    pub skipped: usize,
    pub content_hash: String,
}

/// Health/queue snapshot without secret material.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorStatusSnapshot {
    pub muted: bool,
    pub audio_error: Option<String>,
    pub avatar_error: Option<String>,
    pub stream_error: Option<String>,
    pub content_queue: usize,
    pub scheduler_items: usize,
    pub generation_active: bool,
    /// Whether the performer is speaking now (#440). Display data only.
    #[serde(default)]
    pub speaking: bool,
    /// Live screen perception (#90 S1b). Absent unless perception is composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perception: Option<OperatorPerceptionStatus>,
    /// The local Thinking model selector (#357). Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_model: Option<crate::ThinkingModelStatus>,
    /// Session Thinking tokens/cost and the optional spend cap (#367). Absent
    /// unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_usage: Option<crate::ThinkingUsageStatus>,
    /// The opt-in System One affect judge (#426): phrases judged, fallbacks by
    /// reason, answer latency. Counters only, never text. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub affect_judge: Option<aivtuber_generative::AffectJudgeStatus>,
    /// The voice settings (#360): which voice speaks, the choice, the key's
    /// state (never the key). Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<crate::VoiceStatus>,
    /// The stream-chat connections (#361): per platform state, counters and
    /// last error, and whether a YouTube key is set (never the key). Absent
    /// unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_ingress: Option<crate::ChatIngressStatus>,
    /// The VRM avatar choice (#362): the active model, the stored ones, the
    /// pending candidate with its licence summary. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_model: Option<crate::AvatarStatus>,
    /// Voice input (#400): whether it can be switched, its state, and whether
    /// Thinking is remote. Absent when no speech sidecar is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice_input: Option<crate::SpeechInputStatus>,
    /// The operator's character sheet (#404): whether one is loaded, its length
    /// and a SHA-256 prefix, never the text. Absent unless
    /// `AIVTUBER_PERSONA_FILE` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona: Option<crate::persona::PersonaStatus>,
    /// Live editing of the character sheet (#401): whether a save reaches the
    /// file and whether the sheet goes to a cloud model. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persona_editor: Option<crate::persona::PersonaEditorStatus>,
    /// Live editing of the operator memory seed (#402): entry count, identity
    /// hash, whether a save reaches the file and whether relevant entries go to
    /// a cloud model. Never a claim. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_seed_editor: Option<crate::MemorySeedEditorStatus>,
    /// The idle initiative (#87): the operator toggle and the counters (fired,
    /// completed, failed, preempted, suppressed by reason). Text-free. Absent
    /// unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiative: Option<crate::InitiativeStatus>,
    /// Repeated-phrase counters (#89): spoken, exact and near repeats by
    /// origin, and initiative phrases refused for repeating. Text-free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeats: Option<crate::RepeatStatus>,
    /// The opt-in session conversation log (#463): the switch, where it
    /// writes and counters. Never any logged text. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_log: Option<crate::SessionLogStatus>,
    /// Whether the AI is given viewers' display names (#633): the switch and
    /// counters, never a name. Absent unless composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_names: Option<crate::viewer_names::ViewerNamesStatus>,
    /// The thinking cue (#82 S1): counters only, never text. Absent unless
    /// composed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_cue: Option<crate::ThinkingCueStatus>,
}

/// Operator-visible, text-free perception status: whether it is running, why
/// the runtime suspended it, and the counters that explain what it is doing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatorPerceptionStatus {
    /// `off`, `probing`, `active` or `suspended`.
    pub status: String,
    /// Why the runtime suspended it (for example `latency_spill`).
    pub suspend_reason: Option<String>,
    /// `disabled`, `healthy` or `unavailable`.
    pub availability: String,
    pub last_probe_ms: Option<u64>,
    pub captures_ok: u64,
    pub captures_failed: u64,
    pub captures_late: u64,
    pub yielded_thinking: u64,
    pub yielded_speech: u64,
    pub observations_accepted: u64,
}

impl OperatorPerceptionStatus {
    fn from_report(report: &crate::PerceptionStatusReport) -> Self {
        Self {
            status: report.governor.status.name().to_owned(),
            suspend_reason: report
                .governor
                .suspend_reason
                .map(|reason| reason.name().to_owned()),
            availability: report.availability.name().to_owned(),
            last_probe_ms: report.governor.last_probe_ms,
            captures_ok: report.governor.metrics.captures_ok,
            captures_failed: report.governor.metrics.captures_failed,
            captures_late: report.governor.metrics.captures_late,
            yielded_thinking: report.governor.metrics.yielded_thinking,
            yielded_speech: report.governor.metrics.yielded_speech,
            observations_accepted: report.tracker.observations_accepted,
        }
    }
}

impl OperatorStatusSnapshot {
    pub fn from_app<R: RoutePlanner>(app: &ProductionApp<R>, now_ms: u64) -> Self {
        let health: &AdapterHealth = app.health();
        let generation = app.generation_execution_snapshot();
        Self {
            muted: app.is_muted(),
            audio_error: health.audio_error.clone(),
            avatar_error: health.avatar_error.clone(),
            stream_error: health.stream_error.clone(),
            content_queue: app.content_queue_len(),
            scheduler_items: app.scheduler_item_count(),
            // `!is_quiescent()` also covers published-but-undrained completions
            // (issue #177), so status never reports idle mid drain window.
            generation_active: generation
                .as_ref()
                .is_some_and(|snapshot| !snapshot.is_quiescent()),
            speaking: app.performer_speaking(),
            perception: app
                .perception()
                .map(|service| OperatorPerceptionStatus::from_report(&service.report(now_ms))),
            thinking_model: app.thinking_model_status(),
            thinking_usage: app.thinking_usage_status(),
            affect_judge: app.affect_judge_status(),
            voice: app.voice_status(),
            chat_ingress: app.chat_ingress_status(),
            avatar_model: app.avatar_status(),
            voice_input: app.speech_input_status(),
            persona: app.persona_status(),
            persona_editor: app.persona_editor_status(),
            memory_seed_editor: app.memory_seed_editor_status(),
            initiative: app.initiative_status(),
            repeats: Some(app.repeat_status()),
            session_log: app.session_log_status(),
            viewer_names: app.viewer_names_status(),
            thinking_cue: app.thinking_cue_status(),
        }
    }
}

#[derive(Debug)]
pub enum OperatorControlError {
    InvalidConfiguration(&'static str),
    Bind(String),
}

impl std::fmt::Display for OperatorControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidConfiguration(field) => {
                write!(f, "invalid operator control configuration: {field}")
            }
            Self::Bind(detail) => write!(f, "failed to bind operator control endpoint: {detail}"),
        }
    }
}

impl std::error::Error for OperatorControlError {}

/// Token-bucket rate limiter for local control requests. A misbehaving local
/// client cannot flood the endpoint; emergency control has its own bounded
/// queue and never contends with content ingress.
#[derive(Debug)]
pub struct OperatorRateLimiter {
    capacity: u32,
    refill_per_second: u32,
    tokens: f64,
    last_refill: std::time::Instant,
    rejected: u64,
}

impl OperatorRateLimiter {
    pub fn new(capacity: u32, refill_per_second: u32) -> Self {
        Self {
            capacity,
            refill_per_second,
            tokens: f64::from(capacity),
            last_refill: std::time::Instant::now(),
            rejected: 0,
        }
    }

    pub fn try_acquire(&mut self) -> bool {
        let now = std::time::Instant::now();
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * f64::from(self.refill_per_second))
                .min(f64::from(self.capacity));
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            self.rejected += 1;
            false
        }
    }

    pub fn rejected(&self) -> u64 {
        self.rejected
    }
}

/// A request dispatched from the endpoint task to the runtime thread. The
/// presented secret is moved in a plain `String` but is consumed by the
/// constant-time comparison inside `LocalControlIngress` and never logged.
pub struct DispatchedOperatorRequest {
    pub request: OperatorRequest,
    pub respond: oneshot::Sender<OperatorResponse>,
}

/// Result handed back to the endpoint task after the runtime thread applies
/// (or rejects) a dispatched request.
pub type DispatchOutcome = OperatorResponse;

/// Optional capabilities the operator endpoint's ingress holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OperatorEndpointOptions {
    /// Live screen perception is composed (#90 S1b): `perception.control`.
    pub perception: bool,
    /// The memory writer is composed (#321): `memory.admin` for the export.
    pub memory_export: bool,
    /// A Thinking model allowlist is composed (#357): `model.select`.
    pub model_select: bool,
    /// Voice settings are composed (#360): `voice.configure`.
    pub voice_configure: bool,
    /// Stream-chat connections are composed (#361): `ingress.control`.
    pub ingress_control: bool,
    /// The avatar store is composed (#362): `avatar.configure`.
    pub avatar_configure: bool,
    /// Voice input is composed (#400): `speech_input.control`.
    pub speech_input_control: bool,
    /// Live character-sheet editing is composed (#401): `persona.configure`.
    pub persona_configure: bool,
    /// Live memory-seed editing is composed (#402): the closed `memory.admin`
    /// is held for the `memory.seed.*` actions as well as `memory.export`.
    pub memory_seed_edit: bool,
    /// The idle initiative is composed (#87): `initiative.control`.
    pub initiative_control: bool,
    /// The session conversation log is composed (#463): `session_log.control`.
    pub session_log_control: bool,
    /// The viewer-name switch is composed (#633): `viewer_names.control`.
    pub viewer_names_control: bool,
}

/// Authenticated operator control endpoint.
pub struct OperatorControlServer {
    name: String,
    ingress: Arc<LocalControlIngress>,
    dispatcher_tx: mpsc::Sender<DispatchedOperatorRequest>,
}

impl OperatorControlServer {
    /// Create the server for a local socket name. On Windows the name is a
    /// named pipe in the `\\.\pipe\` namespace; on Unix a filesystem path.
    /// The daemon generates the secret and exposes it to operator clients via
    /// `AIVTUBER_CONTROL_SECRET`-scoped delivery (see docs).
    pub fn new(
        name: &str,
        secret: [u8; 32],
    ) -> Result<(Self, mpsc::Receiver<DispatchedOperatorRequest>), OperatorControlError> {
        Self::with_options(name, secret, OperatorEndpointOptions::default())
    }

    /// Like [`Self::new`], and when `perception` is true the endpoint's local
    /// ingress also holds `perception.control` (#90 S1b), so the operator who
    /// holds the control secret can enable and disable live screen perception.
    /// It is only true when perception is composed; nothing else can mint it.
    pub fn with_perception_control(
        name: &str,
        secret: [u8; 32],
        perception: bool,
    ) -> Result<(Self, mpsc::Receiver<DispatchedOperatorRequest>), OperatorControlError> {
        Self::with_options(
            name,
            secret,
            OperatorEndpointOptions {
                perception,
                ..OperatorEndpointOptions::default()
            },
        )
    }

    /// Like [`Self::new`], with the optional capabilities the composition
    /// root opted into. Each is false unless the feature it controls is
    /// composed, so the endpoint never holds authority for something that is
    /// not running.
    pub fn with_options(
        name: &str,
        secret: [u8; 32],
        options: OperatorEndpointOptions,
    ) -> Result<(Self, mpsc::Receiver<DispatchedOperatorRequest>), OperatorControlError> {
        let OperatorEndpointOptions {
            perception,
            memory_export,
            model_select,
            voice_configure,
            ingress_control,
            avatar_configure,
            speech_input_control,
            persona_configure,
            memory_seed_edit,
            initiative_control,
            session_log_control,
            viewer_names_control,
        } = options;
        let name = name.trim();
        if name.is_empty() {
            return Err(OperatorControlError::InvalidConfiguration("endpoint name"));
        }

        let mut capabilities = std::collections::BTreeSet::from([
            aivtuber_domain::Capability::PerformerStop,
            aivtuber_domain::Capability::PerformerMute,
        ]);
        if perception {
            capabilities.insert(aivtuber_domain::Capability::PerceptionControl);
        }
        if model_select {
            // `model.select` is held only so the `model.select` action can mint
            // it; the app still checks the alias against its allowlist.
            capabilities.insert(aivtuber_domain::Capability::ModelSelect);
        }
        if voice_configure {
            // `voice.configure` is held only so the `voice.*` actions can mint
            // it; the voice settings are validated, bounded data and the
            // Aivis switch needs an explicit egress confirmation.
            capabilities.insert(aivtuber_domain::Capability::VoiceConfigure);
        }
        if ingress_control {
            // `ingress.control` is held only so the `ingress.*` actions can
            // mint it; what a started sidecar writes is still admitted as
            // untrusted public chat under the app's own ingress ceiling.
            capabilities.insert(aivtuber_domain::Capability::IngressControl);
        }
        if avatar_configure {
            // `avatar.configure` is held only so the `avatar.*` actions can
            // mint it; an uploaded model is untrusted data that must pass the
            // VRM inspection and an explicit confirmation before it is shown.
            capabilities.insert(aivtuber_domain::Capability::AvatarConfigure);
        }
        if speech_input_control {
            // `speech_input.control` is held only so the `speech_input.*`
            // actions can mint it; what the microphone sidecar hears is still
            // admitted as untrusted speech under the app's ingress ceiling.
            capabilities.insert(aivtuber_domain::Capability::SpeechInputControl);
        }
        if persona_configure {
            // `persona.configure` is held only so the `persona.*` actions can
            // mint it. The text it sets is data in the Thinking request and
            // grants nothing.
            capabilities.insert(aivtuber_domain::Capability::PersonaConfigure);
        }
        if initiative_control {
            // `initiative.control` is held only so the `initiative.*` actions
            // can mint it. It switches whether the performer may speak on its
            // own; it cannot say what is spoken.
            capabilities.insert(aivtuber_domain::Capability::InitiativeControl);
        }
        if session_log_control {
            // `session_log.control` is held only so the `session_log.*`
            // actions can mint it. It switches recording and deletes saved
            // logs; it cannot read a log or say what is logged.
            capabilities.insert(aivtuber_domain::Capability::SessionLogControl);
        }
        if viewer_names_control {
            // `viewer_names.control` is held only so the panel's switch can
            // mint it. It cannot read a name.
            capabilities.insert(aivtuber_domain::Capability::ViewerNamesControl);
        }
        if memory_export || memory_seed_edit {
            // `memory.admin` is held only so `memory.export` and the
            // `memory.seed.*` actions (#402) can mint it; no other action maps
            // to it. Only `memory.seed.set` changes memory, and only the
            // operator-seed entries through the seed permit.
            capabilities.insert(aivtuber_domain::Capability::MemoryAdmin);
        }
        let ingress = Arc::new(
            LocalControlIngress::new(
                "operator-control",
                "operator:local",
                aivtuber_domain::AuthorizationMethod::SignedLocalApi,
                capabilities,
                aivtuber_domain::ControlSecret::new(secret),
            )
            .map_err(|_| OperatorControlError::InvalidConfiguration("ingress"))?,
        );

        let (dispatcher_tx, dispatcher_rx) = mpsc::channel::<DispatchedOperatorRequest>(64);
        let server = Self {
            name: name.to_owned(),
            ingress,
            dispatcher_tx,
        };
        Ok((server, dispatcher_rx))
    }

    pub fn endpoint_name(&self) -> &str {
        &self.name
    }

    /// The shared ingress used to authenticate every dispatched request on
    /// the runtime thread. Cloning the `Arc` is cheap and does not widen
    /// authority: the ingress itself only mints scoped capability sets.
    pub fn ingress(&self) -> Arc<LocalControlIngress> {
        self.ingress.clone()
    }

    /// Bind the local socket and serve connections until the listener fails.
    ///
    /// Each accepted connection handles line-delimited JSON requests; every
    /// request is authenticated independently. Invalid or unauthenticated
    /// requests receive a rejection response; they can never mint control
    /// authority.
    pub async fn serve(
        &self,
        rate: Arc<Mutex<OperatorRateLimiter>>,
    ) -> Result<(), OperatorControlError> {
        let listener = self
            .bind_listener()
            .await
            .map_err(|error| OperatorControlError::Bind(error.to_string()))?;
        eprintln!("operator_control: listening endpoint={}", self.name);

        loop {
            let conn = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    eprintln!("operator_control: accept_error={error}");
                    continue;
                }
            };
            let dispatcher = self.dispatcher_tx.clone();
            let rate = rate.clone();
            let ingress = self.ingress.clone();
            tokio::spawn(async move {
                handle_connection(conn, ingress, dispatcher, rate).await;
            });
        }
    }

    async fn bind_listener(&self) -> std::io::Result<interprocess::local_socket::tokio::Listener> {
        #[cfg(windows)]
        {
            use interprocess::local_socket::{GenericNamespaced, ToNsName};
            let name = self.name.as_str().to_ns_name::<GenericNamespaced>()?;
            interprocess::local_socket::ListenerOptions::new()
                .name(name)
                .create_tokio()
        }
        #[cfg(unix)]
        {
            use interprocess::local_socket::{GenericFilePath, ToFsName};
            let path = std::path::PathBuf::from(&self.name);
            let name = path.to_fs_name::<GenericFilePath>()?;
            interprocess::local_socket::ListenerOptions::new()
                .name(name)
                .create_tokio()
        }
    }
}

/// One request line. A `voice.apply` patch (at most 2048 bytes, JSON inside a
/// JSON string) is the largest legitimate request.
const MAX_RECORD_BYTES: usize = 8 * 1_024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

async fn handle_connection(
    mut conn: interprocess::local_socket::tokio::Stream,
    _ingress: Arc<LocalControlIngress>,
    dispatcher: mpsc::Sender<DispatchedOperatorRequest>,
    rate: Arc<Mutex<OperatorRateLimiter>>,
) {
    let mut pending: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0_u8; 256];

    loop {
        let need_line = !pending.contains(&b'\n');
        if need_line {
            match timeout(REQUEST_TIMEOUT, conn.read(&mut chunk)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(n)) => {
                    pending.extend_from_slice(&chunk[..n]);
                    if pending.len() > MAX_RECORD_BYTES {
                        let _ = conn
                            .write_all(
                                b"{\"request_id\":\"\",\"ok\":false,\"detail\":\"record too large\"}\n",
                            )
                            .await;
                        break;
                    }
                    if !pending.contains(&b'\n') {
                        continue;
                    }
                }
            }
        }

        let Some(line_end) = pending.iter().position(|byte| *byte == b'\n') else {
            continue;
        };
        let line: Vec<u8> = pending.drain(..=line_end).collect();
        let line = String::from_utf8_lossy(&line);
        let line = line.trim();

        if rate.lock().expect("rate limiter poisoned").try_acquire() {
            let request: Option<OperatorRequest> = serde_json::from_str(line).ok();
            match request {
                Some(request) => {
                    let (tx, rx) = oneshot::channel();
                    if dispatcher
                        .send(DispatchedOperatorRequest {
                            request,
                            respond: tx,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                    if let Ok(response) = rx.await {
                        let mut body = serde_json::to_vec(&response).unwrap_or_default();
                        body.push(b'\n');
                        if conn.write_all(&body).await.is_err() {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                None => {
                    let _ = conn
                        .write_all(
                            b"{\"request_id\":\"\",\"ok\":false,\"detail\":\"invalid request\"}\n",
                        )
                        .await;
                }
            }
        } else {
            let _ = conn
                .write_all(b"{\"request_id\":\"\",\"ok\":false,\"detail\":\"rate limited\"}\n")
                .await;
        }
    }
}

/// Authenticate and apply one dispatched request on the runtime thread. This
/// is the only path that can mint `AuthenticatedControl` for the endpoint.
pub fn apply_dispatched_request<R: RoutePlanner>(
    ingress: &LocalControlIngress,
    app: &mut ProductionApp<R>,
    dispatched: &DispatchedOperatorRequest,
    now_ms: u64,
) -> OperatorResponse {
    apply_operator_request(ingress, app, &dispatched.request, now_ms)
}

/// The same verification, capability minting and audit for a request that did
/// not arrive over the control socket. The local operation panel (#335) calls
/// this for stop and mute with the control secret the daemon already holds, so
/// a panel button is exactly an `aivtuberctl` invocation and no second
/// authority path exists.
pub fn apply_operator_request<R: RoutePlanner>(
    ingress: &LocalControlIngress,
    app: &mut ProductionApp<R>,
    request: &OperatorRequest,
    now_ms: u64,
) -> OperatorResponse {
    let request_id = request
        .request_id
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());

    if request.action != "status"
        && request.action != "stop"
        && request.action != "mute"
        && request.action != "diagnose"
        && request.action != "perception.enable"
        && request.action != "perception.disable"
        && request.action != "memory.export"
        && !is_memory_seed_action(&request.action)
        && request.action != "model.select"
        && !is_tcp_voice_action(&request.action)
        && !is_tcp_ingress_action(&request.action)
        && !is_tcp_avatar_action(&request.action)
        && !is_speech_input_action(&request.action)
        && !is_persona_action(&request.action)
        && !is_topics_action(&request.action)
        && !is_initiative_action(&request.action)
        && !is_session_log_action(&request.action)
        && request.action != "panel.url"
        && request.action != "app.shutdown"
    {
        let detail = format!("unknown action {}", request.action);
        app.audit_operator_action(&request_id, &request.action, &detail, false);
        return rejection(&request_id, &detail);
    }

    let secret_bytes = request.secret.as_bytes();
    if secret_bytes.len() != 32 {
        let detail = "authentication failed".to_owned();
        app.audit_operator_action(&request_id, &request.action, &detail, false);
        return rejection(&request_id, &detail);
    }
    let mut presented = [0_u8; 32];
    presented.copy_from_slice(secret_bytes);
    apply_with_presented_secret(
        ingress,
        app,
        request_id,
        &request.action,
        request.argument.as_deref(),
        presented,
        now_ms,
    )
}

/// The voice settings actions (#360), all under `voice.configure`.
fn is_voice_action(action: &str) -> bool {
    matches!(
        action,
        "voice.apply" | "voice.key.set" | "voice.key.remove" | "voice.key.check" | "voice.preview"
    )
}

/// The ones the operator endpoint (`aivtuberctl`) may send: not the key, which
/// would travel in a command line and a request log. The key is entered in
/// the panel only.
fn is_tcp_voice_action(action: &str) -> bool {
    is_voice_action(action) && action != "voice.key.set"
}

/// The stream-chat connection actions (#361), all under `ingress.control`.
fn is_ingress_action(action: &str) -> bool {
    matches!(
        action,
        "ingress.connect" | "ingress.disconnect" | "ingress.key.set" | "ingress.key.remove"
    )
}

/// The ones the operator endpoint (`aivtuberctl`) may send: not the YouTube
/// key, for the same reason as the voice key.
fn is_tcp_ingress_action(action: &str) -> bool {
    is_ingress_action(action) && action != "ingress.key.set"
}

/// The voice-input actions (#400, #396), all under `speech_input.control`.
/// The operator endpoint (`aivtuberctl`) and the panel may send all of them.
fn is_speech_input_action(action: &str) -> bool {
    matches!(
        action,
        "speech_input.enable"
            | "speech_input.disable"
            | "speech_input.device"
            | "speech_input.duplex"
    )
}

/// The character sheet actions (#401), both under `persona.configure`. The
/// operator endpoint (`aivtuberctl`) and the panel may send both.
fn is_persona_action(action: &str) -> bool {
    matches!(action, "persona.set" | "persona.get")
}

/// The operator topic list actions (#87 S2), also under `persona.configure`:
/// both are operator-written text the Thinking request carries as
/// `operator_curated` data, so no new capability is minted for them.
fn is_topics_action(action: &str) -> bool {
    matches!(action, "topics.set" | "topics.get")
}

/// The idle-initiative switch (#87), both under `initiative.control`. The
/// operator endpoint (`aivtuberctl`) and the panel may send both.
fn is_initiative_action(action: &str) -> bool {
    matches!(action, "initiative.enable" | "initiative.disable")
}

/// "Speak about this topic now" (#595), under the same `initiative.control`.
/// Panel only: the TCP operator endpoint does not accept it.
fn is_initiative_speak_action(action: &str) -> bool {
    action == "initiative.speak_topic"
}

/// The session log actions (#463), all under `session_log.control`. The
/// operator endpoint (`aivtuberctl`) and the panel may send all three.
fn is_session_log_action(action: &str) -> bool {
    matches!(
        action,
        "session_log.enable" | "session_log.disable" | "session_log.delete"
    )
}

/// The viewer-name switch (#633), under `viewer_names.control`. Panel only,
/// because the panel is where the cloud notice is shown.
fn is_viewer_names_action(action: &str) -> bool {
    matches!(action, "viewer_names.enable" | "viewer_names.disable")
}

/// The memory seed actions (#402), both under the existing `memory.admin`. The
/// operator endpoint (`aivtuberctl`) and the panel may send both; nothing else
/// that holds `memory.admin` (export, erase) is reachable from the panel.
fn is_memory_seed_action(action: &str) -> bool {
    matches!(action, "memory.seed.get" | "memory.seed.set")
}

/// The avatar choice actions (#362), all under `avatar.configure`.
fn is_avatar_action(action: &str) -> bool {
    matches!(
        action,
        "avatar.upload"
            | "avatar.confirm"
            | "avatar.select"
            | "avatar.delete"
            | "avatar.discard"
            | "avatar.captions"
    )
}

/// The ones the operator endpoint (`aivtuberctl`) may send: not the upload,
/// which names a file the panel's HTTP layer staged and is panel-only.
fn is_tcp_avatar_action(action: &str) -> bool {
    is_avatar_action(action) && action != "avatar.upload"
}

/// Like [`apply_operator_request`] with the secret as the raw 32 bytes the
/// ingress compares, for an in-process caller that holds them (the local
/// panel, #335). A secret that is not valid UTF-8 (the generated one is raw
/// 256-bit entropy) cannot be carried by the text wire form, so it must not
/// be squeezed through it.
pub fn apply_operator_action<R: RoutePlanner>(
    ingress: &LocalControlIngress,
    app: &mut ProductionApp<R>,
    request_id: &str,
    action: &str,
    argument: Option<&str>,
    presented: &[u8; 32],
    now_ms: u64,
) -> OperatorResponse {
    if !matches!(action, "stop" | "mute" | "model.select" | "app.shutdown")
        && !is_voice_action(action)
        && !is_ingress_action(action)
        && !is_avatar_action(action)
        && !is_speech_input_action(action)
        && !is_persona_action(action)
        && !is_topics_action(action)
        && !is_initiative_action(action)
        && !is_initiative_speak_action(action)
        && !is_session_log_action(action)
        && !is_viewer_names_action(action)
        && !is_memory_seed_action(action)
    {
        let detail = format!("unknown action {action}");
        app.audit_operator_action(request_id, action, &detail, false);
        return rejection(request_id, &detail);
    }
    apply_with_presented_secret(
        ingress,
        app,
        request_id.to_owned(),
        action,
        argument,
        *presented,
        now_ms,
    )
}

fn apply_with_presented_secret<R: RoutePlanner>(
    ingress: &LocalControlIngress,
    app: &mut ProductionApp<R>,
    request_id: String,
    action: &str,
    argument: Option<&str>,
    presented: [u8; 32],
    now_ms: u64,
) -> OperatorResponse {
    if action == "status" || action == "diagnose" {
        // `status` and `diagnose` only read non-secret runtime state, so they
        // use constant-time secret verification without minting control
        // authority. All privileged actions go through `authenticate` below.
        if !ingress.verify_secret(&presented) {
            let detail = "authentication failed".to_owned();
            app.audit_operator_action(&request_id, action, &detail, false);
            return rejection(&request_id, &detail);
        }
        if action == "status" {
            let snapshot = OperatorStatusSnapshot::from_app(app, now_ms);
            app.audit_operator_action(&request_id, "status", "status", true);
            return OperatorResponse {
                request_id,
                ok: true,
                detail: "status".to_owned(),
                status: Some(snapshot),
                memory_export: None,
                persona: None,
                panel_url: None,
            };
        }
        // Issue #68: capture the bounded support bundle. Generation is
        // synchronous local work over already-retained state (no provider
        // calls, no scheduler mutation) so emergency control stays live.
        // Identity reports the daemon's live composition (#167), not
        // placeholders, so an attached bundle is comparable across incidents.
        let (profile, fingerprint) = app.composition_identity();
        let mut provenance = SupportBundleProvenance::from_build_env();
        // #404: the character sheet's identity (length and hash prefix), never
        // its text.
        provenance.persona = app.persona_status().map(|status| status.identity());
        let builder = SupportBundleBuilder::new(profile, fingerprint, provenance);
        let bundle: SupportBundle = builder.generate(app, wall_unix_millis());
        let detail = serde_json::to_string(&bundle)
            .unwrap_or_else(|_| "{\"error\":\"bundle serialization failed\"}".to_owned());
        app.audit_operator_action(&request_id, "diagnose", "bundle generated", true);
        return OperatorResponse {
            request_id,
            ok: true,
            detail,
            status: None,
            memory_export: None,
            persona: None,
            panel_url: None,
        };
    }

    // The two perception requests share one capability, named by this action;
    // the memory export is the `memory.admin` capability.
    let capability_action = if action.starts_with("perception.") {
        "perception.control".to_owned()
    } else if is_voice_action(action) {
        "voice.configure".to_owned()
    } else if is_ingress_action(action) {
        "ingress.control".to_owned()
    } else if is_avatar_action(action) {
        "avatar.configure".to_owned()
    } else if is_speech_input_action(action) {
        "speech_input.control".to_owned()
    } else if is_persona_action(action) || is_topics_action(action) {
        "persona.configure".to_owned()
    } else if is_initiative_action(action) || is_initiative_speak_action(action) {
        "initiative.control".to_owned()
    } else if is_session_log_action(action) {
        "session_log.control".to_owned()
    } else if is_viewer_names_action(action) {
        "viewer_names.control".to_owned()
    } else if action == "panel.url" {
        // No new capability: the operator endpoint's own `performer.stop`.
        "panel.url".to_owned()
    } else if action == "memory.export" || is_memory_seed_action(action) {
        "memory.admin".to_owned()
    } else {
        action.to_owned()
    };
    let input = OperatorCommandInput {
        event_id: format!("operator-{request_id}"),
        correlation_id: format!("operator-{request_id}"),
        sequence: 0,
        observed_at: rfc3339_from_ms(now_ms),
        action: capability_action,
        payload: std::collections::BTreeMap::new(),
    };

    let command = match ingress.authenticate(input, &presented) {
        Ok(command) => command,
        Err(_) => {
            let detail = "authentication failed".to_owned();
            app.audit_operator_action(&request_id, action, &detail, false);
            return rejection(&request_id, &detail);
        }
    };

    if action.starts_with("perception.") {
        let enable = action == "perception.enable";
        return match app.apply_perception_control(command.authority(), enable, now_ms) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail: detail.to_owned(),
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, detail, false);
                rejection(&request_id, detail)
            }
        };
    }

    if action == "model.select" {
        // The alias is audited only when it has the shape of one (bounded,
        // a-z 0-9 . _ -): a refusal never echoes arbitrary text.
        let alias = argument.unwrap_or("");
        let shown = if aivtuber_domain::is_valid_model_alias(alias) {
            alias
        } else {
            "(invalid alias)"
        };
        return match app.select_thinking_model(command.authority(), alias) {
            Ok(detail) => {
                let detail = format!("{shown}: {detail}");
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                let detail = format!("{shown}: {detail}");
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_voice_action(action) {
        // Audited without the argument: a settings patch carries the credit
        // line (free text) and the key action carries the key. The detail is
        // the validated settings summary (backend, model, speaker, style,
        // tuning) or a fixed phrase, never the key.
        return match app.configure_voice(command.authority(), action, argument) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_ingress_action(action) {
        // Audited without the argument: the connect request is re-derived as
        // the validated platform and target (public names, no key), and the
        // key action carries the key.
        return match app.configure_ingress(command.authority(), action, argument) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_topics_action(action) {
        // Audited without the argument: the text is the operator's topic list.
        // The detail is a fixed phrase with the count.
        return match app.configure_topics(command.authority(), action, argument) {
            Ok(outcome) => {
                app.audit_operator_action(&request_id, action, &outcome.detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail: outcome.detail,
                    status: None,
                    memory_export: None,
                    // The same text slot as the character sheet: only a
                    // successful `topics.get` fills it.
                    persona: outcome.text,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_persona_action(action) {
        // Audited without the argument: the text is the character sheet. The
        // detail is a fixed phrase with the sheet's length and hash prefix.
        return match app.configure_persona(command.authority(), action, argument) {
            Ok(outcome) => {
                app.audit_operator_action(&request_id, action, &outcome.detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail: outcome.detail,
                    status: None,
                    memory_export: None,
                    persona: outcome.text,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_session_log_action(action) {
        // The detail is a fixed phrase (never a path), so the audit record
        // carries the action and its outcome only.
        return match app.configure_session_log(command.authority(), action) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_viewer_names_action(action) {
        return match app.configure_viewer_names(command.authority(), action) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_initiative_speak_action(action) {
        // The argument is a position, never text; the detail names `#N` only.
        return match app.speak_topic_now(command.authority(), argument, now_ms, now_ms) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_initiative_action(action) {
        return match app.configure_initiative(command.authority(), action, now_ms) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_speech_input_action(action) {
        // The detail is a fixed phrase (never a path or a device name), so the
        // audit record carries the action and its outcome, not the argument.
        return match app.configure_speech_input(command.authority(), action, argument) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_avatar_action(action) {
        // Audited without the argument: the detail is re-derived from the
        // stored file (the model name, bounded untrusted text, and the content
        // hash), never file bytes or a request value.
        return match app.configure_avatar(command.authority(), action, argument) {
            Ok(detail) => {
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if is_memory_seed_action(action) {
        // Audited without the argument: the document is the operator's claims.
        // The detail is a fixed phrase with the entry count and the hash.
        return match app.configure_memory_seed(command.authority(), action, argument, now_ms) {
            Ok(outcome) => {
                app.audit_operator_action(&request_id, action, &outcome.detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail: outcome.detail,
                    status: None,
                    memory_export: outcome.seed.map(|seed| OperatorMemoryExport {
                        seed_json: seed.to_json(),
                        entries: seed.len(),
                        skipped: 0,
                        content_hash: seed.content_hash(),
                    }),
                    persona: None,
                    panel_url: None,
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if action == "panel.url" {
        // Audited as the bare action: the URL carries the panel secret and is
        // returned to the caller only.
        return match app.reveal_panel_url(command.authority()) {
            Ok(url) => {
                app.audit_operator_action(&request_id, action, "panel url shown", true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail: "panel url".to_owned(),
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: Some(url),
                }
            }
            Err(detail) => {
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    if action == "memory.export" {
        // Audited without claim text: only the counts and the content hash.
        return match app.export_memory_seed(command.authority(), now_ms) {
            Ok(export) => {
                let detail = format!(
                    "exported {} entries, skipped {}",
                    export.seed.len(),
                    export.skipped
                );
                app.audit_operator_action(&request_id, action, &detail, true);
                OperatorResponse {
                    request_id,
                    ok: true,
                    detail,
                    status: None,
                    memory_export: Some(OperatorMemoryExport {
                        seed_json: export.seed.to_json(),
                        entries: export.seed.len(),
                        skipped: export.skipped,
                        content_hash: export.seed.content_hash(),
                    }),
                    persona: None,
                    panel_url: None,
                }
            }
            Err(error) => {
                let detail = error.to_string();
                app.audit_operator_action(&request_id, action, &detail, false);
                rejection(&request_id, &detail)
            }
        };
    }

    match app.handle_control_reporting(&command, now_ms) {
        Ok((outcome, stop_report)) => {
            // `app.shutdown` (#449): the emergency stop above has run; latch
            // the exit. The composition loop ends the app only after this
            // reply has been flushed.
            let shutting_down = action == "app.shutdown";
            if shutting_down && let Err(detail) = app.request_shutdown(command.authority()) {
                app.audit_operator_action(&request_id, action, &detail, false);
                return rejection(&request_id, &detail);
            }
            let mut detail = match outcome {
                ControlOutcome::Stopped { cancelled } if shutting_down => {
                    format!("shutting down; stopped {cancelled} items")
                }
                ControlOutcome::Stopped { cancelled } => format!("stopped {cancelled} items"),
                ControlOutcome::Muted => "muted".to_owned(),
                ControlOutcome::AuthenticatedOther => "authenticated".to_owned(),
            };
            // Per-output result of ending already-started audio (#277): the
            // operator sees an unsupported/unconfirmed stop as such.
            if let Some(report) = stop_report {
                detail = format!("{detail}; {}", report.detail());
            }
            app.audit_operator_action(&request_id, action, &detail, true);
            OperatorResponse {
                request_id,
                ok: true,
                detail,
                status: None,
                memory_export: None,
                persona: None,
                panel_url: None,
            }
        }
        Err(error) => {
            let detail = format!("rejected: {error}");
            app.audit_operator_action(&request_id, action, &detail, false);
            rejection(&request_id, &detail)
        }
    }
}

fn rejection(request_id: &str, detail: &str) -> OperatorResponse {
    OperatorResponse {
        request_id: request_id.to_owned(),
        ok: false,
        detail: detail.to_owned(),
        status: None,
        memory_export: None,
        persona: None,
        panel_url: None,
    }
}

/// Wall-clock Unix time in milliseconds for bundle manifests only. The
/// control path itself stays on the monotonic runtime clock; the manifest
/// timestamp is explicitly a wall-clock capture time for incident reports.
fn wall_unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// The scheduler/runtime timeline is a monotonic millisecond counter, so the
/// operator envelope timestamp uses the same epoch-relative encoding used by
/// benchmarks instead of deriving wall-clock time in the control path.
/// `observed_at` for an operator command from the app's logical clock (ms
/// since launch), rendered as a valid RFC 3339 instant counted from the Unix
/// epoch. The minutes field must roll over into hours and days: a bare
/// `00:MM:SS` became `00:60:00` after one hour of uptime, the envelope failed
/// validation, and every privileged action, emergency stop included, was
/// refused as "authentication failed".
fn rfc3339_from_ms(now_ms: u64) -> String {
    crate::panel::rfc3339_utc(now_ms / 1_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operator_commands_still_authenticate_after_an_hour_of_uptime() {
        use aivtuber_domain::{
            AuthorizationMethod, Capability, ControlSecret, LocalControlIngress,
            OperatorCommandInput,
        };
        use std::collections::BTreeSet;
        let secret = [0x5A_u8; 32];
        let ingress = LocalControlIngress::new(
            "operator-control",
            "operator:local",
            AuthorizationMethod::SignedLocalApi,
            BTreeSet::from([Capability::PerformerStop]),
            ControlSecret::new(secret),
        )
        .expect("ingress");
        assert_eq!(rfc3339_from_ms(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_ms(3_599_999), "1970-01-01T00:59:59Z");
        assert_eq!(rfc3339_from_ms(3_600_000), "1970-01-01T01:00:00Z");
        assert_eq!(
            rfc3339_from_ms(86_400_000 * 45 + 1_000),
            "1970-02-15T00:00:01Z"
        );
        for now_ms in [
            0,
            3_599_999,
            3_600_000,
            7_265_000,
            86_400_000,
            86_400_000 * 400,
        ] {
            let input = OperatorCommandInput {
                event_id: "operator-test".to_owned(),
                correlation_id: "operator-test".to_owned(),
                sequence: 0,
                observed_at: rfc3339_from_ms(now_ms),
                action: "performer.stop".to_owned(),
                payload: std::collections::BTreeMap::new(),
            };
            assert!(
                ingress.authenticate(input, &secret).is_ok(),
                "stop must authenticate at uptime {now_ms} ms"
            );
        }
    }

    #[test]
    fn status_request_round_trip_in_lib() {
        let (server, mut rx) =
            OperatorControlServer::new("aivtuber-lib-test", [0x5A_u8; 32]).expect("server");
        let _ingress = server.ingress();
        let rate = Arc::new(Mutex::new(OperatorRateLimiter::new(16, 8)));
        let rate_clone = rate.clone();

        // Drive the endpoint on a separate thread with its own runtime.
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                tokio::spawn(async move {
                    let _ = server.serve(rate_clone).await;
                });
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
                // Client side. The name-type traits are cfg-gated so each
                // platform only imports what it uses.
                use interprocess::local_socket::traits::tokio::Stream as _;
                #[cfg(unix)]
                use interprocess::local_socket::{GenericFilePath, ToFsName};
                #[cfg(windows)]
                use interprocess::local_socket::{GenericNamespaced, ToNsName};
                #[cfg(windows)]
                let name = "aivtuber-lib-test"
                    .to_ns_name::<GenericNamespaced>()
                    .unwrap();
                #[cfg(unix)]
                let name = std::path::PathBuf::from("aivtuber-lib-test")
                    .to_fs_name::<GenericFilePath>()
                    .unwrap();
                let mut conn = interprocess::local_socket::tokio::Stream::connect(name)
                    .await
                    .expect("connect");
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let req = format!(
                    "{{\"action\":\"status\",\"secret\":\"{}\"}}\n",
                    "Z".repeat(32)
                );
                conn.write_all(req.as_bytes()).await.unwrap();
                conn.flush().await.unwrap();
                let mut buf = vec![0_u8; 512];
                let n = conn.read(&mut buf).await.unwrap();
                let text = String::from_utf8_lossy(&buf[..n]);
                assert!(text.contains("\"ok\":true"), "got: {text}");
            });
        });
        // Drain dispatched requests on the "runtime thread" (this thread).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if let Ok(dispatched) = rx.try_recv() {
                // status is a status-only request — but we don't have an app here.
                // Respond directly.
                let _ = dispatched.respond.send(OperatorResponse {
                    request_id: "test".into(),
                    ok: true,
                    detail: "test".into(),
                    status: None,
                    memory_export: None,
                    persona: None,
                    panel_url: None,
                });
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
