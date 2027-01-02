//! Persistent state for the panel agent. The caller supplies the authenticated
//! user id on every conversation read and write. Credentials never travel in
//! the records returned by configuration queries.
use std::sync::{Arc, RwLock};

use chrono::{SecondsFormat, Utc};
use scryer_application::{AppError, AppResult};
use scryer_infrastructure_sql::runtime::{
    SqlArg::{self, I64, OptText, Text},
    SqlExec, SqlRow, SqlRuntime as Sql, SqlTx, StoreDatastore,
};
use uuid::Uuid;

use crate::encryption::{EncryptionKey, decrypt_value, encrypt_value, is_encrypted};

mod billing;
mod chat;
pub use billing::{Limits, MonthlyUsage, Reservation, Usage};
pub use chat::{Action, Conversation, Message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    Missing,
    Busy,
    Budget,
    Invalid,
    Unavailable,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Agent store: {self:?}")
    }
}
impl std::error::Error for StoreError {}

impl From<AppError> for StoreError {
    fn from(_: AppError) -> Self {
        // SQL errors can contain a failing row.
        Self::Unavailable
    }
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Clone)]
pub struct AgentStore {
    db: StoreDatastore,
    vault: Arc<RwLock<Option<EncryptionKey>>>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Engine {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub endpoint: Option<String>,
    pub model: String,
    pub key_set: bool,
    pub enabled: bool,
    pub is_default: bool,
    pub fallback: bool,
    pub input_price: f64,
    pub cache_read_price: f64,
    pub cache_write_price: f64,
    pub output_price: f64,
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

const PRICE_SCALE: f64 = 1_000_000.;
const ENGINE_FIELDS: &str = "id, name, kind, endpoint, model, key_encrypted IS NOT NULL AS key_set,
    enabled, is_default, fallback, input_price, cache_read_price, cache_write_price, output_price";

impl Engine {
    fn decode(row: &SqlRow) -> AppResult<Self> {
        Ok(Self {
            id: row.text("id")?,
            name: row.text("name")?,
            kind: row.text("kind")?,
            endpoint: row.opt_text("endpoint")?,
            model: row.text("model")?,
            key_set: row.bool("key_set")?,
            enabled: row.i64("enabled")? != 0,
            is_default: row.i64("is_default")? != 0,
            fallback: row.i64("fallback")? != 0,
            input_price: row.i64("input_price")? as f64 / PRICE_SCALE,
            cache_read_price: row.i64("cache_read_price")? as f64 / PRICE_SCALE,
            cache_write_price: row.i64("cache_write_price")? as f64 / PRICE_SCALE,
            output_price: row.i64("output_price")? as f64 / PRICE_SCALE,
        })
    }

    fn prices(&self) -> Result<[i64; 4]> {
        let prices = [
            self.input_price,
            self.cache_read_price,
            self.cache_write_price,
            self.output_price,
        ];
        if prices.iter().any(|&p| {
            !(0.0..=1_000_000.).contains(&p) || (p * PRICE_SCALE).round() / PRICE_SCALE != p
        }) {
            return Err(StoreError::Invalid);
        }
        Ok(prices.map(|p| (p * PRICE_SCALE).round() as i64))
    }
}

impl AgentStore {
    pub fn new(db: StoreDatastore, vault: Arc<RwLock<Option<EncryptionKey>>>) -> Self {
        Self { db, vault }
    }

    fn key(&self) -> Result<EncryptionKey> {
        self.vault
            .read()
            .map_err(|_| StoreError::Unavailable)?
            .clone()
            .ok_or(StoreError::Unavailable)
    }

    pub async fn engines(&self) -> Result<Vec<Engine>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            &format!("SELECT {ENGINE_FIELDS} FROM ps_agent_engines ORDER BY id LIMIT 64"),
            &[],
        )
        .await?;
        Ok(rows
            .iter()
            .map(Engine::decode)
            .collect::<AppResult<Vec<_>>>()?)
    }

    pub async fn credentials(&self, id: &str) -> Result<(Engine, String)> {
        let row = Sql::fetch_optional(
            self.db.read_exec(),
            &format!("SELECT {ENGINE_FIELDS}, key_encrypted FROM ps_agent_engines WHERE id = {{}}"),
            &[Text(id.into())],
        )
        .await?
        .ok_or(StoreError::Missing)?;
        let key = match row.opt_text("key_encrypted")? {
            Some(value) if is_encrypted(&value) => {
                decrypt_value(&self.key()?, &value).map_err(|_| StoreError::Unavailable)?
            }
            Some(_) => return Err(StoreError::Unavailable),
            None => String::new(),
        };
        Ok((Engine::decode(&row)?, key))
    }

