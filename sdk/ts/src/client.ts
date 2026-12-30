/**
 * RPC client: quote exact epoch stakes, build the canonical list, publish it
 * through a buffer, and crank once per epoch.
 *
 * The list goes into your own sigmabuffer deployment if `sigmabuffer` is set
 * (no buffer keypair, no header, cheapest writes), or else into a loader-v3
 * buffer, which works for anyone with nothing to deploy.
 *
 * Every transaction it sends is v1: simulated first with the maximum budget,
 * then sent with a compute unit limit and loaded-accounts data limit sized
 * from the simulation (v1 messages carry their limits, with no defaults to
 * fall back on).
 *
 * Quotes go in 4 KiB v1 transactions by default (`QUOTE_BATCH` addresses
 * each), falling back to 1232-byte v0 transactions on clusters without v1.
 *
 * Why `quote`: the program checks against the runtime's epoch stakes, which
 * RPC does not expose (they are snapshotted one epoch ahead and filtered).
 * `getVoteAccounts` is only used for candidate addresses; exact stakes come
 * from simulating the program's `quote` instruction.
 */
import {
  AccountRole,
  type Address,
  type Instruction,
  type KeyPairSigner,
  type Rpc,
  type RpcSubscriptions,
  type Signature,
  type SolanaRpcApi,
  type SolanaRpcSubscriptionsApi,
  type TransactionSigner,
  appendTransactionMessageInstructions,
  compileTransaction,
  createAddressWithSeed,
  createKeyPairSignerFromBytes,
  createTransactionMessage,
  generateKeyPairSigner,
  getBase64EncodedWireTransaction,
  getBase64Encoder,
  getSignatureFromTransaction,
  getSolanaErrorFromTransactionError,
  isSolanaError,
  pipe,
  sendAndConfirmTransactionFactory,
  setTransactionMessageFeePayer,
  setTransactionMessageFeePayerSigner,
  setTransactionMessageComputeUnitLimit,
  setTransactionMessageLifetimeUsingBlockhash,
  setTransactionMessageLoadedAccountsDataSizeLimit,
  setTransactionMessagePriorityFeeLamports,
  signTransactionMessageWithSigners,
  SOLANA_ERROR__INSTRUCTION_ERROR__CUSTOM,
} from '@solana/kit';
import {
  LOADER_V3_PROGRAM_ADDRESS,
  getCloseInstruction,
  getInitializeBufferInstruction,
  getWriteInstruction,
} from '@solana-program/loader-v3';
import { getCreateAccountInstruction, getCreateAccountWithSeedInstruction } from '@solana-program/system';
import {
  BUFFER_METADATA_LEN,
  CAPACITY_SLACK,
  ENTRY_LEN,
  GROWS_PER_TX,
  HEADER_LEN,
  MAX_GROWTH,
  MAX_QUOTE_ADDRESSES,
  QUOTE_BATCH,
  QUOTE_BATCH_LEGACY,
  WRITE_BATCH,
} from './constants.js';
import {
  EPOCH_STAKES_PROGRAM_ERROR__ALREADY_UPDATED,
  findCurrentPda,
  findPreviousPda,
  getGrowInstruction,
  getQuoteInstruction,
  getUpdateInstruction,
} from './generated/index.js';
import { type Entry, encodeAddresses, sortCanonical } from './list.js';
import { type StakeSet, decodeStakeSet } from './state.js';

/** Compute unit limit for v1 quote transactions. */
const QUOTE_COMPUTE_UNITS = 50_000;
/** Loaded account data limit for v1 quote transactions: program + program data (~21 KB), with room to grow. */
const QUOTE_LOADED_ACCOUNTS_DATA = 128 * 1024;
/** The most compute units a transaction may request. */
export const MAX_COMPUTE_UNITS = 1_400_000;
/** The most account data a transaction may load. */
export const MAX_LOADED_ACCOUNTS_DATA = 64 * 1024 * 1024;

type BlockhashLifetime = Parameters<typeof setTransactionMessageLifetimeUsingBlockhash>[0];

/** A v1 transaction's compute unit and loaded-accounts data limits. */
export type TransactionLimits = { computeUnits: number; loadedAccountsData: number };

