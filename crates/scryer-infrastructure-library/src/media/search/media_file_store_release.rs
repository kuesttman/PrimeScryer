//! PrimeScryer: `ps_media_file_release`, what each file's release name said.
//! Writes join the transaction of the catalog write that causes them.

use std::collections::HashMap;

use scryer_application::{
    AppResult, InsertMediaFileInput, MediaFileRelease, ReleaseDataOrigin, ReleaseNameHints,
    ReleaseNameSource, derive_media_file_release, release_file_name,
};

use super::placeholders;
use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const ROWS_PER_STATEMENT: usize = 500;

/// One row to keep, with the size and signature of the file it was read for.
pub(super) struct ReleaseRow {
    file_id: String,
    release: MediaFileRelease,
    size_bytes: i64,
    signature_scheme: Option<String>,
    signature_value: Option<String>,
}

impl ReleaseRow {
    pub(super) fn of_input(
        file_id: &str,
        input: &InsertMediaFileInput,
        origin: ReleaseDataOrigin,
    ) -> Self {
        Self {
            file_id: file_id.to_string(),
            release: input.media_file_release(origin),
            size_bytes: input.size_bytes,
            signature_scheme: input.source_signature_scheme.clone(),
            signature_value: input.source_signature_value.clone(),
        }
    }
}

/// The kept row describes another file: the size changed, or a downloaded
/// file of another signature took its place. A modification time alone says
/// nothing, so a rescan never drops a name for it.
const REPLACED: &str = "(ps_media_file_release.size_bytes <> excluded.size_bytes
    OR (excluded.name_source = 'download'
        AND ps_media_file_release.source_signature_value IS NOT NULL
        AND excluded.source_signature_value IS NOT NULL
        AND (ps_media_file_release.source_signature_value <> excluded.source_signature_value
          OR COALESCE(ps_media_file_release.source_signature_scheme, '')
             <> COALESCE(excluded.source_signature_scheme, ''))))";

/// The incoming name is an earlier one than the kept row has.
const EARLIER_NAME: &str = "(excluded.name_source = 'download'
    AND (ps_media_file_release.name_source = 'current' OR excluded.origin = 'history'))";

const FACT_COLUMNS: [&str; 5] = [
    "release_group",
    "streaming_service",
    "source",
    "edition",
    "resolution",
];

/// Keeps `rows`. A replaced file's row is redone; otherwise what is already
/// known stays unless an earlier name brings a value, and an input with
/// nothing new writes nothing. Returns how many rows were written.
pub(super) async fn keep_releases_tx(tx: &mut SqlTx<'_>, rows: &[ReleaseRow]) -> AppResult<u64> {
    let mut written = 0;
    let identity = ["original_name", "name_source", "origin"].map(|column| {
        format!(
            "{column} = CASE WHEN {REPLACED} OR {EARLIER_NAME} THEN excluded.{column}
                 ELSE ps_media_file_release.{column} END"
        )
    });
    let facts = FACT_COLUMNS.map(|column| {
        format!(
            "{column} = CASE WHEN {REPLACED} THEN excluded.{column}
                 WHEN {EARLIER_NAME}
                 THEN COALESCE(excluded.{column}, ps_media_file_release.{column})
                 ELSE COALESCE(ps_media_file_release.{column}, excluded.{column}) END"
        )
    });
    let gains = FACT_COLUMNS
        .map(|column| {
            format!("(ps_media_file_release.{column} IS NULL AND excluded.{column} IS NOT NULL)")
        })
        .join(" OR ");
    let assignments = identity
        .into_iter()
        .chain(facts)
        .collect::<Vec<_>>()
        .join(", ");
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        let values = vec![format!("({})", placeholders(12)); chunk.len()].join(", ");
        let sql = format!(
            "INSERT INTO ps_media_file_release
                 (media_file_id, original_name, name_source, release_group, streaming_service,
                  source, edition, resolution, origin, size_bytes, source_signature_scheme,
                  source_signature_value)
             VALUES {values}
             ON CONFLICT (media_file_id) DO UPDATE SET {assignments},
                 size_bytes = excluded.size_bytes,
                 source_signature_scheme = COALESCE(excluded.source_signature_scheme,
                     ps_media_file_release.source_signature_scheme),
                 source_signature_value = COALESCE(excluded.source_signature_value,
                     ps_media_file_release.source_signature_value)
             WHERE {REPLACED} OR {EARLIER_NAME} OR {gains}"
        );
        let args = chunk.iter().flat_map(row_args).collect::<Vec<_>>();
        written += SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
    }
    Ok(written)
}

fn row_args(row: &ReleaseRow) -> [SqlArg; 12] {
    let release = &row.release;
    [
        SqlArg::Text(row.file_id.clone()),
        SqlArg::Text(release.original_name.clone()),
        SqlArg::Text(release.name_source.as_str().to_string()),
        SqlArg::OptText(release.release_group.clone()),
        SqlArg::OptText(release.streaming_service.clone()),
        SqlArg::OptText(release.source.clone()),
        SqlArg::OptText(release.edition.clone()),
        SqlArg::OptText(release.resolution.clone()),
        SqlArg::Text(release.origin.as_str().to_string()),
        SqlArg::I64(row.size_bytes),
        SqlArg::OptText(row.signature_scheme.clone()),
        SqlArg::OptText(row.signature_value.clone()),
    ]
}

