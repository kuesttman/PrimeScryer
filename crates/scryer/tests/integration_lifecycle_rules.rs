#![recursion_limit = "256"]

//! End-to-end coverage for the lifecycle-rule authoring surface: the GraphQL queries and mutations over the authoring service.
//!
//! Everything here is authoring-time. Nothing in this surface schedules
//! evaluation or executes an action, so a rule always persists as disabled and
//! preview persists nothing at all.

// disk-guard: test, example and build-script code may call the filesystem directly.
#![allow(clippy::disallowed_methods)]

mod common;

use async_graphql::Variables;
use common::TestContext;
use scryer_application::{TitleRepository, UserRepository};
use scryer_domain::{Id, MediaFacet, Title, User, UserAuthorization};
use serde_json::{Value, json};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

async fn gql(ctx: &TestContext, query: &str, variables: Value) -> Value {
    let client = ctx.http_client();
    let resp = client
        .post(ctx.graphql_url())
        .json(&json!({ "query": query, "variables": variables }))
        .send()
        .await
        .expect("request should succeed");
    assert_eq!(resp.status(), 200);
    resp.json().await.expect("should be valid JSON")
}

/// Execute against the schema directly so the test can choose the actor.
async fn gql_as(ctx: &TestContext, query: &str, variables: Value, actor: &User) -> Value {
    let request = async_graphql::Request::new(query)
        .variables(Variables::from_json(variables))
        .data(actor.clone());
    let response = ctx.schema.execute(request).await;
    serde_json::to_value(&response).expect("serialize gql response")
}

fn assert_no_errors(body: &Value) {
    assert!(
        body.get("errors").is_none(),
        "unexpected GraphQL errors: {body}"
    );
}

fn error_messages(body: &Value) -> String {
    body["errors"].as_array().map_or_default(|errors| {
        errors
            .iter()
            .filter_map(|error| error["message"].as_str())
            .collect::<Vec<_>>()
            .join("; ")
    })
}

fn assert_error_contains(body: &Value, expected: &str) {
    let messages = error_messages(body);
    assert!(
        !messages.is_empty(),
        "expected GraphQL errors containing {expected:?}: {body}"
    );
    assert!(
        messages.contains(expected),
        "expected GraphQL error containing {expected:?}, got {messages}"
    );
}

/// Deletes every monitored title. The package line is deliberately absent: the
/// server owns it, and the editor never sees it. The source declares both when
/// it acts and what it does.
const MONITORED_SOURCE: &str = "delete_title if {\n\
     \tinput.facts.monitored\n\
     }\n";

/// Unmonitors every monitored title, keeping its files.
const MONITORED_UNMONITOR: &str = "unmonitor if {\n\
     \tinput.facts.monitored\n\
     }\n";

/// Acts on nothing: the facet never equals this sentinel.
const NEVER_SOURCE: &str = "unmonitor if {\n\
     \tinput.subject.facet == \"not-a-facet\"\n\
     }\n";

/// Reads a fact Scryer cannot observe, so every title must be held rather
/// than reported as a no-match. Nothing in the source says so: the server
/// derives the hold from the fact the matcher references, which is exactly the
/// mistake an author can no longer make.
const ACTIVE_DOWNLOADS_SOURCE: &str = "delete_title if {\n\
     \tnot input.facts.active_downloads\n\
     }\n";

/// Compiles, but defines no action, so it could never do anything.
const NO_ACTION_SOURCE: &str = "match if {\n\
     \tinput.facts.monitored\n\
     }\n";

const INVALID_SOURCE: &str = "delete_title if { this is not rego\n";

/// Adds `tag` to every monitored title.
fn add_tag_source(tag: &str) -> String {
    format!("add_tags := [\"{tag}\"] if {{\n\tinput.facts.monitored\n}}\n")
}

/// Removes `tag` from every monitored title.
fn remove_tag_source(tag: &str) -> String {
    format!("remove_tags := [\"{tag}\"] if {{\n\tinput.facts.monitored\n}}\n")
}

const DETAIL_FIELDS: &str = r#"
    ruleSet {
        id
        name
        description
        state
        editedSinceEnabled
        libraryIds
        currentRevisionNumber
        graceDays
        declaredActions { heads destructive qualityProfiles addTags removeTags }
        loadRefusal
        createdAt
        updatedAt
    }
    revision {
        id
        ruleSetId
        revisionNumber
        regoSource
        graceDays
        sourceContentHash
        createdBy
        createdAt
    }
    declaredActions { heads destructive qualityProfiles addTags removeTags }
"#;

/// The stable reason code of the first GraphQL error.
fn error_reason(body: &Value) -> &Value {
    &body["errors"][0]["extensions"]["reason"]
}

fn create_mutation() -> String {
    format!(
        "mutation($input: CreateLifecycleRuleSetInput!) {{
            createLifecycleRuleSet(input: $input) {{{DETAIL_FIELDS}}}
        }}"
    )
}

fn update_source_mutation() -> String {
    format!(
        "mutation($input: UpdateLifecycleRuleSourceInput!) {{
            updateLifecycleRuleSource(input: $input) {{{DETAIL_FIELDS}}}
        }}"
    )
}

fn get_query() -> String {
    format!(
        "query($id: ID!) {{
            lifecycleRuleSet(id: $id) {{{DETAIL_FIELDS}}}
        }}"
    )
}

const LIST_QUERY: &str = r#"query {
    lifecycleRuleSets {
        id
        name
        state
        libraryIds
        currentRevisionNumber
        graceDays
        declaredActions { heads destructive }
        loadRefusal
    }
}"#;

const REVISIONS_QUERY: &str = r#"query($ruleSetId: ID!) {
    lifecycleRuleRevisions(ruleSetId: $ruleSetId) {
        id
        ruleSetId
        revisionNumber
        regoSource
        graceDays
        sourceContentHash
    }
}"#;

const PREVIEW_MUTATION: &str = r#"mutation($input: PreviewLifecycleRuleInput!) {
    previewLifecycleRule(input: $input) {
        ruleSetId
        sourceContentHash
        evaluatedAt
        titles {
            titleId
            titleName
            facet
            libraryId
            outcome
            reasonCodes
            error
            errorCode
            actions { heads }
        }
    }
}"#;

const VALIDATE_MUTATION: &str = r#"mutation($input: ValidateLifecycleRuleInput!) {
    validateLifecycleRule(input: $input) {
        valid
        errors
        diagnostics { code }
        warnings { code }
        declaredActions { heads destructive }
    }
}"#;

/// The per-run maximum the tests give every rule; a rule that deletes must
/// carry one, and this is far above any fixture's title count.
const TEST_MAX_TITLES_PER_RUN: u32 = 100;

/// Create a rule set and return the whole detail payload.
async fn create_rule(ctx: &TestContext, name: &str, rego: &str) -> Value {
    let body = gql(
        ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": name,
                "regoSource": rego,
                "maxTitlesPerRun": TEST_MAX_TITLES_PER_RUN,
            }
        }),
    )
    .await;
    assert_no_errors(&body);
    body["data"]["createLifecycleRuleSet"].clone()
}

fn movie_library_id() -> String {
    scryer_domain::default_library_id_for_facet(&MediaFacet::Movie)
}

async fn seed_title(ctx: &TestContext, id: &str, name: &str, monitored: bool) -> Title {
    let title = Title {
        id: id.to_string(),
        name: name.to_string(),
        facet: MediaFacet::Movie,
        library_id: movie_library_id(),
        monitored,
        tags: vec![],
        canonical_tags: vec![],
        external_ids: vec![],
        root_folder_id: scryer_domain::root_folder_id_for_path("/data/movies"),
        created_by: None,
        created_at: chrono::Utc::now(),
        year: Some(2024),
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        imdb_id: None,
        runtime_minutes: None,
        popularity: None,
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: vec![],
        tagged_aliases: vec![],
        metadata_language: None,
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        automatic_naming: None,
        movie_release_dates: None,
        folder_path: None,
    };
    TitleRepository::create(&ctx.titles, title)
        .await
        .expect("seed title")
}

/// A stored user with no application permissions at all.
async fn create_unprivileged_user(ctx: &TestContext, username: &str) -> User {
    ctx.users
        .create(User {
            id: Id::new().0,
            username: username.to_string(),
            password_hash: None,
            password_change_required: false,
            account_kind: Default::default(),
            authorization: UserAuthorization::default(),
        })
        .await
        .expect("unprivileged user should create")
}

fn outcome_for<'a>(preview: &'a Value, title_id: &str) -> &'a Value {
    preview["titles"]
        .as_array()
        .expect("preview titles")
        .iter()
        .find(|title| title["titleId"] == title_id)
        .unwrap_or_else(|| panic!("preview should cover {title_id}: {preview}"))
}

// ===========================================================================
// 1. Authoring round trip
// ===========================================================================

#[tokio::test]
async fn lifecycle_rule_create_list_and_get_round_trip() {
    let ctx = TestContext::new().await;

    let body = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Stale movies",
                "description": "Movies nobody monitors",
                "regoSource": MONITORED_SOURCE,
                "graceDays": 14,
                "libraryIds": [movie_library_id()],
                "maxTitlesPerRun": TEST_MAX_TITLES_PER_RUN,
            }
        }),
    )
    .await;
    assert_no_errors(&body);

    let detail = &body["data"]["createLifecycleRuleSet"];
    let rule_set = &detail["ruleSet"];
    let id = rule_set["id"].as_str().expect("rule set id").to_string();
    assert_eq!(rule_set["name"], "Stale movies");
    assert_eq!(rule_set["description"], "Movies nobody monitors");
    // Ships dark: nothing evaluates stored rules yet.
    assert_eq!(rule_set["state"], "DISABLED");
    assert_eq!(rule_set["declaredActions"]["destructive"], true);
    assert_eq!(rule_set["editedSinceEnabled"], false);
    assert_eq!(rule_set["libraryIds"], json!([movie_library_id()]));
    assert_eq!(rule_set["currentRevisionNumber"], 1);

    let revision = &detail["revision"];
    assert_eq!(revision["revisionNumber"], 1);
    assert_eq!(revision["ruleSetId"], json!(id));
    assert_eq!(revision["graceDays"], 14);
    assert!(
        revision["sourceContentHash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty())
    );
    let source = revision["regoSource"].as_str().expect("rego source");
    assert!(
        source.contains("input.facts.monitored"),
        "the editor must get its own source back: {source}"
    );
    assert!(
        !source.contains("package ") && !source.contains("import rego.v1"),
        "server-owned boilerplate must be stripped for the editor: {source}"
    );

    // What the rule does is read from its own source.
    assert_eq!(detail["declaredActions"]["heads"], json!(["DELETE_TITLE"]));
    assert_eq!(detail["declaredActions"]["destructive"], true);
    assert_eq!(rule_set["declaredActions"], detail["declaredActions"]);
    assert_eq!(rule_set["loadRefusal"], Value::Null);

    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    let rule_sets = list["data"]["lifecycleRuleSets"]
        .as_array()
        .expect("rule set list");
    assert_eq!(rule_sets.len(), 1);
    assert_eq!(rule_sets[0]["id"], json!(id));
    assert_eq!(rule_sets[0]["currentRevisionNumber"], 1);
    // The list carries what the revision in force does, so rendering a saved
    // rule never costs a second round trip.
    assert_eq!(rule_sets[0]["graceDays"], 14);
    assert_eq!(
        rule_sets[0]["declaredActions"],
        json!({ "heads": ["DELETE_TITLE"], "destructive": true })
    );
    assert_eq!(rule_sets[0]["loadRefusal"], Value::Null);
    assert_eq!(rule_set["graceDays"], 14);

    let fetched = gql(&ctx, &get_query(), json!({ "id": id })).await;
    assert_no_errors(&fetched);
    assert_eq!(fetched["data"]["lifecycleRuleSet"], *detail);

    let missing = gql(&ctx, &get_query(), json!({ "id": "no-such-rule" })).await;
    assert_no_errors(&missing);
    assert_eq!(missing["data"]["lifecycleRuleSet"], Value::Null);
}

#[tokio::test]
async fn lifecycle_rule_declares_several_actions_in_source_order() {
    let ctx = TestContext::new().await;

    let detail = create_rule(
        &ctx,
        "Unmonitor and search",
        "unmonitor if {\n\tinput.facts.monitored\n}\n\n\
         search if {\n\tinput.facts.monitored\n}\n",
    )
    .await;
    assert_eq!(
        detail["declaredActions"]["heads"],
        json!(["UNMONITOR", "SEARCH"])
    );
    assert_eq!(detail["declaredActions"]["destructive"], false);
    assert_eq!(detail["ruleSet"]["state"], "DISABLED");

    let id = detail["ruleSet"]["id"].as_str().expect("rule set id");
    let fetched = gql(&ctx, &get_query(), json!({ "id": id })).await;
    assert_no_errors(&fetched);
    assert_eq!(
        fetched["data"]["lifecycleRuleSet"]["declaredActions"],
        detail["declaredActions"]
    );
}

#[tokio::test]
async fn lifecycle_rule_naming_an_unknown_quality_profile_is_rejected() {
    let ctx = TestContext::new().await;

    let body = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Missing target",
                "regoSource": "set_quality_profile := \"No Such Profile\" if {\n\
                               \tinput.facts.monitored\n\
                               }\n",
            }
        }),
    )
    .await;
    assert_eq!(
        *error_reason(&body),
        json!("LIFECYCLE_QUALITY_PROFILE_NOT_FOUND"),
        "{body}"
    );

    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty(),
        "a rejected action must not persist a rule set"
    );
}

#[tokio::test]
async fn lifecycle_rule_source_update_appends_a_revision() {
    let ctx = TestContext::new().await;

    let created = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().expect("id").to_string();
    let first_hash = created["revision"]["sourceContentHash"]
        .as_str()
        .expect("hash")
        .to_string();

    let updated = gql(
        &ctx,
        &update_source_mutation(),
        json!({
            "input": {
                "id": id,
                "regoSource": NEVER_SOURCE,
                "graceDays": 30,
            }
        }),
    )
    .await;
    assert_no_errors(&updated);

    let detail = &updated["data"]["updateLifecycleRuleSource"];
    assert_eq!(detail["ruleSet"]["currentRevisionNumber"], 2);
    assert_eq!(detail["revision"]["revisionNumber"], 2);
    assert_eq!(detail["revision"]["graceDays"], 30);
    assert_eq!(detail["declaredActions"]["heads"], json!(["UNMONITOR"]));
    assert_ne!(
        detail["revision"]["sourceContentHash"],
        json!(first_hash),
        "a new matcher must hash differently"
    );

    let revisions = gql(&ctx, REVISIONS_QUERY, json!({ "ruleSetId": id })).await;
    assert_no_errors(&revisions);
    let revisions = revisions["data"]["lifecycleRuleRevisions"]
        .as_array()
        .expect("revision list")
        .clone();
    assert_eq!(revisions.len(), 2);
    assert_eq!(revisions[0]["revisionNumber"], 2);
    assert_eq!(revisions[1]["revisionNumber"], 1);
    // Revision one is immutable: it still carries the source it was written
    // with, so a decision recorded against it stays attributable.
    assert_eq!(revisions[1]["sourceContentHash"], json!(first_hash));
    assert!(
        revisions[1]["regoSource"]
            .as_str()
            .expect("stored source")
            .contains("input.facts.monitored")
    );
}

