//! Instruction builders.

use {
    crate::{CURRENT, PREVIOUS, PROGRAM_ID},
    epoch_stakes_program::instructions::discriminator::{GROW, QUOTE, UPDATE},
    solana_instruction::{AccountMeta, Instruction},
    solana_pubkey::{Pubkey, pubkey},
};

pub const SYSTEM_PROGRAM_ID: Pubkey = pubkey!("11111111111111111111111111111111");
pub const LOADER_V3_ID: Pubkey = pubkey!("BPFLoaderUpgradeab1e11111111111111111111111");
pub const COMPUTE_BUDGET_ID: Pubkey = pubkey!("ComputeBudget111111111111111111111111111111");

/// `update`: verify and write the current epoch's stake set from
/// `address_list.data[offset..]`.
pub fn update(address_list: Pubkey, offset: u32) -> Instruction {
    let mut data = vec![UPDATE];
    data.extend_from_slice(&offset.to_le_bytes());
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(CURRENT, false),
            AccountMeta::new(PREVIOUS, false),
            AccountMeta::new_readonly(address_list, false),
        ],
        data,
    }
}

/// `grow`: create and/or grow both state accounts towards `target_len`
/// (by at most [`crate::MAX_GROWTH`] bytes each per instruction).
pub fn grow(payer: Pubkey, target_len: u32) -> Instruction {
    let mut data = vec![GROW];
    data.extend_from_slice(&target_len.to_le_bytes());
    Instruction {
        program_id: PROGRAM_ID,
        accounts: vec![
            AccountMeta::new(payer, true),
            AccountMeta::new(CURRENT, false),
            AccountMeta::new(PREVIOUS, false),
            AccountMeta::new_readonly(SYSTEM_PROGRAM_ID, false),
        ],
        data,
    }
}

/// `quote`: simulate to get each address's epoch stake as return data (one
/// u64 per address), or with no addresses the cluster's total epoch stake.
/// At most [`crate::MAX_QUOTE_ADDRESSES`] addresses.
pub fn quote(addresses: &[Pubkey]) -> Instruction {
    let mut data = Vec::with_capacity(1 + 32 * addresses.len());
    data.push(QUOTE);
    for address in addresses {
        data.extend_from_slice(address.as_ref());
    }
    Instruction { program_id: PROGRAM_ID, accounts: vec![], data }
}

/// Decode `quote` return data for `expected` addresses (`expected = 0`
/// decodes the total as a one-element vector).
pub fn decode_quote(return_data: &[u8], expected: usize) -> Option<Vec<u64>> {
    if return_data.len() != 8 * expected.max(1) {
        return None;
    }
    Some(return_data.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect())
}

/// Loader-v3 (`BPFLoaderUpgradeable`) buffer instructions. A buffer is a
/// convenient permissionless scratch account for the address list: its
/// authority can write arbitrary bytes after a 37-byte header.
pub mod loader_v3 {
    use super::*;

    /// Bytes before the writable region of a buffer account.
    pub const BUFFER_METADATA_LEN: usize = 37;

    /// System `CreateAccount` of a buffer owned by the loader.
    pub fn create_buffer_account(payer: Pubkey, buffer: Pubkey, lamports: u64, data_len: usize) -> Instruction {
        let mut data = Vec::with_capacity(52);
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&lamports.to_le_bytes());
        data.extend_from_slice(&((BUFFER_METADATA_LEN + data_len) as u64).to_le_bytes());
        data.extend_from_slice(LOADER_V3_ID.as_ref());
        Instruction {
            program_id: SYSTEM_PROGRAM_ID,
            accounts: vec![AccountMeta::new(payer, true), AccountMeta::new(buffer, true)],
            data,
        }
    }

    pub fn initialize_buffer(buffer: Pubkey, authority: Pubkey) -> Instruction {
        Instruction {
            program_id: LOADER_V3_ID,
            accounts: vec![AccountMeta::new(buffer, false), AccountMeta::new_readonly(authority, false)],
            data: 0u32.to_le_bytes().to_vec(),
        }
    }

    /// Write `bytes` at `offset` into the buffer's data region.
    pub fn write(buffer: Pubkey, authority: Pubkey, offset: u32, bytes: &[u8]) -> Instruction {
        let mut data = Vec::with_capacity(16 + bytes.len());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&offset.to_le_bytes());
        data.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        data.extend_from_slice(bytes);
        Instruction {
            program_id: LOADER_V3_ID,
            accounts: vec![AccountMeta::new(buffer, false), AccountMeta::new_readonly(authority, true)],
            data,
        }
    }

    /// Close the buffer, sending its lamports to `recipient`.
    pub fn close(buffer: Pubkey, recipient: Pubkey, authority: Pubkey) -> Instruction {
        Instruction {
            program_id: LOADER_V3_ID,
            accounts: vec![
                AccountMeta::new(buffer, false),
                AccountMeta::new(recipient, false),
                AccountMeta::new_readonly(authority, true),
            ],
            data: 5u32.to_le_bytes().to_vec(),
        }
    }
}

/// Compute-budget instructions.
pub mod compute_budget {
    use super::*;

    pub fn set_compute_unit_limit(units: u32) -> Instruction {
        let mut data = vec![2];
        data.extend_from_slice(&units.to_le_bytes());
        Instruction { program_id: COMPUTE_BUDGET_ID, accounts: vec![], data }
    }

    pub fn set_compute_unit_price(micro_lamports: u64) -> Instruction {
        let mut data = vec![3];
        data.extend_from_slice(&micro_lamports.to_le_bytes());
        Instruction { program_id: COMPUTE_BUDGET_ID, accounts: vec![], data }
    }

    /// A safe compute limit for `update` with `n` entries (measured at
    /// ~160 CU per entry; this leaves headroom).
    pub fn update_compute_units(n: usize) -> u32 {
        (40_000 + 250 * n as u64).min(1_400_000) as u32
    }
}
