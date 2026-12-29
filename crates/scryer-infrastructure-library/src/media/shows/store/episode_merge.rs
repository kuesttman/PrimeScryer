//! One transaction that moves everything recorded for a doubled episode row
//! to the row that stays, and then removes the emptied one.
//!
//! Every table that names an episode is listed here on purpose, foreign key
//! or not: a cascade would otherwise drop the files, wanted items and
//! decisions of the old row, and a reference without a key would dangle.
//! Catalog rows only: no file is read, moved or removed, and nothing here
//! emits an event a file operation reacts to.
//!
//! Left as they are, on purpose:
//! * lifecycle candidates and runs: handing a pending removal to another
//!   episode would widen what it may delete. A candidate whose episode is
//!   gone retires on its own.
//! * `poster_overlay_episode_masters`: cached stills, stored under the row's
//!   id. They cascade and the kept episode gets its own.
//! * `image_proxy_sources` and the indexer coverage tables: caches rewritten
//!   on use and pruned by age.
//! * result snapshots of finished runs: a record of what ran then. So are
//!   ended transcodes whose file is gone and refused source downloads.
//! * `ps_catalog_matches`: the next comparison computes them again, and until
//!   then a download whose episode is gone is refused.

pub(super) mod history;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::media::search::media_file_store::episode_segments;
use scryer_application::catalog_sources::refusal::ACQUISITION_TARGET_BUSY;
use scryer_application::episode_file_segments::protected_error;
use scryer_application::location::merge::engine::EPISODE_BEARING_EVENT_TYPES;
use scryer_application::{
    AppError, AppResult, EpisodeMerge, EpisodeRowNumber, EpisodeUnionApproval,
};
use scryer_domain::{LibraryNumbering, LifecycleCandidateState, ReleaseNumbering};
use scryer_infrastructure_sql::domain_event_payload::{
    DomainEventPayloadEncoder, decode_domain_event_payload,
};
use serde_json::Value;

use super::{EPISODE_COLUMNS, SQL_BIND_CHUNK, bind_placeholders, row_to_episode};
use crate::media::catalog_sources::EpisodeNumberChanges;
use crate::media::episode_lookup_retry::{
    episode_numbering_changed, retry_parked_episodes_of_title_tx, retry_parked_episodes_tx,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTarget, SqlTx};

/// Merges one statement carries. Each binds two ids.
const MERGE_CHUNK: usize = 400;

/// Rewritten values one statement carries.
const REWRITE_CHUNK: usize = 100;

/// Events held in memory at a time. A title's history has no bound.
const EVENT_PAGE: usize = 500;

/// Transcodes that have not ended.
const OPEN_TRANSCODES: &str = "('queued', 'running', 'paused', 'assembling')";

/// Tables with no uniqueness over the episode: the reference just moves. The
/// second column narrows the statement to the title where the table has it.
const PLAIN_REFERENCES: &[(&str, &str, Option<&str>)] = &[
    ("download_submissions", "episode_id", None),
    ("download_import_artifacts", "episode_id", None),
    ("workflow_operations", "episode_id", None),
    ("series_movie_links", "linked_episode_id", None),
    ("subtitle_downloads", "episode_id", Some("title_id")),
    (
        "media_server_audience_plays",
        "scryer_episode_id",
        Some("scryer_title_id"),
    ),
    (
        "media_server_audience_favorites",
        "scryer_episode_id",
        Some("scryer_title_id"),
    ),
    (
        "media_server_user_media_signals",
        "scryer_episode_id",
        Some("scryer_title_id"),
    ),
    (
        "ps_catalog_review_decisions",
        "target_episode_id",
        Some("target_title_id"),
    ),
];

/// What happens to a row whose counterpart the kept episode already has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Doubled {
    /// Both rows say the same thing: the moved one goes.
    Drop,
    /// The rows say different things: the old one stays where it is, as it
    /// does when an episode is deleted.
    Leave,
}

/// Tables that keep one row per episode and something else.
struct KeyedReference {
    table: &'static str,
    column: &'static str,
    /// Extra condition on the moved row, and what finds it without a scan
    /// where no index starts with the episode.
    only: &'static str,
    /// How `kept`, a row of the kept episode, equals the moved row in the
    /// rest of the key.
    same_key: &'static str,
    doubled: Doubled,
}

const KEYED_REFERENCES: &[KeyedReference] = &[
    KeyedReference {
        table: "download_submission_episode_links",
        column: "episode_id",
        only: "",
        same_key: "kept.download_id = download_submission_episode_links.download_id",
        doubled: Doubled::Drop,
    },
    KeyedReference {
        table: "episode_external_ids",
        column: "episode_id",
        only: "",
        same_key: "kept.source = episode_external_ids.source
                   AND kept.external_id = episode_external_ids.external_id
                   AND kept.provenance = episode_external_ids.provenance
                   AND kept.source_scope = episode_external_ids.source_scope",
        doubled: Doubled::Drop,
    },
    // These rows are read and moved under both episode locks. An exclusion
    // that committed while the merge waited for those locks follows the file.
    KeyedReference {
        table: "lifecycle_rule_exclusions",
        column: "subject_id",
        only: "AND lifecycle_rule_exclusions.subject_kind = 'episode'
               AND lifecycle_rule_exclusions.title_id IN
                   (SELECT owner.title_id FROM merged
                      JOIN episodes owner ON owner.id = merged.into_id)",
        same_key: "kept.subject_kind = 'episode'
                   AND (kept.rule_set_id = lifecycle_rule_exclusions.rule_set_id
                        OR (kept.rule_set_id IS NULL
                            AND lifecycle_rule_exclusions.rule_set_id IS NULL))",
        doubled: Doubled::Drop,
    },
    KeyedReference {
        table: "media_server_playback_items",
        column: "entity_id",
        only: "AND media_server_playback_items.entity_kind = 'episode'",
        same_key: "kept.entity_kind = 'episode'
                   AND kept.connection_id = media_server_playback_items.connection_id",
        doubled: Doubled::Leave,
    },
    KeyedReference {
        table: "poster_overlay_item_state",
        column: "entity_id",
        only: "AND poster_overlay_item_state.entity_kind = 'episode'",
        same_key: "kept.entity_kind = 'episode'
                   AND kept.connection_id = poster_overlay_item_state.connection_id",
        doubled: Doubled::Leave,
    },
    // The number a client knows the episode by. Numbers are never reused.
    KeyedReference {
        table: "arr_compat_ids",
        column: "scryer_id",
        only: "AND arr_compat_ids.kind = 'episode'",
        same_key: "kept.kind = 'episode'",
        doubled: Doubled::Leave,
    },
];

/// What marks an episode as in use, with the episode's own index.
const IN_USE_BY_EPISODE: &[&str] = &[
    "SELECT 1 FROM file_episode_map x WHERE x.episode_id = e.id",
    "SELECT 1 FROM download_submissions x WHERE x.episode_id = e.id",
    "SELECT 1 FROM download_submission_episode_links x WHERE x.episode_id = e.id",
    "SELECT 1 FROM download_import_artifacts x WHERE x.episode_id = e.id",
    "SELECT 1 FROM media_server_user_media_signals x WHERE x.scryer_episode_id = e.id",
    "SELECT 1 FROM series_movie_links x WHERE x.linked_episode_id = e.id",
    "SELECT 1 FROM wanted_items x
      WHERE x.episode_id = e.id
        AND (x.status <> 'wanted'
          OR EXISTS (SELECT 1 FROM pending_releases p
                      WHERE p.wanted_item_id = x.id
                        AND p.status IN ('waiting', 'standby', 'processing', 'needs_review')))",
];

/// What marks an episode as in use, read once for the whole title. Each binds
/// the title.
pub(super) const IN_USE_BY_TITLE: &[&str] = &[
    "SELECT x.subject_id FROM lifecycle_rule_exclusions x
      WHERE x.title_id = {} AND x.subject_kind = 'episode'",
    "SELECT x.episode_id FROM subtitle_downloads x
      WHERE x.title_id = {} AND x.episode_id IS NOT NULL",
    "SELECT x.subject_id FROM lifecycle_candidates x
      WHERE x.title_id = {} AND x.subject_kind = 'episode'
        AND x.state NOT IN ('succeeded', 'failed', 'canceled', 'excluded')",
    "SELECT x.scryer_episode_id FROM media_server_audience_plays x
      WHERE x.scryer_title_id = {} AND x.scryer_episode_id IS NOT NULL",
    "SELECT x.scryer_episode_id FROM media_server_audience_favorites x
      WHERE x.scryer_title_id = {} AND x.scryer_episode_id IS NOT NULL",
    "SELECT x.target_episode_id FROM ps_catalog_review_decisions x
      WHERE x.target_title_id = {} AND x.target_episode_id IS NOT NULL",
    "SELECT x.episode_id FROM transcode_jobs x
      WHERE x.title_id = {} AND x.episode_id IS NOT NULL
        AND x.state IN ('queued', 'running', 'paused', 'assembling')",
];