/// Omitting `builderModel` keeps the stored document, `null` clears it, and a
/// value replaces it, for lifecycle and scoring rules alike.
#[tokio::test]
async fn builder_models_are_kept_cleared_and_replaced_through_graphql() {
    let ctx = TestContext::new().await;
    let model = json!({
        "version": 2,
        "family": "lifecycle",
        "join": "ALL",
        "conditions": [],
        "outputs": {"UNMONITOR": true}
    });
    let builder_query = "query($id: ID!) {
        lifecycleRuleSet(id: $id) { revision { revisionNumber } builderModel }
    }";

    let created = gql(
        &ctx,
        &create_mutation(),
        json!({"input": {
            "name": "Built rule",
            "regoSource": MONITORED_UNMONITOR,
            "builderModel": model,
        }}),
    )
    .await;
    assert_no_errors(&created);
    let id = created["data"]["createLifecycleRuleSet"]["ruleSet"]["id"]
        .as_str()
        .expect("id")
        .to_string();
    let read = gql(&ctx, builder_query, json!({"id": id})).await;
    assert_no_errors(&read);
    assert_eq!(read["data"]["lifecycleRuleSet"]["builderModel"], model);

    // Omitted: the new revision keeps the document.
    let kept = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {"id": id, "regoSource": MONITORED_UNMONITOR, "graceDays": 3}}),
    )
    .await;
    assert_no_errors(&kept);
    let read = gql(&ctx, builder_query, json!({"id": id})).await;
    assert_eq!(
        read["data"]["lifecycleRuleSet"]["revision"]["revisionNumber"],
        2
    );
    assert_eq!(read["data"]["lifecycleRuleSet"]["builderModel"], model);

    // Omitted with a changed source: the hand edit drops the document.
    let edited = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {"id": id, "regoSource": NEVER_SOURCE}}),
    )
    .await;
    assert_no_errors(&edited);
    let read = gql(&ctx, builder_query, json!({"id": id})).await;
    assert_eq!(
        read["data"]["lifecycleRuleSet"]["builderModel"],
        Value::Null
    );
    let rebuilt = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {"id": id, "regoSource": MONITORED_UNMONITOR, "builderModel": model}}),
    )
    .await;
    assert_no_errors(&rebuilt);

    // A document for another family is refused with its code.
    let refused = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {
            "id": id,
            "regoSource": MONITORED_UNMONITOR,
            "builderModel": {"version": 2, "family": "scoring"},
        }}),
    )
    .await;
    assert_eq!(error_reason(&refused), "RULE_BUILDER_MODEL_INVALID");

    // Null: cleared.
    let cleared = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {"id": id, "regoSource": MONITORED_UNMONITOR, "builderModel": null}}),
    )
    .await;
    assert_no_errors(&cleared);
    let read = gql(&ctx, builder_query, json!({"id": id})).await;
    assert_eq!(
        read["data"]["lifecycleRuleSet"]["builderModel"],
        Value::Null
    );

    // Scoring: read only by `ruleSet(id)`.
    let scoring_model = json!({
        "version": 2,
        "family": "scoring",
        "join": "ALL",
        "conditions": [],
        "outputs": {}
    });
    let created = gql(
        &ctx,
        "mutation($input: CreateRuleSetInput!) { createRuleSet(input: $input) { id } }",
        json!({"input": {
            "name": "Built scoring rule",
            "regoSource": "score_entry[\"built\"] := 5 if { true }",
            "appliedFacets": ["movie"],
            "builderModel": scoring_model,
        }}),
    )
    .await;
    assert_no_errors(&created);
    let scoring_id = created["data"]["createRuleSet"]["id"]
        .as_str()
        .expect("scoring id")
        .to_string();
    let scoring_query = "query($id: ID!) { ruleSet(id: $id) { name builderModel } }";
    let read = gql(&ctx, scoring_query, json!({"id": scoring_id})).await;
    assert_no_errors(&read);
    assert_eq!(read["data"]["ruleSet"]["builderModel"], scoring_model);

    let renamed = gql(
        &ctx,
        "mutation($input: UpdateRuleSetInput!) { updateRuleSet(input: $input) { id } }",
        json!({"input": {"id": scoring_id, "name": "Renamed scoring rule"}}),
    )
    .await;
    assert_no_errors(&renamed);
    let read = gql(&ctx, scoring_query, json!({"id": scoring_id})).await;
    assert_eq!(read["data"]["ruleSet"]["builderModel"], scoring_model);

    let cleared = gql(
        &ctx,
        "mutation($input: UpdateRuleSetInput!) { updateRuleSet(input: $input) { id } }",
        json!({"input": {"id": scoring_id, "builderModel": null}}),
    )
    .await;
    assert_no_errors(&cleared);
    let read = gql(&ctx, scoring_query, json!({"id": scoring_id})).await;
    assert_eq!(read["data"]["ruleSet"]["builderModel"], Value::Null);
    assert_eq!(read["data"]["ruleSet"]["name"], "Renamed scoring rule");

    // Omitted with a changed source: the document is dropped, the rule kept.
    let rebuilt = gql(
        &ctx,
        "mutation($input: UpdateRuleSetInput!) { updateRuleSet(input: $input) { id } }",
        json!({"input": {"id": scoring_id, "builderModel": scoring_model}}),
    )
    .await;
    assert_no_errors(&rebuilt);
    let edited = gql(
        &ctx,
        "mutation($input: UpdateRuleSetInput!) { updateRuleSet(input: $input) { id } }",
        json!({"input": {"id": scoring_id, "regoSource": "score_entry[\"built\"] := 7 if { true }"}}),
    )
    .await;
    assert_no_errors(&edited);
    let read = gql(&ctx, scoring_query, json!({"id": scoring_id})).await;
    assert_eq!(read["data"]["ruleSet"]["builderModel"], Value::Null);
    assert_eq!(read["data"]["ruleSet"]["name"], "Renamed scoring rule");
}

#[tokio::test]
async fn lifecycle_rule_metadata_update_does_not_create_a_revision() {
    let ctx = TestContext::new().await;
    let library_ids = vec![
        movie_library_id(),
        scryer_domain::default_library_id_for_facet(&MediaFacet::Series),
    ];

    let created = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().expect("id").to_string();

    let renamed = gql(
        &ctx,
        r#"mutation($input: UpdateLifecycleRuleMetadataInput!) {
            updateLifecycleRuleMetadata(input: $input) {
                id
                name
                description
                libraryIds
                currentRevisionNumber
                graceDays
                declaredActions { heads }
            }
        }"#,
        json!({
            "input": {
                "id": id,
                "name": "Renamed",
                "description": "Now scoped",
                "libraryIds": library_ids,
            }
        }),
    )
    .await;
    assert_no_errors(&renamed);

    let rule_set = &renamed["data"]["updateLifecycleRuleMetadata"];
    assert_eq!(rule_set["name"], "Renamed");
    assert_eq!(rule_set["description"], "Now scoped");
    assert_eq!(rule_set["libraryIds"], json!(library_ids));
    assert_eq!(rule_set["currentRevisionNumber"], 1);
    // Renaming leaves the source alone, so the actions it declares are
    // unchanged and still reported on the rule set itself.
    assert_eq!(rule_set["graceDays"], 0);
    assert_eq!(
        rule_set["declaredActions"]["heads"],
        json!(["DELETE_TITLE"])
    );

    let revisions = gql(&ctx, REVISIONS_QUERY, json!({ "ruleSetId": id })).await;
    assert_no_errors(&revisions);
    assert_eq!(
        revisions["data"]["lifecycleRuleRevisions"]
            .as_array()
            .expect("revision list")
            .len(),
        1,
        "renaming a rule must not touch its matcher history"
    );
}

// ===========================================================================
// 2. Validation
// ===========================================================================

#[tokio::test]
async fn lifecycle_rule_validation_reports_errors_without_persisting() {
    let ctx = TestContext::new().await;

    let invalid = gql(
        &ctx,
        VALIDATE_MUTATION,
        json!({ "input": { "regoSource": INVALID_SOURCE } }),
    )
    .await;
    assert_no_errors(&invalid);
    let result = &invalid["data"]["validateLifecycleRule"];
    assert_eq!(result["valid"], false);
    assert!(
        !result["errors"]
            .as_array()
            .expect("validation errors")
            .is_empty(),
        "an invalid matcher must say why: {result}"
    );

    let valid = gql(
        &ctx,
        VALIDATE_MUTATION,
        json!({ "input": { "regoSource": MONITORED_SOURCE } }),
    )
    .await;
    assert_no_errors(&valid);
    assert_eq!(valid["data"]["validateLifecycleRule"]["valid"], true);
    assert_eq!(valid["data"]["validateLifecycleRule"]["errors"], json!([]));
    // Validation reports what the source would do before it is saved.
    assert_eq!(
        valid["data"]["validateLifecycleRule"]["declaredActions"],
        json!({ "heads": ["DELETE_TITLE"], "destructive": true })
    );

    // A source that defines no action could never do anything.
    let no_action = gql(
        &ctx,
        VALIDATE_MUTATION,
        json!({ "input": { "regoSource": NO_ACTION_SOURCE } }),
    )
    .await;
    assert_no_errors(&no_action);
    let result = &no_action["data"]["validateLifecycleRule"];
    assert_eq!(result["valid"], false);
    assert_eq!(
        result["diagnostics"],
        json!([{ "code": "RULE_ACTION_REQUIRED" }])
    );

    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty(),
        "validation must never persist a rule set"
    );
}

#[tokio::test]
async fn lifecycle_rule_creation_rejects_a_source_that_does_not_compile() {
    let ctx = TestContext::new().await;

    let body = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Broken",
                "regoSource": INVALID_SOURCE,
            }
        }),
    )
    .await;
    assert_error_contains(&body, "validation:");

    let no_action = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Does nothing",
                "regoSource": NO_ACTION_SOURCE,
            }
        }),
    )
    .await;
    assert!(no_action.get("errors").is_some(), "{no_action}");
    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty(),
        "a source without an action must not persist a rule set"
    );
}

// ===========================================================================
// 3. Preview
// ===========================================================================

#[tokio::test]
async fn lifecycle_rule_preview_separates_match_from_no_match() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-monitored", "Monitored Movie", true).await;
    seed_title(&ctx, "title-unmonitored", "Unmonitored Movie", false).await;

    let body = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": MONITORED_SOURCE,
                "titleIds": ["title-monitored", "title-unmonitored"],
            }
        }),
    )
    .await;
    assert_no_errors(&body);

    let preview = &body["data"]["previewLifecycleRule"];
    assert!(
        preview["sourceContentHash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty())
    );
    assert!(preview["evaluatedAt"].is_string());
    assert_eq!(preview["titles"].as_array().expect("titles").len(), 2);

    let matched = outcome_for(preview, "title-monitored");
    assert_eq!(matched["outcome"], "MATCH");
    assert_eq!(matched["error"], Value::Null);
    assert_eq!(matched["errorCode"], Value::Null);
    assert_eq!(matched["actions"]["heads"], json!(["DELETE_TITLE"]));
    assert_eq!(matched["titleName"], "Monitored Movie");
    assert_eq!(matched["facet"], "movie");
    assert_eq!(matched["libraryId"], json!(movie_library_id()));

    let unmatched = outcome_for(preview, "title-unmonitored");
    assert_eq!(unmatched["outcome"], "NO_MATCH");
    assert_eq!(unmatched["error"], Value::Null);
    assert_eq!(unmatched["actions"], Value::Null);

    // Preview answers "what would this match", never "what happened".
    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty()
    );
}

const FILE_TAG_SOURCE: &str = r#"mark_file_tags contains {
    "file_id": file.id, "tag_code": "LOW_QUALITY",
    "measure": "video_height", "threshold": "720",
} if { some file in input.facts.files }"#;

async fn seed_low_file(ctx: &TestContext, title: &str, file: &str) {
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status, video_height)
         VALUES (?, ?, ?, 1, '2026-01-01T00:00:00Z', 'scanned', 719)",
    )
    .bind(file)
    .bind(title)
    .bind(format!("/synthetic/{file}.mkv"))
    .execute(&ctx.db.pool)
    .await
    .unwrap();
}

async fn seed_file_tag_walk_pages(ctx: &TestContext) {
    seed_title(ctx, "aa-first", "Synthetic First", true).await;
    seed_title(ctx, "zz-last", "Synthetic Last", true).await;
    sqlx::query(
        "WITH RECURSIVE fixtures(n) AS (VALUES (1) UNION ALL SELECT n + 1 FROM fixtures WHERE n < 200)
         INSERT INTO titles (id, name, facet, library_id, root_folder_id, created_at)
         SELECT printf('page-fixture-%03d', n), 'Synthetic Page', facet, library_id,
                root_folder_id, created_at
         FROM fixtures CROSS JOIN titles WHERE titles.id = 'aa-first'",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
}

async fn link_file_tag_episode(ctx: &TestContext, title: &str, file: &str, episode: &str) {
    sqlx::query("UPDATE titles SET facet = 'series', library_id = ? WHERE id = ?")
        .bind(scryer_domain::default_library_id_for_facet(
            &MediaFacet::Series,
        ))
        .bind(title)
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
         VALUES (?, ?, 'standard', 1, 1, '2026-01-01T00:00:00Z')",
    )
    .bind(episode)
    .bind(title)
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO file_episode_map (file_id, episode_id) VALUES (?, ?)")
        .bind(file)
        .bind(episode)
        .execute(&ctx.db.pool)
        .await
        .unwrap();
}

async fn file_tag_walk_cursor(ctx: &TestContext, rule: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT cursor FROM ps_file_tag_rule_work WHERE rule_id = ? AND facet = 'evaluation'",
    )
    .bind(rule)
    .fetch_optional(&ctx.db.pool)
    .await
    .unwrap()
}

async fn unreached_file_tag_ids(ctx: &TestContext, rule: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT file_id FROM ps_file_tag_rule_unreached WHERE rule_id = ? ORDER BY file_id",
    )
    .bind(rule)
    .fetch_all(&ctx.db.pool)
    .await
    .unwrap()
}

async fn rule_file_tags(ctx: &TestContext, rule: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT file_id, tag_id FROM ps_file_tag_assignments WHERE rule_id = ? ORDER BY file_id, tag_id",
    )
    .bind(rule)
    .fetch_all(&ctx.db.pool)
    .await
    .unwrap()
}

async fn run_file_tag_withdrawal(ctx: &TestContext) {
    ctx.app
        .run_scheduled_job_now(
            scryer_application::JobKey::LifecycleRuleEvaluation,
            scryer_application::JobTriggerSource::ScheduledInterval,
        )
        .await
        .unwrap();
}

async fn fire_file_tag_rule(ctx: &TestContext, rule: &str) -> String {
    tokio::time::timeout(common::WAIT_UNTIL_TIMEOUT, async {
        let watermark: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(rowid), 0) FROM lifecycle_evaluation_runs WHERE rule_set_id = ?",
        )
        .bind(rule)
        .fetch_one(&ctx.db.pool)
        .await
        .unwrap();
        let fire = gql(ctx, RUN_HANDLER_MUTATION, json!({"ruleSetId": rule})).await;
        assert_no_errors(&fire);
        assert_eq!(
            fire["data"]["runLifecycleActionHandlerNow"]["started"], true,
            "{fire}"
        );
        loop {
            let status: Option<String> = sqlx::query_scalar(
                "SELECT status FROM lifecycle_evaluation_runs
                 WHERE rule_set_id = ? AND rowid > ? ORDER BY rowid LIMIT 1",
            )
            .bind(rule)
            .bind(watermark)
            .fetch_optional(&ctx.db.pool)
            .await
            .unwrap();
            if let Some(status) = status.filter(|status| status != "running")
                && ctx
                    .lifecycle_scheduler
                    .begin_lifecycle_rule_fire(rule)
                    .is_some()
            {
                return status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the requested rule fire finished")
}

#[tokio::test]
async fn lifecycle_file_tag_and_unmonitor_execute_in_the_same_fire() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "mixed-title", "Synthetic Movie", true).await;
    seed_low_file(&ctx, "mixed-title", "mixed-file").await;
    let source = format!("{FILE_TAG_SOURCE}\n{MONITORED_UNMONITOR}");
    let created = create_rule(&ctx, "Tag and unmonitor", &source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;

    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await.len(), 1);
    let result = gql(
        &ctx,
        &candidates_query(),
        json!({"ruleSetId": id, "states": ["SUCCEEDED"]}),
    )
    .await;
    assert_no_errors(&result);
    assert_eq!(
        result["data"]["lifecycleCandidates"][0]["stateReason"],
        "action_succeeded"
    );
    assert!(
        !ctx.titles
            .get_by_id("mixed-title")
            .await
            .unwrap()
            .unwrap()
            .monitored
    );
}

