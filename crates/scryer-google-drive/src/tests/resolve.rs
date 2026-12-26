use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, ResponseTemplate};

use super::{Fake, google_error, item};
use crate::DriveError;

/// Answers one exact search; any other query gets a 404 from the fake, so the
/// escaping is checked byte for byte.
async fn search(fake: &Fake, query: &str, found: Vec<Value>, times: u64) {
    Mock::given(method("GET"))
        .and(path("/drive/v3/files"))
        .and(query_param("q", query))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": found})))
        .expect(times)
        .mount(&fake.server)
        .await;
}

fn in_folder(name: &str, parent: &str) -> String {
    format!("name = '{name}' and '{parent}' in parents and trashed = false")
}

async fn file_by_id(fake: &Fake, id: &str, name: &str, parent: &str) {
    Mock::given(path(format!("/drive/v3/files/{id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": id, "name": name, "mimeType": "video/x-matroska", "parents": [parent]
        })))
        .mount(&fake.server)
        .await;
}

async fn root_folder(fake: &Fake, drive_id: Option<&str>) {
    let mut root = item("root", "Films", "folder");
    if let Some(drive_id) = drive_id {
        root["driveId"] = Value::from(drive_id);
    }
    Mock::given(path("/drive/v3/files/root"))
        .respond_with(ResponseTemplate::new(200).set_body_json(root))
        .mount(&fake.server)
        .await;
}

async fn ready() -> Fake {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    root_folder(&fake, None).await;
    fake
}

#[tokio::test]
async fn resolves_a_path_and_caches_folders_only_for_the_batch() {
    let fake = ready().await;
    search(
        &fake,
        &in_folder("Action", "root"),
        vec![item("dir", "Action", "folder")],
        2,
    )
    .await;
    search(
        &fake,
        &in_folder("a.mkv", "dir"),
        vec![item("f1", "a.mkv", "file")],
        2,
    )
    .await;
    search(
        &fake,
        &in_folder("b.mkv", "dir"),
        vec![item("f2", "b.mkv", "file")],
        1,
    )
    .await;
    file_by_id(&fake, "f1", "a.mkv", "dir").await;
    file_by_id(&fake, "f2", "b.mkv", "dir").await;
    let client = fake.client();

    let mut batch = client.path_resolver("root").unwrap();
    assert_eq!(batch.resolve("Action/a.mkv").await.unwrap().id, "f1");
    assert_eq!(batch.resolve("Action/b.mkv").await.unwrap().id, "f2");
    let mut next_batch = client.path_resolver("root").unwrap();
    assert_eq!(next_batch.resolve("Action/a.mkv").await.unwrap().id, "f1");

    assert_eq!(fake.requests_to("/drive/v3/files/f1").await.len(), 2);
}

#[tokio::test]
async fn quotes_and_backslashes_are_escaped() {
    let fake = ready().await;
    let name = r"Ocean's \ 11.mkv";
    search(
        &fake,
        &in_folder(r"Ocean\'s \\ 11.mkv", "root"),
        vec![item("f1", name, "file")],
        1,
    )
    .await;
    file_by_id(&fake, "f1", name, "root").await;

    let client = fake.client();
    let found = client.path_resolver("root").unwrap().resolve(name).await;

    assert_eq!(found.unwrap().id, "f1");
}

#[tokio::test]
async fn names_match_across_unicode_normalization_forms() {
    let composed = "Am\u{e9}lie.mkv";
    let decomposed = "Ame\u{301}lie.mkv";
    let query = format!(
        "(name = '{composed}' or name = '{decomposed}') and 'root' in parents and trashed = false"
    );
    for (asked, stored) in [(composed, decomposed), (decomposed, composed)] {
        let fake = ready().await;
        search(&fake, &query, vec![item("f1", stored, "file")], 1).await;
        file_by_id(&fake, "f1", stored, "root").await;

        let client = fake.client();
        let found = client.path_resolver("root").unwrap().resolve(asked).await;

        assert_eq!(found.unwrap().id, "f1");
    }
}

#[tokio::test]
async fn missing_repeated_shortcut_and_case_are_refused() {
    let cases: [(Vec<Value>, DriveError); 4] = [
        (vec![], DriveError::SourceNotFound { segment: 1 }),
        (
            vec![item("a", "x", "file"), item("b", "x", "file")],
            DriveError::NameAmbiguous {
                segment: 1,
                matches: 2,
            },
        ),
        (
            vec![item("a", "x", "shortcut")],
            DriveError::ShortcutNotFollowed { segment: 1 },
        ),
        // Drive may answer without regard to case; the exact name decides.
        (
            vec![item("a", "X", "file")],
            DriveError::SourceNotFound { segment: 1 },
        ),
    ];
    for (found, expected) in cases {
        let fake = ready().await;
        search(&fake, &in_folder("x", "root"), found, 1).await;

        let client = fake.client();
        let error = client.path_resolver("root").unwrap().resolve("x").await;

        assert_eq!(error.unwrap_err(), expected);
    }
}

#[tokio::test]
async fn a_repeated_name_split_over_pages_is_still_ambiguous() {
    let fake = ready().await;
    Mock::given(path("/drive/v3/files"))
        .and(query_param("pageToken", "n2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"files": [item("b", "x", "file")]})),
        )
        .with_priority(1)
        .mount(&fake.server)
        .await;
    Mock::given(path("/drive/v3/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files": [item("a", "x", "file")], "nextPageToken": "n2"})),
        )
        .mount(&fake.server)
        .await;

    let client = fake.client();
    let error = client.path_resolver("root").unwrap().resolve("x").await;

    assert_eq!(
        error.unwrap_err(),
        DriveError::NameAmbiguous {
            segment: 1,
            matches: 2
        }
    );
}

