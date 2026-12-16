//! Visual-only latency masking while a reply is generated (issue #82, slice S1).
//!
//! When a chat or operator reply has been handed to Thinking and no phrase has
//! started after [`DEFAULT_THRESHOLD_MS`], the avatar looks away once, as
//! people do while they think. Nothing is spoken, nothing is scheduled, and the
//! reply is never delayed by it.
//!
//! # Why a gaze, not an expression
//!
//! The renderer keeps one active expression and the reply itself sets one, so a
//! thinking expression could be overridden or could override the reply's. Gaze
//! is a separate channel that every generated reply resets to the camera when
//! it starts, so the cue can never leave a stale face behind: restoring it is
//! one `camera` gaze command, and a reply that starts first overwrites it
//! anyway. The `away` target is part of the existing avatar command vocabulary
//! and the local renderer already draws it; an output without a suitable gaze
//! (VTube Studio without the hotkey) simply does nothing.
//!
//! # Why this is not a scheduler item
//!
//! Like [`crate::face_settle`] and [`crate::deferred_ack`], the cue is a
//! host-direct `avatar.execute()` (ADR-0006, precedent `reset_avatar_neutral`).
//! A scheduled item would be charged against `min_reaction_spacing_ms`, move
//! `last_terminal_at` and the asset cooldown, and so delay the very reply it
//! masks. It never marks the source event as answered and never touches the
//! audio path.
//!
//! # The machine
//!
//! `ThinkingCue` is pure: the composition loop reports what it can see (which
//! generation is live, whether its first phrase started, whether the performer
//! is busy, whether output is muted) each tick in logical milliseconds and gets
//! back at most one avatar action to execute. One reply has one life:
//! `Waiting` until the threshold, `Visible` once the cue is shown, then gone.
//! There is no second cue for the same reply.
//!
//! Endings of a visible cue, each restoring the gaze (except a reset, which
//! already neutralised the avatar): first phrase, the generation is no longer
//! live (finished, failed, cancelled, timed out, superseded by a newer
//! dispatch), the performer started something else, and the hold cap. An
//! operator stop, mute or barge-in reset calls [`ThinkingCue::clear`].
//!
//! State is one optional record and a handful of counters: bounded by
//! construction.

use serde::{Deserialize, Serialize};

/// How long a reply may be in Thinking with nothing started before the cue
/// shows. Below the recorded median first-phrase latency (#82 eval-a1, direct:
/// p50 1577 ms, p95 2140 ms), so the cue covers the ordinary wait for a
/// generated reply, while an almost immediate or cached one shows nothing. The
/// renderer eases the gaze, so a short cue reads as a glance.
pub const DEFAULT_THRESHOLD_MS: u64 = 900;
/// Smallest accepted threshold: below it the cue would fire on normal replies.
pub const MIN_THRESHOLD_MS: u64 = 500;
/// Largest accepted threshold.
pub const MAX_THRESHOLD_MS: u64 = 10_000;
/// The cue never holds longer than this, whatever the generation does. The
/// interaction deadline (30 s by default) normally ends the generation first.
pub const MAX_HOLD_MS: u64 = 20_000;

/// The gaze target the cue plays. Code-owned: nothing a viewer or a model
/// writes can name another one.
pub const CUE_GAZE: &str = "away";
/// The gaze the avatar returns to when the cue ends.
pub const REST_GAZE: &str = "camera";

/// Whether `ms` is an acceptable threshold.
pub fn threshold_in_bounds(ms: u64) -> bool {
    (MIN_THRESHOLD_MS..=MAX_THRESHOLD_MS).contains(&ms)
}

/// The one avatar action a tick may owe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueAction {
    /// Look away: a `Gaze` to [`CUE_GAZE`].
    Show,
    /// Look back: a `Gaze` to [`REST_GAZE`].
    Restore,
}

impl CueAction {
    pub fn gaze_target(self) -> &'static str {
        match self {
            Self::Show => CUE_GAZE,
            Self::Restore => REST_GAZE,
        }
    }
}

/// What the composition loop sees at this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CueView {
    /// The generation that is live now, if any.
    pub live_generation: Option<u64>,
    /// The tracked generation has committed (or refused) its first phrase.
    pub first_phrase_started: bool,
    /// Something is queued or playing, or a spoken reply is still committing.
    pub performer_busy: bool,
    /// The operator mute is latched.
    pub muted: bool,
}