#[tokio::test]
async fn lifecycle_codec_tags_list_both_reasons_until_analyzed_replacement() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "codec-film", "Synthetic Movie", true).await;
    seed_low_file(&ctx, "codec-film", "codec-file").await;
    sqlx::query(
        "UPDATE media_files SET video_codec = 'VP9', audio_codec = 'dts', container_format = 'mp4'
         WHERE id = 'codec-file'",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let source = r#"mark_file_tags contains {
        "file_id": file.id, "tag_code": "UNSUPPORTED_VIDEO_CODEC",
        "measure": "video_codec_allowlist", "threshold": "H.264,H.265",
    } if { input.subject.facet == "movie"; some file in input.facts.files }
    mark_file_tags contains {
        "file_id": file.id, "tag_code": "UNSUPPORTED_AUDIO_CODEC",
        "measure": "audio_codec_allowlist", "threshold": "PRIMARY:AAC,AC3,EAC3,FLAC,MP3,OPUS",
    } if { input.subject.facet == "movie"; some file in input.facts.files }"#;
    let created = create_rule(&ctx, "Codec checks", source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let marks = rule_file_tags(&ctx, id).await;
    assert_eq!(
        marks,
        [
            (
                "codec-file".to_owned(),
                "system:unsupported_audio_codec".to_owned()
            ),
            (
                "codec-file".to_owned(),
                "system:unsupported_video_codec".to_owned()
            ),
        ]
    );
    let query = "{ missingLibraryImprovements { items { id reasons { reason } } } }";
    let before = gql(&ctx, query, json!({})).await;
    assert_no_errors(&before);
    assert_eq!(
        before["data"]["missingLibraryImprovements"]["items"],
        json!([{"id":"codec-film","reasons":[{"reason":"UNSUPPORTED_VIDEO_CODEC"},{"reason":"UNSUPPORTED_AUDIO_CODEC"}]}])
    );
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, role, scan_status,
                                  video_height, video_codec, audio_codec, container_format)
         VALUES ('alternative', 'codec-film', '/synthetic/copy.mkv', 2, '2026-01-01T00:00:00Z',
                 'additional', 'scanned', 719, 'HEVC', 'ddp', 'matroska')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let after = gql(&ctx, query, json!({})).await;
    assert_no_errors(&after);
    assert_eq!(
        after["data"]["missingLibraryImprovements"]["items"],
        json!([])
    );
    assert_eq!(rule_file_tags(&ctx, id).await, marks);
}

#[tokio::test]
async fn lifecycle_legacy_container_lists_the_analyzed_file_until_an_upgrade_is_present() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "legacy-film", "Synthetic Movie", true).await;
    // The fixture path ends in .mkv even though the analyzer found AVI.
    seed_low_file(&ctx, "legacy-film", "legacy-file").await;
    sqlx::query("UPDATE media_files SET container_format = 'avi' WHERE id = 'legacy-file'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    let source = r#"mark_file_tags contains {
        "file_id": file.id, "tag_code": "LEGACY_CONTAINER",
        "measure": "container_allowlist", "threshold": "MKV,MP4,M4V,WEBM",
    } if { input.subject.facet == "movie"; some file in input.facts.files }"#;
    let created = create_rule(&ctx, "Legacy format", source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let marks = rule_file_tags(&ctx, id).await;
    assert_eq!(
        marks,
        [(
            "legacy-file".to_owned(),
            "system:legacy_container".to_owned()
        )]
    );

    let query = "{ missingLibraryImprovements(reason: LEGACY_CONTAINER) {
        items { id reasons { reason } }
    }}";
    let before = gql(&ctx, query, json!({})).await;
    assert_no_errors(&before);
    assert_eq!(
        before["data"]["missingLibraryImprovements"]["items"],
        json!([{"id":"legacy-film","reasons":[{"reason":"LEGACY_CONTAINER"}]}])
    );
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, role,
                                  scan_status, video_height, video_codec, container_format)
         VALUES ('alternative', 'legacy-film', '/synthetic/copy.webm', 2, '2026-01-01T00:00:00Z',
                 'additional', 'scanned', 720, 'vp9', 'webm')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let after = gql(&ctx, query, json!({})).await;
    assert_no_errors(&after);
    assert_eq!(
        after["data"]["missingLibraryImprovements"]["items"],
        json!([])
    );
    assert_eq!(rule_file_tags(&ctx, id).await, marks);
}

/// The three format checks for movies, with the lists given.
fn format_check_source(containers: &str, video_codecs: &str, audio_codecs: &str) -> String {
    [
        ("LEGACY_CONTAINER", "container_allowlist", containers),
        (
            "UNSUPPORTED_VIDEO_CODEC",
            "video_codec_allowlist",
            video_codecs,
        ),
        (
            "UNSUPPORTED_AUDIO_CODEC",
            "audio_codec_allowlist",
            audio_codecs,
        ),
    ]
    .map(|(code, measure, threshold)| {
        format!(
            r#"mark_file_tags contains {{
                "file_id": file.id, "tag_code": "{code}",
                "measure": "{measure}", "threshold": "{threshold}",
            }} if {{ input.subject.facet == "movie"; some file in input.facts.files }}"#
        )
    })
    .join("\n")
}

fn library_rules_format_source() -> String {
    format_check_source("LIBRARY_RULES", "LIBRARY_RULES", "LIBRARY_RULES")
}

/// Create a rule and let it write tags.
async fn enabled_rule(ctx: &TestContext, name: &str, source: &str) -> String {
    let created = create_rule(ctx, name, source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap().to_owned();
    observe_rule_with_gates(ctx, &id).await;
    set_rule_state(ctx, &id, "ENABLED", Value::Null).await;
    id
}

/// What a rule recorded on each file: the tag, the measure, what it read and
/// the list it compared with.
async fn rule_file_tag_evidence(ctx: &TestContext, rule: &str) -> Vec<[String; 5]> {
    sqlx::query_as::<_, (String, String, String, String, String)>(
        "SELECT file_id, tag_id, measure, measured_value, threshold
         FROM ps_file_tag_assignments WHERE rule_id = ? ORDER BY file_id, tag_id",
    )
    .bind(rule)
    .fetch_all(&ctx.db.pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(file, tag, measure, value, threshold)| [file, tag, measure, value, threshold])
    .collect()
}

async fn seed_format_file(
    ctx: &TestContext,
    title: &str,
    file: &str,
    [container, video, audio]: [&str; 3],
) {
    seed_low_file(ctx, title, file).await;
    sqlx::query(
        "UPDATE media_files SET container_format = ?, video_codec = ?, audio_codec = ? WHERE id = ?",
    )
    .bind(container)
    .bind(video)
    .bind(audio)
    .bind(file)
    .execute(&ctx.db.pool)
    .await
    .unwrap();
}

/// Save the instance's library rules the way an operator does.
async fn save_library_formats(ctx: &TestContext, formats: Value) {
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![
            scryer_infrastructure_sql::types::SettingDefinitionSeed {
                category: "media".into(),
                scope: "system".into(),
                key_name: scryer_application::LIBRARY_RULES_KEY.into(),
                data_type: "json".into(),
                default_value_json: "{}".into(),
                is_sensitive: false,
                validation_json: None,
            },
        ])
        .await
        .unwrap();
    let read = gql(ctx, "{ libraryRules(scope: {}) { revision } }", json!({})).await;
    assert_no_errors(&read);
    let saved = gql(
        ctx,
        "mutation Save($input: SetLibraryRulesInput!) { setLibraryRules(input: $input) { revision } }",
        json!({"input": {
            "scope": {},
            "expectedRevision": read["data"]["libraryRules"]["revision"],
            "formats": formats,
        }}),
    )
    .await;
    assert_no_errors(&saved);
}

fn mkv_only() -> Value {
    json!({"containers": ["MKV"], "preferredContainer": "MKV", "tieContainer": "MKV"})
}

#[tokio::test]
async fn lifecycle_format_tags_read_the_library_rules_at_the_next_evaluation() {
    let ctx = TestContext::new().await;
    for (title, file, formats) in [
        ("mkv-film", "mkv-file", ["matroska", "h264", "aac"]),
        ("mp4-film", "mp4-file", ["mp4", "hevc", "ddp"]),
        ("old-film", "old-file", ["avi", "mpeg4", "dts"]),
    ] {
        seed_title(&ctx, title, "Synthetic Movie", true).await;
        seed_format_file(&ctx, title, file, formats).await;
    }
    let following = enabled_rule(&ctx, "Library rules", &library_rules_format_source()).await;
    let own = enabled_rule(
        &ctx,
        "Own lists",
        &format_check_source(
            "MKV,MP4",
            "H.264,H.265",
            "PRIMARY:AAC,AC3,EAC3,FLAC,MP3,OPUS",
        ),
    )
    .await;

    // Nothing saved: the same tags with the same evidence as the lists the
    // templates used to spell out.
    assert_eq!(fire_file_tag_rule(&ctx, &following).await, "succeeded");
    assert_eq!(fire_file_tag_rule(&ctx, &own).await, "succeeded");
    let before = rule_file_tag_evidence(&ctx, &following).await;
    assert_eq!(before, rule_file_tag_evidence(&ctx, &own).await);
    assert_eq!(before.len(), 3);
    assert!(before.iter().all(|[file, ..]| file == "old-file"));

    // Saving stores the rules and evaluates nothing.
    let evaluations = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM lifecycle_evaluation_runs")
            .fetch_one(&ctx.db.pool)
            .await
            .unwrap()
    };
    let ran = evaluations().await;
    save_library_formats(&ctx, mkv_only()).await;
    assert_eq!(evaluations().await, ran);
    assert_eq!(rule_file_tag_evidence(&ctx, &following).await, before);

    let preview = preview_file_tags(
        &ctx,
        json!({"ruleSetId": following, "titleIds": ["mp4-film"]}),
    )
    .await;
    let container = preview["fileTags"][0]["tags"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tag| tag["definition"]["code"] == "LEGACY_CONTAINER")
        .unwrap();
    assert_eq!(container["status"], "MARKED");
    assert_eq!(
        container["evidence"],
        json!([{"measure": "container_allowlist", "measuredValue": "MP4", "threshold": "MKV"}])
    );

    assert_eq!(fire_file_tag_rule(&ctx, &following).await, "succeeded");
    assert_eq!(fire_file_tag_rule(&ctx, &own).await, "succeeded");
    let after = rule_file_tag_evidence(&ctx, &following).await;
    let containers: Vec<_> = after
        .iter()
        .filter(|[_, tag, ..]| tag == "system:legacy_container")
        .map(|[file, _, _, value, threshold]| [file.as_str(), value, threshold])
        .collect();
    assert_eq!(
        containers,
        [["mp4-file", "MP4", "MKV"], ["old-file", "AVI", "MKV"]]
    );
    assert_eq!(after.len(), 4);
    assert_eq!(
        rule_file_tag_evidence(&ctx, &own).await,
        before,
        "a rule with lists of its own ignores the library rules"
    );

    // A stored value nobody can read is not taken for the built-in lists.
    sqlx::query(
        "UPDATE settings_values SET value_json = '1' WHERE setting_definition_id IN
            (SELECT id FROM settings_definitions WHERE key_name = ?)",
    )
    .bind(scryer_application::LIBRARY_RULES_KEY)
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    ctx.settings_store.invalidate_cache();
    assert_eq!(fire_file_tag_rule(&ctx, &following).await, "failed");
    assert_eq!(rule_file_tag_evidence(&ctx, &following).await, after);
    assert_eq!(fire_file_tag_rule(&ctx, &own).await, "succeeded");
}

#[tokio::test]
async fn lifecycle_manual_format_tags_are_improved_by_what_the_library_accepts() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "manual-film", "Synthetic Movie", true).await;
    seed_format_file(&ctx, "manual-film", "manual-file", ["avi", "h264", "aac"]).await;
    seed_format_file(&ctx, "manual-film", "mp4-copy", ["mp4", "h264", "aac"]).await;
    sqlx::query(
        "INSERT INTO ps_file_tag_assignments (file_id, tag_id, rule_id, assigned_at)
         VALUES ('manual-file', 'system:legacy_container', '', '2026-01-01T00:00:00.000Z')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let improvements = || async {
        let body = gql(
            &ctx,
            "{ missingLibraryImprovements { items { id reasons { reason } } }
               missingLibraryImprovementTotal { count } }",
            json!({}),
        )
        .await;
        assert_no_errors(&body);
        body["data"].clone()
    };
    let none = json!({
        "missingLibraryImprovements": {"items": []},
        "missingLibraryImprovementTotal": {"count": 0},
    });
    assert_eq!(improvements().await, none);
    save_library_formats(&ctx, mkv_only()).await;
    assert_eq!(
        improvements().await,
        json!({
            "missingLibraryImprovements": {"items": [
                {"id": "manual-film", "reasons": [{"reason": "LEGACY_CONTAINER"}]},
            ]},
            "missingLibraryImprovementTotal": {"count": 1},
        })
    );
}

#[tokio::test]
async fn lifecycle_format_tag_walk_restarts_when_the_library_rules_change() {
    let ctx = TestContext::new().await;
    seed_file_tag_walk_pages(&ctx).await;
    seed_format_file(&ctx, "aa-first", "early-file", ["avi", "h264", "aac"]).await;
    seed_format_file(&ctx, "aa-first", "first-file", ["mp4", "h264", "aac"]).await;
    seed_format_file(&ctx, "zz-last", "last-file", ["avi", "h264", "aac"]).await;
    let id = enabled_rule(&ctx, "Library rules", &library_rules_format_source()).await;
    sqlx::query(
        "CREATE TRIGGER fail_last_tag BEFORE INSERT ON ps_file_tag_assignments
         WHEN NEW.file_id = 'last-file' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, &id).await, "failed");
    assert!(file_tag_walk_cursor(&ctx, &id).await.is_some());
    assert_eq!(rule_file_tags(&ctx, &id).await.len(), 1);
    sqlx::query("DROP TRIGGER fail_last_tag")
        .execute(&ctx.db.pool)
        .await
        .unwrap();

    // The first page was judged by the old lists, so the walk starts over.
    save_library_formats(&ctx, mkv_only()).await;
    assert_eq!(fire_file_tag_rule(&ctx, &id).await, "succeeded");
    let marked: Vec<_> = rule_file_tags(&ctx, &id)
        .await
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    assert_eq!(marked, ["early-file", "first-file", "last-file"]);
}

#[tokio::test]
async fn lifecycle_file_tag_without_published_analysis_holds_then_clears() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "analysis-title", "Synthetic Movie", true).await;
    seed_low_file(&ctx, "analysis-title", "analysis-file").await;
    let source = FILE_TAG_SOURCE.replace(
        "some file in input.facts.files",
        "some file in input.facts.files; file.video_height < 720",
    );
    let created = create_rule(&ctx, "Tag when low", &source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let tags = rule_file_tags(&ctx, id).await;
    assert_eq!(tags.len(), 1);

    sqlx::query("UPDATE media_files SET scan_status = 'pending', video_height = NULL WHERE id = 'analysis-file'")
        .execute(&ctx.db.pool).await.unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await, tags);

    sqlx::query("UPDATE media_files SET scan_status = 'scanned', video_height = 1080 WHERE id = 'analysis-file'")
        .execute(&ctx.db.pool).await.unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert!(rule_file_tags(&ctx, id).await.is_empty());
}

