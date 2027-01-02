//! Bounded editorial inventory of copies already in the catalog.

use scryer_application::missing_inventory::{
    ImprovementEpisode, ImprovementEpisodeKey, ImprovementQuery, ImprovementReason,
    ImprovementTitle, ImprovementTotal, Window,
};

use super::*;

#[cfg(test)]
#[path = "missing_inventory_improvements_tests.rs"]
mod tests;

const LOW_TAG: &str = "system:low_quality";
const LEGACY_TAG: &str = "system:legacy_container";
const VIDEO_TAG: &str = "system:unsupported_video_codec";
const AUDIO_TAG: &str = "system:unsupported_audio_codec";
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
         AND REPLACE(REPLACE(REPLACE(REPLACE({EDITION_NAMES}, ' ', ''), '.', ''), '-', ''), '_', '')
            NOT LIKE '%semcensura%'"
    )
}

const TOTAL_LIMIT: i64 = 1_000;
const TAG_PROBE_LIMIT: i64 = 1_024;
const REASONS: [(ImprovementReason, &str); 6] = [
    (ImprovementReason::LowQuality, "low_quality"),
    (ImprovementReason::LegacyContainer, "legacy_container"),
    (
        ImprovementReason::UnsupportedVideoCodec,
        "unsupported_video_codec",
    ),
    (
        ImprovementReason::UnsupportedAudioCodec,
        "unsupported_audio_codec",
    ),
    (ImprovementReason::MissingMedium, "missing_medium"),
    (ImprovementReason::CutConfirmed, "cut_confirmed"),
];

fn enabled(filter: Option<ImprovementReason>, reason: ImprovementReason) -> bool {
    filter.is_none_or(|filter| filter == reason)
}

fn reason_matches(reason: Option<ImprovementReason>) -> &'static str {
    match reason {
        None => {
            "low_quality OR legacy_container OR unsupported_video_codec OR unsupported_audio_codec OR missing_medium OR cut_confirmed"
        }
        Some(ImprovementReason::LegacyContainer) => "legacy_container",
        Some(ImprovementReason::UnsupportedVideoCodec) => "unsupported_video_codec",
        Some(ImprovementReason::UnsupportedAudioCodec) => "unsupported_audio_codec",
        Some(ImprovementReason::LowQuality) => "low_quality",
        Some(ImprovementReason::MissingMedium) => "missing_medium",
        Some(ImprovementReason::CutConfirmed) => "cut_confirmed",
    }
}

fn tags(reason: Option<ImprovementReason>) -> &'static str {
    match reason {
        None => {
            "tag_id IN ('system:low_quality', 'system:legacy_container', 'system:unsupported_video_codec', 'system:unsupported_audio_codec', 'system:missing_medium')"
        }
        Some(ImprovementReason::LegacyContainer) => "tag_id = 'system:legacy_container'",
        Some(ImprovementReason::UnsupportedVideoCodec) => {
            "tag_id = 'system:unsupported_video_codec'"
        }
        Some(ImprovementReason::UnsupportedAudioCodec) => {
            "tag_id = 'system:unsupported_audio_codec'"
        }
        Some(ImprovementReason::LowQuality) => "tag_id = 'system:low_quality'",
        Some(ImprovementReason::MissingMedium) => "tag_id = 'system:missing_medium'",
        Some(ImprovementReason::CutConfirmed) => "FALSE",
    }
}

fn has_tag(tag: &str, inventory: &InventorySql) -> String {
    let per_row = inventory.per_row;
    format!(
        "EXISTS (SELECT 1 FROM ps_file_tag_assignments tag
                 WHERE tag.file_id = mf.id AND tag.tag_id = '{tag}' {per_row})"
    )
}

struct UpgradeMatches {
    legacy: String,
    video: String,
    audio: String,
}

impl UpgradeMatches {
    fn new(
        db: &StoreDatastore,
        inventory: &InventorySql,
        query: &ImprovementQuery<'_>,
        reason: Option<ImprovementReason>,
    ) -> Self {
        let predicate = |kind, tag| {
            if enabled(reason, kind) {
                upgrade_match(db, inventory, query, tag)
            } else {
                "FALSE".to_owned()
            }
        };
        Self {
            legacy: predicate(ImprovementReason::LegacyContainer, LEGACY_TAG),
            video: predicate(ImprovementReason::UnsupportedVideoCodec, VIDEO_TAG),
            audio: predicate(ImprovementReason::UnsupportedAudioCodec, AUDIO_TAG),
        }
    }

    fn filters(
        &self,
        reason: Option<ImprovementReason>,
    ) -> impl Iterator<Item = (&'static str, &str)> {
        [
            (
                ImprovementReason::LegacyContainer,
                LEGACY_TAG,
                self.legacy.as_str(),
            ),
            (
                ImprovementReason::UnsupportedVideoCodec,
                VIDEO_TAG,
                self.video.as_str(),
            ),
            (
                ImprovementReason::UnsupportedAudioCodec,
                AUDIO_TAG,
                self.audio.as_str(),
            ),
        ]
        .into_iter()
        .filter_map(move |(kind, tag, sql)| enabled(reason, kind).then_some((tag, sql)))
    }
}

