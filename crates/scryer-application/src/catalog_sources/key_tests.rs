use super::*;
use crate::catalog_sources::domain::{AudioHint, AudioHints, OfferKind, Resolution, VideoCodec};
use crate::catalog_sources::offer::{ItemOutcome, normalize_item};
use primescryer_m3u::M3uParser;

/// Offer key, ordinal and duplicate ordinal of one accepted offer.
type Assigned = (String, i64, i64);

fn movie(title: &str, year: Option<i64>) -> NormalizedOffer {
    NormalizedOffer {
        kind: OfferKind::Movie,
        title_raw: title.to_owned(),
        title_normalized: title.to_lowercase(),
        year,
        season_number: None,
        episode_number: None,
        group_title: None,
        tvg_id: None,
        tvg_name: None,
        resolution: None,
        video_codec: None,
        audio_hints: AudioHints::new(),
    }
}

fn offers_of(playlist: &str) -> Vec<NormalizedOffer> {
    M3uParser::new(playlist.as_bytes())
        .map(|item| item.expect("an in-memory read cannot fail"))
        .filter_map(|item| match normalize_item(&item) {
            ItemOutcome::Offer(offer) => Some(offer),
            _ => None,
        })
        .collect()
}

fn accepted(admission: Admission) -> PreparedOffer {
    match admission {
        Admission::Accepted(prepared) => *prepared,
        Admission::Rejected(rejection) => panic!("rejected: {rejection:?}"),
    }
}

#[test]
fn the_key_hashes_the_documented_tuple() {
    let mut offer = movie("Fake Film", Some(2001));
    offer.tvg_id = Some(" Fake.Film ".into());
    let input = offer_key_input(&offer);
    assert_eq!(input, "1:15:movie9:fake film4:2001~~9:fake.film");
    let key = offer_key(&offer);
    assert_eq!(
        key.as_str(),
        blake3_identity_hex(HashDomain::CatalogSourceOfferKey, input)
    );
    assert_eq!(key.as_str().len(), 64);
    assert_eq!(OfferKey::parse(key.as_str()), Ok(key.clone()));

    let mut episode = movie("Fake Show", None);
    episode.kind = OfferKind::Episode;
    episode.season_number = Some(2);
    episode.episode_number = Some(10);
    assert_eq!(
        offer_key_input(&episode),
        "1:17:episode9:fake show~1:22:10~"
    );

    let multibyte = movie("Ação", None);
    assert_eq!(offer_key_input(&multibyte), "1:15:movie6:ação~~~~");
}

#[test]
fn the_same_entry_always_gets_the_same_key() {
    let offer = movie("Fake Film", Some(2001));
    let first = offer_key(&offer);
    for _ in 0..3 {
        assert_eq!(offer_key(&offer.clone()), first);
    }
}

#[test]
fn only_the_key_fields_change_the_key() {
    let base = movie("Fake Film", Some(2001));
    let key = offer_key(&base);

    let outside: &[fn(&mut NormalizedOffer)] = &[
        |o: &mut NormalizedOffer| o.title_raw = "Fake Film (2001) [2160p]".into(),
        |o: &mut NormalizedOffer| o.resolution = Some(Resolution::P2160),
        |o: &mut NormalizedOffer| o.video_codec = Some(VideoCodec::Hevc),
        |o: &mut NormalizedOffer| o.audio_hints.insert(AudioHint::Dual),
        |o: &mut NormalizedOffer| o.group_title = Some("Filmes 4K".into()),
        |o: &mut NormalizedOffer| o.tvg_name = Some("Fake Film HD".into()),
        |o: &mut NormalizedOffer| o.tvg_id = Some("not canonical!".into()),
    ];
    for mutate in outside {
        let mut offer = base.clone();
        mutate(&mut offer);
        assert_eq!(offer_key(&offer), key);
    }

    let inside: &[fn(&mut NormalizedOffer)] = &[
        |o: &mut NormalizedOffer| o.kind = OfferKind::Unknown,
        |o: &mut NormalizedOffer| o.title_normalized = "fake film two".into(),
        |o: &mut NormalizedOffer| o.year = Some(2002),
        |o: &mut NormalizedOffer| o.year = None,
        |o: &mut NormalizedOffer| o.season_number = Some(1),
        |o: &mut NormalizedOffer| o.episode_number = Some(1),
        |o: &mut NormalizedOffer| o.tvg_id = Some("fake.film".into()),
    ];
    for mutate in inside {
        let mut offer = base.clone();
        mutate(&mut offer);
        assert_ne!(offer_key(&offer), key);
    }
}