#[tokio::test]
async fn lifecycle_file_tag_edit_scope_move_and_exclusion_withdraw_marks() {
    let ctx = TestContext::new().await;
    sqlx::query(
        "INSERT INTO libraries (id, facet, name, slug, created_at, updated_at)
         VALUES ('extra-movies', 'movie', 'Extra Movies', 'extra-movies', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
    ).execute(&ctx.db.pool).await.unwrap();
    for title in ["keep", "will-move", "outside"] {
        seed_title(&ctx, title, "Synthetic Movie", true).await;
        seed_low_file(&ctx, title, &format!("{title}-file")).await;
    }
    sqlx::raw_sql(
        "UPDATE titles SET library_id = NULL WHERE id = 'keep';
         UPDATE titles SET library_id = 'extra-movies' WHERE id = 'outside';",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();

    let created = create_rule(&ctx, "Retag and scope", FILE_TAG_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    fire_file_tag_rule(&ctx, id).await;
    assert_eq!(rule_file_tags(&ctx, id).await.len(), 3);

    let edit = gql(&ctx, &update_source_mutation(), json!({
        "input": {"id": id, "regoSource": FILE_TAG_SOURCE.replace("LOW_QUALITY", "NONSTANDARD_CODEC")},
    })).await;
    assert_no_errors(&edit);
    run_file_tag_withdrawal(&ctx).await;
    assert!(
        rule_file_tags(&ctx, id).await.is_empty(),
        "the edit retires the old code"
    );
    fire_file_tag_rule(&ctx, id).await;
    let tagged = rule_file_tags(&ctx, id).await;
    assert_eq!(tagged.len(), 3);
    assert!(
        tagged
            .iter()
            .all(|(_, tag)| tag == "system:nonstandard_codec")
    );

    let scope = gql(&ctx,
        "mutation($input: UpdateLifecycleRuleMetadataInput!) { updateLifecycleRuleMetadata(input: $input) { id } }",
        json!({"input": {"id": id, "name": "Scoped", "libraryIds": [movie_library_id()]}}),
    ).await;
    assert_no_errors(&scope);
    run_file_tag_withdrawal(&ctx).await;
    assert_eq!(
        rule_file_tags(&ctx, id).await,
        vec![tagged[0].clone(), tagged[2].clone()]
    );

    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    sqlx::query("UPDATE titles SET library_id = 'extra-movies' WHERE id = 'will-move'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    fire_file_tag_rule(&ctx, id).await;
    assert_eq!(rule_file_tags(&ctx, id).await, vec![tagged[0].clone()]);

    let excluded = gql(
        &ctx,
        &exclude_mutation(),
        json!({"input": {"ruleSetId": id, "titleId": "keep", "reason": "Fixture exclusion"}}),
    )
    .await;
    assert_no_errors(&excluded);
    fire_file_tag_rule(&ctx, id).await;
    assert!(rule_file_tags(&ctx, id).await.is_empty());
}

#[tokio::test]
async fn lifecycle_file_tag_walk_resumes_and_holds_unreached_marks_on_page_failure() {
    let ctx = TestContext::new().await;
    seed_file_tag_walk_pages(&ctx).await;
    seed_title(&ctx, "ab-show", "Synthetic Show", true).await;
    seed_low_file(&ctx, "aa-first", "first-file").await;
    seed_low_file(&ctx, "ab-show", "show-file").await;
    link_file_tag_episode(&ctx, "aa-first", "first-file", "first-episode").await;
    link_file_tag_episode(&ctx, "ab-show", "show-file", "show-episode").await;
    let source = FILE_TAG_SOURCE
        .replace("mark_file_tags contains", "mark_file_tags_episode contains")
        .replace("input.facts.files", "input.episode.facts.files");
    let created = create_rule(&ctx, "Resumable tags", &source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let first = rule_file_tags(&ctx, id).await;
    assert_eq!(first.len(), 2);
    let excluded = gql(
        &ctx,
        &exclude_mutation(),
        json!({"input": {"ruleSetId": id, "titleId": "aa-first", "reason": "Fixture exclusion"}}),
    )
    .await;
    assert_no_errors(&excluded);
    seed_low_file(&ctx, "zz-last", "last-file").await;
    link_file_tag_episode(&ctx, "zz-last", "last-file", "last-episode").await;
    sqlx::query("DELETE FROM file_episode_map WHERE file_id = 'show-file'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_last_tag BEFORE INSERT ON ps_file_tag_assignments
         WHEN NEW.file_id = 'last-file' BEGIN SELECT RAISE(ABORT, 'fixture failure'); END",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "failed");
    assert_eq!(
        rule_file_tags(&ctx, id).await,
        first,
        "a failed page cannot retire an absent mark"
    );
    let cursor = file_tag_walk_cursor(&ctx, id).await.unwrap();
    assert!(cursor.ends_with("|page-fixture-198"), "{cursor}");
    assert_eq!(
        unreached_file_tag_ids(&ctx, id).await,
        ["first-file", "show-file"]
    );

    sqlx::query("DROP TRIGGER fail_last_tag")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO file_episode_map (file_id, episode_id) VALUES ('show-file', 'show-episode')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    seed_title(&ctx, "aa-new", "Synthetic New", true).await;
    seed_low_file(&ctx, "aa-new", "new-file").await;
    link_file_tag_episode(&ctx, "aa-new", "new-file", "new-episode").await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let marked_files =
        |tags: Vec<(String, String)>| tags.into_iter().map(|(file, _)| file).collect::<Vec<_>>();
    assert_eq!(
        marked_files(rule_file_tags(&ctx, id).await),
        ["first-file", "last-file", "show-file"]
    );
    assert_eq!(file_tag_walk_cursor(&ctx, id).await, None);
    assert!(unreached_file_tag_ids(&ctx, id).await.is_empty());
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(
        marked_files(rule_file_tags(&ctx, id).await),
        ["last-file", "new-file", "show-file"]
    );
}

#[tokio::test]
async fn lifecycle_file_tag_walk_restarts_after_a_permanent_subject_error() {
    let ctx = TestContext::new().await;
    seed_file_tag_walk_pages(&ctx).await;
    let source = format!(
        r#"{FILE_TAG_SOURCE}
        mark_file_tags contains {{
            "file_id": "outside-subject", "tag_code": "LOW_QUALITY",
            "measure": "video_height", "threshold": "720",
        }} if {{ input.subject.title_id == "zz-last" }}"#
    );
    let created = create_rule(&ctx, "Permanent subject error", &source).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    seed_low_file(&ctx, "aa-first", "corrected-file").await;

    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let first_cursor = file_tag_walk_cursor(&ctx, id).await;
    assert_eq!(rule_file_tags(&ctx, id).await.len(), 1);
    seed_low_file(&ctx, "aa-first", "new-file").await;
    sqlx::query("UPDATE media_files SET video_height = 1080 WHERE id = 'corrected-file'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();

    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(
        rule_file_tags(&ctx, id).await,
        [("new-file".to_owned(), "system:low_quality".to_owned())]
    );
    let errors: Vec<i64> = sqlx::query_scalar(
        "SELECT error_count FROM lifecycle_evaluation_runs WHERE rule_set_id = ? ORDER BY rowid",
    )
    .bind(id)
    .fetch_all(&ctx.db.pool)
    .await
    .unwrap();
    assert_eq!(errors, [1, 1]);
    assert_eq!(first_cursor, None);
    assert_eq!(file_tag_walk_cursor(&ctx, id).await, None);
    assert!(unreached_file_tag_ids(&ctx, id).await.is_empty());
}

#[tokio::test]
async fn lifecycle_file_tag_walk_rejects_page_and_cursor_from_a_superseded_revision() {
    let ctx = TestContext::new().await;
    seed_file_tag_walk_pages(&ctx).await;
    seed_low_file(&ctx, "zz-last", "last-kept").await;
    let created = create_rule(&ctx, "Revision changes between pages", FILE_TAG_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");

    seed_low_file(&ctx, "aa-first", "first-page-change").await;
    seed_low_file(&ctx, "zz-last", "last-new").await;
    sqlx::query("UPDATE media_files SET video_height = 1080 WHERE id = 'last-kept'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO lifecycle_rule_revisions
            (id, rule_set_id, revision_number, rego_source, declared_actions_json,
             grace_days, source_content_hash)
         SELECT 'next-tag-revision', rule_set_id, 2, rego_source, declared_actions_json,
                grace_days, source_content_hash
         FROM lifecycle_rule_revisions WHERE rule_set_id = ? AND revision_number = 1",
    )
    .bind(id)
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    // Commit the fixture edit with page one so page two sees the new revision.
    // This bypasses the service's cursor reset to exercise its revision prefix.
    sqlx::query(
        "CREATE TRIGGER change_rule_after_first_page AFTER INSERT ON ps_file_tag_assignments
         WHEN NEW.file_id = 'first-page-change' BEGIN
             UPDATE lifecycle_rule_sets SET current_revision_number = 2 WHERE id = NEW.rule_id;
         END",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();

    let marked_file = |file: &str| (file.to_owned(), "system:low_quality".to_owned());
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(
        rule_file_tags(&ctx, id).await,
        [marked_file("first-page-change"), marked_file("last-kept")]
    );
    assert!(
        file_tag_walk_cursor(&ctx, id)
            .await
            .unwrap()
            .starts_with("1:")
    );
    seed_low_file(&ctx, "aa-first", "early-new").await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(
        rule_file_tags(&ctx, id).await,
        [
            marked_file("early-new"),
            marked_file("first-page-change"),
            marked_file("last-new"),
        ]
    );
    assert_eq!(file_tag_walk_cursor(&ctx, id).await, None);
}

#[tokio::test]
async fn lifecycle_file_tag_walk_preserves_frozen_facet_marks_outside_scope() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "tag-movie", "Synthetic Movie", true).await;
    seed_title(&ctx, "tag-show", "Synthetic Show", true).await;
    seed_low_file(&ctx, "tag-movie", "movie-file").await;
    seed_low_file(&ctx, "tag-show", "show-file").await;
    link_file_tag_episode(&ctx, "tag-show", "show-file", "show-episode").await;
    let created = create_rule(&ctx, "Scope with frozen facet", FILE_TAG_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let original = rule_file_tags(&ctx, id).await;
    assert_eq!(original.len(), 2);

    store_disabled_facets(&ctx, r#"["series"]"#).await;
    let scope = gql(
        &ctx,
        "mutation($input: UpdateLifecycleRuleMetadataInput!) {
            updateLifecycleRuleMetadata(input: $input) { id }
        }",
        json!({"input": {"id": id, "name": "Movies only", "libraryIds": [movie_library_id()]}}),
    )
    .await;
    assert_no_errors(&scope);
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await, original);

    store_disabled_facets(&ctx, "[]").await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await, [original[0].clone()]);
}

#[tokio::test]
async fn lifecycle_file_tag_retirement_wake_runs_the_queue_without_a_tick() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "wake-title", "Synthetic Movie", true).await;
    seed_low_file(&ctx, "wake-title", "wake-file").await;
    let startup = create_rule(&ctx, "Startup withdrawal", FILE_TAG_SOURCE).await;
    let signaled = create_rule(&ctx, "Signaled withdrawal", FILE_TAG_SOURCE).await;
    let startup_id = startup["ruleSet"]["id"].as_str().unwrap();
    let signaled_id = signaled["ruleSet"]["id"].as_str().unwrap();
    for id in [startup_id, signaled_id] {
        observe_rule_with_gates(&ctx, id).await;
        set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
        assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
        assert_eq!(rule_file_tags(&ctx, id).await.len(), 1);
    }
    set_rule_state(&ctx, startup_id, "DISABLED", Value::Null).await;

    // This seed gives the lifecycle timer a 930-second startup offset.
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![
            scryer_infrastructure_sql::types::SettingDefinitionSeed {
                category: "general".into(),
                scope: "system".into(),
                key_name: "scheduler.instance_id".into(),
                data_type: "string".into(),
                default_value_json: "\"\"".into(),
                is_sensitive: false,
                validation_json: None,
            },
        ])
        .await
        .unwrap();
    ctx.settings_store
        .upsert_setting_value(
            "system",
            "scheduler.instance_id",
            None,
            json!("file-tag-wake-fixture").to_string(),
            "test",
            None,
        )
        .await
        .unwrap();

    let token = tokio_util::sync::CancellationToken::new();
    let _cancel_poller = token.clone().drop_guard();
    let poller = tokio::spawn(scryer_application::start_background_acquisition_poller(
        ctx.app.clone(),
        token.clone(),
    ));
    // The fixture seed puts the first scheduled tick 930 seconds out, far past
    // the bound of these waits, so only the wake signal can satisfy them.
    common::wait_until("the startup withdrawal", || async {
        rule_file_tags(&ctx, startup_id).await.is_empty()
    })
    .await;
    // Startup has consumed its permit and read its batch. This
    // retirement can only enter the next batch via the new signal.
    assert_eq!(rule_file_tags(&ctx, signaled_id).await.len(), 1);
    set_rule_state(&ctx, signaled_id, "DISABLED", Value::Null).await;
    common::wait_until("the signaled withdrawal", || async {
        rule_file_tags(&ctx, signaled_id).await.is_empty()
    })
    .await;
    token.cancel();
    tokio::time::timeout(common::WAIT_UNTIL_TIMEOUT, poller)
        .await
        .expect("the poller stops after cancellation")
        .unwrap();
}

#[tokio::test]
async fn lifecycle_file_tag_withdrawal_continues_after_one_rule_fails() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "withdrawal-title", "Synthetic Movie", true).await;
    seed_low_file(&ctx, "withdrawal-title", "withdrawal-file").await;
    let first = create_rule(&ctx, "Fixture withdrawal A", FILE_TAG_SOURCE).await;
    let second = create_rule(&ctx, "Fixture withdrawal B", FILE_TAG_SOURCE).await;
    let mut rules = [
        first["ruleSet"]["id"].as_str().unwrap(),
        second["ruleSet"]["id"].as_str().unwrap(),
    ];
    rules.sort_unstable();
    for id in rules {
        observe_rule_with_gates(&ctx, id).await;
        set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
        fire_file_tag_rule(&ctx, id).await;
        assert_eq!(rule_file_tags(&ctx, id).await.len(), 1);
        set_rule_state(&ctx, id, "DISABLED", Value::Null).await;
    }
    sqlx::query(
        "CREATE TRIGGER fail_first_withdrawal BEFORE DELETE ON ps_file_tag_assignments
         WHEN OLD.rule_id = (SELECT id FROM lifecycle_rule_sets WHERE name IN
             ('Fixture withdrawal A', 'Fixture withdrawal B') ORDER BY id LIMIT 1)
         BEGIN SELECT RAISE(ABORT, 'fixture withdrawal failure'); END",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    run_file_tag_withdrawal(&ctx).await;
    assert_eq!(rule_file_tags(&ctx, rules[0]).await.len(), 1);
    assert!(rule_file_tags(&ctx, rules[1]).await.is_empty());
    sqlx::query("DROP TRIGGER fail_first_withdrawal")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    run_file_tag_withdrawal(&ctx).await;
    assert!(rule_file_tags(&ctx, rules[0]).await.is_empty());
}

const FILE_TAG_PREVIEW: &str = r#"mutation($input: PreviewLifecycleRuleInput!) {
    previewLifecycleRule(input: $input) {
        titles { subjectId excluded outcome errorCode }
        fileTags {
            fileId titleId fileName subjectIds
            tags { definition { code } status evidence { measure measuredValue threshold } }
        }
    }
}"#;

async fn preview_file_tags(ctx: &TestContext, input: Value) -> Value {
    let body = gql(ctx, FILE_TAG_PREVIEW, json!({"input": input})).await;
    assert_no_errors(&body);
    body["data"]["previewLifecycleRule"].clone()
}

/// Rows in every table a rule run writes. A preview must leave them as they were;
/// background work elsewhere in the database is not its doing.
async fn persisted_rule_rows(ctx: &TestContext) -> Vec<(&'static str, i64)> {
    let mut rows = Vec::new();
    for table in [
        "lifecycle_rule_sets",
        "lifecycle_rule_revisions",
        "lifecycle_evaluation_runs",
        "lifecycle_candidates",
        "lifecycle_action_runs",
        "ps_file_tag_definitions",
        "ps_file_tag_assignments",
    ] {
        let count =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&ctx.db.pool)
                .await
                .unwrap();
        rows.push((table, count));
    }
    rows
}

#[tokio::test]
async fn lifecycle_file_tag_templates_use_resolution_classes() {
    let ctx = TestContext::new().await;
    let cases = [
        ("scope", Some(1920), Some(800), "1920x800 (1080p)", "CLEAR"),
        (
            "cropped",
            Some(1916),
            Some(1076),
            "1916x1076 (1080p)",
            "CLEAR",
        ),
        (
            "padded",
            Some(1920),
            Some(1088),
            "1920x1088 (1080p)",
            "CLEAR",
        ),
        (
            "anamorphic",
            Some(1440),
            Some(1080),
            "1440x1080 (1080p)",
            "CLEAR",
        ),
        (
            "widescreen-hd",
            Some(1280),
            Some(536),
            "1280x536 (720p)",
            "MARKED",
        ),
        (
            "widescreen-uhd",
            Some(3840),
            Some(1600),
            "3840x1600 (2160p)",
            "MARKED",
        ),
        ("height-only", None, Some(1080), "?x1080 (1080p)", "CLEAR"),
        ("unknown", None, None, "", "INDETERMINATE"),
    ];
    let title_ids = cases.map(|(id, ..)| id);
    for (id, width, height, ..) in cases {
        seed_title(&ctx, id, id, true).await;
        sqlx::query(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status,
                 video_width, video_height, video_bitrate_kbps)
             VALUES (?, ?, ?, 1, '2026-01-01T00:00:00Z', 'scanned', ?, ?, 4000)",
        )
        .bind(id)
        .bind(id)
        .bind(format!("/synthetic/{id}.mkv"))
        .bind(width)
        .bind(height)
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    }
    let medium = FILE_TAG_SOURCE
        .replace("LOW_QUALITY", "MISSING_MEDIUM")
        .replace("video_height", "missing_medium")
        .replace("720", "1080:1080,3000:5000");
    let missing =
        preview_file_tags(&ctx, json!({"titleIds": title_ids, "regoSource": medium})).await;
    let low_quality = FILE_TAG_SOURCE.replace("video_height", "video_resolution");
    let low = preview_file_tags(
        &ctx,
        json!({"titleIds": title_ids, "regoSource": low_quality}),
    )
    .await;
    let low_1080 = preview_file_tags(
        &ctx,
        json!({"titleIds": title_ids, "regoSource": low_quality.replace("720", "1080")}),
    )
    .await;
    for (id, _, _, dimensions, status) in cases {
        let tags = |result: &Value| {
            result["fileTags"]
                .as_array()
                .unwrap()
                .iter()
                .find(|file| file["fileId"] == id)
                .unwrap()["tags"][0]
                .clone()
        };
        let missing = tags(&missing);
        assert_eq!(missing["status"], status, "{id}");
        let low = tags(&low);
        let low_status = if id == "unknown" {
            "INDETERMINATE"
        } else {
            "CLEAR"
        };
        assert_eq!(low["status"], low_status, "{id}");
        assert_eq!(
            tags(&low_1080)["status"],
            if id == "widescreen-hd" {
                "MARKED"
            } else {
                low_status
            },
            "{id}",
        );
        if id == "unknown" {
            assert_eq!(low["evidence"][0]["measuredValue"], Value::Null);
        } else {
            assert_eq!(low["evidence"][0]["measuredValue"], dimensions, "{id}");
            assert_eq!(
                missing["evidence"][0]["measuredValue"],
                format!("{dimensions}, 4000 kbps"),
                "{id}",
            );
        }
    }
}

