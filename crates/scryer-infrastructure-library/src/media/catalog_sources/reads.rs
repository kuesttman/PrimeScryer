//! Reads (DOMAIN-MODEL sections 6 and 7): the active snapshot's accepted
//! entries, the snapshot history, and the page of the active snapshot's
//! offers, read with the snapshot's state in one statement.

use async_trait::async_trait;
use scryer_application::catalog_sources::domain::{
    MAX_TITLE_CHARS, OFFER_PAGE, SNAPSHOT_PAGE, has_forbidden_control,
};
use scryer_application::catalog_sources::ports::{
    ActiveSnapshotState, CatalogSourceReadRepository, OfferPage, OfferPageCursor, OfferPageRequest,
};
use scryer_application::catalog_sources::{
    AudioHints, CatalogOffer, CatalogRefusal, CatalogSnapshot, ComparisonStatus, OfferKey,
    OfferKind, RejectionCounts, Resolution, SnapshotStatus, SyncTrigger, VideoCodec, refusal,
};
use scryer_application::{AppError, AppResult};

use super::{CatalogSourceStore, narrow_int, opt_narrow_int, opt_reason, unreadable};
use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime};

/// Every column of `ps_catalog_source_snapshots`, in the order
/// `snapshot_from_row` reads.
macro_rules! snapshot_columns {
    () => {
        "id, source_id, generation, trigger_source, status, failure_reason, url_revision,
        entries_read, entries_accepted, entries_rejected, rejections_json, duplicate_entries,
        bytes_read, key_fingerprint, comparison_status, comparison_run, comparison_cursor,
        comparison_policy_version, comparison_failure_reason, comparison_completed_at,
        owned_count, missing_count, version_differs_count, not_in_catalog_count,
        uncertain_count, offers_purged_at, started_at, completed_at, activated_at, superseded_at"
    };
}

/// The accepted entries of the source's active snapshot, served by
/// `ps_idx_catalog_snapshots_one_active`.
const ACTIVE_ENTRIES_SQL: &str = "SELECT entries_accepted FROM ps_catalog_source_snapshots
    WHERE source_id = {} AND status = 'active'";

/// The first page of the history, newest first, served by
/// `UNIQUE (source_id, generation)`.
pub(super) const HISTORY_SQL: &str = concat!(
    "SELECT ",
    snapshot_columns!(),
    " FROM ps_catalog_source_snapshots WHERE source_id = {}
      ORDER BY generation DESC LIMIT {}"
);

/// A later page of the history, before a generation.
pub(super) const HISTORY_BEFORE_SQL: &str = concat!(
    "SELECT ",
    snapshot_columns!(),
    " FROM ps_catalog_source_snapshots WHERE source_id = {} AND generation < {}
      ORDER BY generation DESC LIMIT {}"
);

/// The offer columns of a page, from the inner select `o`.
const PAGE_OFFER_COLUMNS: &str = "o.id AS id, o.snapshot_id AS snapshot_id,
    o.source_id AS source_id, o.ordinal AS ordinal, o.offer_key AS offer_key,
    o.key_version AS key_version, o.duplicate_ordinal AS duplicate_ordinal, o.kind AS kind,
    o.title_raw AS title_raw, o.title_normalized AS title_normalized, o.year AS year,
    o.season_number AS season_number, o.episode_number AS episode_number,
    o.group_title AS group_title, o.tvg_id AS tvg_id, o.tvg_name AS tvg_name,
    o.resolution AS resolution, o.video_codec AS video_codec,
    o.audio_hints_json AS audio_hints_json";

/// The same columns inside the inner select.
const OFFER_COLUMNS: &str = "id, snapshot_id, source_id, ordinal, offer_key, key_version,
    duplicate_ordinal, kind, title_raw, title_normalized, year, season_number, episode_number,
    group_title, tvg_id, tvg_name, resolution, video_codec, audio_hints_json";

