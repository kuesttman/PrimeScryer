//! Bounded editorial inventory of copies already in the catalog.

use scryer_application::missing_inventory::{
    Improvement, ImprovementKey, ImprovementQuery, ImprovementReason,
};

use super::*;

// The file's catalog edition may include multiple markers. Exclude a special
// edition from bitrate suggestions even when it carries a low-quality tag.
// Older uncensored releases may keep that marker only in their release name.
const ORDINARY_EDITION: &str = "LOWER(COALESCE(mf.edition, '')) NOT LIKE '%uncut%'
    AND LOWER(COALESCE(mf.edition, '')) NOT LIKE '%uncensored%'
    AND LOWER(COALESCE(mf.grabbed_release_title, '')) NOT LIKE '%uncensored%'
    AND LOWER(COALESCE(mf.scene_name, '')) NOT LIKE '%uncensored%'
    AND LOWER(COALESCE(mf.original_file_path, '')) NOT LIKE '%uncensored%'
    AND LOWER(mf.file_path) NOT LIKE '%uncensored%'
    AND LOWER(COALESCE(mf.edition, '')) NOT LIKE '%extended%'
    AND LOWER(REPLACE(REPLACE(REPLACE(COALESCE(mf.edition, ''), '''', ''), '’', ''), ' ', ''))
        NOT LIKE '%directorscut%'
    AND LOWER(COALESCE(mf.edition, '')) NOT LIKE '%remaster%'";

const EPISODE_KEY: &str = "COALESCE(e.id, '')";

enum PageBand<'a> {
    First,
    ResumeLibrary(&'a ImprovementKey),
    LaterLibraries(&'a str),
}

fn file_exists(inventory: &InventorySql, condition: &str) -> String {
    let live = &inventory.live_media_file;
    let per_row = inventory.per_row;
    // Start at the indexed title or episode, respectively. Walking a title's
    // files for every episode would repeatedly scan a whole series.
    format!(
        "EXISTS (
            SELECT 1 FROM media_files mf
             WHERE t.facet = 'movie' AND {movie_file} AND ({condition})
            UNION ALL
            SELECT 1 FROM file_episode_map link
            CROSS JOIN media_files mf
             WHERE e.id IS NOT NULL AND link.episode_id = e.id
               AND mf.id = link.file_id AND mf.title_id = t.id AND {live} AND ({condition})
            {per_row}
        )",
        movie_file = inventory.movie_file
    )
}

fn tagged(tag_id: &str, per_row: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM ps_file_tag_assignments tag
                  WHERE tag.file_id = mf.id AND tag.tag_id = '{tag_id}' {per_row})"
    )
}

fn confirmed_cut(per_row: &str) -> String {
    format!(
        "EXISTS (SELECT 1 FROM ps_missing_movie_file_reviews r
                  WHERE r.title_id = mf.title_id AND r.file_id = mf.id
                    AND r.reason = 'CUT_CONFIRMED' AND {MOVIE_REVIEW_SIZE_MATCHES} {per_row})"
    )
}

fn statement(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    page: Option<(PageBand<'_>, i64)>,
) -> (String, Vec<SqlArg>) {
    let inventory = InventorySql::new(datastore);
    let collation = inventory.collation;
    let per_row = inventory.per_row;
    let (prefs, titles) = match datastore {
        StoreDatastore::Sqlite { .. } => (
            "SELECT key AS library_id, value AS profile_slot FROM json_each({})",
            "titles t INDEXED BY idx_titles_library_catalog_order_asc",
        ),
        StoreDatastore::Postgres { .. } => (
            "SELECT key AS library_id, value AS profile_slot FROM jsonb_each_text({})",
            "titles t",
        ),
    };
    let preferences: serde_json::Map<String, serde_json::Value> = query
        .medium_profiles
        .iter()
        .map(|(library, slot)| (library.clone(), serde_json::json!(slot.as_str())))
        .collect();
    let mut args = vec![SqlArg::Json(preferences.into())];
    let (library_scope, library_arg) = match &page {
        Some((PageBand::ResumeLibrary(after), _)) => (
            "t.library_id = {}".to_string(),
            SqlArg::Text(after.title.library_id.clone()),
        ),
        _ => id_scope(datastore, "t.library_id", query.library_ids),
    };
    args.push(library_arg);
    let mut scope =
        format!("{ACTIVE} AND {library_scope} AND (t.facet = 'movie' OR e.id IS NOT NULL)");
    add_facet(&mut scope, &mut args, query.filter, datastore);

    let cut = confirmed_cut(per_row);
    let low = file_exists(
        &inventory,
        &format!(
            "{} AND {ORDINARY_EDITION}",
            tagged("system:low_quality", per_row)
        ),
    );
    let cut_confirmed = format!("t.facet = 'movie' AND {}", file_exists(&inventory, &cut));
    let medium_present = file_exists(
        &inventory,
        &format!("mf.profile_slot = medium.profile_slot AND (e.id IS NOT NULL OR NOT {cut})"),
    );
    let medium_configured = "medium.profile_slot IS NOT NULL AND choice.enabled IS NOT FALSE";
    let missing_tag = file_exists(&inventory, &tagged("system:missing_medium", per_row));
    let holds_file = file_exists(&inventory, "TRUE");
    let missing_medium = format!(
        "CASE WHEN {medium_configured} THEN NOT {medium_present} AND {holds_file}
              WHEN medium.profile_slot IS NULL THEN {missing_tag}
              ELSE FALSE END"
    );

    let matches = match query.reason {
        Some(ImprovementReason::LowQuality) => low.clone(),
        Some(ImprovementReason::MissingMedium) => missing_medium.clone(),
        Some(ImprovementReason::CutConfirmed) => cut_confirmed.clone(),
        None => format!("({low}) OR ({missing_medium}) OR ({cut_confirmed})"),
    };
    let mut tail = String::new();
    if let Some((band, limit)) = &page {
        match band {
            PageBand::First => {}
            PageBand::ResumeLibrary(after) => {
                let title = &after.title;
                // Keep equality on library and a range on the first sort
                // key, even when the full tuple includes a nullable year.
                scope.push_str(&format!(
                    " AND t.catalog_sort_key COLLATE {collation} >= {{}}
                      AND (t.catalog_sort_key COLLATE {collation},
                           t.catalog_name_tie_key COLLATE {collation}, {YEAR_NULL},
                           COALESCE(t.year, 0), t.id COLLATE {collation},
                           {EPISODE_KEY} COLLATE {collation}) > ({{}}, {{}}, {{}}, {{}}, {{}}, {{}})"
                ));
                args.extend([
                    SqlArg::Text(title.sort_key.clone()),
                    SqlArg::Text(title.sort_key.clone()),
                    SqlArg::Text(title.tie_key.clone()),
                    SqlArg::I32(i32::from(title.year.is_none())),
                    SqlArg::I32(title.year.unwrap_or_default()),
                    SqlArg::Text(title.id.clone()),
                    SqlArg::Text(after.episode_id.clone()),
                ]);
            }
            PageBand::LaterLibraries(library_id) => {
                scope.push_str(" AND t.library_id > {}");
                args.push(SqlArg::Text((*library_id).to_string()));
            }
        }
        let order = title_order(&inventory, true);
        tail = format!("ORDER BY {order}, {EPISODE_KEY} COLLATE {collation} LIMIT {{}}");
        args.push(SqlArg::I64(*limit));
    }
    let select = if page.is_none() {
        "COUNT(*) AS total".to_string()
    } else {
        let mut select = format!(
            "t.id, t.name, t.year, t.facet, t.library_id, t.catalog_sort_key, t.catalog_name_tie_key,
             FALSE AS high_priority, {EPISODE_KEY} AS episode_id,
             e.season_number, e.episode_number, COALESCE(e.title, e.episode_label) AS episode_name"
        );
        if query.selection.reasons {
            select.push_str(&format!(
                ", ({low}) AS low_quality, ({missing_medium}) AS missing_medium,
                   ({cut_confirmed}) AS cut_confirmed"
            ));
        }
        if query.selection.medium_present {
            select.push_str(&format!(
                ", CASE WHEN {medium_configured} THEN {medium_present} END AS medium_present"
            ));
        }
        select
    };
    let sql = format!(
        "WITH preferences AS ({prefs})
         SELECT {select}
         FROM {titles}
         LEFT JOIN episodes e ON t.facet <> 'movie' AND e.title_id = t.id
         LEFT JOIN preferences pref ON pref.library_id = t.library_id
         LEFT JOIN library_quality_profile_slots medium
                ON medium.library_id = t.library_id AND medium.profile_slot = pref.profile_slot
         LEFT JOIN title_quality_profile_slots choice
                ON choice.title_id = t.id AND choice.profile_slot = medium.profile_slot
         WHERE {scope} AND ({matches})
         {tail}"
    );
    (sql, args)
}

pub(crate) async fn list(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
) -> AppResult<(Vec<Improvement>, Option<i64>)> {
    if query.library_ids.is_empty() || query.filter.facets.is_empty() {
        return Ok((Vec::new(), query.selection.total.then_some(0)));
    }
    let items = if !query.selection.page {
        Vec::new()
    } else if let Some(after) = &query.window.after {
        // Cursor keys are client input. Only resume a library in the
        // authorized scope, then fill the page from later libraries.
        let library = &after.title.library_id;
        let mut items = Vec::new();
        if query.library_ids.binary_search(library).is_ok() {
            items = read_page(
                datastore,
                query,
                PageBand::ResumeLibrary(after),
                query.window.limit,
            )
            .await?;
        }
        let remaining = query.window.limit - items.len() as i64;
        if remaining > 0 && query.library_ids != std::slice::from_ref(library) {
            items.extend(
                read_page(
                    datastore,
                    query,
                    PageBand::LaterLibraries(library),
                    remaining,
                )
                .await?,
            );
        }
        items
    } else {
        read_page(datastore, query, PageBand::First, query.window.limit).await?
    };
    let total = if query.selection.total {
        let (sql, args) = statement(datastore, query, None);
        let row = SqlRuntime::fetch_optional(datastore.read_exec(), &sql, &args)
            .await?
            .ok_or_else(|| AppError::Repository("library improvement count is missing".into()))?;
        Some(row.i64("total")?)
    } else {
        None
    };
    Ok((items, total))
}

async fn read_page(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    band: PageBand<'_>,
    limit: i64,
) -> AppResult<Vec<Improvement>> {
    let (sql, args) = statement(datastore, query, Some((band, limit)));
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| decode(row, query))
        .collect()
}

fn decode(row: &SqlRow, query: &ImprovementQuery<'_>) -> AppResult<Improvement> {
    let mut reasons = Vec::new();
    if query.selection.reasons {
        for (column, reason) in [
            ("low_quality", ImprovementReason::LowQuality),
            ("missing_medium", ImprovementReason::MissingMedium),
            ("cut_confirmed", ImprovementReason::CutConfirmed),
        ] {
            if row.bool(column)? {
                reasons.push(reason);
            }
        }
    }
    Ok(Improvement {
        key: ImprovementKey {
            title: title_key(row)?,
            episode_id: row.text("episode_id")?,
        },
        name: row.text("name")?,
        facet: MediaFacet::parse(&row.text("facet")?)
            .ok_or_else(|| AppError::Repository("invalid inventory facet".into()))?,
        season_number: row.opt_text("season_number")?,
        episode_number: row.opt_text("episode_number")?,
        episode_name: row.opt_text("episode_name")?,
        reasons,
        medium_present: if query.selection.medium_present {
            row.opt_bool("medium_present")?
        } else {
            None
        },
    })
}
