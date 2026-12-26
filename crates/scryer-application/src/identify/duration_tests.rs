use super::DurationSuspectReason::{FileIncomplete, TitleMismatch, VersionMismatch};
use super::*;

fn file(id: &str, name: &str, seconds: Option<i64>, edition: Option<&str>) -> DurationFile {
    DurationFile {
        file_id: id.into(),
        file_name: name.into(),
        duration_seconds: seconds,
        edition: edition.map(str::to_string),
    }
}

fn minutes(id: &str, name: &str, minutes: i64) -> DurationFile {
    file(id, name, Some(minutes * 60), None)
}

fn reason(official: i32, names: &[&str], files: &[DurationFile]) -> Option<DurationSuspectReason> {
    duration_verdict(Some(official), names, files).map(|verdict| verdict.reason)
}

fn single(official: i32, seconds: i64) -> Option<DurationSuspectReason> {
    reason(
        official,
        &["Film"],
        &[file("f", "film.mkv", Some(seconds), None)],
    )
}

#[test]
fn accepts_up_to_the_exact_limit_on_both_sides() {
    // 60 min: the 10 minute floor decides.
    assert_eq!(single(60, 70 * 60), None);
    assert_eq!(single(60, 70 * 60 + 1), Some(TitleMismatch));
    assert_eq!(single(60, 50 * 60), None);
    assert_eq!(single(60, 50 * 60 - 1), Some(TitleMismatch));
    // 200 min: 12% is 24 minutes.
    assert_eq!(single(200, 224 * 60), None);
    assert_eq!(single(200, 224 * 60 + 1), Some(TitleMismatch));
    assert_eq!(single(200, 176 * 60), None);
    assert_eq!(single(200, 176 * 60 - 1), Some(TitleMismatch));
    // PAL runs 4% short.
    assert_eq!(single(150, 150 * 60 * 96 / 100), None);
}

#[test]
fn below_half_the_runtime_is_an_incomplete_file() {
    assert_eq!(single(100, 50 * 60), Some(TitleMismatch));
    assert_eq!(single(100, 50 * 60 - 1), Some(FileIncomplete));
}

#[test]
fn missing_zero_or_negative_values_are_never_suspect() {
    let files = [minutes("f", "film.mkv", 30)];
    for official in [None, Some(0), Some(-5)] {
        assert_eq!(duration_verdict(official, &["Film"], &files), None);
    }
    for seconds in [None, Some(0), Some(-1)] {
        let files = [file("f", "film.mkv", seconds, None)];
        assert_eq!(reason(100, &["Film"], &files), None);
    }
}

#[test]
fn an_alternate_edition_may_be_longer_up_to_thirty_five_percent() {
    let cut = |seconds, edition| {
        reason(
            100,
            &["Film"],
            &[file("f", "film.mkv", Some(seconds), edition)],
        )
    };
    assert_eq!(cut(135 * 60, Some("Extended")), None);
    assert_eq!(cut(135 * 60 + 1, Some("Extended")), Some(TitleMismatch));
    assert_eq!(cut(130 * 60, None), Some(TitleMismatch));
    assert_eq!(cut(130 * 60, Some("IMAX")), Some(TitleMismatch));
    // An edition never excuses a shorter file.
    assert_eq!(cut(80 * 60, Some("Extended")), Some(TitleMismatch));
}

#[test]
fn an_edition_stated_only_by_the_file_name_counts() {
    let name = "Film (2001) - [Extended] [1080p].mkv";
    for recorded in [None, Some("")] {
        let files = [file("f", name, Some(130 * 60), recorded)];
        assert_eq!(reason(100, &["Film"], &files), None, "{recorded:?}");
    }
    let files = [file("f", name, Some(140 * 60), None)];
    let verdict = duration_verdict(Some(100), &["Film"], &files).expect("suspect");
    assert_eq!(verdict.files[0].file.edition.as_deref(), Some("Extended"));
    assert!(!verdict.files[0].longer_cut_possible);
    // A recorded edition wins over the name.
    let files = [file("f", name, Some(130 * 60), Some("IMAX"))];
    assert_eq!(reason(100, &["Film"], &files), Some(TitleMismatch));
}

