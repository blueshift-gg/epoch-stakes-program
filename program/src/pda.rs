//! The two state PDAs. Their addresses are pinned as literals, and a
//! compile-time check proves each equals the PDA derived from the program ID,
//! seeds and bump. Changing any of those without updating the literal (or
//! vice versa) fails the build.
//!
//! The same literals are the account defaults in the instruction structs'
//! Codama attributes (checked by `tests/idl.rs`).

use {crate::ID, codama_macros::CodamaPda, pinocchio::Address};

pub const SEED_PREFIX: &[u8] = b"stake";
pub const SEED_CURRENT: &[u8] = b"current";
pub const SEED_PREVIOUS: &[u8] = b"previous";

/// Canonical bumps (the highest bump whose address is off the curve).
pub const CURRENT_BUMP: u8 = 255;
pub const PREVIOUS_BUMP: u8 = 252;

/// `["stake", "current"]` PDA.
pub const CURRENT: Address = Address::from_str_const("9rWmn3hLqDRk1o336UPsqCi7hsBys2mAdRcDtMPWDQVa");

/// `["stake", "previous"]` PDA.
pub const PREVIOUS: Address = Address::from_str_const("526DWBGBhZJDnsXDNJGHsroXbtQ9TN82WCNLZN4efk7Y");

// The pinned addresses are the PDAs. (`derive_address_const` trusts the bump
// it is given, so canonicality is checked by `tests/program.rs` against
// `find_program_address`.)
const _: () = {
    assert!(bytes_eq(
        &CURRENT,
        &Address::derive_address_const(&[SEED_PREFIX, SEED_CURRENT], Some(CURRENT_BUMP), &ID),
    ));
    assert!(bytes_eq(
        &PREVIOUS,
        &Address::derive_address_const(&[SEED_PREFIX, SEED_PREVIOUS], Some(PREVIOUS_BUMP), &ID),
    ));
};

const fn bytes_eq(a: &Address, b: &Address) -> bool {
    let (a, b) = (a.as_array(), b.as_array());
    let mut i = 0;
    while i < 32 {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Everything needed to check, and sign for, one of the state PDAs.
pub struct StatePda {
    pub address: Address,
    pub seed: &'static [u8],
    pub bump: u8,
}

pub const CURRENT_PDA: StatePda = StatePda {
    address: CURRENT,
    seed: SEED_CURRENT,
    bump: CURRENT_BUMP,
};
pub const PREVIOUS_PDA: StatePda = StatePda {
    address: PREVIOUS,
    seed: SEED_PREVIOUS,
    bump: PREVIOUS_BUMP,
};

/// Stake set of the current epoch.
#[derive(CodamaPda)]
#[codama(name = "current")]
#[codama(seed(type = string(utf8), value = "stake"))]
#[codama(seed(type = string(utf8), value = "current"))]
pub struct CurrentPda;

/// Stake set of the previous epoch.
#[derive(CodamaPda)]
#[codama(name = "previous")]
#[codama(seed(type = string(utf8), value = "stake"))]
#[codama(seed(type = string(utf8), value = "previous"))]
pub struct PreviousPda;
