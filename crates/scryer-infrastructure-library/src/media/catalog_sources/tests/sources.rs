use scryer_application::catalog_sources::ports::{
    CatalogSnapshotSyncRepository, CatalogSourceEdit, CatalogSourceRepository, EncryptedSourceUrl,
    SnapshotClaim, SourceUrlChange, SourceWriteOutcome,
};
use scryer_application::catalog_sources::{
    CatalogSource, NetworkPolicy, SourceName, SourceOrigin, SyncInterval, SyncTrigger, refusal,
};
use scryer_application::{AppResult, RepositoryErrorKind};

use super::super::sources::{INSERT_SOURCE_SQL, sources_due_sql};
use super::super::{UniqueSite, execute_unique, opt_time_arg};
use super::{Harness, key, later, new_source, now, sealed, sealed_url};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime};

on_both_engines!(
    a_created_source_reads_back_and_lists_by_name,
    a_failed_account_insert_rolls_back_the_source,
    acquisition_requires_opt_in_and_a_recoverable_playlist,
    archived_sources_leave_the_list_unless_asked_for,
    a_taken_name_is_refused_with_its_code,
    a_url_source_needs_an_encrypted_url,
    the_name_classifier_reads_the_violated_index,
    a_url_in_clear_never_enters_or_leaves_the_store,
    an_edit_bumps_the_url_revision_only_when_the_url_or_policy_change,
    an_edit_turns_the_schedule_on_and_off,
    an_edit_writes_only_on_the_url_revision_it_expects,
    an_uploaded_source_unarchives_disabled_without_a_schedule,
    a_creation_schedules_by_the_rule_of_an_edit,
    archiving_leaves_no_active_or_building_snapshot_and_keeps_decisions,
    due_sources_are_enabled_scheduled_and_oldest_first,
    due_sources_are_served_by_their_partial_index,
    due_checks_are_served_by_their_partial_index,
);

fn written(outcome: SourceWriteOutcome) -> CatalogSource {
    match outcome {
        SourceWriteOutcome::Written(source) => *source,
        other => panic!("expected a written source, got {other:?}"),
    }
}

fn edit_of(source: &CatalogSource) -> CatalogSourceEdit {
    CatalogSourceEdit {
        id: source.id.clone(),
        name: source.name.clone(),
        url: SourceUrlChange::Keep,
        network_policy: source.network_policy,
        sync_interval: source.sync_interval,
        enabled: source.enabled,
        expected_url_revision: None,
    }
}

fn unchanged(outcome: SourceWriteOutcome) -> CatalogSource {
    match outcome {
        SourceWriteOutcome::Unchanged(source) => *source,
        other => panic!("expected an unchanged source, got {other:?}"),
    }
}

async fn acquisition_requires_opt_in_and_a_recoverable_playlist(harness: &Harness) {
    let store = &harness.store;
    let source = store
        .create_source(new_source("src-a", "Source A"), now())
        .await
        .unwrap();
    assert!(!source.acquisition_enabled);
    assert_eq!(source.acquisition_connections, 1);
    let enabled = written(
        store
            .configure_source_acquisition(&source.id, true, 3, later(60))
            .await
            .unwrap(),
    );
    assert!(enabled.acquisition_enabled);
    assert_eq!(enabled.acquisition_connections, 3);

    let mut upload = new_source("src-b", "Source B");
    upload.origin = SourceOrigin::Upload;
    upload.accounts.clear();
    upload.enabled = false;
    store.create_source(upload, now()).await.unwrap();
    let refused = store
        .configure_source_acquisition("src-b", true, 1, later(60))
        .await
        .unwrap_err();
    assert_eq!(
        refused.validation_reason(),
        Some(refusal::ACQUISITION_UPLOAD_UNAVAILABLE)
    );
}

