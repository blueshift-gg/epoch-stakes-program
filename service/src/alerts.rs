//! Alert text and dedup, as the GitHub crank (`epoch-stakes-crank`'s
//! `main.ts` and `notify.ts`).
//!
//! - a failure alerts from its second check in a row (or after a minute),
//!   once per distinct failure per [`ERROR_REPEAT`], so retries and
//!   alternating errors don't flood; the first good check after an alert says
//!   the network recovered;
//! - a low balance alerts at most once per [`LOW_BALANCE_REPEAT`], and again
//!   at once after a top-up and a new drop;
//! - rolls always alert: once per epoch at most.
//!
//! State lives in memory, so a restart may repeat one alert.

use {
    crate::{config::explorer_tx, health::sol},
    epoch_stakes_sdk::{
        client::{Error, StakeList},
        state::Threshold,
    },
    solana_pubkey::Pubkey,
    std::{
        collections::HashMap,
        time::{Duration, Instant},
    },
};

pub const ERROR_REPEAT: Duration = Duration::from_secs(6 * 60 * 60);
pub const LOW_BALANCE_REPEAT: Duration = Duration::from_secs(24 * 60 * 60);
/// Longest failure text, in chars.
const DESCRIBE_LIMIT: usize = 3000;
/// Simulation log lines kept in a failure.
const DESCRIBE_LOGS: usize = 8;
/// A failure alerts only from this many in a row, or after [`FAILURE_GRACE`].
pub const FAILURES_BEFORE_ALERT: u32 = 2;
pub const FAILURE_GRACE: Duration = Duration::from_secs(60);
/// Base58 runs at least this long are addresses, signatures or blockhashes.
const MIN_BASE58_RUN: usize = 32;

/// Escape text for Telegram's HTML parse mode.
pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Whole SOL with thousands separators.
pub fn whole_sol(lamports: u64) -> String {
    let digits = (lamports / 1_000_000_000).to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// How many top validators reach `threshold`: the program's stored index plus
/// one, computed with the same integer math from a list it accepted.
pub fn top_count(list: &StakeList, threshold: Threshold) -> usize {
    let mut sum: u64 = 0;
    for (i, entry) in list.entries.iter().enumerate() {
        sum = sum.saturating_add(entry.stake);
        if threshold.is_met(sum, list.total_stake) {
            return i + 1;
        }
    }
    list.entries.len()
}

/// An explorer link to the transaction, or the signature where there is no
/// explorer.
pub fn tx_link(network: &str, signature: &str) -> String {
    match explorer_tx(network, signature) {
        Some(url) => format!("<a href=\"{url}\">tx</a>"),
        None => format!("<code>{signature}</code>"),
    }
}

/// The stake set rolled to `list.epoch`.
pub fn roll_message(network: &str, list: &StakeList, signature: &str) -> String {
    let top = |t| format!("top {}", top_count(list, t));
    format!(
        "🔄 <b>{}</b>: rolled epoch stakes to epoch <b>{}</b> ({})\n{} validators, {} SOL staked\n>2/3: {} · 60%: {} · 80%: {}",
        escape_html(network),
        list.epoch,
        tx_link(network, signature),
        list.entries.len(),
        whole_sol(list.total_stake),
        top(Threshold::Supermajority),
        top(Threshold::AlpenglowSlow),
        top(Threshold::AlpenglowFast),
    )
}

/// An error as alert text: its message, or for a failed simulation the
/// error and the last log lines (where the program says why).
pub fn describe(error: &Error) -> String {
    let text = match error {
        Error::Simulation { err, logs } => {
            let tail = &logs[logs.len().saturating_sub(DESCRIBE_LOGS)..];
            std::iter::once(err.as_str()).chain(tail.iter().map(String::as_str)).collect::<Vec<_>>().join("\n")
        }
        other => other.to_string(),
    };
    text.chars().take(DESCRIBE_LIMIT).collect()
}

/// `text` with the RPC URL, and any other URL, replaced by `<rpc>`: error
/// text leaves the process (logs, Telegram, the public `/health`), and an
/// RPC URL often carries an API key.
pub fn redact(text: &str, rpc_url: &str) -> String {
    let rpc_url = rpc_url.trim_end_matches('/');
    let text = if rpc_url.is_empty() { text.to_string() } else { text.replace(rpc_url, "<rpc>") };
    let mut out = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = ["http://", "https://", "ws://", "wss://"].iter().filter_map(|p| rest.find(p)).min() {
        out.push_str(&rest[..start]);
        let url = &rest[start..];
        let end = url.find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | '<' | ',')).unwrap_or(url.len());
        out.push_str("<rpc>");
        rest = &url[end..];
    }
    out.push_str(rest);
    // What's left of a redacted URL's normalized tail, e.g. `<rpc>/`.
    out.replace("<rpc>/", "<rpc>")
}