#[test]
fn a_longer_file_without_an_edition_is_flagged_as_a_possible_cut() {
    let flag = |minutes_long| {
        duration_verdict(
            Some(100),
            &["Film"],
            &[minutes("f", "film.mkv", minutes_long)],
        )
        .expect("suspect")
        .files[0]
            .longer_cut_possible
    };
    assert!(flag(130));
    assert!(flag(135));
    assert!(!flag(136));
    assert!(!flag(80));
}

#[test]
fn parts_that_add_up_to_the_runtime_are_accepted() {
    for (first, second) in [
        ("Film CD1.avi", "Film CD2.avi"),
        ("Film - Part 1.mkv", "Film - Part 2.mkv"),
        ("Film.pt1.mkv", "Film.pt2.mkv"),
        ("Film Parte I.mkv", "Film Parte II.mkv"),
        ("Film disc 1.mkv", "Film disc 2.mkv"),
    ] {
        let files = [minutes("a", first, 60), minutes("b", second, 58)];
        assert_eq!(reason(120, &["Film"], &files), None, "{first}");
    }
}

#[test]
fn parts_that_do_not_add_up_are_incomplete() {
    let lone = [minutes("a", "Film CD1.avi", 70)];
    assert_eq!(reason(120, &["Film"], &lone), Some(FileIncomplete));
    let short = [
        minutes("a", "Film CD1.avi", 40),
        minutes("b", "Film CD2.avi", 40),
    ];
    assert_eq!(reason(120, &["Film"], &short), Some(FileIncomplete));
}

