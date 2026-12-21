use std::{collections::HashMap, sync::Mutex};

use scryer_application::{AppResult, SETTINGS_SCOPE_SYSTEM, SettingsRepository};

pub(super) struct DownloadSettingsFixture(Mutex<HashMap<&'static str, i32>>);

impl DownloadSettingsFixture {
    pub(super) fn new<const N: usize>(values: [(&'static str, i32); N]) -> Self {
        Self(Mutex::new(values.into_iter().collect()))
    }

    pub(super) fn set(&self, key: &'static str, value: i32) {
        self.0.lock().unwrap().insert(key, value);
    }
}

#[async_trait::async_trait]
impl SettingsRepository for DownloadSettingsFixture {
    async fn get_setting_json(
        &self,
        scope: &str,
        key: &str,
        scope_id: Option<String>,
    ) -> AppResult<Option<String>> {
        if scope == SETTINGS_SCOPE_SYSTEM && scope_id.is_none() {
            return Ok(self.0.lock().unwrap().get(key).map(i32::to_string));
        }
        Ok(None)
    }

    async fn upsert_setting_json(
        &self,
        _: &str,
        _: &str,
        _: Option<String>,
        _: String,
        _: &str,
        _: Option<String>,
    ) -> AppResult<()> {
        unreachable!("update fixture values with set")
    }

    async fn delete_setting_value(&self, _: &str, _: &str, _: Option<String>) -> AppResult<()> {
        unreachable!("fixture only reads runtime settings")
    }

    async fn delete_values_for_scope_id(&self, _: &str) -> AppResult<u32> {
        unreachable!("fixture only reads runtime settings")
    }
}
