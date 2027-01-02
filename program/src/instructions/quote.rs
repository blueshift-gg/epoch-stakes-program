//! `quote`: report the current epoch's stake for a batch of vote accounts.
//!
//! Accounts: none. Data: `[Address; n]` with `n <= MAX_QUOTE_ADDRESSES`.
//! Return data: one `stake: u64 LE` per address, in order; or, for `n = 0`,
//! the cluster's `total_stake: u64 LE`.
//!
//! Read-only; meant to be *simulated* by list builders. RPC has no endpoint
//! for the runtime's epoch stakes (which are snapshotted one epoch ahead and
//! filtered), so this is the only exact source for them.

use codama_macros::CodamaInstruction;
use pinocchio::{AccountView, ProgramResult, error::ProgramError};

use crate::stake::{total_epoch_stake, vote_epoch_stake};

/// Return data is capped at 1024 bytes: one u64 per address. (A 4 KiB v1
/// transaction fits ~120 addresses of instruction data; a 1232-byte one ~32.)
pub const MAX_QUOTE_ADDRESSES: usize = 1024 / 8;

/// Read-only, account-free; simulate it. Returns (as return data) one u64 LE
/// epoch stake per address, in order, or with no addresses the cluster's
/// total epoch stake. At most 128 addresses per call (~120 fit in a 4 KiB v1
/// transaction).
///
/// This is the exact data `update` checks against, which RPC does not
/// expose: the runtime snapshots epoch stakes an epoch in advance and
/// filters them, so `getVoteAccounts` is only good for candidates.
#[derive(CodamaInstruction)]
#[codama(argument("discriminator", number(u8), value = 2))]
#[codama(discriminator(field = "discriminator"))]
#[codama(display(intent = "Quote epoch stakes"))]
pub struct Quote<'a> {
    #[codama(type = array(public_key, remainder_count))]
    #[codama(display(label = "Vote Accounts"))]
    addresses: &'a [u8],
}

impl<'a> TryFrom<(&'a mut [AccountView], &'a [u8])> for Quote<'a> {
    type Error = ProgramError;

    #[inline(always)]
    fn try_from(inputs: (&'a mut [AccountView], &'a [u8])) -> Result<Self, Self::Error> {
        let addresses = inputs.1;
        if addresses.len() % 32 != 0 || addresses.len() / 32 > MAX_QUOTE_ADDRESSES {
            return Err(ProgramError::InvalidInstructionData);
        }
        Ok(Self { addresses })
    }
}

impl<'a> Quote<'a> {
    #[inline(always)]
    pub fn process(accounts: &'a mut [AccountView], instruction_data: &'a [u8]) -> ProgramResult {
        Self::try_from((accounts, instruction_data))?.execute()
    }

    #[inline(always)]
    pub fn execute(&self) -> ProgramResult {
        if self.addresses.is_empty() {
            set_return_data(&total_epoch_stake().to_le_bytes());
            return Ok(());
        }

        let mut stakes = [0u8; 8 * MAX_QUOTE_ADDRESSES];
        for (address, slot) in self
            .addresses
            .chunks_exact(32)
            .zip(stakes.chunks_exact_mut(8))
        {
            let stake = vote_epoch_stake(address.try_into().unwrap());
            slot.copy_from_slice(&stake.to_le_bytes());
        }
        let n = self.addresses.len() / 32;
        set_return_data(&stakes[..8 * n]);
        Ok(())
    }
}

#[cfg(target_os = "solana")]
fn set_return_data(data: &[u8]) {
    unsafe { pinocchio::syscalls::sol_set_return_data(data.as_ptr(), data.len() as u64) }
}

#[cfg(not(target_os = "solana"))]
fn set_return_data(_data: &[u8]) {
    unimplemented!("sol_set_return_data is only available onchain")
}