/// See [`scryer_application::ShowRepository::list_episode_ids_in_use`].
pub(super) async fn list_episode_ids_in_use(
    target: SqlTarget<'_>,
    title_id: &str,
    episode_ids: &[String],
) -> AppResult<Vec<String>> {
    if episode_ids.is_empty() {
        return Ok(Vec::new());
    }
    let title = || SqlArg::Text(title_id.to_string());
    let mut in_use = HashSet::new();
    for chunk in episode_ids.chunks(SQL_BIND_CHUNK) {
        let mut args = vec![title()];
        args.extend(text_args(chunk));
        args.extend(IN_USE_BY_TITLE.iter().map(|_| title()));
        for row in
            SqlRuntime::fetch_all(SqlExec::Target(target), &in_use_sql(chunk.len()), &args).await?
        {
            in_use.insert(row.text("id")?);
        }
    }

    // Reports and source downloads name their episodes in a list.
    for (sql, column) in [
        (
            "SELECT affected_episode_ids_json FROM media_issues
              WHERE title_id = {} AND status <> 'canceled'",
            "affected_episode_ids_json",
        ),
        (
            "SELECT target_episode_ids FROM ps_catalog_offer_downloads
              WHERE closed_at IS NULL AND target_title_id = {}",
            "target_episode_ids",
        ),
    ] {
        for row in SqlRuntime::fetch_all(SqlExec::Target(target), sql, &[title()]).await? {
            in_use.extend(episode_id_list(&row.text(column)?)?);
        }
    }
    Ok(episode_ids
        .iter()
        .filter(|id| in_use.contains(*id))
        .cloned()
        .collect())
}

/// Binds the title, the episodes, and the title once per query of
/// [`IN_USE_BY_TITLE`].
pub(super) fn in_use_sql(episodes: usize) -> String {
    let marks = IN_USE_BY_EPISODE
        .iter()
        .map(|query| format!("EXISTS ({query})"))
        .chain(
            IN_USE_BY_TITLE
                .iter()
                .map(|query| format!("e.id IN ({query})")),
        )
        .collect::<Vec<_>>()
        .join(" OR ");
    format!(
        "SELECT e.id FROM episodes e WHERE e.title_id = {{}} AND e.id IN ({}) AND ({marks})",
        bind_placeholders(episodes)
    )
}

fn episode_id_list(stored: &str) -> AppResult<Vec<String>> {
    serde_json::from_str(stored)
        .map_err(|error| AppError::Repository(format!("a stored episode list: {error}")))
}

/// See [`scryer_application::ShowRepository::merge_episodes`].
pub(super) async fn merge_episodes_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
    requested_by: Option<&str>,
) -> AppResult<(Vec<String>, Option<String>)> {
    if merges.is_empty() {
        return Ok((Vec::new(), None));
    }
    lock_lifecycle_candidates_tx(tx).await?;
    crate::media::episode_lookup_retry::lock_title_numbering_tx(tx, title_id).await?;
    let kept_apart = history::kept_apart(SqlExec::Tx(tx), title_id, merges).await?;
    if requested_by.is_some() && !kept_apart.is_empty() {
        return Err(AppError::validation_refused(
            scryer_application::episode_merge_refusal::KEPT_APART,
            "an operator has kept this episode pair apart; preview the merge again",
        ));
    }
    let merges = merges
        .iter()
        .filter(|merge| !kept_apart.contains(&merge.from))
        .cloned()
        .collect::<Vec<_>>();
    if merges.is_empty() {
        return Ok((Vec::new(), None));
    }

    // File rows before episode rows, the order a disc analysis is saved in.
    let disc_files = lock_disc_files_tx(tx, title_id, &[]).await?;
    let discs = read_disc_choices(SqlExec::Tx(tx), &disc_files).await?;
    let seasons = if requested_by.is_none() {
        // The operator path already holds the seasons before renumbering.
        Some(lock_seasons_tx(tx, title_id, &[]).await?)
    } else {
        None
    };
    let merges = lock_present_rows(tx, title_id, &merges, seasons.as_ref()).await?;
    if merges.is_empty() {
        return Ok((Vec::new(), None));
    }
    let offers = read_offer_downloads(tx, title_id).await?;
    let before = merges.len();
    let merges = without_held_by_submission(merges, &offers);
    if before != merges.len() {
        tracing::debug!(
            title_id,
            reason = ACQUISITION_TARGET_BUSY,
            held = before - merges.len(),
            "keeping episode rows while a reserved download is being submitted"
        );
    }
    let merges = without_disc_conflicts(without_offer_conflicts(merges, &offers), &discs);
    // Read after the renumbering this transaction made, if any.
    let held = held_by_deletions(SqlExec::Tx(tx), title_id, &[], &merges).await?;
    let mut merges = merges
        .into_iter()
        .filter(|merge| !held.contains(&merge.from))
        .collect::<Vec<_>>();
    let segmented =
        episode_segments::conflicting_merges(SqlExec::Tx(tx), title_id, &merges).await?;
    if requested_by.is_some() && !segmented.is_empty() {
        return Err(protected_error());
    }
    merges.retain(|merge| !segmented.contains(&merge.from));
    if merges.is_empty() {
        return Ok((Vec::new(), None));
    }
    let snapshot = history::MergeSnapshot::capture(tx, &merges, &discs).await?;
    let kept_by_old = kept_by_old(&merges);
    let retired = merges
        .iter()
        .map(|merge| merge.from.clone())
        .collect::<Vec<_>>();

    // The conflict rules compare one old row with the kept one, so two old
    // rows of the same episode go one after the other.
    for round in one_per_kept_row(merges) {
        for chunk in round.chunks(MERGE_CHUNK) {
            move_missing_priorities(tx, title_id, chunk).await?;
            move_file_links(tx, chunk).await?;
            move_wanted_items(tx, chunk).await?;
            move_transcodes(tx, chunk).await?;
            for reference in KEYED_REFERENCES {
                move_keyed_reference(tx, chunk, reference).await?;
            }
            for (table, column, title_column) in PLAIN_REFERENCES {
                let mut args = merge_args(chunk);
                args.extend(title_column.map(|_| SqlArg::Text(title_id.to_string())));
                let sql = plain_reference_sql(chunk.len(), table, column, *title_column);
                tx.execute(&sql, &args).await?;
            }
        }
    }

    rewrite_pending_coverage(tx, title_id, &kept_by_old).await?;
    rewrite_media_issues(tx, title_id, &kept_by_old).await?;
    rewrite_offer_downloads(tx, &offers, &kept_by_old).await?;
    rewrite_disc_choices(tx, discs, &kept_by_old).await?;
    rewrite_domain_events(tx, title_id, &kept_by_old).await?;
    let run_id = snapshot.record(tx, title_id, requested_by).await?;
    move_episode_segments(tx, title_id, &run_id).await?;
    remove_emptied_rows(tx, title_id, &retired).await?;
    // A number the old row claimed can now name the kept one. The signature
    // goes last, after the episodes, as in every write of an episode.
    retry_parked_episodes_of_title_tx(tx, title_id).await?;
    Ok((retired, Some(run_id)))
}