/// The columns a catalog row's release data is read from.
const CATALOG_COLUMNS: &str = "m.id, m.file_path, m.size_bytes, m.source_signature_scheme,
    m.source_signature_value, m.release_group, m.source_type, m.edition,
    m.grabbed_release_title, m.scene_name, m.original_file_path";

const WITHOUT_RELEASE: &str =
    "NOT EXISTS (SELECT 1 FROM ps_media_file_release r WHERE r.media_file_id = m.id)";

/// A file read from the catalog alone: its original name is the one it has.
fn catalog_row(row: &SqlRow) -> AppResult<ReleaseRow> {
    let file_path = row.text("file_path")?;
    let release_group = row.opt_text("release_group")?;
    let source = row.opt_text("source_type")?;
    let edition = row.opt_text("edition")?;
    let grabbed = row.opt_text("grabbed_release_title")?;
    let scene = row.opt_text("scene_name")?;
    let original = row.opt_text("original_file_path")?;
    let release = derive_media_file_release(
        release_file_name(&file_path),
        ReleaseNameSource::Current,
        ReleaseDataOrigin::Backfill,
        ReleaseNameHints {
            release_group: release_group.as_deref(),
            source: source.as_deref(),
            edition: edition.as_deref(),
            other_names: [
                grabbed.as_deref(),
                scene.as_deref(),
                original.as_deref().map(release_file_name),
            ],
        },
    );
    Ok(ReleaseRow {
        file_id: row.text("id")?,
        release,
        size_bytes: row.i64("size_bytes")?,
        signature_scheme: row.opt_text("source_signature_scheme")?,
        signature_value: row.opt_text("source_signature_value")?,
    })
}

/// Before the catalog changes the path of `file_ids`, keeps the data of those
/// that have none yet, so the name they have now is not lost.
pub(crate) async fn keep_releases_before_rename_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    let limit = max_binds(&SqlExec::Tx(tx));
    let (ids, per_statement) = id_list_statements(file_ids, 1, 0, limit, ROWS_PER_STATEMENT);
    for chunk in ids.chunks(per_statement) {
        let sql = format!(
            "SELECT {CATALOG_COLUMNS} FROM media_files m
              WHERE m.id IN ({}) AND {WITHOUT_RELEASE}",
            placeholders(chunk.len())
        );
        let args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
            .await?
            .iter()
            .map(catalog_row)
            .collect::<AppResult<Vec<_>>>()?;
        keep_releases_tx(tx, &rows).await?;
    }
    Ok(())
}

/// Before a cataloged file takes `size_bytes`, redoes a kept row that
/// described a file of another size. The only name of the new file is the one
/// at its path.
pub(super) async fn redo_release_of_resized_file_tx(
    tx: &mut SqlTx<'_>,
    file_id: &str,
    size_bytes: i64,
    signature_scheme: Option<String>,
    signature_value: Option<String>,
) -> AppResult<()> {
    let resized = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT m.file_path FROM ps_media_file_release r
           JOIN media_files m ON m.id = r.media_file_id
          WHERE r.media_file_id = {} AND r.size_bytes <> {}",
        &[SqlArg::Text(file_id.to_string()), SqlArg::I64(size_bytes)],
    )
    .await?;
    let Some(row) = resized else {
        return Ok(());
    };
    let file_path = row.text("file_path")?;
    let release = derive_media_file_release(
        release_file_name(&file_path),
        ReleaseNameSource::Current,
        ReleaseDataOrigin::Scan,
        ReleaseNameHints::default(),
    );
    keep_releases_tx(
        tx,
        &[ReleaseRow {
            file_id: file_id.to_string(),
            release,
            size_bytes,
            signature_scheme,
            signature_value,
        }],
    )
    .await?;
    Ok(())
}

pub(super) async fn delete_release_tx(tx: &mut SqlTx<'_>, file_id: &str) -> AppResult<()> {
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "DELETE FROM ps_media_file_release WHERE media_file_id = {}",
        &[SqlArg::Text(file_id.to_string())],
    )
    .await?;
    Ok(())
}

pub(super) async fn list_releases(
    datastore: &StoreDatastore,
    file_ids: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let limit = max_binds(&datastore.read_exec());
    let (ids, per_statement) = id_list_statements(file_ids, 1, 0, limit, ROWS_PER_STATEMENT);
    let mut releases = HashMap::new();
    for chunk in ids.chunks(per_statement) {
        if chunk.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT media_file_id, original_name, name_source, release_group, streaming_service,
                    source, edition, resolution, origin
               FROM ps_media_file_release WHERE media_file_id IN ({})",
            placeholders(chunk.len())
        );
        let args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        for row in SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await? {
            releases.insert(
                row.text("media_file_id")?,
                MediaFileRelease {
                    original_name: row.text("original_name")?,
                    name_source: ReleaseNameSource::parse(&row.text("name_source")?),
                    release_group: row.opt_text("release_group")?,
                    streaming_service: row.opt_text("streaming_service")?,
                    source: row.opt_text("source")?,
                    edition: row.opt_text("edition")?,
                    resolution: row.opt_text("resolution")?,
                    origin: ReleaseDataOrigin::parse(&row.text("origin")?),
                },
            );
        }
    }
    Ok(releases)
}

