use super::*;

fn now() -> DateTime<Utc> {
    "2030-05-10T12:00:00Z".parse().unwrap()
}

fn key(kind: SourceListKind, native_ref: &str) -> SourceKey {
    SourceKey {
        kind,
        native_ref: native_ref.into(),
    }
}

fn source(valid_until: Option<DateTime<Utc>>, health: SourceHealth) -> RegisteredSource {
    RegisteredSource {
        key: key(SourceListKind::Playlist, "a"),
        name: Some("Fonte A".into()),
        account: None,
        enabled: true,
        valid_until,
        ended: false,
        health,
        public_indexer: false,
        server_id: None,
    }
}

#[test]
fn sources_start_in_the_order_the_operator_chose() {
    let place = |kind, public_indexer| {
        let mut source = source(None, SourceHealth::Ready);
        source.key.kind = kind;
        source.public_indexer = public_indexer;
        source.initial_place()
    };
    let places = [
        place(SourceListKind::Drive, false),
        place(SourceListKind::Playlist, false),
        place(SourceListKind::Indexer, false),
        place(SourceListKind::Telegram, false),
        place(SourceListKind::DownloadService, false),
        place(SourceListKind::Program, false),
        place(SourceListKind::Indexer, true),
        place(SourceListKind::DownloadClient, false),
    ];
    assert!(places.is_sorted_by(|a, b| a < b), "{places:?}");
}

#[test]
fn reasons_are_distinct_and_scoped() {
    let mut seen = std::collections::HashSet::new();
    for code in refusal::ALL {
        assert!(seen.insert(code));
        assert!(code.starts_with("SOURCE_LIST_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
}

#[test]
fn validity_decides_the_state_by_whole_days_rounded_up() {
    let after = |delta| source(Some(now() + delta), SourceHealth::Ready);
    let cases = [
        (TimeDelta::seconds(-1), 0, SourceState::Expired),
        (TimeDelta::zero(), 0, SourceState::Expired),
        (TimeDelta::milliseconds(1), 1, SourceState::Expiring),
        (TimeDelta::hours(24), 1, SourceState::Expiring),
        (TimeDelta::hours(25), 2, SourceState::Expiring),
        (TimeDelta::hours(72), 3, SourceState::Expiring),
        (TimeDelta::hours(73), 4, SourceState::Ready),
    ];
    for (delta, days, state) in cases {
        let source = after(delta);
        assert_eq!(source.days_left(now()), Some(days), "{delta}");
        assert_eq!(source.state(now()), state, "{delta}");
    }
    let forever = source(None, SourceHealth::Ready);
    assert_eq!(forever.days_left(now()), None);
    assert_eq!(forever.state(now()), SourceState::Ready);
}

#[test]
fn the_end_of_the_validity_explains_a_failure_and_a_failure_hides_a_warning() {
    let past = now() - TimeDelta::days(1);
    let soon = now() + TimeDelta::days(2);
    let state = |valid, health| source(valid, health).state(now());
    assert_eq!(
        state(Some(past), SourceHealth::Failing),
        SourceState::Expired
    );
    assert_eq!(state(Some(soon), SourceHealth::Failing), SourceState::Error);
    assert_eq!(
        state(Some(soon), SourceHealth::NoProgram),
        SourceState::Expiring
    );
    assert_eq!(state(None, SourceHealth::NoProgram), SourceState::NoProgram);

    // The provider ended the account before the date on record.
    let mut ended = source(Some(soon), SourceHealth::Ready);
    ended.ended = true;
    assert_eq!(ended.state(now()), SourceState::Expired);
    assert_eq!(ended.days_left(now()), Some(0));
}

#[test]
fn a_source_never_placed_goes_to_the_end_and_a_gone_one_is_ignored() {
    let drive = key(SourceListKind::Drive, "1");
    let playlist = key(SourceListKind::Playlist, "1");
    let indexer = key(SourceListKind::Indexer, "1");
    let gone = key(SourceListKind::Indexer, "gone");
    let listed = vec![drive.clone(), playlist.clone(), indexer.clone()];
    assert_eq!(arrange(listed.clone(), &[], |key| key), listed);
    assert_eq!(
        arrange(listed, &[gone, indexer.clone()], |key| key),
        [indexer, drive, playlist]
    );
}

#[test]
fn a_source_takes_the_place_of_another_in_both_directions() {
    let keys: Vec<_> = ["a", "b", "c", "d"]
        .map(|id| key(SourceListKind::Indexer, id))
        .into();
    let order = |from: usize, to: usize| {
        moved(keys.clone(), &keys[from], &keys[to])
            .unwrap()
            .iter()
            .map(|key| key.native_ref.clone())
            .collect::<String>()
    };
    assert_eq!(order(0, 2), "bcad");
    assert_eq!(order(3, 1), "adbc");
    assert_eq!(order(1, 1), "abcd");
    let gone = key(SourceListKind::Drive, "a");
    assert!(moved(keys.clone(), &gone, &keys[0]).is_none());
    assert!(moved(keys.clone(), &keys[0], &gone).is_none());
}

#[test]
fn an_id_survives_a_native_id_with_a_separator() {
    let account = key(SourceListKind::Playlist, "legacy:abc");
    assert_eq!(SourceKey::parse(&account.to_string()), Some(account));
    assert_eq!(SourceKey::parse("UNKNOWN:abc"), None);
    assert_eq!(SourceKey::parse("DRIVE"), None);
}

#[test]
fn a_program_keeps_a_plain_name_only() {
    let program = |name: &str, server: Option<&str>| {
        SourceProgram {
            name: name.into(),
            enabled: true,
            valid_until: None,
            server_id: server.map(Into::into),
        }
        .checked()
    };
    assert_eq!(program("  Fonte A ", None).unwrap().name, "Fonte A");
    for (name, server) in [
        (" ", None),
        ("https://example.invalid/list", None),
        ("a\nb", None),
        (&*"a".repeat(121), None),
        ("Fonte A", Some("")),
    ] {
        let error = program(name, server).unwrap_err();
        assert_eq!(error.validation_reason(), Some(refusal::PROGRAM_INVALID));
    }
}
