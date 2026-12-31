//! PrimeScryer: `ps_media_file_release`, what each file's release name said.
//! Writes join the transaction of the catalog write that causes them, and all
//! go through [`record_releases_tx`].
//!
//! A file's release row is written or removed only by a transaction that
//! holds the file's `media_files` row, so a catalog write runs before its
//! release row is touched. The backfill takes no file another one holds, so
//! no other write needs a lock of its own for it.

use std::collections::{BTreeSet, HashMap};

use scryer_application::{
    AppResult, InsertMediaFileInput, MediaFileRelease, MediaFileReleaseRow, ReleaseBackfill,
    ReleaseContent, ReleaseDataOrigin, ReleaseFileFacts, ReleaseNameHints, ReleaseNameSource,
    decide_media_file_release, derive_media_file_release, release_file_name, release_of_file,
};

use super::{file_tags::json_values, placeholders};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};

const ROWS_PER_STATEMENT: usize = 500;

/// Rows per table that one pass of the safety net reads.
pub(super) const ORPHAN_ROWS_PER_PASS: u32 = 5_000;

#[derive(Clone, Default)]
pub(super) struct OrphanFileDataCursor {
    releases: String,
    assignments: String,
    primaries: String,
}

/// The marker that every file cataloged before the table has its row.
const BACKFILL_MARKER: &str = "release_data";

const COLUMNS: &str = "media_file_id, original_name, name_source, release_group,
    streaming_service, source, edition, resolution, declared_audio, declared_audio_channels,
    is_remux, origin, size_bytes, source_signature_scheme, source_signature_value";

const COLUMN_COUNT: usize = 15;

/// The columns a catalog row's release data is read from.
const CATALOG_COLUMNS: &str = "m.id, m.file_path, m.size_bytes, m.source_signature_scheme,
    m.source_signature_value, m.release_group, m.source_type, m.edition,
    m.grabbed_release_title, m.scene_name, m.original_file_path";

const WITHOUT_RELEASE: &str =
    "NOT EXISTS (SELECT 1 FROM ps_media_file_release r WHERE r.media_file_id = m.id)";

const READ_COLUMNS: &str = "r.media_file_id, r.original_name, r.name_source, r.release_group,
    r.streaming_service, r.source, r.edition, r.resolution, r.declared_audio,
    r.declared_audio_channels, r.is_remux, r.origin";

