//! The port that gathers the local catalog facts of a batch of offers.
//!
//! The comparison round reads up to [`LOCAL_FACTS_BATCH_MAX`] offers at a
//! time and asks the collector for the facts of all of them at once
//! (`docs/primescryer/DOMAIN-MODEL.md`, section 8, "Comparar", step 2). The
//! collector reads the upstream catalog in batches: its cost is a fixed number
//! of statements per batch, never one per offer (section 6, "Leituras do
//! upstream"). It reads and never writes.
//!
//! Any failure is a failure of the whole batch, and the round closes as
//! `failed` (section 8, step 5): a read that fails and facts that
//! [`LocalFacts::new`] refuses are both errors. The collector never answers
//! empty or partial facts in place of an error, because empty facts read as
//! `not_in_catalog` and a missing file reads as `missing`.

use std::fmt;

use async_trait::async_trait;

use super::compare::{CompareOffer, LocalFacts, LocalFactsError, OfferDecision};
use crate::AppError;

/// Most offers one batch may carry: the batch size of the comparison round.
pub const LOCAL_FACTS_BATCH_MAX: usize = 1_000;

/// The season or episode number of a [`LocalEpisode`](super::compare::LocalEpisode)
/// whose stored number is not a number.
///
/// The upstream stores season and episode numbers as text. Hydration writes
/// the decimal of an integer (`"1"`); an episode created by hand keeps the
/// number as given, trimmed, so it may be padded (`"01"`). The collector
/// reads a stored value as a number when it is that decimal with at most two
/// leading zeros (`"1"`, `"01"`, `"001"`); any other value, blank, signed,
/// spaced, padded further or not a number, is not a number. Such an episode
/// is never found by an offer's numbers, because no offer carries a negative
/// number, and it is listed only when an `accept` names it, with this value
/// in place of each number that is not a number. A number of the same
/// episode that is one is kept as read.
pub const UNNUMBERED_EPISODE: i64 = -1;

/// The target of an `accept` decision on an offer's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcceptedTarget<'a> {
    /// Decided title.
    pub title_id: &'a str,
    /// Decided episode of a series title.
    pub episode_id: Option<&'a str>,
}

/// One offer of the batch: the compared fields and, when the operator
/// accepted its key, the decided target, which the facts must include even
/// when nothing else finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalFactsRequest<'a> {
    /// The offer as the comparison reads it.
    pub offer: CompareOffer<'a>,
    /// Target of an `accept` decision.
    pub accepted: Option<AcceptedTarget<'a>>,
}

impl<'a> LocalFactsRequest<'a> {
    /// The request of an offer and the decision on its key. Only `accept`
    /// names a target; `reject` and `ignore` read the same facts as no
    /// decision.
    pub fn new(offer: CompareOffer<'a>, decision: Option<OfferDecision<'a>>) -> Self {
        let accepted = match decision {
            Some(OfferDecision::Accept {
                title_id,
                episode_id,
            }) => Some(AcceptedTarget {
                title_id,
                episode_id,
            }),
            Some(OfferDecision::Reject | OfferDecision::Ignore) | None => None,
        };
        Self { offer, accepted }
    }
}

/// Why the facts of a batch could not be gathered. The round closes as
/// `failed` on any of them.
#[derive(Debug)]
pub enum LocalFactsCollectError {
    /// The batch holds more than [`LOCAL_FACTS_BATCH_MAX`] offers.
    BatchTooLarge {
        /// Offers in the batch.
        offers: usize,
    },
    /// A read of the local catalog failed.
    Read(AppError),
    /// The facts read for one offer are inconsistent.
    Inconsistent {
        /// Position of the offer in the batch.
        offer: usize,
        /// What [`LocalFacts::new`] refused.
        error: LocalFactsError,
    },
}

impl fmt::Display for LocalFactsCollectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BatchTooLarge { offers } => write!(
                f,
                "a batch of {offers} offers exceeds the most the collector reads at once"
            ),
            Self::Read(error) => write!(f, "reading the local catalog failed: {error}"),
            Self::Inconsistent { offer, error } => write!(
                f,
                "the local facts of offer {offer} of the batch are inconsistent: {error}"
            ),
        }
    }
}

impl std::error::Error for LocalFactsCollectError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BatchTooLarge { .. } => None,
            Self::Read(error) => Some(error),
            Self::Inconsistent { error, .. } => Some(error),
        }
    }
}

impl From<AppError> for LocalFactsCollectError {
    fn from(error: AppError) -> Self {
        Self::Read(error)
    }
}

/// Gathers the local catalog facts of a batch of offers.
#[async_trait]
pub trait LocalFactsCollector: Send + Sync {
    /// One [`LocalFacts`] per request, in the order of `requests`. Reads the
    /// whole batch with a fixed number of statements, from one consistent
    /// view of the catalog. An episode number that is not a number reads as
    /// [`UNNUMBERED_EPISODE`].
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError>;
}