async fn a_created_source_reads_back_and_lists_by_name(harness: &Harness) {
    let store = &harness.store;
    let mut new = new_source("src-b", "Beta");
    new.next_sync_at = Some(later(60));
    let created = store
        .create_source(new, now())
        .await
        .expect("the source is created");
    assert_eq!(created.id, "src-b");
    assert_eq!(created.name.as_str(), "Beta");
    assert_eq!(created.origin, SourceOrigin::Url);
    assert_eq!(created.url_encrypted, Some(sealed("src-b")));
    assert_eq!(created.url_revision, 0);
    assert!(created.enabled);
    assert_eq!(created.network_policy, NetworkPolicy::PublicOnly);
    assert_eq!(created.sync_interval, SyncInterval::default());
    assert_eq!(created.next_sync_at, Some(later(60)));
    assert_eq!(created.last_generation, 0);
    assert_eq!(created.last_sync_outcome, None);
    assert_eq!(created.created_by_user_id.as_deref(), Some("user"));
    assert_eq!(created.created_at, now());
    assert_eq!(created.updated_at, now());
    assert_eq!(created.archived_at, None);
    created.validate().expect("the stored row is in the domain");

    let mut upload = new_source("src-a", "Alpha");
    upload.origin = SourceOrigin::Upload;
    upload.accounts.clear();
    upload.enabled = false;
    store
        .create_source(upload, now())
        .await
        .expect("an upload source needs no URL");
    harness.source("src-c", "Gamma").await;

    assert_eq!(
        store.get_source("src-b").await.expect("read"),
        Some(created)
    );
    assert_eq!(store.get_source("missing").await.expect("read"), None);
    assert_eq!(store.count_sources().await.expect("count"), 3);

    let names = |sources: Vec<CatalogSource>| {
        sources
            .into_iter()
            .map(|source| source.name.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    let all = store.list_sources(None, None, true).await.expect("list");
    assert_eq!(names(all), ["Alpha", "Beta", "Gamma"]);
    let first = store.list_sources(None, Some(2), true).await.expect("list");
    assert_eq!(names(first), ["Alpha", "Beta"]);
    let rest = store
        .list_sources(Some("Beta".to_owned()), Some(2), true)
        .await
        .expect("list");
    assert_eq!(names(rest), ["Gamma"]);
    let clamped = store.list_sources(None, Some(0), true).await.expect("list");
    assert_eq!(names(clamped), ["Alpha"]);
}

async fn archived_sources_leave_the_list_unless_asked_for(harness: &Harness) {
    let store = &harness.store;
    for (id, name) in [
        ("src-a", "Alpha"),
        ("src-b", "Beta"),
        ("src-c", "Gamma"),
        ("src-d", "Delta"),
    ] {
        harness.source(id, name).await;
    }
    for id in ["src-b", "src-d"] {
        written(
            store
                .archive_source(id, None, later(10))
                .await
                .expect("archive"),
        );
    }
    let names = |sources: Vec<CatalogSource>| {
        sources
            .into_iter()
            .map(|source| source.name.as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(store.list_sources(None, None, true).await.expect("list")),
        ["Alpha", "Beta", "Delta", "Gamma"]
    );
    assert_eq!(
        names(store.list_sources(None, None, false).await.expect("list")),
        ["Alpha", "Gamma"]
    );
    // The cursor and the filter combine: the page after Alpha skips the
    // archived Beta and Delta.
    assert_eq!(
        names(
            store
                .list_sources(Some("Alpha".to_owned()), Some(1), false)
                .await
                .expect("list")
        ),
        ["Gamma"]
    );
}

async fn a_taken_name_is_refused_with_its_code(harness: &Harness) {
    let store = &harness.store;
    harness.source("src-a", "Same").await;
    let error = store
        .create_source(new_source("src-b", "Same"), now())
        .await
        .expect_err("the name is taken");
    assert_eq!(error.validation_reason(), Some(refusal::NAME_TAKEN));
    assert_eq!(store.count_sources().await.expect("count"), 1);

    let other = harness.source("src-c", "Other").await;
    let mut edit = edit_of(&other);
    edit.name = SourceName::parse("Same").expect("valid");
    let error = store
        .edit_source(edit, later(1))
        .await
        .expect_err("the name is taken");
    assert_eq!(error.validation_reason(), Some(refusal::NAME_TAKEN));
    assert_eq!(
        store.get_source("src-c").await.expect("read"),
        Some(other),
        "a refused edit changes nothing"
    );

    // The taken name raises no database error: the insert returns no row and
    // the transaction goes on (an error would abort it on PostgreSQL).
    let args = vec![
        SqlArg::Text("src-d".to_owned()),
        SqlArg::Text("Same".to_owned()),
        SqlArg::Text("m3u".to_owned()),
        SqlArg::Text("url".to_owned()),
        SqlArg::Text(sealed("src-d")),
        SqlArg::I64(1),
        SqlArg::Text("public_only".to_owned()),
        SqlArg::I64(86_400),
        opt_time_arg(harness.postgres_engine(), None),
        SqlArg::OptText(None),
        harness.at(now()),
        harness.at(now()),
    ];
    let (inserted, sources) =
        SqlRuntime::run_in_transaction(&harness.datastore, "catalog_store_test_name", move |tx| {
            let args = args.clone();
            Box::pin(async move {
                let inserted =
                    SqlRuntime::fetch_optional(SqlExec::Tx(tx), INSERT_SOURCE_SQL, &args).await?;
                let sources = SqlRuntime::fetch_all(
                    SqlExec::Tx(tx),
                    "SELECT id FROM ps_catalog_sources",
                    &[],
                )
                .await?;
                Ok((inserted.is_some(), sources.len()))
            })
        })
        .await
        .expect("a taken name is not a database error");
    assert!(!inserted);
    assert_eq!(sources, 2);

    // Another uniqueness conflict (the primary key) is not a taken name.
    let error = store
        .create_source(new_source("src-a", "Fresh"), now())
        .await
        .expect_err("the id is taken");
    assert_eq!(error.validation_reason(), None);
    assert_eq!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );
}

/// Renames `src-b` (or moves its id) through the classified write.
async fn update_classified(harness: &Harness, set: &'static str, value: &str) -> AppResult<u64> {
    let args = vec![SqlArg::Text(value.to_owned())];
    SqlRuntime::run_in_transaction(&harness.datastore, "catalog_store_test_unique", move |tx| {
        let args = args.clone();
        Box::pin(async move {
            execute_unique(
                tx,
                &format!("UPDATE ps_catalog_sources SET {set} = {{}} WHERE id = 'src-b'"),
                &args,
                UniqueSite::SourceName,
            )
            .await
        })
    })
    .await
}

async fn the_name_classifier_reads_the_violated_index(harness: &Harness) {
    harness.source("src-a", "Alpha").await;
    harness.source("src-b", "Beta").await;

    let error = update_classified(harness, "name", "Alpha")
        .await
        .expect_err("the name is taken");
    assert_eq!(error.validation_reason(), Some(refusal::NAME_TAKEN));

    // The primary key is not the name index: SQLite reports its own code,
    // PostgreSQL the key's name.
    let error = update_classified(harness, "id", "src-a")
        .await
        .expect_err("the id is taken");
    assert_eq!(error.validation_reason(), None);
    assert_eq!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );

    // A constraint that is not a uniqueness conflict is never a refusal.
    let error = update_classified(harness, "name", "")
        .await
        .expect_err("an empty name breaks its check");
    assert_eq!(error.validation_reason(), None);
    assert_ne!(
        error.repository_kind(),
        Some(RepositoryErrorKind::UniqueViolation)
    );
    assert_eq!(stored_name(harness, "src-b").await.as_deref(), Some("Beta"));
}

async fn stored_name(harness: &Harness, id: &str) -> Option<String> {
    harness
        .store
        .get_source(id)
        .await
        .expect("read")
        .map(|source| source.name.as_str().to_owned())
}

async fn a_url_source_needs_an_encrypted_url(harness: &Harness) {
    let mut source = new_source("src-a", "No URL");
    source.accounts.clear();
    let error = harness
        .store
        .create_source(source, now())
        .await
        .expect_err("invariant 7");
    assert_eq!(error.validation_reason(), Some(refusal::URL_REQUIRED));
    assert_eq!(harness.store.count_sources().await.expect("count"), 0);
}

async fn a_url_in_clear_never_enters_or_leaves_the_store(harness: &Harness) {
    let clear = "https://example.invalid/user/pass/list.m3u";
    // Creating and editing take the URL only as the port's type, which
    // refuses anything but the encryption envelope.
    for refused in [clear, "", "enc:v1:", "enc:v1:\u{1b}"] {
        assert!(EncryptedSourceUrl::parse(refused.to_owned()).is_err());
    }
    let source = harness.source("src-a", "Alpha").await;
    let mut edit = edit_of(&source);
    edit.url = SourceUrlChange::Replace(sealed_url("other"));
    written(
        harness
            .store
            .edit_source(edit, later(5))
            .await
            .expect("edit"),
    );

    // A row that holds a URL in clear, written behind the store, is not read
    // back: the error names the column, never the value.
    for statement in [
        "UPDATE ps_catalog_sources SET url_encrypted = {} WHERE id = 'src-a'",
        "UPDATE ps_catalog_source_accounts SET url_encrypted = {} WHERE source_id = 'src-a'",
    ] {
        harness
            .exec(statement, vec![SqlArg::Text(clear.to_owned())])
            .await;
    }
    let errors = [
        harness
            .store
            .source_accounts(&["src-a".to_owned()])
            .await
            .expect_err("unreadable URL"),
        harness
            .store
            .get_source("src-a")
            .await
            .expect_err("unreadable URL"),
        harness
            .store
            .list_sources(None, None, true)
            .await
            .expect_err("unreadable URL"),
        harness
            .store
            .claim_snapshot(
                SnapshotClaim {
                    source_id: "src-a".to_owned(),
                    snapshot_id: "snap-1".to_owned(),
                    trigger: SyncTrigger::Manual,
                },
                now(),
            )
            .await
            .expect_err("unreadable URL"),
    ];
    for error in errors {
        let text = format!("{error} {error:?}");
        assert!(text.contains("url_encrypted"), "{text}");
        assert!(!text.contains("example.invalid"));
        assert!(!text.contains("pass"));
    }
    assert!(harness.statuses("src-a").await.is_empty());
}

async fn an_edit_bumps_the_url_revision_only_when_the_url_or_policy_change(harness: &Harness) {
    let store = &harness.store;
    let source = harness.source("src-a", "Alpha").await;

    let mut edit = edit_of(&source);
    edit.name = SourceName::parse("Renamed").expect("valid");
    edit.sync_interval = SyncInterval::new(7_200).expect("valid");
    let renamed = written(store.edit_source(edit, later(10)).await.expect("edit"));
    assert_eq!(renamed.name.as_str(), "Renamed");
    assert_eq!(renamed.sync_interval.seconds(), 7_200);
    assert_eq!(renamed.url_revision, 0, "same URL and policy");
    assert_eq!(renamed.url_encrypted, source.url_encrypted);
    assert_eq!(renamed.updated_at, later(10));
    assert_eq!(renamed.created_at, now());

    let mut edit = edit_of(&renamed);
    edit.url = SourceUrlChange::Replace(sealed_url("new"));
    let replaced = written(store.edit_source(edit, later(20)).await.expect("edit"));
    assert_eq!(replaced.url_revision, 1);
    assert_eq!(replaced.url_encrypted, Some(sealed("new")));

    // A stored policy other than the requested one counts as a change.
    harness
        .exec(
            "UPDATE ps_catalog_sources SET network_policy = 'older_policy' WHERE id = {}",
            vec![SqlArg::Text("src-a".into())],
        )
        .await;
    let changed = written(
        store
            .edit_source(edit_of(&replaced), later(30))
            .await
            .expect("edit"),
    );
    assert_eq!(changed.url_revision, 2);
    assert_eq!(changed.network_policy, NetworkPolicy::PublicOnly);

    let mut missing = edit_of(&changed);
    missing.id = "missing".into();
    assert_eq!(
        store.edit_source(missing, later(40)).await.expect("edit"),
        SourceWriteOutcome::NotFound
    );
}

async fn an_edit_turns_the_schedule_on_and_off(harness: &Harness) {
    let store = &harness.store;
    let source = harness.source("src-a", "Alpha").await;
    assert_eq!(
        source.next_sync_at,
        Some(now()),
        "created enabled with nothing scheduled"
    );

    let mut edit = edit_of(&source);
    edit.enabled = false;
    let disabled = written(store.edit_source(edit, later(5)).await.expect("edit"));
    assert!(!disabled.enabled);
    assert_eq!(disabled.next_sync_at, None);

    let mut edit = edit_of(&disabled);
    edit.enabled = true;
    let enabled = written(store.edit_source(edit, later(9)).await.expect("edit"));
    assert!(enabled.enabled);
    assert_eq!(
        enabled.next_sync_at,
        Some(later(9)),
        "nothing was scheduled"
    );

    let again = written(
        store
            .edit_source(edit_of(&enabled), later(50))
            .await
            .expect("edit"),
    );
    assert_eq!(again.next_sync_at, Some(later(9)), "the schedule stays");

    let mut edit = edit_of(&again);
    edit.enabled = false;
    let disabled = written(store.edit_source(edit, later(60)).await.expect("edit"));
    assert_eq!(disabled.next_sync_at, None);

    // A disabled source with a schedule left behind, as a restored backup
    // can hold: turning it on syncs now, not at the leftover time.
    harness
        .exec(
            "UPDATE ps_catalog_sources SET next_sync_at = {} WHERE id = 'src-a'",
            vec![harness.at(later(500))],
        )
        .await;
    let mut edit = edit_of(&disabled);
    edit.enabled = true;
    let reenabled = written(store.edit_source(edit, later(70)).await.expect("edit"));
    assert!(reenabled.enabled);
    assert_eq!(
        reenabled.next_sync_at,
        Some(later(70)),
        "turning it on syncs now"
    );
}

async fn a_creation_schedules_by_the_rule_of_an_edit(harness: &Harness) {
    let store = &harness.store;
    // Enabled with nothing scheduled: it syncs at creation.
    let unscheduled = store
        .create_source(new_source("src-a", "Alpha"), later(7))
        .await
        .expect("created");
    assert!(unscheduled.enabled);
    assert_eq!(unscheduled.next_sync_at, Some(later(7)));
    assert_eq!(
        store.sources_due(later(7), 5).await.expect("due"),
        ["src-a"]
    );

    // Enabled with a schedule: it keeps it.
    let mut scheduled = new_source("src-b", "Beta");
    scheduled.next_sync_at = Some(later(90));
    let scheduled = store
        .create_source(scheduled, later(7))
        .await
        .expect("created");
    assert_eq!(scheduled.next_sync_at, Some(later(90)));

    // Disabled: no schedule, whatever was asked.
    let mut off = new_source("src-c", "Gamma");
    off.enabled = false;
    off.next_sync_at = Some(later(5));
    let off = store.create_source(off, later(7)).await.expect("created");
    assert!(!off.enabled);
    assert_eq!(off.next_sync_at, None);
}

async fn archiving_leaves_no_active_or_building_snapshot_and_keeps_decisions(harness: &Harness) {
    let store = &harness.store;
    let mut new = new_source("src-a", "Alpha");
    new.next_sync_at = Some(later(100));
    store.create_source(new, now()).await.expect("created");
    harness
        .seed_snapshot("src-a", "snap-1", 1, "superseded")
        .await;
    harness.seed_snapshot("src-a", "snap-2", 2, "active").await;
    harness
        .seed_snapshot("src-a", "snap-3", 3, "building")
        .await;
    harness.seed_decision("src-a", &key('a')).await;
    harness.source("src-b", "Beta").await;
    harness.seed_snapshot("src-b", "snap-b", 1, "active").await;

    let archived = written(
        store
            .archive_source("src-a", Some("user".into()), later(10))
            .await
            .expect("archive"),
    );
    assert_eq!(archived.archived_at, Some(later(10)));
    assert_eq!(archived.archived_by_user_id.as_deref(), Some("user"));
    assert!(!archived.enabled);
    assert_eq!(archived.next_sync_at, None);
    archived.validate().expect("invariant 6 holds");
    assert_eq!(
        harness.statuses("src-a").await,
        [
            (1, "superseded".to_owned()),
            (2, "superseded".to_owned()),
            (3, "failed".to_owned()),
        ]
    );
    let failed = harness
        .rows(
            "SELECT failure_reason, completed_at, superseded_at FROM ps_catalog_source_snapshots
              WHERE id IN ('snap-2', 'snap-3') ORDER BY id",
            &[],
        )
        .await;
    assert_eq!(
        failed[0].opt_timestamp("superseded_at").expect("ts"),
        Some(later(10))
    );
    assert_eq!(
        failed[1]
            .opt_text("failure_reason")
            .expect("reason")
            .as_deref(),
        Some(refusal::ARCHIVED)
    );
    assert_eq!(
        failed[1].opt_timestamp("completed_at").expect("ts"),
        Some(later(10))
    );
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_review_decisions WHERE source_id = 'src-a'",
                &[],
            )
            .await,
        1,
        "decisions stay"
    );
    assert_eq!(
        harness.statuses("src-b").await,
        [(1, "active".to_owned())],
        "other sources are untouched"
    );

    // Archiving again changes nothing; an archived source is not edited.
    let again = unchanged(
        store
            .archive_source("src-a", None, later(20))
            .await
            .expect("archive"),
    );
    assert_eq!(again, archived);
    assert_eq!(
        store
            .edit_source(edit_of(&archived), later(30))
            .await
            .expect("edit"),
        SourceWriteOutcome::Archived
    );
    assert_eq!(
        store
            .archive_source("missing", None, later(30))
            .await
            .expect("archive"),
        SourceWriteOutcome::NotFound
    );

    let restored = written(
        store
            .unarchive_source("src-a", later(40))
            .await
            .expect("unarchive"),
    );
    assert_eq!(restored.archived_at, None);
    assert_eq!(restored.archived_by_user_id, None);
    assert!(restored.enabled);
    assert_eq!(restored.next_sync_at, Some(later(40)));
    assert_eq!(
        harness.statuses("src-a").await,
        [
            (1, "superseded".to_owned()),
            (2, "superseded".to_owned()),
            (3, "failed".to_owned()),
        ],
        "unarchiving brings no snapshot back"
    );
    let again = unchanged(
        store
            .unarchive_source("src-a", later(50))
            .await
            .expect("unarchive"),
    );
    assert_eq!(again, restored);
}

