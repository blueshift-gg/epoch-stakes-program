//! Async RPC client: quote exact epoch stakes, build the canonical list,
//! publish it through a buffer, and crank once per epoch.
//!
//! The list goes into your own sigmabuffer deployment if
//! [`EpochStakesClient::sigmabuffer`] is set (no header, cheapest writes), or
//! else into a loader-v3 buffer, which works for anyone with nothing to deploy.
//!
//! Quotes go in 4 KiB v1 transactions by default ([`QUOTE_BATCH`] addresses
//! each), falling back to 1232-byte v0 transactions ([`QUOTE_BATCH_LEGACY`])
//! on clusters that don't accept v1 yet.
//!
//! ## Why `quote`
//!
//! The program checks against the runtime's epoch stakes, which RPC does not
//! expose: they are snapshotted one epoch ahead and filtered (e.g. to the top
//! vote accounts that can pay for admission). `getVoteAccounts` reports the
//! live, unfiltered stakes, so it is only used for *candidate addresses*; the
//! exact stakes come from simulating the program's `quote` instruction.

use {
    crate::{
        CURRENT, ENTRY_LEN, HEADER_LEN, MAX_GROWTH, PREVIOUS,
        instructions::{self, compute_budget, loader_v3, sigmabuffer},
        list::{self, Entry},
        state::EpochStakes,
    },
    base64::{Engine, engine::general_purpose::STANDARD as BASE64},
    futures::{StreamExt, TryStreamExt, stream},
    solana_commitment_config::CommitmentConfig,
    solana_instruction::Instruction,
    solana_keypair::Keypair,
    solana_message::{Message, VersionedMessage, v1 as message_v1},
    solana_pubkey::{PUBKEY_BYTES, Pubkey},
    solana_rpc_client::nonblocking::rpc_client::RpcClient,
    solana_rpc_client_api::{
        client_error::Error as ClientError,
        config::{RpcGetVoteAccountsConfig, RpcSimulateTransactionConfig},
    },
    solana_signature::Signature,
    solana_signer::Signer,
    solana_system_interface::instruction as system,
    solana_transaction::{Transaction, versioned::VersionedTransaction},
    std::{collections::BTreeSet, sync::Arc},
};

/// Addresses per `quote` simulation in a 4 KiB transaction (the default).
pub const QUOTE_BATCH: usize = 120;
/// Addresses per `quote` simulation for clusters limited to 1232-byte
/// transactions.
pub const QUOTE_BATCH_LEGACY: usize = 32;
/// Addresses per buffer `write` transaction (bounded by the tx size).
pub const WRITE_BATCH: usize = 30;
/// Fixed, so whatever an interrupted publish left behind is always found.
const BUFFER_SEED: &str = "epoch-stakes";
/// v1 transactions carry compute limits in the message, and the defaults are
/// too small to load the program. A full 128-address quote uses ~15k CU.
const QUOTE_COMPUTE_UNITS: u32 = 50_000;
/// Program + program data (~21 KB today), with room to grow.
const QUOTE_LOADED_ACCOUNTS_DATA: u32 = 128 * 1024;
/// Extra entries of capacity to grow by, so small set growth doesn't need a
/// `grow` every epoch.
pub const CAPACITY_SLACK: usize = 64;
/// `grow` instructions per transaction (each grows both accounts by 10 KiB).
pub const GROWS_PER_TX: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Rpc(#[from] Box<ClientError>),
    #[error("quote simulation failed: {0}")]
    Quote(String),
    #[error("epoch changed from {0} to {1} while building the list; retry")]
    EpochChanged(u64, u64),
    #[error(
        "candidate set is incomplete: quoted stakes sum to {found} but the cluster total is {total} \
         (a staked vote account is missing from getVoteAccounts and the stored sets)"
    )]
    IncompleteCandidates { found: u64, total: u64 },
    #[error("no staked vote accounts found")]
    Empty,
}

