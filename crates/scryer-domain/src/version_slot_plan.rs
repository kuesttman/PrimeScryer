//! A dry-run plan that sorts the files a title already keeps for one film or
//! episode into the title's quality profiles.
//!
//! A title can keep several versions of the same film or episode: another
//! resolution, a dubbed and a subtitled copy, an alternate cut. Every file
//! found by a scan is filed under the main quality profile, so one of them is
//! primary and the rest are additional with nothing saying what they are. The
//! plan says, for each file, which of the title's quality profiles it meets,
//! and why.
//!
//! The plan is pure. It reads only its arguments, which are facts the catalog
//! already stores, and returns the same plan for the same facts in any order.
//! It moves, renames, promotes, demotes and deletes nothing, and it never
//! suggests any of the last three: a file that stays keeps its role, and a
//! file that moves arrives primary only where its new quality profile has no
//! primary file for that film or episode, as a move does.
//!
//! How a file meets a quality profile:
//!
//! 1. its quality is one of the profile's quality tiers;
//! 2. it carries every audio language the profile requires.
//!
//! Among the profiles a file meets, the one that lists its quality highest
//! wins, then the one that requires more audio languages, then the profile the
//! file is already filed under, then the title's own order (main first). A
//! file is never sent to a profile that only tolerates its quality while
//! another holds it higher: there it would be the file an upgrade replaces.
//!
//! An edition is not something a quality profile can require, so two cuts of
//! the same quality and languages meet the same profile. The second is
//! reported as an alternate edition and kept additional, never as a duplicate.

use crate::{ProfileSlot, ProfileSlotPlacement};

/// Stable names for what the plan says about a file, a contended quality
/// profile or a quality profile a title would need.
///
/// A name states the condition, never the wording, and is API once released.
pub mod reasons {
    /// The file meets the quality profile it is filed under, and no other
    /// profile of the title holds its quality higher.
    pub const ALREADY_IN_SLOT: &str = "VERSION_PLAN_ALREADY_IN_SLOT";
    /// The file meets another quality profile of the title better than the
    /// one it is filed under.
    pub const MOVE_TO_MATCHING_SLOT: &str = "VERSION_PLAN_MOVE_TO_MATCHING_SLOT";
    /// No quality profile of the title lists the file's quality with the
    /// audio languages it carries.
    pub const NO_MATCHING_SLOT: &str = "VERSION_PLAN_NO_MATCHING_SLOT";
    /// The file's quality profile already has another version of the film or
    /// episode as its file, and the two differ in quality or audio languages.
    pub const SLOT_HELD_BY_ANOTHER_VERSION: &str = "VERSION_PLAN_SLOT_HELD_BY_ANOTHER_VERSION";
    /// The file differs from its quality profile's file only by edition,
    /// which no quality profile can require.
    pub const ALTERNATE_EDITION: &str = "VERSION_PLAN_ALTERNATE_EDITION";
    /// The file has the same quality, audio languages and edition as its
    /// quality profile's file.
    pub const DUPLICATE_VERSION: &str = "VERSION_PLAN_DUPLICATE_VERSION";
    /// The catalog holds no quality for the file.
    pub const QUALITY_UNKNOWN: &str = "VERSION_PLAN_QUALITY_UNKNOWN";
    /// The catalog holds no audio language for the file, and one is needed to
    /// tell it from another version or to meet a quality profile.
    pub const AUDIO_LANGUAGES_UNKNOWN: &str = "VERSION_PLAN_AUDIO_LANGUAGES_UNKNOWN";
    /// The file would move to or from a quality profile kept under another
    /// root folder, which moves do not support.
    pub const SECOND_ROOT_UNSUPPORTED: &str = "VERSION_PLAN_SECOND_ROOT_UNSUPPORTED";
    /// More than one file of a film or episode belongs to one quality
    /// profile.
    pub const SLOT_CONTENDED: &str = "VERSION_PLAN_SLOT_CONTENDED";
    /// The title would need a quality profile it does not have to keep a
    /// version apart from the others.
    pub const SLOT_MISSING: &str = "VERSION_PLAN_SLOT_MISSING";
    /// A version of the title sits in another folder than the title's own,
    /// so the catalog holds no file for it.
    pub const VERSION_IN_ANOTHER_FOLDER: &str = "VERSION_PLAN_VERSION_IN_ANOTHER_FOLDER";
    /// The title's main quality profile could not be resolved, so none of
    /// its files is classified.
    pub const MAIN_PROFILE_UNRESOLVED: &str = "VERSION_PLAN_MAIN_PROFILE_UNRESOLVED";