/// One batch of the backfill, in id order after `after`. Reads only files
/// with no row and writes nothing once every file has one.
pub(super) async fn backfill_releases(
    datastore: &StoreDatastore,
    after: Option<&str>,
    limit: u32,
) -> AppResult<Option<String>> {
    let sql = format!(
        "SELECT {CATALOG_COLUMNS} FROM media_files m
          WHERE m.id > {{}} AND {WITHOUT_RELEASE}
          ORDER BY m.id LIMIT {{}}"
    );
    let found = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &sql,
        &[
            SqlArg::Text(after.unwrap_or_default().to_string()),
            SqlArg::I64(i64::from(limit.max(1))),
        ],
    )
    .await?;
    let Some(last) = found.last() else {
        return Ok(None);
    };
    let last = last.text("id")?;
    let ids = found
        .iter()
        .map(|row| row.text("id"))
        .collect::<AppResult<Vec<_>>>()?;
    // Read again inside the write, so a file renamed or removed since the
    // batch was chosen is read as it is now.
    SqlRuntime::run_in_transaction(datastore, "backfill_media_file_releases", move |tx| {
        let ids = ids.clone();
        Box::pin(async move { keep_releases_before_rename_tx(tx, &ids).await })
    })
    .await?;
    Ok(Some(last))
}

pub(super) async fn save_release_history(
    datastore: &StoreDatastore,
    names: &[(String, String)],
) -> AppResult<u64> {
    if names.is_empty() {
        return Ok(0);
    }
    let names = names.to_vec();
    SqlRuntime::run_in_transaction(datastore, "save_media_file_release_history", move |tx| {
        let names = names.clone();
        Box::pin(async move {
            let ids = names.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
            keep_releases_before_rename_tx(tx, &ids).await?;
            let mut written = 0;
            for chunk in names.chunks(ROWS_PER_STATEMENT) {
                let sql = format!(
                    "SELECT media_file_id, size_bytes FROM ps_media_file_release
                      WHERE media_file_id IN ({})",
                    placeholders(chunk.len())
                );
                let args = chunk
                    .iter()
                    .map(|(id, _)| SqlArg::Text(id.clone()))
                    .collect::<Vec<_>>();
                let mut sizes = HashMap::new();
                for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await? {
                    sizes.insert(row.text("media_file_id")?, row.i64("size_bytes")?);
                }
                // One name per file: a statement may not write a row twice.
                let by_file = chunk
                    .iter()
                    .map(|(id, name)| (id, name))
                    .collect::<HashMap<_, _>>();
                let rows = by_file
                    .into_iter()
                    .filter_map(|(id, name)| {
                        Some(ReleaseRow {
                            file_id: id.clone(),
                            release: derive_media_file_release(
                                release_file_name(name),
                                ReleaseNameSource::Download,
                                ReleaseDataOrigin::History,
                                ReleaseNameHints::default(),
                            ),
                            size_bytes: *sizes.get(id)?,
                            signature_scheme: None,
                            signature_value: None,
                        })
                    })
                    .collect::<Vec<_>>();
                written += keep_releases_tx(tx, &rows).await?;
            }
            Ok(written)
        })
    })
    .await
}

/// Removes rows of files that left the catalog by a cascade, as a deleted
/// title's do. Reads first, so a pass with none writes nothing.
pub(super) async fn prune_orphan_releases(datastore: &StoreDatastore) -> AppResult<u64> {
    let mut removed = 0;
    loop {
        let ids = SqlRuntime::fetch_all(
            datastore.read_exec(),
            "SELECT r.media_file_id FROM ps_media_file_release r
              WHERE NOT EXISTS (SELECT 1 FROM media_files m WHERE m.id = r.media_file_id)
              LIMIT 500",
            &[],
        )
        .await?
        .iter()
        .map(|row| row.text("media_file_id"))
        .collect::<AppResult<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok(removed);
        }
        let sql = format!(
            "DELETE FROM ps_media_file_release
              WHERE media_file_id IN ({})
                AND NOT EXISTS (SELECT 1 FROM media_files m
                                 WHERE m.id = ps_media_file_release.media_file_id)",
            placeholders(ids.len())
        );
        let args = ids.into_iter().map(SqlArg::Text).collect::<Vec<_>>();
        let deleted = SqlRuntime::run_in_transaction(
            datastore,
            "prune_orphan_media_file_releases",
            move |tx| {
                let sql = sql.clone();
                let args = args.clone();
                Box::pin(async move { SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await })
            },
        )
        .await?;
        if deleted == 0 {
            return Ok(removed);
        }
        removed += deleted;
    }
}
