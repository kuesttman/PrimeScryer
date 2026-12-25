use std::collections::BTreeSet;

use super::*;

/// A fixed key in the generated form, one per name.
fn key(name: &str) -> ProfileSlot {
    let hex = name
        .bytes()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    ProfileSlot::parse_added(&format!("q{hex:0<16}")).expect("generated form")
}

fn slot(profile_slot: ProfileSlot, tiers: &[&str], languages: &[&str]) -> PlanSlot {
    PlanSlot {
        profile_slot,
        quality_tiers: tiers.iter().map(ToString::to_string).collect(),
        required_audio_languages: languages.iter().map(ToString::to_string).collect(),
        cutoff_tier: None,
        allow_upgrades: true,
        placement: ProfileSlotPlacement::SameFolder,
    }
}

/// The main quality profile of a 1080p library.
fn main_1080() -> PlanSlot {
    slot(ProfileSlot::main(), &["1080P", "720P"], &[])
}

/// An added 4K quality profile, which also tolerates lower qualities.
fn added_4k() -> PlanSlot {
    slot(key("uhd"), &["2160P", "1080P", "720P"], &[])
}

/// An added quality profile for dubbed copies.
fn added_dubbed() -> PlanSlot {
    slot(key("dub"), &["1080P", "720P"], &["por"])
}

fn file(id: &str, role: PlanFileRole, tier: Option<&str>, languages: &[&str]) -> PlanFile {
    PlanFile {
        file_id: id.to_string(),
        profile_slot: ProfileSlot::main(),
        role,
        quality_tier: tier.map(ToString::to_string),
        audio_languages: languages.iter().map(ToString::to_string).collect(),
        edition: None,
        size_bytes: 1_000,
    }
}

fn primary(id: &str, tier: &str, languages: &[&str]) -> PlanFile {
    file(id, PlanFileRole::Primary, Some(tier), languages)
}

fn additional(id: &str, tier: &str, languages: &[&str]) -> PlanFile {
    file(id, PlanFileRole::Additional, Some(tier), languages)
}

fn film(files: Vec<PlanFile>) -> PlanUnit {
    PlanUnit {
        key: PlanUnitKey::film(),
        files,
    }
}

fn episode(id: &str, season: &str, number: &str, files: Vec<PlanFile>) -> PlanUnit {
    PlanUnit {
        key: PlanUnitKey {
            episode_id: Some(id.to_string()),
            season_number: Some(season.to_string()),
            episode_number: Some(number.to_string()),
        },
        files,
    }
}

fn plan_of<'a>(plan: &'a TitlePlan, file_id: &str) -> &'a FilePlan {
    plan.units
        .iter()
        .flat_map(|unit| unit.files.iter())
        .find(|file| file.file_id == file_id)
        .unwrap_or_else(|| panic!("no plan for file {file_id}"))
}

fn missing(tier: &str, languages: &[&str], file_ids: &[&str]) -> MissingSlot {
    MissingSlot {
        reason: reasons::SLOT_MISSING,
        quality_tier: tier.to_string(),
        audio_languages: languages.iter().map(ToString::to_string).collect(),
        file_ids: file_ids.iter().map(ToString::to_string).collect(),
    }
}

#[test]
fn every_reason_is_a_distinct_version_plan_name_in_screaming_snake() {
    let distinct = reasons::ALL.iter().collect::<BTreeSet<_>>();
    assert_eq!(
        distinct.len(),
        reasons::ALL.len(),
        "a reason is listed twice"
    );
    for reason in reasons::ALL {
        assert!(reason.starts_with("VERSION_PLAN_"), "{reason}");
        assert!(
            reason
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
            "{reason}"
        );
        assert!(!reason.ends_with('_') && !reason.contains("__"), "{reason}");
    }
}

