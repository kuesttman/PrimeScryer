use super::*;
use chrono::TimeZone;

/// A change that must make an offer row invalid.
type OfferMutation = fn(&mut CatalogOffer);

fn at(seconds: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + seconds, 0)
        .single()
        .expect("fixed instant")
}

fn key(fill: char) -> OfferKey {
    OfferKey::parse(&fill.to_string().repeat(OFFER_KEY_HEX_LEN)).expect("valid key")
}

fn source() -> CatalogSource {
    CatalogSource {
        id: "src-1".into(),
        name: SourceName::parse("Fake Source").expect("valid name"),
        adapter: SourceAdapter::M3u,
        origin: SourceOrigin::Url,
        url_encrypted: Some("ciphertext".into()),
        url_revision: 0,
        enabled: true,
        acquisition_enabled: false,
        acquisition_connections: 1,
        network_policy: NetworkPolicy::PublicOnly,
        sync_interval: SyncInterval::default(),
        next_sync_at: Some(at(60)),
        last_generation: 0,
        last_sync_at: None,
        last_sync_outcome: None,
        last_sync_reason: None,
        last_sync_generation: None,
        last_sync_entries_accepted: None,
        last_sync_entries_rejected: None,
        archived_at: None,
        archived_by_user_id: None,
        created_by_user_id: Some("user-1".into()),
        created_at: at(0),
        updated_at: at(0),
    }
}

fn snapshot() -> CatalogSnapshot {
    CatalogSnapshot {
        id: "snap-1".into(),
        source_id: "src-1".into(),
        generation: 1,
        trigger: SyncTrigger::Manual,
        status: SnapshotStatus::Building,
        failure_reason: None,
        url_revision: 0,
        entries_read: 0,
        entries_accepted: 0,
        entries_rejected: 0,
        rejections: RejectionCounts::new(),
        duplicate_entries: 0,
        bytes_read: 0,
        key_fingerprint: None,
        comparison_status: ComparisonStatus::Pending,
        comparison_run: 0,
        comparison_cursor: 0,
        comparison_policy_version: None,
        comparison_failure_reason: None,
        comparison_completed_at: None,
        owned_count: 0,
        missing_count: 0,
        version_differs_count: 0,
        not_in_catalog_count: 0,
        uncertain_count: 0,
        offers_purged_at: None,
        started_at: at(0),
        completed_at: None,
        activated_at: None,
        superseded_at: None,
    }
}

fn offer() -> CatalogOffer {
    CatalogOffer {
        id: "offer-1".into(),
        snapshot_id: "snap-1".into(),
        source_id: "src-1".into(),
        ordinal: 1,
        offer_key: key('a'),
        key_version: 1,
        duplicate_ordinal: 1,
        kind: OfferKind::Movie,
        title_raw: "Fake Film (2001)".into(),
        title_normalized: "fake film".into(),
        year: Some(2001),
        season_number: None,
        episode_number: None,
        group_title: Some("Movies".into()),
        tvg_id: None,
        tvg_name: None,
        resolution: Some(Resolution::P1080),
        video_codec: None,
        audio_hints: AudioHints::new(),
    }
}

fn matched() -> CatalogMatch {
    CatalogMatch {
        offer_id: "offer-1".into(),
        snapshot_id: "snap-1".into(),
        comparison_run: 1,
        offer_key: key('a'),
        sort_key: "fake film".into(),
        verdict: MatchVerdict::Missing,
        reason_code: None,
        confidence: 95,
        target_title_id: Some("title-1".into()),
        target_episode_id: None,
        target_facet: Some("movie".into()),
        candidates: vec![],
        decision: None,
        in_plan: true,
        in_review: false,
        policy_version: "catalog-compare-v1".into(),
        computed_at: at(0),
    }
}

fn decision(kind: ReviewDecision, target: Option<&str>) -> CatalogReviewDecision {
    CatalogReviewDecision {
        source_id: "src-1".into(),
        offer_key: key('b'),
        key_version: 1,
        decision: kind,
        target_title_id: target.map(str::to_owned),
        target_episode_id: None,
        offer_title: "fake film".into(),
        decided_by_user_id: "user-1".into(),
        decided_at: at(0),
    }
}