/// Journal which snapshot links moved, then invalidate stale reversals once
/// per record. Undo checks the recorded revision and file identity.
async fn move_episode_segments(tx: &mut SqlTx<'_>, title_id: &str, run_id: &str) -> AppResult<()> {
    let by_run = [
        SqlArg::Text(title_id.to_owned()),
        SqlArg::Text(run_id.to_owned()),
    ];
    let moved = tx
        .execute(
            "INSERT INTO ps_episode_file_segment_merge_links
            (merge_id, segment_id, snapshot, ordinal, file_id)
         SELECT m.id, s.id, l.snapshot, l.ordinal, s.file_id
           FROM ps_episode_merges m
           JOIN ps_episode_file_segment_links l ON l.episode_id = m.from_episode_id
           JOIN ps_episode_file_segments s ON s.id = l.segment_id AND s.title_id = m.title_id
          WHERE m.title_id = {} AND m.run_id = {} AND s.reverted_at IS NULL",
            &by_run,
        )
        .await?;
    if moved == 0 {
        return Ok(());
    }
    tx.execute(
        "UPDATE ps_episode_file_segments SET revision = revision + 1
          WHERE id IN (
              SELECT j.segment_id FROM ps_episode_merges m
              JOIN ps_episode_file_segment_merge_links j ON j.merge_id = m.id
              WHERE m.title_id = {} AND m.run_id = {}
          )",
        &by_run,
    )
    .await?;
    tx.execute(
        "UPDATE ps_episode_file_segment_links AS l SET episode_id = m.into_episode_id
           FROM ps_episode_merges m
           JOIN ps_episode_file_segment_merge_links j ON j.merge_id = m.id
          WHERE m.title_id = {} AND m.run_id = {} AND l.segment_id = j.segment_id
            AND l.snapshot = j.snapshot AND l.ordinal = j.ordinal",
        &by_run,
    )
    .await?;
    Ok(())
}

pub(super) fn plain_reference_sql(
    merges: usize,
    table: &str,
    column: &str,
    title_column: Option<&str>,
) -> String {
    let of_title = title_column
        .map(|title_column| format!(" AND {table}.{title_column} = {{}}"))
        .unwrap_or_default();
    format!(
        "{} UPDATE {table} SET {column} = merged.into_id FROM merged
          WHERE {table}.{column} = merged.from_id{of_title}",
        merged_cte(merges)
    )
}

fn kept_by_old(merges: &[EpisodeMerge]) -> HashMap<String, String> {
    merges
        .iter()
        .map(|merge| (merge.from.clone(), merge.into.clone()))
        .collect()
}

/// The merges whose two rows still belong to the title, with both rows held
/// until the transaction ends. A row another writer removed since the plan was
/// made leaves its merge out. On PostgreSQL the lock also keeps a new file
/// link or wanted item from landing on a row that is about to go.
async fn lock_present_rows(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
    seasons: Option<&HashSet<String>>,
) -> AppResult<Vec<EpisodeMerge>> {
    let old = merges
        .iter()
        .map(|merge| merge.from.as_str())
        .collect::<HashSet<_>>();
    if old.len() != merges.len() || merges.iter().any(|m| old.contains(m.into.as_str())) {
        return Err(AppError::Repository(
            "an episode merge names a row twice or keeps a row it removes".to_string(),
        ));
    }
    let mut ids = merges
        .iter()
        .flat_map(|merge| [merge.from.clone(), merge.into.clone()])
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    // Match the bytewise id order of the episode write batch and the
    // admission lock, including across chunks.
    let order_and_lock = match tx {
        SqlTx::Postgres(_) => r#" COLLATE "C" FOR UPDATE"#,
        SqlTx::Sqlite(_) => "",
    };
    let mut present = HashSet::new();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let mut args = vec![SqlArg::Text(title_id.to_string())];
        args.extend(text_args(chunk));
        let sql = format!(
            "SELECT id, collection_id FROM episodes
              WHERE title_id = {{}} AND id IN ({}) ORDER BY id{order_and_lock}",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &args).await? {
            // A refresh can move an episode to a newly created season while
            // the merge waits for the episode. Moving a wanted item may take
            // that season's FK lock, which would invert the lock order.
            if let Some(seasons) = seasons
                && let Some(season) = row.opt_text("collection_id")?
                && !seasons.contains(&season)
            {
                continue;
            }
            present.insert(row.text("id")?);
        }
    }
    Ok(merges
        .iter()
        .filter(|merge| present.contains(&merge.from) && present.contains(&merge.into))
        .cloned()
        .collect())
}

/// Split into rounds that name each kept row at most once: as many as the most
/// old rows one episode has. A renumbering leaves one behind, so the rest of a
/// large title goes in the first round.
fn one_per_kept_row(merges: Vec<EpisodeMerge>) -> Vec<Vec<EpisodeMerge>> {
    let mut rounds: Vec<Vec<EpisodeMerge>> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for merge in merges {
        let round = seen.entry(merge.into.clone()).or_insert(0);
        if rounds.len() == *round {
            rounds.push(Vec::new());
        }
        rounds[*round].push(merge);
        *round += 1;
    }
    rounds
}

/// Keep the surviving episode's mark, or inherit the retired episode's mark.
async fn move_missing_priorities(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
) -> AppResult<()> {
    let cte = merged_cte(merges.len());
    let mut args = merge_args(merges);
    args.push(SqlArg::Text(title_id.into()));
    tx.execute(
        &format!(
            "{cte} INSERT INTO ps_missing_priorities
                 (scope_key, title_id, episode_id, updated_by, updated_at)
             SELECT 'episode:' || m.into_id, p.title_id, m.into_id, p.updated_by, p.updated_at
             FROM merged m JOIN ps_missing_priorities p ON p.episode_id = m.from_id
             WHERE p.title_id = {{}} ORDER BY m.into_id
             ON CONFLICT (scope_key) DO NOTHING"
        ),
        &args,
    )
    .await?;
    Ok(())
}

/// Files follow the episode. A file linked to both rows keeps one link, and an
/// episode keeps one primary per quality profile: the kept row's own primary
/// stays, and the arriving one becomes an additional file.
async fn move_file_links(tx: &mut SqlTx<'_>, merges: &[EpisodeMerge]) -> AppResult<()> {
    let cte = merged_cte(merges.len());
    let args = merge_args(merges);
    let kept_has_primary = "EXISTS (SELECT 1 FROM file_episode_map other
                                     WHERE other.episode_id = {episode}
                                       AND other.profile_slot = file_episode_map.profile_slot
                                       AND other.role = 'primary')";
    for sql in [
        // The same file was the old row's primary and only an additional of
        // the kept one: it is still the episode's primary.
        format!(
            "{cte} UPDATE file_episode_map SET role = 'primary'
              WHERE role <> 'primary'
                AND episode_id IN (SELECT into_id FROM merged)
                AND EXISTS (SELECT 1 FROM merged
                              JOIN file_episode_map old ON old.episode_id = merged.from_id
                             WHERE merged.into_id = file_episode_map.episode_id
                               AND old.file_id = file_episode_map.file_id
                               AND old.role = 'primary')
                AND NOT {}",
            kept_has_primary.replace("{episode}", "file_episode_map.episode_id")
        ),
        format!(
            "{cte} DELETE FROM file_episode_map
              WHERE episode_id IN (SELECT from_id FROM merged)
                AND EXISTS (SELECT 1 FROM merged
                              JOIN file_episode_map kept ON kept.episode_id = merged.into_id
                             WHERE merged.from_id = file_episode_map.episode_id
                               AND kept.file_id = file_episode_map.file_id)"
        ),
        format!(
            "{cte} UPDATE file_episode_map SET role = 'additional' FROM merged
              WHERE file_episode_map.episode_id = merged.from_id
                AND file_episode_map.role = 'primary'
                AND {}",
            kept_has_primary.replace("{episode}", "merged.into_id")
        ),
        format!(
            "{cte} UPDATE file_episode_map SET episode_id = merged.into_id FROM merged
              WHERE file_episode_map.episode_id = merged.from_id"
        ),
    ] {
        tx.execute(&sql, &args).await?;
    }
    Ok(())
}

/// How far an acquisition scope has got. A download under way outranks a
/// pause, which outranks a finished or an idle one.
fn status_rank(column: &str) -> String {
    format!(
        "CASE {column} WHEN 'grabbed' THEN 3 WHEN 'paused' THEN 2 WHEN 'completed' THEN 1 ELSE 0 END"
    )
}