#[test]
fn changing_only_the_url_keeps_the_key() {
    let extinf = "#EXTINF:-1 tvg-id=\"fake.film\" group-title=\"Movies\",Fake Film (2001) 1080p";
    let playlist = [
        "https://alpha.example.invalid/movie/fakeuser/fakepass/101.mkv",
        "http://beta.example.invalid:8080/movie/otheruser/otherpass/999.mp4",
        "https://gamma.example.invalid/vod/abc/def.avi?token=querytoken",
    ]
    .iter()
    .map(|url| format!("{extinf}\n{url}\n"))
    .collect::<String>();
    let keys: Vec<OfferKey> = offers_of(&playlist).iter().map(offer_key).collect();
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().all(|key| *key == keys[0]));

    let variants = concat!(
        "#EXTINF:-1 group-title=\"Movies\",Fake Film (2001) 720p\n",
        "https://example.invalid/movie/u1/p1/1.mkv\n",
        "#EXTINF:-1 group-title=\"Filmes 4K\",Fake Film (2001) [2160p] Dual Áudio\n",
        "https://example.invalid/movie/u1/p1/2.mkv\n",
    );
    let keys: Vec<OfferKey> = offers_of(variants).iter().map(offer_key).collect();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0], keys[1]);
}

#[test]
fn tvg_ids_are_canonical_or_absent() {
    let long = "a".repeat(MAX_TVG_ID_CHARS + 1);
    let longest = "a".repeat(MAX_TVG_ID_CHARS);
    for (raw, canonical) in [
        (Some(" Fake.Film "), Some("fake.film")),
        (Some("x_y-1.2"), Some("x_y-1.2")),
        (Some("tt0000001"), Some("tt0000001")),
        (Some(longest.as_str()), Some(longest.as_str())),
        (Some(long.as_str()), None),
        (Some("a b"), None),
        (Some("ÁB"), None),
        (Some(""), None),
        (Some("   "), None),
        (None, None),
    ] {
        assert_eq!(canonical_tvg_id(raw).as_deref(), canonical, "{raw:?}");
    }
}

#[test]
fn exact_duplicates_get_ordinals_one_two_three() {
    let mut keys = SnapshotKeys::new();
    let sequence = [
        movie("Alpha", Some(2001)),
        movie("Alpha", Some(2001)),
        movie("Beta", None),
        movie("Alpha", Some(2001)),
        movie("Beta", None),
    ];
    let prepared: Vec<PreparedOffer> = sequence
        .into_iter()
        .map(|offer| {
            accepted(
                keys.admit(SanitizedOffer::assume_sanitized(offer))
                    .expect("under the limits"),
            )
        })
        .collect();
    let ordinals: Vec<(i64, i64)> = prepared
        .iter()
        .map(|p| (p.ordinal(), p.duplicate_ordinal()))
        .collect();
    assert_eq!(ordinals, vec![(1, 1), (2, 2), (3, 1), (4, 3), (5, 2)]);
    assert!(prepared.iter().all(|p| p.key_version() == KEY_VERSION));
    assert_eq!(prepared[0].offer_key(), prepared[1].offer_key());
    assert_ne!(prepared[0].offer_key(), prepared[2].offer_key());
    assert_eq!(keys.accepted(), 5);
    assert_eq!(keys.duplicate_entries(), 3);
    assert_eq!(keys.distinct_keys(), 2);
}

#[test]
fn batch_boundaries_do_not_change_ordinals_or_the_fingerprint() {
    let sequence: Vec<NormalizedOffer> = (0..50)
        .map(|index| movie(&format!("Title {}", index % 7), Some(2000 + index % 3)))
        .collect();
    let mut reference: Option<(Vec<Assigned>, String)> = None;
    for batch in [1usize, 2, 3, 7, 1_000] {
        let mut keys = SnapshotKeys::new();
        let mut assigned = Vec::new();
        for chunk in sequence.chunks(batch) {
            let written: Vec<PreparedOffer> = chunk
                .iter()
                .cloned()
                .map(|offer| {
                    accepted(
                        keys.admit(SanitizedOffer::assume_sanitized(offer))
                            .expect("under the limits"),
                    )
                })
                .collect();
            assigned.extend(written.into_iter().map(|p| {
                (
                    p.offer_key().as_str().to_owned(),
                    p.ordinal(),
                    p.duplicate_ordinal(),
                )
            }));
        }
        let result = (assigned, keys.fingerprint());
        match &reference {
            Some(expected) => assert_eq!(&result, expected, "batch {batch}"),
            None => reference = Some(result),
        }
    }
}