async fn an_edit_writes_only_on_the_url_revision_it_expects(harness: &Harness) {
    let store = &harness.store;
    let source = harness.source("src-a", "Alpha").await;
    assert_eq!(source.url_revision, 0);

    // A concurrent edit moves the URL on first.
    let mut first = edit_of(&source);
    first.url = SourceUrlChange::Replace(sealed_url("moved"));
    first.expected_url_revision = Some(0);
    let moved = written(store.edit_source(first, later(10)).await.expect("edit"));
    assert_eq!(moved.url_revision, 1);

    // The edit checked against revision 0 writes nothing.
    let mut late = edit_of(&source);
    late.name = SourceName::parse("Checked against the old URL").expect("valid");
    late.expected_url_revision = Some(0);
    assert_eq!(
        store.edit_source(late, later(20)).await.expect("edit"),
        SourceWriteOutcome::Stale
    );
    let stored = store
        .get_source("src-a")
        .await
        .expect("read")
        .expect("the source exists");
    assert_eq!(stored, moved, "nothing of the late edit was written");

    // Checked against the revision in force, it goes through.
    let mut current = edit_of(&moved);
    current.name = SourceName::parse("Renamed").expect("valid");
    current.expected_url_revision = Some(1);
    let renamed = written(store.edit_source(current, later(30)).await.expect("edit"));
    assert_eq!(renamed.name.as_str(), "Renamed");
    assert_eq!(renamed.url_revision, 1);

    // An archived source is told before a stale revision.
    store
        .archive_source("src-a", None, later(40))
        .await
        .expect("archive");
    let mut archived = edit_of(&renamed);
    archived.expected_url_revision = Some(0);
    assert_eq!(
        store.edit_source(archived, later(50)).await.expect("edit"),
        SourceWriteOutcome::Archived
    );
}

