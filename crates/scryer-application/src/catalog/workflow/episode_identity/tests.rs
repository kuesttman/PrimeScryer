use super::*;
use chrono::{TimeZone, Utc};

fn row(id: &str, season: i32, number: i32, tmdb: Option<i64>) -> Episode {
    Episode {
        id: id.into(),
        title_id: "title".into(),
        collection_id: None,
        episode_type: scryer_domain::EpisodeType::Standard,
        episode_number: Some(number.to_string()),
        season_number: Some(season.to_string()),
        episode_label: None,
        title: None,
        air_date: None,
        duration_seconds: None,
        has_multi_audio: false,
        has_subtitle: false,
        is_filler: false,
        is_recap: false,
        absolute_number: None,
        contiguous_absolute_number: None,
        overview: None,
        tvdb_id: None,
        tmdb_id: tmdb.map(|id| id.to_string()),
        image_url: None,
        monitored: false,
        created_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
        layout: None,
    }
}

fn named(season: i32, number: i32, tmdb: i64) -> EpisodeMetadata {
    EpisodeMetadata {
        tvdb_id: 0,
        tmdb_id: Some(tmdb),
        episode_number: number,
        name: format!("Episode {tmdb}"),
        aired: String::new(),
        runtime_minutes: 24,
        is_filler: false,
        is_recap: false,
        overview: String::new(),
        absolute_number: String::new(),
        contiguous_absolute_number: None,
        season_number: season,
        image_url: String::new(),
    }
}

fn season(number: i32) -> SeasonMetadata {
    SeasonMetadata {
        tvdb_id: 0,
        tmdb_id: None,
        number,
        label: format!("Season {number}"),
        episode_type: "official".into(),
    }
}

fn at(season: i32, number: i32) -> EpisodePosition {
    (season.to_string(), number.to_string())
}

fn merge(from: &str, into: &str) -> EpisodeMerge {
    EpisodeMerge {
        from: from.into(),
        into: into.into(),
    }
}

fn plan(named: &[EpisodeMetadata], stored: &[Episode], attached: &[&str]) -> EpisodeRowPlan {
    let attached = attached.iter().map(|id| id.to_string()).collect();
    EpisodeRowMatcher::new(named, stored).plan(&attached, true)
}

#[test]
fn a_doubled_row_moves_into_the_row_the_provider_still_names() {
    let named = [named(1, 1, 11), named(1, 2, 12)];
    let stored = [
        row("one", 1, 1, Some(11)),
        row("old", 2, 1, Some(12)),
        row("live", 1, 2, Some(12)),
    ];
    let plan = plan(&named, &stored, &[]);
    assert_eq!(plan.merges, vec![merge("old", "live")]);
    assert_eq!(plan.rows[&at(1, 2)], "live");
    assert!(plan.held.is_empty());
}

#[test]
fn two_old_rows_move_into_the_same_live_row() {
    let named = [named(1, 2, 12)];
    let stored = [
        row("old-a", 2, 1, Some(12)),
        row("old-b", 3, 1, Some(12)),
        row("live", 1, 2, Some(12)),
    ];
    assert_eq!(
        plan(&named, &stored, &[]).merges,
        vec![merge("old-a", "live"), merge("old-b", "live")]
    );
}

#[test]
fn a_renumbered_episode_keeps_its_row_instead_of_being_doubled() {
    let named = [named(1, 1, 11), named(1, 2, 12)];
    let stored = [row("one", 1, 1, Some(11)), row("moved", 2, 1, Some(12))];
    let plan = plan(&named, &stored, &[]);
    assert_eq!(plan.rows[&at(1, 2)], "moved");
    assert!(plan.merges.is_empty());
}

/// The provider moved S02E01 to S01E21 and gave S02E01 to another episode.
#[test]
fn a_position_given_to_another_episode_lets_the_old_row_follow_its_id() {
    let named = [named(1, 21, 21), named(2, 1, 367)];
    let stored = [row("arc", 2, 1, Some(21))];
    let plan = plan(&named, &stored, &["arc"]);
    assert_eq!(plan.rows[&at(1, 21)], "arc");
    assert!(
        !plan.rows.contains_key(&at(2, 1)),
        "S02E01 gets its own row"
    );
    assert!(plan.held.is_empty() && plan.merges.is_empty());
}

#[test]
fn two_episodes_that_swap_positions_swap_numbers_not_rows() {
    let named = [named(1, 1, 12), named(1, 2, 11)];
    let stored = [row("a", 1, 1, Some(11)), row("b", 1, 2, Some(12))];
    let plan = plan(&named, &stored, &["a", "b"]);
    assert_eq!(plan.rows[&at(1, 1)], "b");
    assert_eq!(plan.rows[&at(1, 2)], "a");
}

