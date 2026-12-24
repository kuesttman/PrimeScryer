//! The operator's decisions (DOMAIN-MODEL section 8, "Decidir"): deciding,
//! clearing and listing a source's decisions.
//!
//! Deciding and clearing run in one transaction under the source lock, with
//! no verdict computed: they write the decision and set the active
//! snapshot's comparison to `pending`, the debounce signal a running round
//! meets at its next compare-and-set. The target of an `accept` is read from
//! the local catalog (`titles`, `episodes`) by primary key; nothing upstream
//! is written. Pruning and archiving never delete a decision; only clearing
//! does, and those are the fork's own rows.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::catalog_sources::comparison_ports::{
    CatalogDecisionRepository, ClearOutcome, DecisionFields, DecisionOutcome, DecisionPage,
    DecisionPageCursor, DecisionRequest,
};
use scryer_application::catalog_sources::domain::{DECISION_PAGE, check_id};
use scryer_application::catalog_sources::{CatalogReviewDecision, OfferKey, ReviewDecision};
use scryer_application::{AppError, AppResult};

use super::{CatalogSourceStore, is_postgres_tx, lock_source, narrow_int, time_arg, to_millis};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRow, SqlRuntime, SqlTx};

/// The offer of the active snapshot with the key and the lowest duplicate
/// ordinal, served by `UNIQUE (snapshot_id, offer_key, duplicate_ordinal)`.
pub(super) const DECISION_OFFER_SQL: &str = "SELECT title_normalized, key_version,
        season_number, episode_number
      FROM ps_catalog_offers
     WHERE snapshot_id = (SELECT id FROM ps_catalog_source_snapshots
                           WHERE source_id = {} AND status = 'active')
       AND offer_key = {}
     ORDER BY duplicate_ordinal LIMIT 1";

/// A decision replaces the earlier one on its key in the same statement,
/// through the primary key `(source_id, offer_key)`.
pub(super) const DECISION_UPSERT_SQL: &str = "INSERT INTO ps_catalog_review_decisions
           (source_id, offer_key, key_version, decision, target_title_id, target_episode_id,
            offer_title, decided_by_user_id, decided_at)
    VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {})
    ON CONFLICT (source_id, offer_key) DO UPDATE SET
        key_version = excluded.key_version, decision = excluded.decision,
        target_title_id = excluded.target_title_id,
        target_episode_id = excluded.target_episode_id, offer_title = excluded.offer_title,
        decided_by_user_id = excluded.decided_by_user_id, decided_at = excluded.decided_at";

/// The debounce signal: the active snapshot's comparison is due again.
const PENDING_SQL: &str = "UPDATE ps_catalog_source_snapshots SET comparison_status = 'pending'
     WHERE source_id = {} AND status = 'active'";

/// The columns of a decision, in the order `decision_from_row` reads.
const DECISION_COLUMNS: &str = "source_id, offer_key, key_version, decision, target_title_id,
    target_episode_id, offer_title, decided_by_user_id, decided_at";

/// The columns a page that shows only its cursor reads.
const CURSOR_COLUMNS: &str = "offer_key, decided_at";

/// A page of a source's decisions, newest first, after the cursor, served
/// by `ps_idx_catalog_decisions_recent`. Without the decisions in `fields`,
/// only the key and time are selected.
pub(super) fn decision_page_statement(
    source_id: &str,
    after: Option<&DecisionPageCursor>,
    fields: DecisionFields,
    postgres: bool,
    fetch: i64,
) -> (String, Vec<SqlArg>) {
    let columns = if fields.decisions {
        DECISION_COLUMNS
    } else {
        CURSOR_COLUMNS
    };
    let mut sql =
        format!("SELECT {columns} FROM ps_catalog_review_decisions WHERE source_id = {{}}");
    let mut args = vec![SqlArg::Text(source_id.to_owned())];
    if let Some(cursor) = after {
        // A row value, so the index starts right after the cursor even among
        // decisions made at the same instant.
        sql.push_str(" AND (decided_at, offer_key) < ({}, {})");
        args.push(time_arg(postgres, cursor.decided_at));
        args.push(SqlArg::Text(cursor.offer_key.as_str().to_owned()));
    }
    sql.push_str(" ORDER BY decided_at DESC, offer_key DESC LIMIT {}");
    args.push(SqlArg::I64(fetch));
    (sql, args)
}

fn invalid(field: &str) -> AppError {
    AppError::Repository(format!("catalog sources: {field} is outside its domain"))
}

