//! Index sites. The password is sealed together with its address, so a row
//! edited by hand never sends it to another site.
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use scryer_application::AppResult;
use scryer_application::index_source::{
    IndexSource, MAX_SOURCES, PasswordChange, Secret, Settings, Store, refusal::*,
};

use crate::config_store::{current_encryption_key, decrypt_value, encrypt_value};
use crate::encryption::EncryptionKey;
use crate::queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime, StoreDatastore};

const LABEL: &str = "index site";
const COLUMNS: &str =
    "id, name, base_url, password_encrypted, revision, checked_at, result_code, item_count";

pub struct IndexSourceStore {
    db: StoreDatastore,
    key: Arc<RwLock<Option<EncryptionKey>>>,
}

fn source(row: &SqlRow) -> AppResult<IndexSource> {
    Ok(IndexSource {
        id: row.text("id")?,
        name: row.text("name")?,
        base_url: row.text("base_url")?,
        encrypted: row.opt_text("password_encrypted")?.map(Secret),
        revision: row.text("revision")?,
        checked_at: row.opt_timestamp("checked_at")?,
        result_code: row.opt_text("result_code")?,
        item_count: row.opt_i64("item_count")?,
    })
}

fn new_id() -> SqlArg {
    SqlArg::Text(uuid::Uuid::new_v4().to_string())
}

impl IndexSourceStore {
    pub fn new(db: StoreDatastore, key: Arc<RwLock<Option<EncryptionKey>>>) -> Self {
        Self { db, key }
    }

    fn vault(&self) -> AppResult<EncryptionKey> {
        current_encryption_key(&self.key)
            .ok()
            .flatten()
            .ok_or_else(|| refused(VAULT))
    }

    fn seal(&self, url: &str, password: &Secret) -> AppResult<String> {
        let plain =
            serde_json::to_string(&(LABEL, url, &password.0)).map_err(|_| refused(VAULT))?;
        encrypt_value(Some(&self.vault()?), &plain, LABEL, true).map_err(|_| refused(VAULT))
    }
}

#[async_trait]
impl Store for IndexSourceStore {
    async fn list(&self) -> AppResult<Vec<IndexSource>> {
        SqlRuntime::fetch_all(
            self.db.read_exec(),
            &format!(
                "SELECT {COLUMNS} FROM ps_index_sources ORDER BY name, id LIMIT {MAX_SOURCES}"
            ),
            &[],
        )
        .await?
        .iter()
        .map(source)
        .collect()
    }

    async fn load(&self, id: &str) -> AppResult<Option<IndexSource>> {
        SqlRuntime::fetch_optional(
            self.db.read_exec(),
            &format!("SELECT {COLUMNS} FROM ps_index_sources WHERE id = {{}}"),
            &[SqlArg::Text(id.into())],
        )
        .await?
        .as_ref()
        .map(source)
        .transpose()
    }

    fn open(&self, source: &IndexSource) -> AppResult<Option<Secret>> {
        let Some(Secret(sealed)) = &source.encrypted else {
            return Ok(None);
        };
        if !scryer_infrastructure_crypto::is_encrypted(sealed) {
            return Err(refused(VAULT));
        }
        let plain = decrypt_value(Some(&self.vault()?), sealed.clone(), LABEL, true)
            .map_err(|_| refused(VAULT))?;
        let (label, url, password): (String, String, String) =
            serde_json::from_str(&plain).map_err(|_| refused(VAULT))?;
        if label != LABEL || url != source.base_url {
            return Err(refused(VAULT));
        }
        Ok(Some(Secret(password)))
    }

    async fn insert(&self, settings: Settings, password: Option<Secret>) -> AppResult<String> {
        let sealed = password
            .map(|password| self.seal(&settings.base_url, &password))
            .transpose()?;
        let id = uuid::Uuid::new_v4().to_string();
        SqlRuntime::execute_write(
            &self.db,
            "create_index_source",
            "INSERT INTO ps_index_sources (id, name, base_url, password_encrypted, revision)
             VALUES ({}, {}, {}, {}, {})",
            vec![
                SqlArg::Text(id.clone()),
                SqlArg::Text(settings.name),
                SqlArg::Text(settings.base_url),
                SqlArg::OptText(sealed),
                new_id(),
            ],
        )
        .await?;
        Ok(id)
    }

    async fn update(
        &self,
        source: &IndexSource,
        settings: Settings,
        password: PasswordChange,
    ) -> AppResult<bool> {
        // A new name alone leaves the last result true.
        let reset =
            source.base_url != settings.base_url || !matches!(password, PasswordChange::Keep);
        let sealed = match password {
            PasswordChange::Keep => source.encrypted.as_ref().map(|sealed| sealed.0.clone()),
            PasswordChange::Remove => None,
            PasswordChange::Set(password) => Some(self.seal(&settings.base_url, &password)?),
        };
        let sql = format!(
            "UPDATE ps_index_sources SET name = {{}}, base_url = {{}}, password_encrypted = {{}},
             revision = {{}}{} WHERE id = {{}} AND revision = {{}}",
            if reset {
                ", checked_at = NULL, result_code = NULL, item_count = NULL"
            } else {
                ""
            }
        );
        let changed = SqlRuntime::execute_write(
            &self.db,
            "update_index_source",
            &sql,
            vec![
                SqlArg::Text(settings.name),
                SqlArg::Text(settings.base_url),
                SqlArg::OptText(sealed),
                new_id(),
                SqlArg::Text(source.id.clone()),
                SqlArg::Text(source.revision.clone()),
            ],
        )
        .await?;
        Ok(changed == 1)
    }

    async fn remove(&self, id: &str) -> AppResult<bool> {
        let changed = SqlRuntime::execute_write(
            &self.db,
            "remove_index_source",
            "DELETE FROM ps_index_sources WHERE id = {}",
            vec![SqlArg::Text(id.into())],
        )
        .await?;
        Ok(changed == 1)
    }

    async fn record(
        &self,
        source: &IndexSource,
        code: &'static str,
        items: Option<i64>,
    ) -> AppResult<bool> {
        let changed = SqlRuntime::execute_write(
            &self.db,
            "record_index_source_read",
            "UPDATE ps_index_sources SET checked_at = {}, result_code = {}, item_count = {}
             WHERE id = {} AND revision = {}",
            vec![
                self.db.timestamp_text_arg(
                    &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                )?,
                SqlArg::Text(code.into()),
                SqlArg::OptI64(items),
                SqlArg::Text(source.id.clone()),
                SqlArg::Text(source.revision.clone()),
            ],
        )
        .await?;
        Ok(changed == 1)
    }
}
