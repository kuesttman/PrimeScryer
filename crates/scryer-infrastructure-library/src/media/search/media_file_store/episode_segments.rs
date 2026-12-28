use super::*;
use crate::media::catalog_sources::time_arg;
use scryer_application::episode_file_segments::{
    self as segments, SegmentApply, SegmentInput, SegmentLink, SegmentPage, SegmentPosition,
    SegmentPreview, SegmentRecord, SegmentRevert, SegmentRevertMode, SegmentRow, SegmentRun,
    SegmentStatus,
};
use scryer_application::episode_segments_refusal as refusal;
use scryer_application::location::execution::IdenticalMediaCopy;
use scryer_application::location::merge::map::MergeIdentityMap;
use scryer_domain::{MediaFacet, Title};
use serde::Serialize;
use std::collections::BTreeMap;

const CHUNK: usize = 500;

fn again<'tx, 'db>(exec: &'tx mut SqlExec<'_, 'db>) -> SqlExec<'tx, 'db> {
    match exec {
        SqlExec::Target(target) => SqlExec::Target(*target),
        SqlExec::Tx(tx) => SqlExec::Tx(&mut **tx),
    }
}

fn read_chunk(len: usize, width: usize, exec: &SqlExec<'_, '_>) -> usize {
    let capacity = (max_binds(exec) / width).max(1);
    if len <= capacity {
        len.max(1)
    } else {
        CHUNK.min(capacity)
    }
}

fn text_args<'a>(values: impl IntoIterator<Item = &'a String>) -> Vec<SqlArg> {
    values.into_iter().cloned().map(SqlArg::Text).collect()
}

fn json(value: &impl Serialize) -> AppResult<String> {
    serde_json::to_string(value).map_err(repo_err)
}

pub(crate) async fn title_has_active_segments(
    exec: SqlExec<'_, '_>,
    title_id: &str,
) -> AppResult<bool> {
    Ok(SqlRuntime::fetch_optional(
        exec,
        "SELECT 1 FROM ps_episode_file_segments s
         JOIN media_files mf ON mf.id = s.file_id AND mf.title_id = s.title_id
         WHERE s.title_id = {} AND s.reverted_at IS NULL LIMIT 1",
        &[SqlArg::Text(title_id.to_owned())],
    )
    .await?
    .is_some())
}

pub(super) async fn ordered_active_episodes(
    mut exec: SqlExec<'_, '_>,
    ids: &[String],
) -> AppResult<HashMap<String, Vec<String>>> {
    let mut episodes: HashMap<String, Vec<String>> = HashMap::new();
    let (ids, per_statement) = id_list_statements(ids, 1, 0, max_binds(&exec), CHUNK);
    for chunk in ids.chunks(per_statement) {
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT s.file_id, l.episode_id FROM ps_episode_file_segments s
                 JOIN ps_episode_file_segment_links l ON l.segment_id = s.id
                 WHERE s.reverted_at IS NULL AND l.snapshot = 'after'
                   AND s.file_id IN ({})
                 ORDER BY s.file_id, l.ordinal",
                placeholders(chunk.len())
            ),
            &text_args(chunk),
        )
        .await?;
        for row in rows {
            episodes
                .entry(row.text("file_id")?)
                .or_default()
                .push(row.text("episode_id")?);
        }
    }
    Ok(episodes)
}

pub(super) async fn list_records(
    mut exec: SqlExec<'_, '_>,
    title_id: &str,
    page: SegmentPage,
) -> AppResult<Vec<SegmentRecord>> {
    let join = if page.status || page.file_path || page.file_exists {
        "LEFT JOIN media_files mf ON mf.id = s.file_id AND mf.title_id = s.title_id"
    } else {
        ""
    };
    let positions = if page.positions { ", s.positions" } else { "" };
    let file_id = if page.file_id { ", s.file_id" } else { "" };
    let record_id = if page.positions { ", s.id" } else { "" };
    let path = if page.file_path {
        ", COALESCE(mf.file_path, s.file_path) AS file_path"
    } else {
        ""
    };
    let status = if page.status {
        ", CASE WHEN s.protection_ended = 1 THEN 1
                WHEN s.reverted_at IS NOT NULL THEN 2
                WHEN mf.id IS NULL THEN 3
                ELSE 0 END AS status"
    } else {
        ""
    };
    let exists = if page.file_exists {
        ", mf.id IS NOT NULL AS file_exists"
    } else {
        ""
    };
    let rows = SqlRuntime::fetch_all(
        again(&mut exec),
        &format!(
            "SELECT s.library_id {record_id}{file_id}{positions}{path}{status}{exists}
             FROM ps_episode_file_segments s {join}
             WHERE s.title_id = {{}} ORDER BY s.id LIMIT {{}} OFFSET {{}}"
        ),
        &[
            SqlArg::Text(title_id.to_owned()),
            SqlArg::I32(page.limit),
            SqlArg::I32(page.offset),
        ],
    )
    .await?;

    // Records written by migration 0013 have the ordered episode IDs only.
    let mut legacy = HashMap::<String, Vec<SegmentPosition>>::new();
    if page.positions {
        for row in &rows {
            if row.opt_text("positions")?.is_none() {
                legacy.insert(row.text("id")?, Vec::new());
            }
        }
    }
    if !legacy.is_empty() {
        let rows = SqlRuntime::fetch_all(
            exec,
            &format!(
                "SELECT l.segment_id, e.season_number, e.episode_number
                 FROM ps_episode_file_segment_links l JOIN episodes e ON e.id = l.episode_id
                 WHERE l.snapshot = 'after' AND l.segment_id IN ({})
                 ORDER BY l.segment_id, l.ordinal",
                placeholders(legacy.len())
            ),
            &text_args(legacy.keys()),
        )
        .await?;
        for row in rows {
            let parse = |column| -> AppResult<Option<i32>> {
                Ok(row.opt_text(column)?.and_then(|number| number.parse().ok()))
            };
            if let (Some(season), Some(episode)) =
                (parse("season_number")?, parse("episode_number")?)
            {
                legacy
                    .get_mut(&row.text("segment_id")?)
                    .expect("requested segment")
                    .push(SegmentPosition { season, episode });
            }
        }
    }
    rows.into_iter()
        .map(|row| {
            let positions = if page.positions {
                match row.opt_text("positions")? {
                    Some(value) => serde_json::from_str(&value).map_err(repo_err)?,
                    None => legacy.remove(&row.text("id")?).unwrap_or_default(),
                }
            } else {
                Vec::new()
            };
            let status = match if page.status { row.i32("status")? } else { 0 } {
                1 => SegmentStatus::Ended,
                2 => SegmentStatus::Reverted,
                3 => SegmentStatus::Orphaned,
                _ => SegmentStatus::Active,
            };
            Ok(SegmentRecord {
                file_id: if page.file_id {
                    row.text("file_id")?
                } else {
                    String::new()
                },
                title_id: title_id.to_owned(),
                library_id: row.text("library_id")?,
                file_path: if page.file_path {
                    row.text("file_path")?
                } else {
                    String::new()
                },
                file_exists: page.file_exists && row.bool("file_exists")?,
                positions,
                status,
            })
        })
        .collect()
}

pub(crate) async fn protected_files(
    mut exec: SqlExec<'_, '_>,
    ids: &[String],
) -> AppResult<HashSet<String>> {
    let mut protected = HashSet::new();
    let (ids, per_statement) = id_list_statements(ids, 1, 0, max_binds(&exec), CHUNK);
    for chunk in ids.chunks(per_statement) {
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT file_id FROM ps_episode_file_segments
                 WHERE reverted_at IS NULL AND file_id IN ({})",
                placeholders(chunk.len())
            ),
            &text_args(chunk),
        )
        .await?;
        for row in rows {
            protected.insert(row.text("file_id")?);
        }
    }
    Ok(protected)
}

pub(super) async fn require_unprotected_tx(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
) -> AppResult<()> {
    if !protected_files(SqlExec::Tx(tx), file_ids).await?.is_empty() {
        return Err(segments::protected_error());
    }
    Ok(())
}

pub(super) fn replacement_links_changed() -> AppError {
    AppError::validation_refused(
        refusal::REPLACEMENT_LINKS_CHANGED,
        "The surviving file must keep the original file's episode links and roles.",
    )
}

