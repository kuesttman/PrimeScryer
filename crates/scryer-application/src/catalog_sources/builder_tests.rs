use super::*;
use crate::catalog_sources::domain::{
    self, AudioHint, AudioHints, CatalogMatch, CatalogOffer, CatalogReviewDecision,
    CatalogSnapshot, CatalogSource, ComparisonStatus, DomainViolation, MatchCandidate,
    MatchVerdict, NetworkPolicy, OfferKey, OfferKind, Resolution, ReviewDecision, SnapshotStatus,
    SourceAdapter, SourceName, SourceOrigin, SyncInterval, SyncOutcome, SyncTrigger, VideoCodec,
};
use crate::catalog_sources::key::SnapshotKeys;
use crate::catalog_sources::offer::NormalizedOffer;
use crate::catalog_sources::refusal;
use crate::catalog_sources::secrets::{
    SanitizeOutcome, SecretSanitizer, SourceUrl, percent_decode, validate_source_name,
};
use chrono::{TimeZone, Utc};
use primescryer_m3u::{M3uLimits, M3uParser};

fn items(playlist: &str) -> Vec<M3uItem> {
    M3uParser::new(playlist.as_bytes())
        .map(|item| item.expect("an in-memory read cannot fail"))
        .collect()
}

fn build(
    playlist: &str,
    config_url: Option<&str>,
) -> (SnapshotBuilder, Result<Vec<PreparedOffer>, CatalogRefusal>) {
    let mut builder = SnapshotBuilder::new(config_url);
    let mut offers = Vec::new();
    for item in items(playlist) {
        match builder.push(&item) {
            Ok(Some(offer)) => offers.push(offer),
            Ok(None) => {}
            Err(refusal) => return (builder, Err(refusal)),
        }
    }
    (builder, Ok(offers))
}

