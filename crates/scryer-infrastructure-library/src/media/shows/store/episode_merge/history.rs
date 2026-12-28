//! Durable snapshots and reversal of the catalog changes made by an episode merge.

use chrono::{DateTime, Utc};
use scryer_application::episode_merge_refusal as refusal;
use scryer_application::{
    EpisodeMergeNumbering, EpisodeMergeNumberingSelection, EpisodeMergeOrigin, EpisodeMergeRecord,
    EpisodeMergeUndoTarget,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use super::*;
use crate::media::catalog_sources::time_arg;
use crate::media::episode_lookup_retry::lock_title_numbering_tx;
use crate::queries::sql_runtime::StoreDatastore;

// Include updated_at, which the ordinary episode read does not expose. Use the
// storage row so nullable flags, layout and timestamps survive an exact undo.
const SNAPSHOT_COLUMNS: &str = concat!(
    "id, title_id, collection_id, episode_type, episode_number, season_number, ",
    "episode_label, title, air_date, duration_seconds, has_multi_audio, has_subtitle, ",
    "is_filler, is_recap, absolute_number, contiguous_absolute_number, overview, ",
    "tvdb_id, tmdb_id, image_url, monitored, created_at, updated_at, ",
    "layout_season_number, layout_episode_number, layout_season_name"
);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct FileLink {
    file_id: String,
    role: String,
    profile_slot: String,
    is_filler: Option<bool>,
}

type Links = BTreeMap<String, FileLink>;
type EpisodeLinks = HashMap<String, Links>;
// File -> episode -> link. Keep the order stable in the stored representation.
type FileCoverage = BTreeMap<String, BTreeMap<String, FileLink>>;

#[derive(Serialize, Deserialize)]
struct DiscLink {
    file_id: String,
    index: usize,
}

fn encode(value: &impl Serialize) -> AppResult<String> {
    serde_json::to_string(value)
        .map_err(|e| AppError::Repository(format!("episode merge history: {e}")))
}

fn decode<T: DeserializeOwned>(value: &str) -> AppResult<T> {
    serde_json::from_str(value)
        .map_err(|e| AppError::Repository(format!("episode merge history: {e}")))
}

fn pair_ids<'a>(from: &'a str, into: &'a str) -> (&'a str, &'a str) {
    if from < into {
        (from, into)
    } else {
        (into, from)
    }
}

pub(in crate::media::shows::store) async fn kept_apart(
    mut exec: SqlExec<'_, '_>,
    title_id: &str,
    merges: &[EpisodeMerge],
) -> AppResult<HashSet<String>> {
    let mut blocked = HashSet::new();
    for chunk in merges.chunks(MERGE_CHUNK) {
        let mut args = Vec::with_capacity(chunk.len() * 3 + 1);
        for merge in chunk {
            let (first, second) = pair_ids(&merge.from, &merge.into);
            args.extend([&merge.from[..], first, second].map(|id| SqlArg::Text(id.to_string())));
        }
        args.push(SqlArg::Text(title_id.to_string()));
        let sql = format!(
            "{} SELECT p.from_id FROM pairs p JOIN ps_episode_merge_kept_apart k
             ON k.first_episode_id = p.first_id AND k.second_episode_id = p.second_id
             WHERE k.title_id = {{}}",
            values_cte("pairs", &["from_id", "first_id", "second_id"], chunk.len())
        );
        for row in SqlRuntime::fetch_all(again(&mut exec), &sql, &args).await? {
            blocked.insert(row.text("from_id")?);
        }
    }
    Ok(blocked)
}

fn row_to_link(row: &SqlRow) -> AppResult<FileLink> {
    Ok(FileLink {
        file_id: row.text("file_id")?,
        role: row.text("role")?,
        profile_slot: row.text("profile_slot")?,
        is_filler: row.opt_bool("is_filler")?,
    })
}

async fn read_links(tx: &mut SqlTx<'_>, ids: &BTreeSet<String>) -> AppResult<EpisodeLinks> {
    let mut links = EpisodeLinks::new();
    let ids = ids.iter().cloned().collect::<Vec<_>>();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT file_id, episode_id, role, profile_slot, is_filler
             FROM file_episode_map WHERE episode_id IN ({})",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &text_args(chunk)).await? {
            let link = row_to_link(&row)?;
            links
                .entry(row.text("episode_id")?)
                .or_default()
                .insert(link.file_id.clone(), link);
        }
    }
    Ok(links)
}

async fn read_file_coverage(tx: &mut SqlTx<'_>, ids: BTreeSet<String>) -> AppResult<FileCoverage> {
    let mut coverage = FileCoverage::new();
    let ids = ids.into_iter().collect::<Vec<_>>();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT file_id, episode_id, role, profile_slot, is_filler
             FROM file_episode_map WHERE file_id IN ({})",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &text_args(chunk)).await? {
            let link = row_to_link(&row)?;
            coverage
                .entry(link.file_id.clone())
                .or_default()
                .insert(row.text("episode_id")?, link);
        }
    }
    Ok(coverage)
}

pub(super) struct MergeSnapshot {
    merges: Vec<EpisodeMerge>,
    removed: HashMap<String, String>,
    before: EpisodeLinks,
    discs: HashMap<String, Vec<DiscLink>>,
}

