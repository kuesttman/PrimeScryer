//! Store tests, every scenario on SQLite and on PostgreSQL.
//!
//! The schema comes from the fork's migration track, applied by its public
//! runner (`ps_migrations`) on a fresh database: an in-memory SQLite database,
//! or an isolated schema of the PostgreSQL test database named by
//! `SCRYER_TEST_POSTGRES_URL`. Without that URL the PostgreSQL half returns
//! early. The catalog tables reference no upstream table, so the upstream
//! catalog is not replayed. Every value is synthetic, and the clock is a fixed
//! instant passed to the store.

use chrono::{DateTime, TimeDelta, Utc};
use primescryer_m3u::M3uParser;
use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonRepository, ComparisonBatchWrite, ComparisonOffer,
    ComparisonRound, RoundStart,
};
use scryer_application::catalog_sources::ports::{
    ActivationOutcome, CatalogSnapshotSyncRepository, CatalogSourceRepository, ClaimOutcome,
    ClaimedSnapshot, EncryptedSourceUrl, NewCatalogSource, SnapshotActivation, SnapshotClaim,
    SnapshotCounts,
};
use scryer_application::catalog_sources::{
    CATALOG_COMPARE_V3, CatalogMatch, CatalogOfferWrite, CatalogSource, MatchCandidate,
    MatchOutcome, MatchVerdict, NetworkPolicy, RejectionCounts, SnapshotBuilder, SourceAdapter,
    SourceName, SourceOrigin, SyncInterval, SyncTrigger, refusal,
};
use scryer_domain::MediaFacet;
use scryer_infrastructure_datastore::MigrationMode;
use scryer_infrastructure_datastore::ps_migrations;

use super::{CatalogSourceStore, time_arg};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, StoreDatastore};

/// Runs each named scenario, `async fn name(harness: &Harness)` of the
/// calling module, once per engine.
macro_rules! on_both_engines {
    ($($scenario:ident),+ $(,)?) => {$(
        mod $scenario {
            #[tokio::test]
            async fn sqlite() {
                let harness = super::Harness::sqlite().await;
                super::$scenario(&harness).await;
            }

            #[tokio::test]
            async fn postgres() {
                let Some(harness) = super::Harness::postgres(stringify!($scenario)).await else {
                    return;
                };
                super::$scenario(&harness).await;
                harness.finish().await;
            }
        }
    )+};
}

/// [`on_both_engines`] over a database that also holds the upstream
/// catalog tables (`titles`, `episodes`, ...), replayed from the source
/// migration catalog before the fork's track.
macro_rules! on_both_engines_with_catalog {
    ($($scenario:ident),+ $(,)?) => {$(
        mod $scenario {
            #[tokio::test]
            async fn sqlite() {
                let harness = super::Harness::sqlite_with_catalog().await;
                super::$scenario(&harness).await;
            }

            #[tokio::test]
            async fn postgres() {
                let Some(harness) =
                    super::Harness::postgres_with_catalog(stringify!($scenario)).await
                else {
                    return;
                };
                super::$scenario(&harness).await;
                harness.finish().await;
            }
        }
    )+};
}

pub(crate) use on_both_engines_with_catalog;

mod comparison;
mod comparison_services;
mod decisions;
mod download_service;
mod index_source;
mod prune;
mod reads;
mod review_reads;
mod services;
mod sources;
mod sync;

/// One fresh database with the catalog tables, and the store over it.
pub(crate) struct Harness {
    pub(super) store: CatalogSourceStore,
    pub(crate) datastore: StoreDatastore,
    scratch: Option<(sqlx::PgPool, String)>,
}

impl Harness {
    pub(super) async fn sqlite() -> Self {
        Self::sqlite_with(false).await
    }

    pub(crate) async fn sqlite_with_catalog() -> Self {
        Self::sqlite_with(true).await
    }