fn needs_alternative(reason: Option<ImprovementReason>) -> bool {
    matches!(
        reason,
        None | Some(
            ImprovementReason::LegacyContainer
                | ImprovementReason::UnsupportedVideoCodec
                | ImprovementReason::UnsupportedAudioCodec
        )
    )
}

// Generate the SQL mapping from the same closed vocabulary as rule evidence.
// An unrecognized value yields NULL and can never prove an acceptable upgrade.
fn canonical_codec<T: std::fmt::Display + Copy>(
    column: &str,
    aliases: impl Iterator<Item = (T, &'static [&'static str])>,
) -> String {
    let cases = aliases
        .flat_map(|(codec, names)| {
            names
                .iter()
                .map(move |name| format!("WHEN '{name}' THEN '{codec}'"))
        })
        .collect::<Vec<_>>()
        .join(" ");
    format!("CASE UPPER(TRIM({column})) {cases} END")
}

/// The list for a tag that records none: what the title's library accepts
/// where its rules differ from the built-in list, which covers the rest.
fn library_list(query: &ImprovementQuery<'_>, column: &str, built_in: &str) -> String {
    if query.accepted_formats.is_empty() {
        return format!("'{built_in}'");
    }
    format!(
        "COALESCE((SELECT accepted.{column} FROM accepted_formats accepted
                   WHERE accepted.library_id = t.library_id), '{built_in}')"
    )
}

fn accepted_formats_cte(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    args: &mut Vec<SqlArg>,
) -> String {
    let libraries: serde_json::Map<String, serde_json::Value> = query
        .accepted_formats
        .iter()
        .map(|(id, accepted)| {
            let lists = serde_json::json!({
                "containers": accepted.containers,
                "video_codecs": accepted.video_codecs,
                "audio_codecs": accepted.audio_codecs,
            });
            (id.clone(), lists)
        })
        .collect();
    args.push(SqlArg::Json(libraries.into()));
    let columns = ["containers", "video_codecs", "audio_codecs"]
        .map(|column| match datastore {
            StoreDatastore::Sqlite { .. } => {
                format!("json_extract(rules.value, '$.{column}') AS {column}")
            }
            StoreDatastore::Postgres { .. } => format!("rules.value ->> '{column}' AS {column}"),
        })
        .join(", ");
    let rows = match datastore {
        StoreDatastore::Sqlite { .. } => "json_each({})",
        StoreDatastore::Postgres { .. } => "jsonb_each({})",
    };
    format!(
        "accepted_formats AS MATERIALIZED (
             SELECT rules.key AS library_id, {columns} FROM {rows} rules
         )"
    )
}

fn audio_allowed(position: &str, query: &ImprovementQuery<'_>) -> String {
    use scryer_application::AudioCodec;
    use scryer_domain::file_tags::DEFAULT_AUDIO_CODEC_ALLOWLIST;
    let reserve = library_list(query, "audio_codecs", DEFAULT_AUDIO_CODEC_ALLOWLIST);
    let base = canonical_codec(
        "better.audio_codec",
        AudioCodec::FILE_ALIASES.iter().copied(),
    );
    let dts = canonical_codec(
        "better.audio_profile",
        AudioCodec::DTS_PROFILES.iter().copied(),
    );
    let codec = format!(
        "CASE WHEN UPPER(TRIM(better.audio_codec)) = 'DTS' THEN COALESCE({dts}, 'DTS')
              WHEN SUBSTR(UPPER(TRIM(better.audio_codec)), 1, 4) = 'PCM_'
                   AND LENGTH(TRIM(better.audio_codec)) > 4 THEN 'PCM'
              ELSE {base} END"
    );
    format!(
        "{position}(',' || CASE WHEN tag.measure = 'audio_codec_allowlist' THEN
             CASE WHEN tag.threshold LIKE 'ANY:%' THEN substr(tag.threshold, 5)
                  WHEN tag.threshold LIKE 'PRIMARY:%' THEN substr(tag.threshold, 9)
                  ELSE tag.threshold END ELSE {reserve} END || ',',
             ',' || {codec} || ',') > 0"
    )
}