    /// Omit the key to preserve it on an unchanged destination, or send
    /// an empty string to explicitly remove it.
    pub async fn save_engine(&self, mut engine: Engine, key: Option<String>) -> Result<Engine> {
        if engine.name.trim().is_empty()
            || engine.name.len() > 128
            || engine.model.trim().is_empty()
            || engine.model.len() > 256
            || (engine.is_default && engine.fallback)
            || !matches!(
                (engine.kind.as_str(), engine.endpoint.as_deref()),
                ("ANTHROPIC", None) | ("OPENAI_COMPATIBLE", Some(_))
            )
            || key
                .as_ref()
                .is_some_and(|k| k.len() > 8192 || k.chars().any(char::is_control))
        {
            return Err(StoreError::Invalid);
        }
        let [input, read, write, output] = engine.prices()?;
        let create = engine.id.is_empty();
        if create {
            engine.id = Uuid::new_v4().to_string();
        }
        let preserve = key.is_none();
        let encrypted = match key {
            Some(key) if !key.is_empty() => {
                Some(encrypt_value(&self.key()?, &key).map_err(|_| StoreError::Unavailable)?)
            }
            _ => None,
        };
        Sql::run_in_transaction(&self.db, "agent_save_engine", move |tx| {
            let mut engine = engine.clone();
            let mut encrypted = encrypted.clone();
            Box::pin(async move {
                billing::lock_limits(tx).await?;
                if create {
                    let count = Sql::fetch_optional(SqlExec::Tx(tx), "SELECT COUNT(*) AS n FROM ps_agent_engines", &[]).await?;
                    let count = count.ok_or_else(|| AppError::Repository("Missing engine count".into()))?;
                    if count.i64("n")? >= 64 {
                        return Ok(Err(StoreError::Invalid));
                    }
                } else {
                    let Some(row) = Sql::fetch_optional(
                        SqlExec::Tx(tx),
                        "SELECT kind, endpoint, key_encrypted FROM ps_agent_engines WHERE id = {}",
                        &[Text(engine.id.clone())],
                    )
                    .await?
                    else {
                        return Ok(Err(StoreError::Missing));
                    };
                    if preserve {
                        encrypted = row.opt_text("key_encrypted")?;
                        if encrypted.is_some() && (row.text("kind")? != engine.kind || row.opt_text("endpoint")? != engine.endpoint) {
                            return Ok(Err(StoreError::Invalid));
                        }
                    }
                }
                engine.key_set = encrypted.is_some();
                if engine.kind == "ANTHROPIC" && engine.enabled && !engine.key_set {
                    return Ok(Err(StoreError::Invalid));
                }
                if engine.is_default {
                    tx.execute("UPDATE ps_agent_engines SET is_default = 0 WHERE is_default = 1", &[]).await?;
                } else if engine.fallback {
                    tx.execute("UPDATE ps_agent_engines SET fallback = 0 WHERE fallback = 1", &[]).await?;
                }
                tx.execute(
                    "INSERT INTO ps_agent_engines
                    (id,name,kind,endpoint,model,key_encrypted,enabled,is_default,fallback,input_price,cache_read_price,cache_write_price,output_price)
                    VALUES ({},{},{},{},{},{},{},{},{},{},{},{},{})
                    ON CONFLICT(id) DO UPDATE SET name=excluded.name, kind=excluded.kind,
                    endpoint=excluded.endpoint, model=excluded.model, key_encrypted=excluded.key_encrypted,
                    enabled=excluded.enabled, is_default=excluded.is_default, fallback=excluded.fallback,
                    input_price=excluded.input_price, cache_read_price=excluded.cache_read_price,
                    cache_write_price=excluded.cache_write_price, output_price=excluded.output_price",
                    &[
                        Text(engine.id.clone()),
                        Text(engine.name.clone()),
                        Text(engine.kind.clone()),
                        OptText(engine.endpoint.clone()),
                        Text(engine.model.clone()),
                        OptText(encrypted),
                        I64(engine.enabled.into()),
                        I64(engine.is_default.into()),
                        I64(engine.fallback.into()),
                        I64(input),
                        I64(read),
                        I64(write),
                        I64(output),
                    ],
                )
                .await?;
                Ok(Ok(engine))
            })
        })
        .await?
    }
}