    async fn sqlite_with(upstream_catalog: bool) -> Self {
        // One connection that never expires: the database lives in it.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .min_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .test_before_acquire(false)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory SQLite opens");
        if upstream_catalog {
            scryer_infrastructure_datastore::migrations::replay_source_catalog_for_fresh_install(
                &pool, None, true,
            )
            .await
            .expect("the upstream catalog applies");
        }
        ps_migrations::sqlite::run_ps_migrations(&pool, MigrationMode::Apply)
            .await
            .expect("the fork's migration track applies");
        let datastore =
            StoreDatastore::sqlite(pool, std::sync::Arc::new(tokio::sync::Mutex::new(())));
        Self {
            store: CatalogSourceStore::new(datastore.clone()),
            datastore,
            scratch: None,
        }
    }

    pub(super) async fn postgres(test: &str) -> Option<Self> {
        Self::postgres_with(test, false).await
    }

    pub(crate) async fn postgres_with_catalog(test: &str) -> Option<Self> {
        Self::postgres_with(test, true).await
    }

    async fn postgres_with(test: &str, upstream_catalog: bool) -> Option<Self> {
        let Some(url) = std::env::var("SCRYER_TEST_POSTGRES_URL")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        else {
            eprintln!(
                "skipped {test}: SCRYER_TEST_POSTGRES_URL must name an isolated test database"
            );
            return None;
        };
        let admin = sqlx::PgPool::connect(&url)
            .await
            .expect("connect to the PostgreSQL test database");
        let schema = format!("ps_store_{}", uuid::Uuid::new_v4().simple());
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
            .execute(&admin)
            .await
            .expect("create the test schema");
        let options: sqlx::postgres::PgConnectOptions = url.parse().expect("PostgreSQL test URL");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(4)
            .connect_with(options.options([("search_path", schema.as_str())]))
            .await
            .expect("connect to the test schema");
        if upstream_catalog {
            scryer_infrastructure_datastore::postgres::replay_source_catalog_for_fresh_install(
                &pool, None,
            )
            .await
            .expect("the upstream catalog applies");
        }
        ps_migrations::postgres::run_ps_migrations(&pool, MigrationMode::Apply)
            .await
            .expect("the fork's migration track applies");
        let datastore = StoreDatastore::Postgres { pool };
        Some(Self {
            store: CatalogSourceStore::new(datastore.clone()),
            datastore,
            scratch: Some((admin, schema)),
        })
    }

    pub(crate) async fn finish(self) {
        if let StoreDatastore::Postgres { pool } = &self.datastore {
            pool.close().await;
        }
        if let Some((admin, schema)) = self.scratch {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
                .execute(&admin)
                .await
                .expect("drop the test schema");
        }
    }

    pub(crate) fn postgres_engine(&self) -> bool {
        matches!(self.datastore, StoreDatastore::Postgres { .. })
    }

    /// A timestamp bound the way the store binds it.
    pub(super) fn at(&self, value: DateTime<Utc>) -> SqlArg {
        time_arg(self.postgres_engine(), value)
    }

    /// Runs one write outside the store, for seeding.
    pub(crate) async fn exec(&self, sql: &str, args: Vec<SqlArg>) -> u64 {
        SqlRuntime::execute_write(&self.datastore, "catalog_store_test_seed", sql, args)
            .await
            .expect("the seed statement runs")
    }

    /// Reads rows outside the store, for assertions.
    pub(crate) async fn rows(&self, sql: &str, args: &[SqlArg]) -> Vec<SqlRow> {
        SqlRuntime::fetch_all(self.datastore.read_exec(), sql, args)
            .await
            .expect("the read runs")
    }

    /// `SELECT COUNT(*) AS n ...` as a number.
    pub(crate) async fn count(&self, sql: &str, args: &[SqlArg]) -> i64 {
        let rows = self.rows(sql, args).await;
        rows.first().expect("one row").i64("n").expect("a count")
    }

