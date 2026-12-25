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
//! * result snapshots of finished runs: a record of what ran then.
//!
//! The scans by title of `ps_catalog_matches`, `ps_catalog_offer_downloads`
//! and `transcode_jobs` have no index. They run only when a title has rows to
//! merge, once per title and provider renumbering.

use std::collections::{HashMap, HashSet};

use scryer_application::location::merge::engine::EPISODE_BEARING_EVENT_TYPES;
use scryer_application::{AppError, AppResult, EpisodeMerge};
use scryer_infrastructure_sql::domain_event_payload::{
    DomainEventPayloadEncoder, decode_domain_event_payload,
};
use serde_json::Value;

use super::{SQL_BIND_CHUNK, bind_placeholders};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTarget, SqlTx};

/// Merges one statement carries. Each binds two ids.
const MERGE_CHUNK: usize = 400;

/// Rewritten values one statement carries.
const REWRITE_CHUNK: usize = 100;

/// Tables with no uniqueness over the episode: the reference just moves. The
/// second column narrows the statement to the title where the table has it.
const PLAIN_REFERENCES: &[(&str, &str, Option<&str>)] = &[
    ("download_submissions", "episode_id", None),
    ("download_import_artifacts", "episode_id", None),
    ("workflow_operations", "episode_id", None),
    ("series_movie_links", "linked_episode_id", None),
    ("subtitle_downloads", "episode_id", Some("title_id")),
    ("transcode_jobs", "episode_id", Some("title_id")),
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
        "ps_catalog_matches",
        "target_episode_id",
        Some("target_title_id"),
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
    /// Extra condition on the moved row.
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
    KeyedReference {
        table: "lifecycle_rule_exclusions",
        column: "subject_id",
        only: "AND lifecycle_rule_exclusions.subject_kind = 'episode'",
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

/// See [`scryer_application::ShowRepository::list_episode_ids_in_use`].
pub(super) async fn list_episode_ids_in_use(
    target: SqlTarget<'_>,
    episode_ids: &[String],
) -> AppResult<Vec<String>> {
    let mut in_use = Vec::new();
    for chunk in episode_ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT e.id FROM episodes e
              WHERE e.id IN ({})
                AND (EXISTS (SELECT 1 FROM file_episode_map f WHERE f.episode_id = e.id)
                  OR EXISTS (SELECT 1 FROM download_submissions s WHERE s.episode_id = e.id)
                  OR EXISTS (SELECT 1 FROM download_submission_episode_links l
                              WHERE l.episode_id = e.id)
                  OR EXISTS (SELECT 1 FROM wanted_items w
                              WHERE w.episode_id = e.id
                                AND (w.status IN ('grabbed', 'paused')
                                  OR EXISTS (SELECT 1 FROM pending_releases p
                                              WHERE p.wanted_item_id = w.id
                                                AND p.status IN ('waiting', 'standby',
                                                                 'processing', 'needs_review')))))",
            bind_placeholders(chunk.len())
        );
        let args = text_args(chunk);
        for row in SqlRuntime::fetch_all(SqlExec::Target(target), &sql, &args).await? {
            in_use.push(row.text("id")?);
        }
    }
    Ok(in_use)
}

/// See [`scryer_application::ShowRepository::merge_episodes`].
pub(super) async fn merge_episodes_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
) -> AppResult<u64> {
    let merges = lock_present_rows(tx, title_id, merges).await?;
    if merges.is_empty() {
        return Ok(0);
    }
    let kept_by_old = merges
        .iter()
        .map(|merge| (merge.from.clone(), merge.into.clone()))
        .collect::<HashMap<_, _>>();

    // The conflict rules compare one old row with the kept one, so two old
    // rows of the same episode go one after the other.
    for round in one_per_kept_row(merges) {
        for chunk in round.chunks(MERGE_CHUNK) {
            move_monitoring(tx, chunk).await?;
            move_file_links(tx, chunk).await?;
            move_wanted_items(tx, chunk).await?;
            for reference in KEYED_REFERENCES {
                move_keyed_reference(tx, chunk, reference).await?;
            }
            for (table, column, title_column) in PLAIN_REFERENCES {
                let of_title = title_column
                    .map(|title_column| format!(" AND {table}.{title_column} = {{}}"))
                    .unwrap_or_default();
                let mut args = merge_args(chunk);
                args.extend(title_column.map(|_| SqlArg::Text(title_id.to_string())));
                let sql = format!(
                    "{} UPDATE {table} SET {column} = merged.into_id FROM merged
                      WHERE {table}.{column} = merged.from_id{of_title}",
                    merged_cte(chunk.len())
                );
                tx.execute(&sql, &args).await?;
            }
        }
    }

    rewrite_pending_coverage(tx, title_id, &kept_by_old).await?;
    rewrite_media_issues(tx, title_id, &kept_by_old).await?;
    rewrite_offer_downloads(tx, title_id, &kept_by_old).await?;
    rewrite_domain_events(tx, title_id, &kept_by_old).await?;
    remove_emptied_rows(tx, title_id, kept_by_old.keys().cloned().collect()).await
}