pub(super) async fn check_manual_coverage(
    datastore: &StoreDatastore,
    old: &TitleMediaFile,
    episode_ids: &[String],
    superseded: &[String],
    staged_file_id: Option<&str>,
) -> AppResult<()> {
    if protected_files(datastore.read_exec(), std::slice::from_ref(&old.id))
        .await?
        .is_empty()
    {
        return Ok(());
    }
    let ids = std::iter::once(old.id.clone())
        .chain(staged_file_id.map(str::to_owned))
        .collect();
    let all_links = current_links(datastore.read_exec(), &ids).await?;
    let old_links = all_links.get(&old.id).map_or(&[][..], Vec::as_slice);
    if old_links.is_empty()
        || old_links
            .iter()
            .map(|link| &link.episode_id)
            .ne(episode_ids)
    {
        return Err(replacement_links_changed());
    }
    if let Some(staged_file_id) = staged_file_id {
        let staged_links = all_links.get(staged_file_id).map_or(&[][..], Vec::as_slice);
        if old_links.len() != staged_links.len()
            || old_links.iter().zip(staged_links).any(|(old, staged)| {
                old.episode_id != staged.episode_id
                    || (!old.role.is_primary() && staged.role.is_primary())
            })
        {
            return Err(replacement_links_changed());
        }
    }

    // Another replaced primary of this profile would hand its role to the
    // replacement too, changing a segment the original held as additional.
    let additional = old_links
        .iter()
        .filter(|link| !link.role.is_primary())
        .map(|link| link.episode_id.as_str())
        .collect::<HashSet<_>>();
    if !additional.is_empty() {
        let exec = datastore.read_exec();
        let (ids, size) = id_list_statements(superseded, 1, 1, max_binds(&exec), CHUNK);
        for chunk in ids.chunks(size) {
            let mut args = text_args(chunk);
            args.push(SqlArg::Text(old.profile_slot.as_str().to_owned()));
            let rows = SqlRuntime::fetch_all(
                datastore.read_exec(),
                &format!(
                    "SELECT DISTINCT episode_id FROM file_episode_map
                       WHERE file_id IN ({}) AND role = 'primary' AND profile_slot = {{}}",
                    placeholders(chunk.len())
                ),
                &args,
            )
            .await?;
            for row in rows {
                if additional.contains(row.text("episode_id")?.as_str()) {
                    return Err(replacement_links_changed());
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn conflicting_identical_copies(
    datastore: &StoreDatastore,
    copies: &[IdenticalMediaCopy],
    maps: &BTreeMap<&str, &MergeIdentityMap>,
) -> AppResult<Vec<usize>> {
    let mut exec = datastore.read_exec();
    let protected = protected_copy_sources(again(&mut exec), copies).await?;
    let ids = copy_file_ids(
        copies
            .iter()
            .filter(|copy| protected.contains(&copy.source_id)),
    );
    let files = reversal_files(again(&mut exec), &ids).await?;
    conflicting_copy_segments(exec, copies, maps, &protected, &files).await
}

fn copy_file_ids<'a>(copies: impl IntoIterator<Item = &'a IdenticalMediaCopy>) -> BTreeSet<String> {
    copies
        .into_iter()
        .flat_map(|copy| [copy.source_id.clone(), copy.survivor_id.clone()])
        .collect()
}

async fn protected_copy_sources(
    exec: SqlExec<'_, '_>,
    copies: &[IdenticalMediaCopy],
) -> AppResult<HashSet<String>> {
    let ids = copies
        .iter()
        .map(|copy| copy.source_id.clone())
        .collect::<Vec<_>>();
    protected_files(exec, &ids).await
}

async fn conflicting_copy_segments(
    mut exec: SqlExec<'_, '_>,
    copies: &[IdenticalMediaCopy],
    maps: &BTreeMap<&str, &MergeIdentityMap>,
    protected: &HashSet<String>,
    files: &HashMap<String, ReversalFile>,
) -> AppResult<Vec<usize>> {
    if protected.is_empty() {
        return Ok(Vec::new());
    }
    let mut survivor_counts = HashMap::new();
    let protected_copies = copies
        .iter()
        .enumerate()
        .filter(|(_, copy)| protected.contains(&copy.source_id))
        .collect::<Vec<_>>();
    for (_, copy) in &protected_copies {
        *survivor_counts
            .entry(copy.survivor_id.as_str())
            .or_insert(0_usize) += 1;
    }
    let survivors = survivor_counts
        .keys()
        .map(|id| (*id).to_owned())
        .collect::<Vec<_>>();
    let protected_survivors = protected_files(again(&mut exec), &survivors).await?;
    let links = current_links(
        exec,
        &copy_file_ids(protected_copies.iter().map(|(_, copy)| *copy)),
    )
    .await?;
    let mut conflicts = Vec::new();
    for (index, copy) in protected_copies {
        if protected_survivors.contains(&copy.survivor_id)
            || survivor_counts[copy.survivor_id.as_str()] > 1
        {
            conflicts.push(index);
            continue;
        }
        let (Some(source), Some(survivor), Some(source_links), Some(survivor_links)) = (
            files.get(&copy.source_id),
            files.get(&copy.survivor_id),
            links.get(&copy.source_id),
            links.get(&copy.survivor_id),
        ) else {
            conflicts.push(index);
            continue;
        };
        let map = maps.get(copy.source_title_id.as_str());
        let owner = map.map_or(copy.source_title_id.as_str(), |map| {
            map.destination_title_id.as_str()
        });
        let mut projected = source_links
            .iter()
            .map(|link| {
                let episode = match map {
                    Some(map) => map.episode(&link.episode_id),
                    None => Some(link.episode_id.as_str()),
                };
                (episode, link.role, link.is_filler)
            })
            .collect::<Vec<_>>();
        projected.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        if source.title_id != copy.source_title_id
            || survivor.title_id != owner
            || source.slot != survivor.slot
            || projected.into_iter().ne(survivor_links
                .iter()
                .map(|link| (Some(link.episode_id.as_str()), link.role, link.is_filler)))
        {
            conflicts.push(index);
        }
    }
    Ok(conflicts)
}

pub(super) async fn reconcile_identical_copies(
    tx: &mut SqlTx<'_>,
    copies: &[IdenticalMediaCopy],
    owner_title_id: &str,
    map: Option<&MergeIdentityMap>,
) -> AppResult<()> {
    let Some(first) = copies.first() else {
        return Ok(());
    };
    let source_title_id = first.source_title_id.as_str();
    if matches!(tx, SqlTx::Postgres(_)) {
        tx.execute(
            r#"SELECT id FROM titles WHERE id IN ({}, {})
                  ORDER BY id COLLATE "C" FOR NO KEY UPDATE"#,
            &[
                SqlArg::Text(source_title_id.to_owned()),
                SqlArg::Text(owner_title_id.to_owned()),
            ],
        )
        .await?;
    }
    let files = reversal_files(SqlExec::Tx(tx), &copy_file_ids(copies)).await?;
    let protected = protected_copy_sources(SqlExec::Tx(tx), copies).await?;
    let maps = map.into_iter().map(|map| (source_title_id, map)).collect();
    if let Some(&index) =
        conflicting_copy_segments(SqlExec::Tx(tx), copies, &maps, &protected, &files)
            .await?
            .first()
    {
        return Err(copies[index].segment_conflict());
    }
    let removed = copies
        .iter()
        .filter(|copy| files.contains_key(&copy.source_id))
        .map(|copy| copy.source_id.clone())
        .collect::<HashSet<_>>();
    for copy in copies {
        if copy.source_title_id != source_title_id
            || removed.contains(&copy.survivor_id)
            || !files.get(&copy.survivor_id).is_some_and(|file| {
                file.title_id == owner_title_id && file.path == copy.survivor_path
            })
            || files.get(&copy.source_id).is_some_and(|file| {
                file.title_id != source_title_id || file.path != copy.source_path
            })
        {
            return Err(segments::stale_error());
        }
    }
    // Rebase the saved links before moving their records across titles.
    if let Some(map) = map {
        let ids = protected.iter().cloned().collect::<Vec<_>>();
        remap_segment_episodes(tx, &ids, map).await?;
    }
    let transferring = copies
        .iter()
        .filter(|copy| protected.contains(&copy.source_id))
        .collect::<Vec<_>>();
    for chunk in transferring.chunks(CHUNK) {
        let values = vec!["({}, {})"; chunk.len()].join(", ");
        let args = chunk
            .iter()
            .flat_map(|copy| {
                [
                    SqlArg::Text(copy.source_id.clone()),
                    SqlArg::Text(copy.survivor_id.clone()),
                ]
            })
            .collect::<Vec<_>>();
        let updated = tx
            .execute(
                &format!(
                    "WITH copied(source_id, survivor_id) AS (VALUES {values})
                 UPDATE ps_episode_file_segments AS s SET
                    file_id = survivor.id, file_path = survivor.file_path,
                    title_id = survivor.title_id, library_id = t.library_id
                   FROM copied
                   JOIN media_files survivor ON survivor.id = copied.survivor_id
                   JOIN titles t ON t.id = survivor.title_id
                  WHERE s.file_id = copied.source_id AND s.reverted_at IS NULL"
                ),
                &args,
            )
            .await?;
        if updated != chunk.len() as u64 {
            return Err(segments::stale_error());
        }
    }
    let removed = removed.into_iter().collect::<Vec<_>>();
    for chunk in removed.chunks(CHUNK) {
        let count = tx
            .execute(
                &format!(
                    "DELETE FROM media_files WHERE id IN ({})
                   AND NOT EXISTS (SELECT 1 FROM ps_file_operations
                        WHERE file_id = media_files.id AND closed_at IS NULL)
                   AND NOT EXISTS (SELECT 1 FROM ps_episode_file_segments
                        WHERE file_id = media_files.id AND reverted_at IS NULL)",
                    placeholders(chunk.len())
                ),
                &text_args(chunk),
            )
            .await?;
        if count != chunk.len() as u64 {
            return Err(scryer_application::file_journal::open_moves_refusal());
        }
    }
    release::delete_removed_file_data_tx(tx, &removed).await
}

/// Rebase both snapshots using the same episode identity map as the file links.
pub(crate) async fn remap_segment_episodes(
    tx: &mut SqlTx<'_>,
    file_ids: &[String],
    map: &MergeIdentityMap,
) -> AppResult<()> {
    for files in file_ids.chunks(CHUNK) {
        let rows = SqlRuntime::fetch_all(
            SqlExec::Tx(tx),
            &format!(
                "SELECT l.segment_id, l.snapshot, l.ordinal, l.episode_id
                   FROM ps_episode_file_segments s
                   JOIN ps_episode_file_segment_links l ON l.segment_id = s.id
                  WHERE s.file_id IN ({}) AND s.reverted_at IS NULL",
                placeholders(files.len())
            ),
            &text_args(files),
        )
        .await?;
        let mut changes = Vec::new();
        for row in rows {
            if let Some(into) = map.episode(&row.text("episode_id")?) {
                changes.push([
                    SqlArg::Text(row.text("segment_id")?),
                    SqlArg::Text(row.text("snapshot")?),
                    SqlArg::I64(row.i64("ordinal")?),
                    SqlArg::Text(into.to_owned()),
                ]);
            }
        }
        for chunk in changes.chunks(200) {
            let values = vec!["({}, {}, {}, {})"; chunk.len()].join(", ");
            tx.execute(
                &format!(
                    "WITH mapped(segment_id, snapshot, ordinal, episode_id) AS (VALUES {values})
                     UPDATE ps_episode_file_segment_links AS l SET episode_id = mapped.episode_id
                       FROM mapped WHERE l.segment_id = mapped.segment_id
                          AND l.snapshot = mapped.snapshot AND l.ordinal = mapped.ordinal"
                ),
                &chunk.iter().flatten().cloned().collect::<Vec<_>>(),
            )
            .await?;
        }
    }
    Ok(())
}

/// Keep protection on every other incumbent and verify the selected file
/// would have exactly the same episode coverage and roles after the swap.
pub(super) async fn prepare_upgrade_transfer(
    tx: &mut SqlTx<'_>,
    old: &String,
    replacement: &String,
    replaced: &[String],
    primary_episodes: &[String],
    operator_selected: bool,
) -> AppResult<bool> {
    let mut ids = replaced.to_vec();
    ids.push(replacement.clone());
    let protected = protected_files(SqlExec::Tx(tx), &ids).await?;
    if protected.iter().any(|id| !operator_selected || id != old) {
        return Err(segments::protected_error());
    }
    if !protected.contains(old) {
        return Ok(false);
    }

    let same_owner = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT 1 FROM media_files old
         JOIN media_files new ON new.title_id = old.title_id AND new.profile_slot = old.profile_slot
         WHERE old.id = {} AND new.id = {}",
        &[SqlArg::Text(old.clone()), SqlArg::Text(replacement.clone())],
    )
    .await?
    .is_some();
    let mut links = current_links(
        SqlExec::Tx(tx),
        &BTreeSet::from([old.clone(), replacement.clone()]),
    )
    .await?;
    let old_links = links.remove(old).unwrap_or_default();
    let mut new_links = links.remove(replacement).unwrap_or_default();
    // Staging claims coverage, and the swap hands over roles and filler flags.
    for link in &mut new_links {
        if primary_episodes.binary_search(&link.episode_id).is_ok() {
            link.role = MediaFileRole::Primary;
        }
    }
    if !same_owner
        || old_links.is_empty()
        || old_links
            .iter()
            .map(|link| (&link.episode_id, link.role))
            .ne(new_links.iter().map(|link| (&link.episode_id, link.role)))
    {
        return Err(replacement_links_changed());
    }
    tx.execute(
        "UPDATE file_episode_map AS new SET is_filler = old.is_filler
          FROM file_episode_map old
         WHERE new.file_id = {} AND old.file_id = {} AND new.episode_id = old.episode_id",
        &[SqlArg::Text(replacement.clone()), SqlArg::Text(old.clone())],
    )
    .await?;
    Ok(true)
}

pub(super) async fn transfer_upgrade_record(
    tx: &mut SqlTx<'_>,
    old: String,
    replacement: String,
) -> AppResult<()> {
    let updated = tx
        .execute(
            "UPDATE ps_episode_file_segments SET file_id = {},
            file_path = (SELECT file_path FROM media_files WHERE id = {})
         WHERE file_id = {} AND reverted_at IS NULL",
            &[
                SqlArg::Text(replacement.clone()),
                SqlArg::Text(replacement),
                SqlArg::Text(old),
            ],
        )
        .await?;
    if updated != 1 {
        return Err(segments::stale_error());
    }
    Ok(())
}

/// Save the proof while the old row is still represented by DELETE RETURNING.
/// A folder assignment has already written the new folder by this point, so
/// keep the recorded folder as a fallback for a path in the previous folder.
pub(super) async fn remember_detached(
    tx: &mut SqlTx<'_>,
    file_id: &str,
    file_path: String,
    size: i64,
    digest: Option<String>,
    previous_folder: Option<String>,
) -> AppResult<()> {
    // Detach changes the identity evidence only. A reversal still checks the
    // live links against the restored snapshot and rejects prior edits.
    tx.execute(
        "WITH evidence AS (
             SELECT s.id, CAST({} AS TEXT) AS path, t.folder_path AS current_folder,
                    COALESCE({}, s.identity_folder) AS recorded_folder
               FROM ps_episode_file_segments s JOIN titles t ON t.id = s.title_id
              WHERE s.file_id = {} AND s.reverted_at IS NULL
         )
         UPDATE ps_episode_file_segments AS s SET
             file_path = evidence.path,
             identity_relative_path = CASE
                 WHEN substr(evidence.path, 1, length(rtrim(current_folder, '/')) + 1)
                      = rtrim(current_folder, '/') || '/'
                     THEN substr(evidence.path, length(rtrim(current_folder, '/')) + 2)
                 WHEN substr(evidence.path, 1, length(rtrim(recorded_folder, '/')) + 1)
                      = rtrim(recorded_folder, '/') || '/'
                     THEN substr(evidence.path, length(rtrim(recorded_folder, '/')) + 2)
             END,
             identity_size = {}, identity_full_blake3 = {}
         FROM evidence WHERE s.id = evidence.id",
        &[
            SqlArg::Text(file_path),
            SqlArg::OptText(previous_folder),
            SqlArg::Text(file_id.to_owned()),
            SqlArg::I64(size),
            SqlArg::OptText(digest),
        ],
    )
    .await?;
    Ok(())
}

pub(super) async fn restore_scanned_coverage(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    file_id: &str,
    has_candidate: bool,
) -> AppResult<Vec<String>> {
    if !has_candidate || !reattach_recataloged(tx, title_id, Some(file_id)).await? {
        return Ok(Vec::new());
    }
    let ids = [file_id.to_owned()];
    Ok(ordered_active_episodes(SqlExec::Tx(tx), &ids)
        .await?
        .remove(file_id)
        .unwrap_or_default())
}

/// A scan and the segment confirmation serialize on the title. The new row,
/// its protected coverage and the moved record commit together. Folder
/// reconciliation can also supply a title to recover already cataloged rows.
pub(super) async fn reattach_recataloged(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    new_file_id: Option<&str>,
) -> AppResult<bool> {
    let dialect = if matches!(tx, SqlTx::Postgres(_)) {
        SqlDialect::Postgres
    } else {
        SqlDialect::Sqlite
    };
    let live = live_media_file_predicate(dialect, "mf");
    let records = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        &format!(
            "WITH detached AS (
                 SELECT s.id, s.title_id, s.identity_size,
                        s.identity_full_blake3, t.folder_path,
                        rtrim(t.folder_path, '/') || '/' || s.identity_relative_path AS target_path
                   FROM ps_episode_file_segments s JOIN titles t ON t.id = s.title_id
                  WHERE s.title_id = {{}} AND s.reverted_at IS NULL
                    AND (s.identity_relative_path IS NOT NULL OR s.identity_full_blake3 IS NOT NULL)
                    AND NOT EXISTS (SELECT 1 FROM media_files old WHERE old.id = s.file_id)
             ), evidence AS (
                 SELECT s.id AS segment_id, mf.id AS file_id
                   FROM detached s JOIN media_files mf ON mf.file_path = s.target_path
                  WHERE mf.title_id = s.title_id
                    AND mf.size_bytes = s.identity_size AND {live}
                 UNION
                 SELECT s.id AS segment_id, mf.id AS file_id
                   FROM detached s JOIN media_files mf ON mf.full_blake3 = s.identity_full_blake3
                  WHERE mf.title_id = s.title_id AND {live}
                    AND substr(mf.file_path, 1, length(rtrim(s.folder_path, '/')) + 1)
                        = rtrim(s.folder_path, '/') || '/'
             ), counted AS (
                 SELECT *, COUNT(*) OVER (PARTITION BY segment_id) AS destinations,
                           COUNT(*) OVER (PARTITION BY file_id) AS sources
                   FROM evidence
             ), unique_match AS (
                 SELECT m.segment_id, m.file_id FROM counted m
                  WHERE m.destinations = 1 AND m.sources = 1
                    AND m.file_id = COALESCE({{}}, m.file_id)
                    AND NOT EXISTS (SELECT 1 FROM ps_episode_file_segments existing
                         WHERE existing.file_id = m.file_id AND existing.reverted_at IS NULL)
             )
             SELECT m.segment_id, m.file_id FROM unique_match m
              WHERE EXISTS (SELECT 1 FROM ps_episode_file_segment_links l
                     WHERE l.segment_id = m.segment_id AND l.snapshot = 'after')
                AND NOT EXISTS (
                    SELECT 1 FROM ps_episode_file_segment_links l
                     LEFT JOIN episodes e ON e.id = l.episode_id
                     WHERE l.segment_id = m.segment_id AND l.snapshot = 'after'
                       AND (e.id IS NULL OR e.title_id <> {{}})
                )
              ORDER BY m.segment_id"
        ),
        &[
            SqlArg::Text(title_id.to_owned()),
            SqlArg::OptText(new_file_id.map(str::to_owned)),
            SqlArg::Text(title_id.to_owned()),
        ],
    )
    .await?;

    for chunk in records.chunks(CHUNK) {
        let choices = vec!["(CAST({} AS TEXT), CAST({} AS TEXT))"; chunk.len()].join(", ");
        let cte = format!("WITH choices(segment_id, file_id) AS (VALUES {choices})");
        let mut args = Vec::with_capacity(chunk.len() * 2);
        for row in chunk {
            args.push(SqlArg::Text(row.text("segment_id")?));
            args.push(SqlArg::Text(row.text("file_id")?));
        }
        // A live primary keeps its role even if the record saved it as
        // additional. If nobody holds the role, the first recorded primary
        // claim wins; later chunks see the role already written. Extra links
        // present on the destination stay in place and still prevent an undo
        // whose recorded links do not match.
        tx.execute(
            &format!(
                "{cte}
                 INSERT INTO file_episode_map (file_id, episode_id, profile_slot, role, is_filler)
                 SELECT c.file_id, l.episode_id, mf.profile_slot,
                        CASE WHEN incumbent.file_id IS NULL AND l.role = 'primary'
                                  AND ROW_NUMBER() OVER (
                                      PARTITION BY l.episode_id, mf.profile_slot
                                      ORDER BY CASE WHEN l.role = 'primary' THEN 0 ELSE 1 END,
                                               c.segment_id
                                  ) = 1 THEN 'primary'
                             ELSE 'additional' END,
                        l.is_filler
                   FROM choices c JOIN media_files mf ON mf.id = c.file_id
                   JOIN ps_episode_file_segment_links l ON l.segment_id = c.segment_id
                   LEFT JOIN file_episode_map incumbent
                     ON incumbent.episode_id = l.episode_id
                    AND incumbent.profile_slot = mf.profile_slot AND incumbent.role = 'primary'
                  WHERE l.snapshot = 'after'
                 ON CONFLICT (file_id, episode_id) DO UPDATE
                 SET role = CASE WHEN file_episode_map.role = 'primary' THEN 'primary'
                                 ELSE excluded.role END,
                     is_filler = excluded.is_filler"
            ),
            &args,
        )
        .await?;
        tx.execute(
            &format!(
                "{cte}
                 UPDATE ps_episode_file_segment_links AS l SET role = fem.role
                   FROM choices c JOIN file_episode_map fem ON fem.file_id = c.file_id
                  WHERE l.segment_id = c.segment_id AND l.episode_id = fem.episode_id
                    AND l.snapshot = 'after' AND l.role <> fem.role"
            ),
            &args,
        )
        .await?;
        // In a new profile, the snapshot just written is the baseline for
        // undo. Subsequent edits to the destination can still invalidate it.
        let updated = tx.execute(
            &format!(
                "{cte}
                 UPDATE ps_episode_file_segments AS s SET
                     file_id = mf.id, file_path = mf.file_path, identity_folder = t.folder_path,
                     profile_slot = mf.profile_slot,
                     revision = CASE WHEN s.profile_slot <> mf.profile_slot THEN 1 ELSE s.revision END,
                     identity_relative_path = NULL, identity_size = NULL, identity_full_blake3 = NULL
                   FROM choices c JOIN media_files mf ON mf.id = c.file_id
                   JOIN titles t ON t.id = mf.title_id
                  WHERE s.id = c.segment_id AND s.reverted_at IS NULL"
            ),
            &args,
        ).await?;
        if updated != chunk.len() as u64 {
            return Err(segments::stale_error());
        }
    }
    Ok(!records.is_empty())
}

