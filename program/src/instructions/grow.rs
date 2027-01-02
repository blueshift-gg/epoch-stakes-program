//! `grow`: create and/or extend both state accounts towards `target_len`.
//!
//! Accounts: `[payer (s, w), current (w), previous (w), system_program]`.
//! Data: `[target_len: u32 LE]`, at least `HEADER_LEN`.
//!
//! Each call grows each account by at most [`MAX_GROWTH`] bytes (the
//! runtime's per-instruction limit), so large targets take several calls.
//! An account already at least `target_len` long is left alone.

use codama_macros::CodamaInstruction;
use pinocchio::{
    AccountView, ProgramResult, Resize,
    cpi::{Seed, Signer},
    error::ProgramError,
    sysvars::{Sysvar, rent::Rent},
};
use pinocchio_system::instructions::{Allocate, Assign, Transfer};

use crate::{
    CURRENT_PDA, HEADER_LEN, ID, MAX_GROWTH,
    PREVIOUS_PDA, SEED_PREFIX, StatePda, error::Error,
};

/// Permissionlessly create and/or grow both state accounts towards
/// `target_len` bytes, by at most 10 KiB each per call, topping them up to
/// rent exemption from `payer`. A no-op once both are large enough.
#[derive(CodamaInstruction)]
#[codama(argument("discriminator", number(u8), value = 1))]
#[codama(discriminator(field = "discriminator"))]
#[codama(display(
    intent = "Grow epoch stakes accounts",
    interpolated_intent = "Grow the epoch stakes accounts towards ${data.targetLen} bytes each, rent paid by ${accounts.payer}"
))]
pub struct Grow<'a> {
    #[codama(account(signer, writable, default_value = payer, docs = "Pays for rent of the added space."))]
    payer: &'a mut AccountView,
    #[codama(account(writable, default_value = public_key("9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa"), docs = "`[\"stake\", \"current\"]` PDA.", display(label = "Current Epoch Stakes")))]
    current: &'a mut AccountView,
    #[codama(account(writable, default_value = public_key("526DWBGBhZJDnsXDNJGHsroXbtQ9TN82WCNLZN4efk7Y"), docs = "`[\"stake\", \"previous\"]` PDA.", display(label = "Previous Epoch Stakes")))]
    previous: &'a mut AccountView,
    /// Only invoked through CPI; kept so the IDL lists it.
    #[allow(dead_code)]
    #[codama(account(default_value = program("system"), display(skip = always)))]
    system_program: &'a mut AccountView,
    /// Desired data length of each state account.
    #[codama(type = number(u32))]
    #[codama(display(label = "Target Size In Bytes"))]
    target_len: usize,
}

impl<'a> TryFrom<(&'a mut [AccountView], &'a [u8])> for Grow<'a> {
    type Error = ProgramError;

    #[inline(always)]
    fn try_from(inputs: (&'a mut [AccountView], &'a [u8])) -> Result<Self, Self::Error> {
        let [payer, current, previous, system_program, ..] = inputs.0 else {
            return Err(ProgramError::NotEnoughAccountKeys);
        };

        if current.address() != &CURRENT_PDA.address || previous.address() != &PREVIOUS_PDA.address
        {
            return Err(Error::InvalidAccount.into());
        }

        let target_len: [u8; 4] = inputs
            .1
            .try_into()
            .map_err(|_| ProgramError::InvalidInstructionData)?;
        let target_len = u32::from_le_bytes(target_len) as usize;
        // Every state account must at least fit the header.
        if target_len < HEADER_LEN {
            return Err(ProgramError::InvalidInstructionData);
        }

        Ok(Self {
            payer,
            current,
            previous,
            system_program,
            target_len,
        })
    }
}

impl<'a> Grow<'a> {
    #[inline(always)]
    pub fn process(accounts: &'a mut [AccountView], instruction_data: &'a [u8]) -> ProgramResult {
        Self::try_from((accounts, instruction_data))?.execute()
    }

    #[inline(always)]
    pub fn execute(&mut self) -> ProgramResult {
        let rent = Rent::get()?;
        Self::grow(
            self.payer,
            self.current,
            &CURRENT_PDA,
            self.target_len,
            &rent,
        )?;
        Self::grow(
            self.payer,
            self.previous,
            &PREVIOUS_PDA,
            self.target_len,
            &rent,
        )
    }

    /// Grow `account` by up to [`MAX_GROWTH`] bytes towards `target_len`,
    /// creating it first if it isn't ours yet.
    fn grow(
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

        Self::fund_rent(payer, account, rent.try_minimum_balance(new_len)?)?;
        if account.owned_by(&ID) {
            account.resize(new_len)
        } else {
            Self::create(account, pda, new_len)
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
}