/// Which titles a page keeps.
enum TitleFilter {
    /// Every title.
    All,
    /// Titles from `lower` up to, not including, `upper` (none when no
    /// string is above the prefix's range).
    Range {
        lower: String,
        upper: Option<String>,
    },
    /// No title: a prefix no stored title can start with.
    Nothing,
}

impl TitleFilter {
    fn of(prefix: Option<&str>) -> Self {
        match prefix {
            None | Some("") => Self::All,
            Some(prefix)
                if has_forbidden_control(prefix)
                    || prefix.chars().take(MAX_TITLE_CHARS + 1).count() > MAX_TITLE_CHARS =>
            {
                Self::Nothing
            }
            Some(prefix) => Self::Range {
                lower: prefix.to_owned(),
                upper: prefix_upper_bound(prefix),
            },
        }
    }
}

/// The least string above every string that starts with `prefix`, in code
/// point order (byte order of UTF-8, the order of SQLite's `BINARY` and
/// PostgreSQL's `"C"` collation): the prefix with its last character
/// incremented, carrying past the last code point and the surrogates.
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        let mut code = u32::from(last).saturating_add(1);
        if (0xD800..=0xDFFF).contains(&code) {
            code = 0xE000;
        }
        if let Some(next) = char::from_u32(code) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

/// One statement that reads the active snapshot's state (its generation,
/// counts and comparison status, round and completion) and up to
/// `fetch` of its offers, by `(title_normalized, id)`, through
/// `ps_idx_catalog_offers_title`. A source without an active snapshot, or a
/// cursor whose snapshot is no longer active, reads no row; an active
/// snapshot without offers on the page reads one row whose offer columns
/// are null.
pub(super) fn offer_page_statement(
    request: &OfferPageRequest,
    fetch: i64,
) -> (String, Vec<SqlArg>) {
    let mut args = Vec::new();
    let mut inner = format!("SELECT {OFFER_COLUMNS} FROM ps_catalog_offers WHERE snapshot_id = ");
    match &request.after {
        Some(cursor) => {
            inner.push_str("{}");
            args.push(SqlArg::Text(cursor.snapshot_id.clone()));
        }
        None => {
            inner.push_str(
                "(SELECT id FROM ps_catalog_source_snapshots
                   WHERE source_id = {} AND status = 'active')",
            );
            args.push(SqlArg::Text(request.source_id.clone()));
        }
    }
    // One lower bound, the higher of the cursor and the prefix, so the
    // index starts exactly there. A cursor at or past the prefix's lower
    // bound implies it; a cursor below it is implied by it. Titles compare
    // by bytes on both engines (BINARY and "C"), as Rust compares strings.
    let filter = TitleFilter::of(request.title_prefix.as_deref());
    let cursor = request.after.as_ref().filter(|cursor| match &filter {
        TitleFilter::Range { lower, .. } => cursor.title_normalized.as_str() >= lower.as_str(),
        TitleFilter::All | TitleFilter::Nothing => true,
    });
    if let Some(cursor) = cursor {
        // A row value, so the index starts right after the cursor even
        // among many equal titles.
        inner.push_str(" AND (title_normalized, id) > ({}, {})");
        args.push(SqlArg::Text(cursor.title_normalized.clone()));
        args.push(SqlArg::Text(cursor.offer_id.clone()));
    }
    match filter {
        TitleFilter::All => {}
        TitleFilter::Nothing => inner.push_str(" AND 1 = 0"),
        TitleFilter::Range { lower, upper } => {
            if cursor.is_none() {
                inner.push_str(" AND title_normalized >= {}");
                args.push(SqlArg::Text(lower));
            }
            if let Some(upper) = upper {
                inner.push_str(" AND title_normalized < {}");
                args.push(SqlArg::Text(upper));
            }
        }
    }
    inner.push_str(" ORDER BY title_normalized, id LIMIT {}");
    args.push(SqlArg::I64(fetch));

    let mut sql = format!(
        "SELECT s.id AS state_id, s.generation AS state_generation,
                s.entries_accepted AS state_entries_accepted,
                s.activated_at AS state_activated_at,
                s.comparison_status AS state_comparison_status,
                s.comparison_run AS state_comparison_run,
                s.comparison_completed_at AS state_comparison_completed_at, {PAGE_OFFER_COLUMNS}
           FROM ps_catalog_source_snapshots s
           LEFT JOIN ({inner}) o ON o.snapshot_id = s.id
          WHERE s.source_id = {{}} AND s.status = 'active'"
    );
    args.push(SqlArg::Text(request.source_id.clone()));
    if let Some(cursor) = &request.after {
        sql.push_str(" AND s.id = {}");
        args.push(SqlArg::Text(cursor.snapshot_id.clone()));
    }
    sql.push_str(" ORDER BY o.title_normalized, o.id");
    (sql, args)
}