/// Each tag a rule set records the list it was judged by. Manual tags use
/// what the library accepts.
/// The movie probe starts at title_id, the episode probe at episode_id,
/// so another episode of the same series cannot satisfy the comparison.
fn upgrade_match(
    datastore: &StoreDatastore,
    inventory: &InventorySql,
    query: &ImprovementQuery<'_>,
    tag: &str,
) -> String {
    use scryer_domain::file_tags::{
        CONTAINER_ALIASES, DEFAULT_CONTAINER_ALLOWLIST, INDETERMINATE_CONTAINERS,
    };

    let live = live_media_file_predicate_for(datastore, "better");
    let per_row = inventory.per_row;
    let position = match datastore {
        StoreDatastore::Sqlite { .. } => "instr",
        StoreDatastore::Postgres { .. } => "strpos",
    };
    let aliases = CONTAINER_ALIASES
        .iter()
        .map(|(alias, code)| format!("WHEN '{alias}' THEN '{code}'"))
        .collect::<Vec<_>>()
        .join(" ");
    let ignored = INDETERMINATE_CONTAINERS
        .iter()
        .map(|code| format!("'{code}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let name = "UPPER(TRIM(better.container_format))";
    let reserve = library_list(query, "containers", DEFAULT_CONTAINER_ALLOWLIST);
    let allowed = format!(
        "{position}(',' || CASE WHEN tag.measure = 'container_allowlist'
                   THEN tag.threshold ELSE {reserve} END || ',',
                   ',' || CASE {name} {aliases} ELSE {name} END || ',') > 0"
    );
    let (source, codec) = match tag {
        LEGACY_TAG => (String::new(), String::new()),
        VIDEO_TAG | AUDIO_TAG => {
            let legacy = has_tag(LEGACY_TAG, inventory);
            let source = format!(
                "AND (mf.scan_status = 'scanned' OR mf.analysis_revision > 0) AND NOT {legacy}"
            );
            let codec = if tag == VIDEO_TAG {
                use scryer_domain::file_tags::DEFAULT_VIDEO_CODEC_ALLOWLIST;
                let canonical = canonical_codec(
                    "better.video_codec",
                    scryer_application::VideoCodec::file_aliases(),
                );
                let reserve = library_list(query, "video_codecs", DEFAULT_VIDEO_CODEC_ALLOWLIST);
                format!(
                    "{position}(',' || CASE WHEN tag.measure = 'video_codec_allowlist'
                    THEN tag.threshold ELSE {reserve} END || ',', ',' || {canonical} || ',') > 0"
                )
            } else {
                audio_allowed(position, query)
            };
            (source, format!(" AND ({codec})"))
        }
        _ => unreachable!("only upgrade tags have alternatives"),
    };
    // Without the old copy's height we cannot establish an upgrade. Keep the reason.
    // An unreadable import has a container and height taken from its name, but no codec.
    // A single replacement must clear all three tags, including ANY audio
    // failures on secondary streams that are not in the flat catalog.
    let alternative = format!(
        "better.id <> mf.id AND better.title_id = t.id AND {live}
         AND (better.scan_status = 'scanned' OR better.analysis_revision > 0)
         AND better.video_codec IS NOT NULL AND {name} NOT IN ({ignored})
         AND mf.video_height > 0 AND better.video_height >= mf.video_height AND {allowed}{codec}
         AND NOT EXISTS (
             SELECT 1 FROM ps_file_tag_assignments other_tag
             WHERE other_tag.file_id = better.id
               AND other_tag.tag_id IN ('{LEGACY_TAG}', '{VIDEO_TAG}', '{AUDIO_TAG}') {per_row})"
    );
    format!(
        "EXISTS (
             SELECT 1 FROM ps_file_tag_assignments tag
             WHERE tag.file_id = mf.id AND tag.tag_id = '{tag}' {source}
               AND COALESCE(UPPER(TRIM(mf.container_format)), '') NOT IN ({ignored})
               AND ({ordinary}) AND NOT EXISTS (
                   SELECT 1 FROM media_files better
                   WHERE t.facet = 'movie' AND {alternative}
                     AND NOT EXISTS (
                         SELECT 1 FROM ps_missing_movie_file_reviews rejected
                         WHERE rejected.title_id = t.id AND rejected.file_id = better.id
                           AND rejected.size_bytes = better.size_bytes
                           AND rejected.reason IN ('CAM_REJECTED', 'CUT_CONFIRMED') {per_row})
                   UNION ALL
                   SELECT 1 FROM file_episode_map other_link CROSS JOIN media_files better
                   WHERE other_link.episode_id = link.episode_id
                     AND better.id = other_link.file_id AND {alternative}
                   {per_row}
               ) {per_row}
         )",
        ordinary = ordinary_edition()
    )
}

fn medium_cte(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    args: &mut Vec<SqlArg>,
) -> String {
    let preferences: serde_json::Map<String, serde_json::Value> = query
        .medium_profiles
        .iter()
        .map(|(id, slot)| (id.clone(), serde_json::json!(slot.as_str())))
        .collect();
    let prefs = match datastore {
        StoreDatastore::Sqlite { .. } => "json_each({})",
        StoreDatastore::Postgres { .. } => "jsonb_each_text({})",
    };
    args.push(SqlArg::Json(preferences.into()));
    format!(
        "medium AS MATERIALIZED (
             SELECT slot.library_id, slot.profile_slot
             FROM {prefs} pref CROSS JOIN library_quality_profile_slots slot
             WHERE slot.library_id = pref.key AND slot.profile_slot = pref.value
         )"
    )
}