/// What the data recorded for a file is read from, beside its catalog row.
#[derive(Clone, Copy)]
pub(crate) enum Incoming<'a> {
    /// The catalog row alone.
    Catalog(ReleaseDataOrigin),
    /// The catalog row, and what the import that just wrote it says.
    Import(&'a InsertMediaFileInput, &'a ReleaseContent),
    /// The kept data of the file a new name is a link to.
    Linked(&'a MediaFileRelease),
    /// A name per file id, from a history of the files' names.
    History(&'a HashMap<String, String>),
}

/// The catalog's order for locks and for reading ids in batches.
fn ordered(ids: &[String]) -> Vec<String> {
    ids.iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn text_args(ids: &[String]) -> Vec<SqlArg> {
    ids.iter().cloned().map(SqlArg::Text).collect()
}

/// The row a file's data asks for.
fn incoming_row(
    row: &SqlRow,
    incoming: Incoming<'_>,
) -> AppResult<Option<(MediaFileReleaseRow, ReleaseContent)>> {
    let file_id = row.text("id")?;
    let file_path = row.text("file_path")?;
    let release_group = row.opt_text("release_group")?;
    let source_type = row.opt_text("source_type")?;
    let edition = row.opt_text("edition")?;
    let grabbed = row.opt_text("grabbed_release_title")?;
    let scene = row.opt_text("scene_name")?;
    let original = row.opt_text("original_file_path")?;
    let catalog = ReleaseFileFacts {
        file_path: &file_path,
        original_file_path: original.as_deref(),
        release_group: release_group.as_deref(),
        source_type: source_type.as_deref(),
        edition: edition.as_deref(),
        grabbed_release_title: grabbed.as_deref(),
        scene_name: scene.as_deref(),
    };
    let (release, content) = match incoming {
        Incoming::Catalog(origin) => (release_of_file(catalog, origin), ReleaseContent::Keep),
        Incoming::Linked(release) => (release.clone(), ReleaseContent::Replace),
        Incoming::Import(input, content) => {
            // Where other content took the file's place, what the catalog
            // recorded of the old one does not describe it.
            let replaced = *content != ReleaseContent::Keep;
            let old = if replaced {
                ReleaseFileFacts::default()
            } else {
                catalog
            };
            let facts = ReleaseFileFacts {
                file_path: &input.file_path,
                original_file_path: input
                    .original_file_path
                    .as_deref()
                    .or(old.original_file_path),
                release_group: input.release_group.as_deref().or(old.release_group),
                source_type: input.source_type.as_deref().or(old.source_type),
                edition: input.edition.as_deref().or(old.edition),
                grabbed_release_title: input
                    .grabbed_release_title
                    .as_deref()
                    .or(old.grabbed_release_title),
                scene_name: input.scene_name.as_deref().or(old.scene_name),
            };
            let content = if replaced {
                ReleaseContent::Replace
            } else {
                ReleaseContent::Keep
            };
            (release_of_file(facts, ReleaseDataOrigin::Import), content)
        }
        Incoming::History(names) => {
            let Some(name) = names.get(&file_id) else {
                return Ok(None);
            };
            let release = derive_media_file_release(
                release_file_name(name),
                ReleaseNameSource::History,
                ReleaseDataOrigin::History,
                ReleaseNameHints::default(),
            );
            (release, ReleaseContent::Keep)
        }
    };
    Ok(Some((
        MediaFileReleaseRow {
            release,
            size_bytes: row.i64("size_bytes")?,
            signature_scheme: row.opt_text("source_signature_scheme")?,
            signature_value: row.opt_text("source_signature_value")?,
        },
        content,
    )))
}

/// What is kept for the file `file_id`, or what its catalog row says when
/// nothing is yet. `None` when the catalog no longer has the file. One
/// statement, so a rename committing meanwhile cannot come between the two.
pub(super) async fn release_of_source_tx(
    tx: &mut SqlTx<'_>,
    file_id: &str,
) -> AppResult<Option<MediaFileRelease>> {
    // `release_group` and `edition` are columns of both tables.
    let sql = format!(
        "SELECT {CATALOG_COLUMNS}, r.media_file_id AS kept_file, r.original_name,
                r.name_source, r.release_group AS kept_group, r.streaming_service,
                r.source, r.edition AS kept_edition, r.resolution, r.declared_audio,
                r.declared_audio_channels, r.is_remux, r.origin
           FROM media_files m
           LEFT JOIN ps_media_file_release r ON r.media_file_id = m.id
          WHERE m.id = {{}}"
    );
    let args = [SqlArg::Text(file_id.to_string())];
    let Some(row) = SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &args).await? else {
        return Ok(None);
    };
    if row.opt_text("kept_file")?.is_some() {
        return release_of_columns(&row, "kept_group", "kept_edition").map(Some);
    }
    Ok(
        incoming_row(&row, Incoming::Catalog(ReleaseDataOrigin::Import))?
            .map(|(row, _)| row.release),
    )
}

/// Records the release data of those of `file_ids` the catalog has, each row
/// decided by [`decide_media_file_release`]. The file rows are locked before
/// the kept ones are read. A file whose row already says it is not written.
/// Returns how many rows were written.
pub(crate) async fn record_releases_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
    incoming: Incoming<'_>,
) -> AppResult<u64> {
    let (files_lock, rows_lock) = match tx {
        SqlTx::Sqlite(_) => ("", ""),
        SqlTx::Postgres(_) => (
            " ORDER BY m.id COLLATE \"C\" FOR NO KEY UPDATE OF m",
            " ORDER BY media_file_id COLLATE \"C\" FOR UPDATE",
        ),
    };
    let mut written = 0;
    for chunk in ordered(file_ids).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT {CATALOG_COLUMNS} FROM media_files m WHERE m.id IN ({}){files_lock}",
            placeholders(chunk.len())
        );
        let files = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await?;
        let sql = format!(
            "SELECT {COLUMNS} FROM ps_media_file_release
              WHERE media_file_id IN ({}){rows_lock}",
            placeholders(chunk.len())
        );
        let mut kept = HashMap::new();
        for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await? {
            kept.insert(row.text("media_file_id")?, kept_row(&row)?);
        }
        let mut rows = Vec::new();
        for file in &files {
            let file_id = file.text("id")?;
            let Some((row, content)) = incoming_row(file, incoming)? else {
                continue;
            };
            if let Some(next) = decide_media_file_release(kept.get(&file_id), row, content) {
                rows.push((file_id, next));
            }
        }
        written += write_releases_tx(tx, &rows, &replace_row()).await?;
    }
    Ok(written)
}

