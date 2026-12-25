//! When recorded numbering changes turn into recomputes.
//!
//! A comparison round runs once per snapshot and rule version, so an offer
//! compared before its title's episode or numbering bridge arrived would keep
//! its old verdict. The catalog store records every episode it creates and
//! every bridge it changes in the transaction that writes them, so a crash or
//! a cancelled pass loses none. Settling those changes asks for one
//! comparison of each source with an offer they can move and forgets them,
//! in one transaction; without changes it only reads.
//!
//! Work that writes many titles is a pass ([`NumberingPass`]). Passes nest and
//! overlap, and the changes are settled when the last open one finishes, so a
//! library scan asks each source once, not once per batch. What a pass left
//! behind, because it was dropped, the process stopped or the settling failed,
//! the job's next tick settles. The tick leaves open passes alone for up to
//! [`MAX_HELD`], so passes that always overlap cannot hold a recompute back
//! for good.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

use super::comparison_ports::CatalogComparisonRepository;
use crate::AppResult;

/// How long open passes may keep the job from settling recorded changes.
pub const MAX_HELD: Duration = Duration::from_hours(6);

/// The open passes, and since when at least one is.
#[derive(Debug, Default)]
struct OpenPasses {
    count: usize,
    held_since: Option<Instant>,
}

/// The passes of one runtime over the store that holds the changes.
pub struct CatalogNumberingPasses {
    comparisons: Arc<dyn CatalogComparisonRepository>,
    open: Mutex<OpenPasses>,
    /// One settling at a time.
    settling: tokio::sync::Mutex<()>,
}

/// An open pass. Dropping it closes it without settling anything.
#[must_use = "a pass is open only while it is held"]
pub struct NumberingPass(Arc<CatalogNumberingPasses>);

impl CatalogNumberingPasses {
    /// No open pass over `comparisons`.
    pub fn new(comparisons: Arc<dyn CatalogComparisonRepository>) -> Self {
        Self {
            comparisons,
            open: Mutex::default(),
            settling: tokio::sync::Mutex::new(()),
        }
    }

    /// Opens a pass.
    pub fn begin(self: &Arc<Self>) -> NumberingPass {
        let mut open = self.open_passes();
        open.count += 1;
        open.held_since.get_or_insert_with(Instant::now);
        drop(open);
        NumberingPass(self.clone())
    }

    /// Whether the job has changes to settle now. Reads only.
    pub async fn has_due(&self) -> AppResult<bool> {
        Ok(self.is_due() && self.comparisons.has_numbering_changes().await?)
    }

    /// Settles the changes unless an open pass still holds them, and answers
    /// the sources asked to compare again.
    pub async fn settle_due(&self) -> AppResult<Vec<String>> {
        if !self.is_due() {
            return Ok(Vec::new());
        }
        let settled = self.settle().await?;
        // Passes still open hold the next changes for another full period.
        if let Some(since) = &mut self.open_passes().held_since {
            *since = Instant::now();
        }
        Ok(settled)
    }

    async fn settle(&self) -> AppResult<Vec<String>> {
        let _settling = self.settling.lock().await;
        self.comparisons.settle_numbering_changes().await
    }

    fn is_due(&self) -> bool {
        self.open_passes()
            .held_since
            .is_none_or(|since| since.elapsed() >= MAX_HELD)
    }

    fn open_passes(&self) -> MutexGuard<'_, OpenPasses> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl NumberingPass {
    /// Closes the pass and, when it was the last one open, settles the
    /// recorded changes. Answers the sources asked to compare again.
    pub async fn finish(self) -> AppResult<Vec<String>> {
        let passes = self.0.clone();
        drop(self);
        if passes.open_passes().count > 0 {
            return Ok(Vec::new());
        }
        passes.settle().await
    }
}

impl Drop for NumberingPass {
    fn drop(&mut self) {
        let mut open = self.0.open_passes();
        open.count = open.count.saturating_sub(1);
        if open.count == 0 {
            open.held_since = None;
        }
    }
}