#[test]
fn one_file_that_meets_its_profile_stays_as_it_is() {
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![primary("a", "1080p", &["eng"])])],
    );

    assert_eq!(
        plan.units[0].files,
        vec![FilePlan {
            file_id: "a".into(),
            current_slot: ProfileSlot::main(),
            current_role: PlanFileRole::Primary,
            suggested_slot: ProfileSlot::main(),
            suggested_role: PlanFileRole::Primary,
            action: PlanAction::Keep,
            reason: reasons::ALREADY_IN_SLOT,
            upgrade_exposure: UpgradeExposure::Replaceable,
        }]
    );
    assert!(plan.units[0].conflicts.is_empty());
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn a_4k_file_beside_a_1080p_one_moves_to_the_4k_profile() {
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[film(vec![
            primary("hd", "1080p", &["eng"]),
            additional("uhd", "2160p", &["eng"]),
        ])],
    );

    let hd = plan_of(&plan, "hd");
    assert_eq!(hd.action, PlanAction::Keep);
    assert_eq!(hd.reason, reasons::ALREADY_IN_SLOT);
    assert_eq!(hd.suggested_role, PlanFileRole::Primary);

    let uhd = plan_of(&plan, "uhd");
    assert_eq!(uhd.action, PlanAction::Move);
    assert_eq!(uhd.reason, reasons::MOVE_TO_MATCHING_SLOT);
    assert_eq!(uhd.suggested_slot, key("uhd"));
    // The 4K profile has no file for the film, so the file arrives primary.
    assert_eq!(uhd.suggested_role, PlanFileRole::Primary);
    assert_eq!(uhd.upgrade_exposure, UpgradeExposure::Replaceable);

    assert!(plan.units[0].conflicts.is_empty());
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn a_1080p_file_is_not_sent_to_a_profile_that_only_tolerates_it() {
    // Both profiles list 1080P; the 4K profile would replace it on upgrade.
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[film(vec![
            primary("first", "1080p", &["eng"]),
            additional("second", "1080p", &["por"]),
        ])],
    );

    let second = plan_of(&plan, "second");
    assert_eq!(second.action, PlanAction::Keep);
    assert_eq!(second.suggested_slot, ProfileSlot::main());
    assert_eq!(second.reason, reasons::SLOT_HELD_BY_ANOTHER_VERSION);
    assert_eq!(second.upgrade_exposure, UpgradeExposure::Protected);
}

#[test]
fn a_4k_file_without_a_4k_profile_stays_and_names_the_profile_it_needs() {
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![
            primary("hd", "1080p", &["eng"]),
            additional("uhd", "2160p", &["eng"]),
        ])],
    );

    let uhd = plan_of(&plan, "uhd");
    assert_eq!(uhd.action, PlanAction::Keep);
    assert_eq!(uhd.reason, reasons::NO_MATCHING_SLOT);
    assert_eq!(uhd.suggested_slot, ProfileSlot::main());
    assert_eq!(uhd.suggested_role, PlanFileRole::Additional);
    assert_eq!(plan.missing_slots, vec![missing("2160P", &[], &["uhd"])]);
    assert_eq!(
        plan.units[0].conflicts,
        vec![PlanConflict {
            reason: reasons::SLOT_CONTENDED,
            profile_slot: ProfileSlot::main(),
            file_ids: vec!["hd".into(), "uhd".into()],
        }]
    );
}

#[test]
fn dubbed_and_subtitled_copies_of_one_quality_contend_for_the_only_profile() {
    let plan = plan_title(
        &[main_1080()],
        &[episode(
            "e1",
            "1",
            "1",
            vec![
                primary("sub", "1080p", &["jpn"]),
                additional("dub", "1080p", &["por"]),
            ],
        )],
    );

    assert_eq!(plan_of(&plan, "sub").reason, reasons::ALREADY_IN_SLOT);
    let dub = plan_of(&plan, "dub");
    assert_eq!(dub.action, PlanAction::Keep);
    assert_eq!(dub.reason, reasons::SLOT_HELD_BY_ANOTHER_VERSION);
    assert_eq!(dub.suggested_role, PlanFileRole::Additional);
    assert_eq!(dub.upgrade_exposure, UpgradeExposure::Protected);
    assert_eq!(
        plan.missing_slots,
        vec![missing("1080P", &["por"], &["dub"])]
    );
    assert_eq!(plan.units[0].conflicts.len(), 1);
}

