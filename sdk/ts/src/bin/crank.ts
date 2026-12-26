#!/usr/bin/env node
/**
 * epoch-stakes-crank: publish the current epoch's stake set if it isn't
 * already (once, or forever with --watch).
 *
 *   RPC_URL=https://api.devnet.solana.com CRANK_KEYPAIR='[...]' epoch-stakes-crank
 *   epoch-stakes-crank --url <rpc> --ws-url <ws> --keypair ~/.config/solana/crank.json --watch 600
 *   # Just this epoch's canonical address list, as raw 32-byte addresses (no transactions sent):
 *   epoch-stakes-crank --keypair ... --dump-list list.bin   # or `-` for stdout
 */
import { readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { parseArgs } from 'node:util';
import { address, createSolanaRpc, createSolanaRpcSubscriptions } from '@solana/kit';
import { EpochStakesClient, keypairFromJson } from '../client.js';
import { encodeAddresses } from '../list.js';

const { values } = parseArgs({
  options: {
    url: { type: 'string', default: process.env.RPC_URL ?? 'https://api.devnet.solana.com' },
    'ws-url': { type: 'string', default: process.env.WS_URL },
    keypair: { type: 'string', default: process.env.CRANK_KEYPAIR },
    'priority-fee': { type: 'string', default: process.env.PRIORITY_FEE },
    'quote-batch': { type: 'string', default: process.env.QUOTE_BATCH },
    // Your sigmabuffer deployment, with this keypair as its authority.
    sigmabuffer: { type: 'string', default: process.env.SIGMABUFFER },
    watch: { type: 'string' },
    'dump-list': { type: 'string' },
  },
});

/** Default websocket URL: http(s) -> ws(s); local validator RPC port 8899 -> 8900. */
function wsUrlFor(url: string): string {
  const u = new URL(url);
  u.protocol = u.protocol === 'https:' ? 'wss:' : 'ws:';
  if (u.port === '8899') u.port = '8900';
  return u.toString();
}

function readKeypair(value: string | undefined): string {
  if (!value) throw new Error('missing --keypair / CRANK_KEYPAIR (a keypair file path or JSON byte array)');
  if (value.trim().startsWith('[')) return value;
  return readFileSync(value.replace(/^~(?=\/)/, homedir()), 'utf8');
}

async function runOnce(client: EpochStakesClient): Promise<boolean> {
  try {
    const outcome = await client.crank();
    if (outcome.kind === 'upToDate') console.log(`up to date: epoch ${outcome.epoch}`);
    else console.log(`updated: epoch ${outcome.epoch}, ${outcome.entries} vote accounts, signature ${outcome.signature}`);
    return true;
  } catch (e) {
    console.error('crank failed:', e);
    return false;
  }
}

const url = values.url!;
const payer = await keypairFromJson(readKeypair(values.keypair));
const client = new EpochStakesClient({
  rpc: createSolanaRpc(url),
  rpcSubscriptions: createSolanaRpcSubscriptions(values['ws-url'] ?? wsUrlFor(url)),
  payer,
  priorityFee: values['priority-fee'] ? BigInt(values['priority-fee']) : undefined,
  // Above 32, quotes go in 4 KiB v1 transactions (120 fits, the default), with a v0 fallback.
  quoteBatch: values['quote-batch'] ? Number(values['quote-batch']) : undefined,
  // An unset CI variable arrives as an empty string.
  sigmabuffer: values.sigmabuffer?.trim() ? address(values.sigmabuffer.trim()) : undefined,
});

const dumpPath = values['dump-list'];
if (dumpPath) {
  try {
    const list = await client.buildList();
    const bytes = encodeAddresses(list.entries);
    if (dumpPath === '-') process.stdout.write(bytes);
    else writeFileSync(dumpPath, bytes);
    console.error(
      `epoch ${list.epoch}: ${list.entries.length} vote accounts, total stake ${list.totalStake}, ${bytes.length} bytes`,
    );
    process.exit(0);
  } catch (e) {
    console.error('dump failed:', e);
    process.exit(1);
  }
}

console.log(`cranking ${url} as ${payer.address} via ${client.sigmabuffer ? `sigmabuffer ${client.sigmabuffer}` : 'a loader-v3 buffer'}`);
if (values.watch) {
  const seconds = Number(values.watch);
  for (;;) {
    await runOnce(client);
    await new Promise((r) => setTimeout(r, seconds * 1000));
  }
} else {
  process.exit((await runOnce(client)) ? 0 : 1);
}