/// The merges whose two rows still belong to the title, with both rows held
/// until the transaction ends. A row another writer removed since the plan was
/// made leaves its merge out. On PostgreSQL the lock also keeps a new file
/// link or wanted item from landing on a row that is about to go.
async fn lock_present_rows(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    merges: &[EpisodeMerge],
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
    let lock = match tx {
        SqlTx::Postgres(_) => " FOR UPDATE",
        SqlTx::Sqlite(_) => "",
    };
    let mut present = HashSet::new();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let mut args = vec![SqlArg::Text(title_id.to_string())];
        args.extend(text_args(chunk));
        let sql = format!(
            "SELECT id FROM episodes WHERE title_id = {{}} AND id IN ({}) ORDER BY id{lock}",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &args).await? {
            present.insert(row.text("id")?);
        }
    }
    Ok(merges
        .iter()
        .filter(|merge| present.contains(&merge.from) && present.contains(&merge.into))
        .cloned()
        .collect())
}

/// Split into rounds that name each kept row at most once.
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

/// The kept episode is monitored when either row was. Acquisition also asks
/// for a monitored season, so when the old row's season was monitored the kept
/// row's becomes it too, as it does when an operator monitors one episode.
async fn move_monitoring(tx: &mut SqlTx<'_>, merges: &[EpisodeMerge]) -> AppResult<()> {
    let cte = merged_cte(merges.len());
    let on = || SqlArg::Bool(true);
    let off = || SqlArg::Bool(false);
    let mut args = merge_args(merges);
    args.extend([on(), off(), on(), off(), on()]);
    tx.execute(
        &format!(
            "{cte} UPDATE collections SET monitored = {{}}
              WHERE monitored = {{}}
                AND id IN (SELECT kept.collection_id
                             FROM merged
                             JOIN episodes old ON old.id = merged.from_id
                             JOIN episodes kept ON kept.id = merged.into_id
                             JOIN collections season ON season.id = old.collection_id
                            WHERE old.monitored = {{}} AND kept.monitored = {{}}
                              AND season.monitored = {{}})"
        ),
        &args,
    )
    .await?;

    let mut args = merge_args(merges);
    args.extend([on(), off(), on()]);
    tx.execute(
        &format!(
            "{cte} UPDATE episodes SET monitored = {{}}
              WHERE monitored = {{}}
                AND id IN (SELECT merged.into_id FROM merged
                             JOIN episodes old ON old.id = merged.from_id
                            WHERE old.monitored = {{}})"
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
              WHERE EXISTS (SELECT 1 FROM merged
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
                  WHERE EXISTS (SELECT 1 FROM merged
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

/// A download started from a source offer names its episodes and is keyed by a
/// digest of them, one open download per offer and target. When the same offer
/// is already open for the kept episode, this one keeps its old target.
async fn rewrite_offer_downloads(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    kept_by_old: &HashMap<String, String>,
) -> AppResult<()> {
    let rows = fetch(
        tx,
        "SELECT download_id, source_id, offer_key_version, offer_key, target_episode_ids,
                target_scope_key, closed_at IS NULL AS is_open
           FROM ps_catalog_offer_downloads WHERE target_title_id = {}
          ORDER BY download_id",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?;
    let mut open = HashSet::new();
    let mut changed = Vec::new();
    for row in &rows {
        let offer = (
            row.text("source_id")?,
            row.i64("offer_key_version")?,
            row.text("offer_key")?,
        );
        let is_open = row.bool("is_open")?;
        if is_open {
            open.insert((offer.clone(), row.text("target_scope_key")?));
        }
        if let Some(ids) = remap_json_ids(&row.text("target_episode_ids")?, kept_by_old) {
            changed.push((row.text("download_id")?, offer, is_open, ids));
        }
    }
    let mut rewrites = Vec::new();
    for (download_id, offer, is_open, ids) in changed {
        let scope_key = blake3::hash(ids.as_bytes()).to_hex().to_string();
        if is_open && !open.insert((offer, scope_key.clone())) {
            continue;
        }
        rewrites.push(vec![
            SqlArg::Text(download_id),
            SqlArg::Text(ids),
            SqlArg::Text(scope_key),
        ]);
    }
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

/// History names episodes inside the compressed event payloads.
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
    let rows = fetch(
        tx,
        &format!(
            "SELECT sequence, payload_json FROM domain_events
              WHERE title_id = {{}} AND event_type IN ({types}) ORDER BY sequence"
        ),
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?;
    let mut encoder = DomainEventPayloadEncoder::new();
    let mut rewrites = Vec::new();
    for row in &rows {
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
async fn remove_emptied_rows(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    old: Vec<String>,
) -> AppResult<u64> {
    let mut removed = 0;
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
        removed += tx
            .execute(
                &format!("DELETE FROM episodes WHERE title_id = {{}} AND id IN ({ids})"),
                &args,
            )
            .await?;
    }
    Ok(removed)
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
