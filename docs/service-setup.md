# Setting up epoch-stakes-service on a network

Every network runs its own pod, in its own namespace, with the crank key
`epochwwQPFoT2ieCm89LiSYLmE54etuSjTiicdPCJxg` and its sigmabuffer
`GPjuBstdW3LcEuvYteJsB45Y84x3gv37b79kdbhSv9AJ`, which exists on devnet, testnet, edgenet and
mainnet. Mainnet deploys wait for an approver.

Below, `NET` is `devnet`, `testnet`, `edgenet` or `mainnet`.

## Once per cluster

The ingress uses the cluster's `ClusterOriginIssuer` `afterglow-origin-ca`
(`kubectl get clusteroriginissuer afterglow-origin-ca` must be READY). DNS: one proxied record
for `epoch-stakes.blueshift.gg` pointing at the cluster's ingress, like the other services' hosts.

## 1. A new key, or the crank key

Use the crank key above. A different key needs its own sigmabuffer first: run the TS crank's
`ensureSigmabuffer` once with it on that network, and set `SIGMABUFFER` in
`k8s/networks/$NET.env` to `solana create-address-with-seed --from <key> epoch-stakes-sigmabuffer
BPFLoaderUpgradeab1e11111111111111111111111`. Fund the key with about 1 SOL per network.

## 2. Namespace and deployer (cluster admin)

```sh
k8s/setup/namespace.sh $NET <public API server URL> ~/epoch-stakes-$NET.kubeconfig
```

It creates `epoch-stakes-$NET` with a resource cap, copies `default/ghcr-secret` in, and writes a
kubeconfig whose deployer can change nothing outside the namespace. Running it again changes
nothing; it refuses to overwrite an existing file.

## 3. The network's GitHub environment

Create it first, deployable from `master` only, so no other branch's workflow can read its
secrets (the crank key is the same on every network, mainnet included). Mainnet also gets a
required reviewer.

```sh
R=repos/blueshift-gg/epoch-stakes-program
gh api -X PUT $R/environments/$NET --input - <<<'{"deployment_branch_policy":{"protected_branches":false,"custom_branch_policies":true}}'
gh api -X POST $R/environments/$NET/deployment-branch-policies -f name=master -f type=branch
# mainnet only: add "reviewers":[{"type":"User","id":<your user id>}] to the PUT above

gh secret set DEPLOY_KUBECONFIG --env $NET < ~/epoch-stakes-$NET.kubeconfig
gh secret set CRANK_KEYPAIR --env $NET < <crank keypair file>
gh secret set RPC_URL --env $NET            # prompts; nothing in shell history
gh secret set TELEGRAM_BOT_TOKEN --env $NET # optional, with TELEGRAM_CHAT_ID
gh secret set TELEGRAM_CHAT_ID --env $NET
rm ~/epoch-stakes-$NET.kubeconfig
```

`gh secret set --env` does not create the environment; without the step above it fails.

## 4. Release and deploy

```sh
git tag -m service-v0.1.0 service-v0.1.0 && git push origin service-v0.1.0   # once per release
gh workflow run service.yml -f network=$NET -f version=0.1.0
```

The deploy ends by polling the pod's `/health` until it is 200. A new network needs only its
`k8s/networks/$NET.env` on master and steps 2 and 3, never a release.

## 5. Check it

```sh
curl -s -w ' %{http_code}\n' https://epoch-stakes.blueshift.gg/$NET/health   # 200 {"epoch":..,"current":..,"balance_sol":..}
kubectl -n epoch-stakes-$NET logs deploy/epoch-stakes-$NET | head            # cranking $NET as epochww… via sigmabuffer GPju…
```

The keyless sync check in `blueshift-gg/epoch-stakes-crank` (`check.yml`, every 10 minutes)
compares each network's epoch with `current` and fails, and alerts, when one stays behind.
Nothing else cranks: one crank per network, so no two ever share the sigmabuffer.
