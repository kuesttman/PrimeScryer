//! The original catalog-first query, retained as a regression oracle.
//! The catalog walk shares the per-file upgrade predicate. Independent
//! movie and episode expectations in LEGACY_CASES and CODEC_CASES test it.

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

fn file_exists(inventory: &InventorySql, condition: &str) -> String {
    let live = &inventory.live_media_file;
    let per_row = inventory.per_row;
    // Start at the indexed title or episode, respectively. Walking a title's
    // files for every episode would repeatedly scan a whole series.
    format!(
        "EXISTS (
            SELECT 1 FROM media_files mf {COVERAGE}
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

pub(super) fn statement(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
) -> (String, Vec<SqlArg>) {
    let inventory = InventorySql::new(datastore);
    let mut args = Vec::new();
    let mut medium = medium_cte(datastore, query, &mut args);
    if !query.accepted_formats.is_empty() {
        medium.push_str(", ");
        medium.push_str(&accepted_formats_cte(datastore, query, &mut args));
    }
    let scope = scope_sql(datastore, query, &mut args);
    let per_row = inventory.per_row;
    let collation = inventory.collation;
    let order = title_order(&inventory, true);
    let cut = confirmed_cut(per_row);
    let normalized_names = "REPLACE(REPLACE(REPLACE(REPLACE(LOWER(
        COALESCE(mf.edition, '') || '|' || COALESCE(mf.grabbed_release_title, '') || '|' ||
        COALESCE(mf.scene_name, '') || '|' || COALESCE(mf.original_file_path, '') || '|' || mf.file_path
    ), ' ', ''), '.', ''), '-', ''), '_', '')";
    let low = file_exists(
        &inventory,
        &format!(
            "{} AND {ORDINARY_EDITION} AND {normalized_names} NOT LIKE '%semcensura%'",
            tagged(LOW_TAG, per_row)
        ),
    );
    let upgrade = |tag| {
        file_exists(
            &inventory,
            &upgrade_match(datastore, &inventory, query, tag),
        )
    };
    let legacy = upgrade(LEGACY_TAG);
    let video = upgrade(VIDEO_TAG);
    let audio = upgrade(AUDIO_TAG);
    let cut_confirmed = file_exists(&inventory, &format!("t.facet = 'movie' AND {cut}"));
    let medium_present = file_exists(
        &inventory,
        &format!("mf.profile_slot = m.profile_slot AND (e.id IS NOT NULL OR NOT {cut})"),
    );
    let missing_tag = file_exists(&inventory, &tagged(MEDIUM_TAG, per_row));
    let holds_file = file_exists(&inventory, "TRUE");
    let configured = "m.profile_slot IS NOT NULL AND choice.enabled IS NOT FALSE";
    (format!(
        "WITH {medium}
         SELECT t.id AS title_id, e.id AS episode_id, {low} AS low_quality,
                {legacy} AS legacy_container, {video} AS unsupported_video_codec, {audio} AS unsupported_audio_codec,
                {cut_confirmed} AS cut_confirmed,
                CASE WHEN {configured} THEN NOT {medium_present} AND {holds_file}
                     WHEN m.profile_slot IS NULL THEN {missing_tag} ELSE FALSE END AS missing_medium,
                CASE WHEN {configured} THEN {medium_present} END AS medium_present
         FROM titles t LEFT JOIN episodes e ON t.facet <> 'movie' AND e.title_id = t.id
         LEFT JOIN medium m ON m.library_id = t.library_id {CHOICE}
         WHERE {scope} AND (t.facet = 'movie' OR e.id IS NOT NULL)
         ORDER BY {order}, e.id COLLATE {collation}"
    ), args)
}