    /// The execution plan of `sql`, one line per step. SQLite gives its
    /// `EXPLAIN QUERY PLAN`; PostgreSQL its `EXPLAIN` with sequential scans
    /// turned off for the transaction, so an index in the plan proves that
    /// index can serve the query.
    pub(crate) async fn plan(&self, sql: &str, args: Vec<SqlArg>) -> Vec<String> {
        if self.postgres_engine() {
            let sql = format!("EXPLAIN {sql}");
            SqlRuntime::run_in_transaction(&self.datastore, "catalog_store_test_plan", move |tx| {
                let sql = sql.clone();
                let args = args.clone();
                Box::pin(async move {
                    SqlRuntime::execute(SqlExec::Tx(tx), "SET LOCAL enable_seqscan = off", &[])
                        .await?;
                    let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
                    rows.iter().map(|row| row.text("QUERY PLAN")).collect()
                })
            })
            .await
            .expect("the plan reads")
        } else {
            self.rows(&format!("EXPLAIN QUERY PLAN {sql}"), &args)
                .await
                .iter()
                .map(|row| row.text("detail").expect("a plan step"))
                .collect()
        }
    }

    /// The name the engine gave the index of the table constraint
    /// `UNIQUE (columns)`.
    pub(super) async fn unique_index(&self, table: &str, columns: &[&str]) -> String {
        let rows = if self.postgres_engine() {
            // Catalog rows only: `pg_indexes` calls `pg_get_indexdef`, which
            // opens every index it lists and fails when another test drops
            // its schema at the same moment.
            self.rows(
                "SELECT idx.relname::text AS name
                   FROM pg_index AS info
                   JOIN pg_class AS idx ON idx.oid = info.indexrelid
                   JOIN pg_class AS tbl ON tbl.oid = info.indrelid
                   JOIN pg_namespace AS ns ON ns.oid = tbl.relnamespace
                  WHERE ns.nspname = current_schema() AND tbl.relname = {}
                    AND EXISTS (SELECT 1 FROM pg_constraint AS con
                                 WHERE con.conindid = info.indexrelid AND con.contype = 'u')
                    AND (SELECT string_agg(att.attname::text, ',' ORDER BY cols.ord)
                           FROM unnest(info.indkey::int2[]) WITH ORDINALITY AS cols (attnum, ord)
                           JOIN pg_attribute AS att
                             ON att.attrelid = tbl.oid AND att.attnum = cols.attnum) = {}",
                &[
                    SqlArg::Text(table.to_owned()),
                    SqlArg::Text(columns.join(",")),
                ],
            )
            .await
        } else {
            self.rows(
                "SELECT list.name AS name FROM pragma_index_list({}) AS list
                  WHERE list.origin = 'u'
                    AND (SELECT group_concat(info.name, ',')
                           FROM (SELECT name FROM pragma_index_info(list.name) ORDER BY seqno)
                                AS info) = {}",
                &[
                    SqlArg::Text(table.to_owned()),
                    SqlArg::Text(columns.join(",")),
                ],
            )
            .await
        };
        assert_eq!(rows.len(), 1, "one index serves the constraint");
        rows.first()
            .expect("the index")
            .text("name")
            .expect("its name")
    }

    /// The name the engine gave the index of the table's primary key.
    pub(super) async fn primary_key_index(&self, table: &str) -> String {
        let rows = if self.postgres_engine() {
            self.rows(
                "SELECT idx.relname::text AS name
                   FROM pg_index AS info
                   JOIN pg_class AS idx ON idx.oid = info.indexrelid
                   JOIN pg_class AS tbl ON tbl.oid = info.indrelid
                   JOIN pg_namespace AS ns ON ns.oid = tbl.relnamespace
                  WHERE info.indisprimary AND tbl.relname = {}
                    AND ns.nspname = current_schema()",
                &[SqlArg::Text(table.to_owned())],
            )
            .await
        } else {
            self.rows(
                "SELECT list.name AS name FROM pragma_index_list({}) AS list
                  WHERE list.origin = 'pk'",
                &[SqlArg::Text(table.to_owned())],
            )
            .await
        };
        assert_eq!(rows.len(), 1, "one index serves the primary key");
        rows.first()
            .expect("the index")
            .text("name")
            .expect("its name")
    }

