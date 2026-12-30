//! Catalog source reads, for users who manage catalog settings. A source's
//! URL is never returned. Comparison and decision pages go through the
//! comparison service, which checks ids, page sizes and cursors with codes;
//! their cursors are opaque to clients.

use async_graphql::{Context, ID, Object, Result as GqlResult};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, SecondsFormat, Utc};
use scryer_application::catalog_sources::CatalogRefusal;
use scryer_application::catalog_sources::comparison_ports::{
    ComparisonCursor, ComparisonFields, ComparisonPage, DecisionFields, DecisionPageCursor,
};
use scryer_application::catalog_sources::domain::{SNAPSHOT_PAGE, SOURCE_PAGE};
use scryer_application::catalog_sources::{OfferKey, refusal};
use scryer_domain::AppPermission;
use scryer_interface_core::{app_from_ctx, require_app_permission, to_gql_error};
use scryer_interface_media::types::{
    CatalogComparisonPagePayload, CatalogMatchVerdictValue, CatalogOfferDecisionPagePayload,
    CatalogOfferDecisionPayload, CatalogSnapshotPagePayload, CatalogSnapshotPayload,
    CatalogSourceAccountPayload, CatalogSourceComparisonPayload, CatalogSourcePagePayload,
    CatalogSourcePayload,
};

/// The generation a snapshot page cursor names, or
/// `CATALOG_SOURCE_PAGE_CURSOR_INVALID`.
fn snapshot_cursor(cursor: Option<String>) -> GqlResult<Option<i64>> {
    cursor
        .map(|cursor| {
            cursor.parse::<i64>().map_err(|_| {
                to_gql_error(CatalogRefusal::new(refusal::PAGE_CURSOR_INVALID).into_app_error())
            })
        })
        .transpose()
}

fn cursor_invalid() -> async_graphql::Error {
    to_gql_error(CatalogRefusal::new(refusal::PAGE_CURSOR_INVALID).into_app_error())
}

/// The text a cursor carries, or `CATALOG_SOURCE_PAGE_CURSOR_INVALID`.
fn cursor_text(cursor: &str) -> GqlResult<String> {
    URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(cursor_invalid)
}

/// The opaque form of a comparison cursor: the round, the snapshot and offer
/// ids (which hold no `.`), then the sort key.
fn encode_comparison_cursor(cursor: &ComparisonCursor) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}.{}.{}.{}",
        cursor.comparison_run, cursor.snapshot_id, cursor.offer_id, cursor.sort_key
    ))
}

/// The comparison cursor a client sent back, or
/// `CATALOG_SOURCE_PAGE_CURSOR_INVALID`. The service checks each part's
/// domain, and the store whether the cursor is still current.
fn comparison_cursor(cursor: Option<String>) -> GqlResult<Option<ComparisonCursor>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let text = cursor_text(&cursor)?;
    let mut parts = text.splitn(4, '.');
    let (Some(run), Some(snapshot_id), Some(offer_id), Some(sort_key)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(cursor_invalid());
    };
    Ok(Some(ComparisonCursor {
        snapshot_id: snapshot_id.to_owned(),
        comparison_run: run.parse::<i64>().map_err(|_| cursor_invalid())?,
        sort_key: sort_key.to_owned(),
        offer_id: offer_id.to_owned(),
    }))
}

/// The opaque form of a decision cursor: the source id (no `.`), the key
/// (hex, no `.`), then the decision time.
fn encode_decision_cursor(source_id: &str, cursor: &DecisionPageCursor) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{source_id}.{}.{}",
        cursor.offer_key.as_str(),
        cursor
            .decided_at
            .to_rfc3339_opts(SecondsFormat::AutoSi, true)
    ))
}

/// The decision cursor a client sent back for `source_id`, or
/// `CATALOG_SOURCE_PAGE_CURSOR_INVALID`, also for a cursor of another
/// source.
fn decision_cursor(
    source_id: &str,
    cursor: Option<String>,
) -> GqlResult<Option<DecisionPageCursor>> {
    let Some(cursor) = cursor else {
        return Ok(None);
    };
    let text = cursor_text(&cursor)?;
    let mut parts = text.splitn(3, '.');
    let (Some(cursor_source), Some(key), Some(decided_at)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return Err(cursor_invalid());
    };
    if cursor_source != source_id {
        return Err(cursor_invalid());
    }
    Ok(Some(DecisionPageCursor {
        decided_at: DateTime::parse_from_rfc3339(decided_at)
            .map_err(|_| cursor_invalid())?
            .with_timezone(&Utc),
        offer_key: OfferKey::parse(key).map_err(|_| cursor_invalid())?,
    }))
}

