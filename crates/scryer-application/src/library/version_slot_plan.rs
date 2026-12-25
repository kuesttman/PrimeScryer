//! The versions report: for each title of a library that keeps several
//! versions of a film or episode, a dry-run plan that sorts its files into
//! the title's quality profiles.
//!
//! Only reads. The plan itself is
//! [`scryer_domain::version_slot_plan::plan_title`]; this module reads the
//! facts it needs in pages, shapes them the way the rest of the product
//! reads a file, and resolves each title's quality profiles. Nothing is
//! written, moved, renamed, promoted or deleted, and no file or folder is
//! touched: every fact comes from the catalog.
//!
//! A page costs a fixed number of reads, whatever its size: the page of
//! facts, the titles on it, their added quality profiles when any library
//! adds one, and the main quality profile once per distinct title choice.

use std::collections::HashMap;

use scryer_domain::version_slot_plan::{
    self as plan, PlanFile, PlanSlot, PlanUnit, TitlePlan, VersionFactsCursor, VersionFactsRequest,
    VersionFactsTotals, VersionFileFacts, VersionOutsideFolder, VersionTitleFacts,
};
use scryer_domain::{EffectiveProfileSlot, MediaFacet, ProfileSlot, ProfileSlotPlacement, User};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use crate::{AppError, AppResult, AppUseCase, QualityProfile};

/// Stable names for the conditions a versions report request is refused on.
///
/// A name states the condition, never the wording, and is API once released.
pub mod refusal {
    /// The page cursor is not one the versions report returned.
    pub const CURSOR_INVALID: &str = "VERSION_PLAN_CURSOR_INVALID";

    /// Every reason a versions report request is refused on.
    pub const ALL: &[&str] = &[CURSOR_INVALID];
}

/// Longest cursor the versions report reads. A cursor holds a title id and
/// a title name, so a longer one is not the report's.
const VERSION_SLOT_PLAN_CURSOR_MAX_LEN: usize = 4096;

/// Titles in a page of the versions report when the caller names no size.
pub const VERSION_SLOT_PLAN_DEFAULT_TITLES: usize = 25;
/// Most titles one page of the versions report holds.
pub const VERSION_SLOT_PLAN_MAX_TITLES: usize = 100;
/// Files after which a page ends at the next title.
const VERSION_SLOT_PLAN_PAGE_FILES: usize = 500;
/// The reason a scan records for a folder it found for a title that already
/// owns another one, as the unmatched items store it.
pub const VERSION_OUTSIDE_FOLDER_SCAN_REASON: &str =
    crate::library_scan_unmatched::LIBRARY_SCAN_TITLE_ALREADY_OWNS_ANOTHER_FOLDER;

/// One quality profile a title keeps files under, as the report shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionSlotPlanSlot {
    pub profile_slot: ProfileSlot,
    /// `None` when the quality profile could not be resolved.
    pub quality_profile_id: Option<String>,
    pub quality_profile_name: Option<String>,
    pub placement: ProfileSlotPlacement,
}

/// One file with the facts the plan read for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionSlotPlanFile {
    pub file_id: String,
    /// The file's name without its folder.
    pub file_name: String,
    pub quality_tier: Option<String>,
    pub audio_languages: Vec<String>,
    pub edition: Option<String>,
    pub size_bytes: i64,
}

/// The versions of one title and the plan for them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleVersionSlotPlan {
    pub title_id: String,
    pub title_name: String,
    /// The title's quality profiles in order, main first.
    pub slots: Vec<VersionSlotPlanSlot>,
    /// Every file the plan names, by id.
    pub files: Vec<VersionSlotPlanFile>,
    pub plan: TitlePlan,
    /// Folders a scan found for the title beside the one it owns. Their
    /// files are not in the catalog, so the plan cannot classify them.
    pub outside_folders: Vec<VersionOutsideFolder>,
}

/// A page of the versions report, by title name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionSlotPlanPage {
    pub titles: Vec<TitleVersionSlotPlan>,
    /// Where the next page starts; `None` after the last one.
    pub next: Option<VersionFactsCursor>,
}

