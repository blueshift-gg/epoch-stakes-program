//! # Account layout (both `current` and `previous`)
//!
//! ```text
//! offset        size   field
//! 0             8      epoch                u64 LE
//! 8             8      total_stake          u64 LE   (cluster total for `epoch`)
//! 16            2      count                u16 LE   (n)
//! 18            2      supermajority_index  u16 LE   (> 2/3, TowerBFT)
//! 20            2      ag_slow_index        u16 LE   (>= 60%, Alpenglow slow)
//! 22            2      ag_fast_index        u16 LE   (>= 80%, Alpenglow fast)
//! 24            8n     stakes               [u64 LE; n], descending
//! 24 + 8n       32n    addresses            [Address; n], same order as stakes
//! ```
//!
//! Each index is the first entry `i` at which the cumulative stake of entries
//! `0..=i` crosses its threshold of `total_stake`:
//!
//! - `supermajority_index`: `cumulative * 3 >  total * 2` (strictly > 2/3)
//! - `ag_slow_index`:       `cumulative * 5 >= total * 3` (>= 60%)
//! - `ag_fast_index`:       `cumulative * 5 >= total * 4` (>= 80%)
//!
//! i.e. the top `index + 1` validators alone hold the threshold.
//!
//! There is no discriminator: the two accounts are identified by their fixed
//! PDA addresses and by being owned by the program, and only `grow` can
//! create accounts at those addresses.
//!
//! `previous` holds the set for `current.epoch - 1`. When the update skips one
//! or more epochs, `previous` is zeroed instead, so `count == 0` (and
//! `epoch == 0`) marks it as invalid.
//!
//! The account data may be longer than `24 + 40n`; bytes past the used region
//! are always zero.

use {
    codama_macros::CodamaAccount,
    core::mem::{align_of, offset_of},
    pinocchio::error::ProgramError,
};

/// Fixed header of the `current` / `previous` accounts, followed by
/// `stakes: [u64; count]` and then `addresses: [Address; count]`.
///
/// This struct is the single source of truth for the header layout: the
/// program's offsets are derived from it, and the Codama IDL is generated
/// from it.
#[derive(CodamaAccount)]
// `stakes` and `addresses` both take their length from `count`: the prefix
// jumps back to `count` (offset 16), reads it, then returns the cursor to
// where the array starts. `tests/idl.rs` checks the 16 against `OFFSET_COUNT`.
#[codama(field(
    after,
    "stakes",
    array(number(u64), prefixed_count(post_offset(pre_offset(number(u16), 16, absolute), 0, pre_offset))),
    docs = ["Stake of each entry, in lamports: `count` entries, descending."]
))]
#[codama(field(
    after,
    "addresses",
    array(public_key, prefixed_count(post_offset(pre_offset(number(u16), 16, absolute), 0, pre_offset))),
    docs = [
        "Vote account of each entry, in the same order as `stakes`.",
        "Zero padding follows to the end of the account."
    ]
))]
#[repr(C)]
pub struct EpochStakes {
    /// Epoch this stake set belongs to.
    pub epoch: u64,
    /// Cluster total stake for `epoch`; equals the sum of all entries.
    pub total_stake: u64,
    /// Number of entries.
    pub count: u16,
    /// First index at which cumulative stake is > 2/3 of `total_stake`.
    pub supermajority_index: u16,
    /// First index at which cumulative stake is >= 60% of `total_stake`.
    pub ag_slow_index: u16,
    /// First index at which cumulative stake is >= 80% of `total_stake`.
    pub ag_fast_index: u16,
}

pub const HEADER_LEN: usize = size_of::<EpochStakes>();
pub const ENTRY_LEN: usize = 8 + 32;
/// `count` and the indices are u16.
pub const MAX_ENTRIES: usize = u16::MAX as usize;
/// Max data growth of one account within one instruction.
pub const MAX_GROWTH: usize = 10_240;

pub const OFFSET_EPOCH: usize = offset_of!(EpochStakes, epoch);
pub const OFFSET_TOTAL_STAKE: usize = offset_of!(EpochStakes, total_stake);
pub const OFFSET_COUNT: usize = offset_of!(EpochStakes, count);
pub const OFFSET_SUPERMAJORITY_INDEX: usize = offset_of!(EpochStakes, supermajority_index);
pub const OFFSET_AG_SLOW_INDEX: usize = offset_of!(EpochStakes, ag_slow_index);
pub const OFFSET_AG_FAST_INDEX: usize = offset_of!(EpochStakes, ag_fast_index);

// No implicit padding: the struct is exactly its packed little-endian layout,
// and the stakes that follow stay 8-byte aligned.
const _: () = assert!(HEADER_LEN == 24 && OFFSET_EPOCH == 0 && HEADER_LEN % 8 == 0);

impl EpochStakes {
    /// Typed view of the header at the start of a state account's data.
    ///
    /// Account data is 8-byte aligned and SBF is little-endian, so the
    /// `repr(C)` fields line up with the wire layout. The checks only guard
    /// against misuse (short or misaligned slices).
    #[inline(always)]
    pub fn from_bytes(data: &[u8]) -> Result<&Self, ProgramError> {
        Self::check_bytes(data)?;
        // SAFETY: length and alignment checked; every bit pattern is valid.
        Ok(unsafe { &*(data.as_ptr() as *const Self) })
    }

    /// Mutable [`Self::from_bytes`].
    #[inline(always)]
    pub fn from_bytes_mut(data: &mut [u8]) -> Result<&mut Self, ProgramError> {
        Self::check_bytes(data)?;
        // SAFETY: as above, and `data` is borrowed mutably.
        Ok(unsafe { &mut *(data.as_mut_ptr() as *mut Self) })
    }

    #[inline(always)]
    fn check_bytes(data: &[u8]) -> Result<(), ProgramError> {
        if data.len() < HEADER_LEN || data.as_ptr().align_offset(align_of::<Self>()) != 0 {
            return Err(ProgramError::InvalidAccountData);
        }
        Ok(())
    }

    /// Bytes used by the header and `count` entries.
    #[inline(always)]
    pub fn used_len(&self) -> usize {
        HEADER_LEN + self.count as usize * ENTRY_LEN
    }
}