async fn an_uploaded_source_unarchives_disabled_without_a_schedule(harness: &Harness) {
    let store = &harness.store;
    let mut upload = new_source("src-u", "Uploaded");
    upload.origin = SourceOrigin::Upload;
    upload.accounts.clear();
    upload.enabled = false;
    store
        .create_source(upload, now())
        .await
        .expect("an upload source needs no URL");
    let mut url_source = new_source("src-a", "By URL");
    url_source.enabled = false;
    store
        .create_source(url_source, now())
        .await
        .expect("created");
    for id in ["src-u", "src-a"] {
        written(
            store
                .archive_source(id, Some("user".to_owned()), later(10))
                .await
                .expect("archive"),
        );
    }

    let upload = written(
        store
            .unarchive_source("src-u", later(20))
            .await
            .expect("unarchive"),
    );
    assert_eq!(upload.archived_at, None);
    assert_eq!(upload.archived_by_user_id, None);
    assert!(
        !upload.enabled,
        "an uploaded source has nothing to schedule"
    );
    assert_eq!(upload.next_sync_at, None);
    assert_eq!(upload.updated_at, later(20));
    upload.validate().expect("the stored row is in the domain");

    let by_url = written(
        store
            .unarchive_source("src-a", later(20))
            .await
            .expect("unarchive"),
    );
    assert!(by_url.enabled);
    assert_eq!(by_url.next_sync_at, Some(later(20)));

    assert_eq!(
        store.sources_due(later(30), 10).await.expect("due"),
        ["src-a".to_owned()],
        "only the URL source is due"
    );
}

