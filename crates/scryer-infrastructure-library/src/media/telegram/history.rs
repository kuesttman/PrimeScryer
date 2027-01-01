use super::{
    comparison::{REPLACEABLE, invalidate},
    store::{OWNER, Store},
    terms,
};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};
use SqlArg::{I64, OptI64, OptText, Text, Timestamp};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::{
    AppResult,
    telegram::{refusal::*, *},
};
use std::collections::{HashMap, HashSet};

const TRACKED: &str = " FROM ps_telegram_channels c
    LEFT JOIN ps_telegram_history h ON h.account_id = c.account_id AND h.channel_id = c.id";
const CURSOR: &str = "h.high_id, h.pending_high, h.new_before, h.old_before, h.document_before, h.videos_done, h.exhausted, h.stop_reason";

fn cursor(row: &SqlRow) -> AppResult<HistoryCursor> {
    let id = |column| {
        i32::try_from(row.opt_i64(column)?.unwrap_or_default()).map_err(|_| refused(STORE))
    };
    Ok(HistoryCursor {
        high: id("high_id")?,
        pending_high: id("pending_high")?,
        new_before: id("new_before")?,
        old_before: id("old_before")?,
        document_before: id("document_before")?,
        videos_done: id("videos_done")? != 0,
        exhausted: id("exhausted")? != 0,
    })
}

// A scalar owner fixes the leading index key before PostgreSQL plans the
// ordered scan, even when the account table has no statistics yet.
pub(super) fn target_query(channel: Option<i64>, after: Option<i64>) -> (String, Vec<SqlArg>) {
    let mut sql = format!(
        "SELECT c.account_id, c.id, c.videos, c.documents, {CURSOR}{TRACKED}
         WHERE c.account_id = (SELECT account_id FROM ps_telegram_account
                               WHERE id = 1 AND state = 'CONNECTED')
         AND c.enabled = 1 AND c.present = 1"
    );
    let mut args = vec![];
    if let Some(channel) = channel {
        sql.push_str(" AND c.id = {}");
        args.push(I64(channel));
    } else {
        sql.push_str(" AND (h.stop_reason IS NULL OR h.stop_reason NOT IN ({}, {}))");
        args.extend([
            Text(CHANNEL_INACCESSIBLE.into()),
            Text(CHANNEL_ABSENT.into()),
        ]);
        if let Some(after) = after {
            sql.push_str(" AND c.id > {}");
            args.push(I64(after));
        }
    }
    sql.push_str(" ORDER BY c.id LIMIT 100");
    (sql, args)
}