    /// Creates a URL source named `name`, enabled, never synced.
    pub(super) async fn source(&self, id: &str, name: &str) -> CatalogSource {
        self.store
            .create_source(new_source(id, name), now())
            .await
            .expect("the source is created")
    }

    /// Claims a snapshot of the source.
    pub(super) async fn claim(
        &self,
        source_id: &str,
        snapshot_id: &str,
        trigger: SyncTrigger,
    ) -> ClaimOutcome {
        self.store
            .claim_snapshot(
                SnapshotClaim {
                    source_id: source_id.to_owned(),
                    snapshot_id: snapshot_id.to_owned(),
                    trigger,
                },
                now(),
            )
            .await
            .expect("the claim runs")
    }

    /// Claims a manual snapshot of the source, which must be free to build.
    pub(super) async fn claimed(&self, source_id: &str, snapshot_id: &str) -> ClaimedSnapshot {
        match self
            .claim(source_id, snapshot_id, SyncTrigger::Manual)
            .await
        {
            ClaimOutcome::Claimed(claimed) => claimed,
            other => panic!("expected a claimed snapshot, got {other:?}"),
        }
    }

    /// Inserts a snapshot row directly, in `status`.
    pub(super) async fn seed_snapshot(
        &self,
        source_id: &str,
        snapshot_id: &str,
        generation: i64,
        status: &str,
    ) {
        let reason = (status == "failed").then(|| "CATALOG_SOURCE_FETCH_FAILED".to_owned());
        self.exec(
            "INSERT INTO ps_catalog_source_snapshots (id, source_id, generation, trigger_source,
                 status, failure_reason, url_revision, started_at)
             VALUES ({}, {}, {}, 'manual', {}, {}, 0, {})",
            vec![
                SqlArg::Text(snapshot_id.to_owned()),
                SqlArg::Text(source_id.to_owned()),
                SqlArg::I64(generation),
                SqlArg::Text(status.to_owned()),
                SqlArg::OptText(reason),
                self.at(now()),
            ],
        )
        .await;
        self.exec(
            "UPDATE ps_catalog_sources SET last_generation = {} WHERE id = {} AND last_generation < {}",
            vec![
                SqlArg::I64(generation),
                SqlArg::Text(source_id.to_owned()),
                SqlArg::I64(generation),
            ],
        )
        .await;
    }

    /// Inserts a review decision directly.
    pub(super) async fn seed_decision(&self, source_id: &str, offer_key: &str) {
        self.exec(
            "INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version, decision,
                 offer_title, decided_by_user_id, decided_at)
             VALUES ({}, {}, 1, 'ignore', 'fixture title', 'user', {})",
            vec![
                SqlArg::Text(source_id.to_owned()),
                SqlArg::Text(offer_key.to_owned()),
                self.at(now()),
            ],
        )
        .await;
    }

    /// The status of each snapshot of the source, by generation.
    pub(super) async fn statuses(&self, source_id: &str) -> Vec<(i64, String)> {
        self.rows(
            "SELECT generation, status FROM ps_catalog_source_snapshots
              WHERE source_id = {} ORDER BY generation",
            &[SqlArg::Text(source_id.to_owned())],
        )
        .await
        .iter()
        .map(|row| {
            (
                row.i64("generation").expect("generation"),
                row.text("status").expect("status"),
            )
        })
        .collect()
    }
}

/// Builds and activates a snapshot of `source_id` with one film offer per
/// title, in that order.
pub(super) async fn activated_with(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
    titles: &[&str],
) {
    harness.claimed(source_id, snapshot_id).await;
    let titles: Vec<String> = titles.iter().map(|title| (*title).to_owned()).collect();
    harness
        .store
        .write_offer_batch(source_id, snapshot_id, offer_writes_of(&titles))
        .await
        .expect("the batch is written");
    let accepted = i64::try_from(titles.len()).expect("small");
    let outcome = harness
        .store
        .activate_snapshot(
            SnapshotActivation {
                source_id: source_id.to_owned(),
                snapshot_id: snapshot_id.to_owned(),
                counts: counts(accepted),
                key_fingerprint: key('f'),
            },
            now(),
        )
        .await
        .expect("the activation runs");
    assert!(matches!(outcome, ActivationOutcome::Activated { .. }));
}

