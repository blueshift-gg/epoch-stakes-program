//! Async RPC client: quote exact epoch stakes, build the canonical list,
//! publish it through a buffer, and crank once per epoch.
//!
//! The list goes into your own sigmabuffer deployment if
//! [`EpochStakesClient::sigmabuffer`] is set (no buffer keypair, no header,
//! cheapest writes), or else into a loader-v3 buffer, which works for anyone
//! with nothing to deploy.
//!
//! Every transaction it sends is v1: simulated first with the maximum budget,
//! then sent with a compute unit limit and loaded-accounts data limit sized
//! from the simulation (v1 messages carry their limits, with no defaults to
//! fall back on).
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
        instructions::{self, loader_v3, sigmabuffer},
        list::{self, Entry},
        state::EpochStakes,
    },
    base64::{Engine, engine::general_purpose::STANDARD as BASE64},
    futures::{StreamExt, TryStreamExt, stream},
    solana_commitment_config::CommitmentConfig,
    solana_instruction::Instruction,
    solana_keypair::Keypair,
    solana_message::{Hash, Message, VersionedMessage, v1 as message_v1},
    solana_pubkey::Pubkey,
    solana_rpc_client::nonblocking::rpc_client::RpcClient,
    solana_rpc_client_api::{
        client_error::Error as ClientError,
        config::{RpcGetVoteAccountsConfig, RpcSimulateTransactionConfig},
    },
    solana_signature::Signature,
    solana_signer::Signer,
    solana_transaction::versioned::VersionedTransaction,
    std::{collections::BTreeSet, sync::Arc},
};

/// Addresses per `quote` simulation in a 4 KiB transaction (the default).
pub const QUOTE_BATCH: usize = 120;
/// Addresses per `quote` simulation for clusters limited to 1232-byte
/// transactions.
pub const QUOTE_BATCH_LEGACY: usize = 32;
/// Addresses per buffer `write` transaction (bounded by the tx size).
pub const WRITE_BATCH: usize = 30;
/// v1 transactions carry compute limits in the message, and the defaults are
/// too small to load the program. A full 128-address quote uses ~15k CU.
const QUOTE_COMPUTE_UNITS: u32 = 50_000;
/// Program + program data (~21 KB today), with room to grow.
const QUOTE_LOADED_ACCOUNTS_DATA: u32 = 128 * 1024;
/// The most compute units a transaction may request.
const MAX_COMPUTE_UNITS: u32 = 1_400_000;
/// The most account data a transaction may load.
const MAX_LOADED_ACCOUNTS_DATA: u32 = 64 * 1024 * 1024;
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
    /// A transaction failed the simulation that sizes it, so it was not sent.
    /// Program errors land here.
    #[error("transaction simulation failed: {err}; logs: {logs:?}")]
    Simulation { err: String, logs: Vec<String> },
    #[error("could not build the transaction: {0}")]
    Transaction(String),
    #[error("epoch changed from {0} to {1} while building the list; retry")]
    EpochChanged(u64, u64),
    #[error(
        "candidate set is incomplete: quoted stakes sum to {found} but the cluster total is {total} \
         (a staked vote account is missing from getVoteAccounts and the stored sets)"
    )]
    IncompleteCandidates { found: u64, total: u64 },
    #[error("no staked vote accounts found")]
    Empty,
    #[error("preparing the next epoch's list needs a sigmabuffer deployment")]
    NoSigmabuffer,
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
    /// Published this epoch's set: `list` is what the program accepted, so
    /// callers can summarize it without reading the account back (a node may
    /// not have seen the update yet). `buffer_left_open` is why the buffer
    /// could not be closed afterwards, if it couldn't (its rent is stranded
    /// until a later close).
    Updated { list: StakeList, signature: Signature, buffer_left_open: Option<String> },
}

/// The next epoch's predicted list, already written to its buffer by
/// [`EpochStakesClient::prepare`]: at the boundary, one `update` publishes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub buffer: Pubkey,
    /// `list.epoch` is the epoch it was prepared for.
    pub list: StakeList,
}

