use super::store::{OWNER, Store};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};
use SqlArg::{I64, OptI64, OptText, Text, Timestamp};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::{
    AppResult,
    telegram::{refusal::*, *},
};
use std::collections::HashSet;

const TRACKED: &str = " FROM ps_telegram_channels c
    LEFT JOIN ps_telegram_history h ON h.account_id = c.account_id AND h.channel_id = c.id";
const CURSOR: &str =
    "h.high_id, h.pending_high, h.new_before, h.old_before, h.exhausted, h.stop_reason";

fn cursor(row: &SqlRow) -> AppResult<HistoryCursor> {
    let id = |column| {
        i32::try_from(row.opt_i64(column)?.unwrap_or_default()).map_err(|_| refused(STORE))
    };
    Ok(HistoryCursor {
        high: id("high_id")?,
        pending_high: id("pending_high")?,
        new_before: id("new_before")?,
        old_before: id("old_before")?,
        exhausted: id("exhausted")? != 0,
    })
}

// A scalar owner fixes the leading index key before PostgreSQL plans the
// ordered scan, even when the account table has no statistics yet.
pub(super) fn target_query(channel: Option<i64>, after: Option<i64>) -> (String, Vec<SqlArg>) {
    let mut sql = format!(
        "SELECT c.account_id, c.id, {CURSOR}{TRACKED}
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
        let stop_reason = if row.i64("present")? == 0 {
            Some(CHANNEL_ABSENT.into())
        } else if row.i64("enabled")? == 0 {
            Some(CHANNEL_DISABLED.into())
        } else {
            row.opt_text("stop_reason")?
        };
        Ok(HistoryProgress {
            cursor: cursor(&row)?,
            files_read: row.opt_i64("files_read")?.unwrap_or_default(),
            last_read_at: row.opt_timestamp("last_read_at")?,
            stop_reason,
        })
    }

    async fn files(&self, channel: i64, filter: FileFilter) -> AppResult<Vec<FileItem>> {
        let parsed = if filter.include_parsed {
            ", parsed"
        } else {
            ""
        };
        let mut sql = format!(
            "SELECT media, parts, status{parsed} FROM ps_telegram_files
            WHERE {OWNER} AND channel_id = {{}} AND status <> 'PART'"
        );
        let mut args = vec![I64(channel)];
        if let Some(status) = filter.status {
            sql.push_str(" AND status = {}");
            args.push(Text(status));
        }
        sql.push_str(" ORDER BY message_id DESC LIMIT {} OFFSET {}");
        args.extend([
            I64(filter.limit.unwrap_or(50).clamp(1, 200).into()),
            I64(filter.offset.unwrap_or_default().into()),
        ]);
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                Ok(FileItem {
                    media: serde_json::from_str(&row.text("media")?).map_err(|_| refused(STORE))?,
                    parsed: if filter.include_parsed {
                        Some(
                            serde_json::from_str(&row.text("parsed")?)
                                .map_err(|_| refused(STORE))?,
                        )
                    } else {
                        None
                    },
                    parts: row.i64("parts")?,
                    status: row.text("status")?,
                })
            })
            .collect()
    }

    async fn file_counts(&self, channel: i64) -> AppResult<FileCounts> {
        let sql = format!(
            "SELECT status, COUNT(*) AS n FROM ps_telegram_files
            WHERE {OWNER} AND channel_id = {{}} AND status <> 'PART' GROUP BY status"
        );
        let mut counts = FileCounts::default();
        for row in SqlRuntime::fetch_all(self.0.read_exec(), &sql, &[I64(channel)]).await? {
            let n = row.i64("n")?;
            match row.text("status")?.as_str() {
                COMPLETE => counts.complete = n,
                INCOMPLETE => counts.incomplete = n,
                DELETED => counts.deleted = n,
                _ => return Err(refused(STORE)),
            }
        }
        Ok(counts)
    }

    async fn revisit_files(
        &self,
        target: &HistoryTarget,
        before: Option<i32>,
    ) -> AppResult<Vec<MessageFile>> {
        SqlRuntime::fetch_all(
            self.0.read_exec(),
            "SELECT media FROM ps_telegram_files WHERE account_id = {} AND channel_id = {}
             AND message_id >= {} AND message_id < {} AND status <> 'DELETED' ORDER BY message_id DESC LIMIT 100",
            &[
                I64(target.owner),
                I64(target.channel),
                I64(target.cursor.old_before.into()),
                I64(before.map_or(i64::MAX, i64::from).min(i64::from(target.cursor.high) + 1)),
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
        let mut keys = HashSet::new();
        for file in files {
            let part = file.part;
            let key = part.as_ref().map(|p| p.key.clone());
            keys.extend(key.iter().cloned());
            ids.push(I64(file.media.id.into()));
            rows.push(vec![
                I64(owner),
                I64(channel),
                I64(file.media.id.into()),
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
                    let sql = format!("SELECT message_id, part_key FROM ps_telegram_files WHERE account_id = {{}} AND channel_id = {{}} AND message_id IN ({})", slots(ids.len()));
                    let mut args = vec![I64(owner), I64(channel)];
                    args.extend(ids);
                    let removed: HashSet<_> = deleted.iter().copied().collect();
                    for row in SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await? {
                        keys.extend(row.opt_text("part_key")?);
                        if !removed.contains(&(row.i64("message_id")? as i32)) { added -= 1; }
                    }
                }
                SqlRuntime::execute_batch_insert(tx, "INSERT INTO ps_telegram_files
                    (account_id, channel_id, message_id, media, parsed, part_key, part_number, part_total, parts, status)",
                    10, rows, "ON CONFLICT(account_id, channel_id, message_id) DO UPDATE SET
                    media = excluded.media, parsed = excluded.parsed, part_key = excluded.part_key,
                    part_number = excluded.part_number, part_total = excluded.part_total,
                    parts = excluded.parts, status = excluded.status").await?;
                if !deleted.is_empty() {
                    let sql = format!("UPDATE ps_telegram_files SET status = 'DELETED', parts = 1
                        WHERE account_id = {{}} AND channel_id = {{}} AND message_id IN ({})", slots(deleted.len()));
                    let mut args = vec![I64(owner), I64(channel)];
                    args.extend(deleted.into_iter().map(|id| I64(id.into())));
                    tx.execute(&sql, &args).await?;
                }
                regroup(tx, owner, channel, keys).await?;
                tx.execute("INSERT INTO ps_telegram_history
                    (account_id, channel_id, high_id, pending_high, new_before, old_before, exhausted, files_read, last_read_at)
                    VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {})
                    ON CONFLICT(account_id, channel_id) DO UPDATE SET high_id = excluded.high_id,
                    pending_high = excluded.pending_high, new_before = excluded.new_before, old_before = excluded.old_before,
                    exhausted = excluded.exhausted, files_read = ps_telegram_history.files_read + excluded.files_read,
                    last_read_at = excluded.last_read_at, stop_reason = NULL",
                    &[I64(owner), I64(channel), I64(cursor.high.into()), I64(cursor.pending_high.into()),
                    I64(cursor.new_before.into()), I64(cursor.old_before.into()), I64(cursor.exhausted.into()),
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
async fn regroup(
    tx: &mut SqlTx<'_>,
    owner: i64,
    channel: i64,
    keys: HashSet<String>,
) -> AppResult<()> {
    if keys.is_empty() {
        return Ok(());
    }
    let scope = format!(
        "account_id = {{}} AND channel_id = {{}} AND part_key IN ({})",
        slots(keys.len())
    );
    let mut args = vec![I64(owner), I64(channel)];
    args.extend(keys.into_iter().map(Text));
    tx.execute(&format!("UPDATE ps_telegram_files SET status = 'PART' WHERE {scope} AND status IN ('COMPLETE', 'INCOMPLETE')"), &args).await?;
    let sql = format!(
        "SELECT MAX(message_id) AS representative, COUNT(DISTINCT part_number) AS n,
        MAX(part_number) AS highest, MIN(part_total) AS smallest, MAX(part_total) AS largest
        FROM ps_telegram_files WHERE {scope} AND status = 'PART' GROUP BY part_key"
    );
    let groups = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
    if groups.is_empty() {
        return Ok(());
    }
    let mut args = Vec::new();
    for row in &groups {
        let count = row.i64("n")?;
        let status = part_status(
            count,
            row.i64("highest")?,
            row.opt_i64("smallest")?,
            row.opt_i64("largest")?,
        );
        args.extend([
            I64(row.i64("representative")?),
            I64(count),
            Text(status.into()),
        ]);
    }
    let values = vec![
        "SELECT CAST({} AS BIGINT) AS mid, CAST({} AS BIGINT) AS n, CAST({} AS TEXT) AS state";
        groups.len()
    ]
    .join(" UNION ALL ");
    args.extend([I64(owner), I64(channel)]);
    tx.execute(&format!("UPDATE ps_telegram_files SET status = groupset.state, parts = groupset.n
        FROM ({values}) AS groupset WHERE account_id = {{}} AND channel_id = {{}} AND message_id = groupset.mid"), &args).await?;
    Ok(())
}
