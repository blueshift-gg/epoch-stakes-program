//! One check against RPC, and the loop that runs it.
//!
//! This is the only code that talks to RPC. What to record, what to alert
//! and how long to sleep are decided by [`apply`] and the pure functions in
//! [`crate::schedule`], [`crate::health`] and [`crate::alerts`].

use {
    crate::{
        alerts::{Alerts, describe, roll_message},
        health::Status,
        http::Shared,
        schedule::{Observation, SLOT_DURATION, next_sleep, slot_duration_from_samples},
        telegram::Notifier,
    },
    epoch_stakes_sdk::client::{CrankOutcome, EpochStakesClient, Error},
    std::{
        sync::Arc,
        time::{Duration, Instant},
    },
};

/// Performance samples (one a minute) averaged for the slot duration.
const PERFORMANCE_SAMPLES: usize = 10;

/// A successful check.
#[derive(Debug)]
pub struct CheckReport {
    /// `current` is the epoch the crank left it at, if it ran.
    pub observation: Observation,
    /// What the crank did, if `current` was behind.
    pub outcome: Option<CrankOutcome>,
    pub crank_duration: Option<Duration>,
}

/// A failed check, with what it got done before failing.
#[derive(Debug)]
pub struct CheckFailure {
    pub error: Error,
    /// The payer balance, if it could still be read.
    pub balance: Option<u64>,
    /// The crank's outcome, if it ran and a later step failed: a roll that
    /// landed is still alerted.
    pub outcome: Option<CrankOutcome>,
    pub crank_duration: Option<Duration>,
}

/// Read the clock epoch and `current`; crank if `current` is behind; read the
/// payer balance last, since the crank is what spends it.
// Built once per check: the size of the error doesn't matter.
#[allow(clippy::result_large_err)]
pub async fn check(client: &EpochStakesClient) -> Result<CheckReport, CheckFailure> {
    // Best effort: without samples, the default estimate.
    let slot_duration = match client.rpc().get_recent_performance_samples(Some(PERFORMANCE_SAMPLES)).await {
        Ok(samples) => slot_duration_from_samples(samples.iter().map(|s| (s.num_slots, s.sample_period_secs))),
        Err(e) => {
            tracing::debug!("getRecentPerformanceSamples: {e}");
            None
        }
    }
    .unwrap_or(SLOT_DURATION);
    let mut outcome = None;
    let mut crank_duration = None;
    let work = async {
        let info = client.rpc().get_epoch_info().await.map_err(Error::from)?;
        let (current, _) = client.fetch().await?;
        let mut observation = Observation {
            epoch: info.epoch,
            current: current.map(|c| c.epoch),
            balance: 0,
            slot_index: info.slot_index,
            slots_in_epoch: info.slots_in_epoch,
            slot_duration,
        };
        if !observation.holds_epoch() {
            let started = Instant::now();
            let result = client.crank().await;
            crank_duration = Some(started.elapsed());
            let done = result?;
            observation.current = Some(match &done {
                CrankOutcome::Updated { list, .. } => list.epoch,
                CrankOutcome::UpToDate { epoch } => *epoch,
            });
            outcome = Some(done);
        }
        Ok::<_, Error>(observation)
    }
    .await;
    let balance = client.rpc().get_balance(&client.payer()).await.map_err(Error::from);
    match (work, balance) {
        (Ok(mut observation), Ok(balance)) => {
            observation.balance = balance;
            Ok(CheckReport { observation, outcome, crank_duration })
        }
        (Err(error), balance) => Err(CheckFailure { error, balance: balance.ok(), outcome, crank_duration }),
        (Ok(_), Err(error)) => Err(CheckFailure { error, balance: None, outcome, crank_duration }),
    }
}

/// Record a check's result into `status` and return the alerts it calls for,
/// in sending order: roll, low balance, then failure or recovery.
pub fn apply(
    result: Result<CheckReport, CheckFailure>,
    status: &mut Status,
    alerts: &mut Alerts,
    network: &str,
    low_balance: u64,
    now: Instant,
) -> Vec<String> {
    let (outcome, crank_duration, balance, error) = match result {
        Ok(report) => {
            status.record_success(report.observation, now);
            (report.outcome, report.crank_duration, Some(report.observation.balance), None)
        }
        Err(failure) => {
            let text = describe(&failure.error);
            status.record_failure(text.clone(), now);
            (failure.outcome, failure.crank_duration, failure.balance, Some(text))
        }
    };
    if crank_duration.is_some() {
        status.crank_duration = crank_duration;
    }
    let mut messages = Vec::new();
    match &outcome {
        Some(CrankOutcome::Updated { list, signature }) => {
            tracing::info!("{network}: rolled to epoch {}, {} vote accounts, signature {signature}", list.epoch, list.entries.len());
            messages.push(roll_message(network, list, &signature.to_string()));
        }
        Some(CrankOutcome::UpToDate { epoch }) => tracing::info!("{network}: up to date at epoch {epoch} (another crank won)"),
        None => {}
    }
    if let Some(balance) = balance {
        messages.extend(alerts.balance(balance, low_balance, now));
    }
    match error {
        Some(text) => {
            tracing::warn!("{network}: check failed ({} in a row): {text}", status.consecutive_failures);
            messages.extend(alerts.failure(&text, now));
        }
        None => {
            if let Some(o) = &status.observation {
                tracing::debug!("{network}: epoch {}, current {:?}, balance {}", o.epoch, o.current, o.balance);
            }
            messages.extend(alerts.success());
        }
    }
    messages
}

