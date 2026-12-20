use super::*;
use crate::catalog_sources::domain::{AudioHint, AudioHints};
use crate::catalog_sources::key::{Admission, SnapshotKeys};
use scryer_domain::title_spelling::title_lookup_form;

fn movie(title: &str) -> NormalizedOffer {
    NormalizedOffer {
        kind: OfferKind::Movie,
        title_raw: title.to_owned(),
        title_normalized: title_lookup_form(title),
        year: Some(2001),
        season_number: None,
        episode_number: None,
        group_title: Some("Group".to_owned()),
        tvg_id: Some("fake.film".to_owned()),
        tvg_name: Some("Fake Film".to_owned()),
        resolution: Some(Resolution::P1080),
        video_codec: Some(VideoCodec::Hevc),
        audio_hints: AudioHints::new(),
    }
}

fn write(offer: NormalizedOffer) -> Result<CatalogOfferWrite, CatalogRefusal> {
    CatalogOfferWrite::new(SanitizedOffer::assume_sanitized(offer), 1, 1)
}

fn reason(result: Result<CatalogOfferWrite, CatalogRefusal>) -> &'static str {
    result.expect_err("the value is refused").reason()
}

#[test]
fn a_sanitized_offer_keeps_its_fields_and_ordinals_as_given() {
    let mut offer = movie("Fake Film");
    offer.audio_hints.insert(AudioHint::Dual);
    let key = offer_key(&offer);
    let written = CatalogOfferWrite::new(SanitizedOffer::assume_sanitized(offer), 7, 3)
        .expect("a valid offer is accepted");
    assert_eq!(written.ordinal(), 7);
    assert_eq!(written.duplicate_ordinal(), 3);
    assert_eq!(written.offer_key(), &key);
    assert_eq!(written.key_version(), KEY_VERSION);
    assert_eq!(written.kind(), OfferKind::Movie);
    assert_eq!(written.title_raw(), "Fake Film");
    assert_eq!(written.title_normalized(), "fake film");
    assert_eq!(written.year(), Some(2001));
    assert_eq!(written.group_title(), Some("Group"));
    assert_eq!(written.tvg_id(), Some("fake.film"));
    assert_eq!(written.tvg_name(), Some("Fake Film"));
    assert_eq!(written.resolution(), Some(Resolution::P1080));
    assert_eq!(written.video_codec(), Some(VideoCodec::Hevc));
    assert_eq!(written.audio_hints_json(), "[\"dual\"]");
}

#[test]
fn a_prepared_offer_writes_the_same_as_its_sanitized_offer() {
    let mut keys = SnapshotKeys::new();
    let mut prepared = Vec::new();
    for _ in 0..2 {
        match keys
            .admit(SanitizedOffer::assume_sanitized(movie("Fake Film")))
            .expect("admitted")
        {
            Admission::Accepted(offer) => prepared.push(*offer),
            Admission::Rejected(rejection) => panic!("rejected: {rejection:?}"),
        }
    }
    let second = prepared.pop().expect("two offers");
    let from_prepared = CatalogOfferWrite::from_prepared(second).expect("accepted");
    let direct = CatalogOfferWrite::new(SanitizedOffer::assume_sanitized(movie("Fake Film")), 2, 2)
        .expect("accepted");
    assert_eq!(from_prepared, direct);
    assert_eq!(from_prepared.ordinal(), 2);
    assert_eq!(from_prepared.duplicate_ordinal(), 2);
}

#[test]
fn a_title_longer_than_the_column_once_normalized_is_refused() {
    // U+FDFA is one character that NFKC spells as eighteen.
    let raw = "\u{FDFA}".repeat(100);
    let mut offer = movie(&raw);
    assert!(raw.chars().count() <= 512);
    assert!(offer.title_normalized.chars().count() > 512);
    assert_eq!(reason(write(offer.clone())), refusal::ENTRY_FIELD_TOO_LONG);

    offer.title_normalized = "a".repeat(512);
    assert!(write(offer.clone()).is_ok(), "512 characters fit");
    offer.title_normalized = "\u{00e9}".repeat(512);
    assert!(write(offer.clone()).is_ok(), "the limit counts characters");
    offer.title_normalized.push('a');
    assert_eq!(reason(write(offer)), refusal::ENTRY_FIELD_TOO_LONG);

    let long_raw = movie(&"b".repeat(513));
    assert_eq!(reason(write(long_raw)), refusal::ENTRY_FIELD_TOO_LONG);
}

