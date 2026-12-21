use crate::MigrationMode;
use crate::error_reasons::DATASTORE_MAINTENANCE_INDEX_MISSING;
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, StoreDatastore};
use scryer_application::AppResult;

pub(crate) struct MaintenanceIndex {
    // These definitions apply identically to SQLite and PostgreSQL.
    pub(crate) table: &'static str,
    pub(crate) name: &'static str,
    columns: &'static str,
    predicate: Option<&'static str>,
}

pub(crate) const INDEXES: &[MaintenanceIndex] = &[
    MaintenanceIndex {
        table: "indexer_search_candidate_sources",
        name: "ps_idx_search_candidate_sources_seen_at",
        columns: "first_seen_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "indexer_search_runs",
        name: "ps_idx_search_runs_created_at",
        columns: "created_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "indexer_search_listing_runs",
        name: "ps_idx_search_listing_runs_created_at",
        columns: "created_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "indexer_search_listing_readers",
        name: "ps_idx_search_listing_readers_observed_at",
        columns: "observed_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "indexer_search_listings",
        name: "ps_idx_search_listings_advanced_at",
        columns: "advanced_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "lifecycle_claims",
        name: "ps_idx_lifecycle_claims_active_expiry",
        columns: "state, expires_at",
        predicate: None,
    },
    MaintenanceIndex {
        table: "lifecycle_claims",
        name: "ps_idx_lifecycle_claims_sweep",
        columns: "state, created_at, id",
        predicate: None,
    },
    MaintenanceIndex {
        table: "lifecycle_claims",
        name: "ps_idx_lifecycle_claims_live_sweep",
        columns: "created_at, id",
        predicate: Some("state IN ('dormant', 'active')"),
    },
];

impl MaintenanceIndex {
    pub(crate) fn ddl(&self) -> String {
        let mut ddl = format!(
            "CREATE INDEX IF NOT EXISTS {} ON {} ({})",
            self.name, self.table, self.columns
        );
        if let Some(predicate) = self.predicate {
            ddl.push_str(" WHERE ");
            ddl.push_str(predicate);
        }
        ddl
    }
}

pub(crate) async fn reconcile(db: &StoreDatastore, mode: MigrationMode) -> AppResult<()> {
    if matches!(mode, MigrationMode::Apply) {
        let postgres = matches!(db, StoreDatastore::Postgres { .. });
        return SqlRuntime::run_in_transaction(db, "reconcile_maintenance_indexes", move |tx| {
            Box::pin(async move {
                if postgres {
                    // Concurrent boots can otherwise race inside CREATE INDEX IF NOT EXISTS.
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "SELECT pg_advisory_xact_lock(7362645985423041)",
                        &[],
                    )
                    .await?;
                }
                for index in INDEXES {
                    SqlRuntime::execute(SqlExec::Tx(tx), &index.ddl(), &[]).await?;
                }
                Ok(())
            })
        })
        .await;
    }

    for index in INDEXES {
        if !index_exists(db, index).await? {
            tracing::warn!(
                reason = DATASTORE_MAINTENANCE_INDEX_MISSING,
                index = index.name,
                "optional maintenance index is missing",
            );
        }
    }
    Ok(())
}

pub(crate) async fn index_exists(db: &StoreDatastore, index: &MaintenanceIndex) -> AppResult<bool> {
    let query = match db {
        StoreDatastore::Sqlite { .. } => {
            "SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = {} AND tbl_name = {}"
        }
        StoreDatastore::Postgres { .. } => {
            "SELECT 1 FROM pg_indexes WHERE schemaname = current_schema()
                AND indexname = {} AND tablename = {}"
        }
    };
    Ok(SqlRuntime::fetch_optional(
        db.read_exec(),
        query,
        &[
            SqlArg::Text(index.name.into()),
            SqlArg::Text(index.table.into()),
        ],
    )
    .await?
    .is_some())
}
