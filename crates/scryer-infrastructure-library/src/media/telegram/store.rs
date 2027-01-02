//! Both dialects share the same bounded inventory and page transaction.
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};
use crate::workflow::stores::append_domain_event_tx;
use SqlArg::{I64, OptI64, OptText, OptTimestamp, Text, Timestamp};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::AppResult;
use scryer_application::drive_connections::SealedSecret;
use scryer_application::telegram::{refusal::*, *};
use scryer_domain::NewDomainEvent;
use std::collections::HashMap;

pub(super) struct Store(pub(super) StoreDatastore);

impl Store {
    pub(super) fn new(db: StoreDatastore) -> Self {
        Self(db)
    }

    async fn one(&self, sql: &str, args: Vec<SqlArg>) -> AppResult<()> {
        match SqlRuntime::execute_write(&self.0, "telegram_update", sql, args).await? {
            1 => Ok(()),
            _ => Err(refused(INVALID_STATE)),
        }
    }
}

const INSERT: &str = "INSERT INTO ps_telegram_channels
    (id, kind, name, sort_name, username, restricted, archived, videos, documents, inexact,
     level, content, score, reasons, generation, last_message_at, seen_at, account_id)";

// Discovery owns neither enabled nor library_id. A failed count or sample
// supplies NULL counts. Refresh presence but keep the entire last assessment.
const UPSERT: &str = "ON CONFLICT(account_id, id) DO UPDATE SET
    kind = excluded.kind, name = excluded.name, sort_name = excluded.sort_name,
    username = excluded.username, restricted = excluded.restricted,
    archived = excluded.archived,
    videos = COALESCE(excluded.videos, ps_telegram_channels.videos),
    documents = COALESCE(excluded.documents, ps_telegram_channels.documents),
    inexact = CASE WHEN excluded.videos IS NULL THEN ps_telegram_channels.inexact
                   ELSE excluded.inexact END,
    level = CASE WHEN excluded.videos IS NULL THEN ps_telegram_channels.level
                 ELSE excluded.level END,
    content = CASE WHEN excluded.videos IS NULL THEN ps_telegram_channels.content
                   ELSE excluded.content END,
    score = CASE WHEN excluded.videos IS NULL THEN ps_telegram_channels.score
                 ELSE excluded.score END,
    reasons = CASE WHEN excluded.videos IS NULL THEN ps_telegram_channels.reasons
                   ELSE excluded.reasons END,
    generation = excluded.generation, last_message_at = excluded.last_message_at,
    seen_at = excluded.seen_at, present = 1,
    enabled = CASE WHEN ps_telegram_channels.resume_enabled = 1 THEN 1
                   ELSE ps_telegram_channels.enabled END, resume_enabled = 0";

fn decode(row: &SqlRow, include_reasons: bool) -> AppResult<Channel> {
    Ok(Channel {
        id: row.i64("id")?,
        kind: row.text("kind")?,
        name: row.text("name")?,
        username: row.opt_text("username")?,
        restricted: row.i64("restricted")? != 0,
        archived: row.i64("archived")? != 0,
        videos: row.opt_i64("videos")?,
        documents: row.opt_i64("documents")?,
        inexact: row.i64("inexact")? != 0,
        level: row.text("level")?,
        content: row.text("content")?,
        score: row.i64("score")? as i32,
        reasons: if include_reasons {
            serde_json::from_str(&row.text("reasons")?).map_err(|_| refused(STORE))?
        } else {
            Vec::new()
        },
        present: row.i64("present")? != 0,
        enabled: row.i64("enabled")? != 0,
        library_id: row.opt_text("library_id")?,
        last_message_at: row.opt_timestamp("last_message_at")?,
        seen_at: row.timestamp("seen_at")?,
    })
}

pub(super) const OWNER: &str =
    "account_id = (SELECT account_id FROM ps_telegram_account WHERE id = 1)";

