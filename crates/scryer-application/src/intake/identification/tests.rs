use super::*;

const FIRST_HASH: &str = "0123456789abcdef0123456789abcdef";
const OTHER_HASH: &str = "fedcba9876543210fedcba9876543210";

#[test]
fn intake_identification_requires_both_md5_and_size_to_assert_identical() {
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(FIRST_HASH), Some(10)),
        ByteComparison::Identical
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(FIRST_HASH), Some(11)),
        ByteComparison::Conflict
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), Some(OTHER_HASH), Some(10)),
        ByteComparison::Different
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), None, Some(10)),
        ByteComparison::Unknown
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), Some(10), None, Some(11)),
        ByteComparison::Different
    );
    assert_eq!(
        compare_bytes(Some("not-md5"), Some(10), Some("not-md5"), Some(10)),
        ByteComparison::Unknown
    );
    assert_eq!(
        compare_bytes(Some(FIRST_HASH), None, Some(FIRST_HASH), Some(10)),
        ByteComparison::Unknown
    );
}

#[test]
fn intake_identification_does_not_guess_an_episode_from_a_folder_or_an_absolute() {
    assert!(
        parse_name("Example Show S02E03.mkv")
            .unwrap()
            .season
            .is_some()
    );
    assert_eq!(
        parse_name("Example Show S00E03.mkv").unwrap().season,
        Some(0)
    );
    assert!(parse_name("Example Show S02E03-E04.mkv").map_or(true, |name| name.unsupported));
    assert!(parse_name("Example Show - 03.mkv").map_or(true, |name| name.unsupported));
    assert!(parse_name("Example Show S02E03.pt-BR.srt").is_err());
}
