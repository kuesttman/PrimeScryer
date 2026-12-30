//! Google Drive v3 metadata client and a separate, root-scoped writer.

mod access;
mod client;
mod credential;
mod error;
mod model;
mod oauth;
mod proof;
mod resolve;
mod runtime;

#[cfg(test)]
mod tests;

pub use access::{AccessReport, AccessWarning};
pub use client::write::{
    DriveMoveDispatch, DriveMoveInspection, DriveWrite, DriveWriteDestination, DriveWriteOutcome,
    DriveWriteParent, DriveWriteRoot, DriveWriteSnapshot, DriveWriter, PreparedDriveMove,
};
pub use client::{
    DriveClient, DriveClientConfig, DriveReadBudget, DriveScope, MAX_CONCURRENT_READS_PER_ACCOUNT,
};
pub use credential::{SecretKeyFile, ServiceAccountCredential};
pub use error::{DriveError, codes, write_codes};
pub use model::{
    DriveCapabilities, DriveItem, DriveItemKind, FolderPage, ItemCapabilities, SharedDrive,
    SharedDrivePage,
};
pub use oauth::{
    Authorization as OAuthAuthorization, ConnectedAccount as OAuthConnectedAccount, OAuthClient,
    OAuthScope,
};
pub use proof::{ProofReads, measure_proof_phase};
pub use resolve::PathResolver;
