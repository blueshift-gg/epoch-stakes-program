#!/usr/bin/env bash
# End-to-end test against a local solana-test-validator with short epochs.
# Four epochs in a row, checking each publish and each rotation:
#   E    Rust crank via a sigmabuffer
#   E+1  TS crank via a sigmabuffer
#   E+2  Rust crank via a loader-v3 buffer
#   E+3  TS crank via a loader-v3 buffer
#
# Usage: scripts/e2e.sh   (after `cargo build-sbf --manifest-path program/Cargo.toml`)
#
# Building the sigmabuffer needs `sbpf` and sigmabuffer's source
# (SIGMABUFFER_SRC, default ../chadbuffer/src/sigmabuffer/sigmabuffer.s).
set -euo pipefail
cd "$(dirname "$0")/.."

WORK=$(mktemp -d)
LEDGER="$WORK/ledger"
PAYER="$WORK/payer.json"
# Non-default ports so it never talks to another local validator.
RPC_PORT=${E2E_RPC_PORT:-18899}
URL=http://127.0.0.1:$RPC_PORT
WS_URL=ws://127.0.0.1:$((RPC_PORT + 1))
export WS_URL
if curl -s -o /dev/null "$URL"; then
  echo "port $RPC_PORT is already in use; set E2E_RPC_PORT" >&2
  exit 1
fi
# The test validator loads the program at its address; no keypair needed.
PROGRAM_ID=Stakes3chUwJJn6hX3Ts5oBP9nJCjd6HRRLyFa1mzYH
solana-keygen new --no-bip39-passphrase -s -o "$PAYER" >/dev/null
PAYER_ADDRESS=$(solana-keygen pubkey "$PAYER")

# A sigmabuffer with the payer compiled in as its authority, at a fresh address.
SIGMABUFFER_SRC=${SIGMABUFFER_SRC:-../chadbuffer/src/sigmabuffer/sigmabuffer.s}
solana-keygen new --no-bip39-passphrase -s -o "$WORK/sigmabuffer-keypair.json" >/dev/null
SIGMABUFFER=$(solana-keygen pubkey "$WORK/sigmabuffer-keypair.json")
mkdir "$WORK/sigma"
cp "$SIGMABUFFER_SRC" "$WORK/sigma/sigmabuffer.s"
python3 - "$PAYER" >"$WORK/sigma/authority.s" <<'PY'
import json, struct, sys
key = bytes(json.load(open(sys.argv[1]))[32:])
for i, word in enumerate(struct.unpack("<4Q", key)):
    print(f".equ AUTHORITY_{i}, 0x{word:016x}")
PY
sbpf build -i "$WORK/sigma/sigmabuffer.s" -d "$WORK/sigma" >/dev/null

cargo build -q -p epoch-stakes-crank
(cd sdk/ts && npm run -s build)

solana-test-validator --reset --quiet --ledger "$LEDGER" --slots-per-epoch 64 \
  --rpc-port "$RPC_PORT" --faucet-port $((RPC_PORT + 2)) --gossip-port $((RPC_PORT + 3)) \
  --dynamic-port-range $((RPC_PORT + 10))-$((RPC_PORT + 40)) \
  --upgradeable-program "$PROGRAM_ID" target/deploy/epoch_stakes_program.so none \
  --upgradeable-program "$SIGMABUFFER" "$WORK/sigma/sigmabuffer.so" none \
  >"$WORK/validator.log" 2>&1 &
VALIDATOR=$!
cleanup() {
  local status=$?
  kill "$VALIDATOR" 2>/dev/null
  wait "$VALIDATOR" 2>/dev/null || true
  rm -rf "$WORK"
  exit "$status"
}
trap cleanup EXIT

for _ in $(seq 60); do solana -u "$URL" cluster-version >/dev/null 2>&1 && break; sleep 1; done
solana -u "$URL" airdrop 100 "$PAYER_ADDRESS" >/dev/null