#[async_trait]
impl HistoryRepository for Store {
    async fn history_targets(
        &self,
        channel: Option<i64>,
        after: Option<i64>,
    ) -> AppResult<Vec<HistoryTarget>> {
        let (sql, args) = target_query(channel, after);
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                Ok(HistoryTarget {
                    owner: row.i64("account_id")?,
                    channel: row.i64("id")?,
                    cursor: cursor(row)?,
                    stop_reason: row.opt_text("stop_reason")?,
                    counted: row.opt_i64("videos")?.unwrap_or_default()
                        + row.opt_i64("documents")?.unwrap_or_default(),
                })
            })
            .collect()
    }

    async fn history_progress(&self, channel: i64) -> AppResult<HistoryProgress> {
        let sql = format!(
            "SELECT c.enabled, c.present, h.files_read, h.last_read_at, {CURSOR}{TRACKED} WHERE c.{OWNER} AND c.id = {{}}"
        );
        let row = SqlRuntime::fetch_optional(self.0.read_exec(), &sql, &[I64(channel)])
            .await?
            .ok_or_else(|| refused(INVALID_REQUEST))?;
        progress(&row)
    }

    async fn channel_stats(
        &self,
        ids: &[i64],
        history: bool,
        missing: bool,
    ) -> AppResult<HashMap<i64, ChannelStats>> {
        let mut stats = HashMap::<i64, ChannelStats>::new();
        if ids.is_empty() {
            return Ok(stats);
        }
        let args: Vec<_> = ids.iter().copied().map(I64).collect();
        let list = slots(ids.len());
        if history {
            let sql = format!(
                "SELECT c.id, c.enabled, c.present, h.files_read, h.last_read_at, {CURSOR}{TRACKED}
                WHERE c.{OWNER} AND c.id IN ({list})"
            );
            for row in SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args).await? {
                stats.entry(row.i64("id")?).or_default().progress = progress(&row)?;
            }
        }
        if missing {
            let sql = format!("SELECT channel_id, COUNT(*) AS n FROM ps_telegram_files
                WHERE {OWNER} AND channel_id IN ({list}) AND status <> 'PART' AND situation = 'MISSING' GROUP BY channel_id");
            for row in SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args).await? {
                stats.entry(row.i64("channel_id")?).or_default().missing = row.i64("n")?;
            }
        }
        Ok(stats)
    }

    async fn compare_page(
        &self,
        cursor: &mut ComparisonCursor,
        disabled: &[scryer_domain::MediaFacet],
    ) -> AppResult<bool> {
        super::comparison::compare_page(&self.0, cursor, disabled).await
    }

    async fn files(&self, channel: Option<i64>, filter: FileFilter) -> AppResult<Vec<FileItem>> {
        let (sql, args) = files_query(channel, &filter);
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                let media: MessageFile =
                    serde_json::from_str(&row.text("media")?).map_err(|_| refused(STORE))?;
                let parts = row.i64("parts")?;
                let status = row.text("status")?;
                let mut parsed = if filter.include_parsed {
                    release(row, &status, parts)?
                } else {
                    None
                };
                let reason = row.text("match_reason")?;
                if let Some(parsed) = &mut parsed
                    && !parsed.title_candidates.is_empty()
                {
                    parsed.apply_heading_match(&reason, row.opt_text("selected_form")?.as_deref());
                }
                Ok(FileItem {
                    total_size: row.opt_i64("total_size")?.unwrap_or(media.size),
                    media,
                    parts,
                    status,
                    parsed,
                    channel_id: row.i64("channel_id")?,
                    channel_name: if filter.include_channel_name {
                        row.text("channel_name")?
                    } else {
                        String::new()
                    },
                    kind: row.text("file_kind")?,
                    situation: row.text("situation")?,
                    reason,
                    matched_title_id: row.opt_text("matched_title_id")?,
                    matched_title: if filter.include_matched_title {
                        row.opt_text("matched_title")?
                    } else {
                        None
                    },
                    episode_ids: if filter.include_episodes
                        && let Some(ids) = row.opt_text("episode_ids")?
                    {
                        serde_json::from_str(&ids).map_err(|_| refused(STORE))?
                    } else {
                        Vec::new()
                    },
                })
            })
            .collect()
    }

    async fn file_counts(&self, channel: Option<i64>, filter: FileFilter) -> AppResult<FileCounts> {
        let (sql, args) = counts_query(channel, &filter);
        let mut counts = FileCounts::default();
        for row in SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args).await? {
            let n = row.i64("n")?;
            match row.text("situation")?.as_str() {
                "MISSING" => counts.missing = n,
                "BETTER" => counts.better = n,
                "OWNED" => counts.owned = n,
                "UNKNOWN" => counts.unknown = n,
                "AMBIGUOUS" => counts.ambiguous = n,
                INCOMPLETE => counts.incomplete = n,
                DELETED => counts.deleted = n,
                _ => return Err(refused(STORE)),
            }
        }
        counts.complete =
            counts.missing + counts.better + counts.owned + counts.unknown + counts.ambiguous;
        Ok(counts)
    }

    async fn known_messages(&self, target: &HistoryTarget, ids: &[i32]) -> AppResult<HashSet<i32>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        if ids.len() > 100 {
            return Err(refused(INVALID_REQUEST));
        }
        let sql = format!(
            "SELECT message_id FROM ps_telegram_files
            WHERE account_id = {{}} AND channel_id = {{}} AND message_id IN ({})",
            slots(ids.len())
        );
        let mut args = vec![I64(target.owner), I64(target.channel)];
        args.extend(ids.iter().map(|&id| I64(id.into())));
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| Ok(row.i64("message_id")? as i32))
            .collect()
    }

    async fn revisit_files(
        &self,
        target: &HistoryTarget,
        before: Option<i32>,
    ) -> AppResult<Vec<MessageFile>> {
        let cursor = &target.cursor;
        let (oldest, newest) = if cursor.high == 0 {
            (0, cursor.old_before.max(cursor.document_before))
        } else {
            (cursor.old_before.min(cursor.document_before), cursor.high)
        };
        SqlRuntime::fetch_all(
            self.0.read_exec(),
            "SELECT media FROM ps_telegram_files WHERE account_id = {} AND channel_id = {}
             AND message_id >= {} AND message_id < {} AND status <> 'DELETED' ORDER BY message_id DESC LIMIT 100",
            &[
                I64(target.owner),
                I64(target.channel),
                I64(oldest.into()),
                I64(before.map_or(i64::MAX, i64::from).min(i64::from(newest) + 1)),
            ],
        )
        .await?
        .iter()
        .map(|row| serde_json::from_str(&row.text("media")?).map_err(|_| refused(STORE)))
        .collect()
    }

    async fn stop_history(
        &self,
        revision: i64,
        targets: &[HistoryTarget],
        reason: &'static str,
    ) -> AppResult<()> {
        let Some(first) = targets.first() else {
            return Ok(());
        };
        if targets.len() > 100 || targets.iter().any(|t| t.owner != first.owner) {
            return Err(refused(INVALID_REQUEST));
        }
        let changed: Vec<_> = targets
            .iter()
            .filter(|t| t.stop_reason.as_deref() != Some(reason))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let sql = format!("INSERT INTO ps_telegram_history (account_id, channel_id, stop_reason)
             SELECT c.account_id, c.id, {{}} FROM ps_telegram_channels c JOIN ps_telegram_account a ON a.account_id = c.account_id
             WHERE a.id = 1 AND a.state = 'CONNECTED' AND a.revision = {{}} AND c.account_id = {{}} AND c.id IN ({})
             AND c.enabled = 1 AND c.present = 1
             ON CONFLICT(account_id, channel_id) DO UPDATE SET stop_reason = excluded.stop_reason", slots(changed.len()));
        let mut args = vec![Text(reason.into()), I64(revision), I64(first.owner)];
        args.extend(changed.into_iter().map(|t| I64(t.channel)));
        SqlRuntime::execute_write(&self.0, "telegram_history_stop", &sql, args).await?;
        Ok(())
    }

    async fn save_history(
        &self,
        revision: i64,
        target: HistoryTarget,
        files: Vec<HistoryFile>,
        deleted: Vec<i32>,
        at: DateTime<Utc>,
    ) -> AppResult<()> {
        if files.len() + deleted.len() > 100 {
            return Err(refused(INVALID_RESPONSE));
        }
        let owner = target.owner;
        let channel = target.channel;
        let mut rows = Vec::with_capacity(files.len());
        let mut ids = Vec::new();
        let mut term_ids = Vec::new();
        let mut keys = HashSet::new();
        let mut albums = HashSet::new();
        let mut new_keys = HashMap::new();
        for file in files {
            albums.extend(file.media.grouped_id);
            let part = file.part;
            let key = part.as_ref().map(|p| p.key.clone());
            keys.extend(key.iter().cloned());
            ids.push(I64(file.media.id.into()));
            let item_id = terms::item_id(owner, channel, &file.media);
            new_keys.insert(file.media.id, item_id.clone());
            term_ids.push(Text(item_id.clone()));
            rows.push(vec![
                I64(owner),
                I64(channel),
                I64(file.media.id.into()),
                Text(item_id),
                Text(serde_json::to_string(&file.media).map_err(|_| refused(STORE))?),
                Text(serde_json::to_string(&file.parsed).map_err(|_| refused(STORE))?),
                OptText(key),
                OptI64(part.as_ref().map(|p| p.number)),
                OptI64(part.as_ref().and_then(|p| p.total)),
                I64(1),
                Text(if part.is_some() { "PART" } else { COMPLETE }.into()),
            ]);
        }
        ids.extend(deleted.iter().map(|&id| I64(id.into())));
        SqlRuntime::run_in_transaction(&self.0, "telegram_history", move |tx| {
            let (rows, mut keys, ids, deleted) = (rows.clone(), keys.clone(), ids.clone(), deleted.clone());
            let mut term_ids = term_ids.clone();
            let (mut albums, new_keys) = (albums.clone(), new_keys.clone());
            let cursor = target.cursor.clone();
            Box::pin(async move {
                let lock = if matches!(tx, SqlTx::Postgres(_)) { " FOR UPDATE" } else { "" };
                let sql = format!("SELECT c.id FROM ps_telegram_channels c JOIN ps_telegram_account a ON a.account_id = c.account_id
                    WHERE a.id = 1 AND a.revision = {{}} AND a.state = 'CONNECTED' AND c.account_id = {{}} AND c.id = {{}}
                    AND c.enabled = 1 AND c.present = 1{lock}");
                if SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &[I64(revision), I64(owner), I64(channel)]).await?.is_none() {
                    return Err(refused(CHANNEL_DISABLED));
                }
                let mut added = rows.len() as i64;
                if !ids.is_empty() {
                    let sql = format!("SELECT message_id, part_key, item_id FROM ps_telegram_files WHERE account_id = {{}} AND channel_id = {{}} AND message_id IN ({})", slots(ids.len()));
                    let mut args = vec![I64(owner), I64(channel)];
                    args.extend(ids);
                    let mut retired = Vec::new();
                    for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await? {
                        keys.extend(row.opt_text("part_key")?);
                        let id = row.i64("message_id")? as i32;
                        let next = new_keys.get(&id);
                        if next.is_some() { added -= 1; }
                        if let Some(key) = row.opt_text("item_id")? {
                            if key.starts_with("v2:") {
                                albums.extend(key.split(':').nth(3).and_then(|g| g.parse::<i64>().ok()));
                            }
                            if next.is_none() { term_ids.push(Text(key)); }
                            else if next != Some(&key) { retired.push(Text(key)); }
                        }
                    }
                    terms::remove_terms(tx, &retired).await?;
                }
                let reset = invalidate("TRUE", "'UNKNOWN'", "'TELEGRAM_PENDING'");
                SqlRuntime::execute_batch_insert(tx, "INSERT INTO ps_telegram_files AS f
                    (account_id, channel_id, message_id, item_id, media, parsed, part_key, part_number, part_total, parts, status)",
                    11, rows, &format!("ON CONFLICT(account_id, channel_id, message_id) DO UPDATE SET
                    media = excluded.media, parsed = excluded.parsed, part_key = excluded.part_key,
                    part_number = excluded.part_number, part_total = excluded.part_total,
                    parts = excluded.parts, status = excluded.status, item_id = excluded.item_id,
                    total_size = NULL, {reset}")).await?;
                if !deleted.is_empty() {
                    let sql = format!("UPDATE ps_telegram_files SET status = 'DELETED', parts = 1,
                        situation = 'DELETED', match_reason = 'TELEGRAM_DELETED', matched_title_id = NULL, episode_ids = NULL,
                        total_size = NULL, revision = revision + 1, checked_sequence = NULL
                        WHERE account_id = {{}} AND channel_id = {{}} AND message_id IN ({})", slots(deleted.len()));
                    let mut args = vec![I64(owner), I64(channel)];
                    args.extend(deleted.into_iter().map(|id| I64(id.into())));
                    tx.execute(&sql, &args).await?;
                }
                refresh_albums(tx, owner, channel, albums, &mut term_ids).await?;
                regroup(tx, owner, channel, keys, term_ids).await?;
                tx.execute("INSERT INTO ps_telegram_history
                    (account_id, channel_id, high_id, pending_high, new_before, old_before, document_before, videos_done, exhausted, files_read, last_read_at)
                    VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})
                    ON CONFLICT(account_id, channel_id) DO UPDATE SET high_id = excluded.high_id,
                    pending_high = excluded.pending_high, new_before = excluded.new_before, old_before = excluded.old_before,
                    document_before = excluded.document_before, videos_done = excluded.videos_done,
                    exhausted = excluded.exhausted, files_read = ps_telegram_history.files_read + excluded.files_read,
                    last_read_at = excluded.last_read_at, stop_reason = NULL",
                    &[I64(owner), I64(channel), I64(cursor.high.into()), I64(cursor.pending_high.into()),
                    I64(cursor.new_before.into()), I64(cursor.old_before.into()), I64(cursor.document_before.into()),
                    I64(cursor.videos_done.into()), I64(cursor.exhausted.into()),
                    I64(added), Timestamp(at)]).await?;
                Ok(())
            })
        }).await
    }
}

fn slots(n: usize) -> String {
    vec!["{}"; n].join(", ")
}

// One result per affected key (including the old key of an edited message).
// Never load all the messages of a channel to rebuild a group.
pub(super) async fn regroup(
    tx: &mut SqlTx<'_>,
    owner: i64,
    channel: i64,
    keys: HashSet<String>,
    mut term_ids: Vec<SqlArg>,
) -> AppResult<()> {
    if keys.is_empty() {
        return terms::refresh(tx, &term_ids).await;
    }
    let scope = format!(
        "account_id = {{}} AND channel_id = {{}} AND part_key IN ({})",
        slots(keys.len())
    );
    let mut args = vec![I64(owner), I64(channel)];
    args.extend(keys.into_iter().map(Text));
    // Previously visible parts can lose their title even outside this
    // page. Each batch leaves the indexed set before the next lookup.
    let invalidate = invalidate("TRUE", "'UNKNOWN'", "'TELEGRAM_PENDING'");
    let reset = format!(
        "UPDATE ps_telegram_files AS f SET status = 'PART',
         total_size = NULL, parts = 1, {invalidate}
         WHERE (account_id, channel_id, message_id) IN (
             SELECT account_id, channel_id, message_id FROM ps_telegram_files
             WHERE {scope} AND status IN ('COMPLETE', 'INCOMPLETE') LIMIT 100
         ) RETURNING item_id"
    );
    loop {
        let batch = SqlRuntime::fetch_all(SqlExec::Tx(tx), &reset, &args).await?;
        for row in &batch {
            if let Some(id) = row.opt_text("item_id")? {
                term_ids.push(Text(id));
            }
        }
        terms::refresh(tx, &term_ids).await?;
        if batch.len() < 100 {
            break;
        }
        term_ids.clear();
    }
    let (size, duration) = if matches!(tx, SqlTx::Postgres(_)) {
        (
            "CAST(media::json->>'size' AS BIGINT)",
            "CAST(media::json->>'duration' AS DOUBLE PRECISION)",
        )
    } else {
        (
            "json_extract(media, '$.size')",
            "json_extract(media, '$.duration')",
        )
    };
    // A reposted part contributes its newest size only. All members must
    // supply a duration before treating numbered videos as episodes.
    let sql = format!(
        "SELECT part_key, MAX(message_id) AS representative, COUNT(DISTINCT part_number) AS n,
        MAX(part_number) AS highest, MIN(part_total) AS smallest, MAX(part_total) AS largest,
        COUNT(*) AS members, COUNT(duration) AS known, MIN(duration) AS shortest,
        SUM(CASE WHEN rn = 1 THEN duration END) AS seconds,
        CAST(SUM(CASE WHEN rn = 1 THEN bytes END) AS BIGINT) AS total_size
        FROM (SELECT part_key, part_number, part_total, message_id, {size} AS bytes, {duration} AS duration,
              ROW_NUMBER() OVER (PARTITION BY part_key, part_number ORDER BY message_id DESC) AS rn
              FROM ps_telegram_files WHERE {scope} AND status = 'PART') AS members_by_key GROUP BY part_key"
    );
    let groups = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
    let mut episodes = Vec::new();
    let mut args = Vec::new();
    for row in &groups {
        let count = row.i64("n")?;
        let status = part_status(
            count,
            row.i64("highest")?,
            row.opt_i64("smallest")?,
            row.opt_i64("largest")?,
        );
        let key = row.text("part_key")?;
        if status == COMPLETE
            && episode_group(
                &key,
                row.i64("members")?,
                row.i64("known")?,
                row.opt_f64("shortest")?.unwrap_or_default(),
                row.opt_f64("seconds")?.unwrap_or_default(),
            )
        {
            episodes.push(Text(key));
            continue;
        }
        args.extend([
            I64(row.i64("representative")?),
            I64(count),
            Text(status.into()),
            I64(row.i64("total_size")?),
        ]);
    }
    if !episodes.is_empty() {
        let sql = format!(
            "UPDATE ps_telegram_files SET status = 'COMPLETE' WHERE account_id = {{}}
            AND channel_id = {{}} AND status = 'PART' AND part_key IN ({})",
            slots(episodes.len())
        );
        let mut params = vec![I64(owner), I64(channel)];
        params.extend(episodes);
        tx.execute(&sql, &params).await?;
    }
    if !args.is_empty() {
        let values = vec![
            "SELECT CAST({} AS BIGINT) AS mid, CAST({} AS BIGINT) AS n, CAST({} AS TEXT) AS state, CAST({} AS BIGINT) AS bytes";
            args.len()/4
        ].join(" UNION ALL ");
        args.extend([I64(owner), I64(channel)]);
        tx.execute(&format!("UPDATE ps_telegram_files AS f SET status = groupset.state, parts = groupset.n,
            total_size = groupset.bytes,
            situation = CASE WHEN NOT {REPLACEABLE} THEN f.situation
                WHEN groupset.state = 'INCOMPLETE' THEN 'INCOMPLETE' ELSE 'UNKNOWN' END,
            match_reason = CASE WHEN NOT {REPLACEABLE} THEN f.match_reason
                WHEN groupset.state = 'INCOMPLETE' THEN 'TELEGRAM_INCOMPLETE' ELSE 'TELEGRAM_PENDING' END
            FROM ({values}) AS groupset WHERE account_id = {{}} AND channel_id = {{}} AND message_id = groupset.mid"), &args).await?;
    }
    Ok(())
}

fn progress(row: &SqlRow) -> AppResult<HistoryProgress> {
    let stop_reason = if row.i64("present")? == 0 {
        Some(CHANNEL_ABSENT.into())
    } else if row.i64("enabled")? == 0 {
        Some(CHANNEL_DISABLED.into())
    } else {
        row.opt_text("stop_reason")?
    };
    Ok(HistoryProgress {
        reading: false,
        cursor: cursor(row)?,
        files_read: row.opt_i64("files_read")?.unwrap_or_default(),
        last_read_at: row.opt_timestamp("last_read_at")?,
        stop_reason,
    })
}

pub(super) fn counts_query(channel: Option<i64>, filter: &FileFilter) -> (String, Vec<SqlArg>) {
    let mut sql = String::from("SELECT f.situation, COUNT(*) AS n");
    let args = file_scope(&mut sql, channel, filter);
    sql.push_str(" GROUP BY f.situation");
    (sql, args)
}

pub(super) fn files_query(channel: Option<i64>, filter: &FileFilter) -> (String, Vec<SqlArg>) {
    let mut sql = String::from(
        "SELECT f.media, f.parts, f.status, f.channel_id, f.situation, f.file_kind,
        f.total_size, f.match_reason, f.matched_title_id",
    );
    if filter.include_parsed {
        sql.push_str(
            ", f.parsed, f.part_number, f.part_total,
            CASE WHEN f.checked_sequence IS NOT NULL THEN f.lookup_form END AS selected_form",
        );
    }
    if filter.include_channel_name {
        sql.push_str(", c.name AS channel_name");
    }
    if filter.include_matched_title {
        sql.push_str(", t.name AS matched_title");
    }
    if filter.include_episodes {
        sql.push_str(", f.episode_ids");
    }
    let mut args = file_scope(&mut sql, channel, filter);
    sql.push_str(" ORDER BY f.message_id DESC, f.channel_id LIMIT {} OFFSET {}");
    args.extend([
        I64(filter.limit.unwrap_or(50).clamp(1, 200).into()),
        I64(filter.offset.unwrap_or_default().into()),
    ]);
    (sql, args)
}

fn file_scope(sql: &mut String, channel: Option<i64>, filter: &FileFilter) -> Vec<SqlArg> {
    let mut args = terms::source(sql, filter.search.as_deref());
    if filter.include_channel_name {
        sql.push_str(
            " JOIN ps_telegram_channels c ON c.account_id = f.account_id AND c.id = f.channel_id",
        );
    }
    if filter.include_matched_title {
        sql.push_str(" LEFT JOIN titles t ON t.id = f.matched_title_id");
    }
    sql.push_str(&format!(" WHERE f.{OWNER} AND f.status <> 'PART'"));
    if let Some(id) = channel {
        sql.push_str(" AND f.channel_id = {}");
        args.push(I64(id));
    }
    for (column, value) in [
        ("status", &filter.status),
        ("file_kind", &filter.kind),
        ("situation", &filter.situation),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND f.{column} = {{}}"));
            args.push(Text(value.clone()));
        }
    }
    args
}

pub(super) fn release(row: &SqlRow, status: &str, parts: i64) -> AppResult<Option<FileRelease>> {
    let Ok(mut parsed) = serde_json::from_str::<FileRelease>(&row.text("parsed")?) else {
        return Ok(None);
    };
    if status == COMPLETE && parts == 1 && row.opt_i64("part_total")?.is_some_and(|n| n > 1) {
        parsed.season.get_or_insert(1);
        parsed.episode = row
            .opt_i64("part_number")?
            .and_then(|n| u32::try_from(n).ok());
        parsed.episodes = parsed.episode.into_iter().collect();
        parsed.episodic = true;
    }
    Ok(Some(parsed))
}

// A history page, revisit or local upgrade can split an album. Seek each
// affected prefix in one statement, including the old album of an edit.
// The channel lock covers both the snapshot and the projection update.
pub(super) async fn refresh_albums(
    tx: &mut SqlTx<'_>,
    owner: i64,
    channel: i64,
    albums: HashSet<i64>,
    term_ids: &mut Vec<SqlArg>,
) -> AppResult<()> {
    if albums.is_empty() {
        return Ok(());
    }
    let mut args = Vec::new();
    let mut seeks = Vec::new();
    for group in albums {
        let prefix = format!("v2:{owner}:{channel}:{group}");
        args.extend([Text(format!("{prefix}:")), Text(format!("{prefix};"))]);
        seeks.push(
            "SELECT * FROM (SELECT item_id, media, parsed FROM ps_telegram_files
            WHERE item_id >= {} AND item_id < {} AND status <> 'DELETED'
            ORDER BY item_id LIMIT 10) AS members",
        );
    }
    let rows = SqlRuntime::fetch_all(SqlExec::Tx(tx), &seeks.join(" UNION ALL "), &args).await?;
    let current: HashSet<_> = term_ids
        .iter()
        .filter_map(|id| {
            if let Text(s) = id {
                Some(s.as_str())
            } else {
                None
            }
        })
        .collect();
    let mut saved = Vec::new();
    let mut split = false;
    for row in rows {
        let key = row.text("item_id")?;
        split |= !current.contains(key.as_str());
        saved.push((key, row.text("media")?, row.text("parsed")?));
    }
    if !split {
        return Ok(());
    }
    let changes = tokio::task::spawn_blocking(move || {
        let files = saved
            .iter()
            .map(|(_, raw, _)| serde_json::from_str(raw).map_err(|_| refused(STORE)))
            .collect::<AppResult<Vec<_>>>()?;
        let mut changes = Vec::new();
        for (file, (key, _, previous)) in analyze_files(files).into_iter().zip(saved) {
            let parsed = serde_json::to_string(&file.parsed).map_err(|_| refused(STORE))?;
            if parsed != previous {
                changes.push((key, parsed));
            }
        }
        Ok::<_, scryer_application::AppError>(changes)
    })
    .await
    .map_err(|_| refused(STORE))??;
    if changes.is_empty() {
        return Ok(());
    }
    let values = vec!["(CAST({} AS TEXT), CAST({} AS TEXT))"; changes.len()].join(",");
    args.clear();
    for (key, parsed) in changes {
        term_ids.push(Text(key.clone()));
        args.extend([Text(key), Text(parsed)]);
    }
    let reset = invalidate(
        "TRUE",
        "CASE WHEN f.status = 'INCOMPLETE' THEN f.status ELSE 'UNKNOWN' END",
        "CASE WHEN f.status = 'INCOMPLETE' THEN 'TELEGRAM_INCOMPLETE' ELSE 'TELEGRAM_PENDING' END",
    );
    tx.execute(
        &format!(
            "WITH batch(k, data) AS (VALUES {values})
        UPDATE ps_telegram_files AS f SET parsed = batch.data, {reset}
        FROM batch WHERE item_id = batch.k"
        ),
        &args,
    )
    .await?;
    Ok(())
}
