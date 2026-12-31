//! Transactional admission and deduplication for downloads from catalog offers.

use std::collections::{BTreeSet, HashMap, HashSet};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::offer_downloads::{
    CatalogOfferDownloadRepository, CatalogOfferJobState, CatalogOfferJobs, CatalogTransferAccount,
    CatalogTransferSettings, ClosedOfferBatch, MAX_OFFER_DOWNLOAD_BATCH, OfferDownloadAdmission,
    OfferDownloadCandidate, OfferDownloadFacts, OfferDownloadReservation, OfferDownloadTarget,
    OfferImportLock, OfferTransferTicket,
};
use scryer_application::catalog_sources::{
    CatalogRefusal, OfferKey, SourceOrigin, key::KEY_VERSION, ports::EncryptedSourceUrl, refusal,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::download_identity::DownloadId;

use super::{
    CatalogSourceStore, is_postgres_tx, lock_source, narrow_int, opt_narrow_int, time_arg,
    unreadable,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx};
use scryer_infrastructure_sql::runtime::StoreDatastore;

const TARGET_FIELDS: &str = "CASE WHEN d.decision = 'accept' THEN d.target_title_id
    WHEN d.decision IS NULL THEN m.target_title_id END AS target_title_id,
    CASE WHEN d.decision = 'accept' THEN d.target_episode_id
    WHEN d.decision IS NULL THEN m.target_episode_id END AS target_episode_id";

const ACTIVE_OFFER_JOINS: &str = "FROM ps_catalog_offers o
    JOIN ps_catalog_source_snapshots s ON s.id = o.snapshot_id
    LEFT JOIN ps_catalog_review_decisions d ON d.source_id = o.source_id
        AND d.offer_key = o.offer_key AND d.key_version = o.key_version
    LEFT JOIN ps_catalog_matches m ON m.offer_id = o.id AND m.snapshot_id = s.id
        AND m.comparison_run = s.comparison_run AND m.decision IS NULL";

/// Episodes one statement looks up.
const EPISODE_LOOKUP_CHUNK: usize = 500;

#[derive(Clone)]
struct RequestRow {
    reservation: OfferDownloadReservation,
    episodes: String,
    scope_key: String,
}

fn bind_slots(count: usize) -> String {
    vec!["{}"; count].join(", ")
}

fn value_rows(count: usize, width: usize) -> String {
    vec![format!("({})", bind_slots(width)); count].join(", ")
}

/// The title of each target episode still in the catalog, held until the
/// transaction ends. The reservation names its episodes without a foreign key,
/// so a merge or a delete of one waits for it, or is seen here. The lock lets
/// other updates of the episode through.
async fn lock_target_episodes(
    tx: &mut SqlTx<'_>,
    rows: &[(usize, &RequestRow)],
) -> AppResult<HashMap<String, String>> {
    let ids = rows
        .iter()
        .flat_map(|(_, row)| row.reservation.target().episode_ids())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let order_and_lock = if is_postgres_tx(tx) {
        r#" COLLATE "C" FOR KEY SHARE"#
    } else {
        ""
    };
    let mut titles = HashMap::with_capacity(ids.len());
    for chunk in ids.chunks(EPISODE_LOOKUP_CHUNK) {
        let sql = format!(
            "SELECT id, title_id FROM episodes WHERE id IN ({}) ORDER BY id{order_and_lock}",
            bind_slots(chunk.len()),
        );
        let args = chunk
            .iter()
            .map(|id| SqlArg::Text((*id).clone()))
            .collect::<Vec<_>>();
        for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await? {
            titles.insert(row.text("id")?, row.text("title_id")?);
        }
    }
    Ok(titles)
}

async fn reserve_batch(
    tx: &mut SqlTx<'_>,
    rows: &[RequestRow],
    now: DateTime<Utc>,
) -> AppResult<Vec<OfferDownloadAdmission>> {
    let postgres = is_postgres_tx(tx);
    let source_ids = rows
        .iter()
        .map(|row| row.reservation.offer().source_id.as_str())
        .collect::<BTreeSet<_>>();
    let lock = if postgres { " FOR UPDATE" } else { "" };
    let sources = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT id, origin, archived_at, acquisition_enabled FROM ps_catalog_sources
             WHERE id IN ({}) ORDER BY id{lock}",
            bind_slots(source_ids.len()),
        ),
        &source_ids
            .into_iter()
            .map(|id| SqlArg::Text(id.to_owned()))
            .collect::<Vec<_>>(),
    )
    .await?
    .into_iter()
    .map(|row| Ok((row.text("id")?, row)))
    .collect::<AppResult<HashMap<_, _>>>()?;
    let offer_ids = rows
        .iter()
        .map(|row| row.reservation.offer().id.as_str())
        .collect::<HashSet<_>>();
    let active = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "SELECT o.id, o.source_id, o.snapshot_id, {TARGET_FIELDS} {ACTIVE_OFFER_JOINS}
             WHERE s.status = 'active' AND o.id IN ({})",
            bind_slots(offer_ids.len()),
        ),
        &offer_ids
            .into_iter()
            .map(|id| SqlArg::Text(id.to_owned()))
            .collect::<Vec<_>>(),
    )
    .await?
    .into_iter()
    .map(|row| Ok((row.text("id")?, row)))
    .collect::<AppResult<HashMap<_, _>>>()?;

    let mut results = vec![OfferDownloadAdmission::Withdrawn; rows.len()];
    let mut eligible = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let offer = row.reservation.offer();
        let Some(source) = sources.get(&offer.source_id) else {
            continue;
        };
        if source.opt_timestamp("archived_at")?.is_some() {
            continue;
        }
        if source.text("origin")? != SourceOrigin::Url.as_str() {
            results[index] = OfferDownloadAdmission::PlaylistUnavailable;
            continue;
        }
        if narrow_int(source, "acquisition_enabled")? == 0 {
            results[index] = OfferDownloadAdmission::Unauthorized;
            continue;
        }
        let Some(active) = active.get(&offer.id) else {
            continue;
        };
        if active.text("snapshot_id")? != offer.snapshot_id
            || active.text("source_id")? != offer.source_id
        {
            continue;
        }
        if let Some(title) = active.opt_text("target_title_id")? {
            let episodes = active
                .opt_text("target_episode_id")?
                .into_iter()
                .collect::<Vec<_>>();
            let target = row.reservation.target();
            if title != target.title_id() || episodes.as_slice() != target.episode_ids() {
                results[index] = OfferDownloadAdmission::Divergent;
                continue;
            }
        }
        eligible.push((index, row));
    }
    let titles = lock_target_episodes(tx, &eligible).await?;
    eligible.retain(|(index, row)| {
        let target = row.reservation.target();
        let present = target.episode_ids().iter().all(|id| {
            titles
                .get(id)
                .is_some_and(|title| title == target.title_id())
        });
        if !present {
            results[*index] = OfferDownloadAdmission::TargetGone;
        }
        present
    });
    if eligible.is_empty() {
        return Ok(results);
    }

    let insert = format!(
        "INSERT INTO ps_catalog_offer_downloads
         (download_id, source_id, snapshot_id, offer_id, offer_key, offer_key_version,
          target_title_id, target_episode_ids, target_scope_key, output_stem, requested_at)
         VALUES {}
         ON CONFLICT (source_id, offer_key_version, offer_key, target_title_id, target_scope_key) WHERE closed_at IS NULL
         DO NOTHING RETURNING download_id",
        value_rows(eligible.len(), 11),
    );
    let args = eligible
        .iter()
        .flat_map(|(_, row)| {
            let request = &row.reservation;
            let offer = request.offer();
            [
                SqlArg::Text(request.download_id().as_str()),
                SqlArg::Text(offer.source_id.clone()),
                SqlArg::Text(offer.snapshot_id.clone()),
                SqlArg::Text(offer.id.clone()),
                SqlArg::Text(offer.offer_key.as_str().to_owned()),
                SqlArg::I64(offer.key_version),
                SqlArg::Text(request.target().title_id().to_owned()),
                SqlArg::Text(row.episodes.clone()),
                SqlArg::Text(row.scope_key.clone()),
                SqlArg::Text(request.output_stem().to_owned()),
                time_arg(postgres, now),
            ]
        })
        .collect::<Vec<_>>();
    let inserted = SqlRuntime::fetch_all(SqlExec::Tx(tx), &insert, &args)
        .await?
        .into_iter()
        .map(|row| row.text("download_id"))
        .collect::<AppResult<HashSet<_>>>()?;
    let requests = eligible
        .iter()
        .map(|(_, row)| request_key(row))
        .collect::<HashSet<_>>();
    let lookup = format!(
        "WITH requested(source_id, key_version, offer_key, title_id, scope_key) AS (VALUES {})
         SELECT d.source_id, d.offer_key_version, d.offer_key, d.target_title_id, d.target_scope_key, d.target_episode_ids, d.download_id
         FROM requested r JOIN ps_catalog_offer_downloads d
            ON d.source_id = r.source_id AND d.offer_key_version = r.key_version
            AND d.offer_key = r.offer_key AND d.target_title_id = r.title_id
            AND d.target_scope_key = r.scope_key
         WHERE d.closed_at IS NULL",
        value_rows(requests.len(), 5),
    );
    let args = requests
        .into_iter()
        .flat_map(|(source, version, offer, title, scope)| {
            [
                SqlArg::Text(source),
                SqlArg::I64(version),
                SqlArg::Text(offer),
                SqlArg::Text(title),
                SqlArg::Text(scope),
            ]
        })
        .collect::<Vec<_>>();
    let open = SqlRuntime::fetch_all(SqlExec::Tx(tx), &lookup, &args)
        .await?
        .into_iter()
        .map(|row| {
            Ok((
                (
                    row.text("source_id")?,
                    row.i64("offer_key_version")?,
                    row.text("offer_key")?,
                    row.text("target_title_id")?,
                    row.text("target_scope_key")?,
                ),
                row,
            ))
        })
        .collect::<AppResult<HashMap<_, _>>>()?;
    for (index, row) in eligible {
        let existing = open
            .get(&request_key(row))
            .ok_or_else(|| unreadable("download_id"))?;
        if existing.text("target_episode_ids")? != row.episodes {
            return Err(AppError::Repository(
                "catalog offer download scope does not match its key".into(),
            ));
        }
        let id = existing.text("download_id")?;
        let download_id = DownloadId::parse(&id).ok_or_else(|| unreadable("download_id"))?;
        results[index] = if download_id == row.reservation.download_id() && inserted.contains(&id) {
            OfferDownloadAdmission::Created(download_id)
        } else {
            OfferDownloadAdmission::Existing(download_id)
        };
    }
    Ok(results)
}