#[test]
fn the_text_domain_refuses_c0_del_and_c1_and_nothing_else() {
    let cases: &[(char, bool)] = &[
        ('\u{0}', true),
        ('\u{9}', true),
        ('\u{1F}', true),
        ('\u{20}', false),
        ('\u{7E}', false),
        ('\u{7F}', true),
        ('\u{80}', true),
        ('\u{9F}', true),
        ('\u{A0}', false),
        ('é', false),
        ('\u{FFFD}', false),
    ];
    for (c, forbidden) in cases {
        assert_eq!(is_forbidden_control(*c), *forbidden, "{:?}", u32::from(*c));
        let text = format!("a{c}b");
        assert_eq!(
            check_text("title_raw", &text, 1, 10).is_err(),
            *forbidden,
            "{:?}",
            u32::from(*c)
        );
    }
}

#[test]
fn text_limits_count_characters_not_bytes() {
    let accented = "é".repeat(MAX_TITLE_CHARS);
    assert!(check_text("title_raw", &accented, 1, MAX_TITLE_CHARS).is_ok());
    let over = "é".repeat(MAX_TITLE_CHARS + 1);
    assert_eq!(
        check_text("title_raw", &over, 1, MAX_TITLE_CHARS),
        Err(DomainViolation::Length { field: "title_raw" })
    );
    assert_eq!(
        check_text("title_raw", "", 1, MAX_TITLE_CHARS),
        Err(DomainViolation::Length { field: "title_raw" })
    );
    assert!(check_text("title_normalized", "", 0, MAX_TITLE_CHARS).is_ok());
    assert!(check_optional_text("tvg_id", None, MAX_TVG_ID_CHARS).is_ok());
}

#[test]
fn ids_are_short_ascii_tokens() {
    for valid in ["a", "6f1c2d3e-0000-4000-8000-000000000001", "x_y-Z9"] {
        assert!(check_id("id", valid).is_ok(), "{valid}");
    }
    let long = "a".repeat(MAX_ID_CHARS + 1);
    for invalid in ["", "a b", "a\"b", "é", long.as_str()] {
        assert_eq!(
            check_id("id", invalid),
            Err(DomainViolation::Id { field: "id" })
        );
    }
}

#[test]
fn a_source_name_refuses_with_a_code() {
    let cases: &[(&str, Result<&str, &str>)] = &[
        ("Fake Source", Ok("Fake Source")),
        ("  padded  ", Ok("padded")),
        ("", Err(refusal::NAME_REQUIRED)),
        ("   ", Err(refusal::NAME_REQUIRED)),
        ("bad\u{0}name", Err(refusal::NAME_INVALID)),
        ("bad\u{85}name", Err(refusal::NAME_INVALID)),
    ];
    for (raw, expected) in cases {
        let parsed = SourceName::parse(raw);
        match expected {
            Ok(name) => assert_eq!(
                parsed.map(|n| n.as_str().to_owned()).ok().as_deref(),
                Some(*name)
            ),
            Err(reason) => assert_eq!(parsed.err().map(CatalogRefusal::reason), Some(*reason)),
        }
    }
    let longest = "n".repeat(MAX_SOURCE_NAME_CHARS);
    assert!(SourceName::parse(&longest).is_ok());
    let too_long = "n".repeat(MAX_SOURCE_NAME_CHARS + 1);
    assert_eq!(
        SourceName::parse(&too_long)
            .err()
            .map(CatalogRefusal::reason),
        Some(refusal::NAME_INVALID)
    );
}

#[test]
fn the_sync_interval_is_bounded() {
    for (seconds, ok) in [
        (MIN_SYNC_INTERVAL_SECONDS - 1, false),
        (MIN_SYNC_INTERVAL_SECONDS, true),
        (DEFAULT_SYNC_INTERVAL_SECONDS, true),
        (MAX_SYNC_INTERVAL_SECONDS, true),
        (MAX_SYNC_INTERVAL_SECONDS + 1, false),
        (-1, false),
        (i64::MAX, false),
    ] {
        let result = SyncInterval::new(seconds);
        assert_eq!(result.is_ok(), ok, "{seconds}");
        if !ok {
            assert_eq!(
                result.err().map(CatalogRefusal::reason),
                Some(refusal::INTERVAL_INVALID)
            );
        }
    }
    assert_eq!(SyncInterval::default().seconds(), 86_400);
}

