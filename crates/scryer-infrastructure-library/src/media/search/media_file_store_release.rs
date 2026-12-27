//! PrimeScryer: `ps_media_file_release`, what each file's release name said.
//! Writes join the transaction of the catalog write that causes them.

use std::collections::HashMap;

use scryer_application::{
    AppResult, InsertMediaFileInput, MediaFileRelease, ReleaseDataOrigin, ReleaseNameHints,
    ReleaseNameSource, derive_media_file_release, release_file_name, release_original_name,
};

use super::placeholders;
use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const ROWS_PER_STATEMENT: usize = 500;

/// Kept rows one pass of the safety net reads.
pub(super) const ORPHAN_ROWS_PER_PASS: u32 = 5_000;

/// The marker that every file cataloged before the table has its row.
const BACKFILL_MARKER: &str = "release_data";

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

/// The incoming file is not the size the kept row was read for.
const RESIZED: &str = "ps_media_file_release.size_bytes <> excluded.size_bytes";

/// Both rows have a signature and they differ.
const RESIGNED: &str = "(ps_media_file_release.source_signature_value IS NOT NULL
    AND excluded.source_signature_value IS NOT NULL
    AND (ps_media_file_release.source_signature_value <> excluded.source_signature_value
      OR COALESCE(ps_media_file_release.source_signature_scheme, '')
         <> COALESCE(excluded.source_signature_scheme, '')))";

/// The kept data is redone: the importer put another file in place, or a file
/// whose name was only ever the one at its path changed there. A rescan never
/// drops a downloaded name.
fn replaced() -> String {
    format!(
        "((excluded.origin = 'import'
              AND ({RESIZED} OR (excluded.name_source = 'download' AND {RESIGNED})))
          OR (excluded.origin = 'scan' AND excluded.name_source = 'current'
              AND ps_media_file_release.name_source = 'current'
              AND ({RESIZED} OR {RESIGNED})))"
    )
}

/// The incoming name is an earlier one than the kept row has.
const EARLIER_NAME: &str = "(excluded.name_source = 'download'
    AND (ps_media_file_release.name_source = 'current' OR excluded.origin = 'history'))";

const FACT_COLUMNS: [&str; 7] = [
    "release_group",
    "streaming_service",
    "source",
    "edition",
    "resolution",
    "declared_audio",
    "declared_audio_channels",
];

const COLUMNS: &str = "media_file_id, original_name, name_source, release_group,
    streaming_service, source, edition, resolution, declared_audio, declared_audio_channels,
    is_remux, origin, size_bytes, source_signature_scheme, source_signature_value";

const COLUMN_COUNT: usize = 15;

async fn insert_releases_tx(
    tx: &mut SqlTx<'_>,
    rows: &[ReleaseRow],
    on_conflict: &str,
) -> AppResult<u64> {
    let mut written = 0;
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        let values = vec![format!("({})", placeholders(COLUMN_COUNT)); chunk.len()].join(", ");
        let sql = format!(
            "INSERT INTO ps_media_file_release ({COLUMNS}) VALUES {values}
             ON CONFLICT (media_file_id) {on_conflict}"
        );
        let args = chunk.iter().flat_map(row_args).collect::<Vec<_>>();
        written += SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
    }
    Ok(written)
}

/// Keeps `rows`. A replaced file's row is redone; otherwise what is already
/// known stays unless an earlier name brings a value, and a rescan of an
/// unchanged file with nothing new writes nothing. Returns how many rows were
/// written.
pub(super) async fn keep_releases_tx(tx: &mut SqlTx<'_>, rows: &[ReleaseRow]) -> AppResult<u64> {
    let replaced = replaced();
    let identity = ["original_name", "name_source", "origin"].map(|column| {
        format!(
            "{column} = CASE WHEN {replaced} OR {EARLIER_NAME} THEN excluded.{column}
                 ELSE ps_media_file_release.{column} END"
        )
    });
    let facts = FACT_COLUMNS.map(|column| {
        format!(
            "{column} = CASE WHEN {replaced} THEN excluded.{column}
                 WHEN {EARLIER_NAME}
                 THEN COALESCE(excluded.{column}, ps_media_file_release.{column})
                 ELSE COALESCE(ps_media_file_release.{column}, excluded.{column}) END"
        )
    });
    let remux = format!(
        "is_remux = CASE WHEN {replaced} THEN excluded.is_remux
             WHEN ps_media_file_release.is_remux = 1 THEN 1
             ELSE excluded.is_remux END"
    );
    let gains = FACT_COLUMNS
        .map(|column| {
            format!("(ps_media_file_release.{column} IS NULL AND excluded.{column} IS NOT NULL)")
        })
        .join(" OR ");
    let assignments = identity
        .into_iter()
        .chain(facts)
        .chain([remux])
        .collect::<Vec<_>>()
        .join(", ");
    let on_conflict = format!(
        "DO UPDATE SET {assignments},
             size_bytes = excluded.size_bytes,
             source_signature_scheme = COALESCE(excluded.source_signature_scheme,
                 ps_media_file_release.source_signature_scheme),
             source_signature_value = COALESCE(excluded.source_signature_value,
                 ps_media_file_release.source_signature_value)
         WHERE {replaced} OR {EARLIER_NAME} OR {gains}
             OR (ps_media_file_release.is_remux = 0 AND excluded.is_remux = 1)
             OR (excluded.origin <> 'history' AND ({RESIZED} OR {RESIGNED}))"
    );
    insert_releases_tx(tx, rows, &on_conflict).await
}

