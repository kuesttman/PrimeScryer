//! Bounded editorial inventory of copies already in the catalog.

use scryer_application::missing_inventory::{
    Improvement, ImprovementKey, ImprovementQuery, ImprovementReason,
};

use super::*;

#[cfg(test)]
#[path = "missing_inventory_improvements_tests.rs"]
mod tests;

const LOW_TAG: &str = "system:low_quality";
const MEDIUM_TAG: &str = "system:missing_medium";

// Older catalog rows can carry the uncensored marker only in a release name
// or path. Keep field boundaries when looking for the compound marker.
const EDITION_NAMES: &str = "LOWER(COALESCE(mf.edition, '') || '|' ||
    COALESCE(mf.grabbed_release_title, '') || '|' || COALESCE(mf.scene_name, '') || '|' ||
    COALESCE(mf.original_file_path, '') || '|' || mf.file_path)";
const EDITION_ONLY: &str = "LOWER(COALESCE(mf.edition, '')) NOT LIKE '%uncut%'
    AND LOWER(COALESCE(mf.edition, '')) NOT LIKE '%extended%'
    AND LOWER(REPLACE(REPLACE(REPLACE(COALESCE(mf.edition, ''), '''', ''), '’', ''), ' ', ''))
        NOT LIKE '%directorscut%'
    AND LOWER(COALESCE(mf.edition, '')) NOT LIKE '%remaster%'";

fn ordinary_edition() -> String {
    format!(
        "{EDITION_ONLY} AND {EDITION_NAMES} NOT LIKE '%uncensored%'
         AND CASE WHEN {EDITION_NAMES} LIKE '%sem%censura%' THEN
            REPLACE(REPLACE(REPLACE(REPLACE({EDITION_NAMES}, ' ', ''), '.', ''), '-', ''), '_', '')
                NOT LIKE '%semcensura%'
         ELSE TRUE END"
    )
}

#[derive(Clone, Copy)]
enum PageBand<'a> {
    First,
    ResumeLibrary(&'a ImprovementKey),
    LaterLibraries(&'a str),
}

fn reason_column(reason: ImprovementReason) -> &'static str {
    match reason {
        ImprovementReason::LowQuality => "low_quality",
        ImprovementReason::MissingMedium => "missing_medium",
        ImprovementReason::CutConfirmed => "cut_confirmed",
    }
}

const LINK_FILES: &str =
    "LEFT JOIN file_episode_map link ON t.facet <> 'movie' AND link.file_id = mf.id";
const HAS_ITEM: &str = "(t.facet = 'movie' OR link.episode_id IS NOT NULL)";
const MATCH_REVIEW: &str = "r.title_id = mf.title_id
    AND r.file_id = CASE WHEN t.facet = 'movie' THEN mf.id END
    AND r.size_bytes = mf.size_bytes";
const NOT_CAM: &str = "r.reason IS DISTINCT FROM 'CAM_REJECTED'";

/// The leading tag index supplies the file IDs for the selected tags. Deduplicate
/// assignments by different rules before looking up the file and its coverage.
fn tagged_candidates(tags: &[&str], medium: bool, live: &str) -> String {
    let (filter, tag_reason) = match tags {
        [LOW_TAG] => (format!("tag_id = '{LOW_TAG}'"), "1".to_string()),
        [MEDIUM_TAG] => (format!("tag_id = '{MEDIUM_TAG}'"), "2".to_string()),
        _ => (
            format!("tag_id IN ('{LOW_TAG}', '{MEDIUM_TAG}')"),
            format!("CASE WHEN tag.tag_id = '{LOW_TAG}' THEN 1 ELSE 2 END"),
        ),
    };
    let ordinary = ordinary_edition();
    let eligible = match (tags, medium) {
        ([LOW_TAG], _) => ordinary,
        ([MEDIUM_TAG], true) => "medium.library_id IS NULL".to_string(),
        ([MEDIUM_TAG], false) => "TRUE".to_string(),
        (_, true) => format!(
            "CASE WHEN tag.tag_id = '{LOW_TAG}' THEN {ordinary}
                                   ELSE medium.library_id IS NULL END"
        ),
        (_, false) => format!("CASE WHEN tag.tag_id = '{LOW_TAG}' THEN {ordinary} ELSE TRUE END"),
    };
    let medium_join = if medium && tags.contains(&MEDIUM_TAG) {
        "LEFT JOIN medium ON medium.library_id = t.library_id"
    } else {
        ""
    };
    format!(
        "SELECT mf.title_id, link.episode_id, {tag_reason} AS reason
         FROM (SELECT DISTINCT tag_id, file_id FROM ps_file_tag_assignments WHERE {filter}) tag
         CROSS JOIN media_files mf CROSS JOIN scoped_titles t
         {LINK_FILES}
         LEFT JOIN ps_missing_movie_file_reviews r ON {MATCH_REVIEW} AND r.reason = 'CAM_REJECTED'
         {medium_join}
         WHERE mf.id = tag.file_id AND t.id = mf.title_id AND {HAS_ITEM}
           AND r.file_id IS NULL AND {live} AND ({eligible})"
    )
}

fn cut_candidates(live: &str) -> String {
    format!(
        "SELECT mf.title_id, CAST(NULL AS TEXT) AS episode_id, 3 AS reason
         FROM ps_missing_movie_file_reviews r
         CROSS JOIN media_files mf CROSS JOIN scoped_titles t
         WHERE r.reason = 'CUT_CONFIRMED' AND mf.id = r.file_id AND mf.title_id = r.title_id
           AND t.id = r.title_id AND t.facet = 'movie' AND {MOVIE_REVIEW_SIZE_MATCHES} AND {live}"
    )
}

fn medium_candidates(live: &str) -> String {
    format!(
        "SELECT mf.title_id, link.episode_id,
                CASE WHEN mf.profile_slot = medium.profile_slot AND r.reason IS NULL
                     THEN 4 ELSE 2 END AS reason
         FROM medium CROSS JOIN scoped_titles t
         LEFT JOIN title_quality_profile_slots choice
           ON choice.title_id = t.id AND choice.profile_slot = medium.profile_slot
         CROSS JOIN media_files mf
         {LINK_FILES}
         LEFT JOIN ps_missing_movie_file_reviews r ON {MATCH_REVIEW}
         WHERE t.library_id = medium.library_id AND choice.enabled IS NOT FALSE
           AND mf.title_id = t.id AND {HAS_ITEM} AND {live} AND {NOT_CAM}"
    )
}

/// Only the returned page needs secondary reasons and medium presence.
/// Expand movies by title and episodes by their file map, then aggregate once.
fn page_details(
    matched: Option<ImprovementReason>,
    reasons: bool,
    medium: bool,
    live: &str,
) -> String {
    let low = reasons && !matches!(matched, Some(ImprovementReason::LowQuality));
    let missing = reasons && !matches!(matched, Some(ImprovementReason::MissingMedium));
    let cut = reasons && !matches!(matched, Some(ImprovementReason::CutConfirmed));
    let tags = match (low, missing) {
        (true, true) => format!("tag.tag_id IN ('{LOW_TAG}', '{MEDIUM_TAG}')"),
        (true, false) => format!("tag.tag_id = '{LOW_TAG}'"),
        (false, true) => format!("tag.tag_id = '{MEDIUM_TAG}'"),
        (false, false) => String::new(),
    };
    let tag_join = if tags.is_empty() {
        String::new()
    } else {
        format!("LEFT JOIN ps_file_tag_assignments tag ON tag.file_id = mf.id AND {tags}")
    };
    let cut_join = if medium || cut {
        ""
    } else {
        "AND r.reason = 'CAM_REJECTED'"
    };
    let mut aggregates = Vec::new();
    if low {
        let ordinary = ordinary_edition();
        aggregates.push(format!(
            "MAX(CASE WHEN tag.tag_id = '{LOW_TAG}' AND {ordinary} THEN 1 ELSE 0 END) AS low_quality"
        ));
    }
    if missing {
        aggregates.push(format!(
            "MAX(CASE WHEN tag.tag_id = '{MEDIUM_TAG}' THEN 1 ELSE 0 END) AS missing_tag"
        ));
    }
    if cut {
        aggregates.push(
            "MAX(CASE WHEN r.reason = 'CUT_CONFIRMED' THEN 1 ELSE 0 END) AS cut_confirmed"
                .to_string(),
        );
    }
    let (medium_join, medium_only) = if medium {
        aggregates.push(
            "MAX(CASE WHEN mf.profile_slot = medium.profile_slot AND r.reason IS NULL
                     THEN 1 ELSE 0 END) AS valid_medium"
                .to_string(),
        );
        (
            "LEFT JOIN medium ON medium.library_id = p.library_id",
            if reasons {
                ""
            } else {
                "AND medium.profile_slot IS NOT NULL"
            },
        )
    } else {
        ("", "")
    };
    let aggregates = aggregates.join(", ");
    format!(
        "page_files AS (
            SELECT p.id AS title_id, p.episode_id, p.library_id, p.facet, mf.id AS file_id
            FROM page p CROSS JOIN media_files mf
            WHERE p.facet = 'movie' AND mf.title_id = p.id
            UNION ALL
            SELECT p.id, p.episode_id, p.library_id, p.facet, link.file_id
            FROM page p CROSS JOIN file_episode_map link
            WHERE p.facet <> 'movie' AND link.episode_id = p.episode_id
         ),
         details AS (
            SELECT p.title_id AS id, p.episode_id, {aggregates}
            FROM page_files p CROSS JOIN media_files mf
            LEFT JOIN ps_missing_movie_file_reviews r
              ON p.facet = 'movie' AND r.title_id = mf.title_id AND r.file_id = mf.id
                 AND r.size_bytes = mf.size_bytes {cut_join}
            {tag_join}
            {medium_join}
            WHERE mf.id = p.file_id AND mf.title_id = p.title_id
              AND {live} AND {NOT_CAM} {medium_only}
            GROUP BY p.title_id, p.episode_id
         )"
    )
}

fn statement(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    page: Option<(PageBand<'_>, i64)>,
) -> (String, Vec<SqlArg>) {
    let inventory = InventorySql::new(datastore);
    let collation = inventory.collation;
    let live = &inventory.live_media_file;
    let reason = query.reason;
    let page_reasons = page.is_some() && query.selection.reasons;
    let secondary_reasons = page_reasons && reason.is_some();
    let medium_present = page.is_some() && query.selection.medium_present;
    let select_low = matches!(reason, None | Some(ImprovementReason::LowQuality));
    let select_missing = matches!(reason, None | Some(ImprovementReason::MissingMedium));
    let select_cut = matches!(reason, None | Some(ImprovementReason::CutConfirmed))
        && query.filter.facets.contains(&MediaFacet::Movie);

    let mut ctes = Vec::new();
    let mut args = Vec::new();
    let preferences: serde_json::Map<String, serde_json::Value> = query
        .medium_profiles
        .iter()
        .filter(|(library, _)| match page {
            Some((PageBand::ResumeLibrary(after), _)) => library == &after.title.library_id,
            _ => true,
        })
        .filter(|(library, _)| query.library_ids.binary_search(library).is_ok())
        .map(|(library, slot)| (library.clone(), serde_json::json!(slot.as_str())))
        .collect();
    let wants_medium = select_missing || secondary_reasons || medium_present;
    let has_medium = wants_medium && !preferences.is_empty();
    if has_medium {
        let prefs = match datastore {
            StoreDatastore::Sqlite { .. } => {
                "SELECT key AS library_id, value AS profile_slot FROM json_each({})"
            }
            StoreDatastore::Postgres { .. } => {
                "SELECT key AS library_id, value AS profile_slot FROM jsonb_each_text({})"
            }
        };
        ctes.push(format!(
            "preferences AS ({prefs}),
             medium AS MATERIALIZED (
                SELECT slot.library_id, slot.profile_slot
                FROM preferences pref JOIN library_quality_profile_slots slot
                  ON slot.library_id = pref.library_id AND slot.profile_slot = pref.profile_slot
             )"
        ));
        args.push(SqlArg::Json(preferences.into()));
    }

    let (library_scope, library_arg) = match page {
        Some((PageBand::ResumeLibrary(after), _)) => (
            "t.library_id = {}".to_string(),
            SqlArg::Text(after.title.library_id.clone()),
        ),
        _ => id_scope(datastore, "t.library_id", query.library_ids),
    };
    args.push(library_arg);
    let mut scope = format!("{ACTIVE} AND {library_scope}");
    add_facet(&mut scope, &mut args, query.filter, datastore);
    match page {
        Some((PageBand::ResumeLibrary(after), _)) => {
            scope.push_str(&format!(
                " AND t.catalog_sort_key COLLATE {collation} >= {{}}"
            ));
            args.push(SqlArg::Text(after.title.sort_key.clone()));
        }
        Some((PageBand::LaterLibraries(library_id), _)) => {
            scope.push_str(" AND t.library_id > {}");
            args.push(SqlArg::Text(library_id.to_string()));
        }
        _ => {}
    }
    ctes.push(format!(
        "scoped_titles AS NOT MATERIALIZED (
            SELECT t.id, t.library_id, t.facet FROM titles t WHERE {scope}
         )"
    ));

    let mut branches = Vec::new();
    let mut tags = Vec::new();
    if select_low {
        tags.push(LOW_TAG);
    }
    if select_missing {
        tags.push(MEDIUM_TAG);
    }
    if !tags.is_empty() {
        branches.push(tagged_candidates(&tags, has_medium, live));
    }
    if select_cut {
        branches.push(cut_candidates(live));
    }
    if select_missing && has_medium {
        branches.push(medium_candidates(live));
    }
    if branches.is_empty() {
        branches.push(
            "SELECT id AS title_id, CAST(NULL AS TEXT) AS episode_id, 3 AS reason
             FROM scoped_titles WHERE FALSE"
                .into(),
        );
    }
    let branches = branches.join(" UNION ALL ");
    // A valid medium copy (4) overrides a missing-medium candidate (2)
    // for the same item. Tags only supply reason 2 in unconfigured libraries.
    let missing_medium = "MAX(CASE WHEN reason IN (2, 4) THEN reason ELSE 0 END) = 2";
    let flags = if page_reasons && reason.is_none() {
        format!(
            ", MAX(CASE WHEN reason = 1 THEN 1 ELSE 0 END) > 0 AS low_quality,
                  {missing_medium} AS missing_medium,
                  MAX(CASE WHEN reason = 3 THEN 1 ELSE 0 END) > 0 AS cut_confirmed"
        )
    } else {
        String::new()
    };
    let having = if select_missing && has_medium {
        format!("HAVING {missing_medium} OR MAX(CASE WHEN reason IN (1, 3) THEN 1 ELSE 0 END) = 1")
    } else {
        String::new()
    };
    ctes.push(format!(
        "evidence AS ({branches}),
         candidates AS (
            SELECT title_id, episode_id{flags}
            FROM evidence
            GROUP BY title_id, episode_id
            {having}
         )"
    ));

    let episodes = "LEFT JOIN episodes e ON e.id = c.episode_id AND e.title_id = c.title_id";
    let valid_item = "(c.episode_id IS NULL OR e.id IS NOT NULL)";
    let Some((band, limit)) = page else {
        let ctes = ctes.join(", ");
        return (
            format!(
                "WITH {ctes} SELECT COUNT(*) AS total FROM candidates c {episodes} WHERE {valid_item}"
            ),
            args,
        );
    };
    let from = format!(
        "FROM candidates c CROSS JOIN titles t {episodes}
         WHERE t.id = c.title_id AND {valid_item}"
    );

    let mut cursor = String::new();
    match band {
        PageBand::First | PageBand::LaterLibraries(_) => {}
        PageBand::ResumeLibrary(after) => {
            let title = &after.title;
            cursor = format!(
                "AND (t.catalog_sort_key COLLATE {collation},
                      t.catalog_name_tie_key COLLATE {collation}, {YEAR_NULL},
                      COALESCE(t.year, 0), t.id COLLATE {collation},
                      COALESCE(c.episode_id, '') COLLATE {collation}) > ({{}}, {{}}, {{}}, {{}}, {{}}, {{}})"
            );
            args.extend([
                SqlArg::Text(title.sort_key.clone()),
                SqlArg::Text(title.tie_key.clone()),
                SqlArg::I32(i32::from(title.year.is_none())),
                SqlArg::I32(title.year.unwrap_or_default()),
                SqlArg::Text(title.id.clone()),
                SqlArg::Text(after.episode_id.clone()),
            ]);
        }
    }
    args.push(SqlArg::I64(limit));
    let order = title_order(&inventory, true);
    let mut page_select = "t.id, t.name, t.year, t.facet, t.library_id, t.catalog_sort_key, t.catalog_name_tie_key,
        FALSE AS high_priority, COALESCE(c.episode_id, '') AS episode_id, e.season_number, e.episode_number,
        COALESCE(e.title, e.episode_label) AS episode_name".to_string();
    if page_reasons && !secondary_reasons {
        page_select.push_str(", c.low_quality, c.missing_medium, c.cut_confirmed");
    }
    ctes.push(format!(
        "page AS MATERIALIZED (
            SELECT {page_select} {from} {cursor}
            ORDER BY {order}, c.episode_id COLLATE {collation} LIMIT {{}}
         )"
    ));

    let mut projection = "t.*".to_string();
    let mut joins = String::new();
    if secondary_reasons || (medium_present && has_medium) {
        ctes.push(page_details(reason, secondary_reasons, has_medium, live));
        joins.push_str(" LEFT JOIN details d ON d.id = t.id AND d.episode_id = t.episode_id");
    }
    if has_medium && (secondary_reasons || medium_present) {
        joins.push_str(
            " LEFT JOIN medium ON medium.library_id = t.library_id
              LEFT JOIN title_quality_profile_slots choice
                ON choice.title_id = t.id AND choice.profile_slot = medium.profile_slot",
        );
    }
    let configured = "medium.profile_slot IS NOT NULL AND choice.enabled IS NOT FALSE";
    let present = "COALESCE(d.valid_medium, 0) > 0";
    if secondary_reasons {
        let matched = reason_column(reason.expect("secondary reasons require a reason filter"));
        for column in ["low_quality", "missing_medium", "cut_confirmed"] {
            let value = if column == matched {
                "TRUE".to_string()
            } else if column == "missing_medium" {
                if has_medium {
                    format!(
                        "CASE WHEN medium.profile_slot IS NULL THEN d.missing_tag > 0
                                  WHEN {configured} THEN NOT ({present}) ELSE FALSE END"
                    )
                } else {
                    "d.missing_tag > 0".to_string()
                }
            } else {
                format!("d.{column} > 0")
            };
            projection.push_str(&format!(", COALESCE(({value}), FALSE) AS {column}"));
        }
    }
    if medium_present {
        let value = if has_medium {
            format!("CASE WHEN {configured} THEN {present} END")
        } else {
            "CAST(NULL AS BOOLEAN)".to_string()
        };
        projection.push_str(&format!(", {value} AS medium_present"));
    }
    let ctes = ctes.join(", ");
    let sql = format!(
        "WITH {ctes} SELECT {projection}
         FROM page t {joins}
         ORDER BY {order}, t.episode_id COLLATE {collation}"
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
