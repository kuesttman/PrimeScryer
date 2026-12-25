//! What a hydration pass changed in the numbering the comparison reads:
//! episodes it created and numbering bridges it replaced or cleared.
//!
//! A comparison round runs once per snapshot and rule version, so an offer
//! compared before its title's episode or bridge arrived would keep its old
//! verdict. A pass records its changes here in memory and, once it ends, asks
//! [`CatalogComparisonService::recompute_affected`] for the sources with an
//! offer those changes can move. A pass that changed nothing leaves this
//! empty, and nothing is read or written for it.
//!
//! [`CatalogComparisonService::recompute_affected`]: super::comparison_service::CatalogComparisonService::recompute_affected

use std::collections::{BTreeMap, BTreeSet};

/// The numbering changes of one title.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleNumberingChange {
    /// Season and episode of every episode created.
    pub created_episodes: BTreeSet<(i64, i64)>,
    /// The stored numbering bridge was written, replaced or cleared.
    pub bridge_changed: bool,
}

/// The numbering changes of a hydration pass, by title id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogNumberingChanges {
    titles: BTreeMap<String, TitleNumberingChange>,
}

impl CatalogNumberingChanges {
    /// Records the episodes created for a title; none records nothing.
    pub fn episodes_created(
        &mut self,
        title_id: &str,
        episodes: impl IntoIterator<Item = (i64, i64)>,
    ) {
        let mut episodes = episodes.into_iter().peekable();
        if episodes.peek().is_some() {
            self.title(title_id).created_episodes.extend(episodes);
        }
    }

    /// Records that the title's stored bridge changed.
    pub fn bridge_changed(&mut self, title_id: &str) {
        self.title(title_id).bridge_changed = true;
    }

    /// Whether the pass changed nothing the comparison reads.
    pub fn is_empty(&self) -> bool {
        self.titles.is_empty()
    }

    /// The changes, by title id.
    pub fn titles(&self) -> &BTreeMap<String, TitleNumberingChange> {
        &self.titles
    }

    fn title(&mut self, title_id: &str) -> &mut TitleNumberingChange {
        self.titles.entry(title_id.to_owned()).or_default()
    }
}
