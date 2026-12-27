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