/// Follow the title-before-file order of the repair, merge and upgrade paths.
/// Verify the library again under the lock so a transfer invalidates the plan.
async fn lock_titles(
    tx: &mut SqlTx<'_>,
    titles: &HashMap<String, Title>,
) -> AppResult<HashSet<String>> {
    let mut ids = titles.keys().collect::<Vec<_>>();
    ids.sort_unstable();
    let lock = if matches!(tx, SqlTx::Postgres(_)) {
        " ORDER BY id COLLATE \"C\" FOR NO KEY UPDATE"
    } else {
        ""
    };
    let mut current = HashSet::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK) {
        let rows = SqlRuntime::fetch_all(
            SqlExec::Tx(tx),
            &format!(
                "SELECT id, library_id FROM titles WHERE deleted_at IS NULL AND id IN ({}){lock}",
                placeholders(chunk.len())
            ),
            &text_args(chunk.iter().copied()),
        )
        .await?;
        for row in rows {
            let id = row.text("id")?;
            if titles[&id].library_id == row.text("library_id")? {
                current.insert(id);
            }
        }
    }
    Ok(current)
}

#[derive(Serialize)]
struct FileHead {
    id: String,
    title_id: String,
    library_id: String,
    path: String,
    slot: String,
    size: i64,
    signature_scheme: Option<String>,
    signature: Option<String>,
    series_movie: bool,
}