/// Wanted items follow the episode. Where both rows have one for the same
/// quality profile, the kept row's takes over the decisions and held releases
/// of the other, and its state when that had got further.
async fn move_wanted_items(tx: &mut SqlTx<'_>, merges: &[EpisodeMerge]) -> AppResult<()> {
    let cte = merged_cte(merges.len());
    let args = merge_args(merges);
    let both = "merged
                JOIN wanted_items old ON old.episode_id = merged.from_id
                JOIN wanted_items kept ON kept.episode_id = merged.into_id
                                      AND kept.title_id = old.title_id
                                      AND kept.profile_slot = old.profile_slot";
    let mut statements = ["release_decisions", "pending_releases"]
        .map(|table| {
            format!(
                "{cte}, doubled(old_id, kept_id) AS (SELECT old.id, kept.id FROM {both})
                 UPDATE {table} SET wanted_item_id = doubled.kept_id FROM doubled
                  WHERE {table}.wanted_item_id = doubled.old_id"
            )
        })
        .to_vec();
    statements.push(format!(
        "{cte}, doubled(kept_id, status, grabbed_release, updated_at) AS (
             SELECT kept.id, old.status, old.grabbed_release, old.updated_at FROM {both}
              WHERE {} > {})
         UPDATE wanted_items
            SET status = doubled.status, grabbed_release = doubled.grabbed_release,
                updated_at = doubled.updated_at
           FROM doubled WHERE wanted_items.id = doubled.kept_id",
        status_rank("old.status"),
        status_rank("kept.status"),
    ));
    statements.push(format!(
        "{cte} DELETE FROM wanted_items WHERE id IN (SELECT old.id FROM {both})"
    ));
    statements.push(format!(
        "{cte} UPDATE wanted_items
            SET episode_id = merged.into_id,
                collection_id = CASE WHEN wanted_items.collection_id IS NULL THEN NULL
                    ELSE (SELECT kept.collection_id FROM episodes kept
                           WHERE kept.id = merged.into_id) END
           FROM merged WHERE wanted_items.episode_id = merged.from_id"
    ));
    for sql in &statements {
        tx.execute(sql, &args).await?;
    }
    Ok(())
}

/// Transcodes that have not ended, and the ended ones of the files that now
/// belong to the kept episode. Runs after the files moved.
pub(super) fn transcode_statements(merges: usize) -> [String; 2] {
    let cte = merged_cte(merges);
    [
        format!("state IN {OPEN_TRANSCODES}"),
        "media_file_id IN (SELECT f.file_id FROM merged
                             JOIN file_episode_map f ON f.episode_id = merged.into_id)"
            .to_string(),
    ]
    .map(|found_by| {
        format!(
            "{cte} UPDATE transcode_jobs
                SET episode_id = (SELECT merged.into_id FROM merged
                                   WHERE merged.from_id = transcode_jobs.episode_id)
              WHERE {found_by} AND episode_id IN (SELECT from_id FROM merged)"
        )
    })
}

async fn move_transcodes(tx: &mut SqlTx<'_>, merges: &[EpisodeMerge]) -> AppResult<()> {
    let args = merge_args(merges);
    for sql in transcode_statements(merges.len()) {
        tx.execute(&sql, &args).await?;
    }
    Ok(())
}

async fn move_keyed_reference(
    tx: &mut SqlTx<'_>,
    merges: &[EpisodeMerge],
    reference: &KeyedReference,
) -> AppResult<()> {
    let cte = merged_cte(merges.len());
    let args = merge_args(merges);
    let KeyedReference {
        table,
        column,
        only,
        same_key,
        doubled,
    } = reference;
    if *doubled == Doubled::Drop {
        tx.execute(
            &format!(
                "{cte} DELETE FROM {table}
                  WHERE {table}.{column} IN (SELECT from_id FROM merged)
                    AND EXISTS (SELECT 1 FROM merged
                                  JOIN {table} kept ON kept.{column} = merged.into_id
                                 WHERE merged.from_id = {table}.{column} AND {same_key})
                    {only}"
            ),
            &args,
        )
        .await?;
    }
    tx.execute(
        &format!(
            "{cte} UPDATE {table} SET {column} = merged.into_id FROM merged
              WHERE {table}.{column} = merged.from_id {only}
                AND NOT EXISTS (SELECT 1 FROM {table} kept
                                 WHERE kept.{column} = merged.into_id AND {same_key})"
        ),
        &args,
    )
    .await?;
    Ok(())
}