fn row_args(row: &ReleaseRow) -> [SqlArg; COLUMN_COUNT] {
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
        SqlArg::OptText(release.declared_audio.clone()),
        SqlArg::OptText(release.declared_audio_channels.clone()),
        SqlArg::I64(i64::from(release.is_remux)),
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

/// A file read from the catalog alone, its original name chosen as an import
/// chooses it.
fn catalog_row(row: &SqlRow) -> AppResult<ReleaseRow> {
    let file_path = row.text("file_path")?;
    let release_group = row.opt_text("release_group")?;
    let source = row.opt_text("source_type")?;
    let edition = row.opt_text("edition")?;
    let grabbed = row.opt_text("grabbed_release_title")?;
    let scene = row.opt_text("scene_name")?;
    let original = row.opt_text("original_file_path")?;
    let (name, name_source) = release_original_name(&file_path, original.as_deref());
    let release = derive_media_file_release(
        name,
        name_source,
        ReleaseDataOrigin::Backfill,
        ReleaseNameHints {
            release_group: release_group.as_deref(),
            source: source.as_deref(),
            edition: edition.as_deref(),
            other_names: [grabbed.as_deref(), scene.as_deref()],
            current_name: Some(release_file_name(&file_path)),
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
/// that have none yet, so the name they have now is not lost. The file rows
/// are locked before they are read, and a row written meanwhile stays.
pub(crate) async fn keep_releases_before_rename_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    let lock = match tx {
        SqlTx::Sqlite(_) => "",
        SqlTx::Postgres(_) => " ORDER BY m.id COLLATE \"C\" FOR NO KEY UPDATE OF m",
    };
    let limit = max_binds(&SqlExec::Tx(tx));
    let (ids, per_statement) = id_list_statements(file_ids, 1, 0, limit, ROWS_PER_STATEMENT);
    for chunk in ids.chunks(per_statement) {
        if chunk.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT {CATALOG_COLUMNS} FROM media_files m
              WHERE m.id IN ({}) AND {WITHOUT_RELEASE}{lock}",
            placeholders(chunk.len())
        );
        let args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
            .await?
            .iter()
            .map(catalog_row)
            .collect::<AppResult<Vec<_>>>()?;
        insert_releases_tx(tx, &rows, "DO NOTHING").await?;
    }
    Ok(())
}

/// Before a cataloged file takes `size_bytes` and a signature on a rescan: a
/// downloaded name stays with them; a name that was only the one at the path
/// is read again from that path. Writes nothing when neither changed.
pub(super) async fn follow_changed_file_tx(
    tx: &mut SqlTx<'_>,
    file_id: &str,
    size_bytes: i64,
    signature_scheme: Option<String>,
    signature_value: Option<String>,
) -> AppResult<()> {
    let Some(row) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT m.file_path, r.name_source, r.size_bytes, r.source_signature_scheme,
                r.source_signature_value
           FROM ps_media_file_release r
           JOIN media_files m ON m.id = r.media_file_id
          WHERE r.media_file_id = {}",
        &[SqlArg::Text(file_id.to_string())],
    )
    .await?
    else {
        return Ok(());
    };
    let kept_value = row.opt_text("source_signature_value")?;
    let resigned = kept_value.is_some()
        && signature_value.is_some()
        && (kept_value != signature_value
            || row.opt_text("source_signature_scheme")? != signature_scheme);
    if row.i64("size_bytes")? == size_bytes && !resigned {
        return Ok(());
    }
    if ReleaseNameSource::parse(&row.text("name_source")?) == ReleaseNameSource::Download {
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            "UPDATE ps_media_file_release
                SET size_bytes = {},
                    source_signature_scheme = COALESCE({}, source_signature_scheme),
                    source_signature_value = COALESCE({}, source_signature_value)
              WHERE media_file_id = {}",
            &[
                SqlArg::I64(size_bytes),
                SqlArg::OptText(signature_scheme),
                SqlArg::OptText(signature_value),
                SqlArg::Text(file_id.to_string()),
            ],
        )
        .await?;
        return Ok(());
    }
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

/// Removes the rows of those of `file_ids` the transaction has removed from
/// the catalog.
pub(crate) async fn delete_releases_of_removed_files_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    let limit = max_binds(&SqlExec::Tx(tx));
    let (ids, per_statement) = id_list_statements(file_ids, 1, 0, limit, ROWS_PER_STATEMENT);
    for chunk in ids.chunks(per_statement) {
        if chunk.is_empty() {
            continue;
        }
        let sql = format!(
            "DELETE FROM ps_media_file_release
              WHERE media_file_id IN ({})
                AND NOT EXISTS (SELECT 1 FROM media_files m
                                 WHERE m.id = ps_media_file_release.media_file_id)",
            placeholders(chunk.len())
        );
        let args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
    }
    Ok(())
}