async fn files_by(
    mut exec: SqlExec<'_, '_>,
    dialect: SqlDialect,
    values: &BTreeSet<String>,
    titles: &HashMap<String, Title>,
    column: &str,
    lock: bool,
) -> AppResult<BTreeMap<String, FileHead>> {
    let live = live_media_file_predicate(dialect, "mf");
    let lock = if lock && matches!(dialect, SqlDialect::Postgres) {
        " ORDER BY mf.id COLLATE \"C\" FOR UPDATE OF mf"
    } else {
        ""
    };
    let mut files = BTreeMap::new();
    if titles.is_empty() {
        return Ok(files);
    }
    let title_ids = titles.keys().cloned().map(SqlArg::Text).collect::<Vec<_>>();
    let values = values.iter().collect::<Vec<_>>();
    for chunk in values.chunks(CHUNK) {
        let mut args = text_args(chunk.iter().copied());
        args.extend(title_ids.iter().cloned());
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT mf.id, mf.title_id, t.library_id, mf.file_path, mf.profile_slot,
                        mf.size_bytes, mf.source_signature_scheme, mf.source_signature_value,
                        CASE WHEN EXISTS (
                            SELECT 1 FROM file_series_movie_link_map film WHERE film.file_id = mf.id
                        ) THEN 1 ELSE 0 END AS series_movie
                   FROM media_files mf JOIN titles t ON t.id = mf.title_id
                  WHERE mf.{column} IN ({}) AND mf.title_id IN ({})
                    AND t.deleted_at IS NULL AND {live}{lock}",
                placeholders(chunk.len()),
                placeholders(title_ids.len())
            ),
            &args,
        )
        .await?;
        for row in rows {
            let file = FileHead {
                id: row.text("id")?,
                title_id: row.text("title_id")?,
                library_id: row.text("library_id")?,
                path: row.text("file_path")?,
                slot: row.text("profile_slot")?,
                size: row.i64("size_bytes")?,
                signature_scheme: row.opt_text("source_signature_scheme")?,
                signature: row.opt_text("source_signature_value")?,
                series_movie: row.i32("series_movie")? != 0,
            };
            let key = if column == "id" { &file.id } else { &file.path };
            files.insert(key.clone(), file);
        }
    }
    Ok(files)
}