#[tokio::test]
async fn lifecycle_file_tag_templates_use_analyzed_versions_of_each_subject() {
    let ctx = TestContext::new().await;
    for title in ["missing", "empty", "at-min", "at-max", "show"] {
        seed_title(&ctx, title, title, true).await;
    }
    seed_low_file(&ctx, "show", "shared").await;
    link_file_tag_episode(&ctx, "show", "shared", "e1").await;
    sqlx::raw_sql(
        "UPDATE media_files SET video_height = 2160, video_bitrate_kbps = 6000 WHERE id = 'shared';
         INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
         VALUES ('e2', 'show', 'standard', '1', '2', '2026-01-01T00:00:00Z');
         INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status, video_height, video_bitrate_kbps, video_codec)
         VALUES ('below-height', 'missing', '/synthetic/below-height.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 720, NULL, 'hevc'),
                ('below-rate', 'missing', '/synthetic/below-rate.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 1080, 2999, 'av1'),
                ('above-rate', 'missing', '/synthetic/above-rate.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 1080, 5001, NULL),
                ('at-min-file', 'at-min', '/synthetic/at-min.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 1080, 3000, 'avc'),
                ('at-max-file', 'at-max', '/synthetic/at-max.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 1080, 5000, NULL),
                ('e1-medium', 'show', '/synthetic/e1-medium.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 1080, 4000, NULL);
         INSERT INTO file_episode_map (file_id, episode_id)
         VALUES ('shared', 'e2'), ('e1-medium', 'e1')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let medium = r#"
        mark_file_tags contains {
            "file_id": file.id, "tag_code": "MISSING_MEDIUM",
            "measure": "missing_medium", "threshold": "1080:1080,3000:5000",
        } if {
            input.subject.facet == "movie"
            some file in input.facts.files
        }
        mark_file_tags_episode contains {
            "file_id": file.id, "tag_code": "MISSING_MEDIUM",
            "measure": "missing_medium", "threshold": "1080:1080,3000:5000",
        } if { some file in input.episode.facts.files }
    "#;
    let before = persisted_rule_rows(&ctx).await;
    let preview = preview_file_tags(
        &ctx,
        json!({"titleIds": ["missing", "empty", "at-min", "at-max", "show"], "regoSource": medium}),
    )
    .await;
    let files = preview["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 7);
    for (id, status) in [
        ("below-height", "MARKED"),
        ("below-rate", "MARKED"),
        ("above-rate", "MARKED"),
        ("at-min-file", "CLEAR"),
        ("at-max-file", "CLEAR"),
        ("shared", "MARKED"),
        ("e1-medium", "CLEAR"),
    ] {
        let file = files.iter().find(|file| file["fileId"] == id).unwrap();
        assert_eq!(file["tags"][0]["status"], status, "{id}");
    }
    let shared = files
        .iter()
        .find(|file| file["fileId"] == "shared")
        .unwrap();
    for id in ["e1", "e2"] {
        assert!(
            shared["subjectIds"]
                .as_array()
                .unwrap()
                .contains(&json!(id))
        );
    }
    let first_episode = preview_file_tags(
        &ctx,
        json!({"titleIds": ["show"], "subjectIds": ["e1"], "regoSource": medium}),
    )
    .await;
    let files = first_episode["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|file| file["tags"][0]["status"] == "CLEAR")
    );
    assert_eq!(persisted_rule_rows(&ctx).await, before);

    let height_only = preview_file_tags(
        &ctx,
        json!({"titleIds": ["missing"], "regoSource": medium.replace(",3000:5000", "")}),
    )
    .await;
    let files = height_only["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert!(
        files
            .iter()
            .all(|file| file["tags"][0]["status"] == "CLEAR")
    );

    sqlx::query("UPDATE media_files SET scan_status = 'pending' WHERE id = 'above-rate'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    let pending =
        preview_file_tags(&ctx, json!({"titleIds": ["missing"], "regoSource": medium})).await;
    for file in pending["fileTags"].as_array().unwrap() {
        assert_eq!(file["tags"][0]["status"], "INDETERMINATE");
    }
    assert_eq!(pending["fileTags"].as_array().unwrap().len(), 3);
    assert_eq!(pending["titles"][0]["outcome"], "UNKNOWN");
    assert_eq!(persisted_rule_rows(&ctx).await, before);

    let codecs = r#"
        mark_file_tags contains {
            "file_id": file.id, "tag_code": "NONSTANDARD_CODEC",
            "measure": "video_codec_allowlist", "threshold": "H.264,AV1",
        } if { some file in input.facts.files }
    "#;
    let preview = preview_file_tags(
        &ctx,
        json!({"titleIds": ["missing", "at-min", "at-max"], "regoSource": codecs}),
    )
    .await;
    let files = preview["fileTags"].as_array().unwrap();
    for (id, status, codec) in [
        ("below-height", "MARKED", Some("H.265")),
        ("below-rate", "CLEAR", Some("AV1")),
        ("at-min-file", "CLEAR", Some("H.264")),
        ("at-max-file", "INDETERMINATE", None),
        ("above-rate", "INDETERMINATE", None),
    ] {
        let file = files.iter().find(|file| file["fileId"] == id).unwrap();
        assert_eq!(file["tags"][0]["status"], status, "{id}");
        assert_eq!(
            file["tags"][0]["evidence"][0]["measuredValue"],
            json!(codec)
        );
    }
    assert_eq!(persisted_rule_rows(&ctx).await, before);

    let created = create_rule(&ctx, "Missing medium version", medium).await;
    let id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, id).await;
    set_rule_state(&ctx, id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    let marks = rule_file_tags(&ctx, id).await;
    assert_eq!(
        marks,
        [("shared".to_string(), "system:missing_medium".to_string())]
    );
    sqlx::query("INSERT INTO file_episode_map (file_id, episode_id) VALUES ('e1-medium', 'e2')")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert!(rule_file_tags(&ctx, id).await.is_empty());

    sqlx::query("DELETE FROM media_files WHERE id = 'e1-medium'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await, marks);

    sqlx::raw_sql(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status)
         VALUES ('pending-version', 'show', '/synthetic/pending-version.mkv', 1,
                 '2026-01-01T00:00:00Z', 'pending');
         INSERT INTO file_episode_map (file_id, episode_id)
         VALUES ('pending-version', 'e1'), ('pending-version', 'e2')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let preview = preview_file_tags(&ctx, json!({"ruleSetId": id, "titleIds": ["show"]})).await;
    let files = preview["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .all(|file| file["tags"][0]["status"] == "INDETERMINATE")
    );
    assert_eq!(fire_file_tag_rule(&ctx, id).await, "succeeded");
    assert_eq!(rule_file_tags(&ctx, id).await, marks);
}

#[tokio::test]
async fn lifecycle_file_tag_preview_keeps_all_evidence_and_refuses_non_live_or_foreign_files() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("file-tag-preview.db");
    let ctx = TestContext::new_with_database_path(path.to_str().unwrap()).await;
    seed_title(&ctx, "tag-title", "Synthetic Title", true).await;
    seed_title(&ctx, "other-title", "Other Synthetic Title", true).await;
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status, video_height, video_bitrate_kbps)
         VALUES ('low', 'tag-title', '/synthetic/low.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 719, 2499),
                ('edge', 'tag-title', '/synthetic/edge.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 720, 2500),
                ('pending', 'tag-title', '/synthetic/pending.mkv', 1, '2026-01-01T00:00:00Z', 'pending', 719, 2499),
                ('partial-low', 'tag-title', '/synthetic/partial-low.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 719, NULL),
                ('partial-edge', 'tag-title', '/synthetic/partial-edge.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 720, NULL),
                ('recycled', 'tag-title', '/synthetic/.scryer-recycle/recycled.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 719, 2499),
                ('foreign', 'other-title', '/synthetic/foreign.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 719, 2499)",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let before = persisted_rule_rows(&ctx).await;
    let bitrate_source = FILE_TAG_SOURCE
        .replace("video_height", "video_bitrate_kbps")
        .replace("720", "2500");
    let preview = preview_file_tags(
        &ctx,
        json!({"titleIds": ["tag-title"], "regoSource": format!("{FILE_TAG_SOURCE}\n{bitrate_source}")}),
    )
    .await;
    let files = preview["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 5);
    for (file, status, height, bitrate) in [
        ("low", "MARKED", Some("719"), Some("2499")),
        ("edge", "CLEAR", Some("720"), Some("2500")),
        ("pending", "INDETERMINATE", None, None),
        ("partial-low", "MARKED", Some("719"), None),
        ("partial-edge", "INDETERMINATE", Some("720"), None),
    ] {
        let entry = files.iter().find(|entry| entry["fileId"] == file).unwrap();
        assert_eq!(
            *entry,
            json!({
                "fileId": file, "titleId": "tag-title", "fileName": format!("{file}.mkv"),
                "subjectIds": ["tag-title"],
                "tags": [{
                    "definition": {"code": "LOW_QUALITY"}, "status": status,
                    "evidence": [
                        {"measure": "video_bitrate_kbps", "measuredValue": bitrate, "threshold": "2500"},
                        {"measure": "video_height", "measuredValue": height, "threshold": "720"},
                    ],
                }],
            })
        );
    }
    assert_eq!(persisted_rule_rows(&ctx).await, before);

    for file in ["foreign", "recycled"] {
        let source = FILE_TAG_SOURCE.replace("file.id", &format!("\"{file}\""));
        let preview = preview_file_tags(
            &ctx,
            json!({"titleIds": ["tag-title"], "regoSource": source}),
        )
        .await;
        assert_eq!(
            preview["titles"],
            json!([{"subjectId": "tag-title", "excluded": false, "outcome": null,
                "errorCode": "LIFECYCLE_FILE_TAG_FILE_OUTSIDE_SUBJECT"}]),
            "{file}"
        );
        assert_eq!(preview["fileTags"], json!([]), "{file}");
    }
}

#[tokio::test]
async fn lifecycle_file_tag_rules_allow_scheduling_but_refuse_computed_tags() {
    let ctx = TestContext::new().await;
    let tags_rule = create_rule(&ctx, "File tags", FILE_TAG_SOURCE).await;
    let tag_id = tags_rule["ruleSet"]["id"].as_str().unwrap();
    let other_rule = create_rule(&ctx, "Scheduled unmonitor", MONITORED_UNMONITOR).await;
    let other_id = other_rule["ruleSet"]["id"].as_str().unwrap();
    for state in ["DRY_RUN", "ENABLED"] {
        set_rule_state(&ctx, tag_id, state, Value::Null).await;
        let tagged = gql(&ctx, &get_query(), json!({"id": tag_id})).await;
        assert_no_errors(&tagged);
        assert_eq!(
            tagged["data"]["lifecycleRuleSet"]["ruleSet"]["state"],
            state
        );
    }
    set_rule_state(&ctx, other_id, "ENABLED", Value::Null).await;
    let updated = gql(
        &ctx,
        &update_source_mutation(),
        json!({"input": {"id": other_id, "regoSource": FILE_TAG_SOURCE}}),
    )
    .await;
    assert_no_errors(&updated);
    let fetched = gql(&ctx, &get_query(), json!({"id": other_id})).await;
    assert_no_errors(&fetched);
    let changed = &fetched["data"]["lifecycleRuleSet"];
    assert_eq!(changed["ruleSet"]["state"], "ENABLED");
    assert_eq!(changed["ruleSet"]["currentRevisionNumber"], 2);

    let computed = FILE_TAG_SOURCE.replace("LOW_QUALITY", "EPISODE_SEGMENTS");
    let validation = gql(
        &ctx,
        VALIDATE_MUTATION,
        json!({"input": {"regoSource": computed}}),
    )
    .await;
    assert_no_errors(&validation);
    let validation = &validation["data"]["validateLifecycleRule"];
    assert_eq!(validation["valid"], false);
    assert_eq!(
        validation["diagnostics"][0]["code"],
        "FILE_TAG_COMPUTED_IMMUTABLE"
    );
    let save = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {"name": "Computed tag", "regoSource": computed},
        }),
    )
    .await;
    assert_eq!(error_reason(&save), "FILE_TAG_COMPUTED_IMMUTABLE");
}

#[tokio::test]
async fn lifecycle_episode_tag_checks_group_a_shared_file_once() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "tag-show", "Synthetic Show", true).await;
    sqlx::query("UPDATE titles SET facet = 'series', library_id = ? WHERE id = 'tag-show'")
        .bind(scryer_domain::default_library_id_for_facet(
            &MediaFacet::Series,
        ))
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number, created_at)
         VALUES ('tag-e1', 'tag-show', 'standard', '1', '1', '2026-01-01T00:00:00Z'),
                ('tag-e2', 'tag-show', 'standard', '1', '2', '2026-01-01T00:00:00Z'),
                ('tag-e3', 'tag-show', 'standard', '1', '3', '2026-01-01T00:00:00Z');
         INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status, video_codec, video_bitrate_kbps)
         VALUES ('tag-shared', 'tag-show', '/synthetic/shared.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 'hevc', 2499),
                ('tag-other-episode', 'tag-show', '/synthetic/other.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 'hevc', 2499);
         INSERT INTO file_episode_map (file_id, episode_id)
         VALUES ('tag-shared', 'tag-e1'), ('tag-shared', 'tag-e2'), ('tag-shared', 'tag-e3'),
                ('tag-other-episode', 'tag-e3')",
    ).execute(&ctx.db.pool).await.unwrap();
    let rego = r#"
        mark_file_tags_episode contains {
            "file_id": file.id, "tag_code": "LOW_QUALITY", "measure": "video_bitrate_kbps", "threshold": "2500",
        } if {
            input.episode.id != "tag-e3"
            some file in input.episode.facts.files
        }
        mark_file_tags_episode contains {
            "file_id": file.id, "tag_code": "NONSTANDARD_CODEC", "measure": "video_codec", "threshold": "x265",
        } if {
            input.episode.id != "tag-e3"
            some file in input.episode.facts.files
        }
    "#;
    let preview =
        preview_file_tags(&ctx, json!({"titleIds": ["tag-show"], "regoSource": rego})).await;
    assert_eq!(preview["titles"].as_array().unwrap().len(), 3);
    assert_eq!(
        preview["fileTags"],
        json!([{"fileId": "tag-shared", "titleId": "tag-show", "fileName": "shared.mkv",
            "subjectIds": ["tag-e1", "tag-e2", "tag-e3"], "tags": [
            {"definition": {"code": "LOW_QUALITY"}, "status": "MARKED", "evidence": [
                {"measure": "video_bitrate_kbps", "measuredValue": "2499", "threshold": "2500"}
            ]},
            {"definition": {"code": "NONSTANDARD_CODEC"}, "status": "CLEAR", "evidence": [
                {"measure": "video_codec", "measuredValue": "H.265", "threshold": "H.265"}
            ]},
        ]}])
    );

    let wrong_episode = rego.replace("file.id", "\"tag-other-episode\"");
    let preview = preview_file_tags(
        &ctx,
        json!({"titleIds": ["tag-show"], "subjectIds": ["tag-e1"], "regoSource": wrong_episode}),
    )
    .await;
    assert_eq!(
        preview["titles"],
        json!([{"subjectId": "tag-e1", "excluded": false, "outcome": null,
            "errorCode": "LIFECYCLE_FILE_TAG_FILE_OUTSIDE_SUBJECT"}])
    );
    assert_eq!(preview["fileTags"], json!([]));

    let created = create_rule(&ctx, "Shared file tag", rego).await;
    let rule_id = created["ruleSet"]["id"].as_str().unwrap();
    observe_rule_with_gates(&ctx, rule_id).await;
    set_rule_state(&ctx, rule_id, "ENABLED", Value::Null).await;
    assert_eq!(fire_file_tag_rule(&ctx, rule_id).await, "succeeded");
    let assigned: String = sqlx::query_scalar(
        "SELECT measured_value FROM ps_file_tag_assignments
         WHERE rule_id = ? AND file_id = 'tag-shared' AND tag_id = 'system:low_quality'",
    )
    .bind(rule_id)
    .fetch_one(&ctx.db.pool)
    .await
    .unwrap();
    assert_eq!(assigned, "2499");

    sqlx::query(
        "DELETE FROM file_episode_map WHERE file_id = 'tag-shared' AND episode_id = 'tag-e1'",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    fire_file_tag_rule(&ctx, rule_id).await;
    assert_eq!(
        rule_file_tags(&ctx, rule_id).await.len(),
        1,
        "episode 2 still marks the file"
    );
    sqlx::query(
        "DELETE FROM file_episode_map WHERE file_id = 'tag-shared' AND episode_id = 'tag-e2'",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    fire_file_tag_rule(&ctx, rule_id).await;
    assert!(
        rule_file_tags(&ctx, rule_id).await.is_empty(),
        "episode 3 alone clears the file"
    );
    sqlx::query(
        "INSERT INTO file_episode_map (file_id, episode_id) VALUES ('tag-shared', 'tag-e1')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    fire_file_tag_rule(&ctx, rule_id).await;
    assert_eq!(rule_file_tags(&ctx, rule_id).await.len(), 1);
    sqlx::query("DELETE FROM file_episode_map WHERE file_id = 'tag-shared'")
        .execute(&ctx.db.pool)
        .await
        .unwrap();
    fire_file_tag_rule(&ctx, rule_id).await;
    assert!(
        rule_file_tags(&ctx, rule_id).await.is_empty(),
        "a complete walk retires the unlinked file"
    );
    let title_source = FILE_TAG_SOURCE
        .replace(
            "\"measure\": \"video_height\", \"threshold\": \"720\"",
            "\"measure\": \"video_bitrate_kbps\", \"threshold\": \"2500\"",
        )
        .replace(
            "some file in input.facts.files",
            "some file in input.facts.files; file.id == \"tag-shared\"",
        );
    for (source, expected) in [(title_source.as_str(), 1), (rego, 0)] {
        let edit = gql(
            &ctx,
            &update_source_mutation(),
            json!({
                "input": {"id": rule_id, "regoSource": source},
            }),
        )
        .await;
        assert_no_errors(&edit);
        fire_file_tag_rule(&ctx, rule_id).await;
        assert_eq!(
            rule_file_tags(&ctx, rule_id).await.len(),
            expected,
            "switching to episode scope retires the title mark even with the same tag code"
        );
    }
    sqlx::query(
        "INSERT INTO file_episode_map (file_id, episode_id) VALUES ('tag-shared', 'tag-e1')",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    fire_file_tag_rule(&ctx, rule_id).await;

    store_disabled_facets(&ctx, r#"["series"]"#).await;
    set_rule_state(&ctx, rule_id, "DISABLED", Value::Null).await;
    let tick = || {
        ctx.app.run_scheduled_job_now(
            scryer_application::JobKey::LifecycleRuleEvaluation,
            scryer_application::JobTriggerSource::ScheduledInterval,
        )
    };
    tick().await.unwrap();
    let rule_rows = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM ps_file_tag_assignments WHERE rule_id = ?",
        )
        .bind(rule_id)
        .fetch_one(&ctx.db.pool)
    };
    assert_eq!(
        rule_rows().await.unwrap(),
        1,
        "frozen withdrawals preserve the mark"
    );

    let deleted = gql(
        &ctx,
        "mutation($id: ID!) { deleteLifecycleRuleSet(id: $id) { id } }",
        json!({"id": rule_id}),
    )
    .await;
    assert_no_errors(&deleted);
    store_disabled_facets(&ctx, "[]").await;
    tick().await.unwrap();
    assert_eq!(
        rule_rows().await.unwrap(),
        0,
        "withdrawal survives deletion and resumes after thaw"
    );
}

#[tokio::test]
async fn lifecycle_file_tag_preview_respects_rule_exclusions_and_disabled_facets() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "tag-title", "Synthetic Title", true).await;
    seed_title(&ctx, "draft-title", "Synthetic Draft Title", true).await;
    sqlx::query(
        "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at, scan_status, video_height)
         VALUES ('tag-file', 'tag-title', '/synthetic/low.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 719),
                ('draft-file', 'draft-title', '/synthetic/draft.mkv', 1, '2026-01-01T00:00:00Z', 'scanned', 720)",
    )
    .execute(&ctx.db.pool)
    .await
    .unwrap();
    let rule = create_rule(&ctx, "File tags", FILE_TAG_SOURCE).await;
    let id = &rule["ruleSet"]["id"];
    let stored = json!({"ruleSetId": id, "titleIds": ["tag-title"]});
    let draft = json!({"regoSource": FILE_TAG_SOURCE, "titleIds": ["tag-title"]});
    let before = preview_file_tags(&ctx, stored.clone()).await;
    assert_eq!(before["fileTags"][0]["tags"][0]["status"], "MARKED");

    let excluded = gql(
        &ctx,
        &exclude_mutation(),
        json!({"input": {"ruleSetId": id, "titleId": "tag-title", "reason": "Fixture exclusion"}}),
    )
    .await;
    assert_no_errors(&excluded);
    let preview = preview_file_tags(&ctx, stored).await;
    assert_eq!(preview["titles"][0]["excluded"], true);
    assert_eq!(preview["fileTags"], json!([]));

    let before = persisted_rule_rows(&ctx).await;
    let edited = preview_file_tags(
        &ctx,
        json!({
            "ruleSetId": id,
            "regoSource": FILE_TAG_SOURCE.replace("720", "721"),
            "titleIds": ["tag-title", "draft-title"],
        }),
    )
    .await;
    let rows = edited["titles"].as_array().unwrap();
    assert!(
        rows.iter()
            .any(|row| row["subjectId"] == "tag-title" && row["excluded"] == true)
    );
    let files = edited["fileTags"].as_array().unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["fileId"], "draft-file");
    assert_eq!(files[0]["tags"][0]["status"], "MARKED");
    assert_eq!(persisted_rule_rows(&ctx).await, before);

    // The rule-scoped exclusion does not apply to this draft.
    let before = preview_file_tags(&ctx, draft.clone()).await;
    assert_eq!(before["fileTags"][0]["tags"][0]["status"], "MARKED");
    store_disabled_facets(&ctx, r#"["movie"]"#).await;
    let preview = preview_file_tags(&ctx, draft).await;
    assert_eq!(preview["titles"], json!([]));
    assert_eq!(preview["fileTags"], json!([]));
}

async fn store_disabled_facets(ctx: &TestContext, facets: &str) {
    ctx.settings_store
        .batch_ensure_setting_definitions(vec![
            scryer_infrastructure_sql::types::SettingDefinitionSeed {
                category: "general".into(),
                scope: "system".into(),
                key_name: "ui.disabled_facets".into(),
                data_type: "json".into(),
                default_value_json: "[]".into(),
                is_sensitive: false,
                validation_json: None,
            },
        ])
        .await
        .unwrap();
    ctx.settings_store
        .upsert_setting_value(
            "system",
            "ui.disabled_facets",
            None,
            facets.to_owned(),
            "test",
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn lifecycle_rule_preview_holds_a_title_on_an_unobservable_fact() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-monitored", "Monitored Movie", true).await;

    let body = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": ACTIVE_DOWNLOADS_SOURCE,
                "titleIds": ["title-monitored"],
            }
        }),
    )
    .await;
    assert_no_errors(&body);

    let preview = &body["data"]["previewLifecycleRule"];
    let held = outcome_for(preview, "title-monitored");
    // An unobservable fact must hold the rule, never read as a no-match: the
    // action here deletes files.
    assert_eq!(held["outcome"], "UNKNOWN");
    assert_eq!(held["error"], Value::Null);
    assert_eq!(held["reasonCodes"], json!(["not_yet_collected"]));
}

#[tokio::test]
async fn lifecycle_rule_preview_runs_a_stored_rule_at_its_current_revision() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-monitored", "Monitored Movie", true).await;

    let created = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().expect("id").to_string();

    let body = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "ruleSetId": id,
                "libraryId": movie_library_id(),
                "limit": 10,
            }
        }),
    )
    .await;
    assert_no_errors(&body);

    let preview = &body["data"]["previewLifecycleRule"];
    assert_eq!(preview["ruleSetId"], json!(id));
    assert_eq!(
        preview["sourceContentHash"], created["revision"]["sourceContentHash"],
        "a stored preview must be attributable to the revision in force"
    );
    assert_eq!(outcome_for(preview, "title-monitored")["outcome"], "MATCH");
}

#[tokio::test]
async fn lifecycle_rule_preview_rejects_an_oversized_selection() {
    let ctx = TestContext::new().await;

    let title_ids: Vec<String> = Vec::from_fn(51, |index| format!("title-{index}"));
    let body = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": MONITORED_SOURCE,
                "titleIds": title_ids,
            }
        }),
    )
    .await;
    assert_error_contains(&body, "at most 50 titles");
}