    /// Every reason the plan reports.
    pub const ALL: &[&str] = &[
        ALREADY_IN_SLOT,
        MOVE_TO_MATCHING_SLOT,
        NO_MATCHING_SLOT,
        SLOT_HELD_BY_ANOTHER_VERSION,
        ALTERNATE_EDITION,
        DUPLICATE_VERSION,
        QUALITY_UNKNOWN,
        AUDIO_LANGUAGES_UNKNOWN,
        SECOND_ROOT_UNSUPPORTED,
        SLOT_CONTENDED,
        SLOT_MISSING,
        VERSION_IN_ANOTHER_FOLDER,
        MAIN_PROFILE_UNRESOLVED,
    ];
}

/// One quality profile a title keeps files under, as the plan reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanSlot {
    pub profile_slot: ProfileSlot,
    /// The profile's quality tiers, best first, in one spelling shared with
    /// [`PlanFile::quality_tier`].
    pub quality_tiers: Vec<String>,
    /// Audio languages a file must carry, in one spelling shared with
    /// [`PlanFile::audio_languages`].
    pub required_audio_languages: Vec<String>,
    /// The tier at which the profile stops looking for a better file; `None`
    /// is its best tier.
    pub cutoff_tier: Option<String>,
    pub allow_upgrades: bool,
    /// Where the profile keeps its files; the main profile's are in the
    /// title's own folder.
    pub placement: ProfileSlotPlacement,
}

/// The role a file has for one film or episode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlanFileRole {
    Primary,
    Additional,
}

/// What the catalog stores about one file of a film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanFile {
    pub file_id: String,
    /// The quality profile the file is filed under.
    pub profile_slot: ProfileSlot,
    pub role: PlanFileRole,
    /// `None` when the catalog holds no quality for the file.
    pub quality_tier: Option<String>,
    /// Empty when the catalog holds no audio language for the file.
    pub audio_languages: Vec<String>,
    /// `None` for the standard cut.
    pub edition: Option<String>,
    pub size_bytes: i64,
}

/// The film or episode a set of files are versions of.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlanUnitKey {
    /// `None` for a film.
    pub episode_id: Option<String>,
    pub season_number: Option<String>,
    pub episode_number: Option<String>,
}

impl PlanUnitKey {
    /// The key of a film's own files.
    pub fn film() -> Self {
        Self {
            episode_id: None,
            season_number: None,
            episode_number: None,
        }
    }

    /// Films first, then episodes by season and episode number, then id.
    fn order(&self) -> (bool, i64, i64, Option<&str>, Option<&str>, Option<&str>) {
        let number = |text: Option<&str>| {
            text.and_then(|text| text.trim().parse::<i64>().ok())
                .unwrap_or(i64::MAX)
        };
        (
            self.episode_id.is_some(),
            number(self.season_number.as_deref()),
            number(self.episode_number.as_deref()),
            self.season_number.as_deref(),
            self.episode_number.as_deref(),
            self.episode_id.as_deref(),
        )
    }
}

/// The files a title keeps for one film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanUnit {
    pub key: PlanUnitKey,
    pub files: Vec<PlanFile>,
}

/// What the plan suggests doing with a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlanAction {
    /// Leave the file under its quality profile.
    Keep,
    /// Move the file to [`FilePlan::suggested_slot`].
    Move,
}

/// Whether an automatic upgrade could replace a file once the plan is
/// applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UpgradeExposure {
    /// An additional file: never the file an upgrade replaces.
    Protected,
    /// The primary file of a quality profile that has reached its cutoff or
    /// does not upgrade: a better copy of the same quality still replaces
    /// it.
    Replaceable,
    /// The primary file of a quality profile that still looks for a better
    /// file: the next accepted download replaces it.
    UpgradeWanted,
    /// The primary file under a key the title no longer keeps files under:
    /// nothing is acquired for it.
    Untracked,
}

/// The plan for one file of one film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FilePlan {
    pub file_id: String,
    pub current_slot: ProfileSlot,
    pub current_role: PlanFileRole,
    /// The quality profile the file belongs to; its current one when it
    /// stays.
    pub suggested_slot: ProfileSlot,
    /// The role the file has once the plan is applied. A file that stays
    /// keeps its role.
    pub suggested_role: PlanFileRole,
    pub action: PlanAction,
    /// A code from [`reasons`].
    pub reason: &'static str,
    pub upgrade_exposure: UpgradeExposure,
}