const COVERAGE: &str =
    "LEFT JOIN file_episode_map link ON t.facet <> 'movie' AND link.file_id = mf.id";

fn covered_item(inventory: &InventorySql) -> String {
    let per_row = inventory.per_row;
    format!(
        "(t.facet = 'movie' OR EXISTS (
             SELECT 1 FROM episodes e WHERE e.id = link.episode_id AND e.title_id = t.id {per_row}))"
    )
}

const REVIEW: &str = "LEFT JOIN ps_missing_movie_file_reviews r
    ON t.facet = 'movie' AND r.title_id = mf.title_id AND r.file_id = mf.id
       AND r.size_bytes = mf.size_bytes";
const NOT_CAM: &str = "r.reason IS DISTINCT FROM 'CAM_REJECTED'";
const CHOICE: &str = "LEFT JOIN title_quality_profile_slots choice
    ON choice.title_id = t.id AND choice.profile_slot = m.profile_slot";
const VALID_MEDIUM: &str = "mf.profile_slot = m.profile_slot AND r.reason IS NULL";
const TITLE_COLUMNS: &str = "t.id, t.library_id, t.catalog_sort_key, t.catalog_name_tie_key,
    t.year, t.facet, t.name, FALSE AS high_priority";

fn medium_match(inventory: &InventorySql) -> String {
    let live = &inventory.live_media_file;
    let per_row = inventory.per_row;
    let item = covered_item(inventory);
    // Group only files owned by this title. OFFSET keeps the ordered title
    // walk from becoming a join over the whole file catalog on PostgreSQL.
    format!(
        "EXISTS (SELECT 1 FROM medium m {CHOICE}
         WHERE m.library_id = t.library_id AND choice.enabled IS NOT FALSE
           AND EXISTS (
             SELECT 1 FROM media_files mf {COVERAGE} {REVIEW}
             WHERE mf.title_id = t.id AND {live} AND {NOT_CAM}
             GROUP BY link.episode_id
             HAVING MAX(CASE WHEN {VALID_MEDIUM} THEN 1 ELSE 0 END) = 0 AND {item}
         ) {per_row})"
    )
}

/// Titles reached from the tagged files themselves. Reading only those files
/// keeps a few tags from costing a walk over every file of their titles. The
/// OFFSET stops PostgreSQL from starting at the titles after a page cursor.
fn tagged_titles(
    inventory: &InventorySql,
    query: &ImprovementQuery<'_>,
    medium: bool,
    upgrades: &UpgradeMatches,
) -> String {
    let mut tagged = Vec::new();
    if enabled(query.reason, ImprovementReason::LowQuality) {
        tagged.push(format!(
            "(mf.tag_id = '{LOW_TAG}' AND {})",
            ordinary_edition()
        ));
    }
    if enabled(query.reason, ImprovementReason::MissingMedium) {
        let fallback = medium_fallback(medium);
        tagged.push(format!("({fallback}mf.tag_id = '{MEDIUM_TAG}')"));
    }
    for (tag, sql) in upgrades.filters(query.reason) {
        tagged.push(format!("(mf.tag_id = '{tag}' AND {sql})"));
    }
    let tagged = tagged.join(" OR ");
    let filter = tags(query.reason);
    let live = &inventory.live_media_file;
    let per_row = inventory.per_row;
    let (coverage, covers) = tag_coverage(inventory, query.reason);
    let upgrade_columns = match query.reason {
        Some(ImprovementReason::LegacyContainer) => ", mf.video_height, mf.container_format",
        reason if needs_alternative(reason) => {
            ", mf.video_height, mf.container_format, mf.scan_status, mf.analysis_revision"
        }
        _ => "",
    };
    format!(
        "SELECT t.id AS title_id FROM (
             SELECT tag.tag_id, mf.id, mf.title_id, mf.size_bytes, mf.edition,
                    mf.grabbed_release_title, mf.scene_name, mf.original_file_path, mf.file_path{upgrade_columns}
             FROM ps_file_tag_assignments tag CROSS JOIN media_files mf
             WHERE tag.{filter} AND mf.id = tag.file_id {per_row}
         ) mf CROSS JOIN scoped t {coverage} {REVIEW}
         WHERE t.id = mf.title_id AND {live} AND {NOT_CAM} AND ({tagged}) AND {covers}"
    )
}

/// The tag answers for the medium copy only where no medium profile does.
fn medium_fallback(medium: bool) -> &'static str {
    if medium {
        "NOT EXISTS (SELECT 1 FROM medium m WHERE m.library_id = t.library_id) AND "
    } else {
        ""
    }
}

