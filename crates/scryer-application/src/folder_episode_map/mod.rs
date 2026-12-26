//! Folder identification: the whole file-to-episode map of one season or
//! anime folder, decided by the set instead of one file at a time.
//!
//! The library follows the catalog's numbering; releases follow another
//! provider's seasons, an absolute count, or one season per cour. A file read
//! alone can only be taken literally. Read with its neighbours, a folder shows
//! which numbering it was written in: fifteen files labelled season two that
//! fill exactly the second stretch of a single catalog season, thirteen files
//! against twelve episodes and one special, two versions of every episode.
//!
//! This module only proposes. It never links, moves or renames a file, and
//! every placement names the evidence it rests on; anything short of that is a
//! refusal with a stable reason. `engine` is the pure decision, `evidence`
//! turns a parsed file name into what the engine reads, `names` reads the
//! words around a title in a file name and in the folders above it, `assemble`
//! builds the engine's input in one pass from what a scan already holds, and
//! `reasons` holds the names the engine answers with.

mod assemble;
mod engine;
mod evidence;
mod names;
pub mod reasons;

pub use assemble::{FolderFile, propose_title_folder_episode_map};
pub use engine::{
    AIR_TOLERANCE_DAYS, Alternative, BlockReading, BlockSummary, BridgeReading, COUR_GAP_DAYS,
    CatalogEpisodeEntry, EpisodeRef, FileProposal, FolderEpisodeMap, FolderEpisodeMapInput,
    FolderFileEvidence, FolderFileKind, FolderSummary, Reading, ReasonCount, SeasonCoverage,
    VersionGroup, propose_folder_episode_map,
};
pub use evidence::{FileFacts, file_evidence_from_parse, file_title};
pub use names::{
    FolderChains, FolderFacts, FolderHints, Holds, KnownTitleNames, NameReading, Named,
    read_folder, title_key,
};

#[cfg(test)]
mod assemble_tests;
#[cfg(test)]
mod engine_tests;
