use serde_json::{Value, json};
use wiremock::matchers::path;
use wiremock::{Mock, ResponseTemplate};

use super::{Fake, google_error};
use crate::{AccessWarning, DriveError};

async fn root(fake: &Fake, mime: &str, drive_id: Option<&str>, can_delete: bool) {
    let mut body = json!({
        "id": "root1", "name": "Films", "mimeType": mime,
        "capabilities": {"canDelete": can_delete, "canListChildren": true}
    });
    if let Some(drive_id) = drive_id {
        body["driveId"] = Value::from(drive_id);
    }
    Mock::given(path("/drive/v3/files/root1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&fake.server)
        .await;
}

async fn shared_drive(fake: &Fake, response: ResponseTemplate) {
    Mock::given(path("/drive/v3/drives/d1"))
        .respond_with(response)
        .expect(1)
        .mount(&fake.server)
        .await;
}

fn drive_answer(can_delete_children: bool) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "d1", "name": "Library",
        "capabilities": {"canDeleteChildren": can_delete_children}
    }))
}

const FOLDER: &str = "application/vnd.google-apps.folder";

async fn ready() -> Fake {
    let fake = Fake::start().await;
    fake.tokens(1).await;
    fake
}

#[tokio::test]
async fn reports_name_drive_and_capabilities() {
    let fake = ready().await;
    root(&fake, FOLDER, Some("d1"), false).await;
    shared_drive(&fake, drive_answer(false)).await;

    let report = fake.client().check_access("root1").await.unwrap();

    assert_eq!(report.root.name, "Films");
    assert!(report.root.capabilities.can_list_children);
    assert_eq!(report.drive.unwrap().name, "Library");
    assert!(report.warnings.is_empty());
}

#[tokio::test]
async fn warns_when_the_account_can_delete_for_good() {
    for (on_item, on_drive) in [(true, false), (false, true), (true, true)] {
        let fake = ready().await;
        root(&fake, FOLDER, Some("d1"), on_item).await;
        shared_drive(&fake, drive_answer(on_drive)).await;

        let report = fake.client().check_access("root1").await.unwrap();

        assert_eq!(report.warnings, [AccessWarning::CanDeletePermanently]);
        assert_eq!(report.warnings[0].code(), "DRIVE_ACCOUNT_CAN_DELETE");
    }
}

#[tokio::test]
async fn drive_details_refused_by_scope_are_reported_not_hidden() {
    let fake = ready().await;
    root(&fake, FOLDER, Some("d1"), false).await;
    shared_drive(&fake, google_error(403, "insufficientPermissions")).await;

    let report = fake.client().check_access("root1").await.unwrap();

    assert_eq!(report.drive, None);
    assert_eq!(report.warnings, [AccessWarning::DriveDetailsUnavailable]);
}

/// The default scope cannot read the shared drive, but the folder itself says
/// whether its children can be deleted for good.
#[tokio::test]
async fn warns_from_the_folder_when_drive_details_are_refused() {
    let fake = ready().await;
    Mock::given(path("/drive/v3/files/root1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "root1", "name": "Films", "mimeType": FOLDER, "driveId": "d1",
            "capabilities": {"canListChildren": true, "canDelete": false,
                             "canDeleteChildren": true}
        })))
        .mount(&fake.server)
        .await;
    shared_drive(&fake, google_error(403, "insufficientPermissions")).await;

    let report = fake.client().check_access("root1").await.unwrap();

    assert_eq!(
        report.warnings,
        [
            AccessWarning::DriveDetailsUnavailable,
            AccessWarning::CanDeletePermanently
        ]
    );
}

#[tokio::test]
async fn a_folder_outside_a_shared_drive_has_no_drive() {
    let fake = ready().await;
    root(&fake, FOLDER, None, false).await;

    let report = fake.client().check_access("root1").await.unwrap();

    assert_eq!(report.drive, None);
    assert!(report.warnings.is_empty());
}

#[tokio::test]
async fn the_root_must_be_a_folder() {
    for mime in ["video/x-matroska", "application/vnd.google-apps.shortcut"] {
        let fake = ready().await;
        root(&fake, mime, None, false).await;

        let error = fake.client().check_access("root1").await.unwrap_err();

        assert_eq!(error, DriveError::RootNotFolder);
    }
}

/// Limited access shows the folder and hides every child: an empty listing
/// would read as "nothing there".
#[tokio::test]
async fn a_root_that_cannot_be_listed_is_refused() {
    let fake = ready().await;
    Mock::given(path("/drive/v3/files/root1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "root1", "name": "Films", "mimeType": FOLDER,
            "capabilities": {"canListChildren": false}
        })))
        .mount(&fake.server)
        .await;

    let error = fake.client().check_access("root1").await.unwrap_err();

    assert_eq!(error.code(), "DRIVE_FOLDER_NOT_LISTABLE");
}