// A pack can lack a better copy on just one of the episodes it covers.
fn tag_coverage(
    inventory: &InventorySql,
    reason: Option<ImprovementReason>,
) -> (&'static str, String) {
    if needs_alternative(reason) {
        return (COVERAGE, covered_item(inventory));
    }
    let per_row = inventory.per_row;
    (
        "",
        format!(
            "(t.facet = 'movie' OR EXISTS (
                 SELECT 1 FROM file_episode_map link CROSS JOIN episodes e
                 WHERE link.file_id = mf.id AND e.id = link.episode_id AND e.title_id = t.id {per_row}
             ))"
        ),
    )
}

fn title_matches(
    inventory: &InventorySql,
    query: &ImprovementQuery<'_>,
    medium: bool,
    upgrades: &UpgradeMatches,
) -> String {
    let mut conditions = Vec::new();
    let mut tagged = Vec::new();
    if enabled(query.reason, ImprovementReason::LowQuality) {
        tagged.push(format!(
            "({} AND {})",
            has_tag(LOW_TAG, inventory),
            ordinary_edition()
        ));
    }
    if enabled(query.reason, ImprovementReason::MissingMedium) {
        let fallback = medium_fallback(medium);
        tagged.push(format!("({fallback}{})", has_tag(MEDIUM_TAG, inventory)));
    }
    tagged.extend(
        upgrades
            .filters(query.reason)
            .map(|(_, sql)| sql.to_owned()),
    );
    if !tagged.is_empty() {
        let tagged = tagged.join(" OR ");
        let live = &inventory.live_media_file;
        let per_row = inventory.per_row;
        let (coverage, covers) = tag_coverage(inventory, query.reason);
        conditions.push(format!(
            "EXISTS (SELECT 1 FROM media_files mf {coverage} {REVIEW}
             WHERE mf.title_id = t.id AND {live} AND {NOT_CAM} AND ({tagged})
               AND {covers} {per_row})"
        ));
    }
    if cut_enabled(query) {
        conditions.push("t.facet = 'movie' AND t.id IN (SELECT title_id FROM cuts)".into());
    }
    if conditions.is_empty() {
        conditions.push("FALSE".into());
    }
    conditions.join(" OR ")
}

fn cut_enabled(query: &ImprovementQuery<'_>) -> bool {
    enabled(query.reason, ImprovementReason::CutConfirmed)
        && query.filter.facets.contains(&MediaFacet::Movie)
}

/// Per-item reasons for a scope that has already been bounded to a page or one title.
fn item_details(
    inventory: &InventorySql,
    scope: &str,
    upgrades: &UpgradeMatches,
    reason: Option<ImprovementReason>,
    medium: bool,
) -> String {
    let live = &inventory.live_media_file;
    let item = covered_item(inventory);
    let details = |reason_to_check, sql: String| {
        if enabled(reason, reason_to_check) {
            sql
        } else {
            "FALSE".into()
        }
    };
    let low = details(
        ImprovementReason::LowQuality,
        format!("{} AND {}", has_tag(LOW_TAG, inventory), ordinary_edition()),
    );
    let UpgradeMatches {
        legacy,
        video,
        audio,
    } = upgrades;
    let cut = details(
        ImprovementReason::CutConfirmed,
        "r.reason = 'CUT_CONFIRMED'".into(),
    );
    let tag_medium = details(
        ImprovementReason::MissingMedium,
        has_tag(MEDIUM_TAG, inventory),
    );
    let (joins, present) = if medium {
        (
            format!("LEFT JOIN medium m ON m.library_id = t.library_id {CHOICE}"),
            format!("CASE WHEN MAX(CASE WHEN m.profile_slot IS NOT NULL AND choice.enabled IS NOT FALSE
                    THEN 1 ELSE 0 END) > 0 THEN MAX(CASE WHEN {VALID_MEDIUM} THEN 1 ELSE 0 END) > 0 END"),
        )
    } else {
        (String::new(), "CAST(NULL AS BOOLEAN)".into())
    };
    let missing = if medium && enabled(reason, ImprovementReason::MissingMedium) {
        format!(
            "CASE WHEN MAX(CASE WHEN m.profile_slot IS NOT NULL THEN 1 ELSE 0 END) = 0
                 THEN MAX(CASE WHEN {tag_medium} THEN 1 ELSE 0 END) > 0
                 ELSE ({present}) IS FALSE END"
        )
    } else {
        format!("MAX(CASE WHEN {tag_medium} THEN 1 ELSE 0 END) > 0")
    };
    format!(
        "details AS (
             SELECT t.id AS title_id, link.episode_id AS episode_id,
                    MAX(CASE WHEN {low} THEN 1 ELSE 0 END) > 0 AS low_quality,
                    MAX(CASE WHEN {legacy} THEN 1 ELSE 0 END) > 0 AS legacy_container,
                    MAX(CASE WHEN {video} THEN 1 ELSE 0 END) > 0 AS unsupported_video_codec,
                    MAX(CASE WHEN {audio} THEN 1 ELSE 0 END) > 0 AS unsupported_audio_codec,
                    {missing} AS missing_medium,
                    MAX(CASE WHEN {cut} THEN 1 ELSE 0 END) > 0 AS cut_confirmed,
                    {present} AS medium_present
             FROM {scope} t CROSS JOIN media_files mf {COVERAGE} {REVIEW} {joins}
             WHERE mf.title_id = t.id AND {live} AND {NOT_CAM}
             GROUP BY t.id, t.facet, link.episode_id HAVING {item}
         )"
    )
}

