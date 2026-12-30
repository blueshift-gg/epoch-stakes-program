# Setting up epoch-stakes-service on a network

Do one network at a time, devnet first, then testnet, then edgenet, then mainnet, and finish each network's
checks before starting the next. Mainnet funding, secrets and deploys are done by the owner.

Below, `NET` is `devnet`, `testnet`, `edgenet` or `mainnet`, and `PREFIX` is the same name in capitals.

```sh
NET=devnet PREFIX=DEVNET RPC=<this network's RPC URL>
# edgenet: NET=edgenet PREFIX=EDGENET RPC=https://edgenet.solana.com
```

The TS crank does not know edgenet's public RPC, so for edgenet always pass
`EDGENET_RPC_URL` (step 3).

## 1. Make a new key

Each network gets its own new key. Do not reuse the GitHub crank's key.

```sh
solana-keygen new --no-bip39-passphrase -o ~/keys/epoch-stakes-service-$NET.json
KEY=$(solana-keygen pubkey ~/keys/epoch-stakes-service-$NET.json)
```

## 2. Fund it with about 1 SOL

On devnet or testnet, run `solana airdrop 1 $KEY -u $RPC` or transfer the SOL. On mainnet, the
owner transfers it. Keep the balance small.

## 3. Deploy its sigmabuffer with the TS crank

The service cannot deploy a sigmabuffer. Only `ensureSigmabuffer` in `epoch-stakes-crank` can. Run
that crank once with the new key on this network only. It deploys the sigmabuffer, which costs
about 0.006 SOL, and the new key keeps the upgrade authority. If `current` is behind, the run also
rolls it, which is safe because cranking is idempotent.

```sh
cd /Users/elon/dev/blueshift/epoch-stakes-crank && npm ci
CRANK_KEYPAIR=~/keys/epoch-stakes-service-$NET.json CLUSTERS=$NET ${PREFIX}_RPC_URL=$RPC npm run -s crank
SIGMA=$(solana create-address-with-seed --from $KEY epoch-stakes-sigmabuffer BPFLoaderUpgradeab1e11111111111111111111111)
solana program show $SIGMA -u $RPC        # Authority: $KEY
```

If Telegram is configured, this run also sends the 🛠 "deployed the crank's sigmabuffer" alert.

## 4. Set the secrets, the values and DNS

```sh
cd /Users/elon/dev/blueshift/epoch-stakes-program
# This network's secrets live in the GitHub environment named after it.
gh secret set CRANK_KEYPAIR --env $NET < ~/keys/epoch-stakes-service-$NET.json
gh secret set RPC_URL --env $NET --body "$RPC"
# Once, repo-wide: KUBE_CONFIG (base64), TELEGRAM_BOT_TOKEN, TELEGRAM_CHAT_ID.
# GHCR_TOKEN only if the shared ghcr-secret must be rewritten.
```

`gh secret set --env` creates the environment if it is missing. For mainnet, open Settings →
Environments → mainnet in the repo and add required reviewers, so every mainnet deploy waits for
approval. Do this before mainnet is listed in `NETWORKS`.

In `k8s/networks/$NET.env`, set `SIGMABUFFER=$SIGMA`. The deploy refuses to run without it, and the
pod refuses to start without it. On mainnet, also set `PRIORITY_FEE` to the
owner's value. Confirm `HOST`, create its DNS record, and open a PR to `master` with the change.

## 5. Enable the network and deploy

```sh
gh variable set NETWORKS --body devnet     # later devnet,testnet, then devnet,testnet,edgenet, then devnet,testnet,edgenet,mainnet
# Mainnet always deploys after the others went green, and waits for a reviewer.
```

Then merge the env-file PR, or run "Deploy service" by hand from Actions on `master` (other
branches only build). Each deploy ends by polling the pod's `/health` until it is 200.

## 6. Check it

```sh
kubectl get deploy epoch-stakes-$NET -o jsonpath='{.spec.replicas} {.spec.strategy.type}'   # 1 Recreate
curl -s -w ' %{http_code}\n' https://<HOST>/health                                          # 200 {"epoch":..,"current":..,"balance_sol":..}
kubectl logs deploy/epoch-stakes-$NET | head                                                # cranking <NET> as <KEY> via sigmabuffer <SIGMA>
```

On devnet, also run the release gate. Each check should turn red, then green again:

- Set `LOW_BALANCE_SOL=100` in `devnet.env` and redeploy. Expect a 503 with a reason containing
  `below the threshold`, and one ⚠️ alert. Then restore the value and expect a 200.
- Set the devnet environment's `RPC_URL` to a URL that cannot be reached and redeploy (the deploy's
  own `/health` wait fails, as it should). Within about 3 minutes, expect
  a 503 starting `check failing:` and one ❌ alert after the second failed check. Then restore the URL and expect a 200 and a ✅
  alert.

Add the network's `/health` URL to the uptime monitor. Then watch one epoch boundary: the 🔄 alert
should come from the service, signed by the new key.

Until the GitHub crank's schedule is removed, both cranks run. They use different keys, so they
never share a buffer. At worst one loses the race, gets `AlreadyUpdated` and closes its buffer,
which refunds the rent.
