//! One slot today. An edit changes the revision, so an old probe cannot
//! overwrite the result of a replacement connection.
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use chrono::Utc;
use scryer_application::AppResult;
use scryer_application::download_service::{Connection, Secret, Settings, Store, refusal::*};

use crate::config_store::{current_encryption_key, decrypt_value, encrypt_value};
use crate::encryption::EncryptionKey;
use crate::queries::sql_runtime::{SqlArg, SqlRuntime, StoreDatastore};

const LABEL: &str = "download service";

pub struct DownloadServiceStore {
    db: StoreDatastore,
    key: Arc<RwLock<Option<EncryptionKey>>>,
}

impl DownloadServiceStore {
    pub fn new(db: StoreDatastore, key: Arc<RwLock<Option<EncryptionKey>>>) -> Self {
        Self { db, key }
    }

    fn vault(&self) -> AppResult<EncryptionKey> {
        current_encryption_key(&self.key)
            .ok()
            .flatten()
            .ok_or_else(|| refused(VAULT))
    }

    fn seal(&self, url: &str, token: Secret) -> AppResult<SqlArg> {
        // Bind the secret to this protocol and destination inside the envelope.
        let plain = serde_json::to_string(&(LABEL, url, token.0)).map_err(|_| refused(VAULT))?;
        encrypt_value(Some(&self.vault()?), &plain, LABEL, true)
            .map(SqlArg::Text)
            .map_err(|_| refused(VAULT))
    }
}

#[async_trait]
impl Store for DownloadServiceStore {
    async fn load(&self) -> AppResult<Option<Connection>> {
        let row = SqlRuntime::fetch_optional(
            self.db.read_exec(),
            "SELECT name, base_url, enabled, key_encrypted, revision, checked_at, result_code
             FROM ps_download_services WHERE id = 'default'",
            &[],
        )
        .await?;
        row.map(|row| {
            Ok(Connection {
                settings: Settings {
                    name: row.text("name")?,
                    base_url: row.text("base_url")?,
                    enabled: row.i64("enabled")? == 1,
                },
                encrypted: row.opt_text("key_encrypted")?.map(Secret),
                revision: row.text("revision")?,
                checked_at: row.opt_timestamp("checked_at")?,
                result_code: row.opt_text("result_code")?,
            })
        })
        .transpose()
    }

    fn open(&self, connection: &Connection) -> AppResult<Secret> {
        let sealed = connection.encrypted.as_ref().ok_or_else(|| refused(KEY))?;
        if !scryer_infrastructure_crypto::is_encrypted(&sealed.0) {
            return Err(refused(VAULT));
        }
        let plain = decrypt_value(Some(&self.vault()?), sealed.0.clone(), LABEL, true)
            .map_err(|_| refused(VAULT))?;
        let (domain, url, token): (String, String, String) =
            serde_json::from_str(&plain).map_err(|_| refused(VAULT))?;
        if domain != LABEL || url != connection.settings.base_url {
            return Err(refused(VAULT));
        }
        Ok(Secret(token))
    }

    async fn save(
        &self,
        settings: Settings,
        token: Option<Secret>,
        revision: Option<&str>,
    ) -> AppResult<()> {
        let encrypted = token
            .map(|key| self.seal(&settings.base_url, key))
            .transpose()?;
        let mut args = vec![
            SqlArg::Text(settings.name),
            SqlArg::Text(settings.base_url.clone()),
            SqlArg::I64(i64::from(settings.enabled)),
            SqlArg::Text(uuid::Uuid::new_v4().to_string()),
        ];
        let sql = match (revision, encrypted) {
            (None, None) => return Err(refused(KEY)),
            (None, Some(key)) => {
                args.push(key);
                "INSERT INTO ps_download_services (id, name, base_url, enabled, revision, key_encrypted)
                 VALUES ('default', {}, {}, {}, {}, {}) ON CONFLICT (id) DO NOTHING"
            }
            (Some(old), Some(key)) => {
                args.extend([key, SqlArg::Text(old.into())]);
                "UPDATE ps_download_services SET name = {}, base_url = {}, enabled = {},
                 revision = {}, key_encrypted = {}, checked_at = NULL, result_code = NULL
                 WHERE id = 'default' AND revision = {}"
            }
            (Some(old), None) => {
                args.extend([SqlArg::Text(old.into()), SqlArg::Text(settings.base_url)]);
                "UPDATE ps_download_services SET name = {}, base_url = {}, enabled = {}, revision = {}
                 WHERE id = 'default' AND revision = {} AND base_url = {} AND key_encrypted IS NOT NULL"
            }
        };
        if SqlRuntime::execute_write(&self.db, "save_download_service", sql, args).await? != 1 {
            return Err(refused(CONFLICT));
        }
        Ok(())
    }

    async fn record(&self, revision: &str, code: &str) -> AppResult<()> {
        let changed = SqlRuntime::execute_write(
            &self.db,
            "test_download_service",
            "UPDATE ps_download_services SET checked_at = {}, result_code = {}
             WHERE id = 'default' AND revision = {} AND (result_code IS NULL OR result_code <> {})",
            vec![
                self.db.timestamp_text_arg(
                    &Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                )?,
                SqlArg::Text(code.into()),
                SqlArg::Text(revision.into()),
                SqlArg::Text(code.into()),
            ],
        )
        .await?;
        if changed == 0 && !self.load().await?.is_some_and(|c| c.revision == revision) {
            return Err(refused(CONFLICT));
        }
        Ok(())
    }

    async fn remove(&self) -> AppResult<()> {
        SqlRuntime::execute_write(
            &self.db,
            "remove_download_service",
            "DELETE FROM ps_download_services WHERE id = 'default'",
            vec![],
        )
        .await?;
        Ok(())
    }
}