fn text_fields(offer: &NormalizedOffer) -> Vec<&str> {
    [
        Some(offer.title_raw.as_str()),
        Some(offer.title_normalized.as_str()),
        offer.group_title.as_deref(),
        offer.tvg_id.as_deref(),
        offer.tvg_name.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// Whether `text` repeats `secret` in any case, as written or decoded.
fn repeats(text: &str, secret: &str) -> bool {
    let secret = secret.to_lowercase();
    let decoded_secret = percent_decode(&secret).unwrap_or_else(|| secret.clone());
    let forms = [
        text.to_lowercase(),
        percent_decode(text).unwrap_or_default().to_lowercase(),
    ];
    forms
        .iter()
        .any(|form| !form.is_empty() && (form.contains(&secret) || form.contains(&decoded_secret)))
}

#[test]
fn a_list_becomes_counted_offers() {
    let playlist = concat!(
        "#EXTM3U\n",
        "#EXTINF:-1 group-title=\"Movies\",Fake Film (2001) 1080p\n",
        "https://example.invalid/movie/fakeuser/fakepass/1.mkv\n",
        "#EXTINF:-1 group-title=\"Movies\",Fake Film (2001) 2160p\n",
        "https://example.invalid/movie/fakeuser/fakepass/2.mkv\n",
        "#EXTINF:-1 group-title=\"Canais\",Fake Channel\n",
        "https://example.invalid/live/fakeuser/fakepass/3.ts\n",
        "#EXTINF:-1 tvg-name=\"fakepass\" group-title=\"Movies\",Other Film\n",
        "https://example.invalid/movie/fakeuser/fakepass/4.mkv\n",
        "#EXTINF:-1 group-title=\"Movies\",Leaked fakeuser Film\n",
        "https://example.invalid/movie/fakeuser/fakepass/5.mkv\n",
        "#EXTINF:-1,Orphan\n",
        "#EXTINF:-1 group-title=\"Series\",Fake Show S01E02\n",
        "https://example.invalid/series/fakeuser/fakepass/6.mkv\n",
    );
    let (builder, offers) = build(playlist, None);
    let offers = offers.expect("no refusal");
    let summary = builder.summary();

    let shape: Vec<(i64, i64, &str, Option<Resolution>)> = offers
        .iter()
        .map(|p| {
            (
                p.ordinal,
                p.duplicate_ordinal,
                p.offer.title_normalized.as_str(),
                p.offer.resolution,
            )
        })
        .collect();
    assert_eq!(
        shape,
        vec![
            (1, 1, "fake film", Some(Resolution::P1080)),
            (2, 2, "fake film", Some(Resolution::P2160)),
            (3, 1, "other film", None),
            (4, 1, "fake show", None),
        ]
    );
    assert_eq!(offers[0].offer_key, offers[1].offer_key);
    assert_eq!(offers[2].offer.tvg_name, None);

    assert_eq!(summary.entries_read, 7);
    assert_eq!(summary.entries_accepted, 4);
    assert_eq!(summary.entries_rejected, 3);
    assert_eq!(summary.duplicate_entries, 1);
    assert_eq!(summary.rejections.get(refusal::ENTRY_LIVE_CHANNEL), 1);
    assert_eq!(summary.rejections.get(refusal::ENTRY_SECRET_IN_METADATA), 2);
    assert_eq!(
        summary.rejections.get(refusal::ENTRY_DIRECTIVE_MALFORMED),
        1
    );
    assert_eq!(
        summary.rejections.to_json(),
        "{\"CATALOG_SOURCE_ENTRY_DIRECTIVE_MALFORMED\":1,\
         \"CATALOG_SOURCE_ENTRY_LIVE_CHANNEL\":1,\
         \"CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA\":2}"
    );
    assert!(OfferKey::parse(&builder.fingerprint()).is_ok());

    for (index, prepared) in offers.into_iter().enumerate() {
        let row = prepared.into_row(format!("offer-{index}"), "snap-1".into(), "src-1".into());
        assert_eq!(row.validate(), Ok(()));
    }
}

#[test]
fn overlong_lines_and_credential_floods_fail_the_sync() {
    let mut builder = SnapshotBuilder::new(None);
    let long = format!(
        "#EXTM3U\n#EXTINF:-1,{}\nhttps://example.invalid/vod/1.mkv\n",
        "x".repeat(200)
    );
    let limits = M3uLimits {
        max_line_bytes: 64,
        ..M3uLimits::default()
    };
    let refused = M3uParser::with_limits(long.as_bytes(), limits)
        .map(|item| item.expect("in memory"))
        .map(|item| builder.push(&item))
        .find_map(Result::err);
    let refused = refused.expect("the long line fails the sync");
    assert_eq!(
        refused,
        CatalogRefusal::new(refusal::LINE_TOO_LONG).at_line(2)
    );
    let error = refused.into_app_error();
    assert_eq!(error.validation_reason(), Some(refusal::LINE_TOO_LONG));
    assert_eq!(
        error.refusal_facts(),
        &[crate::RefusalFact::new(refusal::LINE_FACT, "2")][..]
    );

    let flood: String = (0..domain::MAX_CREDENTIALS_PER_SYNC)
        .map(|index| {
            format!(
                "#EXTINF:-1 group-title=\"Movies\",Film {index}\n\
                 https://example.invalid/vod/{index}.mkv?token=tok{index:05}\n"
            )
        })
        .collect();
    let (builder, result) = build(&flood, None);
    assert_eq!(
        result.err(),
        Some(CatalogRefusal::new(refusal::TOO_MANY_CREDENTIALS))
    );
    assert_eq!(builder.summary().entries_read, 1_024);
}

/// Deterministic property: whatever URL form carries a credential, whichever
/// covered set it comes from, whatever case or encoding the metadata repeats
/// it in, no offer written keeps it in any text field.
#[test]
fn no_offer_keeps_a_covered_credential() {
    const ENTRIES: usize = 300;
    let config_user = "cfgUser01";
    let config_pass = "Cfg!Pass9";
    let config_url =
        format!("https://example.invalid/get.php?username={config_user}&password=Cfg%21Pass9");
    let user = |i: usize| format!("usr{i:04}Q");
    let pass = |i: usize| format!("Pw{i:04}!z");
    let encode_bang = |value: &str| value.replace('!', "%21");
    let encode_all = |value: &str| {
        value
            .bytes()
            .map(|b| format!("%{b:02X}"))
            .collect::<String>()
    };

    let mut playlist = String::from("#EXTM3U\n");
    let mut planted_in_title = 0usize;
    for i in 0..ENTRIES {
        let (u, p) = (user(i), encode_bang(&pass(i)));
        let url = match i % 4 {
            0 => format!("https://example.invalid/movie/{u}/{p}/{i}.mkv"),
            1 => format!("https://example.invalid/vod/{i}.mkv?username={u}&password={p}"),
            2 => format!("https://{u}:{p}@example.invalid/vod/{i}.mkv"),
            _ => format!("https://example.invalid/vod/{i}.mkv#{u}&{p}"),
        };
        let secret = match ((i / 4) % 3, i % 2) {
            (0, 0) => user(i),
            (0, _) => pass(i),
            (1, 0) if i > 0 => user(i - 1),
            (1, _) if i > 0 => pass(i - 1),
            (_, 0) => config_user.to_owned(),
            _ => config_pass.to_owned(),
        };
        let shown = match (i / 12) % 3 {
            0 => secret.clone(),
            1 => secret.to_uppercase(),
            _ => encode_all(&secret),
        };
        let extinf = match (i / 36) % 4 {
            0 => {
                planted_in_title += 1;
                format!("#EXTINF:-1 group-title=\"Movies\",Film {i} {shown}")
            }
            1 => format!("#EXTINF:-1 group-title=\"Movies {shown}\",Film {i}"),
            2 => format!("#EXTINF:-1 tvg-id=\"x{shown}\" group-title=\"Movies\",Film {i}"),
            _ => format!("#EXTINF:-1 tvg-name=\"Film {shown}\" group-title=\"Movies\",Film {i}"),
        };
        playlist.push_str(&extinf);
        playlist.push('\n');
        playlist.push_str(&url);
        playlist.push('\n');
    }

    let (builder, offers) = build(&playlist, Some(&config_url));
    let offers = offers.expect("under every limit");
    let summary = builder.summary();
    assert_eq!(offers.len(), ENTRIES - planted_in_title);
    assert_eq!(
        summary.rejections.get(refusal::ENTRY_SECRET_IN_METADATA),
        i64::try_from(ENTRIES).expect("small")
    );

    let mut secrets: Vec<String> = (0..ENTRIES).flat_map(|i| [user(i), pass(i)]).collect();
    secrets.push(config_user.to_owned());
    secrets.push(config_pass.to_owned());
    for prepared in &offers {
        let printed = format!("{prepared:?}");
        for secret in &secrets {
            for field in text_fields(&prepared.offer) {
                assert!(
                    !repeats(field, secret),
                    "offer {} kept a secret",
                    prepared.ordinal
                );
            }
            assert!(!repeats(&printed, secret));
        }
    }
}

#[test]
fn debug_of_every_public_type_hides_the_credential() {
    const USER: &str = "fakeuser9";
    const PASS: &str = "Fakepass!7";
    let config = format!("https://example.invalid/get.php?username={USER}&password=Fakepass%217");
    let leaked = format!("{USER} {PASS}");
    let at = Utc
        .timestamp_opt(1_800_000_000, 0)
        .single()
        .expect("instant");
    let key = OfferKey::parse(&"c".repeat(64)).expect("key");

    let normalized = NormalizedOffer {
        kind: OfferKind::Movie,
        title_raw: leaked.clone(),
        title_normalized: leaked.to_lowercase(),
        year: Some(2001),
        season_number: None,
        episode_number: None,
        group_title: Some(leaked.clone()),
        tvg_id: Some(leaked.clone()),
        tvg_name: Some(leaked.clone()),
        resolution: Some(Resolution::P720),
        video_codec: Some(VideoCodec::H264),
        audio_hints: AudioHints::new(),
    };
    let mut keys = SnapshotKeys::new();
    let admission = keys.admit(normalized.clone()).expect("under the limits");
    let Admission::Accepted(prepared) = admission.clone() else {
        panic!("accepted");
    };
    let prepared = *prepared;
    let row: CatalogOffer =
        prepared
            .clone()
            .into_row("offer-1".into(), "snap-1".into(), "src-1".into());

    let playlist = format!(
        "#EXTINF:-1 tvg-logo=\"https://example.invalid/l.png?k={PASS}\" group-title=\"Movies\",{leaked}\n\
         https://{USER}:Fakepass%217@example.invalid/movie/{USER}/Fakepass%217/1.mkv\n"
    );
    let entry_item = items(&playlist)
        .into_iter()
        .find(|item| matches!(item, M3uItem::Entry(_)))
        .expect("an entry");
    let M3uItem::Entry(entry) = &entry_item else {
        panic!("entry");
    };
    let mut sanitizer = SecretSanitizer::new(Some(&config));
    let own = sanitizer.observe(entry).expect("under the limit");
    let sanitized = sanitizer.sanitize(&own, normalized.clone());
    let unsanitized_clean = SanitizeOutcome::Clean(normalized.clone());
    let redacted = SanitizeOutcome::Redacted {
        offer: normalized.clone(),
        fields: 3,
    };
    let mut builder = SnapshotBuilder::new(Some(&config));
    let _ = builder.push(&entry_item);

    let source = CatalogSource {
        id: "src-1".into(),
        name: SourceName::parse(&leaked).expect("syntactically valid"),
        adapter: SourceAdapter::M3u,
        origin: SourceOrigin::Url,
        url_encrypted: Some(config.clone()),
        url_revision: 1,
        enabled: true,
        network_policy: NetworkPolicy::PublicOnly,
        sync_interval: SyncInterval::default(),
        next_sync_at: None,
        last_generation: 1,
        last_sync_at: Some(at),
        last_sync_outcome: Some(SyncOutcome::Failed),
        last_sync_reason: Some(refusal::FETCH_FAILED),
        last_sync_generation: Some(1),
        last_sync_entries_accepted: Some(0),
        last_sync_entries_rejected: Some(0),
        archived_at: None,
        archived_by_user_id: None,
        created_by_user_id: Some("user-1".into()),
        created_at: at,
        updated_at: at,
    };
    let snapshot = CatalogSnapshot {
        id: "snap-1".into(),
        source_id: "src-1".into(),
        generation: 1,
        trigger: SyncTrigger::Schedule,
        status: SnapshotStatus::Active,
        failure_reason: None,
        url_revision: 1,
        entries_read: 1,
        entries_accepted: 1,
        entries_rejected: 0,
        rejections: builder.summary().rejections,
        duplicate_entries: 0,
        bytes_read: 10,
        key_fingerprint: Some(keys.fingerprint()),
        comparison_status: ComparisonStatus::Complete,
        comparison_run: 1,
        comparison_cursor: 1,
        comparison_policy_version: Some("catalog-compare-v1".into()),
        comparison_failure_reason: None,
        comparison_completed_at: Some(at),
        owned_count: 0,
        missing_count: 1,
        version_differs_count: 0,
        not_in_catalog_count: 0,
        uncertain_count: 0,
        offers_purged_at: None,
        started_at: at,
        completed_at: Some(at),
        activated_at: Some(at),
        superseded_at: None,
    };
    let matched = CatalogMatch {
        offer_id: "offer-1".into(),
        snapshot_id: "snap-1".into(),
        comparison_run: 1,
        offer_key: key.clone(),
        sort_key: leaked.to_lowercase(),
        verdict: MatchVerdict::Missing,
        reason_code: Some(refusal::COMPARE_LOW_CONFIDENCE),
        confidence: 80,
        target_title_id: Some("title-1".into()),
        target_episode_id: None,
        target_facet: Some("movie".into()),
        candidates: vec![MatchCandidate {
            title_id: "title-1".into(),
            score: 80,
            reason: "TITLE_YEAR".into(),
        }],
        decision: Some(ReviewDecision::Ignore),
        in_plan: false,
        in_review: false,
        policy_version: "catalog-compare-v1".into(),
        computed_at: at,
    };
    let decision = CatalogReviewDecision {
        source_id: "src-1".into(),
        offer_key: key.clone(),
        key_version: 1,
        decision: ReviewDecision::Reject,
        target_title_id: None,
        target_episode_id: None,
        offer_title: leaked.to_lowercase(),
        decided_by_user_id: "user-1".into(),
        decided_at: at,
    };
    let mut hints = AudioHints::new();
    hints.insert(AudioHint::Dub);

    let printed = [
        format!("{:?}", CatalogRefusal::new(refusal::NAME_CONTAINS_SECRET)),
        format!("{:?}", validate_source_name(&leaked, Some(&config))),
        format!("{:?}", DomainViolation::Length { field: "name" }),
        format!("{:?}", SourceName::parse(&leaked)),
        format!("{:?}", SyncInterval::default()),
        format!("{key:?}"),
        format!("{hints:?}"),
        format!("{:?}", domain::OFFER_PAGE),
        format!("{source:?}"),
        format!("{snapshot:?}"),
        format!("{row:?}"),
        format!("{matched:?}"),
        format!("{decision:?}"),
        format!(
            "{:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?} {:?}",
            SourceAdapter::M3u,
            SourceOrigin::Url,
            NetworkPolicy::PublicOnly,
            SyncTrigger::Upload,
            SnapshotStatus::Failed,
            ComparisonStatus::Running,
            SyncOutcome::Activated,
            OfferKind::Episode,
            MatchVerdict::Uncertain,
            ReviewDecision::Accept
        ),
        format!("{:?}", EntryRejection::SecretInMetadata),
        format!("{normalized:?}"),
        format!("{:?}", ItemOutcome::Offer(normalized.clone())),
        format!("{prepared:?}"),
        format!("{admission:?}"),
        format!("{keys:?}"),
        format!("{own:?}"),
        format!("{sanitized:?} {unsanitized_clean:?} {redacted:?}"),
        format!("{sanitizer:?}"),
        format!("{:?}", SourceUrl::parse(&config)),
        format!("{builder:?}"),
        format!("{:?}", builder.summary()),
    ];
    for text in printed {
        for secret in [USER, PASS, "Fakepass%217"] {
            assert!(!repeats(&text, secret), "{text}");
        }
    }
}

#[test]
fn dashed_episode_ranges_lose_their_episode_but_a_resolution_does_not() {
    let playlist = concat!(
        "#EXTINF:-1 group-title=\"Series\",Fake Show S01E01\u{2013}E02\n",
        "https://example.invalid/vod/1.mkv\n",
        "#EXTINF:-1 group-title=\"Series\",Fake Show S01E01-E02\n",
        "https://example.invalid/vod/2.mkv\n",
        "#EXTINF:-1 group-title=\"Series\",Fake Show S01E05-1080p\n",
        "https://example.invalid/vod/3.mkv\n",
    );
    let (_, offers) = build(playlist, None);
    let shape: Vec<(OfferKind, Option<i64>, Option<i64>)> = offers
        .expect("no refusal")
        .iter()
        .map(|p| (p.offer.kind, p.offer.season_number, p.offer.episode_number))
        .collect();
    assert_eq!(
        shape,
        vec![
            (OfferKind::Unknown, None, None),
            (OfferKind::Unknown, None, None),
            (OfferKind::Episode, Some(1), Some(5)),
        ]
    );
}

#[test]
fn every_redacted_field_is_counted_but_the_entry_once() {
    let playlist = concat!(
        "#EXTINF:-1 tvg-id=\"fakepass.id\" tvg-name=\"fakepass\" group-title=\"Movies fakepass\",Fake Film\n",
        "https://example.invalid/movie/fakeuser/fakepass/1.mkv\n",
        "#EXTINF:-1 tvg-name=\"fakeuser\" group-title=\"Movies\",fakeuser Film\n",
        "https://example.invalid/movie/fakeuser/fakepass/2.mkv\n",
    );
    let (builder, offers) = build(playlist, None);
    let offers = offers.expect("no refusal");
    let summary = builder.summary();
    assert_eq!(offers.len(), 1);
    let offer = &offers[0].offer;
    assert_eq!(
        (&offer.group_title, &offer.tvg_id, &offer.tvg_name),
        (&None, &None, &None)
    );
    assert_eq!(summary.entries_read, 2);
    assert_eq!(summary.entries_accepted, 1);
    assert_eq!(summary.entries_rejected, 1);
    assert_eq!(summary.rejections.get(refusal::ENTRY_SECRET_IN_METADATA), 4);
}