#[test]
fn offer_keys_are_64_lowercase_hex_digits() {
    assert!(OfferKey::parse(&"0".repeat(64)).is_ok());
    for invalid in [
        "",
        "A".repeat(64).as_str(),
        "g".repeat(64).as_str(),
        "0".repeat(63).as_str(),
    ] {
        assert!(OfferKey::parse(invalid).is_err());
    }
    let digest = [0xABu8; 32];
    assert_eq!(OfferKey::from_digest(&digest).as_str(), "ab".repeat(32));
}

#[test]
fn stored_enums_round_trip_and_refuse_unknown_values() {
    fn round_trip<T: Copy + PartialEq + std::fmt::Debug>(
        all: &[T],
        as_str: fn(T) -> &'static str,
        parse: fn(&str) -> Option<T>,
    ) {
        for value in all {
            let text = as_str(*value);
            assert_eq!(parse(text), Some(*value));
            assert!(!text.is_empty());
        }
        assert_eq!(parse("nonexistent"), None);
    }
    round_trip(
        SourceAdapter::ALL,
        SourceAdapter::as_str,
        SourceAdapter::parse,
    );
    round_trip(SourceOrigin::ALL, SourceOrigin::as_str, SourceOrigin::parse);
    round_trip(
        NetworkPolicy::ALL,
        NetworkPolicy::as_str,
        NetworkPolicy::parse,
    );
    round_trip(SyncTrigger::ALL, SyncTrigger::as_str, SyncTrigger::parse);
    round_trip(
        SnapshotStatus::ALL,
        SnapshotStatus::as_str,
        SnapshotStatus::parse,
    );
    round_trip(
        ComparisonStatus::ALL,
        ComparisonStatus::as_str,
        ComparisonStatus::parse,
    );
    round_trip(SyncOutcome::ALL, SyncOutcome::as_str, SyncOutcome::parse);
    round_trip(OfferKind::ALL, OfferKind::as_str, OfferKind::parse);
    round_trip(MatchVerdict::ALL, MatchVerdict::as_str, MatchVerdict::parse);
    round_trip(
        ReviewDecision::ALL,
        ReviewDecision::as_str,
        ReviewDecision::parse,
    );
    round_trip(Resolution::ALL, Resolution::as_str, Resolution::parse);
    round_trip(VideoCodec::ALL, VideoCodec::as_str, VideoCodec::parse);
    round_trip(AudioHint::ALL, AudioHint::as_str, AudioHint::parse);
}

#[test]
fn canonical_hints_use_the_column_alphabet() {
    let hints = Resolution::ALL
        .iter()
        .map(|value| value.as_str())
        .chain(VideoCodec::ALL.iter().map(|value| value.as_str()))
        .chain(AudioHint::ALL.iter().map(|value| value.as_str()));
    for hint in hints {
        assert!(
            (1..=MAX_CANONICAL_HINT_CHARS).contains(&hint.len()),
            "{hint}"
        );
        assert!(
            hint.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "{hint}"
        );
    }
}

#[test]
fn snapshot_states_only_move_forward() {
    use SnapshotStatus::*;
    let allowed = [(Building, Active), (Building, Failed), (Active, Superseded)];
    for from in SnapshotStatus::ALL {
        for to in SnapshotStatus::ALL {
            assert_eq!(
                from.can_advance_to(*to),
                allowed.contains(&(*from, *to)),
                "{from} -> {to}"
            );
        }
    }
    assert!(Superseded.is_terminal() && Failed.is_terminal());
    assert!(!Building.is_terminal() && !Active.is_terminal());
}

