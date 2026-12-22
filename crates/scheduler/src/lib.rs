//! Deterministic performance scheduling primitives.
//!
//! The scheduler owns logical time, lifecycle, safe-point preemption,
//! resource arbitration, cooldowns, and deterministic variation.

#![forbid(unsafe_code)]

mod floor;
pub use floor::*;
mod deferred;
pub use deferred::*;
mod lifecycle;
pub use lifecycle::*;
mod own_speech;
pub use own_speech::*;
mod replay;
pub use replay::*;

use aivtuber_domain::{EventKind, SpeechCancelReason};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Coarse execution priority. Lower rank preempts higher rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Background,
    Commentary,
    Conversation,
    StrongReaction,
    HighPriorityInteraction,
    Operator,
}

impl Priority {
    pub fn rank(self) -> u8 {
        match self {
            Self::Background => 5,
            Self::Commentary => 4,
            Self::Conversation => 3,
            Self::StrongReaction => 2,
            Self::HighPriorityInteraction => 1,
            Self::Operator => 0,
        }
    }
}

pub fn priority_for_event(kind: EventKind) -> Priority {
    match kind {
        EventKind::OperatorCommand => Priority::Operator,
        EventKind::ChatDonation => Priority::HighPriorityInteraction,
        EventKind::GameEvent => Priority::StrongReaction,
        EventKind::ChatMessage | EventKind::SpeechInput => Priority::Conversation,
        EventKind::StreamEvent => Priority::Commentary,
        EventKind::TimerTick | EventKind::SystemHealth => Priority::Background,
    }
}

/// Independently blendable execution resources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlendChannel {
    Audio,
    Face,
    Body,
    Gaze,
    Overlay,
}

/// A planned performance on the shared monotonic timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedPerformance {
    pub event_id: String,
    pub asset_id: String,
    pub priority: Priority,
    pub interruptible: bool,
    /// Sorted millisecond offsets from start_at_ms that are safe to leave.
    pub interrupt_points_ms: Vec<u64>,
    pub start_at_ms: u64,
    pub duration_ms: u64,
    /// Monotonic generation id used as a cancellation token.
    pub generation: u64,
    /// Exclusive work conflicts with every other active/reserved performance.
    pub exclusive: bool,
    /// Non-exclusive work may overlap only when channel sets are disjoint.
    pub channels: BTreeSet<BlendChannel>,
}

impl PlannedPerformance {
    pub fn end_at_ms(&self) -> u64 {
        self.start_at_ms.saturating_add(self.duration_ms)
    }
}

/// Lifecycle state of a scheduled item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Playing,
    Completed,
    Cancelled,
}

/// What [`Scheduler::stop_speaking_for`] cancelled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BargeInStop {
    /// Audio performances that were playing.
    pub playing: Vec<PlannedPerformance>,
    /// Audio performances reserved but not yet started.
    pub queued: Vec<PlannedPerformance>,
}

impl BargeInStop {
    pub fn is_empty(&self) -> bool {
        self.playing.is_empty() && self.queued.is_empty()
    }
}

/// Position of one atomic phrase inside a phrased generated reply (issue #83).
///
/// A phrased reply is a chain of independent scheduler items, one per
/// complete, gated, synthesized phrase. The link is scheduler-owned replay
/// data: it says which response a committed item belongs to and where it sits
/// in the response, never any text or audio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhraseLink {
    /// Identity of the generated response (the generation attempt), shared by
    /// every phrase of the reply. Also the cancellation identity.
    pub response_id: u64,
    /// Zero-based position in the response.
    pub seq: u32,
    /// Whether this is the last phrase of the planned response.
    pub final_phrase: bool,
}

impl PhraseLink {
    /// The scheduler `event_id` of this phrase. Phrase 0 keeps the source
    /// event's id, so the first-audio path of a phrased reply is the same as a
    /// buffered one; later phrases derive `{root}#p{seq}` because the
    /// scheduler admits one live item per `event_id` (issue #198).
    pub fn plan_event_id(&self, root_event_id: &str) -> String {
        if self.seq == 0 {
            root_event_id.to_owned()
        } else {
            format!("{root_event_id}#p{}", self.seq)
        }
    }

    /// Inverse of [`Self::plan_event_id`]: the source event id a phrase item
    /// answers. An id without a `#p<seq>` suffix (seq >= 1) is returned as is.
    /// Display/grouping only: it confers no identity or authority.
    pub fn root_event_id(event_id: &str) -> &str {
        match event_id.rsplit_once("#p") {
            Some((root, seq))
                if !root.is_empty()
                    && !seq.is_empty()
                    && seq.bytes().all(|b| b.is_ascii_digit())
                    && seq.parse::<u32>().is_ok_and(|n| n >= 1) =>
            {
                root
            }
            _ => event_id,
        }
    }
}

/// A planned performance plus scheduler-owned lifecycle metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledItem {
    pub plan: PlannedPerformance,
    pub status: Status,
    /// Deterministic future cancellation boundary for safe-point preemption.
    pub cancel_at_ms: Option<u64>,
    /// Present only for a phrase of a phrased reply. Absent items serialize
    /// exactly as they did before phrases existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phrase: Option<PhraseLink>,
}

impl ScheduledItem {
    fn effective_end_ms(&self) -> u64 {
        self.cancel_at_ms
            .unwrap_or_else(|| self.plan.end_at_ms())
            .min(self.plan.end_at_ms())
    }

    fn occupies_timeline(&self) -> bool {
        matches!(self.status, Status::Queued | Status::Playing)
    }
}

/// Why the most recent schedule request was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    Cooldown,
    Priority,
    /// An item carrying the same `event_id` is still live.
    ///
    /// `event_id` is the identity of the logical event and admits at most one
    /// live (queued or playing) scheduler item at a time. `generation` is the
    /// identity of a scheduling attempt and stays unique per accepted
    /// schedule, so rejecting a duplicate changes no attempt accounting. Once
    /// the prior item is terminal the same `event_id` may be scheduled again
    /// and receives a new generation.
    DuplicateEvent,
    /// A later phrase of a phrased reply could not continue its response: the
    /// previous phrase was cancelled or is not known, or other work already
    /// holds the timeline the phrase needs. The reply ends cleanly after the
    /// last committed phrase; nothing else is cancelled to make room.
    ContinuationBroken,
}

/// How terminal (completed/cancelled) items are retained for replay/debugging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryPolicy {
    /// Keep terminal items in a FIFO ring of at most `history_capacity`
    /// entries. The production default: memory is bounded by the ring, not
    /// by total scheduled events. Evicted entries are counted in
    /// [`SchedulerMetrics::terminal_evicted`]; export them to an external
    /// telemetry/replay sink first via [`Scheduler::drain_history`] to keep a
    /// complete lifetime record.
    Ring,
    /// Keep every terminal item. Intended for deterministic replay tooling,
    /// which needs complete expected traces; memory grows with lifetime
    /// event count.
    RetainAll,
}

/// A terminal (completed/cancelled) scheduler record retained for replay and
/// debugging. Retention is bounded by [`SchedulerConfig::history_capacity`]
/// under [`HistoryPolicy::Ring`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Logical time at which the item reached its terminal state.
    pub terminal_at_ms: u64,
    /// Logical time at which the item was scheduled.
    pub scheduled_at_ms: u64,
    pub item: ScheduledItem,
}

/// Live-state counters for metrics/telemetry export.
///
/// `queued`/`playing`/`active` are bounded by live and future work.
/// `terminal_retained` is bounded by [`SchedulerConfig::history_capacity`]
/// under [`HistoryPolicy::Ring`]. `terminal_evicted` counts history entries
/// dropped by ring compaction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerMetrics {
    pub queued: usize,
    pub playing: usize,
    pub active: usize,
    pub terminal_retained: usize,
    pub terminal_evicted: usize,
    pub cooldowns: usize,
    pub cooldowns_high_water: usize,
    pub cooldowns_expired: u64,
}

/// Scheduler configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerConfig {
    pub min_reaction_spacing_ms: u64,
    /// Maximum number of terminal items retained in the live process under
    /// [`HistoryPolicy::Ring`]. Older entries are evicted (export them first
    /// via [`Scheduler::drain_history`]) once the ring is full.
    pub history_capacity: usize,
    /// Terminal-history retention policy; defaults to the bounded ring.
    pub history_policy: HistoryPolicy,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            min_reaction_spacing_ms: 1500,
            history_capacity: 1024,
            history_policy: HistoryPolicy::Ring,
        }
    }
}

impl SchedulerConfig {
    /// Config for deterministic replay harnesses that must retain a complete
    /// expected trace, including every terminal transition.
    pub fn replay() -> Self {
        Self {
            history_capacity: usize::MAX,
            history_policy: HistoryPolicy::RetainAll,
            ..Self::default()
        }
    }
}

/// Deterministic timeline owner and arbiter.
#[derive(Debug)]
pub struct Scheduler {
    items: Vec<ScheduledItem>,
    /// O(log n) generation -> item-position liveness index. Only live
    /// (queued/playing) items are present; entries are removed atomically at
    /// every terminal transition, so operator stop and cancellations cannot
    /// leave stale entries and compacted history cannot resurrect stale
    /// audio/avatar actions.
    live_by_generation: BTreeMap<u64, usize>,
    /// O(log n) event id -> item-position liveness index.
    live_by_event: BTreeMap<String, usize>,
    /// Bounded terminal history (ring under [`HistoryPolicy::Ring`], unbounded
    /// under [`HistoryPolicy::RetainAll`]).
    history: std::collections::VecDeque<HistoryEntry>,
    cooldowns: BTreeMap<String, u64>,
    cooldowns_high_water: usize,
    cooldowns_expired: u64,
    generation: u64,
    config: SchedulerConfig,
    last_rejection: Option<Rejection>,
    now_ms: u64,
    last_terminal_at: Option<u64>,
    terminal_evicted: usize,
    /// The speech lifecycle truth for items on the audio channel (ADR-0004).
    lifecycle: SpeechLifecycleLog,
}