impl From<ClientError> for Error {
    fn from(e: ClientError) -> Self {
        Error::Rpc(Box::new(e))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The canonical, verified-by-quote stake list for `epoch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StakeList {
    pub epoch: u64,
    pub total_stake: u64,
    pub entries: Vec<Entry>,
}

/// Outcome of [`EpochStakesClient::crank`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrankOutcome {
    /// `current` already holds this epoch's set; nothing to do.
    UpToDate { epoch: u64 },
    /// Published this epoch's set.
    Updated { epoch: u64, entries: usize, signature: Signature },
}

pub struct EpochStakesClient {
    rpc: RpcClient,
    payer: Arc<Keypair>,
    /// Optional priority fee in micro-lamports per CU, applied to every
    /// transaction.
    pub priority_fee: Option<u64>,
    /// Max transactions in flight when quoting or writing the buffer.
    pub concurrency: usize,
    /// Addresses per `quote` simulation: [`QUOTE_BATCH`] for 4 KiB
    /// transactions, [`QUOTE_BATCH_LEGACY`] for 1232-byte ones. At most
    /// [`crate::MAX_QUOTE_ADDRESSES`].
    pub quote_batch: usize,
    /// Your sigmabuffer deployment, with the payer as its compiled-in
    /// authority. If set, `publish` uses it instead of a loader-v3 buffer.
    pub sigmabuffer: Option<Pubkey>,
}

impl EpochStakesClient {
    pub fn new(url: impl Into<String>, payer: Arc<Keypair>) -> Self {
        Self::with_rpc(RpcClient::new_with_commitment(url.into(), CommitmentConfig::confirmed()), payer)
    }

    pub fn with_rpc(rpc: RpcClient, payer: Arc<Keypair>) -> Self {
        Self { rpc, payer, priority_fee: None, concurrency: 16, quote_batch: QUOTE_BATCH, sigmabuffer: None }
    }

    pub fn rpc(&self) -> &RpcClient {
        &self.rpc
    }

    pub fn payer(&self) -> Pubkey {
        self.payer.pubkey()
    }

    /// Fetch and decode `current` and `previous` (`None` if missing/empty).
    pub async fn fetch(&self) -> Result<(Option<EpochStakes>, Option<EpochStakes>)> {
        let accounts = self.rpc.get_multiple_accounts(&[CURRENT, PREVIOUS]).await?;
        let mut decoded = accounts.iter().map(|a| a.as_ref().and_then(|a| EpochStakes::decode(&a.data)));
        Ok((decoded.next().flatten(), decoded.next().flatten()))
    }

    /// The cluster's total epoch stake, by simulating `quote` with no addresses.
    pub async fn total_stake(&self) -> Result<u64> {
        Ok(self.simulate_quote(&[], false).await?[0])
    }

    /// Exact epoch stakes of `addresses` (any length), by simulating `quote`.
    ///
    /// Batches of [`Self::quote_batch`] go in v1 transactions, the only
    /// format allowed past 1232 bytes (up to 4 KiB). If the cluster rejects
    /// them (no v1 support yet), retries with v0 transactions in
    /// [`QUOTE_BATCH_LEGACY`] batches.
    pub async fn quote(&self, addresses: &[Pubkey]) -> Result<Vec<u64>> {
        let batch = self.quote_batch.clamp(1, crate::MAX_QUOTE_ADDRESSES);
        if batch <= QUOTE_BATCH_LEGACY {
            return self.quote_batched(addresses, batch, false).await;
        }
        match self.quote_batched(addresses, batch, true).await {
            Err(Error::Rpc(_) | Error::Quote(_)) => {
                self.quote_batched(addresses, QUOTE_BATCH_LEGACY, false).await
            }
            result => result,
        }
    }

    /// [`Self::quote`] with an explicit batch size and transaction format
    /// (`v1 = false` for v0), and no fallback.
    pub async fn quote_batched(&self, addresses: &[Pubkey], batch: usize, v1: bool) -> Result<Vec<u64>> {
        // Collected first: a borrowing closure inside the stream makes the future !Send.
        let quotes: Vec<_> = addresses.chunks(batch).map(|batch| self.simulate_quote(batch, v1)).collect();
        let batches: Vec<Vec<u64>> = stream::iter(quotes).buffered(self.concurrency).try_collect().await?;
        Ok(batches.concat())
    }

    async fn simulate_quote(&self, addresses: &[Pubkey], v1: bool) -> Result<Vec<u64>> {
        let ixs = [instructions::quote(addresses)];
        let payer = self.payer();
        // Unsigned: simulation skips signature checks and fills in a blockhash.
        let message = if v1 {
            let config = message_v1::TransactionConfig::empty()
                .with_compute_unit_limit(QUOTE_COMPUTE_UNITS)
                .with_loaded_accounts_data_size_limit(QUOTE_LOADED_ACCOUNTS_DATA);
            let message = message_v1::Message::try_compile_with_config(&payer, &ixs, Default::default(), config)
                .map_err(|e| Error::Quote(e.to_string()))?;
            VersionedMessage::V1(message)
        } else {
            VersionedMessage::Legacy(Message::new(&ixs, Some(&payer)))
        };
        let tx = VersionedTransaction { signatures: vec![Signature::default()], message };
        let config = RpcSimulateTransactionConfig {
            sig_verify: false,
            replace_recent_blockhash: true,
            commitment: Some(CommitmentConfig::confirmed()),
            ..Default::default()
        };
        let result = self.rpc.simulate_transaction_with_config(&tx, config).await?.value;
        if let Some(err) = result.err {
            return Err(Error::Quote(format!("{err:?}; logs: {:?}", result.logs)));
        }
        let data = result
            .return_data
            .ok_or_else(|| Error::Quote("no return data".into()))?
            .data
            .0;
        let bytes = BASE64.decode(data).map_err(|e| Error::Quote(e.to_string()))?;
        instructions::decode_quote(&bytes, addresses.len())
            .ok_or_else(|| Error::Quote("malformed return data".into()))
    }

    /// Candidate vote accounts from `getVoteAccounts` plus the stored sets.
    ///
    /// With `full = false`, only vote accounts with nonzero live stake (plus
    /// the stored sets): ~700 on mainnet instead of ~6,700. That can miss an
    /// account whose live stake just reached zero while its epoch stake (an
    /// epoch older) has not; [`Self::build_list`] then retries with
    /// `full = true`, which includes every vote account RPC knows about.
    pub async fn candidates(&self, full: bool) -> Result<Vec<Pubkey>> {
        let config = RpcGetVoteAccountsConfig {
            keep_unstaked_delinquents: Some(full),
            commitment: Some(CommitmentConfig::confirmed()),
            ..Default::default()
        };
        let status = self.rpc.get_vote_accounts_with_config(config).await?;
        let mut set: BTreeSet<Pubkey> = status
            .current
            .iter()
            .chain(&status.delinquent)
            .filter(|v| full || v.activated_stake > 0)
            .filter_map(|v| v.vote_pubkey.parse().ok())
            .collect();
        let (current, previous) = self.fetch().await?;
        for stored in current.iter().chain(&previous) {
            set.extend(stored.addresses.iter().copied());
        }
        Ok(set.into_iter().collect())
    }

    /// Build this epoch's canonical list: candidates, quoted, zero stakes
    /// dropped, sorted, and checked to sum to the cluster total. Tries the
    /// pruned candidate set first and falls back to the full one.
    pub async fn build_list(&self) -> Result<StakeList> {
        match self.build_list_from(false).await {
            Err(Error::IncompleteCandidates { .. }) => self.build_list_from(true).await,
            other => other,
        }
    }

    async fn build_list_from(&self, full: bool) -> Result<StakeList> {
        let epoch = self.rpc.get_epoch_info().await?.epoch;
        let candidates = self.candidates(full).await?;
        let total_stake = self.total_stake().await?;
        let stakes = self.quote(&candidates).await?;
        let after = self.rpc.get_epoch_info().await?.epoch;
        if after != epoch {
            return Err(Error::EpochChanged(epoch, after));
        }
        let mut entries: Vec<Entry> = candidates
            .into_iter()
            .zip(stakes)
            .filter(|(_, stake)| *stake > 0)
            .map(|(address, stake)| Entry { address, stake })
            .collect();
        if entries.is_empty() {
            return Err(Error::Empty);
        }
        list::sort_canonical(&mut entries);
        let found: u64 = entries.iter().map(|e| e.stake).sum();
        if found != total_stake {
            return Err(Error::IncompleteCandidates { found, total: total_stake });
        }
        Ok(StakeList { epoch, total_stake, entries })
    }

    /// Create / grow both state accounts so they fit `entries` (plus slack).
    /// Returns the signatures of any `grow` transactions sent.
    pub async fn ensure_capacity(&self, entries: usize) -> Result<Vec<Signature>> {
        let needed = HEADER_LEN + ENTRY_LEN * entries;
        let target = (HEADER_LEN + ENTRY_LEN * (entries + CAPACITY_SLACK)) as u32;
        let mut signatures = Vec::new();
        loop {
            let accounts = self.rpc.get_multiple_accounts(&[CURRENT, PREVIOUS]).await?;
            let smallest = accounts
                .iter()
                .map(|a| a.as_ref().map_or(0, |a| a.data.len()))
                .min()
                .unwrap_or(0);
            if smallest >= needed {
                return Ok(signatures);
            }
            let steps = (target as usize - smallest).div_ceil(MAX_GROWTH).clamp(1, GROWS_PER_TX);
            let ixs = vec![instructions::grow(self.payer(), target); steps];
            signatures.push(self.send(ixs).await?);
        }
    }

    /// The payer's one scratch buffer: its address, owner and `close`.
    fn buffer(&self) -> (Pubkey, Pubkey, Instruction) {
        let payer = self.payer();
        let owner = self.sigmabuffer.unwrap_or(instructions::LOADER_V3_ID);
        let buffer = Pubkey::create_with_seed(&payer, BUFFER_SEED, &owner).expect("seed of at most 32 bytes");
        let close = match self.sigmabuffer {
            Some(program) => sigmabuffer::close(program, buffer, payer),
            None => loader_v3::close(buffer, payer, payer),
        };
        (buffer, owner, close)
    }

    /// Reclaim the buffer an interrupted publish left behind, if any.
    async fn recover_buffer(&self) -> Result<()> {
        let (buffer, owner, close) = self.buffer();
        let account = self.rpc.get_account_with_commitment(&buffer, self.rpc.commitment()).await?.value;
        // Any other owner means stray lamports, which don't block a publish.
        if account.is_some_and(|account| account.owner == owner) {
            self.send(vec![close]).await?;
        }
        Ok(())
    }

    /// Publish `list`: write it to the payer's buffer, then `update` from it
    /// and close it in one transaction. One publish at a time per payer.
    pub async fn publish(&self, list: &StakeList) -> Result<Signature> {
        self.recover_buffer().await?;
        let result = self.upload_and_update(list).await;
        if result.is_err() {
            // Return the rent now, not at the next crank. The publish error
            // matters more than this one.
            let _ = self.recover_buffer().await;
        }
        result
    }

    async fn upload_and_update(&self, list: &StakeList) -> Result<Signature> {
        let payer = self.payer();
        let (buffer, owner, close) = self.buffer();
        let bytes = list::encode_addresses(&list.entries);
        let offset = if self.sigmabuffer.is_some() { 0 } else { loader_v3::BUFFER_METADATA_LEN };
        let space = offset + bytes.len();
        let rent = self.rpc.get_minimum_balance_for_rent_exemption(space).await?;
        let write = |at: usize, chunk: &[u8]| match self.sigmabuffer {
            Some(program) => sigmabuffer::write(program, buffer, payer, at as u32, chunk),
            None => loader_v3::write(buffer, payer, at as u32, chunk),
        };
        // The first address goes in the creating transaction: a payer that
        // can't write to the buffer couldn't close it either, so its rent must
        // not be committed.
        let (first, rest) = bytes.split_at(bytes.len().min(PUBKEY_BYTES));
        // Not `create_account_with_seed`: it fails if anyone has sent lamports
        // to the address. `close` refunds any surplus.
        let mut create = vec![
            system::transfer(&payer, &buffer, rent),
            system::allocate_with_seed(&buffer, &payer, BUFFER_SEED, space as u64, &owner),
        ];
        if self.sigmabuffer.is_none() {
            create.push(loader_v3::initialize_buffer(buffer, payer));
        }
        create.push(write(0, first));
        self.send(create).await?;

        let writes: Vec<_> = rest
            .chunks(PUBKEY_BYTES * WRITE_BATCH)
            .enumerate()
            .map(|(i, chunk)| self.send(vec![write(first.len() + i * PUBKEY_BYTES * WRITE_BATCH, chunk)]))
            .collect();
        stream::iter(writes).buffer_unordered(self.concurrency).try_collect::<Vec<_>>().await?;

        self.send(vec![
            compute_budget::set_compute_unit_limit(compute_budget::update_compute_units(list.entries.len())),
            instructions::update(buffer, offset as u32),
            close,
        ])
        .await
    }

    /// Bring `current` up to date with the clock epoch, if it isn't already.
    /// Either way, reclaims the buffer an interrupted run left behind. Safe to
    /// run repeatedly and concurrently with crankers on other payers: if
    /// someone else lands the update first, this reports `UpToDate`.
    pub async fn crank(&self) -> Result<CrankOutcome> {
        let epoch = self.rpc.get_epoch_info().await?.epoch;
        if let (Some(current), _) = self.fetch().await? {
            if current.epoch >= epoch {
                self.recover_buffer().await?;
                return Ok(CrankOutcome::UpToDate { epoch: current.epoch });
            }
        }
        let list = self.build_list().await?;
        self.ensure_capacity(list.entries.len()).await?;
        match self.publish(&list).await {
            Ok(signature) => Ok(CrankOutcome::Updated { epoch: list.epoch, entries: list.entries.len(), signature }),
            // Someone else landed it first, or ours landed unconfirmed.
            Err(e) => match self.fetch().await {
                Ok((Some(current), _)) if current.epoch >= list.epoch => {
                    Ok(CrankOutcome::UpToDate { epoch: current.epoch })
                }
                _ => Err(e),
            },
        }
    }

    async fn send(&self, mut ixs: Vec<Instruction>) -> Result<Signature> {
        if let Some(price) = self.priority_fee {
            ixs.insert(0, compute_budget::set_compute_unit_price(price));
        }
        let mut attempt = 0;
        loop {
            let blockhash = self.rpc.get_latest_blockhash().await?;
            let tx = Transaction::new_signed_with_payer(&ixs, Some(&self.payer()), &[&*self.payer], blockhash);
            match self.rpc.send_and_confirm_transaction(&tx).await {
                Ok(signature) => return Ok(signature),
                // Program errors are deterministic; only retry transport /
                // expiry failures.
                Err(e) if e.get_transaction_error().is_none() && attempt < 3 => attempt += 1,
                Err(e) => return Err(e.into()),
            }
        }
    }
}

/// `crank` must stay spawnable on a multi-threaded runtime.
const _: fn(&EpochStakesClient) = |client| {
    fn assert_send(_: impl Send) {}
    assert_send(client.crank());
};