/// Removes the rows of the files of `title_ids`, before the titles are
/// deleted and take their files with them.
pub(crate) async fn delete_releases_of_titles_tx(
    tx: &mut SqlTx<'_>,
    title_ids: &[String],
) -> AppResult<()> {
    if title_ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "DELETE FROM ps_media_file_release WHERE media_file_id IN
             (SELECT id FROM media_files WHERE title_id IN ({}))",
        placeholders(title_ids.len())
    );
    let args = title_ids
        .iter()
        .cloned()
        .map(SqlArg::Text)
        .collect::<Vec<_>>();
    SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await?;
    Ok(())
}

/// Removes the rows of the files of a library's titles, before it is deleted.
pub(crate) async fn delete_releases_of_library_tx(
    tx: &mut SqlTx<'_>,
    library_id: &str,
) -> AppResult<()> {
    SqlRuntime::execute(
        SqlExec::Tx(tx),
        "DELETE FROM ps_media_file_release WHERE media_file_id IN
             (SELECT m.id FROM media_files m
                JOIN titles t ON t.id = m.title_id
               WHERE t.library_id = {})",
        &[SqlArg::Text(library_id.to_string())],
    )
    .await?;
    Ok(())
}

const READ_COLUMNS: &str = "r.media_file_id, r.original_name, r.name_source, r.release_group,
    r.streaming_service, r.source, r.edition, r.resolution, r.declared_audio,
    r.declared_audio_channels, r.is_remux, r.origin";

fn release_of(row: &SqlRow) -> AppResult<(String, MediaFileRelease)> {
    Ok((
        row.text("media_file_id")?,
        MediaFileRelease {
            original_name: row.text("original_name")?,
            name_source: ReleaseNameSource::parse(&row.text("name_source")?),
            release_group: row.opt_text("release_group")?,
            streaming_service: row.opt_text("streaming_service")?,
            source: row.opt_text("source")?,
            edition: row.opt_text("edition")?,
            resolution: row.opt_text("resolution")?,
            declared_audio: row.opt_text("declared_audio")?,
            declared_audio_channels: row.opt_text("declared_audio_channels")?,
            is_remux: row.i64("is_remux")? != 0,
            origin: ReleaseDataOrigin::parse(&row.text("origin")?),
        },
    ))
}

/// The rows `from` selects for `ids`, in as many statements as the binds
/// need. `from` takes the id list as `{ids}` and then `extra`.
async fn read_releases(
    datastore: &StoreDatastore,
    from: &str,
    ids: &[String],
    extra: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let limit = max_binds(&datastore.read_exec());
    let (ids, per_statement) = id_list_statements(ids, 1, extra.len(), limit, ROWS_PER_STATEMENT);
    let mut releases = HashMap::new();
    for chunk in ids.chunks(per_statement) {
        if chunk.is_empty() {
            continue;
        }
        let sql = format!(
            "SELECT {READ_COLUMNS} FROM {}",
            from.replace("{ids}", &placeholders(chunk.len()))
                .replace("{extra}", &placeholders(extra.len()))
        );
        let args = chunk
            .iter()
            .chain(extra)
            .cloned()
            .map(SqlArg::Text)
            .collect::<Vec<_>>();
        for row in SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await? {
            let (file_id, release) = release_of(&row)?;
            releases.insert(file_id, release);
        }
    }
    Ok(releases)
}

pub(super) async fn list_releases(
    datastore: &StoreDatastore,
    file_ids: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let from = "ps_media_file_release r WHERE r.media_file_id IN ({ids})";
    read_releases(datastore, from, file_ids, &[]).await
}

/// The library is judged by the same statement that reads the data.
pub(super) async fn list_releases_in_libraries(
    datastore: &StoreDatastore,
    file_ids: &[String],
    library_ids: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    if library_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let from = "ps_media_file_release r
        JOIN media_files m ON m.id = r.media_file_id
        JOIN titles t ON t.id = m.title_id
       WHERE r.media_file_id IN ({ids}) AND t.library_id IN ({extra})";
    read_releases(datastore, from, file_ids, library_ids).await
}

