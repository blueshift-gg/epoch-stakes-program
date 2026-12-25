//! Instruction set, one module per instruction in the Winternitz-vault style:
//! a context struct holding the validated accounts and data, built with
//! `TryFrom<(&mut [AccountView], &[u8])>`, with `process` / `execute`.
//!
//! Each struct also derives `CodamaInstruction`: its account fields and data
//! fields are what `build.rs` turns into the Codama IDL.

pub mod update;
pub use update::*;

pub mod grow;
pub use grow::*;

pub mod quote;
pub use quote::*;

/// Instruction discriminators: the first byte of instruction data. Must
/// match the `discriminator` argument on each instruction struct (checked by
/// `tests/idl.rs`).
pub mod discriminator {
    pub const UPDATE: u8 = 0;
    pub const GROW: u8 = 1;
    pub const QUOTE: u8 = 2;
}
