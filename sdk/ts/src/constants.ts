import { EPOCH_STAKES_PROGRAM_PROGRAM_ADDRESS } from './generated/index.js';

/** Address of the epoch stakes program. */
export const PROGRAM_ADDRESS = EPOCH_STAKES_PROGRAM_PROGRAM_ADDRESS;

/** Fixed header length of the `current` / `previous` accounts (no discriminator). */
export const HEADER_LEN = 24;
/** Bytes per entry: one u64 stake + one 32-byte address. */
export const ENTRY_LEN = 40;
/** `count` and the threshold indices are u16. */
export const MAX_ENTRIES = 0xffff;
/** Max data growth of one account within one instruction. */
export const MAX_GROWTH = 10_240;
/** Return data is capped at 1024 bytes: one u64 per address. */
export const MAX_QUOTE_ADDRESSES = 128;

/** Addresses per `quote` simulation in a 4 KiB transaction (the default). */
export const QUOTE_BATCH = 120;
/** Addresses per `quote` simulation on clusters limited to 1232-byte transactions. */
export const QUOTE_BATCH_LEGACY = 32;
/** Addresses per buffer `write` transaction (bounded by the tx size). */
export const WRITE_BATCH = 30;
/** Extra entries of capacity to grow by. */
export const CAPACITY_SLACK = 64;
/** `grow` instructions per transaction (each grows both accounts by 10 KiB). */
export const GROWS_PER_TX = 4;
/** Bytes before the writable region of a loader-v3 buffer. */
export const BUFFER_METADATA_LEN = 37;

/** A safe compute limit for `update` with `n` entries. */
export function updateComputeUnits(n: number): number {
  return Math.min(40_000 + 250 * n, 1_400_000);
}
