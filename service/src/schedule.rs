//! Epoch timing and when to check next.

use std::time::Duration;

/// Estimated slot duration, to turn slots into wall time.
pub const SLOT_DURATION: Duration = Duration::from_millis(400);
/// Sleep between checks far from an epoch boundary.
pub const NORMAL_INTERVAL: Duration = Duration::from_secs(60);
/// Sleep between checks near a boundary, or while `current` is behind.
pub const FAST_INTERVAL: Duration = Duration::from_secs(5);
/// How long before the boundary checks speed up.
pub const FAST_WINDOW: Duration = Duration::from_secs(30);
/// First retry delay after a failed check; doubles up to [`MAX_BACKOFF`].
pub const FIRST_BACKOFF: Duration = Duration::from_secs(1);
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// What one successful check saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    /// Clock epoch, from `getEpochInfo`.
    pub epoch: u64,
    /// Epoch of the decoded `current` set; `None` if missing or undecodable.
    pub current: Option<u64>,
    /// Payer balance in lamports.
    pub balance: u64,
    /// Slot index within the epoch, from `getEpochInfo`.
    pub slot_index: u64,
    /// Slots in the epoch, from `getEpochInfo`.
    pub slots_in_epoch: u64,
}

fn slots(n: u64) -> Duration {
    SLOT_DURATION.saturating_mul(n.min(u32::MAX as u64) as u32)
}

impl Observation {
    /// `current` holds the clock epoch, or a later one (an RPC node behind
    /// the cluster reports an older clock epoch).
    pub fn holds_epoch(&self) -> bool {
        self.current >= Some(self.epoch)
    }

    /// Epochs `current` is behind the clock; 0 if it holds the epoch.
    pub fn lag(&self) -> u64 {
        self.epoch.saturating_sub(self.current.unwrap_or(0))
    }

    /// Estimated time since the epoch began.
    pub fn since_epoch_start(&self) -> Duration {
        slots(self.slot_index)
    }

    /// Estimated time until the next epoch begins.
    pub fn until_boundary(&self) -> Duration {
        slots(self.slots_in_epoch.saturating_sub(self.slot_index))
    }
}

/// How long to sleep before the next check, given the last successful
/// observation and how many checks in a row have failed since.
pub fn next_sleep(last: Option<&Observation>, consecutive_failures: u32) -> Duration {
    if consecutive_failures > 0 {
        let doublings = (consecutive_failures - 1).min(16);
        return FIRST_BACKOFF.saturating_mul(1 << doublings).min(MAX_BACKOFF);
    }
    let Some(last) = last else { return FAST_INTERVAL };
    if !last.holds_epoch() {
        return FAST_INTERVAL;
    }
    let left = last.until_boundary();
    if left <= FAST_WINDOW {
        return FAST_INTERVAL;
    }
    (left - FAST_WINDOW).clamp(FAST_INTERVAL, NORMAL_INTERVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(current: Option<u64>, slot_index: u64) -> Observation {
        Observation { epoch: 10, current, balance: 1, slot_index, slots_in_epoch: 432_000 }
    }

    #[test]
    fn normal_interval_far_from_the_boundary() {
        assert_eq!(next_sleep(Some(&obs(Some(10), 1_000)), 0), Duration::from_secs(60));
    }

    #[test]
    fn wakes_as_the_fast_window_opens() {
        // 200 slots left = 80 s: sleep 50 s, waking 30 s before the boundary.
        assert_eq!(next_sleep(Some(&obs(Some(10), 432_000 - 200)), 0), Duration::from_secs(50));
        // 80 slots left = 32 s: never below the fast interval.
        assert_eq!(next_sleep(Some(&obs(Some(10), 432_000 - 80)), 0), Duration::from_secs(5));
    }

    #[test]
    fn fast_inside_the_window_and_while_behind() {
        assert_eq!(next_sleep(Some(&obs(Some(10), 432_000 - 50)), 0), Duration::from_secs(5));
        assert_eq!(next_sleep(Some(&obs(Some(9), 3)), 0), Duration::from_secs(5));
        assert_eq!(next_sleep(Some(&obs(None, 3)), 0), Duration::from_secs(5));
        assert_eq!(next_sleep(None, 0), Duration::from_secs(5));
    }

    #[test]
    fn backoff_doubles_to_thirty_seconds() {
        let o = obs(Some(10), 1_000);
        let got: Vec<u64> = (1..=7).map(|n| next_sleep(Some(&o), n).as_secs()).collect();
        assert_eq!(got, [1, 2, 4, 8, 16, 30, 30]);
        assert_eq!(next_sleep(Some(&o), u32::MAX), Duration::from_secs(30));
    }

    #[test]
    fn current_ahead_of_clock_holds_with_zero_lag() {
        let o = Observation { epoch: 9, ..obs(Some(10), 5) };
        assert!(o.holds_epoch());
        assert_eq!(o.lag(), 0);
    }

    #[test]
    fn epoch_timing_from_slots() {
        let o = obs(None, 1_500);
        assert_eq!(o.since_epoch_start(), Duration::from_secs(600));
        assert_eq!(o.lag(), 10);
        assert!(!o.holds_epoch());
        assert_eq!(Observation { slot_index: 500_000, ..o }.until_boundary(), Duration::ZERO);
    }
}