fn scope_sql(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    args: &mut Vec<SqlArg>,
) -> String {
    let (libraries, arg) = id_scope(datastore, "t.library_id", query.library_ids);
    args.push(arg);
    let mut scope = format!("{ACTIVE} AND {libraries}");
    add_facet(&mut scope, args, query.filter, datastore);
    scope
}

fn add_cursor(scope: &mut String, args: &mut Vec<SqlArg>, after: &TitleKey, collation: &str) {
    scope.push_str(&format!(
        " AND (t.library_id, t.catalog_sort_key COLLATE {collation}) >= ({{}}, {{}})
          AND (t.library_id, t.catalog_sort_key COLLATE {collation}, t.catalog_name_tie_key COLLATE {collation},
               {YEAR_NULL}, COALESCE(t.year, 0), t.id COLLATE {collation}) > ({{}}, {{}}, {{}}, {{}}, {{}}, {{}})"
    ));
    args.extend([
        SqlArg::Text(after.library_id.clone()),
        SqlArg::Text(after.sort_key.clone()),
        SqlArg::Text(after.library_id.clone()),
        SqlArg::Text(after.sort_key.clone()),
        SqlArg::Text(after.tie_key.clone()),
        SqlArg::I32(i32::from(after.year.is_none())),
        SqlArg::I32(after.year.unwrap_or_default()),
        SqlArg::Text(after.id.clone()),
    ]);
}