#[test]
fn audio_hints_store_in_one_canonical_form() {
    let mut hints = AudioHints::new();
    assert_eq!(hints.to_json(), "[]");
    hints.insert(AudioHint::Dub);
    hints.insert(AudioHint::Dual);
    hints.insert(AudioHint::Dub);
    assert_eq!(hints.to_json(), "[\"dual\",\"dub\"]");
    assert_eq!(AudioHints::parse_json(&hints.to_json()), Ok(hints.clone()));
    assert_eq!(AudioHints::parse_json("[]"), Ok(AudioHints::new()));

    let mut every = AudioHints::new();
    for hint in AudioHint::ALL {
        every.insert(*hint);
    }
    let json = every.to_json();
    assert!(json.len() <= MAX_AUDIO_HINTS_JSON_BYTES);
    assert!(
        json.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"\",[]".contains(&b))
    );

    for invalid in [
        "",
        "[",
        "[\"dub\",\"dual\"]",
        "[\"dub\",\"dub\"]",
        "[ \"dub\"]",
        "[\"DUB\"]",
        "[\"other\"]",
        "[\"dub\",]",
    ] {
        assert!(AudioHints::parse_json(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn rejection_counts_keep_only_entry_codes() {
    let mut counts = RejectionCounts::new();
    assert_eq!(counts.to_json(), "{}");
    counts
        .record(refusal::ENTRY_LIVE_CHANNEL)
        .expect("entry code");
    counts
        .record(refusal::ENTRY_LIVE_CHANNEL)
        .expect("entry code");
    counts
        .record(refusal::ENTRY_TITLE_MISSING)
        .expect("entry code");
    assert!(counts.record(refusal::EMPTY).is_err());
    assert_eq!(counts.get(refusal::ENTRY_LIVE_CHANNEL), 2);
    assert_eq!(counts.total(), 3);
    let json = counts.to_json();
    assert_eq!(
        json,
        "{\"CATALOG_SOURCE_ENTRY_LIVE_CHANNEL\":2,\"CATALOG_SOURCE_ENTRY_TITLE_MISSING\":1}"
    );
    assert_eq!(RejectionCounts::parse_json(&json), Ok(counts));

    let mut full = RejectionCounts::new();
    for code in refusal::ENTRY_REJECTIONS {
        full.0.insert(*code, i64::MAX);
    }
    assert!(full.to_json().len() <= MAX_REJECTIONS_JSON_BYTES);

    for invalid in [
        "",
        "[]",
        "{\"CATALOG_SOURCE_EMPTY\":1}",
        "{\"CATALOG_SOURCE_ENTRY_LIVE_CHANNEL\":-1}",
        "{\"CATALOG_SOURCE_ENTRY_LIVE_CHANNEL\":1.5}",
    ] {
        assert!(RejectionCounts::parse_json(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn candidates_use_the_fixed_codec_and_fit_the_column() {
    let widest = MatchCandidate {
        title_id: "t".repeat(MAX_ID_CHARS),
        score: 100,
        reason: "R".repeat(refusal::MAX_COMPARE_REASON_CHARS),
    };
    let five = vec![widest; MAX_CANDIDATES];
    let encoded = MatchCandidate::encode_all(&five).expect("five widest fit");
    assert_eq!(encoded.len(), 761);
    assert_eq!(MatchCandidate::decode_all(&encoded), Ok(five.clone()));

    let mut six = five.clone();
    six.push(five[0].clone());
    assert!(MatchCandidate::encode_all(&six).is_err());

    let one = vec![MatchCandidate {
        title_id: "title-1".into(),
        score: 7,
        reason: "TITLE_YEAR".into(),
    }];
    let encoded = MatchCandidate::encode_all(&one).expect("valid");
    assert_eq!(
        encoded,
        "[{\"title_id\":\"title-1\",\"score\":7,\"reason\":\"TITLE_YEAR\"}]"
    );
    assert_eq!(MatchCandidate::decode_all(&encoded), Ok(one));
    assert_eq!(MatchCandidate::decode_all("[]"), Ok(vec![]));

    for invalid in [
        "",
        "[",
        "[] ",
        "[{\"title_id\":\"t\",\"score\":7,\"reason\":\"R\"},]",
        "[{\"score\":7,\"title_id\":\"t\",\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\", \"score\":7,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":07,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":101,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":-1,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":1e2,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":7.0,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\\\"\",\"score\":7,\"reason\":\"R\"}]",
        "[{\"title_id\":\"\",\"score\":7,\"reason\":\"R\"}]",
        "[{\"title_id\":\"t\",\"score\":7,\"reason\":\"\"}]",
        "[{\"title_id\":\"t\",\"score\":7,\"reason\":\"a b\"}]",
    ] {
        assert!(MatchCandidate::decode_all(invalid).is_err(), "{invalid}");
    }
}

#[test]
fn a_valid_row_of_each_table_passes() {
    assert_eq!(source().validate(), Ok(()));
    assert_eq!(snapshot().validate(), Ok(()));
    assert_eq!(offer().validate(), Ok(()));
    assert_eq!(matched().validate(), Ok(()));
    assert_eq!(
        decision(ReviewDecision::Accept, Some("title-1")).validate(),
        Ok(())
    );
    assert_eq!(decision(ReviewDecision::Reject, None).validate(), Ok(()));
    assert_eq!(decision(ReviewDecision::Ignore, None).validate(), Ok(()));
}

#[test]
fn source_rows_keep_their_invariants() {
    let mut upload = source();
    upload.origin = SourceOrigin::Upload;
    upload.url_encrypted = None;
    assert_eq!(upload.validate(), Ok(()));

    let mut url_without_url = source();
    url_without_url.url_encrypted = None;
    assert_eq!(
        url_without_url.validate(),
        Err(DomainViolation::Invariant {
            rule: "url_origin_requires_url"
        })
    );

    let mut archived = source();
    archived.archived_at = Some(at(10));
    assert!(archived.validate().is_err());
    archived.enabled = false;
    assert!(archived.validate().is_err());
    archived.next_sync_at = None;
    assert_eq!(archived.validate(), Ok(()));

    let mut reason = source();
    reason.last_sync_reason = Some(refusal::FETCH_TIMEOUT);
    assert_eq!(reason.validate(), Ok(()));
    reason.last_sync_reason = Some("connection refused by peer");
    assert_eq!(
        reason.validate(),
        Err(DomainViolation::UnknownValue {
            field: "last_sync_reason"
        })
    );

    let mut negative = source();
    negative.url_revision = -1;
    assert!(negative.validate().is_err());
}

#[test]
fn snapshot_rows_keep_their_invariants() {
    let mut failed = snapshot();
    failed.status = SnapshotStatus::Failed;
    assert!(failed.validate().is_err());
    failed.failure_reason = Some(refusal::SYNC_INTERRUPTED);
    assert_eq!(failed.validate(), Ok(()));

    let mut zero_generation = snapshot();
    zero_generation.generation = 0;
    assert!(zero_generation.validate().is_err());

    let mut too_many = snapshot();
    too_many.entries_accepted = MAX_ENTRIES_PER_SNAPSHOT + 1;
    assert!(too_many.validate().is_err());

    let mut fingerprint = snapshot();
    fingerprint.key_fingerprint = Some("not hex".into());
    assert!(fingerprint.validate().is_err());
    fingerprint.key_fingerprint = Some("f".repeat(64));
    assert_eq!(fingerprint.validate(), Ok(()));
}

#[test]
fn offer_rows_respect_every_column_limit() {
    let mutations: &[(&str, OfferMutation)] = &[
        ("ordinal zero", |o: &mut CatalogOffer| o.ordinal = 0),
        ("ordinal over", |o: &mut CatalogOffer| {
            o.ordinal = MAX_ENTRIES_PER_SNAPSHOT + 1
        }),
        ("key version zero", |o: &mut CatalogOffer| o.key_version = 0),
        ("key version over", |o: &mut CatalogOffer| {
            o.key_version = MAX_KEY_VERSION + 1
        }),
        ("duplicate zero", |o: &mut CatalogOffer| {
            o.duplicate_ordinal = 0
        }),
        ("duplicate over", |o: &mut CatalogOffer| {
            o.duplicate_ordinal = MAX_DUPLICATE_ORDINAL + 1
        }),
        ("empty title", |o: &mut CatalogOffer| o.title_raw.clear()),
        ("title control", |o: &mut CatalogOffer| {
            o.title_raw.push('\u{1}')
        }),
        ("year low", |o: &mut CatalogOffer| {
            o.year = Some(MIN_YEAR - 1)
        }),
        ("year high", |o: &mut CatalogOffer| {
            o.year = Some(MAX_YEAR + 1)
        }),
        ("season", |o: &mut CatalogOffer| {
            o.season_number = Some(MAX_SEASON_NUMBER + 1)
        }),
        ("episode", |o: &mut CatalogOffer| {
            o.episode_number = Some(MAX_EPISODE_NUMBER + 1)
        }),
        ("negative episode", |o: &mut CatalogOffer| {
            o.episode_number = Some(-1)
        }),
        ("group", |o: &mut CatalogOffer| {
            o.group_title = Some("g".repeat(MAX_GROUP_TITLE_CHARS + 1))
        }),
        ("tvg id", |o: &mut CatalogOffer| {
            o.tvg_id = Some("i".repeat(MAX_TVG_ID_CHARS + 1))
        }),
        ("tvg name", |o: &mut CatalogOffer| {
            o.tvg_name = Some("n".repeat(MAX_TVG_NAME_CHARS + 1))
        }),
        ("tvg name nul", |o: &mut CatalogOffer| {
            o.tvg_name = Some("a\u{0}b".into())
        }),
        ("bad id", |o: &mut CatalogOffer| o.id = "has space".into()),
    ];
    for (label, mutate) in mutations {
        let mut row = offer();
        mutate(&mut row);
        assert!(row.validate().is_err(), "{label}");
    }
}

#[test]
fn match_rows_keep_their_invariants() {
    let mut both = matched();
    both.in_review = true;
    assert_eq!(
        both.validate(),
        Err(DomainViolation::Invariant {
            rule: "plan_and_review_are_exclusive"
        })
    );

    let mut episode_only = matched();
    episode_only.target_title_id = None;
    episode_only.target_episode_id = Some("episode-1".into());
    assert!(episode_only.validate().is_err());

    let mut reason = matched();
    reason.reason_code = Some(refusal::COMPARE_AMBIGUOUS);
    assert_eq!(reason.validate(), Ok(()));
    reason.reason_code = Some(refusal::EMPTY);
    assert!(reason.validate().is_err());

    let mut confidence = matched();
    confidence.confidence = 101;
    assert!(confidence.validate().is_err());

    let mut run = matched();
    run.comparison_run = 0;
    assert!(run.validate().is_err());
}

#[test]
fn decision_rows_tie_the_target_to_the_decision() {
    assert_eq!(
        decision(ReviewDecision::Accept, None).validate(),
        Err(DomainViolation::Invariant {
            rule: "accept_requires_target"
        })
    );
    for kind in [ReviewDecision::Reject, ReviewDecision::Ignore] {
        assert_eq!(
            decision(kind, Some("title-1")).validate(),
            Err(DomainViolation::Invariant {
                rule: "reject_and_ignore_have_no_target"
            })
        );
    }
    let mut episode_only = decision(ReviewDecision::Accept, Some("title-1"));
    episode_only.target_title_id = None;
    episode_only.target_episode_id = Some("episode-1".into());
    assert!(episode_only.validate().is_err());
}

#[test]
fn page_limits_default_and_clamp() {
    assert_eq!(OFFER_PAGE.clamp(None), 100);
    assert_eq!(OFFER_PAGE.clamp(Some(1_000)), 200);
    assert_eq!(OFFER_PAGE.clamp(Some(0)), 1);
    assert_eq!(SNAPSHOT_PAGE.clamp(None), 20);
    assert_eq!(SNAPSHOT_PAGE.clamp(Some(101)), 100);
    assert_eq!(DECISION_PAGE.clamp(None), 50);
    assert_eq!(DECISION_PAGE.clamp(Some(-5)), 1);
}

#[test]
fn known_reasons_resolve_to_their_static_code() {
    assert_eq!(known_reason("CATALOG_SOURCE_EMPTY"), Some(refusal::EMPTY));
    assert_eq!(known_reason("catalog_source_empty"), None);
    assert_eq!(known_reason("some provider text"), None);
}

#[test]
fn debug_of_rows_never_prints_list_text_or_the_encrypted_url() {
    let printed = format!(
        "{:?} {:?} {:?} {:?}",
        source(),
        offer(),
        matched(),
        decision(ReviewDecision::Reject, None)
    );
    for hidden in [
        "ciphertext",
        "Fake Source",
        "Fake Film",
        "fake film",
        "Movies",
    ] {
        assert!(!printed.contains(hidden), "{hidden}");
    }
}