impl AgentStore {
    /// Only current, enabled revisions can act. Never infer absence from
    /// truncated results, a dangling revision or an unreadable declaration.
    pub async fn destructive_tag_rules(&self) -> Result<bool> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT s.id, r.declared_actions_json, r.rego_source
               FROM lifecycle_rule_sets s
               LEFT JOIN lifecycle_rule_revisions r
                 ON r.rule_set_id=s.id AND r.revision_number=s.current_revision_number
              WHERE s.state='enabled' LIMIT 65",
            &[],
        )
        .await?;
        if rows.len() > 64 {
            return Err(StoreError::Unavailable);
        }
        if rows.is_empty() {
            return Ok(false);
        }
        tokio::task::spawn_blocking(move || {
            // Rules chain: one that only unmonitors on a tag can feed another
            // that deletes. So any deleting rule makes every tag reader count.
            let mut deletes = false;
            for row in &rows {
                let actions = scryer_application::lifecycle_rules::LifecycleDeclaredActions::from_persisted_json(
                    &row.text("declared_actions_json")?,
                )
                .ok()
                .flatten()
                .ok_or(StoreError::Unavailable)?;
                deletes |= actions.destructive
                    || actions.heads.iter().any(|head| head.is_destructive());
            }
            if !deletes {
                return Ok(false);
            }
            for row in &rows {
                let facts = scryer_rules::validation::lifecycle_referenced_facts(
                    &row.text("rego_source")?,
                    &row.text("id")?,
                )
                .map_err(|_| StoreError::Unavailable)?;
                if facts.contains("tags") {
                    return Ok(true);
                }
            }
            Ok(false)
        })
        .await
        .map_err(|_| StoreError::Unavailable)?
    }

    /// The caller checks ManageTitles for every returned library before
    /// exposing any name. Bound the batch well below both bind limits.
    pub async fn title_targets(&self, ids: &[String]) -> Result<Vec<(String, String, String)>> {
        if ids.is_empty() || ids.len() > 500 {
            return Err(StoreError::Invalid);
        }
        let binds = vec!["{}"; ids.len()].join(",");
        let args: Vec<_> = ids.iter().cloned().map(Text).collect();
        Sql::fetch_all(
            self.db.read_exec(),
            &format!("SELECT id, library_id, name FROM titles WHERE id IN ({binds})"),
            &args,
        )
        .await?
        .iter()
        .map(|row| Ok((row.text("id")?, row.text("library_id")?, row.text("name")?)))
        .collect()
    }

    /// `(id, library_id, title)`. The caller checks the library permission
    /// before exposing the title.
    pub async fn request_target(&self, id: &str) -> Result<Option<(String, String, String)>> {
        Sql::fetch_optional(
            self.db.read_exec(),
            "SELECT id, library_id, title FROM media_requests WHERE id = {}",
            &[Text(id.into())],
        )
        .await?
        .map(|row| Ok((row.text("id")?, row.text("library_id")?, row.text("title")?)))
        .transpose()
    }

    /// Display name of a season or episode that belongs to `title_id`.
    pub async fn season_label(&self, title_id: &str, id: &str) -> Result<Option<String>> {
        Sql::fetch_optional(
            self.db.read_exec(),
            "SELECT collection_index FROM collections WHERE id = {} AND title_id = {}",
            &[Text(id.into()), Text(title_id.into())],
        )
        .await?
        .map(|row| Ok(format!("Season {}", row.text("collection_index")?)))
        .transpose()
    }

    pub async fn episode_label(&self, title_id: &str, id: &str) -> Result<Option<String>> {
        Sql::fetch_optional(
            self.db.read_exec(),
            "SELECT season_number, episode_number, title FROM episodes
              WHERE id = {} AND title_id = {}",
            &[Text(id.into()), Text(title_id.into())],
        )
        .await?
        .map(|row| {
            let name = row.opt_text("title")?;
            Ok(format!(
                "S{}E{}{}",
                row.opt_text("season_number")?.as_deref().unwrap_or("?"),
                row.opt_text("episode_number")?.as_deref().unwrap_or("?"),
                name.map(|name| format!(" · {name}")).unwrap_or_default()
            ))
        })
        .transpose()
    }

    /// A rule with no explicit library scope covers every library.
    pub async fn library_targets(&self) -> Result<Vec<(String, String)>> {
        let rows = Sql::fetch_all(
            self.db.read_exec(),
            "SELECT id, name FROM libraries LIMIT 501",
            &[],
        )
        .await?;
        if rows.len() > 500 {
            return Err(StoreError::Unavailable);
        }
        rows.iter()
            .map(|row| Ok((row.text("id")?, row.text("name")?)))
            .collect()
    }
}
