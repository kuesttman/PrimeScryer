//! Reads of comparison rows (DOMAIN-MODEL sections 7 and 9): the review
//! queue, the rows of one verdict and the dry-run acquisition plan.
//!
//! A page is one statement that reads the active snapshot's comparison state
//! (status, round, completion, counts) together with its rows, so the rows
//! and the state always agree. The rows come from an inner select that the
//! page's index serves in order: `matches_review`, `matches_verdict` or
//! `matches_plan`. The queue leaves out offers whose key has a decision
//! (an anti-join on the decisions' primary key); the plan lists rows only
//! once the comparison is `complete` and leaves out disabled facets. Nothing
//! here writes.

use std::collections::BTreeSet;

use async_trait::async_trait;
use scryer_application::catalog_sources::comparison_ports::{
    CatalogComparisonReadRepository, ComparisonCursor, ComparisonFields, ComparisonPage,
    ComparisonPageRequest, ComparisonPageWarning, ComparisonRow, ComparisonState,
    SourceComparisonState, VerdictCounts,
};
use scryer_application::catalog_sources::domain::OFFER_PAGE;
use scryer_application::catalog_sources::{
    CatalogRefusal, ComparisonStatus, MatchCandidate, MatchVerdict, OfferKey, OfferKind,
    Resolution, ReviewDecision, VideoCodec, refusal,
};
use scryer_application::{AppError, AppResult};
use scryer_domain::MediaFacet;

use super::{CatalogSourceStore, narrow_int, opt_narrow_int, opt_reason, unreadable};
use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime};

/// Which rows a page lists.
#[derive(Debug, Clone, Copy)]
pub(super) enum PageKind<'a> {
    /// The review queue: `in_review` rows with no decision on their key.
    Review,
    /// The rows of one verdict.
    Verdict(MatchVerdict),
    /// The plan: `in_plan` rows of a `complete` comparison whose target facet
    /// is not one of these.
    Plan(&'a [MediaFacet]),
}

/// The columns of a page's rows, from the inner select, but the candidates.
const ROW_COLUMNS: &str = "m.offer_id AS offer_id, m.snapshot_id AS row_snapshot_id,
    m.offer_key AS offer_key, o.kind AS kind, m.sort_key AS sort_key, m.verdict AS verdict,
    m.reason_code AS reason_code, m.confidence AS confidence,
    m.target_title_id AS target_title_id, m.target_episode_id AS target_episode_id,
    m.target_facet AS target_facet, m.decision AS decision, m.comparison_run AS row_run, o.title_raw AS title_raw,
    o.year AS year, o.season_number AS season_number, o.episode_number AS episode_number,
    o.resolution AS resolution, o.video_codec AS video_codec";