/// The opaque form of a page cursor: the length of the title id, the title
/// id, then the name the page is ordered by. A name can hold any character,
/// so the id is told apart by its length rather than by a separator.
pub fn encode_version_slot_plan_cursor(cursor: &VersionFactsCursor) -> String {
    URL_SAFE_NO_PAD.encode(format!(
        "{}.{}{}",
        cursor.title_id.len(),
        cursor.title_id,
        cursor.name_key
    ))
}

/// The page cursor a client sent back, or `VERSION_PLAN_CURSOR_INVALID`.
pub fn decode_version_slot_plan_cursor(cursor: &str) -> AppResult<VersionFactsCursor> {
    fn parts(cursor: &str) -> Option<VersionFactsCursor> {
        if cursor.len() > VERSION_SLOT_PLAN_CURSOR_MAX_LEN {
            return None;
        }
        let text = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
        let (id_len, rest) = text.split_once('.')?;
        let id_len = id_len.parse::<usize>().ok()?;
        if id_len == 0 || id_len > rest.len() || !rest.is_char_boundary(id_len) {
            return None;
        }
        let (title_id, name_key) = rest.split_at(id_len);
        Some(VersionFactsCursor {
            name_key: name_key.to_string(),
            title_id: title_id.to_string(),
        })
    }
    parts(cursor).ok_or_else(|| {
        AppError::validation_refused(refusal::CURSOR_INVALID, "the page cursor is not valid")
    })
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// The file's name without its folder and without its extension.
fn file_stem(file_path: &str) -> &str {
    let name = crate::types::file_name_only(file_path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// A stored file as the plan reads it: the quality the catalog holds for it,
/// then its resolution, then the one its name states; the audio languages of
/// its analysis; and the edition the catalog holds, else the one its name
/// states. The name is the stored path's, so nothing is read from disk.
fn plan_file(facts: &VersionFileFacts) -> (PlanFile, VersionSlotPlanFile) {
    let stored_quality =
        non_blank(facts.quality_label.as_deref()).or(non_blank(facts.resolution.as_deref()));
    let stored_edition = non_blank(facts.edition.as_deref());
    let parsed = (stored_quality.is_none() || stored_edition.is_none())
        .then(|| crate::release_parser::parse_release_metadata(file_stem(&facts.file_path)));
    let quality_tier = crate::quality_profile::normalize_quality_tier(
        stored_quality.or(parsed
            .as_ref()
            .and_then(|parsed| non_blank(parsed.quality.as_deref()))),
    );
    let edition = stored_edition
        .or(parsed
            .as_ref()
            .and_then(|parsed| non_blank(parsed.edition.as_deref())))
        .map(str::to_string);
    let audio_languages =
        crate::normalize_detected_audio_languages(facts.audio_languages.iter().map(String::as_str));
    (
        PlanFile {
            file_id: facts.file_id.clone(),
            profile_slot: facts.profile_slot.clone(),
            role: facts.role,
            quality_tier: quality_tier.clone(),
            audio_languages: audio_languages.clone(),
            edition: edition.clone(),
            size_bytes: facts.size_bytes,
        },
        VersionSlotPlanFile {
            file_id: facts.file_id.clone(),
            file_name: crate::types::file_name_only(&facts.file_path).to_string(),
            quality_tier,
            audio_languages,
            edition,
            size_bytes: facts.size_bytes,
        },
    )
}

/// A quality profile as the plan reads it.
fn plan_slot(
    profile_slot: ProfileSlot,
    profile: &QualityProfile,
    placement: ProfileSlotPlacement,
) -> (PlanSlot, VersionSlotPlanSlot) {
    (
        PlanSlot {
            profile_slot: profile_slot.clone(),
            quality_tiers: profile.criteria.quality_tiers.clone(),
            required_audio_languages: crate::normalize_required_audio_languages(
                profile.criteria.required_audio_languages.clone(),
            ),
            cutoff_tier: profile.criteria.cutoff_tier.clone(),
            allow_upgrades: profile.criteria.allow_upgrades,
            placement,
        },
        VersionSlotPlanSlot {
            profile_slot,
            quality_profile_id: Some(profile.id.clone()),
            quality_profile_name: Some(profile.name.clone()),
            placement,
        },
    )
}

/// The plan of one title from its facts and its quality profiles in order.
/// `slots` is `None` when the main quality profile could not be resolved:
/// the title's files are then listed and left as they are.
fn title_plan(
    facts: VersionTitleFacts,
    slots: Option<Vec<(PlanSlot, VersionSlotPlanSlot)>>,
) -> TitleVersionSlotPlan {
    let mut files: Vec<VersionSlotPlanFile> = Vec::new();
    let units = facts
        .units
        .iter()
        .map(|unit| PlanUnit {
            key: unit.key.clone(),
            files: unit
                .files
                .iter()
                .map(|file| {
                    let (planned, shown) = plan_file(file);
                    files.push(shown);
                    planned
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.file_id.cmp(&right.file_id));
    files.dedup_by(|later, earlier| later.file_id == earlier.file_id);

    let (plan, slots) = match slots {
        Some(slots) => {
            let (plan_slots, shown): (Vec<_>, Vec<_>) = slots.into_iter().unzip();
            (plan::plan_title(&plan_slots, &units), shown)
        }
        None => (
            plan::keep_title_as_is(&units, plan::reasons::MAIN_PROFILE_UNRESOLVED),
            vec![VersionSlotPlanSlot {
                profile_slot: ProfileSlot::main(),
                quality_profile_id: None,
                quality_profile_name: None,
                placement: ProfileSlotPlacement::SameFolder,
            }],
        ),
    };
    TitleVersionSlotPlan {
        title_id: facts.title_id,
        title_name: facts.title_name,
        slots,
        files,
        plan,
        outside_folders: facts.outside_folders,
    }
}

/// What decides a title's main quality profile within one library: its own
/// choice, carried by a tag, and its facet.
fn main_profile_choice(tags: &[String], facet: &MediaFacet) -> (String, &'static str) {
    let choice = tags
        .iter()
        .find(|tag| tag.starts_with(crate::media_requests::TITLE_QUALITY_PROFILE_TAG_PREFIX))
        .cloned()
        .unwrap_or_default();
    (choice, facet.as_str())
}

impl AppUseCase {
    /// One page of the versions report of a library: its titles that keep
    /// several files for one film or episode, or a version in another folder,
    /// by name, each with a dry-run plan that sorts its files into its
    /// quality profiles. Requires permission to manage the library's titles.
    ///
    /// Nothing is changed. `first` defaults to
    /// [`VERSION_SLOT_PLAN_DEFAULT_TITLES`] and is held to
    /// [`VERSION_SLOT_PLAN_MAX_TITLES`]; a page also ends early once it holds
    /// enough files.
    pub async fn library_version_slot_plan(
        &self,
        actor: &User,
        library_id: &str,
        after: Option<VersionFactsCursor>,
        first: Option<usize>,
    ) -> AppResult<VersionSlotPlanPage> {
        self.require_library_permission(
            actor,
            library_id,
            scryer_domain::LibraryPermission::ManageTitles,
        )
        .await?;
        let facts = self
            .services
            .library
            .quality_profile_slots
            .version_facts_page(&VersionFactsRequest {
                library_id: library_id.to_string(),
                after,
                titles: first
                    .unwrap_or(VERSION_SLOT_PLAN_DEFAULT_TITLES)
                    .clamp(1, VERSION_SLOT_PLAN_MAX_TITLES),
                files: VERSION_SLOT_PLAN_PAGE_FILES,
            })
            .await?;
        if facts.titles.is_empty() {
            return Ok(VersionSlotPlanPage {
                titles: Vec::new(),
                next: facts.next,
            });
        }

        let title_ids = facts
            .titles
            .iter()
            .map(|title| title.title_id.clone())
            .collect::<Vec<_>>();
        let titles = self
            .services
            .catalog
            .titles
            .get_by_ids(&title_ids)
            .await?
            .into_iter()
            .filter(|title| title.library_id == library_id)
            .map(|title| (title.id.clone(), title))
            .collect::<HashMap<_, _>>();
        let mut added = if self.added_profile_keys().await?.is_empty() {
            HashMap::new()
        } else {
            self.services
                .library
                .quality_profile_slots
                .effective_profile_slots_for_titles(&title_ids)
                .await?
        };
        let catalog = if added.values().any(|slots| slots.len() > 1) {
            self.load_quality_profiles().await?
        } else {
            Vec::new()
        };

        // One resolution per distinct title choice, not per title.
        let mut main_profiles: HashMap<(String, &'static str), Option<QualityProfile>> =
            HashMap::new();
        let mut planned = Vec::with_capacity(facts.titles.len());
        for title_facts in facts.titles {
            // A title removed since the page was read is left out.
            let Some(title) = titles.get(&title_facts.title_id) else {
                continue;
            };
            let choice = main_profile_choice(&title.tags, &title.facet);
            let resolved = main_profiles.get(&choice).cloned();
            let main = match resolved {
                Some(main) => main,
                None => {
                    let main = match self.resolve_quality_profile_for_title(title).await {
                        Ok(profile) => Some(profile),
                        Err(error) => {
                            tracing::debug!(
                                title_id = title.id.as_str(),
                                error = %error,
                                "the main quality profile could not be resolved for the versions report"
                            );
                            None
                        }
                    };
                    main_profiles.insert(choice, main.clone());
                    main
                }
            };
            let slots = match main {
                None => None,
                Some(main) => {
                    let mut slots = vec![plan_slot(
                        ProfileSlot::main(),
                        &main,
                        ProfileSlotPlacement::SameFolder,
                    )];
                    for slot in added.remove(&title.id).unwrap_or_default() {
                        let EffectiveProfileSlot::Added {
                            profile_slot,
                            quality_profile_id,
                            placement,
                        } = slot
                        else {
                            continue;
                        };
                        // An added profile whose quality profile is gone
                        // keeps no file apart.
                        if let Some(profile) = crate::settings::runtime::quality_profile_by_id(
                            &catalog,
                            &quality_profile_id,
                        )? {
                            slots.push(plan_slot(profile_slot, profile, placement));
                        }
                    }
                    Some(slots)
                }
            };
            planned.push(title_plan(title_facts, slots));
        }
        Ok(VersionSlotPlanPage {
            titles: planned,
            next: facts.next,
        })
    }

    /// How many titles the versions report of a library lists. Requires
    /// permission to manage the library's titles. Counted on request only:
    /// it reads every title of the library through its indexes.
    pub async fn library_version_slot_plan_totals(
        &self,
        actor: &User,
        library_id: &str,
    ) -> AppResult<VersionFactsTotals> {
        self.require_library_permission(
            actor,
            library_id,
            scryer_domain::LibraryPermission::ManageTitles,
        )
        .await?;
        self.services
            .library
            .quality_profile_slots
            .version_facts_totals(library_id)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scryer_domain::version_slot_plan::{
        PlanAction, PlanFileRole, PlanUnitKey, VersionUnitFacts, reasons,
    };

    fn stored(id: &str, path: &str, role: PlanFileRole) -> VersionFileFacts {
        VersionFileFacts {
            file_id: id.to_string(),
            file_path: path.to_string(),
            profile_slot: ProfileSlot::main(),
            role,
            quality_label: None,
            resolution: None,
            edition: None,
            audio_languages: Vec::new(),
            size_bytes: 10,
        }
    }

    fn profile(id: &str, tiers: &[&str], languages: &[&str]) -> QualityProfile {
        let mut profile = crate::builtin_default_quality_profile();
        profile.id = id.to_string();
        profile.name = id.to_uppercase();
        profile.criteria.quality_tiers = tiers.iter().map(ToString::to_string).collect();
        profile.criteria.required_audio_languages =
            languages.iter().map(ToString::to_string).collect();
        profile.criteria.cutoff_tier = None;
        profile.criteria.allow_upgrades = true;
        profile
    }

    fn film(title_id: &str, files: Vec<VersionFileFacts>) -> VersionTitleFacts {
        VersionTitleFacts {
            title_id: title_id.to_string(),
            title_name: format!("Title {title_id}"),
            name_key: format!("title {title_id}"),
            units: vec![VersionUnitFacts {
                key: PlanUnitKey::film(),
                files,
            }],
            outside_folders: Vec::new(),
        }
    }

    #[test]
    fn a_cursor_round_trips_whatever_the_name_holds() {
        for (name_key, title_id) in [
            ("tide chart", "title-1"),
            ("", "t"),
            (
                "3.10 to yuma. part 2",
                "0193f0a2-7c1e-7b0a-9a51-6f3a8c2d4e5f",
            ),
            ("o.5 açaí 東京", "id.with.dots"),
        ] {
            let cursor = VersionFactsCursor {
                name_key: name_key.to_string(),
                title_id: title_id.to_string(),
            };
            let opaque = encode_version_slot_plan_cursor(&cursor);
            assert_eq!(decode_version_slot_plan_cursor(&opaque).unwrap(), cursor);
        }
    }

    #[test]
    fn a_cursor_the_report_did_not_return_is_refused_with_its_code() {
        let long = "A".repeat(VERSION_SLOT_PLAN_CURSOR_MAX_LEN + 1);
        for cursor in [
            "",
            "not base64 !",
            // "tide chart": no id length.
            "dGlkZSBjaGFydA",
            // "0.title": an empty id.
            "MC50aXRsZQ",
            // "99.title": an id longer than the text.
            "OTkudGl0bGU",
            // "x.title": a length that is not a number.
            "eC50aXRsZQ",
            // "1.é": a length that cuts a character in two.
            "MS7DqQ",
            long.as_str(),
        ] {
            let error = decode_version_slot_plan_cursor(cursor).unwrap_err();
            assert_eq!(
                error.validation_reason(),
                Some(refusal::CURSOR_INVALID),
                "cursor {cursor:?}"
            );
        }
    }

    #[test]
    fn every_reason_of_the_report_is_distinct_and_named_for_its_area() {
        let all = reasons::ALL
            .iter()
            .chain(refusal::ALL)
            .copied()
            .collect::<Vec<_>>();
        let distinct = all.iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(distinct.len(), all.len());
        for reason in all {
            assert!(reason.starts_with("VERSION_PLAN_"), "{reason}");
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{reason}"
            );
        }
    }

    #[test]
    fn the_stored_quality_wins_over_the_resolution_and_the_name() {
        let mut file = stored(
            "a",
            "/library/Tide Chart (2023)/Tide.Chart.2023.720p.WEB-DL.x264-GRP.mkv",
            PlanFileRole::Primary,
        );
        file.quality_label = Some(" 2160p ".into());
        file.resolution = Some("1080p".into());
        assert_eq!(plan_file(&file).0.quality_tier.as_deref(), Some("2160P"));

        file.quality_label = Some("  ".into());
        assert_eq!(plan_file(&file).0.quality_tier.as_deref(), Some("1080P"));

        file.resolution = None;
        assert_eq!(plan_file(&file).0.quality_tier.as_deref(), Some("720P"));
    }

    #[test]
    fn a_file_with_no_quality_anywhere_has_none() {
        let file = stored(
            "a",
            "/library/Tide Chart/tide chart.mkv",
            PlanFileRole::Primary,
        );
        let (planned, shown) = plan_file(&file);
        assert_eq!(planned.quality_tier, None);
        assert_eq!(shown.file_name, "tide chart.mkv");
        assert!(planned.audio_languages.is_empty());
    }

    #[test]
    fn the_edition_comes_from_the_catalog_then_from_the_name() {
        let mut file = stored(
            "a",
            "/library/Tide Chart (2023)/Tide.Chart.2023.EXTENDED.1080p.WEB-DL.x264-GRP.mkv",
            PlanFileRole::Additional,
        );
        file.resolution = Some("1080p".into());
        assert_eq!(plan_file(&file).0.edition.as_deref(), Some("Extended"));

        file.edition = Some("Director's Cut".into());
        assert_eq!(
            plan_file(&file).0.edition.as_deref(),
            Some("Director's Cut")
        );

        let plain = stored(
            "b",
            "/library/Tide Chart (2023)/Tide.Chart.2023.1080p.WEB-DL.x264-GRP.mkv",
            PlanFileRole::Primary,
        );
        assert_eq!(plan_file(&plain).0.edition, None);
    }

    #[test]
    fn audio_languages_are_read_in_the_catalog_spelling_of_a_language() {
        let mut file = stored("a", "/library/a.mkv", PlanFileRole::Primary);
        file.audio_languages = vec!["pt".into(), "por".into(), "und".into(), "ja".into()];
        let (planned, shown) = plan_file(&file);
        assert_eq!(planned.audio_languages, ["por", "jpn"]);
        assert_eq!(shown.audio_languages, planned.audio_languages);
    }

    #[test]
    fn a_title_is_planned_against_its_profiles_in_order() {
        let uhd_key = ProfileSlot::new_added();
        let mut hd = stored("hd", "/library/t/hd.mkv", PlanFileRole::Primary);
        hd.resolution = Some("1080p".into());
        hd.audio_languages = vec!["eng".into()];
        let mut uhd = stored("uhd", "/library/t/uhd.mkv", PlanFileRole::Additional);
        uhd.resolution = Some("2160p".into());
        uhd.audio_languages = vec!["eng".into()];

        let planned = title_plan(
            film("t", vec![uhd, hd]),
            Some(vec![
                plan_slot(
                    ProfileSlot::main(),
                    &profile("hd", &["1080P", "720P"], &[]),
                    ProfileSlotPlacement::SameFolder,
                ),
                plan_slot(
                    uhd_key.clone(),
                    &profile("uhd", &["2160P", "1080P"], &[]),
                    ProfileSlotPlacement::SameFolder,
                ),
            ]),
        );

        assert_eq!(
            planned
                .slots
                .iter()
                .map(|slot| slot.quality_profile_id.as_deref())
                .collect::<Vec<_>>(),
            [Some("hd"), Some("uhd")]
        );
        assert_eq!(
            planned
                .files
                .iter()
                .map(|file| (file.file_id.as_str(), file.quality_tier.as_deref()))
                .collect::<Vec<_>>(),
            [("hd", Some("1080P")), ("uhd", Some("2160P"))]
        );
        let moved = planned.plan.units[0]
            .files
            .iter()
            .find(|file| file.file_id == "uhd")
            .expect("planned");
        assert_eq!(moved.action, PlanAction::Move);
        assert_eq!(moved.suggested_slot, uhd_key);
        assert_eq!(moved.reason, reasons::MOVE_TO_MATCHING_SLOT);
    }

    #[test]
    fn a_title_without_a_main_profile_is_listed_and_left_as_it_is() {
        let mut hd = stored("hd", "/library/t/hd.mkv", PlanFileRole::Primary);
        hd.resolution = Some("1080p".into());

        let planned = title_plan(film("t", vec![hd]), None);

        assert_eq!(planned.slots.len(), 1);
        assert_eq!(planned.slots[0].quality_profile_id, None);
        assert_eq!(planned.files.len(), 1);
        let file = &planned.plan.units[0].files[0];
        assert_eq!(file.action, PlanAction::Keep);
        assert_eq!(file.reason, reasons::MAIN_PROFILE_UNRESOLVED);
        assert!(planned.plan.missing_slots.is_empty());
    }

    #[test]
    fn required_languages_are_read_in_the_same_spelling_as_the_files() {
        let (slot, shown) = plan_slot(
            ProfileSlot::main(),
            &profile("dub", &["1080P"], &["pt", "por"]),
            ProfileSlotPlacement::SameFolder,
        );
        assert_eq!(slot.required_audio_languages, ["por"]);
        assert_eq!(shown.quality_profile_name.as_deref(), Some("DUB"));
    }

    #[test]
    fn the_main_profile_is_resolved_once_per_title_choice() {
        let tagged = vec![
            "favourite".to_string(),
            format!(
                "{}uhd",
                crate::media_requests::TITLE_QUALITY_PROFILE_TAG_PREFIX
            ),
        ];
        let plain = vec!["favourite".to_string()];

        assert_eq!(
            main_profile_choice(&plain, &MediaFacet::Movie),
            (String::new(), "movie")
        );
        assert_eq!(
            main_profile_choice(&tagged, &MediaFacet::Movie),
            main_profile_choice(&tagged.clone(), &MediaFacet::Movie)
        );
        assert_ne!(
            main_profile_choice(&tagged, &MediaFacet::Movie),
            main_profile_choice(&plain, &MediaFacet::Movie)
        );
        assert_ne!(
            main_profile_choice(&plain, &MediaFacet::Movie),
            main_profile_choice(&plain, &MediaFacet::Anime)
        );
    }
}
