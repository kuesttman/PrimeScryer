use super::*;
use crate::LIBRARY_RULES_KEY;
use crate::library_rules::{
    AudioScope, FormatPatch, RuleSource, RulesScope, RulesTarget, SeasonContainer, Sourced, refusal,
};
use scryer_domain::file_tags::{
    DEFAULT_AUDIO_CODEC_ALLOWLIST, DEFAULT_CONTAINER_ALLOWLIST, DEFAULT_VIDEO_CODEC_ALLOWLIST,
};

fn rules_app() -> (AppUseCase, User, Arc<StoredSettingsRepo>) {
    let settings = Arc::new(StoredSettingsRepo::default());
    let (app, user) =
        bootstrap_with_search_settings_and_indexer(settings.clone(), Arc::new(MockIndexerClient));
    (app, user, settings)
}

fn facet(facet: MediaFacet) -> RulesTarget {
    RulesTarget {
        facet: Some(facet),
        library_id: None,
    }
}

fn library(facet: &MediaFacet) -> RulesTarget {
    RulesTarget {
        facet: None,
        library_id: Some(scryer_domain::default_library_id_for_facet(facet)),
    }
}

fn codes(list: &[&str]) -> Vec<String> {
    list.iter().map(|code| (*code).to_owned()).collect()
}

fn containers(list: &[&str]) -> FormatPatch {
    FormatPatch {
        containers: Some(Some(codes(list))),
        ..Default::default()
    }
}

async fn save(
    app: &AppUseCase,
    user: &User,
    target: RulesTarget,
    patch: FormatPatch,
) -> AppResult<crate::library_rules::LibraryRules> {
    let revision = app
        .library_rules(user, target.clone())
        .await
        .expect("read the revision")
        .revision;
    app.set_library_rules(user, target, &revision, patch).await
}

fn fact(error: &AppError, key: &str) -> Option<String> {
    let AppError::ValidationRefused { facts, .. } = error else {
        panic!("expected a refusal with facts, got {error:?}");
    };
    facts
        .iter()
        .find(|fact| fact.key == key)
        .map(|fact| match &fact.value {
            crate::RefusalFactValue::Text(value) => value.clone(),
            crate::RefusalFactValue::List(values) => values.join(","),
        })
}