/// Check, record, alert and sleep, forever. Alerts go out from their own
/// task, in order, so a slow Telegram never delays a check.
pub async fn run(client: EpochStakesClient, shared: Arc<Shared>, mut alerts: Alerts, notifier: Notifier) -> ! {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(message) = receiver.recv().await {
            notifier.send(&message).await;
        }
    });
    loop {
        let result = check(&client).await;
        let (messages, sleep) = {
            let mut status = shared.status();
            let messages = apply(result, &mut status, &mut alerts, &shared.network, shared.low_balance, Instant::now());
            (messages, next_sleep(status.observation.as_ref(), status.consecutive_failures))
        };
        for message in messages {
            if sender.send(message).is_err() {
                tracing::error!("the alert task stopped");
            }
        }
        tokio::time::sleep(sleep).await;
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        crate::schedule::SLOT_DURATION,
        epoch_stakes_sdk::{client::StakeList, list::Entry},
        solana_pubkey::Pubkey,
        solana_signature::Signature,
    };

    const LOW: u64 = 500_000_000;

    fn obs(current: Option<u64>, balance: u64) -> Observation {
        Observation { epoch: 7, current, balance, slot_index: 3, slots_in_epoch: 64, slot_duration: SLOT_DURATION }
    }

    fn updated() -> CrankOutcome {
        let entries = vec![Entry { address: Pubkey::new_unique(), stake: 10 }];
        CrankOutcome::Updated { list: StakeList { epoch: 7, total_stake: 10, entries }, signature: Signature::default() }
    }

    #[test]
    fn success_records_and_alerts_roll_then_low_balance_then_recovery() {
        let (mut status, mut alerts, t) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now());
        let failed = CheckFailure { error: Error::Quote("boom".into()), balance: None, outcome: None, crank_duration: None };
        let sent = apply(Err(failed), &mut status, &mut alerts, "devnet", LOW, t);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("crank failed") && sent[0].contains("boom"));
        assert_eq!((status.consecutive_failures, status.last_error.as_deref()), (1, Some("quote simulation failed: boom")));

        let report = CheckReport {
            observation: obs(Some(7), 1),
            outcome: Some(updated()),
            crank_duration: Some(Duration::from_secs(2)),
        };
        let sent = apply(Ok(report), &mut status, &mut alerts, "devnet", LOW, t);
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(sent[0].contains("rolled epoch stakes to epoch <b>7</b>"));
        assert!(sent[1].contains("crank balance is low"));
        assert!(sent[2].contains("recovered"));
        assert_eq!((status.consecutive_failures, status.observation), (0, Some(obs(Some(7), 1))));
        assert_eq!(status.crank_duration, Some(Duration::from_secs(2)));
    }

    #[test]
    fn a_failure_after_a_roll_still_alerts_the_roll_and_balance() {
        let (mut status, mut alerts, t) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now());
        let failed = CheckFailure {
            error: Error::Quote("balance read failed".into()),
            balance: Some(1),
            outcome: Some(updated()),
            crank_duration: Some(Duration::from_secs(3)),
        };
        let sent = apply(Err(failed), &mut status, &mut alerts, "devnet", LOW, t);
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(sent[0].contains("rolled"));
        assert!(sent[1].contains("crank balance is low"));
        assert!(sent[2].contains("crank failed"));
        assert_eq!(status.crank_duration, Some(Duration::from_secs(3)));
    }

    #[test]
    fn up_to_date_and_funded_sends_nothing() {
        let (mut status, mut alerts, t) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now());
        let report = CheckReport { observation: obs(Some(7), LOW), outcome: None, crank_duration: None };
        assert!(apply(Ok(report), &mut status, &mut alerts, "devnet", LOW, t).is_empty());
        assert_eq!(status.observation, Some(obs(Some(7), LOW)));
    }
}