/// How a retired item ended, for the speech lifecycle.
#[derive(Debug, Clone, Copy)]
enum Retired {
    Natural,
    Cancelled(SpeechCancelReason),
}

/// An item that ran to its effective end either finished or, when a safe-point
/// cancellation cut it short, was preempted.
fn retired_after_run(cut_short: bool) -> Retired {
    if cut_short {
        Retired::Cancelled(SpeechCancelReason::Preempted)
    } else {
        Retired::Natural
    }
}

fn carries_speech(plan: &PlannedPerformance) -> bool {
    plan.channels.contains(&BlendChannel::Audio)
}

impl Scheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        Self {
            items: Vec::new(),
            live_by_generation: BTreeMap::new(),
            live_by_event: BTreeMap::new(),
            history: std::collections::VecDeque::new(),
            cooldowns: BTreeMap::new(),
            cooldowns_high_water: 0,
            cooldowns_expired: 0,
            generation: 0,
            config,
            last_rejection: None,
            now_ms: 0,
            last_terminal_at: None,
            terminal_evicted: 0,
            lifecycle: SpeechLifecycleLog::default(),
        }
    }

    pub fn items(&self) -> &[ScheduledItem] {
        &self.items
    }

    /// Bounded terminal history retained for replay/debugging.
    pub fn history(&self) -> impl Iterator<Item = &HistoryEntry> {
        self.history.iter()
    }

    /// Export and drop all retained terminal history, keeping the live-state
    /// ring bounded. Feed the returned entries to an external telemetry/replay
    /// sink; evicted entries are counted in [`Scheduler::metrics`].
    pub fn drain_history(&mut self) -> Vec<HistoryEntry> {
        self.history.drain(..).collect()
    }

    /// Live-state metrics: queued/playing/active plus terminal retention and
    /// eviction counters.
    pub fn metrics(&self) -> SchedulerMetrics {
        let queued = self
            .items
            .iter()
            .filter(|item| item.status == Status::Queued)
            .count();
        let playing = self
            .items
            .iter()
            .filter(|item| item.status == Status::Playing)
            .count();
        SchedulerMetrics {
            queued,
            playing,
            active: queued + playing,
            terminal_retained: self.history.len(),
            terminal_evicted: self.terminal_evicted,
            cooldowns: self.cooldowns.len(),
            cooldowns_high_water: self.cooldowns_high_water,
            cooldowns_expired: self.cooldowns_expired,
        }
    }

    /// O(log n) liveness: is the generation still queued or playing?
    pub fn is_generation_live(&self, generation: u64) -> bool {
        self.live_by_generation.contains_key(&generation)
    }

    /// O(log n) liveness lookup by generation. Only live items are indexed.
    pub fn live_item_by_generation(&self, generation: u64) -> Option<&ScheduledItem> {
        let index = *self.live_by_generation.get(&generation)?;
        self.items.get(index)
    }

    /// O(log n) liveness lookup by event id. Only live items are indexed.
    pub fn live_item_by_event(&self, event_id: &str) -> Option<&ScheduledItem> {
        let index = *self.live_by_event.get(event_id)?;
        self.items.get(index)
    }

    pub fn now_ms(&self) -> u64 {
        self.now_ms
    }

    /// Logical time the latest item ended or was cut short, if any.
    pub fn last_terminal_at(&self) -> Option<u64> {
        self.last_terminal_at
    }

    pub fn current_generation(&self) -> u64 {
        self.generation
    }

    /// Per-asset cooldown deadlines, read-only.
    ///
    /// Exposed so callers can assert that a rejected schedule left reservation
    /// state untouched; it is a diagnostic view, not an input.
    pub fn cooldowns(&self) -> &BTreeMap<String, u64> {
        &self.cooldowns
    }

    pub fn last_rejection(&self) -> Option<Rejection> {
        self.last_rejection
    }

    pub fn playing(&self) -> Option<&ScheduledItem> {
        self.items
            .iter()
            .find(|item| item.status == Status::Playing)
    }

    pub fn playing_items(&self) -> impl Iterator<Item = &ScheduledItem> {
        self.items
            .iter()
            .filter(|item| item.status == Status::Playing)
    }

    /// Retire one terminal item: move it into bounded history, remove its
    /// liveness-index entries atomically, and swap-remove the slot from the
    /// live collection. The previously-last item is re-indexed at `index` so
    /// both indexes stay consistent with the compacted live collection.
    fn retire(&mut self, index: usize, terminal_at_ms: u64, outcome: Retired) {
        let item = self.items.swap_remove(index);
        self.live_by_generation.remove(&item.plan.generation);
        self.live_by_event.remove(&item.plan.event_id);
        self.note_speech_retired(&item, terminal_at_ms, outcome);

        self.history.push_back(HistoryEntry {
            terminal_at_ms,
            scheduled_at_ms: item.plan.start_at_ms,
            item,
        });
        self.trim_history();

        if let Some(moved) = self.items.get(index) {
            self.live_by_generation.insert(moved.plan.generation, index);
            self.live_by_event
                .insert(moved.plan.event_id.clone(), index);
        }
    }

    fn trim_history(&mut self) {
        if self.config.history_policy == HistoryPolicy::RetainAll {
            return;
        }
        while self.history.len() > self.config.history_capacity {
            self.history.pop_front();
            self.terminal_evicted = self.terminal_evicted.saturating_add(1);
        }
    }

    /// Advance logical time without consulting wall-clock time.
    pub fn advance_to(&mut self, at_ms: u64) {
        let target = at_ms.max(self.now_ms);
        let cooldowns_before = self.cooldowns.len();
        self.cooldowns.retain(|_, until_ms| *until_ms > target);
        self.cooldowns_expired = self
            .cooldowns_expired
            .saturating_add(cooldowns_before.saturating_sub(self.cooldowns.len()) as u64);

        // Slot order is not time order, so the lifecycle events of this advance
        // are emitted in logical order when the batch closes.
        self.lifecycle.begin_batch();

        // Retiring items swap-removes slots, so re-check the slot at the same
        // index (without bumping `index`) after every terminal transition.
        let mut index = 0;
        while index < self.items.len() {
            let natural_end = self.items[index].plan.end_at_ms();
            let effective_end = self.items[index].effective_end_ms();

            match self.items[index].status {
                Status::Playing => {
                    self.note_speech_progress(index, target.min(effective_end));
                    if effective_end <= target {
                        let cancelled = self.items[index]
                            .cancel_at_ms
                            .is_some_and(|cancel| cancel < natural_end);
                        self.items[index].status = if cancelled {
                            Status::Cancelled
                        } else {
                            Status::Completed
                        };
                        self.last_terminal_at = Some(
                            self.last_terminal_at
                                .map_or(effective_end, |previous| previous.max(effective_end)),
                        );
                        self.retire(index, effective_end, retired_after_run(cancelled));
                        continue;
                    }
                }
                Status::Queued => {
                    if self.items[index].cancel_at_ms.is_some_and(|cancel| {
                        cancel < self.items[index].plan.start_at_ms && cancel <= target
                    }) {
                        self.retire(
                            index,
                            target,
                            Retired::Cancelled(SpeechCancelReason::Preempted),
                        );
                        continue;
                    }

                    if self.items[index].plan.start_at_ms <= target {
                        self.note_speech_progress(index, target.min(effective_end));
                        if effective_end <= target {
                            let cancelled = self.items[index]
                                .cancel_at_ms
                                .is_some_and(|cancel| cancel < natural_end);
                            self.items[index].status = if cancelled {
                                Status::Cancelled
                            } else {
                                Status::Completed
                            };
                            self.last_terminal_at = Some(
                                self.last_terminal_at
                                    .map_or(effective_end, |previous| previous.max(effective_end)),
                            );
                            self.retire(index, effective_end, retired_after_run(cancelled));
                            continue;
                        } else {
                            self.items[index].status = Status::Playing;
                        }
                    }
                }
                Status::Completed | Status::Cancelled => {}
            }

            index += 1;
        }

        self.lifecycle.end_batch();
        self.now_ms = target;
    }

    /// Compatibility wrapper: the plan's requested start is also its arrival time.
    pub fn schedule(&mut self, plan: PlannedPerformance) -> Result<PlannedPerformance, Rejection> {
        let request_at_ms = plan.start_at_ms;
        self.schedule_at(request_at_ms, plan)
    }

    /// Schedule a plan whose source event arrived at request_at_ms.
    ///
    /// # Duplicate `event_id` contract (issue #198)
    ///
    /// ```text
    /// event_id   = logical event identity, at most one live item at a time
    /// generation = scheduling-attempt identity, unique per accepted schedule
    /// ```
    ///
    /// Scheduling an `event_id` whose item is still queued or playing fails
    /// with [`Rejection::DuplicateEvent`] and changes nothing else: no
    /// generation is consumed and no reservation or cooldown moves. The same
    /// `event_id` may be scheduled again once the prior item is terminal, and
    /// that accepted request receives a fresh generation.
    pub fn schedule_at(
        &mut self,
        request_at_ms: u64,
        plan: PlannedPerformance,
    ) -> Result<PlannedPerformance, Rejection> {
        let event_id = plan.event_id.clone();
        let result = self.schedule_inner(request_at_ms, plan, None);
        self.note_speech_rejection(&event_id, request_at_ms, &result);
        result
    }

    /// Commit one atomic phrase of a phrased reply (issue #83).
    ///
    /// Phrase 0 is an ordinary schedule request (same arbitration, spacing and
    /// cooldown) that also records its [`PhraseLink`]. A later phrase is a
    /// *continuation*: it starts exactly when the previous phrase of the same
    /// response ends (or now, when that already ended), without the
    /// reaction-spacing gap, and never preempts or displaces anything. If the
    /// previous phrase was cancelled, is unknown, or any other live item
    /// overlaps the interval the phrase needs, the request is refused with
    /// [`Rejection::ContinuationBroken`] and changes no scheduler state.
    pub fn schedule_phrase_at(
        &mut self,
        request_at_ms: u64,
        plan: PlannedPerformance,
        link: PhraseLink,
    ) -> Result<PlannedPerformance, Rejection> {
        let event_id = plan.event_id.clone();
        let result = if link.seq == 0 {
            self.schedule_inner(request_at_ms, plan, Some(link))
        } else {
            self.schedule_continuation(request_at_ms, plan, link)
        };
        self.note_speech_rejection(&event_id, request_at_ms, &result);
        result
    }

    fn schedule_continuation(
        &mut self,
        request_at_ms: u64,
        mut plan: PlannedPerformance,
        link: PhraseLink,
    ) -> Result<PlannedPerformance, Rejection> {
        self.last_rejection = None;
        self.advance_to(request_at_ms);

        if self
            .items
            .iter()
            .any(|item| item.plan.event_id == plan.event_id)
        {
            return self.refuse(Rejection::DuplicateEvent);
        }

        let is_predecessor = |phrase: &Option<PhraseLink>| {
            phrase.is_some_and(|other| {
                other.response_id == link.response_id && other.seq + 1 == link.seq
            })
        };
        let mut start = plan.start_at_ms.max(request_at_ms).max(self.now_ms);
        if let Some(previous) = self.items.iter().find(|item| is_predecessor(&item.phrase)) {
            let preempted = previous
                .cancel_at_ms
                .is_some_and(|cancel| cancel < previous.plan.end_at_ms());
            if preempted {
                return self.refuse(Rejection::ContinuationBroken);
            }
            start = start.max(previous.effective_end_ms());
        } else {
            let finished = self
                .history
                .iter()
                .rev()
                .find(|entry| is_predecessor(&entry.item.phrase));
            match finished {
                Some(entry) if entry.item.status == Status::Completed => {}
                _ => return self.refuse(Rejection::ContinuationBroken),
            }
        }
        plan.start_at_ms = start;
        normalize_interrupt_points(&mut plan);

        if start < self.cooldowns.get(&plan.asset_id).copied().unwrap_or(0) {
            return self.refuse(Rejection::Cooldown);
        }
        let end = plan.end_at_ms();
        let blocked = self.items.iter().any(|item| {
            item.phrase
                .is_none_or(|other| other.response_id != link.response_id)
                && plans_conflict(&item.plan, &plan)
                && intervals_overlap(start, end, item.plan.start_at_ms, item.effective_end_ms())
        });
        if blocked {
            return self.refuse(Rejection::ContinuationBroken);
        }

        Ok(self.admit(plan, Some(link)))
    }

    fn refuse(&mut self, rejection: Rejection) -> Result<PlannedPerformance, Rejection> {
        self.last_rejection = Some(rejection);
        Err(rejection)
    }

    fn schedule_inner(
        &mut self,
        request_at_ms: u64,
        mut plan: PlannedPerformance,
        phrase: Option<PhraseLink>,
    ) -> Result<PlannedPerformance, Rejection> {
        self.last_rejection = None;
        self.advance_to(request_at_ms);

        // Issue #198: `event_id` is the logical event identity, so a second
        // request for an id whose item is still queued or playing is refused.
        // The check runs after logical time has advanced (which is what
        // retires an already-terminal item with that id, making later reuse
        // legal) and before any arbitration state is touched, so a rejected
        // duplicate moves no generation, reservation or cooldown. `items` is
        // the source of truth here rather than the event liveness index, so a
        // stale index can never widen the accepted set.
        if self
            .items
            .iter()
            .any(|item| item.plan.event_id == plan.event_id)
        {
            self.last_rejection = Some(Rejection::DuplicateEvent);
            return Err(Rejection::DuplicateEvent);
        }

        plan.start_at_ms = plan.start_at_ms.max(request_at_ms).max(self.now_ms);
        normalize_interrupt_points(&mut plan);

        let cooldown_until = self.cooldowns.get(&plan.asset_id).copied().unwrap_or(0);
        if plan.start_at_ms < cooldown_until {
            self.last_rejection = Some(Rejection::Cooldown);
            return Err(Rejection::Cooldown);
        }

        let incoming_rank = plan.priority.rank();
        let mut candidate_start = plan.start_at_ms;
        let mut handoff_terminal = None;

        // First arbitrate against work that is playing at the event timestamp.
        let active_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.status == Status::Playing)
            .filter(|(_, item)| plans_conflict(&item.plan, &plan))
            .map(|(index, _)| index)
            .collect();

        let mut pending_cancellations = Vec::new();
        for index in active_indices {
            let playing_rank = self.items[index].plan.priority.rank();
            if incoming_rank > playing_rank {
                self.last_rejection = Some(Rejection::Priority);
                return Err(Rejection::Priority);
            }

            let natural_end = self.items[index].plan.end_at_ms();
            let boundary = if self.items[index].plan.interruptible {
                next_safe_boundary(&self.items[index].plan, request_at_ms)
            } else {
                natural_end
            };

            if boundary < natural_end {
                pending_cancellations.push((index, boundary));
            }

            candidate_start = candidate_start.max(boundary);
            handoff_terminal = Some(handoff_terminal.map_or(boundary, |v: u64| v.max(boundary)));
        }

        for (index, boundary) in pending_cancellations {
            let current = self.items[index].cancel_at_ms;
            self.items[index].cancel_at_ms =
                Some(current.map_or(boundary, |value| value.min(boundary)));
        }

        // Preserve the existing minimum-spacing invariant for non-operator handoffs.
        if plan.priority != Priority::Operator {
            if let Some(terminal) = handoff_terminal {
                candidate_start = candidate_start
                    .max(terminal.saturating_add(self.config.min_reaction_spacing_ms));
            } else if let Some(last_terminal) = self.last_terminal_at {
                candidate_start = candidate_start
                    .max(last_terminal.saturating_add(self.config.min_reaction_spacing_ms));
            }
        }

        plan.start_at_ms = candidate_start;

        // Resolve future reservations. A later higher-priority event may supersede
        // lower-priority queued work, but never moves before its own event time.
        loop {
            let mut changed = false;
            let incoming_end = plan.end_at_ms();
            let mut queued_indices: Vec<usize> = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, item)| item.status == Status::Queued)
                .filter(|(_, item)| plans_conflict(&item.plan, &plan))
                .filter(|(_, item)| {
                    intervals_overlap(
                        plan.start_at_ms,
                        incoming_end,
                        item.plan.start_at_ms,
                        item.effective_end_ms(),
                    )
                })
                .map(|(index, _)| index)
                .collect();

            if queued_indices.is_empty() {
                break;
            }

            // cancel_queued retires (swap-removes) slots, which shifts later
            // indices down by one. Process candidates in descending order so
            // each retirement cannot invalidate the indices still pending.
            queued_indices.sort_unstable_by(|a, b| b.cmp(a));
            for index in queued_indices {
                let queued_rank = self.items[index].plan.priority.rank();
                if incoming_rank < queued_rank {
                    self.cancel_queued(index, request_at_ms, SpeechCancelReason::Superseded);
                    changed = true;
                    continue;
                }

                let queued_end = self.items[index].effective_end_ms();
                plan.start_at_ms = plan.start_at_ms.max(queued_end);
                if plan.priority != Priority::Operator {
                    plan.start_at_ms = plan
                        .start_at_ms
                        .saturating_add(self.config.min_reaction_spacing_ms);
                }
                changed = true;
            }

            if !changed {
                break;
            }
        }

        Ok(self.admit(plan, phrase))
    }

    /// Accept an arbitrated plan: assign its generation, reserve its asset
    /// cooldown and index the new live item.
    fn admit(
        &mut self,
        mut plan: PlannedPerformance,
        phrase: Option<PhraseLink>,
    ) -> PlannedPerformance {
        self.generation = self.generation.saturating_add(1);
        plan.generation = self.generation;

        let status = if plan.start_at_ms <= self.now_ms {
            Status::Playing
        } else {
            Status::Queued
        };
        let cooldown_until = plan
            .end_at_ms()
            .saturating_add(self.config.min_reaction_spacing_ms);
        self.cooldowns.insert(plan.asset_id.clone(), cooldown_until);
        self.cooldowns_high_water = self.cooldowns_high_water.max(self.cooldowns.len());

        let index = self.items.len();
        self.live_by_generation.insert(plan.generation, index);
        self.live_by_event.insert(plan.event_id.clone(), index);
        self.items.push(ScheduledItem {
            plan: plan.clone(),
            status,
            cancel_at_ms: None,
            phrase,
        });
        self.note_speech_committed(index, phrase);

        plan
    }

    // --- Speech lifecycle (ADR-0004 D5, issue #222 S2) -------------------
    //
    // Only items on the audio channel are speech. Every hook below is a
    // consequence of a scheduler transition that already happened; none of
    // them can change scheduling. A refused lifecycle call is counted in the
    // log's metrics and otherwise ignored, so a lifecycle fault can never stop
    // the deterministic performer.

    /// The speech lifecycle log (read-only).
    pub fn speech_lifecycle(&self) -> &SpeechLifecycleLog {
        &self.lifecycle
    }

    /// Remove and return up to `max` queued lifecycle events in `seq` order.
    pub fn drain_speech_lifecycle(
        &mut self,
        max: usize,
    ) -> Vec<aivtuber_domain::SpeechLifecycleEvent> {
        self.lifecycle.drain(max)
    }

    /// Audio for a unit was prepared: a cached asset was resolved, or TTS
    /// completed. Reporters call this before scheduling; the scheduler then
    /// writes `Committed` (or `Cancelled(SchedulerRejected)`) itself. A unit
    /// that was never reported is prepared implicitly at commit, without a
    /// digest. Refused silently when a live item already carries the id.
    pub fn note_speech_prepared(&mut self, at_ms: u64, prepared: SpeechPrepared) {
        if self.live_by_event.contains_key(&prepared.event_id) {
            return;
        }
        let _ = self.lifecycle.prepared(at_ms.max(self.now_ms), prepared);
    }

    /// Cancel a prepared-but-never-committed unit (for example the output gate
    /// or the generation attempt refused it after synthesis). A unit that is
    /// already committed is left to the scheduler's own transitions.
    pub fn cancel_prepared_speech(
        &mut self,
        at_ms: u64,
        event_id: &str,
        reason: SpeechCancelReason,
    ) {
        if self.lifecycle.stage(event_id) == Some(SpeechStage::Prepared) {
            let _ = self
                .lifecycle
                .cancelled(at_ms.max(self.now_ms), event_id, reason);
        }
    }

    /// An output adapter observed something about the command of `generation`.
    /// A failure cancels the unit's lifecycle (the performer's own timeline is
    /// untouched); acceptance or drain only strengthens the `basis` of its
    /// `Finished`. A report for a generation that is no longer live is counted
    /// as late.
    pub fn report_speech_output(
        &mut self,
        generation: u64,
        observation: OutputObservation,
        at_ms: u64,
    ) {
        let Some(event_id) = self
            .live_by_generation
            .get(&generation)
            .and_then(|index| self.items.get(*index))
            .map(|item| item.plan.event_id.clone())
        else {
            // Retired already: the scheduler's own Finished/Cancelled stands.
            self.lifecycle.note_late_output_report();
            return;
        };
        let _ = self
            .lifecycle
            .observe_output(at_ms.max(self.now_ms), &event_id, observation);
    }

    /// Cancel every live speech unit's lifecycle without touching the
    /// timeline (operator mute: the scheduler keeps running, the audio does
    /// not).
    pub fn cancel_all_speech(&mut self, at_ms: u64, reason: SpeechCancelReason) {
        let at_ms = at_ms.max(self.now_ms);
        let ids: Vec<String> = self.lifecycle.live_ids().cloned().collect();
        for id in ids {
            let _ = self.lifecycle.cancelled(at_ms, &id, reason);
        }
    }

    fn note_speech_committed(&mut self, index: usize, phrase: Option<PhraseLink>) {
        let item = &self.items[index];
        if !carries_speech(&item.plan) {
            return;
        }
        let (event_id, generation) = (item.plan.event_id.clone(), item.plan.generation);
        if !self.lifecycle.is_live(&event_id) {
            let implicit = SpeechPrepared {
                event_id: event_id.clone(),
                asset_id: item.plan.asset_id.clone(),
                phrase: phrase.map_or(0, |link| link.seq),
                final_phrase: phrase.is_none_or(|link| link.final_phrase),
                speech_text_digest: None,
                projection: None,
            };
            let _ = self.lifecycle.prepared(self.now_ms, implicit);
        }
        let _ = self.lifecycle.committed(self.now_ms, &event_id, generation);
        self.note_speech_progress(index, self.now_ms);
    }

    /// Write `Started` (when the unit's logical start has passed) and every
    /// declared safe point up to `up_to_ms`. The end of the unit is not a
    /// boundary: it is `Finished`.
    fn note_speech_progress(&mut self, index: usize, up_to_ms: u64) {
        let item = &self.items[index];
        if !carries_speech(&item.plan) || item.plan.start_at_ms > up_to_ms {
            return;
        }
        let event_id = item.plan.event_id.clone();
        let start = item.plan.start_at_ms;
        if self.lifecycle.stage(&event_id) == Some(SpeechStage::Committed) {
            let _ = self.lifecycle.started(start, &event_id);
        }
        if self.lifecycle.stage(&event_id) != Some(SpeechStage::Started) {
            return;
        }
        let duration = item.plan.duration_ms;
        let already = self.lifecycle.boundaries_emitted(&event_id);
        let pending: Vec<u64> = item
            .plan
            .interrupt_points_ms
            .iter()
            .copied()
            .filter(|offset| *offset < duration)
            .skip(already)
            .take_while(|offset| start.saturating_add(*offset) <= up_to_ms)
            .collect();
        for offset in pending {
            let _ = self
                .lifecycle
                .boundary(start.saturating_add(offset), &event_id, offset);
        }
    }

    fn note_speech_retired(&mut self, item: &ScheduledItem, at_ms: u64, outcome: Retired) {
        if !carries_speech(&item.plan) {
            return;
        }
        let event_id = &item.plan.event_id;
        let _ = match outcome {
            Retired::Natural => self.lifecycle.finished(at_ms, event_id),
            Retired::Cancelled(reason) => self.lifecycle.cancelled(at_ms, event_id, reason),
        };
    }

    fn note_speech_rejection(
        &mut self,
        event_id: &str,
        at_ms: u64,
        result: &Result<PlannedPerformance, Rejection>,
    ) {
        // A duplicate's id belongs to the live item that caused the refusal;
        // every other refusal ends a unit that was only ever prepared.
        if matches!(result, Err(rejection) if *rejection != Rejection::DuplicateEvent) {
            self.cancel_prepared_speech(at_ms, event_id, SpeechCancelReason::SchedulerRejected);
        }
    }

    /// Whether phrase `seq` of `response_id` has begun playing or already
    /// ended (the issue #83 lookahead bound). `None` when no such phrase is
    /// committed or retained.
    pub fn phrase_started(&self, response_id: u64, seq: u32) -> Option<bool> {
        let matches = |phrase: &Option<PhraseLink>| {
            phrase.is_some_and(|p| p.response_id == response_id && p.seq == seq)
        };
        if let Some(item) = self.items.iter().find(|item| matches(&item.phrase)) {
            return Some(item.status == Status::Playing);
        }
        self.history
            .iter()
            .rev()
            .any(|entry| matches(&entry.item.phrase))
            .then_some(true)
    }

    /// Emergency/operator path: stop active work and cancel queued future
    /// work. Every retirement removes its own liveness-index entries in the
    /// same pass, so no stale generation/event entry survives a stop and no
    /// stale audio/avatar action can remain live afterwards.
    pub fn stop_all(&mut self, at_ms: u64) -> Vec<PlannedPerformance> {
        self.stop_all_for(at_ms, SpeechCancelReason::OperatorStop)
    }

    /// [`Self::stop_all`] with the reason the speech lifecycle records (for
    /// example `Shutdown`). The scheduling effect is identical.
    pub fn stop_all_for(
        &mut self,
        at_ms: u64,
        reason: SpeechCancelReason,
    ) -> Vec<PlannedPerformance> {
        self.advance_to(at_ms);
        let mut stopped = Vec::new();

        // Retiring swap-removes slots, so re-check the same index after each
        // terminal transition.
        let mut index = 0;
        while index < self.items.len() {
            match self.items[index].status {
                Status::Playing => {
                    let plan = self.items[index].plan.clone();
                    self.items[index].status = Status::Cancelled;
                    self.items[index].cancel_at_ms = Some(at_ms);
                    self.last_terminal_at = Some(
                        self.last_terminal_at
                            .map_or(at_ms, |previous| previous.max(at_ms)),
                    );
                    self.retire(index, at_ms, Retired::Cancelled(reason));
                    stopped.push(plan);
                }
                Status::Queued => {
                    let plan = self.items[index].plan.clone();
                    self.cancel_queued(index, at_ms, reason);
                    stopped.push(plan);
                }
                Status::Completed | Status::Cancelled => {
                    // Only advance past slots that were not retired: retire()
                    // swap-removes, so the next item now sits at `index` and
                    // must be re-checked.
                    index += 1;
                }
            }
        }

        stopped
    }

    /// Backward-compatible single-current stop.
    pub fn stop_current(&mut self, at_ms: u64) -> Option<PlannedPerformance> {
        self.advance_to(at_ms);
        let index = self
            .items
            .iter()
            .position(|item| item.status == Status::Playing)?;
        let plan = self.items[index].plan.clone();
        self.items[index].status = Status::Cancelled;
        self.items[index].cancel_at_ms = Some(at_ms);
        self.last_terminal_at = Some(
            self.last_terminal_at
                .map_or(at_ms, |previous| previous.max(at_ms)),
        );
        self.retire(
            index,
            at_ms,
            Retired::Cancelled(SpeechCancelReason::OperatorStop),
        );
        Some(plan)
    }

    /// Barge-in stop (issue #81 S2, ADR-0005 S-3): cancel, at `at_ms`, the
    /// audio-carrying performances an `incoming` priority may preempt. It is
    /// the same arbitration `schedule` applies (an item with a better rank than
    /// `incoming`, or one declared non-interruptible, is left alone), minus the
    /// wait for a declared interrupt point: stopping publishes nothing, so the
    /// commit barrier that guards starting output does not apply.
    ///
    /// Only items on the `Audio` channel are touched; playing and not yet
    /// started ones are reported separately. It is not an operator path and
    /// grants nothing: the caller is the app's floor executor, which acts on a
    /// confirmed barge-in only.
    pub fn stop_speaking_for(&mut self, incoming: Priority, at_ms: u64) -> BargeInStop {
        self.advance_to(at_ms);
        let mut stop = BargeInStop::default();
        let mut index = 0;
        while index < self.items.len() {
            let item = &self.items[index];
            let stoppable = item.plan.channels.contains(&BlendChannel::Audio)
                && item.plan.interruptible
                && incoming.rank() <= item.plan.priority.rank();
            match (stoppable, item.status) {
                (true, Status::Playing) => {
                    let plan = item.plan.clone();
                    self.items[index].status = Status::Cancelled;
                    self.items[index].cancel_at_ms = Some(at_ms);
                    self.last_terminal_at = Some(
                        self.last_terminal_at
                            .map_or(at_ms, |previous| previous.max(at_ms)),
                    );
                    self.retire(
                        index,
                        at_ms,
                        Retired::Cancelled(SpeechCancelReason::BargeIn),
                    );
                    stop.playing.push(plan);
                }
                (true, Status::Queued) => {
                    let plan = item.plan.clone();
                    self.cancel_queued(index, at_ms, SpeechCancelReason::BargeIn);
                    stop.queued.push(plan);
                }
                _ => index += 1,
            }
        }
        stop
    }

    /// [`Self::stop_speaking_for`] for work that has not started: what is
    /// playing at `at_ms` finishes, the queued rest never starts (#618).
    pub fn cancel_queued_speaking_for(&mut self, incoming: Priority, at_ms: u64) {
        self.advance_to(at_ms);
        let mut index = 0;
        while index < self.items.len() {
            let item = &self.items[index];
            if item.status == Status::Queued
                && item.plan.channels.contains(&BlendChannel::Audio)
                && item.plan.interruptible
                && incoming.rank() <= item.plan.priority.rank()
            {
                self.cancel_queued(index, at_ms, SpeechCancelReason::Preempted);
            } else {
                index += 1;
            }
        }
    }

    /// Finish every remaining reservation at deterministic logical time.
    pub fn complete_all(&mut self) {
        let end = self
            .items
            .iter()
            .filter(|item| item.occupies_timeline())
            .map(ScheduledItem::effective_end_ms)
            .max()
            .unwrap_or(self.now_ms);
        self.advance_to(end);
    }

    /// Cancel one queued reservation and retire it atomically: the slot is
    /// removed, its liveness-index entries are invalidated, and the item
    /// moves to bounded history.
    fn cancel_queued(&mut self, index: usize, at_ms: u64, reason: SpeechCancelReason) {
        let planned_cooldown = self.items[index]
            .plan
            .end_at_ms()
            .saturating_add(self.config.min_reaction_spacing_ms);
        let asset_id = self.items[index].plan.asset_id.clone();

        self.items[index].status = Status::Cancelled;
        self.items[index].cancel_at_ms = Some(at_ms);

        if self.cooldowns.get(&asset_id).copied() == Some(planned_cooldown) {
            self.cooldowns.remove(&asset_id);
        }
        self.retire(index, at_ms, Retired::Cancelled(reason));
    }
}

