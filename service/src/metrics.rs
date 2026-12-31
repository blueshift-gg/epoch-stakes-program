//! `/metrics`: Prometheus text.

use {
    crate::health::Status,
    std::{fmt::Write, time::Instant},
};

fn gauge(out: &mut String, name: &str, help: &str, network: &str, value: impl std::fmt::Display) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} gauge");
    let _ = writeln!(out, "{name}{{network=\"{network}\"}} {value}");
}

/// The status as Prometheus gauges, each labeled with the network. Gauges
/// with no known value yet are left out.
pub fn render(network: &str, status: &Status, now: Instant) -> String {
    let network = network.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n");
    let mut out = String::new();
    if let Some(o) = &status.observation {
        gauge(&mut out, "epoch_stakes_clock_epoch", "Clock epoch at the last successful check.", &network, o.epoch);
        if let Some(current) = o.current {
            gauge(&mut out, "epoch_stakes_current_epoch", "Epoch of the current stake set.", &network, current);
        }
        gauge(&mut out, "epoch_stakes_lag_epochs", "Epochs the current set is behind the clock.", &network, o.lag());
        gauge(&mut out, "epoch_stakes_payer_balance_lamports", "Crank payer balance in lamports.", &network, o.balance);
        gauge(
            &mut out,
            "epoch_stakes_slot_duration_seconds",
            "Measured slot duration used for epoch timing.",
            &network,
            o.slot_duration.as_secs_f64(),
        );
    }
    if let Some(at) = status.observed_at {
        let age = now.saturating_duration_since(at).as_secs();
        gauge(&mut out, "epoch_stakes_last_success_age_seconds", "Seconds since the last successful check.", &network, age);
    }
    if let Some(d) = status.crank_duration {
        gauge(&mut out, "epoch_stakes_crank_duration_seconds", "How long the last crank took.", &network, d.as_secs_f64());
    }
    gauge(
        &mut out,
        "epoch_stakes_check_failures_consecutive",
        "Checks failed in a row since the last success.",
        &network,
        status.consecutive_failures,
    );
    out
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::schedule::{Observation, SLOT_DURATION},
        std::time::{Duration, Instant},
    };

    #[test]
    fn renders_known_gauges_with_the_network_label() {
        let mut s = Status::default();
        let t = Instant::now();
        assert!(!render("devnet", &s, t).contains("epoch_stakes_clock_epoch"));
        s.record_success(Observation { epoch: 10, current: Some(9), balance: 7, slot_index: 1, slots_in_epoch: 2, slot_duration: SLOT_DURATION, absolute_slot: 5 }, t);
        s.crank_duration = Some(Duration::from_millis(1500));
        let m = render("devnet", &s, t + Duration::from_secs(5));
        for line in [
            "epoch_stakes_clock_epoch{network=\"devnet\"} 10",
            "epoch_stakes_current_epoch{network=\"devnet\"} 9",
            "epoch_stakes_lag_epochs{network=\"devnet\"} 1",
            "epoch_stakes_payer_balance_lamports{network=\"devnet\"} 7",
            "epoch_stakes_crank_duration_seconds{network=\"devnet\"} 1.5",
            "epoch_stakes_check_failures_consecutive{network=\"devnet\"} 0",
            "epoch_stakes_slot_duration_seconds{network=\"devnet\"} 0.4",
            "epoch_stakes_last_success_age_seconds{network=\"devnet\"} 5",
        ] {
            assert!(m.lines().any(|l| l == line), "missing {line} in\n{m}");
        }
        assert!(m.lines().any(|l| l == "# TYPE epoch_stakes_clock_epoch gauge"));
    }
}
