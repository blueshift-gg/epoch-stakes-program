import { type Address, getAddressDecoder } from '@solana/kit';
import { ENTRY_LEN, HEADER_LEN } from './constants.js';
import type { Entry } from './list.js';

/** Stake thresholds matching the program's stored indices. */
export enum Threshold {
  /** Strictly more than 2/3 of total stake (TowerBFT supermajority). */
  Supermajority = 'supermajority',
  /** At least 60% of total stake (Alpenglow slow finalization). */
  AlpenglowSlow = 'alpenglowSlow',
  /** At least 80% of total stake (Alpenglow fast finalization). */
  AlpenglowFast = 'alpenglowFast',
}

/** Whether `stake` out of `total` meets `threshold` (same integer math as the program). */
export function meetsThreshold(threshold: Threshold, stake: bigint, total: bigint): boolean {
  switch (threshold) {
    case Threshold.Supermajority:
      return stake * 3n > total * 2n;
    case Threshold.AlpenglowSlow:
      return stake * 5n >= total * 3n;
    case Threshold.AlpenglowFast:
      return stake * 5n >= total * 4n;
  }
}

/** A decoded `current` / `previous` stake set. */
export type StakeSet = {
  epoch: bigint;
  totalStake: bigint;
  supermajorityIndex: number;
  agSlowIndex: number;
  agFastIndex: number;
  /** Stakes, descending. */
  stakes: bigint[];
  /** Vote account addresses, in the same order as `stakes`. */
  addresses: Address[];
};

const addressDecoder = getAddressDecoder();

/**
 * Decode account data, including the variable-length stakes and addresses.
 * Unlike the generated `getEpochStakesDecoder`, this returns `null` rather
 * than throwing on short data. The accounts have no discriminator; decode them
 * as fetched from their known addresses. Returns `null` for an empty /
 * invalidated set (`count == 0`) or malformed data.
 */
export function decodeStakeSet(data: Uint8Array): StakeSet | null {
  if (data.length < HEADER_LEN) return null;
  const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
  const count = view.getUint16(16, true);
  if (count === 0 || data.length < HEADER_LEN + count * ENTRY_LEN) return null;
  const stakes = Array.from({ length: count }, (_, i) => view.getBigUint64(HEADER_LEN + 8 * i, true));
  const base = HEADER_LEN + 8 * count;
  const addresses = Array.from({ length: count }, (_, i) =>
    addressDecoder.decode(data.subarray(base + 32 * i, base + 32 * (i + 1))),
  );
  return {
    epoch: view.getBigUint64(0, true),
    totalStake: view.getBigUint64(8, true),
    supermajorityIndex: view.getUint16(18, true),
    agSlowIndex: view.getUint16(20, true),
    agFastIndex: view.getUint16(22, true),
    stakes,
    addresses,
  };
}

export function stakeSetEntries(set: StakeSet): Entry[] {
  return set.addresses.map((address, i) => ({ address, stake: set.stakes[i] }));
}

/** The stored index for `threshold`: the top `index + 1` entries alone meet it. */
export function thresholdIndex(set: StakeSet, threshold: Threshold): number {
  switch (threshold) {
    case Threshold.Supermajority:
      return set.supermajorityIndex;
    case Threshold.AlpenglowSlow:
      return set.agSlowIndex;
    case Threshold.AlpenglowFast:
      return set.agFastIndex;
  }
}

/**
 * Sum of the stakes selected by `bitmap`: bit `i` (LSB-first within byte
 * `i / 8`) selects entry `i`. Bits past the set's length are ignored.
 */
export function bitmapStake(set: StakeSet, bitmap: Uint8Array): bigint {
  let sum = 0n;
  for (let i = 0; i < set.stakes.length; i++) {
    const byte = bitmap[i >> 3];
    if (byte !== undefined && (byte >> (i & 7)) & 1) sum += set.stakes[i];
  }
  return sum;
}

/** Whether the entries selected by `bitmap` meet `threshold`. */
export function bitmapMeets(set: StakeSet, bitmap: Uint8Array, threshold: Threshold): boolean {
  return meetsThreshold(threshold, bitmapStake(set, bitmap), set.totalStake);
}
