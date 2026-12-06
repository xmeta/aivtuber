#![forbid(unsafe_code)]

//! Event-driven reflex routing, semantic retrieval, deterministic policy,
//! and the TypeSafe System One (Jev) adapter.

mod audience;
mod burst;
mod chat_score;
mod crowd;
mod jev;
mod jev_affect;
mod jev_batch;
mod pipeline;
mod retrieval;

pub use audience::{
    AUDIENCE_METHOD_VERSION, AUDIENCE_SIGNAL_SCHEMA_VERSION, AggregationMethod, AudienceCluster,
    AudienceConfig, AudienceConfigError, AudienceInput, AudiencePlan, AudienceSignal,
    AudienceSignalClass, AudienceTrend, AudienceWindow, GuardReason, MAX_AUDIENCE_MIN_CLUSTER,
    MAX_DUPLICATE_TEXT_CHARS, MAX_SIGNAL_REPRESENTATIVES, ReactionFamily, guard_text,
    is_command_shaped, is_unsafe_to_engage, plan_audience, reaction_family,
};
pub use burst::{
    BATCH_ENGAGEMENT_SCHEMA_VERSION, BatchCandidate, BatchEngagementRequest, BatchRankFailure,
    BatchRanker, BatchReplayRecord, BatchRequestError, BatchResolution, BurstConfig,
    BurstConfigError, BurstEngine, BurstMetrics, CandidateOutcome, CapacityEnvelope, Disposition,
    FlushReason, ImmediateReason, MAX_BATCH_BYTES, MAX_BATCH_CANDIDATES,
    MAX_BATCH_REQUEST_CANDIDATES, MAX_BATCH_WINDOW_MS, MAX_BURST_ENTER_COUNT,
    MAX_CANDIDATE_TEXT_BYTES, MAX_READY_BATCHES, MAX_TRACKED_ACTORS, RankingSource, RefusalReason,
    RequestCandidate, TerminalOutcome,
};
pub use chat_score::{
    ChatTextEmbedder, MAX_SCORE_INDEX_ASSETS, MAX_SCORE_LOOKUPS_PER_WINDOW, MAX_SCORE_WINDOW_MS,
    ReactionAxisEmbedder, RetrievalScoreConfig, RetrievalScoreConfigError, RetrievalScoreMetrics,
    RetrievalScorer,
};
pub use crowd::{
    CrowdAction, CrowdConfig, CrowdConfigError, CrowdReactionGroup, CrowdRouting,
    MAX_CROWD_SPAN_MS, MAX_CROWD_WINDOW_ENTRIES, crowd_class, reaction_group,
};
pub use jev::{
    HttpResponse, HttpTransport, JevAdapter, JevAdapterConfig, JevApiKey, JevCallEvidence,
    JevCallFailure, JevCancellationToken, JevUsage, NormalizedAnswer, NormalizedResponse,
    SystemOneResponse, TransportError, UreqTransport, normalize_answers, parse_jev_response_body,
};
pub use jev_affect::{AFFECT_CLASS_NAMES, AffectJudgeError, JevAffectJudge};
pub use jev_batch::{
    JevBatchRanker, JevBatchRankerConfig, JevBatchRankerConfigError, JevBatchRankerMetrics,
    MAX_BATCH_RANKER_BREAKER_COOLDOWN, MAX_BATCH_RANKER_BREAKER_THRESHOLD,
    MAX_BATCH_RANKER_DEADLINE_MS,
};
pub use pipeline::{
    DecisionEvidence, DecisionReplayRecord, ExecutedAction, ExecutedDecision, ModelEvidence,
    PolicyConfig, PolicyDecision, ReflexPipeline, ReflexPipelineInput, apply_policy,
    execute_policy,
};
pub use retrieval::{
    IndexedAsset, RetrievalCandidate, RetrievalError, RetrievalMetadata, RetrievalResult,
    SemanticIndex, SimilarityMetric,
};

/// Availability state used by deterministic fallback policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionAvailability {
    Available,
    TimedOut,
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::DecisionAvailability;

    #[test]
    fn timeout_is_not_available() {
        assert_ne!(
            DecisionAvailability::TimedOut,
            DecisionAvailability::Available
        );
    }
}
