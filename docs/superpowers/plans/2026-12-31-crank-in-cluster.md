# Crank in the cluster Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the GitHub cron crank with one epoch-stakes-service pod per network in the cluster, prove sync with a keyless check, and let Afterglow and the service deploy new networks without a release.

**Architecture:** Three repos. Afterglow's deploy overlays `k8s/networks/` from master on the release tag. epoch-stakes-program's service gets Afterglow's release/deploy model (tag builds, hand-run deploy per network, scoped namespace). epoch-stakes-crank's cron becomes a read-only sync check.

**Tech Stack:** GitHub Actions, bash, envsubst, kubectl (MicroK8s, nginx ingress, cert-manager + Cloudflare origin-ca-issuer), TypeScript (tsx, vitest) in epoch-stakes-crank.

**Spec:** `docs/superpowers/specs/2026-12-31-crank-in-cluster-design.md` (epoch-stakes-program, branch `service-deploy`).

## Global Constraints

- Repos and branches: afterglow `deploy-networks` off `master`; epoch-stakes-program `service-deploy` off `origin/feat/service` (its PR targets `master`); epoch-stakes-crank `sync-check` off `main`.
- Crank key `epochwwQPFoT2ieCm89LiSYLmE54etuSjTiicdPCJxg`; sigmabuffer `GPjuBstdW3LcEuvYteJsB45Y84x3gv37b79kdbhSv9AJ` on all four networks.
- `current` account `9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa`: epoch is its first 8 bytes, little-endian u64.
- Namespace `epoch-stakes-<network>`; host `epoch-stakes.blueshift.gg`, path `/<network>/health`; issuer `ClusterOriginIssuer` `afterglow-origin-ca`.
- Release tag `service-vX.Y.Z`; image `ghcr.io/blueshift-gg/epoch-stakes-program-service:X.Y.Z`.
- Environment secrets: `DEPLOY_KUBECONFIG`, `CRANK_KEYPAIR`, `RPC_URL`, optional `TELEGRAM_BOT_TOKEN`, `TELEGRAM_CHAT_ID`. No repo-wide kubeconfig fallback; workflows never write `ghcr-secret`.
- Sync grace: min(600 s, epoch length / 3); slot time from `getRecentPerformanceSamples`, clamped 100 ms..1 s, 400 ms if unavailable.
- Never print or commit keys, kubeconfigs or the cluster's IP. No Co-Authored-By or "Generated with" lines.

## Review Focus

1. A network env file on master that the tag's manifests don't know: the deploy still renders only the tag's variables; a variable the tag needs but master's file lacks fails with its name.
2. A version whose tag doesn't exist, or isn't on master: the deploy fails before touching the cluster.
3. The sync check when one network's RPC is down: that network reports an error and the run fails; the other networks are still checked and reported.
4. The sync check right after an epoch boundary (current one behind, within grace): passes.
5. namespace.sh run twice, or with an existing output file: changes nothing / refuses to overwrite.

---

### Task 1: Afterglow deploys networks from master

