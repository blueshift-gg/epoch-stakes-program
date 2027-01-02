//! `update`: verify and write the current epoch's stake set.
//!
//! Accounts: `[current (w), previous (w), address_list]`.
//! Data: `[]` or `[offset: u32 LE]`; the list is `address_list.data[offset..]`.

use codama_macros::CodamaInstruction;
use pinocchio::{
    AccountView, Address, ProgramResult,
    error::ProgramError,
    sysvars::{Sysvar, clock::Clock},
};

use crate::{
    CURRENT, ENTRY_LEN, EpochStakes, HEADER_LEN, ID,
    MAX_ENTRIES, PREVIOUS,
    error::Error,
    stake::{total_epoch_stake, vote_epoch_stake},
};

/// Permissionlessly replace `current` with the verified stake set of the
/// current epoch, rotating the old `current` into `previous` (or zeroing
/// `previous` if one or more epochs were skipped).
///
/// The address list is a raw `[Address; n]` of every staked vote account,
/// ordered by `(stake desc, address asc)`. The offset lets any buffer format
/// be used, e.g. a loader-v3 `Buffer` account with `offset = 37`.
#[derive(CodamaInstruction)]
#[codama(argument("discriminator", number(u8), value = 0))]
#[codama(discriminator(field = "discriminator"))]
#[codama(display(
    intent = "Update epoch stakes",
    interpolated_intent = "Update the onchain stake set to the current epoch, from the list in ${accounts.addressList}"
))]
pub struct Update<'a> {
    #[codama(account(writable, default_value = public_key("9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa"), docs = "`[\"stake\", \"current\"]` PDA.", display(label = "Current Epoch Stakes")))]
    current: &'a mut AccountView,
    #[codama(account(writable, default_value = public_key("526DWBGBhZJDnsXDNJGHsroXbtQ9TN82WCNLZN4efk7Y"), docs = "`[\"stake\", \"previous\"]` PDA.", display(label = "Previous Epoch Stakes")))]
    previous: &'a mut AccountView,
    #[codama(account(
        docs = "Any account (any owner) whose data holds the address list at `offset`.",
        display(label = "Vote Account List")
    ))]
    address_list: &'a mut AccountView,
    /// Byte offset of the address list within `address_list`'s data. The
    /// program also accepts it being omitted entirely (= 0).
    #[codama(type = number(u32))]
    #[codama(display(label = "List Starts At Byte"))]
    offset: usize,
}

impl<'a> TryFrom<(&'a mut [AccountView], &'a [u8])> for Update<'a> {
    type Error = ProgramError;

    #[inline(always)]
    fn try_from(inputs: (&'a mut [AccountView], &'a [u8])) -> Result<Self, Self::Error> {
        let [current, previous, address_list, ..] = inputs.0 else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        // Both state accounts must be ours and writable. Passing either one
        // again as `address_list` fails later with `AccountBorrowFailed`
        // (borrowing it to read while it's borrowed to write).
        check_state_account(current, &CURRENT)?;
        check_state_account(previous, &PREVIOUS)?;

        let offset = match inputs.1 {
            [] => 0,
            [a, b, c, d] => u32::from_le_bytes([*a, *b, *c, *d]) as usize,
            _ => return Err(ProgramError::InvalidInstructionData),
        };

        Ok(Self {
            current,
            previous,
            address_list,
            offset,
        })
    }
}

impl<'a> Update<'a> {
    #[inline(always)]
    pub fn process(accounts: &'a mut [AccountView], instruction_data: &'a [u8]) -> ProgramResult {
        Self::try_from((accounts, instruction_data))?.execute()
    }

