//! Read-only Google Drive v3 client for service and Google accounts.
//!
//! Every call here reads. There is deliberately no method that creates, moves,
//! renames, trashes or deletes anything.

mod access;
mod client;
mod credential;
mod error;
mod model;
mod oauth;
mod resolve;
mod runtime;

#[cfg(test)]
mod tests;

pub use access::{AccessReport, AccessWarning};
pub use client::{DriveClient, DriveClientConfig, DriveScope};
pub use credential::{SecretKeyFile, ServiceAccountCredential};
pub use error::{DriveError, codes};
pub use model::{
    DriveCapabilities, DriveItem, DriveItemKind, FolderPage, ItemCapabilities, SharedDrive,
    SharedDrivePage,
};
pub use oauth::{
    Authorization as OAuthAuthorization, ConnectedAccount as OAuthConnectedAccount, OAuthClient,
};
pub use resolve::PathResolver;
