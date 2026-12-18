//! Pure, streaming M3U/M3U8 catalog playlist parser.
//!
//! The crate turns bytes into entries and nothing else: no network, database,
//! async runtime or clock. It reads through [`std::io::BufRead`], keeps memory
//! proportional to one entry, and treats every input as untrusted: a bad line is
//! counted and skipped, never a panic.
//!
//! ```
//! use primescryer_m3u::{ContentKind, M3uItem, M3uParser};
//!
//! let playlist = concat!(
//!     "#EXTM3U\n",
//!     "#EXTINF:-1 tvg-id=\"c1\" group-title=\"Movies\",Fake Film (2001)\n",
//!     "https://example.invalid/movie/u/p/42.mkv\n",
//! );
//! let mut parser = M3uParser::new(playlist.as_bytes());
//! let mut found = Vec::new();
//! for item in &mut parser {
//!     if let M3uItem::Entry(entry) = item.expect("an in-memory read cannot fail") {
//!         found.push((
//!             entry.title.clone(),
//!             entry.title_info.clean.clone(),
//!             entry.title_info.year,
//!             entry.classification.kind,
//!         ));
//!     }
//! }
//! assert_eq!(
//!     found,
//!     [(
//!         "Fake Film (2001)".to_owned(),
//!         "Fake Film".to_owned(),
//!         Some(2001),
//!         ContentKind::Movie
//!     )]
//! );
//! assert_eq!(parser.stats().entries_accepted, 1);
//! assert!(parser.stats().is_balanced());
//! ```
//!
//! Stream URLs usually carry credentials, so they live in [`SecretUrl`]: `Debug`
//! and `Display` print a redacted form, and [`SecretUrl::expose_raw`] is the one
//! explicit way to the raw text. [`SecretUrl::facts`] gives the scheme, host,
//! port and path layout without any secret. Each entry also carries a cleaned
//! title and a [`Classification`] that names the rule that decided it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod attrs;
mod classify;
mod entry;
mod error;
mod limits;
mod parser;
mod reader;
mod stats;
mod title;
mod url;

#[cfg(test)]
mod tests;

pub use classify::{
    Classification, ClassificationReason, ContentKind, GROUP_WORDS, LIVE_EXTENSIONS,
    MOVIE_EXTENSIONS, classify,
};
pub use entry::{M3uEntry, M3uHeader, M3uItem, RequestHints};
pub use error::M3uError;
pub use limits::{M3uLimits, MAX_ATTRIBUTES_HARD_CAP};
pub use parser::M3uParser;
pub use stats::{M3uStats, RejectReason, Rejection};
pub use title::{TitleInfo, parse_title};
pub use url::{SecretUrl, SegmentedFormat, UrlFacts, UrlFormat, XtreamKind};
