use crate::{
    AuthenticatedControl, BackendIdentity, Capability, ReflexDecision, ReflexRequest,
    ThinkingRequest,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, error::Error, fmt, future::Future, pin::Pin, time::Duration};

pub type EngineFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, EngineError>> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineErrorKind {
    Timeout,
    Unavailable,
    RateLimited,
    Overloaded,
    /// The provider account has no credit left (HTTP 402). Degrades to the
    /// deterministic fallback like every other kind; retrying cannot help
    /// until the operator tops up, so it is kept apart from `RateLimited`.
    QuotaExhausted,
    Authentication,
    Unauthorized,
    InvalidRequest,
    Backend,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineError {
    pub kind: EngineErrorKind,
    pub message: String,
}

impl EngineError {
    pub fn new(kind: EngineErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl Error for EngineError {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedReply {
    pub text: String,
    /// Provider-reported token/cost accounting, when the provider sent it.
    /// Audit data only: it never influences routing here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ThinkingUsage>,
}

/// Bounded, provider-neutral accounting for one Thinking call. Plain integers
/// so no provider DTO crosses the adapter boundary; cost is micro-USD.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// Provider-reported cost in millionths of a USD; `None` when absent or
    /// not a sane non-negative amount.
    pub cost_micro_usd: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechRequest {
    pub text: String,
    pub style: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechArtifact {
    pub audio_ref: String,
    pub duration_ms: u64,
    pub viseme_ref: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechProgress {
    pub sequence: u64,
    pub audio_ref: String,
    pub duration_ms: u64,
    pub viseme_ref: Option<String>,
    pub final_chunk: bool,
}

pub trait SpeechProgressSink: Send {
    fn push(&mut self, progress: SpeechProgress) -> Result<(), EngineError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TtsBackendIdentity {
    pub backend: BackendIdentity,
    pub voice_model: Option<String>,
    pub viseme_mapping: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AvatarAction {
    pub action: String,
    pub parameters: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamAction {
    pub action: String,
    pub arguments: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolAction {
    pub tool: String,
    pub operation: String,
    pub arguments: BTreeMap<String, serde_json::Value>,
}

pub const MAX_TOOL_OBSERVATION_BYTES: usize = 32 * 1024;
pub const MAX_TOOL_DESCRIPTOR_BYTES: usize = 16 * 1024;
pub const MAX_TOOL_DISCOVERY_ITEMS: usize = 64;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolDescriptor {
    name: String,
    description: Option<String>,
    input_schema: serde_json::Value,
    schema_fingerprint: String,
}

impl ToolDescriptor {
    pub fn new(
        name: impl Into<String>,
        description: Option<String>,
        input_schema: serde_json::Value,
        schema_fingerprint: impl Into<String>,
    ) -> Result<Self, EngineError> {
        let name = name.into();
        let schema_fingerprint = schema_fingerprint.into();
        if name.is_empty() || schema_fingerprint.is_empty() {
            return Err(EngineError::new(
                EngineErrorKind::InvalidRequest,
                "tool descriptor identity must be non-empty",
            ));
        }
        let bytes = serde_json::to_vec(&(&name, &description, &input_schema, &schema_fingerprint))
            .map_err(|error| {
                EngineError::new(
                    EngineErrorKind::InvalidRequest,
                    format!("tool descriptor is not serializable: {error}"),
                )
            })?;
        if bytes.len() > MAX_TOOL_DESCRIPTOR_BYTES {
            return Err(EngineError::new(
                EngineErrorKind::InvalidRequest,
                "tool descriptor exceeds the bounded descriptor limit",
            ));
        }
        Ok(Self {
            name,
            description,
            input_schema,
            schema_fingerprint,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn input_schema(&self) -> &serde_json::Value {
        &self.input_schema
    }

    pub fn schema_fingerprint(&self) -> &str {
        &self.schema_fingerprint
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultClass {
    Success,
    ToolError,
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolExecutionResult {
    server: String,
    tool: String,
    operation: String,
    class: ToolResultClass,
    content: Option<serde_json::Value>,
    schema_fingerprint: Option<String>,
    latency_ms: u64,
}

impl ToolExecutionResult {
    pub fn new(
        server: impl Into<String>,
        tool: impl Into<String>,
        operation: impl Into<String>,
        class: ToolResultClass,
        content: Option<serde_json::Value>,
        schema_fingerprint: Option<String>,
        latency_ms: u64,
    ) -> Result<Self, EngineError> {
        let server = server.into();
        let tool = tool.into();
        let operation = operation.into();
        if server.is_empty() || tool.is_empty() || operation.is_empty() {
            return Err(EngineError::new(
                EngineErrorKind::InvalidRequest,
                "tool observation identity must be non-empty",
            ));
        }
        let bytes = serde_json::to_vec(&(
            &server,
            &tool,
            &operation,
            class,
            &content,
            &schema_fingerprint,
            latency_ms,
        ))
        .map_err(|error| {
            EngineError::new(
                EngineErrorKind::InvalidRequest,
                format!("tool observation is not serializable: {error}"),
            )
        })?;
        if bytes.len() > MAX_TOOL_OBSERVATION_BYTES {
            return Err(EngineError::new(
                EngineErrorKind::InvalidRequest,
                "tool observation exceeds the bounded result limit",
            ));
        }
        Ok(Self {
            server,
            tool,
            operation,
            class,
            content,
            schema_fingerprint,
            latency_ms,
        })
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn tool(&self) -> &str {
        &self.tool
    }

    pub fn operation(&self) -> &str {
        &self.operation
    }

    pub fn class(&self) -> ToolResultClass {
        self.class
    }

    pub fn content(&self) -> Option<&serde_json::Value> {
        self.content.as_ref()
    }

    pub fn schema_fingerprint(&self) -> Option<&str> {
        self.schema_fingerprint.as_deref()
    }

    pub fn latency_ms(&self) -> u64 {
        self.latency_ms
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolVerificationOutcome {
    Verified,
    Failed,
    NotProven,
    Cancelled,
    Stale,
}

impl ToolVerificationOutcome {
    pub fn is_verified(self) -> bool {
        matches!(self, Self::Verified)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolCommitFence {
    pub expected_generation: u64,
    pub observed_generation: u64,
    pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolVerificationRule {
    JsonEquals {
        pointer: String,
        expected: serde_json::Value,
    },
}

pub fn verify_tool_result(
    result: &ToolExecutionResult,
    expected_tool: &str,
    expected_operation: &str,
    fence: ToolCommitFence,
    rule: &ToolVerificationRule,
) -> ToolVerificationOutcome {
    if fence.cancelled {
        return ToolVerificationOutcome::Cancelled;
    }
    if fence.expected_generation != fence.observed_generation {
        return ToolVerificationOutcome::Stale;
    }
    if result.tool() != expected_tool || result.operation() != expected_operation {
        return ToolVerificationOutcome::Failed;
    }
    if result.class() != ToolResultClass::Success {
        return ToolVerificationOutcome::Failed;
    }
    let Some(content) = result.content() else {
        return ToolVerificationOutcome::NotProven;
    };
    match rule {
        ToolVerificationRule::JsonEquals { pointer, expected } => {
            if content.pointer(pointer) == Some(expected) {
                ToolVerificationOutcome::Verified
            } else {
                ToolVerificationOutcome::NotProven
            }
        }
    }
}

/// Privileged action that has passed authenticated ingress and deterministic
/// capability authorization.
///
/// Fields are intentionally private. Callers must use the authorization
/// helpers in this module rather than deserializing or constructing this type.
#[derive(Debug, Clone, PartialEq)]
pub struct Authorized<T> {
    action: T,
    principal: String,
    capability: Capability,
}

impl<T> Authorized<T> {
    pub fn action(&self) -> &T {
        &self.action
    }

    pub fn principal(&self) -> &str {
        &self.principal
    }

    pub fn capability(&self) -> Capability {
        self.capability
    }
}

pub type AuthorizedAvatarAction = Authorized<AvatarAction>;
pub type AuthorizedStreamAction = Authorized<StreamAction>;
pub type AuthorizedToolAction = Authorized<ToolAction>;

pub fn authorize_avatar_action(
    authority: &AuthenticatedControl,
    action: AvatarAction,
) -> Result<AuthorizedAvatarAction, EngineError> {
    authorize(authority, Capability::AvatarControl, action)
}

pub fn authorize_stream_action(
    authority: &AuthenticatedControl,
    action: StreamAction,
) -> Result<AuthorizedStreamAction, EngineError> {
    authorize(authority, Capability::ObsControl, action)
}

pub fn authorize_tool_action(
    authority: &AuthenticatedControl,
    action: ToolAction,
) -> Result<AuthorizedToolAction, EngineError> {
    authorize(authority, Capability::ToolGrant, action)
}

fn authorize<T>(
    authority: &AuthenticatedControl,
    required: Capability,
    action: T,
) -> Result<Authorized<T>, EngineError> {
    if !authority.has_capability(required) {
        return Err(EngineError::new(
            EngineErrorKind::Unauthorized,
            format!("missing authenticated capability: {required:?}"),
        ));
    }

    Ok(Authorized {
        action,
        principal: authority.principal().to_owned(),
        capability: required,
    })
}

pub trait DecisionEngine: Send + Sync {
    fn decide<'a>(&'a self, request: &'a ReflexRequest) -> EngineFuture<'a, ReflexDecision>;
}

/// What a [`ReplyDeltaSink`] wants the stream to do after a delta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaFlow {
    Continue,
    /// Stop reading now (cancellation, a bound reached, or a downstream
    /// failure). The engine returns an error; the sink already knows why.
    Stop,
}

/// Provider-neutral receiver of incremental reply text (issue #83 S2).
///
/// Provider wire events (SSE frames, JSON deltas) are parsed inside the
/// adapter; only plain text deltas cross this boundary. Generated text is data
/// the sink must gate before use, never authority.
pub trait ReplyDeltaSink {
    fn push(&mut self, delta: &str) -> DeltaFlow;

    /// Polled by the engine while it waits for the next chunk, so that a
    /// cancellation does not have to wait for the provider to speak again.
    fn is_cancelled(&self) -> bool {
        false
    }
}

pub trait ThinkingEngine: Send + Sync {
    fn generate<'a>(&'a self, request: &'a ThinkingRequest) -> EngineFuture<'a, GeneratedReply>;

    /// True when [`Self::generate_streaming`] is available and enabled.
    fn streams(&self) -> bool {
        false
    }

    /// Optional incremental generation. Blocks the calling (worker) thread
    /// until the stream ends, fails, hits a bound or the sink stops it, and
    /// returns the full accumulated reply on success. `timeout` bounds the
    /// whole stream. `None` means the engine does not stream; callers use
    /// [`Self::generate`] instead.
    fn generate_streaming(
        &self,
        _request: &ThinkingRequest,
        _timeout: Duration,
        _sink: &mut dyn ReplyDeltaSink,
    ) -> Option<Result<GeneratedReply, EngineError>> {
        None
    }

    fn generate_with_timeout<'a>(
        &'a self,
        request: &'a ThinkingRequest,
        _timeout: Duration,
    ) -> EngineFuture<'a, GeneratedReply> {
        self.generate(request)
    }

    fn identity(&self) -> BackendIdentity;
}

pub trait TtsEngine: Send + Sync {
    fn synthesize<'a>(&'a self, request: &'a SpeechRequest) -> EngineFuture<'a, SpeechArtifact>;

    fn synthesize_with_timeout<'a>(
        &'a self,
        request: &'a SpeechRequest,
        _timeout: Duration,
    ) -> EngineFuture<'a, SpeechArtifact> {
        self.synthesize(request)
    }

    /// Optional streaming synthesis. Backends that support incremental output
    /// push stable-reference progress records and still return one final artifact.
    /// Returning None explicitly selects the buffered synthesize path.
    fn synthesize_streaming<'a>(
        &'a self,
        _request: &'a SpeechRequest,
        _sink: &'a mut dyn SpeechProgressSink,
    ) -> Option<EngineFuture<'a, SpeechArtifact>> {
        None
    }

    fn synthesize_streaming_with_timeout<'a>(
        &'a self,
        request: &'a SpeechRequest,
        sink: &'a mut dyn SpeechProgressSink,
        _timeout: Duration,
    ) -> Option<EngineFuture<'a, SpeechArtifact>> {
        self.synthesize_streaming(request, sink)
    }

    fn identity(&self) -> TtsBackendIdentity;
}

pub trait AvatarAdapter: Send + Sync {
    fn execute<'a>(&'a self, action: &'a AuthorizedAvatarAction) -> EngineFuture<'a, ()>;
}

pub trait StreamAdapter: Send + Sync {
    fn execute<'a>(&'a self, action: &'a AuthorizedStreamAction) -> EngineFuture<'a, ()>;
}

pub trait ToolAdapter: Send + Sync {
    fn discover<'a>(&'a self) -> EngineFuture<'a, Vec<ToolDescriptor>>;
    fn execute<'a>(
        &'a self,
        action: &'a AuthorizedToolAction,
    ) -> EngineFuture<'a, ToolExecutionResult>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AuthorizationMethod, ControlSecret, LocalControlIngress, OperatorCommandInput};
    use std::collections::BTreeSet;

    fn authenticated(capability: Capability) -> AuthenticatedControl {
        let action = match capability {
            Capability::PerformerMute => "performer.mute",
            Capability::PerformerStop => "performer.stop",
            Capability::ObsControl => "obs.control",
            Capability::AvatarControl => "avatar.control",
            Capability::MemoryAdmin => "memory.admin",
            Capability::ToolGrant => "tool.grant",
            Capability::PerceptionControl => "perception.control",
            Capability::ModelSelect => "model.select",
            Capability::VoiceConfigure => "voice.configure",
            Capability::IngressControl => "ingress.control",
            Capability::AvatarConfigure => "avatar.configure",
            Capability::SpeechInputControl => "speech_input.control",
            Capability::PersonaConfigure => "persona.configure",
            Capability::InitiativeControl => "initiative.control",
            Capability::SessionLogControl => "session_log.control",
            Capability::ViewerNamesControl => "viewer_names.control",
        };
        let secret = [7_u8; 32];
        let ingress = LocalControlIngress::new(
            "local-hotkey",
            "operator:local",
            AuthorizationMethod::OperatorHotkey,
            BTreeSet::from([capability]),
            ControlSecret::new(secret),
        )
        .expect("trusted ingress");
        ingress
            .authenticate(
                OperatorCommandInput {
                    event_id: "evt-control".to_owned(),
                    correlation_id: "corr-control".to_owned(),
                    sequence: 1,
                    observed_at: "2026-09-24T00:00:00Z".to_owned(),
                    action: action.to_owned(),
                    payload: BTreeMap::new(),
                },
                &secret,
            )
            .expect("authenticated")
            .authority()
            .clone()
    }

    #[test]
    fn stream_action_requires_authenticated_obs_capability() {
        let action = StreamAction {
            action: "scene.set".to_owned(),
            arguments: BTreeMap::new(),
        };
        let authority = authenticated(Capability::PerformerStop);

        let error = authorize_stream_action(&authority, action).expect_err("must reject");
        assert_eq!(error.kind, EngineErrorKind::Unauthorized);
    }

    #[test]
    fn authorized_stream_action_records_principal_and_capability() {
        let action = StreamAction {
            action: "scene.set".to_owned(),
            arguments: BTreeMap::new(),
        };
        let authority = authenticated(Capability::ObsControl);

        let authorized = authorize_stream_action(&authority, action).expect("authorized");
        assert_eq!(authorized.principal(), "operator:local");
        assert_eq!(authorized.capability(), Capability::ObsControl);
    }

    #[test]
    fn tool_action_requires_authenticated_tool_grant() {
        let action = ToolAction {
            tool: "example".to_owned(),
            operation: "run".to_owned(),
            arguments: BTreeMap::new(),
        };
        let authority = authenticated(Capability::AvatarControl);
        assert!(authorize_tool_action(&authority, action).is_err());
    }

    #[test]
    fn tool_descriptor_bounds_identity_and_description_with_schema() {
        let error = ToolDescriptor::new(
            "x".repeat(MAX_TOOL_DESCRIPTOR_BYTES),
            Some("description".to_owned()),
            serde_json::json!({"type": "object"}),
            "fingerprint",
        )
        .expect_err("descriptor identity must be bounded");

        assert_eq!(error.kind, EngineErrorKind::InvalidRequest);
    }

    #[test]
    fn tool_execution_result_bounds_identity_with_content() {
        let error = ToolExecutionResult::new(
            "server",
            "x".repeat(MAX_TOOL_OBSERVATION_BYTES),
            "read",
            ToolResultClass::Success,
            Some(serde_json::json!({"value": 42})),
            None,
            1,
        )
        .expect_err("observation identity must be bounded");

        assert_eq!(error.kind, EngineErrorKind::InvalidRequest);
    }
}
