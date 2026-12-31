#!/usr/bin/env bash
# End-to-end test against a local solana-test-validator with short epochs.
# Four epochs in a row, checking each publish and each rotation:
#   E    Rust crank via a sigmabuffer
#   E+1  TS crank via a sigmabuffer
#   E+2  Rust crank via a loader-v3 buffer
#   E+3  TS crank via a loader-v3 buffer
# Then the service (epoch-stakes-service) on its own: it rolls each new epoch
# and alerts a mock Telegram, and its /health goes red and green again with a
# drained payer and a frozen RPC.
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
# The service phase: mock Telegram, service A, service B.
TELEGRAM_PORT=$((RPC_PORT + 50))
A_PORT=$((RPC_PORT + 51))
B_PORT=$((RPC_PORT + 52))
for port in "$RPC_PORT" "$TELEGRAM_PORT" "$A_PORT" "$B_PORT"; do
  if curl -s -o /dev/null "http://127.0.0.1:$port"; then
    echo "port $port is already in use; set E2E_RPC_PORT" >&2
    exit 1
  fi
done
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

cargo build -q -p epoch-stakes-crank -p epoch-stakes-service
cargo build -q -p epoch-stakes-sdk --example open_buffer
(cd sdk/ts && npm run -s build)

solana-test-validator --reset --quiet --ledger "$LEDGER" --slots-per-epoch 64 \
  --rpc-port "$RPC_PORT" --faucet-port $((RPC_PORT + 2)) --gossip-port $((RPC_PORT + 3)) \
  --dynamic-port-range $((RPC_PORT + 10))-$((RPC_PORT + 40)) \
  --upgradeable-program "$PROGRAM_ID" target/deploy/epoch_stakes_program.so none \
  --upgradeable-program "$SIGMABUFFER" "$WORK/sigma/sigmabuffer.so" none \
  >"$WORK/validator.log" 2>&1 &
VALIDATOR=$!
# Background processes of the service phase, killed on exit.
SERVICE_PIDS=()
cleanup() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    for log in "$WORK"/service-*.log "$WORK/telegram.jsonl"; do
      [ -f "$log" ] && { echo "--- $log"; tail -n 40 "$log"; } >&2
    done
  fi
  for pid in "${SERVICE_PIDS[@]+"${SERVICE_PIDS[@]}"}"; do kill "$pid" 2>/dev/null || true; done
  kill -CONT "$VALIDATOR" 2>/dev/null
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

# ---- The service ------------------------------------------------------------
# A mock Telegram that appends each sendMessage body as a line.
cat >"$WORK/telegram.py" <<'PY'
import http.server, sys
port, path = int(sys.argv[1]), sys.argv[2]
class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("content-length", 0)))
        with open(path, "ab") as f:
            f.write(body.replace(b"\n", b"\\n") + b"\n")
        out = b'{"ok":true}'
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)
    def log_message(self, *args):
        pass
http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
TELEGRAM_LOG="$WORK/telegram.jsonl"
touch "$TELEGRAM_LOG"
python3 -I "$WORK/telegram.py" "$TELEGRAM_PORT" "$TELEGRAM_LOG" &
SERVICE_PIDS+=($!)

