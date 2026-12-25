//! Donations that arrive while an earlier one is still being thanked (#632).
//!
//! The generation runtime holds one reply at a time and a newer submission
//! replaces the active one, so two Super Chats in a row would lose the first
//! thank-you. Donations are therefore answered one at a time, in arrival order.
//! A new donation still takes over from ordinary chat; it waits for another
//! donation, for the human floor and for a protected scene. An operator mute
//! lasts until the app restarts, so a muted donation waits and then expires,
//! counted.
//!
//! A thank-you can still be replaced before anything of it was heard (the
//! streamer spoke, the operator muted, or chat arrived without the burst lane).
//! Such a donation goes back to the front of the queue once.
//!
//! The queue is bounded by count and by logical waiting time, and every
//! received donation ends in exactly one counted outcome. Nothing here grants
//! authority: a held event is revalidated by the content gate before it is
//! dispatched, a viewer erase removes it and an operator stop empties the queue.

use crate::routing::RoutePlanner;
use crate::{AppError, ProductionApp};
use aivtuber_domain::{EventEnvelope, EventKind, Interruptibility};
use aivtuber_runtime::DeferredRevalidation;
use aivtuber_scheduler::PhraseLink;
use std::collections::VecDeque;
use std::time::Instant;

/// Most donations that can wait; the newest is dropped and counted beyond it.
/// One donation whose reply was replaced may sit in front of a full queue.
pub const DONATION_QUEUE_CAPACITY: usize = 16;
/// Longest logical wait before a thank-you would be too late to make sense.
pub const DONATION_MAX_WAIT_MS: u64 = 300_000;

/// Donation counters. `received` equals the sum of every outcome plus `waiting`
/// and `in_progress`; `queued` only says how many had to wait.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DonationMetrics {
    pub received: u64,
    pub queued: u64,
    /// A reply or a fallback reaction was scheduled.
    pub answered: u64,
    /// Dispatched, but nothing was scheduled (also after the one retry).
    pub unanswered: u64,
    /// Replies replaced before anything was heard and put back in the queue.
    pub retried: u64,
    pub dropped_full: u64,
    pub expired: u64,
    pub refused: u64,
    pub cancelled: u64,
    pub erased: u64,
    pub waiting: usize,
    pub in_progress: usize,
}

impl DonationMetrics {
    /// Donations that ended without any reaction.
    pub fn lost(&self) -> u64 {
        self.unanswered
            + self.dropped_full
            + self.expired
            + self.refused
            + self.cancelled
            + self.erased
    }
}

#[derive(Debug)]
struct Waiting {
    event: EventEnvelope,
    since_ms: u64,
    retried: bool,
}

/// The donation dispatched last.
#[derive(Debug)]
struct Current {
    event_id: String,
    /// `Some` until its outcome is known. The envelope is dropped with it.
    pending: Option<Waiting>,
}

#[derive(Debug, Default)]
pub(crate) struct DonationQueue {
    waiting: VecDeque<Waiting>,
    current: Option<Current>,
    metrics: DonationMetrics,
}

impl DonationQueue {
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.len()
    }

    pub(crate) fn in_progress(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| current.pending.is_some())
    }

    /// Operator stop: nothing received before it may speak after it.
    pub(crate) fn cancel_all(&mut self) {
        self.metrics.cancelled += self.waiting.len() as u64 + u64::from(self.in_progress());
        self.waiting.clear();
        self.current = None;
    }

    /// A viewer erased their data: nothing of theirs may dispatch later. A
    /// reply already being generated ends as chat does, but is not retried.
    pub(crate) fn erase_actor(&mut self, source: &str, actor: &str) {
        let theirs = |event: &EventEnvelope| {
            event.source == source && event.actor_id.as_deref() == Some(actor)
        };
        let before = self.waiting.len();
        self.waiting.retain(|item| !theirs(&item.event));
        self.metrics.erased += (before - self.waiting.len()) as u64;
        if let Some(pending) = self
            .current
            .as_mut()
            .and_then(|current| current.pending.as_mut())
            && theirs(&pending.event)
        {
            pending.retried = true;
        }
    }

    fn push(&mut self, event: EventEnvelope, at_ms: u64) {
        if self.waiting.len() >= DONATION_QUEUE_CAPACITY {
            self.metrics.dropped_full += 1;
            return;
        }
        self.metrics.queued += 1;
        self.waiting.push_back(Waiting {
            event,
            since_ms: at_ms,
            retried: false,
        });
    }

    fn start(&mut self, item: Waiting) {
        self.current = Some(Current {
            event_id: item.event.event_id.clone(),
            pending: Some(item),
        });
    }

    fn expire(&mut self, now_ms: u64) {
        while self
            .waiting
            .front()
            .is_some_and(|item| now_ms.saturating_sub(item.since_ms) > DONATION_MAX_WAIT_MS)
        {
            self.waiting.pop_front();
            self.metrics.expired += 1;
        }
    }

    /// Close the donation in progress if `event_id` is it.
    fn settle(&mut self, event_id: &str, answered: bool, may_retry: bool) {
        let Some(current) = self
            .current
            .as_mut()
            .filter(|current| current.event_id == event_id)
        else {
            return;
        };
        let Some(mut item) = current.pending.take() else {
            return;
        };
        if answered {
            self.metrics.answered += 1;
        } else if may_retry && !item.retried {
            item.retried = true;
            self.metrics.retried += 1;
            self.waiting.push_front(item);
        } else {
            self.metrics.unanswered += 1;
        }
    }
}

