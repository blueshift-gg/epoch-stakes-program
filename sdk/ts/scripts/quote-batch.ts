// Quotes N random addresses with quoteBatch = N (checks 4 KiB v1 transactions).
import { createSolanaRpc, createSolanaRpcSubscriptions, generateKeyPairSigner } from '@solana/kit';
import { readFileSync } from 'node:fs';
import { EpochStakesClient, keypairFromJson } from '../src/index.js';

const url = process.env.RPC_URL!;
const n = Number(process.env.N ?? 120);
const client = new EpochStakesClient({
  rpc: createSolanaRpc(url),
  rpcSubscriptions: createSolanaRpcSubscriptions(process.env.WS_URL!),
  payer: await keypairFromJson(readFileSync(process.env.PAYER!, 'utf8')),
  quoteBatch: n,
});
const addresses = await Promise.all(Array.from({ length: n }, async () => (await generateKeyPairSigner()).address));
try {
  // Private no-fallback path, to check the cluster accepts 4 KiB v1 transactions.
  const direct = await (client as any).quoteInBatches(addresses, n, 1);
  console.log(`v1: quoted ${direct.length} addresses in one simulation`);
} catch (e) {
  console.log(`v1: rejected: ${(e as Error).message}`);
}
const stakes = await client.quote(addresses);
console.log(`quoted ${stakes.length} addresses; total stake ${await client.totalStake()}`);