/// What [`EpochStakesClient::publish`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    /// The `update` transaction.
    pub signature: Signature,
    /// Why closing the buffer failed after the update landed, if it did.
    pub buffer_left_open: Option<String>,
}

/// The outcome of a publish from its `update` and buffer `close` results: an
/// update that landed is reported even if only the close failed.
fn finish_publish(updated: Result<Signature>, closed: Result<Signature>) -> Result<Published> {
    let signature = updated?;
    Ok(Published { signature, buffer_left_open: closed.err().map(|e| e.to_string()) })
}

pub struct EpochStakesClient {
    rpc: RpcClient,
    payer: Arc<Keypair>,
    /// Optional priority fee in micro-lamports per CU, applied to every
    /// transaction. v1 transactions pay a total in lamports instead: this
    /// times each transaction's compute unit limit.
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
        let batches: Vec<Vec<u64>> = stream::iter(addresses.chunks(batch))
            .map(|batch| self.simulate_quote(batch, v1))
            .buffered(self.concurrency)
            .try_collect()
            .await?;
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
            signatures.push(self.send(ixs, &[]).await?);
        }
    }

    /// Publish `list`: write it to a buffer, `update` from it, then close the
    /// buffer (also on failure) to reclaim its rent.
    pub async fn publish(&self, list: &StakeList) -> Result<Published> {
        match self.sigmabuffer {
            Some(program) => self.publish_via_sigmabuffer(list, program).await,
            None => self.publish_via_loader_buffer(list).await,
        }
    }

    /// The sigmabuffer buffer for `epoch`: derived from the payer and the
    /// epoch, so a run that died midway leaves it where the next run finds it.
    pub fn sigmabuffer_seed(epoch: u64) -> String {
        format!("epoch-stakes-{epoch}")
    }

    /// Close the sigmabuffer buffer for `epoch` if one was left open (a run
    /// that died midway, or a close that failed), refunding its rent. `None`
    /// if there is none, or no sigmabuffer is configured.
    pub async fn close_leftover_sigmabuffer(&self, epoch: u64) -> Result<Option<Signature>> {
        let Some(program) = self.sigmabuffer else { return Ok(None) };
        let buffer = sigmabuffer::buffer_address(&self.payer(), &Self::sigmabuffer_seed(epoch), &program);
        if self.rpc.get_account_with_commitment(&buffer, self.rpc.commitment()).await?.value.is_none() {
            return Ok(None);
        }
        Ok(Some(self.send(vec![sigmabuffer::close(program, buffer, self.payer())], &[]).await?))
    }

    async fn publish_via_sigmabuffer(&self, list: &StakeList, program: Pubkey) -> Result<Published> {
        let bytes = list::encode_addresses(&list.entries);
        let seed = Self::sigmabuffer_seed(list.epoch);
        let buffer = sigmabuffer::buffer_address(&self.payer(), &seed, &program);
        let close = || self.send(vec![sigmabuffer::close(program, buffer, self.payer())], &[]);

        // Left over from an earlier run that died midway: start over.
        if self.rpc.get_account_with_commitment(&buffer, self.rpc.commitment()).await?.value.is_some() {
            close().await?;
        }
        let lamports = self.rpc.get_minimum_balance_for_rent_exemption(bytes.len()).await?;
        self.send(vec![sigmabuffer::create(self.payer(), &seed, lamports, bytes.len() as u64, program)], &[])
            .await?;

        let result = async {
            self.write_chunks(&bytes, |offset, chunk| sigmabuffer::write(program, buffer, self.payer(), offset, chunk))
                .await?;
            self.send_update(buffer, 0).await
        }
        .await;

        let closed = close().await;
        finish_publish(result, closed)
    }

    async fn publish_via_loader_buffer(&self, list: &StakeList) -> Result<Published> {
        let bytes = list::encode_addresses(&list.entries);
        let buffer = Keypair::new();
        let lamports = self
            .rpc
            .get_minimum_balance_for_rent_exemption(loader_v3::BUFFER_METADATA_LEN + bytes.len())
            .await?;
        self.send(
            vec![
                loader_v3::create_buffer_account(self.payer(), buffer.pubkey(), lamports, bytes.len()),
                loader_v3::initialize_buffer(buffer.pubkey(), self.payer()),
            ],
            &[&buffer],
        )
        .await?;

        let result = async {
            self.write_chunks(&bytes, |offset, chunk| loader_v3::write(buffer.pubkey(), self.payer(), offset, chunk))
                .await?;
            self.send_update(buffer.pubkey(), loader_v3::BUFFER_METADATA_LEN as u32).await
        }
        .await;

        let closed = self
            .send(vec![loader_v3::close(buffer.pubkey(), self.payer(), self.payer())], &[])
            .await;
        finish_publish(result, closed)
    }

    /// Send one write per [`WRITE_BATCH`] addresses, in parallel.
    async fn write_chunks(&self, bytes: &[u8], write: impl Fn(u32, &[u8]) -> Instruction) -> Result<()> {
        stream::iter(bytes.chunks(32 * WRITE_BATCH).enumerate())
            .map(|(i, chunk)| self.send(vec![write((i * 32 * WRITE_BATCH) as u32, chunk)], &[]))
            .buffer_unordered(self.concurrency)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(())
    }

    async fn send_update(&self, buffer: Pubkey, offset: u32) -> Result<Signature> {
        self.send(vec![instructions::update(buffer, offset)], &[]).await
    }

    /// Before `epoch` begins, predict its list from live stakes
    /// ([`list::predict`]) and write it to that epoch's sigmabuffer, so the
    /// boundary costs one `update` ([`Self::crank_prepared`]). A buffer
    /// already there (an earlier attempt) is closed and written again.
    pub async fn prepare(&self, epoch: u64) -> Result<Prepared> {
        let program = self.sigmabuffer.ok_or(Error::NoSigmabuffer)?;
        let config = RpcGetVoteAccountsConfig {
            keep_unstaked_delinquents: Some(false),
            commitment: Some(CommitmentConfig::confirmed()),
            ..Default::default()
        };
        let status = self.rpc.get_vote_accounts_with_config(config).await?;
        let live = status.current.iter().chain(&status.delinquent).map(|v| (v.vote_pubkey.as_str(), v.activated_stake));
        let entries = list::predict(live);
        if entries.is_empty() {
            return Err(Error::Empty);
        }
        let total_stake = entries.iter().map(|e| e.stake).sum();
        self.ensure_capacity(entries.len()).await?;

        let bytes = list::encode_addresses(&entries);
        let seed = Self::sigmabuffer_seed(epoch);
        let buffer = sigmabuffer::buffer_address(&self.payer(), &seed, &program);
        if self.rpc.get_account_with_commitment(&buffer, self.rpc.commitment()).await?.value.is_some() {
            self.send(vec![sigmabuffer::close(program, buffer, self.payer())], &[]).await?;
        }
        let lamports = self.rpc.get_minimum_balance_for_rent_exemption(bytes.len()).await?;
        self.send(vec![sigmabuffer::create(self.payer(), &seed, lamports, bytes.len() as u64, program)], &[])
            .await?;
        self.write_chunks(&bytes, |offset, chunk| sigmabuffer::write(program, buffer, self.payer(), offset, chunk))
            .await?;
        Ok(Prepared { buffer, list: StakeList { epoch, total_stake, entries } })
    }

    /// Publish `prepared` once its epoch has begun: one `update`, then the
    /// buffer is closed. If the program rejects the prediction (a stake, the
    /// order or the total is off), fall back to [`Self::crank`], which closes
    /// the same buffer and publishes the quoted list. Call it only once the
    /// clock epoch is `prepared.list.epoch`: before that, `update` reports
    /// the old epoch as already published.
    ///
    /// Also returns why the prediction was rejected, if it was.
    pub async fn crank_prepared(&self, prepared: &Prepared) -> Result<(CrankOutcome, Option<String>)> {
        let Some(program) = self.sigmabuffer else { return Ok((self.crank().await?, None)) };
        match self.send_update(prepared.buffer, 0).await {
            Ok(signature) => {
                let closed = self.send(vec![sigmabuffer::close(program, prepared.buffer, self.payer())], &[]).await;
                let Published { signature, buffer_left_open } = finish_publish(Ok(signature), closed)?;
                Ok((CrankOutcome::Updated { list: prepared.list.clone(), signature, buffer_left_open }, None))
            }
            Err(e) if is_already_updated(&e) => {
                let _ = self.send(vec![sigmabuffer::close(program, prepared.buffer, self.payer())], &[]).await;
                Ok((CrankOutcome::UpToDate { epoch: prepared.list.epoch }, None))
            }
            Err(Error::Simulation { err, .. }) => Ok((self.crank().await?, Some(err))),
            Err(e) => Err(e),
        }
    }

    /// Bring `current` up to date with the clock epoch, if it isn't already.
    /// Safe to run repeatedly and concurrently with other crankers: if
    /// someone else lands the update first, this reports `UpToDate`.
    pub async fn crank(&self) -> Result<CrankOutcome> {
        let epoch = self.rpc.get_epoch_info().await?.epoch;
        if let (Some(current), _) = self.fetch().await? {
            if current.epoch >= epoch {
                return Ok(CrankOutcome::UpToDate { epoch: current.epoch });
            }
        }
        let list = self.build_list().await?;
        self.ensure_capacity(list.entries.len()).await?;
        match self.publish(&list).await {
            Ok(Published { signature, buffer_left_open }) => {
                Ok(CrankOutcome::Updated { list, signature, buffer_left_open })
            }
            Err(e) if is_already_updated(&e) => Ok(CrankOutcome::UpToDate { epoch: list.epoch }),
            Err(e) => Err(e),
        }
    }

    /// Send `ixs` in a v1 transaction signed by the payer and
    /// `extra_signers`, and confirm it. Transport and expiry failures are
    /// retried; program errors fail the sizing simulation and come back as
    /// [`Error::Simulation`].
    async fn send(&self, ixs: Vec<Instruction>, extra_signers: &[&Keypair]) -> Result<Signature> {
        let mut signers: Vec<&Keypair> = vec![&self.payer];
        signers.extend_from_slice(extra_signers);
        let mut attempt = 0;
        loop {
            match self.try_send(&ixs, &signers).await {
                Ok(signature) => return Ok(signature),
                Err(Error::Rpc(e)) if e.get_transaction_error().is_none() && attempt < 3 => attempt += 1,
                Err(e) => return Err(e),
            }
        }
    }

    async fn try_send(&self, ixs: &[Instruction], signers: &[&Keypair]) -> Result<Signature> {
        let blockhash = self.rpc.get_latest_blockhash().await?;
        let (units, loaded) = self.size_transaction(ixs, blockhash).await?;
        let message = self.v1_message(ixs, blockhash, units, loaded)?;
        let tx = VersionedTransaction::try_new(VersionedMessage::V1(message), signers)
            .map_err(|e| Error::Transaction(e.to_string()))?;
        Ok(self.rpc.send_and_confirm_transaction(&tx).await?)
    }

    /// Simulate `ixs` with the maximum budget, and return the compute unit and
    /// loaded-accounts data limits to send them with.
    async fn size_transaction(&self, ixs: &[Instruction], blockhash: Hash) -> Result<(u32, u32)> {
        let message = self.v1_message(ixs, blockhash, MAX_COMPUTE_UNITS, MAX_LOADED_ACCOUNTS_DATA)?;
        let signatures = vec![Signature::default(); message.header.num_required_signatures as usize];
        let tx = VersionedTransaction { signatures, message: VersionedMessage::V1(message) };
        let config = RpcSimulateTransactionConfig {
            sig_verify: false,
            commitment: Some(CommitmentConfig::confirmed()),
            ..Default::default()
        };
        let result = self.rpc.simulate_transaction_with_config(&tx, config).await?.value;
        if let Some(err) = result.err {
            return Err(Error::Simulation { err: format!("{err:?}"), logs: result.logs.unwrap_or_default() });
        }
        let missing = |what: &str| Error::Transaction(format!("simulation reported no {what}"));
        let units = result.units_consumed.ok_or_else(|| missing("compute units"))?;
        let loaded = result.loaded_accounts_data_size.ok_or_else(|| missing("loaded accounts data size"))?;
        Ok(transaction_limits(units, loaded))
    }

    fn v1_message(&self, ixs: &[Instruction], blockhash: Hash, units: u32, loaded: u32) -> Result<message_v1::Message> {
        let mut config = message_v1::TransactionConfig::empty()
            .with_compute_unit_limit(units)
            .with_loaded_accounts_data_size_limit(loaded);
        if let Some(price) = self.priority_fee {
            config = config.with_priority_fee(priority_fee_lamports(price, units));
        }
        message_v1::Message::try_compile_with_config(&self.payer(), ixs, blockhash, config)
            .map_err(|e| Error::Transaction(e.to_string()))
    }
}

