use scryer_application::AppResult;
use scryer_application::catalog_sources::CatalogNumberingChanges;

use super::CatalogSourceStore;

pub(super) const TITLES_PER_STATEMENT: usize = 500;

pub(super) fn affected_sql(_postgres: bool) -> String {
    "SELECT CAST({} AS TEXT) AS a, CAST({} AS TEXT) AS b".to_owned()
}

impl CatalogSourceStore {
    pub(super) async fn affected_by_numbering(
        &self,
        _changes: &CatalogNumberingChanges,
    ) -> AppResult<Vec<String>> {
        Ok(Vec::new())
    }
}