epoch() { solana -u "$URL" epoch-info --output json | python3 -c 'import json,sys; print(json.load(sys.stdin)["epoch"])'; }
wait_for_epoch() { while [ "$(epoch)" -lt "$1" ]; do sleep 2; done; }
# Settle into the start of a fresh epoch (>= 1) so a crank can't straddle a boundary.
next_epoch() { local e; e=$(epoch); wait_for_epoch $((e + 1)); sleep 2; }

dump() { (cd sdk/ts && RPC_URL=$URL npx -s tsx scripts/dump.ts); }
rust_crank() { target/debug/epoch-stakes-crank --url "$URL" --keypair "$PAYER" "$@"; }
ts_crank() { (cd sdk/ts && node dist/bin/crank.js --url "$URL" --ws-url "$WS_URL" --keypair "$PAYER" "$@"); }
# The sigmabuffer buffer for epoch $1 must be closed after its crank.
assert_buffer_closed() {
  local buffer
  buffer=$(solana create-address-with-seed --from "$PAYER_ADDRESS" "epoch-stakes-$1" "$SIGMABUFFER")
  if solana -u "$URL" account "$buffer" >/dev/null 2>&1; then
    echo "sigmabuffer buffer $buffer for epoch $1 was left open" >&2
    exit 1
  fi
}
# Publish the next epoch with `$@`, then check `previous` rotated from the last set.
crank_next_epoch() {
  next_epoch
  local e; e=$(epoch)
  echo "== epoch $e: $*"
  "$@" | tee "$WORK/crank.log"
  grep -q "updated: epoch $e" "$WORK/crank.log"
  assert_buffer_closed "$e"
  cp "$WORK/after.json" "$WORK/before.json"
  dump >"$WORK/after.json"
  python3 - "$WORK/before.json" "$WORK/after.json" "$e" <<'PY'
import json, sys
a = json.load(open(sys.argv[1])); b = json.load(open(sys.argv[2])); e = int(sys.argv[3])
assert b["current"]["epoch"] == e, b
assert b["current"]["sum"] == b["current"]["totalStake"], b
if e == a["current"]["epoch"] + 1:
    assert b["previous"] == a["current"], (a, b)   # rotated byte-for-byte
else:
    assert b["previous"] is None, b
PY
}

next_epoch
E=$(epoch)
echo "== epoch $E: dump list (Rust + TS), then Rust crank via sigmabuffer"
rust_crank --dump-list "$WORK/list-rs.bin"
ts_crank --dump-list - >"$WORK/list-ts.bin"
cmp "$WORK/list-rs.bin" "$WORK/list-ts.bin"
rust_crank --sigmabuffer "$SIGMABUFFER" | tee "$WORK/crank.log"
grep -q "via sigmabuffer $SIGMABUFFER" "$WORK/crank.log"
rust_crank --sigmabuffer "$SIGMABUFFER" | grep -q "up to date"
assert_buffer_closed "$E"
dump | tee "$WORK/after.json"
python3 - "$WORK/after.json" "$E" "$WORK/list-rs.bin" <<'PY'
import json, sys
d = json.load(open(sys.argv[1])); e = int(sys.argv[2])
B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"
def b58(s):
    n = 0
    for c in s: n = n * 58 + B58.index(c)
    return n.to_bytes(32, "big")
dumped = open(sys.argv[3], "rb").read()
assert dumped == b"".join(b58(a) for a in d["current"]["addresses"]), "dumped list != published list"
assert d["current"]["epoch"] == e, d
assert d["current"]["count"] >= 1 and d["current"]["sum"] == d["current"]["totalStake"], d
assert d["previous"] is None, d   # no adjacent prior set: invalidated
PY

crank_next_epoch ts_crank --sigmabuffer "$SIGMABUFFER"
crank_next_epoch rust_crank
crank_next_epoch ts_crank
echo "== e2e passed"