#[test]
fn each_version_split_into_parts_adds_up_on_its_own() {
    let files = [
        minutes("a", "Film 720p CD1.avi", 60),
        minutes("b", "Film 720p CD2.avi", 60),
        minutes("c", "Film 1080p CD1.mkv", 60),
        minutes("d", "Film 1080p CD2.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &files), None);
    let halves = [
        minutes("a", "Film 720p CD1.avi", 60),
        minutes("c", "Film 1080p CD1.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &halves), Some(FileIncomplete));
}

#[test]
fn only_files_of_one_version_are_parts_of_a_set() {
    // Another movie's half never completes this one.
    let mixed = [
        minutes("a", "Other CD1.mkv", 60),
        minutes("b", "Film CD2.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &mixed), Some(FileIncomplete));
    // The same half twice is not a whole.
    let twice = [
        minutes("a", "Film CD1.avi", 60),
        minutes("b", "Film CD1.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &twice), Some(FileIncomplete));
    // Another version's unmeasured part excuses nothing.
    let unmeasured = [
        minutes("a", "Film 720p CD1.avi", 60),
        file("b", "Film 1080p CD2.mkv", None, None),
    ];
    assert_eq!(reason(120, &["Film"], &unmeasured), Some(FileIncomplete));
    // The bitrate differs between the parts of one version.
    let bitrates = [
        minutes("a", "Film [1080p, 8.3 Mbps] - CD1.mkv", 60),
        minutes("b", "Film [1080p, 7 Mbps] - CD2.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &bitrates), None);
    let underscores = [
        minutes("a", "Film_1999_8Mbps_CD1.mkv", 60),
        minutes("b", "Film_1999_9Mbps_CD2.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &underscores), None);
    // The year does not, even beside a bitrate.
    let years = [
        minutes("a", "Film (1999) [8 Mbps] CD1.mkv", 60),
        minutes("b", "Film (2020) [9 Mbps] CD2.mkv", 60),
    ];
    assert_eq!(reason(120, &["Film"], &years), Some(FileIncomplete));
    // Measured parts that already exceed the movie are suspect whatever the
    // unmeasured one holds.
    let too_long = [
        minutes("a", "Film CD1.mkv", 90),
        minutes("b", "Film CD2.mkv", 90),
        file("c", "Film CD3.mkv", None, None),
    ];
    assert_eq!(reason(120, &["Film"], &too_long), Some(FileIncomplete));
}

#[test]
fn a_movie_named_part_seven_can_itself_be_split_into_parts() {
    let names = ["Film Parte VII"];
    let split = [
        minutes("a", "Film Parte VII - Parte I.mkv", 60),
        minutes("b", "Film Parte 7 - Parte II.mkv", 60),
    ];
    assert_eq!(reason(120, &names, &split[..1]), Some(FileIncomplete));
    let split = [
        split[0].clone(),
        minutes("b", "Film Parte VII - Parte II.mkv", 60),
    ];
    assert_eq!(reason(120, &names, &split), None);
}

#[test]
fn an_unmeasured_part_leaves_its_set_without_comparison() {
    let files = [
        minutes("a", "Film CD1.avi", 60),
        file("b", "Film CD2.avi", None, None),
    ];
    assert_eq!(reason(120, &["Film"], &files), None);
}

#[test]
fn a_part_in_the_official_name_is_not_a_file_part() {
    let names = ["Friday the 13th Part VII", "Sexta-Feira 13 - Parte 7"];
    let longer = [minutes("a", "Sexta-Feira 13 - Parte 7 (1988).mp4", 100)];
    assert_eq!(reason(88, &names, &longer), Some(TitleMismatch));
    let shorter = [minutes("a", "Sexta-Feira 13 - Parte 7 (1988).mp4", 70)];
    assert_eq!(reason(88, &names, &shorter), Some(TitleMismatch));
}

#[test]
fn a_disc_marker_still_counts_for_a_movie_whose_name_says_part() {
    let discs = [
        minutes("a", "Film Part 2 CD1.avi", 60),
        minutes("b", "Film Part 2 CD2.avi", 60),
    ];
    assert_eq!(reason(120, &["Film Part 2"], &discs), None);
}

#[test]
fn a_longer_marked_file_is_not_a_part() {
    let files = [minutes("a", "Film CD1.avi", 180)];
    assert_eq!(reason(120, &["Film"], &files), Some(TitleMismatch));
}

#[test]
fn another_matching_version_makes_it_a_version_mismatch() {
    let files = [minutes("a", "a.mkv", 100), minutes("b", "b.mkv", 140)];
    let verdict = duration_verdict(Some(100), &["Film"], &files).expect("suspect");
    assert_eq!(verdict.reason, VersionMismatch);
    assert_eq!(verdict.files[0].reason, None);
    assert_eq!(verdict.files[1].reason, Some(VersionMismatch));
}

#[test]
fn the_title_shows_its_most_serious_file() {
    let files = [minutes("a", "a.mkv", 10), minutes("b", "b.mkv", 140)];
    assert_eq!(reason(100, &["Film"], &files), Some(TitleMismatch));
}

/// Minutes and expected outcome of rows from a real library report. Nothing
/// but the numbers was kept.
#[test]
fn reported_durations_get_the_expected_reason() {
    for (measured_minutes, official) in [
        (2158, 78),
        (312, 90),
        (159, 14),
        (126, 81),
        (106, 62),
        (112, 99),
        (100, 88),
        (93, 81),
        (86, 153),
    ] {
        assert_eq!(
            reason(
                official,
                &["Film"],
                &[minutes("f", "film.mkv", measured_minutes)]
            ),
            Some(TitleMismatch),
            "{measured_minutes}/{official}"
        );
    }
    for (measured_minutes, official) in [(6, 158), (14, 155)] {
        assert_eq!(
            reason(
                official,
                &["Film"],
                &[minutes("f", "film.mkv", measured_minutes)]
            ),
            Some(FileIncomplete),
            "{measured_minutes}/{official}"
        );
    }
    for (wrong, right, official) in [(184, 83, 83), (180, 99, 100)] {
        let files = [minutes("a", "a.mkv", wrong), minutes("b", "b.mkv", right)];
        assert_eq!(reason(official, &["Film"], &files), Some(VersionMismatch));
    }
    // A zero official runtime cannot be compared.
    assert_eq!(
        duration_verdict(Some(0), &["Film"], &[minutes("f", "film.mkv", 99)]),
        None
    );
}

#[test]
fn the_fingerprint_follows_what_was_reviewed() {
    let print = |official, seconds| {
        let verdict = duration_verdict(
            Some(official),
            &["Film"],
            &[file("f", "film.mkv", Some(seconds), None)],
        )
        .expect("suspect");
        duration_fingerprint("title", "Film", Some(2000), &verdict)
    };
    let seen = print(100, 9000);
    assert!(seen.starts_with("v1:"));
    assert_eq!(seen, print(100, 9000));
    assert_ne!(seen, print(101, 9000));
    assert_ne!(seen, print(100, 9001));
}

#[test]
fn each_reason_travels_as_its_identification_code() {
    for reason in [FileIncomplete, VersionMismatch, TitleMismatch] {
        assert!(refusal::ALL.contains(&reason.code()));
    }
}