fn decision_from_row(row: &SqlRow) -> AppResult<CatalogReviewDecision> {
    let offer_key =
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| super::unreadable("offer_key"))?;
    let decision = ReviewDecision::parse(&row.text("decision")?)
        .ok_or_else(|| super::unreadable("decision"))?;
    Ok(CatalogReviewDecision {
        source_id: row.text("source_id")?,
        offer_key,
        key_version: narrow_int(row, "key_version")?,
        decision,
        target_title_id: row.opt_text("target_title_id")?,
        target_episode_id: row.opt_text("target_episode_id")?,
        offer_title: row.text("offer_title")?,
        decided_by_user_id: row.text("decided_by_user_id")?,
        decided_at: row.timestamp("decided_at")?,
    })
}

/// Whether the target of an `accept` exists in the local catalog and can
/// settle the offer: the title, the episode as one of that title's, and — when
/// accepting a series title without naming an episode — an offer carrying both
/// season and episode numbers.
async fn target_exists(
    tx: &mut SqlTx<'_>,
    title_id: &str,
    episode_id: Option<&str>,
    offer_has_episode_numbers: bool,
) -> AppResult<bool> {
    let Some(title) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        "SELECT id, facet FROM titles WHERE id = {}",
        &[SqlArg::Text(title_id.to_owned())],
    )
    .await?
    else {
        return Ok(false);
    };
    if let Some(episode_id) = episode_id {
        let episode = SqlRuntime::fetch_optional(
            SqlExec::Tx(tx),
            "SELECT title_id FROM episodes WHERE id = {}",
            &[SqlArg::Text(episode_id.to_owned())],
        )
        .await?;
        return match episode {
            Some(row) => Ok(row.text("title_id")? == title_id),
            None => Ok(false),
        };
    }
    if offer_has_episode_numbers {
        return Ok(true);
    }
    let facet = title.text("facet")?;
    if facet.eq_ignore_ascii_case("series") {
        return Ok(false);
    }
    if facet.eq_ignore_ascii_case("anime") {
        let is_series_anime = SqlRuntime::fetch_optional(
            SqlExec::Tx(tx),
            "SELECT 1 AS hit FROM titles t
              WHERE t.id = {}
                AND (EXISTS (SELECT 1 FROM episodes ev WHERE ev.title_id = t.id)
                     OR EXISTS (SELECT 1 FROM title_external_ids xs
                                 WHERE xs.title_id = t.id
                                   AND (xs.source || '') IN ('tmdb', 'imdb', 'tvdb')
                                   AND xs.external_kind IN ('series', 'tv')))",
            &[SqlArg::Text(title_id.to_owned())],
        )
        .await?
        .is_some();
        if is_series_anime {
            return Ok(false);
        }
    }
    Ok(true)
}