/// Held releases name what they cover as `episode:<id>` or
/// `episodes:<id>,<id>`, the ids in order.
async fn rewrite_pending_coverage(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let rows = fetch(
        tx,
        "SELECT id, coverage_identity FROM pending_releases
          WHERE title_id = {} AND coverage_identity LIKE 'episode%'",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?;
    let mut rewrites = Vec::new();
    for row in &rows {
        let Some(coverage) = row.opt_text("coverage_identity")? else {
            continue;
        };
        let Some((kind, ids)) = coverage.split_once(':') else {
            continue;
        };
        if !matches!(kind, "episode" | "episodes") {
            continue;
        }
        let ids = ids.split(',').map(str::to_string).collect::<Vec<_>>();
        if let Some(ids) = remap_ids(&ids, kept_by_old) {
            rewrites.push(vec![
                SqlArg::Text(row.text("id")?),
                SqlArg::Text(format!("{kind}:{}", ids.join(","))),
            ]);
        }
    }
    rewrite(
        tx,
        "UPDATE pending_releases SET coverage_identity = changed.a
           FROM changed WHERE pending_releases.id = changed.id",
        &["id", "a"],
        rewrites,
    )
    .await
}

async fn rewrite_media_issues(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let rows = fetch(
        tx,
        "SELECT id, affected_episode_ids_json FROM media_issues WHERE title_id = {}",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?;
    let mut rewrites = Vec::new();
    for row in &rows {
        let stored = row.text("affected_episode_ids_json")?;
        if let Some(ids) = remap_json_ids(&stored, kept_by_old) {
            rewrites.push(vec![SqlArg::Text(row.text("id")?), SqlArg::Text(ids)]);
        }
    }
    rewrite(
        tx,
        "UPDATE media_issues SET affected_episode_ids_json = changed.a
           FROM changed WHERE media_issues.id = changed.id",
        &["id", "a"],
        rewrites,
    )
    .await
}

/// The open source downloads of a title, by
/// `ps_idx_offer_downloads_open_title`. A pending intent still needs its
/// episode: acceptance can persist the scope again when binding the client job.
/// Recovery can also end the binding after proving the intent abandoned.
///
/// The fork's columns collate as "C" and win a comparison with an upstream
/// column, whose primary key then cannot serve it. Both tables grow with
/// activity, so the ids are compared under the upstream collation. Counts,
/// not `EXISTS`, which Postgres may answer by hashing the whole table.
pub(super) fn open_offers_sql(postgres: bool) -> String {
    let upstream = if postgres {
        r#" COLLATE "default""#
    } else {
        ""
    };
    format!(
        "SELECT d.download_id, d.source_id, d.offer_key_version, d.offer_key,
                d.target_episode_ids, d.target_scope_key,
                (SELECT COUNT(*) FROM download_submissions s
                  WHERE s.id = d.download_id{upstream} AND s.title_id = d.target_title_id
                    AND NULLIF(TRIM(s.download_client_item_id), '') IS NOT NULL) = 0
                AND (SELECT COUNT(*) FROM download_client_bindings b
                      WHERE b.download_id = d.download_id{upstream}
                        AND b.ended_at IS NOT NULL) = 0
                AS blocks_merge
           FROM ps_catalog_offer_downloads d
          WHERE d.closed_at IS NULL AND d.target_title_id = {{}}"
    )
}

/// The closed ones that became a download of the title. A client can finish
/// before acceptance comes back. Keep an unbound intent until acceptance or
/// until recovery proves the intent abandoned and ends its binding.
pub(super) const CLOSED_OFFERS: &str =
    "SELECT d.download_id, d.source_id, d.offer_key_version, d.offer_key,
            d.target_episode_ids, d.target_scope_key,
            NULLIF(TRIM(s.download_client_item_id), '') IS NULL
            AND (SELECT COUNT(*) FROM download_client_bindings b
                  WHERE b.download_id = s.id AND b.ended_at IS NULL) > 0 AS blocks_merge
       FROM download_submissions s
       JOIN ps_catalog_offer_downloads d ON d.download_id = s.id
      WHERE s.title_id = {} AND d.closed_at IS NOT NULL";

/// A download started from a source offer. It names its episodes, and is keyed
/// by a digest of them: one open download per offer and target.
struct OfferDownload {
    download_id: String,
    offer: (String, i64, String),
    open: bool,
    blocks_merge: bool,
    episode_ids: Vec<String>,
    scope_key: String,
}

impl OfferDownload {
    /// Its episodes and their digest once `kept_by_old` is applied; `None`
    /// when that changes nothing.
    fn remapped(&self, kept_by_old: &HashMap<String, String>) -> Option<(String, String)> {
        let ids = remap_ids(&self.episode_ids, kept_by_old)?;
        let ids = serde_json::Value::from(ids).to_string();
        let scope_key = blake3::hash(ids.as_bytes()).to_hex().to_string();
        Some((ids, scope_key))
    }
}

async fn read_offer_downloads(tx: &mut SqlTx<'_>, title_id: &str) -> AppResult<Vec<OfferDownload>> {
    let mut offers = Vec::new();
    let open_offers = open_offers_sql(matches!(tx, SqlTx::Postgres(_)));
    for (sql, open) in [(open_offers.as_str(), true), (CLOSED_OFFERS, false)] {
        for row in fetch(tx, sql, &[SqlArg::Text(title_id.to_string())]).await? {
            offers.extend(offer_download(&row, open)?);
        }
    }
    Ok(offers)
}

fn offer_download(row: &SqlRow, open: bool) -> AppResult<Option<OfferDownload>> {
    let blocks_merge = row.bool("blocks_merge")?;
    let episode_ids = match episode_id_list(&row.text("target_episode_ids")?) {
        Ok(ids) => ids,
        Err(error) if open || blocks_merge => return Err(error),
        // History nobody can read names no episode to follow.
        Err(_) => return Ok(None),
    };
    Ok(Some(OfferDownload {
        download_id: row.text("download_id")?,
        offer: (
            row.text("source_id")?,
            row.i64("offer_key_version")?,
            row.text("offer_key")?,
        ),
        open,
        blocks_merge,
        episode_ids,
        scope_key: row.text("target_scope_key")?,
    }))
}

/// The merges whose old row no reserved download may still submit for.
fn without_held_by_submission(
    mut merges: Vec<EpisodeMerge>,
    offers: &[OfferDownload],
) -> Vec<EpisodeMerge> {
    let submitting = offers
        .iter()
        .filter(|offer| offer.blocks_merge)
        .flat_map(|offer| offer.episode_ids.iter().map(String::as_str))
        .collect::<HashSet<_>>();
    merges.retain(|merge| !submitting.contains(merge.from.as_str()));
    merges
}

/// See [`scryer_application::ShowRepository::list_episode_merges_held_by_downloads`].
pub(super) async fn list_merges_held_by_downloads(
    target: SqlTarget<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
) -> AppResult<Vec<String>> {
    if merges.is_empty() {
        return Ok(Vec::new());
    }
    let mut offers = Vec::new();
    let open_offers = open_offers_sql(matches!(target, SqlTarget::Postgres(_)));
    for (sql, open) in [(open_offers.as_str(), true), (CLOSED_OFFERS, false)] {
        let args = [SqlArg::Text(title_id.to_string())];
        for row in SqlRuntime::fetch_all(SqlExec::Target(target), sql, &args).await? {
            offers.extend(offer_download(&row, open)?);
        }
    }
    let kept = without_offer_conflicts(
        without_held_by_submission(merges.to_vec(), &offers),
        &offers,
    );
    let kept = kept_by_old(&kept);
    Ok(merges
        .iter()
        .filter(|merge| !kept.contains_key(&merge.from))
        .map(|merge| merge.from.clone())
        .collect())
}

/// The merges that leave every open source download a target of its own. When
/// one offer is being downloaded for both rows, which of the two is meant is
/// not known, so the rows they name stay as they are. Leaving one merge out
/// changes what the others collide with, so it repeats until none does.
fn without_offer_conflicts(
    mut merges: Vec<EpisodeMerge>,
    offers: &[OfferDownload],
) -> Vec<EpisodeMerge> {
    loop {
        let kept_by_old = kept_by_old(&merges);
        let mut by_target: HashMap<_, Vec<&OfferDownload>> = HashMap::new();
        for offer in offers.iter().filter(|offer| offer.open) {
            let scope_key = offer
                .remapped(&kept_by_old)
                .map_or_else(|| offer.scope_key.clone(), |(_, scope_key)| scope_key);
            by_target
                .entry((&offer.offer, scope_key))
                .or_default()
                .push(offer);
        }
        let contested = by_target
            .into_values()
            .filter(|offers| offers.len() > 1)
            .flatten()
            .flat_map(|offer| offer.episode_ids.iter().map(String::as_str))
            .collect::<HashSet<_>>();
        let before = merges.len();
        merges.retain(|merge| !contested.contains(merge.from.as_str()));
        if merges.len() == before {
            return merges;
        }
    }
}

/// The title's disc images.
async fn disc_file_ids(exec: SqlExec<'_, '_>, title_id: &str) -> AppResult<Vec<String>> {
    let rows = SqlRuntime::fetch_all(
        exec,
        "SELECT id, file_path FROM media_files WHERE title_id = {} ORDER BY id",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?;
    let mut ids = Vec::new();
    for row in &rows {
        if scryer_domain::is_disc_image(std::path::Path::new(&row.text("file_path")?)) {
            ids.push(row.text("id")?);
        }
    }
    Ok(ids)
}

/// [`disc_file_ids`], holding their rows where writers run side by side,
/// together with the files of `also`, so that both are taken in one bytewise
/// id order.
pub(super) async fn lock_disc_files_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    also: &[(String, String)],
) -> AppResult<Vec<String>> {
    let ids = disc_file_ids(SqlExec::Tx(tx), title_id).await?;
    let locked = ids
        .iter()
        .chain(also.iter().map(|(id, _)| id))
        .cloned()
        .collect::<BTreeSet<_>>();
    lock_files_tx(tx, locked).await?;
    Ok(ids)
}

async fn lock_files_tx(tx: &mut SqlTx<'_>, ids: BTreeSet<String>) -> AppResult<()> {
    if matches!(tx, SqlTx::Postgres(_)) {
        let ids = ids.into_iter().collect::<Vec<_>>();
        for chunk in ids.chunks(SQL_BIND_CHUNK) {
            let sql = format!(
                r#"SELECT id FROM media_files WHERE id IN ({}) ORDER BY id COLLATE "C" FOR UPDATE"#,
                bind_placeholders(chunk.len())
            );
            fetch(tx, &sql, &text_args(chunk)).await?;
        }
    }
    Ok(())
}

/// A disc image's saved analysis, holding its choice of an episode per title.
struct DiscChoice {
    file_id: String,
    analysis: Value,
}

impl DiscChoice {
    fn mappings(analysis: &mut Value) -> impl Iterator<Item = &mut Value> {
        analysis
            .pointer_mut("/details/disc/selection/episode_mappings")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
            .filter_map(|mapping| mapping.get_mut("episode_ids")?.as_array_mut())
            .flatten()
    }

    fn episode_ids(&self) -> impl Iterator<Item = &str> {
        self.analysis
            .pointer("/details/disc/selection/episode_mappings")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|mapping| mapping.get("episode_ids")?.as_array())
            .flatten()
            .filter_map(Value::as_str)
    }
}

/// The same executor again, for the next statement.
fn again<'a, 'db>(exec: &'a mut SqlExec<'_, 'db>) -> SqlExec<'a, 'db> {
    match exec {
        SqlExec::Target(target) => SqlExec::Target(*target),
        SqlExec::Tx(tx) => SqlExec::Tx(tx),
    }
}

async fn read_disc_choices(
    mut exec: SqlExec<'_, '_>,
    file_ids: &[String],
) -> AppResult<Vec<DiscChoice>> {
    let mut discs = Vec::new();
    for chunk in file_ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT media_file_id, analysis FROM media_file_analyses WHERE media_file_id IN ({})",
            bind_placeholders(chunk.len())
        );
        for row in SqlRuntime::fetch_all(again(&mut exec), &sql, &text_args(chunk)).await? {
            let Some(stored) = row.opt_bytes("analysis")? else {
                continue;
            };
            let json = scryer_infrastructure_sql::compressed_blob::decompress_text(
                &stored,
                scryer_infrastructure_sql::compressed_blob::MEDIA_ANALYSIS_MAX_BYTES,
            )?;
            let disc = DiscChoice {
                file_id: row.text("media_file_id")?,
                analysis: serde_json::from_str(&json).map_err(|error| {
                    AppError::Repository(format!("a stored disc analysis: {error}"))
                })?,
            };
            if disc.episode_ids().next().is_some() {
                discs.push(disc);
            }
        }
    }
    Ok(discs)
}