/// The sparse path starts at the tag index. The dense path walks titles in
/// catalog order and stops after enough indexed, title-local matches.
pub(super) fn statement(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    page: Option<&Window<TitleKey>>,
    reasons: bool,
    dense: bool,
) -> (String, Vec<SqlArg>) {
    let inventory = InventorySql::new(datastore);
    let mut args = Vec::new();
    let mut ctes = Vec::new();
    let medium = !query.medium_profiles.is_empty();
    let upgrades = UpgradeMatches::new(
        datastore,
        &inventory,
        query,
        if reasons { None } else { query.reason },
    );
    let match_medium = medium && enabled(query.reason, ImprovementReason::MissingMedium);
    if medium && (match_medium || reasons) {
        ctes.push(medium_cte(datastore, query, &mut args));
    }
    if !query.accepted_formats.is_empty() {
        ctes.push(accepted_formats_cte(datastore, query, &mut args));
    }
    let mut scope = scope_sql(datastore, query, &mut args);
    if let Some(after) = page.and_then(|window| window.after.as_ref()) {
        add_cursor(&mut scope, &mut args, after, inventory.collation);
    }
    let limit = page.map_or(TOTAL_LIMIT + 1, |window| window.limit);
    let order = title_order(&inventory, true);
    let ordered = if page.is_some() {
        format!("ORDER BY {order}")
    } else {
        String::new()
    };
    ctes.push(format!(
        "scoped AS NOT MATERIALIZED (SELECT {TITLE_COLUMNS} FROM titles t WHERE {scope})"
    ));
    if cut_enabled(query) {
        let live = &inventory.live_media_file;
        ctes.push(format!(
            "cuts AS MATERIALIZED (
                SELECT DISTINCT mf.title_id FROM ps_missing_movie_file_reviews r
                CROSS JOIN media_files mf WHERE r.reason = 'CUT_CONFIRMED'
                  AND mf.id = r.file_id AND mf.title_id = r.title_id
                  AND {MOVIE_REVIEW_SIZE_MATCHES} AND {live}
             )"
        ));
    }
    let from = if dense {
        let mut matches = title_matches(&inventory, query, match_medium, &upgrades);
        if match_medium {
            matches.push_str(&format!(" OR {}", medium_match(&inventory)));
        }
        format!("scoped t WHERE {matches}")
    } else {
        let mut seeds = Vec::new();
        if tags(query.reason) != "FALSE" {
            seeds.push(tagged_titles(&inventory, query, match_medium, &upgrades));
        }
        if cut_enabled(query) {
            seeds.push(
                "SELECT t.id AS title_id FROM cuts CROSS JOIN scoped t
                 WHERE t.id = cuts.title_id AND t.facet = 'movie'"
                    .into(),
            );
        }
        if seeds.is_empty() {
            seeds.push("SELECT id AS title_id FROM scoped WHERE FALSE".into());
        }
        let seeds = seeds.join(" UNION ALL ");
        ctes.push(format!(
            "seeds AS MATERIALIZED (SELECT DISTINCT title_id FROM ({seeds}) seed)"
        ));
        "seeds s CROSS JOIN scoped t WHERE t.id = s.title_id".into()
    };
    ctes.push(format!(
        "matched AS (SELECT t.* FROM {from} {ordered} LIMIT {limit})"
    ));
    let source = if !dense && match_medium {
        let medium_match = medium_match(&inventory);
        let libraries: Vec<_> = query
            .medium_profiles
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        let (medium_scope, arg) = id_scope(datastore, "t.library_id", &libraries);
        args.push(arg);
        ctes.push(format!(
            "medium_matches AS (
                 SELECT t.* FROM scoped t WHERE {medium_scope}
                   AND {medium_match} {ordered} LIMIT {limit}
             ),
             combined AS (SELECT * FROM matched UNION SELECT * FROM medium_matches)"
        ));
        "combined"
    } else {
        "matched"
    };
    ctes.push(format!(
        "page AS MATERIALIZED (SELECT t.* FROM {source} t {ordered} LIMIT {limit})"
    ));
    let select = if page.is_none() {
        "SELECT COUNT(*) AS total FROM page".into()
    } else if reasons {
        ctes.push(item_details(&inventory, "page", &upgrades, None, medium));
        // PostgreSQL expects a single title per page and would otherwise recount the
        // whole page once for each of its titles.
        ctes.push(
            "counts AS MATERIALIZED (
                 SELECT title_id, COUNT(CASE WHEN low_quality THEN 1 END) AS low_quality,
                        COUNT(CASE WHEN legacy_container THEN 1 END) AS legacy_container,
                        COUNT(CASE WHEN unsupported_video_codec THEN 1 END) AS unsupported_video_codec,
                        COUNT(CASE WHEN unsupported_audio_codec THEN 1 END) AS unsupported_audio_codec,
                        COUNT(CASE WHEN missing_medium THEN 1 END) AS missing_medium,
                        COUNT(CASE WHEN cut_confirmed THEN 1 END) AS cut_confirmed
                 FROM details GROUP BY title_id
             )"
            .into(),
        );
        format!(
            "SELECT t.*, COALESCE(c.low_quality, 0) AS low_quality,
                    COALESCE(c.legacy_container, 0) AS legacy_container,
                    COALESCE(c.unsupported_video_codec, 0) AS unsupported_video_codec,
                    COALESCE(c.unsupported_audio_codec, 0) AS unsupported_audio_codec,
                    COALESCE(c.missing_medium, 0) AS missing_medium,
                    COALESCE(c.cut_confirmed, 0) AS cut_confirmed
             FROM page t LEFT JOIN counts c ON c.title_id = t.id ORDER BY {order}"
        )
    } else {
        format!("SELECT t.* FROM page t ORDER BY {order}")
    };
    (format!("WITH {} {select}", ctes.join(", ")), args)
}

fn episode_statement(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    title_id: &str,
    window: &Window<ImprovementEpisodeKey>,
    reasons: bool,
) -> (String, Vec<SqlArg>) {
    let inventory = InventorySql::new(datastore);
    let mut ctes = Vec::new();
    let mut args = Vec::new();
    let medium = !query.medium_profiles.is_empty();
    if medium {
        ctes.push(medium_cte(datastore, query, &mut args));
    }
    if !query.accepted_formats.is_empty() {
        ctes.push(accepted_formats_cte(datastore, query, &mut args));
    }
    let scope = scope_sql(datastore, query, &mut args);
    args.push(SqlArg::Text(title_id.into()));
    ctes.push(format!(
        "scoped AS MATERIALIZED (
             SELECT t.id, t.facet, t.library_id FROM titles t
             WHERE {scope} AND t.id = {{}} AND t.facet <> 'movie'
         )"
    ));
    let reason = if reasons { None } else { query.reason };
    let upgrades = UpgradeMatches::new(datastore, &inventory, query, reason);
    ctes.push(item_details(
        &inventory, "scoped", &upgrades, reason, medium,
    ));
    let matches = reason_matches(query.reason);
    let season = numeric_order(datastore, "e.season_number");
    let number = numeric_order(datastore, "e.episode_number");
    ctes.push(format!(
        "numbered AS (
            SELECT d.*, e.season_number, e.episode_number,
                   COALESCE(e.title, e.episode_label) AS episode_name,
                   {season} AS season_key, {number} AS number_key
            FROM details d CROSS JOIN episodes e
            WHERE e.id = d.episode_id AND ({matches})
         )"
    ));
    let collation = inventory.collation;
    let order = format!(
        "season_key IS NULL, COALESCE(season_key, 0),
         number_key IS NULL, COALESCE(number_key, 0), episode_id COLLATE {collation}"
    );
    let cursor = window.after.as_ref().map_or(String::new(), |after| {
        args.extend([
            SqlArg::Bool(after.season.is_none()),
            SqlArg::F64(after.season.unwrap_or_default()),
            SqlArg::Bool(after.episode.number.is_none()),
            SqlArg::F64(after.episode.number.unwrap_or_default()),
            SqlArg::Text(after.episode.id.clone()),
        ]);
        format!("WHERE ({order}) > ({{}}, {{}}, {{}}, {{}}, {{}})")
    });
    args.push(SqlArg::I64(window.limit));
    let ctes = ctes.join(", ");
    (
        format!("WITH {ctes} SELECT * FROM numbered {cursor} ORDER BY {order} LIMIT {{}}"),
        args,
    )
}