/// The conflict clause that takes every column of the new row.
fn replace_row() -> String {
    let assignments = COLUMNS
        .split(',')
        .skip(1)
        .map(|column| format!("{0} = excluded.{0}", column.trim()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("DO UPDATE SET {assignments}")
}

/// What the catalog says of those of `file_ids` that have no row, read
/// before a rename changes their names. Nothing is locked.
pub(crate) async fn read_unkept_releases_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<Vec<(String, MediaFileReleaseRow)>> {
    let mut rows = Vec::new();
    for chunk in ordered(file_ids).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT {CATALOG_COLUMNS} FROM media_files m
              WHERE m.id IN ({}) AND {WITHOUT_RELEASE}",
            placeholders(chunk.len())
        );
        for file in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await? {
            let incoming = Incoming::Catalog(ReleaseDataOrigin::Backfill);
            if let Some((row, _)) = incoming_row(&file, incoming)? {
                rows.push((file.text("id")?, row));
            }
        }
    }
    Ok(rows)
}

/// Writes what [`read_unkept_releases_tx`] read, once the transaction has
/// renamed, and so holds, those files. A row written meanwhile stays.
pub(crate) async fn insert_unkept_releases_tx(
    tx: &mut SqlTx<'_>,
    rows: &[(String, MediaFileReleaseRow)],
) -> AppResult<()> {
    for chunk in rows.chunks(ROWS_PER_STATEMENT) {
        write_releases_tx(tx, chunk, "DO NOTHING").await?;
    }
    Ok(())
}

async fn write_releases_tx(
    tx: &mut SqlTx<'_>,
    rows: &[(String, MediaFileReleaseRow)],
    on_conflict: &str,
) -> AppResult<u64> {
    if rows.is_empty() {
        return Ok(0);
    }
    let values = vec![format!("({})", placeholders(COLUMN_COUNT)); rows.len()].join(", ");
    let sql = format!(
        "INSERT INTO ps_media_file_release ({COLUMNS}) VALUES {values}
         ON CONFLICT (media_file_id) {on_conflict}"
    );
    let args = rows
        .iter()
        .flat_map(|(file_id, row)| row_args(file_id, row))
        .collect::<Vec<_>>();
    SqlRuntime::execute(SqlExec::Tx(tx), &sql, &args).await
}

fn row_args(file_id: &str, row: &MediaFileReleaseRow) -> [SqlArg; COLUMN_COUNT] {
    let release = &row.release;
    [
        SqlArg::Text(file_id.to_string()),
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

fn release_of(row: &SqlRow) -> AppResult<MediaFileRelease> {
    release_of_columns(row, "release_group", "edition")
}

fn release_of_columns(row: &SqlRow, group: &str, edition: &str) -> AppResult<MediaFileRelease> {
    Ok(MediaFileRelease {
        original_name: row.text("original_name")?,
        name_source: ReleaseNameSource::parse(&row.text("name_source")?),
        release_group: row.opt_text(group)?,
        streaming_service: row.opt_text("streaming_service")?,
        source: row.opt_text("source")?,
        edition: row.opt_text(edition)?,
        resolution: row.opt_text("resolution")?,
        declared_audio: row.opt_text("declared_audio")?,
        declared_audio_channels: row.opt_text("declared_audio_channels")?,
        is_remux: row.i64("is_remux")? != 0,
        origin: ReleaseDataOrigin::parse(&row.text("origin")?),
    })
}

fn kept_row(row: &SqlRow) -> AppResult<MediaFileReleaseRow> {
    Ok(MediaFileReleaseRow {
        release: release_of(row)?,
        size_bytes: row.i64("size_bytes")?,
        signature_scheme: row.opt_text("source_signature_scheme")?,
        signature_value: row.opt_text("source_signature_value")?,
    })
}

/// The ids of the files of `title_ids`, read before the titles are deleted
/// and take them along. Nothing is locked: the deletion takes its own locks.
pub(crate) async fn release_files_of_titles_tx(
    tx: &mut SqlTx<'_>,
    title_ids: &[String],
) -> AppResult<Vec<String>> {
    let mut ids = Vec::new();
    for chunk in ordered(title_ids).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT id FROM media_files WHERE title_id IN ({})",
            placeholders(chunk.len())
        );
        for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await? {
            ids.push(row.text("id")?);
        }
    }
    Ok(ids)
}

