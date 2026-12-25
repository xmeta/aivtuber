//! Donations that arrive while an earlier one is still being thanked (#632).
//!
//! The generation runtime holds one reply at a time and a newer submission
//! replaces the active one, so two Super Chats in a row would lose the first
//! thank-you. Donations are therefore answered one at a time, in arrival order.
//! A donation still takes over from ordinary chat exactly as before; it only
//! waits for another donation, or for the operator to unmute.
//!
//! The queue is bounded by count and by logical waiting time, and every
//! donation that enters it ends in exactly one counted outcome. Nothing here
//! grants authority: a held event is revalidated by the content gate before it
//! is dispatched, and an operator stop empties the queue.

use crate::routing::RoutePlanner;
use crate::{AppError, ProductionApp};
use aivtuber_domain::{EventEnvelope, EventKind};
use aivtuber_runtime::DeferredRevalidation;
use std::collections::VecDeque;
use std::time::Instant;

/// Most donations that can wait; the newest is dropped and counted beyond it.
pub const DONATION_QUEUE_CAPACITY: usize = 16;
/// Longest logical wait before a thank-you would be too late to make sense.
pub const DONATION_MAX_WAIT_MS: u64 = 120_000;

/// Donation counters. `queued` equals the sum of `dispatched_after_wait`,
/// `expired`, `refused`, `cancelled` and `waiting`; `dropped_full` never waited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DonationMetrics {
    pub received: u64,
    pub queued: u64,
    pub dispatched_after_wait: u64,
    pub dropped_full: u64,
    pub expired: u64,
    pub refused: u64,
    pub cancelled: u64,
    pub waiting: usize,
}

impl DonationMetrics {
    /// Donations that ended without a reply attempt.
    pub fn lost(&self) -> u64 {
        self.dropped_full + self.expired + self.refused + self.cancelled
    }
}

#[derive(Debug, Default)]
pub(crate) struct DonationQueue {
    waiting: VecDeque<(EventEnvelope, u64)>,
    /// The donation dispatched last; it is busy while its reply is in flight.
    current: Option<String>,
    metrics: DonationMetrics,
}

impl DonationQueue {
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Operator stop: nothing queued before it may speak after it.
    pub(crate) fn cancel_all(&mut self) {
        self.metrics.cancelled += self.waiting.len() as u64;
        self.waiting.clear();
        self.current = None;
    }

    fn push(&mut self, event: EventEnvelope, at_ms: u64) {
        if self.waiting.len() >= DONATION_QUEUE_CAPACITY {
            self.metrics.dropped_full += 1;
            return;
        }
        self.metrics.queued += 1;
        self.waiting.push_back((event, at_ms));
    }

    fn expire(&mut self, now_ms: u64) {
        while self
            .waiting
            .front()
            .is_some_and(|(_, since)| now_ms.saturating_sub(*since) > DONATION_MAX_WAIT_MS)
        {
            self.waiting.pop_front();
            self.metrics.expired += 1;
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
            ..self.donations.metrics
        }
    }

    fn donation_must_wait(&self) -> bool {
        self.security.is_muted()
            || self
                .donations
                .current
                .as_deref()
                .is_some_and(|id| self.reply_in_flight(id))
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
        if self.donations.waiting() > 0 || self.donation_must_wait() {
            self.donations.push(event, at_ms);
            return None;
        }
        self.donations.current = Some(event.event_id.clone());
        Some(event)
    }

    /// Loop hook for the daemon: answer the oldest waiting donation once the
    /// reply to the previous one has ended. At most one per call. Call it after
    /// draining operator requests and before ordinary deferred chat.
    pub fn service_donations(&mut self, now_ms: u64, seed: u64) -> Result<(), AppError> {
        self.donations.expire(now_ms);
        if self.donations.waiting() == 0 || self.donation_must_wait() {
            return Ok(());
        }
        let Some((event, _)) = self.donations.waiting.pop_front() else {
            return Ok(());
        };
        if self.security.revalidate_deferred_content(&event) != DeferredRevalidation::Permitted {
            self.donations.metrics.refused += 1;
            return Ok(());
        }
        self.donations.metrics.dispatched_after_wait += 1;
        self.donations.current = Some(event.event_id.clone());
        self.dispatch_admitted_event(event, now_ms, seed, Instant::now())
            .map(|_| ())
    }
}