impl MergeSnapshot {
    pub(super) async fn capture(
        tx: &mut SqlTx<'_>,
        merges: &[EpisodeMerge],
        discs: &[DiscChoice],
    ) -> AppResult<Self> {
        let json_row = if matches!(tx, SqlTx::Postgres(_)) {
            "row_to_json(e)::text".to_string()
        } else {
            let columns = SNAPSHOT_COLUMNS
                .split(", ")
                .map(|column| format!("'{column}', e.{column}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("json_object({columns})")
        };
        let mut removed = HashMap::new();
        for chunk in merges.chunks(MERGE_CHUNK) {
            let sql = format!(
                "SELECT id, {json_row} AS snapshot FROM episodes e WHERE id IN ({})",
                bind_placeholders(chunk.len())
            );
            let args = chunk
                .iter()
                .map(|pair| SqlArg::Text(pair.from.clone()))
                .collect::<Vec<_>>();
            for row in fetch(tx, &sql, &args).await? {
                removed.insert(row.text("id")?, row.text("snapshot")?);
            }
        }

        let ids = merges
            .iter()
            .flat_map(|m| [m.from.clone(), m.into.clone()])
            .collect();
        let before = read_links(tx, &ids).await?;
        let mut disc_links: HashMap<String, Vec<DiscLink>> = HashMap::new();
        for disc in discs {
            for (index, id) in disc.episode_ids().enumerate() {
                if removed.contains_key(id) {
                    disc_links
                        .entry(id.to_string())
                        .or_default()
                        .push(DiscLink {
                            file_id: disc.file_id.clone(),
                            index,
                        });
                }
            }
        }
        Ok(Self {
            merges: merges.to_vec(),
            removed,
            before,
            discs: disc_links,
        })
    }

    pub(super) async fn record(
        mut self,
        tx: &mut SqlTx<'_>,
        title_id: &str,
        requested_by: Option<&str>,
    ) -> AppResult<String> {
        let mut counts = HashMap::new();
        for pair in &self.merges {
            *counts.entry(pair.into.clone()).or_insert(0_i64) += 1;
        }
        let kept = counts.keys().cloned().collect();
        let mut after = read_links(tx, &kept).await?;
        let files = self
            .before
            .values()
            .flat_map(|links| links.keys())
            .cloned()
            .collect();
        let mut coverage = Some(encode(&read_file_coverage(tx, files).await?)?);
        let run_id = scryer_domain::Id::new().0;
        let created = time_arg(matches!(tx, SqlTx::Postgres(_)), Utc::now());
        let run_size = self.merges.len() as i64;
        let empty = Links::new();
        let mut anchors = HashSet::new();
        let mut rows = Vec::with_capacity(self.merges.len());
        for (order, pair) in self.merges.into_iter().enumerate() {
            // Store kept links once even when several rows fold into the same
            // episode. The first pair stays the anchor after a partial undo.
            let anchor = anchors.insert(pair.into.clone());
            let before = anchor
                .then(|| encode(self.before.get(&pair.into).unwrap_or(&empty)))
                .transpose()?;
            let after = anchor
                .then(|| encode(&after.remove(&pair.into).unwrap_or_default()))
                .transpose()?;
            let removed_row = self.removed.remove(&pair.from).ok_or_else(|| {
                AppError::Repository("episode row vanished while recording its merge".into())
            })?;
            let removed_links = encode(self.before.get(&pair.from).unwrap_or(&empty))?;
            let disc_links = encode(&self.discs.remove(&pair.from).unwrap_or_default())?;
            rows.push(vec![
                SqlArg::Text(scryer_domain::Id::new().0),
                SqlArg::Text(run_id.clone()),
                SqlArg::Text(title_id.to_string()),
                SqlArg::I64(order as i64),
                SqlArg::I64(run_size),
                SqlArg::I64(counts[&pair.into]),
                SqlArg::Text(pair.from),
                SqlArg::Text(pair.into),
                SqlArg::Text(removed_row),
                SqlArg::Text(removed_links),
                SqlArg::OptText(before),
                SqlArg::OptText(after),
                SqlArg::OptText(coverage.take()),
                SqlArg::Text(disc_links),
                SqlArg::Text(
                    if requested_by.is_some() {
                        "operator"
                    } else {
                        "automatic"
                    }
                    .into(),
                ),
                SqlArg::OptText(requested_by.map(str::to_string)),
                created.clone(),
            ]);
        }
        insert_rows(
            tx,
            "INSERT INTO ps_episode_merges (
                id, run_id, title_id, pair_order, run_size, group_size, from_episode_id,
                into_episode_id, removed_row, removed_links, kept_links_before,
                kept_links_after, file_links_after, disc_links, origin, requested_by, created_at
            )",
            &rows,
            "",
        )
        .await?;
        Ok(run_id)
    }
}

pub(in crate::media::shows::store) async fn list(
    target: SqlTarget<'_>,
    title_id: &str,
    limit: i64,
    offset: i64,
    numbering: EpisodeMergeNumberingSelection,
) -> AppResult<Vec<EpisodeMergeRecord>> {
    let snapshot_column = if numbering.from { ", removed_row" } else { "" };
    let (kept_columns, kept_join) = if numbering.into {
        (
            ", kept.id AS kept_id, kept.season_number, kept.episode_number, kept.absolute_number",
            "LEFT JOIN episodes kept ON kept.id = page.into_episode_id
                                    AND kept.title_id = page.title_id",
        )
    } else {
        ("", "")
    };
    let sql = format!(
        "SELECT page.*{kept_columns}
           FROM (
               SELECT id, run_id, title_id, from_episode_id, into_episode_id,
                      origin, requested_by, created_at, undone_at{snapshot_column}
                 FROM ps_episode_merges WHERE title_id = {{}}
                ORDER BY created_at DESC, id DESC LIMIT {{}} OFFSET {{}}
           ) page
           {kept_join}
          ORDER BY page.created_at DESC, page.id DESC"
    );
    SqlRuntime::fetch_all(
        SqlExec::Target(target),
        &sql,
        &[
            SqlArg::Text(title_id.to_string()),
            SqlArg::I64(limit.clamp(1, 400)),
            SqlArg::I64(offset.max(0)),
        ],
    )
    .await?
    .iter()
    .map(|row| {
        let origin = match row.text("origin")?.as_str() {
            "operator" => EpisodeMergeOrigin::Operator,
            "automatic" => EpisodeMergeOrigin::Automatic,
            _ => return Err(AppError::Repository("unknown episode merge origin".into())),
        };
        // The snapshot is text on both engines. Deserialize only the three
        // numbering fields so damaged snapshots remain listable.
        let from_numbering = if numbering.from {
            row.text("removed_row")
                .ok()
                .and_then(|snapshot| serde_json::from_str(&snapshot).ok())
        } else {
            None
        };
        let into_numbering = if numbering.into && row.opt_text("kept_id")?.is_some() {
            Some(EpisodeMergeNumbering {
                season_number: row.opt_text("season_number")?,
                episode_number: row.opt_text("episode_number")?,
                absolute_number: row.opt_text("absolute_number")?,
            })
        } else {
            None
        };
        Ok(EpisodeMergeRecord {
            id: row.text("id")?,
            run_id: row.text("run_id")?,
            title_id: row.text("title_id")?,
            from_episode_id: row.text("from_episode_id")?,
            into_episode_id: row.text("into_episode_id")?,
            from_numbering,
            into_numbering,
            origin,
            requested_by: row.opt_text("requested_by")?,
            created_at: row.timestamp("created_at")?,
            undone_at: row.opt_timestamp("undone_at")?,
        })
    })
    .collect()
}

fn run_missing() -> AppError {
    AppError::validation_refused(
        refusal::RUN_NOT_FOUND,
        "the episode merge is no longer available",
    )
}

fn links_changed() -> AppError {
    AppError::validation_refused(
        refusal::LINKS_CHANGED,
        "the file links or roles changed after the merge",
    )
}

fn position_taken() -> AppError {
    AppError::validation_refused(
        refusal::POSITION_TAKEN,
        "an episode already occupies the restored row's id or position",
    )
}

struct LoggedPair {
    id: String,
    from: String,
    into: String,
    removed: String,
    old_links: Links,
    kept_before: Option<Links>,
    kept_after: Option<Links>,
    discs: Vec<DiscLink>,
    undone: bool,
}

async fn read_undo_pairs(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    target: &EpisodeMergeUndoTarget,
) -> AppResult<(SqlRow, Vec<LoggedPair>)> {
    let (anchor_sql, id) = match target {
        EpisodeMergeUndoTarget::Pair(id) => (
            "SELECT a.id, a.run_id, a.file_links_after, p.into_episode_id
               FROM ps_episode_merges p
               JOIN ps_episode_merges a ON a.title_id = p.title_id AND a.run_id = p.run_id
              WHERE p.title_id = {} AND p.id = {} AND a.pair_order = 0",
            id,
        ),
        EpisodeMergeUndoTarget::Run(id) => (
            "SELECT a.id, a.run_id, a.file_links_after FROM ps_episode_merges a
              WHERE a.title_id = {} AND a.run_id = {} AND a.pair_order = 0",
            id,
        ),
    };
    // A pair can be in a different group from the anchor holding the run's
    // file coverage. Lock the anchor on the first read so pruning skips it.
    let anchor_lock = if matches!(tx, SqlTx::Postgres(_)) {
        " FOR UPDATE OF a"
    } else {
        ""
    };
    let title = SqlArg::Text(title_id.to_string());
    let anchor = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &format!("{anchor_sql}{anchor_lock}"),
        &[title.clone(), SqlArg::Text(id.clone())],
    )
    .await?
    .ok_or_else(run_missing)?;
    let mut args = vec![title, SqlArg::Text(anchor.text("run_id")?)];
    let group = if matches!(target, EpisodeMergeUndoTarget::Pair(_)) {
        args.push(SqlArg::Text(anchor.text("into_episode_id")?));
        "AND into_episode_id = {}"
    } else {
        ""
    };
    // Lock the run in the order of its writes. Pruning skips these rows.
    let lock = if matches!(tx, SqlTx::Postgres(_)) {
        " FOR UPDATE"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id, from_episode_id, into_episode_id, removed_row, removed_links,
                kept_links_before, kept_links_after, disc_links, undone_at, run_size, group_size,
                pair_order
           FROM ps_episode_merges WHERE title_id = {{}} AND run_id = {{}} {group}
            AND pair_order > {{}} ORDER BY pair_order LIMIT {{}}{lock}"
    );
    let mut rows = Vec::new();
    let mut after = -1;
    loop {
        let mut page_args = args.clone();
        page_args.extend([SqlArg::I64(after), SqlArg::I64(MERGE_CHUNK as i64)]);
        let page = fetch(tx, &sql, &page_args).await?;
        let complete = page.len() < MERGE_CHUNK;
        if let Some(last) = page.last() {
            after = last.i64("pair_order")?;
        }
        rows.extend(page);
        if complete {
            break;
        }
    }
    let first = rows.first().ok_or_else(run_missing)?;
    let size = if group.is_empty() {
        "run_size"
    } else {
        "group_size"
    };
    if first.i64(size)? != rows.len() as i64 {
        return Err(run_missing());
    }
    let mut pairs = Vec::with_capacity(rows.len());
    for row in rows {
        pairs.push(LoggedPair {
            id: row.text("id")?,
            from: row.text("from_episode_id")?,
            into: row.text("into_episode_id")?,
            removed: row.text("removed_row")?,
            old_links: decode(&row.text("removed_links")?)?,
            kept_before: row
                .opt_text("kept_links_before")?
                .as_deref()
                .map(decode)
                .transpose()?,
            kept_after: row
                .opt_text("kept_links_after")?
                .as_deref()
                .map(decode)
                .transpose()?,
            discs: decode(&row.text("disc_links")?)?,
            undone: row.opt_timestamp("undone_at")?.is_some(),
        });
    }
    Ok((anchor, pairs))
}