/// The optional row parts a comparison page query selects.
fn comparison_fields(ctx: &Context<'_>) -> ComparisonFields {
    ComparisonFields {
        candidates: ctx.look_ahead().field("items").field("candidates").exists(),
    }
}

/// The payload of a page, with item payloads only when `items` is selected.
fn comparison_page(ctx: &Context<'_>, mut page: ComparisonPage) -> CatalogComparisonPagePayload {
    let next_cursor = page.next.as_ref().map(encode_comparison_cursor);
    if !ctx.look_ahead().field("items").exists() {
        page.rows.clear();
    }
    CatalogComparisonPagePayload::from_domain(page, next_cursor)
}

/// Whether a page of `len` rows filled the size it was asked for.
fn page_is_full(len: usize, size: i64) -> bool {
    i64::try_from(len).is_ok_and(|len| len >= size)
}

/// Catalog source reads.
#[derive(Default)]
pub struct CatalogSourceQueries;

#[Object]
impl CatalogSourceQueries {
    /// Catalog sources by name. Archived sources are left out unless asked for.
    async fn catalog_sources(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Page size from 1 through 100; defaults to 100.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
        #[graphql(desc = "Whether archived sources are listed; defaults to false.")]
        include_archived: Option<bool>,
    ) -> GqlResult<CatalogSourcePagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let Some(runtime) = app.catalog_sources() else {
            return Ok(CatalogSourcePagePayload {
                items: Vec::new(),
                next_cursor: None,
                comparisons: Vec::new(),
            });
        };
        let limit = limit.map(i64::from);
        let sources = runtime
            .sources
            .list(cursor, limit, include_archived.unwrap_or(false))
            .await
            .map_err(to_gql_error)?;
        let full = page_is_full(sources.len(), SOURCE_PAGE.clamp(limit));
        let next_cursor = sources
            .last()
            .filter(|_| full)
            .map(|source| source.name.as_str().to_owned());
        // One read for the whole page, and only for a query that selects it.
        let comparisons = if ctx.look_ahead().field("comparisons").exists() {
            let source_ids = sources
                .iter()
                .map(|source| source.id.clone())
                .collect::<Vec<_>>();
            runtime
                .comparison
                .states(&source_ids)
                .await
                .map_err(to_gql_error)?
                .into_iter()
                .map(CatalogSourceComparisonPayload::from_domain)
                .collect()
        } else {
            Vec::new()
        };
        let mut accounts = std::collections::HashMap::<_, Vec<_>>::new();
        let accounts_field = ctx.look_ahead().field("items").field("accounts");
        if accounts_field.exists() {
            let ids = sources
                .iter()
                .map(|source| source.id.clone())
                .collect::<Vec<_>>();
            let mut status = if accounts_field.field("transferStatus").exists() {
                app.catalog_account_transfer_status(&ids)
            } else {
                Default::default()
            };
            for account in runtime.sources.accounts(&ids).await.map_err(to_gql_error)? {
                let transfer_status = status.remove(&account.id).unwrap_or_default();
                let source_id = account.source_id.clone();
                let mut payload = CatalogSourceAccountPayload::from(account);
                payload.transfer_status = transfer_status.into();
                accounts.entry(source_id).or_default().push(payload);
            }
        }
        Ok(CatalogSourcePagePayload {
            items: sources
                .into_iter()
                .map(|source| {
                    let selected = accounts.remove(&source.id).unwrap_or_default();
                    let mut payload = CatalogSourcePayload::from_domain(source);
                    payload.accounts = selected;
                    payload
                })
                .collect(),
            next_cursor,
            comparisons,
        })
    }

    /// One catalog source, archived or not.
    async fn catalog_source(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] id: ID,
    ) -> GqlResult<CatalogSourcePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let source = runtime
            .sources
            .get(id.as_str())
            .await
            .map_err(to_gql_error)?;
        let accounts_field = ctx.look_ahead().field("accounts");
        let accounts = if accounts_field.exists() {
            let ids = std::slice::from_ref(&source.id);
            let mut status = if accounts_field.field("transferStatus").exists() {
                app.catalog_account_transfer_status(ids)
            } else {
                Default::default()
            };
            runtime
                .sources
                .accounts(ids)
                .await
                .map_err(to_gql_error)?
                .into_iter()
                .map(|account| {
                    let transfer_status = status.remove(&account.id).unwrap_or_default();
                    let mut payload = CatalogSourceAccountPayload::from(account);
                    payload.transfer_status = transfer_status.into();
                    payload
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut payload = CatalogSourcePayload::from_domain(source);
        payload.accounts = accounts;
        Ok(payload)
    }

    /// A catalog source's snapshots, newest first.
    async fn catalog_source_snapshots(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Page size from 1 through 100; defaults to 20.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogSnapshotPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        let limit = limit.map(i64::from);
        let before_generation = snapshot_cursor(cursor)?;
        let snapshots = runtime
            .sources
            .snapshots(source_id.as_str(), before_generation, limit)
            .await
            .map_err(to_gql_error)?;
        let full = page_is_full(snapshots.len(), SNAPSHOT_PAGE.clamp(limit));
        let next_cursor = snapshots
            .last()
            .filter(|_| full)
            .map(|snapshot| snapshot.generation.to_string());
        Ok(CatalogSnapshotPagePayload {
            items: snapshots
                .into_iter()
                .map(CatalogSnapshotPayload::from_domain)
                .collect(),
            next_cursor,
        })
    }

    /// A catalog source's review queue: uncertain offers of its active
    /// snapshot with no decision on their key, by title.
    async fn catalog_review_queue(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Page size from 1 through 200; defaults to 100.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogComparisonPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        // A malformed id is refused as such before the cursor is read.
        runtime
            .comparison
            .check_source_id(source_id.as_str())
            .map_err(to_gql_error)?;
        let after = comparison_cursor(cursor)?;
        let page = runtime
            .comparison
            .review_queue(
                source_id.as_str(),
                after,
                limit.map(i64::from),
                comparison_fields(ctx),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(comparison_page(ctx, page))
    }

    /// The offers of a catalog source's active snapshot with one verdict, by
    /// title.
    async fn catalog_comparison_page(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "The verdict to list.")] verdict: CatalogMatchVerdictValue,
        #[graphql(desc = "Page size from 1 through 200; defaults to 100.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogComparisonPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        // A malformed id is refused as such before the cursor is read.
        runtime
            .comparison
            .check_source_id(source_id.as_str())
            .map_err(to_gql_error)?;
        let after = comparison_cursor(cursor)?;
        let page = runtime
            .comparison
            .verdict_page(
                source_id.as_str(),
                verdict.into_domain(),
                after,
                limit.map(i64::from),
                comparison_fields(ctx),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(comparison_page(ctx, page))
    }

    /// A catalog source's dry-run acquisition plan: missing and better
    /// offers, by title, only once the comparison is complete. Offers whose
    /// target is in a facet turned off for the instance never appear.
    /// Nothing is downloaded.
    async fn catalog_acquisition_plan(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Page size from 1 through 200; defaults to 100.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogComparisonPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        // A malformed id is refused as such before the cursor is read.
        runtime
            .comparison
            .check_source_id(source_id.as_str())
            .map_err(to_gql_error)?;
        let after = comparison_cursor(cursor)?;
        // Reads the instance's disabled facets once for the request, after
        // the id, cursor and page size are checked.
        let page = app
            .catalog_acquisition_plan(
                source_id.as_str(),
                after,
                limit.map(i64::from),
                comparison_fields(ctx),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(comparison_page(ctx, page))
    }

    /// A catalog source's decisions, newest first.
    async fn catalog_offer_decisions(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "ID of the source.")] source_id: ID,
        #[graphql(desc = "Page size from 1 through 100; defaults to 50.")] limit: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] cursor: Option<String>,
    ) -> GqlResult<CatalogOfferDecisionPagePayload> {
        require_app_permission(ctx, AppPermission::ManageCatalogSettings).await?;
        let app = app_from_ctx(ctx)?;
        let runtime = app.catalog_source_runtime().map_err(to_gql_error)?;
        // A malformed id is refused as such before the cursor is read.
        runtime
            .comparison
            .check_source_id(source_id.as_str())
            .map_err(to_gql_error)?;
        let after = decision_cursor(source_id.as_str(), cursor)?;
        // Without `items`, the store reads only what the cursor needs.
        let with_items = ctx.look_ahead().field("items").exists();
        let fields = if with_items {
            DecisionFields::ALL
        } else {
            DecisionFields::CURSOR
        };
        let page = runtime
            .comparison
            .decisions(source_id.as_str(), after, limit.map(i64::from), fields)
            .await
            .map_err(to_gql_error)?;
        let next_cursor = page
            .next
            .as_ref()
            .map(|next| encode_decision_cursor(source_id.as_str(), next));
        let items = page
            .decisions
            .into_iter()
            .map(CatalogOfferDecisionPayload::from_domain)
            .collect();
        Ok(CatalogOfferDecisionPagePayload { next_cursor, items })
    }
}
