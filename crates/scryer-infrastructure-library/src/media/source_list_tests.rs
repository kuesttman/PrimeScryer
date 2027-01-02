use super::*;
use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};
use chrono::TimeDelta;
use scryer_application::source_list::SourceState;

on_both_engines_with_catalog!(
    every_kind_is_read_once_with_its_state,
    a_move_persists_and_leaves_every_native_priority_alone,
    programs_are_bounded_and_edited_in_place,
    a_kind_past_the_limit_is_cut_and_said_so,
);

fn now() -> DateTime<Utc> {
    "2030-05-10T12:00:00Z".parse().unwrap()
}

fn store(harness: &Harness) -> SourceListStore {
    SourceListStore::new(harness.datastore.clone())
}

fn key(id: &str) -> SourceKey {
    SourceKey::parse(id).expect("a source key")
}

/// Two indexers, a manager with one child, two download clients, a playlist
/// with four accounts and one without, and one of each other kind.
async fn seed(harness: &Harness) {
    let at = |days: i64| {
        let value = (now() + TimeDelta::days(days)).to_rfc3339_opts(SecondsFormat::Millis, true);
        format!("'{value}'")
    };
    let (past, today, soon, later) = (at(-1), at(0), at(2), at(40));
    let statements = [
        format!(
            "INSERT INTO indexers (id, name, provider_type, base_url, created_at, updated_at,
                                   last_error_at, disabled_until, managed_parent_config_id, managed_metadata_json)
             VALUES ('ix-b', 'Indexador B', 'torznab', 'https://b.example.invalid', {today}, {today}, NULL, {past}, NULL, NULL),
                    ('ix-a', 'Indexador A', 'newznab', 'https://a.example.invalid', {today}, {today}, {past}, NULL, NULL, NULL),
                    ('manager', 'Gerente', 'torznab', 'https://m.example.invalid', {today}, {today}, NULL, NULL, NULL, NULL),
                    ('child', 'Indexador C', 'torznab', 'https://m.example.invalid', {today}, {today}, NULL, {soon}, 'manager', '{{\"indexer_id\":7,\"is_public\":true}}')"
        ),
        "INSERT INTO ps_acquisition_sources (id, kind, native_ref, position)
         VALUES ('linked', 'torznab', 'ix-b', 3)"
            .into(),
        format!(
            "INSERT INTO download_clients (id, name, client_type, config_json, status, client_priority, created_at, updated_at)
             VALUES ('dc-2', 'Cliente A', 'synthetic', 'null', 'failed', 2, {today}, {today}),
                    ('dc-1', 'Cliente B', 'synthetic', 'null', 'healthy', 1, {today}, {today})"
        ),
        format!(
            "INSERT INTO ps_catalog_sources (id, name, adapter, origin, created_at, updated_at, enabled, last_sync_outcome, archived_at)
             VALUES ('pl', 'Lista A', 'm3u', 'url', {today}, {today}, 1, 'activated', NULL),
                    ('sent', 'Lista B', 'm3u', 'upload', {today}, {today}, 1, 'failed', NULL),
                    ('old', 'Lista C', 'm3u', 'upload', {today}, {today}, 0, NULL, {today})"
        ),
        format!(
            "INSERT INTO ps_catalog_source_accounts
                 (id, source_id, label, url_encrypted, expires_at, expires_origin, provider_status, position, enabled, created_at, updated_at)
             VALUES ('ended', 'pl', 'Conta 1', 'sealed', {past}, 'manual', NULL, 0, 1, {today}, {today}),
                    ('ending', 'pl', 'Conta 2', 'sealed', {soon}, 'manual', 'active', 1, 1, {today}, {today}),
                    ('refused', 'pl', 'Conta 3', 'sealed', {later}, 'provider', 'expired', 2, 0, {today}, {today}),
                    ('blank', 'pl', 'Lista A', NULL, NULL, NULL, NULL, 3, 1, {today}, {today})"
        ),
        format!(
            "INSERT INTO ps_telegram_account (id, revision, api_encrypted, session_encrypted, account_id, public_name, state, updated_at)
             VALUES (1, 1, 'sealed', 'sealed', 7, 'Synthetic Person', 'CONNECTED', {today})"
        ),
        "INSERT INTO ps_download_services (id, name, base_url, key_encrypted, enabled, revision, result_code)
         VALUES ('default', 'Serviço A', 'https://service.example.invalid', 'sealed', 0, 'r', 'SERVICE_RETRYING')"
            .into(),
        format!(
            "INSERT INTO ps_drive_roots (drive_id, drive_name, folder_id, folder_name, created_at, updated_at)
             VALUES ('drive', 'Drive A', 'folder', 'Folder', {today}, {today})"
        ),
        format!(
            "INSERT INTO ps_source_programs (id, name, enabled, valid_until, server_id)
             VALUES ('program', 'Programa A', 1, {later}, 'server')"
        ),
    ];
    for statement in statements {
        harness.exec(&statement, vec![]).await;
    }
}

