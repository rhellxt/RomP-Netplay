//! Decides when a Guest asks the Host for a new WebRTC connection, and when it gives up.

use std::time::{Duration, Instant};

/// The Host sends its offer by itself when a Guest joins; this is how long to wait for it.
const FIRST_OFFER: Duration = Duration::from_millis(2500);
/// Time for one attempt to connect before asking for another.
const ATTEMPT: Duration = Duration::from_secs(12);
const MAX_ATTEMPTS: u32 = 4;
/// WebRTC reports a lost connection after 5 s without packets and often recovers by itself, so it
/// gets this long before being replaced.
const RECOVERY: Duration = Duration::from_secs(6);
/// Extra time to recover when the Host can't be asked for a new connection.
const LAST_CHANCE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkAction {
    /// Keep waiting; there is a new deadline.
    Wait,
    /// Ask the Host for a new offer.
    Request,
    /// The connection isn't coming back.
    GiveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Down,
    Up,
    /// Was up, and may recover by itself.
    Shaky,
}

#[derive(Debug)]
pub(crate) struct LinkWatch {
    state: State,
    attempts: u32,
    waited_more: bool,
    deadline: Option<Instant>,
}

impl LinkWatch {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            state: State::Down,
            attempts: 0,
            waited_more: false,
            deadline: Some(now + FIRST_OFFER),
        }
    }

    pub(crate) fn is_up(&self) -> bool {
        self.state == State::Up
    }

    /// Up, or lost so recently that it may come back by itself.
    pub(crate) fn may_live(&self) -> bool {
        self.state != State::Down
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// An offer arrived and is being answered.
    pub(crate) fn offered(&mut self, now: Instant) {
        self.state = State::Down;
        self.deadline = Some(now + ATTEMPT);
    }

    pub(crate) fn connected(&mut self) {
        self.state = State::Up;
        self.attempts = 0;
        self.waited_more = false;
        self.deadline = None;
    }

    /// Packets stopped arriving.
    pub(crate) fn disconnected(&mut self, now: Instant) {
        if self.state == State::Up {
            self.state = State::Shaky;
            self.deadline = Some(now + RECOVERY);
        }
    }

    /// This connection is over; only a new one can work.
    pub(crate) fn failed(&mut self, now: Instant) {
        self.state = State::Down;
        self.deadline = Some(now);
    }

    /// Call when the deadline passes. `can_ask` is whether the Host can still be reached via RomM.
    pub(crate) fn expired(&mut self, now: Instant, can_ask: bool) -> LinkAction {
        if can_ask && self.attempts < MAX_ATTEMPTS {
            self.attempts += 1;
            self.deadline = Some(now + ATTEMPT);
            return LinkAction::Request;
        }
        if !can_ask && self.state == State::Shaky && !self.waited_more {
            self.waited_more = true;
            self.deadline = Some(now + LAST_CHANCE);
            return LinkAction::Wait;
        }
        self.deadline = None;
        LinkAction::GiveUp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_network_drop_changes_nothing() {
        let now = Instant::now();
        let mut link = LinkWatch::new(now);
        link.offered(now);
        link.connected();
        link.disconnected(now);
        assert!(link.may_live() && !link.is_up());
        assert_eq!(link.deadline(), Some(now + RECOVERY));
        link.connected();
        assert!(link.is_up() && link.deadline().is_none());
    }

    #[test]
    fn a_failed_connection_is_replaced_a_few_times_and_then_given_up() {
        let now = Instant::now();
        let mut link = LinkWatch::new(now);
        for _ in 0..MAX_ATTEMPTS {
            assert_eq!(link.expired(now, true), LinkAction::Request);
            link.offered(now);
            link.failed(now);
            assert_eq!(link.deadline(), Some(now));
        }
        assert_eq!(link.expired(now, true), LinkAction::GiveUp);
    }

    #[test]
    fn connecting_gives_the_attempts_back() {
        let now = Instant::now();
        let mut link = LinkWatch::new(now);
        for _ in 0..MAX_ATTEMPTS * 3 {
            link.failed(now);
            assert_eq!(link.expired(now, true), LinkAction::Request);
            link.connected();
        }
    }

    #[test]
    fn without_romm_it_only_waits_for_a_recovery() {
        let now = Instant::now();
        let mut link = LinkWatch::new(now);
        link.connected();
        link.disconnected(now);
        assert_eq!(link.expired(now, false), LinkAction::Wait);
        assert_eq!(link.expired(now, false), LinkAction::GiveUp);
        link.connected();
        link.failed(now);
        assert_eq!(link.expired(now, false), LinkAction::GiveUp);
    }
}