#[tokio::test]
async fn lifecycle_rule_preview_requires_a_source_and_exactly_one_selection() {
    let ctx = TestContext::new().await;

    let missing_rule = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "ruleSetId": "rule-1",
                "regoSource": MONITORED_SOURCE,
                "titleIds": ["title-1"],
            }
        }),
    )
    .await;
    assert_eq!(
        missing_rule["errors"][0]["extensions"]["reason"],
        "LIFECYCLE_RULE_SET_NOT_FOUND"
    );

    let no_source = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({ "input": { "titleIds": ["title-1"] } }),
    )
    .await;
    assert_error_contains(&no_source, "'ruleSetId' or 'regoSource'");

    let draft_without_action = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": NO_ACTION_SOURCE,
                "titleIds": ["title-1"],
            }
        }),
    )
    .await;
    assert!(
        draft_without_action.get("errors").is_some(),
        "a draft that defines no action cannot be previewed: {draft_without_action}"
    );

    let both_selections = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": MONITORED_SOURCE,
                "titleIds": ["title-1"],
                "libraryId": movie_library_id(),
            }
        }),
    )
    .await;
    assert_error_contains(&both_selections, "'titleIds' or 'libraryId', not both");

    let no_selection = gql(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": MONITORED_SOURCE,
            }
        }),
    )
    .await;
    assert_error_contains(&no_selection, "requires either 'titleIds' or 'libraryId'");
}

// ===========================================================================
// 4. Deletion
// ===========================================================================

#[tokio::test]
async fn lifecycle_rule_delete_removes_the_rule_set() {
    let ctx = TestContext::new().await;

    let created = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let id = created["ruleSet"]["id"].as_str().expect("id").to_string();

    let deleted = gql(
        &ctx,
        r#"mutation($id: ID!) {
            deleteLifecycleRuleSet(id: $id) { id }
        }"#,
        json!({ "id": id }),
    )
    .await;
    assert_no_errors(&deleted);
    assert_eq!(deleted["data"]["deleteLifecycleRuleSet"]["id"], json!(id));

    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty()
    );

    let fetched = gql(&ctx, &get_query(), json!({ "id": id })).await;
    assert_no_errors(&fetched);
    assert_eq!(fetched["data"]["lifecycleRuleSet"], Value::Null);

    let missing = gql(
        &ctx,
        r#"mutation($id: ID!) {
            deleteLifecycleRuleSet(id: $id) { id }
        }"#,
        json!({ "id": "no-such-rule" }),
    )
    .await;
    assert!(
        missing.get("errors").is_some(),
        "deleting an unknown rule set must fail: {missing}"
    );
}

// ===========================================================================
// 5. Declared actions
// ===========================================================================

/// The source is the only place a rule's actions come from: the separate
/// action input and the action catalog that fed it are gone from the schema.
#[tokio::test]
async fn the_action_input_and_catalog_are_no_longer_part_of_the_api() {
    let ctx = TestContext::new().await;

    let with_action = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Old shape",
                "regoSource": MONITORED_SOURCE,
                "action": { "kind": "DELETE_TITLE_AND_FILES" },
            }
        }),
    )
    .await;
    assert!(with_action.get("errors").is_some(), "{with_action}");

    let catalog = gql(
        &ctx,
        "query { lifecycleActionDescriptors { kind } }",
        json!({}),
    )
    .await;
    assert!(catalog.get("errors").is_some(), "{catalog}");

    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty()
    );
}

// ===========================================================================
// 6. Permissions
// ===========================================================================

#[tokio::test]
async fn lifecycle_rule_surface_denies_an_actor_without_catalog_settings() {
    let ctx = TestContext::new().await;
    let denied = create_unprivileged_user(&ctx, "lifecycle-denied").await;

    let created = gql_as(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Not allowed",
                "regoSource": MONITORED_SOURCE,
            }
        }),
        &denied,
    )
    .await;
    assert_error_contains(&created, "unauthorized");

    let listed = gql_as(&ctx, LIST_QUERY, json!({}), &denied).await;
    assert_error_contains(&listed, "unauthorized");

    let validated = gql_as(
        &ctx,
        VALIDATE_MUTATION,
        json!({ "input": { "regoSource": MONITORED_SOURCE } }),
        &denied,
    )
    .await;
    assert_error_contains(&validated, "unauthorized");

    let previewed = gql_as(
        &ctx,
        PREVIEW_MUTATION,
        json!({
            "input": {
                "regoSource": MONITORED_SOURCE,
                "titleIds": ["title-1"],
            }
        }),
        &denied,
    )
    .await;
    assert_error_contains(&previewed, "unauthorized");

    // Nothing the denied actor attempted may have persisted.
    let list = gql(&ctx, LIST_QUERY, json!({})).await;
    assert_no_errors(&list);
    assert!(
        list["data"]["lifecycleRuleSets"]
            .as_array()
            .expect("rule set list")
            .is_empty()
    );
}

// ===========================================================================
// 6. Scheduled evaluation
// ===========================================================================

const CANDIDATE_FIELDS: &str = r#"
    id
    ruleSetId
    ruleName
    revisionNumber
    titleId
    titleName
    libraryId
    facet
    state
    stateReason
    reasonCodes
    actionKind
    actions { heads }
    graceDays
    matchGeneration
    firstMatchedAt
    lastMatchedAt
    dueAt
    heldSince
    updatedAt
"#;

fn candidates_query() -> String {
    format!(
        "query($ruleSetId: ID, $states: [LifecycleCandidateState!]) {{
            lifecycleCandidates(
                ruleSetId: $ruleSetId
                states: $states
            ) {{{CANDIDATE_FIELDS}}}
        }}"
    )
}

const GATES_FIELDS: &str = r#"
    enabled
    actionsPaused
"#;

fn gates_query() -> String {
    format!("query {{ lifecycleInstanceGates {{{GATES_FIELDS}}} }}")
}

fn set_gates_mutation() -> String {
    format!(
        "mutation($input: SetLifecycleInstanceGatesInput!) {{
            setLifecycleInstanceGates(input: $input) {{{GATES_FIELDS}}}
        }}"
    )
}

const SET_STATE_MUTATION: &str = r#"mutation(
    $ruleSetId: ID!
    $state: LifecycleRuleState!
    $confirmation: LifecycleRuleArmingConfirmationInput
) {
    setLifecycleRuleState(ruleSetId: $ruleSetId, state: $state, confirmation: $confirmation) {
        id
        state
        editedSinceEnabled
        currentRevisionNumber
    }
}"#;

/// Set one rule's state, checking the response carries no errors.
async fn set_rule_state(
    ctx: &TestContext,
    rule_set_id: &str,
    state: &str,
    confirmation: Value,
) -> Value {
    let body = gql(
        ctx,
        SET_STATE_MUTATION,
        json!({ "ruleSetId": rule_set_id, "state": state, "confirmation": confirmation }),
    )
    .await;
    assert_no_errors(&body);
    body["data"]["setLifecycleRuleState"].clone()
}

const RUN_NOW_MUTATION: &str = r#"mutation($ruleSetId: ID) {
    runLifecycleEvaluationNow(ruleSetId: $ruleSetId) {
        started
        message
        reason
        jobRun { id jobKey triggerRefId }
    }
}"#;

const ACTIVE_JOB_RUNS_QUERY: &str = "{ activeJobRuns { id } }";

const EVALUATION_JOB_RUNS_QUERY: &str = r#"{
    recentJobRuns(filter: { jobKey: LIFECYCLE_RULE_EVALUATION, triggerSources: [MANUAL] }) {
        id
        status
        outcomeReason
        triggerRefId
        summaryJson
        progress { done total unit }
    }
}"#;