fn inventory(sql: &mut String, kind: Option<String>, search: Option<String>) -> Vec<SqlArg> {
    sql.push_str(" FROM ps_telegram_channels WHERE ");
    sql.push_str(OWNER);
    let mut args = Vec::new();
    if let Some(kind) = kind {
        sql.push_str(" AND kind = {}");
        args.push(Text(kind));
    }
    if let Some(search) = search {
        let needle = search
            .trim()
            .trim_start_matches('@')
            .to_lowercase()
            .replace('!', "!!")
            .replace('%', "!%")
            .replace('_', "!_");
        let pattern = format!("%{needle}%");
        sql.push_str(" AND (sort_name LIKE {} ESCAPE '!' OR lower(username) LIKE {} ESCAPE '!')");
        args.extend([Text(pattern.clone()), Text(pattern)]);
    }
    args
}

#[async_trait]
impl Repository for Store {
    async fn connection(&self) -> AppResult<Connection> {
        let row = SqlRuntime::fetch_optional(
            self.0.read_exec(),
            "SELECT revision, state, public_name, last_error FROM ps_telegram_account WHERE id = 1",
            &[],
        )
        .await?;
        let Some(row) = row else {
            return Ok(Connection::default());
        };
        Ok(Connection {
            revision: row.i64("revision")?,
            connected: row.text("state")? == "CONNECTED",
            revocation_pending: row.text("state")? == "REVOCATION_PENDING",
            public_name: row.opt_text("public_name")?,
            last_error: row.opt_text("last_error")?,
        })
    }

    async fn credentials(&self) -> AppResult<Option<Credentials>> {
        SqlRuntime::fetch_optional(
            self.0.read_exec(),
            "SELECT revision, account_id, api_encrypted, session_encrypted, state, wait_until
             FROM ps_telegram_account WHERE id = 1",
            &[],
        )
        .await?
        .map(|row| {
            Ok(Credentials {
                owner: row.opt_i64("account_id")?,
                revision: row.i64("revision")?,
                revocation_pending: row.text("state")? == "REVOCATION_PENDING",
                wait_until: row.opt_timestamp("wait_until")?,
                api: SealedSecret::new(row.text("api_encrypted")?),
                session: row.opt_text("session_encrypted")?.map(SealedSecret::new),
            })
        })
        .transpose()
    }

    async fn wait_until(&self) -> AppResult<Option<DateTime<Utc>>> {
        let row = SqlRuntime::fetch_optional(
            self.0.read_exec(),
            "SELECT wait_until FROM ps_telegram_account WHERE id = 1",
            &[],
        )
        .await?;
        match row {
            Some(row) => row.opt_timestamp("wait_until"),
            None => Ok(None),
        }
    }

    async fn configure(
        &self,
        revision: i64,
        api: SealedSecret,
        wait_until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one(
            "INSERT INTO ps_telegram_account
             (id, revision, api_encrypted, state, wait_until, updated_at)
             VALUES (1, {}, {}, 'DISCONNECTED', {}, {})
             ON CONFLICT(id) DO UPDATE SET revision = excluded.revision,
             api_encrypted = excluded.api_encrypted, wait_until = excluded.wait_until,
             last_error = NULL, updated_at = excluded.updated_at
             WHERE ps_telegram_account.state = 'DISCONNECTED'
               AND ps_telegram_account.revision = excluded.revision - 1",
            vec![
                I64(revision),
                Text(api.stored().into()),
                OptTimestamp(wait_until),
                Timestamp(now),
            ],
        )
        .await
    }

