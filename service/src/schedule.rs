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
/// How often to check while `current` is behind or nothing is known yet.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long before the estimated boundary to stop estimating and watch the
/// slot instead.
pub const WATCH_WINDOW: Duration = Duration::from_secs(5);
/// Fastest slot poll while watching.
pub const MIN_WATCH_INTERVAL: Duration = Duration::from_millis(50);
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

    /// The first slot of the next epoch: exact, from the epoch schedule.
    pub fn next_epoch_slot(&self) -> u64 {
        self.absolute_slot.saturating_sub(self.slot_index) + self.slots_in_epoch
    }

    /// Estimated time until the next epoch begins.
    pub fn until_boundary(&self) -> Duration {
        self.slots(self.slots_in_epoch.saturating_sub(self.slot_index))
    }

    fn slots(&self, n: u64) -> Duration {
        self.slot_duration.saturating_mul(n.min(u32::MAX as u64) as u32)
    }
}

/// When to check next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    /// Sleep this long, then check.
    After(Duration),
    /// Watch the slot and check the moment it reaches this one.
    AtSlot(u64),
}

/// When to check next, given the last successful observation and how many
/// checks in a row have failed since.
///
/// Far from the boundary it sleeps half the estimated time left: each wake
/// measures the slot duration again, so the estimate sharpens as the error
/// it can carry shrinks, and an early boundary is still caught. Inside
/// [`WATCH_WINDOW`] the clock estimate is dropped for the exact slot.
pub fn next_wake(last: Option<&Observation>, consecutive_failures: u32) -> Wake {
    if consecutive_failures > 0 {
        let doublings = (consecutive_failures - 1).min(16);
        return Wake::After(FIRST_BACKOFF.saturating_mul(1 << doublings).min(MAX_BACKOFF));
    }
    let Some(last) = last.filter(|o| o.holds_epoch()) else { return Wake::After(POLL_INTERVAL) };
    let left = last.until_boundary();
    if left <= WATCH_WINDOW {
        Wake::AtSlot(last.next_epoch_slot())
    } else if left <= WATCH_WINDOW * 2 {
        Wake::After(left - WATCH_WINDOW)
    } else {
        Wake::After(left / 2)
    }
}

/// How long before the boundary to write the next epoch's predicted list.
/// Halving the sleep guarantees a check between this and half of it.
pub const PREPARE_WINDOW: Duration = Duration::from_secs(120);

/// The epoch to prepare now, if any: the next one, once per epoch
/// (`attempted` is the last epoch a prepare was tried for), inside
/// [`PREPARE_WINDOW`] but not so close that writing it would delay the
/// boundary watch, and only while `current` holds the clock epoch.
pub fn to_prepare(last: &Observation, attempted: Option<u64>) -> Option<u64> {
    let next = last.epoch + 1;
    let left = last.until_boundary();
    (last.holds_epoch() && left <= PREPARE_WINDOW && left > WATCH_WINDOW * 2 && attempted < Some(next))
        .then_some(next)
}

/// How often to read the slot while watching for the boundary: about twice
/// a slot.
pub fn watch_interval(slot_duration: Duration) -> Duration {
    (slot_duration / 2).max(MIN_WATCH_INTERVAL)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(current: Option<u64>, slot_index: u64) -> Observation {
        Observation { epoch: 10, current, balance: 1, slot_index, slots_in_epoch: 432_000, slot_duration: SLOT_DURATION, absolute_slot: 1 }
    }

    fn after(secs: u64) -> Wake {
        Wake::After(Duration::from_secs(secs))
    }

    #[test]
    fn the_boundary_slot_is_exact() {
        // 500 slots into an epoch that began at slot 1,000,000.
        let o = Observation { absolute_slot: 1_000_500, slot_index: 500, ..obs(Some(10), 500) };
        assert_eq!(o.next_epoch_slot(), 1_000_000 + 432_000);
    }

    #[test]
    fn sleeps_half_the_time_left() {
        // 431,000 slots of 400 ms left = 172,400 s: wake at half.
        assert_eq!(next_wake(Some(&obs(Some(10), 1_000)), 0), after(86_200));
        // 50 slots = 20 s left: half is 10 s.
        assert_eq!(next_wake(Some(&obs(Some(10), 432_000 - 50)), 0), after(10));
    }

    #[test]
    fn wakes_as_the_watch_window_opens() {
        // 20 slots = 8 s left: halving would undershoot the window; sleep to it.
        assert_eq!(next_wake(Some(&obs(Some(10), 432_000 - 20)), 0), after(3));
    }

    #[test]
    fn watches_the_slot_inside_the_window() {
        // 10 slots = 4 s left, in an epoch that began at slot 1,000,000.
        let o = Observation { absolute_slot: 1_431_990, ..obs(Some(10), 432_000 - 10) };
        assert_eq!(next_wake(Some(&o), 0), Wake::AtSlot(1_432_000));
    }

    #[test]
    fn polls_every_second_while_behind_or_unknown() {
        assert_eq!(next_wake(Some(&obs(Some(9), 3)), 0), after(1));
        assert_eq!(next_wake(Some(&obs(None, 3)), 0), after(1));
        assert_eq!(next_wake(None, 0), after(1));
    }

    #[test]
    fn the_watch_polls_about_twice_a_slot() {
        assert_eq!(watch_interval(Duration::from_millis(400)), Duration::from_millis(200));
        assert_eq!(watch_interval(Duration::from_millis(190)), Duration::from_millis(95));
        assert_eq!(watch_interval(Duration::from_millis(40)), Duration::from_millis(50));
    }

    #[test]
    fn prepares_the_next_epoch_once_inside_two_minutes() {
        let at = |slots_left: u64| obs(Some(10), 432_000 - slots_left); // 400 ms slots
        assert_eq!(to_prepare(&at(250), None), Some(11)); // 100 s left
        assert_eq!(to_prepare(&at(500), None), None); // 200 s left: too early
        assert_eq!(to_prepare(&at(250), Some(11)), None); // already tried this epoch
        assert_eq!(to_prepare(&at(250), Some(10)), Some(11)); // last epoch's try
        assert_eq!(to_prepare(&at(20), None), None); // 8 s left: would delay the watch
        assert_eq!(to_prepare(&obs(Some(9), 431_800), None), None); // behind: crank first
    }

    #[test]
    fn backoff_doubles_to_thirty_seconds() {
        let o = obs(Some(10), 1_000);
        let got: Vec<Wake> = (1..=7).map(|n| next_wake(Some(&o), n)).collect();
        assert_eq!(got, [after(1), after(2), after(4), after(8), after(16), after(30), after(30)]);
        assert_eq!(next_wake(Some(&o), u32::MAX), after(30));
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
        // 200 slots left = 38 s: half. 50 slots = 9.5 s: sleep to the window.
        assert_eq!(next_wake(Some(&edgenet(9_000 - 200)), 0), after(19));
        assert_eq!(next_wake(Some(&edgenet(9_000 - 50)), 0), Wake::After(Duration::from_millis(4_500)));
        // 8,900 slots = 1,691 s: half.
        assert_eq!(next_wake(Some(&edgenet(100)), 0), Wake::After(Duration::from_millis(845_500)));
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