**Files:**
- Modify: `.github/workflows/service-deploy.yml`, `.github/workflows/coordinator.yml`, `.github/workflows/api.yml`
- Create: `k8s/networks/edgenet.env` (as PR #5: `GENESIS_HASH=AE5oKD8UMTERYvmqBFaUepp6YFXUHzaeZfsxm4swKqFC`, `HOST=edgenet.afterglow.blueshift.gg`, `PRIORITY_FEE=0`, `LOW_BALANCE_LAMPORTS=100000000`, `INDEX_FROM_SLOT=3037762`)
- Modify: `k8s/README.md` (edgenet row; "adding a network needs no release")

- [ ] **Step 1:** In `service-deploy.yml`, after the tag checkout and the is-on-master check, add a step `Network settings from master` running `git checkout origin/master -- k8s/networks/` and refusing unless `k8s/networks/$NETWORK.env` exists. Keep the tag checkout for manifests and `deploy.sh`.
- [ ] **Step 2:** In `coordinator.yml` and `api.yml`, make `network` `type: string` (description lists the files in `k8s/networks/`).
- [ ] **Step 3:** Verify: `actionlint` (if installed) or `python3 -c 'import yaml,sys;[yaml.safe_load(open(f)) for f in sys.argv[1:]]' .github/workflows/*.yml`; `k8s/deploy.sh --render coordinator edgenet ghcr.io/x@sha256:0` prints a manifest.
- [ ] **Step 4:** Commit `deploy: network settings from master, so a new network needs no release`.

### Task 2: Service namespaces, ingress and network values

**Files (epoch-stakes-program):**
- Create: `k8s/setup/namespace.sh`, `k8s/setup/namespace.yaml` (Afterglow's, with `NAMESPACE=epoch-stakes-$network`; no ingress-free shortcuts; quota pods "2", limits.cpu "1", limits.memory 1Gi)
- Modify: `k8s/base/ingress.yaml`, `k8s/networks/{devnet,testnet,edgenet,mainnet}.env`

- [ ] **Step 1:** `namespace.sh <network> <API server URL> <kubeconfig to write>`: as Afterglow's `k8s/setup/namespace.sh`, plus after applying the namespace: copy `default/ghcr-secret` into it (strip metadata other than name; `kubectl apply`), and refuse a network without `k8s/networks/<network>.env`.
- [ ] **Step 2:** Ingress: host `${HOST}`, path `/${NETWORK}/health` `pathType: Exact`, annotation `nginx.ingress.kubernetes.io/rewrite-target: /health`, `cert-manager.io/issuer: afterglow-origin-ca`, `cert-manager.io/issuer-kind: ClusterOriginIssuer`, `cert-manager.io/issuer-group: cert-manager.k8s.cloudflare.com`, TLS secret `epoch-stakes-${NETWORK}-tls`.
- [ ] **Step 3:** Every network env: `HOST=epoch-stakes.blueshift.gg`, `SIGMABUFFER=GPjuBstdW3LcEuvYteJsB45Y84x3gv37b79kdbhSv9AJ`; drop the placeholder comments.
- [ ] **Step 4:** Verify: `bash -n k8s/setup/namespace.sh`; `shellcheck` if installed; render each manifest with envsubst for devnet and check with `kubectl apply --dry-run=client -f -` (no cluster needed with `--validate=false`).
- [ ] **Step 5:** Commit `k8s: one scoped namespace per network, health under epoch-stakes.blueshift.gg`.

### Task 3: Service release and deploy workflows

**Files (epoch-stakes-program):**
- Modify: `.github/workflows/deploy-service.yml` (becomes `service.yml`: release on tag, deploy by hand), `.github/workflows/deploy-network.yml` (becomes `service-deploy.yml`)
- Modify: `docs/service-setup.md`, `README.md` (service section)

- [ ] **Step 1:** Release job: on push of tags `service-v*`, check the tag is on master, `cargo test --locked -p epoch-stakes-service -p epoch-stakes-sdk --lib`, build and push `…-service:X.Y.Z` (version from the tag). No push-to-master trigger.
- [ ] **Step 2:** Deploy job: `workflow_dispatch` inputs `network` (string) and `version`; runs only on `refs/heads/master`; `environment: ${{ inputs.network }}`; checks out `refs/tags/service-v<version>`, checks it is on master, overlays `k8s/networks/` from `origin/master`, refuses a missing env file; finds the image digest; writes `DEPLOY_KUBECONFIG` (plain) to `$RUNNER_TEMP` with umask 077, failing if empty; creates secret `epoch-stakes-<network>` from `CRANK_KEYPAIR`, `RPC_URL` and Telegram (when both set) via files or `--from-literal` with `--dry-run=client | kubectl apply`; applies the three manifests by envsubst with the image by digest; waits for rollout and `/health` (as today). Remove the `NETWORKS` matrix and the `ghcr-secret` rewrite.
- [ ] **Step 3:** `docs/service-setup.md`: rewrite for this flow (namespace.sh, environment secrets, mainnet reviewers, tag, deploy, the DNS record, the sync check). Keep "same key as the crank" and the sigmabuffer.
- [ ] **Step 4:** Verify: YAML parses; `actionlint` if installed.
- [ ] **Step 5:** Commit `deploy: release by tag, deploy one network by hand, scoped kubeconfig`.

### Task 4: Sync check replaces the cron

**Files (epoch-stakes-crank):**
- Create: `src/check.ts`, `test/check.test.ts` (or the repo's test location)
- Create: `.github/workflows/check.yml`; Delete: `.github/workflows/crank.yml`
- Modify: `README.md`, `package.json` (`"check": "tsx src/check.ts"`)

- [ ] **Step 1: Test** `outOfSync({clockEpoch, currentEpoch, slotIndex, slotsInEpoch, slotMs})`: `false` when `currentEpoch >= clockEpoch`; `false` when behind with `slotIndex*slotMs < min(600000, slotsInEpoch*slotMs/3)`; `true` when behind past that grace. Cases: mainnet-like (432000 slots, 400 ms: grace 600 s), edgenet-like (9000 slots, 190 ms: grace 570 s).
- [ ] **Step 2:** Run `npm test`: FAIL (no module).
- [ ] **Step 3:** Implement `outOfSync` and a `main` that, for each cluster in `CLUSTERS` (default `mainnet,devnet,testnet,edgenet`, RPC URLs from the existing config's env vars and defaults), reads `getEpochInfo`, `current`'s first 8 bytes and the slot time; prints one line per network; sends a Telegram alert (existing `notify.ts`) for each out-of-sync or unreachable network; exits 1 if any.
- [ ] **Step 4:** `npm test` and `npm run -s typecheck`: PASS. `npm run -s check` against the public RPCs prints four lines.
- [ ] **Step 5:** `check.yml`: schedule `*/10 * * * *` and `workflow_dispatch`; secrets `*_RPC_URL`, `TELEGRAM_*` only (no `CRANK_KEYPAIR`); runs `npm ci && npm run -s check`.
- [ ] **Step 6:** Commit `sync check replaces the cron crank`.

### Task 5: Cutover (controller, with Dean)

- [ ] Open the three PRs; when CI is green and Dean OKs, merge.
- [ ] `namespace.sh` for devnet, testnet, edgenet, mainnet; environments with `DEPLOY_KUBECONFIG` and `CRANK_KEYPAIR`; Dean sets `RPC_URL` and Telegram values; mainnet gets Dean as required reviewer.
- [ ] Tag `service-v0.1.0` on master; wait for the image.
- [ ] Disable the cron workflow; deploy devnet, testnet, edgenet, mainnet; each `/health` green; `current` at the clock epoch everywhere; run the sync check by hand: green.
- [ ] Delete `CRANK_KEYPAIR` from the epoch-stakes-crank repo secrets.
- [ ] Deploy Afterglow coordinator then API to edgenet, version 0.1.0; check `/health`, `/api/health`, `/api/v1/summary`. Close PR #5.