/// Limits for a transaction that used `units` compute units and loaded
/// `loaded` bytes of account data in simulation: a fifth more plus a fixed
/// margin, capped at the maximums.
pub fn transaction_limits(units: u64, loaded: u32) -> (u32, u32) {
    let units = (units + units / 5 + 1_000).min(MAX_COMPUTE_UNITS as u64) as u32;
    let loaded = loaded.saturating_add(loaded / 5).saturating_add(32 * 1024).min(MAX_LOADED_ACCOUNTS_DATA);
    (units, loaded)
}

/// The v1 priority fee, a total in lamports, for `micro_lamports_per_cu` at a
/// limit of `units` compute units, rounded up.
pub fn priority_fee_lamports(micro_lamports_per_cu: u64, units: u32) -> u64 {
    (micro_lamports_per_cu as u128 * units as u128).div_ceil(1_000_000).min(u64::MAX as u128) as u64
}

fn is_already_updated(e: &Error) -> bool {
    use solana_rpc_client_api::client_error::ErrorKind;
    let code = crate::ProgramError::AlreadyUpdated as u32;
    let text = match e {
        Error::Simulation { err, .. } => err.clone(),
        Error::Rpc(e) => match e.kind() {
            ErrorKind::TransactionError(t) => format!("{t:?}"),
            other => format!("{other:?}"),
        },
        _ => return false,
    };
    text.contains(&format!("Custom({code})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transaction_limits_add_headroom_up_to_the_maximums() {
        assert_eq!(transaction_limits(10_000, 100_000), (13_000, 152_768));
        assert_eq!(transaction_limits(1_400_000, MAX_LOADED_ACCOUNTS_DATA), (MAX_COMPUTE_UNITS, MAX_LOADED_ACCOUNTS_DATA));
    }

    #[test]
    fn a_failed_close_after_update_still_reports_the_update() {
        let sig = Signature::from([1u8; 64]);
        let p = finish_publish(Ok(sig), Err(Error::Transaction("close failed".into()))).unwrap();
        assert_eq!(p.signature, sig);
        assert!(p.buffer_left_open.unwrap().contains("close failed"));
        assert_eq!(finish_publish(Ok(sig), Ok(sig)).unwrap().buffer_left_open, None);
        assert!(matches!(finish_publish(Err(Error::Empty), Ok(sig)), Err(Error::Empty)));
        assert!(matches!(finish_publish(Err(Error::Empty), Err(Error::Transaction("x".into()))), Err(Error::Empty)));
    }

    #[test]
    fn priority_fee_is_a_total_rounded_up() {
        assert_eq!(priority_fee_lamports(1_000_000, 13_000), 13_000);
        assert_eq!(priority_fee_lamports(1, 13_000), 1);
        assert_eq!(priority_fee_lamports(0, 13_000), 0);
    }
}
