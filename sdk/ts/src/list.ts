import { type Address, getAddressEncoder } from '@solana/kit';

/** A vote account and its epoch stake. */
export type Entry = { address: Address; stake: bigint };

const addressEncoder = getAddressEncoder();

/** Compare two addresses by their raw 32 bytes (not base58 string order!). */
export function compareAddressBytes(a: Address, b: Address): number {
  const x = addressEncoder.encode(a);
  const y = addressEncoder.encode(b);
  for (let i = 0; i < 32; i++) {
    if (x[i] !== y[i]) return x[i] - y[i];
  }
  return 0;
}

/** Canonical order required by `update`: stake descending, then address bytes ascending. */
export function compareEntries(a: Entry, b: Entry): number {
  if (a.stake !== b.stake) return a.stake > b.stake ? -1 : 1;
  return compareAddressBytes(a.address, b.address);
}

export function sortCanonical(entries: Entry[]): Entry[] {
  return entries.sort(compareEntries);
}

/** Whether `entries` is in canonical order with no duplicates or zero stakes. */
export function isCanonical(entries: readonly Entry[]): boolean {
  return entries.every((e, i) => e.stake > 0n && (i === 0 || compareEntries(entries[i - 1], e) < 0));
}

/** Raw `[Address; n]` bytes as `update` reads them. */
export function encodeAddresses(entries: readonly Entry[]): Uint8Array {
  const out = new Uint8Array(32 * entries.length);
  entries.forEach((e, i) => out.set(addressEncoder.encode(e.address), 32 * i));
  return out;
}
