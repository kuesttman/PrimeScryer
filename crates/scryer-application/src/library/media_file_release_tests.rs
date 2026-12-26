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