/// Starts a new comparison round of the snapshot, which must be pending.
pub(super) async fn started_round(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
) -> ComparisonRound {
    match harness
        .store
        .start_comparison_round(source_id, snapshot_id)
        .await
        .expect("the round starts")
    {
        RoundStart::Started(round) => round,
        other => panic!("expected a new round, got {other:?}"),
    }
}

/// A synthetic comparison row of `offer` for round `run`: a target with the
/// facet for a verdict that has one, the review queue for `uncertain`, the
/// plan for `missing` and `version_differs`.
pub(super) fn comparison_row(
    offer: &ComparisonOffer,
    run: i64,
    verdict: MatchVerdict,
    facet: MediaFacet,
) -> CatalogMatch {
    let target = !matches!(
        verdict,
        MatchVerdict::NotInCatalog | MatchVerdict::Uncertain
    );
    let outcome = MatchOutcome {
        verdict,
        reason_code: (verdict == MatchVerdict::Uncertain).then_some(refusal::COMPARE_AMBIGUOUS),
        confidence: if target { 95 } else { 0 },
        target_title_id: target.then(|| format!("title-{}", offer.ordinal)),
        target_episode_id: None,
        target_facet: target.then_some(facet),
        candidates: if verdict == MatchVerdict::Uncertain {
            vec![MatchCandidate {
                title_id: format!("title-{}", offer.ordinal),
                score: 80,
                reason: refusal::EVIDENCE_TITLE_YEAR_MISSING.to_owned(),
            }]
        } else {
            Vec::new()
        },
        decision: None,
        in_plan: matches!(
            verdict,
            MatchVerdict::Missing | MatchVerdict::VersionDiffers
        ),
        in_review: verdict == MatchVerdict::Uncertain,
    };
    offer
        .match_row(outcome, run, &CATALOG_COMPARE_V3, now())
        .expect("a valid comparison row")
}

/// Writes one row per offer, with the verdict `verdict` gives it, as the
/// batch of `round` that ends at the last offer.
pub(super) async fn write_rows(
    harness: &Harness,
    round: &ComparisonRound,
    offers: &[ComparisonOffer],
    verdict: impl Fn(&ComparisonOffer) -> MatchVerdict,
) -> BatchWriteOutcome {
    let rows = offers
        .iter()
        .map(|offer| comparison_row(offer, round.run, verdict(offer), MediaFacet::Movie))
        .collect();
    harness
        .store
        .write_comparison_batch(ComparisonBatchWrite {
            round: round.clone(),
            last_ordinal: offers.last().expect("a batch has offers").ordinal,
            rows,
        })
        .await
        .expect("the batch write runs")
}

/// Runs a whole round of the snapshot, one batch, every offer with the
/// verdict `verdict` gives it, and completes it. Returns the round.
pub(super) async fn compared(
    harness: &Harness,
    source_id: &str,
    snapshot_id: &str,
    verdict: impl Fn(&ComparisonOffer) -> MatchVerdict,
) -> ComparisonRound {
    let round = started_round(harness, source_id, snapshot_id).await;
    let batch = harness
        .store
        .read_comparison_batch(&round)
        .await
        .expect("the batch reads");
    let round = match write_rows(harness, &round, &batch.offers, verdict).await {
        BatchWriteOutcome::Written(round) => round,
        BatchWriteOutcome::RoundEnded => panic!("the round ended"),
    };
    harness
        .store
        .complete_comparison_round(&round, &CATALOG_COMPARE_V3, now())
        .await
        .expect("the round completes");
    round
}