impl<R> ProductionApp<R>
where
    R: RoutePlanner,
{
    pub fn donation_metrics(&self) -> DonationMetrics {
        DonationMetrics {
            waiting: self.donations.waiting(),
            in_progress: usize::from(self.donations.in_progress()),
            ..self.donations.metrics
        }
    }

    fn donation_must_wait(&self, now_ms: u64) -> bool {
        self.security.is_muted()
            || self.donations.in_progress()
            || self
                .donations
                .current
                .as_ref()
                .is_some_and(|current| self.reply_in_flight(&current.event_id))
            || self.floor_holds_reply(now_ms)
            || self.scene.as_ref().is_some_and(|scene| {
                scene.scheduling_interruptibility(now_ms) == Interruptibility::Uninterruptible
            })
    }

    /// Take a donation that has to wait into the queue. Returns the event when
    /// it is not a donation or can be answered now.
    pub(crate) fn hold_donation(
        &mut self,
        event: EventEnvelope,
        at_ms: u64,
    ) -> Option<EventEnvelope> {
        if event.kind != EventKind::ChatDonation {
            return Some(event);
        }
        self.donations.metrics.received += 1;
        self.donations.expire(at_ms);
        if self.donations.waiting() > 0 || self.donation_must_wait(at_ms) {
            self.donations.push(event, at_ms);
            return None;
        }
        self.donations.start(Waiting {
            event: event.clone(),
            since_ms: at_ms,
            retried: false,
        });
        Some(event)
    }

    /// The generation for `event_id` ended. `spoken` says a phrase of it was
    /// committed. No-op unless it is the donation in progress.
    pub(crate) fn donation_generation_ended(&mut self, event_id: &str, spoken: bool) {
        // While muted at most a silent fallback played: not a thank-you.
        let answered = spoken || (self.donation_scheduled(event_id) && !self.security.is_muted());
        self.donations.settle(event_id, answered, true);
    }

    /// The dispatch of `event_id` ended without a generation in flight: the
    /// route was decided, so a retry would only repeat it.
    pub(crate) fn donation_dispatch_ended(&mut self, event_id: &str) {
        let answered = self.donation_scheduled(event_id);
        self.donations.settle(event_id, answered, false);
    }

    fn donation_scheduled(&self, event_id: &str) -> bool {
        self.performer
            .scheduler()
            .items()
            .iter()
            .any(|item| PhraseLink::root_event_id(&item.plan.event_id) == event_id)
    }

    /// Loop hook for the daemon: answer the oldest waiting donation once the
    /// performer is free. At most one per call. Call it after draining operator
    /// requests and before ordinary deferred chat.
    pub fn service_donations(&mut self, now_ms: u64, seed: u64) -> Result<(), AppError> {
        self.donations.expire(now_ms);
        // With the burst lane, chat waits for a waiting donation, so the queue
        // can let the current reply finish. Without it chat never yields, and
        // the donation takes over as a new one would. A retried one never does:
        // it would cut off the very reply that replaced it.
        let yields = self.chat_burst.is_some()
            || self
                .donations
                .waiting
                .front()
                .is_some_and(|item| item.retried);
        if self.donations.waiting() == 0
            || self.donation_must_wait(now_ms)
            || (yields && self.performer_busy_cause(now_ms).is_some())
        {
            return Ok(());
        }
        let Some(item) = self.donations.waiting.pop_front() else {
            return Ok(());
        };
        if self.security.revalidate_deferred_content(&item.event) != DeferredRevalidation::Permitted
        {
            self.donations.metrics.refused += 1;
            return Ok(());
        }
        let event = item.event.clone();
        self.donations.start(item);
        self.dispatch_admitted_event(event, now_ms, seed, Instant::now())
            .map(|_| ())
    }
}