pub(super) async fn list_releases_for_titles(
    datastore: &StoreDatastore,
    title_ids: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let from = "media_files m
        JOIN ps_media_file_release r ON r.media_file_id = m.id
       WHERE m.title_id IN ({ids})";
    read_releases(datastore, from, title_ids, &[]).await
}

/// One batch of the backfill, in id order after `after`. Reads only files
/// with no row. Reaching the end is recorded, and nothing is read or written
/// again until a restore clears that record.
pub(super) async fn backfill_releases(
    datastore: &StoreDatastore,
    after: Option<&str>,
    limit: u32,
) -> AppResult<Option<String>> {
    if after.is_none() {
        let done = SqlRuntime::fetch_optional(
            datastore.read_exec(),
            "SELECT name FROM ps_media_file_release_backfill WHERE name = {}",
            &[SqlArg::Text(BACKFILL_MARKER.to_string())],
        )
        .await?;
        if done.is_some() {
            return Ok(None);
        }
    }
    let sql = format!(
        "SELECT m.id FROM media_files m
          WHERE m.id > {{}} AND {WITHOUT_RELEASE}
          ORDER BY m.id LIMIT {{}}"
    );
    let ids = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &sql,
        &[
            SqlArg::Text(after.unwrap_or_default().to_string()),
            SqlArg::I64(i64::from(limit.max(1))),
        ],
    )
    .await?
    .iter()
    .map(|row| row.text("id"))
    .collect::<AppResult<Vec<_>>>()?;
    let Some(last) = ids.last().cloned() else {
        SqlRuntime::execute_write(
            datastore,
            "finish_media_file_release_backfill",
            "INSERT INTO ps_media_file_release_backfill (name) VALUES ({})
             ON CONFLICT (name) DO NOTHING",
            vec![SqlArg::Text(BACKFILL_MARKER.to_string())],
        )
        .await?;
        return Ok(None);
    };
    SqlRuntime::run_in_transaction(datastore, "backfill_media_file_releases", move |tx| {
        let ids = ids.clone();
        Box::pin(async move {
            lock_titles_of_files_tx(tx, &ids).await?;
            keep_releases_before_rename_tx(tx, &ids).await
        })
    })
    .await?;
    Ok(Some(last))
}

/// On Postgres, the titles of `file_ids` are locked before their files, in
/// the order the catalog's own writes take them.
async fn lock_titles_of_files_tx(tx: &mut SqlTx<'_>, file_ids: &[String]) -> AppResult<()> {
    if file_ids.is_empty() || !matches!(tx, SqlTx::Postgres(_)) {
        return Ok(());
    }
    let sql = format!(
        "SELECT id FROM titles
          WHERE id IN (SELECT title_id FROM media_files WHERE id IN ({}))
          ORDER BY id COLLATE \"C\" FOR NO KEY UPDATE",
        placeholders(file_ids.len())
    );
    let args = file_ids
        .iter()
        .cloned()
        .map(SqlArg::Text)
        .collect::<Vec<_>>();
    SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
    Ok(())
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
            lock_titles_of_files_tx(tx, &ids).await?;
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

/// The safety net for a row whose file left the catalog by a path that did
/// not remove it. One pass reads at most `limit` rows after `after` and
/// returns how many it removed and where the next pass starts.
pub(super) async fn prune_orphan_releases(
    datastore: &StoreDatastore,
    after: &str,
    limit: u32,
) -> AppResult<(u64, String)> {
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT r.media_file_id,
                CAST(CASE WHEN EXISTS (SELECT 1 FROM media_files m
                                        WHERE m.id = r.media_file_id)
                          THEN 1 ELSE 0 END AS BIGINT) AS present
           FROM ps_media_file_release r
          WHERE r.media_file_id > {}
          ORDER BY r.media_file_id LIMIT {}",
        &[
            SqlArg::Text(after.to_string()),
            SqlArg::I64(i64::from(limit.max(1))),
        ],
    )
    .await?;
    let mut orphans = Vec::new();
    let mut last = String::new();
    for row in &rows {
        last = row.text("media_file_id")?;
        if row.i64("present")? == 0 {
            orphans.push(last.clone());
        }
    }
    // A short read reached the end: the next pass starts over.
    let next = if rows.len() < limit as usize {
        String::new()
    } else {
        last
    };
    if orphans.is_empty() {
        return Ok((0, next));
    }
    let removed = orphans.len() as u64;
    SqlRuntime::run_in_transaction(datastore, "prune_orphan_media_file_releases", move |tx| {
        let orphans = orphans.clone();
        Box::pin(async move { delete_releases_of_removed_files_tx(tx, &orphans).await })
    })
    .await?;
    Ok((removed, next))
}
