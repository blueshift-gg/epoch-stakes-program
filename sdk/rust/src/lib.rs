//! # Epoch stakes SDK
//!
//! Rust client for the epoch stakes program.
//!
//! - [`state`]: decode the `current` / `previous` stake sets and check
//!   signer bitmaps against stake thresholds.
//! - [`instructions`]: instruction builders for the program, plus the
//!   sigmabuffer, loader-v3 buffer, system and compute-budget instructions an
//!   update needs.
//! - [`list`]: canonical ordering of a stake list.
//! - [`client`] (feature `client`, on by default): an async RPC client that
//!   quotes exact epoch stakes, builds the canonical list, publishes it via a
//!   sigmabuffer (or a loader-v3 buffer), and cranks once per epoch.
//! - [`cli`] (feature `client`): keypair and address parsing for command-line
//!   tools.

pub mod instructions;
pub mod list;
pub mod state;

#[cfg(feature = "client")]
pub mod cli;
#[cfg(feature = "client")]
pub mod client;

use solana_pubkey::Pubkey;

pub use epoch_stakes_program::{
    ENTRY_LEN, Error as ProgramError, HEADER_LEN, MAX_ENTRIES, MAX_GROWTH,
    instructions::quote::MAX_QUOTE_ADDRESSES,
};

// `Pubkey` is `solana_address::Address`, the program's own address type.

/// Address of the epoch stakes program.
pub const PROGRAM_ID: Pubkey = epoch_stakes_program::ID;
/// `["stake", "current"]` PDA: stake set of the current epoch.
pub const CURRENT: Pubkey = epoch_stakes_program::CURRENT;
/// `["stake", "previous"]` PDA: stake set of the previous epoch.
pub const PREVIOUS: Pubkey = epoch_stakes_program::PREVIOUS;