/// One statement that reads the active snapshot's comparison state and up
/// to `fetch` of its rows of `kind`, by `(sort_key, offer_id)`. A source
/// without an active snapshot, or a cursor whose snapshot is no longer
/// active, reads no row; an active snapshot without rows on the page reads
/// one row whose row columns are null.
pub(super) fn comparison_page_statement(
    kind: PageKind<'_>,
    request: &ComparisonPageRequest,
    postgres: bool,
    fetch: i64,
) -> (String, Vec<SqlArg>) {
    let mut args = Vec::new();
    // The snapshot the rows belong to, by the partial unique index of the
    // active snapshot or, after a cursor, by its primary key.
    // The candidates only when the caller shows them.
    let candidates = if request.fields.candidates {
        ", m.candidates_json AS candidates_json"
    } else {
        ""
    };
    let mut inner = format!(
        "SELECT {ROW_COLUMNS}{candidates} FROM ps_catalog_matches m
           LEFT JOIN ps_catalog_offers o ON o.id = m.offer_id
          WHERE m.snapshot_id = (SELECT id FROM ps_catalog_source_snapshots WHERE "
    );
    if let Some(cursor) = &request.after {
        inner.push_str("id = {} AND ");
        args.push(SqlArg::Text(cursor.snapshot_id.clone()));
    }
    inner.push_str("source_id = {} AND status = 'active'");
    args.push(SqlArg::Text(request.source_id.clone()));
    if matches!(kind, PageKind::Plan(_)) {
        inner.push_str(" AND comparison_status = 'complete'");
    }
    inner.push(')');
    // State and verdict predicates are literals, so SQLite can use the
    // partial index; the verdict is a closed enum.
    match kind {
        // Legacy v1 rows can still carry `in_review = 1` with an empty
        // candidate list until recomputed under v2; require at least one
        // persisted candidate while keeping `in_review = 1` literal for
        // `ps_idx_catalog_matches_review`.
        PageKind::Review => inner.push_str(" AND m.in_review = 1 AND m.candidates_json <> '[]'"),
        PageKind::Verdict(verdict) => {
            inner.push_str(" AND m.verdict = '");
            inner.push_str(verdict.as_str());
            inner.push('\'');
        }
        PageKind::Plan(_) => inner.push_str(" AND m.in_plan = 1"),
    }
    if let Some(cursor) = &request.after {
        // A row value, so the index starts right after the cursor even among
        // many equal sort keys.
        inner.push_str(" AND (m.sort_key, m.offer_id) > ({}, {})");
        args.push(SqlArg::Text(cursor.sort_key.clone()));
        args.push(SqlArg::Text(cursor.offer_id.clone()));
    }
    match kind {
        PageKind::Review => {
            // Each row probes the decisions' primary key by the pair
            // (source_id, offer_key). On PostgreSQL `OFFSET 0` keeps the
            // NOT EXISTS a per-row subplan: pulled up into an anti-join, the
            // planner may hash every decision of the source instead, when its
            // statistics overestimate the decided share. SQLite already runs
            // it as a correlated subquery.
            inner.push_str(
                " AND NOT EXISTS (SELECT 1 FROM ps_catalog_review_decisions d
                                   WHERE d.source_id = {} AND d.offer_key = m.offer_key",
            );
            inner.push_str(if postgres { " OFFSET 0)" } else { ")" });
            args.push(SqlArg::Text(request.source_id.clone()));
        }
        PageKind::Plan(disabled) if !disabled.is_empty() => {
            // Facets are a closed enum: literals, in a fixed order.
            let facets: BTreeSet<&str> = disabled.iter().map(MediaFacet::as_str).collect();
            let list = facets
                .iter()
                .map(|facet| format!("'{facet}'"))
                .collect::<Vec<_>>()
                .join(", ");
            // Section 9's form: with any facet disabled, a row without a
            // target facet is not eligible either (NOT IN over NULL).
            inner.push_str(" AND m.target_facet NOT IN (");
            inner.push_str(&list);
            inner.push(')');
        }
        PageKind::Verdict(_) | PageKind::Plan(_) => {}
    }
    inner.push_str(" ORDER BY m.sort_key, m.offer_id LIMIT {}");
    args.push(SqlArg::I64(fetch));

    let mut sql = format!(
        "SELECT s.id AS state_id, s.comparison_status AS state_status,
                s.comparison_run AS state_run,
                s.comparison_completed_at AS state_completed_at,
                s.comparison_failure_reason AS state_failure_reason,
                s.owned_count AS state_owned, s.missing_count AS state_missing,
                s.version_differs_count AS state_version_differs,
                s.not_in_catalog_count AS state_not_in_catalog,
                s.uncertain_count AS state_uncertain, x.*
           FROM ps_catalog_source_snapshots s
           LEFT JOIN ({inner}) x ON x.row_snapshot_id = s.id
          WHERE s.source_id = {{}} AND s.status = 'active'"
    );
    args.push(SqlArg::Text(request.source_id.clone()));
    if let Some(cursor) = &request.after {
        sql.push_str(" AND s.id = {}");
        args.push(SqlArg::Text(cursor.snapshot_id.clone()));
    }
    sql.push_str(" ORDER BY x.sort_key, x.offer_id");
    (sql, args)
}

/// Source ids bound by one statement of [`comparison_states_statement`]; a
/// page of sources fits in one.
const STATES_PER_STATEMENT: usize = 1_000;

/// The statement that reads the comparison state of each listed source's
/// active snapshot, and its arguments. The unique index on the active
/// snapshot of a source serves it (`status = 'active'` is a literal, so the
/// partial index applies on both engines), and it reads the snapshots alone:
/// the counts are the ones a round stored when it completed.
pub(super) fn comparison_states_statement(source_ids: &[String]) -> (String, Vec<SqlArg>) {
    let placeholders = vec!["{}"; source_ids.len()].join(", ");
    let sql = format!(
        "SELECT s.source_id AS state_source_id, s.id AS state_id,
                s.comparison_status AS state_status, s.comparison_run AS state_run,
                s.comparison_completed_at AS state_completed_at,
                s.comparison_failure_reason AS state_failure_reason,
                s.owned_count AS state_owned, s.missing_count AS state_missing,
                s.version_differs_count AS state_version_differs,
                s.not_in_catalog_count AS state_not_in_catalog,
                s.uncertain_count AS state_uncertain
           FROM ps_catalog_source_snapshots s
          WHERE s.status = 'active' AND s.source_id IN ({placeholders})
          ORDER BY s.source_id"
    );
    let args = source_ids
        .iter()
        .map(|source_id| SqlArg::Text(source_id.clone()))
        .collect();
    (sql, args)
}

fn state_from_row(row: &SqlRow) -> AppResult<ComparisonState> {
    let comparison_status = ComparisonStatus::parse(&row.text("state_status")?)
        .ok_or_else(|| unreadable("comparison_status"))?;
    // Counts are valid only once the round completed.
    let counts = if comparison_status == ComparisonStatus::Complete {
        Some(VerdictCounts {
            owned: row.i64("state_owned")?,
            missing: row.i64("state_missing")?,
            version_differs: row.i64("state_version_differs")?,
            not_in_catalog: row.i64("state_not_in_catalog")?,
            uncertain: row.i64("state_uncertain")?,
        })
    } else {
        None
    };
    Ok(ComparisonState {
        snapshot_id: row.text("state_id")?,
        comparison_status,
        comparison_run: row.i64("state_run")?,
        comparison_completed_at: row.opt_timestamp("state_completed_at")?,
        // Only a failed comparison has a reason; a stale one from before a
        // reopening is never listed.
        comparison_failure_reason: if comparison_status == ComparisonStatus::Failed {
            opt_reason(row, "state_failure_reason")?
        } else {
            None
        },
        counts,
    })
}

fn row_from_sql(row: &SqlRow, fields: ComparisonFields) -> AppResult<ComparisonRow> {
    let offer_key =
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?;
    let kind = OfferKind::parse(&row.text("kind")?).ok_or_else(|| unreadable("kind"))?;
    let verdict =
        MatchVerdict::parse(&row.text("verdict")?).ok_or_else(|| unreadable("verdict"))?;
    let reason_code = match row.opt_text("reason_code")? {
        Some(value) => Some(
            refusal::COMPARE_REASONS
                .iter()
                .copied()
                .find(|reason| *reason == value)
                .ok_or_else(|| unreadable("reason_code"))?,
        ),
        None => None,
    };
    let target_facet = row
        .opt_text("target_facet")?
        .map(|value| MediaFacet::parse(&value).ok_or_else(|| unreadable("target_facet")))
        .transpose()?;
    let candidates = if fields.candidates {
        MatchCandidate::decode_all(&row.text("candidates_json")?)
            .map_err(|_| unreadable("candidates_json"))?
    } else {
        Vec::new()
    };
    let decision = row
        .opt_text("decision")?
        .map(|value| ReviewDecision::parse(&value).ok_or_else(|| unreadable("decision")))
        .transpose()?;
    let resolution = row
        .opt_text("resolution")?
        .map(|value| Resolution::parse(&value).ok_or_else(|| unreadable("resolution")))
        .transpose()?;
    let video_codec = row
        .opt_text("video_codec")?
        .map(|value| VideoCodec::parse(&value).ok_or_else(|| unreadable("video_codec")))
        .transpose()?;
    Ok(ComparisonRow {
        offer_id: row.text("offer_id")?,
        offer_key,
        kind,
        sort_key: row.text("sort_key")?,
        verdict,
        reason_code,
        confidence: narrow_int(row, "confidence")?,
        target_title_id: row.opt_text("target_title_id")?,
        target_episode_id: row.opt_text("target_episode_id")?,
        target_facet,
        candidates,
        decision,
        row_run: row.i64("row_run")?,
        title_raw: row.text("title_raw")?,
        year: opt_narrow_int(row, "year")?,
        season_number: opt_narrow_int(row, "season_number")?,
        episode_number: opt_narrow_int(row, "episode_number")?,
        resolution,
        video_codec,
    })
}

fn stale() -> AppError {
    CatalogRefusal::new(refusal::COMPARISON_CURSOR_STALE).into_app_error()
}

impl CatalogSourceStore {
    /// Reads one page of `kind` and checks it against the request's cursor.
    async fn comparison_page(
        &self,
        kind: PageKind<'_>,
        request: ComparisonPageRequest,
    ) -> AppResult<ComparisonPage> {
        let limit = OFFER_PAGE.clamp(request.limit);
        let page_size = usize::try_from(limit)
            .map_err(|_| AppError::Repository("catalog sources: page size".to_owned()))?;
        // One row more than the page tells whether another page follows.
        let (sql, args) =
            comparison_page_statement(kind, &request, self.postgres(), limit.saturating_add(1));
        let sql_rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        // The plan of a comparison that is not complete, or of a source
        // with no active snapshot, is empty and says so.
        let incomplete_plan = |status: Option<ComparisonStatus>| {
            (matches!(kind, PageKind::Plan(_)) && status != Some(ComparisonStatus::Complete))
                .then_some(ComparisonPageWarning::ComparisonIncomplete)
        };
        let Some(first) = sql_rows.first() else {
            if request.after.is_some() {
                return Err(stale());
            }
            return Ok(ComparisonPage {
                state: None,
                rows: Vec::new(),
                partial: false,
                next: None,
                warning: incomplete_plan(None),
            });
        };
        let state = state_from_row(first)?;
        if let Some(cursor) = &request.after
            && (cursor.snapshot_id != state.snapshot_id
                || cursor.comparison_run != state.comparison_run)
        {
            return Err(stale());
        }
        let mut rows = Vec::with_capacity(sql_rows.len().min(page_size));
        let mut more = false;
        for row in &sql_rows {
            if row.opt_text("offer_id")?.is_none() {
                continue;
            }
            if rows.len() == page_size {
                more = true;
                break;
            }
            rows.push(row_from_sql(row, request.fields)?);
        }
        // In any status: a round that failed midway leaves rows of two
        // rounds, and so does a pending set by a decision or a recompute
        // while a round was running; only `complete` always has one.
        let partial = rows.iter().any(|row| row.row_run != state.comparison_run);
        let warning = incomplete_plan(Some(state.comparison_status));
        let next = if more {
            rows.last().map(|row| ComparisonCursor {
                snapshot_id: state.snapshot_id.clone(),
                comparison_run: state.comparison_run,
                sort_key: row.sort_key.clone(),
                offer_id: row.offer_id.clone(),
            })
        } else {
            None
        };
        Ok(ComparisonPage {
            state: Some(state),
            rows,
            partial,
            next,
            warning,
        })
    }
}

#[async_trait]
impl CatalogComparisonReadRepository for CatalogSourceStore {
    async fn review_queue(&self, request: ComparisonPageRequest) -> AppResult<ComparisonPage> {
        self.comparison_page(PageKind::Review, request).await
    }

    async fn verdict_page(
        &self,
        request: ComparisonPageRequest,
        verdict: MatchVerdict,
    ) -> AppResult<ComparisonPage> {
        self.comparison_page(PageKind::Verdict(verdict), request)
            .await
    }

    async fn acquisition_plan(
        &self,
        request: ComparisonPageRequest,
        disabled_facets: &[MediaFacet],
    ) -> AppResult<ComparisonPage> {
        self.comparison_page(PageKind::Plan(disabled_facets), request)
            .await
    }

    async fn comparison_states(
        &self,
        source_ids: &[String],
    ) -> AppResult<Vec<SourceComparisonState>> {
        let mut states = Vec::with_capacity(source_ids.len());
        // One statement for a list that fits; a longer one is split so it
        // stays under the engines' bind limits.
        for chunk in source_ids.chunks(STATES_PER_STATEMENT) {
            let (sql, args) = comparison_states_statement(chunk);
            for row in SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await? {
                states.push(SourceComparisonState {
                    source_id: row.text("state_source_id")?,
                    state: state_from_row(&row)?,
                });
            }
        }
        Ok(states)
    }
}
