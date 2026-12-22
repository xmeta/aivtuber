#![forbid(unsafe_code)]

//! Generative fallback orchestration.
//!
//! Generation is intentionally staged outside the scheduler. No scheduler
//! mutation occurs until the caller receives a fully validated Performance
//! Asset, so cancellation or partial backend output cannot corrupt playback.

use aivtuber_asset_store::{
    AssetClass, AssetCompatibility, AssetStore, DEFAULT_COMPILER_VERSION, ExpressionTrack,
    GazeTarget, PERFORMANCE_ASSET_SCHEMA_VERSION, PerformanceAsset, Provenance, SpeechTrack,
    TimelineEvent,
};
use aivtuber_domain::{
    BackendIdentity, EngineError, EngineErrorKind, EventEnvelope, FallbackReason, SpeechArtifact,
    SpeechProgress, SpeechProgressSink, SpeechRequest, ThinkingEngine, ThinkingRequest,
    ThinkingUsage, TtsBackendIdentity, TtsEngine,
};
use aivtuber_scheduler::{Priority, priority_for_event};
use futures::executor::block_on;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::error::Error;
use std::fmt;
mod affect;
mod affect_judge;
mod phrase;
mod phrase_pipeline;
mod phrase_stream;
mod speech_lexicon;
mod speech_text;
pub use affect::{
    AFFECT_INTENSITY_CAP, AFFECT_MAX_INPUT_CHARS, AffectClass, AffectConfig, AffectReading,
    AffectState, AffectStrength, classify_affect,
};
pub use affect_judge::{
    AffectDecision, AffectFallbackReason, AffectJudge, AffectJudgeFailure, AffectJudgeRunner,
    AffectJudgeStats, AffectJudgeStatus, AffectJudgeTicket, AffectSource, DEFAULT_JUDGE_HARD_CAP,
    MAX_AFFECT_DECISIONS, MAX_JUDGE_IN_FLIGHT,
};
pub use phrase::{
    Delivery, MAX_PHRASES_CEILING, PHRASE_SEGMENTATION_VERSION, PhraseConfig, PhraseDelivery,
    PhraseEnd, PhraseFailure, PhraseOptions, PhraseState, PhraseStep, PhraseSummary,
    PhraseTransitionError, PhraseUnit, SegmentationConfig, SlotWait, StreamPolicy, WholeReplyAudit,
    segment_reply,
};
pub use phrase_pipeline::wait_for_started;
pub use phrase_stream::IncrementalSegmenter;
pub use speech_lexicon::{
    LexiconEntry, LexiconLayer, MAX_LEXICON_BYTES, MAX_LEXICON_ENTRIES, MAX_LEXICON_INPUT_CHARS,
    MAX_LEXICON_LAYERS, MAX_READING_CHARS, MAX_SURFACE_CHARS, ProjectionIdentity,
    SPEECH_RULES_VERSION, SpeechLexicon, SpeechLexiconError, SpeechTextProjection,
};
pub use speech_text::{SpeechProjection, SpeechProjectionReport, project_speech_text};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GenerationRoutingReason {
    ExplicitLlmRoute,
    NoCachedMatch,
    LowSemanticConfidence,
    NovelResponseRequested,
    CachedRouteFailed,
}