async fn due_sources_are_enabled_scheduled_and_oldest_first(harness: &Harness) {
    let store = &harness.store;
    for (index, (id, due)) in [
        ("src-a", Some(later(-30))),
        ("src-b", Some(later(-60))),
        ("src-c", Some(later(0))),
        ("src-d", Some(later(1))),
        ("src-e", None),
        ("src-f", Some(later(-60))),
        ("src-g", Some(later(-10))),
        ("src-h", Some(later(-5))),
        ("src-i", Some(later(-1))),
    ]
    .into_iter()
    .enumerate()
    {
        let mut source = new_source(id, &format!("Source {index}"));
        source.next_sync_at = due;
        store.create_source(source, now()).await.expect("created");
    }
    // Disabled (created with a past schedule, which it does not keep) and
    // archived sources are not due.
    let mut disabled = new_source("src-x", "Disabled");
    disabled.enabled = false;
    disabled.next_sync_at = Some(later(-90));
    store.create_source(disabled, now()).await.expect("created");
    harness.source("src-y", "Archived").await;
    store
        .archive_source("src-y", None, now())
        .await
        .expect("archived");

    let due = store.sources_due(now(), 5).await.expect("due");
    assert_eq!(due, ["src-b", "src-f", "src-a", "src-g", "src-h"]);
    let all = store.sources_due(now(), 50).await.expect("due");
    assert_eq!(all.len(), 5, "at most five per tick");
    let available = store
        .sources_due_excluding(now(), 5, &all)
        .await
        .expect("due behind busy sources");
    assert_eq!(available, ["src-i", "src-c", "src-e"]);
    assert_eq!(store.sources_due(now(), 5).await.unwrap(), all);
    let one = store.sources_due(now(), 0).await.expect("due");
    assert_eq!(one, ["src-b"]);
    let later_due = store.sources_due(later(1), 5).await.expect("due");
    assert_eq!(later_due.len(), 5);
    assert!(
        store
            .sources_due(later(-61), 5)
            .await
            .expect("due")
            .is_empty()
    );
}

