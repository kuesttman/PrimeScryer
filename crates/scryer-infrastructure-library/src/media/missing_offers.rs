//! The last list of offers the external programs sent, and the catalog lookups
//! that turn its TMDB numbers into items.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::missing_offers::{
    BestOffer, Intent, MissingOfferRepository, NumberedEpisode, OfferDetails, OfferIndex,
    OfferItem, ProducerState, StoredOffer,
};
use scryer_application::{AppError, AppResult};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime, StoreDatastore};

/// Offers written or removed by one transaction. SQLite has one writer, and a
/// whole list would hold it for seconds.
const WRITE_ROWS: usize = 1_000;
/// Offers compared per read.
const HASH_ROWS: i64 = 10_000;
/// TMDB ids, or seasons, looked up per statement.
const LOOKUP_ROWS: usize = 1_000;

const COLUMNS: [&str; 19] = [
    "offer_id",
    "source_key",
    "offer_ref",
    "title_id",
    "scope_key",
    "intent",
    "doubt",
    "quality_rank",
    "gain",
    "height",
    "bitrate_kbps",
    "video_codec",
    "container",
    "language",
    "size_bytes",
    "duration_ms",
    "file_name",
    "producer_state",
    "row_hash",
];

#[derive(Clone)]
pub struct MissingOfferStore {
    db: StoreDatastore,
}

impl MissingOfferStore {
    pub fn new(db: StoreDatastore) -> Self {
        Self { db }
    }

    fn postgres(&self) -> bool {
        matches!(self.db, StoreDatastore::Postgres { .. })
    }

    async fn rows(&self, sql: &str, args: &[SqlArg]) -> AppResult<Vec<SqlRow>> {
        SqlRuntime::fetch_all(self.db.read_exec(), sql, args).await
    }
}

fn invalid(error: impl std::fmt::Display) -> AppError {
    AppError::Repository(format!("invalid stored offer: {error}"))
}

/// The code an enum is stored as, the same it has in the send.
fn code(value: impl Serialize) -> AppResult<String> {
    match serde_json::to_value(value).map_err(invalid)? {
        serde_json::Value::String(code) => Ok(code),
        _ => Err(invalid("not a code")),
    }
}

fn decoded<T: DeserializeOwned>(code: String) -> AppResult<T> {
    serde_json::from_value(serde_json::Value::String(code)).map_err(invalid)
}

fn number<T: TryFrom<i64>>(row: &SqlRow, column: &str) -> AppResult<Option<T>> {
    row.opt_i64(column)?
        .map(|value| T::try_from(value).map_err(|_| invalid("number out of range")))
        .transpose()
}

fn binds(offer: StoredOffer) -> AppResult<Vec<SqlArg>> {
    let details = offer.details;
    let opt_u64 = |value: Option<u64>| value.map(i64::try_from).transpose().map_err(invalid);
    Ok(vec![
        SqlArg::Text(offer.id),
        SqlArg::Text(offer.source_key),
        SqlArg::Text(offer.offer_ref),
        SqlArg::Text(offer.item.title_id),
        SqlArg::Text(offer.item.scope_key),
        SqlArg::Text(details.intent.as_str().into()),
        SqlArg::OptText(details.doubt.map(code).transpose()?),
        SqlArg::I64(details.rank.into()),
        SqlArg::OptText(details.gain),
        SqlArg::OptI64(details.height.map(Into::into)),
        SqlArg::OptI64(details.bitrate_kbps.map(Into::into)),
        SqlArg::OptText(details.video_codec),
        SqlArg::OptText(details.container),
        SqlArg::OptText(details.language.map(code).transpose()?),
        SqlArg::OptI64(opt_u64(details.size_bytes)?),
        SqlArg::OptI64(opt_u64(details.duration_ms)?),
        SqlArg::Text(details.file_name),
        SqlArg::Text(code(details.state)?),
        SqlArg::Text(offer.hash),
    ])
}

