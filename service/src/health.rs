//! `/health`: green only when the thing it watches is working.
//!
//! Green needs a fresh successful check, and `current` on the clock epoch (or
//! the epoch younger than [`GRACE`]), and the payer funded. Fresh means less
//! than [`FRESHNESS`] old, or the loop's planned next check is less than
//! [`FRESHNESS`] overdue: far from a boundary it sleeps for hours on purpose.
//! One failed check inside the window stays green while retries run;
//! [`FRESHNESS`] without a success turns it red with the last error.

use {
    crate::schedule::Observation,
    serde_json::json,
    std::time::{Duration, Instant},
};

/// How old the last successful check, or how overdue the planned next one,
/// may be.
pub const FRESHNESS: Duration = Duration::from_secs(180);
/// How long into an epoch `current` may still be behind. The crank watches
/// for the boundary slot and rolls within seconds.
pub const GRACE: Duration = Duration::from_secs(60);
/// How long the RPC node's slot may stand still before a check fails.
pub const STUCK_AFTER: Duration = Duration::from_secs(60);

/// What the loop has seen, shared with the HTTP server.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// When the last check finished, successful or not.
    pub last_check_at: Option<Instant>,
    /// The last check's error, if it failed.
    pub last_error: Option<String>,
    /// The last successful check's observation.
    pub observation: Option<Observation>,
    /// When that observation was made.
    pub observed_at: Option<Instant>,
    /// When the loop plans to check next.
    pub next_check_at: Option<Instant>,
    pub consecutive_failures: u32,
    /// How long the last crank took.
    pub crank_duration: Option<Duration>,
    /// The highest slot seen, and when it was first seen.
    pub slot_seen: Option<(u64, Instant)>,
    /// The latest clock epoch seen, and when this process first saw it.
    pub epoch_seen: Option<(u64, Instant)>,
}

impl Status {
    /// Whether the RPC node's slot is still advancing: an error once it has
    /// stood still (or gone back, on a lagging node) for [`STUCK_AFTER`].
    pub fn slot_progress(&mut self, slot: u64, now: Instant) -> Result<(), String> {
        match self.slot_seen {
            Some((seen, since)) if slot <= seen => {
                let still = now.saturating_duration_since(since);
                if still >= STUCK_AFTER {
                    return Err(format!("RPC is stuck: slot {seen} has not advanced for {} s", still.as_secs()));
                }
            }
            _ => self.slot_seen = Some((slot, now)),
        }
        Ok(())
    }

    pub fn record_success(&mut self, observation: Observation, now: Instant) {
        if self.epoch_seen.is_none_or(|(epoch, _)| observation.epoch > epoch) {
            self.epoch_seen = Some((observation.epoch, now));
        }
        self.last_check_at = Some(now);
        self.observation = Some(observation);
        self.observed_at = Some(now);
        self.last_error = None;
        self.consecutive_failures = 0;
    }