/// Read just the requested coordinates. The catalog stores season and episode
/// numbers as text, including specials. The title/season index selects the
/// candidates and SQL returns only uniquely resolved positions.
async fn episode_positions<'a>(
    mut exec: SqlExec<'_, '_>,
    rows: impl IntoIterator<Item = &'a SegmentInput>,
) -> AppResult<HashMap<(String, SegmentPosition), String>> {
    let requested = rows
        .into_iter()
        .flat_map(|row| {
            row.positions
                .iter()
                .filter(|position| position.season >= 0 && position.episode >= 0)
                .map(|position| (&row.title_id, position.season, position.episode))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut positions = HashMap::new();
    for chunk in requested.chunks(read_chunk(requested.len(), 3, &exec)) {
        let args = chunk
            .iter()
            .flat_map(|(title, season, episode)| {
                [
                    SqlArg::Text((*title).clone()),
                    SqlArg::Text(season.to_string()),
                    SqlArg::Text(episode.to_string()),
                ]
            })
            .collect::<Vec<_>>();
        let tuples =
            vec!["(CAST({} AS TEXT), CAST({} AS TEXT), CAST({} AS TEXT))"; chunk.len()].join(", ");
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "WITH requested(title_id, season, episode) AS (VALUES {tuples})
                 SELECT r.title_id, r.season, r.episode, MIN(e.id) AS episode_id
                   FROM requested r JOIN episodes e
                     ON e.title_id = r.title_id AND e.season_number = r.season
                    AND e.episode_number = r.episode
                  GROUP BY r.title_id, r.season, r.episode
                 HAVING COUNT(*) = 1"
            ),
            &args,
        )
        .await?;
        for row in rows {
            let read_number = |name| row.text(name)?.parse::<i32>().map_err(repo_err);
            positions.insert(
                (
                    row.text("title_id")?,
                    SegmentPosition {
                        season: read_number("season")?,
                        episode: read_number("episode")?,
                    },
                ),
                row.text("episode_id")?,
            );
        }
    }
    Ok(positions)
}

async fn current_links(
    mut exec: SqlExec<'_, '_>,
    file_ids: &BTreeSet<String>,
) -> AppResult<HashMap<String, Vec<SegmentLink>>> {
    let mut links = HashMap::<String, Vec<SegmentLink>>::new();
    let ids = file_ids.iter().collect::<Vec<_>>();
    for chunk in ids.chunks(read_chunk(ids.len(), 1, &exec)) {
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT file_id, episode_id, role, is_filler FROM file_episode_map
                 WHERE file_id IN ({})",
                placeholders(chunk.len())
            ),
            &text_args(chunk.iter().copied()),
        )
        .await?;
        for row in rows {
            links
                .entry(row.text("file_id")?)
                .or_default()
                .push(segment_link(&row)?);
        }
    }
    for links in links.values_mut() {
        links.sort_unstable_by(|left, right| left.episode_id.cmp(&right.episode_id));
    }
    Ok(links)
}

fn segment_link(row: &SqlRow) -> AppResult<SegmentLink> {
    Ok(SegmentLink {
        episode_id: row.text("episode_id")?,
        role: MediaFileRole::from_label(&row.text("role")?),
        is_filler: row.opt_bool("is_filler")?.unwrap_or(false),
    })
}

#[derive(Serialize)]
struct Primary {
    file_id: String,
    live: bool,
}

type PrimaryScopes = BTreeMap<(String, String), Primary>;

async fn primary_scopes(
    mut exec: SqlExec<'_, '_>,
    dialect: SqlDialect,
    scopes: &BTreeSet<(String, String)>,
) -> AppResult<PrimaryScopes> {
    let mut primaries = BTreeMap::new();
    let scopes = scopes.iter().collect::<Vec<_>>();
    let live = live_media_file_predicate(dialect, "mf");
    for chunk in scopes.chunks(read_chunk(scopes.len(), 2, &exec)) {
        let args = chunk
            .iter()
            .flat_map(|(id, slot)| [SqlArg::Text(id.clone()), SqlArg::Text(slot.clone())])
            .collect::<Vec<_>>();
        let tuples = vec!["(CAST({} AS TEXT), CAST({} AS TEXT))"; chunk.len()].join(", ");
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "WITH scopes(id, slot) AS (VALUES {tuples})
                 SELECT fem.episode_id, fem.profile_slot, mf.id AS file_id,
                        CASE WHEN {live} THEN 1 ELSE 0 END AS live
                   FROM scopes s JOIN file_episode_map fem
                     ON fem.episode_id = s.id AND fem.profile_slot = s.slot AND fem.role = 'primary'
                   JOIN media_files mf ON mf.id = fem.file_id"
            ),
            &args,
        )
        .await?;
        for row in rows {
            primaries.insert(
                (row.text("episode_id")?, row.text("profile_slot")?),
                Primary {
                    file_id: row.text("file_id")?,
                    live: row.i32("live")? != 0,
                },
            );
        }
    }
    Ok(primaries)
}

async fn episode_details(
    mut exec: SqlExec<'_, '_>,
    ids: &BTreeSet<String>,
) -> AppResult<HashMap<String, (String, bool)>> {
    let mut episodes = HashMap::new();
    let ids = ids.iter().collect::<Vec<_>>();
    for chunk in ids.chunks(read_chunk(ids.len(), 1, &exec)) {
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT id, title_id, is_filler FROM episodes WHERE id IN ({})",
                placeholders(chunk.len())
            ),
            &text_args(chunk.iter().copied()),
        )
        .await?;
        for row in rows {
            episodes.insert(
                row.text("id")?,
                (
                    row.text("title_id")?,
                    row.opt_bool("is_filler")?.unwrap_or(false),
                ),
            );
        }
    }
    Ok(episodes)
}

struct Plan {
    preview: SegmentPreview,
    files: BTreeMap<String, FileHead>,
}