async fn every_kind_is_read_once_with_its_state(harness: &Harness) {
    seed(harness).await;
    let store = store(harness);
    let listed = store.registered(&SourceListKind::ALL, now()).await.unwrap();
    assert!(!listed.truncated);
    let seen: Vec<_> = listed
        .sources
        .iter()
        .map(|source| {
            (
                source.key.to_string(),
                source.name.as_deref(),
                source.account.as_deref(),
                source.enabled,
                source.state(now()),
                source.days_left(now()),
            )
        })
        .collect();
    use SourceState::*;
    let expected = [
        // No account opens the drive.
        ("DRIVE:drive", Some("Drive A"), None, true, Error, None),
        (
            "PLAYLIST:ended",
            Some("Lista A"),
            Some("Conta 1"),
            true,
            Expired,
            Some(0),
        ),
        (
            "PLAYLIST:ending",
            Some("Lista A"),
            Some("Conta 2"),
            true,
            Expiring,
            Some(2),
        ),
        (
            "PLAYLIST:refused",
            Some("Lista A"),
            Some("Conta 3"),
            false,
            Expired,
            Some(0),
        ),
        ("PLAYLIST:blank", Some("Lista A"), None, true, Error, None),
        (
            "PLAYLIST:source:sent",
            Some("Lista B"),
            None,
            true,
            Error,
            None,
        ),
        // The linked indexer keeps its place ahead of the others.
        ("INDEXER:ix-b", Some("Indexador B"), None, true, Ready, None),
        ("INDEXER:ix-a", Some("Indexador A"), None, true, Error, None),
        ("TELEGRAM:1", None, None, true, NoProgram, None),
        (
            "DOWNLOAD_SERVICE:default",
            Some("Serviço A"),
            None,
            false,
            Ready,
            None,
        ),
        (
            "PROGRAM:program",
            Some("Programa A"),
            None,
            true,
            NoProgram,
            Some(40),
        ),
        // Its manager says it is public.
        (
            "INDEXER:child",
            Some("Indexador C"),
            None,
            true,
            Error,
            None,
        ),
        (
            "DOWNLOAD_CLIENT:dc-1",
            Some("Cliente B"),
            None,
            true,
            Ready,
            None,
        ),
        (
            "DOWNLOAD_CLIENT:dc-2",
            Some("Cliente A"),
            None,
            true,
            Error,
            None,
        ),
    ]
    .map(|(id, name, account, enabled, state, days)| {
        (id.to_owned(), name, account, enabled, state, days)
    });
    assert_eq!(seen, expected);

    // Asking for some kinds reads only those.
    let some = store
        .registered(&[SourceListKind::Telegram], now())
        .await
        .unwrap();
    assert_eq!(some.sources.len(), 1);
    assert!(!format!("{listed:?}").contains("Synthetic Person"));
    assert!(!format!("{listed:?}").contains("example.invalid"));
    assert!(!format!("{listed:?}").contains("sealed"));
}

async fn native_rows(harness: &Harness) -> Vec<String> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT id || ':' || COALESCE(CAST(updated_at AS TEXT), '') || ':' || CAST(is_enabled AS TEXT) AS v FROM indexers ORDER BY id",
        "SELECT id || ':' || CAST(client_priority AS TEXT) || ':' || CAST(updated_at AS TEXT) AS v FROM download_clients ORDER BY id",
        "SELECT id || ':' || CAST(position AS TEXT) || ':' || CAST(revision AS TEXT) AS v FROM ps_acquisition_sources ORDER BY id",
        "SELECT id || ':' || CAST(position AS TEXT) || ':' || CAST(updated_at AS TEXT) AS v FROM ps_catalog_source_accounts ORDER BY id",
    ] {
        for row in harness.rows(sql, &[]).await {
            rows.push(row.text("v").unwrap());
        }
    }
    rows
}

