#!/usr/bin/env bash
# Snapshot mainnet's staked vote accounts into the SDK's test fixture
# (sdk/rust/tests/fixtures/mainnet.json), for the Mollusk ordering test.
#
# Uses getVoteAccounts, which is about one epoch ahead of the runtime's epoch
# stakes and unfiltered: a realistic distribution, not the exact onchain set.
#
# Usage: scripts/fetch-mainnet-fixture.sh [RPC_URL]
set -euo pipefail
cd "$(dirname "$0")/.."
URL=${1:-https://api.mainnet-beta.solana.com}
OUT=sdk/rust/tests/fixtures/mainnet.json
mkdir -p "$(dirname "$OUT")"

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
rpc() { curl -sf "$URL" -H 'content-type: application/json' -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":$2}"; }
rpc getVoteAccounts '[{"keepUnstakedDelinquents":true}]' >"$TMP/votes.json"
rpc getEpochInfo '[]' >"$TMP/epoch.json"

python3 -I - "$OUT" "$TMP/votes.json" "$TMP/epoch.json" <<'PY'
import json, sys
out = sys.argv[1]
votes = json.load(open(sys.argv[2]))["result"]
epoch = json.load(open(sys.argv[3]))["result"]
everything = votes["current"] + votes["delinquent"]
staked = sorted(([v["votePubkey"], v["activatedStake"]] for v in everything if v["activatedStake"] > 0), key=lambda x: x[0])
fixture = {
    "source": "mainnet-beta getVoteAccounts (activatedStake)",
    "epoch": epoch["epoch"],
    "vote_accounts_total": len(everything),
    "staked": staked,
}
with open(out, "w") as f:
    json.dump(fixture, f, separators=(",", ":"))
    f.write("\n")
print(f"epoch {fixture['epoch']}: {len(staked)} staked of {len(everything)} vote accounts -> {out}")
PY
