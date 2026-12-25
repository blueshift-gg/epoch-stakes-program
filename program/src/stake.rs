//! Thin wrappers over the `sol_get_epoch_stake` syscall.

#[cfg(target_os = "solana")]
#[inline(always)]
fn epoch_stake(vote: *const u8) -> u64 {
    unsafe { pinocchio::syscalls::sol_get_epoch_stake(vote) }
}

#[cfg(not(target_os = "solana"))]
fn epoch_stake(_vote: *const u8) -> u64 {
    unimplemented!("sol_get_epoch_stake is only available onchain")
}

/// Total cluster stake for the current epoch.
#[inline(always)]
pub fn total_epoch_stake() -> u64 {
    epoch_stake(core::ptr::null())
}

/// Stake delegated to `vote` for the current epoch (0 if none).
#[inline(always)]
pub fn vote_epoch_stake(vote: &[u8; 32]) -> u64 {
    epoch_stake(vote.as_ptr())
}