#[test]
fn a_dubbed_copy_moves_to_the_profile_that_requires_its_language() {
    let plan = plan_title(
        &[main_1080(), added_dubbed()],
        &[episode(
            "e1",
            "1",
            "1",
            vec![
                primary("sub", "1080p", &["jpn"]),
                additional("dub", "1080p", &["POR", "jpn"]),
            ],
        )],
    );

    let sub = plan_of(&plan, "sub");
    assert_eq!(sub.action, PlanAction::Keep);
    assert_eq!(sub.suggested_slot, ProfileSlot::main());

    let dub = plan_of(&plan, "dub");
    assert_eq!(dub.action, PlanAction::Move);
    assert_eq!(dub.suggested_slot, key("dub"));
    assert_eq!(dub.suggested_role, PlanFileRole::Primary);
    assert!(plan.units[0].conflicts.is_empty());
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn an_alternate_cut_is_kept_additional_and_asks_for_no_profile() {
    let mut cut = additional("cut", "1080p", &["eng"]);
    cut.edition = Some("Director's Cut".into());
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![primary("theatrical", "1080p", &["eng"]), cut])],
    );

    let cut = plan_of(&plan, "cut");
    assert_eq!(cut.action, PlanAction::Keep);
    assert_eq!(cut.reason, reasons::ALTERNATE_EDITION);
    assert_eq!(cut.suggested_role, PlanFileRole::Additional);
    assert!(plan.missing_slots.is_empty());
    assert_eq!(plan.units[0].conflicts[0].reason, reasons::SLOT_CONTENDED);
}

#[test]
fn three_and_more_files_each_get_their_own_answer() {
    let mut extended = additional("extended", "1080p", &["eng"]);
    extended.edition = Some("Extended".into());
    let plan = plan_title(
        &[main_1080(), added_4k(), added_dubbed()],
        &[film(vec![
            primary("hd", "1080p", &["eng"]),
            additional("uhd", "2160p", &["eng"]),
            additional("dub", "1080p", &["por"]),
            extended,
            additional("sd", "480p", &["eng"]),
            additional("twin", "1080p", &["eng"]),
        ])],
    );

    assert_eq!(plan_of(&plan, "hd").reason, reasons::ALREADY_IN_SLOT);
    assert_eq!(plan_of(&plan, "uhd").suggested_slot, key("uhd"));
    assert_eq!(plan_of(&plan, "dub").suggested_slot, key("dub"));
    assert_eq!(
        plan_of(&plan, "extended").reason,
        reasons::ALTERNATE_EDITION
    );
    assert_eq!(plan_of(&plan, "sd").reason, reasons::NO_MATCHING_SLOT);
    assert_eq!(plan_of(&plan, "twin").reason, reasons::DUPLICATE_VERSION);
    assert_eq!(plan.missing_slots, vec![missing("480P", &[], &["sd"])]);
    // Only the main profile is contended: the 4K and dubbed files each hold
    // their own.
    assert_eq!(
        plan.units[0].conflicts,
        vec![PlanConflict {
            reason: reasons::SLOT_CONTENDED,
            profile_slot: ProfileSlot::main(),
            file_ids: vec!["hd".into(), "extended".into(), "sd".into(), "twin".into()],
        }]
    );
    // The main profile's files first, its own file leading; then each added
    // profile in the title's order.
    assert_eq!(
        plan.units[0]
            .files
            .iter()
            .map(|file| file.file_id.as_str())
            .collect::<Vec<_>>(),
        ["hd", "extended", "twin", "sd", "uhd", "dub"]
    );
}

#[test]
fn a_file_without_a_stored_quality_is_not_classified() {
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[film(vec![
            primary("known", "1080p", &["eng"]),
            file("blank", PlanFileRole::Additional, Some("  "), &["eng"]),
            file("unknown", PlanFileRole::Additional, None, &["eng"]),
        ])],
    );

    for id in ["blank", "unknown"] {
        let unknown = plan_of(&plan, id);
        assert_eq!(unknown.action, PlanAction::Keep);
        assert_eq!(unknown.reason, reasons::QUALITY_UNKNOWN);
        assert_eq!(unknown.suggested_role, PlanFileRole::Additional);
    }
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn a_file_without_stored_languages_is_not_sent_past_a_profile_that_requires_one() {
    let plan = plan_title(
        &[main_1080(), added_dubbed()],
        &[film(vec![
            primary("sub", "1080p", &["jpn"]),
            additional("silent", "1080p", &[]),
        ])],
    );

    let silent = plan_of(&plan, "silent");
    assert_eq!(silent.action, PlanAction::Keep);
    assert_eq!(silent.reason, reasons::AUDIO_LANGUAGES_UNKNOWN);
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn two_files_of_one_quality_are_not_told_apart_without_languages() {
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![
            primary("known", "1080p", &["eng"]),
            additional("silent", "1080p", &[]),
        ])],
    );

    assert_eq!(plan_of(&plan, "known").reason, reasons::ALREADY_IN_SLOT);
    assert_eq!(
        plan_of(&plan, "silent").reason,
        reasons::AUDIO_LANGUAGES_UNKNOWN
    );
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn equal_files_tie_on_the_primary_then_size_then_id() {
    // The stored primary holds the profile whatever its size or id.
    let mut big = additional("a-big", "1080p", &["eng"]);
    big.size_bytes = 9_000;
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![
            big.clone(),
            primary("z-primary", "1080p", &["eng"]),
        ])],
    );
    assert_eq!(plan_of(&plan, "z-primary").reason, reasons::ALREADY_IN_SLOT);
    assert_eq!(plan_of(&plan, "a-big").reason, reasons::DUPLICATE_VERSION);
    assert_eq!(
        plan_of(&plan, "a-big").suggested_role,
        PlanFileRole::Additional
    );

    // With no primary nobody is promoted: the largest is what the others are
    // compared with, then the lowest id.
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![
            additional("c", "1080p", &["eng"]),
            additional("b", "1080p", &["eng"]),
            big,
        ])],
    );
    assert_eq!(
        plan.units[0]
            .files
            .iter()
            .map(|file| (file.file_id.as_str(), file.reason, file.suggested_role))
            .collect::<Vec<_>>(),
        [
            ("a-big", reasons::ALREADY_IN_SLOT, PlanFileRole::Additional),
            ("b", reasons::DUPLICATE_VERSION, PlanFileRole::Additional),
            ("c", reasons::DUPLICATE_VERSION, PlanFileRole::Additional),
        ]
    );
}