    async fn connect(
        &self,
        revision: i64,
        account_id: i64,
        session: SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.0, "telegram_connect", move |tx| {
            let value = session.stored().to_owned();
            Box::pin(async move {
                // Restores retain inventories but omit the previous account row.
                tx.execute(
                    "UPDATE ps_telegram_channels SET present = 0,
                     resume_enabled = CASE WHEN enabled = 1 THEN 1 ELSE resume_enabled END,
                     enabled = 0
                     WHERE account_id <> {} AND (present = 1 OR enabled = 1)",
                    &[I64(account_id)],
                )
                .await?;
                if tx
                    .execute(
                        "UPDATE ps_telegram_account SET state = 'CONNECTED', account_id = {},
                     session_encrypted = {}, public_name = NULL, last_error = NULL, updated_at = {}
                     WHERE id = 1 AND revision = {} AND state = 'DISCONNECTED'",
                        &[I64(account_id), Text(value), Timestamp(now), I64(revision)],
                    )
                    .await?
                    != 1
                {
                    return Err(refused(INVALID_STATE));
                }
                Ok(())
            })
        })
        .await
    }

    async fn pending_revocation(
        &self,
        revision: i64,
        session: SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one(
            "UPDATE ps_telegram_account SET state = 'REVOCATION_PENDING', session_encrypted = {},
             public_name = NULL, last_error = {}, updated_at = {} WHERE id = 1 AND revision = {}",
            vec![
                Text(session.stored().into()),
                Text(LOGOUT_UNCONFIRMED.into()),
                Timestamp(now),
                I64(revision),
            ],
        )
        .await
    }

    async fn disconnect(&self, revision: i64, now: DateTime<Utc>) -> AppResult<()> {
        self.one(
            "UPDATE ps_telegram_account SET state = 'DISCONNECTED', session_encrypted = NULL,
             public_name = NULL, last_error = NULL, updated_at = {}
             WHERE id = 1 AND revision = {} AND state <> 'DISCONNECTED'",
            vec![Timestamp(now), I64(revision)],
        )
        .await
    }

    async fn set_wait_until(
        &self,
        revision: i64,
        until: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one(
            "UPDATE ps_telegram_account SET wait_until = {}, updated_at = {}
             WHERE id = 1 AND revision = {}",
            vec![Timestamp(until), Timestamp(now), I64(revision)],
        )
        .await
    }

    async fn record_error(
        &self,
        revision: i64,
        code: &'static str,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one(
            "UPDATE ps_telegram_account SET last_error = {}, updated_at = {}
            WHERE id = 1 AND revision = {}",
            vec![Text(code.into()), Timestamp(now), I64(revision)],
        )
        .await
    }

    async fn save_page(
        &self,
        revision: i64,
        generation: &str,
        channels: Vec<Channel>,
    ) -> AppResult<()> {
        let mut rows = Vec::with_capacity(channels.len());
        for c in channels {
            let reasons = serde_json::to_string(&c.reasons).map_err(|_| refused(STORE))?;
            let sort_name = c.name.to_lowercase();
            rows.push(vec![
                I64(c.id),
                Text(c.kind),
                Text(c.name),
                Text(sort_name),
                OptText(c.username),
                I64(i64::from(c.restricted)),
                I64(i64::from(c.archived)),
                OptI64(c.videos),
                OptI64(c.documents),
                I64(i64::from(c.inexact)),
                Text(c.level),
                Text(c.content),
                I64(i64::from(c.score)),
                Text(reasons),
                Text(generation.into()),
                OptTimestamp(c.last_message_at),
                Timestamp(c.seen_at),
            ]);
        }
        SqlRuntime::run_in_transaction(&self.0, "telegram_page", move |tx| {
            let mut rows = rows.clone();
            Box::pin(async move {
                let lock = if matches!(tx, SqlTx::Postgres(_)) {
                    " FOR UPDATE"
                } else {
                    ""
                };
                let sql = format!(
                    "SELECT account_id FROM ps_telegram_account WHERE id = 1
                    AND state = 'CONNECTED' AND revision = {{}}{lock}"
                );
                let account_id =
                    SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &[I64(revision)])
                        .await?
                        .ok_or_else(|| refused(INVALID_STATE))?
                        .i64("account_id")?;
                for row in &mut rows {
                    row.push(I64(account_id));
                }
                SqlRuntime::execute_batch_insert(tx, INSERT, 18, rows, UPSERT).await?;
                let count = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT COUNT(*) AS n FROM ps_telegram_channels WHERE account_id = {}",
                    &[I64(account_id)],
                )
                .await?
                .ok_or_else(|| refused(STORE))?
                .i64("n")?;
                if count > MAX_CHANNELS as i64 {
                    return Err(refused(CHANNEL_LIMIT));
                }
                Ok(())
            })
        })
        .await
    }

    async fn public_name(
        &self,
        revision: i64,
        name: Option<String>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one(
            "UPDATE ps_telegram_account SET public_name = {}, updated_at = {}
             WHERE id = 1 AND state = 'CONNECTED' AND revision = {}",
            vec![OptText(name), Timestamp(now), I64(revision)],
        )
        .await
    }

    async fn finish(&self, revision: i64, generation: &str, now: DateTime<Utc>) -> AppResult<()> {
        let generation = generation.to_owned();
        SqlRuntime::run_in_transaction(&self.0, "telegram_finish", move |tx| {
            let generation = generation.clone();
            Box::pin(async move {
                if tx
                    .execute(
                        "UPDATE ps_telegram_account SET last_error = NULL,
                    updated_at = {} WHERE id = 1 AND state = 'CONNECTED' AND revision = {}",
                        &[Timestamp(now), I64(revision)],
                    )
                    .await?
                    != 1
                {
                    return Err(refused(INVALID_STATE));
                }
                tx.execute(
                    "UPDATE ps_telegram_channels SET present = 0
                    WHERE account_id = (SELECT account_id FROM ps_telegram_account WHERE id = 1)
                    AND present = 1 AND generation <> {}",
                    &[Text(generation)],
                )
                .await?;
                // A completed discovery can establish membership again.
                tx.execute(
                    "UPDATE ps_telegram_history SET stop_reason = NULL
                     WHERE account_id = (SELECT account_id FROM ps_telegram_account WHERE id = 1)
                     AND stop_reason IN ({}, {}) AND channel_id IN (
                       SELECT id FROM ps_telegram_channels WHERE present = 1
                       AND account_id = (SELECT account_id FROM ps_telegram_account WHERE id = 1))",
                    &[
                        Text(CHANNEL_ABSENT.into()),
                        Text(CHANNEL_INACCESSIBLE.into()),
                    ],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn counts(
        &self,
        kind: Option<String>,
        search: Option<String>,
    ) -> AppResult<ChannelCounts> {
        let mut sql = String::from(
            "SELECT COUNT(*) AS total,
             COUNT(*) FILTER (WHERE level = 'SUGGESTED') AS suggested,
             COUNT(*) FILTER (WHERE level = 'MAYBE') AS maybe,
             COUNT(*) FILTER (WHERE level = 'NONE') AS no_suggestion,
             COUNT(*) FILTER (WHERE enabled = 1) AS enabled,
             COUNT(*) FILTER (WHERE present = 0) AS absent,
             COUNT(*) FILTER (WHERE archived = 1) AS archived",
        );
        let args = inventory(&mut sql, kind, search);
        let row = SqlRuntime::fetch_optional(self.0.read_exec(), &sql, &args)
            .await?
            .ok_or_else(|| refused(STORE))?;
        Ok(ChannelCounts {
            total: row.i64("total")? as i32,
            suggested: row.i64("suggested")? as i32,
            maybe: row.i64("maybe")? as i32,
            none: row.i64("no_suggestion")? as i32,
            enabled: row.i64("enabled")? as i32,
            absent: row.i64("absent")? as i32,
            archived: row.i64("archived")? as i32,
        })
    }

    async fn list(&self, filter: Filter) -> AppResult<Vec<Channel>> {
        let mut sql = String::from(
            "SELECT id, kind, name, username, restricted, archived, videos, documents,
            inexact, level, content, score, present, enabled, library_id, last_message_at, seen_at",
        );
        if filter.include_reasons {
            sql.push_str(", reasons");
        }
        let mut args = inventory(&mut sql, filter.kind, filter.search);
        if let Some(level) = filter.level {
            sql.push_str(" AND level = {}");
            args.push(Text(level));
        }
        if let Some(enabled) = filter.enabled {
            sql.push_str(" AND enabled = {}");
            args.push(I64(i64::from(enabled)));
        }
        if let Some(archived) = filter.archived {
            sql.push_str(" AND archived = {}");
            args.push(I64(i64::from(archived)));
        }
        sql.push_str(" ORDER BY sort_name, id LIMIT {} OFFSET {}");
        args.push(I64(i64::from(filter.limit.unwrap_or(50).clamp(1, 200))));
        args.push(I64(i64::from(filter.offset.unwrap_or_default())));
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| decode(row, filter.include_reasons))
            .collect()
    }

    async fn enable(&self, ids: Vec<i64>, enabled: bool, suggested_only: bool) -> AppResult<i32> {
        // At most 10,001 binds, including the new value.
        if ids.is_empty() || ids.len() > MAX_CHANNELS {
            return Err(refused(INVALID_REQUEST));
        }
        let slots = vec!["{}"; ids.len()].join(", ");
        let mut sql = format!(
            "UPDATE ps_telegram_channels SET enabled = {{}}, resume_enabled = 0
             WHERE {OWNER} AND id IN ({slots})"
        );
        if enabled {
            sql.push_str(" AND present = 1");
        }
        if suggested_only {
            sql.push_str(" AND level = 'SUGGESTED' AND enabled = 0");
        }
        let mut args = vec![I64(i64::from(enabled))];
        args.extend(ids.into_iter().map(I64));
        Ok(SqlRuntime::execute_write(&self.0, "telegram_enable", &sql, args).await? as i32)
    }

    async fn destination(&self, id: i64, library: Option<String>) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.0, "telegram_destination", move |tx| {
            let library = library.clone();
            Box::pin(async move {
                if let Some(target) = &library {
                    // Serialize with DELETE before taking a channel row lock.
                    let sql = if matches!(tx, SqlTx::Postgres(_)) {
                        "SELECT id FROM libraries WHERE id = {} FOR KEY SHARE"
                    } else {
                        "SELECT id FROM libraries WHERE id = {}"
                    };
                    if SqlRuntime::fetch_optional(SqlExec::Tx(tx), sql, &[Text(target.clone())])
                        .await?
                        .is_none()
                    {
                        return Err(refused(INVALID_REQUEST));
                    }
                }
                let sql = format!(
                    "UPDATE ps_telegram_channels SET library_id = {{}} WHERE {OWNER} AND id = {{}}"
                );
                if tx.execute(&sql, &[OptText(library), I64(id)]).await? != 1 {
                    return Err(refused(INVALID_REQUEST));
                }
                Ok(())
            })
        })
        .await
    }

    async fn leave_targets(&self, ids: &[i64]) -> AppResult<HashMap<i64, LeaveTarget>> {
        if ids.is_empty() || ids.len() > MAX_LEAVE {
            return Err(refused(INVALID_REQUEST));
        }
        let slots = vec!["{}"; ids.len()].join(", ");
        let sql = format!(
            "SELECT id, present, enabled, resume_enabled FROM ps_telegram_channels
             WHERE {OWNER} AND id IN ({slots})"
        );
        let args: Vec<_> = ids.iter().copied().map(I64).collect();
        SqlRuntime::fetch_all(self.0.read_exec(), &sql, &args)
            .await?
            .iter()
            .map(|row| {
                let target = LeaveTarget {
                    present: row.i64("present")? != 0,
                    monitored: row.i64("enabled")? != 0 || row.i64("resume_enabled")? != 0,
                };
                Ok((row.i64("id")?, target))
            })
            .collect()
    }

    async fn mark_left(
        &self,
        revision: i64,
        id: i64,
        event: Option<NewDomainEvent>,
    ) -> AppResult<()> {
        SqlRuntime::run_in_transaction(&self.0, "telegram_left", move |tx| {
            let event = event.clone();
            Box::pin(async move {
                // Files and history stay, as for any dialog that disappears.
                // Unlike those, this one must not resume if it comes back.
                let changed = tx
                    .execute(
                        "UPDATE ps_telegram_channels
                         SET present = 0, enabled = 0, resume_enabled = 0
                         WHERE id = {} AND account_id = (SELECT account_id FROM ps_telegram_account
                           WHERE id = 1 AND state = 'CONNECTED' AND revision = {})",
                        &[I64(id), I64(revision)],
                    )
                    .await?;
                if changed != 1 {
                    return Err(refused(INVALID_STATE));
                }
                if let Some(event) = event {
                    append_domain_event_tx(tx, event).await?;
                }
                Ok(())
            })
        })
        .await
    }
}