#[test]
fn a_row_with_links_whose_episode_is_named_nowhere_waits_for_review() {
    let named = [named(1, 1, 99)];
    let stored = [row("kept", 1, 1, Some(11))];
    let matcher = EpisodeRowMatcher::new(&named, &stored);
    assert_eq!(matcher.doubtful_rows(), vec!["kept".to_string()]);

    let with_links = plan(&named, &stored, &["kept"]);
    assert!(with_links.held.contains(&at(1, 1)));
    assert!(with_links.rows.is_empty() && with_links.merges.is_empty());

    let without = plan(&named, &stored, &[]);
    assert_eq!(without.rows[&at(1, 1)], "kept");
}

fn with_tvdb(mut row: Episode, tvdb: i64) -> Episode {
    row.tvdb_id = Some(tvdb.to_string());
    row
}

fn named_both(season: i32, number: i32, tmdb: i64, tvdb: i64) -> EpisodeMetadata {
    EpisodeMetadata {
        tvdb_id: tvdb,
        ..named(season, number, tmdb)
    }
}

/// S01E10 was doubled into S02E01 and now names a third episode. A release
/// called S01E10 may mean either, so the doubled row stays for review.
#[test]
fn a_doubled_row_whose_number_names_another_episode_now_stays() {
    let named = [named(1, 10, 99), named(2, 1, 12)];
    let stored = [row("live", 2, 1, Some(12)), row("old", 1, 10, Some(12))];
    let plan = plan(&named, &stored, &[]);
    assert!(plan.merges.is_empty());
    assert_eq!(plan.held, HashSet::from([at(1, 10)]));
    assert_eq!(plan.rows, HashMap::from([(at(2, 1), "live".to_string())]));
}

/// A row that cannot leave its number holds back the ones that would follow.
#[test]
fn rows_behind_a_held_position_stay_where_they_are() {
    let named = [named(1, 10, 20), named(1, 11, 30), named(2, 1, 12)];
    let stored = [
        row("live", 2, 1, Some(12)),
        row("old", 1, 10, Some(12)),
        row("next", 1, 11, Some(20)),
        row("last", 1, 12, Some(30)),
    ];
    let plan = plan(&named, &stored, &[]);
    assert_eq!(plan.held, HashSet::from([at(1, 10), at(1, 11)]));
    assert_eq!(plan.rows, HashMap::from([(at(2, 1), "live".to_string())]));
    assert!(plan.merges.is_empty());
}

/// An attached row the answer does not name keeps its number, even when the
/// episode now given that number has a row of its own.
#[test]
fn a_row_does_not_move_onto_one_that_waits_for_review() {
    let named = [named(1, 1, 12)];
    let stored = [row("kept", 1, 1, Some(11)), row("moves", 2, 1, Some(12))];
    let plan = plan(&named, &stored, &["kept"]);
    assert_eq!(plan.held, HashSet::from([at(1, 1)]));
    assert!(plan.rows.is_empty() && plan.merges.is_empty());
}

#[test]
fn ids_that_name_two_episodes_give_the_row_to_neither() {
    let named = [named_both(1, 1, 10, 30), named_both(1, 2, 11, 20)];
    for reconcile in [true, false] {
        let stored = [with_tvdb(row("filed", 1, 1, Some(10)), 20)];
        let plan = EpisodeRowMatcher::new(&named, &stored).plan(&HashSet::new(), reconcile);
        assert_eq!(plan.held, HashSet::from([at(1, 1)]));
        assert!(plan.rows.is_empty() && plan.merges.is_empty());
    }
}

/// An id shared by two named episodes does not hide the contradiction.
#[test]
fn an_ambiguous_id_does_not_let_the_other_one_decide() {
    let named = [
        named_both(1, 1, 10, 30),
        named_both(1, 2, 10, 31),
        named_both(1, 3, 11, 20),
    ];
    let stored = [with_tvdb(row("filed", 1, 1, Some(10)), 20)];
    let plan = plan(&named, &stored, &[]);
    assert_eq!(plan.held, HashSet::from([at(1, 1)]));
    assert!(plan.rows.is_empty());
}

/// One id agrees and the other does not: enough for a row that is already in
/// place, not for moving it or folding it into another.
#[test]
fn a_half_agreeing_row_is_neither_moved_nor_folded() {
    let live = with_tvdb(row("live", 1, 2, Some(12)), 30);
    let old = with_tvdb(row("old", 2, 1, Some(12)), 20);
    let named = [named_both(1, 2, 12, 30)];
    let both = plan(&named, &[live, old.clone()], &[]);
    assert!(both.merges.is_empty());
    assert_eq!(both.rows[&at(1, 2)], "live");

    let alone = plan(&named, &[old], &[]);
    assert!(alone.rows.is_empty() && alone.merges.is_empty());

    let in_place = with_tvdb(row("in-place", 1, 2, Some(12)), 20);
    assert_eq!(plan(&named, &[in_place], &[]).rows[&at(1, 2)], "in-place");
}