#[tokio::test]
async fn library_rules_without_a_saved_value_are_the_current_constants() {
    let (app, user, settings) = rules_app();
    let split = |list: &str| list.split(',').map(str::to_owned).collect::<Vec<_>>();
    for target in [
        RulesTarget::default(),
        facet(MediaFacet::Anime),
        library(&MediaFacet::Anime),
    ] {
        let formats = app.library_rules(&user, target).await.unwrap().formats;
        for (rule, constant) in [
            (&formats.containers, DEFAULT_CONTAINER_ALLOWLIST),
            (&formats.video_codecs, DEFAULT_VIDEO_CODEC_ALLOWLIST),
            (&formats.audio_codecs, DEFAULT_AUDIO_CODEC_ALLOWLIST),
        ] {
            assert_eq!(rule.value, split(constant));
            assert_eq!(rule.source, RuleSource::Default);
        }
        assert_eq!(formats.audio_scope.value, AudioScope::Primary);
        assert_eq!(formats.preferred_container.value, "MP4");
        assert_eq!(formats.season_container.value, SeasonContainer::Majority);
        assert_eq!(formats.tie_container.value, "MP4");
    }
    assert!(settings.write_log().is_empty());

    // The constants are already canonical, so typing them in changes only
    // where each list comes from.
    let saved = save(
        &app,
        &user,
        RulesTarget::default(),
        FormatPatch {
            containers: Some(Some(split(DEFAULT_CONTAINER_ALLOWLIST))),
            video_codecs: Some(Some(split(DEFAULT_VIDEO_CODEC_ALLOWLIST))),
            audio_codecs: Some(Some(split(DEFAULT_AUDIO_CODEC_ALLOWLIST))),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .formats;
    for (rule, constant) in [
        (saved.containers, DEFAULT_CONTAINER_ALLOWLIST),
        (saved.video_codecs, DEFAULT_VIDEO_CODEC_ALLOWLIST),
        (saved.audio_codecs, DEFAULT_AUDIO_CODEC_ALLOWLIST),
    ] {
        assert_eq!(
            rule,
            Sourced {
                value: split(constant),
                source: RuleSource::Global
            }
        );
    }
}

#[tokio::test]
async fn library_rules_inherit_field_by_field_from_library_to_facet_to_instance() {
    let (app, user, _) = rules_app();
    save(
        &app,
        &user,
        RulesTarget::default(),
        FormatPatch {
            containers: Some(Some(codes(&["avi", "MP4", "matroska", "MKV"]))),
            video_codecs: Some(Some(codes(&["hevc", "AV1"]))),
            audio_scope: Some(Some(AudioScope::Any)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    save(
        &app,
        &user,
        facet(MediaFacet::Anime),
        FormatPatch {
            video_codecs: Some(Some(codes(&["H.264"]))),
            season_container: Some(Some(SeasonContainer::Preferred)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let anime = save(
        &app,
        &user,
        library(&MediaFacet::Anime),
        FormatPatch {
            preferred_container: Some(Some("mkv".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        matches!(&anime.scope, RulesScope::Library { facet, .. } if *facet == MediaFacet::Anime)
    );
    let formats = anime.formats;
    assert_eq!(formats.containers.value, ["AVI", "MKV", "MP4"]);
    assert_eq!(formats.containers.source, RuleSource::Global);
    assert_eq!(formats.video_codecs.value, ["H.264"]);
    assert_eq!(formats.video_codecs.source, RuleSource::Facet);
    assert_eq!(formats.audio_codecs.source, RuleSource::Default);
    assert_eq!(formats.audio_scope.value, AudioScope::Any);
    assert_eq!(formats.audio_scope.source, RuleSource::Global);
    assert_eq!(formats.preferred_container.value, "MKV");
    assert_eq!(formats.preferred_container.source, RuleSource::Library);
    assert_eq!(formats.season_container.source, RuleSource::Facet);
    assert_eq!(formats.tie_container.source, RuleSource::Default);

    // Another facet sees the instance's values alone.
    let series = app
        .library_rules(&user, library(&MediaFacet::Series))
        .await
        .unwrap()
        .formats;
    assert_eq!(series.video_codecs.value, ["AV1", "H.265"]);
    assert_eq!(series.video_codecs.source, RuleSource::Global);
    assert_eq!(series.season_container.source, RuleSource::Default);

    // The one-call answer is the same per library.
    let all = app.external_library_rules(&user).await.unwrap();
    assert_eq!(all.libraries.len(), 3);
    for rules in &all.libraries {
        let target = RulesTarget {
            facet: None,
            library_id: rules.scope.library_id().map(str::to_owned),
        };
        assert_eq!(app.library_rules(&user, target).await.unwrap(), *rules);
    }
}

#[tokio::test]
async fn library_rules_inherit_again_when_a_field_is_cleared() {
    let (app, user, settings) = rules_app();
    let before = app
        .library_rules(&user, facet(MediaFacet::Movie))
        .await
        .unwrap();
    let changed = save(&app, &user, facet(MediaFacet::Movie), containers(&["MP4"]))
        .await
        .unwrap();
    assert_eq!(changed.formats.containers.source, RuleSource::Facet);
    assert_ne!(changed.revision, before.revision);

    let cleared = save(
        &app,
        &user,
        facet(MediaFacet::Movie),
        FormatPatch {
            containers: Some(None),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(cleared, before);
    assert_eq!(
        settings
            .get_scoped_value(SETTINGS_SCOPE_SYSTEM, LIBRARY_RULES_KEY, "movie")
            .await,
        None,
        "a scope that changes nothing keeps no row"
    );
}

#[tokio::test]
async fn library_rules_refuse_a_stale_revision() {
    let (app, user, settings) = rules_app();
    let target = library(&MediaFacet::Movie);
    let old = app
        .library_rules(&user, target.clone())
        .await
        .unwrap()
        .revision;
    // A change higher up moves what the library resolves to.
    let global = save(&app, &user, RulesTarget::default(), containers(&["MP4"]))
        .await
        .unwrap();
    settings.reset_write_log();
    let error = app
        .set_library_rules(&user, target.clone(), &old, containers(&["MKV", "MP4"]))
        .await
        .unwrap_err();
    assert_eq!(error.validation_reason(), Some(refusal::STALE_REVISION));
    let current = app
        .library_rules(&user, target.clone())
        .await
        .unwrap()
        .revision;
    assert_eq!(fact(&error, "currentRevision"), Some(current));
    assert!(settings.write_log().is_empty());
    assert_eq!(
        app.library_rules(&user, RulesTarget::default())
            .await
            .unwrap(),
        global
    );
}

#[tokio::test]
async fn library_rules_write_nothing_when_the_value_is_the_same() {
    let (app, user, settings) = rules_app();
    let first = save(
        &app,
        &user,
        RulesTarget::default(),
        containers(&["MP4", "MKV"]),
    )
    .await
    .unwrap();
    assert_eq!(settings.write_log(), [LIBRARY_RULES_KEY]);
    settings.reset_write_log();
    let mut changes = app.runtime.events.settings_changed_broadcast.subscribe();

    for same in [
        containers(&["matroska", "mp4", "MP4"]),
        FormatPatch::default(),
        // Already inherited.
        FormatPatch {
            tie_container: Some(None),
            ..Default::default()
        },
    ] {
        assert_eq!(
            save(&app, &user, RulesTarget::default(), same)
                .await
                .unwrap(),
            first
        );
    }
    assert!(settings.write_log().is_empty());
    assert!(changes.try_recv().is_err(), "nothing was announced");
}

#[tokio::test]
async fn library_rules_refuse_invalid_fields_and_scopes() {
    let (app, user, settings) = rules_app();
    let list = |values: Vec<String>| FormatPatch {
        containers: Some(Some(values)),
        ..Default::default()
    };
    let many = (0..33).map(|n| format!("C{n}")).collect::<Vec<_>>();
    for (patch, reason, field) in [
        (list(vec![]), refusal::EMPTY_ALLOWLIST, "containers"),
        (list(many), refusal::LIMIT_OUT_OF_RANGE, "containers"),
        (
            containers(&["MKV", "M,P4"]),
            refusal::INVALID_CONTAINER,
            "containers",
        ),
        (
            containers(&["STRM"]),
            refusal::INVALID_CONTAINER,
            "containers",
        ),
        (
            FormatPatch {
                video_codecs: Some(Some(codes(&["H.264", "nope"]))),
                ..Default::default()
            },
            refusal::UNKNOWN_CODEC,
            "videoCodecs",
        ),
        (
            FormatPatch {
                audio_codecs: Some(Some(codes(&["nope"]))),
                ..Default::default()
            },
            refusal::UNKNOWN_CODEC,
            "audioCodecs",
        ),
        (
            FormatPatch {
                audio_codecs: Some(Some(vec![])),
                ..Default::default()
            },
            refusal::EMPTY_ALLOWLIST,
            "audioCodecs",
        ),
        (
            FormatPatch {
                preferred_container: Some(Some("AVI".into())),
                ..Default::default()
            },
            refusal::CONTAINER_NOT_ALLOWED,
            "preferredContainer",
        ),
    ] {
        let error = save(&app, &user, RulesTarget::default(), patch)
            .await
            .unwrap_err();
        assert_eq!(error.validation_reason(), Some(reason));
        assert_eq!(fact(&error, "field").as_deref(), Some(field));
    }

    for (target, reason) in [
        (
            RulesTarget {
                facet: None,
                library_id: Some("missing".into()),
            },
            refusal::SCOPE_NOT_FOUND,
        ),
        (
            RulesTarget {
                facet: Some(MediaFacet::Movie),
                ..library(&MediaFacet::Movie)
            },
            refusal::SCOPE_AMBIGUOUS,
        ),
    ] {
        let error = app.library_rules(&user, target).await.unwrap_err();
        assert_eq!(error.validation_reason(), Some(reason));
    }
    assert!(settings.write_log().is_empty());
}

#[tokio::test]
async fn library_rules_refuse_a_change_that_breaks_an_inheriting_library() {
    let (app, user, settings) = rules_app();
    save(
        &app,
        &user,
        library(&MediaFacet::Series),
        FormatPatch {
            preferred_container: Some(Some("MKV".into())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    settings.reset_write_log();

    for target in [RulesTarget::default(), facet(MediaFacet::Series)] {
        let error = save(&app, &user, target, containers(&["MP4"]))
            .await
            .unwrap_err();
        assert_eq!(
            error.validation_reason(),
            Some(refusal::CONTAINER_NOT_ALLOWED)
        );
        assert_eq!(fact(&error, "value").as_deref(), Some("MKV"));
        assert_eq!(fact(&error, "facet").as_deref(), Some("SERIES"));
        assert_eq!(
            fact(&error, "libraryId"),
            library(&MediaFacet::Series).library_id
        );
    }
    assert!(settings.write_log().is_empty());

    // A facet the library is not in may drop MKV.
    save(&app, &user, facet(MediaFacet::Movie), containers(&["MP4"]))
        .await
        .unwrap();
}

#[tokio::test]
async fn library_rules_need_their_permissions() {
    let (app, admin, settings) = rules_app();
    let revision = app
        .library_rules(&admin, RulesTarget::default())
        .await
        .unwrap()
        .revision;
    let denied = |error: AppError| {
        assert!(
            matches!(
                error,
                AppError::Unauthorized(_) | AppError::UnauthorizedReason { .. }
            ),
            "{error:?}"
        );
    };
    let reader = library_permission_user_with_grants("reader", &[]);
    denied(
        app.library_rules(&reader, RulesTarget::default())
            .await
            .unwrap_err(),
    );
    denied(app.external_library_rules(&reader).await.unwrap_err());
    denied(
        app.set_library_rules(
            &reader,
            RulesTarget::default(),
            &revision,
            containers(&["MP4"]),
        )
        .await
        .unwrap_err(),
    );
    assert!(settings.write_log().is_empty());

    // Archive paths belong to the system settings, like the page that sets
    // them, so the catalog permission alone does not show them.
    let catalog = test_user_with_app_permissions(
        "catalog",
        AppPermissionMask::from_permissions([AppPermission::ManageCatalogSettings]),
    );
    app.external_library_rules(&catalog).await.unwrap();
    denied(app.library_discard_paths(&catalog).await.unwrap_err());

    // A program follows the rules of every library and sees nothing else.
    let program = test_user_with_app_permissions("program", AppPermissionMask::RUN_EXTERNAL_WORK);
    assert_eq!(
        app.external_library_rules(&program).await.unwrap(),
        app.external_library_rules(&catalog).await.unwrap()
    );
    denied(
        app.library_rules(&program, RulesTarget::default())
            .await
            .unwrap_err(),
    );
    denied(app.library_discard_paths(&program).await.unwrap_err());
    denied(
        app.set_library_rules(
            &program,
            RulesTarget::default(),
            &revision,
            containers(&["MP4"]),
        )
        .await
        .unwrap_err(),
    );
    assert!(settings.write_log().is_empty());
    assert!(app.library_discard_paths(&admin).await.unwrap().is_empty());
}

#[tokio::test]
async fn library_rules_report_an_unreadable_value_instead_of_the_defaults() {
    let (app, user, settings) = rules_app();
    settings
        .set_value(
            SETTINGS_SCOPE_SYSTEM,
            LIBRARY_RULES_KEY,
            r#"{"formats":{"containers":"MP4"}}"#,
        )
        .await;
    assert!(matches!(
        app.library_rules(&user, RulesTarget::default()).await,
        Err(AppError::Repository(_))
    ));
}

#[test]
fn library_rules_do_not_move_the_search_targets() {
    use crate::acquisition::target_cache::settings_keys_may_move_targets;
    assert!(!settings_keys_may_move_targets(&[LIBRARY_RULES_KEY.into()]));
    assert!(settings_keys_may_move_targets(&[
        LIBRARY_RULES_KEY.into(),
        "quality.profile_id".into(),
    ]));
}