/// The merges that leave each disc a title of its own per episode. A disc that
/// maps two of its titles to rows that would become one keeps both rows.
fn without_disc_conflicts(
    mut merges: Vec<EpisodeMerge>,
    discs: &[DiscChoice],
) -> Vec<EpisodeMerge> {
    loop {
        let kept_by_old = kept_by_old(&merges);
        let mut contested = HashSet::new();
        for disc in discs {
            let mut by_target: HashMap<&str, BTreeSet<&str>> = HashMap::new();
            for id in disc.episode_ids() {
                let target = kept_by_old.get(id).map_or(id, String::as_str);
                by_target.entry(target).or_default().insert(id);
            }
            contested.extend(
                by_target
                    .into_values()
                    .filter(|ids| ids.len() > 1)
                    .flatten(),
            );
        }
        let before = merges.len();
        merges.retain(|merge| !contested.contains(merge.from.as_str()));
        if merges.len() == before {
            return merges;
        }
    }
}

pub(super) fn changed_since_preview() -> AppError {
    AppError::validation_refused(
        scryer_application::episode_merge_refusal::PREVIEW_STALE,
        "the title changed since this merge was previewed; preview it again",
    )
}

/// Keeps lifecycle candidates from being written until the transaction ends.
/// The first statement of a union, so that it waits while holding nothing; on
/// SQLite it also makes the transaction a writer from its start.
pub(super) async fn lock_lifecycle_candidates_tx(tx: &mut SqlTx<'_>) -> AppResult<()> {
    let sql = match tx {
        SqlTx::Postgres(_) => "LOCK TABLE lifecycle_candidates IN SHARE MODE",
        SqlTx::Sqlite(_) => "UPDATE lifecycle_candidates SET state = state WHERE 0",
    };
    tx.execute(sql, &[]).await?;
    Ok(())
}

/// Refuses a title whose numbering the operator has chosen since the plan.
pub(super) async fn require_automatic_numbering_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
) -> AppResult<()> {
    let tags = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT tags FROM titles WHERE id = {}",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?
    .ok_or_else(changed_since_preview)?
    .opt_json("tags")?
    .and_then(|tags| serde_json::from_value::<Vec<String>>(tags).ok())
    .unwrap_or_default();
    if ReleaseNumbering::from_title_tags(&tags) != ReleaseNumbering::Auto
        || LibraryNumbering::from_title_tags(&tags) != LibraryNumbering::Official
    {
        return Err(changed_since_preview());
    }
    Ok(())
}

/// Keeps the title's seasons, in id order, with the lock a renumbered row's
/// foreign key takes, and refuses when a season a row goes to is gone.
pub(super) async fn lock_seasons_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    renumber: &[EpisodeRowNumber],
) -> AppResult<HashSet<String>> {
    let lock = match tx {
        SqlTx::Postgres(_) => r#" ORDER BY id COLLATE "C" FOR KEY SHARE"#,
        SqlTx::Sqlite(_) => "",
    };
    let mut seasons = HashSet::new();
    for row in fetch(
        tx,
        &format!("SELECT id FROM collections WHERE title_id = {{}}{lock}"),
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?
    {
        seasons.insert(row.text("id")?);
    }
    if renumber
        .iter()
        .any(|row| !seasons.contains(&row.collection_id))
    {
        return Err(changed_since_preview());
    }
    Ok(seasons)
}

/// Refuses when a row the union writes changed its number, or the files linked
/// to the rows it merges are not the ones the plan read.
pub(super) async fn require_planned_rows_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
    approval: &EpisodeUnionApproval,
) -> AppResult<()> {
    let planned = approval
        .positions
        .iter()
        .map(|(id, season, number)| (id.as_str(), (season.as_str(), number.as_str())))
        .collect::<HashMap<_, _>>();
    let ids = planned.keys().map(|id| id.to_string()).collect::<Vec<_>>();
    let mut unchanged = 0;
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT id, season_number, episode_number FROM episodes WHERE id IN ({})",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &text_args(chunk)).await? {
            let season = row.opt_text("season_number")?.unwrap_or_default();
            let number = row.opt_text("episode_number")?.unwrap_or_default();
            if planned.get(row.text("id")?.as_str()) == Some(&(season.as_str(), number.as_str())) {
                unchanged += 1;
            }
        }
    }
    if unchanged != planned.len() {
        return Err(changed_since_preview());
    }

    let merged = merges
        .iter()
        .flat_map(|merge| [merge.from.clone(), merge.into.clone()])
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut linked = BTreeSet::new();
    for chunk in merged.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT fem.file_id, fem.episode_id, fem.role, fem.profile_slot
               FROM media_files mf JOIN file_episode_map fem ON fem.file_id = mf.id
              WHERE mf.title_id = {{}} AND fem.episode_id IN ({})",
            bind_placeholders(chunk.len())
        );
        let mut args = vec![SqlArg::Text(title_id.to_string())];
        args.extend(text_args(chunk));
        for row in fetch(tx, &sql, &args).await? {
            linked.insert((
                row.text("file_id")?,
                row.text("episode_id")?,
                row.text("role")?,
                row.text("profile_slot")?,
            ));
        }
    }
    let read = approval
        .links
        .iter()
        .map(|link| {
            (
                link.file_id.clone(),
                link.episode_id.clone(),
                link.role.as_str().to_string(),
                link.profile_slot.as_str().to_string(),
            )
        })
        .collect::<BTreeSet<_>>();
    if linked != read {
        return Err(changed_since_preview());
    }
    Ok(())
}

/// The same refusals [`merge_episodes_tx`] filters by, raised for a union the
/// operator approved whole, before it writes anything.
pub(super) async fn require_unheld_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    renumber: &[EpisodeRowNumber],
    merges: &[EpisodeMerge],
) -> AppResult<()> {
    let ids = disc_file_ids(SqlExec::Tx(tx), title_id).await?;
    let discs = read_disc_choices(SqlExec::Tx(tx), &ids).await?;
    if without_disc_conflicts(merges.to_vec(), &discs).len() != merges.len() {
        return Err(AppError::validation_refused(
            scryer_application::episode_merge_refusal::DISC_CONFLICT,
            "a disc would map two of its titles to one episode; preview this merge again",
        ));
    }
    let destinations = renumber
        .iter()
        .map(|row| (row.episode_id.clone(), row.collection_id.clone()))
        .collect::<Vec<_>>();
    if !held_by_deletions(SqlExec::Tx(tx), title_id, &destinations, merges)
        .await?
        .is_empty()
    {
        return Err(AppError::validation_refused(
            scryer_application::episode_merge_refusal::PENDING_DELETION,
            "a waiting deletion would reach more files after this merge; preview it again",
        ));
    }
    if !episode_segments::conflicting_merges(SqlExec::Tx(tx), title_id, merges)
        .await?
        .is_empty()
    {
        return Err(protected_error());
    }
    Ok(())
}

/// See [`scryer_application::ShowRepository::list_episode_merges_held_by_pending_deletions`].
pub(super) async fn list_merges_held_by_deletions(
    target: SqlTarget<'_>,
    title_id: &str,
    destinations: &[(String, String)],
    merges: &[EpisodeMerge],
) -> AppResult<Vec<String>> {
    let held = held_by_deletions(SqlExec::Target(target), title_id, destinations, merges).await?;
    Ok(held.into_iter().collect())
}

/// The candidate states nothing re-opens. A blocked one is not among them: the
/// executor puts it back to due.
fn finished_candidate_states() -> Vec<LifecycleCandidateState> {
    use LifecycleCandidateState as State;
    [
        State::Observing,
        State::PendingAction,
        State::Due,
        State::Executing,
        State::Succeeded,
        State::Failed,
        State::Canceled,
        State::Excluded,
        State::Blocked,
    ]
    .into_iter()
    .filter(|state| match state {
        State::Succeeded | State::Failed | State::Canceled | State::Excluded => true,
        State::Observing
        | State::PendingAction
        | State::Due
        | State::Executing
        | State::Blocked => false,
    })
    .collect()
}

/// Pending child scopes whose action can remove files.
async fn pending_deletion_subjects(
    exec: SqlExec<'_, '_>,
    title_id: &str,
) -> AppResult<(HashSet<String>, HashSet<String>)> {
    // Every state but a finished one. The column is wrapped so that the
    // title's index serves the read, and not the state's, which grows with the
    // library.
    let finished = finished_candidate_states();
    let mut args = vec![SqlArg::Text(title_id.to_string())];
    args.extend(
        finished
            .iter()
            .map(|state| SqlArg::Text(state.as_storage_str().to_string())),
    );
    let sql = format!(
        "SELECT subject_kind, subject_id, decided_actions_json FROM lifecycle_candidates
          WHERE title_id = {{}} AND subject_kind IN ('episode', 'season')
            AND COALESCE(state, '') NOT IN ({})",
        bind_placeholders(finished.len())
    );
    let mut episodes = HashSet::new();
    let mut seasons = HashSet::new();
    for row in SqlRuntime::fetch_all(exec, &sql, &args).await? {
        let deletes = scryer_application::lifecycle_rules::decided_actions_from_json(
            row.opt_text("decided_actions_json")?.as_deref(),
        )
        .is_some_and(|actions| {
            actions.delete_files || actions.delete_title || actions.transcode_replace.is_some()
        });
        if deletes {
            match row.text("subject_kind")?.as_str() {
                "episode" => episodes.insert(row.text("subject_id")?),
                _ => seasons.insert(row.text("subject_id")?),
            };
        }
    }
    Ok((episodes, seasons))
}

