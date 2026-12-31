# The crank moves into the cluster: design

Status: approved by Dean (2026-12-31).

## Intent

The epoch-stakes sets must follow every epoch boundary on every network.
Today a GitHub Actions cron (`blueshift-gg/epoch-stakes-crank`, every 15
minutes, irregular in practice) cranks all four networks; on edgenet, whose
epochs last about 28 minutes, it falls behind. epoch-stakes-service, one pod
per network, replaces it. Each network gets its own process so a flood or crash
on one service never stops the others (Dean). Adding a network, to the crank
or to Afterglow, must not need a new release (Dean).

## Decisions (Dean's)

- One epoch-stakes-service per network, in the cluster, for devnet, testnet,
  edgenet and mainnet, deployed right away.
- Key: the existing crank key `epochwwQPFoT2ieCm89LiSYLmE54etuSjTiicdPCJxg`
  on every network. Its sigmabuffer `GPjuBstdW3LcEuvYteJsB45Y84x3gv37b79kdbhSv9AJ`
  exists on devnet, testnet and edgenet (and mainnet) with that key as
  authority.
- One namespace per network, `epoch-stakes-<network>`, with a deployer that
  can change nothing outside it.
- Public `/health` on `epoch-stakes.blueshift.gg`, one path per network:
  `/devnet/health`, `/testnet/health`, `/edgenet/health`, `/mainnet/health`
  (a single first-level host is covered by Cloudflare's edge certificate).
  Dean creates the DNS record.
- The cron is turned off at cutover, so two cranks never share a sigmabuffer,
  and the crank key leaves GitHub Actions' repo secrets.
- A read-only sync check proves no network is out of sync.

## Design

### 1. Afterglow: no deploy script, no release for a new network

The deploy job works like Dean's other repos: master's checkout supplies the
manifests and `k8s/networks/<network>.env`; the version input picks only the
image (by digest, after checking the release tag is on master). `k8s/deploy.sh`
goes away: the workflow creates the Kubernetes secret from the environment's
secrets, renders the manifest with `envsubst`, applies it, waits for the
rollout and the pod's `/health`.

That needs the coordinator to take its deploy settings from environment
variables, as the API already does: `RPC_URL`, `GENESIS_HASH`, `PAYER` (path
of the mounted keypair), `PRIORITY_FEE`, `LOW_BALANCE_LAMPORTS`, overriding
`coordinator.toml`, which becomes optional when `RPC_URL` is set. One more
coordinator and API release (0.1.1) carries this; images before it cannot be
deployed by the new workflow. The `network` input becomes a string, refused
unless `k8s/networks/<network>.env` exists. PR #5's `edgenet.env` and README
row fold into this change.

### 2. epoch-stakes-service deploys like Afterglow

- Release: a tag `service-vX.Y.Z` on master tests, builds and pushes
  `ghcr.io/blueshift-gg/epoch-stakes-program-service:X.Y.Z`. A push to master
  no longer deploys.
- Deploy: run by hand with `network` and `version`, from master, in the
  GitHub environment named after the network (`devnet`, `testnet`, `edgenet`,
  `mainnet`; mainnet has required reviewers). Manifests and
  `k8s/networks/` from master, image by digest (as Afterglow).
- Environment secrets: `DEPLOY_KUBECONFIG` (the namespace's deployer, plain
  text), `CRANK_KEYPAIR`, `RPC_URL`, optional `TELEGRAM_BOT_TOKEN` and
  `TELEGRAM_CHAT_ID`. A missing `DEPLOY_KUBECONFIG` fails the deploy; nothing
  falls back to a repo-wide kubeconfig. The workflow never writes
  `ghcr-secret`.
- `k8s/setup/namespace.sh <network> <API server URL> <kubeconfig to write>`:
  namespace, quota, deployer ServiceAccount, Role and binding (as Afterglow's),
  copies `default/ghcr-secret` in, and writes the kubeconfig.
- Ingress: host `epoch-stakes.blueshift.gg`, exact path `/<network>/health`
  rewritten to `/health`, certificate from the existing
  `ClusterOriginIssuer` `afterglow-origin-ca`.
- `k8s/networks/*.env`: `SIGMABUFFER=GPju…`, `HOST=epoch-stakes.blueshift.gg`.

### 3. The sync check (epoch-stakes-crank repo)

`crank.yml` is replaced by `check.yml`: every 10 minutes and by hand, for each
network, read the cluster's epoch (`getEpochInfo`) and `current`'s epoch (its
first 8 bytes, `9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa`). Out of sync:
`current` is behind and the epoch started longer ago than the grace period,
the smaller of 10 minutes and a third of the epoch's length (slot time from
`getRecentPerformanceSamples`, 400 ms if unavailable). Any network out of sync
fails the run and, with Telegram configured, alerts. It holds no key. It keeps
the repo's RPC and Telegram secrets; `CRANK_KEYPAIR` is deleted after cutover.

### 4. Cutover

Namespaces and environments for all four networks; tag `service-v0.1.0`;
disable the cron; deploy devnet, testnet, edgenet, then mainnet (approved by
Dean); check each `/health` and `current`; run the sync check by hand; delete
the cron repo's `CRANK_KEYPAIR`. Then deploy Afterglow to edgenet with the
`0.1.1` images.

## Left to the builder

Script structure, test layout, log lines.
