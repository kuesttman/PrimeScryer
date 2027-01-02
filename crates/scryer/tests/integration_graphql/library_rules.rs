use super::*;

const READ: &str = "query Read($scope: LibraryRulesScopeInput!) {
    libraryRules(scope: $scope) {
        facet libraryId libraryName revision
        formats {
            containers { values source }
            audioScope { value source }
            preferredContainer { value source }
        }
    }
}";
const SAVE: &str = "mutation Save($input: SetLibraryRulesInput!) {
    setLibraryRules(input: $input) {
        revision formats { containers { values source } audioScope { value source } }
    }
}";

async fn revision(ctx: &TestContext, scope: &Value) -> Value {
    let read = gql(ctx, READ, json!({"scope": scope})).await;
    assert_no_errors(&read);
    read["data"]["libraryRules"]["revision"].clone()
}

#[tokio::test]
async fn graphql_library_rules_round_trip_through_the_settings_store() {
    let ctx = TestContext::new().await;
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![SettingDefinitionSeed {
            category: "media".into(),
            scope: "system".into(),
            key_name: scryer_application::LIBRARY_RULES_KEY.into(),
            data_type: "json".into(),
            default_value_json: "{}".into(),
            is_sensitive: false,
            validation_json: None,
        }])
        .await
        .unwrap();

    let instance = json!({});
    let anime = json!({"facet": "ANIME"});
    let defaults = gql(&ctx, READ, json!({"scope": instance})).await;
    assert_no_errors(&defaults);
    assert_eq!(
        defaults["data"]["libraryRules"]["formats"],
        json!({
            "containers": {"values": ["MKV", "MP4"], "source": "DEFAULT"},
            "audioScope": {"value": "PRIMARY", "source": "DEFAULT"},
            "preferredContainer": {"value": "MP4", "source": "DEFAULT"},
        })
    );

    let stale = revision(&ctx, &anime).await;
    let saved = gql(
        &ctx,
        SAVE,
        json!({"input": {
            "scope": instance,
            "expectedRevision": revision(&ctx, &instance).await,
            "formats": {"containers": ["mp4"], "audioScope": "ANY"},
        }}),
    )
    .await;
    assert_no_errors(&saved);
    assert_eq!(
        saved["data"]["setLibraryRules"]["formats"]["containers"],
        json!({"values": ["MP4"], "source": "GLOBAL"})
    );

    let input = |revision: Value, formats: Value| {
        json!({"input": {
            "scope": {"facet": "ANIME"},
            "expectedRevision": revision,
            "formats": formats,
        }})
    };
    let refused = gql(
        &ctx,
        SAVE,
        input(stale, json!({"containers": ["MKV", "MP4"]})),
    )
    .await;
    let current = revision(&ctx, &anime).await;
    let extensions = &refused["errors"][0]["extensions"];
    assert_eq!(extensions["reason"], "LIBRARY_RULES_STALE_REVISION");
    assert_eq!(extensions["currentRevision"], current);

    // An omitted field stays, and null inherits again.
    let facet = gql(
        &ctx,
        SAVE,
        input(
            current,
            json!({"containers": ["MKV", "MP4"], "audioScope": "PRIMARY"}),
        ),
    )
    .await;
    assert_no_errors(&facet);
    let cleared = gql(
        &ctx,
        SAVE,
        input(
            facet["data"]["setLibraryRules"]["revision"].clone(),
            json!({"audioScope": null}),
        ),
    )
    .await;
    assert_no_errors(&cleared);
    assert_eq!(
        cleared["data"]["setLibraryRules"]["formats"],
        json!({
            "containers": {"values": ["MKV", "MP4"], "source": "FACET"},
            "audioScope": {"value": "ANY", "source": "GLOBAL"},
        })
    );

    let external = gql(
        &ctx,
        "{ externalLibraryRules {
            revision
            libraries { facet libraryId formats { containers { values source } } }
            discards { driveId path version }
        } }",
        json!({}),
    )
    .await;
    assert_no_errors(&external);
    let external = &external["data"]["externalLibraryRules"];
    assert_eq!(external["discards"], json!([]));
    let libraries = external["libraries"].as_array().unwrap();
    assert!(!libraries.is_empty());
    for library in libraries {
        let source = if library["facet"] == "ANIME" {
            "FACET"
        } else {
            "GLOBAL"
        };
        assert_eq!(library["formats"]["containers"]["source"], source);
    }
}
