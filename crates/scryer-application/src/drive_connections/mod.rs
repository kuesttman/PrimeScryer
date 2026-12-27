//! Google Drive connections: the accounts an administrator connects and the
//! folders the instance may work in. Read only.

pub mod domain;
mod oauth;
pub mod ports;
pub mod refusal;
mod service;
#[cfg(test)]
mod tests;

pub use domain::{
    AccountTest, DriveAbilities, DriveAccount, DriveAccountKind, DriveCredential, DriveFolder,
    DriveFolders, DriveRoot, KeyUploadOutcome, MAX_ACCOUNTS, MAX_ROOTS, OAuthStart, SealedSecret, SecretText,
    SharedDriveSummary, SharedDrives,
};
pub use service::DriveConnections;