/// Ask for an evaluation of one rule, wait until the background run it
/// started has ended, and return that run.
async fn evaluate_rule(ctx: &TestContext, rule_set_id: &str) -> Value {
    let body = gql(ctx, RUN_NOW_MUTATION, json!({ "ruleSetId": rule_set_id })).await;
    assert_no_errors(&body);
    let answer = &body["data"]["runLifecycleEvaluationNow"];
    assert_eq!(answer["started"], true, "{body}");
    assert_eq!(answer["reason"], Value::Null);
    assert_eq!(answer["jobRun"]["jobKey"], "LIFECYCLE_RULE_EVALUATION");
    assert_eq!(answer["jobRun"]["triggerRefId"], rule_set_id);
    let run_id = answer["jobRun"]["id"].as_str().expect("run id");
    common::wait_until("the evaluation run to end", || async {
        let active = gql(ctx, ACTIVE_JOB_RUNS_QUERY, json!({})).await;
        assert_no_errors(&active);
        !active["data"]["activeJobRuns"]
            .as_array()
            .expect("active runs")
            .iter()
            .any(|run| run["id"] == run_id)
    })
    .await;
    let runs = gql(ctx, EVALUATION_JOB_RUNS_QUERY, json!({})).await;
    assert_no_errors(&runs);
    runs["data"]["recentJobRuns"]
        .as_array()
        .expect("evaluation runs")
        .iter()
        .find(|run| run["id"] == run_id)
        .unwrap_or_else(|| panic!("the ended run is not in the history: {runs}"))
        .clone()
}

const EXCLUSION_FIELDS: &str = r#"
    id
    ruleSetId
    titleId
    titleName
    reason
    createdBy
    createdAt
"#;

fn exclude_mutation() -> String {
    format!(
        "mutation($input: ExcludeLifecycleSubjectInput!) {{
            excludeLifecycleSubject(input: $input) {{{EXCLUSION_FIELDS}}}
        }}"
    )
}

fn exclusions_query() -> String {
    format!(
        "query($ruleSetId: ID) {{
            lifecycleExclusions(ruleSetId: $ruleSetId) {{{EXCLUSION_FIELDS}}}
        }}"
    )
}

const REMOVE_EXCLUSION_MUTATION: &str = r#"mutation($id: ID!) {
    removeLifecycleExclusion(id: $id) { id }
}"#;

const EVALUATION_RUNS_QUERY: &str = r#"query($ruleSetId: ID) {
    lifecycleEvaluationRuns(ruleSetId: $ruleSetId, limit: 10) {
        id
        ruleSetId
        revisionNumber
        status
        startedAt
        finishedAt
        evaluatedCount
        matchedCount
        noMatchCount
        unknownCount
        errorCount
        durationMs
        error
    }
}"#;

/// Register the four gate definitions the way service bootstrap does. The test
/// harness builds its stores directly rather than running bootstrap, and a
/// settings write against an unregistered key is refused by the store.
async fn seed_lifecycle_gate_definitions(ctx: &TestContext) {
    let seeds = [
        "lifecycle.gate.evaluation",
        "lifecycle.gate.result_display",
        "lifecycle.gate.reversible_effects",
        "lifecycle.gate.destructive_effects",
    ]
    .into_iter()
    .map(
        |key_name| scryer_infrastructure_sql::types::SettingDefinitionSeed {
            category: "general".into(),
            scope: "system".into(),
            key_name: key_name.into(),
            data_type: "boolean".into(),
            default_value_json: "false".into(),
            is_sensitive: false,
            validation_json: None,
        },
    )
    .collect();

    ctx.settings_store
        .batch_ensure_setting_definitions(seeds)
        .await
        .expect("seed lifecycle gate definitions");
}

/// Put one rule in dry run and switch lifecycle on: both are always
/// deliberate, separate steps, which is the whole point of shipping dark.
async fn arm_rule_and_gate(ctx: &TestContext, rule_set_id: &str) {
    seed_lifecycle_gate_definitions(ctx).await;
    let dry_run = set_rule_state(ctx, rule_set_id, "DRY_RUN", Value::Null).await;
    assert_eq!(dry_run["state"], "DRY_RUN");

    let gates = gql(
        ctx,
        &set_gates_mutation(),
        json!({ "input": { "enabled": true } }),
    )
    .await;
    assert_no_errors(&gates);
    let switched = &gates["data"]["setLifecycleInstanceGates"];
    assert_eq!(switched["enabled"], true);
    assert_eq!(
        switched["actionsPaused"], true,
        "enabling never unpauses actions"
    );
}

#[tokio::test]
async fn lifecycle_evaluation_is_dark_until_both_the_rule_and_the_gate_are_armed() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-dark-1", "Monitored Movie", true).await;
    let detail = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    seed_lifecycle_gate_definitions(&ctx).await;

    // Gate off: the run is refused and says so rather than silently doing
    // nothing.
    let gated = gql(&ctx, RUN_NOW_MUTATION, json!({ "ruleSetId": rule_set_id })).await;
    assert_no_errors(&gated);
    assert_eq!(gated["data"]["runLifecycleEvaluationNow"]["started"], false);
    assert!(
        gated["data"]["runLifecycleEvaluationNow"]["message"]
            .as_str()
            .expect("message")
            .contains("gate is off")
    );
    assert_eq!(
        gated["data"]["runLifecycleEvaluationNow"]["reason"],
        "LIFECYCLE_EVALUATION_GATE_DISABLED"
    );
    assert_eq!(
        gated["data"]["runLifecycleEvaluationNow"]["jobRun"],
        Value::Null
    );

    // Lifecycle on, rule still disabled: still nothing.
    let gates = gql(
        &ctx,
        &set_gates_mutation(),
        json!({ "input": { "enabled": true } }),
    )
    .await;
    assert_no_errors(&gates);
    let disabled = gql(&ctx, RUN_NOW_MUTATION, json!({ "ruleSetId": rule_set_id })).await;
    assert_no_errors(&disabled);
    assert_eq!(
        disabled["data"]["runLifecycleEvaluationNow"]["started"],
        false
    );
    assert_eq!(
        disabled["data"]["runLifecycleEvaluationNow"]["reason"],
        "LIFECYCLE_RULE_DISABLED"
    );

    let candidates = gql(&ctx, &candidates_query(), json!({})).await;
    assert_no_errors(&candidates);
    assert!(
        candidates["data"]["lifecycleCandidates"]
            .as_array()
            .expect("candidates")
            .is_empty(),
        "nothing may be recorded while either switch is off"
    );
}

#[tokio::test]
async fn a_dry_run_rule_records_a_candidate_shown_only_while_lifecycle_is_on() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-shadow-1", "Monitored Movie", true).await;
    seed_title(&ctx, "title-shadow-2", "Unmonitored Movie", false).await;
    let detail = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    arm_rule_and_gate(&ctx, &rule_set_id).await;

    let run = evaluate_rule(&ctx, &rule_set_id).await;
    assert_eq!(run["status"], "COMPLETED", "{run}");
    assert_eq!(run["outcomeReason"], Value::Null);
    assert_eq!(run["triggerRefId"], rule_set_id.as_str());
    assert_eq!(
        run["progress"],
        json!({ "done": 2, "total": 2, "unit": "TITLES" })
    );
    assert_eq!(run["summaryJson"]["titlesEvaluated"], 2, "{run}");
    assert_eq!(run["summaryJson"]["candidatesCreated"], 1, "{run}");

    let shown = gql(
        &ctx,
        &candidates_query(),
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&shown);
    let candidates = shown["data"]["lifecycleCandidates"]
        .as_array()
        .expect("candidates");
    assert_eq!(candidates.len(), 1, "{shown}");
    let candidate = &candidates[0];
    assert_eq!(candidate["titleId"], "title-shadow-1");
    assert_eq!(candidate["titleName"], "Monitored Movie");
    assert_eq!(candidate["ruleName"], "Stale movies");
    assert_eq!(candidate["state"], "OBSERVING");
    assert_eq!(candidate["stateReason"], "first_match");
    assert_eq!(candidate["actionKind"], "ACTION_SEQUENCE");
    assert_eq!(candidate["actions"]["heads"], json!(["DELETE_TITLE"]));
    assert_eq!(candidate["matchGeneration"], 1);
    assert_eq!(candidate["revisionNumber"], 1);
    assert_eq!(candidate["graceDays"], 0);
    assert_eq!(candidate["heldSince"], Value::Null);
    assert_eq!(
        candidate["dueAt"], candidate["firstMatchedAt"],
        "a zero-day grace period is due the moment it matches"
    );
    assert_eq!(candidate["libraryId"], movie_library_id());

    // Re-running is idempotent: the same candidate is reused, not duplicated.
    evaluate_rule(&ctx, &rule_set_id).await;
    let after = gql(
        &ctx,
        &candidates_query(),
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&after);
    let after_candidates = after["data"]["lifecycleCandidates"]
        .as_array()
        .expect("candidates");
    assert_eq!(after_candidates.len(), 1);
    assert_eq!(after_candidates[0]["id"], candidate["id"]);
    assert_eq!(
        after_candidates[0]["firstMatchedAt"], candidate["firstMatchedAt"],
        "a repeat match must never restart the grace clock"
    );

    // Filtering by state reaches the same row through the pinned enum.
    let by_state = gql(
        &ctx,
        &candidates_query(),
        json!({ "states": ["OBSERVING"] }),
    )
    .await;
    assert_no_errors(&by_state);
    assert_eq!(
        by_state["data"]["lifecycleCandidates"]
            .as_array()
            .expect("candidates")
            .len(),
        1
    );

    let runs = gql(
        &ctx,
        EVALUATION_RUNS_QUERY,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&runs);
    let run_rows = runs["data"]["lifecycleEvaluationRuns"]
        .as_array()
        .expect("runs");
    assert_eq!(run_rows.len(), 2, "one row per rule per pass");
    let newest = &run_rows[0];
    assert_eq!(newest["ruleSetId"], rule_set_id.as_str());
    assert_eq!(newest["status"], "succeeded");
    assert_eq!(newest["evaluatedCount"], 2);
    assert_eq!(newest["matchedCount"], 1);
    assert_eq!(newest["noMatchCount"], 1);
    assert_eq!(newest["unknownCount"], 0);
    assert_eq!(newest["errorCount"], 0);
    assert_eq!(newest["error"], Value::Null);
    assert_ne!(newest["finishedAt"], Value::Null);

    // Switching lifecycle off hides the results even from a caller that may
    // manage catalog settings.
    let off = gql(
        &ctx,
        &set_gates_mutation(),
        json!({ "input": { "enabled": false } }),
    )
    .await;
    assert_no_errors(&off);
    let hidden = gql(&ctx, &candidates_query(), json!({})).await;
    assert_no_errors(&hidden);
    assert!(
        hidden["data"]["lifecycleCandidates"]
            .as_array()
            .expect("candidates")
            .is_empty()
    );
}

#[tokio::test]
async fn an_exclusion_round_trips_and_closes_the_candidate_it_covers() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-excl-1", "Hands Off", true).await;
    let detail = create_rule(&ctx, "Stale movies", MONITORED_SOURCE).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    arm_rule_and_gate(&ctx, &rule_set_id).await;
    evaluate_rule(&ctx, &rule_set_id).await;

    let excluded = gql(
        &ctx,
        &exclude_mutation(),
        json!({
            "input": {
                "titleId": "title-excl-1",
                "reason": "operator pinned",
            }
        }),
    )
    .await;
    assert_no_errors(&excluded);
    let exclusion = &excluded["data"]["excludeLifecycleSubject"];
    assert_eq!(exclusion["titleId"], "title-excl-1");
    assert_eq!(exclusion["titleName"], "Hands Off");
    assert_eq!(exclusion["reason"], "operator pinned");
    assert_eq!(
        exclusion["ruleSetId"],
        Value::Null,
        "an exclusion with no rule is global"
    );
    let exclusion_id = exclusion["id"].as_str().expect("exclusion id").to_string();

    // A global exclusion is part of what applies to every rule.
    let listed = gql(
        &ctx,
        &exclusions_query(),
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&listed);
    assert_eq!(
        listed["data"]["lifecycleExclusions"]
            .as_array()
            .expect("exclusions")
            .len(),
        1
    );

    evaluate_rule(&ctx, &rule_set_id).await;
    let candidates = gql(
        &ctx,
        &candidates_query(),
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&candidates);
    let rows = candidates["data"]["lifecycleCandidates"]
        .as_array()
        .expect("candidates");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "EXCLUDED");
    assert_eq!(rows[0]["stateReason"], "excluded");

    let removed = gql(
        &ctx,
        REMOVE_EXCLUSION_MUTATION,
        json!({ "id": exclusion_id }),
    )
    .await;
    assert_no_errors(&removed);
    assert_eq!(
        removed["data"]["removeLifecycleExclusion"]["id"],
        exclusion_id.as_str()
    );
    let after = gql(&ctx, &exclusions_query(), json!({})).await;
    assert_no_errors(&after);
    assert!(
        after["data"]["lifecycleExclusions"]
            .as_array()
            .expect("exclusions")
            .is_empty()
    );
}

#[tokio::test]
async fn the_instance_switches_round_trip_and_default_to_off() {
    let ctx = TestContext::new().await;
    seed_lifecycle_gate_definitions(&ctx).await;

    let initial = gql(&ctx, &gates_query(), json!({})).await;
    assert_no_errors(&initial);
    let gates = &initial["data"]["lifecycleInstanceGates"];
    assert_eq!(gates["enabled"], false, "lifecycle must ship off");
    assert_eq!(gates["actionsPaused"], true, "actions must ship paused");

    let unpaused = gql(
        &ctx,
        &set_gates_mutation(),
        json!({ "input": { "actionsPaused": false } }),
    )
    .await;
    assert_no_errors(&unpaused);

    // An omitted switch stays exactly as stored.
    let enabled = gql(
        &ctx,
        &set_gates_mutation(),
        json!({ "input": { "enabled": true } }),
    )
    .await;
    assert_no_errors(&enabled);
    let updated = &enabled["data"]["setLifecycleInstanceGates"];
    assert_eq!(updated["enabled"], true);
    assert_eq!(updated["actionsPaused"], false);

    let reread = gql(&ctx, &gates_query(), json!({})).await;
    assert_no_errors(&reread);
    assert_eq!(
        reread["data"]["lifecycleInstanceGates"],
        enabled["data"]["setLifecycleInstanceGates"]
    );
}

#[tokio::test]
async fn the_evaluation_surface_is_permission_gated() {
    let ctx = TestContext::new().await;
    let denied = create_unprivileged_user(&ctx, "lifecycle-evaluation-denied").await;

    for (query, variables) in [
        (candidates_query(), json!({})),
        (exclusions_query(), json!({})),
        (gates_query(), json!({})),
    ] {
        let body = gql_as(&ctx, &query, variables, &denied).await;
        assert_error_contains(&body, "unauthorized");
    }

    let runs = gql_as(&ctx, EVALUATION_RUNS_QUERY, json!({}), &denied).await;
    assert_error_contains(&runs, "unauthorized");

    let triggered = gql_as(&ctx, RUN_NOW_MUTATION, json!({}), &denied).await;
    assert_error_contains(&triggered, "unauthorized");

    let excluded = gql_as(
        &ctx,
        &exclude_mutation(),
        json!({ "input": { "titleId": "title-1" } }),
        &denied,
    )
    .await;
    assert_error_contains(&excluded, "unauthorized");
}

// ── Action execution ────────────────────────────────────────────────────────

const RUN_HANDLER_MUTATION: &str = r#"mutation($ruleSetId: ID) {
    runLifecycleActionHandlerNow(ruleSetId: $ruleSetId) { started message }
}"#;

const ACTION_RUNS_QUERY: &str = r#"query($ruleSetId: ID) {
    lifecycleActionRuns(ruleSetId: $ruleSetId, limit: 10) {
        id
        ruleSetId
        candidateId
        titleId
        titleName
        actionKind
        attempt
        status
        holdReason
        error
        startedAt
        finishedAt
    }
}"#;

/// Put a rule in dry run, switch lifecycle on and unpause actions. Every
/// step is its own deliberate mutation, mirroring how an operator arms the
/// real thing.
async fn observe_rule_with_gates(ctx: &TestContext, rule_set_id: &str) {
    seed_lifecycle_gate_definitions(ctx).await;
    set_rule_state(ctx, rule_set_id, "DRY_RUN", Value::Null).await;
    let gates = gql(
        ctx,
        &set_gates_mutation(),
        json!({ "input": { "enabled": true, "actionsPaused": false } }),
    )
    .await;
    assert_no_errors(&gates);
}