/// More than one file of a film or episode under one quality profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanConflict {
    /// A code from [`reasons`].
    pub reason: &'static str,
    pub profile_slot: ProfileSlot,
    /// The profile's file first, then the others by id.
    pub file_ids: Vec<String>,
}

/// The plan for one film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnitPlan {
    pub key: PlanUnitKey,
    /// By suggested quality profile in the title's order, the profile's file
    /// first, then the others best first.
    pub files: Vec<FilePlan>,
    pub conflicts: Vec<PlanConflict>,
}

/// A quality profile the title would need to keep a version apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingSlot {
    /// A code from [`reasons`].
    pub reason: &'static str,
    pub quality_tier: String,
    /// The audio languages that tell the version from the one holding its
    /// quality profile; empty when the quality alone does.
    pub audio_languages: Vec<String>,
    /// The files that would be filed under it, by id.
    pub file_ids: Vec<String>,
}

/// The plan for one title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TitlePlan {
    /// Films first, then episodes by season and episode number.
    pub units: Vec<UnitPlan>,
    /// By quality tier, then audio languages.
    pub missing_slots: Vec<MissingSlot>,
}

/// Where a file goes, from its own facts and the title's quality profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placement {
    /// The file meets the quality profile at this index of the title's.
    Slot { index: usize, tier_index: usize },
    /// The file stays where it is, for this reason.
    Stays(&'static str),
}