/// The same for the files of a library's titles.
pub(crate) async fn release_files_of_library_tx(
    tx: &mut SqlTx<'_>,
    library_id: &str,
) -> AppResult<Vec<String>> {
    SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT m.id FROM media_files m JOIN titles t ON t.id = m.title_id
          WHERE t.library_id = {}",
        &[SqlArg::Text(library_id.to_string())],
    )
    .await?
    .iter()
    .map(|row| row.text("id"))
    .collect()
}

/// Removes fork-owned release data and tag assignments for catalog files
/// removed in this transaction or found orphaned. A file that moved elsewhere
/// keeps both.
pub(crate) async fn delete_removed_file_data_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    if file_ids.is_empty() {
        return Ok(());
    }
    for chunk in ordered(file_ids).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "DELETE FROM ps_media_file_release
              WHERE media_file_id IN ({})
                AND NOT EXISTS (SELECT 1 FROM media_files m
                                 WHERE m.id = ps_media_file_release.media_file_id)",
            placeholders(chunk.len())
        );
        SqlRuntime::execute(SqlExec::Tx(tx), &sql, &text_args(chunk)).await?;
    }
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let ids = json_values(postgres);
    tx.execute(
        &format!(
            "DELETE FROM ps_manual_primaries WHERE file_id IN ({ids})
        AND NOT EXISTS (SELECT 1 FROM media_files m WHERE m.id = ps_manual_primaries.file_id)"
        ),
        &[SqlArg::Json(serde_json::json!(file_ids))],
    )
    .await?;
    let assignments = format!(
        "FROM ps_file_tag_assignments
          WHERE file_id IN ({ids})
            AND NOT EXISTS (SELECT 1 FROM media_files m
                             WHERE m.id = ps_file_tag_assignments.file_id)"
    );
    let args = [SqlArg::Json(serde_json::json!(file_ids))];
    if postgres {
        // Use the same assignment lock order as deleting a tag definition.
        SqlRuntime::execute(
            SqlExec::Tx(tx),
            &format!("SELECT 1 {assignments} ORDER BY file_id, tag_id, rule_id FOR UPDATE"),
            &args,
        )
        .await?;
    }
    SqlRuntime::execute(SqlExec::Tx(tx), &format!("DELETE {assignments}"), &args).await?;
    Ok(())
}

/// The select that lists the values of one JSON array bind.
fn listed(datastore: &StoreDatastore) -> &'static str {
    match datastore {
        StoreDatastore::Postgres { .. } => "SELECT jsonb_array_elements_text({})",
        StoreDatastore::Sqlite { .. } => "SELECT value FROM json_each({})",
    }
}

/// The rows `from` selects for `ids`, in one statement: `from` takes the ids
/// as `{ids}`, one bind however many there are, and `extra` is the bind after.
async fn read_releases(
    datastore: &StoreDatastore,
    from: &str,
    ids: &[String],
    extra: Option<SqlArg>,
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let mut releases = HashMap::new();
    if ids.is_empty() {
        return Ok(releases);
    }
    let sql = format!(
        "SELECT {READ_COLUMNS} FROM {}",
        from.replace("{ids}", listed(datastore))
    );
    let mut args = vec![SqlArg::Json(serde_json::json!(ids))];
    args.extend(extra);
    for row in SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args).await? {
        releases.insert(row.text("media_file_id")?, release_of(&row)?);
    }
    Ok(releases)
}