#[test]
fn the_65th_duplicate_is_rejected_without_an_ordinal() {
    let mut keys = SnapshotKeys::new();
    for expected in 1..=MAX_DUPLICATE_ORDINAL {
        let prepared = accepted(
            keys.admit(SanitizedOffer::assume_sanitized(movie("Same", None)))
                .expect("under the limits"),
        );
        assert_eq!(prepared.duplicate_ordinal(), expected);
        assert_eq!(prepared.ordinal(), expected);
    }
    assert_eq!(
        keys.admit(SanitizedOffer::assume_sanitized(movie("Same", None))),
        Ok(Admission::Rejected(EntryRejection::DuplicateLimit))
    );
    let next = accepted(
        keys.admit(SanitizedOffer::assume_sanitized(movie("Other", None)))
            .expect("under the limits"),
    );
    assert_eq!(
        (next.ordinal(), next.duplicate_ordinal()),
        (MAX_DUPLICATE_ORDINAL + 1, 1)
    );
    assert_eq!(keys.accepted(), MAX_DUPLICATE_ORDINAL + 1);
}

#[test]
fn the_entry_limit_fails_the_sync() {
    assert_eq!(SnapshotKeys::new().max_entries, MAX_ENTRIES_PER_SNAPSHOT);
    let mut keys = SnapshotKeys::with_max_entries(3);
    for index in 0..3 {
        accepted(
            keys.admit(SanitizedOffer::assume_sanitized(movie(
                &format!("Title {index}"),
                None,
            )))
            .expect("under the limit"),
        );
    }
    assert_eq!(
        keys.admit(SanitizedOffer::assume_sanitized(movie(
            "One too many",
            None
        ))),
        Err(CatalogRefusal::new(refusal::TOO_MANY_ENTRIES))
    );
}

#[test]
fn the_fingerprint_is_equality_of_keys_and_multiplicities() {
    fn fingerprint_of(offers: Vec<NormalizedOffer>) -> String {
        let mut keys = SnapshotKeys::new();
        for offer in offers {
            accepted(
                keys.admit(SanitizedOffer::assume_sanitized(offer))
                    .expect("under the limits"),
            );
        }
        keys.fingerprint()
    }

    let a = || movie("Alpha", Some(2001));
    let b = || movie("Beta", None);
    let reference = fingerprint_of(vec![a(), b(), a()]);
    assert!(OfferKey::parse(&reference).is_ok());
    assert_eq!(fingerprint_of(vec![b(), a(), a()]), reference);
    assert_eq!(fingerprint_of(vec![a(), a(), b()]), reference);
    assert_ne!(fingerprint_of(vec![a(), b()]), reference);
    assert_ne!(fingerprint_of(vec![a(), b(), b()]), reference);

    let mut hd = a();
    hd.resolution = Some(Resolution::P720);
    let mut uhd = a();
    uhd.resolution = Some(Resolution::P2160);
    assert_eq!(fingerprint_of(vec![hd, b(), uhd]), reference);

    let empty = SnapshotKeys::new().fingerprint();
    assert_ne!(empty, reference);
    assert_eq!(empty, SnapshotKeys::new().fingerprint());
}

#[test]
fn the_fingerprint_spans_chunks_without_depending_on_order() {
    let offers: Vec<NormalizedOffer> = (0..(FINGERPRINT_CHUNK_PAIRS + 100))
        .map(|index| movie(&format!("Title {index}"), None))
        .collect();
    let mut forward = SnapshotKeys::new();
    for offer in offers.iter().cloned() {
        accepted(
            forward
                .admit(SanitizedOffer::assume_sanitized(offer))
                .expect("under the limits"),
        );
    }
    let mut backward = SnapshotKeys::new();
    for offer in offers.iter().rev().cloned() {
        accepted(
            backward
                .admit(SanitizedOffer::assume_sanitized(offer))
                .expect("under the limits"),
        );
    }
    assert_eq!(forward.fingerprint(), backward.fingerprint());

    let mut one_less = SnapshotKeys::new();
    for offer in offers.iter().skip(1).cloned() {
        accepted(
            one_less
                .admit(SanitizedOffer::assume_sanitized(offer))
                .expect("under the limits"),
        );
    }
    assert_ne!(one_less.fingerprint(), forward.fingerprint());
}

#[test]
fn a_prepared_offer_becomes_a_valid_row() {
    let mut keys = SnapshotKeys::new();
    let mut offer = movie("Fake Film", Some(2001));
    offer.resolution = Some(Resolution::P1080);
    let prepared = accepted(
        keys.admit(SanitizedOffer::assume_sanitized(offer))
            .expect("under the limits"),
    );
    let key = prepared.offer_key().clone();
    let row = prepared.into_row("offer-1".into(), "snap-1".into(), "src-1".into());
    assert_eq!(row.validate(), Ok(()));
    assert_eq!(row.offer_key, key);
    assert_eq!(
        (row.ordinal, row.duplicate_ordinal, row.key_version),
        (1, 1, 1)
    );
    assert_eq!(row.resolution, Some(Resolution::P1080));
}