/**
 * Limits for a transaction that used `unitsConsumed` compute units and loaded
 * `loadedAccountsData` bytes of account data in simulation: a fifth more plus
 * a fixed margin, capped at the maximums.
 */
export function transactionLimits(unitsConsumed: bigint | number, loadedAccountsData: number): TransactionLimits {
  const units = Number(unitsConsumed);
  return {
    computeUnits: Math.min(units + Math.floor(units / 5) + 1_000, MAX_COMPUTE_UNITS),
    loadedAccountsData: Math.min(loadedAccountsData + Math.floor(loadedAccountsData / 5) + 32 * 1024, MAX_LOADED_ACCOUNTS_DATA),
  };
}

/** The v1 priority fee, a total in lamports, for `microLamportsPerCu` at a limit of `computeUnits`, rounded up. */
export function priorityFeeLamports(microLamportsPerCu: bigint, computeUnits: number): bigint {
  return (microLamportsPerCu * BigInt(computeUnits) + 999_999n) / 1_000_000n;
}

/** A transaction failed the simulation that sizes it, so it was not sent. `cause` is kit's error for it. */
export class TransactionSimulationError extends Error {
  constructor(
    readonly transactionError: unknown,
    readonly logs: readonly string[],
  ) {
    const cause = getSolanaErrorFromTransactionError(transactionError as Parameters<typeof getSolanaErrorFromTransactionError>[0]);
    super(`transaction simulation failed: ${cause.message}; logs: ${logs.join('\n')}`, { cause });
  }
}

export type StakeList = { epoch: bigint; totalStake: bigint; entries: Entry[] };

export type CrankOutcome =
  | { kind: 'upToDate'; epoch: bigint }
  | { kind: 'updated'; epoch: bigint; entries: number; signature: Signature };

export class IncompleteCandidatesError extends Error {
  constructor(
    readonly found: bigint,
    readonly total: bigint,
  ) {
    super(
      `candidate set is incomplete: quoted stakes sum to ${found} but the cluster total is ${total} ` +
        `(a staked vote account is missing from getVoteAccounts and the stored sets)`,
    );
  }
}

export type EpochStakesClientConfig = {
  rpc: Rpc<SolanaRpcApi>;
  rpcSubscriptions: RpcSubscriptions<SolanaRpcSubscriptionsApi>;
  /** Fee payer and buffer authority. */
  payer: TransactionSigner;
  /**
   * Optional priority fee in micro-lamports per CU, applied to every
   * transaction. v1 transactions pay a total in lamports instead: this times
   * each transaction's compute unit limit.
   */
  priorityFee?: bigint;
  /** Max transactions in flight when quoting or writing the buffer. Default 16. */
  concurrency?: number;
  /**
   * Addresses per `quote` simulation: `QUOTE_BATCH` (120, default) for 4 KiB
   * transactions, `QUOTE_BATCH_LEGACY` (32) for 1232-byte ones.
   */
  quoteBatch?: number;
  /**
   * Your sigmabuffer deployment, with `payer` as its compiled-in authority.
   * If set, `publish` uses it instead of a loader-v3 buffer.
   */
  sigmabuffer?: Address;
};

export class EpochStakesClient {
  readonly rpc: Rpc<SolanaRpcApi>;
  readonly rpcSubscriptions: RpcSubscriptions<SolanaRpcSubscriptionsApi>;
  readonly payer: TransactionSigner;
  priorityFee?: bigint;
  concurrency: number;
  quoteBatch: number;
  sigmabuffer?: Address;
  private readonly sendAndConfirm: ReturnType<typeof sendAndConfirmTransactionFactory>;

  constructor(config: EpochStakesClientConfig) {
    this.rpc = config.rpc;
    this.rpcSubscriptions = config.rpcSubscriptions;
    this.payer = config.payer;
    this.priorityFee = config.priorityFee;
    this.concurrency = config.concurrency ?? 16;
    this.quoteBatch = config.quoteBatch ?? QUOTE_BATCH;
    this.sigmabuffer = config.sigmabuffer;
    this.sendAndConfirm = sendAndConfirmTransactionFactory({ rpc: this.rpc, rpcSubscriptions: this.rpcSubscriptions });
  }

  async addresses(): Promise<{ current: Address; previous: Address }> {
    const [[current], [previous]] = await Promise.all([findCurrentPda(), findPreviousPda()]);
    return { current, previous };
  }