/// TMDB says the old row is S01E25; TVDB, which the answer also knows, says it
/// is not. With or without a row of its own at S01E25, the files stay put and
/// the old number proves nothing.
#[test]
fn an_id_that_disagrees_stops_folding_moving_and_proving() {
    let named = [named_both(1, 25, 100, 925)];
    let old = with_tvdb(row("old", 2, 1, Some(100)), 900);
    let live = with_tvdb(row("live", 1, 25, None), 925);
    for stored in [vec![old.clone(), live], vec![old]] {
        let plan = plan(&named, &stored, &["old", "live"]);
        assert!(plan.merges.is_empty());
        assert!(!plan.rows.values().any(|id| id == "old"));
        assert_eq!(
            plan.proven_release_pairs(&stored, &named, &ReleasePairs::new()),
            ReleasePairs::new()
        );
    }
}

/// The answer agrees with both rows on the id it carries, and they disagree on
/// the other. Or the row in place is the one that half disagrees. A refresh
/// would overwrite the ids that say so, so the position is left as it is.
#[test]
fn rows_of_one_episode_that_disagree_wait_for_review() {
    let old = with_tvdb(row("old", 2, 1, Some(100)), 900);
    let live = with_tvdb(row("live", 1, 25, Some(100)), 925);
    let half = with_tvdb(row("live", 1, 25, Some(999)), 925);
    let clean = row("old", 2, 1, Some(100));
    for (answer, stored) in [
        (named(1, 25, 100), [old, live]),
        (named_both(1, 25, 100, 925), [clean, half]),
    ] {
        let answer = [answer];
        for reconcile in [true, false] {
            let plan = EpisodeRowMatcher::new(&answer, &stored).plan(&HashSet::new(), reconcile);
            assert_eq!(plan.held, HashSet::from([at(1, 25)]));
            assert!(plan.rows.is_empty() && plan.merges.is_empty());
        }
    }
}

/// The answer carries only the TMDB id, which the row in place does not have,
/// so that row is S01E25 by position alone. Its TVDB id still tells it apart
/// from the one the TMDB id names: neither is folded, refreshed nor proof.
#[test]
fn a_row_in_place_by_position_is_compared_with_the_rows_it_would_take_in() {
    let named = [named(1, 25, 100)];
    let old = with_tvdb(row("old", 2, 1, Some(100)), 900);
    let live = |tvdb| with_tvdb(row("live", 1, 25, None), tvdb);
    let stored = [old.clone(), live(925)];
    for reconcile in [true, false] {
        let plan = EpisodeRowMatcher::new(&named, &stored).plan(&HashSet::new(), reconcile);
        assert_eq!(plan.held, HashSet::from([at(1, 25)]));
        assert!(plan.rows.is_empty() && plan.merges.is_empty());
        assert_eq!(
            plan.proven_release_pairs(&stored, &named, &ReleasePairs::new()),
            ReleasePairs::new()
        );
    }

    let stored = [old, live(900)];
    let plan = plan(&named, &stored, &[]);
    assert!(plan.held.is_empty());
    assert_eq!(plan.merges, [merge("old", "live")]);
}

/// S01E25 holds a row of an episode nobody names, with nothing attached. It
/// does not take in the files of the row that is S01E25.
#[test]
fn a_row_of_another_episode_takes_no_other_rows_in() {
    let named = [named(1, 25, 100)];
    let stored = [
        row("other", 1, 25, Some(999)),
        row("filed", 2, 1, Some(100)),
    ];
    let plan = plan(&named, &stored, &["filed"]);
    assert_eq!(plan.held, HashSet::from([at(1, 25)]));
    assert!(plan.rows.is_empty() && plan.merges.is_empty());
}

#[test]
fn rows_without_a_twin_and_ids_that_cannot_be_compared_are_left_alone() {
    let named = [named(1, 1, 11)];
    let mut tvdb_only = row("tvdb", 1, 1, None);
    tvdb_only.tvdb_id = Some("5".into());
    let stored = [tvdb_only, row("special", 0, 4, Some(77))];
    let plan = plan(&named, &stored, &["special"]);
    assert_eq!(plan.rows[&at(1, 1)], "tvdb");
    assert_eq!(plan.rows.len(), 1);
    assert!(plan.merges.is_empty() && plan.held.is_empty());
}