/// The fixed instant every test runs at.
pub(super) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_767_225_600, 0).expect("a valid instant")
}

/// `now()` plus `seconds`.
pub(super) fn later(seconds: i64) -> DateTime<Utc> {
    now() + TimeDelta::seconds(seconds)
}

/// A URL source with a synthetic encrypted URL.
pub(super) fn new_source(id: &str, name: &str) -> NewCatalogSource {
    NewCatalogSource {
        id: id.to_owned(),
        name: SourceName::parse(name).expect("a valid name"),
        adapter: SourceAdapter::M3u,
        origin: SourceOrigin::Url,
        accounts: vec![
            scryer_application::catalog_sources::accounts::CatalogSourceAccount {
                id: format!("legacy:{id}"),
                source_id: id.to_owned(),
                label: "Fixture account".to_owned(),
                kind: scryer_application::catalog_sources::accounts::AccountKind::M3uUrl,
                url: Some(sealed_url(id)),
                url_revision: 0,
                expiration: None,
                connections: 1,
                enabled: true,
                position: 0,
                provider: None,
                checked_at: None,
                check_reason: None,
                created_at: now(),
                updated_at: now(),
            },
        ],
        network_policy: NetworkPolicy::PublicOnly,
        sync_interval: SyncInterval::default(),
        enabled: true,
        next_sync_at: None,
        created_by_user_id: Some("user".to_owned()),
    }
}

/// A 64-character offer key made of one repeated hex digit.
pub(super) fn key(digit: char) -> String {
    std::iter::repeat_n(digit, 64).collect()
}

/// The offer writes of a synthetic playlist of `count` films, `Fake Film 1`
/// onwards.
pub(super) fn offer_writes(count: usize) -> Vec<CatalogOfferWrite> {
    let titles: Vec<String> = (1..=count).map(|n| format!("Fake Film {n}")).collect();
    offer_writes_of(&titles)
}

/// The offer writes of a synthetic playlist with one film entry per title,
/// through the real parser, snapshot builder and write form.
pub(super) fn offer_writes_of(titles: &[String]) -> Vec<CatalogOfferWrite> {
    let mut playlist = String::from("#EXTM3U\n");
    for (n, title) in titles.iter().enumerate() {
        playlist.push_str("#EXTINF:-1 group-title=\"Movies\",");
        playlist.push_str(title);
        playlist.push_str(" (2001)\nhttps://example.invalid/vod/");
        playlist.push_str(&(n + 1).to_string());
        playlist.push_str(".mkv\n");
    }
    let mut builder = SnapshotBuilder::new(None);
    let writes: Vec<CatalogOfferWrite> = M3uParser::new(playlist.as_bytes())
        .filter_map(|item| {
            builder
                .push(&item.expect("the synthetic playlist parses"))
                .expect("the builder accepts the playlist")
        })
        .map(|prepared| CatalogOfferWrite::from_prepared(prepared).expect("a writable offer"))
        .collect();
    assert_eq!(writes.len(), titles.len(), "every entry becomes an offer");
    writes
}

/// The counts of a snapshot of `accepted` offers and no rejection.
pub(super) fn counts(accepted: i64) -> SnapshotCounts {
    SnapshotCounts {
        entries_read: accepted,
        entries_accepted: accepted,
        entries_rejected: 0,
        rejections: RejectionCounts::new(),
        duplicate_entries: 0,
        bytes_read: 4096,
    }
}

/// A synthetic encryption envelope tagged by `tag`: the prefix and 40
/// base64 characters, which decode to 30 bytes, more than a nonce and a tag.
pub(super) fn sealed(tag: &str) -> String {
    let body: String = tag
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .chain(std::iter::repeat('A'))
        .take(40)
        .collect();
    format!("enc:v1:{body}")
}

/// [`sealed`] as the port's type.
pub(super) fn sealed_url(tag: &str) -> EncryptedSourceUrl {
    EncryptedSourceUrl::parse(sealed(tag)).expect("a synthetic envelope")
}
