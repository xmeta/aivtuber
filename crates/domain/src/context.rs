use crate::{
    CrowdSummary, DomainValidationError, EventEnvelope, EventKind, InitiativeContext,
    MAX_SCREEN_OBSERVATION_THINKING_BYTES, SceneContextSnapshot, SourceClass, TrustLevel,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const REFLEX_REQUEST_SCHEMA_VERSION: &str = "0.1.0";
pub const REFLEX_CONTEXT_SCHEMA_VERSION: &str = "0.1.0";
pub const THINKING_REQUEST_SCHEMA_VERSION: &str = "0.1.0";

pub const MAX_SNAPSHOT_STRING_BYTES: usize = 256;
pub const MAX_RECENT_ITEMS: usize = 8;
pub const MAX_RETRIEVAL_CANDIDATES: usize = 8;
pub const MAX_THINKING_CONTEXT_ITEMS: usize = 12;
pub const MAX_THINKING_TEXT_BYTES: usize = 4 * 1024;
pub const MAX_THINKING_CONTEXT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PerformerSnapshot {
    pub currently_speaking: bool,
    pub current_asset_id: Option<String>,
    pub current_interruptible: bool,
    pub mood_valence: Option<f64>,
    pub arousal: Option<f64>,
}

impl PerformerSnapshot {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        validate_optional_label(
            "performer.current_asset_id",
            self.current_asset_id.as_deref(),
        )?;
        if let Some(value) = self.mood_valence {
            validate_range("performer.mood_valence", value, -1.0, 1.0)?;
        }
        if let Some(value) = self.arousal {
            validate_range("performer.arousal", value, 0.0, 1.0)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StreamSnapshot {
    pub mode: Option<String>,
    pub topic: Option<String>,
}

impl StreamSnapshot {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        validate_optional_label("stream.mode", self.mode.as_deref())?;
        validate_optional_label("stream.topic", self.topic.as_deref())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecentInteractionSnapshot {
    pub reaction_families: Vec<String>,
    pub asset_ids: Vec<String>,
    pub seconds_since_direct_reply: Option<f64>,
}

impl RecentInteractionSnapshot {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        validate_bounded_labels(
            "recent.reaction_families",
            &self.reaction_families,
            MAX_RECENT_ITEMS,
        )?;
        validate_bounded_labels("recent.asset_ids", &self.asset_ids, MAX_RECENT_ITEMS)?;
        if let Some(value) = self.seconds_since_direct_reply
            && (!value.is_finite() || value < 0.0)
        {
            return Err(DomainValidationError::new(
                "recent.seconds_since_direct_reply",
                "must be finite and non-negative",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalCandidateContext {
    pub asset_id: String,
    pub rank: u32,
    pub similarity: f64,
}

impl RetrievalCandidateContext {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        validate_label("retrieval.candidates.asset_id", &self.asset_id)?;
        if self.rank == 0 {
            return Err(DomainValidationError::new(
                "retrieval.candidates.rank",
                "must be greater than zero",
            ));
        }
        validate_range(
            "retrieval.candidates.similarity",
            self.similarity,
            -1.0,
            1.0,
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrievalSnapshot {
    pub candidates: Vec<RetrievalCandidateContext>,
}

impl RetrievalSnapshot {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        if self.candidates.len() > MAX_RETRIEVAL_CANDIDATES {
            return Err(DomainValidationError::new(
                "retrieval.candidates",
                format!("must contain at most {MAX_RETRIEVAL_CANDIDATES} candidates"),
            ));
        }

        let mut ids = BTreeSet::new();
        for (index, candidate) in self.candidates.iter().enumerate() {
            candidate.validate()?;
            if !ids.insert(candidate.asset_id.as_str()) {
                return Err(DomainValidationError::new(
                    "retrieval.candidates",
                    "asset ids must be unique",
                ));
            }
            let expected_rank = (index + 1) as u32;
            if candidate.rank != expected_rank {
                return Err(DomainValidationError::new(
                    "retrieval.candidates.rank",
                    format!("must be contiguous and ordered from 1; expected {expected_rank}"),
                ));
            }
        }
        Ok(())
    }

    pub fn candidate_asset_ids(&self) -> impl Iterator<Item = &str> {
        self.candidates
            .iter()
            .map(|candidate| candidate.asset_id.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReflexContext {
    pub schema_version: String,
    pub performer: PerformerSnapshot,
    pub stream: StreamSnapshot,
    pub recent: RecentInteractionSnapshot,
    pub now_ms: Option<u64>,
    /// What the stream shows (#88). Closed vocabulary only, never free text.
    /// Absent unless a scene source exists, and then omitted from the wire form,
    /// so a runtime with no scene source serializes exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<SceneContextSnapshot>,
    /// The comment stands for a crowd (#79 S2). Closed vocabulary and counts
    /// only, built by the runtime from its own aggregation and never from a
    /// payload field. Omitted when absent, so a request without a crowd
    /// serializes exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crowd: Option<CrowdSummary>,
    /// The performer speaks on its own, not in answer to `input` (#87 S1). A
    /// closed kind only, minted by the runtime's initiative director and never
    /// from a payload field. Omitted when absent, so a request without one
    /// serializes exactly as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initiative: Option<InitiativeContext>,
}

impl Default for ReflexContext {
    fn default() -> Self {
        Self {
            schema_version: REFLEX_CONTEXT_SCHEMA_VERSION.to_owned(),
            performer: PerformerSnapshot::default(),
            stream: StreamSnapshot::default(),
            recent: RecentInteractionSnapshot::default(),
            now_ms: None,
            scene: None,
            crowd: None,
            initiative: None,
        }
    }
}

impl ReflexContext {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        if self.schema_version != REFLEX_CONTEXT_SCHEMA_VERSION {
            return Err(DomainValidationError::new(
                "context.schema_version",
                format!("expected {REFLEX_CONTEXT_SCHEMA_VERSION}"),
            ));
        }
        self.performer.validate()?;
        self.stream.validate()?;
        self.recent.validate()?;
        if let Some(scene) = &self.scene {
            scene.validate()?;
        }
        if let Some(crowd) = &self.crowd {
            crowd.validate()?;
        }
        if let Some(initiative) = &self.initiative {
            initiative.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReflexRequest {
    pub schema_version: String,
    pub event: EventEnvelope,
    pub context: ReflexContext,
    pub retrieval: RetrievalSnapshot,
}

impl ReflexRequest {
    pub fn new(event: EventEnvelope, context: ReflexContext) -> Self {
        Self {
            schema_version: REFLEX_REQUEST_SCHEMA_VERSION.to_owned(),
            event,
            context,
            retrieval: RetrievalSnapshot::default(),
        }
    }

    pub fn validate(&self) -> Result<(), DomainValidationError> {
        if self.schema_version != REFLEX_REQUEST_SCHEMA_VERSION {
            return Err(DomainValidationError::new(
                "reflex_request.schema_version",
                format!("expected {REFLEX_REQUEST_SCHEMA_VERSION}"),
            ));
        }
        self.event.validate()?;
        self.context.validate()?;
        self.retrieval.validate()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyClass {
    Public,
    Pseudonymous,
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingContextSource {
    CurrentEvent,
    RecentInteraction,
    Memory,
    StreamState,
    OperatorCurated,
    /// One bounded, delimited, untrusted caption derived from a screen
    /// observation (ADR-0007 D-Q7). Never memory-eligible, never TTS or Reflex
    /// input.
    ScreenObservation,
}

/// What kind of knowledge a retained claim represents (#105 §3.1).
///
/// Derived once at write time from the source class and trust level the
/// security runtime already assigned, and carried unchanged from retention
/// through retrieval into the thinking request: generation needs the class to
/// phrase a claim ("a viewer said X" versus "X") without the request builder
/// re-deriving it from text, rank, or model output. It is **not**
/// authorization and never feeds a gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpistemicClass {
    VerifiedFact,
    ViewerClaim,
    PerformerExperience,
    Observation,
    PersonaOpinion,
}

impl EpistemicClass {
    /// Classify a write from trusted metadata only.
    ///
    /// `claim_is_bound` says the retained claim is the source event's *own*
    /// claim text (its payload `text`), not an arbitrary sentence the caller
    /// supplied next to a permit. A trusted source event proves event
    /// provenance, not the content of a separately written claim, so
    /// `VerifiedFact` additionally requires the binding: a trusted system
    /// permit carrying an unrelated claim fails closed to `Observation`.
    ///
    /// The memory-write gate also admits a semi-trusted system write, public
    /// chat, and authenticated operator content; all of those fail closed to a
    /// weaker class, so the only way a claim becomes a verified fact is a
    /// trusted runtime observation of that exact claim — never repetition,
    /// retrieval, or linkage.
    pub fn derive(
        source_class: SourceClass,
        trust_level: TrustLevel,
        claim_is_bound: bool,
    ) -> Self {
        match (source_class, trust_level) {
            (SourceClass::System, TrustLevel::Trusted) if claim_is_bound => Self::VerifiedFact,
            (SourceClass::PublicChat | SourceClass::Donation, _) => Self::ViewerClaim,
            (SourceClass::Speech, TrustLevel::Trusted) => Self::PerformerExperience,
            (SourceClass::Operator, _) => Self::PersonaOpinion,
            _ => Self::Observation,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThinkingContent {
    pub source: ThinkingContextSource,
    pub event_id: Option<String>,
    pub event_kind: Option<EventKind>,
    pub source_class: Option<SourceClass>,
    pub trust_level: TrustLevel,
    pub privacy: PrivacyClass,
    /// The retained class of a `memory` item (#105). `Some` exactly when the
    /// source is [`ThinkingContextSource::Memory`]: a retained claim that does
    /// not name the class it was classified under has lost the provenance
    /// generation needs, and a non-memory item must not acquire one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epistemic_class: Option<EpistemicClass>,
    pub text: String,
}

impl ThinkingContent {
    pub fn from_event(
        event: &EventEnvelope,
        text: impl Into<String>,
        privacy: PrivacyClass,
    ) -> Self {
        Self {
            source: ThinkingContextSource::CurrentEvent,
            event_id: Some(event.event_id.clone()),
            event_kind: Some(event.kind),
            source_class: Some(event.source_class),
            trust_level: event.trust_level,
            privacy,
            epistemic_class: None,
            text: text.into(),
        }
    }

    pub fn validate(&self, field: &'static str) -> Result<(), DomainValidationError> {
        if self.text.is_empty() || self.text.len() > MAX_THINKING_TEXT_BYTES {
            return Err(DomainValidationError::new(
                field,
                format!("text must contain 1..={MAX_THINKING_TEXT_BYTES} UTF-8 bytes"),
            ));
        }
        validate_optional_label(field, self.event_id.as_deref())?;

        if self.source == ThinkingContextSource::CurrentEvent
            && (self.event_id.is_none() || self.event_kind.is_none() || self.source_class.is_none())
        {
            return Err(DomainValidationError::new(
                field,
                "current_event content requires event_id, event_kind, and source_class",
            ));
        }
        if self.source == ThinkingContextSource::ScreenObservation {
            // ADR-0007 D-Q7: perceived text is untrusted by construction, is
            // not an event or a retained claim, and stays small.
            if self.trust_level != TrustLevel::Untrusted
                || self.event_id.is_some()
                || self.event_kind.is_some()
                || self.source_class.is_some()
            {
                return Err(DomainValidationError::new(
                    field,
                    "screen_observation content must be untrusted and carry no event identity",
                ));
            }
            if self.text.len() > MAX_SCREEN_OBSERVATION_THINKING_BYTES {
                return Err(DomainValidationError::new(
                    field,
                    format!(
                        "screen_observation text must contain at most {MAX_SCREEN_OBSERVATION_THINKING_BYTES} UTF-8 bytes"
                    ),
                ));
            }
        }
        match (self.source, self.epistemic_class) {
            (ThinkingContextSource::Memory, None) => {
                return Err(DomainValidationError::new(
                    field,
                    "memory content must name the epistemic class it was retained under",
                ));
            }
            (ThinkingContextSource::Memory, Some(_)) => {}
            (_, Some(_)) => {
                return Err(DomainValidationError::new(
                    field,
                    "only memory content carries an epistemic class",
                ));
            }
            (_, None) => {}
        }
        Ok(())
    }
}

/// Longest rendered [`DonationContext::amount`], in bytes.
pub const MAX_DONATION_AMOUNT_BYTES: usize = 16;

/// The closed set of paid events a donation can be (#632).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DonationKind {
    SuperChat,
    SuperSticker,
    /// A `chat.donation` whose ingress named no known kind.
    Donation,
}

/// The typed facts of one `chat.donation` event for the reply to it (#632).
///
/// Holds no viewer text and no viewer identity: the comment stays in
/// [`ThinkingRequest::input`]. Amount and currency are either both present and
/// well formed or both absent, so a malformed platform field costs the figure,
/// never the thank-you.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DonationContext {
    pub kind: DonationKind,
    /// Plain decimal digits with at most one point, for example `1000` or `4.99`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    /// Three upper-case ASCII letters (the ISO 4217 shape), for example `JPY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Whether `input.text` is the viewer's own comment. When `false` it is a
    /// placeholder written by the runtime.
    pub has_comment: bool,
}

impl DonationContext {
    pub fn validate(&self) -> Result<(), DomainValidationError> {
        let field = "thinking_request.donation";
        match (self.amount.as_deref(), self.currency.as_deref()) {
            (None, None) => Ok(()),
            (Some(amount), Some(currency)) => {
                let digits =
                    |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
                let amount_ok = amount.len() <= MAX_DONATION_AMOUNT_BYTES
                    && match amount.split_once('.') {
                        Some((whole, fraction)) => digits(whole) && digits(fraction),
                        None => digits(amount),
                    };
                if !amount_ok {
                    return Err(DomainValidationError::new(
                        field,
                        "amount must be a short plain decimal number",
                    ));
                }
                if currency.len() != 3 || !currency.bytes().all(|byte| byte.is_ascii_uppercase()) {
                    return Err(DomainValidationError::new(
                        field,
                        "currency must be three upper-case ASCII letters",
                    ));
                }
                Ok(())
            }
            _ => Err(DomainValidationError::new(
                field,
                "amount and currency must be given together",
            )),
        }
    }
}

/// Payload key under which a chat sidecar passes the platform display name.
/// The app removes it from every event on arrival (#633).
pub const VIEWER_NAME_PAYLOAD_KEY: &str = "viewer_name";
/// Longest display name a request may carry, in characters.
pub const MAX_VIEWER_NAME_CHARS: usize = 30;

/// The characters a display name may keep: letters, digits, the signs of Indic,
/// Thai and Lao scripts, a space and `_ - ・`. No quote, bracket, colon, slash
/// or line break, so a name cannot look like markup, a link or the end of its
/// slot.
pub fn viewer_name_char(c: char) -> bool {
    // The Hangul fillers count as letters but show nothing.
    (c.is_alphanumeric() && !matches!(c, '\u{115F}' | '\u{1160}'))
        || matches!(c, ' ' | '_' | '-' | '・')
        // Vowel signs and marks of Indic scripts, Thai and Lao, which are not
        // letters by themselves; without them a name falls apart.
        || (matches!(c, '\u{0900}'..='\u{0DFF}' | '\u{0E31}'..='\u{0E3A}' | '\u{0E47}'..='\u{0E4E}'
            | '\u{0EB1}'..='\u{0ECE}') && !matches!(c, '\u{0964}' | '\u{0965}' | '\u{0970}'))
}

/// At most [`MAX_VIEWER_NAME_CHARS`] allowed characters with at least one
/// letter; a single character only when it is a kanji (葵).
pub fn valid_viewer_name(name: &str) -> bool {
    let kanji = |c: char| matches!(c, '\u{4E00}'..='\u{9FFF}');
    let length = name.chars().count();
    (length >= 2 || name.chars().all(kanji))
        && (1..=MAX_VIEWER_NAME_CHARS).contains(&length)
        && name.chars().all(viewer_name_char)
        && name.chars().any(char::is_alphabetic)
        && name.trim() == name
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThinkingRequest {
    pub schema_version: String,
    pub input: ThinkingContent,
    pub context: ReflexContext,
    pub retrieval: RetrievalSnapshot,
    pub curated_context: Vec<ThinkingContent>,
    /// The paid event being answered (#632). Only a `chat.donation` input may
    /// carry it, so chat text that claims to be a donation never does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub donation: Option<DonationContext>,
    /// The display name the author of `input` chose (#633). Untrusted text
    /// about one viewer, for this one reply; it proves no identity. Only a
    /// viewer's own chat line or donation may carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_name: Option<String>,
}

impl ThinkingRequest {
    pub fn from_event(
        event: &EventEnvelope,
        text: impl Into<String>,
        privacy: PrivacyClass,
        context: ReflexContext,
        retrieval: RetrievalSnapshot,
        curated_context: Vec<ThinkingContent>,
    ) -> Self {
        Self {
            schema_version: THINKING_REQUEST_SCHEMA_VERSION.to_owned(),
            input: ThinkingContent::from_event(event, text, privacy),
            context,
            retrieval,
            curated_context,
            donation: None,
            viewer_name: None,
        }
    }

    pub fn validate(&self) -> Result<(), DomainValidationError> {
        if self.schema_version != THINKING_REQUEST_SCHEMA_VERSION {
            return Err(DomainValidationError::new(
                "thinking_request.schema_version",
                format!("expected {THINKING_REQUEST_SCHEMA_VERSION}"),
            ));
        }
        if self.input.source != ThinkingContextSource::CurrentEvent {
            return Err(DomainValidationError::new(
                "thinking_request.input.source",
                "must be current_event",
            ));
        }
        self.input.validate("thinking_request.input")?;
        self.context.validate()?;
        self.retrieval.validate()?;
        if let Some(donation) = &self.donation {
            if self.input.event_kind != Some(EventKind::ChatDonation)
                || self.input.source_class != Some(SourceClass::Donation)
            {
                return Err(DomainValidationError::new(
                    "thinking_request.donation",
                    "only a chat.donation input carries a donation",
                ));
            }
            donation.validate()?;
        }
        if let Some(name) = &self.viewer_name {
            let from_viewer = matches!(
                (self.input.event_kind, self.input.source_class),
                (Some(EventKind::ChatMessage), Some(SourceClass::PublicChat))
                    | (Some(EventKind::ChatDonation), Some(SourceClass::Donation))
            );
            if !from_viewer || !valid_viewer_name(name) {
                return Err(DomainValidationError::new(
                    "thinking_request.viewer_name",
                    "only a viewer's own message carries a short, plain display name",
                ));
            }
        }

        if self.curated_context.len() > MAX_THINKING_CONTEXT_ITEMS {
            return Err(DomainValidationError::new(
                "thinking_request.curated_context",
                format!("must contain at most {MAX_THINKING_CONTEXT_ITEMS} items"),
            ));
        }

        let mut total_bytes = self.input.text.len();
        let screen_items = self
            .curated_context
            .iter()
            .filter(|item| item.source == ThinkingContextSource::ScreenObservation)
            .count();
        if screen_items > 1 {
            return Err(DomainValidationError::new(
                "thinking_request.curated_context",
                "must contain at most one screen_observation item",
            ));
        }
        for item in &self.curated_context {
            item.validate("thinking_request.curated_context")?;
            if item.source == ThinkingContextSource::CurrentEvent {
                return Err(DomainValidationError::new(
                    "thinking_request.curated_context",
                    "current_event belongs only in input",
                ));
            }
            total_bytes = total_bytes.saturating_add(item.text.len());
        }
        if total_bytes > MAX_THINKING_CONTEXT_BYTES {
            return Err(DomainValidationError::new(
                "thinking_request",
                format!(
                    "curated text must contain at most {MAX_THINKING_CONTEXT_BYTES} UTF-8 bytes"
                ),
            ));
        }
        Ok(())
    }
}

fn validate_bounded_labels(
    field: &'static str,
    values: &[String],
    max_items: usize,
) -> Result<(), DomainValidationError> {
    if values.len() > max_items {
        return Err(DomainValidationError::new(
            field,
            format!("must contain at most {max_items} items"),
        ));
    }
    let mut unique = BTreeSet::new();
    for value in values {
        validate_label(field, value)?;
        if !unique.insert(value.as_str()) {
            return Err(DomainValidationError::new(field, "items must be unique"));
        }
    }
    Ok(())
}

fn validate_optional_label(
    field: &'static str,
    value: Option<&str>,
) -> Result<(), DomainValidationError> {
    if let Some(value) = value {
        validate_label(field, value)?;
    }
    Ok(())
}

fn validate_label(field: &'static str, value: &str) -> Result<(), DomainValidationError> {
    if value.is_empty() || value.len() > MAX_SNAPSHOT_STRING_BYTES {
        return Err(DomainValidationError::new(
            field,
            format!("must contain 1..={MAX_SNAPSHOT_STRING_BYTES} UTF-8 bytes"),
        ));
    }
    Ok(())
}

fn validate_range(
    field: &'static str,
    value: f64,
    min: f64,
    max: f64,
) -> Result<(), DomainValidationError> {
    if value.is_finite() && (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(DomainValidationError::new(
            field,
            format!("must be finite and in {min}..={max}"),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EVENT_SCHEMA_VERSION, SecurityPlane};
    use std::collections::BTreeMap;

    fn chat_event() -> EventEnvelope {
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION.to_owned(),
            event_id: "evt-context".to_owned(),
            correlation_id: "corr-context".to_owned(),
            sequence: 1,
            observed_at: "2026-09-24T00:00:00Z".to_owned(),
            source: "test-chat".to_owned(),
            source_class: SourceClass::PublicChat,
            plane: SecurityPlane::Content,
            trust_level: TrustLevel::Untrusted,
            kind: EventKind::ChatMessage,
            actor_id: Some("viewer:test".to_owned()),
            priority_hint: None,
            authorization: None,
            payload: BTreeMap::from([(
                "text".to_owned(),
                serde_json::Value::String("hello".to_owned()),
            )]),
        }
    }

    fn candidate(rank: u32, asset_id: &str) -> RetrievalCandidateContext {
        RetrievalCandidateContext {
            asset_id: asset_id.to_owned(),
            rank,
            similarity: 0.9 - f64::from(rank.saturating_sub(1)) * 0.01,
        }
    }

    fn thinking_request() -> ThinkingRequest {
        ThinkingRequest::from_event(
            &chat_event(),
            "hello",
            PrivacyClass::Pseudonymous,
            ReflexContext::default(),
            RetrievalSnapshot {
                candidates: vec![candidate(1, "asset.a")],
            },
            vec![ThinkingContent {
                source: ThinkingContextSource::RecentInteraction,
                event_id: Some("evt-previous".to_owned()),
                event_kind: Some(EventKind::ChatMessage),
                source_class: Some(SourceClass::PublicChat),
                trust_level: TrustLevel::Untrusted,
                privacy: PrivacyClass::Pseudonymous,
                epistemic_class: None,
                text: "previous public interaction summary".to_owned(),
            }],
        )
    }

    #[test]
    fn reflex_request_round_trip_records_exact_schema_versions_without_free_form_state() {
        let request = ReflexRequest::new(chat_event(), ReflexContext::default());
        request.validate().expect("valid reflex request");

        let encoded = serde_json::to_value(&request).expect("serialize request");
        assert_eq!(encoded["schema_version"], REFLEX_REQUEST_SCHEMA_VERSION);
        assert_eq!(
            encoded["context"]["schema_version"],
            REFLEX_CONTEXT_SCHEMA_VERSION
        );
        assert!(encoded.get("state").is_none());
        assert!(encoded.get("candidate_asset_ids").is_none());
        assert!(encoded.get("transcript").is_none());

        let decoded: ReflexRequest = serde_json::from_value(encoded).expect("deserialize request");
        decoded.validate().expect("round trip remains valid");
        assert_eq!(decoded, request);
    }

    #[test]
    fn snapshot_strings_and_recent_lists_are_bounded() {
        let too_long = "x".repeat(MAX_SNAPSHOT_STRING_BYTES + 1);
        let performer = PerformerSnapshot {
            current_asset_id: Some(too_long),
            ..PerformerSnapshot::default()
        };
        assert_eq!(
            performer.validate().expect_err("asset id bound").field(),
            "performer.current_asset_id"
        );

        let recent = RecentInteractionSnapshot {
            reaction_families: (0..=MAX_RECENT_ITEMS)
                .map(|index| format!("reaction-{index}"))
                .collect(),
            ..RecentInteractionSnapshot::default()
        };
        assert_eq!(
            recent.validate().expect_err("recent bound").field(),
            "recent.reaction_families"
        );
    }

    #[test]
    fn retrieval_context_is_bounded_unique_and_rank_ordered() {
        let too_many = RetrievalSnapshot {
            candidates: (1..=(MAX_RETRIEVAL_CANDIDATES + 1))
                .map(|rank| candidate(rank as u32, &format!("asset.{rank}")))
                .collect(),
        };
        assert_eq!(
            too_many.validate().expect_err("candidate bound").field(),
            "retrieval.candidates"
        );

        let duplicate = RetrievalSnapshot {
            candidates: vec![candidate(1, "asset.a"), candidate(2, "asset.a")],
        };
        assert_eq!(
            duplicate.validate().expect_err("duplicate asset").field(),
            "retrieval.candidates"
        );

        let skipped_rank = RetrievalSnapshot {
            candidates: vec![candidate(1, "asset.a"), candidate(3, "asset.b")],
        };
        assert_eq!(
            skipped_rank.validate().expect_err("rank order").field(),
            "retrieval.candidates.rank"
        );
    }

    #[test]
    fn optional_snapshot_fields_round_trip_as_none() {
        let context = ReflexContext::default();
        let encoded = serde_json::to_string(&context).expect("serialize");
        let decoded: ReflexContext = serde_json::from_str(&encoded).expect("deserialize");

        decoded.validate().expect("default context");
        assert_eq!(decoded.performer.current_asset_id, None);
        assert_eq!(decoded.performer.mood_valence, None);
        assert_eq!(decoded.stream.mode, None);
        assert_eq!(decoded.recent.seconds_since_direct_reply, None);
        assert_eq!(decoded.now_ms, None);
    }

    #[test]
    fn thinking_request_preserves_untrusted_source_and_explicit_privacy() {
        let request = thinking_request();
        request.validate().expect("valid thinking request");

        assert_eq!(request.input.trust_level, TrustLevel::Untrusted);
        assert_eq!(request.input.privacy, PrivacyClass::Pseudonymous);
        assert_eq!(request.input.source, ThinkingContextSource::CurrentEvent);
        assert!(
            request
                .curated_context
                .iter()
                .all(|item| item.source != ThinkingContextSource::CurrentEvent)
        );

        let encoded = serde_json::to_value(&request).expect("serialize");
        assert_eq!(encoded["schema_version"], THINKING_REQUEST_SCHEMA_VERSION);
        assert_eq!(encoded["input"]["trust_level"], "untrusted");
        assert_eq!(encoded["input"]["privacy"], "pseudonymous");
        assert!(encoded.get("history").is_none());
        assert!(encoded.get("transcript").is_none());
    }

    #[test]
    fn thinking_context_names_an_epistemic_class_exactly_for_memory() {
        // #105: the class has to survive retrieval into the request, or
        // generation cannot phrase a claim differently from a fact.
        let mut request = thinking_request();
        request.curated_context = vec![ThinkingContent {
            source: ThinkingContextSource::Memory,
            event_id: None,
            event_kind: None,
            source_class: None,
            trust_level: TrustLevel::SemiTrusted,
            privacy: PrivacyClass::Private,
            epistemic_class: None,
            text: "the boss is weak to fire".to_owned(),
        }];
        assert_eq!(
            request
                .validate()
                .expect_err("memory without its class")
                .field(),
            "thinking_request.curated_context"
        );

        request.curated_context[0].source = ThinkingContextSource::RecentInteraction;
        request.curated_context[0].epistemic_class = Some(EpistemicClass::VerifiedFact);
        assert_eq!(
            request
                .validate()
                .expect_err("a non-memory item cannot acquire a class")
                .field(),
            "thinking_request.curated_context"
        );

        // A memory item that names its class is valid and the class travels on
        // the wire, so a provider sees what kind of claim it was given.
        request.curated_context[0].source = ThinkingContextSource::Memory;
        request.curated_context[0].epistemic_class = Some(EpistemicClass::ViewerClaim);
        request.validate().expect("memory with its class is valid");
        let json = serde_json::to_value(&request).expect("serialize request");
        assert_eq!(
            json["curated_context"][0]["epistemic_class"],
            serde_json::json!("viewer_claim")
        );

        // Other sources serialize without the field at all.
        let item = ThinkingContent::from_event(&chat_event(), "hello", PrivacyClass::Pseudonymous);
        assert!(
            serde_json::to_value(&item)
                .expect("serialize item")
                .get("epistemic_class")
                .is_none()
        );
    }

    #[test]
    fn thinking_text_and_curated_context_are_bounded() {
        let mut request = thinking_request();
        request.input.text = "x".repeat(MAX_THINKING_TEXT_BYTES + 1);
        assert_eq!(
            request.validate().expect_err("input text bound").field(),
            "thinking_request.input"
        );

        let mut request = thinking_request();
        request.curated_context = (0..=MAX_THINKING_CONTEXT_ITEMS)
            .map(|index| ThinkingContent {
                source: ThinkingContextSource::Memory,
                event_id: None,
                event_kind: None,
                source_class: None,
                trust_level: TrustLevel::SemiTrusted,
                privacy: PrivacyClass::Private,
                epistemic_class: Some(EpistemicClass::Observation),
                text: format!("memory-{index}"),
            })
            .collect();
        assert_eq!(
            request.validate().expect_err("curated item bound").field(),
            "thinking_request.curated_context"
        );

        let mut request = thinking_request();
        request.input.text = "i".repeat(MAX_THINKING_TEXT_BYTES);
        request.curated_context = (0..2)
            .map(|_| ThinkingContent {
                source: ThinkingContextSource::Memory,
                event_id: None,
                event_kind: None,
                source_class: None,
                trust_level: TrustLevel::SemiTrusted,
                privacy: PrivacyClass::Private,
                epistemic_class: Some(EpistemicClass::Observation),
                text: "m".repeat(MAX_THINKING_TEXT_BYTES / 2),
            })
            .collect();
        request.validate().expect("exact aggregate bound");
        request.curated_context[1].text.push('x');
        assert_eq!(
            request
                .validate()
                .expect_err("aggregate byte bound")
                .field(),
            "thinking_request"
        );
    }

    #[test]
    fn thinking_request_rejects_unversioned_or_misplaced_current_event_context() {
        let mut request = thinking_request();
        request.schema_version = "9.9.9".to_owned();
        assert_eq!(
            request.validate().expect_err("version").field(),
            "thinking_request.schema_version"
        );

        let mut request = thinking_request();
        request.curated_context.push(ThinkingContent::from_event(
            &chat_event(),
            "duplicate current event",
            PrivacyClass::Public,
        ));
        assert_eq!(
            request
                .validate()
                .expect_err("current event must not be duplicated")
                .field(),
            "thinking_request.curated_context"
        );
    }

    fn screen_item(text: String) -> ThinkingContent {
        ThinkingContent {
            source: ThinkingContextSource::ScreenObservation,
            event_id: None,
            event_kind: None,
            source_class: None,
            trust_level: TrustLevel::Untrusted,
            privacy: PrivacyClass::Private,
            epistemic_class: None,
            text,
        }
    }

    #[test]
    fn screen_observation_context_is_untrusted_small_identity_free_and_single() {
        let mut request = thinking_request();
        request
            .curated_context
            .push(screen_item("a menu".to_owned()));
        request.validate().expect("one bounded untrusted item");

        // Round trips under its snake_case wire name.
        let encoded = serde_json::to_value(request.curated_context.last().unwrap()).unwrap();
        assert_eq!(encoded["source"], "screen_observation");

        let mut trusted = screen_item("a menu".to_owned());
        trusted.trust_level = TrustLevel::Trusted;
        assert!(trusted.validate("item").is_err());
        let mut with_event = screen_item("a menu".to_owned());
        with_event.event_id = Some("evt-1".to_owned());
        assert!(with_event.validate("item").is_err());
        let mut with_class = screen_item("a menu".to_owned());
        with_class.epistemic_class = Some(EpistemicClass::Observation);
        assert!(with_class.validate("item").is_err());

        assert!(
            screen_item("x".repeat(MAX_SCREEN_OBSERVATION_THINKING_BYTES))
                .validate("item")
                .is_ok()
        );
        assert!(
            screen_item("x".repeat(MAX_SCREEN_OBSERVATION_THINKING_BYTES + 1))
                .validate("item")
                .is_err()
        );

        request
            .curated_context
            .push(screen_item("another".to_owned()));
        assert_eq!(
            request.validate().expect_err("one screen item").field(),
            "thinking_request.curated_context"
        );
    }

    #[test]
    fn a_donation_context_is_bounded_and_belongs_to_a_donation_only() {
        let donation = |amount: Option<&str>, currency: Option<&str>| DonationContext {
            kind: DonationKind::SuperChat,
            amount: amount.map(str::to_owned),
            currency: currency.map(str::to_owned),
            has_comment: true,
        };
        for good in [
            donation(None, None),
            donation(Some("1000"), Some("JPY")),
            donation(Some("4.99"), Some("USD")),
        ] {
            assert!(good.validate().is_ok(), "{good:?}");
        }
        for bad in [
            donation(Some("1000"), None),
            donation(None, Some("JPY")),
            donation(Some(""), Some("JPY")),
            donation(Some("1.2.3"), Some("JPY")),
            donation(Some("-1"), Some("JPY")),
            donation(Some("12345678901234567"), Some("JPY")),
            donation(Some("10"), Some("yen")),
            donation(Some("10"), Some("say hi")),
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }

        let mut request = thinking_request();
        assert!(
            !serde_json::to_string(&request)
                .expect("json")
                .contains("donation")
        );
        request.donation = Some(donation(Some("1000"), Some("JPY")));
        assert!(request.validate().is_err(), "chat cannot carry a donation");
        request.input.event_kind = Some(EventKind::ChatDonation);
        request.input.source_class = Some(SourceClass::Donation);
        assert!(request.validate().is_ok());
    }

    #[test]
    fn a_viewer_name_is_short_and_plain_and_belongs_to_a_viewers_own_message() {
        let mut request = thinking_request();
        assert!(
            !serde_json::to_string(&request)
                .expect("json")
                .contains("viewer_name")
        );
        request.input.event_kind = Some(EventKind::ChatMessage);
        request.input.source_class = Some(SourceClass::PublicChat);
        for good in ["たろう", "john-smith_ab1", "ジョン・スミス"] {
            request.viewer_name = Some(good.to_owned());
            assert!(request.validate().is_ok(), "{good}");
        }
        let long = "あ".repeat(MAX_VIEWER_NAME_CHARS + 1);
        for bad in [
            "", "a", "123", " ab", "a\nb", "<b>", "a:b", "a\"b", "x.com", &long,
        ] {
            request.viewer_name = Some(bad.to_owned());
            assert!(request.validate().is_err(), "{bad:?}");
        }
        request.viewer_name = Some("たろう".to_owned());
        request.input.event_kind = Some(EventKind::SpeechInput);
        request.input.source_class = Some(SourceClass::Speech);
        assert!(request.validate().is_err());
    }
}
