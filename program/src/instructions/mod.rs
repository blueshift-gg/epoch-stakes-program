//! The instruction set. [`Instruction`] is its only definition: the program
//! parses each call into it and runs it, and `build.rs` turns it into the
//! Codama IDL, including what wallets show before signing. Each instruction's
//! checks and logic are in its own module.

use codama_macros::CodamaInstructions;
use pinocchio::{AccountView, ProgramResult, error::ProgramError};

pub mod grow;
pub mod quote;
pub mod update;

/// An instruction with its validated accounts and data. The variant's number
/// is the first byte of instruction data.
#[derive(CodamaInstructions)]
#[repr(u8)]
pub enum Instruction<'a> {
    /// Permissionlessly replace `current` with the verified stake set of the
    /// current epoch, rotating the old `current` into `previous` (or zeroing
    /// `previous` if one or more epochs were skipped).
    ///
    /// The address list is a raw `[Address; n]` of every staked vote account,
    /// ordered by `(stake desc, address asc)`. The offset lets any buffer format
    /// be used, e.g. a loader-v3 `Buffer` account with `offset = 37`.
    #[codama(display(
        intent = "Update epoch stakes",
        interpolated_intent = "Update the onchain stake set to the current epoch, from the list in ${accounts.addressList}"
    ))]
    Update {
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
    } = 0,

    /// Permissionlessly create and/or grow both state accounts towards
    /// `target_len` bytes, by at most 10 KiB each per call, topping them up to
    /// rent exemption from `payer`. A no-op once both are large enough.
    #[codama(display(
        intent = "Grow epoch stakes accounts",
        interpolated_intent = "Grow the epoch stakes accounts towards ${data.targetLen} bytes each, rent paid by ${accounts.payer}"
    ))]
    Grow {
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
    } = 1,

    /// Read-only, account-free; simulate it. Returns (as return data) one u64 LE
    /// epoch stake per address, in order, or with no addresses the cluster's
    /// total epoch stake. At most 128 addresses per call (~120 fit in a 4 KiB v1
    /// transaction).
    ///
    /// This is the exact data `update` checks against, which RPC does not
    /// expose: the runtime snapshots epoch stakes an epoch in advance and
    /// filters them, so `getVoteAccounts` is only good for candidates.
    #[codama(display(intent = "Quote epoch stakes"))]
    Quote {
        #[codama(type = array(public_key, remainder_count))]
        #[codama(display(label = "Vote Accounts"))]
        addresses: &'a [u8],
    } = 2,
}

impl<'a> Instruction<'a> {
    #[inline(always)]
    pub fn parse(
        accounts: &'a mut [AccountView],
        instruction_data: &'a [u8],
    ) -> Result<Self, ProgramError> {
        let (disc, data) = instruction_data
            .split_first()
            .ok_or(ProgramError::InvalidInstructionData)?;
        match *disc {
            discriminator::UPDATE => update::parse(accounts, data),
            discriminator::GROW => grow::parse(accounts, data),
            discriminator::QUOTE => quote::parse(data),
            _ => Err(ProgramError::InvalidInstructionData),
        }
    }

    #[inline(always)]
    pub fn execute(self) -> ProgramResult {
        match self {
            Self::Update {
                current,
                previous,
                address_list,
                offset,
            } => update::execute(current, previous, address_list, offset),
            Self::Grow {
                payer,
                current,
                previous,
                target_len,
                ..
            } => grow::execute(payer, current, previous, target_len),
            Self::Quote { addresses } => quote::execute(addresses),
        }
    }
}

/// Instruction discriminators, for matching on and for clients. Codama only
/// reads literal numbers on the variants above, so `tests/idl.rs` checks that
/// the two agree.
pub mod discriminator {
    pub const UPDATE: u8 = 0;
    pub const GROW: u8 = 1;
    pub const QUOTE: u8 = 2;
}