/// A file that covers several episodes is left out of the deletion of one of
/// them, or of one season, and the union takes coverage away. So a waiting
/// deletion holds a pair that would hand it a file it does not cover today.
async fn held_by_deletions(
    mut exec: SqlExec<'_, '_>,
    title_id: &str,
    destinations: &[(String, String)],
    merges: &[EpisodeMerge],
) -> AppResult<HashSet<String>> {
    if merges.is_empty() {
        return Ok(HashSet::new());
    }
    let (episodes, seasons) = pending_deletion_subjects(again(&mut exec), title_id).await?;
    if episodes.is_empty() && seasons.is_empty() {
        return Ok(HashSet::new());
    }

    let mut ids = merges
        .iter()
        .flat_map(|merge| [merge.from.as_str(), merge.into.as_str()])
        .chain(destinations.iter().map(|(id, _)| id.as_str()))
        .map(str::to_string)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    let mut season_of = HashMap::new();
    let mut with_files = HashSet::new();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let binds = bind_placeholders(chunk.len());
        let sql = format!("SELECT id, collection_id FROM episodes WHERE id IN ({binds})");
        for row in SqlRuntime::fetch_all(again(&mut exec), &sql, &text_args(chunk)).await? {
            season_of.insert(row.text("id")?, row.opt_text("collection_id")?);
        }
        let sql = format!(
            "SELECT DISTINCT episode_id FROM file_episode_map WHERE episode_id IN ({binds})"
        );
        for row in SqlRuntime::fetch_all(again(&mut exec), &sql, &text_args(chunk)).await? {
            with_files.insert(row.text("episode_id")?);
        }
    }
    let destinations = destinations
        .iter()
        .map(|(id, season)| (id.as_str(), season.as_str()))
        .collect::<HashMap<_, _>>();
    let current = |id: &str| season_of.get(id).and_then(|season| season.as_deref());
    // Files of `id` enter the season `into_season` with a deletion waiting.
    let enters = |id: &str, into_season: &str| {
        seasons.contains(into_season) && current(id) != Some(into_season) && with_files.contains(id)
    };

    let kept = merges
        .iter()
        .map(|merge| merge.into.as_str())
        .collect::<HashSet<_>>();
    // A row renumbered on its own has no pair to hold, so all of them are.
    if destinations
        .iter()
        .any(|(id, season)| !kept.contains(id) && enters(id, season))
    {
        return Ok(merges.iter().map(|merge| merge.from.clone()).collect());
    }
    Ok(merges
        .iter()
        .filter(|merge| {
            let season = destinations
                .get(merge.into.as_str())
                .copied()
                .or_else(|| current(&merge.into));
            (episodes.contains(&merge.into) && with_files.contains(&merge.from))
                || season.is_some_and(|season| {
                    enters(&merge.from, season) || enters(&merge.into, season)
                })
        })
        .map(|merge| merge.from.clone())
        .collect())
}

/// See [`scryer_application::ShowRepository::list_episode_merges_held_by_disc_choices`].
pub(super) async fn list_merges_held_by_discs(
    target: SqlTarget<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
) -> AppResult<Vec<String>> {
    if merges.is_empty() {
        return Ok(Vec::new());
    }
    let ids = disc_file_ids(SqlExec::Target(target), title_id).await?;
    let discs = read_disc_choices(SqlExec::Target(target), &ids).await?;
    let kept = kept_by_old(&without_disc_conflicts(merges.to_vec(), &discs));
    Ok(merges
        .iter()
        .filter(|merge| !kept.contains_key(&merge.from))
        .map(|merge| merge.from.clone())
        .collect())
}

/// Point each disc's choice at the kept rows.
async fn rewrite_disc_choices(
    tx: &mut SqlTx<'_>,
    discs: Vec<DiscChoice>,
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let mut rewrites = Vec::new();
    for mut disc in discs {
        let mut changed = false;
        for id in DiscChoice::mappings(&mut disc.analysis) {
            if let Some(kept) = id.as_str().and_then(|id| kept_by_old.get(id)) {
                *id = Value::String(kept.clone());
                changed = true;
            }
        }
        if changed {
            let stored = scryer_infrastructure_sql::compressed_blob::compress_text(
                &disc.analysis.to_string(),
                scryer_infrastructure_sql::compressed_blob::MEDIA_ANALYSIS_MAX_BYTES,
            )?;
            rewrites.push(vec![
                SqlArg::Text(disc.file_id),
                SqlArg::OptBytes(Some(stored)),
            ]);
        }
    }
    rewrite(
        tx,
        "UPDATE media_file_analyses SET analysis = changed.a
           FROM changed WHERE media_file_analyses.media_file_id = changed.id",
        &["id", "a"],
        rewrites,
    )
    .await
}

async fn rewrite_offer_downloads(
    tx: &mut SqlTx<'_>,
    offers: &[OfferDownload],
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let rewrites = offers
        .iter()
        .filter_map(|offer| {
            let (ids, scope_key) = offer.remapped(kept_by_old)?;
            Some(vec![
                SqlArg::Text(offer.download_id.clone()),
                SqlArg::Text(ids),
                SqlArg::Text(scope_key),
            ])
        })
        .collect();
    rewrite(
        tx,
        "UPDATE ps_catalog_offer_downloads
            SET target_episode_ids = changed.a, target_scope_key = changed.b
           FROM changed WHERE ps_catalog_offer_downloads.download_id = changed.id",
        &["id", "a", "b"],
        rewrites,
    )
    .await
}

/// Refuses when a file of `approved` (id, path) is gone or was renamed. On
/// PostgreSQL the rows stay locked, so a rename waits for this transaction;
/// SQLite has one writer.
pub(super) async fn require_approved_paths_tx(
    tx: &mut SqlTx<'_>,
    approved: &[(String, String)],
) -> AppResult<()> {
    let expected = approved
        .iter()
        .map(|(id, path)| (id.as_str(), path.as_str()))
        .collect::<BTreeMap<_, _>>();
    let lock = match tx {
        SqlTx::Postgres(_) => r#" ORDER BY id COLLATE "C" FOR UPDATE"#,
        SqlTx::Sqlite(_) => "",
    };
    let ids = expected.keys().map(|id| id.to_string()).collect::<Vec<_>>();
    let mut found = 0;
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT id, file_path FROM media_files WHERE id IN ({}){lock}",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &text_args(chunk)).await? {
            if expected.get(row.text("id")?.as_str()) == Some(&row.text("file_path")?.as_str()) {
                found += 1;
            }
        }
    }
    if found != expected.len() {
        return Err(AppError::validation_refused(
            scryer_application::episode_merge_refusal::PREVIEW_STALE,
            "a file changed since this merge was previewed; preview it again",
        ));
    }
    Ok(())
}