  /** Fetch and decode `current` and `previous` (`null` if missing/empty). */
  async fetch(): Promise<{ current: StakeSet | null; previous: StakeSet | null }> {
    const { current, previous } = await this.addresses();
    const [c, p] = await this.fetchRaw([current, previous]);
    return { current: c && decodeStakeSet(c), previous: p && decodeStakeSet(p) };
  }

  private async fetchRaw(addresses: Address[]): Promise<(Uint8Array | null)[]> {
    const { value } = await this.rpc
      .getMultipleAccounts(addresses, { encoding: 'base64', commitment: 'confirmed' })
      .send();
    const encoder = getBase64Encoder();
    return value.map((a) => (a ? new Uint8Array(encoder.encode(a.data[0])) : null));
  }

  /** The cluster's total epoch stake, by simulating `quote` with no addresses. */
  async totalStake(): Promise<bigint> {
    const { value: blockhash } = await this.rpc.getLatestBlockhash().send();
    return (await this.simulateQuote([], blockhash))[0];
  }

  /**
   * Exact epoch stakes of `addresses` (any length), by simulating `quote`.
   *
   * Batches of `quoteBatch` go in v1 transactions, the only format allowed
   * past 1232 bytes (up to 4 KiB). If the cluster rejects them (no v1 support
   * yet), retries with v0 transactions in `QUOTE_BATCH_LEGACY` batches.
   */
  async quote(addresses: readonly Address[]): Promise<bigint[]> {
    const size = Math.min(Math.max(this.quoteBatch, 1), MAX_QUOTE_ADDRESSES);
    if (size <= QUOTE_BATCH_LEGACY) return this.quoteInBatches(addresses, size, 0);
    try {
      return await this.quoteInBatches(addresses, size, 1);
    } catch {
      return this.quoteInBatches(addresses, QUOTE_BATCH_LEGACY, 0);
    }
  }

  private async quoteInBatches(addresses: readonly Address[], size: number, version: 0 | 1): Promise<bigint[]> {
    const batches: Address[][] = [];
    for (let i = 0; i < addresses.length; i += size) batches.push(addresses.slice(i, i + size));
    const { value: blockhash } = await this.rpc.getLatestBlockhash().send();
    const results = await mapPool(batches, this.concurrency, (batch) => this.simulateQuote(batch, blockhash, version));
    return results.flat();
  }

  private async simulateQuote(
    addresses: Address[],
    blockhash: BlockhashLifetime,
    version: 0 | 1 = 0,
  ): Promise<bigint[]> {
    // Unsigned: simulation skips signature checks and replaces the blockhash.
    const message = pipe(
      createTransactionMessage({ version }),
      (m) => setTransactionMessageFeePayer(this.payer.address, m),
      (m) => setTransactionMessageLifetimeUsingBlockhash(blockhash, m),
      (m) => appendTransactionMessageInstructions([getQuoteInstruction({ addresses })], m),
      // v1 messages carry their compute limits, and the defaults are too small
      // to load the program. A full 128-address quote uses ~15k CU.
      (m) => (version === 1 ? setTransactionMessageComputeUnitLimit(QUOTE_COMPUTE_UNITS, m) : m),
      (m) => (version === 1 ? setTransactionMessageLoadedAccountsDataSizeLimit(QUOTE_LOADED_ACCOUNTS_DATA, m) : m),
    );
    const wire = getBase64EncodedWireTransaction(compileTransaction(message));
    const { value } = await this.rpc
      .simulateTransaction(wire, { encoding: 'base64', sigVerify: false, replaceRecentBlockhash: true, commitment: 'confirmed' })
      .send();
    if (value.err) throw new Error(`quote simulation failed: ${JSON.stringify(value.err)}; logs: ${value.logs?.join('\n')}`);
    if (!value.returnData) throw new Error('quote simulation returned no data');
    const bytes = new Uint8Array(getBase64Encoder().encode(value.returnData.data[0]));
    if (bytes.length !== 8 * Math.max(addresses.length, 1)) throw new Error('malformed quote return data');
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    return Array.from({ length: bytes.length / 8 }, (_, i) => view.getBigUint64(8 * i, true));
  }

