//! `grow`: create and/or extend both state accounts towards `target_len`.
//!
//! Accounts: `[payer (s, w), current (w), previous (w), system_program]`.
//! Data: `[target_len: u32 LE]`, at least `HEADER_LEN`.
//!
//! Each call grows each account by at most [`MAX_GROWTH`] bytes (the
//! runtime's per-instruction limit), so large targets take several calls.
//! An account already at least `target_len` long is left alone.

use pinocchio::{
    AccountView, ProgramResult, Resize,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{Sysvar, rent::Rent},
};
use pinocchio_system::instructions::{Allocate, Assign, Transfer};

use super::Instruction;
use crate::{
    CURRENT_PDA, HEADER_LEN, ID, MAX_GROWTH, PREVIOUS_PDA, SEED_PREFIX, StatePda, error::Error,
};

#[inline(always)]
pub(super) fn parse<'a>(
    accounts: &'a mut [AccountView],
    data: &'a [u8],
) -> Result<Instruction<'a>, ProgramError> {
    let [payer, current, previous, system_program, ..] = accounts else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };

    if current.address() != &CURRENT_PDA.address || previous.address() != &PREVIOUS_PDA.address {
        return Err(Error::InvalidAccount.into());
    }

    let target_len: [u8; 4] = data
        .try_into()
        .map_err(|_| ProgramError::InvalidInstructionData)?;
    let target_len = u32::from_le_bytes(target_len) as usize;
    // Every state account must at least fit the header.
    if target_len < HEADER_LEN {
        return Err(ProgramError::InvalidInstructionData);
    }

    Ok(Instruction::Grow {
        payer,
        current,
        previous,
        system_program,
        target_len,
    })
}

#[inline(always)]
pub(super) fn execute(
    payer: &AccountView,
    current: &mut AccountView,
    previous: &mut AccountView,
    target_len: usize,
) -> ProgramResult {
    let rent = Rent::get()?;
    extend(payer, current, &CURRENT_PDA, target_len, &rent)?;
    extend(payer, previous, &PREVIOUS_PDA, target_len, &rent)
}

/// Grow `account` by up to [`MAX_GROWTH`] bytes towards `target_len`,
/// creating it first if it isn't ours yet.
fn extend(
    payer: &AccountView,
    account: &mut AccountView,
    pda: &StatePda,
    target_len: usize,
    rent: &Rent,
) -> ProgramResult {
    let len = account.data_len();
    if len >= target_len {
        return Ok(());
    }
    let new_len = target_len.min(len + MAX_GROWTH);

    fund_rent(payer, account, rent.try_minimum_balance(new_len)?)?;
    if account.owned_by(&ID) {
        account.resize(new_len)
    } else {
        create(account, pda, new_len)
    }
}

/// Top `account` up to `required` lamports. Works whether or not someone
/// else already sent lamports to the address.
fn fund_rent(payer: &AccountView, account: &AccountView, required: u64) -> ProgramResult {
    let balance = account.lamports();
    if balance >= required {
        return Ok(());
    }
    Transfer {
        from: payer,
        to: account,
        lamports: required - balance,
    }
    .invoke()
}

/// Turn the (possibly pre-funded) system account at `pda` into a program
/// account of `len` zeroed bytes (an empty set: `count == 0`).
///
/// Uses `Allocate` + `Assign` rather than `CreateAccount`, which fails if
/// the address already holds lamports and would let anyone block
/// creation.
fn create(account: &mut AccountView, pda: &StatePda, len: usize) -> ProgramResult {
    let bump = [pda.bump];
    let seeds = [
        Seed::from(SEED_PREFIX),
        Seed::from(pda.seed),
        Seed::from(&bump),
    ];
    let signers = [Signer::from(&seeds)];

    Allocate {
        account,
        space: len as u64,
    }
    .invoke_signed(&signers)?;

    Assign {
        account,
        owner: &ID,
    }
    .invoke_signed(&signers)
}