impl GenerationRoutingReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ExplicitLlmRoute => "explicit_llm_route",
            Self::NoCachedMatch => "no_cached_match",
            Self::LowSemanticConfidence => "low_semantic_confidence",
            Self::NovelResponseRequested => "novel_response_requested",
            Self::CachedRouteFailed => "cached_route_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LlmCallRecord {
    pub event_id: String,
    pub routing_reason: GenerationRoutingReason,
    pub backend: BackendIdentity,
    /// Provider-reported accounting for this call, once it returned a reply.
    /// Audit data only (#367): nothing in routing or replay reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ThinkingUsage>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CancellationStage {
    BeforeThinking,
    AfterThinking,
    AfterTts,
    BeforePublish,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FallbackDirective {
    CachedReaction {
        variant_group: String,
        asset_id: String,
    },
    NonVerbalReaction {
        reaction_family: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationTrace {
    pub llm_calls: Vec<LlmCallRecord>,
    pub tts_attempted: bool,
    pub tts_streaming: bool,
    pub tts_progress_chunks: usize,
    pub tts_backend: Option<TtsBackendIdentity>,
    pub thinking_timeout_ms: Option<u64>,
    pub tts_timeout_ms: Option<u64>,
    pub fallback_reason: FallbackReason,
    pub cancelled_stage: Option<CancellationStage>,
    /// Typed generative-budget denial reason (issue #69), present only when
    /// admission was denied before provider work began.
    #[serde(default)]
    pub budget_denial_reason: Option<String>,
    /// Display-to-speech projection of this reply (all phrases summed), for
    /// the replay identity and the `projection_passthrough_latin` metric.
    #[serde(default)]
    pub speech_projection: Option<SpeechProjectionTrace>,
    /// Per-phrase affect decisions of the opt-in System One judge (#426):
    /// the class and where it came from (`judge` or `rules_fallback` with a
    /// reason), never text. Empty, and absent on the wire, unless the judge is
    /// enabled; bounded by [`MAX_AFFECT_DECISIONS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affect_decisions: Vec<AffectDecision>,
}

/// Counts and identity of the speech projections made for one reply. Never
/// contains text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechProjectionTrace {
    /// [`ProjectionIdentity::key`] of the lexicon the projections used.
    pub projection: String,
    pub lexicon_hits: u64,
    /// Latin words left unprojected (ADR-0004 D-5): what the lexicon lacks.
    pub passthrough_latin: u64,
}

impl GenerationTrace {
    /// Attach the provider's accounting to the most recent Thinking call.
    pub(crate) fn record_thinking_usage(&mut self, usage: Option<ThinkingUsage>) {
        if let Some(call) = self.llm_calls.last_mut() {
            call.usage = usage;
        }
    }

    pub(crate) fn record_affect_decision(&mut self, decision: AffectDecision) {
        if self.affect_decisions.len() < MAX_AFFECT_DECISIONS {
            self.affect_decisions.push(decision);
        }
    }

    pub(crate) fn record_speech_projection(&mut self, projection: &SpeechTextProjection) {
        let entry = self
            .speech_projection
            .get_or_insert_with(|| SpeechProjectionTrace {
                projection: projection.identity.key(),
                lexicon_hits: 0,
                passthrough_latin: 0,
            });
        entry.lexicon_hits = entry
            .lexicon_hits
            .saturating_add(projection.report.lexicon_hits as u64);
        entry.passthrough_latin = entry
            .passthrough_latin
            .saturating_add(projection.report.passthrough_latin as u64);
    }
}

impl Default for GenerationTrace {
    fn default() -> Self {
        Self {
            llm_calls: Vec::new(),
            tts_attempted: false,
            tts_streaming: false,
            tts_progress_chunks: 0,
            tts_backend: None,
            thinking_timeout_ms: None,
            tts_timeout_ms: None,
            fallback_reason: FallbackReason::None,
            cancelled_stage: None,
            budget_denial_reason: None,
            speech_projection: None,
            affect_decisions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GenerationDisposition {
    Generated {
        asset: Box<PerformanceAsset>,
    },
    /// A phrased reply (issue #83): its complete phrases were handed over one
    /// by one while generation ran, so there is no single asset here, only the
    /// typed end of the reply.
    Phrased {
        summary: PhraseSummary,
    },
    Fallback {
        directive: FallbackDirective,
    },
    Cancelled {
        stage: CancellationStage,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationResult {
    pub trace: GenerationTrace,
    pub disposition: GenerationDisposition,
}

/// Why a re-synthesis produced no asset. The old asset stays as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResynthesisError {
    /// Not a generated asset, or it carries no display text.
    NotResynthesizable,
    /// The output gate would no longer publish the text (or its projection).
    GateRejected,
    NothingSpeakable,
    Synthesis(String),
    Invalid(String),
}

impl fmt::Display for ResynthesisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotResynthesizable => f.write_str("asset cannot be re-synthesized"),
            Self::GateRejected => f.write_str("output gate rejected the text"),
            Self::NothingSpeakable => f.write_str("nothing speakable after projection"),
            Self::Synthesis(message) => write!(f, "synthesis failed: {message}"),
            Self::Invalid(message) => write!(f, "re-synthesized asset is invalid: {message}"),
        }
    }
}

impl Error for ResynthesisError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GeneratedTextGateDecision {
    Publish(String),
    Reject,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationRequest {
    pub source_event: EventEnvelope,
    pub thinking: ThinkingRequest,
    pub routing_reason: GenerationRoutingReason,
    pub intent: String,
    pub style: Option<String>,
    pub fallback_variant_group: Option<String>,
    pub seed: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PerformanceCompilerConfig {
    pub compiler_version: String,
    pub avatar_profile: Option<String>,
    pub motion_library: Option<String>,
    pub expression_preset: Option<String>,
    pub expression_intensity: f64,
}

impl Default for PerformanceCompilerConfig {
    fn default() -> Self {
        Self {
            compiler_version: DEFAULT_COMPILER_VERSION.to_owned(),
            avatar_profile: None,
            motion_library: None,
            expression_preset: Some("speaking.neutral".to_owned()),
            expression_intensity: 0.4,
        }
    }
}

#[derive(Debug)]
pub struct GenerationError {
    message: String,
}

impl GenerationError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for GenerationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for GenerationError {}

#[derive(Debug, Clone, Default)]
pub struct GenerationCancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl GenerationCancellationToken {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone)]
struct ActiveGeneration {
    event_id: String,
    priority: Priority,
    token: GenerationCancellationToken,
}

#[derive(Debug, Default)]
pub struct GenerationCancellationRegistry {
    active: Mutex<Option<ActiveGeneration>>,
}

impl GenerationCancellationRegistry {
    pub fn begin(&self, event: &EventEnvelope) -> GenerationCancellationToken {
        let token = GenerationCancellationToken::default();
        self.activate(event, token.clone());
        token
    }

    pub fn activate(&self, event: &EventEnvelope, token: GenerationCancellationToken) {
        let active = ActiveGeneration {
            event_id: event.event_id.clone(),
            priority: priority_for_event(event.kind),
            token,
        };
        let mut guard = self.active.lock().expect("generation registry lock");
        if let Some(previous) = guard.replace(active) {
            previous.token.cancel();
        }
    }

    pub fn cancel_for_event(&self, event: &EventEnvelope) -> bool {
        let guard = self.active.lock().expect("generation registry lock");
        let Some(active) = guard.as_ref() else {
            return false;
        };
        if priority_for_event(event.kind).rank() < active.priority.rank() {
            active.token.cancel();
            true
        } else {
            false
        }
    }

    pub fn cancel_active(&self) -> bool {
        let guard = self.active.lock().expect("generation registry lock");
        let Some(active) = guard.as_ref() else {
            return false;
        };
        active.token.cancel();
        true
    }

    /// Whether the active generation was cancelled (its worker may not have
    /// returned yet). `false` when none is active.
    pub fn active_is_cancelled(&self) -> bool {
        self.active
            .lock()
            .expect("generation registry lock")
            .as_ref()
            .is_some_and(|active| active.token.is_cancelled())
    }

    pub fn finish(&self, event_id: &str) {
        let mut guard = self.active.lock().expect("generation registry lock");
        if guard
            .as_ref()
            .is_some_and(|active| active.event_id == event_id)
        {
            *guard = None;
        }
    }

    pub fn active_event_id(&self) -> Option<String> {
        self.active
            .lock()
            .expect("generation registry lock")
            .as_ref()
            .map(|active| active.event_id.clone())
    }
}
#[derive(Debug, Clone)]
pub struct PerformanceCompiler {
    config: PerformanceCompilerConfig,
    affect: Option<AffectConfig>,
    affect_judge: Option<AffectJudgeRunner>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingSpeechUpdate {
    pub audio_ref: String,
    pub duration_ms: u64,
    pub viseme_ref: Option<String>,
    pub final_chunk: bool,
}

/// Incremental compiler state for providers that can stream text and/or TTS
/// into a stable media reference. Partial state is never a Performance Asset.
#[derive(Debug, Clone)]
pub struct StreamingCompilationSession {
    request: GenerationRequest,
    thinking: BackendIdentity,
    tts: TtsBackendIdentity,
    reply_text: String,
    speech: Option<SpeechArtifact>,
    speech_final: bool,
    cancelled: bool,
}

impl StreamingCompilationSession {
    pub fn new(
        request: GenerationRequest,
        thinking: BackendIdentity,
        tts: TtsBackendIdentity,
    ) -> Self {
        Self {
            request,
            thinking,
            tts,
            reply_text: String::new(),
            speech: None,
            speech_final: false,
            cancelled: false,
        }
    }

    pub fn push_text_chunk(&mut self, chunk: &str) -> Result<(), GenerationError> {
        self.ensure_active()?;
        self.reply_text.push_str(chunk);
        Ok(())
    }

    pub fn push_speech_update(
        &mut self,
        update: StreamingSpeechUpdate,
    ) -> Result<(), GenerationError> {
        self.ensure_active()?;
        if update.audio_ref.trim().is_empty() || update.duration_ms == 0 {
            return Err(GenerationError::new(
                "streaming speech update requires audio_ref and positive duration_ms",
            ));
        }

        if let Some(existing) = &self.speech {
            if existing.audio_ref != update.audio_ref {
                return Err(GenerationError::new(
                    "streaming speech updates must use one stable audio_ref",
                ));
            }
            if update.duration_ms < existing.duration_ms {
                return Err(GenerationError::new(
                    "streaming speech duration must be monotonic",
                ));
            }
        }

        self.speech = Some(SpeechArtifact {
            audio_ref: update.audio_ref,
            duration_ms: update.duration_ms,
            viseme_ref: update.viseme_ref,
        });
        self.speech_final |= update.final_chunk;
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    pub fn finalize(
        self,
        compiler: &PerformanceCompiler,
    ) -> Result<PerformanceAsset, GenerationError> {
        if self.cancelled {
            return Err(GenerationError::new(
                "streaming compilation was cancelled before publish",
            ));
        }
        if !self.speech_final {
            return Err(GenerationError::new(
                "streaming speech is incomplete; final chunk was not received",
            ));
        }
        let speech = self
            .speech
            .as_ref()
            .ok_or_else(|| GenerationError::new("streaming speech produced no artifact"))?;
        compiler.compile(
            &self.request,
            &self.reply_text,
            speech,
            &self.thinking,
            &self.tts,
        )
    }

    fn ensure_active(&self) -> Result<(), GenerationError> {
        if self.cancelled {
            Err(GenerationError::new(
                "streaming compilation is already cancelled",
            ))
        } else if self.speech_final {
            Err(GenerationError::new(
                "streaming compilation already received its final speech chunk",
            ))
        } else {
            Ok(())
        }
    }
}

impl PerformanceCompiler {
    pub fn new(config: PerformanceCompilerConfig) -> Result<Self, GenerationError> {
        if config.compiler_version.trim().is_empty() {
            return Err(GenerationError::new("compiler_version must not be empty"));
        }
        if !config.expression_intensity.is_finite()
            || !(0.0..=1.0).contains(&config.expression_intensity)
        {
            return Err(GenerationError::new(
                "expression_intensity must be a finite value in 0..=1",
            ));
        }
        Ok(Self {
            config,
            affect: None,
            affect_judge: None,
        })
    }

    /// Let the text-to-affect classifier (#84 S1) choose the expression of
    /// generated replies from the expressions the pack ships. Advisory: the
    /// compiler still owns the preset, the intensity cap and the fallback to
    /// the configured baseline. Off by default.
    #[must_use]
    pub fn with_affect(mut self, affect: AffectConfig) -> Self {
        self.affect = Some(affect);
        self
    }

    /// Opt in to the System One affect judge (#426): each phrase's judge call
    /// runs in parallel with its synthesis and its answer is used only if it
    /// is in when the audio is ready; otherwise the S1 rules label stands.
    /// Only meaningful together with [`Self::with_affect`].
    #[must_use]
    pub fn with_affect_judge(mut self, judge: AffectJudgeRunner) -> Self {
        self.affect_judge = Some(judge);
        self
    }

    pub(crate) fn affect_judge(&self) -> Option<&AffectJudgeRunner> {
        self.affect.as_ref().and(self.affect_judge.as_ref())
    }

    pub fn compile(
        &self,
        request: &GenerationRequest,
        reply_text: &str,
        speech: &SpeechArtifact,
        thinking: &BackendIdentity,
        tts: &TtsBackendIdentity,
    ) -> Result<PerformanceAsset, GenerationError> {
        self.compile_inner(
            request,
            reply_text,
            speech,
            thinking,
            tts,
            None,
            &mut AffectState::default(),
        )
    }

    /// Compile one phrase of a phrased reply (issue #83). The asset id mixes in
    /// the phrase position so two phrases with the same text stay distinct
    /// assets. Only phrase 0 carries the expression start: later phrases keep
    /// the face the first one set instead of restarting it at every boundary;
    /// with affect enabled, a later phrase starts a new expression only when
    /// its affect class changes (`affect` is the per-reply carry, #84 S1).
    #[allow(clippy::too_many_arguments)]
    pub fn compile_phrase(
        &self,
        request: &GenerationRequest,
        phrase_seq: u32,
        phrase_text: &str,
        speech: &SpeechArtifact,
        thinking: &BackendIdentity,
        tts: &TtsBackendIdentity,
        affect: &mut AffectState,
    ) -> Result<PerformanceAsset, GenerationError> {
        self.compile_inner(
            request,
            phrase_text,
            speech,
            thinking,
            tts,
            Some(phrase_seq),
            affect,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_inner(
        &self,
        request: &GenerationRequest,
        reply_text: &str,
        speech: &SpeechArtifact,
        thinking: &BackendIdentity,
        tts: &TtsBackendIdentity,
        phrase_seq: Option<u32>,
        affect: &mut AffectState,
    ) -> Result<PerformanceAsset, GenerationError> {
        if request.intent.trim().is_empty() {
            return Err(GenerationError::new("generation intent must not be empty"));
        }
        if reply_text.trim().is_empty() {
            return Err(GenerationError::new("generated reply must not be empty"));
        }
        if speech.audio_ref.trim().is_empty() || speech.duration_ms == 0 {
            return Err(GenerationError::new(
                "speech artifact requires audio_ref and positive duration_ms",
            ));
        }

        let asset_id =
            generated_asset_id(&request.source_event, reply_text, thinking, tts, phrase_seq);
        let baseline = self
            .config
            .expression_preset
            .as_ref()
            .map(|preset| ExpressionTrack {
                preset: preset.clone(),
                intensity: self.config.expression_intensity,
            });
        let expression = match (&self.affect, baseline) {
            (Some(config), Some(baseline)) => {
                affect.plan(config, phrase_seq.unwrap_or(0), reply_text, &baseline)
            }
            (_, baseline) => baseline.filter(|_| phrase_seq.is_none_or(|seq| seq == 0)),
        };

        let mut timeline = Vec::new();
        if let Some(expression) = &expression {
            timeline.push(TimelineEvent {
                at_ms: 0,
                event: "expression.start".to_owned(),
                payload: Some(json!({ "preset": expression.preset })),
            });
        }
        timeline.push(TimelineEvent {
            at_ms: 0,
            event: "speech.start".to_owned(),
            payload: None,
        });
        timeline.push(TimelineEvent {
            at_ms: speech.duration_ms,
            event: "speech.end".to_owned(),
            payload: None,
        });
        let asset = PerformanceAsset {
            schema_version: PERFORMANCE_ASSET_SCHEMA_VERSION.to_owned(),
            id: asset_id,
            intent: request.intent.clone(),
            class: AssetClass::Dynamic,
            variant_group: None,
            speech: Some(SpeechTrack {
                text: Some(reply_text.to_owned()),
                speech_text: None,
                audio_ref: Some(speech.audio_ref.clone()),
                duration_ms: Some(speech.duration_ms),
                viseme_ref: speech.viseme_ref.clone(),
            }),
            expression,
            gesture: None,
            gaze: Some(GazeTarget::Camera),
            timeline,
            interrupt_points_ms: vec![speech.duration_ms],
            variation: None,
            compatibility: AssetCompatibility {
                compiler_version: self.config.compiler_version.clone(),
                voice_model: tts.voice_model.clone(),
                avatar_profile: self.config.avatar_profile.clone(),
                viseme_mapping: tts.viseme_mapping.clone(),
                motion_library: self.config.motion_library.clone(),
                speech_projection: None,
            },
            semantic_embedding: None,
            provenance: Some(Provenance {
                generated: Some(true),
                generator: Some("aivtuber-generative".to_owned()),
                created_at: Some(request.source_event.observed_at.clone()),
                thinking_backend: Some(thinking.name.clone()),
                thinking_model_alias: thinking.model_alias.clone(),
                thinking_model_version: thinking.model_version.clone(),
                tts_backend: Some(tts.backend.name.clone()),
                tts_model_alias: tts.backend.model_alias.clone(),
                tts_model_version: tts.backend.model_version.clone(),
                routing_reason: Some(request.routing_reason.as_str().to_owned()),
            }),
        };

        asset
            .validate()
            .map_err(|error| GenerationError::new(format!("compiled asset is invalid: {error}")))?;
        Ok(asset)
    }
}

#[derive(Debug, Default)]
struct StreamingSpeechCollector {
    progress: Vec<SpeechProgress>,
}

impl SpeechProgressSink for StreamingSpeechCollector {
    fn push(&mut self, progress: SpeechProgress) -> Result<(), EngineError> {
        if progress.audio_ref.trim().is_empty() || progress.duration_ms == 0 {
            return Err(EngineError::new(
                EngineErrorKind::InvalidRequest,
                "streaming TTS progress requires audio_ref and positive duration_ms",
            ));
        }
        if let Some(previous) = self.progress.last() {
            if progress.sequence <= previous.sequence {
                return Err(EngineError::new(
                    EngineErrorKind::InvalidRequest,
                    "streaming TTS sequence must be strictly increasing",
                ));
            }
            if progress.audio_ref != previous.audio_ref {
                return Err(EngineError::new(
                    EngineErrorKind::InvalidRequest,
                    "streaming TTS must keep one stable audio_ref",
                ));
            }
            if progress.duration_ms < previous.duration_ms {
                return Err(EngineError::new(
                    EngineErrorKind::InvalidRequest,
                    "streaming TTS duration must be monotonic",
                ));
            }
            if previous.final_chunk {
                return Err(EngineError::new(
                    EngineErrorKind::InvalidRequest,
                    "streaming TTS emitted data after final_chunk",
                ));
            }
        }
        self.progress.push(progress);
        Ok(())
    }
}

impl StreamingSpeechCollector {
    fn validate_final(&self, artifact: &SpeechArtifact) -> Result<(), EngineError> {
        let final_progress = self.progress.last().ok_or_else(|| {
            EngineError::new(
                EngineErrorKind::Backend,
                "streaming TTS returned no progress chunks",
            )
        })?;
        if !final_progress.final_chunk {
            return Err(EngineError::new(
                EngineErrorKind::Backend,
                "streaming TTS completed without final_chunk",
            ));
        }
        if final_progress.audio_ref != artifact.audio_ref
            || final_progress.duration_ms != artifact.duration_ms
        {
            return Err(EngineError::new(
                EngineErrorKind::Backend,
                "streaming TTS final progress does not match final artifact",
            ));
        }
        Ok(())
    }
}

fn remaining_provider_timeout(deadline: Option<Instant>) -> Result<Option<Duration>, ()> {
    match deadline {
        None => Ok(None),
        Some(deadline) => deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .map(Some)
            .ok_or(()),
    }
}

fn duration_ms_ceil(duration: Duration) -> u64 {
    let nanos = duration.as_nanos();
    nanos
        .saturating_add(999_999)
        .checked_div(1_000_000)
        .unwrap_or(0)
        .min(u128::from(u64::MAX)) as u64
}

fn run_streaming_tts(
    tts: &dyn TtsEngine,
    request: &SpeechRequest,
    timeout: Option<Duration>,
) -> Option<(
    Result<SpeechArtifact, EngineError>,
    StreamingSpeechCollector,
)> {
    let mut progress = StreamingSpeechCollector::default();
    let streaming = match timeout {
        Some(timeout) => tts.synthesize_streaming_with_timeout(request, &mut progress, timeout)?,
        None => tts.synthesize_streaming(request, &mut progress)?,
    };
    let result = block_on(streaming);
    Some((result, progress))
}

pub struct GenerativePipeline {
    thinking: Arc<dyn ThinkingEngine>,
    tts: Arc<dyn TtsEngine>,
    compiler: PerformanceCompiler,
    /// Display-to-speech projection lexicon (ADR-0004, issue #222). The
    /// committed starter lexicon unless the composition root supplies another.
    speech_lexicon: Arc<SpeechLexicon>,
}

impl fmt::Debug for GenerativePipeline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GenerativePipeline")
            .field("thinking", &self.thinking.identity())
            .field("tts", &self.tts.identity())
            .field("compiler", &self.compiler)
            .finish()
    }
}

impl GenerativePipeline {
    pub fn new(
        thinking: Arc<dyn ThinkingEngine>,
        tts: Arc<dyn TtsEngine>,
        compiler: PerformanceCompiler,
    ) -> Self {
        Self {
            thinking,
            tts,
            compiler,
            speech_lexicon: Arc::new(SpeechLexicon::builtin()),
        }
    }

    /// Replace the projection lexicon (operator configuration; never model or
    /// chat output).
    pub fn with_speech_lexicon(mut self, lexicon: Arc<SpeechLexicon>) -> Self {
        self.speech_lexicon = lexicon;
        self
    }

    pub fn speech_lexicon(&self) -> &SpeechLexicon {
        &self.speech_lexicon
    }

    /// One complete TTS call (streaming when the engine streams, buffered
    /// otherwise). Partial progress is validated and collapsed into one
    /// artifact; nothing partial leaves this function.
    fn synthesize(
        &self,
        request: &SpeechRequest,
        timeout: Option<Duration>,
        trace: &mut GenerationTrace,
    ) -> Result<SpeechArtifact, EngineError> {
        if let Some((result, progress)) = run_streaming_tts(self.tts.as_ref(), request, timeout) {
            trace.tts_streaming = true;
            trace.tts_progress_chunks = trace
                .tts_progress_chunks
                .saturating_add(progress.progress.len());
            match result {
                Ok(speech) => progress.validate_final(&speech).map(|()| speech),
                Err(error) => Err(error),
            }
        } else {
            let synthesis = match timeout {
                Some(timeout) => self.tts.synthesize_with_timeout(request, timeout),
                None => self.tts.synthesize(request),
            };
            block_on(synthesis)
        }
    }

    /// Re-synthesize the speech of an existing generated asset under the
    /// current projection (ADR-0004 D-4, issue #222 S2). No model is called:
    /// the display text the asset already carries goes through the same
    /// ordering as a fresh reply (gate on display, projection, gate on the
    /// projected text when it changed, display again last), then TTS. The
    /// result keeps the asset's id and everything but the speech track, the
    /// timeline's speech end, the voice identity and the projection record.
    /// Blocking: call it from a worker, never the composition thread.
    pub fn resynthesize<F>(
        &self,
        asset: &PerformanceAsset,
        timeout: Option<Duration>,
        mut output_gate: F,
    ) -> Result<PerformanceAsset, ResynthesisError>
    where
        F: FnMut(&str) -> GeneratedTextGateDecision,
    {
        let generated = asset
            .provenance
            .as_ref()
            .is_some_and(|provenance| provenance.generated == Some(true));
        let display = asset
            .speech
            .as_ref()
            .and_then(|speech| speech.text.as_deref())
            .filter(|text| !text.trim().is_empty());
        let (true, Some(display)) = (generated, display) else {
            return Err(ResynthesisError::NotResynthesizable);
        };
        match output_gate(display) {
            GeneratedTextGateDecision::Publish(text) if text == display => {}
            _ => return Err(ResynthesisError::GateRejected),
        }
        let projection = self.speech_lexicon.project(display);
        let speech_text = if projection.report.changed() {
            let decision = output_gate(&projection.speech_text);
            let _ = output_gate(display);
            match decision {
                GeneratedTextGateDecision::Publish(text) => text,
                GeneratedTextGateDecision::Reject => return Err(ResynthesisError::GateRejected),
            }
        } else {
            display.to_owned()
        };
        if speech_text.trim().is_empty() {
            return Err(ResynthesisError::NothingSpeakable);
        }
        let tts_identity = self.tts.identity();
        let request = SpeechRequest {
            text: speech_text.clone(),
            style: None,
        };
        let speech = self
            .synthesize(&request, timeout, &mut GenerationTrace::default())
            .map_err(|error| ResynthesisError::Synthesis(error.to_string()))?;
        if speech.audio_ref.trim().is_empty() || speech.duration_ms == 0 {
            return Err(ResynthesisError::Synthesis(
                "speech artifact requires audio_ref and positive duration_ms".to_owned(),
            ));
        }

        let mut renewed = asset.clone();
        let old_duration = renewed
            .speech
            .as_ref()
            .and_then(|track| track.duration_ms)
            .unwrap_or(0);
        if let Some(track) = renewed.speech.as_mut() {
            track.audio_ref = Some(speech.audio_ref.clone());
            track.duration_ms = Some(speech.duration_ms);
            track.viseme_ref = speech.viseme_ref.clone();
        }
        for event in &mut renewed.timeline {
            if event.event == "speech.end" {
                event.at_ms = speech.duration_ms;
            }
        }
        if renewed.interrupt_points_ms == [old_duration] {
            renewed.interrupt_points_ms = vec![speech.duration_ms];
        }
        renewed.compatibility.voice_model = tts_identity.voice_model.clone();
        renewed.compatibility.viseme_mapping = tts_identity.viseme_mapping.clone();
        if let Some(provenance) = renewed.provenance.as_mut() {
            provenance.tts_backend = Some(tts_identity.backend.name.clone());
            provenance.tts_model_alias = tts_identity.backend.model_alias.clone();
            provenance.tts_model_version = tts_identity.backend.model_version.clone();
        }
        let renewed = renewed.with_speech_projection(speech_text, projection.identity.key());
        renewed
            .validate()
            .map_err(|error| ResynthesisError::Invalid(error.to_string()))?;
        Ok(renewed)
    }

    pub fn run(
        &self,
        request: &GenerationRequest,
        cancellation: &GenerationCancellationToken,
        fallback_assets: Option<&AssetStore>,
    ) -> Result<GenerationResult, GenerationError> {
        self.run_with_output_gate(request, cancellation, fallback_assets, |text| {
            GeneratedTextGateDecision::Publish(text.to_owned())
        })
    }

    pub fn run_with_output_gate<F>(
        &self,
        request: &GenerationRequest,
        cancellation: &GenerationCancellationToken,
        fallback_assets: Option<&AssetStore>,
        output_gate: F,
    ) -> Result<GenerationResult, GenerationError>
    where
        F: FnMut(&str) -> GeneratedTextGateDecision,
    {
        let fallback = select_fallback_directive(request, fallback_assets);
        self.run_with_output_gate_and_fallback(request, cancellation, fallback, output_gate)
    }

    /// Run generation with a fallback directive selected by the composition
    /// thread before work is submitted to a provider worker.
    ///
    /// This avoids sharing the mutable AssetStore across the execution boundary:
    /// workers receive only immutable request data, cancellation state, and the
    /// already-authorized deterministic fallback choice.
    pub fn run_with_output_gate_and_fallback<F>(
        &self,
        request: &GenerationRequest,
        cancellation: &GenerationCancellationToken,
        fallback: FallbackDirective,
        output_gate: F,
    ) -> Result<GenerationResult, GenerationError>
    where
        F: FnMut(&str) -> GeneratedTextGateDecision,
    {
        self.run_with_output_gate_and_fallback_deadline(
            request,
            cancellation,
            fallback,
            None,
            output_gate,
        )
    }

    pub fn run_with_output_gate_and_fallback_deadline<F>(
        &self,
        request: &GenerationRequest,
        cancellation: &GenerationCancellationToken,
        fallback: FallbackDirective,
        provider_deadline: Option<Instant>,
        mut output_gate: F,
    ) -> Result<GenerationResult, GenerationError>
    where
        F: FnMut(&str) -> GeneratedTextGateDecision,
    {
        validate_generation_request(request)?;

        let mut trace = GenerationTrace::default();
        if cancellation.is_cancelled() {
            return Ok(cancelled_result(trace, CancellationStage::BeforeThinking));
        }

        let thinking_timeout = match remaining_provider_timeout(provider_deadline) {
            Ok(timeout) => timeout,
            Err(()) => {
                trace.fallback_reason = FallbackReason::Timeout;
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };
        trace.thinking_timeout_ms = thinking_timeout.map(duration_ms_ceil);

        let thinking_identity = self.thinking.identity();
        trace.llm_calls.push(LlmCallRecord {
            event_id: request.source_event.event_id.clone(),
            routing_reason: request.routing_reason.clone(),
            backend: thinking_identity.clone(),
            usage: None,
        });

        let thinking = match thinking_timeout {
            Some(timeout) => self
                .thinking
                .generate_with_timeout(&request.thinking, timeout),
            None => self.thinking.generate(&request.thinking),
        };
        let reply = match block_on(thinking) {
            Ok(reply) => reply,
            Err(error) => {
                trace.fallback_reason = fallback_reason_from_error(&error);
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };
        trace.record_thinking_usage(reply.usage);

        if cancellation.is_cancelled() {
            return Ok(cancelled_result(trace, CancellationStage::AfterThinking));
        }

        let gated_reply_text = match output_gate(&reply.text) {
            GeneratedTextGateDecision::Publish(text) if !text.trim().is_empty() => text,
            GeneratedTextGateDecision::Publish(_) | GeneratedTextGateDecision::Reject => {
                trace.fallback_reason = FallbackReason::PolicyOverride;
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };

        // ADR-0004 D-5 and the reading lexicon (#222): what is spoken is
        // projected from the gated display text (URLs, emoji and kaomoji
        // deleted, then lexicon readings spliced in). The display text, and the
        // asset compiled from it below, stay as the gate published them.
        let projection = self.speech_lexicon.project(&gated_reply_text);
        trace.record_speech_projection(&projection);
        let speech_text = if projection.report.changed() {
            // Deletion can join what the gate saw apart, and a reading is text
            // the gate has not seen, so the gate sees the projected string too
            // (only when something changed). The
            // production gate records the last decision it saw and the app
            // commits only when that decision is for the published display
            // text, so the display text goes through once more, last. Found
            // by the local end-to-end run: without it every reply that
            // contained an emoji or a URL was dropped at commit.
            let decision = output_gate(&projection.speech_text);
            let _ = output_gate(&gated_reply_text);
            match decision {
                GeneratedTextGateDecision::Publish(text) => text,
                GeneratedTextGateDecision::Reject => String::new(),
            }
        } else {
            gated_reply_text.clone()
        };
        if speech_text.trim().is_empty() {
            // Nothing speakable (an all-emoji or URL-only reply): a typed
            // non-verbal fallback, never a TTS call on an empty string.
            trace.fallback_reason = FallbackReason::PolicyOverride;
            return Ok(fallback_result(trace, fallback.clone()));
        }
        let tts_timeout = match remaining_provider_timeout(provider_deadline) {
            Ok(timeout) => timeout,
            Err(()) => {
                trace.fallback_reason = FallbackReason::Timeout;
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };
        trace.tts_timeout_ms = tts_timeout.map(duration_ms_ceil);

        let tts_identity = self.tts.identity();
        trace.tts_attempted = true;
        trace.tts_backend = Some(tts_identity.clone());
        let speech_request = SpeechRequest {
            text: speech_text,
            style: request.style.clone(),
        };

        let speech_result = self.synthesize(&speech_request, tts_timeout, &mut trace);

        let speech = match speech_result {
            Ok(speech) => speech,
            Err(error) => {
                trace.fallback_reason = fallback_reason_from_error(&error);
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };

        if cancellation.is_cancelled() {
            return Ok(cancelled_result(trace, CancellationStage::AfterTts));
        }

        let asset = match self
            .compiler
            .compile(
                request,
                &gated_reply_text,
                &speech,
                &thinking_identity,
                &tts_identity,
            )
            .map(|asset| {
                asset.with_speech_projection(speech_request.text.clone(), projection.identity.key())
            }) {
            Ok(asset) => asset,
            Err(_) => {
                trace.fallback_reason = FallbackReason::InvalidRequest;
                return Ok(fallback_result(trace, fallback.clone()));
            }
        };

        if cancellation.is_cancelled() {
            return Ok(cancelled_result(trace, CancellationStage::BeforePublish));
        }

        Ok(GenerationResult {
            trace,
            disposition: GenerationDisposition::Generated {
                asset: Box::new(asset),
            },
        })
    }
}
/// Checks shared by the buffered and the phrased pipeline before any provider
/// work: a valid source event and Thinking request whose provenance matches.
fn validate_generation_request(request: &GenerationRequest) -> Result<(), GenerationError> {
    request
        .source_event
        .validate()
        .map_err(|error| GenerationError::new(format!("invalid generation event: {error}")))?;
    request
        .thinking
        .validate()
        .map_err(|error| GenerationError::new(format!("invalid thinking request: {error}")))?;
    if request.thinking.input.event_id.as_deref() != Some(request.source_event.event_id.as_str())
        || request.thinking.input.event_kind != Some(request.source_event.kind)
        || request.thinking.input.source_class != Some(request.source_event.source_class)
        || request.thinking.input.trust_level != request.source_event.trust_level
    {
        return Err(GenerationError::new(
            "thinking request input provenance must match source_event",
        ));
    }
    if request.intent.trim().is_empty() {
        return Err(GenerationError::new("generation intent must not be empty"));
    }
    Ok(())
}

fn cancelled_result(mut trace: GenerationTrace, stage: CancellationStage) -> GenerationResult {
    trace.cancelled_stage = Some(stage);
    GenerationResult {
        trace,
        disposition: GenerationDisposition::Cancelled { stage },
    }
}

pub fn select_fallback_directive(
    request: &GenerationRequest,
    fallback_assets: Option<&AssetStore>,
) -> FallbackDirective {
    let reaction_family = request
        .fallback_variant_group
        .clone()
        .unwrap_or_else(|| "reaction.neutral".to_owned());

    match fallback_assets
        .and_then(|assets| assets.select_variant_id(&reaction_family, request.seed, &[]))
    {
        Some(asset_id) => FallbackDirective::CachedReaction {
            variant_group: reaction_family,
            asset_id,
        },
        None => FallbackDirective::NonVerbalReaction { reaction_family },
    }
}

fn fallback_result(trace: GenerationTrace, directive: FallbackDirective) -> GenerationResult {
    GenerationResult {
        trace,
        disposition: GenerationDisposition::Fallback { directive },
    }
}

fn fallback_reason_from_error(error: &EngineError) -> FallbackReason {
    match error.kind {
        EngineErrorKind::Timeout => FallbackReason::Timeout,
        EngineErrorKind::Unavailable => FallbackReason::Unavailable,
        EngineErrorKind::RateLimited => FallbackReason::RateLimited,
        EngineErrorKind::Overloaded => FallbackReason::Overloaded,
        EngineErrorKind::Authentication => FallbackReason::Authentication,
        EngineErrorKind::InvalidRequest => FallbackReason::InvalidRequest,
        // Credit exhaustion is reported as `unavailable`: the wire fallback
        // vocabulary is closed, and the typed kind stays in the engine error.
        EngineErrorKind::Unauthorized
        | EngineErrorKind::Backend
        | EngineErrorKind::QuotaExhausted => FallbackReason::Unavailable,
    }
}

fn generated_asset_id(
    event: &EventEnvelope,
    reply_text: &str,
    thinking: &BackendIdentity,
    tts: &TtsBackendIdentity,
    phrase_seq: Option<u32>,
) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    hash_bytes(&mut hash, event.event_id.as_bytes());
    hash_bytes(&mut hash, &event.sequence.to_le_bytes());
    if let Some(seq) = phrase_seq {
        // Only phrased assets mix the position in, so buffered ids are unchanged.
        hash_bytes(&mut hash, b"phrase");
        hash_bytes(&mut hash, &seq.to_le_bytes());
    }
    hash_bytes(&mut hash, reply_text.as_bytes());
    hash_bytes(&mut hash, thinking.name.as_bytes());
    if let Some(alias) = thinking.model_alias.as_deref() {
        hash_bytes(&mut hash, alias.as_bytes());
    }
    if let Some(version) = thinking.model_version.as_deref() {
        hash_bytes(&mut hash, version.as_bytes());
    }
    hash_bytes(&mut hash, tts.backend.name.as_bytes());
    if let Some(alias) = tts.backend.model_alias.as_deref() {
        hash_bytes(&mut hash, alias.as_bytes());
    }
    if let Some(version) = tts.backend.model_version.as_deref() {
        hash_bytes(&mut hash, version.as_bytes());
    }
    format!("dynamic.generated.{hash:016x}")
}

fn hash_bytes(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x100000001b3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aivtuber_asset_store::{RuntimeCompatibility, load_asset_file};
    use aivtuber_domain::{
        EngineFuture, EventKind, GeneratedReply, PrivacyClass, ReflexContext, RetrievalSnapshot,
        SecurityPlane, SourceClass, TrustLevel,
    };
    use aivtuber_scheduler::{BlendChannel, PlannedPerformance, Scheduler, SchedulerConfig};
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    #[derive(Clone)]
    struct MockThinking {
        result: Result<GeneratedReply, EngineError>,
        calls: Arc<AtomicUsize>,
        cancel_on_call: Option<GenerationCancellationToken>,
    }

    impl MockThinking {
        fn success(text: &str) -> Self {
            Self {
                result: Ok(GeneratedReply {
                    text: text.to_owned(),
                    usage: None,
                }),
                calls: Arc::new(AtomicUsize::new(0)),
                cancel_on_call: None,
            }
        }

        fn failure(kind: EngineErrorKind) -> Self {
            Self {
                result: Err(EngineError::new(kind, "thinking failed")),
                calls: Arc::new(AtomicUsize::new(0)),
                cancel_on_call: None,
            }
        }
    }

    impl ThinkingEngine for MockThinking {
        fn generate<'a>(
            &'a self,
            _request: &'a ThinkingRequest,
        ) -> EngineFuture<'a, GeneratedReply> {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            if let Some(token) = &self.cancel_on_call {
                token.cancel();
            }
            let result = self.result.clone();
            Box::pin(async move { result })
        }

        fn identity(&self) -> BackendIdentity {
            BackendIdentity {
                name: "mock-thinking".to_owned(),
                model_alias: Some("mock-reasoner".to_owned()),
                model_version: Some("2026-09-24".to_owned()),
            }
        }
    }
    #[derive(Clone)]
    struct MockTts {
        result: Result<SpeechArtifact, EngineError>,
        calls: Arc<AtomicUsize>,
        cancel_on_call: Option<GenerationCancellationToken>,
        streaming: bool,
        /// Text of every `SpeechRequest` this engine was asked to speak.
        spoken: Arc<Mutex<Vec<String>>>,
    }

    impl MockTts {
        fn success() -> Self {
            Self {
                result: Ok(SpeechArtifact {
                    audio_ref: "audio://generated/mock.opus".to_owned(),
                    duration_ms: 1_200,
                    viseme_ref: Some("viseme/generated/mock.json".to_owned()),
                }),
                calls: Arc::new(AtomicUsize::new(0)),
                cancel_on_call: None,
                streaming: false,
                spoken: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn streaming_success() -> Self {
            let mut mock = Self::success();
            mock.streaming = true;
            mock
        }

        fn failure(kind: EngineErrorKind) -> Self {
            Self {
                result: Err(EngineError::new(kind, "tts failed")),
                calls: Arc::new(AtomicUsize::new(0)),
                cancel_on_call: None,
                streaming: false,
                spoken: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl TtsEngine for MockTts {
        fn synthesize<'a>(
            &'a self,
            request: &'a SpeechRequest,
        ) -> EngineFuture<'a, SpeechArtifact> {
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            self.spoken.lock().unwrap().push(request.text.clone());
            if let Some(token) = &self.cancel_on_call {
                token.cancel();
            }
            let result = self.result.clone();
            Box::pin(async move { result })
        }

        fn synthesize_streaming<'a>(
            &'a self,
            _request: &'a SpeechRequest,
            sink: &'a mut dyn SpeechProgressSink,
        ) -> Option<EngineFuture<'a, SpeechArtifact>> {
            if !self.streaming {
                return None;
            }
            self.calls.fetch_add(1, AtomicOrdering::SeqCst);
            if let Some(token) = &self.cancel_on_call {
                token.cancel();
            }
            let result = self.result.clone();
            Some(Box::pin(async move {
                let artifact = result?;
                sink.push(SpeechProgress {
                    sequence: 0,
                    audio_ref: artifact.audio_ref.clone(),
                    duration_ms: artifact.duration_ms / 2,
                    viseme_ref: None,
                    final_chunk: false,
                })?;
                sink.push(SpeechProgress {
                    sequence: 1,
                    audio_ref: artifact.audio_ref.clone(),
                    duration_ms: artifact.duration_ms,
                    viseme_ref: artifact.viseme_ref.clone(),
                    final_chunk: true,
                })?;
                Ok(artifact)
            }))
        }

        fn identity(&self) -> TtsBackendIdentity {
            TtsBackendIdentity {
                backend: BackendIdentity {
                    name: "mock-tts".to_owned(),
                    model_alias: Some("tts-fast".to_owned()),
                    model_version: Some("2026-09".to_owned()),
                },
                voice_model: Some("voice-ja-v2".to_owned()),
                viseme_mapping: Some("ja-5vowel-v2".to_owned()),
            }
        }
    }
    fn chat_event(sequence: u64) -> EventEnvelope {
        let mut event: EventEnvelope =
            serde_json::from_str(include_str!("../../../examples/events/chat-message.json"))
                .expect("chat fixture");
        event.event_id = format!("evt-generation-{sequence}");
        event.correlation_id = "corr-generation".to_owned();
        event.sequence = sequence;
        event
    }

    fn donation_event(sequence: u64) -> EventEnvelope {
        let mut event = chat_event(sequence);
        event.event_id = format!("evt-donation-{sequence}");
        event.source = "donation".to_owned();
        event.source_class = SourceClass::Donation;
        event.trust_level = TrustLevel::SemiTrusted;
        event.kind = EventKind::ChatDonation;
        event
    }

    fn timer_event(sequence: u64) -> EventEnvelope {
        let mut event = chat_event(sequence);
        event.event_id = format!("evt-timer-{sequence}");
        event.source = "timer".to_owned();
        event.source_class = SourceClass::Timer;
        event.plane = SecurityPlane::System;
        event.trust_level = TrustLevel::Trusted;
        event.kind = EventKind::TimerTick;
        event.actor_id = None;
        event
    }

    fn generation_request(sequence: u64) -> GenerationRequest {
        let source_event = chat_event(sequence);
        let thinking = ThinkingRequest::from_event(
            &source_event,
            "hello from the current event",
            PrivacyClass::Pseudonymous,
            ReflexContext::default(),
            RetrievalSnapshot::default(),
            Vec::new(),
        );
        GenerationRequest {
            source_event,
            thinking,
            routing_reason: GenerationRoutingReason::NoCachedMatch,
            intent: "dynamic.reply".to_owned(),
            style: Some("cheerful".to_owned()),
            fallback_variant_group: Some("reaction.surprise".to_owned()),
            seed: 42,
        }
    }

    fn compiler() -> PerformanceCompiler {
        PerformanceCompiler::new(PerformanceCompilerConfig {
            compiler_version: "0.1.0".to_owned(),
            avatar_profile: Some("example-live2d-v1".to_owned()),
            motion_library: Some("starter-v1".to_owned()),
            expression_preset: Some("speaking.neutral".to_owned()),
            expression_intensity: 0.4,
        })
        .expect("compiler")
    }

    fn runtime_compatibility() -> RuntimeCompatibility {
        RuntimeCompatibility {
            compiler_version: "0.1.0".to_owned(),
            voice_model: Some("voice-ja-v2".to_owned()),
            avatar_profile: Some("example-live2d-v1".to_owned()),
            viseme_mapping: Some("ja-5vowel-v2".to_owned()),
            motion_library: Some("starter-v1".to_owned()),
        }
    }
    #[test]
    fn successful_generation_records_routing_reason_and_full_provenance() {
        let thinking = Arc::new(MockThinking::success("生成された返答です"));
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(thinking.clone(), tts.clone(), compiler());
        let request = generation_request(1);
        let token = GenerationCancellationToken::default();

        let result = pipeline
            .run(&request, &token, None)
            .expect("generation must succeed");

        assert_eq!(result.trace.llm_calls.len(), 1);
        assert_eq!(
            result.trace.llm_calls[0].routing_reason,
            GenerationRoutingReason::NoCachedMatch
        );
        assert_eq!(thinking.calls.load(AtomicOrdering::SeqCst), 1);
        assert_eq!(tts.calls.load(AtomicOrdering::SeqCst), 1);

        let GenerationDisposition::Generated { asset } = result.disposition else {
            panic!("expected generated asset");
        };
        asset.validate().expect("compiled asset remains valid");

        let provenance = asset.provenance.as_ref().expect("provenance");
        assert_eq!(provenance.generated, Some(true));
        assert_eq!(
            provenance.thinking_backend.as_deref(),
            Some("mock-thinking")
        );
        assert_eq!(
            provenance.thinking_model_version.as_deref(),
            Some("2026-09-24")
        );
        assert_eq!(provenance.tts_backend.as_deref(), Some("mock-tts"));
        assert_eq!(provenance.tts_model_version.as_deref(), Some("2026-09"));
        assert_eq!(
            provenance.routing_reason.as_deref(),
            Some("no_cached_match")
        );

        let mut store = AssetStore::new(".", runtime_compatibility());
        let inserted = store
            .insert_hot((*asset).clone())
            .expect("generated asset is promotable");
        assert_eq!(inserted.id, asset.id);
    }
    #[test]
    fn tts_receives_the_projected_text_while_the_asset_keeps_the_display_text() {
        // ADR-0004 D-5: URLs, emoji and kaomoji are not spoken but stay shown.
        let display = "ありがとう😊 https://example.com/live を見てね(^_^)";
        let thinking = Arc::new(MockThinking::success(display));
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(thinking, tts.clone(), compiler());

        let result = pipeline
            .run(
                &generation_request(30),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("generation");

        assert_eq!(
            tts.spoken.lock().unwrap().as_slice(),
            ["ありがとう を見てね"],
            "the synthesizer never sees a URL, an emoji or a kaomoji"
        );
        let GenerationDisposition::Generated { asset } = result.disposition else {
            panic!("expected generated asset");
        };
        assert_eq!(
            asset.speech.as_ref().and_then(|s| s.text.as_deref()),
            Some(display),
            "the display text is unchanged"
        );
    }

    #[test]
    fn plain_replies_reach_tts_byte_for_byte() {
        let thinking = Arc::new(MockThinking::success("今日はライブだよ。A&B、100%。"));
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(thinking, tts.clone(), compiler());
        pipeline
            .run(
                &generation_request(31),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("generation");
        assert_eq!(
            tts.spoken.lock().unwrap().as_slice(),
            ["今日はライブだよ。A&B、100%。"]
        );
    }

    #[test]
    fn lexicon_readings_reach_tts_while_the_asset_keeps_the_display_text_and_records_identity() {
        let display = "今日はYouTubeでAIとVTuberの話だよ。";
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success(display)),
            tts.clone(),
            compiler(),
        );
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let result = pipeline
            .run_with_output_gate(
                &generation_request(34),
                &GenerationCancellationToken::default(),
                None,
                move |text| {
                    recorder.lock().unwrap().push(text.to_owned());
                    GeneratedTextGateDecision::Publish(text.to_owned())
                },
            )
            .expect("generation");
        let spoken = "今日はユーチューブでエーアイとブイチューバーの話だよ。";
        assert_eq!(tts.spoken.lock().unwrap().as_slice(), [spoken]);
        // The gate saw the display text, the projected text, and the display
        // text last (the app commits only when its last decision is for the
        // display text).
        assert_eq!(seen.lock().unwrap().as_slice(), [display, spoken, display]);
        let counts = result
            .trace
            .speech_projection
            .clone()
            .expect("trace counts");
        assert_eq!(
            counts.projection,
            pipeline.speech_lexicon().identity().key()
        );
        assert_eq!((counts.lexicon_hits, counts.passthrough_latin), (3, 0));
        let GenerationDisposition::Generated { asset } = result.disposition else {
            panic!("expected generated asset");
        };
        asset.validate().expect("0.2.0 asset is valid");
        let speech = asset.speech.as_ref().unwrap();
        assert_eq!(speech.text.as_deref(), Some(display));
        assert_eq!(speech.speech_text.as_deref(), Some(spoken));
        assert_eq!(asset.schema_version, "0.2.0");
        assert_eq!(
            asset.compatibility.speech_projection.as_deref(),
            Some(pipeline.speech_lexicon().identity().key().as_str())
        );
    }

    #[test]
    fn a_gate_that_rejects_the_reading_text_stops_the_reply_before_tts() {
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("YouTubeだよ")),
            tts.clone(),
            compiler(),
        );
        let mut calls = 0;
        let result = pipeline
            .run_with_output_gate(
                &generation_request(35),
                &GenerationCancellationToken::default(),
                None,
                |text| {
                    calls += 1;
                    if calls == 2 {
                        GeneratedTextGateDecision::Reject
                    } else {
                        GeneratedTextGateDecision::Publish(text.to_owned())
                    }
                },
            )
            .expect("generation");
        assert_eq!(tts.calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(result.trace.fallback_reason, FallbackReason::PolicyOverride);
    }

    #[test]
    fn an_operator_lexicon_replaces_the_starter_one_and_an_empty_one_speaks_the_display_text() {
        let operator = LexiconLayer::parse(
            r#"{"schema_version":"0.1.0","lexicon_id":"persona","revision":"1","entries":[
                {"surface":"YouTube","reading":"ようつべ","source":"operator"}]}"#,
        )
        .unwrap();
        let lexicon =
            Arc::new(SpeechLexicon::from_layers(&[LexiconLayer::builtin(), operator]).unwrap());
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("YouTubeとAI")),
            tts.clone(),
            compiler(),
        )
        .with_speech_lexicon(lexicon);
        pipeline
            .run(
                &generation_request(36),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("generation");
        assert_eq!(
            tts.spoken.lock().unwrap().as_slice(),
            ["ようつべとエーアイ"]
        );

        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("YouTubeとAI")),
            tts.clone(),
            compiler(),
        )
        .with_speech_lexicon(Arc::new(SpeechLexicon::empty()));
        let result = pipeline
            .run(
                &generation_request(37),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("generation");
        assert_eq!(tts.spoken.lock().unwrap().as_slice(), ["YouTubeとAI"]);
        let GenerationDisposition::Generated { asset } = result.disposition else {
            panic!("expected generated asset");
        };
        assert_eq!(
            asset.compatibility.speech_projection.as_deref(),
            Some("rules:1|lexicon:none")
        );
    }

    fn generated_with(
        lexicon: Arc<SpeechLexicon>,
        seq: u64,
    ) -> (PerformanceAsset, GenerativePipeline) {
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("YouTubeとAI")),
            Arc::new(MockTts::success()),
            compiler(),
        )
        .with_speech_lexicon(lexicon);
        let result = pipeline
            .run(
                &generation_request(seq),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("generation");
        let GenerationDisposition::Generated { asset } = result.disposition else {
            panic!("expected generated asset");
        };
        (*asset, pipeline)
    }

    #[test]
    fn resynthesis_renews_the_speech_under_the_current_projection_without_a_model_call() {
        let (old, _) = generated_with(Arc::new(SpeechLexicon::empty()), 40);
        assert_eq!(
            old.compatibility.speech_projection.as_deref(),
            Some("rules:1|lexicon:none")
        );

        let tts = Arc::new(MockTts::success());
        let thinking = Arc::new(MockThinking::success("unused"));
        let current = GenerativePipeline::new(thinking.clone(), tts.clone(), compiler());
        let mut gate_calls = Vec::new();
        let renewed = current
            .resynthesize(&old, None, |text| {
                gate_calls.push(text.to_owned());
                GeneratedTextGateDecision::Publish(text.to_owned())
            })
            .expect("resynthesis");
        assert_eq!(
            thinking.calls.load(AtomicOrdering::SeqCst),
            0,
            "no model call"
        );
        assert_eq!(renewed.id, old.id, "same asset id");
        assert_eq!(
            renewed.speech.as_ref().unwrap().text,
            old.speech.as_ref().unwrap().text,
            "display text untouched"
        );
        assert_eq!(
            tts.spoken.lock().unwrap().as_slice(),
            ["ユーチューブとエーアイ"],
            "the starter lexicon reads the brand words"
        );
        assert!(
            old.compatibility
                .speech_projection_is_stale(renewed.compatibility.speech_projection.as_deref())
        );
        assert!(
            !renewed
                .compatibility
                .speech_projection_is_stale(Some(&current.speech_lexicon().identity().key()))
        );
        // Gate order: display, projected, display again last.
        assert_eq!(
            gate_calls,
            ["YouTubeとAI", "ユーチューブとエーアイ", "YouTubeとAI"]
        );
        renewed.validate().unwrap();
    }

    #[test]
    fn resynthesis_failures_leave_the_caller_with_a_typed_reason() {
        let (old, _) = generated_with(Arc::new(SpeechLexicon::empty()), 41);
        let ok_gate = |text: &str| GeneratedTextGateDecision::Publish(text.to_owned());
        let pipeline = |tts: MockTts| {
            GenerativePipeline::new(
                Arc::new(MockThinking::success("x")),
                Arc::new(tts),
                compiler(),
            )
        };

        // The gate now refuses the text.
        assert_eq!(
            pipeline(MockTts::success())
                .resynthesize(&old, None, |_| GeneratedTextGateDecision::Reject)
                .unwrap_err(),
            ResynthesisError::GateRejected
        );
        // The gate rewrites the display text: that is not the published text.
        assert_eq!(
            pipeline(MockTts::success())
                .resynthesize(&old, None, |_| GeneratedTextGateDecision::Publish(
                    "other".to_owned()
                ))
                .unwrap_err(),
            ResynthesisError::GateRejected
        );
        // TTS fails.
        assert!(matches!(
            pipeline(MockTts::failure(EngineErrorKind::Unavailable))
                .resynthesize(&old, None, ok_gate)
                .unwrap_err(),
            ResynthesisError::Synthesis(_)
        ));
        // Not generated.
        let mut authored = old.clone();
        authored.provenance = None;
        assert_eq!(
            pipeline(MockTts::success())
                .resynthesize(&authored, None, ok_gate)
                .unwrap_err(),
            ResynthesisError::NotResynthesizable
        );
    }

    #[test]
    fn a_reply_with_nothing_speakable_falls_back_without_calling_tts() {
        for display in ["😊✨", "https://example.com/only-a-link", "(^_^)"] {
            let tts = Arc::new(MockTts::success());
            let pipeline = GenerativePipeline::new(
                Arc::new(MockThinking::success(display)),
                tts.clone(),
                compiler(),
            );
            let result = pipeline
                .run(
                    &generation_request(32),
                    &GenerationCancellationToken::default(),
                    None,
                )
                .expect("generation");
            assert_eq!(tts.calls.load(AtomicOrdering::SeqCst), 0, "{display}");
            assert!(!result.trace.tts_attempted, "{display}");
            assert_eq!(result.trace.fallback_reason, FallbackReason::PolicyOverride);
            assert!(
                !matches!(result.disposition, GenerationDisposition::Generated { .. }),
                "{display}"
            );
        }
    }

    #[test]
    fn the_output_gate_sees_the_projected_text_only_when_something_was_deleted() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorder = seen.clone();
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("やあ😊")),
            tts.clone(),
            compiler(),
        );
        let result = pipeline
            .run_with_output_gate(
                &generation_request(33),
                &GenerationCancellationToken::default(),
                None,
                move |text| {
                    recorder.lock().unwrap().push(text.to_owned());
                    GeneratedTextGateDecision::Publish(text.to_owned())
                },
            )
            .expect("generation");
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Generated { .. }
        ));
        // The display text goes through last: the app records the gate's
        // last decision and commits only if it is for the display text.
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            ["やあ😊", "やあ", "やあ😊"]
        );

        // A gate that rejects the projected text stops the reply before TTS.
        let tts = Arc::new(MockTts::success());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("やあ😊")),
            tts.clone(),
            compiler(),
        );
        let mut calls = 0;
        let result = pipeline
            .run_with_output_gate(
                &generation_request(34),
                &GenerationCancellationToken::default(),
                None,
                move |text| {
                    calls += 1;
                    if calls == 1 {
                        GeneratedTextGateDecision::Publish(text.to_owned())
                    } else {
                        GeneratedTextGateDecision::Reject
                    }
                },
            )
            .expect("generation");
        assert_eq!(tts.calls.load(AtomicOrdering::SeqCst), 0);
        assert!(!matches!(
            result.disposition,
            GenerationDisposition::Generated { .. }
        ));
    }

    #[test]
    fn deterministic_inputs_compile_to_the_same_promotable_asset_id() {
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("同じ返答")),
            Arc::new(MockTts::success()),
            compiler(),
        );
        let request = generation_request(2);

        let first = pipeline
            .run(&request, &GenerationCancellationToken::default(), None)
            .expect("first");
        let second = pipeline
            .run(&request, &GenerationCancellationToken::default(), None)
            .expect("second");

        let GenerationDisposition::Generated { asset: first } = first.disposition else {
            panic!("generated");
        };
        let GenerationDisposition::Generated { asset: second } = second.disposition else {
            panic!("generated");
        };
        assert_eq!(first.id, second.id);
        assert_eq!(
            serde_json::to_vec(&first).expect("serialize"),
            serde_json::to_vec(&second).expect("serialize")
        );
    }

    #[test]
    fn llm_failure_still_records_the_routing_reason_before_fallback() {
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::failure(EngineErrorKind::Timeout)),
            Arc::new(MockTts::success()),
            compiler(),
        );
        let request = generation_request(3);

        let result = pipeline
            .run(&request, &GenerationCancellationToken::default(), None)
            .expect("fallback");

        assert_eq!(result.trace.llm_calls.len(), 1);
        assert_eq!(
            result.trace.llm_calls[0].routing_reason,
            GenerationRoutingReason::NoCachedMatch
        );
        assert_eq!(result.trace.fallback_reason, FallbackReason::Timeout);
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Fallback {
                directive: FallbackDirective::NonVerbalReaction { .. }
            }
        ));
    }

    fn fallback_store() -> AssetStore {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/performance-assets/valid/reaction-surprise.json");
        let asset = load_asset_file(fixture).expect("fallback fixture");
        let runtime = RuntimeCompatibility {
            compiler_version: "0.1.0".to_owned(),
            voice_model: Some("example-voice-v1".to_owned()),
            avatar_profile: Some("example-live2d-v1".to_owned()),
            viseme_mapping: Some("ja-5vowel-v1".to_owned()),
            motion_library: Some("starter-v1".to_owned()),
        };
        let mut store = AssetStore::new(".", runtime);
        store.insert_hot(asset).expect("insert fallback");
        store
    }

    #[test]
    fn pipeline_uses_streaming_tts_when_backend_supports_it() {
        let tts = MockTts::streaming_success();
        let calls = Arc::clone(&tts.calls);
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("streamed speech")),
            Arc::new(tts),
            compiler(),
        );

        let result = pipeline
            .run(
                &generation_request(14),
                &GenerationCancellationToken::default(),
                None,
            )
            .expect("streaming generation");

        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        assert!(result.trace.tts_streaming);
        assert_eq!(result.trace.tts_progress_chunks, 2);
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Generated { .. }
        ));
    }

    #[test]
    fn tts_failure_degrades_to_cached_reaction_when_available() {
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("音声化する返答")),
            Arc::new(MockTts::failure(EngineErrorKind::Unavailable)),
            compiler(),
        );
        let request = generation_request(4);
        let store = fallback_store();

        let result = pipeline
            .run(
                &request,
                &GenerationCancellationToken::default(),
                Some(&store),
            )
            .expect("fallback");

        assert_eq!(result.trace.fallback_reason, FallbackReason::Unavailable);
        assert!(result.trace.tts_attempted);
        match result.disposition {
            GenerationDisposition::Fallback {
                directive:
                    FallbackDirective::CachedReaction {
                        variant_group,
                        asset_id,
                    },
            } => {
                assert_eq!(variant_group, "reaction.surprise");
                assert_eq!(asset_id, "reaction.surprise.01");
            }
            other => panic!("unexpected fallback: {other:?}"),
        }
    }

    #[test]
    fn tts_failure_degrades_to_nonverbal_when_cache_has_no_match() {
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("音声化する返答")),
            Arc::new(MockTts::failure(EngineErrorKind::RateLimited)),
            compiler(),
        );
        let request = generation_request(5);

        let result = pipeline
            .run(&request, &GenerationCancellationToken::default(), None)
            .expect("fallback");

        assert_eq!(result.trace.fallback_reason, FallbackReason::RateLimited);
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Fallback {
                directive: FallbackDirective::NonVerbalReaction { .. }
            }
        ));
    }
    #[test]
    fn cancellation_after_thinking_skips_tts_and_returns_no_partial_asset() {
        let token = GenerationCancellationToken::default();
        let mut thinking = MockThinking::success("partial reply");
        thinking.cancel_on_call = Some(token.clone());
        let tts = MockTts::success();
        let tts_calls = Arc::clone(&tts.calls);
        let pipeline = GenerativePipeline::new(Arc::new(thinking), Arc::new(tts), compiler());

        let result = pipeline
            .run(&generation_request(6), &token, None)
            .expect("cancelled result");

        assert_eq!(tts_calls.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(
            result.trace.cancelled_stage,
            Some(CancellationStage::AfterThinking)
        );
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Cancelled {
                stage: CancellationStage::AfterThinking
            }
        ));
    }

    #[test]
    fn cancellation_after_tts_discards_partial_output_without_scheduler_mutation() {
        let token = GenerationCancellationToken::default();
        let mut tts = MockTts::success();
        tts.cancel_on_call = Some(token.clone());
        let pipeline = GenerativePipeline::new(
            Arc::new(MockThinking::success("partial reply")),
            Arc::new(tts),
            compiler(),
        );

        let mut scheduler = Scheduler::new(SchedulerConfig {
            min_reaction_spacing_ms: 0,
            ..aivtuber_scheduler::SchedulerConfig::default()
        });
        scheduler
            .schedule(PlannedPerformance {
                event_id: "existing".to_owned(),
                asset_id: "reaction.existing".to_owned(),
                priority: Priority::Conversation,
                interruptible: true,
                interrupt_points_ms: vec![500, 1000],
                start_at_ms: 0,
                duration_ms: 1000,
                generation: 0,
                exclusive: false,
                channels: BTreeSet::from([BlendChannel::Audio]),
            })
            .expect("existing plan");
        let before = scheduler.items().to_vec();

        let result = pipeline
            .run(&generation_request(7), &token, None)
            .expect("cancelled result");

        assert_eq!(scheduler.items(), before.as_slice());
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Cancelled {
                stage: CancellationStage::AfterTts
            }
        ));
    }
    #[test]
    fn higher_priority_event_cancels_active_generation_but_lower_priority_does_not() {
        let registry = GenerationCancellationRegistry::default();
        let chat = chat_event(8);
        let token = registry.begin(&chat);

        assert!(!registry.cancel_for_event(&timer_event(9)));
        assert!(!token.is_cancelled());
        assert!(registry.cancel_for_event(&donation_event(10)));
        assert!(token.is_cancelled());
        assert_eq!(
            registry.active_event_id().as_deref(),
            Some(chat.event_id.as_str())
        );

        registry.finish(&chat.event_id);
        assert_eq!(registry.active_event_id(), None);
    }

    #[test]
    fn already_cancelled_generation_never_calls_llm() {
        let thinking = MockThinking::success("unused");
        let calls = Arc::clone(&thinking.calls);
        let pipeline =
            GenerativePipeline::new(Arc::new(thinking), Arc::new(MockTts::success()), compiler());
        let token = GenerationCancellationToken::default();
        token.cancel();

        let result = pipeline
            .run(&generation_request(11), &token, None)
            .expect("cancelled");

        assert_eq!(calls.load(AtomicOrdering::SeqCst), 0);
        assert!(result.trace.llm_calls.is_empty());
        assert!(matches!(
            result.disposition,
            GenerationDisposition::Cancelled {
                stage: CancellationStage::BeforeThinking
            }
        ));
    }

    #[test]
    fn streaming_compilation_publishes_only_after_final_speech_chunk() {
        let request = generation_request(12);
        let thinking = MockThinking::success("unused").identity();
        let tts = MockTts::success().identity();
        let mut session = StreamingCompilationSession::new(request, thinking, tts);

        session.push_text_chunk("ストリーム").expect("text chunk");
        session.push_text_chunk("生成").expect("text chunk");
        session
            .push_speech_update(StreamingSpeechUpdate {
                audio_ref: "audio://generated/stream-12.opus".to_owned(),
                duration_ms: 400,
                viseme_ref: None,
                final_chunk: false,
            })
            .expect("partial speech");

        let partial = session.clone().finalize(&compiler());
        assert!(partial.is_err(), "partial stream must not publish an asset");

        session
            .push_speech_update(StreamingSpeechUpdate {
                audio_ref: "audio://generated/stream-12.opus".to_owned(),
                duration_ms: 900,
                viseme_ref: Some("viseme/generated/stream-12.json".to_owned()),
                final_chunk: true,
            })
            .expect("final speech");

        let asset = session.finalize(&compiler()).expect("finalize stream");
        assert_eq!(
            asset.speech.as_ref().and_then(|speech| speech.duration_ms),
            Some(900)
        );
        assert_eq!(
            asset
                .speech
                .as_ref()
                .and_then(|speech| speech.text.as_deref()),
            Some("ストリーム生成")
        );
        asset.validate().expect("streamed asset is valid");
    }

    #[test]
    fn cancelled_streaming_compilation_never_publishes_partial_asset() {
        let request = generation_request(13);
        let thinking = MockThinking::success("unused").identity();
        let tts = MockTts::success().identity();
        let mut session = StreamingCompilationSession::new(request, thinking, tts);

        session.push_text_chunk("partial").expect("text");
        session
            .push_speech_update(StreamingSpeechUpdate {
                audio_ref: "audio://generated/stream-13.opus".to_owned(),
                duration_ms: 300,
                viseme_ref: None,
                final_chunk: false,
            })
            .expect("partial speech");
        session.cancel();

        assert!(session.finalize(&compiler()).is_err());
    }
    fn expression_of(asset: &PerformanceAsset) -> Option<(String, f64)> {
        asset
            .expression
            .as_ref()
            .map(|e| (e.preset.clone(), e.intensity))
    }

    fn compile_phrases(compiler: &PerformanceCompiler, texts: &[&str]) -> Vec<PerformanceAsset> {
        let request = generation_request(7);
        let speech = SpeechArtifact {
            audio_ref: "audio://generated/mock.opus".to_owned(),
            duration_ms: 1_200,
            viseme_ref: None,
        };
        let thinking = MockThinking::success("x").identity();
        let tts = MockTts::success().identity();
        let mut affect = AffectState::default();
        texts
            .iter()
            .enumerate()
            .map(|(seq, text)| {
                compiler
                    .compile_phrase(
                        &request,
                        seq as u32,
                        text,
                        &speech,
                        &thinking,
                        &tts,
                        &mut affect,
                    )
                    .expect("compile")
            })
            .collect()
    }

    #[test]
    fn affect_picks_the_expression_per_phrase_and_holds_it_between() {
        let affected = compiler().with_affect(AffectConfig::starter_pack());
        let assets = compile_phrases(
            &affected,
            &[
                "今日はとても嬉しい！最高！",
                "嬉しいな、最高！",
                "次の話題です。",
            ],
        );
        let (first, intensity) = expression_of(&assets[0]).expect("phrase 0");
        assert!(first.starts_with("smile"), "{first}");
        assert!(intensity <= AFFECT_INTENSITY_CAP);
        assert_eq!(expression_of(&assets[1]), None, "same class holds the face");
        assert_eq!(
            expression_of(&assets[2]),
            Some(("speaking.neutral".to_owned(), 0.4)),
            "the second hold relaxes to the baseline"
        );
    }

    #[test]
    fn without_affect_only_phrase_zero_carries_the_baseline() {
        let assets = compile_phrases(&compiler(), &["嬉しい！最高！", "怒り！むかつく！"]);
        assert_eq!(
            expression_of(&assets[0]),
            Some(("speaking.neutral".to_owned(), 0.4))
        );
        assert_eq!(expression_of(&assets[1]), None);
    }

    #[test]
    fn a_pack_without_the_class_falls_back_to_the_baseline_expression() {
        let affected = compiler().with_affect(AffectConfig::new(Vec::new()));
        let assets = compile_phrases(&affected, &["嬉しい！最高！"]);
        assert_eq!(
            expression_of(&assets[0]),
            Some(("speaking.neutral".to_owned(), 0.4))
        );
    }

    #[test]
    fn affect_compilation_is_deterministic() {
        let affected = compiler().with_affect(AffectConfig::starter_pack());
        let texts = ["えっ！？まさか！", "ゆっくり落ち着いて", "嬉しい！最高！"];
        assert_eq!(
            compile_phrases(&affected, &texts),
            compile_phrases(&affected, &texts)
        );
    }

    /// #426: replay feeds the recorded judge classes back with no judge
    /// runner and gets the same assets, and a phrase that fell back to the
    /// rules label compiles exactly as without the judge.
    #[test]
    fn recorded_judge_classes_replay_to_identical_assets_without_a_runner() {
        let affected = compiler().with_affect(AffectConfig::starter_pack());
        let texts = [
            "今日の予定を話します",
            "次はゲームの話です",
            "最後にお知らせです",
        ];
        let offers = [Some(AffectClass::Joy), None, Some(AffectClass::Surprise)];
        let request = generation_request(7);
        let speech = SpeechArtifact {
            audio_ref: "audio://generated/mock.opus".to_owned(),
            duration_ms: 1_200,
            viseme_ref: None,
        };
        let thinking = MockThinking::success("x").identity();
        let tts = MockTts::success().identity();
        let replay = || {
            let mut affect = AffectState::default();
            texts
                .iter()
                .zip(offers)
                .enumerate()
                .map(|(seq, (text, offer))| {
                    if let Some(class) = offer {
                        affect.offer_judged_class(class);
                    }
                    affected
                        .compile_phrase(
                            &request,
                            seq as u32,
                            text,
                            &speech,
                            &thinking,
                            &tts,
                            &mut affect,
                        )
                        .expect("compile")
                })
                .collect::<Vec<_>>()
        };
        let first = replay();
        assert_eq!(first, replay());
        assert!(expression_of(&first[0]).unwrap().0.starts_with("smile"));
        assert!(expression_of(&first[2]).unwrap().0.starts_with("surprise"));
        // The fallback phrase equals the rules-only compilation of that phrase
        // at the same position in the same reply state.
        let rules_only = compile_phrases(&affected, &texts);
        assert_eq!(expression_of(&rules_only[1]), None);
        assert_eq!(
            expression_of(&first[1]),
            None,
            "neutral text holds the joy face"
        );
    }
}
