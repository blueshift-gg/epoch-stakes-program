//! Epoch timing and when to check next.

use std::time::Duration;

/// Slot duration to assume until the cluster's own is measured (from
/// `getRecentPerformanceSamples`). Networks differ: edgenet's slots are about
/// 190 ms.
pub const SLOT_DURATION: Duration = Duration::from_millis(400);
/// Bounds on a measured slot duration, against nonsense samples. A short
/// estimate stretches the grace period, so `/health` also bounds time into
/// the epoch by its own clock.
pub const MIN_SLOT_DURATION: Duration = Duration::from_millis(100);
pub const MAX_SLOT_DURATION: Duration = Duration::from_secs(1);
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
    /// The cluster's measured slot duration ([`SLOT_DURATION`] if unknown),
    /// to turn slots into wall time.
    pub slot_duration: Duration,
    /// The RPC node's slot, from `getEpochInfo`: it must keep advancing.
    pub absolute_slot: u64,
}

/// Average slot duration over performance samples of `(slots, seconds)`,
/// clamped to sane bounds; `None` if the samples hold no usable data.
pub fn slot_duration_from_samples(samples: impl IntoIterator<Item = (u64, u16)>) -> Option<Duration> {
    let (slots, secs) = samples
        .into_iter()
        .filter(|&(slots, secs)| slots > 0 && secs > 0)
        .fold((0u64, 0u64), |(n, t), (slots, secs)| (n.saturating_add(slots), t + secs as u64));
    if slots == 0 {
        return None;
    }
    let duration = Duration::from_secs(secs) / slots.min(u32::MAX as u64) as u32;
    Some(duration.clamp(MIN_SLOT_DURATION, MAX_SLOT_DURATION))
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
        self.slots(self.slot_index)
    }

    /// Estimated time until the next epoch begins.
    pub fn until_boundary(&self) -> Duration {
        self.slots(self.slots_in_epoch.saturating_sub(self.slot_index))
    }

    fn slots(&self, n: u64) -> Duration {
        self.slot_duration.saturating_mul(n.min(u32::MAX as u64) as u32)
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
        Observation { epoch: 10, current, balance: 1, slot_index, slots_in_epoch: 432_000, slot_duration: SLOT_DURATION, absolute_slot: 1 }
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

    /// Edgenet: 9,000-slot epochs of about 190 ms (about 28 minutes).
    fn edgenet(slot_index: u64) -> Observation {
        Observation {
            epoch: 337,
            current: Some(337),
            balance: 1,
            slot_index,
            slots_in_epoch: 9_000,
            slot_duration: Duration::from_millis(190),
            absolute_slot: 1,
        }
    }

    #[test]
    fn timing_uses_the_measured_slot_duration() {
        assert_eq!(edgenet(3_000).since_epoch_start(), Duration::from_secs(570));
        // 200 slots left = 38 s: sleep 8 s, waking 30 s before the boundary.
        assert_eq!(next_sleep(Some(&edgenet(9_000 - 200)), 0), Duration::from_secs(8));
        assert_eq!(next_sleep(Some(&edgenet(9_000 - 100)), 0), Duration::from_secs(5));
        assert_eq!(next_sleep(Some(&edgenet(100)), 0), Duration::from_secs(60));
    }

    #[test]
    fn slot_duration_from_performance_samples() {
        // Edgenet's samples: about 316 slots a minute.
        assert_eq!(slot_duration_from_samples([(317, 60), (315, 60), (316, 60)]), Some(Duration::from_secs(180) / 948));
        // Mainnet-like: 150 slots a minute = 400 ms.
        assert_eq!(slot_duration_from_samples([(150, 60)]), Some(Duration::from_millis(400)));
        // Nothing usable: the caller keeps its estimate.
        assert_eq!(slot_duration_from_samples([]), None);
        assert_eq!(slot_duration_from_samples([(0, 60), (10, 0)]), None);
        // Absurd values are clamped to 100 ms..1 s: a bad 20 ms sample must
        // not stretch the grace period five-fold.
        assert_eq!(slot_duration_from_samples([(3_000, 60)]), Some(Duration::from_millis(100)));
        assert_eq!(slot_duration_from_samples([(1, 60)]), Some(Duration::from_secs(1)));
    }
}
