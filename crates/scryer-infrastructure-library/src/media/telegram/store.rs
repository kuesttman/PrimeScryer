//! Both dialects share the same bounded inventory and page transaction.
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx, StoreDatastore};
use SqlArg::{I64, OptI64, OptText, OptTimestamp, Text, Timestamp};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::AppResult;
use scryer_application::drive_connections::SealedSecret;
use scryer_application::telegram::{refusal::*, *};

pub(super) struct Store(StoreDatastore);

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
    (id, kind, name, sort_name, username, restricted, videos, documents, inexact,
     level, content, score, reasons, generation, last_message_at, seen_at)";

// Neither enabled nor library_id is owned by discovery.
const UPSERT: &str = "ON CONFLICT(id) DO UPDATE SET
    kind = excluded.kind, name = excluded.name, sort_name = excluded.sort_name,
    username = excluded.username, restricted = excluded.restricted, videos = excluded.videos,
    documents = excluded.documents, inexact = excluded.inexact, level = excluded.level,
    content = excluded.content, score = excluded.score, reasons = excluded.reasons,
    generation = excluded.generation, last_message_at = excluded.last_message_at,
    seen_at = excluded.seen_at, present = 1";

fn decode(row: &SqlRow, include_reasons: bool) -> AppResult<Channel> {
    Ok(Channel {
        id: row.i64("id")?,
        kind: row.text("kind")?,
        name: row.text("name")?,
        username: row.opt_text("username")?,
        restricted: row.i64("restricted")? != 0,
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
            public_name: row.opt_text("public_name")?,
            last_error: row.opt_text("last_error")?,
        })
    }

    async fn credentials(&self) -> AppResult<Option<Credentials>> {
        SqlRuntime::fetch_optional(self.0.read_exec(),
            "SELECT revision, api_encrypted, session_encrypted FROM ps_telegram_account WHERE id = 1", &[])
            .await?.map(|row| Ok(Credentials {
                revision: row.i64("revision")?,
                api: SealedSecret::new(row.text("api_encrypted")?),
                session: row.opt_text("session_encrypted")?.map(SealedSecret::new),
            })).transpose()
    }

    async fn configure(
        &self,
        revision: i64,
        api: SealedSecret,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        self.one("INSERT INTO ps_telegram_account (id, revision, api_encrypted, state, updated_at)
            VALUES (1, {}, {}, 'DISCONNECTED', {})
            ON CONFLICT(id) DO UPDATE SET revision = excluded.revision,
            api_encrypted = excluded.api_encrypted, last_error = NULL, updated_at = excluded.updated_at
            WHERE ps_telegram_account.state = 'DISCONNECTED'
              AND ps_telegram_account.revision = excluded.revision - 1",
            vec![I64(revision), Text(api.stored().into()), Timestamp(now)]).await
    }

    async fn session(
        &self,
        revision: i64,
        value: Option<SealedSecret>,
        error: Option<&'static str>,
        now: DateTime<Utc>,
    ) -> AppResult<()> {
        let (before, after) = if value.is_some() {
            ("DISCONNECTED", "CONNECTED")
        } else {
            ("CONNECTED", "DISCONNECTED")
        };
        self.one(
            "UPDATE ps_telegram_account SET session_encrypted = {}, state = {}, public_name = NULL,
            last_error = {}, updated_at = {} WHERE id = 1 AND revision = {} AND state = {}",
            vec![
                OptText(value.map(|v| v.stored().into())),
                Text(after.into()),
                OptText(error.map(str::to_owned)),
                Timestamp(now),
                I64(revision),
                Text(before.into()),
            ],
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
            let rows = rows.clone();
            Box::pin(async move {
                let lock = if matches!(tx, SqlTx::Postgres(_)) {
                    " FOR UPDATE"
                } else {
                    ""
                };
                let sql = format!(
                    "SELECT id FROM ps_telegram_account WHERE id = 1
                    AND state = 'CONNECTED' AND revision = {{}}{lock}"
                );
                if SqlRuntime::fetch_optional(SqlExec::Tx(tx), &sql, &[I64(revision)])
                    .await?
                    .is_none()
                {
                    return Err(refused(INVALID_STATE));
                }
                SqlRuntime::execute_batch_insert(tx, INSERT, 16, rows, UPSERT).await?;
                let count = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    "SELECT COUNT(*) AS n FROM ps_telegram_channels",
                    &[],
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
                    WHERE present = 1 AND generation <> {}",
                    &[Text(generation)],
                )
                .await?;
                Ok(())
            })
        })
        .await
    }

    async fn list(&self, filter: Filter) -> AppResult<Vec<Channel>> {
        let mut sql = String::from(
            "SELECT id, kind, name, username, restricted, videos, documents,
            inexact, level, content, score, present, enabled, library_id, last_message_at, seen_at",
        );
        if filter.include_reasons {
            sql.push_str(", reasons");
        }
        sql.push_str(" FROM ps_telegram_channels WHERE 1 = 1");
        let mut args = Vec::new();
        if let Some(level) = filter.level {
            sql.push_str(" AND level = {}");
            args.push(Text(level));
        }
        if let Some(kind) = filter.kind {
            sql.push_str(" AND kind = {}");
            args.push(Text(kind));
        }
        if let Some(enabled) = filter.enabled {
            sql.push_str(" AND enabled = {}");
            args.push(I64(i64::from(enabled)));
        }
        if let Some(search) = filter.search {
            let needle = search
                .trim()
                .trim_start_matches('@')
                .to_lowercase()
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_");
            let pattern = format!("%{needle}%");
            sql.push_str(
                " AND (sort_name LIKE {} ESCAPE '!' OR lower(username) LIKE {} ESCAPE '!')",
            );
            args.extend([Text(pattern.clone()), Text(pattern)]);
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
        let mut sql =
            format!("UPDATE ps_telegram_channels SET enabled = {{}} WHERE id IN ({slots})");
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
        let mut sql = String::from("UPDATE ps_telegram_channels SET library_id = {} WHERE id = {}");
        let mut args = vec![OptText(library.clone()), I64(id)];
        if let Some(library) = library {
            sql.push_str(" AND EXISTS (SELECT 1 FROM libraries WHERE id = {})");
            args.push(Text(library));
        }
        if SqlRuntime::execute_write(&self.0, "telegram_destination", &sql, args).await? != 1 {
            return Err(refused(INVALID_REQUEST));
        }
        Ok(())
    }
}