fn details(row: &SqlRow, intent: Intent) -> AppResult<OfferDetails> {
    Ok(OfferDetails {
        intent,
        doubt: row.opt_text("doubt")?.map(decoded).transpose()?,
        rank: u32::try_from(row.i64("quality_rank")?).map_err(invalid)?,
        gain: row.opt_text("gain")?,
        height: number(row, "height")?,
        bitrate_kbps: number(row, "bitrate_kbps")?,
        video_codec: row.opt_text("video_codec")?,
        container: row.opt_text("container")?,
        language: row.opt_text("language")?.map(decoded).transpose()?,
        size_bytes: number(row, "size_bytes")?,
        duration_ms: number(row, "duration_ms")?,
        file_name: row.text("file_name")?,
        state: decoded(row.text("producer_state")?)?,
    })
}

/// Titles by TMDB id. Binds the ids as one JSON list. One number may be a
/// movie and a series; the facet tells them apart.
fn titles_sql(postgres: bool, movies: bool) -> String {
    let ids = if postgres {
        "= ANY (ARRAY(SELECT jsonb_array_elements_text({})))"
    } else {
        "IN (SELECT value FROM json_each({}))"
    };
    let facet = if movies { "=" } else { "<>" };
    format!(
        "SELECT x.external_id, t.id FROM title_external_ids x CROSS JOIN titles t
         WHERE x.source = 'tmdb' AND LOWER(x.external_id) {ids}
           AND t.id = x.title_id AND t.facet {facet} 'movie' AND t.deleted_at IS NULL"
    )
}

/// Episodes of the wanted seasons. Binds one JSON list of title, season number
/// and the same number with one and two leading zeros, as catalogs spell it.
fn episodes_sql(postgres: bool) -> String {
    let expand = if postgres {
        "jsonb_array_elements"
    } else {
        "json_each"
    };
    format!(
        "WITH wanted AS (SELECT value ->> 0 AS title_id, value ->> 1 AS season,
                value ->> 2 AS season_1, value ->> 3 AS season_2 FROM {expand}({{}}))
         SELECT e.id, e.title_id, w.season, e.episode_number
         FROM wanted w CROSS JOIN episodes e
         WHERE e.title_id = w.title_id AND e.season_number IN (w.season, w.season_1, w.season_2)"
    )
}

/// The best offer of each item: certain before doubtful, then by quality, then
/// by the order of the sources. Binds the items, the sources and the intent.
fn best_sql(postgres: bool) -> String {
    let (items, sources) = if postgres {
        (
            "jsonb_array_elements({})",
            "SELECT value AS source_key, ordinality AS place
             FROM jsonb_array_elements_text({}) WITH ORDINALITY",
        )
    } else {
        (
            "json_each({})",
            "SELECT value AS source_key, key AS place FROM json_each({})",
        )
    };
    format!(
        "WITH wanted AS (SELECT value ->> 0 AS title_id, value ->> 1 AS scope_key FROM {items}),
              usable AS ({sources}),
              placed AS (
                  SELECT o.scope_key, o.source_key, o.doubt, o.quality_rank, o.gain, o.height,
                         o.bitrate_kbps, o.video_codec, o.container, o.language, o.size_bytes,
                         o.duration_ms, o.file_name, o.producer_state,
                         ROW_NUMBER() OVER (
                             PARTITION BY o.scope_key
                             ORDER BY CASE WHEN o.doubt IS NULL THEN 0 ELSE 1 END,
                                      o.quality_rank, u.place, o.offer_id) AS choice,
                         MAX(CASE o.producer_state WHEN 'DELIVERED' THEN 2 WHEN 'QUEUED' THEN 1
                                  ELSE 0 END) OVER (PARTITION BY o.scope_key) AS item_state
                  FROM wanted w CROSS JOIN ps_missing_offers o JOIN usable u
                       ON u.source_key = o.source_key
                  WHERE o.title_id = w.title_id AND o.intent = {{}} AND o.scope_key = w.scope_key)
         SELECT * FROM placed WHERE choice = 1"
    )
}

