//! PrimeScryer storage: the remote storage behind a library root, read only.
//!
//! This module holds the stable vocabulary of the area: the reason codes and
//! the domain types of the `ps_storage_*` tables. Nothing here touches the
//! database, the network, a clock or a file. The provider client, the ports
//! and the services that list a remote folder and compare it with the catalog
//! are built on top of it.
//!
//! The area only reads. It never creates, moves, renames or deletes a remote
//! object or a file of the library.

pub mod domain;
pub mod refusal;

pub use domain::{
    ConnectionStatus, DiscrepancyDecision, DiscrepancyKind, InventoryRun, InventoryRunStatus,
    InventoryTrigger, NameEncoding, RemoteObject, RemoteObjectKind, RootBinding,
    StorageAccessScope, StorageAuthKind, StorageConnection, StorageDiscrepancy, StorageFileLink,
    StorageProvider,
};
