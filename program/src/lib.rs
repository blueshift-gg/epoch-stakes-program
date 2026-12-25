//! # Epoch stakes
//!
//! A permissionless, verifiable onchain copy of the current (and previous)
//! epoch's vote account stake distribution.
//!
//! Anyone may call [`instructions::update`] once per epoch with an account
//! whose data is a list of vote account addresses. The program accepts the
//! list only if it is *exactly* the set of staked vote accounts for the
//! current epoch, in canonical order:
//!
//! 1. every address has non-zero epoch stake (`sol_get_epoch_stake`),
//! 2. entries are strictly ordered by `(stake desc, address asc)`, which also
//!    proves there are no duplicates, and
//! 3. the sum of the individual stakes equals the cluster's total epoch stake
//!    (`sol_get_epoch_stake(null)`), which proves no staked account is missing.
//!
//! Since only one list can pass these checks, there is nothing to race for and
//! nothing to grief: whoever lands the first valid update writes the same bytes
//! anybody else would have.
//!
//! See [`state`] for the account layout and [`instructions`] for the
//! instruction set. `build.rs` generates the Codama IDL at `idl/epoch_stakes_program.json`
//! in the workspace root.
#![no_std]

pub mod error;
pub mod instructions;
pub mod pda;
pub mod stake;
pub mod state;

pub use {error::Error, pda::*, state::*};

use instructions::*;
use pinocchio::{AccountView, Address, ProgramResult, error::ProgramError};

#[cfg(not(feature = "no-entrypoint"))]
mod entrypoint {
    use super::*;
    use pinocchio::{no_allocator, nostd_panic_handler, program_entrypoint_with_r2};

    program_entrypoint_with_r2!(process_instruction);
    no_allocator!();
    nostd_panic_handler!();
}

solana_address::declare_id!("Stakes3chUwJJn6hX3Ts5oBP9nJCjd6HRRLyFa1mzYH");

pub fn process_instruction(
    _program_id: &Address,
    accounts: &mut [AccountView],
    instruction_data: &[u8],
) -> ProgramResult {
    let (disc, instruction_data) = instruction_data
        .split_first()
        .ok_or(ProgramError::InvalidInstructionData)?;
    match *disc {
        discriminator::UPDATE => Update::process(accounts, instruction_data),
        discriminator::GROW => Grow::process(accounts, instruction_data),
        discriminator::QUOTE => Quote::process(accounts, instruction_data),
        _ => Err(ProgramError::InvalidInstructionData),
    }
}
