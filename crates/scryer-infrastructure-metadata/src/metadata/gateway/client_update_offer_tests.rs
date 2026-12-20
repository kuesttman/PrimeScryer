//! The release offer SMG sends with the compatibility check, under each
//! distribution policy.

use super::*;
use base64::Engine as _;
use std::sync::Mutex;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Records every setting the client writes, by key.
#[derive(Default)]
struct RecordingSettings {
    written_keys: Mutex<Vec<String>>,
}

impl RecordingSettings {
    fn written_keys(&self) -> Vec<String> {
        self.written_keys.lock().unwrap().clone()
    }
}

#[async_trait]
impl SettingsRepository for RecordingSettings {
    async fn get_setting_json(
        &self,
        _scope: &str,
        _key: &str,
        _scope_id: Option<String>,
    ) -> AppResult<Option<String>> {
        Ok(None)
    }
    async fn upsert_setting_json(
        &self,
        _scope: &str,
        key: &str,
        _scope_id: Option<String>,
        _value: String,
        _source: &str,
        _user: Option<String>,
    ) -> AppResult<()> {
        self.written_keys.lock().unwrap().push(key.to_string());
        Ok(())
    }
    async fn delete_setting_value(
        &self,
        _scope: &str,
        _key: &str,
        _scope_id: Option<String>,
    ) -> AppResult<()> {
        Ok(())
    }
    async fn delete_values_for_scope_id(&self, _scope_id: &str) -> AppResult<u32> {
        Ok(0)
    }
}

async fn enrolled_client(
    server: &MockServer,
    settings: Arc<RecordingSettings>,
) -> MetadataGatewayClient {
    let client = MetadataGatewayClient::new_with_enrollment_store(
        format!("{}/graphql", server.uri()),
        settings,
        SmgEnrollmentConfig {
            registration_secret: Some("fixture-secret".into()),
        },
    );
    *client.mtls_state.write().await = MtlsState::Enrolled {
        client: smg_reqwest_client(),
        auth: InstanceAuth::Pq {
            instance_id: Arc::new("fixture-instance".into()),
            seed_b64: Arc::new(base64::engine::general_purpose::STANDARD.encode([7u8; 32])),
            key_id: Arc::new("fixture-key".into()),
            enrollment_generation: Some(1),
        },
    };
    client
}

/// One response carrying both a compatibility decision and a release offer.
fn combined_response() -> serde_json::Value {
    json!({
        "compatibility": {
            "status": "deprecated",
            "minimum_version": "0.12.1",
            "your_version": "0.12.0",
            "message": "Upgrade recommended soon.",
            "upgrade_deadline": "2026-05-31"
        },
        "update": {
            "available": true,
            "current_version": "0.12.0",
            "latest_version": "0.16.1",
            "latest_tag": "v0.16.1",
            "release_url": "https://example.test/releases/v0.16.1",
            "checked_at": "2026-06-15T12:00:00Z"
        }
    })
}

async fn mount_combined_response(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(METADATA_GATEWAY_VERSION_COMPATIBILITY_PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(combined_response()))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn the_fork_build_keeps_the_compatibility_decision_and_never_stores_the_release_offer() {
    let server = MockServer::start().await;
    mount_combined_response(&server).await;
    let settings = Arc::new(RecordingSettings::default());
    let client = enrolled_client(&server, settings.clone()).await;
    assert!(
        !client.offers_upstream_updates(),
        "the fork build does not offer upstream releases"
    );

    let notice = client
        .refresh_version_compatibility(false)
        .await
        .expect("compatibility check")
        .expect("the deprecation decision is kept");

    assert_eq!(notice.status, "deprecated");
    assert_eq!(notice.minimum_version, "0.12.1");
    let written = settings.written_keys();
    assert!(
        written
            .iter()
            .any(|key| key == "smg.version_compatibility_notice"),
        "{written:?}"
    );
    assert!(
        written.iter().all(|key| key != "smg.scryer_update_notice"),
        "the fork never stores an upstream release offer: {written:?}"
    );
}

#[tokio::test]
async fn the_upstream_build_stores_the_release_offer_from_the_same_response() {
    let server = MockServer::start().await;
    mount_combined_response(&server).await;
    let settings = Arc::new(RecordingSettings::default());
    let client = enrolled_client(&server, settings.clone()).await;
    client.set_offer_upstream_updates(true);

    client
        .refresh_version_compatibility(false)
        .await
        .expect("compatibility check");

    let written = settings.written_keys();
    assert!(
        written
            .iter()
            .any(|key| key == "smg.version_compatibility_notice"),
        "{written:?}"
    );
    assert!(
        written.iter().any(|key| key == "smg.scryer_update_notice"),
        "{written:?}"
    );
}

#[test]
fn a_combined_response_drops_only_the_release_offer_when_upstream_updates_are_off() {
    let body = serde_json::to_vec(&combined_response()).unwrap();
    let fork = parse_version_compatibility_success(&body, false).expect("parse");
    assert!(fork.compatibility_notice.is_some());
    assert!(fork.update_notice.is_none());

    let upstream = parse_version_compatibility_success(&body, true).expect("parse");
    assert!(upstream.compatibility_notice.is_some());
    assert!(upstream.update_notice.is_some());

    let incompatible = br#"{
        "error": "version_incompatible",
        "status": "blocked",
        "minimum_version": "0.16.1",
        "your_version": "0.15.0",
        "message": "Upgrade required.",
        "update": {
            "available": true,
            "current_version": "0.15.0",
            "latest_version": "0.16.1",
            "latest_tag": "v0.16.1",
            "checked_at": "2026-06-15T12:00:00Z"
        }
    }"#;
    let fork = parse_version_compatibility_incompatible(incompatible, false).expect("parse");
    assert_eq!(
        fork.compatibility_notice.expect("blocked decision").status,
        "blocked"
    );
    assert!(fork.update_notice.is_none());
}
