// Prints the decoded current/previous sets as JSON (used by scripts/e2e.sh).
import { createSolanaRpc, createSolanaRpcSubscriptions, generateKeyPairSigner } from '@solana/kit';
import { EpochStakesClient, type StakeSet } from '../src/index.js';

const url = process.env.RPC_URL ?? 'http://127.0.0.1:8899';
const client = new EpochStakesClient({
  rpc: createSolanaRpc(url),
  rpcSubscriptions: createSolanaRpcSubscriptions(process.env.WS_URL ?? url.replace('http', 'ws').replace('8899', '8900')),
  payer: await generateKeyPairSigner(),
});
const summary = (s: StakeSet | null) =>
  s && {
    epoch: Number(s.epoch),
    totalStake: s.totalStake.toString(),
    count: s.stakes.length,
    sum: s.stakes.reduce((a, b) => a + b, 0n).toString(),
    indices: [s.supermajorityIndex, s.agSlowIndex, s.agFastIndex],
    addresses: s.addresses,
  };
const { current, previous } = await client.fetch();
console.log(JSON.stringify({ current: summary(current), previous: summary(previous) }));