fn is_base58(c: char) -> bool {
    c.is_ascii_alphanumeric() && !matches!(c, '0' | 'O' | 'I' | 'l')
}

/// `message` with its volatile parts masked, for dedup: base58 runs of
/// [`MIN_BASE58_RUN`] or more chars become `…`, then digit runs become `#`
/// (in that order, since base58 contains digits).
pub fn dedup_key(message: &str) -> String {
    let mut masked = String::with_capacity(message.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().count() >= MIN_BASE58_RUN {
            out.push('…');
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in message.chars() {
        if is_base58(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut masked);
            masked.push(c);
        }
    }
    flush(&mut run, &mut masked);

    let mut key = String::with_capacity(masked.len());
    let mut in_digits = false;
    for c in masked.chars() {
        if c.is_ascii_digit() {
            if !in_digits {
                key.push('#');
            }
            in_digits = true;
        } else {
            key.push(c);
            in_digits = false;
        }
    }
    key
}

/// Which alerts to send for one network, and their text.
#[derive(Debug)]
pub struct Alerts {
    /// The network name, HTML-escaped.
    name: String,
    payer: Pubkey,
    /// Failure dedup keys alerted in the last [`ERROR_REPEAT`], and when.
    alerted_keys: HashMap<String, Instant>,
    /// Failures in a row, and when the first of them happened.
    failing: Option<(u32, Instant)>,
    /// Whether a failure alert went out since the last good check.
    failure_alerted: bool,
    /// When the last low-balance alert went out.
    low_balance_at: Option<Instant>,
}

impl Alerts {
    pub fn new(network: &str, payer: Pubkey) -> Self {
        Self {
            name: escape_html(network),
            payer,
            alerted_keys: HashMap::new(),
            failing: None,
            failure_alerted: false,
            low_balance_at: None,
        }
    }

    /// A check failed with `message`: the alert, once failures have lasted
    /// [`FAILURES_BEFORE_ALERT`] checks or [`FAILURE_GRACE`], unless the same
    /// failure (by [`dedup_key`]) was alerted less than [`ERROR_REPEAT`] ago.
    pub fn failure(&mut self, message: &str, now: Instant) -> Option<String> {
        let (count, since) = self.failing.get_or_insert((0, now));
        *count = count.saturating_add(1);
        if *count < FAILURES_BEFORE_ALERT && now.saturating_duration_since(*since) < FAILURE_GRACE {
            return None;
        }
        self.alerted_keys.retain(|_, at| now.saturating_duration_since(*at) < ERROR_REPEAT);
        let key = dedup_key(message);
        if self.alerted_keys.contains_key(&key) {
            return None;
        }
        self.alerted_keys.insert(key, now);
        self.failure_alerted = true;
        Some(format!("❌ <b>{}</b>: epoch stakes crank failed\n<pre>{}</pre>", self.name, escape_html(message)))
    }

    /// A check succeeded: the recovery alert if a failure alert went out.
    /// Alerted keys are kept, so a flapping failure doesn't re-alert within
    /// [`ERROR_REPEAT`].
    pub fn success(&mut self) -> Option<String> {
        self.failing = None;
        if !std::mem::take(&mut self.failure_alerted) {
            return None;
        }
        Some(format!("✅ <b>{}</b>: epoch stakes crank recovered", self.name))
    }

    /// The payer holds `lamports`: an alert if that is below `threshold` and
    /// none went out in the last [`LOW_BALANCE_REPEAT`].
    pub fn balance(&mut self, lamports: u64, threshold: u64, now: Instant) -> Option<String> {
        if lamports >= threshold {
            self.low_balance_at = None;
            return None;
        }
        if let Some(at) = self.low_balance_at
            && now.saturating_duration_since(at) < LOW_BALANCE_REPEAT
        {
            return None;
        }
        self.low_balance_at = Some(now);
        Some(format!(
            "⚠️ <b>{}</b>: crank balance is low: <b>{} SOL</b> (alert below {})\nTop up <code>{}</code>",
            self.name,
            sol(lamports),
            sol(threshold),
            self.payer
        ))
    }
}

#[cfg(test)]
mod tests {
    use {
        super::*,
        epoch_stakes_sdk::{client::Error, list::Entry},
    };

    fn list(stakes: &[u64]) -> StakeList {
        let entries = stakes.iter().map(|&stake| Entry { address: Pubkey::new_unique(), stake }).collect();
        StakeList { epoch: 812, total_stake: stakes.iter().sum(), entries }
    }

    #[test]
    fn roll_message_matches_the_ts_crank() {
        let l = list(&[50_000_000_000_000_000, 25_000_000_000_000_000, 25_000_000_000_000_000]);
        assert_eq!(
            roll_message("devnet", &l, "SIG"),
            "🔄 <b>devnet</b>: rolled epoch stakes to epoch <b>812</b> (<a href=\"https://explorer.solana.com/tx/SIG?cluster=devnet\">tx</a>)\n\
             3 validators, 100,000,000 SOL staked\n>2/3: top 2 · 60%: top 2 · 80%: top 3"
        );
        assert!(roll_message("localnet", &l, "SIG").contains("(<code>SIG</code>)"));
    }

    #[test]
    fn whole_sol_groups_thousands() {
        assert_eq!(whole_sol(0), "0");
        assert_eq!(whole_sol(999_999_999_999), "999");
        assert_eq!(whole_sol(1_234_567_000_000_000), "1,234,567");
        assert_eq!(whole_sol(u64::MAX), "18,446,744,073");
    }

    #[test]
    fn failure_alerts_from_the_second_in_a_row_once_per_key_per_six_hours() {
        let (mut a, t) = (Alerts::new("mainnet", Pubkey::default()), Instant::now());
        // One failure alone is a blip: retries run first.
        assert!(a.failure("boom <x>", t).is_none());
        assert_eq!(
            a.failure("boom <x>", t + Duration::from_secs(1)).unwrap(),
            "❌ <b>mainnet</b>: epoch stakes crank failed\n<pre>boom &lt;x&gt;</pre>"
        );
        assert!(a.failure("boom <x>", t + Duration::from_secs(6 * 3600)).is_none());
        assert!(a.failure("other", t + Duration::from_secs(2)).is_some());
        assert!(a.failure("boom <x>", t + Duration::from_secs(1 + 6 * 3600)).is_some());
        assert_eq!(a.success().unwrap(), "✅ <b>mainnet</b>: epoch stakes crank recovered");
        assert!(a.success().is_none());
    }

    #[test]
    fn alternating_failures_do_not_realert() {
        let (mut a, t) = (Alerts::new("devnet", Pubkey::default()), Instant::now());
        let at = |s| t + Duration::from_secs(s);
        assert!(a.failure("A", at(0)).is_none());
        assert!(a.failure("A", at(1)).is_some());
        assert!(a.failure("B", at(2)).is_some());
        for i in 3..100 {
            assert!(a.failure(if i % 2 == 0 { "A" } else { "B" }, at(i)).is_none(), "re-alerted at {i}");
        }
    }

    #[test]
    fn a_single_blip_neither_alerts_nor_recovers() {
        let (mut a, t) = (Alerts::new("devnet", Pubkey::default()), Instant::now());
        assert!(a.failure("timeout", t).is_none());
        assert!(a.success().is_none());
        // The count starts over after a success.
        assert!(a.failure("timeout", t + Duration::from_secs(5)).is_none());
    }

    #[test]
    fn failure_dedup_ignores_volatile_numbers_and_addresses() {
        let (mut a, t) = (Alerts::new("devnet", Pubkey::default()), Instant::now());
        let sig = || Pubkey::new_unique().to_string();
        assert!(a.failure(&format!("tx {} expired at slot 100", sig()), t).is_none());
        assert!(a.failure(&format!("tx {} expired at slot 205", sig()), t).is_some());
        assert!(a.failure(&format!("tx {} expired at slot 309", sig()), t).is_none());
    }

    #[test]
    fn redacts_the_rpc_url_and_any_other_url() {
        let rpc = "https://rpc.example.com/?api-key=SECRET123";
        let text = format!("error sending request for url ({rpc}): operation timed out");
        assert_eq!(redact(&text, rpc), "error sending request for url (<rpc>): operation timed out");
        // reqwest normalizes URLs (a trailing slash), and other URLs may appear.
        let r = redact("url (https://rpc.example.com/v2/SECRET123/), then http://10.0.0.1:8899/x", "https://rpc.example.com/v2/SECRET123");
        assert!(!r.contains("SECRET123") && !r.contains("10.0.0.1"), "{r}");
        assert_eq!(r, "url (<rpc>), then <rpc>");
        assert_eq!(redact("no urls here", rpc), "no urls here");
    }

    #[test]
    fn dedup_key_replaces_addresses_then_numbers() {
        let sig = Pubkey::new_unique().to_string();
        assert_eq!(dedup_key(&format!("Custom(3) at {sig}, slot 42")), "Custom(#) at …, slot #");
        // Shorter base58-looking words keep their letters.
        assert_eq!(dedup_key("BlockhashNotFound 7"), "BlockhashNotFound #");
    }

    #[test]
    fn low_balance_once_a_day_and_again_after_a_top_up() {
        let payer = Pubkey::new_unique();
        let (mut a, t) = (Alerts::new("testnet", payer), Instant::now());
        let first = a.balance(100_000_000, 500_000_000, t).unwrap();
        assert_eq!(
            first,
            format!("⚠️ <b>testnet</b>: crank balance is low: <b>0.1000 SOL</b> (alert below 0.5000)\nTop up <code>{payer}</code>")
        );
        assert!(a.balance(90_000_000, 500_000_000, t + Duration::from_secs(24 * 3600 - 1)).is_none());
        assert!(a.balance(90_000_000, 500_000_000, t + Duration::from_secs(24 * 3600)).is_some());
        assert!(a.balance(500_000_000, 500_000_000, t + Duration::from_secs(24 * 3600 + 1)).is_none());
        assert!(a.balance(1, 500_000_000, t + Duration::from_secs(24 * 3600 + 2)).is_some());
    }

    #[test]
    fn describe_keeps_the_last_eight_logs_and_caps_length() {
        let logs: Vec<String> = (0..12).map(|i| format!("log {i}")).collect();
        let d = describe(&Error::Simulation { err: "Custom(3)".into(), logs });
        assert_eq!(d.lines().next(), Some("Custom(3)"));
        assert_eq!(d.lines().count(), 9);
        assert!(d.ends_with("log 11"));
        assert!(describe(&Error::Quote("é".repeat(4000))).chars().count() <= 3000);
    }

    #[test]
    fn escape_html_escapes_markup_only() {
        assert_eq!(escape_html("a & <b> \"c\""), "a &amp; &lt;b&gt; \"c\"");
    }
}