#[test]
fn an_id_given_to_two_episodes_identifies_neither() {
    let named = [named(1, 1, 11), named(1, 2, 11)];
    let stored = [
        row("a", 1, 1, Some(11)),
        row("b", 1, 2, Some(11)),
        row("old", 2, 1, Some(11)),
    ];
    let plan = plan(&named, &stored, &["old"]);
    assert_eq!(plan.rows[&at(1, 1)], "a");
    assert_eq!(plan.rows[&at(1, 2)], "b");
    assert!(plan.merges.is_empty());
}

#[test]
fn without_reconciliation_nothing_is_renumbered_retired_or_doubled() {
    let named = [named(1, 2, 12), named(2, 1, 367)];
    let stored = [row("old", 2, 1, Some(12))];
    let plan = EpisodeRowMatcher::new(&named, &stored).plan(&HashSet::new(), false);
    assert_eq!(plan.held, HashSet::from([at(1, 2), at(2, 1)]));
    assert!(plan.rows.is_empty() && plan.merges.is_empty());
}

#[test]
fn a_converged_catalog_plans_nothing_new() {
    let named = [named(1, 1, 11), named(1, 2, 12)];
    let stored = [row("a", 1, 1, Some(11)), row("b", 1, 2, Some(12))];
    let plan = plan(&named, &stored, &[]);
    assert!(plan.merges.is_empty() && plan.held.is_empty());
    assert_eq!(plan.rows[&at(1, 1)], "a");
    assert_eq!(plan.rows[&at(1, 2)], "b");
}

#[test]
fn an_answer_that_was_cut_short_reconciles_nothing() {
    let stored = [
        row("a", 1, 1, Some(11)),
        row("b", 1, 2, Some(12)),
        row("c", 1, 3, Some(13)),
        row("d", 2, 1, Some(14)),
    ];
    let full = [
        named(1, 1, 11),
        named(1, 2, 12),
        named(1, 3, 13),
        named(1, 4, 14),
    ];
    let allowed = |seasons: &[SeasonMetadata], named: &[EpisodeMetadata]| {
        may_reconcile_rows(&[], seasons, named, &stored)
    };
    assert!(allowed(&[season(1)], &full));
    assert!(!allowed(&[season(1)], &[]), "no episodes at all");
    assert!(
        allowed(&[season(1), season(2)], &full),
        "an announced season is empty because its episodes moved"
    );
    assert!(
        !allowed(&[season(1), season(2)], &full[..3]),
        "a listed season the catalog has came without its episodes"
    );
    assert!(
        !allowed(&[season(1)], &full[..1]),
        "most known ids are gone"
    );
}

#[test]
fn a_numbering_the_operator_pinned_is_not_reconciled() {
    let stored = [row("a", 1, 1, Some(11))];
    let named = [named(1, 1, 11)];
    for (tag, allowed) in [
        ("scryer:release-numbering:alternate", false),
        ("scryer:release-numbering:dvd", false),
        ("scryer:library-numbering:community", false),
        ("scryer:release-numbering:official", false),
        ("scryer:release-numbering:auto", true),
    ] {
        assert_eq!(
            may_reconcile_rows(&[tag.to_string()], &[season(1)], &named, &stored),
            allowed,
            "{tag}"
        );
    }
}

/// S02 and S03 of the release order became the tail of the catalog's S01.
/// S04E01 names another episode now, so its old row proves nothing.
#[test]
fn folded_and_moved_rows_prove_what_their_old_numbers_mean() {
    let named = [
        named(1, 1, 11),
        named(1, 2, 12),
        named(1, 3, 13),
        named(4, 1, 41),
    ];
    let stored = [
        row("a", 1, 1, Some(11)),
        row("live", 1, 2, Some(12)),
        row("folded", 2, 1, Some(12)),
        row("moved", 3, 1, Some(13)),
        row("taken", 4, 1, Some(11)),
        row("special", 0, 3, Some(12)),
    ];
    let plan = plan(&named, &stored, &[]);
    assert_eq!(
        plan.proven_release_pairs(&stored, &named, &ReleasePairs::new()),
        ReleasePairs::from([((2, 1), (1, 2)), ((3, 1), (1, 3))])
    );
}

/// What an earlier renumbering proved follows the episode through the next.
#[test]
fn a_later_renumbering_updates_what_was_proven() {
    let named = [named(5, 7, 12)];
    let stored = [row("a", 1, 50, Some(12))];
    let plan = plan(&named, &stored, &[]);
    let known = ReleasePairs::from([((3, 2), (1, 50)), ((5, 1), (1, 9))]);
    assert_eq!(
        plan.proven_release_pairs(&stored, &named, &known),
        ReleasePairs::from([((1, 50), (5, 7)), ((3, 2), (5, 7))])
    );
}