pub(super) async fn list_releases(
    datastore: &StoreDatastore,
    file_ids: &[String],
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let from = "ps_media_file_release r WHERE r.media_file_id IN ({ids})";
    read_releases(datastore, from, file_ids, None).await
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
    let from = format!(
        "ps_media_file_release r
         JOIN media_files m ON m.id = r.media_file_id
         JOIN titles t ON t.id = m.title_id
        WHERE r.media_file_id IN ({{ids}}) AND t.library_id IN ({})",
        listed(datastore)
    );
    let libraries = SqlArg::Json(serde_json::json!(library_ids));
    read_releases(datastore, &from, file_ids, Some(libraries)).await
}

/// The files of `title_ids` a rename plans: the live ones, and with
/// `primary_only` those that are primary.
pub(super) async fn list_releases_for_titles(
    datastore: &StoreDatastore,
    title_ids: &[String],
    live: &str,
    primary_only: bool,
) -> AppResult<HashMap<String, MediaFileRelease>> {
    let primary = if primary_only {
        " AND (m.role = 'primary' OR EXISTS (SELECT 1 FROM file_episode_map fem
               WHERE fem.file_id = m.id AND fem.role = 'primary'))"
    } else {
        ""
    };
    let from = format!(
        "media_files m
         JOIN ps_media_file_release r ON r.media_file_id = m.id
         WHERE m.title_id IN ({{ids}}) AND {live}{primary}"
    );
    read_releases(datastore, &from, title_ids, None).await
}

/// One batch of the backfill, in id order after `after`. It waits for no one:
/// a file another transaction holds is skipped, and the end is recorded only
/// when no file is left without a row. It reads only such files, and writes
/// nothing when there is none to take.
pub(super) async fn backfill_releases(
    datastore: &StoreDatastore,
    after: Option<&str>,
    limit: u32,
) -> AppResult<ReleaseBackfill> {
    if after.is_none() {
        let done = SqlRuntime::fetch_optional(
            datastore.read_exec(),
            "SELECT name FROM ps_media_file_release_backfill WHERE name = {}",
            &[SqlArg::Text(BACKFILL_MARKER.to_string())],
        )
        .await?;
        if done.is_some() {
            return Ok(ReleaseBackfill::Done);
        }
    }
    let after = after.unwrap_or_default().to_string();
    let limit = i64::from(limit.max(1));
    let last =
        SqlRuntime::run_in_transaction(datastore, "backfill_media_file_releases", move |tx| {
            let after = after.clone();
            Box::pin(async move {
                // Only the holder of a file's row writes its release row, so
                // with these held nothing below can wait either.
                let lock = match tx {
                    SqlTx::Sqlite(_) => "",
                    SqlTx::Postgres(_) => " FOR NO KEY UPDATE OF m SKIP LOCKED",
                };
                let sql = format!(
                    "SELECT m.id FROM media_files m
                  WHERE m.id > {{}} AND {WITHOUT_RELEASE}
                  ORDER BY m.id LIMIT {{}}{lock}"
                );
                let args = [SqlArg::Text(after), SqlArg::I64(limit)];
                let ids = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args)
                    .await?
                    .iter()
                    .map(|row| row.text("id"))
                    .collect::<AppResult<Vec<_>>>()?;
                record_releases_tx(tx, &ids, Incoming::Catalog(ReleaseDataOrigin::Backfill))
                    .await?;
                Ok(ids.into_iter().max())
            })
        })
        .await?;
    if let Some(last) = last {
        return Ok(ReleaseBackfill::Next(last));
    }
    let left = format!("SELECT m.id FROM media_files m WHERE {WITHOUT_RELEASE} LIMIT 1");
    if SqlRuntime::fetch_optional(datastore.read_exec(), &left, &[])
        .await?
        .is_some()
    {
        return Ok(ReleaseBackfill::Waiting);
    }
    SqlRuntime::execute_write(
        datastore,
        "finish_media_file_release_backfill",
        "INSERT INTO ps_media_file_release_backfill (name) VALUES ({})
         ON CONFLICT (name) DO NOTHING",
        vec![SqlArg::Text(BACKFILL_MARKER.to_string())],
    )
    .await?;
    Ok(ReleaseBackfill::Done)
}

