# Epoch stakes

A permissionless, verifiable onchain copy of Solana's vote-account stake
distribution for the current and previous epoch.

Anyone can publish an epoch's set. The program accepts a list of vote accounts only if it is
**exactly** the runtime's staked set for the current epoch, in canonical order:

1. every address has non-zero epoch stake (`sol_get_epoch_stake`),
2. entries are strictly ordered by `(stake desc, address bytes asc)`, which also rules out
   duplicates, and
3. the stakes sum to the cluster total (`sol_get_epoch_stake(null)`), so none is missing.

Only one list can pass, so updates can't be raced or griefed: whoever lands first writes the
same bytes anyone else would.

| | |
|---|---|
| Program | `Stakes3chUwJJn6hX3Ts5oBP9nJCjd6HRRLyFa1mzYH` |
| `current` PDA `["stake", "current"]` | `9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa` |
| `previous` PDA `["stake", "previous"]` | `526DWBGBhZJDnsXDNJGHsroXbtQ9TN82WCNLZN4efk7Y` |

## Account layout

```text
offset   size  field
0        8     epoch                u64
8        8     total_stake          u64
16       2     count (n)            u16
18       2     supermajority_index  u16   first i with cumulative stake >  2/3
20       2     ag_slow_index        u16   first i with cumulative stake >= 60%
22       2     ag_fast_index        u16   first i with cumulative stake >= 80%
24       8n    stakes               [u64; n], descending
24+8n    32n   addresses            [Address; n], same order
```

All integers are little-endian. The bytes after the used region are always zero. If an epoch was
skipped, `previous` is zeroed (`count == 0`).

There is no discriminator. The two accounts are identified by their fixed addresses and by being
owned by the program, and only `grow` can create accounts at those addresses. The Codama IDL
describes the layout, so its generated decoders read the accounts directly.

## Instructions

| # | Name | Accounts | Data |
|---|---|---|---|
| 0 | `update` | `current` (w), `previous` (w), `address_list` | `offset: u32`: the list is `address_list.data[offset..]` |
| 1 | `grow` | `payer` (s, w), `current` (w), `previous` (w), system program | `target_len: u32`: grows each account by up to 10 KiB per instruction, paid by `payer` |
| 2 | `quote` | none | `[Address; ≤128]`. Simulate it. Return data is one `stake: u64` per address, or with no addresses the cluster's `total: u64` |

**Why `quote` exists.** The runtime records epoch E's stakes at the start of E-1. It also filters
them to the top vote accounts that can pay for admission. RPC exposes neither. `getVoteAccounts`
is therefore only good for finding *candidate* addresses, and the SDKs get the exact stakes by
simulating `quote`.

The SDKs put 120 addresses in each quote and send it as a v1 transaction, the only format
allowed up to 4 KiB (legacy and v0 stay capped at 1,232 bytes). If a cluster rejects v1, they redo
the quote as v0 transactions of 32 addresses. `--quote-batch` (or `quote_batch` / `quoteBatch`)
sets the batch size; 32 or less always uses v0. To check a cluster, run
`cargo run -p epoch-stakes-sdk --example quote_batch` with `RPC_URL`, `PAYER` and `N` set.
They quote only vote accounts with live stake plus the stored sets, about 700 addresses and 7
simulations on mainnet. If the stakes don't add up to the cluster total, they retry with every
vote account RPC knows about (about 6,700).

Every transaction the SDKs and cranks send (grow, buffer writes, update, close) is v1. A v1
message carries its own compute unit and loaded-accounts data limits, with no defaults: left
unset, they are zero. So each transaction is first simulated with the maximum budget, then sent
with the units and loaded data it used plus a fifth more and a small margin. A priority fee is
still set in micro-lamports per compute unit. v1 charges a flat total in lamports, so the fee is
multiplied by the transaction's compute unit limit.

## Layout