#[test]
fn two_files_arriving_at_one_profile_seat_the_better_one_as_primary() {
    let mut small = additional("small", "2160p", &["eng"]);
    small.size_bytes = 10;
    let mut large = additional("large", "2160p", &["eng"]);
    large.size_bytes = 20;
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[film(vec![small, primary("hd", "1080p", &["eng"]), large])],
    );

    assert_eq!(
        plan_of(&plan, "large").suggested_role,
        PlanFileRole::Primary
    );
    assert_eq!(
        plan_of(&plan, "large").reason,
        reasons::MOVE_TO_MATCHING_SLOT
    );
    let small = plan_of(&plan, "small");
    assert_eq!(small.action, PlanAction::Move);
    assert_eq!(small.suggested_role, PlanFileRole::Additional);
    assert_eq!(small.reason, reasons::DUPLICATE_VERSION);
}

#[test]
fn a_file_that_stays_keeps_its_role() {
    // The stored primary does not meet the profile; the additional one does.
    // Neither is promoted nor demoted.
    let plan = plan_title(
        &[main_1080()],
        &[film(vec![
            primary("sd", "480p", &["eng"]),
            additional("hd", "1080p", &["eng"]),
        ])],
    );

    let sd = plan_of(&plan, "sd");
    assert_eq!(sd.reason, reasons::NO_MATCHING_SLOT);
    assert_eq!(sd.suggested_role, PlanFileRole::Primary);
    assert_eq!(sd.upgrade_exposure, UpgradeExposure::UpgradeWanted);
    let hd = plan_of(&plan, "hd");
    assert_eq!(hd.reason, reasons::SLOT_HELD_BY_ANOTHER_VERSION);
    assert_eq!(hd.suggested_role, PlanFileRole::Additional);
    // The profile that is missing is the one for the file that holds main.
    assert_eq!(plan.missing_slots, vec![missing("480P", &[], &["sd"])]);
}

#[test]
fn a_file_that_lacks_a_required_language_names_a_profile_for_its_own() {
    let plan = plan_title(
        &[slot(ProfileSlot::main(), &["1080P"], &["por"])],
        &[film(vec![primary("sub", "1080p", &["jpn", "eng"])])],
    );

    assert_eq!(plan_of(&plan, "sub").reason, reasons::NO_MATCHING_SLOT);
    assert_eq!(
        plan.missing_slots,
        vec![missing("1080P", &["eng", "jpn"], &["sub"])]
    );
}