fn plans_conflict(a: &PlannedPerformance, b: &PlannedPerformance) -> bool {
    a.exclusive || b.exclusive || !a.channels.is_disjoint(&b.channels)
}

fn intervals_overlap(a_start: u64, a_end: u64, b_start: u64, b_end: u64) -> bool {
    a_start < b_end && b_start < a_end
}

fn next_safe_boundary(plan: &PlannedPerformance, request_at_ms: u64) -> u64 {
    let natural_end = plan.end_at_ms();
    let elapsed = request_at_ms.saturating_sub(plan.start_at_ms);

    plan.interrupt_points_ms
        .iter()
        .copied()
        .filter(|offset| *offset >= elapsed)
        .map(|offset| plan.start_at_ms.saturating_add(offset))
        .find(|boundary| *boundary >= request_at_ms && *boundary < natural_end)
        .unwrap_or(natural_end)
}

fn normalize_interrupt_points(plan: &mut PlannedPerformance) {
    plan.interrupt_points_ms
        .retain(|offset| *offset <= plan.duration_ms);
    plan.interrupt_points_ms.sort_unstable();
    plan.interrupt_points_ms.dedup();
}

/// Deterministic mulberry32 PRNG mirroring src/rng.ts.
pub struct SeededRng {
    state: u32,
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed as u32 }
    }

    pub fn next_f64(&mut self) -> f64 {
        self.state = self.state.wrapping_add(0x6d2b79f5);
        let a = self.state;
        let t1 = (a ^ (a >> 15)).wrapping_mul(1 | a);
        let t2 = t1.wrapping_add((t1 ^ (t1 >> 7)).wrapping_mul(61 | t1)) ^ t1;
        let t3 = t2 ^ (t2 >> 14);
        (t3 as f64) / (u32::MAX as f64 + 1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AppliedVariation {
    pub speed_factor: f64,
    pub amplitude_factor: f64,
    pub start_delay_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct VariationSpec {
    pub speed_pct: f64,
    pub amplitude_pct: f64,
    pub start_delay_ms: u64,
}

pub fn apply_variation(spec: VariationSpec, rng: &mut SeededRng) -> AppliedVariation {
    let speed_factor = 1.0 + (rng.next_f64() * 2.0 - 1.0) * (spec.speed_pct / 100.0);
    let amplitude_factor = 1.0 + (rng.next_f64() * 2.0 - 1.0) * (spec.amplitude_pct / 100.0);
    let start_delay_ms = (rng.next_f64() * spec.start_delay_ms as f64).round() as u64;
    AppliedVariation {
        speed_factor,
        amplitude_factor,
        start_delay_ms,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_event_id_inverts_plan_event_id() {
        for seq in [0, 1, 2, 17] {
            let link = PhraseLink {
                response_id: 1,
                seq,
                final_phrase: false,
            };
            let id = link.plan_event_id("panel-chat-2");
            assert_eq!(PhraseLink::root_event_id(&id), "panel-chat-2", "{id}");
        }
        for kept in ["e", "e#p", "e#p0", "e#px", "#p1", "e#p1x", "e#p99999999999"] {
            assert_eq!(PhraseLink::root_event_id(kept), kept);
        }
        assert_eq!(PhraseLink::root_event_id("a#p1#p2"), "a#p1");
    }

    fn channels(values: &[BlendChannel]) -> BTreeSet<BlendChannel> {
        values.iter().copied().collect()
    }

    fn plan(
        event_id: &str,
        asset_id: &str,
        priority: Priority,
        start_at_ms: u64,
        duration_ms: u64,
    ) -> PlannedPerformance {
        PlannedPerformance {
            event_id: event_id.to_owned(),
            asset_id: asset_id.to_owned(),
            priority,
            interruptible: true,
            interrupt_points_ms: vec![0, duration_ms],
            start_at_ms,
            duration_ms,
            generation: 0,
            exclusive: false,
            channels: channels(&[BlendChannel::Audio]),
        }
    }

    fn no_spacing() -> Scheduler {
        Scheduler::new(SchedulerConfig {
            min_reaction_spacing_ms: 0,
            ..SchedulerConfig::default()
        })
    }

    #[test]
    fn operator_has_highest_priority() {
        assert_eq!(Priority::Operator.rank(), 0);
        assert!(Priority::Operator.rank() < Priority::HighPriorityInteraction.rank());
    }

    #[test]
    fn mulberry32_matches_typescript_reference() {
        let mut rng = SeededRng::new(42);
        let expected = [
            0.601103751920,
            0.448290558998,
            0.852465793490,
            0.669734041439,
        ];
        for expected_value in expected {
            let actual = rng.next_f64();
            assert!(
                (actual - expected_value).abs() < 1e-12,
                "got {actual:.12}, want {expected_value:.12}"
            );
        }
    }

    #[test]
    fn mulberry32_and_variation_match_shared_golden_fixture() {
        #[derive(Deserialize)]
        struct StreamVector {
            label: String,
            seed: u64,
            raw_u32: Vec<u32>,
            values: Vec<f64>,
        }

        #[derive(Deserialize)]
        struct VariationCase {
            label: String,
            seed: u64,
            spec: VariationSpec,
            expected: AppliedVariation,
        }

        #[derive(Deserialize)]
        struct RngGoldenFixture {
            schema_version: String,
            algorithm: String,
            stream_vectors: Vec<StreamVector>,
            variation_cases: Vec<VariationCase>,
        }

        // Rust と TypeScript (tests/rng.test.ts) の双方が同一ゴールデンベクタを検証する (#41, #506)
        let fixture_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/rng/mulberry32-golden.json");
        let raw = std::fs::read_to_string(&fixture_path)
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", fixture_path.display()));
        let fixture: RngGoldenFixture =
            serde_json::from_str(&raw).expect("parse mulberry32-golden.json");

        assert_eq!(fixture.schema_version, "0.1.0");
        assert_eq!(fixture.algorithm, "mulberry32");
        assert!(!fixture.stream_vectors.is_empty());
        assert!(!fixture.variation_cases.is_empty());

        for vector in &fixture.stream_vectors {
            assert_eq!(vector.raw_u32.len(), vector.values.len());
            let mut rng = SeededRng::new(vector.seed);
            for (step, (&expected_raw, &expected_f64)) in
                vector.raw_u32.iter().zip(vector.values.iter()).enumerate()
            {
                let actual = rng.next_f64();
                // 32bit 分子 (actual * 2^32) は JSON 十進パーサ誤差の影響を受けず完全一致する
                let actual_raw = (actual * (u32::MAX as f64 + 1.0)) as u32;
                assert_eq!(
                    actual_raw, expected_raw,
                    "raw_u32 mismatch for {} (seed={}, step={})",
                    vector.label, vector.seed, step
                );
                // JSON 十進浮動小数点パーサの 1 ULP 丸め差のみ許容する
                assert!(
                    actual.to_bits().abs_diff(expected_f64.to_bits()) <= 1,
                    "stream mismatch for {} (seed={}, step={}): got {actual:?}, want {expected_f64:?}",
                    vector.label,
                    vector.seed,
                    step
                );
            }
        }

        for case in &fixture.variation_cases {
            let actual = apply_variation(case.spec, &mut SeededRng::new(case.seed));
            assert!(
                actual
                    .speed_factor
                    .to_bits()
                    .abs_diff(case.expected.speed_factor.to_bits())
                    <= 1,
                "speed_factor mismatch for {}: got {:?}, want {:?}",
                case.label,
                actual.speed_factor,
                case.expected.speed_factor
            );
            assert!(
                actual
                    .amplitude_factor
                    .to_bits()
                    .abs_diff(case.expected.amplitude_factor.to_bits())
                    <= 1,
                "amplitude_factor mismatch for {}: got {:?}, want {:?}",
                case.label,
                actual.amplitude_factor,
                case.expected.amplitude_factor
            );
            assert_eq!(
                actual.start_delay_ms, case.expected.start_delay_ms,
                "start_delay_ms mismatch for {}",
                case.label
            );
        }
    }

    #[test]
    fn same_seed_reproduces_identical_variation() {
        let spec = VariationSpec {
            speed_pct: 10.0,
            amplitude_pct: 15.0,
            start_delay_ms: 120,
        };
        assert_eq!(
            apply_variation(spec, &mut SeededRng::new(42)),
            apply_variation(spec, &mut SeededRng::new(42))
        );
    }

    #[test]
    fn cooldown_rejects_repeated_asset_requests() {
        let mut scheduler = Scheduler::new(SchedulerConfig::default());
        scheduler
            .schedule(plan("e1", "asset.a", Priority::Conversation, 0, 600))
            .expect("first");
        let rejected = scheduler.schedule(plan("e2", "asset.a", Priority::Conversation, 1000, 600));
        assert_eq!(rejected.unwrap_err(), Rejection::Cooldown);
    }

    #[test]
    fn logical_time_prunes_cooldowns_and_history_plateaus() {
        let mut scheduler = Scheduler::new(SchedulerConfig {
            min_reaction_spacing_ms: 0,
            history_capacity: 3,
            history_policy: HistoryPolicy::Ring,
        });

        for index in 0_u64..100 {
            let at_ms = index * 10;
            scheduler
                .schedule_at(
                    at_ms,
                    plan(
                        &format!("evt-{index}"),
                        &format!("asset-{index}"),
                        Priority::Conversation,
                        at_ms,
                        1,
                    ),
                )
                .expect("schedule churn item");
            scheduler.advance_to(at_ms + 2);
        }

        let metrics = scheduler.metrics();
        assert_eq!(metrics.active, 0);
        assert_eq!(metrics.terminal_retained, 3);
        assert_eq!(metrics.terminal_evicted, 97);
        assert_eq!(metrics.cooldowns, 0);
        assert_eq!(metrics.cooldowns_high_water, 1);
        assert_eq!(metrics.cooldowns_expired, 100);
    }

    #[test]
    fn future_deferred_item_is_queued_until_logical_start() {
        let mut scheduler = no_spacing();
        let mut current = plan("e1", "asset.a", Priority::Conversation, 0, 1000);
        current.interruptible = false;
        scheduler.schedule(current).expect("current");

        let incoming = scheduler
            .schedule_at(100, plan("e2", "asset.b", Priority::Conversation, 100, 300))
            .expect("deferred");
        assert_eq!(incoming.start_at_ms, 1000);
        assert_eq!(scheduler.items()[0].status, Status::Playing);
        assert_eq!(scheduler.items()[1].status, Status::Queued);

        scheduler.advance_to(999);
        assert_eq!(scheduler.items()[1].status, Status::Queued);
        scheduler.advance_to(1000);
        // e1 reached its terminal state and was retired into bounded history;
        // the live collection keeps only e2 (issue #52).
        let retired = scheduler.history().next().expect("retired history entry");
        assert_eq!(retired.item.status, Status::Completed);
        assert_eq!(retired.item.plan.event_id, "e1");
        assert_eq!(scheduler.items().len(), 1);
        assert_eq!(scheduler.items()[0].plan.event_id, "e2");
        assert_eq!(scheduler.items()[0].status, Status::Playing);
    }

    #[test]
    fn preemption_waits_for_next_safe_interrupt_point() {
        let mut scheduler = no_spacing();
        let mut current = plan("e1", "asset.a", Priority::Conversation, 0, 1000);
        current.interrupt_points_ms = vec![0, 400, 800, 1000];
        scheduler.schedule(current).expect("current");

        let incoming = scheduler
            .schedule_at(
                250,
                plan("e2", "asset.b", Priority::HighPriorityInteraction, 250, 300),
            )
            .expect("queued at safe point");
        assert_eq!(incoming.start_at_ms, 400);
        assert_eq!(scheduler.items()[0].cancel_at_ms, Some(400));
        assert_eq!(scheduler.items()[0].status, Status::Playing);
        assert_eq!(scheduler.items()[1].status, Status::Queued);

        scheduler.advance_to(399);
        assert_eq!(scheduler.items()[0].status, Status::Playing);
        scheduler.advance_to(400);
        // e1 was cancelled at its safe point and retired into bounded history;
        // the live collection keeps only e2 (issue #52).
        let retired = scheduler.history().next().expect("retired history entry");
        assert_eq!(retired.item.status, Status::Cancelled);
        assert_eq!(retired.item.cancel_at_ms, Some(400));
        assert_eq!(scheduler.items().len(), 1);
        assert_eq!(scheduler.items()[0].plan.event_id, "e2");
        assert_eq!(scheduler.items()[0].status, Status::Playing);
    }

    #[test]
    fn disjoint_channels_blend_but_same_channel_uses_priority() {
        let mut scheduler = no_spacing();
        scheduler
            .schedule(plan("e1", "audio.a", Priority::Conversation, 0, 1000))
            .expect("audio");

        let mut face = plan("e2", "face.a", Priority::Background, 100, 500);
        face.channels = channels(&[BlendChannel::Face]);
        scheduler.schedule_at(100, face).expect("face may blend");

        assert_eq!(scheduler.playing_items().count(), 2);

        let same_audio = plan("e3", "audio.b", Priority::Background, 200, 300);
        let rejected = scheduler.schedule_at(200, same_audio);
        assert_eq!(rejected.unwrap_err(), Rejection::Priority);
    }

    #[test]
    fn rejected_multi_conflict_request_leaves_existing_cancellations_untouched() {
        let mut scheduler = no_spacing();

        let mut background = plan("e1", "face.bg", Priority::Background, 0, 1000);
        background.channels = channels(&[BlendChannel::Face]);
        background.interrupt_points_ms = vec![0, 500, 1000];
        scheduler.schedule(background).expect("background");

        let conversation = plan("e2", "audio.conv", Priority::Conversation, 0, 1000);
        scheduler.schedule(conversation).expect("conversation");

        let mut incoming = plan("e3", "exclusive", Priority::Commentary, 100, 200);
        incoming.channels = channels(&[BlendChannel::Overlay]);
        incoming.exclusive = true;

        assert_eq!(
            scheduler.schedule_at(100, incoming).unwrap_err(),
            Rejection::Priority
        );
        assert_eq!(scheduler.items()[0].cancel_at_ms, None);
        assert_eq!(scheduler.items()[1].cancel_at_ms, None);
    }

    #[test]
    fn exclusive_plan_conflicts_even_with_disjoint_channels() {
        let mut scheduler = no_spacing();
        let mut face = plan("e1", "face.a", Priority::Conversation, 0, 1000);
        face.channels = channels(&[BlendChannel::Face]);
        face.interrupt_points_ms = vec![0, 500, 1000];
        scheduler.schedule(face).expect("face");

        let mut exclusive = plan(
            "e2",
            "overlay.a",
            Priority::HighPriorityInteraction,
            100,
            300,
        );
        exclusive.channels = channels(&[BlendChannel::Overlay]);
        exclusive.exclusive = true;

        let scheduled = scheduler.schedule_at(100, exclusive).expect("exclusive");
        assert_eq!(scheduled.start_at_ms, 500);
        assert_eq!(scheduler.items()[0].cancel_at_ms, Some(500));
    }

    #[test]
    fn higher_priority_later_event_can_supersede_future_reservation() {
        let mut scheduler = no_spacing();
        let mut blocker = plan("e1", "blocker", Priority::Conversation, 0, 1000);
        blocker.interruptible = false;
        scheduler.schedule(blocker).expect("blocker");

        let queued = scheduler
            .schedule_at(100, plan("e2", "queued", Priority::Conversation, 100, 500))
            .expect("queued");
        assert_eq!(queued.start_at_ms, 1000);
        assert_eq!(scheduler.items()[1].status, Status::Queued);

        let mut incoming = plan("e3", "urgent", Priority::HighPriorityInteraction, 200, 300);
        incoming.channels = channels(&[BlendChannel::Audio]);
        let urgent = scheduler.schedule_at(200, incoming).expect("urgent");
        assert_eq!(urgent.start_at_ms, 1000);
        // The superseded reservation was cancelled and retired into bounded
        // history; the live collection keeps e1 and the urgent plan (#52).
        let superseded = scheduler.history().next().expect("retired history entry");
        assert_eq!(superseded.item.status, Status::Cancelled);
        assert_eq!(superseded.item.cancel_at_ms, Some(200));
        assert_eq!(superseded.item.plan.event_id, "e2");
        assert_eq!(scheduler.items().len(), 2);
        assert_eq!(scheduler.items()[1].plan.event_id, "e3");
    }

    #[test]
    fn operator_stop_cancels_playing_and_queued_work_at_arrival_time() {
        let mut scheduler = no_spacing();
        let mut current = plan("e1", "current", Priority::Conversation, 0, 1000);
        current.interruptible = false;
        scheduler.schedule(current).expect("current");
        scheduler
            .schedule_at(100, plan("e2", "future", Priority::Conversation, 100, 200))
            .expect("future");

        let stopped = scheduler.stop_all(300);
        assert_eq!(stopped.len(), 2);
        assert!(
            scheduler
                .items()
                .iter()
                .all(|item| item.status == Status::Cancelled)
        );
        assert!(
            scheduler
                .items()
                .iter()
                .all(|item| item.cancel_at_ms == Some(300))
        );
    }

    /// Issue #81 S2: a barge-in stop follows the preemption arbitration (it
    /// never overrides a better-ranked or non-interruptible performance), only
    /// touches the audio channel, and does not wait for an interrupt point.
    #[test]
    fn barge_in_stop_respects_priority_interruptibility_and_channel() {
        let mut scheduler = no_spacing();
        // Mid-speech with a single end-of-speech interrupt point: the stop is
        // immediate, not deferred to 1000.
        let mut speech = plan("e1", "speech", Priority::Conversation, 0, 1000);
        speech.interrupt_points_ms = vec![1000];
        let mut gesture = plan("e2", "gesture", Priority::Conversation, 0, 1000);
        gesture.channels = channels(&[BlendChannel::Body]);
        scheduler.schedule(speech).expect("speech");
        scheduler.schedule(gesture).expect("gesture");

        let stop = scheduler.stop_speaking_for(Priority::Conversation, 300);
        assert_eq!(stop.playing.len(), 1);
        assert_eq!(stop.playing[0].event_id, "e1");
        assert!(stop.queued.is_empty());
        let history: Vec<_> = scheduler.history().collect();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].item.status, Status::Cancelled);
        assert_eq!(history[0].item.cancel_at_ms, Some(300));
        assert_eq!(scheduler.items().len(), 1, "the gesture keeps playing");
        assert!(
            scheduler
                .stop_speaking_for(Priority::Conversation, 301)
                .is_empty()
        );

        // A better-ranked reaction is not overridden by conversation speech.
        let mut scheduler = no_spacing();
        scheduler
            .schedule(plan(
                "e3",
                "donation",
                Priority::HighPriorityInteraction,
                0,
                1000,
            ))
            .expect("donation");
        assert!(
            scheduler
                .stop_speaking_for(Priority::Conversation, 100)
                .is_empty()
        );
        assert_eq!(
            scheduler.playing().map(|i| i.plan.event_id.as_str()),
            Some("e3")
        );

        // Nor is a performance declared non-interruptible.
        let mut scheduler = no_spacing();
        let mut pinned = plan("e4", "pinned", Priority::Conversation, 0, 1000);
        pinned.interruptible = false;
        scheduler.schedule(pinned).expect("pinned");
        assert!(
            scheduler
                .stop_speaking_for(Priority::Conversation, 100)
                .is_empty()
        );
        assert!(scheduler.playing().is_some());
    }

    #[test]
    fn barge_in_stop_also_cancels_a_reserved_audio_reply_and_is_replay_stable() {
        let run = || {
            let mut scheduler = no_spacing();
            scheduler
                .schedule(plan("e1", "now", Priority::Conversation, 0, 1000))
                .expect("playing");
            scheduler
                .schedule_at(100, plan("e2", "next", Priority::Conversation, 1200, 500))
                .expect("reserved");
            let stop = scheduler.stop_speaking_for(Priority::Conversation, 400);
            (
                stop.playing.len(),
                stop.queued.len(),
                scheduler.items().len(),
                scheduler.metrics(),
            )
        };
        let first = run();
        assert_eq!((first.0, first.1, first.2), (1, 1, 0));
        assert_eq!(first, run());
    }

    /// Regression (issue #52): retire() swap-removes slots, so stop_all must
    /// re-check the same index after each retirement. The pre-fix loop
    /// advanced past every retired slot and skipped the item that swapped
    /// into it, leaving it live (audio/avatar could still dispatch) and
    /// undercounting `stopped`.
    #[test]
    fn operator_stop_does_not_skip_items_after_swap_removal() {
        let mut scheduler = no_spacing();
        // Disjoint channels: all three keep playing (no safe-point
        // cancellation interferes) so the swap-removal chain is exercised.
        let mut first = plan("e1", "asset.a", Priority::Conversation, 0, 1000);
        first.channels = channels(&[BlendChannel::Audio]);
        let mut second = plan("e2", "asset.b", Priority::Conversation, 0, 1000);
        second.channels = channels(&[BlendChannel::Face]);
        let mut third = plan("e3", "asset.c", Priority::Conversation, 0, 1000);
        third.channels = channels(&[BlendChannel::Body]);
        scheduler.schedule(first).expect("e1");
        scheduler.schedule(second).expect("e2");
        scheduler.schedule(third).expect("e3");
        assert_eq!(scheduler.items().len(), 3, "three playing pre-stop");

        let stopped = scheduler.stop_all(500);

        assert_eq!(stopped.len(), 3, "every playing item must be stopped");
        assert!(
            scheduler.items().is_empty(),
            "no live item may survive an operator stop"
        );
        assert!(scheduler.live_item_by_event("e1").is_none());
        assert!(scheduler.live_item_by_event("e2").is_none());
        assert!(scheduler.live_item_by_event("e3").is_none());
        assert!(!scheduler.is_generation_live(1));
        assert!(!scheduler.is_generation_live(2));
        assert!(!scheduler.is_generation_live(3));
        let metrics = scheduler.metrics();
        assert_eq!(metrics.active, 0);
        assert_eq!(metrics.terminal_retained, 3);
        assert_eq!(metrics.terminal_evicted, 0);
    }

    /// Regression (issue #52): cancel_queued retires by swap-remove during
    /// supersession. The pre-fix loop collected candidate indices ascending
    /// and invalidated indices still pending in the same pass, so only the
    /// first conflicting reservation was actually cancelled.
    #[test]
    fn multi_supersession_cancels_every_conflicting_lower_priority_reservation() {
        let mut scheduler = no_spacing();
        let mut blocker = plan("e1", "asset.a", Priority::Conversation, 0, 1000);
        blocker.interruptible = false;
        scheduler.schedule(blocker).expect("e1");

        // Two queued reservations behind the non-interruptible blocker.
        scheduler
            .schedule_at(100, plan("e2", "asset.b", Priority::Conversation, 100, 500))
            .expect("e2 queued");
        scheduler
            .schedule_at(120, plan("e3", "asset.c", Priority::Conversation, 120, 500))
            .expect("e3 queued");

        // A long high-priority plan overlapping BOTH queued reservations.
        let urgent = scheduler
            .schedule_at(
                200,
                plan(
                    "e4",
                    "asset.d",
                    Priority::HighPriorityInteraction,
                    200,
                    1200,
                ),
            )
            .expect("e4 urgent");

        // Both superseded reservations must be retired into history.
        let cancelled_events: Vec<&str> = scheduler
            .history()
            .filter(|entry| entry.item.status == Status::Cancelled)
            .map(|entry| entry.item.plan.event_id.as_str())
            .collect();
        assert_eq!(cancelled_events.len(), 2, "both reservations cancelled");
        assert!(cancelled_events.contains(&"e2"));
        assert!(cancelled_events.contains(&"e3"));
        assert_eq!(scheduler.items().len(), 2);
        assert_eq!(scheduler.items()[1].plan.event_id, "e4");
        assert_eq!(urgent.start_at_ms, 1000);
    }

    #[test]
    fn generation_ids_increase_monotonically() {
        let mut scheduler = no_spacing();
        let first = scheduler
            .schedule(plan("e1", "asset.a", Priority::Conversation, 0, 300))
            .expect("first");
        let second = scheduler
            .schedule_at(
                0,
                plan("e2", "asset.b", Priority::HighPriorityInteraction, 0, 300),
            )
            .expect("second");
        assert_eq!(first.generation, 1);
        assert_eq!(second.generation, 2);
        assert_eq!(scheduler.current_generation(), 2);
    }

    #[test]
    fn minimum_spacing_is_applied_after_safe_handoff() {
        let mut scheduler = Scheduler::new(SchedulerConfig {
            min_reaction_spacing_ms: 1500,
            ..SchedulerConfig::default()
        });
        let mut current = plan("e1", "asset.a", Priority::Conversation, 0, 600);
        current.interrupt_points_ms = vec![0, 100, 600];
        scheduler.schedule(current).expect("current");

        let incoming = scheduler
            .schedule_at(100, plan("e2", "asset.b", Priority::Conversation, 100, 300))
            .expect("incoming");
        assert_eq!(scheduler.items()[0].cancel_at_ms, Some(100));
        assert_eq!(incoming.start_at_ms, 1600);
        assert_eq!(scheduler.items()[1].status, Status::Queued);
    }

    #[test]
    fn rng_values_and_variation_stay_within_declared_bounds() {
        let spec = VariationSpec {
            speed_pct: 10.0,
            amplitude_pct: 15.0,
            start_delay_ms: 120,
        };
        for seed in [0_u64, 1, 7, 12_345, u32::MAX as u64] {
            let mut rng = SeededRng::new(seed);
            for _ in 0..16 {
                let value = rng.next_f64();
                assert!((0.0..1.0).contains(&value));
            }

            let variation = apply_variation(spec, &mut SeededRng::new(seed));
            assert!((0.9..=1.1).contains(&variation.speed_factor));
            assert!((0.85..=1.15).contains(&variation.amplitude_factor));
            assert!(variation.start_delay_ms <= 120);
        }
    }

    #[test]
    fn different_rng_seeds_diverge() {
        let mut first = SeededRng::new(1);
        let mut second = SeededRng::new(2);
        let a: Vec<_> = (0..8).map(|_| first.next_f64()).collect();
        let b: Vec<_> = (0..8).map(|_| second.next_f64()).collect();
        assert_ne!(a, b);
    }
}

#[cfg(test)]
mod phrase_tests {
    use super::*;

    fn audio() -> BTreeSet<BlendChannel> {
        BTreeSet::from([BlendChannel::Audio])
    }

    fn phrase_plan(root: &str, link: PhraseLink, duration_ms: u64) -> PlannedPerformance {
        PlannedPerformance {
            event_id: link.plan_event_id(root),
            asset_id: format!("phrase.{root}.{}", link.seq),
            priority: Priority::Conversation,
            interruptible: true,
            interrupt_points_ms: vec![duration_ms],
            start_at_ms: 0,
            duration_ms,
            generation: 0,
            exclusive: false,
            channels: audio(),
        }
    }

    fn link(response_id: u64, seq: u32, final_phrase: bool) -> PhraseLink {
        PhraseLink {
            response_id,
            seq,
            final_phrase,
        }
    }

    /// The default 1.5 s reaction spacing must not open a gap inside a reply.
    fn spaced() -> Scheduler {
        Scheduler::new(SchedulerConfig::default())
    }

    fn unspaced() -> Scheduler {
        Scheduler::new(SchedulerConfig {
            min_reaction_spacing_ms: 0,
            ..SchedulerConfig::default()
        })
    }

    fn other_event(event_id: &str, priority: Priority, duration_ms: u64) -> PlannedPerformance {
        PlannedPerformance {
            event_id: event_id.to_owned(),
            asset_id: format!("{event_id}.asset"),
            priority,
            interruptible: true,
            interrupt_points_ms: vec![duration_ms],
            start_at_ms: 100,
            duration_ms,
            generation: 0,
            exclusive: false,
            channels: audio(),
        }
    }

    #[test]
    fn a_continuation_starts_at_the_previous_phrase_end_without_spacing() {
        let mut scheduler = spaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, false);
        let first = scheduler
            .schedule_phrase_at(0, phrase_plan("e", l0, 1_000), l0)
            .expect("phrase 0");
        let second = scheduler
            .schedule_phrase_at(200, phrase_plan("e", l1, 800), l1)
            .expect("phrase 1 continues phrase 0");
        assert_eq!(first.start_at_ms, 0);
        assert_eq!(
            second.start_at_ms, 1_000,
            "queued exactly at the previous end"
        );
        assert_eq!(second.event_id, "e#p1");
        assert_eq!(
            scheduler.live_item_by_event("e#p1").unwrap().status,
            Status::Queued
        );
        // Phrase 0 is untouched by the continuation: no preemption.
        assert_eq!(
            scheduler.live_item_by_event("e").unwrap().cancel_at_ms,
            None
        );
    }

    #[test]
    fn a_late_continuation_starts_now_with_no_spacing_gap() {
        let mut scheduler = spaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, true);
        scheduler
            .schedule_phrase_at(0, phrase_plan("e", l0, 500), l0)
            .expect("phrase 0");
        // Phrase 1 arrives after phrase 0 ended (slow synthesis): it starts
        // now, not a reaction-spacing after the previous terminal time.
        let late = scheduler
            .schedule_phrase_at(900, phrase_plan("e", l1, 400), l1)
            .expect("late continuation");
        assert_eq!(late.start_at_ms, 900);
    }

    #[test]
    fn a_continuation_of_a_cancelled_phrase_is_refused_and_changes_nothing() {
        let mut scheduler = spaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, false);
        scheduler
            .schedule_phrase_at(0, phrase_plan("e", l0, 1_000), l0)
            .expect("phrase 0");
        scheduler.stop_all(300);
        let generation = scheduler.current_generation();
        let refused = scheduler.schedule_phrase_at(400, phrase_plan("e", l1, 500), l1);
        assert_eq!(refused, Err(Rejection::ContinuationBroken));
        assert_eq!(
            scheduler.last_rejection(),
            Some(Rejection::ContinuationBroken)
        );
        assert_eq!(
            scheduler.current_generation(),
            generation,
            "no generation consumed"
        );
        assert!(scheduler.items().is_empty());
    }

    #[test]
    fn a_continuation_without_a_committed_predecessor_is_refused() {
        let mut scheduler = spaced();
        let l2 = link(7, 2, false);
        let refused = scheduler.schedule_phrase_at(0, phrase_plan("e", l2, 500), l2);
        assert_eq!(refused, Err(Rejection::ContinuationBroken));
    }

    #[test]
    fn other_work_on_the_needed_interval_ends_the_reply_instead_of_being_displaced() {
        let mut scheduler = unspaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, false);
        scheduler
            .schedule_phrase_at(0, phrase_plan("e", l0, 1_000), l0)
            .expect("phrase 0");
        // A same-priority event queues behind phrase 0 (starts at 1000).
        let other = scheduler
            .schedule_at(100, other_event("other", Priority::Conversation, 600))
            .expect("other queues behind");
        assert_eq!(other.start_at_ms, 1_000);
        let refused = scheduler.schedule_phrase_at(200, phrase_plan("e", l1, 500), l1);
        assert_eq!(refused, Err(Rejection::ContinuationBroken));
        assert!(
            scheduler.live_item_by_event("other").is_some(),
            "the other event keeps its reservation"
        );
    }

    #[test]
    fn a_preempted_predecessor_refuses_its_continuation() {
        let mut scheduler = unspaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, false);
        let mut long = phrase_plan("e", l0, 2_000);
        long.interrupt_points_ms = vec![500, 2_000];
        scheduler.schedule_phrase_at(0, long, l0).expect("phrase 0");
        scheduler
            .schedule_at(
                100,
                other_event("urgent", Priority::HighPriorityInteraction, 300),
            )
            .expect("urgent preempts at 500");
        assert_eq!(
            scheduler.schedule_phrase_at(150, phrase_plan("e", l1, 400), l1),
            Err(Rejection::ContinuationBroken)
        );
    }

    #[test]
    fn phrase_started_tracks_queued_playing_and_ended_phrases() {
        let mut scheduler = spaced();
        let l0 = link(1, 0, false);
        let l1 = link(1, 1, true);
        scheduler
            .schedule_phrase_at(0, phrase_plan("e", l0, 1_000), l0)
            .expect("phrase 0");
        scheduler
            .schedule_phrase_at(10, phrase_plan("e", l1, 700), l1)
            .expect("phrase 1");
        assert_eq!(scheduler.phrase_started(1, 0), Some(true));
        assert_eq!(scheduler.phrase_started(1, 1), Some(false));
        assert_eq!(scheduler.phrase_started(1, 2), None);
        scheduler.advance_to(1_000);
        assert_eq!(
            scheduler.phrase_started(1, 0),
            Some(true),
            "ended counts as started"
        );
        assert_eq!(scheduler.phrase_started(1, 1), Some(true));
        scheduler.advance_to(5_000);
        assert_eq!(
            scheduler.phrase_started(1, 1),
            Some(true),
            "history still answers"
        );
    }

    #[test]
    fn a_phrase_link_serializes_only_when_present() {
        let mut scheduler = spaced();
        let mut plain = other_event("plain", Priority::Conversation, 100);
        plain.start_at_ms = 0;
        scheduler.schedule(plain).expect("plain");
        let plain = serde_json::to_string(&scheduler.items()[0]).expect("json");
        assert!(!plain.contains("phrase"), "{plain}");
        let l0 = link(3, 0, true);
        scheduler
            .schedule_phrase_at(5_000, phrase_plan("e", l0, 100), l0)
            .expect("phrase");
        let phrased =
            serde_json::to_string(scheduler.live_item_by_event("e").unwrap()).expect("json");
        assert!(
            phrased.contains(r#""phrase":{"response_id":3,"seq":0,"final_phrase":true}"#),
            "{phrased}"
        );
    }
}