  /**
   * Candidate vote accounts from `getVoteAccounts` plus the stored sets.
   *
   * With `full = false`, only vote accounts with nonzero live stake (plus the
   * stored sets): ~700 on mainnet instead of ~6,700. That can miss an account
   * whose live stake just reached zero while its epoch stake (an epoch older)
   * has not; `buildList` then retries with `full = true`.
   */
  async candidates(full: boolean): Promise<Address[]> {
    const status = await this.rpc.getVoteAccounts({ keepUnstakedDelinquents: full, commitment: 'confirmed' }).send();
    const set = new Set<Address>(
      [...status.current, ...status.delinquent].filter((v) => full || v.activatedStake > 0n).map((v) => v.votePubkey),
    );
    const { current, previous } = await this.fetch();
    for (const stored of [current, previous]) stored?.addresses.forEach((a) => set.add(a));
    return [...set];
  }

  /**
   * Build this epoch's canonical list: candidates, quoted, zero stakes dropped,
   * sorted, checked against the total. Tries the pruned candidate set first
   * and falls back to the full one.
   */
  async buildList(): Promise<StakeList> {
    try {
      return await this.buildListFrom(false);
    } catch (e) {
      if (e instanceof IncompleteCandidatesError) return this.buildListFrom(true);
      throw e;
    }
  }

  private async buildListFrom(full: boolean): Promise<StakeList> {
    const { epoch } = await this.rpc.getEpochInfo({ commitment: 'confirmed' }).send();
    const candidates = await this.candidates(full);
    const totalStake = await this.totalStake();
    const stakes = await this.quote(candidates);
    const { epoch: after } = await this.rpc.getEpochInfo({ commitment: 'confirmed' }).send();
    if (after !== epoch) throw new Error(`epoch changed from ${epoch} to ${after} while building the list; retry`);
    const entries = sortCanonical(
      candidates.map((address, i) => ({ address, stake: stakes[i] })).filter((e) => e.stake > 0n),
    );
    if (entries.length === 0) throw new Error('no staked vote accounts found');
    const found = entries.reduce((s, e) => s + e.stake, 0n);
    if (found !== totalStake) throw new IncompleteCandidatesError(found, totalStake);
    return { epoch, totalStake, entries };
  }

  /** Create / grow both state accounts so they fit `entries` (plus slack). */
  async ensureCapacity(entries: number): Promise<Signature[]> {
    const needed = HEADER_LEN + ENTRY_LEN * entries;
    const target = HEADER_LEN + ENTRY_LEN * (entries + CAPACITY_SLACK);
    const { current, previous } = await this.addresses();
    const signatures: Signature[] = [];
    for (;;) {
      const smallest = Math.min(...(await this.fetchRaw([current, previous])).map((d) => d?.length ?? 0));
      if (smallest >= needed) return signatures;
      const steps = Math.min(Math.max(Math.ceil((target - smallest) / MAX_GROWTH), 1), GROWS_PER_TX);
      const ix = getGrowInstruction({ payer: this.payer, targetLen: target });
      signatures.push(await this.send(Array(steps).fill(ix)));
    }
  }

  /** Publish `list`: write it to a buffer, `update` from it, then close the buffer (also on failure) to reclaim rent. */
  async publish(list: StakeList): Promise<Signature> {
    return this.sigmabuffer ? this.publishViaSigmabuffer(list, this.sigmabuffer) : this.publishViaLoaderBuffer(list);
  }

  /** The sigmabuffer buffer's seed for `epoch`: a run that died midway leaves it where the next run finds it. */
  static sigmabufferSeed(epoch: bigint): string {
    return `epoch-stakes-${epoch}`;
  }