#[test]
fn no_move_is_suggested_to_or_from_a_second_root_profile() {
    let mut second_root = added_4k();
    second_root.placement = ProfileSlotPlacement::SecondRoot;

    let into = plan_title(
        &[main_1080(), second_root.clone()],
        &[film(vec![
            primary("hd", "1080p", &["eng"]),
            additional("uhd", "2160p", &["eng"]),
        ])],
    );
    let uhd = plan_of(&into, "uhd");
    assert_eq!(uhd.action, PlanAction::Keep);
    assert_eq!(uhd.reason, reasons::SECOND_ROOT_UNSUPPORTED);
    assert_eq!(uhd.suggested_slot, ProfileSlot::main());

    let mut misfiled = primary("hd", "1080p", &["eng"]);
    misfiled.profile_slot = key("uhd");
    let out_of = plan_title(&[main_1080(), second_root], &[film(vec![misfiled])]);
    let hd = plan_of(&out_of, "hd");
    assert_eq!(hd.action, PlanAction::Keep);
    assert_eq!(hd.reason, reasons::SECOND_ROOT_UNSUPPORTED);
    assert_eq!(hd.suggested_slot, key("uhd"));
}

#[test]
fn a_file_under_a_key_the_title_no_longer_keeps_moves_to_a_profile_it_meets() {
    let mut orphan = primary("orphan", "1080p", &["eng"]);
    orphan.profile_slot = key("gone");
    let mut stranded = primary("stranded", "480p", &["eng"]);
    stranded.profile_slot = key("gone");

    let plan = plan_title(&[main_1080()], &[film(vec![orphan, stranded])]);

    let orphan = plan_of(&plan, "orphan");
    assert_eq!(orphan.action, PlanAction::Move);
    assert_eq!(orphan.suggested_slot, ProfileSlot::main());
    assert_eq!(orphan.suggested_role, PlanFileRole::Primary);
    let stranded = plan_of(&plan, "stranded");
    assert_eq!(stranded.action, PlanAction::Keep);
    assert_eq!(stranded.reason, reasons::NO_MATCHING_SLOT);
    assert_eq!(stranded.upgrade_exposure, UpgradeExposure::Untracked);
}

#[test]
fn upgrade_exposure_follows_the_role_and_the_profile_cutoff() {
    let mut capped = added_4k();
    capped.cutoff_tier = Some("1080p".into());
    let mut frozen = main_1080();
    frozen.allow_upgrades = false;

    let below_cutoff = plan_title(
        &[main_1080()],
        &[film(vec![primary("a", "720p", &["eng"])])],
    );
    assert_eq!(
        plan_of(&below_cutoff, "a").upgrade_exposure,
        UpgradeExposure::UpgradeWanted
    );

    let mut at_cutoff = primary("a", "1080p", &["eng"]);
    at_cutoff.profile_slot = key("uhd");
    let at_cutoff = plan_title(&[capped], &[film(vec![at_cutoff])]);
    assert_eq!(
        plan_of(&at_cutoff, "a").upgrade_exposure,
        UpgradeExposure::Replaceable
    );

    let no_upgrades = plan_title(&[frozen], &[film(vec![primary("a", "720p", &["eng"])])]);
    assert_eq!(
        plan_of(&no_upgrades, "a").upgrade_exposure,
        UpgradeExposure::Replaceable
    );
}

#[test]
fn episodes_are_planned_apart_and_listed_in_order() {
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[
            episode("e10", "1", "10", vec![primary("ten", "1080p", &["eng"])]),
            episode(
                "e2",
                "1",
                "02",
                vec![
                    primary("two-hd", "1080p", &["eng"]),
                    additional("two-uhd", "2160p", &["eng"]),
                ],
            ),
            film(vec![primary("film", "1080p", &["eng"])]),
            episode("e1b", "1", "1", vec![primary("one", "1080p", &["eng"])]),
        ],
    );

    assert_eq!(
        plan.units
            .iter()
            .map(|unit| unit.key.episode_id.as_deref())
            .collect::<Vec<_>>(),
        [None, Some("e1b"), Some("e2"), Some("e10")]
    );
    // The 4K profile is empty for episode 2 only, where its file arrives
    // primary; nothing of another episode contends with it.
    assert_eq!(
        plan_of(&plan, "two-uhd").suggested_role,
        PlanFileRole::Primary
    );
    assert!(plan.units.iter().all(|unit| unit.conflicts.is_empty()));
}

