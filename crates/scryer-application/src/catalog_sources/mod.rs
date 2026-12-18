//! PrimeScryer catalog sources: M3U lists read into snapshots of offers.
//!
//! This module holds the pure core of the area: the reason codes, the domain
//! types of the `ps_catalog_*` tables with their write-boundary validation,
//! the normalized offer built from a parser entry, the offer key and snapshot
//! fingerprint, and the credential sanitizer. Nothing here touches the
//! database, the network or a clock. The source of truth is
//! `docs/primescryer/DOMAIN-MODEL.md`.

pub mod refusal;

pub use refusal::CatalogRefusal;
