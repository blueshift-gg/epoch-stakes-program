import { type Address, getAddressDecoder } from '@solana/kit';
import { describe, expect, it } from 'vitest';
import {
  HEADER_LEN,
  MAX_COMPUTE_UNITS,
  MAX_LOADED_ACCOUNTS_DATA,
  Threshold,
  bitmapMeets,
  bitmapStake,
  decodeEpochStakes,
  decodeStakeSet,
  encodeAddresses,
  getEpochStakesDecoder,
  isCanonical,
  priorityFeeLamports,
  sortCanonical,
  thresholdIndex,
  transactionLimits,
} from '../src/index.js';

const addr = (byte: number) => getAddressDecoder().decode(new Uint8Array(32).fill(byte)) as Address;

function encode(epoch: bigint, entries: { address: Address; stake: bigint }[], indices: [number, number, number], pad = 0) {
  const n = entries.length;
  const data = new Uint8Array(HEADER_LEN + 40 * n + pad);
  const view = new DataView(data.buffer);
  view.setBigUint64(0, epoch, true);
  view.setBigUint64(8, entries.reduce((s, e) => s + e.stake, 0n), true);
  view.setUint16(16, n, true);
  indices.forEach((v, i) => view.setUint16(18 + 2 * i, v, true));
  entries.forEach((e, i) => view.setBigUint64(HEADER_LEN + 8 * i, e.stake, true));
  data.set(encodeAddresses(entries), HEADER_LEN + 8 * n);
  return data;
}

const entries = [
  { address: addr(1), stake: 50n },
  { address: addr(2), stake: 30n },
  { address: addr(3), stake: 20n },
];

describe('list', () => {
  it('sorts by stake desc then raw address bytes asc', () => {
    const v = sortCanonical([
      { address: addr(2), stake: 5n },
      { address: addr(1), stake: 1n },
      { address: addr(1), stake: 5n },
    ]);
    expect(v.map((e) => [e.address, e.stake])).toEqual([[addr(1), 5n], [addr(2), 5n], [addr(1), 1n]]);
    expect(isCanonical(v)).toBe(true);
    expect(isCanonical([v[1], v[0], v[2]])).toBe(false);
  });
});

describe('state', () => {
  const data = encode(7n, entries, [1, 0, 2], 64);

  it('decodes the full set', () => {
    const s = decodeStakeSet(data)!;
    expect(s.epoch).toBe(7n);
    expect(s.totalStake).toBe(100n);
    expect(s.addresses).toEqual(entries.map((e) => e.address));
    expect(s.stakes).toEqual([50n, 30n, 20n]);
    expect(thresholdIndex(s, Threshold.AlpenglowSlow)).toBe(0);
    expect(bitmapStake(s, new Uint8Array([0b101]))).toBe(70n);
    expect(bitmapMeets(s, new Uint8Array([0b011]), Threshold.Supermajority)).toBe(true);
    expect(bitmapMeets(s, new Uint8Array([0b011]), Threshold.AlpenglowFast)).toBe(true);
    expect(bitmapMeets(s, new Uint8Array([0b010]), Threshold.AlpenglowSlow)).toBe(false);
  });

  it('rejects empty and truncated data', () => {
    expect(decodeStakeSet(new Uint8Array(HEADER_LEN))).toBeNull();
    expect(decodeStakeSet(data.subarray(0, 40))).toBeNull();
    expect(decodeStakeSet(data.subarray(0, HEADER_LEN - 1))).toBeNull();
  });

  it('decodes with the generated Codama decoder (no discriminator)', () => {
    const generated = getEpochStakesDecoder().decode(data);
    expect(generated.epoch).toBe(7n);
    expect(generated.totalStake).toBe(100n);
    expect(generated.count).toBe(3);
    expect([generated.supermajorityIndex, generated.agSlowIndex, generated.agFastIndex]).toEqual([1, 0, 2]);
    // Both arrays take their length from `count`; the zero padding is ignored.
    expect(generated.stakes).toEqual([50n, 30n, 20n]);
    expect(generated.addresses).toEqual(entries.map((e) => e.address));
    expect(typeof decodeEpochStakes).toBe('function');
  });
});

describe('v1 transaction limits', () => {
  it('sizes from the simulation with headroom, capped at the maximums', () => {
    expect(transactionLimits(10_000n, 100_000)).toEqual({ computeUnits: 13_000, loadedAccountsData: 152_768 });
    expect(transactionLimits(1_400_000n, 64 * 1024 * 1024)).toEqual({
      computeUnits: MAX_COMPUTE_UNITS,
      loadedAccountsData: MAX_LOADED_ACCOUNTS_DATA,
    });
  });

  it('converts micro-lamports per CU to a total, rounded up', () => {
    expect(priorityFeeLamports(1_000_000n, 13_000)).toBe(13_000n);
    expect(priorityFeeLamports(1n, 13_000)).toBe(1n);
    expect(priorityFeeLamports(0n, 13_000)).toBe(0n);
  });
});