fn same_text(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

fn tier_index(slot: &PlanSlot, tier: &str) -> Option<usize> {
    slot.quality_tiers
        .iter()
        .position(|listed| same_text(listed, tier))
}

fn carries_language(languages: &[String], language: &str) -> bool {
    languages.iter().any(|carried| same_text(carried, language))
}

fn place(file: &PlanFile, slots: &[PlanSlot]) -> Placement {
    let Some(tier) = file
        .quality_tier
        .as_deref()
        .filter(|tier| !tier.trim().is_empty())
    else {
        return Placement::Stays(reasons::QUALITY_UNKNOWN);
    };
    // (tier index, required languages, not the current profile, order)
    let mut best: Option<(usize, std::cmp::Reverse<usize>, bool, usize)> = None;
    let mut languages_needed = false;
    for (index, slot) in slots.iter().enumerate() {
        let Some(tier_index) = tier_index(slot, tier) else {
            continue;
        };
        if !slot.required_audio_languages.is_empty() && file.audio_languages.is_empty() {
            languages_needed = true;
            continue;
        }
        if !slot
            .required_audio_languages
            .iter()
            .all(|language| carries_language(&file.audio_languages, language))
        {
            continue;
        }
        let rank = (
            tier_index,
            std::cmp::Reverse(slot.required_audio_languages.len()),
            slot.profile_slot != file.profile_slot,
            index,
        );
        if best.is_none_or(|current| rank < current) {
            best = Some(rank);
        }
    }
    // A profile that requires a language might be the file's own: without
    // the language no other profile is suggested in its place.
    if languages_needed {
        return Placement::Stays(reasons::AUDIO_LANGUAGES_UNKNOWN);
    }
    let Some((tier_index, _, _, index)) = best else {
        return Placement::Stays(reasons::NO_MATCHING_SLOT);
    };
    let target = &slots[index];
    if target.profile_slot != file.profile_slot {
        let current_placement = slots
            .iter()
            .find(|slot| slot.profile_slot == file.profile_slot)
            .map(|slot| slot.placement);
        if target.placement == ProfileSlotPlacement::SecondRoot
            || current_placement == Some(ProfileSlotPlacement::SecondRoot)
        {
            return Placement::Stays(reasons::SECOND_ROOT_UNSUPPORTED);
        }
    }
    Placement::Slot { index, tier_index }
}

fn language_set(languages: &[String]) -> Vec<String> {
    let mut set = languages
        .iter()
        .map(|language| language.trim().to_ascii_lowercase())
        .filter(|language| !language.is_empty())
        .collect::<Vec<_>>();
    set.sort();
    set.dedup();
    set
}

fn edition_key(edition: Option<&str>) -> String {
    edition
        .map(|edition| edition.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

fn tier_key(tier: Option<&str>) -> String {
    tier.map(|tier| tier.trim().to_ascii_uppercase())
        .unwrap_or_default()
}

/// One file of a unit with where the plan puts it.
struct Seated<'a> {
    file: &'a PlanFile,
    placement: Placement,
    /// The quality profile the file is under once the plan is applied.
    target: ProfileSlot,
    moves: bool,
}

impl Seated<'_> {
    fn tier_index(&self) -> usize {
        match self.placement {
            Placement::Slot { tier_index, .. } => tier_index,
            Placement::Stays(_) => usize::MAX,
        }
    }

    /// Best first among the files that could hold a quality profile.
    fn rank(&self) -> (usize, std::cmp::Reverse<i64>, &str) {
        (
            self.tier_index(),
            std::cmp::Reverse(self.file.size_bytes),
            self.file.file_id.as_str(),
        )
    }
}

/// How a file that does not hold its quality profile differs from the one
/// that does, and the quality profile that would keep it apart.
fn against_holder(
    file: &PlanFile,
    holder: &PlanFile,
    holder_meets_slot: bool,
) -> (&'static str, Option<(String, Vec<String>)>) {
    let tier = tier_key(file.quality_tier.as_deref());
    // A holder that does not meet its own profile already asks for one.
    let missing = |languages: Vec<String>| {
        (holder_meets_slot && !tier.is_empty()).then(|| (tier.clone(), languages))
    };
    if tier != tier_key(holder.quality_tier.as_deref()) {
        return (reasons::SLOT_HELD_BY_ANOTHER_VERSION, missing(Vec::new()));
    }
    let languages = language_set(&file.audio_languages);
    let holder_languages = language_set(&holder.audio_languages);
    if languages.is_empty() || holder_languages.is_empty() {
        return (reasons::AUDIO_LANGUAGES_UNKNOWN, None);
    }
    if languages != holder_languages {
        let only_here = languages
            .iter()
            .filter(|language| !holder_languages.contains(language))
            .cloned()
            .collect::<Vec<_>>();
        let telling = if only_here.is_empty() {
            languages
        } else {
            only_here
        };
        return (reasons::SLOT_HELD_BY_ANOTHER_VERSION, missing(telling));
    }
    if edition_key(file.edition.as_deref()) != edition_key(holder.edition.as_deref()) {
        return (reasons::ALTERNATE_EDITION, None);
    }
    (reasons::DUPLICATE_VERSION, None)
}

fn exposure(file: &PlanFile, role: PlanFileRole, slot: Option<&PlanSlot>) -> UpgradeExposure {
    if role == PlanFileRole::Additional {
        return UpgradeExposure::Protected;
    }
    let Some(slot) = slot else {
        return UpgradeExposure::Untracked;
    };
    if !slot.allow_upgrades {
        return UpgradeExposure::Replaceable;
    }
    let cutoff = slot
        .cutoff_tier
        .as_deref()
        .and_then(|tier| tier_index(slot, tier))
        .unwrap_or(0);
    let reached = file
        .quality_tier
        .as_deref()
        .and_then(|tier| tier_index(slot, tier))
        .is_some_and(|index| index <= cutoff);
    if reached {
        UpgradeExposure::Replaceable
    } else {
        UpgradeExposure::UpgradeWanted
    }
}

fn plan_unit(
    slots: &[PlanSlot],
    unit: &PlanUnit,
    missing: &mut Vec<(String, Vec<String>, String)>,
) -> UnitPlan {
    let mut seated = unit
        .files
        .iter()
        .map(|file| {
            let placement = place(file, slots);
            let target = match placement {
                Placement::Slot { index, .. } => slots[index].profile_slot.clone(),
                Placement::Stays(_) => file.profile_slot.clone(),
            };
            let moves = target != file.profile_slot;
            Seated {
                file,
                placement,
                target,
                moves,
            }
        })
        .collect::<Vec<_>>();

    // The title's quality profiles in order, then keys it no longer keeps.
    let slot_order = |profile_slot: &ProfileSlot| {
        slots
            .iter()
            .position(|slot| &slot.profile_slot == profile_slot)
            .unwrap_or(usize::MAX)
    };
    seated.sort_by(|left, right| {
        (slot_order(&left.target), &left.target, left.rank()).cmp(&(
            slot_order(&right.target),
            &right.target,
            right.rank(),
        ))
    });

    let mut plans = Vec::with_capacity(seated.len());
    let mut conflicts = Vec::new();
    let mut start = 0;
    while start < seated.len() {
        let end = seated[start..]
            .iter()
            .position(|other| other.target != seated[start].target)
            .map_or(seated.len(), |offset| start + offset);
        let group = &seated[start..end];
        let slot = slots
            .iter()
            .find(|slot| slot.profile_slot == group[0].target);

        // The profile's file: its primary when it has one, else the best
        // file arriving. A file that stays additional is never promoted.
        let staying_primary = group
            .iter()
            .position(|seat| !seat.moves && seat.file.role == PlanFileRole::Primary);
        let arriving_primary = group.iter().position(|seat| seat.moves);
        let holder = staying_primary.or(arriving_primary);
        // What the others are compared with: the holder, else the best file.
        let reference = holder.unwrap_or(0);
        let holder_meets_slot = matches!(group[reference].placement, Placement::Slot { .. });

        let mut ordered = (0..group.len()).collect::<Vec<_>>();
        ordered.sort_by_key(|&position| (position != reference, position));
        for position in ordered {
            let seat = &group[position];
            let role = if seat.moves {
                if Some(position) == holder {
                    PlanFileRole::Primary
                } else {
                    PlanFileRole::Additional
                }
            } else {
                seat.file.role
            };
            let own_reason = match seat.placement {
                Placement::Slot { .. } if seat.moves => reasons::MOVE_TO_MATCHING_SLOT,
                Placement::Slot { .. } => reasons::ALREADY_IN_SLOT,
                Placement::Stays(reason) => reason,
            };
            let reason =
                if position == reference || !matches!(seat.placement, Placement::Slot { .. }) {
                    own_reason
                } else {
                    let (reason, wanted) =
                        against_holder(seat.file, group[reference].file, holder_meets_slot);
                    if let Some((tier, languages)) = wanted {
                        missing.push((tier, languages, seat.file.file_id.clone()));
                    }
                    reason
                };
            if own_reason == reasons::NO_MATCHING_SLOT {
                let tier = tier_key(seat.file.quality_tier.as_deref());
                let required = slots
                    .iter()
                    .filter(|slot| tier_index(slot, &tier).is_some())
                    .flat_map(|slot| slot.required_audio_languages.iter())
                    .map(|language| language.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>();
                // A profile lists the quality but requires a language the
                // file lacks: what would keep it is a profile for its own.
                let languages = if required.is_empty() {
                    Vec::new()
                } else {
                    language_set(&seat.file.audio_languages)
                };
                missing.push((tier, languages, seat.file.file_id.clone()));
            }
            plans.push(FilePlan {
                file_id: seat.file.file_id.clone(),
                current_slot: seat.file.profile_slot.clone(),
                current_role: seat.file.role,
                suggested_slot: seat.target.clone(),
                suggested_role: role,
                action: if seat.moves {
                    PlanAction::Move
                } else {
                    PlanAction::Keep
                },
                reason,
                upgrade_exposure: exposure(seat.file, role, slot),
            });
        }
        if group.len() > 1 {
            let mut file_ids = vec![group[reference].file.file_id.clone()];
            let mut others = group
                .iter()
                .enumerate()
                .filter(|(position, _)| *position != reference)
                .map(|(_, seat)| seat.file.file_id.clone())
                .collect::<Vec<_>>();
            others.sort();
            file_ids.extend(others);
            conflicts.push(PlanConflict {
                reason: reasons::SLOT_CONTENDED,
                profile_slot: group[0].target.clone(),
                file_ids,
            });
        }
        start = end;
    }

    UnitPlan {
        key: unit.key.clone(),
        files: plans,
        conflicts,
    }
}

/// The units in plan order, each film or episode once, with its files by id.
fn merged_units(units: &[PlanUnit]) -> Vec<PlanUnit> {
    let mut merged: Vec<PlanUnit> = Vec::with_capacity(units.len());
    let mut ordered = units.iter().collect::<Vec<_>>();
    ordered.sort_by(|left, right| left.key.order().cmp(&right.key.order()));
    for unit in ordered {
        match merged.last_mut() {
            Some(last) if last.key == unit.key => last.files.extend(unit.files.iter().cloned()),
            _ => merged.push(unit.clone()),
        }
    }
    for unit in &mut merged {
        unit.files
            .sort_by(|left, right| left.file_id.cmp(&right.file_id));
        unit.files
            .dedup_by(|later, earlier| later.file_id == earlier.file_id);
    }
    merged
}

/// The plan of a title whose quality profiles could not be read: every file
/// stays under its quality profile with its role, for `reason`, a code from
/// [`reasons`]. Nothing is acquired for such a title, so no primary file is
/// reported as replaceable.
pub fn keep_title_as_is(units: &[PlanUnit], reason: &'static str) -> TitlePlan {
    let units = merged_units(units)
        .into_iter()
        .map(|unit| UnitPlan {
            files: unit
                .files
                .iter()
                .map(|file| FilePlan {
                    file_id: file.file_id.clone(),
                    current_slot: file.profile_slot.clone(),
                    current_role: file.role,
                    suggested_slot: file.profile_slot.clone(),
                    suggested_role: file.role,
                    action: PlanAction::Keep,
                    reason,
                    upgrade_exposure: exposure(file, file.role, None),
                })
                .collect(),
            key: unit.key,
            conflicts: Vec::new(),
        })
        .collect();
    TitlePlan {
        units,
        missing_slots: Vec::new(),
    }
}

/// The plan for one title: `slots` are its quality profiles in order, main
/// first, and `units` the films and episodes it keeps files for.
///
/// The order of `units`, and of the files in each, does not change the plan.
/// A film or episode given twice is planned once, with the files of both.
pub fn plan_title(slots: &[PlanSlot], units: &[PlanUnit]) -> TitlePlan {
    let mut wanted = Vec::new();
    let units = merged_units(units)
        .iter()
        .map(|unit| plan_unit(slots, unit, &mut wanted))
        .collect::<Vec<_>>();

    wanted.sort();
    wanted.dedup();
    let mut missing_slots: Vec<MissingSlot> = Vec::new();
    for (quality_tier, audio_languages, file_id) in wanted {
        match missing_slots.last_mut() {
            Some(last)
                if last.quality_tier == quality_tier && last.audio_languages == audio_languages =>
            {
                last.file_ids.push(file_id);
            }
            _ => missing_slots.push(MissingSlot {
                reason: reasons::SLOT_MISSING,
                quality_tier,
                audio_languages,
                file_ids: vec![file_id],
            }),
        }
    }

    TitlePlan {
        units,
        missing_slots,
    }
}

/// Where a page of the versions report starts: after this title, in the
/// order the catalog lists a library's titles by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionFactsCursor {
    /// The title's name as the catalog orders it, taken from a previous
    /// page; never built by a caller.
    pub name_key: String,
    pub title_id: String,
}

/// One page of a library's titles that keep several versions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionFactsRequest {
    pub library_id: String,
    pub after: Option<VersionFactsCursor>,
    /// Most titles in the page.
    pub titles: usize,
    /// Files after which the page ends at the next title, so one page never
    /// reads an unbounded number of them. An episode's files count as two,
    /// the fewest a listed episode has. A page always holds one title.
    pub files: usize,
}