/// What `update_episode_tx` does for a new number, season and type, with one
/// read and one write per chunk.
pub(super) async fn renumber_rows_tx(
    tx: &mut SqlTx<'_>,
    rows: &[EpisodeRowNumber],
) -> AppResult<()> {
    let mut numbers = EpisodeNumberChanges::default();
    let mut renumbered = BTreeSet::new();
    for chunk in rows.chunks(REWRITE_CHUNK) {
        let ids = chunk
            .iter()
            .map(|row| row.episode_id.clone())
            .collect::<Vec<_>>();
        let sql = format!(
            "SELECT {EPISODE_COLUMNS} FROM episodes WHERE id IN ({})",
            bind_placeholders(chunk.len())
        );
        let mut before = HashMap::new();
        for row in fetch(tx, &sql, &text_args(&ids)).await? {
            let episode = row_to_episode(&row)?;
            before.insert(episode.id.clone(), episode);
        }
        for row in chunk {
            let old = before.get(&row.episode_id).ok_or_else(|| {
                AppError::not_found_reason(
                    crate::error_reasons::MEDIA_EPISODE_NOT_FOUND,
                    format!("episode {}", row.episode_id),
                )
            })?;
            let mut new = old.clone();
            new.season_number = Some(row.season_number.clone());
            new.episode_number = Some(row.episode_number.clone());
            new.collection_id = Some(row.collection_id.clone());
            new.episode_type = row.episode_type;
            numbers.renumbered(
                &new.title_id,
                (old.season_number.as_deref(), old.episode_number.as_deref()),
                (new.season_number.as_deref(), new.episode_number.as_deref()),
            );
            if episode_numbering_changed(old, &new) {
                renumbered.extend([old.title_id.clone(), new.title_id]);
            }
        }
        let values = chunk
            .iter()
            .map(|row| {
                vec![
                    SqlArg::Text(row.episode_id.clone()),
                    SqlArg::Text(row.season_number.clone()),
                    SqlArg::Text(row.episode_number.clone()),
                    SqlArg::Text(row.collection_id.clone()),
                    SqlArg::Text(row.episode_type.as_str().to_string()),
                ]
            })
            .collect();
        rewrite(
            tx,
            "UPDATE episodes
                SET season_number = changed.s, episode_number = changed.e,
                    collection_id = changed.c, episode_type = changed.t
               FROM changed WHERE episodes.id = changed.id",
            &["id", "s", "e", "c", "t"],
            values,
        )
        .await?;
    }
    numbers.record_tx(tx).await?;
    retry_parked_episodes_tx(tx, renumbered).await
}

/// History names episodes inside the compressed event payloads.
///
/// Read in pages, to bound memory, but inside the union's transaction all the
/// same: history naming a row that is gone would be left behind by a commit
/// between pages.
async fn rewrite_domain_events(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let types = EPISODE_BEARING_EVENT_TYPES
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT sequence, payload_json FROM domain_events
          WHERE title_id = {{}} AND sequence > {{}} AND event_type IN ({types})
          ORDER BY sequence LIMIT {EVENT_PAGE}"
    );
    let mut encoder = DomainEventPayloadEncoder::new();
    let mut after = i64::MIN;
    loop {
        let args = [SqlArg::Text(title_id.to_string()), SqlArg::I64(after)];
        let rows = fetch(tx, &sql, &args).await?;
        let Some(last) = rows.last() else {
            return Ok(());
        };
        after = last.i64("sequence")?;
        rewrite_event_page(tx, &rows, kept_by_old, &mut encoder).await?;
        if rows.len() < EVENT_PAGE {
            return Ok(());
        }
    }
}

async fn rewrite_event_page(
    tx: &mut SqlTx<'_>,
    rows: &[SqlRow],
    kept_by_old: &HashMap<String, String>,
    encoder: &mut DomainEventPayloadEncoder,
) -> AppResult<()> {
    let mut rewrites = Vec::new();
    for row in rows {
        let sequence = row.i64("sequence")?;
        let failed = |error: &dyn std::fmt::Display| {
            AppError::Repository(format!("domain event {sequence}: {error}"))
        };
        let Some(stored) = row.opt_bytes("payload_json")? else {
            continue;
        };
        let mut payload = decode_domain_event_payload(&stored).map_err(|error| failed(&error))?;
        let mut changed = false;
        for field in ["episode_ids", "previous_episode_ids"] {
            if let Some(Value::Array(ids)) =
                payload.get_mut("data").and_then(|data| data.get_mut(field))
            {
                changed |= remap_event_ids(ids, kept_by_old);
            }
        }
        if changed {
            let encoded = encoder.encode(&payload).map_err(|error| failed(&error))?;
            rewrites.push(vec![SqlArg::I64(sequence), SqlArg::OptBytes(Some(encoded))]);
        }
    }
    rewrite(
        tx,
        "UPDATE domain_events SET payload_json = changed.a
           FROM changed WHERE domain_events.sequence = changed.id",
        &["id", "a"],
        rewrites,
    )
    .await
}

/// Remove the old rows, once nothing the cascade would take with them is left.
async fn remove_emptied_rows(tx: &mut SqlTx<'_>, title_id: &str, old: &[String]) -> AppResult<()> {
    let mut numbers = EpisodeNumberChanges::default();
    for chunk in old.chunks(SQL_BIND_CHUNK / 2) {
        let ids = bind_placeholders(chunk.len());
        let args = [text_args(chunk), text_args(chunk)].concat();
        let left = fetch(
            tx,
            &format!(
                "SELECT episode_id FROM file_episode_map WHERE episode_id IN ({ids})
                 UNION ALL
                 SELECT episode_id FROM wanted_items WHERE episode_id IN ({ids})"
            ),
            &args,
        )
        .await?;
        if let Some(row) = left.first() {
            return Err(AppError::Repository(format!(
                "episode {} still has files or wanted items after its merge",
                row.text("episode_id")?
            )));
        }
        let mut args = vec![SqlArg::Text(title_id.to_string())];
        args.extend(text_args(chunk));
        tx.execute(
            &format!(
                "DELETE FROM ps_missing_priorities WHERE title_id = {{}} AND episode_id IN ({ids})"
            ),
            &args,
        )
        .await?;
        let removed = fetch(
            tx,
            &format!(
                "DELETE FROM episodes WHERE title_id = {{}} AND id IN ({ids})
                 RETURNING season_number, episode_number"
            ),
            &args,
        )
        .await?;
        for row in removed {
            let season = row.opt_text("season_number")?;
            let episode = row.opt_text("episode_number")?;
            numbers.renumbered(
                title_id,
                (season.as_deref(), episode.as_deref()),
                (None, None),
            );
        }
    }
    numbers.record_tx(tx).await
}

/// `ids` with every old id replaced, sorted and distinct; `None` when none is.
fn remap_ids(ids: &[String], kept_by_old: &HashMap<String, String>) -> Option<Vec<String>> {
    if !ids.iter().any(|id| kept_by_old.contains_key(id)) {
        return None;
    }
    let mut remapped = ids
        .iter()
        .map(|id| kept_by_old.get(id).unwrap_or(id).clone())
        .collect::<Vec<_>>();
    remapped.sort_unstable();
    remapped.dedup();
    Some(remapped)
}

fn remap_json_ids(stored: &str, kept_by_old: &HashMap<String, String>) -> Option<String> {
    let ids = serde_json::from_str::<Vec<String>>(stored).ok()?;
    serde_json::to_string(&remap_ids(&ids, kept_by_old)?).ok()
}

/// Event ids keep the order they were recorded in.
fn remap_event_ids(ids: &mut Vec<Value>, kept_by_old: &HashMap<String, String>) -> bool {
    let mut changed = false;
    for id in ids.iter_mut() {
        if let Some(kept) = id.as_str().and_then(|id| kept_by_old.get(id)) {
            *id = Value::String(kept.clone());
            changed = true;
        }
    }
    if changed {
        let mut seen = HashSet::new();
        ids.retain(|id| seen.insert(id.to_string()));
    }
    changed
}

/// Write computed values back by key: `changed` holds one row per rewrite.
async fn rewrite(
    tx: &mut SqlTx<'_>,
    update: &str,
    columns: &[&str],
    rewrites: Vec<Vec<SqlArg>>,
) -> AppResult<()> {
    for chunk in rewrites.chunks(REWRITE_CHUNK) {
        let sql = format!("{} {update}", values_cte("changed", columns, chunk.len()));
        tx.execute(&sql, &chunk.concat()).await?;
    }
    Ok(())
}

fn values_cte(name: &str, columns: &[&str], rows: usize) -> String {
    let row = format!("({})", bind_placeholders(columns.len()));
    format!(
        "WITH {name}({}) AS (VALUES {})",
        columns.join(", "),
        vec![row; rows].join(", ")
    )
}

fn merged_cte(merges: usize) -> String {
    values_cte("merged", &["from_id", "into_id"], merges)
}

fn merge_args(merges: &[EpisodeMerge]) -> Vec<SqlArg> {
    merges
        .iter()
        .flat_map(|merge| {
            [
                SqlArg::Text(merge.from.clone()),
                SqlArg::Text(merge.into.clone()),
            ]
        })
        .collect()
}

fn text_args(ids: &[String]) -> Vec<SqlArg> {
    ids.iter().cloned().map(SqlArg::Text).collect()
}

async fn fetch(tx: &mut SqlTx<'_>, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
    SqlRuntime::fetch_all(SqlExec::Tx(tx), sql, args).await
}