fn snapshot_from_row(row: &SqlRow) -> AppResult<CatalogSnapshot> {
    let trigger = SyncTrigger::parse(&row.text("trigger_source")?)
        .ok_or_else(|| unreadable("trigger_source"))?;
    let status = SnapshotStatus::parse(&row.text("status")?).ok_or_else(|| unreadable("status"))?;
    let comparison_status = ComparisonStatus::parse(&row.text("comparison_status")?)
        .ok_or_else(|| unreadable("comparison_status"))?;
    let rejections = RejectionCounts::parse_json(&row.text("rejections_json")?)
        .map_err(|_| unreadable("rejections_json"))?;
    Ok(CatalogSnapshot {
        id: row.text("id")?,
        source_id: row.text("source_id")?,
        generation: row.i64("generation")?,
        trigger,
        status,
        failure_reason: opt_reason(row, "failure_reason")?,
        url_revision: row.i64("url_revision")?,
        entries_read: row.i64("entries_read")?,
        entries_accepted: row.i64("entries_accepted")?,
        entries_rejected: row.i64("entries_rejected")?,
        rejections,
        duplicate_entries: row.i64("duplicate_entries")?,
        bytes_read: row.i64("bytes_read")?,
        key_fingerprint: row.opt_text("key_fingerprint")?,
        comparison_status,
        comparison_run: row.i64("comparison_run")?,
        comparison_cursor: row.i64("comparison_cursor")?,
        comparison_policy_version: row.opt_text("comparison_policy_version")?,
        comparison_failure_reason: opt_reason(row, "comparison_failure_reason")?,
        comparison_completed_at: row.opt_timestamp("comparison_completed_at")?,
        owned_count: row.i64("owned_count")?,
        missing_count: row.i64("missing_count")?,
        version_differs_count: row.i64("version_differs_count")?,
        not_in_catalog_count: row.i64("not_in_catalog_count")?,
        uncertain_count: row.i64("uncertain_count")?,
        offers_purged_at: row.opt_timestamp("offers_purged_at")?,
        started_at: row.timestamp("started_at")?,
        completed_at: row.opt_timestamp("completed_at")?,
        activated_at: row.opt_timestamp("activated_at")?,
        superseded_at: row.opt_timestamp("superseded_at")?,
    })
}

fn offer_from_row(row: &SqlRow) -> AppResult<CatalogOffer> {
    let offer_key =
        OfferKey::parse(&row.text("offer_key")?).map_err(|_| unreadable("offer_key"))?;
    let kind = OfferKind::parse(&row.text("kind")?).ok_or_else(|| unreadable("kind"))?;
    let resolution = row
        .opt_text("resolution")?
        .map(|value| Resolution::parse(&value).ok_or_else(|| unreadable("resolution")))
        .transpose()?;
    let video_codec = row
        .opt_text("video_codec")?
        .map(|value| VideoCodec::parse(&value).ok_or_else(|| unreadable("video_codec")))
        .transpose()?;
    let audio_hints = AudioHints::parse_json(&row.text("audio_hints_json")?)
        .map_err(|_| unreadable("audio_hints_json"))?;
    Ok(CatalogOffer {
        id: row.text("id")?,
        snapshot_id: row.text("snapshot_id")?,
        source_id: row.text("source_id")?,
        ordinal: narrow_int(row, "ordinal")?,
        offer_key,
        key_version: narrow_int(row, "key_version")?,
        duplicate_ordinal: narrow_int(row, "duplicate_ordinal")?,
        kind,
        title_raw: row.text("title_raw")?,
        title_normalized: row.text("title_normalized")?,
        year: opt_narrow_int(row, "year")?,
        season_number: opt_narrow_int(row, "season_number")?,
        episode_number: opt_narrow_int(row, "episode_number")?,
        group_title: row.opt_text("group_title")?,
        tvg_id: row.opt_text("tvg_id")?,
        tvg_name: row.opt_text("tvg_name")?,
        resolution,
        video_codec,
        audio_hints,
    })
}