#[async_trait]
impl CatalogDecisionRepository for CatalogSourceStore {
    async fn decide_offer(
        &self,
        request: DecisionRequest,
        now: DateTime<Utc>,
    ) -> AppResult<DecisionOutcome> {
        check_id("source_id", &request.source_id).map_err(|_| invalid("source_id"))?;
        check_id("decided_by_user_id", &request.decided_by_user_id)
            .map_err(|_| invalid("decided_by_user_id"))?;
        let decided_at = to_millis(now);
        SqlRuntime::run_in_transaction(&self.datastore, "decide_catalog_offer", move |tx| {
            let request = request.clone();
            Box::pin(async move {
                let postgres = is_postgres_tx(tx);
                let source_id = SqlArg::Text(request.source_id.clone());
                let Some(source) = lock_source(tx, &request.source_id, "archived_at").await? else {
                    return Ok(DecisionOutcome::NotFound);
                };
                if source.opt_timestamp("archived_at")?.is_some() {
                    return Ok(DecisionOutcome::Archived);
                }
                let Some(offer) = SqlRuntime::fetch_optional(
                    SqlExec::Tx(tx),
                    DECISION_OFFER_SQL,
                    &[
                        source_id.clone(),
                        SqlArg::Text(request.offer_key.as_str().to_owned()),
                    ],
                )
                .await?
                else {
                    return Ok(DecisionOutcome::OfferNotActive);
                };
                // DOMAIN-MODEL section 8: the source, then the offer, then
                // the target. The shape of the target (invariant 7) is
                // refused before the target is bound anywhere.
                if request.check().is_err() {
                    return Ok(DecisionOutcome::TargetInvalid);
                }
                let offer_has_episode_numbers = offer.opt_i64("season_number")?.is_some()
                    && offer.opt_i64("episode_number")?.is_some();
                if let Some(title_id) = request.target_title_id.as_deref()
                    && !target_exists(
                        tx,
                        title_id,
                        request.target_episode_id.as_deref(),
                        offer_has_episode_numbers,
                    )
                    .await?
                {
                    return Ok(DecisionOutcome::TargetInvalid);
                }
                let decision = CatalogReviewDecision {
                    source_id: request.source_id.clone(),
                    offer_key: request.offer_key.clone(),
                    key_version: narrow_int(&offer, "key_version")?,
                    decision: request.decision,
                    target_title_id: request.target_title_id.clone(),
                    target_episode_id: request.target_episode_id.clone(),
                    offer_title: offer.text("title_normalized")?,
                    decided_by_user_id: request.decided_by_user_id.clone(),
                    decided_at,
                };
                decision.validate().map_err(|_| invalid("decision"))?;
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    DECISION_UPSERT_SQL,
                    &[
                        source_id.clone(),
                        SqlArg::Text(decision.offer_key.as_str().to_owned()),
                        SqlArg::I64(decision.key_version),
                        SqlArg::Text(decision.decision.as_str().to_owned()),
                        SqlArg::OptText(decision.target_title_id.clone()),
                        SqlArg::OptText(decision.target_episode_id.clone()),
                        SqlArg::Text(decision.offer_title.clone()),
                        SqlArg::Text(decision.decided_by_user_id.clone()),
                        time_arg(postgres, decision.decided_at),
                    ],
                )
                .await?;
                let pending =
                    SqlRuntime::execute(SqlExec::Tx(tx), PENDING_SQL, &[source_id]).await?;
                if pending != 1 {
                    // Rolls the decision back with it.
                    return Err(AppError::Repository(
                        "catalog sources: the active snapshot changed under the source lock"
                            .to_owned(),
                    ));
                }
                Ok(DecisionOutcome::Decided(Box::new(decision)))
            })
        })
        .await
    }

    async fn clear_decision(
        &self,
        source_id: &str,
        offer_key: &OfferKey,
    ) -> AppResult<ClearOutcome> {
        check_id("source_id", source_id).map_err(|_| invalid("source_id"))?;
        let source_id = source_id.to_owned();
        let offer_key = offer_key.as_str().to_owned();
        SqlRuntime::run_in_transaction(&self.datastore, "clear_catalog_decision", move |tx| {
            let source_id = source_id.clone();
            let offer_key = offer_key.clone();
            Box::pin(async move {
                let Some(source) = lock_source(tx, &source_id, "archived_at").await? else {
                    return Ok(ClearOutcome::NotFound);
                };
                if source.opt_timestamp("archived_at")?.is_some() {
                    return Ok(ClearOutcome::Archived);
                }
                let deleted = SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "DELETE FROM ps_catalog_review_decisions
                      WHERE source_id = {} AND offer_key = {}",
                    &[SqlArg::Text(source_id.clone()), SqlArg::Text(offer_key)],
                )
                .await?;
                if deleted == 0 {
                    return Ok(ClearOutcome::NoDecision);
                }
                SqlRuntime::execute(SqlExec::Tx(tx), PENDING_SQL, &[SqlArg::Text(source_id)])
                    .await?;
                Ok(ClearOutcome::Cleared)
            })
        })
        .await
    }

    async fn decision_page(
        &self,
        source_id: &str,
        after: Option<DecisionPageCursor>,
        limit: Option<i64>,
        fields: DecisionFields,
    ) -> AppResult<DecisionPage> {
        let limit = DECISION_PAGE.clamp(limit);
        let page_size = usize::try_from(limit).map_err(|_| invalid("page size"))?;
        // One row more than the page tells whether another page follows.
        let (sql, args) = decision_page_statement(
            source_id,
            after.as_ref(),
            fields,
            self.postgres(),
            limit.saturating_add(1),
        );
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        if !fields.decisions {
            // Only the cursor: the key and time of the page's last row, and
            // only when another page follows.
            let next = match rows.get(page_size).and(page_size.checked_sub(1)) {
                Some(last) => {
                    let row = rows.get(last).ok_or_else(|| invalid("page size"))?;
                    Some(DecisionPageCursor {
                        decided_at: row.timestamp("decided_at")?,
                        offer_key: OfferKey::parse(&row.text("offer_key")?)
                            .map_err(|_| super::unreadable("offer_key"))?,
                    })
                }
                None => None,
            };
            return Ok(DecisionPage {
                decisions: Vec::new(),
                next,
            });
        }
        let mut decisions = rows
            .iter()
            .map(decision_from_row)
            .collect::<AppResult<Vec<_>>>()?;
        let next = if decisions.len() > page_size {
            decisions.truncate(page_size);
            decisions.last().map(|decision| DecisionPageCursor {
                decided_at: decision.decided_at,
                offer_key: decision.offer_key.clone(),
            })
        } else {
            None
        };
        Ok(DecisionPage { decisions, next })
    }
}
