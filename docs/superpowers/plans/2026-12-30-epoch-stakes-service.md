# epoch-stakes-service Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A small Rust process, one pod per network in Blueshift k8s, that keeps the epoch-stakes program's `current` set on the clock epoch, alerts on Telegram like the GitHub crank, and serves `/health` for the uptime monitor and `/metrics` for Prometheus.

**Architecture:** A new workspace crate `service/` (lib + bin) on `epoch_stakes_sdk::client::EpochStakesClient`. All decisions (health, next sleep, alert dedup, message text) are pure functions over plain structs, tested without a network. A thin async loop does the RPC calls and feeds those functions. An axum server reads the shared status. k8s manifests follow `is-solana-quantum-yet/k8s/base` (envsubst, ghcr, `KUBE_CONFIG`), with one env file per network.

**Tech Stack:** Rust edition 2024 (toolchain 1.100), tokio, clap 4 (derive, env), axum 0.8 (as in afterglow's coordinator), reqwest 0.12 (rustls, json; already in the lockfile through solana-rpc-client), serde_json, tracing. Docker (distroless cc), k8s, GitHub Actions.

**Spec:** `/Users/elon/dev/blueshift/pq-quorum/docs/superpowers/specs/2026-12-30-afterglow-split-design.md`, Part 7 (and Parts 9 to 13). Copy the GitHub crank's alert text from `/Users/elon/dev/blueshift/epoch-stakes-crank/src/main.ts` and `src/notify.ts`.

## Before Task 1 (executor: check, then stop if it fails)

- Both `epoch-stakes-program` (on `master`) and `epoch-stakes-crank` (on `main`) have **uncommitted changes by the user** (v1 transactions in both SDKs) as of 2026-12-30. Do not stash, commit, or discard them. Ask the user to land them first. This plan builds on `sdk/rust/src/client.rs` with those changes (`send` simulates and sizes v1 transactions; `Error::Simulation { err, logs }` exists).
- Then: `git -C /Users/elon/dev/blueshift/epoch-stakes-program switch -c feat/epoch-stakes-service master`.

## Global Constraints

- One process per network (mainnet, devnet, testnet), `replicas: 1`, `strategy: Recreate`.
- Each network has its own crank keypair, RPC and sigmabuffer. The keys are **new**, not the GitHub crank's. Setup deploys one sigmabuffer per new key (about 0.006 SOL each) and funds each key (about 1 SOL).
- Loop: read the clock epoch and `current`; if `current` is behind, run `crank()`; retry failures with backoff **up to 30 s**; sleep **60 s** normally, **5 s from 30 s before the epoch boundary until `current` holds the new epoch**.
- Alerts: Telegram, the same messages and dedup rules as the TS crank: stake set rolled; sigmabuffer deployed; low balance **at most once a day** per cluster, and again at once after a top-up and a new drop; failure **on first sight or change, then every 6 h**; recovery. Alert state in memory; a restart may repeat one alert.
- `GET /health` on port **8080**: **200** `{"epoch":N,"current":N,"balance_sol":x}` when the last check succeeded **less than 3 minutes ago** and `current` holds the clock epoch, or the epoch began **less than 10 minutes ago**. **503** with the reason otherwise: check failing, `current` behind past the grace period, or balance below the threshold.
- `/metrics` exports epoch, `current` epoch, lag, balance and crank duration for Prometheus.
- Keys: GitHub Actions secrets pushed into plain k8s secrets. Balances stay small (a few SOL).
- Anti-goals: a failure on one network must not affect another network; a green `/health` while the thing it watches is broken.
- The GitHub crank keeps `workflow_dispatch`; its `schedule` goes only after the service runs on all three networks.
- Git: no `Co-Authored-By` or "Generated with" lines in commits or PRs. Base branch in `epoch-stakes-program` is `master`; in `epoch-stakes-crank` it is `main` (checked: `origin/HEAD -> main`).
- Mainnet actions (funding, secrets, deploys, enabling the network) happen only with the user.
- Decided here (spec silent; Part 13 leaves constants and names to the builder): slot duration estimate **400 ms**; retry backoff starts at **1 s** and doubles to the 30 s cap; low-balance threshold `LOW_BALANCE_SOL` default **0.5** (the TS crank's default), the same threshold for alerts and `/health`; Telegram request timeout **10 s**.

## Review Focus

1. **Error text with volatile parts** (signatures, slots, blockhashes) would re-alert on every 1 to 30 s retry, since dedup compares messages. Expected: one alert per distinct failure. Dedup compares a normalized key (Task 5 test `failure_dedup_ignores_volatile_numbers_and_addresses`); the alert still shows the full text.
2. **Empty environment variables.** k8s envsubst and GitHub pass unset values as `""`. Expected: treated as unset, not a parse error that crash-loops the pod (Task 2 test `empty_optional_values_are_unset`).
3. **`current` missing or undecodable** on a network (fresh state accounts). Expected: treated as behind, `"current":null` in `/health`, the 10-minute grace still applies, no panic (Task 3 and Task 4 tests).
4. **An RPC node behind the cluster** (load-balanced RPC) reports a clock epoch lower than `current`. Expected: `current` counts as holding the epoch, lag is 0, no crank, no underflow (Task 3 test `current_ahead_of_clock_holds_with_zero_lag`).
5. **Telegram down or slow.** Expected: the loop and `/health` are unaffected; the failure is logged (Task 6 test `send_to_unreachable_telegram_returns`).

---

## File Structure

`epoch-stakes-program` (all new unless marked):

| Path | Responsibility |
|---|---|
| `Cargo.toml` (modify) | add `service` to `members` and `default-members` |
| `sdk/rust/src/cli.rs` | keypair and optional-pubkey parsing shared by crank and service (moved from `crank/src/main.rs`) |
| `sdk/rust/src/client.rs` (modify) | `CrankOutcome::Updated` carries the published `StakeList` |
| `crank/src/main.rs` (modify) | use `epoch_stakes_sdk::cli`, new `Updated` shape |
| `service/Cargo.toml` | crate `epoch-stakes-service`, lib + bin |
| `service/src/config.rs` | clap `Args`, `Config::from_args`, SOL parsing, explorer links |
| `service/src/schedule.rs` | `Observation`, epoch timing, `next_sleep` |
| `service/src/health.rs` | `Status`, `health()` |
| `service/src/alerts.rs` | message text, `Alerts` dedup, `describe`, `top_count` |
| `service/src/telegram.rs` | `Notifier`: log + Telegram send |
| `service/src/metrics.rs` | Prometheus text rendering |
| `service/src/http.rs` | axum router for `/health`, `/metrics` |
| `service/src/run.rs` | one check against RPC + the loop |
| `service/src/lib.rs`, `service/src/main.rs` | module list; wiring |
| `service/Dockerfile`, `.dockerignore` | image |
| `k8s/base/{deployment,service,ingress}.yaml` | manifests with `${NETWORK}` placeholders |
| `k8s/networks/{devnet,testnet,mainnet}.env` | per-network values |
| `.github/workflows/deploy-service.yml` | test, build, push, per-network deploy |
| `scripts/e2e.sh` (modify) | service phase on the local validator |
| `README.md` (modify) | Maintenance section: the service is production |

`epoch-stakes-crank`: `.github/workflows/crank.yml`, `README.md` (Task 11 only).

Tests live in `#[cfg(test)] mod tests` inside each module, as `sdk/rust/src/client.rs` does. Run service tests with `cargo test -p epoch-stakes-service` (`cargo test --workspace` also needs the SBF build for `sdk/rust/tests/mainnet.rs`).

---

### Task 1: SDK: shared CLI parsing; `Updated` carries the list

The roll alert needs total stake and top-N counts from the list just published (the TS crank stopped reading back because a node may not have seen the update). The service also needs the crank's keypair and `--sigmabuffer` handling.

**Files:**
- Create: `sdk/rust/src/cli.rs`
- Modify: `sdk/rust/src/lib.rs` (add `#[cfg(feature = "client")] pub mod cli;`), `sdk/rust/Cargo.toml` (`serde_json = { version = "1", optional = true }`, add `"dep:serde_json"` to the `client` feature), `sdk/rust/src/client.rs:114-119,419`, `crank/src/main.rs`, `crank/Cargo.toml` (drop `serde_json`)

**Interfaces:**
- Produces:
  - `epoch_stakes_sdk::cli::load_keypair(value: &str) -> Result<Keypair, String>`: a JSON byte array, or a path to a file holding one (`~/` expanded). Same behavior as the crank's today.
  - `epoch_stakes_sdk::cli::expand_home(path: &str, home: Option<&str>) -> String`
  - `epoch_stakes_sdk::cli::optional_pubkey(value: Option<&str>) -> Result<Option<Pubkey>, String>`: `None`, empty or whitespace gives `Ok(None)`; otherwise parse or `Err("invalid address: ...")`.
  - `CrankOutcome::Updated { list: StakeList, signature: Signature }` (replaces `{ epoch, entries, signature }`; `UpToDate { epoch }` unchanged).

- [ ] **Step 1: Write the failing tests in `sdk/rust/src/cli.rs`**

```rust
#[test]
fn loads_inline_json_and_files() {
    use solana_signer::Signer;
    let k = Keypair::new();
    let json = serde_json::to_string(&k.to_bytes().to_vec()).unwrap();
    assert_eq!(load_keypair(&json).unwrap().pubkey(), k.pubkey());
    let path = std::env::temp_dir().join(format!("cli-test-{}.json", k.pubkey()));
    std::fs::write(&path, &json).unwrap();
    assert_eq!(load_keypair(path.to_str().unwrap()).unwrap().pubkey(), k.pubkey());
    assert!(load_keypair("[1,2,3]").unwrap_err().contains("invalid keypair"));
}

#[test]
fn expands_only_a_leading_tilde() {
    assert_eq!(expand_home("~/k.json", Some("/home/a")), "/home/a/k.json");
    assert_eq!(expand_home("/x/~/k.json", Some("/home/a")), "/x/~/k.json");
    assert_eq!(expand_home("~/k.json", None), "~/k.json");
}

#[test]
fn optional_pubkey_treats_blank_as_unset() {
    assert_eq!(optional_pubkey(None).unwrap(), None);
    assert_eq!(optional_pubkey(Some("  ")).unwrap(), None);
    assert_eq!(optional_pubkey(Some(&crate::PROGRAM_ID.to_string())).unwrap(), Some(crate::PROGRAM_ID));
    assert!(optional_pubkey(Some("nope")).is_err());
}
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-sdk --lib cli`
Expected: FAIL to compile (`cli` module / functions not found).

- [ ] **Step 3: Implement `cli.rs`** by moving `load_keypair` and `shellexpand` (renamed `expand_home`, home passed in; `load_keypair` passes `std::env::var("HOME").ok()`) out of `crank/src/main.rs`, plus `optional_pubkey`.

- [ ] **Step 4: Change `CrankOutcome::Updated`** to `{ list: StakeList, signature: Signature }` in `client.rs` (built in `crank()` from the list it published). Update `crank/src/main.rs`: import from `epoch_stakes_sdk::cli`, keep the printed line exactly `updated: epoch {}, {} vote accounts, signature {}` (from `list.epoch`, `list.entries.len()`), and replace its inline sigmabuffer parsing with `optional_pubkey` (error text stays `invalid --sigmabuffer: {e}`).

- [ ] **Step 5: Run to verify**

Run: `cargo test -p epoch-stakes-sdk --lib && cargo build -p epoch-stakes-crank`
Expected: all pass; crank builds. (`scripts/e2e.sh` greps `updated: epoch $e`; the line is unchanged.)

- [ ] **Step 6: Commit**

```bash
git add sdk/rust crank Cargo.lock
git commit -m "SDK: shared CLI parsing; Updated carries the published list"
```

---

### Task 2: Service crate and configuration

**Files:**
- Create: `service/Cargo.toml`, `service/src/lib.rs`, `service/src/main.rs` (stub `fn main() {}` until Task 7), `service/src/config.rs`
- Modify: `Cargo.toml` (members, default-members)

**Interfaces:**
- Consumes: `epoch_stakes_sdk::cli::optional_pubkey` (Task 1).
- Produces:
  - `pub struct Args` (clap derive). Every flag also reads its env var: `--url RPC_URL` (required, no default: a service must not fall back to devnet), `--keypair CRANK_KEYPAIR` (required), `--network NETWORK` (required), and as `Option<String>`: `--priority-fee PRIORITY_FEE`, `--quote-batch QUOTE_BATCH`, `--sigmabuffer SIGMABUFFER`, `--low-balance-sol LOW_BALANCE_SOL`, `--telegram-bot-token TELEGRAM_BOT_TOKEN`, `--telegram-chat-id TELEGRAM_CHAT_ID`, `--telegram-api-url TELEGRAM_API_URL`, `--port PORT`.
  - `pub struct Config { pub rpc_url: String, pub keypair: String, pub network: String, pub priority_fee: Option<u64>, pub quote_batch: usize, pub sigmabuffer: Option<Pubkey>, pub low_balance: u64, pub telegram: Option<TelegramConfig>, pub port: u16 }`
  - `pub struct TelegramConfig { pub token: String, pub chat_id: String, pub api_url: String }`
  - `impl Config { pub fn from_args(args: Args) -> Result<Config, String> }`: blank means unset for every optional value; defaults `quote_batch = epoch_stakes_sdk::client::QUOTE_BATCH`, `low_balance = 0.5 SOL`, `api_url = "https://api.telegram.org"`, `port = 8080`; token and chat id both or neither (error text `set both TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID, or neither`); `network` lowercased and trimmed.
  - `pub fn parse_sol(value: &str, name: &str) -> Result<u64, String>`: exact decimal, up to 9 fraction digits (port of `solToLamports`), error `"{name} must be a SOL amount like 0.5, not \"{value}\""`.
  - `pub fn explorer_tx(network: &str, signature: &str) -> Option<String>`: `https://explorer.solana.com/tx/{sig}` + `""` / `"?cluster=devnet"` / `"?cluster=testnet"` for mainnet / devnet / testnet; `None` for any other network.

- [ ] **Step 1: Write the failing tests in `config.rs`**

```rust
fn args(extra: &[&str]) -> Args {
    let mut v = vec!["svc", "--url", "http://x", "--keypair", "[1]", "--network", " Devnet "];
    v.extend_from_slice(extra);
    Args::try_parse_from(v).unwrap()
}

#[test]
fn defaults() {
    let c = Config::from_args(args(&[])).unwrap();
    assert_eq!((c.network.as_str(), c.port, c.low_balance, c.priority_fee), ("devnet", 8080, 500_000_000, None));
    assert_eq!(c.quote_batch, epoch_stakes_sdk::client::QUOTE_BATCH);
    assert!(c.telegram.is_none() && c.sigmabuffer.is_none());
}

#[test]
fn empty_optional_values_are_unset() {
    let c = Config::from_args(args(&["--priority-fee", "", "--sigmabuffer", " ", "--low-balance-sol", "",
        "--telegram-bot-token", "", "--telegram-chat-id", "", "--port", ""])).unwrap();
    assert_eq!((c.priority_fee, c.sigmabuffer, c.low_balance, c.port), (None, None, 500_000_000, 8080));
}

#[test]
fn telegram_needs_both() {
    assert!(Config::from_args(args(&["--telegram-bot-token", "t"])).unwrap_err().contains("or neither"));
    let c = Config::from_args(args(&["--telegram-bot-token", "t", "--telegram-chat-id", "-100"])).unwrap();
    assert_eq!(c.telegram.unwrap().api_url, "https://api.telegram.org");
}

#[test]
fn parses_sol_exactly() {
    assert_eq!(parse_sol("0.5", "X"), Ok(500_000_000));
    assert_eq!(parse_sol("2", "X"), Ok(2_000_000_000));
    assert_eq!(parse_sol("0.000000001", "X"), Ok(1));
    assert!(parse_sol("1.0000000001", "X").is_err());
    assert!(parse_sol("-1", "X").unwrap_err().contains("X must be a SOL amount"));
}

#[test]
fn explorer_links() {
    assert_eq!(explorer_tx("mainnet", "S").as_deref(), Some("https://explorer.solana.com/tx/S"));
    assert_eq!(explorer_tx("devnet", "S").as_deref(), Some("https://explorer.solana.com/tx/S?cluster=devnet"));
    assert_eq!(explorer_tx("localnet", "S"), None);
}
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-service`
Expected: FAIL (crate or items missing).

- [ ] **Step 3: Create the crate and implement `config.rs`.** `service/Cargo.toml`: package `epoch-stakes-service`, workspace version/license/edition; deps `epoch-stakes-sdk`, `solana-keypair`, `solana-pubkey`, `solana-signer`, `solana-signature` (workspace), `clap = { version = "4", features = ["derive", "env"] }`, `tokio = { version = "1", features = ["macros", "rt-multi-thread", "time", "net", "sync"] }`, `axum = "0.8"`, `reqwest = { version = "0.12", default-features = false, features = ["json", "rustls-tls"] }`, `serde_json = "1"`, `tracing = "0.1"`, `tracing-subscriber = { version = "0.3", features = ["env-filter"] }`; dev-deps `tower = { version = "0.5", features = ["util"] }`, `http-body-util = "0.1"`. `lib.rs` declares `pub mod config;` (later tasks add their modules).

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p epoch-stakes-service`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock service
git commit -m "service: crate and configuration"
```

---

### Task 3: Schedule: epoch timing and next sleep

**Files:**
- Create: `service/src/schedule.rs` (add `pub mod schedule;` to `lib.rs`)

**Interfaces:**
- Produces:
  - Constants: `SLOT_DURATION = 400 ms`, `NORMAL_INTERVAL = 60 s`, `FAST_INTERVAL = 5 s`, `FAST_WINDOW = 30 s`, `FIRST_BACKOFF = 1 s`, `MAX_BACKOFF = 30 s` (all `Duration`).
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub struct Observation { pub epoch: u64, pub current: Option<u64>, pub balance: u64, pub slot_index: u64, pub slots_in_epoch: u64 }` (`epoch`, `slot_index`, `slots_in_epoch` from `getEpochInfo`; `current` is the decoded `current` set's epoch; `balance` in lamports).
  - `impl Observation { pub fn holds_epoch(&self) -> bool; pub fn lag(&self) -> u64; pub fn since_epoch_start(&self) -> Duration; pub fn until_boundary(&self) -> Duration }`: `holds_epoch` is `current >= Some(epoch)`; `lag` is `epoch.saturating_sub(current.unwrap_or(0))`; `since_epoch_start` is `slot_index` slots and `until_boundary` is `slots_in_epoch - slot_index` slots (saturating), each slot `SLOT_DURATION`.
  - `pub fn next_sleep(last: Option<&Observation>, consecutive_failures: u32) -> Duration`

`next_sleep` rules, in order: failures > 0 gives `min(FIRST_BACKOFF * 2^(failures-1), MAX_BACKOFF)` (no overflow at large counts); no observation gives `FAST_INTERVAL`; `!holds_epoch()` gives `FAST_INTERVAL`; `until_boundary() <= FAST_WINDOW` gives `FAST_INTERVAL`; otherwise `clamp(until_boundary() - FAST_WINDOW, FAST_INTERVAL, NORMAL_INTERVAL)`, so the loop wakes as the 30 s window opens instead of up to 60 s into it.

- [ ] **Step 1: Write the failing tests**

```rust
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
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-service schedule`
Expected: FAIL (module missing).

- [ ] **Step 3: Implement `schedule.rs`** per the Interfaces block.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p epoch-stakes-service schedule`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add service/src
git commit -m "service: epoch timing and next sleep"
```

---

### Task 4: Health

**Files:**
- Create: `service/src/health.rs` (add `pub mod health;`)

**Interfaces:**
- Consumes: `Observation` (Task 3).
- Produces:
  - `FRESHNESS = 180 s`, `GRACE = 600 s`.
  - `#[derive(Default)] pub struct Status { pub last_check_at: Option<Instant>, pub last_error: Option<String>, pub observation: Option<Observation>, pub observed_at: Option<Instant>, pub consecutive_failures: u32, pub crank_duration: Option<Duration> }`
  - `impl Status { pub fn record_success(&mut self, observation: Observation, now: Instant); pub fn record_failure(&mut self, error: String, now: Instant) }`: success sets `last_check_at`, `observation`, `observed_at`, clears `last_error` and `consecutive_failures`; failure sets `last_check_at` and `last_error`, increments `consecutive_failures` (saturating), and keeps the last observation.
  - `pub struct Health { pub code: u16, pub body: serde_json::Value }`
  - `pub fn health(status: &Status, now: Instant, low_balance: u64) -> Health`

`health` returns the first that applies (spec 7.3: green needs a successful check less than 3 minutes old; a single failed check inside that window stays green, retries run with backoff, and three minutes without a success turn it red with the last error as the reason):
1. no check yet: 503 `{"reason":"no check has completed yet"}`
2. `now - observed_at >= FRESHNESS` and `last_error` is `Some(e)`: 503 `{"reason":"check failing: {e}"}`
3. `now - observed_at >= FRESHNESS`: 503 `{"reason":"last successful check was {s} s ago"}` (the loop is stuck)
4. not `holds_epoch()` and `since_epoch_start() + (now - observed_at) >= GRACE`: 503 `{"reason":"current is at epoch {c or none}, clock epoch {e}, {m} min into the epoch"}`
5. `balance < low_balance`: 503 `{"reason":"balance {x} SOL is below the threshold {y} SOL"}` (4 decimals)
6. otherwise 200 `{"epoch":e,"current":c,"balance_sol":balance/1e9}` (`current` is `null` when missing).

- [ ] **Step 1: Write the failing tests**

```rust
const LOW: u64 = 500_000_000;
fn obs(current: Option<u64>, slot_index: u64, balance: u64) -> Observation {
    Observation { epoch: 10, current, balance, slot_index, slots_in_epoch: 432_000 }
}
fn ok(o: Observation, t: Instant) -> Status { let mut s = Status::default(); s.record_success(o, t); s }
fn reason(h: &Health) -> &str { h.body["reason"].as_str().unwrap() }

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
fn red_when_the_last_check_is_three_minutes_old() {
    let t = Instant::now();
    let h = health(&ok(obs(Some(10), 5_000, LOW), t), t + Duration::from_secs(180), LOW);
    assert_eq!(h.code, 503);
    assert!(reason(&h).starts_with("last successful check was 180 s ago"));
}

#[test]
fn behind_is_green_for_ten_minutes_of_epoch() {
    let t = Instant::now();
    // 1_400 slots = 560 s into the epoch when observed: still in grace 30 s later.
    let h = health(&ok(obs(Some(9), 1_400, LOW), t), t + Duration::from_secs(30), LOW);
    assert_eq!(h.code, 200);
    // 40 s later the epoch is 600 s old (and the check is still fresh): red.
    let h = health(&ok(obs(Some(9), 1_400, LOW), t), t + Duration::from_secs(40), LOW);
    assert_eq!((h.code, reason(&h)), (503, "current is at epoch 9, clock epoch 10, 10 min into the epoch"));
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
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-service health`
Expected: FAIL (module missing).

- [ ] **Step 3: Implement `health.rs`.** Format SOL as `{:.4}` of `lamports as f64 / 1e9` (shared helper `alerts::sol` comes in Task 5; define `pub fn sol(lamports: u64) -> String` here in `health.rs` and have Task 5 use it). Minutes in rule 4 are whole minutes, rounded down.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p epoch-stakes-service health`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add service/src
git commit -m "service: health"
```

---

### Task 5: Alert text and dedup

**Files:**
- Create: `service/src/alerts.rs` (add `pub mod alerts;`)

**Interfaces:**
- Consumes: `health::sol` (Task 4), `config::explorer_tx` (Task 2), `StakeList`, `Threshold`, `client::Error` (SDK).
- Produces:
  - `ERROR_REPEAT = 6 h`, `LOW_BALANCE_REPEAT = 24 h`.
  - `pub fn escape_html(text: &str) -> String` (`&`, `<`, `>` only, as `notify.ts`).
  - `pub fn whole_sol(lamports: u64) -> String`: integer SOL, comma thousands separators (`1,234,567`).
  - `pub fn top_count(list: &StakeList, threshold: Threshold) -> usize` (port of `summary.ts`, using `Threshold::is_met`).
  - `pub fn tx_link(network: &str, signature: &str) -> String`: `<a href="{explorer}">tx</a>`, or `<code>{signature}</code>` without an explorer.
  - `pub fn roll_message(network: &str, list: &StakeList, signature: &str) -> String`
  - `pub fn describe(error: &epoch_stakes_sdk::client::Error) -> String`: `Display`, except `Simulation { err, logs }` gives `err` then the last 8 log lines, newline-joined; truncated to 3000 chars on a char boundary (as `describe` in `main.ts`).
  - `pub fn dedup_key(message: &str) -> String`: first base58 runs of 32 or more chars become `…`, then digit runs become `#` (in that order, since base58 contains digits).
  - `pub struct Alerts` with `pub fn new(network: &str, payer: Pubkey) -> Self` and:
    - `pub fn failure(&mut self, message: &str, now: Instant) -> Option<String>`
    - `pub fn success(&mut self) -> Option<String>`
    - `pub fn balance(&mut self, lamports: u64, threshold: u64, now: Instant) -> Option<String>`

Exact text (copied from `epoch-stakes-crank/src/main.ts` and `notify.ts`; `{name}` is `escape_html(network)`):

```text
🔄 <b>{name}</b>: rolled epoch stakes to epoch <b>{epoch}</b> ({link})\n{count} validators, {whole_sol(total)} SOL staked\n>2/3: top {n1} · 60%: top {n2} · 80%: top {n3}
⚠️ <b>{name}</b>: crank balance is low: <b>{sol(balance)} SOL</b> (alert below {sol(threshold)})\nTop up <code>{payer}</code>
❌ <b>{name}</b>: epoch stakes crank failed\n<pre>{escape_html(message)}</pre>
✅ <b>{name}</b>: epoch stakes crank recovered
```

(n1, n2, n3 are `top_count` for `Supermajority`, `AlpenglowSlow`, `AlpenglowFast`.) The fifth TS alert, `🛠 ... deployed the crank's sigmabuffer ...`, is sent by whatever deploys the sigmabuffer. Ruling: the service never deploys one (the Rust SDK and the Rust `sigmabuffer` crate cannot; only `@blueshift-gg/sigmabuffer` can), so setup deploys it with the TS crank (Task 10), which sends that alert itself. The service has no deploy path and no 🛠 alert.

Dedup, as `Notifier` in `notify.ts`: `failure` alerts if there is no error, its `dedup_key` differs, or `ERROR_REPEAT` has passed, then stores `(key, now)`; `success` returns the recovery text only if an error was stored, and clears it; `balance` below `threshold` alerts if none was sent within `LOW_BALANCE_REPEAT`, at or above it clears the timestamp (so the next drop alerts at once) and returns `None`.

- [ ] **Step 1: Write the failing tests**

```rust
fn list(stakes: &[u64]) -> StakeList {
    let entries = stakes.iter().map(|&stake| Entry { address: Pubkey::new_unique(), stake }).collect();
    StakeList { epoch: 812, total_stake: stakes.iter().sum(), entries }
}

#[test]
fn roll_message_matches_the_ts_crank() {
    let l = list(&[50_000_000_000_000_000, 25_000_000_000_000_000, 25_000_000_000_000_000]);
    assert_eq!(roll_message("devnet", &l, "SIG"),
        "🔄 <b>devnet</b>: rolled epoch stakes to epoch <b>812</b> (<a href=\"https://explorer.solana.com/tx/SIG?cluster=devnet\">tx</a>)\n\
         3 validators, 100,000,000 SOL staked\n>2/3: top 2 · 60%: top 2 · 80%: top 3");
    assert!(roll_message("localnet", &l, "SIG").contains("(<code>SIG</code>)"));
}

#[test]
fn failure_alerts_on_first_sight_change_and_every_six_hours() {
    let (mut a, t) = (Alerts::new("mainnet", Pubkey::default()), Instant::now());
    assert_eq!(a.failure("boom <x>", t).unwrap(),
        "❌ <b>mainnet</b>: epoch stakes crank failed\n<pre>boom &lt;x&gt;</pre>");
    assert!(a.failure("boom <x>", t + Duration::from_secs(6 * 3600 - 1)).is_none());
    assert!(a.failure("other", t + Duration::from_secs(1)).is_some());
    assert!(a.failure("other", t + Duration::from_secs(1 + 6 * 3600)).is_some());
    assert_eq!(a.success().unwrap(), "✅ <b>mainnet</b>: epoch stakes crank recovered");
    assert!(a.success().is_none());
}

#[test]
fn failure_dedup_ignores_volatile_numbers_and_addresses() {
    let (mut a, t) = (Alerts::new("devnet", Pubkey::default()), Instant::now());
    let sig1 = Pubkey::new_unique().to_string();
    let sig2 = Pubkey::new_unique().to_string();
    assert!(a.failure(&format!("tx {sig1} expired at slot 100"), t).is_some());
    assert!(a.failure(&format!("tx {sig2} expired at slot 205"), t).is_none());
}

#[test]
fn low_balance_once_a_day_and_again_after_a_top_up() {
    let payer = Pubkey::new_unique();
    let (mut a, t) = (Alerts::new("testnet", payer), Instant::now());
    let first = a.balance(100_000_000, 500_000_000, t).unwrap();
    assert_eq!(first, format!("⚠️ <b>testnet</b>: crank balance is low: <b>0.1000 SOL</b> (alert below 0.5000)\nTop up <code>{payer}</code>"));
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
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-service alerts`
Expected: FAIL (module missing).

- [ ] **Step 3: Implement `alerts.rs`** per the Interfaces block and the text above.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p epoch-stakes-service alerts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add service/src
git commit -m "service: alert text and dedup, as the GitHub crank"
```

---

### Task 6: Telegram, metrics and HTTP

**Files:**
- Create: `service/src/telegram.rs`, `service/src/metrics.rs`, `service/src/http.rs` (add the three modules)

**Interfaces:**
- Consumes: `TelegramConfig` (Task 2), `Status`, `health` (Task 4).
- Produces:
  - `pub struct Notifier` with `pub fn new(telegram: Option<TelegramConfig>) -> Self`, `pub fn body(chat_id: &str, html: &str) -> serde_json::Value` (associated fn) and `pub async fn send(&self, html: &str)`. `send` logs the text with tags stripped, then POSTs `{api_url}/bot{token}/sendMessage` with `{"chat_id","text","parse_mode":"HTML","link_preview_options":{"is_disabled":true}}` and a 10 s timeout. Errors and non-2xx are logged, never returned.
  - `pub fn render(network: &str, status: &Status) -> String`: Prometheus text, each sample labeled `network="{network}"`, gauges only when known: `epoch_stakes_clock_epoch`, `epoch_stakes_current_epoch`, `epoch_stakes_lag_epochs`, `epoch_stakes_payer_balance_lamports`, `epoch_stakes_crank_duration_seconds`, plus `epoch_stakes_check_failures_consecutive` always. Each with `# TYPE ... gauge`.
  - `pub struct Shared { pub network: String, pub low_balance: u64, pub status: std::sync::Mutex<Status> }`
  - `pub fn router(shared: Arc<Shared>) -> axum::Router`: `GET /health` gives `health(..., Instant::now(), low_balance)` as JSON with its code; `GET /metrics` gives `render` as `text/plain; version=0.0.4`.

- [ ] **Step 1: Write the failing tests**

```rust
// telegram.rs
#[test]
fn body_matches_the_ts_crank() {
    assert_eq!(Notifier::body("-100", "<b>x</b>"), serde_json::json!({
        "chat_id": "-100", "text": "<b>x</b>", "parse_mode": "HTML",
        "link_preview_options": {"is_disabled": true}}));
}

#[tokio::test]
async fn send_to_unreachable_telegram_returns() {
    let n = Notifier::new(Some(TelegramConfig { token: "t".into(), chat_id: "1".into(), api_url: "http://127.0.0.1:9".into() }));
    tokio::time::timeout(Duration::from_secs(15), n.send("hi")).await.expect("send must not hang");
}

// metrics.rs
#[test]
fn renders_known_gauges_with_the_network_label() {
    let mut s = Status::default();
    assert!(!render("devnet", &s).contains("epoch_stakes_clock_epoch"));
    s.record_success(Observation { epoch: 10, current: Some(9), balance: 7, slot_index: 1, slots_in_epoch: 2 }, Instant::now());
    s.crank_duration = Some(Duration::from_millis(1500));
    let m = render("devnet", &s);
    for line in ["epoch_stakes_clock_epoch{network=\"devnet\"} 10", "epoch_stakes_current_epoch{network=\"devnet\"} 9",
                 "epoch_stakes_lag_epochs{network=\"devnet\"} 1", "epoch_stakes_payer_balance_lamports{network=\"devnet\"} 7",
                 "epoch_stakes_crank_duration_seconds{network=\"devnet\"} 1.5", "epoch_stakes_check_failures_consecutive{network=\"devnet\"} 0"] {
        assert!(m.lines().any(|l| l == line), "missing {line} in\n{m}");
    }
}

// http.rs (tower::ServiceExt::oneshot, no socket)
#[tokio::test]
async fn health_is_503_until_a_check_then_200() {
    let shared = Arc::new(Shared { network: "devnet".into(), low_balance: 1, status: Default::default() });
    let (code, body) = get(router(shared.clone()), "/health").await;
    assert_eq!((code, body["reason"].as_str()), (503, Some("no check has completed yet")));
    shared.status.lock().unwrap().record_success(
        Observation { epoch: 3, current: Some(3), balance: 2, slot_index: 0, slots_in_epoch: 10 }, Instant::now());
    let (code, body) = get(router(shared), "/health").await;
    assert_eq!((code, body["epoch"].as_u64()), (200, Some(3)));
}
```

(`get` is a test helper in `http.rs` returning `(u16, serde_json::Value)`.)

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p epoch-stakes-service -- telegram metrics http`
Expected: FAIL (modules missing).

- [ ] **Step 3: Implement the three modules** per the Interfaces block. Never hold the `Mutex` across an `.await`.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p epoch-stakes-service`
Expected: PASS (all tasks so far).

- [ ] **Step 5: Commit**

```bash
git add service Cargo.lock
git commit -m "service: Telegram, metrics and the health server"
```

---

### Task 7: The check, the loop and `main`

This is the only code that touches RPC; its logic lives in Tasks 3 to 5, and Task 8 tests it end to end.

**Files:**
- Create: `service/src/run.rs` (add `pub mod run;`)
- Modify: `service/src/main.rs`

**Interfaces:**
- Consumes: everything above; `EpochStakesClient::{new, rpc, payer, fetch, crank}`, `CrankOutcome`.
- Produces:
  - `pub struct CheckReport { pub observation: Observation, pub outcome: Option<CrankOutcome>, pub crank_duration: Option<Duration> }`
  - `pub struct CheckFailure { pub error: epoch_stakes_sdk::client::Error, pub balance: Option<u64> }`
  - `pub async fn check(client: &EpochStakesClient) -> Result<CheckReport, CheckFailure>`
  - `pub async fn run(client: EpochStakesClient, shared: Arc<Shared>, mut alerts: Alerts, notifier: Notifier) -> !`

`check`: (1) `get_epoch_info` and `fetch()` (any error: failure, then still try the balance); (2) if `current` does not hold the epoch, time `crank()`; on `Updated { list, .. }` or `UpToDate { epoch }` set `observation.current` to that epoch; on error, failure; (3) `get_balance(payer)` last, as the TS crank checks balance after the work.

`run` loop: `check`; record into `shared.status` under the lock (`record_success` / `record_failure(describe(&e))`, plus `crank_duration`); then, outside the lock, send in this order whatever `Alerts` returns: roll (`roll_message` on `Updated`), low balance (`alerts.balance` whenever a balance was read), failure or recovery; log each outcome with `tracing`; sleep `next_sleep(observation, consecutive_failures)`.

`main`: `tracing_subscriber` with `RUST_LOG` (default `info`); `Config::from_args(Args::parse())`; `load_keypair`; build the client with `priority_fee`, `quote_batch`, `sigmabuffer`; log `cranking {network} as {payer} via sigmabuffer {program}` (or `via a loader-v3 buffer`); bind `0.0.0.0:{port}` and serve `router` in a spawned task; `run`. A bad config or keypair exits non-zero before binding. Never log the keypair or the Telegram token.

- [ ] **Step 1: Build**

Run: `cargo build -p epoch-stakes-service && cargo clippy -p epoch-stakes-service -- -D warnings`
Expected: success, no warnings.

- [ ] **Step 2: Smoke-run read-only against devnet with an unfunded throwaway key**

```bash
solana-keygen new --no-bip39-passphrase -s -o /tmp/svc-smoke.json
RPC_URL=https://api.devnet.solana.com CRANK_KEYPAIR=/tmp/svc-smoke.json NETWORK=devnet \
  target/debug/epoch-stakes-service & sleep 15
curl -s -w ' %{http_code}\n' localhost:8080/health
curl -s localhost:8080/metrics | grep epoch_stakes_
kill %1; rm /tmp/svc-smoke.json
```

Expected: `/health` is 503 with reason `balance 0.0000 SOL is below the threshold 0.5000 SOL` (devnet's `current` is kept current by the GitHub crank, so no crank runs and nothing is spent); `/metrics` shows the clock and current epochs. If devnet happens to be behind, the crank fails on fees: reason starts with `check failing:`, also acceptable; nothing is sent from an empty account.

- [ ] **Step 3: Commit**

```bash
git add service
git commit -m "service: check loop and main"
```

---

### Task 8: End to end on the local validator

`scripts/e2e.sh` already runs both cranks on a `solana-test-validator` with 64-slot epochs and a sigmabuffer built for its payer. Add a service phase after the four crank epochs. This covers the release gate "each `/health` goes red when its condition breaks (killed RPC, stale epoch, drained payer) and green again after" locally; stale epoch is a backstop that only shows while checks fail, so it is pinned by Task 4's unit tests, not here.

**Files:**
- Modify: `scripts/e2e.sh`

**Interfaces:**
- Consumes: the `epoch-stakes-service` binary and its env vars (Task 2).

- [ ] **Step 1: Add the phase.** Build `epoch-stakes-service` next to the crank. Start a mock Telegram (a `python3` `http.server` handler that appends each POST body as a line to `$WORK/telegram.jsonl` and answers `{"ok":true}`) on `RPC_PORT+50`. Extend `cleanup` to kill the mock and both services. Then:
  1. `next_epoch`; start service A (`RPC_URL=$URL CRANK_KEYPAIR=$PAYER SIGMABUFFER=$SIGMABUFFER NETWORK=localnet TELEGRAM_BOT_TOKEN=t TELEGRAM_CHAT_ID=1 TELEGRAM_API_URL=http://127.0.0.1:<mock> PORT=<RPC_PORT+51>`). Within 30 s: `/health` is 200 with `epoch == current == $(epoch)`; `telegram.jsonl` has `rolled epoch stakes to epoch <b>$E</b>`; `assert_buffer_closed $E`.
  2. Wait for the next epoch; within 30 s `/health` shows the new epoch and a second roll message is logged (A follows the boundary on its own).
  3. Start service B with a fresh unfunded key on `RPC_PORT+52`, no sigmabuffer. Within 10 s: 503 with reason containing `below the threshold`. After 10 more seconds, exactly one `crank balance is low` line came from B. Kill B before the next boundary.
  4. `kill -STOP $VALIDATOR`. Within 90 s A's `/health` is 503 with reason starting `check failing:` and `telegram.jsonl` has `epoch stakes crank failed`. `kill -CONT $VALIDATOR`. Within 90 s A is 200 again and `epoch stakes crank recovered` is logged.
  5. `echo "== service e2e passed"`.

- [ ] **Step 2: Run**

Run: `cargo build-sbf --manifest-path program/Cargo.toml && scripts/e2e.sh`
Expected: ends with `== service e2e passed` then `== e2e passed`.

- [ ] **Step 3: Commit**

```bash
git add scripts/e2e.sh
git commit -m "e2e: the service rolls, alerts, and its health follows RPC and balance"
```

---

### Task 9: Image, k8s manifests, deploy workflow, README

**Files:**
- Create: `service/Dockerfile`, `.dockerignore`, `k8s/base/deployment.yaml`, `k8s/base/service.yaml`, `k8s/base/ingress.yaml`, `k8s/networks/devnet.env`, `k8s/networks/testnet.env`, `k8s/networks/mainnet.env`, `.github/workflows/deploy-service.yml`
- Modify: `README.md` (Maintenance section; Layout gains `service/` and `k8s/`)

**Decisions (spec 7.1 leaves the overlay layout to the builder):**
- **Overlays are env files**, not kustomize: the pattern is envsubst, so each network is one `k8s/networks/<network>.env` (`NETWORK`, `HOST`, `SIGMABUFFER`, `PRIORITY_FEE`, `LOW_BALANCE_SOL`) applied to the same `k8s/base`. `SIGMABUFFER` starts empty (Task 10 fills it); `PRIORITY_FEE` empty on devnet and testnet, mainnet's value is the user's call in Task 10.
- **Ingress: yes.** The uptime monitor is external, so `/health` needs a public URL. Follow `is-solana-quantum-yet/k8s/base/ingress.yaml` (nginx, Cloudflare origin CA issuer, forced TLS) with host `${HOST}`, default `epoch-stakes-<network>.blueshift.gg` (placeholder: the user confirms the names and creates the DNS records), exposing only path `/health` (`pathType: Exact`). `/metrics` stays in-cluster (Prometheus scrapes the pod by annotation).
- **Probes:** liveness is `tcpSocket: 8080`, and there is **no readiness probe**. `/health` must not be the liveness probe, because a low balance would then restart the pod forever and repeat alerts. Without a readiness probe a red pod still serves its reason to the monitor through the ingress.
- Names: deployment, service, ingress and secret are all `epoch-stakes-${NETWORK}`, in the default namespace like the pattern. Secret keys: `crank-keypair`, `rpc-url`, `telegram-bot-token`, `telegram-chat-id` (the Telegram keys `optional: true`).
- Deployment: `replicas: 1`, `strategy: {type: Recreate}`, image `${REGISTRY}/${IMAGE_NAME}:${TAG}`, `imagePullPolicy: Always`, the pattern's pod and container `securityContext`, Prometheus annotations on port 8080 `/metrics`, resources 50m/64Mi requests, 500m/256Mi limits, `imagePullSecrets: ghcr-secret`.
- Image: `ghcr.io/<repo>-service`; Dockerfile builds `cargo build --release --locked -p epoch-stakes-service` in `rust:1.100-bookworm` and copies the binary into `gcr.io/distroless/cc-debian12:nonroot`, `EXPOSE 8080`, `USER nonroot`. `.dockerignore`: `target`, `**/node_modules`, `.git`.
- Workflow `deploy-service.yml`: triggers on push to `master` with `paths` (`service/**`, `sdk/rust/**`, `program/**`, `Cargo.toml`, `Cargo.lock`, `k8s/**`, the workflow) and `workflow_dispatch`. Job `build`: `cargo test -p epoch-stakes-service -p epoch-stakes-sdk --lib`, buildx push `:${sha}` and `:latest`, and output the deploy matrix from the repo variable `NETWORKS` (comma list, e.g. `devnet`; unset deploys nothing). Job `deploy`: `needs: build`, `if` the list is non-empty, `strategy: {fail-fast: false, matrix: {network: fromJSON(...)}}` (one network failing never stops another), each with `concurrency: deploy-service-<network>`. Steps: kubeconfig from `KUBE_CONFIG`; fail if `secrets[format('{0}_CRANK_KEYPAIR', PREFIX)]` is empty; `kubectl create secret generic epoch-stakes-<network> --from-literal=... --dry-run=client -o yaml | kubectl apply -f -` from `<PREFIX>_CRANK_KEYPAIR`, `<PREFIX>_RPC_URL`, `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID`; write `ghcr-secret` only from `GHCR_TOKEN` when set (copy the pattern's guard and comment); `set -a; . k8s/networks/<network>.env; set +a`; `envsubst` with an explicit variable list (`'${REGISTRY} ${IMAGE_NAME} ${TAG} ${NETWORK} ${HOST} ${SIGMABUFFER} ${PRIORITY_FEE} ${LOW_BALANCE_SOL}'`) over the three manifests into `kubectl apply -f -`; `kubectl rollout status deployment/epoch-stakes-<network> --timeout=5m`. Pin actions by commit SHA as `epoch-stakes-crank` does.
- README: "Production" becomes the service (one pod per network in Blueshift k8s, `/health` per network on the uptime monitor, Telegram alerts), the GitHub crank becomes "manual runs by anyone in the org"; list the service's env vars and the deploy secrets and variables.

- [ ] **Step 1: Write the files** per the decisions above.

- [ ] **Step 2: Verify the image builds and starts**

Run: `docker build -f service/Dockerfile -t epoch-stakes-service:dev . && docker run --rm epoch-stakes-service:dev --help`
Expected: build succeeds; `--help` lists the flags from Task 2.

- [ ] **Step 3: Verify the manifests render and validate for each network**

```bash
for n in devnet testnet mainnet; do
  (set -a; . k8s/networks/$n.env; REGISTRY=ghcr.io IMAGE_NAME=blueshift-gg/epoch-stakes-program-service TAG=dev; set +a
   for f in deployment service ingress; do
     envsubst '${REGISTRY} ${IMAGE_NAME} ${TAG} ${NETWORK} ${HOST} ${SIGMABUFFER} ${PRIORITY_FEE} ${LOW_BALANCE_SOL}' < k8s/base/$f.yaml
     echo ---
   done) | kubectl apply --dry-run=client -f - || exit 1
done
grep -n 'replicas: 1' k8s/base/deployment.yaml && grep -n 'type: Recreate' k8s/base/deployment.yaml
actionlint .github/workflows/deploy-service.yml
```

Expected: three `(dry run)` sets with no errors; both greps match; actionlint prints nothing.

- [ ] **Step 4: Commit and open the PR against `master`**

```bash
git add service/Dockerfile .dockerignore k8s .github README.md
git commit -m "service: image, per-network k8s manifests and deploy workflow"
git push -u origin feat/epoch-stakes-service
gh pr create --base master --title "epoch-stakes-service" --body "<summary; no attribution lines>"
```

Merging is the user's call. With `NETWORKS` unset, the merge only builds and pushes the image.

---

### Task 10: Setup and rollout, devnet then testnet then mainnet (MANUAL)

**Executor: stop and hand this task to the user.** It spends the user's funds and changes production. On devnet and testnet the executor may run the commands the user approves; on mainnet only the user runs them, or the executor runs each one on the user's explicit go-ahead. Do one network at a time, and finish its checks before the next.

**Interfaces:**
- Consumes: the merged image and workflow (Task 9); the TS crank checkout at `/Users/elon/dev/blueshift/epoch-stakes-crank` (the only code that can deploy a sigmabuffer: `ensureSigmabuffer` in `src/sigmabuffer.ts`).

For `NET` in `devnet`, `testnet`, `mainnet` (prefix `DEVNET`, `TESTNET`, `MAINNET`):

- [ ] **Step 1: New key** (spec 7.2: not the GitHub crank's key)

```bash
solana-keygen new --no-bip39-passphrase -o ~/keys/epoch-stakes-service-$NET.json
KEY=$(solana-keygen pubkey ~/keys/epoch-stakes-service-$NET.json)
```

- [ ] **Step 2: Fund it with about 1 SOL.** Devnet/testnet: `solana airdrop 1 $KEY -u $NET` (or a transfer). Mainnet: the user transfers.

- [ ] **Step 3: Deploy its sigmabuffer** by running the TS crank once with the new key and only this cluster. It deploys the sigmabuffer at `createWithSeed(KEY, "epoch-stakes-sigmabuffer", BPFLoaderUpgradeable)` (about 0.006 SOL, the key keeps the upgrade authority), and rolls `current` if it is behind (harmless and idempotent).

```bash
cd /Users/elon/dev/blueshift/epoch-stakes-crank && npm ci
CRANK_KEYPAIR=~/keys/epoch-stakes-service-$NET.json CLUSTERS=$NET ${PREFIX}_RPC_URL=<rpc> npm run -s crank
SIGMA=$(solana create-address-with-seed --from $KEY epoch-stakes-sigmabuffer BPFLoaderUpgradeab1e11111111111111111111111)
solana program show $SIGMA -u <rpc>
```

Expected: the log line `🛠 <NET>: deployed the crank's sigmabuffer <SIGMA> (...)`; `program show` lists `Authority: $KEY`. With Telegram env vars set, this run also sends the 🛠 alert.

- [ ] **Step 4: Secrets, values and DNS**

```bash
cd /Users/elon/dev/blueshift/epoch-stakes-program
gh secret set ${PREFIX}_CRANK_KEYPAIR < ~/keys/epoch-stakes-service-$NET.json
gh secret set ${PREFIX}_RPC_URL --body '<rpc>'
# once: KUBE_CONFIG, TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID, and GHCR_TOKEN only if ghcr-secret must be rewritten
```

Set `SIGMABUFFER=$SIGMA` (and on mainnet the user's `PRIORITY_FEE`) in `k8s/networks/$NET.env`, and commit it on a branch, then PR to `master` (no attribution lines). The user creates the DNS record for `HOST`.

- [ ] **Step 5: Enable and deploy:** `gh variable set NETWORKS --body devnet` (then `devnet,testnet`, then `devnet,testnet,mainnet`); merge the env-file PR or run the workflow by hand.

- [ ] **Step 6: Check it**

```bash
kubectl get deploy epoch-stakes-$NET -o jsonpath='{.spec.replicas} {.spec.strategy.type}'   # 1 Recreate
curl -s -w ' %{http_code}\n' https://<HOST>/health                                          # 200 {"epoch":..,"current":..,"balance_sol":..}
kubectl logs deploy/epoch-stakes-$NET | head                                                # cranking <NET> as <KEY> via sigmabuffer <SIGMA>
```

Release gate on devnet (red then green): set `LOW_BALANCE_SOL` in `devnet.env` to `100` and redeploy (503, reason `below the threshold`, one ⚠️ alert), then put it back (200). Set `DEVNET_RPC_URL` to an unreachable URL and redeploy (503 `check failing:`, one ❌), then restore it (200, ✅). Add the URL to the uptime monitor. Watch one epoch boundary: 🔄 arrives from the service, with the new key.

Until Task 11, the GitHub crank still runs every 30 minutes with its own key. The two never share a buffer (different payers); at worst one loses the race, gets `AlreadyUpdated`, and closes its buffer, refunding the rent. The service polls every 5 s at the boundary, so it normally wins.

---

### Task 11: Make the GitHub crank manual-only (GATED)

**Executor: stop and ask the user before starting.** Start only when the service has run green on devnet, testnet and mainnet through at least one epoch boundary each. This changes production cranking.

**Files (repo `/Users/elon/dev/blueshift/epoch-stakes-crank`, base branch `main`):**
- Modify: `.github/workflows/crank.yml`, `README.md`

- [ ] **Step 1: Branch:** `git -C /Users/elon/dev/blueshift/epoch-stakes-crank switch -c manual-only main` (after the user's uncommitted changes there have landed).

- [ ] **Step 2: Edit the workflow.** Remove the `schedule:` block (the `cron: "*/30 * * * *"` lines); keep `workflow_dispatch`, `concurrency` and the job. Rewrite the header comment: production cranking runs in `epoch-stakes-service` (Blueshift k8s, one pod per network); this workflow is for manual runs by anyone in the org; every run is idempotent.

- [ ] **Step 3: Edit the README.** Intro: "from a GitHub Actions workflow you run by hand; production cranking is `epoch-stakes-service` in Blueshift k8s, see epoch-stakes-program". Setup step 5: drop "After that it runs every 30 minutes" and the note about GitHub pausing schedules. Note that the alert history is carried between manual runs as before, and that this key and the service's keys are different, so a manual run never shares the service's buffer.

- [ ] **Step 4: Verify**

Run: `actionlint .github/workflows/crank.yml && ! grep -n 'schedule:\|cron:' .github/workflows/crank.yml && grep -n 'workflow_dispatch' .github/workflows/crank.yml`
Expected: actionlint silent; no schedule; `workflow_dispatch` present.

- [ ] **Step 5: Commit and PR**

```bash
git add .github/workflows/crank.yml README.md
git commit -m "Manual runs only: production cranking moved to epoch-stakes-service"
git push -u origin manual-only
gh pr create --base main --title "Manual runs only" --body "<summary; no attribution lines>"
```

After merge, run the workflow once by hand from Actions to confirm `workflow_dispatch` still works (it reports `up to date` on every cluster).