# start_service NAME PORT NETWORK KEYPAIR [VAR=VALUE...]
start_service() {
  local name=$1 port=$2 network=$3 keypair=$4
  shift 4
  env RPC_URL="$URL" CRANK_KEYPAIR="$keypair" NETWORK="$network" PORT="$port" \
    TELEGRAM_BOT_TOKEN=t TELEGRAM_CHAT_ID=-1 TELEGRAM_API_URL="http://127.0.0.1:$TELEGRAM_PORT" \
    "$@" target/debug/epoch-stakes-service >"$WORK/service-$name.log" 2>&1 &
  SERVICE_PIDS+=($!)
  LAST_SERVICE=$!
}
# health_is PORT CODE PYTHON_EXPR: /health answers CODE and the expression
# holds for its JSON body `d`.
health_is() {
  local out code body
  out=$(curl -s -w '\n%{http_code}' "http://127.0.0.1:$1/health") || return 1
  code=${out##*$'\n'}
  body=${out%$'\n'*}
  [ "$code" = "$2" ] || return 1
  python3 -c 'import json, sys; d = json.loads(sys.argv[1]); sys.exit(0 if eval(sys.argv[2]) else 1)' "$body" "$3"
}
# alerts PATTERN: how many Telegram messages contain PATTERN (fixed string).
alerts() { grep -cF -- "$1" "$TELEGRAM_LOG" || true; }
# wait_until SECONDS WHAT COMMAND...
wait_until() {
  local deadline=$((SECONDS + $1)) what=$2
  shift 2
  until "$@"; do
    if [ "$SECONDS" -ge "$deadline" ]; then
      echo "timed out waiting for: $what" >&2
      exit 1
    fi
    sleep 1
  done
}

next_epoch
E=$(epoch)
echo "== service A: closes a leftover buffer at start, then rolls epoch $E on its own"
# A buffer for the previous epoch, left open as by a crank that died midway.
RPC_URL=$URL PAYER=$PAYER SIGMABUFFER=$SIGMABUFFER EPOCH=$((E - 1)) target/debug/examples/open_buffer >/dev/null
if ! solana -u "$URL" account "$(solana create-address-with-seed --from "$PAYER_ADDRESS" "epoch-stakes-$((E - 1))" "$SIGMABUFFER")" >/dev/null 2>&1; then
  echo "could not leave a buffer open for epoch $((E - 1))" >&2
  exit 1
fi
start_service a "$A_PORT" localnet "$PAYER" SIGMABUFFER="$SIGMABUFFER" REQUIRE_SIGMABUFFER=true
A=$LAST_SERVICE
# Clock and current can move on while we poll (64-slot epochs): compare them
# to each other, not to a value read earlier.
wait_until 30 "A green at epoch $E" health_is "$A_PORT" 200 "d['epoch'] == d['current'] >= $E and d['balance_sol'] > 1"
wait_until 30 "A's roll alert for epoch $E" grep -qF "rolled epoch stakes to epoch <b>$E</b>" "$TELEGRAM_LOG"
grep -qF "cranking localnet as $PAYER_ADDRESS via sigmabuffer $SIGMABUFFER" "$WORK/service-a.log"
grep -qF "closed the leftover buffer for epoch $((E - 1))" "$WORK/service-a.log"
assert_buffer_closed $((E - 1))
assert_buffer_closed "$E"

echo "== service A: follows the boundary to epoch $((E + 1))"
wait_for_epoch $((E + 1))
wait_until 30 "A green at epoch $((E + 1))" health_is "$A_PORT" 200 "d['epoch'] == d['current'] >= $((E + 1))"
wait_until 30 "A's roll alert for epoch $((E + 1))" grep -qF "rolled epoch stakes to epoch <b>$((E + 1))</b>" "$TELEGRAM_LOG"
assert_buffer_closed $((E + 1))

echo "== a service told to require a sigmabuffer refuses to start without one"
if env RPC_URL="$URL" CRANK_KEYPAIR="$PAYER" NETWORK=localnet REQUIRE_SIGMABUFFER=true SIGMABUFFER= PORT=$B_PORT \
  target/debug/epoch-stakes-service >"$WORK/service-nosigma.log" 2>&1; then
  echo "started without SIGMABUFFER" >&2
  exit 1
fi
grep -qF "SIGMABUFFER is required" "$WORK/service-nosigma.log"

echo "== service B: an unfunded payer turns /health red and alerts once"
solana-keygen new --no-bip39-passphrase -s -o "$WORK/unfunded.json" >/dev/null
UNFUNDED=$(solana-keygen pubkey "$WORK/unfunded.json")
# Its own network name, so its alerts are told apart from A's.
start_service b "$B_PORT" localnet-b "$WORK/unfunded.json"
B=$LAST_SERVICE
wait_until 10 "B red on its balance" health_is "$B_PORT" 503 "'below the threshold' in d['reason']"
sleep 10
[ "$(alerts "Top up <code>$UNFUNDED</code>")" = 1 ] || { echo "expected one low-balance alert from B" >&2; exit 1; }
kill "$B"

echo "== service A: a frozen RPC turns /health red, then green again"
failed_before=$(alerts "<b>localnet</b>: epoch stakes crank failed")
recovered_before=$(alerts "<b>localnet</b>: epoch stakes crank recovered")
kill -STOP "$VALIDATOR"
# Red once the last success is 3 minutes old; each check waits out the RPC
# client's 30 s timeout.
wait_until 240 "A red with check failing" health_is "$A_PORT" 503 "d['reason'].startswith('check failing:')"
# The alert waits for a second failed check, and each frozen check waits out
# the RPC client's timeouts.
a_failure_alerted() { [ "$(alerts "<b>localnet</b>: epoch stakes crank failed")" -gt "$failed_before" ]; }
wait_until 150 "A's failure alert" a_failure_alerted
# The RPC URL is redacted from /health, the alerts and the log.
for where in "$(curl -s "http://127.0.0.1:$A_PORT/health")" "$(cat "$TELEGRAM_LOG")" "$(cat "$WORK/service-a.log")"; do
  case "$where" in *"127.0.0.1:$RPC_PORT"*) echo "the RPC URL leaked: $where" >&2; exit 1 ;; esac
done
grep -qF "&lt;rpc&gt;" "$TELEGRAM_LOG"
kill -CONT "$VALIDATOR"
wait_until 90 "A green again" health_is "$A_PORT" 200 "d['epoch'] == d['current']"
wait_until 30 "A's recovery alert" sh -c "[ \"\$(grep -cF '<b>localnet</b>: epoch stakes crank recovered' '$TELEGRAM_LOG')\" -gt $recovered_before ]"
kill -0 "$A"

echo "== service A: exits cleanly on SIGTERM"
kill -TERM "$A"
code=0
wait "$A" || code=$?
[ "$code" = 0 ] || { echo "A exited with $code on SIGTERM" >&2; exit 1; }
grep -qF "SIGTERM: shutting down" "$WORK/service-a.log"
echo "== service e2e passed"
echo "== e2e passed"