fn request_key(row: &RequestRow) -> (String, i64, String, String, String) {
    (
        row.reservation.offer().source_id.clone(),
        row.reservation.offer().key_version,
        row.reservation.offer().offer_key.as_str().to_owned(),
        row.reservation.target().title_id().to_owned(),
        row.scope_key.clone(),
    )
}

struct PostgresOfferImportLock(sqlx::Transaction<'static, sqlx::Postgres>);

#[async_trait]
impl OfferImportLock for PostgresOfferImportLock {
    async fn release(self: Box<Self>) {
        if let Err(error) = self.0.rollback().await {
            tracing::warn!(%error, "offer import advisory lock rollback failed");
        }
    }
}

struct SqliteOfferImportLock {
    _file: std::fs::File,
}

#[async_trait]
impl OfferImportLock for SqliteOfferImportLock {
    async fn release(self: Box<Self>) {}
}

fn check_transfer_source(row: &scryer_infrastructure_sql::runtime::SqlRow) -> AppResult<()> {
    let reason = if row.opt_timestamp("archived_at")?.is_some() {
        refusal::ARCHIVED
    } else if row.text("origin")? != SourceOrigin::Url.as_str() {
        refusal::ACQUISITION_UPLOAD_UNAVAILABLE
    } else if narrow_int(row, "acquisition_enabled")? == 0 {
        refusal::ACQUISITION_DISABLED
    } else {
        return Ok(());
    };
    Err(CatalogRefusal::new(reason).into_app_error())
}

fn transfer_limit(row: &scryer_infrastructure_sql::runtime::SqlRow) -> AppResult<usize> {
    usize::try_from(narrow_int(row, "acquisition_connections")?)
        .map_err(|_| unreadable("acquisition_connections"))
}

fn decode_transfer_ticket(
    row: &scryer_infrastructure_sql::runtime::SqlRow,
    now: DateTime<Utc>,
) -> AppResult<OfferTransferTicket> {
    check_transfer_source(row)?;
    if row.i64("offer_key_version")? != KEY_VERSION {
        return Err(CatalogRefusal::new(refusal::OFFER_KEY_INVALID).into_app_error());
    }
    let account_id = row
        .opt_text("account_id")?
        .ok_or_else(|| CatalogRefusal::new(refusal::NO_ELIGIBLE_ACCOUNT).into_app_error())?;
    let encrypted_playlist = match row.opt_text("url_encrypted")? {
        Some(value) => EncryptedSourceUrl::parse(value)
            .map_err(|_| CatalogRefusal::new(refusal::URL_UNREADABLE).into_app_error())?,
        None => super::files::playlist(row, &account_id)?
            .ok_or_else(|| CatalogRefusal::new(refusal::NO_ELIGIBLE_ACCOUNT).into_app_error())?,
    };
    let account_expires_at = row.opt_timestamp("account_expires_at")?;
    if account_expires_at.is_some_and(|at| at <= now) {
        return Err(CatalogRefusal::new(refusal::ACCOUNT_EXPIRED).into_app_error());
    }
    Ok(OfferTransferTicket {
        source_id: row.text("source_id")?,
        account_id,
        account_expires_at,
        revision: row.i64("url_revision")?,
        encrypted_playlist,
        offer_key: OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?,
    })
}

#[async_trait]
impl CatalogOfferDownloadRepository for CatalogSourceStore {
    async fn try_lock_offer_import(
        &self,
        _download_id: DownloadId,
    ) -> AppResult<Option<Box<dyn OfferImportLock>>> {
        match &self.datastore {
            StoreDatastore::Postgres { pool } => {
                // The transaction owns only an advisory lock. Import writes
                // use the ordinary store connections and are committed normally.
                let mut tx = pool.begin().await.map_err(offer_lock_error)?;
                let locked: bool = sqlx::query_scalar(
                    "SELECT pg_try_advisory_xact_lock(hashtextextended(current_schema() || $1, 0))",
                )
                .bind("primescryer.offer-import")
                .fetch_one(&mut *tx)
                .await
                .map_err(offer_lock_error)?;
                Ok(locked
                    .then(|| Box::new(PostgresOfferImportLock(tx)) as Box<dyn OfferImportLock>))
            }
            StoreDatastore::Sqlite { pool, .. } => {
                let database = pool.connect_options().get_filename().to_path_buf();
                if database == std::path::Path::new(":memory:")
                    || database
                        .to_string_lossy()
                        .starts_with("file:sqlx-in-memory-")
                {
                    // An in-memory database is private to one process.
                    return Ok(Some(Box::new(())));
                }
                tokio::task::spawn_blocking(move || {
                    use scryer_application::disk::{Disk, Open};
                    let disk = Disk::process();
                    let mut lock_path = disk
                        .canonicalize_blocking(&database)
                        .map_err(offer_lock_error)?
                        .into_os_string();
                    lock_path.push(".ps-offer-import.lock");
                    // One stable gate per SQLite database. Keeping the empty
                    // file prevents two processes from locking different inodes.
                    let file = disk
                        .open_blocking(
                            std::path::Path::new(&lock_path),
                            Open::create_or_keep().without_following_links(),
                        )
                        .map_err(offer_lock_error)?;
                    match file.try_lock() {
                        Ok(()) => Ok(Some(Box::new(SqliteOfferImportLock { _file: file })
                            as Box<dyn OfferImportLock>)),
                        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
                        Err(error) => Err(offer_lock_error(error)),
                    }
                })
                .await
                .map_err(offer_lock_error)?
            }
        }
    }

    async fn offer_download_candidates(
        &self,
        ids: &[String],
    ) -> AppResult<Vec<OfferDownloadCandidate>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if ids.len() > MAX_OFFER_DOWNLOAD_BATCH {
            return Err(CatalogRefusal::new(refusal::ACQUISITION_OFFER_LIMIT).into_app_error());
        }
        let placeholders = vec!["{}"; ids.len()].join(", ");
        let sql = format!(
            "SELECT o.id, o.source_id, o.snapshot_id, o.offer_key, o.key_version, o.kind,
                    o.title_raw, o.title_normalized, o.year, o.season_number, o.episode_number,
                    {TARGET_FIELDS} {ACTIVE_OFFER_JOINS}
             WHERE s.status = 'active' AND o.id IN ({placeholders})"
        );
        let args = ids.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args)
            .await?
            .into_iter()
            .map(|row| {
                let offer = OfferDownloadFacts {
                    id: row.text("id")?,
                    source_id: row.text("source_id")?,
                    snapshot_id: row.text("snapshot_id")?,
                    offer_key: OfferKey::parse(&row.text("offer_key")?)
                        .map_err(|_| unreadable("offer_key"))?,
                    key_version: narrow_int(&row, "key_version")?,
                    kind: scryer_application::catalog_sources::OfferKind::parse(&row.text("kind")?)
                        .ok_or_else(|| unreadable("kind"))?,
                    title_raw: row.text("title_raw")?,
                    title_normalized: row.text("title_normalized")?,
                    year: opt_narrow_int(&row, "year")?,
                    season_number: opt_narrow_int(&row, "season_number")?,
                    episode_number: opt_narrow_int(&row, "episode_number")?,
                };
                let linked_target = row
                    .opt_text("target_title_id")?
                    .map(|title_id| {
                        let episode_ids = row.opt_text("target_episode_id")?.into_iter().collect();
                        OfferDownloadTarget::new(title_id, episode_ids)
                            .map_err(|_| unreadable("target_title_id"))
                    })
                    .transpose()?;
                Ok(OfferDownloadCandidate {
                    offer,
                    linked_target,
                })
            })
            .collect()
    }

    async fn reserve_offer_downloads(
        &self,
        reservations: Vec<OfferDownloadReservation>,
        now: DateTime<Utc>,
    ) -> AppResult<Vec<OfferDownloadAdmission>> {
        if reservations.is_empty() {
            return Ok(Vec::new());
        }
        if reservations.len() > MAX_OFFER_DOWNLOAD_BATCH {
            return Err(CatalogRefusal::new(refusal::ACQUISITION_OFFER_LIMIT).into_app_error());
        }
        let mut rows = Vec::with_capacity(reservations.len());
        for reservation in reservations {
            let episodes = serde_json::to_string(reservation.target().episode_ids())
                .map_err(|_| unreadable("target_episode_ids"))?;
            let scope_key = blake3::hash(episodes.as_bytes()).to_hex().to_string();
            rows.push(RequestRow {
                reservation,
                episodes,
                scope_key,
            });
        }
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "reserve_catalog_offer_downloads",
            move |tx| {
                let rows = rows.clone();
                Box::pin(async move { reserve_batch(tx, &rows, now).await })
            },
        )
        .await
    }

    async fn offer_transfer_source(&self, download_id: DownloadId) -> AppResult<Option<String>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT source_id FROM ps_catalog_offer_downloads
             WHERE download_id = {} AND closed_at IS NULL",
            &[SqlArg::Text(download_id.as_str())],
        )
        .await?;
        row.map(|row| row.text("source_id")).transpose()
    }

    async fn catalog_transfer_settings(
        &self,
        source_id: &str,
    ) -> AppResult<CatalogTransferSettings> {
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT s.origin, s.archived_at, s.acquisition_enabled, s.acquisition_connections,
                    a.id AS account_id, a.url_revision,
                    COALESCE(a.expires_at, a.provider_expires_at) AS expires_at,
                    CASE WHEN a.provider_connections < a.connections
                         THEN a.provider_connections ELSE a.connections END AS connections, a.position
             FROM ps_catalog_sources s
             LEFT JOIN ps_catalog_source_accounts a ON a.source_id = s.id
               AND a.enabled = 1 AND (a.url_encrypted IS NOT NULL OR EXISTS
                    (SELECT 1 FROM ps_catalog_source_files af WHERE af.active_account_id = a.id))
               AND (a.provider_status IS NULL OR a.provider_status NOT IN ('expired', 'blocked'))
             WHERE s.id = {}
             ORDER BY a.position, a.id LIMIT 50",
            &[SqlArg::Text(source_id.to_owned())],
        )
        .await?;
        let source = rows
            .first()
            .ok_or_else(|| CatalogRefusal::new(refusal::ARCHIVED).into_app_error())?;
        check_transfer_source(source)?;
        let connection_limit = transfer_limit(source)?;
        let mut accounts = Vec::with_capacity(rows.len());
        for row in &rows {
            if let Some(id) = row.opt_text("account_id")? {
                accounts.push(CatalogTransferAccount {
                    id,
                    url_revision: row.i64("url_revision")?,
                    expires_at: row.opt_timestamp("expires_at")?,
                    connections: usize::try_from(narrow_int(row, "connections")?)
                        .map_err(|_| unreadable("connections"))?,
                    position: narrow_int(row, "position")? as i32,
                });
            }
        }
        Ok(CatalogTransferSettings {
            connection_limit,
            accounts,
        })
    }

    async fn offer_transfer_ticket(
        &self,
        download_id: DownloadId,
        account_id: &str,
        now: DateTime<Utc>,
    ) -> AppResult<Option<OfferTransferTicket>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT d.source_id, d.offer_key, d.offer_key_version, s.origin, s.archived_at,
                    s.acquisition_enabled, a.url_encrypted, f.id AS file_id, f.size_bytes, f.uploaded_at,
                    a.id AS account_id, COALESCE(a.expires_at, a.provider_expires_at) AS account_expires_at,
                    a.url_revision
             FROM ps_catalog_offer_downloads d
             JOIN ps_catalog_sources s ON s.id = d.source_id
             LEFT JOIN ps_catalog_source_accounts a ON a.id = {} AND a.source_id = s.id
                 AND a.enabled = 1
               AND (a.provider_status IS NULL OR a.provider_status NOT IN ('expired', 'blocked'))
             LEFT JOIN ps_catalog_source_files f ON f.active_account_id = a.id
             WHERE d.download_id = {} AND d.closed_at IS NULL",
            &[
                SqlArg::Text(account_id.to_owned()),
                SqlArg::Text(download_id.as_str()),
            ],
        )
        .await?;
        row.map(|row| decode_transfer_ticket(&row, now)).transpose()
    }

    async fn offer_import_target(
        &self,
        download_id: DownloadId,
    ) -> AppResult<Option<OfferDownloadTarget>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            "SELECT target_title_id, target_episode_ids FROM ps_catalog_offer_downloads
             WHERE download_id = {}",
            &[SqlArg::Text(download_id.as_str())],
        )
        .await?;
        row.map(|row| {
            let episodes = serde_json::from_str(&row.text("target_episode_ids")?)
                .map_err(|_| unreadable("target_episode_ids"))?;
            OfferDownloadTarget::new(row.text("target_title_id")?, episodes)
                .map_err(|_| unreadable("offer_import_target"))
        })
        .transpose()
    }

    async fn linked_offer_download_ids(
        &self,
        download_ids: &[DownloadId],
    ) -> AppResult<HashSet<DownloadId>> {
        let mut found = HashSet::new();
        for ids in download_ids.chunks(1_000) {
            let placeholders = vec!["{}"; ids.len()].join(", ");
            let args = ids
                .iter()
                .map(|id| SqlArg::Text(id.as_str()))
                .collect::<Vec<_>>();
            let rows = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &format!("SELECT download_id FROM ps_catalog_offer_downloads WHERE download_id IN ({placeholders})"),
                &args,
            ).await?;
            for row in rows {
                let id = DownloadId::parse(&row.text("download_id")?)
                    .ok_or_else(|| unreadable("download_id"))?;
                found.insert(id);
            }
        }
        Ok(found)
    }

    async fn pending_offer_transfer_keys(
        &self,
        source_id: &str,
        limit: i64,
    ) -> AppResult<HashSet<OfferKey>> {
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT offer_key FROM ps_catalog_offer_downloads
             WHERE source_id = {} AND closed_at IS NULL AND offer_key_version = {}
             ORDER BY requested_at, download_id LIMIT {}",
            &[
                SqlArg::Text(source_id.to_owned()),
                SqlArg::I64(KEY_VERSION),
                SqlArg::I64(limit.clamp(1, 1_000)),
            ],
        )
        .await?;
        rows.iter()
            .map(|row| {
                OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))
            })
            .collect()
    }

    async fn reconcile_offer_downloads(
        &self,
        jobs: &CatalogOfferJobs,
        now: DateTime<Utc>,
        on_closed: ClosedOfferBatch<'_>,
    ) -> AppResult<()> {
        const PAGE_SIZE: usize = 500;
        let mut cursor = None;
        loop {
            let mut args = Vec::with_capacity(4);
            let after = if let Some((source, requested, id)) = cursor.take() {
                args.extend([
                    SqlArg::Text(source),
                    time_arg(self.postgres(), requested),
                    SqlArg::Text(id),
                ]);
                "AND (source_id, requested_at, download_id) > ({}, {}, {})"
            } else {
                ""
            };
            args.push(SqlArg::I64(PAGE_SIZE as i64));
            let rows = SqlRuntime::fetch_all(
                self.datastore.read_exec(),
                &format!("SELECT source_id, requested_at, download_id FROM ps_catalog_offer_downloads
                 WHERE closed_at IS NULL {after} ORDER BY source_id, requested_at, download_id LIMIT {{}}"),
                &args,
            ).await?;
            let mut closed = Vec::new();
            let mut sources = BTreeSet::new();
            for row in &rows {
                let raw = row.text("download_id")?;
                let id = DownloadId::parse(&raw).ok_or_else(|| unreadable("download_id"))?;
                let reason = match jobs.get(&id) {
                    Some(CatalogOfferJobState::Active) => continue,
                    Some(CatalogOfferJobState::Completed) => None,
                    _ => Some(refusal::SYNC_ABORTED.to_owned()),
                };
                sources.insert(row.text("source_id")?);
                closed.push((raw, reason));
            }
            if !closed.is_empty() {
                let keys = SqlRuntime::run_in_transaction(
                    &self.datastore,
                    "reconcile_offer_downloads",
                    |tx| {
                        let mut args = closed
                            .iter()
                            .flat_map(|(id, reason)| {
                                [SqlArg::Text(id.clone()), SqlArg::OptText(reason.clone())]
                            })
                            .collect::<Vec<_>>();
                        args.push(time_arg(is_postgres_tx(tx), now));
                        let id = if is_postgres_tx(tx) {
                            "r.id::text"
                        } else {
                            "r.id"
                        };
                        let failure = if is_postgres_tx(tx) {
                            "r.reason::text"
                        } else {
                            "r.reason"
                        };
                        let sql = format!(
                            "WITH retired(id, reason) AS (VALUES {})
                         UPDATE ps_catalog_offer_downloads AS d
                         SET closed_at = {{}}, failure_reason = {failure}
                         FROM retired r WHERE d.download_id = {id} AND d.closed_at IS NULL
                         RETURNING source_id, offer_key",
                            value_rows(closed.len(), 2),
                        );
                        // Match reservation's source lock and ordering before closing
                        // any link in the page. SQLite already serializes writers.
                        let locks = is_postgres_tx(tx).then(|| {
                            let sql = format!(
                                "SELECT id FROM ps_catalog_sources WHERE id IN ({})
                                 ORDER BY id FOR UPDATE",
                                bind_slots(sources.len()),
                            );
                            let args = sources
                                .iter()
                                .cloned()
                                .map(SqlArg::Text)
                                .collect::<Vec<_>>();
                            (sql, args)
                        });
                        Box::pin(async move {
                            if let Some((lock, source_args)) = locks {
                                SqlRuntime::execute(SqlExec::Tx(tx), &lock, &source_args).await?;
                            }
                            let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
                            rows.iter()
                                .map(closed_offer_key)
                                .collect::<AppResult<Vec<_>>>()
                        })
                    },
                )
                .await?;
                on_closed(keys);
            }
            if rows.len() < PAGE_SIZE {
                return Ok(());
            }
            let last = rows.last().expect("a full page has a final row");
            cursor = Some((
                last.text("source_id")?,
                last.timestamp("requested_at")?,
                last.text("download_id")?,
            ));
        }
    }

    async fn finish_offer_download_batch(
        &self,
        entries: Vec<(DownloadId, Option<&'static str>)>,
        now: DateTime<Utc>,
        on_closed: ClosedOfferBatch<'_>,
    ) -> AppResult<()> {
        if entries.is_empty() {
            return Ok(());
        }
        if entries.len() > MAX_OFFER_DOWNLOAD_BATCH {
            return Err(AppError::Repository(
                "catalog download close batch exceeds its limit".into(),
            ));
        }
        let keys = SqlRuntime::run_in_transaction(
            &self.datastore,
            "finish_catalog_offer_download_batch",
            |tx| {
                let postgres = is_postgres_tx(tx);
                let ids = entries
                    .iter()
                    .map(|(id, _)| SqlArg::Text(id.as_str()))
                    .collect::<Vec<_>>();
                let locks = format!(
                    "SELECT id FROM ps_catalog_sources WHERE id IN (
                     SELECT source_id FROM ps_catalog_offer_downloads
                     WHERE closed_at IS NULL AND download_id IN ({})
                 ) ORDER BY id FOR UPDATE",
                    bind_slots(ids.len()),
                );
                let mut args = entries
                    .iter()
                    .flat_map(|(id, reason)| {
                        [
                            SqlArg::Text(id.as_str()),
                            SqlArg::OptText(reason.map(str::to_owned)),
                        ]
                    })
                    .collect::<Vec<_>>();
                args.push(time_arg(postgres, now));
                let (id, reason) = if postgres {
                    ("r.id::text", "r.reason::text")
                } else {
                    ("r.id", "r.reason")
                };
                let update = format!(
                    "WITH retired(id, reason) AS (VALUES {})
                 UPDATE ps_catalog_offer_downloads AS d
                 SET closed_at = {{}}, failure_reason = {reason}
                 FROM retired r WHERE d.download_id = {id} AND d.closed_at IS NULL
                         RETURNING source_id, offer_key",
                    value_rows(entries.len(), 2),
                );
                Box::pin(async move {
                    if postgres {
                        SqlRuntime::execute(SqlExec::Tx(tx), &locks, &ids).await?;
                    }
                    let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &update, &args).await?;
                    rows.iter()
                        .map(closed_offer_key)
                        .collect::<AppResult<Vec<_>>>()
                })
            },
        )
        .await?;
        on_closed(keys);
        Ok(())
    }

    async fn finish_offer_download(
        &self,
        download_id: DownloadId,
        reason: Option<&'static str>,
        now: DateTime<Utc>,
    ) -> AppResult<Option<(String, OfferKey)>> {
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "finish_catalog_offer_download",
            move |tx| {
                Box::pin(async move {
                    let id = download_id.as_str();
                    let Some(link) = SqlRuntime::fetch_optional(
                        SqlExec::Tx(tx),
                        "SELECT source_id, offer_key FROM ps_catalog_offer_downloads
                     WHERE download_id = {} AND closed_at IS NULL",
                        &[SqlArg::Text(id.clone())],
                    )
                    .await?
                    else {
                        return Ok(None);
                    };
                    let source_id = link.text("source_id")?;
                    let key = OfferKey::parse(&link.text("offer_key")?)
                        .map_err(|_| unreadable("offer_key"))?;
                    let _ = lock_source(tx, &source_id, "id").await?;
                    let now = time_arg(is_postgres_tx(tx), now);
                    SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        "UPDATE ps_catalog_offer_downloads SET closed_at = {}, failure_reason = {}
                     WHERE download_id = {} AND closed_at IS NULL",
                        &[
                            now,
                            SqlArg::OptText(reason.map(str::to_owned)),
                            SqlArg::Text(id),
                        ],
                    )
                    .await?;
                    Ok(Some((source_id, key)))
                })
            },
        )
        .await
    }
}

fn offer_lock_error(_: impl std::fmt::Display) -> AppError {
    AppError::Repository("could not acquire the catalog offer import lock".into())
}

fn closed_offer_key(
    row: &scryer_infrastructure_sql::runtime::SqlRow,
) -> AppResult<(String, OfferKey)> {
    Ok((
        row.text("source_id")?,
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?,
    ))
}
