//! GraphQL surface of the versions report: the titles of a library that keep
//! several versions of a film or episode, each with a dry-run plan that sorts
//! its files into its quality profiles.
//!
//! Every payload is a projection of the application's plan. Nothing here
//! changes a file, a role or a quality profile.

use std::collections::HashMap;

use async_graphql::{ComplexObject, Context, Enum, ID, Result as GqlResult, SimpleObject};
use scryer_application::{
    TitleVersionSlotPlan, VersionSlotPlanFile, VersionSlotPlanPage, VersionSlotPlanSlot,
    encode_version_slot_plan_cursor,
};
use scryer_domain::version_slot_plan::{
    FilePlan, MissingSlot, PlanAction, PlanConflict, PlanFileRole, UnitPlan, UpgradeExposure,
    VersionFactsTotals, VersionOutsideFolder, reasons,
};
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};

use super::{Long, QualityProfilePlacementValue};

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(rename_items = "SCREAMING_SNAKE_CASE")]
/// What the versions plan suggests for a file.
pub enum VersionPlanActionValue {
    /// Leave the file under the quality profile it is filed under.
    Keep,
    /// File it under another quality profile of its title.
    Move,
}

impl From<PlanAction> for VersionPlanActionValue {
    fn from(value: PlanAction) -> Self {
        match value {
            PlanAction::Keep => Self::Keep,
            PlanAction::Move => Self::Move,
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(rename_items = "SCREAMING_SNAKE_CASE")]
/// The role a file has for one film or episode under its quality profile.
pub enum VersionPlanFileRoleValue {
    /// The quality profile's file: the one an upgrade replaces.
    Primary,
    /// Another file kept beside it, which no upgrade replaces.
    Additional,
}

impl From<PlanFileRole> for VersionPlanFileRoleValue {
    fn from(value: PlanFileRole) -> Self {
        match value {
            PlanFileRole::Primary => Self::Primary,
            PlanFileRole::Additional => Self::Additional,
        }
    }
}

#[derive(Enum, Copy, Clone, Eq, PartialEq)]
#[graphql(rename_items = "SCREAMING_SNAKE_CASE")]
/// Whether an automatic upgrade could replace a file once the plan is applied.
pub enum VersionPlanUpgradeExposureValue {
    /// An additional file, which no upgrade replaces.
    Protected,
    /// The file of a quality profile that has reached its cutoff or does not
    /// upgrade. A better copy of the same quality still replaces it.
    Replaceable,
    /// The file of a quality profile that still looks for a better one. The
    /// next accepted download replaces it.
    UpgradeWanted,
    /// The file under a key its title no longer keeps files under. Nothing is
    /// acquired for it.
    Untracked,
}

impl From<UpgradeExposure> for VersionPlanUpgradeExposureValue {
    fn from(value: UpgradeExposure) -> Self {
        match value {
            UpgradeExposure::Protected => Self::Protected,
            UpgradeExposure::Replaceable => Self::Replaceable,
            UpgradeExposure::UpgradeWanted => Self::UpgradeWanted,
            UpgradeExposure::Untracked => Self::Untracked,
        }
    }
}

#[derive(SimpleObject, Clone)]
/// One quality profile a title keeps files under, as the versions plan read it.
pub struct VersionPlanQualityProfilePayload {
    /// Opaque key of this quality profile on the title; empty for the main
    /// quality profile.
    pub key: String,
    /// Whether this is the title's main quality profile.
    pub is_main: bool,
    /// The quality profile behind the key, or null when it could not be
    /// resolved.
    pub quality_profile_id: Option<ID>,
    /// Name of the quality profile, or null when it could not be resolved.
    pub quality_profile_name: Option<String>,
    /// Where the quality profile's files are kept.
    pub placement: QualityProfilePlacementValue,
}

impl From<VersionSlotPlanSlot> for VersionPlanQualityProfilePayload {
    fn from(slot: VersionSlotPlanSlot) -> Self {
        Self {
            is_main: slot.profile_slot.is_main(),
            key: slot.profile_slot.as_str().to_string(),
            quality_profile_id: slot.quality_profile_id.map(Into::into),
            quality_profile_name: slot.quality_profile_name,
            placement: slot.placement.into(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// One file of a film or episode with the facts the versions plan read for it
/// and what the plan suggests.
pub struct VersionPlanFilePayload {
    /// ID of the media file.
    pub file_id: ID,
    /// The file's name without its folder.
    pub file_name: String,
    /// The file's quality tier, or null when the catalog holds none.
    pub quality_tier: Option<String>,
    /// The audio languages the file's analysis found; empty when the file
    /// was not analysed.
    pub audio_languages: Vec<String>,
    /// The file's edition, such as an extended cut, or null when it has none.
    pub edition: Option<String>,
    /// Size of the file in bytes.
    pub size_bytes: Long,
    /// Key of the quality profile the file is filed under now.
    pub current_key: String,
    /// The role the file has now.
    pub current_role: VersionPlanFileRoleValue,
    /// Key of the quality profile the plan files it under; the current key
    /// when the file stays.
    pub suggested_key: String,
    /// The role the file would have. A file that stays keeps its role.
    pub suggested_role: VersionPlanFileRoleValue,
    /// What the plan suggests for the file.
    pub action: VersionPlanActionValue,
    /// Stable code of why, such as `VERSION_PLAN_ALREADY_IN_SLOT`.
    pub reason: String,
    /// Whether an automatic upgrade could replace the file once the plan is
    /// applied.
    pub upgrade_exposure: VersionPlanUpgradeExposureValue,
}

impl VersionPlanFilePayload {
    fn from_plan(plan: FilePlan, facts: Option<&VersionSlotPlanFile>) -> Self {
        Self {
            file_name: facts.map(|file| file.file_name.clone()).unwrap_or_default(),
            quality_tier: facts.and_then(|file| file.quality_tier.clone()),
            audio_languages: facts
                .map(|file| file.audio_languages.clone())
                .unwrap_or_default(),
            edition: facts.and_then(|file| file.edition.clone()),
            size_bytes: Long::from(facts.map_or(0, |file| file.size_bytes)),
            file_id: plan.file_id.into(),
            current_key: plan.current_slot.as_str().to_string(),
            current_role: plan.current_role.into(),
            suggested_key: plan.suggested_slot.as_str().to_string(),
            suggested_role: plan.suggested_role.into(),
            action: plan.action.into(),
            reason: plan.reason.to_string(),
            upgrade_exposure: plan.upgrade_exposure.into(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// More than one file of a film or episode under one quality profile.
pub struct VersionPlanConflictPayload {
    /// Stable code of the conflict, such as `VERSION_PLAN_SLOT_CONTENDED`.
    pub reason: String,
    /// Key of the quality profile the files meet.
    pub key: String,
    /// The quality profile's file first, then the others.
    pub file_ids: Vec<ID>,
}

impl From<PlanConflict> for VersionPlanConflictPayload {
    fn from(conflict: PlanConflict) -> Self {
        Self {
            reason: conflict.reason.to_string(),
            key: conflict.profile_slot.as_str().to_string(),
            file_ids: conflict.file_ids.into_iter().map(ID::from).collect(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// The files a title keeps for one film or episode, and the plan for them.
pub struct VersionPlanUnitPayload {
    /// ID of the episode, or null for a film's own files.
    pub episode_id: Option<ID>,
    /// Season of the episode, or null for a film.
    pub season_number: Option<String>,
    /// Number of the episode in its season, or null for a film.
    pub episode_number: Option<String>,
    /// The files, by suggested quality profile in the title's order, the
    /// profile's file first.
    pub files: Vec<VersionPlanFilePayload>,
    /// The quality profiles more than one of the files meets.
    pub conflicts: Vec<VersionPlanConflictPayload>,
}

impl VersionPlanUnitPayload {
    fn from_plan(unit: UnitPlan, facts: &HashMap<&str, &VersionSlotPlanFile>) -> Self {
        Self {
            episode_id: unit.key.episode_id.map(Into::into),
            season_number: unit.key.season_number,
            episode_number: unit.key.episode_number,
            files: unit
                .files
                .into_iter()
                .map(|file| {
                    let facts = facts.get(file.file_id.as_str()).copied();
                    VersionPlanFilePayload::from_plan(file, facts)
                })
                .collect(),
            conflicts: unit.conflicts.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// A quality profile a title would need to keep a version apart from the
/// others. The plan only names it; nothing adds it.
pub struct VersionPlanMissingQualityProfilePayload {
    /// Stable code of why, such as `VERSION_PLAN_SLOT_MISSING`.
    pub reason: String,
    /// The quality tier the profile would list first.
    pub quality_tier: String,
    /// The audio languages that tell the version from the one holding its
    /// quality profile; empty when the quality alone does.
    pub audio_languages: Vec<String>,
    /// The files that would be filed under it.
    pub file_ids: Vec<ID>,
}

impl From<MissingSlot> for VersionPlanMissingQualityProfilePayload {
    fn from(missing: MissingSlot) -> Self {
        Self {
            reason: missing.reason.to_string(),
            quality_tier: missing.quality_tier,
            audio_languages: missing.audio_languages,
            file_ids: missing.file_ids.into_iter().map(ID::from).collect(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// A folder a scan found for a title beside the one the title owns. Its files
/// are not in the catalog, so the plan cannot classify them.
pub struct VersionPlanOutsideFolderPayload {
    /// Stable code of the condition: `VERSION_PLAN_VERSION_IN_ANOTHER_FOLDER`.
    pub reason: String,
    /// ID of the unmatched item the scan recorded for the folder.
    pub item_id: ID,
    /// Path of the folder or file the scan found.
    pub path: String,
    /// Size the scan recorded in bytes, or null when it recorded none.
    pub size_bytes: Option<Long>,
}

impl From<VersionOutsideFolder> for VersionPlanOutsideFolderPayload {
    fn from(folder: VersionOutsideFolder) -> Self {
        Self {
            reason: reasons::VERSION_IN_ANOTHER_FOLDER.to_string(),
            item_id: folder.item_id.into(),
            path: folder.item_path,
            size_bytes: folder.size_bytes.map(Long::from),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// The versions of one title and the dry-run plan for them.
pub struct VersionPlanTitlePayload {
    /// ID of the title.
    pub title_id: ID,
    /// Name of the title.
    pub title_name: String,
    /// The title's quality profiles in order, main first.
    pub quality_profiles: Vec<VersionPlanQualityProfilePayload>,
    /// Each film or episode that has files, films first, then episodes by
    /// season and episode number.
    pub units: Vec<VersionPlanUnitPayload>,
    /// The quality profiles the title would need to keep each version apart.
    pub missing_quality_profiles: Vec<VersionPlanMissingQualityProfilePayload>,
    /// Versions a scan found in another folder than the title's own.
    pub outside_folders: Vec<VersionPlanOutsideFolderPayload>,
}

impl From<TitleVersionSlotPlan> for VersionPlanTitlePayload {
    fn from(title: TitleVersionSlotPlan) -> Self {
        // One lookup table per title, so a file's facts cost no scan.
        let facts = title
            .files
            .iter()
            .map(|file| (file.file_id.as_str(), file))
            .collect::<HashMap<_, _>>();
        let units = title
            .plan
            .units
            .into_iter()
            .map(|unit| VersionPlanUnitPayload::from_plan(unit, &facts))
            .collect();
        Self {
            title_id: title.title_id.into(),
            title_name: title.title_name,
            quality_profiles: title.slots.into_iter().map(Into::into).collect(),
            units,
            missing_quality_profiles: title
                .plan
                .missing_slots
                .into_iter()
                .map(Into::into)
                .collect(),
            outside_folders: title.outside_folders.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(SimpleObject, Clone)]
/// How many titles a library's versions report lists.
pub struct VersionPlanTotalsPayload {
    /// Titles that keep several files for one film or episode, or a version
    /// in another folder.
    pub titles: Long,
    /// Of those, the titles with a version in another folder.
    pub titles_with_outside_folder: Long,
}

impl From<VersionFactsTotals> for VersionPlanTotalsPayload {
    fn from(totals: VersionFactsTotals) -> Self {
        Self {
            titles: Long::from_u64_saturating(totals.titles),
            titles_with_outside_folder: Long::from_u64_saturating(
                totals.titles_with_outside_folder,
            ),
        }
    }
}

#[derive(SimpleObject, Clone)]
#[graphql(complex)]
/// A page of a library's versions report, by title name.
pub struct VersionPlanPagePayload {
    /// The titles of the page.
    pub items: Vec<VersionPlanTitlePayload>,
    /// Cursor of the next page, or null on the last page.
    pub next_cursor: Option<String>,
    /// The library the report is of, which `totals` counts.
    #[graphql(skip)]
    pub library_id: String,
}

impl VersionPlanPagePayload {
    /// The payload of a page of `library_id`.
    pub fn from_page(library_id: String, page: VersionSlotPlanPage) -> Self {
        Self {
            next_cursor: page.next.as_ref().map(encode_version_slot_plan_cursor),
            items: page.titles.into_iter().map(Into::into).collect(),
            library_id,
        }
    }

    /// A page that holds nothing, for a selection that asks for no title.
    pub fn without_items(library_id: String) -> Self {
        Self {
            items: Vec::new(),
            next_cursor: None,
            library_id,
        }
    }
}

#[ComplexObject]
impl VersionPlanPagePayload {
    /// How many titles the whole report lists, whatever the page. Counted
    /// only when selected, and it reads every title of the library, so ask
    /// for it once rather than on each page.
    async fn totals(&self, ctx: &Context<'_>) -> GqlResult<VersionPlanTotalsPayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        app.library_version_slot_plan_totals(&actor, &self.library_id)
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scryer_domain::version_slot_plan::{PlanUnitKey, TitlePlan};
    use scryer_domain::{ProfileSlot, ProfileSlotPlacement};

    fn file_plan(file_id: &str, role: PlanFileRole, reason: &'static str) -> FilePlan {
        FilePlan {
            file_id: file_id.to_string(),
            current_slot: ProfileSlot::main(),
            current_role: role,
            suggested_slot: ProfileSlot::main(),
            suggested_role: role,
            action: PlanAction::Keep,
            reason,
            upgrade_exposure: match role {
                PlanFileRole::Primary => UpgradeExposure::UpgradeWanted,
                PlanFileRole::Additional => UpgradeExposure::Protected,
            },
        }
    }

    #[test]
    fn a_title_payload_joins_each_planned_file_with_its_facts() {
        let title = TitleVersionSlotPlan {
            title_id: "title-1".into(),
            title_name: "Tide Chart".into(),
            slots: vec![VersionSlotPlanSlot {
                profile_slot: ProfileSlot::main(),
                quality_profile_id: Some("hd".into()),
                quality_profile_name: Some("HD".into()),
                placement: ProfileSlotPlacement::SameFolder,
            }],
            files: vec![
                VersionSlotPlanFile {
                    file_id: "a".into(),
                    file_name: "tide chart 1080p.mkv".into(),
                    quality_tier: Some("1080P".into()),
                    audio_languages: vec!["jpn".into()],
                    edition: None,
                    size_bytes: 5_000_000_000,
                },
                VersionSlotPlanFile {
                    file_id: "b".into(),
                    file_name: "tide chart 2160p.mkv".into(),
                    quality_tier: Some("2160P".into()),
                    audio_languages: Vec::new(),
                    edition: Some("Extended".into()),
                    size_bytes: 40_000_000_000,
                },
            ],
            plan: TitlePlan {
                units: vec![UnitPlan {
                    key: PlanUnitKey::film(),
                    files: vec![
                        file_plan("a", PlanFileRole::Primary, reasons::ALREADY_IN_SLOT),
                        file_plan("b", PlanFileRole::Additional, reasons::NO_MATCHING_SLOT),
                    ],
                    conflicts: vec![PlanConflict {
                        reason: reasons::SLOT_CONTENDED,
                        profile_slot: ProfileSlot::main(),
                        file_ids: vec!["a".into(), "b".into()],
                    }],
                }],
                missing_slots: vec![MissingSlot {
                    reason: reasons::SLOT_MISSING,
                    quality_tier: "2160P".into(),
                    audio_languages: Vec::new(),
                    file_ids: vec!["b".into()],
                }],
            },
            outside_folders: vec![VersionOutsideFolder {
                item_id: "item-1".into(),
                item_path: "/library/Tide Chart 4K".into(),
                size_bytes: None,
            }],
        };

        let payload = VersionPlanTitlePayload::from(title);

        assert_eq!(payload.quality_profiles.len(), 1);
        assert!(payload.quality_profiles[0].is_main);
        assert_eq!(payload.quality_profiles[0].key, "");
        let unit = &payload.units[0];
        assert!(unit.episode_id.is_none());
        assert_eq!(unit.files[0].file_name, "tide chart 1080p.mkv");
        assert_eq!(unit.files[0].audio_languages, vec!["jpn".to_string()]);
        assert_eq!(unit.files[0].size_bytes.0, 5_000_000_000);
        assert_eq!(unit.files[0].reason, "VERSION_PLAN_ALREADY_IN_SLOT");
        assert_eq!(unit.files[1].file_name, "tide chart 2160p.mkv");
        assert_eq!(unit.files[1].edition.as_deref(), Some("Extended"));
        assert_eq!(unit.files[1].size_bytes.0, 40_000_000_000);
        assert!(unit.files[1].current_role == VersionPlanFileRoleValue::Additional);
        assert!(unit.files[1].upgrade_exposure == VersionPlanUpgradeExposureValue::Protected);
        assert_eq!(unit.conflicts[0].reason, "VERSION_PLAN_SLOT_CONTENDED");
        assert_eq!(unit.conflicts[0].file_ids.len(), 2);
        assert_eq!(payload.missing_quality_profiles[0].quality_tier, "2160P");
        assert_eq!(
            payload.outside_folders[0].reason,
            "VERSION_PLAN_VERSION_IN_ANOTHER_FOLDER"
        );
        assert!(payload.outside_folders[0].size_bytes.is_none());
    }

    #[test]
    fn a_page_payload_carries_an_opaque_cursor_only_when_there_is_a_next_page() {
        let last = VersionPlanPagePayload::from_page("library-1".into(), Default::default());
        assert!(last.items.is_empty());
        assert!(last.next_cursor.is_none());

        let cursor = scryer_domain::version_slot_plan::VersionFactsCursor {
            name_key: "tide chart".into(),
            title_id: "title-1".into(),
        };
        let more = VersionPlanPagePayload::from_page(
            "library-1".into(),
            VersionSlotPlanPage {
                titles: Vec::new(),
                next: Some(cursor.clone()),
            },
        );
        let opaque = more.next_cursor.expect("a next cursor");
        assert_eq!(
            scryer_application::decode_version_slot_plan_cursor(&opaque).unwrap(),
            cursor
        );
    }
}