#[test]
fn a_file_of_several_episodes_gets_one_profile_and_a_role_per_episode() {
    let double = additional("double", "2160p", &["eng"]);
    let plan = plan_title(
        &[main_1080(), added_4k()],
        &[
            episode(
                "e1",
                "1",
                "1",
                vec![primary("one", "1080p", &["eng"]), double.clone()],
            ),
            episode(
                "e2",
                "1",
                "2",
                vec![primary("two", "1080p", &["eng"]), double, {
                    let mut held = primary("two-uhd", "2160p", &["eng"]);
                    held.profile_slot = key("uhd");
                    held
                }],
            ),
        ],
    );

    let in_unit = |unit: usize| {
        plan.units[unit]
            .files
            .iter()
            .find(|file| file.file_id == "double")
            .expect("planned in the unit")
    };
    assert_eq!(in_unit(0).suggested_slot, key("uhd"));
    assert_eq!(in_unit(1).suggested_slot, key("uhd"));
    assert_eq!(in_unit(0).suggested_role, PlanFileRole::Primary);
    // Episode 2 already has a 4K file, so the double arrives additional.
    assert_eq!(in_unit(1).suggested_role, PlanFileRole::Additional);
    assert_eq!(in_unit(1).reason, reasons::DUPLICATE_VERSION);
}

/// Every order of `items`.
fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut all = Vec::new();
    for index in 0..items.len() {
        let mut rest = items.to_vec();
        let head = rest.remove(index);
        for mut tail in permutations(&rest) {
            tail.insert(0, head.clone());
            all.push(tail);
        }
    }
    all
}

#[test]
fn the_order_of_units_and_files_does_not_change_the_plan() {
    let mut cut = additional("cut", "1080p", &["eng"]);
    cut.edition = Some("Extended".into());
    let files = vec![
        primary("hd", "1080p", &["eng"]),
        additional("uhd", "2160p", &["eng"]),
        additional("dub", "1080p", &["por"]),
        cut,
        additional("sd", "480p", &[]),
    ];
    let slots = [main_1080(), added_4k()];
    let second_episode = episode(
        "e2",
        "1",
        "2",
        vec![
            primary("two", "720p", &["eng"]),
            additional("two-b", "720p", &["eng"]),
        ],
    );
    let expected = plan_title(
        &slots,
        &[
            episode("e1", "1", "1", files.clone()),
            second_episode.clone(),
        ],
    );

    for order in permutations(&files) {
        let first = episode("e1", "1", "1", order);
        assert_eq!(
            plan_title(&slots, &[first.clone(), second_episode.clone()]),
            expected
        );
        assert_eq!(
            plan_title(&slots, &[second_episode.clone(), first]),
            expected
        );
    }
}

#[test]
fn a_unit_given_twice_is_planned_once_with_the_files_of_both() {
    let whole = plan_title(
        &[main_1080()],
        &[film(vec![
            primary("a", "1080p", &["eng"]),
            additional("b", "1080p", &["por"]),
        ])],
    );
    let split = plan_title(
        &[main_1080()],
        &[
            film(vec![additional("b", "1080p", &["por"])]),
            film(vec![
                primary("a", "1080p", &["eng"]),
                additional("b", "1080p", &["por"]),
            ]),
        ],
    );

    assert_eq!(split, whole);
}

#[test]
fn a_title_kept_as_it_is_changes_no_file_and_asks_for_no_profile() {
    let mut cut = additional("b", "2160p", &["eng"]);
    cut.profile_slot = key("uhd");
    let units = [
        film(vec![cut.clone(), primary("a", "1080p", &["eng"])]),
        film(vec![cut]),
    ];

    let plan = keep_title_as_is(&units, reasons::MAIN_PROFILE_UNRESOLVED);

    assert_eq!(plan.units.len(), 1);
    assert_eq!(
        plan.units[0]
            .files
            .iter()
            .map(|file| (
                file.file_id.as_str(),
                file.action,
                file.reason,
                file.suggested_slot == file.current_slot,
                file.suggested_role == file.current_role,
                file.upgrade_exposure,
            ))
            .collect::<Vec<_>>(),
        [
            (
                "a",
                PlanAction::Keep,
                reasons::MAIN_PROFILE_UNRESOLVED,
                true,
                true,
                UpgradeExposure::Untracked
            ),
            (
                "b",
                PlanAction::Keep,
                reasons::MAIN_PROFILE_UNRESOLVED,
                true,
                true,
                UpgradeExposure::Protected
            ),
        ]
    );
    assert!(plan.units[0].conflicts.is_empty());
    assert!(plan.missing_slots.is_empty());
}

#[test]
fn a_title_with_no_files_has_an_empty_plan() {
    assert_eq!(plan_title(&[main_1080()], &[]), TitlePlan::default());
    let plan = plan_title(&[main_1080()], &[film(Vec::new())]);
    assert!(plan.units[0].files.is_empty());
    assert!(plan.missing_slots.is_empty());
}
