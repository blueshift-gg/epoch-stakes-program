//! `quote`: report the current epoch's stake for a batch of vote accounts.
//!
//! Accounts: none. Data: `[Address; n]` with `n <= MAX_QUOTE_ADDRESSES`.
//! Return data: one `stake: u64 LE` per address, in order; or, for `n = 0`,
//! the cluster's `total_stake: u64 LE`.
//!
//! Read-only; meant to be *simulated* by list builders. RPC has no endpoint
//! for the runtime's epoch stakes (which are snapshotted one epoch ahead and
//! filtered), so this is the only exact source for them.

use pinocchio::{ProgramResult, error::ProgramError};

use super::Instruction;
use crate::stake::{total_epoch_stake, vote_epoch_stake};

/// Return data is capped at 1024 bytes: one u64 per address. (A 4 KiB v1
/// transaction fits ~120 addresses of instruction data; a 1232-byte one ~32.)
pub const MAX_QUOTE_ADDRESSES: usize = 1024 / 8;

#[inline(always)]
pub(super) fn parse<'a>(addresses: &'a [u8]) -> Result<Instruction<'a>, ProgramError> {
    if addresses.len() % 32 != 0 || addresses.len() / 32 > MAX_QUOTE_ADDRESSES {
        return Err(ProgramError::InvalidInstructionData);
    }
    Ok(Instruction::Quote { addresses })
}

#[inline(always)]
pub(super) fn execute(addresses: &[u8]) -> ProgramResult {
    if addresses.is_empty() {
        set_return_data(&total_epoch_stake().to_le_bytes());
        return Ok(());
    }

    let mut stakes = [0u8; 8 * MAX_QUOTE_ADDRESSES];
    for (address, slot) in addresses.chunks_exact(32).zip(stakes.chunks_exact_mut(8)) {
        let stake = vote_epoch_stake(address.try_into().unwrap());
        slot.copy_from_slice(&stake.to_le_bytes());
    }
    let n = addresses.len() / 32;
    set_return_data(&stakes[..8 * n]);
    Ok(())
}

#[cfg(target_os = "solana")]
fn set_return_data(data: &[u8]) {
    unsafe { pinocchio::syscalls::sol_set_return_data(data.as_ptr(), data.len() as u64) }
}

#[cfg(not(target_os = "solana"))]
fn set_return_data(_data: &[u8]) {
    unimplemented!("sol_set_return_data is only available onchain")
}