  private async publishViaSigmabuffer(list: StakeList, program: Address): Promise<Signature> {
    const bytes = encodeAddresses(list.entries);
    const seed = EpochStakesClient.sigmabufferSeed(list.epoch);
    const buffer = await createAddressWithSeed({ baseAddress: this.payer.address, programAddress: program, seed });
    const accounts = [
      { address: buffer, role: AccountRole.WRITABLE },
      { address: this.payer.address, role: AccountRole.WRITABLE_SIGNER, signer: this.payer },
    ];
    // Close is empty data; every lamport goes to the authority.
    const close = () => this.send([{ programAddress: program, accounts, data: new Uint8Array() }]);

    // Left over from an earlier run that died midway: start over.
    const [existing] = await this.fetchRaw([buffer]);
    if (existing) await close();
    const lamports = await this.rpc.getMinimumBalanceForRentExemption(BigInt(bytes.length)).send();
    await this.send([
      getCreateAccountWithSeedInstruction({
        payer: this.payer,
        newAccount: buffer,
        base: this.payer.address,
        seed,
        amount: lamports,
        space: BigInt(bytes.length),
        programAddress: program,
      }),
    ]);

    // Write is `[bytes][offset: u32 LE]`; the list starts at byte 0.
    const write = (offset: number, chunk: Uint8Array): Instruction => {
      const data = new Uint8Array(chunk.length + 4);
      data.set(chunk);
      new DataView(data.buffer).setUint32(chunk.length, offset, true);
      return { programAddress: program, accounts, data };
    };
    return this.withBuffer(
      async () => {
        await this.writeChunks(bytes, write);
        return this.sendUpdate(buffer, 0);
      },
      close,
    );
  }

  private async publishViaLoaderBuffer(list: StakeList): Promise<Signature> {
    const bytes = encodeAddresses(list.entries);
    const buffer = await generateKeyPairSigner();
    const lamports = await this.rpc.getMinimumBalanceForRentExemption(BigInt(BUFFER_METADATA_LEN + bytes.length)).send();
    await this.send([
      getCreateAccountInstruction({
        payer: this.payer,
        newAccount: buffer,
        lamports,
        space: BUFFER_METADATA_LEN + bytes.length,
        programAddress: LOADER_V3_PROGRAM_ADDRESS,
      }),
      getInitializeBufferInstruction({ sourceAccount: buffer.address, bufferAuthority: this.payer.address }),
    ]);
    const write = (offset: number, chunk: Uint8Array) =>
      getWriteInstruction({ bufferAccount: buffer.address, bufferAuthority: this.payer, offset, bytes: chunk });
    return this.withBuffer(
      async () => {
        await this.writeChunks(bytes, write);
        return this.sendUpdate(buffer.address, BUFFER_METADATA_LEN);
      },
      () =>
        this.send([
          getCloseInstruction({ bufferOrProgramDataAccount: buffer.address, destinationAccount: this.payer.address, authority: this.payer }),
        ]),
    );
  }

  /** Run `use`, then `close` whether or not it succeeded; `use`'s error wins. */
  private async withBuffer(use: () => Promise<Signature>, close: () => Promise<Signature>): Promise<Signature> {
    let result: Signature | undefined;
    let failure: unknown;
    try {
      result = await use();
    } catch (e) {
      failure = e;
    }
    await close();
    if (failure !== undefined) throw failure;
    return result!;
  }

  /** One write per `WRITE_BATCH` addresses, in parallel. */
  private async writeChunks(bytes: Uint8Array, write: (offset: number, chunk: Uint8Array) => Instruction): Promise<void> {
    const offsets: number[] = [];
    for (let o = 0; o < bytes.length; o += 32 * WRITE_BATCH) offsets.push(o);
    await mapPool(offsets, this.concurrency, (o) => this.send([write(o, bytes.subarray(o, o + 32 * WRITE_BATCH))]));
  }

  private sendUpdate(buffer: Address, offset: number): Promise<Signature> {
    return this.send([getUpdateInstruction({ addressList: buffer, offset })]);
  }

  /**
   * Bring `current` up to date with the clock epoch, if it isn't already. Safe
   * to run repeatedly and concurrently with other crankers.
   */
  async crank(): Promise<CrankOutcome> {
    const { epoch } = await this.rpc.getEpochInfo({ commitment: 'confirmed' }).send();
    const { current } = await this.fetch();
    if (current && current.epoch >= epoch) return { kind: 'upToDate', epoch: current.epoch };
    const list = await this.buildList();
    await this.ensureCapacity(list.entries.length);
    try {
      const signature = await this.publish(list);
      return { kind: 'updated', epoch: list.epoch, entries: list.entries.length, signature };
    } catch (e) {
      if (isCustomError(e, EPOCH_STAKES_PROGRAM_ERROR__ALREADY_UPDATED)) return { kind: 'upToDate', epoch: list.epoch };
      throw e;
    }
  }