    /// Keeps the last observation: it is still the best known state.
    pub fn record_failure(&mut self, error: String, now: Instant) {
        self.last_check_at = Some(now);
        self.last_error = Some(error);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Health {
    pub code: u16,
    pub body: serde_json::Value,
}

/// Lamports as SOL with 4 decimals.
pub fn sol(lamports: u64) -> String {
    format!("{:.4}", lamports as f64 / 1e9)
}

fn red(reason: String) -> Health {
    Health { code: 503, body: json!({ "reason": reason }) }
}

pub fn health(status: &Status, now: Instant, low_balance: u64) -> Health {
    if status.last_check_at.is_none() {
        return red("no check has completed yet".into());
    }
    let fresh = match (status.observation, status.observed_at) {
        (Some(o), Some(at)) => {
            let age = now.saturating_duration_since(at);
            let planned = status.next_check_at.is_some_and(|next| now < next + FRESHNESS);
            (age < FRESHNESS || planned).then_some((o, age))
        }
        _ => None,
    };
    let Some((o, age)) = fresh else {
        if let Some(e) = &status.last_error {
            return red(format!("check failing: {e}"));
        }
        let age = status.observed_at.map_or(0, |at| now.saturating_duration_since(at).as_secs());
        return red(format!("last successful check was {age} s ago"));
    };
    // The slot estimate, but never less than this process has itself seen
    // of the epoch: a bad slot-duration sample must not stretch the grace.
    let seen = match status.epoch_seen {
        Some((epoch, at)) if epoch == o.epoch => now.saturating_duration_since(at),
        _ => Duration::ZERO,
    };
    let into_epoch = (o.since_epoch_start() + age).max(seen);
    if !o.holds_epoch() && into_epoch >= GRACE {
        let current = o.current.map_or("none".to_string(), |c| c.to_string());
        return red(format!(
            "current is at epoch {current}, clock epoch {}, {} s into the epoch",
            o.epoch,
            into_epoch.as_secs()
        ));
    }
    if o.balance < low_balance {
        return red(format!("balance {} SOL is below the threshold {} SOL", sol(o.balance), sol(low_balance)));
    }
    Health { code: 200, body: json!({ "epoch": o.epoch, "current": o.current, "balance_sol": o.balance as f64 / 1e9 }) }
}

#[cfg(test)]
mod tests {
    use {super::*, crate::schedule::SLOT_DURATION};

    const LOW: u64 = 500_000_000;

    fn obs(current: Option<u64>, slot_index: u64, balance: u64) -> Observation {
        Observation { epoch: 10, current, balance, slot_index, slots_in_epoch: 432_000, slot_duration: SLOT_DURATION, absolute_slot: 1 }
    }

    fn ok(o: Observation, t: Instant) -> Status {
        let mut s = Status::default();
        s.record_success(o, t);
        s
    }

    fn reason(h: &Health) -> &str {
        h.body["reason"].as_str().unwrap()
    }

    #[test]
    fn green_when_fresh_current_and_funded() {
        let t = Instant::now();
        let h = health(&ok(obs(Some(10), 5_000, 1_000_000_000), t), t + Duration::from_secs(179), LOW);
        assert_eq!(h.code, 200);
        assert_eq!(h.body, serde_json::json!({"epoch":10,"current":10,"balance_sol":1.0}));
    }

    #[test]
    fn red_before_the_first_check_and_while_failing() {
        let t = Instant::now();
        assert_eq!(reason(&health(&Status::default(), t, LOW)), "no check has completed yet");
        let mut s = ok(obs(Some(10), 5_000, LOW), t);
        s.record_failure("rpc down".into(), t + Duration::from_secs(60));
        assert_eq!(health(&s, t + Duration::from_secs(60), LOW).code, 200); // one failure inside the window
        let h = health(&s, t + Duration::from_secs(180), LOW);
        assert_eq!((h.code, reason(&h)), (503, "check failing: rpc down"));
        s.record_success(obs(Some(10), 5_000, LOW), t + Duration::from_secs(181));
        assert_eq!(health(&s, t + Duration::from_secs(181), LOW).code, 200);
    }

    #[test]
    fn red_when_failing_before_any_success() {
        let t = Instant::now();
        let mut s = Status::default();
        s.record_failure("rpc down".into(), t);
        let h = health(&s, t, LOW);
        assert_eq!((h.code, reason(&h)), (503, "check failing: rpc down"));
    }

    #[test]
    fn red_when_the_last_check_is_three_minutes_old() {
        let t = Instant::now();
        let h = health(&ok(obs(Some(10), 5_000, LOW), t), t + Duration::from_secs(180), LOW);
        assert_eq!(h.code, 503);
        assert!(reason(&h).starts_with("last successful check was 180 s ago"));
    }

    #[test]
    fn green_while_sleeping_toward_a_planned_wake() {
        // A day from the boundary the loop sleeps hours; that is not stale.
        let t = Instant::now();
        let mut s = ok(obs(Some(10), 5_000, LOW), t);
        s.next_check_at = Some(t + Duration::from_secs(86_200));
        assert_eq!(health(&s, t + Duration::from_secs(86_000), LOW).code, 200);
        assert_eq!(health(&s, t + Duration::from_secs(86_200 + 179), LOW).code, 200);
    }

    #[test]
    fn red_when_a_planned_wake_is_overdue() {
        let t = Instant::now();
        let mut s = ok(obs(Some(10), 5_000, LOW), t);
        s.next_check_at = Some(t + Duration::from_secs(600));
        let h = health(&s, t + Duration::from_secs(780), LOW);
        assert_eq!((h.code, reason(&h)), (503, "last successful check was 780 s ago"));
    }

    #[test]
    fn behind_is_green_for_one_minute_of_epoch() {
        let t = Instant::now();
        // 125 slots = 50 s into the epoch when observed: still in grace 5 s later.
        let h = health(&ok(obs(Some(9), 125, LOW), t), t + Duration::from_secs(5), LOW);
        assert_eq!(h.code, 200);
        // 10 s later the epoch is 60 s old (and the check is still fresh): red.
        let h = health(&ok(obs(Some(9), 125, LOW), t), t + Duration::from_secs(10), LOW);
        assert_eq!((h.code, reason(&h)), (503, "current is at epoch 9, clock epoch 10, 60 s into the epoch"));
    }

    #[test]
    fn missing_current_reports_null_and_none() {
        let t = Instant::now();
        let h = health(&ok(obs(None, 10, LOW), t), t, LOW);
        assert_eq!(h.body["current"], serde_json::Value::Null);
        let h = health(&ok(obs(None, 2_000, LOW), t), t, LOW);
        assert!(reason(&h).starts_with("current is at epoch none"));
    }

    #[test]
    fn red_below_the_balance_threshold_only() {
        let t = Instant::now();
        assert_eq!(health(&ok(obs(Some(10), 5, LOW), t), t, LOW).code, 200);
        let h = health(&ok(obs(Some(10), 5, 100_000_000), t), t, LOW);
        assert_eq!((h.code, reason(&h)), (503, "balance 0.1000 SOL is below the threshold 0.5000 SOL"));
    }

    #[test]
    fn grace_follows_the_measured_slot_duration() {
        // Edgenet: 190 ms slots. 300 slots = 57 s: in grace; 320 = 60.8 s: red.
        let t = Instant::now();
        let edgenet = |slot_index| Observation {
            epoch: 337,
            current: Some(336),
            balance: LOW,
            slot_index,
            slots_in_epoch: 9_000,
            slot_duration: Duration::from_millis(190),
            absolute_slot: 1,
        };
        assert_eq!(health(&ok(edgenet(300), t), t, LOW).code, 200);
        let h = health(&ok(edgenet(320), t), t, LOW);
        assert_eq!((h.code, reason(&h)), (503, "current is at epoch 336, clock epoch 337, 60 s into the epoch"));
    }

    #[test]
    fn grace_uses_this_process_clock_when_slots_look_short() {
        // A bad 20 ms sample, clamped to 100 ms, says 300 slots = 30 s into
        // the epoch; but this process first saw the epoch 70 s ago.
        let t = Instant::now();
        let o = Observation { current: Some(9), slot_duration: Duration::from_millis(100), ..obs(Some(9), 300, LOW) };
        let mut s = ok(o, t);
        s.record_success(o, t + Duration::from_secs(70));
        let h = health(&s, t + Duration::from_secs(70), LOW);
        assert_eq!((h.code, reason(&h)), (503, "current is at epoch 9, clock epoch 10, 70 s into the epoch"));
    }

    #[test]
    fn a_slot_that_stops_advancing_fails_the_check_after_a_minute() {
        let t = Instant::now();
        let mut s = Status::default();
        assert_eq!(s.slot_progress(100, t), Ok(()));
        assert_eq!(s.slot_progress(100, t + Duration::from_secs(59)), Ok(()));
        assert_eq!(
            s.slot_progress(100, t + Duration::from_secs(60)),
            Err("RPC is stuck: slot 100 has not advanced for 60 s".to_string())
        );
        // A node behind the cluster (lower slot) does not count as progress.
        assert!(s.slot_progress(90, t + Duration::from_secs(61)).is_err());
        assert_eq!(s.slot_progress(101, t + Duration::from_secs(62)), Ok(()));
        assert_eq!(s.slot_progress(101, t + Duration::from_secs(100)), Ok(()));
    }
}