    #[inline(always)]
    pub fn execute(&mut self) -> ProgramResult {
        let list = self.address_list.try_borrow()?;
        let addresses = Self::addresses(&list, self.offset)?;

        let mut current = self.current.try_borrow_mut()?;
        let mut previous = self.previous.try_borrow_mut()?;
        Self::check_state_data(&current, addresses.len() / 32)?;
        Self::check_state_data(&previous, 0)?;

        // Only once per epoch.
        let epoch = Clock::get()?.epoch;
        if epoch <= EpochStakes::from_bytes(&current)?.epoch {
            return Err(Error::AlreadyUpdated.into());
        }

        Self::rotate(&current, &mut previous, epoch)?;
        Self::write_verified_set(&mut current, addresses, epoch)
    }

    /// The raw `[Address; n]` at `data[offset..]`: non-empty, whole addresses
    /// only, and few enough that every index fits in a u16.
    fn addresses(data: &[u8], offset: usize) -> Result<&[u8], ProgramError> {
        let list = data.get(offset..).ok_or(Error::InvalidAddressList)?;
        let n = list.len() / 32;
        if n == 0 || n > MAX_ENTRIES || list.len() % 32 != 0 {
            return Err(Error::InvalidAddressList.into());
        }
        Ok(list)
    }

    /// A state account needs room for the header plus `entries` entries.
    /// (Being owned by the program at its PDA address already means `grow`
    /// created it.)
    fn check_state_data(data: &[u8], entries: usize) -> ProgramResult {
        if data.len() < HEADER_LEN + entries * ENTRY_LEN {
            return Err(Error::AccountTooSmall.into());
        }
        Ok(())
    }

    /// Copy `current` into `previous` if it holds the set for `epoch - 1`.
    /// Otherwise zero `previous`, which marks it invalid (`count == 0`).
    ///
    /// Bytes past a state account's used region are always zero (accounts
    /// start zeroed, resizing zero-extends, and every write clears what it
    /// no longer uses), so only `previous`'s old used region needs clearing.
    /// That keeps the cost proportional to the entry count, however large
    /// someone has grown the account.
    fn rotate(current: &[u8], previous: &mut [u8], epoch: u64) -> ProgramResult {
        let stored = EpochStakes::from_bytes(current)?;
        let old_used = used_len(previous)?;

        if stored.count == 0 || stored.epoch + 1 != epoch {
            previous[..old_used].fill(0);
            return Ok(());
        }

        let used = stored.used_len();
        if previous.len() < used {
            return Err(Error::AccountTooSmall.into());
        }
        previous[..used].copy_from_slice(&current[..used]);
        if old_used > used {
            previous[used..old_used].fill(0);
        }
        Ok(())
    }

    /// Verify that `addresses` is exactly this epoch's staked vote set in
    /// canonical order, writing each stake as it goes, then write the
    /// addresses and the header.
    ///
    /// - Every stake is non-zero.
    /// - Entries are strictly ordered by `(stake desc, address asc)`.
    ///   Strictness rules out duplicates, since a repeated address would
    ///   compare equal.
    /// - The stakes sum to the cluster total. With no duplicates and no zero
    ///   stakes, that is only possible if no staked vote account is missing.
    ///
    /// Any error fails the transaction, so partial writes never persist.
    fn write_verified_set(data: &mut [u8], addresses: &[u8], epoch: u64) -> ProgramResult {
        let total = total_epoch_stake();
        if total == 0 {
            return Err(Error::StakeMismatch.into());
        }

        let n = addresses.len() / 32;
        let old_used = used_len(data)?;
        let (header, body) = data.split_at_mut(HEADER_LEN);
        let (stakes, rest) = body.split_at_mut(n * 8);
        let (stored_addresses, tail) = rest.split_at_mut(n * 32);

        let mut quorum = QuorumTracker::new(total);
        let mut sum: u64 = 0;
        let mut last: Option<(u64, &[u8])> = None;

        let entries = addresses.chunks_exact(32).zip(stakes.chunks_exact_mut(8));
        for (i, (address, stake_slot)) in entries.enumerate() {
            let stake = vote_epoch_stake(address.try_into().unwrap());
            if stake == 0 {
                return Err(Error::ZeroStake.into());
            }
            if let Some(last) = last {
                if !comes_after(last, (stake, address)) {
                    return Err(Error::InvalidOrder.into());
                }
            }
            // Overflow is the only way to exceed u64; any other excess over
            // `total` is caught by the equality check after the loop.
            sum = sum.checked_add(stake).ok_or(Error::StakeMismatch)?;
            quorum.record(i, sum);

            stake_slot.copy_from_slice(&stake.to_le_bytes());
            last = Some((stake, address));
        }

        if sum != total {
            return Err(Error::StakeMismatch.into());
        }

        stored_addresses.copy_from_slice(addresses);
        // Clear whatever the old set used beyond the new one (see `rotate`).
        let new_used = HEADER_LEN + n * ENTRY_LEN;
        if old_used > new_used {
            tail[..old_used - new_used].fill(0);
        }

        // Every target is <= total and `sum == total`, so all were crossed.
        // `n <= MAX_ENTRIES`, so the count and every index fit in a u16.
        let header = EpochStakes::from_bytes_mut(header)?;
        header.epoch = epoch;
        header.total_stake = total;
        header.count = n as u16;
        header.ag_slow_index = quorum.crossed_at[AG_SLOW];
        header.supermajority_index = quorum.crossed_at[SUPERMAJORITY];
        header.ag_fast_index = quorum.crossed_at[AG_FAST];
        Ok(())
    }
}

