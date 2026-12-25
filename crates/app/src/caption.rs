//! Which speech the on-screen caption belongs to, on logical time.
//!
//! The caption follows the speech that actually started: the app shows the
//! display text when the audio reaches its logical start and asks this track,
//! every tick, whether it is time to take the text down.

/// How long the caption of a finished phrase stays, so that the last words can
/// be read and the gap before the next phrase does not blink.
pub(crate) const CAPTION_LINGER_MS: u64 = 1_500;

/// What became of the captioned speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Speech {
    Live,
    /// Spoken to its end.
    Finished,
    /// Stopped, interrupted or muted.
    Cut,
}

#[derive(Debug, Default)]
pub(crate) struct CaptionTrack {
    shown: Option<Shown>,
}

#[derive(Debug)]
struct Shown {
    generation: u64,
    clear_at_ms: Option<u64>,
}

impl CaptionTrack {
    pub fn started(&mut self, generation: u64) {
        self.shown = Some(Shown {
            generation,
            clear_at_ms: None,
        });
    }

    pub fn generation(&self) -> Option<u64> {
        self.shown.as_ref().map(|shown| shown.generation)
    }

    /// Forget the caption; whether one was shown.
    pub fn take(&mut self) -> bool {
        self.shown.take().is_some()
    }

    /// `true` exactly once per caption, when it has to come down.
    pub fn should_clear(&mut self, speech: Speech, now_ms: u64) -> bool {
        let Some(shown) = self.shown.as_mut() else {
            return false;
        };
        let due = match speech {
            Speech::Live => return false,
            Speech::Cut => now_ms,
            Speech::Finished => *shown
                .clear_at_ms
                .get_or_insert(now_ms.saturating_add(CAPTION_LINGER_MS)),
        };
        now_ms >= due && self.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_caption_lingers_and_clears_once() {
        let mut track = CaptionTrack::default();
        assert!(!track.should_clear(Speech::Finished, 0));
        track.started(7);
        assert!(!track.should_clear(Speech::Live, 900));
        assert!(!track.should_clear(Speech::Finished, 1_000));
        assert!(!track.should_clear(Speech::Finished, 2_499));
        assert!(track.should_clear(Speech::Finished, 2_500));
        assert!(!track.should_clear(Speech::Finished, 2_600));
    }

    #[test]
    fn a_cut_caption_clears_at_once_and_a_new_phrase_restarts_the_linger() {
        let mut track = CaptionTrack::default();
        track.started(1);
        assert!(!track.should_clear(Speech::Finished, 1_000));
        track.started(2);
        assert_eq!(track.generation(), Some(2));
        assert!(!track.should_clear(Speech::Live, 9_000));
        assert!(track.should_clear(Speech::Cut, 9_001));
        assert_eq!(track.generation(), None);
    }
}