async fn insert_rows(
    tx: &mut SqlTx<'_>,
    prefix: &str,
    rows: &[Vec<SqlArg>],
    suffix: &str,
) -> AppResult<()> {
    for chunk in rows.chunks(MERGE_CHUNK) {
        let tuple = format!("({})", bind_placeholders(chunk[0].len()));
        let values = vec![tuple; chunk.len()].join(", ");
        tx.execute(
            &format!("{prefix} VALUES {values} {suffix}"),
            &chunk.concat(),
        )
        .await?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct RestoredEpisode {
    id: String,
    title_id: String,
    season_number: Option<String>,
    episode_number: Option<String>,
    collection_id: Option<String>,
}

struct UndoLinks {
    current: EpisodeLinks,
    restored: EpisodeLinks,
    new_expectations: Vec<Vec<SqlArg>>,
}

/// Validate every association of files involved in this undo, including their
/// links to episodes outside the merger. Advance the expected state for a
/// later partial undo of the same run.
async fn plan_file_coverage(
    tx: &mut SqlTx<'_>,
    anchor: &SqlRow,
    links: &UndoLinks,
) -> AppResult<String> {
    let stored = anchor
        .opt_text("file_links_after")?
        .ok_or_else(run_missing)?;
    let mut expected: FileCoverage = decode(&stored)?;

    let files = links
        .current
        .values()
        .chain(links.restored.values())
        .flat_map(|links| links.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let current = read_file_coverage(tx, files.clone()).await?;
    if files.iter().any(|id| expected.get(id) != current.get(id)) {
        return Err(links_changed());
    }
    for (episode, links) in &links.current {
        for file in links.keys() {
            if let Some(coverage) = expected.get_mut(file) {
                coverage.remove(episode);
            }
        }
    }
    for (episode, links) in &links.restored {
        for (file, link) in links {
            expected
                .entry(file.clone())
                .or_default()
                .insert(episode.clone(), link.clone());
        }
    }
    encode(&expected)
}

/// Reapply the link rules of `move_file_links` to the pairs that remain
/// merged. One primary per slot, the existing link wins on duplicate files,
/// and an old primary can promote that existing link in an empty slot.
fn fold_links(kept: &mut Links, primary_slots: &mut HashSet<String>, old: &Links) {
    for link in old.values().filter(|link| link.role == "primary") {
        if let Some(existing) = kept.get_mut(&link.file_id)
            && primary_slots.insert(existing.profile_slot.clone())
        {
            existing.role = "primary".to_string();
        }
    }
    for link in old.values() {
        kept.entry(link.file_id.clone()).or_insert_with(|| {
            let mut arriving = link.clone();
            if arriving.role == "primary" && !primary_slots.insert(arriving.profile_slot.clone()) {
                arriving.role = "additional".to_string();
            }
            arriving
        });
    }
}

fn select_pair(target: &EpisodeMergeUndoTarget, pair: &LoggedPair) -> bool {
    !pair.undone
        && match target {
            EpisodeMergeUndoTarget::Pair(id) => &pair.id == id,
            EpisodeMergeUndoTarget::Run(_) => true,
        }
}

async fn plan_links(
    tx: &mut SqlTx<'_>,
    pairs: &[LoggedPair],
    target: &EpisodeMergeUndoTarget,
) -> AppResult<UndoLinks> {
    let kept = pairs.iter().map(|pair| pair.into.clone()).collect();
    let mut current = read_links(tx, &kept).await?;
    let mut restored = EpisodeLinks::new();
    let mut new_expectations = Vec::new();
    let mut groups: BTreeMap<&str, Vec<&LoggedPair>> = BTreeMap::new();
    for pair in pairs {
        groups.entry(&pair.into).or_default().push(pair);
    }
    for (into, group) in groups {
        let anchor = group[0];
        let actual = current.entry(into.to_string()).or_default();
        if anchor.kept_after.as_ref() != Some(&*actual) {
            return Err(links_changed());
        }
        let mut links = anchor.kept_before.clone().ok_or_else(run_missing)?;
        let mut primary_slots = links
            .values()
            .filter(|link| link.role == "primary")
            .map(|link| link.profile_slot.clone())
            .collect::<HashSet<_>>();
        for pair in group {
            if select_pair(target, pair) {
                restored.insert(pair.from.clone(), pair.old_links.clone());
            } else if !pair.undone {
                fold_links(&mut links, &mut primary_slots, &pair.old_links);
            }
        }
        new_expectations.push(vec![
            SqlArg::Text(anchor.id.clone()),
            SqlArg::Text(encode(&links)?),
        ]);
        restored.insert(into.to_string(), links);
    }
    Ok(UndoLinks {
        current,
        restored,
        new_expectations,
    })
}

async fn validate_positions(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    pairs: &[&LoggedPair],
) -> AppResult<HashMap<String, RestoredEpisode>> {
    let seasons = lock_seasons_tx(tx, title_id, &[]).await?;
    let mut restored = HashMap::new();
    for pair in pairs {
        let episode: RestoredEpisode = decode(&pair.removed)?;
        if episode.id != pair.from || episode.title_id != title_id {
            return Err(AppError::Repository(
                "episode merge snapshot has the wrong identity".into(),
            ));
        }
        if episode
            .collection_id
            .as_ref()
            .is_some_and(|id| !seasons.contains(id))
        {
            return Err(AppError::validation_refused(
                refusal::SEASON_MISSING,
                "the removed episode's original season no longer exists",
            ));
        }
        restored.insert(episode.id.clone(), episode);
    }

    // A restore inserts a row at an old position. Hold the title's existing
    // episodes while checking their positions, including rows outside the run
    // that could be renumbered to one of the positions we restore. Foreign key
    // checks on existing episodes can continue while their numbering is held.
    let lock = if matches!(tx, SqlTx::Postgres(_)) {
        r#" ORDER BY id COLLATE "C" FOR NO KEY UPDATE"#
    } else {
        ""
    };
    let rows = fetch(tx, &format!(
        "SELECT id, season_number, episode_number, collection_id FROM episodes WHERE title_id = {{}}{lock}"
    ), &[SqlArg::Text(title_id.to_string())]).await?;
    let normalize = |value: String| value.parse::<i64>().map_or(value, |n| n.to_string());
    let mut positions = HashSet::new();
    let mut collection_positions = HashSet::new();
    let mut current = HashSet::new();
    for row in rows {
        let id = row.text("id")?;
        if restored.contains_key(&id) {
            return Err(position_taken());
        }
        current.insert(id);
        let number = row.opt_text("episode_number")?.map(normalize);
        if let Some(number) = number {
            if let Some(season) = row.opt_text("season_number")? {
                positions.insert((normalize(season), number.clone()));
            }
            if let Some(season) = row.opt_text("collection_id")? {
                collection_positions.insert((season, number));
            }
        }
    }
    for episode in restored.values() {
        if let Some(number) = episode.episode_number.clone().map(normalize) {
            if let Some(season) = episode.season_number.clone()
                && !positions.insert((normalize(season), number.clone()))
            {
                return Err(position_taken());
            }
            if let Some(season) = &episode.collection_id
                && !collection_positions.insert((season.clone(), number))
            {
                return Err(position_taken());
            }
        }
    }
    if pairs.iter().any(|pair| !current.contains(&pair.into)) {
        return Err(links_changed());
    }
    Ok(restored)
}

/// Compare complete coverage, including episodes outside the run. A waiting
/// deletion can gain a file directly, or become executable when the undo
/// removes a shared file that made its scope ambiguous.
async fn require_deletion_scope_unchanged(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    links: &UndoLinks,
    episodes: &HashMap<String, RestoredEpisode>,
) -> AppResult<()> {
    let (pending_episodes, pending_seasons) =
        pending_deletion_subjects(SqlExec::Tx(tx), title_id).await?;
    if pending_episodes.is_empty() && pending_seasons.is_empty() {
        return Ok(());
    }

    let mut changed: HashMap<&str, Vec<&str>> = HashMap::new();
    let empty = Links::new();
    for (episode, restored) in &links.restored {
        let current = links.current.get(episode).unwrap_or(&empty);
        for file in restored.keys() {
            if !current.contains_key(file) {
                changed.entry(file).or_default();
            }
        }
        for file in current.keys() {
            if !restored.contains_key(file) {
                changed.entry(file).or_default().push(episode);
            }
        }
    }
    let mut after: HashMap<&str, Vec<(&str, Option<&str>)>> = HashMap::new();
    for (episode, restored) in &links.restored {
        for file in restored
            .keys()
            .filter(|file| changed.contains_key(file.as_str()))
        {
            if let Some(row) = episodes.get(episode) {
                after
                    .entry(file)
                    .or_default()
                    .push((episode, row.collection_id.as_deref()));
            }
        }
    }
    let ids = changed.keys().map(|id| id.to_string()).collect::<Vec<_>>();
    let mut before: HashMap<String, Vec<(String, Option<String>)>> = HashMap::new();
    let mut ambiguous_owner = HashSet::new();
    for chunk in ids.chunks(SQL_BIND_CHUNK) {
        let sql = format!(
            "SELECT f.file_id, f.episode_id, e.collection_id, mf.title_id AS owner_id,
                    EXISTS (SELECT 1 FROM file_series_movie_link_map film
                             WHERE film.file_id = f.file_id) AS linked_film
               FROM file_episode_map f
               JOIN episodes e ON e.id = f.episode_id
               JOIN media_files mf ON mf.id = f.file_id
              WHERE f.file_id IN ({})",
            bind_placeholders(chunk.len())
        );
        for row in fetch(tx, &sql, &text_args(chunk)).await? {
            let file_id = row.text("file_id")?;
            if row.text("owner_id")? != title_id || row.bool("linked_film")? {
                ambiguous_owner.insert(file_id.clone());
            }
            before
                .entry(file_id)
                .or_default()
                .push((row.text("episode_id")?, row.opt_text("collection_id")?));
        }
    }

    // The undo writes only old links or a kept episode's previously merged
    // links. A kept association that returns after a partial undo was present
    // whenever any still-merged pair depended on it, so only restored rows can
    // add associations. Losing associations may unblock another scope.
    for (file, removed) in changed {
        let old = before.get(file).map_or(&[][..], Vec::as_slice);
        let removed: HashSet<&str> = removed.into_iter().collect();
        let previously = old
            .iter()
            .map(|(id, season)| (id.as_str(), season.as_deref()));
        let next = previously
            .clone()
            .filter(|(id, _)| !removed.contains(*id))
            .chain(after.remove(file).unwrap_or_default());
        let scopes = |links: Vec<(&str, Option<&str>)>| {
            let ambiguous = ambiguous_owner.contains(file);
            let episode_count = links.len();
            let season_count = links
                .iter()
                .map(|(_, season)| *season)
                .collect::<HashSet<_>>()
                .len();
            let episodes = links
                .iter()
                .filter(|(id, _)| pending_episodes.contains(*id))
                .map(|(id, _)| (id.to_string(), ambiguous || episode_count != 1))
                .collect::<HashMap<_, _>>();
            let seasons = links
                .iter()
                .filter_map(|(_, season)| *season)
                .filter(|id| pending_seasons.contains(*id))
                .map(|id| (id.to_string(), ambiguous || season_count != 1))
                .collect::<HashMap<_, _>>();
            (episodes, seasons)
        };
        let (old_episodes, old_seasons) = scopes(previously.collect());
        let (new_episodes, new_seasons) = scopes(next.collect());
        let expands = |before: &HashMap<String, bool>, after: &HashMap<String, bool>| {
            after.keys().any(|id| !before.contains_key(id))
                || before
                    .iter()
                    .any(|(id, blocked)| *blocked && after.get(id) != Some(&true))
        };
        if expands(&old_episodes, &new_episodes) || expands(&old_seasons, &new_seasons) {
            return Err(AppError::validation_refused(
                refusal::PENDING_DELETION,
                "undoing the merge could extend a waiting deletion to more files",
            ));
        }
    }
    Ok(())
}

async fn restore_episodes(
    tx: &mut SqlTx<'_>,
    pairs: &[&LoggedPair],
    episodes: &HashMap<String, RestoredEpisode>,
) -> AppResult<()> {
    let mut numbers = EpisodeNumberChanges::default();
    let postgres = matches!(tx, SqlTx::Postgres(_));
    let columns = SNAPSHOT_COLUMNS.split(", ").collect::<Vec<_>>();
    let select = if postgres {
        format!(
            "SELECT {} FROM saved CROSS JOIN LATERAL
             json_populate_record(NULL::episodes, CAST(saved.snapshot AS json)) AS restored WHERE TRUE",
            columns.iter().map(|column| format!("restored.{column}")).collect::<Vec<_>>().join(", ")
        )
    } else {
        format!(
            "SELECT {} FROM saved WHERE 1",
            columns
                .iter()
                .map(|column| format!("json_extract(snapshot, '$.{column}')"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    for chunk in pairs.chunks(MERGE_CHUNK) {
        let args = chunk
            .iter()
            .map(|pair| SqlArg::Text(pair.removed.clone()))
            .collect::<Vec<_>>();
        let sql = format!(
            "{} INSERT INTO episodes ({SNAPSHOT_COLUMNS}) {select} ON CONFLICT (id) DO NOTHING",
            values_cte("saved", &["snapshot"], chunk.len())
        );
        if tx.execute(&sql, &args).await? != chunk.len() as u64 {
            return Err(position_taken());
        }
        for pair in chunk {
            let row = &episodes[&pair.from];
            numbers.renumbered(
                &row.title_id,
                (None, None),
                (row.season_number.as_deref(), row.episode_number.as_deref()),
            );
        }
    }
    numbers.record_tx(tx).await
}

async fn copy_lifecycle_exclusions(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    pairs: &[&LoggedPair],
) -> AppResult<()> {
    let new_id = if matches!(tx, SqlTx::Postgres(_)) {
        "gen_random_uuid()::text"
    } else {
        "lower(hex(randomblob(16)))"
    };
    // The kept row may have gained or lost protections since the merge.
    for chunk in pairs.chunks(MERGE_CHUNK) {
        let mut args = chunk
            .iter()
            .flat_map(|pair| {
                [
                    SqlArg::Text(pair.from.clone()),
                    SqlArg::Text(pair.into.clone()),
                ]
            })
            .collect::<Vec<_>>();
        args.push(SqlArg::Text(title_id.to_string()));
        let sql = format!(
            "{} INSERT INTO lifecycle_rule_exclusions
                (id, rule_set_id, title_id, subject_kind, subject_id, reason, created_by, created_at)
             SELECT {new_id}, x.rule_set_id, x.title_id, x.subject_kind, p.from_id,
                    x.reason, x.created_by, x.created_at
               FROM restored p JOIN lifecycle_rule_exclusions x ON x.subject_id = p.into_id
              WHERE x.title_id = {{}} AND x.subject_kind = 'episode'
             ON CONFLICT DO NOTHING",
            values_cte("restored", &["from_id", "into_id"], chunk.len())
        );
        tx.execute(&sql, &args).await?;
    }
    Ok(())
}

async fn mark_kept_apart(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    pairs: &[LoggedPair],
    target: &EpisodeMergeUndoTarget,
) -> AppResult<()> {
    const MAX_PAIRWISE_GROUP: usize = 16;
    let mut groups: BTreeMap<&str, Vec<&LoggedPair>> = BTreeMap::new();
    for pair in pairs {
        groups.entry(&pair.into).or_default().push(pair);
    }
    let mut rows = Vec::new();
    let mut mark = |a: &str, b: &str| {
        let (first, second) = pair_ids(a, b);
        rows.push(Vec::from(
            [title_id, first, second].map(|id| SqlArg::Text(id.to_owned())),
        ));
    };
    for (into, group) in groups {
        for (index, pair) in group.iter().enumerate() {
            if !select_pair(target, pair) {
                continue;
            }
            mark(&pair.from, into);
            // With a large group, keep only the marks against the kept row
            // so pairwise marks cannot cause quadratic growth.
            if group.len() > MAX_PAIRWISE_GROUP {
                continue;
            }
            for (other_index, other) in group.iter().enumerate() {
                if other.undone || (other_index > index && select_pair(target, other)) {
                    mark(&pair.from, &other.from);
                }
            }
        }
    }
    insert_rows(
        tx,
        "INSERT INTO ps_episode_merge_kept_apart (title_id, first_episode_id, second_episode_id)",
        &rows,
        "ON CONFLICT DO NOTHING",
    )
    .await
}

async fn write_restored_links(tx: &mut SqlTx<'_>, links: UndoLinks) -> AppResult<()> {
    // Remove only the links this undo read. A link added meanwhile stays.
    let read = links
        .current
        .iter()
        .flat_map(|(episode, links)| links.keys().map(move |file| (file, episode)))
        .collect::<Vec<_>>();
    for chunk in read.chunks(MERGE_CHUNK) {
        let args = chunk
            .iter()
            .flat_map(|(file, episode)| [file, episode].map(|id| SqlArg::Text(id.to_string())))
            .collect::<Vec<_>>();
        let sql = format!(
            "{} DELETE FROM file_episode_map
              WHERE (file_id, episode_id) IN (SELECT file_id, episode_id FROM stale)",
            values_cte("stale", &["file_id", "episode_id"], chunk.len())
        );
        tx.execute(&sql, &args).await?;
    }
    let mut rows = Vec::new();
    let mut restored = links.restored.into_iter().collect::<Vec<_>>();
    restored.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    for (episode, links) in restored {
        for link in links.into_values() {
            rows.push(vec![
                SqlArg::Text(link.file_id),
                SqlArg::Text(episode.clone()),
                SqlArg::Text(link.role),
                SqlArg::Text(link.profile_slot),
                SqlArg::OptBool(link.is_filler),
            ]);
        }
    }
    insert_rows(
        tx,
        "INSERT INTO file_episode_map (file_id, episode_id, role, profile_slot, is_filler)",
        &rows,
        "",
    )
    .await?;
    rewrite(
        tx,
        "UPDATE ps_episode_merges SET kept_links_after = changed.links
           FROM changed WHERE ps_episode_merges.id = changed.id",
        &["id", "links"],
        links.new_expectations,
    )
    .await
}

async fn plan_disc_restore(
    tx: &mut SqlTx<'_>,
    pairs: &[&LoggedPair],
) -> AppResult<Vec<Vec<SqlArg>>> {
    let mut changes: BTreeMap<String, HashMap<usize, &LoggedPair>> = BTreeMap::new();
    for pair in pairs {
        for disc in &pair.discs {
            changes
                .entry(disc.file_id.clone())
                .or_default()
                .insert(disc.index, pair);
        }
    }
    let ids = changes.keys().cloned().collect::<Vec<_>>();
    let mut rewrites = Vec::new();
    for mut disc in read_disc_choices(SqlExec::Tx(tx), &ids).await? {
        let mut positions = changes.remove(&disc.file_id).ok_or_else(links_changed)?;
        for (index, id) in DiscChoice::mappings(&mut disc.analysis)
            .filter(|id| id.is_string())
            .enumerate()
        {
            if let Some(pair) = positions.remove(&index) {
                if id.as_str() != Some(pair.into.as_str()) {
                    return Err(links_changed());
                }
                *id = Value::String(pair.from.clone());
            }
        }
        if !positions.is_empty() {
            return Err(links_changed());
        }
        let stored = scryer_infrastructure_sql::compressed_blob::compress_text(
            &disc.analysis.to_string(),
            scryer_infrastructure_sql::compressed_blob::MEDIA_ANALYSIS_MAX_BYTES,
        )?;
        rewrites.push(vec![
            SqlArg::Text(disc.file_id),
            SqlArg::OptBytes(Some(stored)),
        ]);
    }
    if !changes.is_empty() {
        return Err(links_changed());
    }
    Ok(rewrites)
}

pub(in crate::media::shows::store) async fn undo(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    target: &EpisodeMergeUndoTarget,
) -> AppResult<usize> {
    lock_lifecycle_candidates_tx(tx).await?;
    lock_title_numbering_tx(tx, title_id).await?;
    if SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT id FROM titles WHERE id = {}",
        &[SqlArg::Text(title_id.to_string())],
    )
    .await?
    .is_none()
    {
        return Err(run_missing());
    }
    let (anchor, mut pairs) = read_undo_pairs(tx, title_id, target).await?;
    let affected_groups = pairs
        .iter()
        .filter(|pair| select_pair(target, pair))
        .map(|pair| pair.into.clone())
        .collect::<HashSet<_>>();
    if affected_groups.is_empty() {
        return Err(AppError::validation_refused(
            refusal::ALREADY_UNDONE,
            "all episode merges in this request were already undone",
        ));
    }
    pairs.retain(|pair| affected_groups.contains(&pair.into));
    let selected = pairs
        .iter()
        .filter(|pair| select_pair(target, pair))
        .collect::<Vec<_>>();
    let file_ids = pairs
        .iter()
        .flat_map(|pair| {
            pair.old_links
                .keys()
                .chain(pair.kept_before.iter().flat_map(|links| links.keys()))
                .chain(pair.kept_after.iter().flat_map(|links| links.keys()))
                .chain(pair.discs.iter().map(|disc| &disc.file_id))
        })
        .cloned()
        .collect::<BTreeSet<_>>();
    lock_files_tx(tx, file_ids).await?;
    let episodes = validate_positions(tx, title_id, &selected).await?;
    let links = plan_links(tx, &pairs, target).await?;
    let coverage = plan_file_coverage(tx, &anchor, &links).await?;
    let disc_rewrites = plan_disc_restore(tx, &selected).await?;
    require_deletion_scope_unchanged(tx, title_id, &links, &episodes).await?;

    restore_episodes(tx, &selected, &episodes).await?;
    copy_lifecycle_exclusions(tx, title_id, &selected).await?;
    write_restored_links(tx, links).await?;
    tx.execute(
        "UPDATE ps_episode_merges SET file_links_after = {} WHERE id = {}",
        &[SqlArg::Text(coverage), SqlArg::Text(anchor.text("id")?)],
    )
    .await?;
    rewrite(
        tx,
        "UPDATE media_file_analyses SET analysis = changed.a
        FROM changed WHERE media_file_analyses.media_file_id = changed.id",
        &["id", "a"],
        disc_rewrites,
    )
    .await?;

    let now = time_arg(matches!(tx, SqlTx::Postgres(_)), Utc::now());
    for chunk in selected.chunks(MERGE_CHUNK) {
        let ids = chunk
            .iter()
            .map(|pair| SqlArg::Text(pair.id.clone()))
            .collect::<Vec<_>>();
        // Undo only the links still pointing to this merge's destination.
        // A subsequent merge may have advanced the same record's revision.
        // Undo leaves that revision advanced.
        tx.execute(
            &format!(
                "UPDATE ps_episode_file_segment_links AS l SET episode_id = m.from_episode_id
                   FROM ps_episode_merges m
                   JOIN ps_episode_file_segment_merge_links j ON j.merge_id = m.id
                   JOIN ps_episode_file_segments s ON s.id = j.segment_id
                  WHERE j.merge_id IN ({}) AND s.reverted_at IS NULL
                    AND s.title_id = m.title_id AND s.file_id = j.file_id
                    AND l.segment_id = j.segment_id AND l.snapshot = j.snapshot
                    AND l.ordinal = j.ordinal AND l.episode_id = m.into_episode_id",
                bind_placeholders(chunk.len())
            ),
            &ids,
        )
        .await?;
        let mut args = vec![now.clone()];
        args.extend(ids);
        let sql = format!(
            "UPDATE ps_episode_merges SET undone_at = {{}} WHERE id IN ({})",
            bind_placeholders(chunk.len())
        );
        tx.execute(&sql, &args).await?;
    }
    mark_kept_apart(tx, title_id, &pairs, target).await?;
    retry_parked_episodes_of_title_tx(tx, title_id).await?;
    Ok(selected.len())
}

pub(in crate::media::shows::store) async fn prune(
    datastore: &StoreDatastore,
    cutoff: DateTime<Utc>,
) -> AppResult<()> {
    let postgres = matches!(datastore, StoreDatastore::Postgres { .. });
    let cutoff = time_arg(postgres, cutoff);
    let lock = if postgres {
        " FOR UPDATE SKIP LOCKED"
    } else {
        ""
    };
    let sql = format!(
        "DELETE FROM ps_episode_merges WHERE id IN (
        SELECT id FROM ps_episode_merges WHERE created_at < {{}}
        ORDER BY created_at, id LIMIT {{}}{lock}
    )"
    );
    while SqlRuntime::fetch_optional(
        datastore.read_exec(),
        "SELECT id FROM ps_episode_merges WHERE created_at < {} LIMIT 1",
        std::slice::from_ref(&cutoff),
    )
    .await?
    .is_some()
    {
        let deleted = SqlRuntime::execute_write(
            datastore,
            "prune_episode_merges",
            &sql,
            vec![cutoff.clone(), SqlArg::I64(MERGE_CHUNK as i64)],
        )
        .await?;
        if deleted < MERGE_CHUNK as u64 {
            break;
        }
    }
    prune_orphaned_kept_apart(datastore).await
}

async fn prune_orphaned_kept_apart(datastore: &StoreDatastore) -> AppResult<()> {
    // Live titles retain the operator's choice regardless of history retention.
    let orphaned = "FROM ps_episode_merge_kept_apart k
                    WHERE NOT EXISTS (SELECT 1 FROM titles t WHERE t.id = k.title_id)";
    let exists = format!("SELECT 1 AS present {orphaned} LIMIT 1");
    let sql = format!(
        "DELETE FROM ps_episode_merge_kept_apart
          WHERE (title_id, first_episode_id, second_episode_id) IN (
              SELECT k.title_id, k.first_episode_id, k.second_episode_id {orphaned}
               LIMIT {{}}
          )"
    );
    while SqlRuntime::fetch_optional(datastore.read_exec(), &exists, &[])
        .await?
        .is_some()
    {
        let deleted = SqlRuntime::execute_write(
            datastore,
            "prune_orphaned_episode_merge_marks",
            &sql,
            vec![SqlArg::I64(MERGE_CHUNK as i64)],
        )
        .await?;
        if deleted < MERGE_CHUNK as u64 {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::SNAPSHOT_COLUMNS;
    use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};

    on_both_engines_with_catalog!(snapshot_covers_every_episode_column);

    async fn snapshot_covers_every_episode_column(harness: &Harness) {
        let sql = if harness.postgres_engine() {
            "SELECT attname::text AS name FROM pg_catalog.pg_attribute
             WHERE attrelid = 'episodes'::regclass AND attnum > 0 AND NOT attisdropped"
        } else {
            "SELECT name FROM pragma_table_xinfo('episodes')"
        };
        let mut actual = harness
            .rows(sql, &[])
            .await
            .iter()
            .map(|row| row.text("name").unwrap())
            .collect::<Vec<_>>();
        actual.sort_unstable();
        let mut snapshot = SNAPSHOT_COLUMNS.split(", ").collect::<Vec<_>>();
        snapshot.sort_unstable();
        assert_eq!(actual, snapshot);
    }
}