const HASHES_SQL: &str = "SELECT offer_id, row_hash FROM ps_missing_offers WHERE offer_id > {} ORDER BY offer_id LIMIT {}";

#[async_trait]
impl MissingOfferRepository for MissingOfferStore {
    async fn index(&self) -> AppResult<Option<OfferIndex>> {
        self.rows(
            "SELECT built_at, received_at, digest, accepted, unmatched, sources_json
             FROM ps_missing_offer_index WHERE singleton = 'index'",
            &[],
        )
        .await?
        .first()
        .map(|row| {
            Ok(OfferIndex {
                built_at: row.timestamp("built_at")?,
                received_at: row.timestamp("received_at")?,
                digest: row.text("digest")?,
                accepted: row.i64("accepted")?,
                unmatched: row.i64("unmatched")?,
                sources: serde_json::from_str(&row.text("sources_json")?).map_err(invalid)?,
            })
        })
        .transpose()
    }

    async fn titles(&self, movies: bool, tmdb: &[u32]) -> AppResult<Vec<(u32, String)>> {
        let sql = titles_sql(self.postgres(), movies);
        let mut titles = Vec::new();
        for chunk in tmdb.chunks(LOOKUP_ROWS) {
            let ids: Vec<String> = chunk.iter().map(u32::to_string).collect();
            for row in self
                .rows(&sql, &[SqlArg::Json(serde_json::json!(ids))])
                .await?
            {
                if let Ok(tmdb) = row.text("external_id")?.parse() {
                    titles.push((tmdb, row.text("id")?));
                }
            }
        }
        Ok(titles)
    }

    async fn episodes(&self, seasons: &[(String, u32)]) -> AppResult<Vec<NumberedEpisode>> {
        let sql = episodes_sql(self.postgres());
        let mut episodes = Vec::new();
        for chunk in seasons.chunks(LOOKUP_ROWS) {
            let wanted: Vec<_> = chunk
                .iter()
                .map(|(title_id, season)| {
                    [
                        title_id.clone(),
                        season.to_string(),
                        format!("0{season}"),
                        format!("00{season}"),
                    ]
                })
                .collect();
            for row in self
                .rows(&sql, &[SqlArg::Json(serde_json::json!(wanted))])
                .await?
            {
                // An episode without a whole number cannot be named in a send.
                let Some(Ok(episode)) = row
                    .opt_text("episode_number")?
                    .map(|number| number.trim().parse())
                else {
                    continue;
                };
                episodes.push(NumberedEpisode {
                    id: row.text("id")?,
                    title_id: row.text("title_id")?,
                    season: row.text("season")?.parse().map_err(invalid)?,
                    episode,
                });
            }
        }
        Ok(episodes)
    }

    async fn hashes(&self, after: Option<&str>) -> AppResult<Vec<(String, String)>> {
        self.rows(
            HASHES_SQL,
            &[
                SqlArg::Text(after.unwrap_or_default().into()),
                SqlArg::I64(HASH_ROWS),
            ],
        )
        .await?
        .iter()
        .map(|row| Ok((row.text("offer_id")?, row.text("row_hash")?)))
        .collect()
    }

    async fn save(&self, offers: Vec<StoredOffer>) -> AppResult<()> {
        let insert = format!("INSERT INTO ps_missing_offers ({})", COLUMNS.join(", "));
        let updates: Vec<String> = COLUMNS[1..]
            .iter()
            .map(|column| format!("{column} = excluded.{column}"))
            .collect();
        let conflict = format!(
            "ON CONFLICT (offer_id) DO UPDATE SET {}",
            updates.join(", ")
        );
        let mut offers = offers.into_iter();
        loop {
            let rows: Vec<Vec<SqlArg>> = offers
                .by_ref()
                .take(WRITE_ROWS)
                .map(binds)
                .collect::<AppResult<_>>()?;
            if rows.is_empty() {
                return Ok(());
            }
            SqlRuntime::run_in_transaction(&self.db, "save_missing_offers", |tx| {
                let (insert, conflict, rows) = (insert.clone(), conflict.clone(), rows.clone());
                Box::pin(async move {
                    SqlRuntime::execute_batch_insert(tx, &insert, COLUMNS.len(), rows, &conflict)
                        .await
                })
            })
            .await?;
        }
    }

