//! A bounded view of what the microphone recently heard, for the local
//! operation panel (issue #571). It shows the operator each final transcript
//! next to the reply it produced, so a reply that came from a misrecognition
//! is visible.
//!
//! Display only, like [`crate::RecentReplies`]: fixed capacity, fixed
//! per-entry size, newest last, never logged and never read back into any
//! decision. The text is what the speech engine reported; it gives no
//! authority and does not change how a final is trusted or routed.

use serde::Serialize;
use std::collections::VecDeque;

/// Turns kept. Small on purpose: the panel shows a conversation tail.
pub const VOICE_TURN_CAPACITY: usize = 16;
/// Characters kept per transcript; longer text is cut and marked. Finals the
/// conversation route accepts are at most 400 characters, so only a refused
/// over-long final is ever cut.
pub const VOICE_TURN_MAX_CHARS: usize = 400;

/// What became of a final transcript. Serialized as a short snake_case code;
/// the panel page owns the wording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceTurnStatus {
    /// Admitted; a reply, if any, is recorded under the turn's event id.
    Heard,
    /// The runtime refused it (ingress policy, rate limit, queue bound).
    Refused,
    /// It was admitted but routing failed.
    Failed,
    /// Longer than the conversation bound, dropped whole.
    TooLong,
    /// Started while the performer's own audio played (half duplex).
    Echo,
    /// Waited for the floor until it was too old to answer.
    Expired,
    /// Pushed out of the floor's waiting queue by newer speech.
    Overflow,
    /// Discarded because voice input was turned off.
    Discarded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceTurn {
    /// Strictly increasing per run.
    pub seq: u64,
    /// The `speech.input` event id replies are recorded under; `None` for a
    /// transcript that never became an event.
    pub event_id: Option<String>,
    pub text: String,
    pub status: VoiceTurnStatus,
}

#[derive(Debug, Default)]
pub struct VoiceTurns {
    items: VecDeque<VoiceTurn>,
    next_seq: u64,
}

impl VoiceTurns {
    pub fn record(&mut self, event_id: Option<&str>, text: &str, status: VoiceTurnStatus) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        if self.items.len() == VOICE_TURN_CAPACITY {
            self.items.pop_front();
        }
        self.next_seq += 1;
        let mut shown: String = text.chars().take(VOICE_TURN_MAX_CHARS).collect();
        if text.chars().count() > VOICE_TURN_MAX_CHARS {
            shown.push('…');
        }
        self.items.push_back(VoiceTurn {
            seq: self.next_seq,
            event_id: event_id.map(|id| id.chars().take(96).collect()),
            text: shown,
            status,
        });
    }

    pub fn items(&self) -> impl ExactSizeIterator<Item = &VoiceTurn> {
        self.items.iter()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_bounded_in_count_and_text() {
        let mut turns = VoiceTurns::default();
        for n in 0..(VOICE_TURN_CAPACITY + 5) {
            turns.record(
                Some(&format!("evt-{n}")),
                "こんにちは",
                VoiceTurnStatus::Heard,
            );
        }
        assert_eq!(turns.len(), VOICE_TURN_CAPACITY);
        assert_eq!(turns.items().next().unwrap().seq, 6, "oldest overwritten");
        let long = "あ".repeat(VOICE_TURN_MAX_CHARS + 10);
        turns.record(None, &long, VoiceTurnStatus::TooLong);
        let last = turns.items().last().unwrap();
        assert_eq!(last.text.chars().count(), VOICE_TURN_MAX_CHARS + 1);
        assert!(last.text.ends_with('…'));
        assert_eq!(last.event_id, None);
    }

    #[test]
    fn blank_text_is_not_recorded() {
        let mut turns = VoiceTurns::default();
        turns.record(None, "  \n ", VoiceTurnStatus::Heard);
        assert!(turns.is_empty());
    }

    #[test]
    fn a_status_serializes_as_a_short_code() {
        let mut turns = VoiceTurns::default();
        turns.record(Some("evt-1"), "a", VoiceTurnStatus::TooLong);
        let json = serde_json::to_string(turns.items().next().unwrap()).unwrap();
        assert!(json.contains("\"status\":\"too_long\""), "{json}");
    }
}