async fn due_checks_are_served_by_their_partial_index(harness: &Harness) {
    let plan = harness
        .plan(
            super::super::sources::DUE_CHECKS_SQL,
            vec![
                harness.at(later(-3600)),
                harness.at(later(-86400)),
                harness.at(now()),
                SqlArg::Text(refusal::ACCOUNT_CHECK_UNSUPPORTED.to_owned()),
                SqlArg::I64(50),
            ],
        )
        .await;
    assert!(
        plan.iter()
            .any(|step| step.contains("ps_idx_catalog_source_accounts_due")),
        "{plan:?}"
    );
}

async fn due_sources_are_served_by_their_partial_index(harness: &Harness) {
    for index in 0..20 {
        let mut source = new_source(&format!("src-{index:02}"), &format!("Source {index:02}"));
        source.next_sync_at = Some(later(index * 60));
        harness
            .store
            .create_source(source, now())
            .await
            .expect("created");
    }
    for deferred in [0, 5] {
        let mut args = vec![harness.at(later(600))];
        args.extend((0..deferred).map(|i| SqlArg::Text(format!("src-{i:02}"))));
        args.push(SqlArg::I64(5));
        let plan = harness.plan(&sources_due_sql(deferred), args).await;
        assert!(
            plan.iter()
                .any(|step| step.contains("ps_idx_catalog_sources_due")),
            "{plan:?}"
        );
    }
}

async fn a_failed_account_insert_rolls_back_the_source(harness: &Harness) {
    let existing = new_source("existing-source", "Existing provider");
    let duplicate = existing.accounts[0].id.clone();
    harness.store.create_source(existing, now()).await.unwrap();

    let mut source = new_source("rolled-back", "Synthetic provider");
    let mut second = source.accounts[0].clone();
    second.id = duplicate;
    second.position = 1;
    source.accounts.push(second);
    assert!(harness.store.create_source(source, now()).await.is_err());
    assert!(
        harness
            .store
            .get_source("rolled-back")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        harness
            .store
            .source_accounts(&["rolled-back".into()])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        harness
            .store
            .source_accounts(&["existing-source".into()])
            .await
            .unwrap()
            .len(),
        1
    );
}
