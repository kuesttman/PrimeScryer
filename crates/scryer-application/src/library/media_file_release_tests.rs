use super::*;

const DOWNLOAD: &str = "Some.Show.S01E04.1080p.AMZN.WEB-DL.x265-GROUP.mkv";

#[test]
fn a_download_name_gives_every_fact() {
    let release = InsertMediaFileInput {
        file_path: "/library/Some Show (2024) S01E04.mkv".into(),
        original_file_path: Some(format!("/incoming/{DOWNLOAD}")),
        ..Default::default()
    }
    .media_file_release(ReleaseDataOrigin::Import);
    assert_eq!(release.original_name, DOWNLOAD);
    assert_eq!(release.name_source, ReleaseNameSource::Download);
    assert_eq!(release.release_group.as_deref(), Some("GROUP"));
    assert_eq!(release.streaming_service.as_deref(), Some("AMZN"));
    assert_eq!(release.source.as_deref(), Some("WEB-DL"));
    assert_eq!(release.resolution.as_deref(), Some("1080p"));
    assert_eq!(release.edition, None);
    assert_eq!(release.origin, ReleaseDataOrigin::Import);
}

#[test]
fn recorded_values_come_before_the_names() {
    let release = InsertMediaFileInput {
        file_path: "C:\\library\\Some.Movie.2001.Extended.2160p.BluRay.REMUX-OTHER.mkv".into(),
        release_group: Some("GRP".into()),
        ..Default::default()
    }
    .media_file_release(ReleaseDataOrigin::Scan);
    assert_eq!(
        release.original_name,
        "Some.Movie.2001.Extended.2160p.BluRay.REMUX-OTHER.mkv"
    );
    assert_eq!(release.name_source, ReleaseNameSource::Current);
    assert_eq!(release.release_group.as_deref(), Some("GRP"));
    assert_eq!(release.source.as_deref(), Some("Remux"));
    assert!(release.edition.is_some());
}

#[test]
fn the_downloaded_name_declares_audio_and_remux_and_the_current_one_does_not_declare_audio() {
    let release = InsertMediaFileInput {
        file_path: "/library/Some Movie (2024) DTS-HD MA 7.1.mkv".into(),
        original_file_path: Some("/incoming/Some.Movie.2024.1080p.WEB-DL.DDP5.1-GRP.mkv".into()),
        ..Default::default()
    }
    .media_file_release(ReleaseDataOrigin::Import);
    assert_eq!(release.declared_audio.as_deref(), Some("DDP"));
    assert_eq!(release.declared_audio_channels.as_deref(), Some("5.1"));
    assert!(!release.is_remux);

    let current_only = derive_media_file_release(
        "Some.Movie.2024.mkv",
        ReleaseNameSource::Download,
        ReleaseDataOrigin::Backfill,
        ReleaseNameHints {
            current_name: Some("Some Movie (2024) Remux-GRP DDP5.1.mkv"),
            ..Default::default()
        },
    );
    assert_eq!(current_only.declared_audio, None);
    assert!(current_only.is_remux);
}

#[test]
fn a_catalog_original_path_is_the_downloaded_name() {
    assert_eq!(
        release_original_name(
            "/library/Film (2024).mkv",
            Some("C:\\in\\Film.2024-GRP.mkv")
        ),
        ("Film.2024-GRP.mkv", ReleaseNameSource::Download)
    );
    assert_eq!(
        release_original_name("/library/Film (2024).mkv", None),
        ("Film (2024).mkv", ReleaseNameSource::Current)
    );
}

fn row(name: &str, source: ReleaseNameSource, size_bytes: i64) -> MediaFileReleaseRow {
    MediaFileReleaseRow {
        release: derive_media_file_release(
            name,
            source,
            ReleaseDataOrigin::Scan,
            ReleaseNameHints::default(),
        ),
        size_bytes,
        signature_scheme: None,
        signature_value: None,
    }
}

#[test]
fn a_name_is_replaced_only_by_a_stronger_source_or_by_other_content() {
    use ReleaseNameSource::{Current, Download, History};
    let decide = |kept: &MediaFileReleaseRow, incoming, content| {
        decide_media_file_release(Some(kept), incoming, content)
    };
    let download = row("Film.2024.1080p.AMZN.WEB-DL-ONE.mkv", Download, 1);
    // Neither another download name, a history nor a new size takes its place.
    for (name, source) in [("Film-TWO.mkv", Download), ("Film-TWO.mkv", History)] {
        let next = decide(&download, row(name, source, 1), ReleaseContent::Keep);
        assert_eq!(next, None, "{name}");
    }
    let resized = decide(&download, row("Film.mkv", Current, 2), ReleaseContent::Keep)
        .expect("the size is followed");
    assert_eq!(resized.release, download.release);
    // The importer's replacement does, whatever the size says.
    let replaced = decide(
        &download,
        row("Film-TWO.mkv", Download, 1),
        ReleaseContent::Replace,
    )
    .expect("replaced");
    assert_eq!(replaced.release.original_name, "Film-TWO.mkv");
    assert_eq!(replaced.release.streaming_service, None);

    let current = row("Film.NF.mkv", Current, 1);
    let history = decide(
        &current,
        row("Film-OLD.mkv", History, 1),
        ReleaseContent::Keep,
    )
    .expect("a history promotes a current name");
    assert_eq!(history.release.name_source, History);
    assert_eq!(history.release.streaming_service.as_deref(), Some("NF"));
    let redone = decide(&current, row("Other.mkv", Current, 2), ReleaseContent::Keep)
        .expect("a changed file is read again");
    assert_eq!(redone.release.original_name, "Other.mkv");
    assert_eq!(redone.release.streaming_service, None);
}

#[test]
fn a_current_name_does_not_make_a_known_source_a_remux() {
    use ReleaseNameSource::{Current, Download};
    let remux = "Film.2024.1080p.BluRay.REMUX-GRP.mkv";
    let web = row("Film.2024.1080p.WEB-DL-GRP.mkv", Download, 1);
    assert_eq!(
        decide_media_file_release(Some(&web), row(remux, Current, 1), ReleaseContent::Keep),
        None
    );
    let unknown = decide_media_file_release(
        Some(&row("Film.2024.mkv", Download, 1)),
        row(remux, Current, 1),
        ReleaseContent::Keep,
    )
    .expect("an unknown source is filled");
    assert!(unknown.release.is_remux);
    assert_eq!(unknown.release.source.as_deref(), Some("Remux"));

    let derived = InsertMediaFileInput {
        file_path: format!("/library/{remux}"),
        original_file_path: Some("/incoming/Film.2024.1080p.WEB-DL-GRP.mkv".into()),
        ..Default::default()
    }
    .media_file_release(ReleaseDataOrigin::Import);
    assert_eq!(derived.source.as_deref(), Some("WEB-DL"));
    assert!(!derived.is_remux);
}

#[test]
fn a_current_name_never_declares_audio_for_a_kept_row() {
    let kept = row("Film.mkv", ReleaseNameSource::Current, 1);
    let renamed = row("Film 1080p DTS 5.1.mkv", ReleaseNameSource::Current, 1);
    assert_eq!(
        decide_media_file_release(Some(&kept), renamed, ReleaseContent::Keep),
        None
    );
}