/// What the catalog stores about a file, as it stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionFileFacts {
    pub file_id: String,
    pub file_path: String,
    pub profile_slot: ProfileSlot,
    pub role: PlanFileRole,
    pub quality_label: Option<String>,
    pub resolution: Option<String>,
    pub edition: Option<String>,
    /// The audio languages of the file's stored analysis, in its spelling.
    pub audio_languages: Vec<String>,
    pub size_bytes: i64,
}

/// The files a title keeps for one film or episode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionUnitFacts {
    pub key: PlanUnitKey,
    pub files: Vec<VersionFileFacts>,
}

/// A folder a scan found for a title that already owns another one. Its
/// files are not in the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionOutsideFolder {
    pub item_id: String,
    pub item_path: String,
    pub size_bytes: Option<i64>,
}

/// One title with the facts of its versions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionTitleFacts {
    pub title_id: String,
    pub title_name: String,
    /// What a cursor after this title carries.
    pub name_key: String,
    /// The film's files when the title has no episodes, whatever their
    /// number, and every episode that has more than one file.
    pub units: Vec<VersionUnitFacts>,
    pub outside_folders: Vec<VersionOutsideFolder>,
}

/// A page of [`VersionTitleFacts`], by name then id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VersionFactsPage {
    pub titles: Vec<VersionTitleFacts>,
    /// Where the next page starts; `None` after the last one.
    pub next: Option<VersionFactsCursor>,
}

/// How many titles of a library the versions report lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VersionFactsTotals {
    /// Titles with several files for one film or episode, or with a version
    /// in another folder.
    pub titles: u64,
    /// Those with a version in another folder.
    pub titles_with_outside_folder: u64,
}

#[cfg(test)]
mod tests;
