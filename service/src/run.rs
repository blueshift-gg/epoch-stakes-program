//! One check against RPC, and the loop that runs it.
//!
//! This is the only code that talks to RPC. What to record, what to alert
//! and how long to sleep are decided by [`apply`] and the pure functions in
//! [`crate::schedule`], [`crate::health`] and [`crate::alerts`].

use {
    crate::{
        alerts::{Alerts, describe, escape_html, redact, roll_message},
        health::Status,
        http::Shared,
        schedule::{
            Observation, SLOT_DURATION, WATCH_WINDOW, Wake, next_wake, slot_duration_from_samples, to_prepare,
            watch_interval,
        },
        telegram::Notifier,
    },
    epoch_stakes_sdk::client::{CrankOutcome, EpochStakesClient, Error, Prepared},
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

/// How long to watch for the boundary slot before checking anyway (a slot
/// estimate that ran ahead of the cluster).
const WATCH_TIMEOUT: Duration = WATCH_WINDOW.saturating_mul(3);

/// Read the clock epoch and `current`; crank if `current` is behind (from
/// `prepared` if it was written for this epoch); then the
/// payer balance, since the crank is what spends it, and the slot duration,
/// which only times the next wake: neither delays a roll.
// Built once per check: the size of the error doesn't matter.
#[allow(clippy::result_large_err)]
pub async fn check(client: &EpochStakesClient, prepared: Option<&Prepared>) -> Result<CheckReport, CheckFailure> {
    let mut outcome = None;
    let mut crank_duration = None;
    let work = async {
        let (info, fetched) = tokio::join!(client.rpc().get_epoch_info(), client.fetch());
        let info = info.map_err(Error::from)?;
        let (current, _) = fetched?;
        let mut observation = Observation {
            epoch: info.epoch,
            current: current.map(|c| c.epoch),
            balance: 0,
            slot_index: info.slot_index,
            slots_in_epoch: info.slots_in_epoch,
            slot_duration: SLOT_DURATION,
            absolute_slot: info.absolute_slot,
        };
        if !observation.holds_epoch() {
            let started = Instant::now();
            let result = match prepared.filter(|p| p.list.epoch == info.epoch) {
                Some(p) => client.crank_prepared(p).await.map(|(outcome, missed)| {
                    match missed {
                        Some(why) => tracing::info!("epoch {}: the prepared list was rejected ({why}); quoted it instead", info.epoch),
                        None => tracing::info!("epoch {}: published from the prepared list", info.epoch),
                    }
                    outcome
                }),
                None => client.crank().await,
            };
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
    // Best effort: without samples, the default estimate.
    let slot_duration = match client.rpc().get_recent_performance_samples(Some(PERFORMANCE_SAMPLES)).await {
        Ok(samples) => slot_duration_from_samples(samples.iter().map(|s| (s.num_slots, s.sample_period_secs))),
        Err(e) => {
            tracing::debug!("getRecentPerformanceSamples: {e}");
            None
        }
    }
    .unwrap_or(SLOT_DURATION);
    match (work, balance) {
        (Ok(mut observation), Ok(balance)) => {
            observation.balance = balance;
            observation.slot_duration = slot_duration;
            Ok(CheckReport { observation, outcome, crank_duration })
        }
        (Err(error), balance) => Err(CheckFailure { error, balance: balance.ok(), outcome, crank_duration }),
        (Ok(_), Err(error)) => Err(CheckFailure { error, balance: None, outcome, crank_duration }),
    }
}

/// What `apply` needs to know about this process.
#[derive(Clone, Debug)]
pub struct Context {
    pub network: String,
    /// Lamports.
    pub low_balance: u64,
    /// Redacted from every error before it is recorded, logged or alerted.
    pub rpc_url: String,
}

/// Record a check's result into `status` and return the alerts it calls for,
/// in sending order: roll, low balance, then failure or recovery. A success
/// whose RPC slot has stopped advancing counts as a failure. Error text is
/// redacted ([`redact`]) before it goes anywhere.
pub fn apply(
    result: Result<CheckReport, CheckFailure>,
    status: &mut Status,
    alerts: &mut Alerts,
    context: &Context,
    now: Instant,
) -> Vec<String> {
    let network = context.network.as_str();
    let (outcome, crank_duration, balance, error) = match result {
        Ok(report) => match status.slot_progress(report.observation.absolute_slot, now) {
            Ok(()) => {
                status.record_success(report.observation, now);
                (report.outcome, report.crank_duration, Some(report.observation.balance), None)
            }
            Err(stuck) => {
                status.record_failure(stuck.clone(), now);
                (report.outcome, report.crank_duration, Some(report.observation.balance), Some(stuck))
            }
        },
        Err(failure) => {
            let text = redact(&describe(&failure.error), &context.rpc_url);
            status.record_failure(text.clone(), now);
            (failure.outcome, failure.crank_duration, failure.balance, Some(text))
        }
    };
    if crank_duration.is_some() {
        status.crank_duration = crank_duration;
    }
    let mut messages = Vec::new();
    match &outcome {
        Some(CrankOutcome::Updated { list, signature, buffer_left_open }) => {
            tracing::info!("{network}: rolled to epoch {}, {} vote accounts, signature {signature}", list.epoch, list.entries.len());
            let mut message = roll_message(network, list, &signature.to_string());
            if let Some(e) = buffer_left_open {
                let e = redact(e, &context.rpc_url);
                tracing::warn!("{network}: the buffer was left open (closed at the next start): {e}");
                message.push_str(&format!("\n⚠️ The buffer was left open: <pre>{}</pre>", escape_html(&e)));
            }
            messages.push(message);
        }
        Some(CrankOutcome::UpToDate { epoch }) => tracing::info!("{network}: up to date at epoch {epoch} (another crank won)"),
        None => {}
    }
    if let Some(balance) = balance {
        messages.extend(alerts.balance(balance, context.low_balance, now));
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
pub async fn run(
    client: EpochStakesClient,
    shared: Arc<Shared>,
    context: Context,
    mut alerts: Alerts,
    notifier: Notifier,
) -> ! {
    let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(message) = receiver.recv().await {
            notifier.send(&message).await;
        }
    });
    let mut prepared: Option<Prepared> = None;
    let mut attempted: Option<u64> = None;
    loop {
        let result = check(&client, prepared.as_ref()).await;
        let (messages, wake, slot_duration) = {
            let mut status = shared.status();
            let now = Instant::now();
            let messages = apply(result, &mut status, &mut alerts, &context, now);
            // Its epoch is published: the prepared list was used, or replaced
            // by a quoted one, and its buffer closed either way.
            if let (Some(p), Some(o)) = (&prepared, &status.observation)
                && o.current >= Some(p.list.epoch)
            {
                prepared = None;
            }
            let wake = next_wake(status.observation.as_ref(), status.consecutive_failures);
            status.next_check_at = Some(
                now + match wake {
                    Wake::After(sleep) => sleep,
                    Wake::AtSlot(_) => WATCH_TIMEOUT,
                },
            );
            (messages, wake, status.observation.map_or(SLOT_DURATION, |o| o.slot_duration))
        };
        for message in messages {
            if sender.send(message).is_err() {
                tracing::error!("the alert task stopped");
            }
        }
        let prepare = shared.status().observation.and_then(|o| to_prepare(&o, attempted));
        if let Some(epoch) = prepare {
            attempted = Some(epoch);
            let started = Instant::now();
            match client.prepare(epoch).await {
                Ok(p) => {
                    tracing::info!(
                        "epoch {epoch}: prepared {} entries in {} ms",
                        p.list.entries.len(),
                        started.elapsed().as_millis()
                    );
                    prepared = Some(p);
                }
                Err(e) => tracing::warn!("epoch {epoch}: preparing failed: {}", redact(&e.to_string(), &context.rpc_url)),
            }
            // Time passed while writing: check again for a fresh wake.
            continue;
        }
        match wake {
            Wake::After(sleep) => tokio::time::sleep(sleep).await,
            Wake::AtSlot(slot) => watch_for(&client, slot, slot_duration).await,
        }
    }
}

/// Return once the confirmed slot reaches `slot`, or after [`WATCH_TIMEOUT`]
/// (the check that follows sorts out where the cluster really is). A failed
/// read is retried at the next poll.
async fn watch_for(client: &EpochStakesClient, slot: u64, slot_duration: Duration) {
    let interval = watch_interval(slot_duration);
    let deadline = Instant::now() + WATCH_TIMEOUT;
    while Instant::now() < deadline {
        match client.rpc().get_slot().await {
            Ok(seen) if seen >= slot => return,
            Ok(_) => {}
            Err(e) => tracing::debug!("getSlot: {}", e),
        }
        tokio::time::sleep(interval).await;
    }
    tracing::info!("slot {slot} not reached after {} s of watching; checking anyway", WATCH_TIMEOUT.as_secs());
}

#[cfg(test)]
#[allow(clippy::result_large_err)]
mod tests {
    use {
        super::*,
        crate::schedule::SLOT_DURATION,
        epoch_stakes_sdk::{client::StakeList, list::Entry},
        solana_pubkey::Pubkey,
        solana_signature::Signature,
    };

    const LOW: u64 = 500_000_000;
    const RPC: &str = "https://rpc.example.com/?api-key=SECRET123";

    fn context() -> Context {
        Context { network: "devnet".into(), low_balance: LOW, rpc_url: RPC.into() }
    }

    fn obs(current: Option<u64>, balance: u64, absolute_slot: u64) -> Observation {
        Observation { epoch: 7, current, balance, slot_index: 3, slots_in_epoch: 64, slot_duration: SLOT_DURATION, absolute_slot }
    }

    fn updated(buffer_left_open: Option<String>) -> CrankOutcome {
        let entries = vec![Entry { address: Pubkey::new_unique(), stake: 10 }];
        CrankOutcome::Updated { list: StakeList { epoch: 7, total_stake: 10, entries }, signature: Signature::default(), buffer_left_open }
    }

    fn failed(message: &str) -> Result<CheckReport, CheckFailure> {
        Err(CheckFailure { error: Error::Quote(message.into()), balance: None, outcome: None, crank_duration: None })
    }

    fn ok(observation: Observation, outcome: Option<CrankOutcome>) -> Result<CheckReport, CheckFailure> {
        Ok(CheckReport { observation, outcome, crank_duration: outcome_duration() })
    }

    fn outcome_duration() -> Option<Duration> {
        Some(Duration::from_secs(2))
    }

    #[test]
    fn failures_alert_from_the_second_then_roll_low_balance_and_recovery() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        assert!(apply(failed("boom"), &mut status, &mut alerts, &c, t).is_empty());
        let sent = apply(failed("boom"), &mut status, &mut alerts, &c, t + Duration::from_secs(1));
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("crank failed") && sent[0].contains("boom"));
        assert_eq!((status.consecutive_failures, status.last_error.as_deref()), (2, Some("quote simulation failed: boom")));

        let sent = apply(ok(obs(Some(7), 1, 10), Some(updated(None))), &mut status, &mut alerts, &c, t + Duration::from_secs(2));
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(sent[0].contains("rolled epoch stakes to epoch <b>7</b>"));
        assert!(sent[1].contains("crank balance is low"));
        assert!(sent[2].contains("recovered"));
        assert_eq!((status.consecutive_failures, status.observation), (0, Some(obs(Some(7), 1, 10))));
        assert_eq!(status.crank_duration, Some(Duration::from_secs(2)));
    }

    #[test]
    fn the_rpc_url_never_leaves_the_process() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        let text = format!("error sending request for url ({RPC}): operation timed out");
        apply(failed(&text), &mut status, &mut alerts, &c, t);
        let sent = apply(failed(&text), &mut status, &mut alerts, &c, t + Duration::from_secs(1));
        let error = status.last_error.clone().unwrap();
        assert!(!error.contains("SECRET123") && error.contains("<rpc>"), "{error}");
        assert!(!sent[0].contains("SECRET123") && sent[0].contains("&lt;rpc&gt;"), "{}", sent[0]);
        let h = crate::health::health(&status, t + Duration::from_secs(1), LOW);
        assert!(!h.body.to_string().contains("SECRET123"), "{}", h.body);
    }

    #[test]
    fn a_failure_after_a_roll_still_alerts_the_roll_and_balance() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        let failure = || {
            Err(CheckFailure {
                error: Error::Quote("balance read failed".into()),
                balance: Some(1),
                outcome: Some(updated(None)),
                crank_duration: Some(Duration::from_secs(3)),
            })
        };
        apply(failure(), &mut status, &mut alerts, &c, t);
        let sent = apply(failure(), &mut status, &mut alerts, &c, t + Duration::from_secs(1));
        assert_eq!(sent.len(), 2, "{sent:?}");
        assert!(sent[0].contains("rolled"));
        assert!(sent[1].contains("crank failed"));
        assert_eq!(status.crank_duration, Some(Duration::from_secs(3)));
    }

    #[test]
    fn a_buffer_left_open_is_mentioned_in_the_roll_alert() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        let sent = apply(ok(obs(Some(7), LOW, 10), Some(updated(Some("close failed".into())))), &mut status, &mut alerts, &c, t);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("rolled") && sent[0].contains("buffer was left open") && sent[0].contains("close failed"));
    }

    #[test]
    fn a_stuck_rpc_fails_the_check() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        apply(ok(obs(Some(7), LOW, 10), None), &mut status, &mut alerts, &c, t);
        apply(ok(obs(Some(7), LOW, 10), None), &mut status, &mut alerts, &c, t + Duration::from_secs(30));
        assert_eq!(status.consecutive_failures, 0);
        apply(ok(obs(Some(7), LOW, 10), None), &mut status, &mut alerts, &c, t + Duration::from_secs(60));
        assert_eq!(status.consecutive_failures, 1);
        assert!(status.last_error.as_deref().unwrap().starts_with("RPC is stuck"));
        // The last good observation is kept, not the stuck one's time.
        assert_eq!(status.observed_at, Some(t + Duration::from_secs(30)));
        apply(ok(obs(Some(7), LOW, 11), None), &mut status, &mut alerts, &c, t + Duration::from_secs(65));
        assert_eq!(status.consecutive_failures, 0);
    }

    #[test]
    fn up_to_date_and_funded_sends_nothing() {
        let (mut status, mut alerts, t, c) = (Status::default(), Alerts::new("devnet", Pubkey::default()), Instant::now(), context());
        assert!(apply(ok(obs(Some(7), LOW, 10), None), &mut status, &mut alerts, &c, t).is_empty());
        assert_eq!(status.observation, Some(obs(Some(7), LOW, 10)));
    }
}