/// Text-free counters, fixed names (the operator status and support bundle).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThinkingCueStatus {
    /// Replies that were tracked (non-initiative, dispatched to Thinking).
    pub replies: u64,
    /// Cues shown. Never more than `replies`.
    pub shown: u64,
    /// Replies that ended before the threshold, so no cue was shown.
    pub not_needed: u64,
    pub ended_first_phrase: u64,
    pub ended_generation_over: u64,
    pub ended_superseded: u64,
    pub ended_preempted: u64,
    pub ended_reset: u64,
    pub ended_hold_cap: u64,
    /// The avatar output refused the cue or its restore.
    pub output_failed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Waiting,
    Visible {
        since_ms: u64,
    },
    /// The cue already ended for this reply (hold cap); never shown again.
    Spent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tracked {
    generation_id: u64,
    dispatched_at_ms: u64,
    phase: Phase,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThinkingCue {
    threshold_ms: u64,
    tracked: Option<Tracked>,
    status: ThinkingCueStatus,
}

impl ThinkingCue {
    /// `threshold_ms` must satisfy [`threshold_in_bounds`]; the caller
    /// validates configuration, so an out-of-range value is clamped here
    /// rather than trusted.
    pub fn new(threshold_ms: u64) -> Self {
        Self {
            threshold_ms: threshold_ms.clamp(MIN_THRESHOLD_MS, MAX_THRESHOLD_MS),
            tracked: None,
            status: ThinkingCueStatus::default(),
        }
    }

    #[cfg(test)]
    pub fn threshold_ms(&self) -> u64 {
        self.threshold_ms
    }

    pub fn status(&self) -> ThinkingCueStatus {
        self.status
    }

    /// The generation being tracked, if any.
    pub fn tracked_generation(&self) -> Option<u64> {
        self.tracked.map(|tracked| tracked.generation_id)
    }

    /// Whether a cue is on screen now.
    #[cfg(test)]
    pub fn is_visible(&self) -> bool {
        matches!(
            self.tracked,
            Some(Tracked {
                phase: Phase::Visible { .. },
                ..
            })
        )
    }

    /// A reply was dispatched to Thinking at logical `at_ms`. Returns the
    /// restore a still-visible cue of an older reply owes, because the new
    /// dispatch supersedes it.
    pub fn begin(&mut self, generation_id: u64, at_ms: u64) -> Option<CueAction> {
        let owed = self.finish_tracked(End::Superseded);
        self.status.replies += 1;
        self.tracked = Some(Tracked {
            generation_id,
            dispatched_at_ms: at_ms,
            phase: Phase::Waiting,
        });
        owed
    }

    /// Advance to logical `now_ms`. Returns the avatar action to execute now.
    pub fn observe(&mut self, now_ms: u64, view: CueView) -> Option<CueAction> {
        let tracked = self.tracked?;
        if view.muted {
            // Mute latches a neutral avatar; nothing is sent to it.
            self.finish_tracked(End::Reset);
            return None;
        }
        if view.live_generation != Some(tracked.generation_id) {
            return self.finish_tracked(End::GenerationOver);
        }
        if view.first_phrase_started {
            return self.finish_tracked(End::FirstPhrase);
        }
        match tracked.phase {
            Phase::Waiting => {
                let waited = now_ms.saturating_sub(tracked.dispatched_at_ms);
                // A busy performer is not silent: the viewer is not waiting on
                // nothing, so the cue holds back until it is idle.
                if waited >= self.threshold_ms && !view.performer_busy {
                    self.tracked = Some(Tracked {
                        phase: Phase::Visible { since_ms: now_ms },
                        ..tracked
                    });
                    self.status.shown += 1;
                    return Some(CueAction::Show);
                }
                None
            }
            Phase::Visible { since_ms } => {
                if view.performer_busy {
                    return self.finish_tracked(End::Preempted);
                }
                if now_ms.saturating_sub(since_ms) >= MAX_HOLD_MS {
                    self.status.ended_hold_cap += 1;
                    self.tracked = Some(Tracked {
                        phase: Phase::Spent,
                        ..tracked
                    });
                    return Some(CueAction::Restore);
                }
                None
            }
            Phase::Spent => None,
        }
    }

    /// The avatar was reset to neutral (operator stop, mute, barge-in): a
    /// visible cue is over without any further command.
    pub fn clear(&mut self) {
        self.finish_tracked(End::Reset);
    }

    /// The output refused the `Show`: nothing is on screen to restore.
    pub fn show_failed(&mut self) {
        self.status.output_failed += 1;
        if let Some(tracked) = self.tracked.as_mut()
            && matches!(tracked.phase, Phase::Visible { .. })
        {
            tracked.phase = Phase::Spent;
        }
    }

    /// The output refused a restore (counted; the next reply resets the gaze).
    pub fn restore_failed(&mut self) {
        self.status.output_failed += 1;
    }

    fn finish_tracked(&mut self, end: End) -> Option<CueAction> {
        let tracked = self.tracked.take()?;
        let was_visible = matches!(tracked.phase, Phase::Visible { .. });
        match tracked.phase {
            Phase::Waiting => self.status.not_needed += 1,
            Phase::Spent => {}
            Phase::Visible { .. } => match end {
                End::FirstPhrase => self.status.ended_first_phrase += 1,
                End::GenerationOver => self.status.ended_generation_over += 1,
                End::Superseded => self.status.ended_superseded += 1,
                End::Preempted => self.status.ended_preempted += 1,
                End::Reset => self.status.ended_reset += 1,
            },
        }
        (was_visible && end != End::Reset).then_some(CueAction::Restore)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    FirstPhrase,
    GenerationOver,
    Superseded,
    Preempted,
    Reset,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(live: Option<u64>) -> CueView {
        CueView {
            live_generation: live,
            first_phrase_started: false,
            performer_busy: false,
            muted: false,
        }
    }

    fn cue() -> ThinkingCue {
        ThinkingCue::new(DEFAULT_THRESHOLD_MS)
    }

    #[test]
    fn a_reply_faster_than_the_threshold_shows_no_cue() {
        let mut cue = cue();
        assert_eq!(cue.begin(1, 1_000), None);
        assert_eq!(
            cue.observe(1_000 + DEFAULT_THRESHOLD_MS - 1, view(Some(1))),
            None
        );
        // The first phrase arrives just in time.
        let started = CueView {
            first_phrase_started: true,
            ..view(Some(1))
        };
        assert_eq!(cue.observe(1_000 + DEFAULT_THRESHOLD_MS - 1, started), None);
        let status = cue.status();
        assert_eq!((status.replies, status.shown, status.not_needed), (1, 0, 1));
        assert!(!cue.is_visible());
    }

    #[test]
    fn the_cue_shows_once_at_the_threshold_and_never_again_for_the_reply() {
        let mut cue = cue();
        cue.begin(1, 0);
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1))),
            Some(CueAction::Show)
        );
        for now in [DEFAULT_THRESHOLD_MS + 1, DEFAULT_THRESHOLD_MS + 5_000] {
            assert_eq!(cue.observe(now, view(Some(1))), None);
        }
        assert_eq!(cue.status().shown, 1);
        assert!(cue.is_visible());
    }

    #[test]
    fn the_first_phrase_ends_a_visible_cue_with_a_restore() {
        let mut cue = cue();
        cue.begin(1, 0);
        cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1)));
        let started = CueView {
            first_phrase_started: true,
            ..view(Some(1))
        };
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + 300, started),
            Some(CueAction::Restore)
        );
        assert_eq!(cue.status().ended_first_phrase, 1);
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS + 400, started), None);
    }

    #[test]
    fn a_generation_that_is_no_longer_live_ends_the_cue() {
        // Finished, failed, cancelled and timed out all look the same here:
        // the generation left the live slot.
        for live in [None, Some(2)] {
            let mut cue = cue();
            cue.begin(1, 0);
            cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1)));
            assert_eq!(
                cue.observe(DEFAULT_THRESHOLD_MS + 10, view(live)),
                Some(CueAction::Restore),
                "{live:?}"
            );
            assert_eq!(cue.status().ended_generation_over, 1);
        }
    }

    #[test]
    fn a_newer_dispatch_restores_the_older_visible_cue_and_starts_fresh() {
        let mut cue = cue();
        cue.begin(1, 0);
        cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1)));
        assert_eq!(cue.begin(2, 3_000), Some(CueAction::Restore));
        assert_eq!(cue.status().ended_superseded, 1);
        // The new reply gets its own threshold from its own dispatch time.
        assert_eq!(
            cue.observe(3_000 + DEFAULT_THRESHOLD_MS - 1, view(Some(2))),
            None
        );
        assert_eq!(
            cue.observe(3_000 + DEFAULT_THRESHOLD_MS, view(Some(2))),
            Some(CueAction::Show)
        );
        assert_eq!(cue.status().shown, 2);
    }

    #[test]
    fn a_reset_clears_a_visible_cue_without_a_command() {
        let mut cue = cue();
        cue.begin(1, 0);
        cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1)));
        cue.clear();
        assert!(!cue.is_visible());
        assert_eq!(cue.status().ended_reset, 1);
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS + 10, view(Some(1))), None);
    }

    #[test]
    fn mute_ends_the_cue_without_a_command_and_blocks_a_new_one() {
        let mut cue = cue();
        cue.begin(1, 0);
        let muted = CueView {
            muted: true,
            ..view(Some(1))
        };
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS, muted), None);
        assert_eq!(cue.status().shown, 0);
        assert_eq!(cue.status().not_needed, 1);

        cue.begin(2, 0);
        cue.observe(DEFAULT_THRESHOLD_MS, view(Some(2)));
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS + 1, muted), None);
        assert_eq!(cue.status().ended_reset, 1);
    }

    #[test]
    fn a_busy_performer_holds_the_cue_back_and_preempts_a_visible_one() {
        let mut cue = cue();
        cue.begin(1, 0);
        let busy = CueView {
            performer_busy: true,
            ..view(Some(1))
        };
        // Past the threshold but speaking: the viewer is not waiting on nothing.
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS + 500, busy), None);
        assert_eq!(cue.status().shown, 0);
        // Idle now: the cue shows.
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + 600, view(Some(1))),
            Some(CueAction::Show)
        );
        // Something else starts: the cue yields.
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + 700, busy),
            Some(CueAction::Restore)
        );
        assert_eq!(cue.status().ended_preempted, 1);
    }

    #[test]
    fn the_hold_cap_restores_once_and_does_not_show_again() {
        let mut cue = cue();
        cue.begin(1, 0);
        cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1)));
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + MAX_HOLD_MS, view(Some(1))),
            Some(CueAction::Restore)
        );
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + MAX_HOLD_MS + 10, view(Some(1))),
            None
        );
        let status = cue.status();
        assert_eq!((status.shown, status.ended_hold_cap), (1, 1));
        // The generation ending later owes nothing and is not double counted.
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS + MAX_HOLD_MS + 20, view(None)),
            None
        );
        assert_eq!(cue.status().ended_generation_over, 0);
    }

    #[test]
    fn a_refused_show_leaves_nothing_to_restore() {
        let mut cue = cue();
        cue.begin(1, 0);
        assert_eq!(
            cue.observe(DEFAULT_THRESHOLD_MS, view(Some(1))),
            Some(CueAction::Show)
        );
        cue.show_failed();
        assert!(!cue.is_visible());
        assert_eq!(cue.observe(DEFAULT_THRESHOLD_MS + 10, view(None)), None);
        assert_eq!(cue.status().output_failed, 1);
    }

    #[test]
    fn time_never_runs_backwards_into_a_panic() {
        let mut cue = cue();
        cue.begin(1, 10_000);
        assert_eq!(cue.observe(0, view(Some(1))), None);
    }

    #[test]
    fn the_threshold_is_bounded() {
        assert_eq!(ThinkingCue::new(0).threshold_ms(), MIN_THRESHOLD_MS);
        assert_eq!(ThinkingCue::new(u64::MAX).threshold_ms(), MAX_THRESHOLD_MS);
        assert!(threshold_in_bounds(DEFAULT_THRESHOLD_MS));
        assert!(!threshold_in_bounds(MIN_THRESHOLD_MS - 1));
        assert!(!threshold_in_bounds(MAX_THRESHOLD_MS + 1));
    }

    #[test]
    fn the_cue_and_its_restore_name_known_gaze_targets() {
        assert_eq!(CueAction::Show.gaze_target(), "away");
        assert_eq!(CueAction::Restore.gaze_target(), "camera");
    }
}