async fn dense_tags(
    datastore: &StoreDatastore,
    reason: Option<ImprovementReason>,
) -> AppResult<bool> {
    let filter = tags(reason);
    if filter == "FALSE" {
        return Ok(false);
    }
    let sql = format!(
        "SELECT COUNT(*) AS total FROM (
             SELECT 1 FROM ps_file_tag_assignments WHERE {filter} LIMIT {TAG_PROBE_LIMIT}
         ) probe"
    );
    Ok(read_total(datastore, &sql, &[]).await? == TAG_PROBE_LIMIT)
}

async fn read_total(datastore: &StoreDatastore, sql: &str, args: &[SqlArg]) -> AppResult<i64> {
    SqlRuntime::fetch_optional(datastore.read_exec(), sql, args)
        .await?
        .ok_or_else(|| AppError::Repository("library improvement count is missing".into()))?
        .i64("total")
}

pub(crate) async fn list(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    window: &Window<TitleKey>,
    reasons: bool,
) -> AppResult<Vec<ImprovementTitle>> {
    if query.library_ids.is_empty() || query.filter.facets.is_empty() {
        return Ok(Vec::new());
    }
    let dense = dense_tags(datastore, query.reason).await?;
    let (sql, args) = statement(datastore, query, Some(window), reasons, dense);
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| decode_title(row, reasons))
        .collect()
}

fn decode_title(row: &SqlRow, reasons: bool) -> AppResult<ImprovementTitle> {
    let mut counts = Vec::new();
    if reasons {
        for (reason, column) in REASONS {
            let count = row.i64(column)?;
            if count > 0 {
                counts.push((reason, count));
            }
        }
    }
    Ok(ImprovementTitle {
        key: title_key(row)?,
        name: row.text("name")?,
        facet: MediaFacet::parse(&row.text("facet")?)
            .ok_or_else(|| AppError::Repository("invalid inventory facet".into()))?,
        reasons: counts,
    })
}

pub(crate) async fn total(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
) -> AppResult<ImprovementTotal> {
    if query.library_ids.is_empty() || query.filter.facets.is_empty() {
        return Ok(ImprovementTotal::default());
    }
    let dense = dense_tags(datastore, query.reason).await?;
    let (sql, args) = statement(datastore, query, None, false, dense);
    let count = read_total(datastore, &sql, &args).await?;
    Ok(ImprovementTotal {
        count: count.min(TOTAL_LIMIT),
        truncated: count > TOTAL_LIMIT,
    })
}

pub(crate) async fn episodes(
    datastore: &StoreDatastore,
    query: &ImprovementQuery<'_>,
    title_id: &str,
    window: &Window<ImprovementEpisodeKey>,
    reasons: bool,
    medium_present: bool,
) -> AppResult<Vec<ImprovementEpisode>> {
    if query.filter.facets.is_empty() {
        return Ok(Vec::new());
    }
    let (sql, args) = episode_statement(datastore, query, title_id, window, reasons);
    SqlRuntime::fetch_all(datastore.read_exec(), &sql, &args)
        .await?
        .iter()
        .map(|row| decode_episode(row, reasons, medium_present))
        .collect()
}

fn decode_episode(
    row: &SqlRow,
    reasons: bool,
    medium_present: bool,
) -> AppResult<ImprovementEpisode> {
    let mut flags = Vec::new();
    if reasons {
        for (reason, column) in REASONS {
            if row.bool(column)? {
                flags.push(reason);
            }
        }
    }
    Ok(ImprovementEpisode {
        key: ImprovementEpisodeKey {
            season: row.opt_f64("season_key")?,
            episode: EpisodeKey {
                high_priority: false,
                number: row.opt_f64("number_key")?,
                id: row.text("episode_id")?,
            },
        },
        season_number: row.opt_text("season_number")?,
        episode_number: row.opt_text("episode_number")?,
        episode_name: row.opt_text("episode_name")?,
        reasons: flags,
        medium_present: if medium_present {
            row.opt_bool("medium_present")?
        } else {
            None
        },
    })
}