/// The length of a state account's used region, from its header. Everything
/// past it is zero.
fn used_len(data: &[u8]) -> Result<usize, ProgramError> {
    let used = EpochStakes::from_bytes(data)?.used_len();
    if used > data.len() {
        return Err(Error::AccountTooSmall.into());
    }
    Ok(used)
}

fn check_state_account(account: &AccountView, expected: &Address) -> ProgramResult {
    if account.address() != expected || !account.owned_by(&ID) || !account.is_writable() {
        return Err(Error::InvalidAccount.into());
    }
    Ok(())
}

/// Canonical order: stake descending, then address ascending (raw bytes).
#[inline(always)]
fn comes_after((last_stake, last_address): (u64, &[u8]), (stake, address): (u64, &[u8])) -> bool {
    stake < last_stake || (stake == last_stake && address > last_address)
}

/// Threshold slots, in ascending order of target (60% <= 2/3 < 80%).
const AG_SLOW: usize = 0;
const SUPERMAJORITY: usize = 1;
const AG_FAST: usize = 2;

/// Records the first entry index at which the cumulative stake crosses each
/// quorum threshold.
///
/// Each threshold is precomputed as an integer `sum >= target`:
///
/// | slot            | rule                   | target                     |
/// |-----------------|------------------------|----------------------------|
/// | `AG_SLOW`       | `sum * 5 >= total * 3` | `ceil(3 * total / 5)`      |
/// | `SUPERMAJORITY` | `sum * 3 >  total * 2` | `floor(2 * total / 3) + 1` |
/// | `AG_FAST`       | `sum * 5 >= total * 4` | `ceil(4 * total / 5)`      |
///
/// The sum only grows and the targets are ascending, so each call compares
/// against just the next uncrossed target.
struct QuorumTracker {
    targets: [u64; 3],
    crossed_at: [u16; 3],
    next: usize,
}

impl QuorumTracker {
    fn new(total: u64) -> Self {
        let total = total as u128;
        let mut targets = [0; 3];
        targets[AG_SLOW] = (total * 3).div_ceil(5) as u64;
        targets[SUPERMAJORITY] = (total * 2 / 3) as u64 + 1;
        targets[AG_FAST] = (total * 4).div_ceil(5) as u64;
        Self {
            targets,
            crossed_at: [0; 3],
            next: 0,
        }
    }

    #[inline(always)]
    fn record(&mut self, index: usize, sum: u64) {
        while self.next < self.targets.len() && sum >= self.targets[self.next] {
            self.crossed_at[self.next] = index as u16;
            self.next += 1;
        }
    }
}