```
program/     onchain program (Pinocchio) + Mollusk tests; build.rs writes idl/
idl/         codama.json: the Codama IDL, generated from the program's annotations
sdk/rust/    epoch-stakes-sdk: decode, instruction builders, async client
sdk/ts/      epoch-stakes-sdk (npm): Codama-generated client + helpers + crank CLI
crank/       epoch-stakes-crank: Rust CLI (one-shot or --watch)
service/     epoch-stakes-service: the production crank, one process per network,
             with Telegram alerts, /health and /metrics
k8s/         the service's manifests (base/) and per-network values (networks/)
scripts/     e2e.sh: end-to-end test on a local validator with short epochs;
             fetch-mainnet-fixture.sh: refresh the mainnet snapshot for the Mollusk test
```

## Build and test

```sh
cargo build-sbf --manifest-path program/Cargo.toml   # also regenerates idl/
cargo test --workspace
(cd sdk/ts && npm ci && npm run generate && npm test)  # generate after IDL changes
scripts/e2e.sh                                        # local validator, both cranks and the service
```

`cargo test --workspace` includes a mainnet-scale run in Mollusk (`sdk/rust/tests/mainnet.rs`). It
loads a snapshot of mainnet's stake distribution as the epoch stakes, builds the list the way the
client does (quote every candidate, drop zero stakes, sort), and checks that `update` accepts it. It
also checks that `update` rejects swapped ties, a stake out of order, a missing validator and a
duplicate. Refresh the snapshot with `scripts/fetch-mainnet-fixture.sh`. It comes from
`getVoteAccounts`, so it is a realistic distribution with real ties, but not the exact onchain set.

## Using the SDKs

Rust:

```rust
use epoch_stakes_sdk::{CURRENT, state::{EpochStakes, Threshold}};

let data = rpc.get_account_data(&CURRENT).await?;
let set = EpochStakes::decode(&data).expect("current set");
let ok = set.bitmap_meets(&signer_bitmap, Threshold::Supermajority);
```

TypeScript:

```ts
import { EpochStakesClient, Threshold, bitmapMeets } from 'epoch-stakes-sdk';

const client = new EpochStakesClient({ rpc, rpcSubscriptions, payer });
const { current } = await client.fetch();
const ok = current && bitmapMeets(current, signerBitmap, Threshold.AlpenglowFast);
```

Both clients have the same publishing methods: `totalStake`, `quote`, `candidates`, `buildList`,
`ensureCapacity`, `publish` and `crank`. `publish` writes the list into a temporary buffer,
calls `update`, and closes the buffer to reclaim its rent.

The buffer is one of two kinds:

- **Your own [sigmabuffer](https://github.com/blueshift-gg/nanobuffer)**, if you pass its
  program address (`--sigmabuffer` / `SIGMABUFFER`, or the `sigmabuffer` client option). It must
  be built with the crank's keypair as its authority. The buffer sits at a `createWithSeed`
  address derived from that keypair and the epoch (seed `epoch-stakes-<epoch>`), so there is no
  buffer keypair. It holds only the addresses, so `update` reads it from offset 0. If a run dies
  midway, the next run finds that epoch's buffer, closes it and starts over.
- **A loader-v3 buffer** otherwise, at a fresh keypair's address. This works for anyone with
  nothing to deploy. The list starts after the buffer's 37-byte header.

## Maintenance

`crank` does nothing if `current` already holds the clock epoch. Otherwise it builds the list,
grows the accounts if needed, and publishes. Safe to run on any schedule, from any number of
machines.

- **Production:** `epoch-stakes-service` (below), one pod per network (mainnet, devnet,
  testnet, edgenet) in Blueshift k8s. Each network's `/health` is on the uptime monitor, and alerts go to
  Telegram.
- **Manual runs:** [blueshift-gg/epoch-stakes-crank](https://github.com/blueshift-gg/epoch-stakes-crank)
  is a GitHub Actions workflow anyone in the org can run by hand for every cluster. It uses its
  own keypair and [sigmabuffer](https://github.com/blueshift-gg/nanobuffer), never the service's,
  so the two never share a buffer. (Its 30-minute schedule stays until the service has run on every
  network.)
- **Self-hosted:** `epoch-stakes-crank --url <rpc> --keypair <file> [--sigmabuffer <program>]
  --watch 600` (Rust), or `node sdk/ts/dist/bin/crank.js --watch 600` with the same flags.
- **Your own list account:** `--dump-list <file>` (or `-` for stdout) writes this epoch's
  canonical list as raw 32-byte addresses and exits without sending anything. Write those bytes
  to any account, and anyone can call `update` with it and the offset of the list.

### epoch-stakes-service

A small Rust process per network. It reads the clock epoch and `current` every 60 seconds, and
every 5 seconds from 30 seconds before an epoch boundary until `current` holds the new epoch. It
turns slots into time with the cluster's measured slot duration (`getRecentPerformanceSamples`,
clamped to 100 ms to 1 s, 400 ms if unavailable), since networks differ: edgenet's 9,000-slot
epochs of about 190 ms last about 28 minutes. When `current` is behind it cranks, retrying
failures with backoff (1 s doubling to 30 s). A check also fails if the RPC node's slot has not
advanced for a minute (a stuck node still answers).

It sends the GitHub crank's Telegram alerts, with alert state kept in memory (a restart may repeat
one alert):

- 🔄 the stake set rolled (with validator count, total stake and top-N for each threshold);
- ⚠️ low balance, at most once a day, and again at once after a top-up and a new drop;
- ❌ a failure from its second check in a row (or after a minute), once per distinct failure per
  6 hours, so retries and alternating errors don't flood (numbers and addresses in the error are
  ignored when comparing); ✅ when it recovers, only if a ❌ went out.

Errors are redacted before they leave the process (logs, Telegram, `/health`): the RPC URL, and any
other URL, becomes `<rpc>`, since RPC URLs often carry an API key. After a roll, a buffer that
could not be closed is mentioned in the 🔄 alert; at startup the service closes its sigmabuffer
buffers for the current and previous epoch if any were left open, refunding their rent. It exits
cleanly on SIGTERM.

It does not deploy its sigmabuffer: setup does that once with the TS crank, which sends the 🛠
alert.

`GET /health` (port 8080) answers **200** `{"epoch":N,"current":N,"balance_sol":x}` when the last
successful check is less than 3 minutes old and `current` holds the clock epoch (or the epoch began
less than 10 minutes ago, by the slot estimate but never less than this process has itself seen of
the epoch) and the balance is at or above the threshold. Otherwise **503**
`{"reason":"..."}`: the check is failing, `current` is behind past the grace period, or the
balance is low. `GET /metrics` serves Prometheus gauges labeled with the network:
`epoch_stakes_clock_epoch`, `epoch_stakes_current_epoch`, `epoch_stakes_lag_epochs`,
`epoch_stakes_payer_balance_lamports`, `epoch_stakes_slot_duration_seconds`,
`epoch_stakes_last_success_age_seconds`, `epoch_stakes_crank_duration_seconds` and
`epoch_stakes_check_failures_consecutive`.