  /**
   * Send `instructions` in a v1 transaction signed by the payer (and any
   * signers in their accounts), and confirm it. Transport and expiry failures
   * are retried; program errors fail the sizing simulation and throw a
   * `TransactionSimulationError`.
   */
  private async send(instructions: Instruction[]): Promise<Signature> {
    for (let attempt = 0; ; attempt++) {
      try {
        const { value: blockhash } = await this.rpc.getLatestBlockhash({ commitment: 'confirmed' }).send();
        const limits = await this.sizeTransaction(instructions, blockhash);
        const tx = await signTransactionMessageWithSigners(this.message(instructions, blockhash, limits));
        await this.sendAndConfirm(tx as Parameters<typeof this.sendAndConfirm>[0], { commitment: 'confirmed' });
        return getSignatureFromTransaction(tx);
      } catch (e) {
        // Program errors are deterministic; only retry transport / expiry failures.
        if (attempt >= 3 || hasInstructionError(e)) throw e;
      }
    }
  }

  /** Simulate `instructions` with the maximum budget, and size the limits to send them with. */
  private async sizeTransaction(instructions: Instruction[], blockhash: BlockhashLifetime): Promise<TransactionLimits> {
    const max = { computeUnits: MAX_COMPUTE_UNITS, loadedAccountsData: MAX_LOADED_ACCOUNTS_DATA };
    const wire = getBase64EncodedWireTransaction(compileTransaction(this.message(instructions, blockhash, max)));
    const { value } = await this.rpc
      .simulateTransaction(wire, { encoding: 'base64', sigVerify: false, commitment: 'confirmed' })
      .send();
    if (value.err) throw new TransactionSimulationError(value.err, value.logs ?? []);
    if (value.unitsConsumed === undefined || value.loadedAccountsDataSize === undefined) {
      throw new Error('simulation reported no compute units or loaded accounts data size');
    }
    return transactionLimits(value.unitsConsumed, value.loadedAccountsDataSize);
  }

  private message(instructions: Instruction[], blockhash: BlockhashLifetime, limits: TransactionLimits) {
    return pipe(
      createTransactionMessage({ version: 1 }),
      (m) => setTransactionMessageFeePayerSigner(this.payer, m),
      (m) => setTransactionMessageLifetimeUsingBlockhash(blockhash, m),
      (m) => appendTransactionMessageInstructions(instructions, m),
      (m) => setTransactionMessageComputeUnitLimit(limits.computeUnits, m),
      (m) => setTransactionMessageLoadedAccountsDataSizeLimit(limits.loadedAccountsData, m),
      (m) =>
        this.priorityFee ? setTransactionMessagePriorityFeeLamports(priorityFeeLamports(this.priorityFee, limits.computeUnits), m) : m,
    );
  }
}

/** Run `f` over `items` with at most `limit` in flight, preserving order. */
async function mapPool<T, R>(items: readonly T[], limit: number, f: (item: T) => Promise<R>): Promise<R[]> {
  const out = new Array<R>(items.length);
  let next = 0;
  const workers = Array.from({ length: Math.min(limit, items.length) }, async () => {
    while (next < items.length) {
      const i = next++;
      out[i] = await f(items[i]);
    }
  });
  await Promise.all(workers);
  return out;
}

function causes(e: unknown): unknown[] {
  const chain: unknown[] = [];
  for (let c: unknown = e; c && chain.length < 10; c = (c as { cause?: unknown }).cause) chain.push(c);
  return chain;
}

function isCustomError(e: unknown, code: number): boolean {
  return causes(e).some((c) => isSolanaError(c, SOLANA_ERROR__INSTRUCTION_ERROR__CUSTOM) && c.context.code === code);
}

/** Kit's `SOLANA_ERROR__INSTRUCTION_ERROR__*` codes occupy 4615000..4615999. */
function hasInstructionError(e: unknown): boolean {
  return causes(e).some((c) => isSolanaError(c) && c.context.__code >= 4615000 && c.context.__code < 4616000);
}

/** Load a keypair signer from a Solana CLI JSON byte array (string or parsed). */
export async function keypairFromJson(json: string | number[]): Promise<KeyPairSigner> {
  const bytes = typeof json === 'string' ? (JSON.parse(json) as number[]) : json;
  return createKeyPairSignerFromBytes(new Uint8Array(bytes));
}