    async fn remove(&self, ids: &[String]) -> AppResult<()> {
        for chunk in ids.chunks(WRITE_ROWS) {
            let places = vec!["{}"; chunk.len()].join(", ");
            SqlRuntime::execute_write(
                &self.db,
                "remove_missing_offers",
                &format!("DELETE FROM ps_missing_offers WHERE offer_id IN ({places})"),
                chunk.iter().cloned().map(SqlArg::Text).collect(),
            )
            .await?;
        }
        Ok(())
    }

    async fn save_index(&self, index: &OfferIndex) -> AppResult<()> {
        let at = |value: DateTime<Utc>| {
            self.db
                .timestamp_text_arg(&value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        };
        SqlRuntime::execute_write(
            &self.db,
            "save_missing_offer_index",
            "INSERT INTO ps_missing_offer_index
                 (singleton, built_at, received_at, digest, accepted, unmatched, sources_json)
             VALUES ('index', {}, {}, {}, {}, {}, {})
             ON CONFLICT (singleton) DO UPDATE SET built_at = excluded.built_at,
                 received_at = excluded.received_at, digest = excluded.digest,
                 accepted = excluded.accepted, unmatched = excluded.unmatched,
                 sources_json = excluded.sources_json",
            vec![
                at(index.built_at)?,
                at(index.received_at)?,
                SqlArg::Text(index.digest.clone()),
                SqlArg::I64(index.accepted),
                SqlArg::I64(index.unmatched),
                SqlArg::Text(serde_json::to_string(&index.sources).map_err(invalid)?),
            ],
        )
        .await?;
        Ok(())
    }

    async fn best(
        &self,
        intent: Intent,
        sources: &[&str],
        items: &[OfferItem],
    ) -> AppResult<Vec<BestOffer>> {
        let items: Vec<[&str; 2]> = items
            .iter()
            .map(|item| [item.title_id.as_str(), item.scope_key.as_str()])
            .collect();
        self.rows(
            &best_sql(self.postgres()),
            &[
                SqlArg::Json(serde_json::json!(items)),
                SqlArg::Json(serde_json::json!(sources)),
                SqlArg::Text(intent.as_str().into()),
            ],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(BestOffer {
                scope_key: row.text("scope_key")?,
                source_key: row.text("source_key")?,
                details: details(row, intent)?,
                item_state: match row.i64("item_state")? {
                    2 => ProducerState::Delivered,
                    1 => ProducerState::Queued,
                    _ => ProducerState::None,
                },
            })
        })
        .collect()
    }

    async fn prune(&self, cutoff: DateTime<Utc>) -> AppResult<()> {
        // Read first: an idle pass writes nothing.
        if self
            .index()
            .await?
            .is_none_or(|index| index.received_at >= cutoff)
        {
            return Ok(());
        }
        // The index goes last, so a pass cut short is finished by the next.
        loop {
            let ids: Vec<String> = self
                .hashes(None)
                .await?
                .into_iter()
                .map(|(id, _)| id)
                .collect();
            if ids.is_empty() {
                break;
            }
            self.remove(&ids).await?;
        }
        SqlRuntime::execute_write(
            &self.db,
            "remove_missing_offer_index",
            "DELETE FROM ps_missing_offer_index WHERE singleton = 'index'",
            vec![],
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "missing_offers_tests.rs"]
mod tests;