/// On Postgres, the titles of `file_ids` are locked before their files, all
/// of them in one order whatever the batches.
pub(super) async fn lock_titles_of_files_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    if !matches!(tx, SqlTx::Postgres(_)) {
        return Ok(());
    }
    let mut titles = Vec::new();
    for chunk in ordered(file_ids).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT title_id FROM media_files WHERE id IN ({})",
            placeholders(chunk.len())
        );
        for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await? {
            titles.push(row.text("title_id")?);
        }
    }
    for chunk in ordered(&titles).chunks(ROWS_PER_STATEMENT) {
        let sql = format!(
            "SELECT id FROM titles WHERE id IN ({})
              ORDER BY id COLLATE \"C\" FOR NO KEY UPDATE",
            placeholders(chunk.len())
        );
        SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &text_args(chunk)).await?;
    }
    Ok(())
}

pub(super) async fn save_release_history(
    datastore: &StoreDatastore,
    names: &[(String, String)],
) -> AppResult<u64> {
    if names.is_empty() {
        return Ok(0);
    }
    // One name per file.
    let names = names.iter().cloned().collect::<HashMap<_, _>>();
    SqlRuntime::run_in_transaction(datastore, "save_media_file_release_history", move |tx| {
        let names = names.clone();
        Box::pin(async move {
            let ids = names.keys().cloned().collect::<Vec<_>>();
            lock_titles_of_files_tx(tx, &ids).await?;
            // A file with no row yet first gets the one its catalog row says,
            // so a downloaded name recorded there is not lost to the history.
            record_releases_tx(tx, &ids, Incoming::Catalog(ReleaseDataOrigin::Backfill)).await?;
            record_releases_tx(tx, &ids, Incoming::History(&names)).await
        })
    })
    .await
}

/// Finds orphaned file data even when only one table has a row.
/// One pass reads at most `limit` rows from each table.
pub(super) async fn prune_orphan_file_data(
    datastore: &StoreDatastore,
    after: &OrphanFileDataCursor,
    limit: u32,
) -> AppResult<(u64, OrphanFileDataCursor)> {
    let limit = limit.clamp(1, ORPHAN_ROWS_PER_PASS);
    let mut orphans = BTreeSet::new();
    let releases = orphan_page(
        datastore,
        "ps_media_file_release",
        "media_file_id",
        &after.releases,
        limit,
        &mut orphans,
    )
    .await?;
    let assignments = orphan_page(
        datastore,
        "ps_file_tag_assignments",
        "file_id",
        &after.assignments,
        limit,
        &mut orphans,
    )
    .await?;
    let primaries = orphan_page(
        datastore,
        "ps_manual_primaries",
        "file_id",
        &after.primaries,
        limit,
        &mut orphans,
    )
    .await?;
    let next = OrphanFileDataCursor {
        primaries,
        releases,
        assignments,
    };
    if orphans.is_empty() {
        return Ok((0, next));
    }
    let orphans: Vec<_> = orphans.into_iter().collect();
    let removed = orphans.len() as u64;
    SqlRuntime::run_in_transaction(datastore, "prune_orphan_media_file_releases", move |tx| {
        let orphans = orphans.clone();
        Box::pin(async move { delete_removed_file_data_tx(tx, &orphans).await })
    })
    .await?;
    Ok((removed, next))
}

// Each scan key leads an index and uses the catalog collation.
async fn orphan_page(
    datastore: &StoreDatastore,
    table: &str,
    key: &str,
    after: &str,
    limit: u32,
    orphans: &mut BTreeSet<String>,
) -> AppResult<String> {
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        &format!(
            "SELECT r.{key} AS file_id,
                CAST(CASE WHEN EXISTS (SELECT 1 FROM media_files m
                                        WHERE m.id = r.{key})
                          THEN 1 ELSE 0 END AS BIGINT) AS present
               FROM {table} r
              WHERE r.{key} > {{}}
              ORDER BY r.{key} LIMIT {{}}"
        ),
        &[
            SqlArg::Text(after.to_string()),
            SqlArg::I64(i64::from(limit)),
        ],
    )
    .await?;
    let mut last = String::new();
    for row in &rows {
        last = row.text("file_id")?;
        if row.i64("present")? == 0 {
            orphans.insert(last.clone());
        }
    }
    // A short read reached the end. If a full page stops within a file's
    // assignments, the remaining rows share the same presence result.
    Ok(if rows.len() < limit as usize {
        String::new()
    } else {
        last
    })
}
