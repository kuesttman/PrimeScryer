use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

use scryer_application::{AppResult, SETTINGS_SCOPE_SYSTEM, SettingsRepository};

pub(crate) struct IndexerSettingFixture {
    key: &'static str,
    value: AtomicI32,
    reads: AtomicUsize,
}

impl IndexerSettingFixture {
    pub(crate) fn new(key: &'static str, value: i32) -> Self {
        Self {
            key,
            value: AtomicI32::new(value),
            reads: AtomicUsize::new(0),
        }
    }

    pub(crate) fn set(&self, value: i32) {
        self.value.store(value, Ordering::Relaxed);
    }

    pub(crate) fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

#[async_trait::async_trait]
impl SettingsRepository for IndexerSettingFixture {
    async fn get_setting_json(
        &self,
        scope: &str,
        key: &str,
        scope_id: Option<String>,
    ) -> AppResult<Option<String>> {
        assert_eq!(
            (scope, key, scope_id),
            (SETTINGS_SCOPE_SYSTEM, self.key, None)
        );
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(Some(self.value.load(Ordering::Relaxed).to_string()))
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
        unreachable!("fixture only reads runtime settings")
    }

    async fn delete_setting_value(&self, _: &str, _: &str, _: Option<String>) -> AppResult<()> {
        unreachable!("fixture only reads runtime settings")
    }

    async fn delete_values_for_scope_id(&self, _: &str) -> AppResult<u32> {
        unreachable!("fixture only reads runtime settings")
    }
}