#[test]
fn nul_and_control_characters_are_refused_before_any_bind() {
    for bad in [
        "Fake\u{0}Film",
        "Fake\u{1b}Film",
        "Fake\u{7f}Film",
        "Fake\u{85}Film",
    ] {
        let mut offer = movie("Fake Film");
        offer.title_raw = bad.to_owned();
        assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);

        let mut offer = movie("Fake Film");
        offer.title_normalized = bad.to_owned();
        assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);

        for field in 0..3 {
            let mut offer = movie("Fake Film");
            let slot = match field {
                0 => &mut offer.group_title,
                1 => &mut offer.tvg_id,
                _ => &mut offer.tvg_name,
            };
            *slot = Some(bad.to_owned());
            assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
        }
    }
    // A control character in an overlong text is still reported as such.
    let mut offer = movie("Fake Film");
    offer.title_raw = format!("{}\u{0}", "c".repeat(600));
    assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
}

/// Sets one optional text field of an offer.
type SetText = fn(&mut NormalizedOffer, String);

#[test]
fn optional_text_follows_its_column_limit() {
    let cases: [(usize, SetText); 3] = [
        (256, |offer, value| offer.group_title = Some(value)),
        (128, |offer, value| offer.tvg_id = Some(value)),
        (512, |offer, value| offer.tvg_name = Some(value)),
    ];
    for (limit, set) in cases {
        let mut fits = movie("Fake Film");
        set(&mut fits, "x".repeat(limit));
        assert!(write(fits).is_ok(), "{limit} characters fit");
        let mut over = movie("Fake Film");
        set(&mut over, "x".repeat(limit + 1));
        assert_eq!(reason(write(over)), refusal::ENTRY_FIELD_TOO_LONG);
    }
}

#[test]
fn numbers_outside_their_columns_are_refused() {
    let mut offer = movie("Fake Film");
    offer.year = Some(1_869);
    assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
    let mut offer = movie("Fake Film");
    offer.year = Some(2_201);
    assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
    let mut offer = movie("Fake Film");
    offer.season_number = Some(10_000);
    assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
    let mut offer = movie("Fake Film");
    offer.episode_number = Some(-1);
    assert_eq!(reason(write(offer)), refusal::ENTRY_DIRECTIVE_MALFORMED);
    let mut offer = movie("Fake Film");
    offer.season_number = Some(0);
    offer.episode_number = Some(99_999);
    assert!(write(offer).is_ok());

    let ordinal = |ordinal, duplicate| {
        CatalogOfferWrite::new(
            SanitizedOffer::assume_sanitized(movie("Fake Film")),
            ordinal,
            duplicate,
        )
    };
    assert_eq!(reason(ordinal(0, 1)), refusal::TOO_MANY_ENTRIES);
    assert_eq!(reason(ordinal(500_001, 1)), refusal::TOO_MANY_ENTRIES);
    assert!(ordinal(500_000, 64).is_ok());
    assert_eq!(reason(ordinal(1, 0)), refusal::ENTRY_DUPLICATE_LIMIT);
    assert_eq!(reason(ordinal(1, 65)), refusal::ENTRY_DUPLICATE_LIMIT);
}

#[test]
fn an_empty_raw_title_is_refused() {
    let mut offer = movie("Fake Film");
    offer.title_raw = String::new();
    assert_eq!(reason(write(offer)), refusal::ENTRY_TITLE_MISSING);
}

#[test]
fn debug_prints_no_list_text() {
    let mut offer = movie("Secret Title Text");
    offer.group_title = Some("Secret Group Text".to_owned());
    offer.tvg_name = Some("Secret Name Text".to_owned());
    let printed = format!("{:?}", write(offer).expect("accepted"));
    assert!(!printed.contains("Secret"), "{printed}");
    assert!(!printed.to_lowercase().contains("secret"), "{printed}");
}