async fn a_move_persists_and_leaves_every_native_priority_alone(harness: &Harness) {
    seed(harness).await;
    let store = store(harness);
    let keys = || async {
        let listed = store.registered(&SourceListKind::ALL, now()).await.unwrap();
        listed
            .sources
            .into_iter()
            .map(|source| source.key)
            .collect::<Vec<_>>()
    };
    let initial = keys().await;
    let before = native_rows(harness).await;
    assert_eq!(before.len(), 11);

    // Nothing is stored until something moves.
    store
        .move_source(initial.clone(), initial[3].clone(), initial[3].clone())
        .await
        .unwrap();
    assert!(store.order().await.unwrap().is_empty());

    store
        .move_source(
            keys().await,
            key("DOWNLOAD_CLIENT:dc-2"),
            key("DRIVE:drive"),
        )
        .await
        .unwrap();
    store
        .move_source(keys().await, key("PLAYLIST:ended"), key("INDEXER:ix-b"))
        .await
        .unwrap();
    let order = SourceListStore::new(harness.datastore.clone())
        .order()
        .await
        .unwrap();
    assert_eq!(order.len(), initial.len());
    assert_eq!(order[0], key("DOWNLOAD_CLIENT:dc-2"));
    assert_eq!(order[1], key("DRIVE:drive"));
    let place = |id: &str| order.iter().position(|entry| *entry == key(id)).unwrap();
    assert_eq!(place("PLAYLIST:ended"), place("INDEXER:ix-b") + 1);
    assert_eq!(native_rows(harness).await, before);

    // A source removed on its own screen leaves the order with the next move.
    harness
        .exec(
            "DELETE FROM ps_source_programs WHERE id = 'program'",
            vec![],
        )
        .await;
    let error = store
        .move_source(keys().await, key("PROGRAM:program"), key("DRIVE:drive"))
        .await
        .unwrap_err();
    assert_eq!(error.reason(), Some(refusal::NOT_FOUND));
    assert_eq!(store.order().await.unwrap(), order);
    store
        .move_source(keys().await, key("TELEGRAM:1"), key("DRIVE:drive"))
        .await
        .unwrap();
    let order = store.order().await.unwrap();
    assert_eq!(order.len(), initial.len() - 1);
    assert!(!order.contains(&key("PROGRAM:program")));
}

async fn programs_are_bounded_and_edited_in_place(harness: &Harness) {
    let store = store(harness);
    let program = |name: &str| SourceProgram {
        name: name.into(),
        enabled: true,
        valid_until: Some(now() + TimeDelta::days(1)),
        server_id: None,
    };
    let id = store.create_program(program("Programa A")).await.unwrap();
    store
        .update_program(
            &id,
            SourceProgram {
                enabled: false,
                valid_until: None,
                server_id: Some("server".into()),
                ..program("Programa B")
            },
        )
        .await
        .unwrap();
    let listed = store
        .registered(&[SourceListKind::Program], now())
        .await
        .unwrap()
        .sources;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name.as_deref(), Some("Programa B"));
    assert!(!listed[0].enabled);
    assert_eq!(listed[0].valid_until, None);
    assert_eq!(listed[0].server_id.as_deref(), Some("server"));

    for index in 1..MAX_PROGRAMS {
        store
            .create_program(program(&format!("Programa {index}")))
            .await
            .unwrap();
    }
    let error = store.create_program(program("Mais um")).await.unwrap_err();
    assert_eq!(error.validation_reason(), Some(refusal::PROGRAM_LIMIT));

    store.delete_program(&id).await.unwrap();
    for error in [
        store.delete_program(&id).await.unwrap_err(),
        store
            .update_program(&id, program("Programa A"))
            .await
            .unwrap_err(),
    ] {
        assert_eq!(error.reason(), Some(refusal::NOT_FOUND));
    }
}

async fn a_kind_past_the_limit_is_cut_and_said_so(harness: &Harness) {
    for index in 0..=MAX_PER_KIND {
        harness
            .exec(
                "INSERT INTO ps_source_programs (id, name, enabled) VALUES ({}, {}, 1)",
                vec![
                    SqlArg::Text(format!("program-{index:03}")),
                    SqlArg::Text("Programa".into()),
                ],
            )
            .await;
    }
    let store = store(harness);
    let listed = store
        .registered(&[SourceListKind::Program], now())
        .await
        .unwrap();
    assert!(listed.truncated);
    assert_eq!(listed.sources.len(), MAX_PER_KIND);
    let keys: Vec<_> = listed
        .sources
        .into_iter()
        .map(|source| source.key)
        .collect();
    store
        .move_source(keys.clone(), keys[0].clone(), keys[1].clone())
        .await
        .unwrap();
    assert_eq!(store.order().await.unwrap().len(), MAX_PER_KIND);
}