/// The handler trigger runs in the background; poll the candidate until it
/// reaches `state`. The deadline is a hang guard only.
async fn wait_for_candidate_state(ctx: &TestContext, rule_set_id: &str, state: &str) -> Value {
    let deadline = tokio::time::Instant::now() + common::WAIT_UNTIL_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        let shown = gql(
            ctx,
            &candidates_query(),
            json!({ "ruleSetId": rule_set_id, "states": [state] }),
        )
        .await;
        assert_no_errors(&shown);
        let rows = shown["data"]["lifecycleCandidates"]
            .as_array()
            .expect("candidates")
            .clone();
        if let Some(row) = rows.first() {
            return row.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let last = gql(
        ctx,
        &candidates_query(),
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    let runs = gql(ctx, ACTION_RUNS_QUERY, json!({"ruleSetId": rule_set_id})).await;
    panic!("candidate never reached state {state} for rule {rule_set_id}: {last}; runs={runs}");
}

#[tokio::test]
async fn enabling_a_delete_rule_requires_the_reviewed_revision_and_explicit_library_scope() {
    let ctx = TestContext::new().await;
    let detail = create_rule(&ctx, "Review deletion", MONITORED_SOURCE).await;
    let id = detail["ruleSet"]["id"].as_str().unwrap();
    for confirmation in [
        Value::Null,
        json!({ "revisionNumber": 2, "libraryIds": [], "candidateCount": 0 }),
        json!({ "revisionNumber": 1, "libraryIds": ["different-library"], "candidateCount": 0 }),
    ] {
        let response = gql(
            &ctx,
            SET_STATE_MUTATION,
            json!({ "ruleSetId": id, "state": "ENABLED", "confirmation": confirmation }),
        )
        .await;
        assert_eq!(
            error_reason(&response),
            "LIFECYCLE_ARM_CONFIRMATION_STALE",
            "{response}"
        );
    }
    let enabled = set_rule_state(
        &ctx,
        id,
        "ENABLED",
        json!({ "revisionNumber": 1, "libraryIds": [], "candidateCount": 0 }),
    )
    .await;
    assert_eq!(enabled["state"], "ENABLED");
    assert_eq!(enabled["editedSinceEnabled"], false);
    let dry_run = set_rule_state(&ctx, id, "DRY_RUN", Value::Null).await;
    assert_eq!(dry_run["state"], "DRY_RUN");

    // Editing an enabled rule drops it back to dry run and says why.
    set_rule_state(
        &ctx,
        id,
        "ENABLED",
        json!({ "revisionNumber": 1, "libraryIds": [], "candidateCount": 0 }),
    )
    .await;
    let edited = gql(
        &ctx,
        &update_source_mutation(),
        json!({ "input": {
            "id": id,
            "regoSource": MONITORED_SOURCE,
            "graceDays": 3,
        }}),
    )
    .await;
    assert_no_errors(&edited);
    let rule = &edited["data"]["updateLifecycleRuleSource"]["ruleSet"];
    assert_eq!(rule["state"], "DRY_RUN");
    assert_eq!(rule["editedSinceEnabled"], true);
}

#[tokio::test]
async fn the_full_destructive_journey_removes_a_matching_title() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-doomed", "Doomed Movie", true).await;
    let root = tempfile::tempdir().expect("lifecycle fixture root");
    let library =
        scryer_application::LibraryRepository::get_by_id(&ctx.libraries, &movie_library_id())
            .await
            .unwrap()
            .unwrap();
    scryer_application::LibraryRepository::update(
        &ctx.libraries,
        &library.id,
        library.name,
        library.slug,
        vec![scryer_application::LibraryRootDraft {
            id: None,
            path: root.path().to_string_lossy().into_owned(),
            is_default: true,
        }],
    )
    .await
    .expect("configure isolated lifecycle root");
    let folder = root.path().join("Doomed Movie");
    std::fs::create_dir(&folder).expect("create title folder");
    ctx.titles
        .set_folder_path("title-doomed", folder.to_str().unwrap())
        .await
        .expect("record title folder ownership");
    let media_path = folder.join("Doomed.Movie.mkv");
    std::fs::write(&media_path, b"video").expect("write owned media");
    scryer_application::MediaFileRepository::insert_media_file(
        &ctx.media_files,
        &scryer_application::InsertMediaFileInput {
            title_id: "title-doomed".into(),
            file_path: media_path.to_string_lossy().into_owned(),
            size_bytes: 5,
            ..Default::default()
        },
    )
    .await
    .expect("record owned media");
    let unrelated = root.path().join("unrelated.txt");
    std::fs::write(&unrelated, b"preserved").expect("write unrelated file");
    let detail = create_rule(&ctx, "Retire watched", MONITORED_SOURCE).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    observe_rule_with_gates(&ctx, &rule_set_id).await;

    evaluate_rule(&ctx, &rule_set_id).await;

    // Enabling a delete rule demands the acknowledged candidate count, and a
    // mismatch names the real count so the client can re-present it.
    let mismatch = gql(
        &ctx,
        SET_STATE_MUTATION,
        json!({ "ruleSetId": rule_set_id, "state": "ENABLED",
            "confirmation": { "revisionNumber": 1, "libraryIds": [], "candidateCount": 7 } }),
    )
    .await;
    assert_eq!(
        error_reason(&mismatch),
        "LIFECYCLE_ARM_COUNT_MISMATCH",
        "{mismatch}"
    );
    assert_eq!(
        mismatch["errors"][0]["extensions"]["currentCount"], 1,
        "{mismatch}"
    );

    let armed = set_rule_state(
        &ctx,
        &rule_set_id,
        "ENABLED",
        json!({ "revisionNumber": 1, "libraryIds": [], "candidateCount": 1 }),
    )
    .await;
    assert_eq!(armed["state"], "ENABLED");

    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);
    assert_eq!(
        handled["data"]["runLifecycleActionHandlerNow"]["started"],
        true
    );

    let candidate = wait_for_candidate_state(&ctx, &rule_set_id, "SUCCEEDED").await;
    assert_eq!(candidate["stateReason"], "action_succeeded");

    let gone = ctx
        .titles
        .get_by_id("title-doomed")
        .await
        .expect("read title");
    assert!(gone.is_none(), "the title must be removed by the action");
    assert!(!media_path.exists(), "the action removes the owned media");
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"preserved");

    let runs = gql(&ctx, ACTION_RUNS_QUERY, json!({ "ruleSetId": rule_set_id })).await;
    assert_no_errors(&runs);
    let rows = runs["data"]["lifecycleActionRuns"]
        .as_array()
        .expect("runs");
    assert_eq!(rows.len(), 1, "{runs}");
    assert_eq!(rows[0]["status"], "succeeded");
    assert_eq!(rows[0]["actionKind"], "ACTION_SEQUENCE");
    assert_eq!(rows[0]["attempt"], 1);
    assert_ne!(rows[0]["finishedAt"], Value::Null);
}

#[tokio::test]
async fn a_reversible_unmonitor_journey_needs_no_confirmation() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-unmon", "Stale Movie", true).await;
    let detail = create_rule(&ctx, "Unmonitor stale", MONITORED_UNMONITOR).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    observe_rule_with_gates(&ctx, &rule_set_id).await;

    let armed = set_rule_state(&ctx, &rule_set_id, "ENABLED", Value::Null).await;
    assert_eq!(armed["state"], "ENABLED");

    evaluate_rule(&ctx, &rule_set_id).await;
    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);

    let candidate = wait_for_candidate_state(&ctx, &rule_set_id, "SUCCEEDED").await;
    assert_eq!(candidate["stateReason"], "action_succeeded");

    let title = ctx
        .titles
        .get_by_id("title-unmon")
        .await
        .expect("read title")
        .expect("title survives an unmonitor");
    assert!(!title.monitored, "the action must unmonitor the title");
}

#[tokio::test]
async fn a_subject_that_stopped_matching_is_canceled_before_it_is_acted_on() {
    let ctx = TestContext::new().await;
    seed_title(&ctx, "title-kept", "Rewatched Movie", true).await;
    let detail = create_rule(&ctx, "Retire watched", MONITORED_SOURCE).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    observe_rule_with_gates(&ctx, &rule_set_id).await;
    evaluate_rule(&ctx, &rule_set_id).await;
    set_rule_state(
        &ctx,
        &rule_set_id,
        "ENABLED",
        json!({ "revisionNumber": 1, "libraryIds": [], "candidateCount": 1 }),
    )
    .await;

    // The subject stops matching after the first evaluation. Acting now
    // evaluates the rule again first, and that evaluation cancels the
    // candidate rather than letting it delete.
    ctx.titles
        .update_monitored("title-kept", false)
        .await
        .expect("unmonitor title");

    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);

    let candidate = wait_for_candidate_state(&ctx, &rule_set_id, "CANCELED").await;
    assert_eq!(candidate["stateReason"], "no_match");

    let survivor = ctx
        .titles
        .get_by_id("title-kept")
        .await
        .expect("read title");
    assert!(
        survivor.is_some(),
        "a canceled candidate must not delete the title"
    );
}

// ── Tag actions ─────────────────────────────────────────────────────────────

const DEFINE_TAG_MUTATION: &str = r#"mutation($input: CreateTitleTagDefinitionInput!) {
    createTitleTagDefinition(input: $input) { definition { id label } }
}"#;

const DELETE_TAG_MUTATION: &str = r#"mutation($id: ID!) {
    deleteTitleTagDefinition(id: $id) { id label }
}"#;

/// Define a tag in the registry and return its id. Every tag write, by a rule
/// or by a person, is refused unless the label is defined here first.
async fn define_tag(ctx: &TestContext, label: &str) -> String {
    let body = gql(
        ctx,
        DEFINE_TAG_MUTATION,
        json!({ "input": { "label": label } }),
    )
    .await;
    assert_no_errors(&body);
    body["data"]["createTitleTagDefinition"]["definition"]["id"]
        .as_str()
        .expect("tag id")
        .to_string()
}

/// Seed a title that already carries `tags`, through the repository, so the
/// fixture does not depend on the assignment path it is testing around.
async fn seed_tagged_title(ctx: &TestContext, id: &str, name: &str, tags: &[&str]) -> Title {
    let title = seed_title(ctx, id, name, true).await;
    TitleRepository::update_metadata(
        &ctx.titles,
        id,
        None,
        None,
        Some(tags.iter().map(|tag| (*tag).to_string()).collect()),
        None,
    )
    .await
    .expect("seed title tags");
    title
}

/// Arm one tag rule and run a full evaluate-then-handle pass over it.
async fn run_tag_rule(ctx: &TestContext, rule_set_id: &str) {
    observe_rule_with_gates(ctx, rule_set_id).await;
    evaluate_rule(ctx, rule_set_id).await;
    set_rule_state(ctx, rule_set_id, "ENABLED", Value::Null).await;
}

#[tokio::test]
async fn a_tag_rule_writes_the_label_through_the_normal_assignment_path() {
    let ctx = TestContext::new().await;
    define_tag(&ctx, "needs review").await;
    seed_title(&ctx, "title-untagged", "Untagged Movie", true).await;
    let detail = create_rule(&ctx, "Flag for review", &add_tag_source("needs review")).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    assert_eq!(detail["declaredActions"]["heads"], json!(["ADD_TAGS"]));
    assert_eq!(
        detail["declaredActions"]["addTags"],
        json!(["needs review"])
    );

    run_tag_rule(&ctx, &rule_set_id).await;
    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);

    let candidate = wait_for_candidate_state(&ctx, &rule_set_id, "SUCCEEDED").await;
    assert_eq!(candidate["stateReason"], "action_succeeded");

    let title = ctx
        .titles
        .get_by_id("title-untagged")
        .await
        .expect("read title")
        .expect("a tag write never removes the title");
    assert!(
        title.tags.iter().any(|tag| tag == "needs review"),
        "{:?}",
        title.tags
    );
}

#[tokio::test]
async fn a_tag_rule_whose_postcondition_already_holds_reports_already_satisfied() {
    let ctx = TestContext::new().await;
    define_tag(&ctx, "needs review").await;
    seed_tagged_title(&ctx, "title-tagged", "Tagged Movie", &["needs review"]).await;
    let detail = create_rule(&ctx, "Flag for review", &add_tag_source("needs review")).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();

    run_tag_rule(&ctx, &rule_set_id).await;
    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);

    // The sequence as a whole succeeds; its one step records that the label
    // was already there, so nothing was written.
    wait_for_candidate_state(&ctx, &rule_set_id, "SUCCEEDED").await;
    let runs = gql(
        &ctx,
        r#"query($ruleSetId: ID) {
            lifecycleActionRuns(ruleSetId: $ruleSetId, limit: 10) {
                actionKind
                sequenceSteps { step { kind } run { state } }
            }
        }"#,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&runs);
    let run = &runs["data"]["lifecycleActionRuns"][0];
    assert_eq!(run["actionKind"], "ACTION_SEQUENCE", "{runs}");
    let steps = run["sequenceSteps"].as_array().expect("steps");
    assert_eq!(steps.len(), 1, "{runs}");
    assert_eq!(steps[0]["run"]["state"], "already_satisfied", "{runs}");
    let title = ctx
        .titles
        .get_by_id("title-tagged")
        .await
        .expect("read title")
        .expect("title survives");
    assert_eq!(title.tags, vec!["needs review".to_string()]);
}

#[tokio::test]
async fn a_tag_rule_holds_when_its_label_was_deleted_after_authoring() {
    let ctx = TestContext::new().await;
    let tag_id = define_tag(&ctx, "needs review").await;
    seed_title(&ctx, "title-orphaned", "Orphaned Movie", true).await;
    let detail = create_rule(&ctx, "Flag for review", &add_tag_source("needs review")).await;
    let rule_set_id = detail["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    run_tag_rule(&ctx, &rule_set_id).await;

    // The administrator retires the tag between authoring and execution. The
    // rule is still stored, still armed, and now names a vocabulary the
    // instance no longer has.
    let deleted = gql(&ctx, DELETE_TAG_MUTATION, json!({ "id": tag_id })).await;
    assert_no_errors(&deleted);

    let handled = gql(
        &ctx,
        RUN_HANDLER_MUTATION,
        json!({ "ruleSetId": rule_set_id }),
    )
    .await;
    assert_no_errors(&handled);

    let candidate = wait_for_candidate_state(&ctx, &rule_set_id, "BLOCKED").await;
    assert_eq!(candidate["stateReason"], "tag_not_defined");
    let title = ctx
        .titles
        .get_by_id("title-orphaned")
        .await
        .expect("read title")
        .expect("title survives");
    assert!(
        title.tags.is_empty(),
        "a held candidate must write nothing: {:?}",
        title.tags
    );
}

#[tokio::test]
async fn two_rules_writing_opposite_tag_patches_hold_both_candidates() {
    let ctx = TestContext::new().await;
    define_tag(&ctx, "needs review").await;
    seed_tagged_title(
        &ctx,
        "title-contested",
        "Contested Movie",
        &["needs review"],
    )
    .await;

    let adder = create_rule(&ctx, "Flag for review", &add_tag_source("needs review")).await;
    let adder_id = adder["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();
    let remover = create_rule(
        &ctx,
        "Clear review flag",
        &remove_tag_source("needs review"),
    )
    .await;
    let remover_id = remover["ruleSet"]["id"]
        .as_str()
        .expect("rule id")
        .to_string();

    run_tag_rule(&ctx, &adder_id).await;
    run_tag_rule(&ctx, &remover_id).await;

    for rule_set_id in [&adder_id, &remover_id] {
        let handled = gql(
            &ctx,
            RUN_HANDLER_MUTATION,
            json!({ "ruleSetId": rule_set_id }),
        )
        .await;
        assert_no_errors(&handled);
    }

    for rule_set_id in [&adder_id, &remover_id] {
        let candidate = wait_for_candidate_state(&ctx, rule_set_id, "BLOCKED").await;
        assert_eq!(
            candidate["stateReason"], "tag_patch_conflict",
            "both sides hold rather than letting rule order decide"
        );
    }

    let title = ctx
        .titles
        .get_by_id("title-contested")
        .await
        .expect("read title")
        .expect("title survives");
    assert_eq!(
        title.tags,
        vec!["needs review".to_string()],
        "neither side wrote anything"
    );
}

#[tokio::test]
async fn a_tag_action_naming_an_undefined_label_is_refused_at_authoring_time() {
    let ctx = TestContext::new().await;
    let refused = gql(
        &ctx,
        &create_mutation(),
        json!({
            "input": {
                "name": "Flag for review",
                "regoSource": add_tag_source("never defined"),
            }
        }),
    )
    .await;
    assert_eq!(
        error_reason(&refused),
        "CATALOG_NOT_DEFINED_TAG",
        "{refused}"
    );
}