async fn plan(
    mut exec: SqlExec<'_, '_>,
    dialect: SqlDialect,
    inputs: &[SegmentInput],
    titles: &HashMap<String, Title>,
) -> AppResult<Plan> {
    let lock = matches!(exec, SqlExec::Tx(_));
    let paths = inputs
        .iter()
        .filter(|input| titles.contains_key(&input.title_id))
        .map(|input| input.file_path.clone())
        .collect();
    let mut files = files_by(again(&mut exec), dialect, &paths, titles, "file_path", lock).await?;
    files.retain(|_, file| {
        titles.get(&file.title_id).is_some_and(|title| {
            title.library_id == file.library_id
                && matches!(title.facet, MediaFacet::Series | MediaFacet::Anime)
        })
    });
    let file_ids: BTreeSet<_> = files.values().map(|file| file.id.clone()).collect();
    let protected = protected_files(
        again(&mut exec),
        &file_ids.iter().cloned().collect::<Vec<_>>(),
    )
    .await?;
    let before = current_links(again(&mut exec), &file_ids).await?;
    let resolvable = inputs.iter().filter(|input| {
        files.get(&input.file_path).is_some_and(|file| {
            file.title_id == input.title_id && !file.series_movie && !protected.contains(&file.id)
        })
    });
    let positions = episode_positions(again(&mut exec), resolvable).await?;
    let mut targets = Vec::with_capacity(inputs.len());
    let mut scopes = BTreeSet::new();
    let mut occurrences = HashMap::new();
    for input in inputs {
        let file = files
            .get(&input.file_path)
            .filter(|file| file.title_id == input.title_id);
        if let Some(file) = file {
            *occurrences.entry(&file.id).or_insert(0_usize) += 1;
        }
        let episodes = input
            .positions
            .iter()
            .map(|position| positions.get(&(input.title_id.clone(), *position)))
            .collect::<Option<Vec<_>>>()
            .filter(|ids| {
                !ids.is_empty() && ids.iter().copied().collect::<HashSet<_>>().len() == ids.len()
            });
        if let (Some(file), Some(episodes)) = (file, &episodes) {
            scopes.extend(episodes.iter().map(|id| ((*id).clone(), file.slot.clone())));
        }
        targets.push((file, episodes));
    }
    let ids = scopes
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<BTreeSet<_>>();
    if let SqlExec::Tx(tx) = &mut exec {
        let affected = ids
            .iter()
            .cloned()
            .chain(
                before
                    .values()
                    .flatten()
                    .map(|link| link.episode_id.clone()),
            )
            .collect();
        lock_episodes_tx(tx, affected, EpisodeLock::Write).await?;
    }
    let episodes = episode_details(again(&mut exec), &ids).await?;
    let primaries = primary_scopes(again(&mut exec), dialect, &scopes).await?;
    let mut claimed = HashSet::new();
    let rows = inputs
        .iter()
        .zip(targets)
        .enumerate()
        .map(|(index, (input, (file, ids)))| {
            let mut row = SegmentRow {
                row_number: index as i32,
                title_id: input.title_id.clone(),
                file_path: input.file_path.clone(),
                file_id: file.map(|file| file.id.clone()),
                refusal: None,
                before: file
                    .and_then(|file| before.get(&file.id))
                    .cloned()
                    .unwrap_or_default(),
                after: Vec::new(),
            };
            let result = (|| {
                let file = file
                    .filter(|file| !file.series_movie && occurrences[&file.id] == 1)
                    .ok_or(refusal::FILE_AMBIGUOUS)?;
                if protected.contains(&file.id) {
                    return Err(refusal::PROTECTED);
                }
                let ids = ids.ok_or(refusal::EPISODE_UNRESOLVED)?;
                let filler_by_link = row
                    .before
                    .iter()
                    .map(|link| (&link.episode_id, link.is_filler))
                    .collect::<HashMap<_, _>>();
                let mut newly_claimed = Vec::new();
                let after = ids
                    .into_iter()
                    .map(|id| {
                        let (_, filler) = episodes
                            .get(id)
                            .filter(|(title, _)| title == &file.title_id)
                            .ok_or(refusal::EPISODE_UNRESOLVED)?;
                        let scope = (id.clone(), file.slot.clone());
                        let role = match primaries.get(&scope) {
                            Some(primary) if primary.file_id == file.id => MediaFileRole::Primary,
                            Some(primary) if primary.live => MediaFileRole::Additional,
                            // The unique role includes inactive rows. They cannot be
                            // displaced as a side effect of a segment confirmation.
                            Some(_) => return Err(refusal::PROTECTED),
                            None if claimed.contains(&scope) => MediaFileRole::Additional,
                            None => {
                                newly_claimed.push(scope);
                                MediaFileRole::Primary
                            }
                        };
                        Ok(SegmentLink {
                            episode_id: id.clone(),
                            role,
                            is_filler: filler_by_link.get(id).copied().unwrap_or(*filler),
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                claimed.extend(newly_claimed);
                Ok(after)
            })();
            match result {
                Ok(after) => row.after = after,
                Err(code) => row.refusal = Some(code.to_owned()),
            }
            row
        })
        .collect::<Vec<_>>();
    let fingerprint = segments::fingerprint(&(
        "episode-file-segments-v1",
        inputs,
        &files,
        &rows,
        primaries.iter().collect::<Vec<_>>(),
    ))?;
    Ok(Plan {
        preview: SegmentPreview { rows, fingerprint },
        files,
    })
}

pub(super) async fn preview(
    datastore: &StoreDatastore,
    inputs: &[SegmentInput],
    titles: &HashMap<String, Title>,
) -> AppResult<SegmentPreview> {
    Ok(plan(
        datastore.read_exec(),
        dialect_for_datastore(datastore),
        inputs,
        titles,
    )
    .await?
    .preview)
}

fn now(tx: &SqlTx<'_>) -> SqlArg {
    time_arg(matches!(tx, SqlTx::Postgres(_)), Utc::now())
}

/// Project the approved links together. Removing the old links of the whole
/// set first leaves the primary index free for the new roles.
async fn project_links(
    tx: &mut SqlTx<'_>,
    writes: &[(&String, &String, &SegmentRow)],
) -> AppResult<()> {
    for chunk in writes.chunks(CHUNK) {
        let args = text_args(chunk.iter().map(|(id, _, _)| *id));
        tx.execute(
            &format!(
                "DELETE FROM file_episode_map WHERE file_id IN ({})",
                placeholders(args.len())
            ),
            &args,
        )
        .await?;
    }
    let rows = writes
        .iter()
        .flat_map(|(file_id, slot, row)| {
            row.after.iter().map(|link| {
                vec![
                    SqlArg::Text((*file_id).clone()),
                    SqlArg::Text(link.episode_id.clone()),
                    SqlArg::Text(link.role.as_str().to_owned()),
                    SqlArg::Text((*slot).clone()),
                    SqlArg::Bool(link.is_filler),
                ]
            })
        })
        .collect();
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO file_episode_map (file_id, episode_id, role, profile_slot, is_filler)",
        5,
        rows,
        "",
    )
    .await?;
    Ok(())
}

async fn record(
    tx: &mut SqlTx<'_>,
    request: &SegmentApply,
    writes: &[(&FileHead, &SegmentRow)],
    at: SqlArg,
) -> AppResult<()> {
    let mut records = Vec::with_capacity(writes.len());
    let mut links = Vec::new();
    for (file, row) in writes {
        let id = Id::new().0;
        records.push(vec![
            SqlArg::Text(id.clone()),
            SqlArg::Text(request.batch_id.clone()),
            SqlArg::I32(row.row_number),
            SqlArg::Text(row.title_id.clone()),
            SqlArg::Text(file.library_id.clone()),
            SqlArg::Text(file.id.clone()),
            SqlArg::Text(file.path.clone()),
            SqlArg::Text(file.slot.clone()),
            at.clone(),
            SqlArg::Text(json(&request.rows[row.row_number as usize].positions)?),
            SqlArg::OptText(request.titles[&row.title_id].folder_path.clone()),
        ]);
        for (snapshot, snapshot_links) in [("before", &row.before), ("after", &row.after)] {
            links.extend(snapshot_links.iter().enumerate().map(|(ordinal, link)| {
                vec![
                    SqlArg::Text(id.clone()),
                    SqlArg::Text(snapshot.to_string()),
                    SqlArg::I32(ordinal as i32),
                    SqlArg::Text(link.episode_id.clone()),
                    SqlArg::Text(link.role.as_str().to_owned()),
                    SqlArg::Bool(link.is_filler),
                ]
            }));
        }
    }
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_episode_file_segments
            (id, batch_id, row_number, title_id, library_id, file_id, file_path, profile_slot,
             created_at, positions, identity_folder)",
        11,
        records,
        "",
    )
    .await?;
    SqlRuntime::execute_batch_insert(
        tx,
        "INSERT INTO ps_episode_file_segment_links
            (segment_id, snapshot, ordinal, episode_id, role, is_filler)",
        6,
        links,
        "",
    )
    .await?;
    Ok(())
}

async fn append_history(
    tx: &mut SqlTx<'_>,
    writes: &[(&FileHead, &SegmentRow)],
    actor: &scryer_domain::User,
    titles: &HashMap<String, Title>,
    batch_id: &str,
) -> AppResult<Vec<scryer_domain::DomainEvent>> {
    let events = writes
        .iter()
        .map(|(file, row)| {
            segments::history_event(actor, &titles[&file.title_id], batch_id, row, &file.id)
        })
        .collect();
    let events = crate::workflow::stores::prepare_domain_events(events).await?;
    crate::workflow::stores::append_prepared_domain_events_tx(tx, &events).await
}

pub(super) async fn apply(
    datastore: &StoreDatastore,
    request: &SegmentApply,
) -> AppResult<SegmentRun> {
    let request_key = segments::fingerprint(&(&request.rows, &request.fingerprint))?;
    let dialect = dialect_for_datastore(datastore);
    let request = Arc::new(request.clone());
    SqlRuntime::run_in_transaction(datastore, "apply_episode_file_segments", move |tx| {
        let request = Arc::clone(&request);
        let request_key = request_key.clone();
        Box::pin(async move {
            let at = now(tx);
            let claimed = tx.execute(
                "INSERT INTO ps_episode_file_segment_batches
                    (id, requested_by, request_id, request_fingerprint, result_rows, created_at)
                 VALUES ({}, {}, {}, {}, '[]', {})
                 ON CONFLICT (requested_by, request_id) DO NOTHING",
                &[
                    SqlArg::Text(request.batch_id.clone()),
                    SqlArg::Text(request.actor.id.clone()),
                    SqlArg::Text(request.request_id.clone()),
                    SqlArg::Text(request_key.clone()),
                    at.clone(),
                ],
            ).await?;
            if claimed == 0 {
                let existing = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT id, request_fingerprint, result_rows FROM ps_episode_file_segment_batches
                      WHERE requested_by = {} AND request_id = {}",
                    &text_args([&request.actor.id, &request.request_id]),
                ).await?.ok_or_else(segments::stale_error)?;
                if existing.text("request_fingerprint")? != request_key {
                    return Err(AppError::validation_refused(
                        refusal::REQUEST_CONFLICT,
                        "the request ID has already been used with a different confirmation",
                    ));
                }
                return Ok(SegmentRun {
                    batch_id: existing.text("id")?,
                    rows: serde_json::from_str(&existing.text("result_rows")?).map_err(repo_err)?,
                    events: Vec::new(),
                });
            }
            if lock_titles(tx, &request.titles).await?.len() != request.titles.len() {
                return Err(segments::stale_error());
            }
            let Plan { preview, files } =
                plan(SqlExec::Tx(tx), dialect, &request.rows, &request.titles).await?;
            if preview.fingerprint != request.fingerprint {
                return Err(segments::stale_error());
            }
            let writes = preview.rows.iter().filter(|row| row.refusal.is_none())
                .map(|row| (&files[&row.file_path], row)).collect::<Vec<_>>();
            let links = writes.iter()
                .map(|(file, row)| (&file.id, &file.slot, *row)).collect::<Vec<_>>();
            project_links(tx, &links).await?;
            record(tx, &request, &writes, at).await?;
            let events = append_history(tx, &writes, &request.actor, &request.titles, &request.batch_id).await?;
            let updated = tx.execute(
                "UPDATE ps_episode_file_segment_batches SET result_rows = {} WHERE id = {}",
                &[SqlArg::Text(json(&preview.rows)?), SqlArg::Text(request.batch_id.clone())],
            ).await?;
            if updated != 1 {
                return Err(AppError::Repository("episode segment receipt was not stored".into()));
            }
            Ok(SegmentRun { batch_id: request.batch_id.clone(), rows: preview.rows, events })
        })
    }).await
}

pub(super) async fn batch_scope(
    datastore: &StoreDatastore,
    batch_id: &str,
) -> AppResult<Vec<(String, String)>> {
    let rows = SqlRuntime::fetch_all(
        datastore.read_exec(),
        "SELECT DISTINCT s.title_id, s.library_id
           FROM ps_episode_file_segment_batches b
           LEFT JOIN ps_episode_file_segments s ON s.batch_id = b.id
          WHERE b.id = {} LIMIT 501",
        &[SqlArg::Text(batch_id.to_owned())],
    )
    .await?;
    if rows.is_empty() {
        return Err(segments::batch_not_found());
    }
    rows.iter()
        .filter_map(|row| match row.opt_text("title_id") {
            Ok(Some(id)) => Some(row.text("library_id").map(|library| (id, library))),
            Ok(None) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

struct StoredSegment {
    id: String,
    file_id: String,
    row: SegmentRow,
    slot: String,
    revision: i64,
    reverted: bool,
}

async fn snapshot(tx: &mut SqlTx<'_>, batch_id: &str) -> AppResult<Vec<StoredSegment>> {
    let rows = SqlRuntime::fetch_all(
        SqlExec::Tx(tx),
        "SELECT id, file_id, row_number, title_id, file_path, profile_slot, revision,
                CASE WHEN reverted_at IS NULL THEN 0 ELSE 1 END AS reverted
           FROM ps_episode_file_segments WHERE batch_id = {} ORDER BY id LIMIT 501",
        &[SqlArg::Text(batch_id.to_owned())],
    )
    .await?;
    if rows.len() > segments::MAX_ROWS {
        return Err(AppError::Repository(
            "oversized episode segment batch".into(),
        ));
    }
    let mut stored = BTreeMap::new();
    for record in rows {
        let id = record.text("id")?;
        let file_id = record.text("file_id")?;
        stored.insert(
            id.clone(),
            StoredSegment {
                id,
                file_id: file_id.clone(),
                row: SegmentRow {
                    row_number: record.i32("row_number")?,
                    title_id: record.text("title_id")?,
                    file_path: record.text("file_path")?,
                    file_id: Some(file_id),
                    refusal: None,
                    before: Vec::new(),
                    after: Vec::new(),
                },
                slot: record.text("profile_slot")?,
                revision: record.i64("revision")?,
                reverted: record.i32("reverted")? != 0,
            },
        );
    }
    let ids = stored.keys().cloned().collect::<Vec<_>>();
    for chunk in ids.chunks(CHUNK) {
        let rows = SqlRuntime::fetch_all(
            SqlExec::Tx(tx),
            &format!(
                "SELECT segment_id, snapshot, episode_id, role, is_filler
                   FROM ps_episode_file_segment_links
                  WHERE segment_id IN ({}) ORDER BY segment_id, snapshot, ordinal",
                placeholders(chunk.len())
            ),
            &text_args(chunk),
        )
        .await?;
        for row in rows {
            let segment = stored
                .get_mut(&row.text("segment_id")?)
                .ok_or_else(|| AppError::Repository("missing episode segment snapshot".into()))?;
            // Reversal shows the confirmed links as its starting point.
            let links = if row.text("snapshot")? == "after" {
                &mut segment.row.before
            } else {
                &mut segment.row.after
            };
            links.push(segment_link(&row)?);
        }
    }
    let mut stored = stored.into_values().collect::<Vec<_>>();
    stored.sort_unstable_by_key(|segment| segment.row.row_number);
    Ok(stored)
}

struct ReversalFile {
    title_id: String,
    slot: String,
    path: String,
}

/// Reversal depends on catalog identity, including for files currently offline.
async fn reversal_files(
    mut exec: SqlExec<'_, '_>,
    ids: &BTreeSet<String>,
) -> AppResult<HashMap<String, ReversalFile>> {
    let lock = if matches!(&exec, SqlExec::Tx(tx) if matches!(&**tx, SqlTx::Postgres(_))) {
        " ORDER BY id COLLATE \"C\" FOR UPDATE"
    } else {
        ""
    };
    let ids = ids.iter().collect::<Vec<_>>();
    let mut files = HashMap::new();
    for chunk in ids.chunks(CHUNK) {
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT id, title_id, profile_slot, file_path FROM media_files
                  WHERE id IN ({}){lock}",
                placeholders(chunk.len())
            ),
            &text_args(chunk.iter().copied()),
        )
        .await?;
        for row in rows {
            files.insert(
                row.text("id")?,
                ReversalFile {
                    title_id: row.text("title_id")?,
                    slot: row.text("profile_slot")?,
                    path: row.text("file_path")?,
                },
            );
        }
    }
    Ok(files)
}

async fn close_records(
    tx: &mut SqlTx<'_>,
    ids: &[String],
    protection_ended: bool,
) -> AppResult<()> {
    for chunk in ids.chunks(CHUNK) {
        let mut args = vec![now(tx), SqlArg::I32(i32::from(protection_ended))];
        args.extend(text_args(chunk));
        let changed = tx
            .execute(
                &format!(
                    "UPDATE ps_episode_file_segments SET reverted_at = {{}}, protection_ended = {{}},
                          revision = revision + 1
                      WHERE id IN ({}) AND reverted_at IS NULL",
                    placeholders(chunk.len())
                ),
                &args,
            )
            .await?;
        if changed != chunk.len() as u64 {
            return Err(segments::stale_error());
        }
    }
    Ok(())
}

async fn revert_tx(
    tx: &mut SqlTx<'_>,
    dialect: SqlDialect,
    request: &SegmentRevert,
) -> AppResult<SegmentRun> {
    let current_titles = lock_titles(tx, &request.titles).await?;
    let batch = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT id FROM ps_episode_file_segment_batches WHERE id = {}",
        &[SqlArg::Text(request.batch_id.clone())],
    )
    .await?;
    if batch.is_none() {
        return Err(segments::batch_not_found());
    }
    let mut stored = snapshot(tx, &request.batch_id).await?;
    let file_ids = stored
        .iter()
        .filter(|record| !record.reverted)
        .map(|record| record.file_id.clone())
        .collect::<BTreeSet<_>>();
    let files = reversal_files(SqlExec::Tx(tx), &file_ids).await?;
    let mut current = current_links(SqlExec::Tx(tx), &file_ids).await?;
    if request.mode == SegmentRevertMode::EndProtection {
        let mut ids = Vec::new();
        let mut events = Vec::new();
        for record in stored.iter_mut().filter(|record| !record.reverted) {
            let row = &mut record.row;
            if !current_titles.contains(&row.title_id) {
                row.refusal = Some(refusal::PREVIEW_STALE.to_owned());
                continue;
            }
            if let Some(file) = files.get(&record.file_id)
                && file.title_id == row.title_id
            {
                row.file_path.clone_from(&file.path);
                row.before = current.remove(&record.file_id).unwrap_or_default();
            } else {
                row.before.clear();
            }
            row.after.clone_from(&row.before);
            let mut event = segments::history_event(
                &request.actor,
                &request.titles[&row.title_id],
                &request.batch_id,
                row,
                &record.file_id,
            );
            if let scryer_domain::DomainEventPayload::MediaFileReassigned(data) = &mut event.payload
            {
                data.episode_segment_protection_ended = Some(true);
            }
            events.push(event);
            ids.push(record.id.clone());
        }
        close_records(tx, &ids, true).await?;
        let events = crate::workflow::stores::prepare_domain_events(events).await?;
        let events = crate::workflow::stores::append_prepared_domain_events_tx(tx, &events).await?;
        return Ok(SegmentRun {
            batch_id: request.batch_id.clone(),
            rows: stored.into_iter().map(|record| record.row).collect(),
            events,
        });
    }
    let episode_ids = stored
        .iter()
        .filter(|record| !record.reverted)
        .flat_map(|record| record.row.before.iter().chain(&record.row.after))
        .map(|link| link.episode_id.clone())
        .collect::<BTreeSet<_>>();
    lock_episodes_tx(tx, episode_ids.clone(), EpisodeLock::Write).await?;
    let episodes = episode_details(SqlExec::Tx(tx), &episode_ids).await?;
    let scopes = stored
        .iter()
        .filter(|record| !record.reverted)
        .flat_map(|record| {
            record
                .row
                .after
                .iter()
                .map(|link| (link.episode_id.clone(), record.slot.clone()))
        })
        .collect();
    let primaries = primary_scopes(SqlExec::Tx(tx), dialect, &scopes).await?;
    let mut claimed = HashSet::new();
    let mut mark = Vec::new();
    for record in &mut stored {
        let row = &mut record.row;
        if record.reverted {
            continue;
        }
        let mut expected = row.before.clone();
        expected.sort_unstable_by(|left, right| left.episode_id.cmp(&right.episode_id));
        let file = files.get(&record.file_id);
        if let Some(file) = file
            && file.title_id == row.title_id
        {
            row.file_path.clone_from(&file.path);
        }
        if record.revision != 1
            || !file.is_some_and(|file| {
                current_titles.contains(&file.title_id)
                    && file.title_id == row.title_id
                    && file.slot == record.slot
            })
            || current.remove(&record.file_id).unwrap_or_default() != expected
            || row.after.iter().any(|link| {
                !episodes
                    .get(&link.episode_id)
                    .is_some_and(|(title_id, _)| title_id == &row.title_id)
            })
        {
            row.refusal = Some(refusal::PREVIEW_STALE.to_owned());
            continue;
        }
        let primary_targets = row
            .after
            .iter()
            .enumerate()
            .filter_map(|(index, link)| {
                let scope = (link.episode_id.clone(), record.slot.clone());
                // This scope has at most one primary. Keep it when this
                // file still holds the role and undo would make it additional.
                (link.role.is_primary()
                    || primaries
                        .get(&scope)
                        .is_some_and(|primary| primary.file_id == record.file_id))
                .then_some((index, scope))
            })
            .collect::<Vec<_>>();
        if primary_targets.iter().any(|(_, scope)| {
            claimed.contains(scope)
                || primaries
                    .get(scope)
                    .is_some_and(|primary| primary.file_id != record.file_id)
        }) {
            row.refusal = Some(refusal::PROTECTED.to_owned());
            continue;
        }
        for (index, scope) in primary_targets {
            row.after[index].role = MediaFileRole::Primary;
            claimed.insert(scope);
        }
        mark.push(record.id.clone());
    }

    close_records(tx, &mark, false).await?;
    let writes = stored
        .iter()
        .filter(|record| !record.reverted && record.row.refusal.is_none())
        .map(|record| (&record.file_id, &record.slot, &record.row))
        .collect::<Vec<_>>();
    project_links(tx, &writes).await?;
    let events = writes
        .iter()
        .map(|(id, _, row)| {
            segments::history_event(
                &request.actor,
                &request.titles[&row.title_id],
                &request.batch_id,
                row,
                id,
            )
        })
        .collect();
    let events = crate::workflow::stores::prepare_domain_events(events).await?;
    let events = crate::workflow::stores::append_prepared_domain_events_tx(tx, &events).await?;
    Ok(SegmentRun {
        batch_id: request.batch_id.clone(),
        rows: stored.into_iter().map(|record| record.row).collect(),
        events,
    })
}

pub(super) async fn revert(
    datastore: &StoreDatastore,
    request: &SegmentRevert,
) -> AppResult<SegmentRun> {
    let request = Arc::new(request.clone());
    let dialect = dialect_for_datastore(datastore);
    SqlRuntime::run_in_transaction(datastore, "revert_episode_file_segments", move |tx| {
        let request = Arc::clone(&request);
        Box::pin(async move { revert_tx(tx, dialect, &request).await })
    })
    .await
}

pub(super) async fn upgrade_touches_segments(
    datastore: &StoreDatastore,
    profile_slot: &ProfileSlot,
    episode_ids: &[String],
) -> AppResult<bool> {
    let live = live_media_file_predicate_for(datastore, "mf");
    let (ids, size) =
        id_list_statements(episode_ids, 1, 1, max_binds(&datastore.read_exec()), CHUNK);
    for chunk in ids.chunks(size) {
        let mut args = text_args(chunk);
        args.push(SqlArg::Text(profile_slot.as_str().to_owned()));
        if SqlRuntime::fetch_optional(
            datastore.read_exec(),
            &format!(
                "SELECT 1 FROM ps_episode_file_segment_links l
                   JOIN ps_episode_file_segments s ON s.id = l.segment_id
                   JOIN media_files mf ON mf.id = s.file_id AND mf.title_id = s.title_id
                  WHERE l.snapshot = 'after' AND l.episode_id IN ({})
                    AND s.reverted_at IS NULL AND mf.profile_slot = {{}} AND {live}
                  LIMIT 1",
                placeholders(chunk.len())
            ),
            &args,
        )
        .await?
        .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn protected_upgrade_scopes(
    datastore: &StoreDatastore,
    episode_ids: &[String],
) -> AppResult<HashSet<(String, ProfileSlot)>> {
    let live = live_media_file_predicate_for(datastore, "mf");
    let (ids, size) =
        id_list_statements(episode_ids, 1, 0, max_binds(&datastore.read_exec()), CHUNK);
    let mut scopes = HashSet::new();
    for chunk in ids.chunks(size) {
        let rows = SqlRuntime::fetch_all(
            datastore.read_exec(),
            &format!(
                "SELECT DISTINCT l.episode_id, mf.profile_slot
                   FROM ps_episode_file_segment_links l
                   JOIN ps_episode_file_segments s ON s.id = l.segment_id
                   JOIN media_files mf ON mf.id = s.file_id AND mf.title_id = s.title_id
                  WHERE l.snapshot = 'after' AND l.episode_id IN ({})
                    AND s.reverted_at IS NULL AND {live}",
                placeholders(chunk.len())
            ),
            &text_args(chunk),
        )
        .await?;
        for row in rows {
            scopes.insert((
                row.text("episode_id")?,
                ProfileSlot::from_stored(row.text("profile_slot")?),
            ));
        }
    }
    Ok(scopes)
}

/// Returns the source rows whose union would collapse two ordered segments
/// of one file. Earlier accepted pairs count when several rows share a keeper.
pub(crate) async fn conflicting_merges(
    mut exec: SqlExec<'_, '_>,
    title_id: &str,
    merges: &[scryer_application::EpisodeMerge],
) -> AppResult<HashSet<String>> {
    let ids = merges
        .iter()
        .flat_map(|pair| [&pair.from, &pair.into])
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut coverage = HashMap::<String, HashSet<String>>::new();
    for chunk in ids.chunks(CHUNK) {
        let mut args = text_args(chunk);
        args.push(SqlArg::Text(title_id.to_owned()));
        let rows = SqlRuntime::fetch_all(
            again(&mut exec),
            &format!(
                "SELECT l.episode_id, l.segment_id
                   FROM ps_episode_file_segment_links l
                   JOIN ps_episode_file_segments s ON s.id = l.segment_id
                   JOIN media_files mf ON mf.id = s.file_id AND mf.title_id = s.title_id
                  WHERE l.snapshot = 'after' AND l.episode_id IN ({})
                    AND s.reverted_at IS NULL AND s.title_id = {{}}",
                placeholders(chunk.len())
            ),
            &args,
        )
        .await?;
        for row in rows {
            coverage
                .entry(row.text("episode_id")?)
                .or_default()
                .insert(row.text("segment_id")?);
        }
    }
    let mut refused = HashSet::new();
    for pair in merges {
        let Some(source) = coverage.remove(&pair.from) else {
            continue;
        };
        let kept = coverage.entry(pair.into.clone()).or_default();
        if source.is_disjoint(kept) {
            kept.extend(source);
        } else {
            refused.insert(pair.from.clone());
        }
    }
    Ok(refused)
}

/// Invalidate reversals when explicit catalog edits change the recorded file.
pub(super) async fn mark_edited(tx: &mut SqlTx<'_>, file_ids: &[String]) -> AppResult<()> {
    let (ids, size) = id_list_statements(file_ids, 1, 0, max_binds(&SqlExec::Tx(tx)), CHUNK);
    for chunk in ids.chunks(size) {
        tx.execute(
            &format!(
                "UPDATE ps_episode_file_segments SET revision = revision + 1
                 WHERE reverted_at IS NULL AND file_id IN ({})",
                placeholders(chunk.len())
            ),
            &text_args(chunk),
        )
        .await?;
    }
    Ok(())
}

/// Invalidate reversals of the chosen file and of the primaries that step
/// down, before a manual promotion changes their roles in this transaction.
pub(super) async fn mark_role_edits(
    tx: &mut SqlTx<'_>,
    episode_ids: &[String],
    chosen_file: &str,
) -> AppResult<()> {
    let (ids, size) = id_list_statements(episode_ids, 1, 3, max_binds(&SqlExec::Tx(tx)), CHUNK);
    for chunk in ids.chunks(size) {
        let mut args = text_args(chunk);
        args.extend(std::iter::repeat_n(SqlArg::Text(chosen_file.to_owned()), 3));
        tx.execute(
            &format!(
                "UPDATE ps_episode_file_segments SET revision = revision + 1
                 WHERE reverted_at IS NULL AND file_id IN (
                      SELECT file_id FROM file_episode_map WHERE episode_id IN ({})
                        AND profile_slot = (SELECT profile_slot FROM media_files WHERE id = {{}})
                        AND ((role = 'primary' AND file_id <> {{}})
                          OR (role <> 'primary' AND file_id = {{}}))
                 )",
                placeholders(chunk.len())
            ),
            &args,
        )
        .await?;
    }
    Ok(())
}