| Variable (flag) | |
|---|---|
| `RPC_URL` (`--url`) | required; no default |
| `CRANK_KEYPAIR` (`--keypair`) | required: the JSON byte array, or a path to a file holding one |
| `NETWORK` (`--network`) | required: `mainnet`, `devnet`, `testnet` or `edgenet` (others get no explorer links) |
| `SIGMABUFFER` | this key's sigmabuffer program; unset: a loader-v3 buffer |
| `REQUIRE_SIGMABUFFER` | `true` refuses to start without `SIGMABUFFER` (set in k8s: a loader-v3 buffer a crash leaves open can't be found again) |
| `PRIORITY_FEE` | micro-lamports per compute unit; unset: none |
| `QUOTE_BATCH` | addresses per quote; default 120 |
| `LOW_BALANCE_SOL` | alert and `/health` threshold; default 0.5 |
| `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID` | both or neither; neither: alerts go to the log only |
| `TELEGRAM_API_URL` | default `https://api.telegram.org` |
| `PORT` | default 8080 |
| `RUST_LOG` | default `info` |

An empty value counts as unset.

```sh
RPC_URL=https://api.devnet.solana.com CRANK_KEYPAIR=~/keys/crank.json NETWORK=devnet \
  cargo run -p epoch-stakes-service
```

**Deploying it.** `.github/workflows/service.yml`. A push to a branch never deploys.

1. Push a tag `service-vX.Y.Z` on `master`: it tests the service and the Rust SDK and pushes
   `ghcr.io/<repo>-service:X.Y.Z`. A released version is never rebuilt.
2. Run the workflow by hand with a `network` and a `version` (`gh workflow run service.yml -f
   network=devnet -f version=0.1.0`). It deploys that image, by digest, with master's `k8s/base`
   and `k8s/networks/<network>.env` (`HOST`, `SIGMABUFFER`, which must be set, `PRIORITY_FEE`,
   `LOW_BALANCE_SOL`), so a new network or a changed value needs no release. It runs in the GitHub
   environment named after the network, writes the k8s secret `epoch-stakes-<network>`, waits for
   the rollout, then polls the pod's `/health` until it is 200 (5 minutes at most).

Each network has its own namespace, `epoch-stakes-<network>`, made once by
`k8s/setup/namespace.sh` with a deployer that can change nothing outside it. Its public `/health` is
`https://epoch-stakes.blueshift.gg/<network>/health`.

**Give the `mainnet` environment required reviewers** (Settings → Environments → mainnet → Required
reviewers), so a mainnet deploy waits for a person to approve it.

| Secret (each network's environment: `devnet`, `testnet`, `edgenet`, `mainnet`) | |
|---|---|
| `DEPLOY_KUBECONFIG` | the namespace's deployer, as `k8s/setup/namespace.sh` writes it |
| `CRANK_KEYPAIR` | the crank key (`epochww…`), as a JSON byte array |
| `RPC_URL` | this network's RPC |
| `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID` | optional, both or neither |

The pod runs with `replicas: 1` and `strategy: Recreate`. Its liveness probe is a TCP check, not
`/health`, so a low balance never restarts it, and there is no readiness probe, so a red pod still
serves its reason through the ingress, which exposes only `/health`. Prometheus scrapes `/metrics`
by pod annotation. Keep the crank key's balance small (a few SOL per network). `docs/service-setup.md` walks
through setting up a network.

### Costs (mainnet, about 690 staked validators)

- **Per epoch:** about 26 transactions, roughly 0.00013 SOL in base fees plus any priority fees.
  The temporary buffer needs about 0.16 SOL, which is refunded in the same run. `update` uses
  about 110k CU.
- **One-time state accounts:** about 0.21 SOL each, paid by whoever cranks first. At the
  2,000-account limit they would be about 0.58 SOL each.

## Deploying

The program lives at `Stakes3chUwJJn6hX3Ts5oBP9nJCjd6HRRLyFa1mzYH` on devnet and mainnet. Upgrade
it in place with the upgrade authority:

```sh
cargo build-sbf --manifest-path program/Cargo.toml
solana program deploy target/deploy/epoch_stakes_program.so \
  --program-id Stakes3chUwJJn6hX3Ts5oBP9nJCjd6HRRLyFa1mzYH \
  --upgrade-authority <authority.json> -u <cluster>

# Optional: publish the IDL so tools such as Explorer can decode instructions
# (needs the upgrade authority):
npx @solana-program/program-metadata write idl <PROGRAM_ID> idl/codama.json -k <authority.json> --rpc <url>
```
