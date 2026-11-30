//! The Host clock (SPEC-03 §9.12; P8). Journal time follows the Host's
//! monotonic clock — one [`Command::AdvanceTime`](lattice_tx::Command::AdvanceTime)
//! per timer-wheel tick (`engine.timer_wheel_tick_ms`). Wall-clock never
//! enters: `to_us` is "journal time at the clock's origin + monotonic
//! elapsed" (ARCHITECTURE §12.1), so a reopen — whose journal time is
//! restored from the journal — continues where it stopped and never moves
//! back. The Host loop (T-319) asks [`JournalClock::next_tick`] and submits
//! what it returns.

use std::fmt;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockError {
    /// A zero tick would spin the Host loop; the config clamps the tick to
    /// ≥ 1 ms, so this can only be a programming error in the caller.
    ZeroTick,
}

impl fmt::Display for ClockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroTick => f.write_str("the journal clock tick must be at least 1 ms"),
        }
    }
}

impl std::error::Error for ClockError {}

/// Derives the next `ADVANCE_TIME {to_us}` from the monotonic clock.
#[derive(Debug)]
pub struct JournalClock {
    origin: Instant,
    /// Journal time at `origin` — the restored time after a reopen.
    start_us: u64,
    interval: Duration,
    /// Monotonic elapsed time at which the next tick is due.
    next_due: Duration,
}

impl JournalClock {
    /// A clock over a database whose journal time is `logical_us` now
    /// (`Kernel::logical_us`), ticking every `tick_ms`.
    pub fn new(logical_us: u64, tick_ms: u64) -> Result<Self, ClockError> {
        if tick_ms == 0 {
            return Err(ClockError::ZeroTick);
        }
        let interval = Duration::from_millis(tick_ms);
        Ok(Self {
            origin: Instant::now(),
            start_us: logical_us,
            interval,
            next_due: interval,
        })
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Journal time right now, in µs.
    pub fn now_us(&self) -> u64 {
        self.start_us
            .saturating_add(elapsed_us(self.origin.elapsed()))
    }

    /// Take the next tick once the interval has elapsed — then a full
    /// interval of quiet, whatever the stall before it (one unit per tick,
    /// never a burst after a pause).
    pub fn next_tick(&mut self) -> Option<u64> {
        let elapsed = self.origin.elapsed();
        if elapsed < self.next_due {
            return None;
        }
        self.next_due = elapsed + self.interval;
        Some(self.now_us())
    }
}

/// Elapsed µs; saturates (584 000 years of monotonic time).
fn elapsed_us(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zero_tick_is_refused() {
        assert_eq!(JournalClock::new(0, 0).err(), Some(ClockError::ZeroTick));
        assert!(JournalClock::new(0, 1).is_ok());
    }

    #[test]
    fn time_starts_at_the_restored_journal_time() {
        let clock = JournalClock::new(7_500_000, 1).expect("clock");
        assert!(clock.now_us() >= 7_500_000, "never below the restored time");
        assert!(clock.now_us() < 7_600_000, "and barely past it");
        assert_eq!(clock.interval(), Duration::from_millis(1));
    }
}
