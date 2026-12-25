use {codama_macros::CodamaErrors, pinocchio::error::ProgramError};

/// Custom program errors, returned as `ProgramError::Custom(code)`.
#[derive(CodamaErrors, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Error {
    #[codama(error(code = 0, message = "Stake set is already up to date for this epoch"))]
    AlreadyUpdated = 0,
    #[codama(error(
        code = 1,
        message = "Address list is empty, too long, or not a multiple of 32 bytes"
    ))]
    InvalidAddressList = 1,
    #[codama(error(code = 2, message = "Address has zero stake in the current epoch"))]
    ZeroStake = 2,
    #[codama(error(
        code = 3,
        message = "Entries are not strictly ordered by (stake desc, address asc)"
    ))]
    InvalidOrder = 3,
    #[codama(error(
        code = 4,
        message = "Sum of entry stakes does not equal the cluster total"
    ))]
    StakeMismatch = 4,
    #[codama(error(code = 5, message = "State account is too small; call grow"))]
    AccountTooSmall = 5,
    #[codama(error(
        code = 6,
        message = "Account does not have the expected address, owner or flags"
    ))]
    InvalidAccount = 6,
}

impl From<Error> for ProgramError {
    fn from(e: Error) -> Self {
        ProgramError::Custom(e as u32)
    }
}