#[async_trait]
impl CatalogSourceReadRepository for CatalogSourceStore {
    async fn active_entries_accepted(&self, source_id: &str) -> AppResult<Option<i64>> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            ACTIVE_ENTRIES_SQL,
            &[SqlArg::Text(source_id.to_owned())],
        )
        .await?;
        row.map(|row| row.i64("entries_accepted")).transpose()
    }

    async fn snapshot_history(
        &self,
        source_id: &str,
        before_generation: Option<i64>,
        limit: Option<i64>,
    ) -> AppResult<Vec<CatalogSnapshot>> {
        let limit = SNAPSHOT_PAGE.clamp(limit);
        let source_id = SqlArg::Text(source_id.to_owned());
        let rows = match before_generation {
            Some(before) => {
                SqlRuntime::fetch_all(
                    self.datastore.read_exec(),
                    HISTORY_BEFORE_SQL,
                    &[source_id, SqlArg::I64(before), SqlArg::I64(limit)],
                )
                .await?
            }
            None => {
                SqlRuntime::fetch_all(
                    self.datastore.read_exec(),
                    HISTORY_SQL,
                    &[source_id, SqlArg::I64(limit)],
                )
                .await?
            }
        };
        rows.iter().map(snapshot_from_row).collect()
    }

    async fn active_offer_page(&self, request: OfferPageRequest) -> AppResult<OfferPage> {
        let limit = OFFER_PAGE.clamp(request.limit);
        let page_size = usize::try_from(limit)
            .map_err(|_| AppError::Repository("catalog sources: page size".to_owned()))?;
        // One row more than the page tells whether another page follows.
        let (sql, args) = offer_page_statement(&request, limit.saturating_add(1));
        let rows = SqlRuntime::fetch_all(self.datastore.read_exec(), &sql, &args).await?;
        let Some(first) = rows.first() else {
            if request.after.is_some() {
                return Err(CatalogRefusal::new(refusal::PAGE_CURSOR_STALE).into_app_error());
            }
            return Ok(OfferPage {
                snapshot: None,
                offers: Vec::new(),
                next: None,
            });
        };
        let snapshot = ActiveSnapshotState {
            snapshot_id: first.text("state_id")?,
            generation: first.i64("state_generation")?,
            entries_accepted: first.i64("state_entries_accepted")?,
            activated_at: first.opt_timestamp("state_activated_at")?,
            comparison_status: ComparisonStatus::parse(&first.text("state_comparison_status")?)
                .ok_or_else(|| unreadable("comparison_status"))?,
            comparison_run: first.i64("state_comparison_run")?,
            comparison_completed_at: first.opt_timestamp("state_comparison_completed_at")?,
        };
        let mut offers = Vec::with_capacity(rows.len().min(page_size));
        let mut more = false;
        for row in &rows {
            if row.opt_text("id")?.is_none() {
                continue;
            }
            if offers.len() == page_size {
                more = true;
                break;
            }
            offers.push(offer_from_row(row)?);
        }
        let next = if more {
            offers.last().map(|offer| OfferPageCursor {
                snapshot_id: snapshot.snapshot_id.clone(),
                title_normalized: offer.title_normalized.clone(),
                offer_id: offer.id.clone(),
            })
        } else {
            None
        };
        Ok(OfferPage {
            snapshot: Some(snapshot),
            offers,
            next,
        })
    }
}