#[tokio::test]
async fn a_search_with_endless_pages_is_refused() {
    let fake = ready().await;
    Mock::given(path("/drive/v3/files"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"files": [], "nextPageToken": "again"})),
        )
        .expect(10)
        .mount(&fake.server)
        .await;

    let client = fake.client();
    let error = client.path_resolver("root").unwrap().resolve("x").await;

    assert_eq!(error.unwrap_err(), DriveError::ListingIncomplete);
}

#[tokio::test]
async fn the_parts_in_the_middle_must_be_folders() {
    for (kind, expected) in [
        ("file", DriveError::SourceNotFound { segment: 1 }),
        ("shortcut", DriveError::ShortcutNotFollowed { segment: 1 }),
    ] {
        let fake = ready().await;
        search(
            &fake,
            &in_folder("d", "root"),
            vec![item("d1", "d", kind)],
            1,
        )
        .await;

        let client = fake.client();
        let error = client.path_resolver("root").unwrap().resolve("d/x").await;

        assert_eq!(error.unwrap_err(), expected);
    }
}

#[tokio::test]
async fn the_file_is_read_again_by_id() {
    let gone = google_error(404, "notFound");
    let renamed = ResponseTemplate::new(200).set_body_json(item("f1", "y", "file"));
    let trashed = ResponseTemplate::new(200).set_body_json(json!({
        "id": "f1", "name": "x", "mimeType": "video/x-matroska",
        "parents": ["root"], "trashed": true
    }));
    for answer in [gone, renamed, trashed] {
        let fake = ready().await;
        search(
            &fake,
            &in_folder("x", "root"),
            vec![item("f1", "x", "file")],
            1,
        )
        .await;
        Mock::given(path("/drive/v3/files/f1"))
            .respond_with(answer)
            .mount(&fake.server)
            .await;

        let client = fake.client();
        let error = client.path_resolver("root").unwrap().resolve("x").await;

        assert_eq!(
            error.unwrap_err(),
            DriveError::SourceNotFound { segment: 1 }
        );
    }
}

#[tokio::test]
async fn paths_that_leave_the_root_are_refused() {
    let fake = Fake::start().await;
    fake.tokens(0).await;
    let client = fake.client();
    let mut batch = client.path_resolver("root").unwrap();

    for path in ["", "/a", "a/", "a//b", "..", "a/../b", "."] {
        assert_eq!(
            batch.resolve(path).await.unwrap_err(),
            DriveError::RequestInvalid,
            "{path}"
        );
    }
}

/// The default corpus of a search is what the account has touched: a homonym
/// outside it would be missed.
#[tokio::test]
async fn a_shared_drive_is_searched_as_a_whole_on_every_page() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    root_folder(&fake, Some("d1")).await;
    for (page_token, answer) in [
        (
            None,
            json!({"files": [item("f1", "x", "file")], "nextPageToken": "n2"}),
        ),
        (Some("n2"), json!({"files": [item("f2", "x", "file")]})),
    ] {
        let mock = Mock::given(path("/drive/v3/files"))
            .and(query_param("corpora", "drive"))
            .and(query_param("driveId", "d1"))
            .and(query_param("includeItemsFromAllDrives", "true"));
        let mock = match page_token {
            Some(token) => mock.and(query_param("pageToken", token)),
            None => mock.and(query_param_is_missing("pageToken")),
        };
        mock.respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .expect(1)
            .mount(&fake.server)
            .await;
    }

    let client = fake.client();
    let error = client.path_resolver("root").unwrap().resolve("x").await;

    assert_eq!(
        error.unwrap_err(),
        DriveError::NameAmbiguous {
            segment: 1,
            matches: 2
        }
    );
}

#[tokio::test]
async fn outside_a_shared_drive_the_corpus_is_left_alone() {
    let fake = ready().await;
    search(&fake, &in_folder("x", "root"), vec![], 1).await;

    let client = fake.client();
    let _ = client.path_resolver("root").unwrap().resolve("x").await;

    let url = fake.requests_to("/drive/v3/files").await[0].url.to_string();
    assert!(
        !url.contains("corpora") && !url.contains("driveId="),
        "{url}"
    );
}

fn unlistable(id: &str, name: &str) -> Value {
    let mut folder = item(id, name, "folder");
    folder["capabilities"]["canListChildren"] = Value::from(false);
    folder
}

#[tokio::test]
async fn a_root_that_cannot_be_listed_is_not_searched() {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    Mock::given(path("/drive/v3/files/root"))
        .respond_with(ResponseTemplate::new(200).set_body_json(unlistable("root", "Films")))
        .mount(&fake.server)
        .await;

    let client = fake.client();
    let error = client.path_resolver("root").unwrap().resolve("x").await;

    assert_eq!(error.unwrap_err().code(), "DRIVE_FOLDER_NOT_LISTABLE");
    assert!(fake.requests_to("/drive/v3/files").await.is_empty());
}

#[tokio::test]
async fn a_folder_on_the_way_that_cannot_be_listed_is_refused_each_time() {
    let fake = ready().await;
    search(
        &fake,
        &in_folder("d", "root"),
        vec![unlistable("d1", "d")],
        2,
    )
    .await;

    let client = fake.client();
    let mut batch = client.path_resolver("root").unwrap();

    for _ in 0..2 {
        assert_eq!(
            batch.resolve("d/x").await.unwrap_err().code(),
            "DRIVE_FOLDER_NOT_LISTABLE"
        );
    }
    assert_eq!(fake.requests_to("/drive/v3/files").await.len(), 2);
}
