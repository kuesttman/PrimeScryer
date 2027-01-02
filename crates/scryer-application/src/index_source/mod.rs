//! Index sites the operator registered. Only an explicit test contacts one,
//! and it reads the first page of the folder. Nothing runs on a timer.
mod reader;
pub mod refusal;
mod robots;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::{Mutex, Semaphore};
use url::Url;

use crate::AppResult;
pub use crate::download_service::Secret;
use refusal::refused;

/// Most sites an instance registers. The list is always read whole.
pub const MAX_SOURCES: usize = 50;
const MAX_PASSWORD: usize = 1024;

#[derive(Debug)]
pub struct IndexSource {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub encrypted: Option<Secret>,
    /// Changes with every edit, so a slow test cannot overwrite the result of
    /// a replaced address.
    pub revision: String,
    pub checked_at: Option<DateTime<Utc>>,
    pub result_code: Option<String>,
    /// Entries on the first page, when it was read.
    pub item_count: Option<i64>,
}

/// What an edit does to the saved password.
#[derive(Debug)]
pub enum PasswordChange {
    Keep,
    Remove,
    Set(Secret),
}

#[derive(Debug)]
pub struct Settings {
    pub name: String,
    pub base_url: String,
}

#[async_trait]
pub trait Store: Send + Sync {
    /// Every site by name, at most [`MAX_SOURCES`].
    async fn list(&self) -> AppResult<Vec<IndexSource>>;
    async fn load(&self, id: &str) -> AppResult<Option<IndexSource>>;
    fn open(&self, source: &IndexSource) -> AppResult<Option<Secret>>;
    async fn insert(&self, settings: Settings, password: Option<Secret>) -> AppResult<String>;
    /// `false` when the site changed or is gone.
    async fn update(
        &self,
        source: &IndexSource,
        settings: Settings,
        password: PasswordChange,
    ) -> AppResult<bool>;
    async fn remove(&self, id: &str) -> AppResult<bool>;
    /// `false` when the site changed or is gone.
    async fn record(
        &self,
        source: &IndexSource,
        code: &'static str,
        items: Option<i64>,
    ) -> AppResult<bool>;
}

/// Reads the first page of a folder and counts its entries.
#[async_trait]
trait Reader: Send + Sync {
    async fn read(&self, base: &Url, password: Option<&Secret>) -> Result<usize, &'static str>;
}

fn folder(text: &str) -> AppResult<Url> {
    let invalid = || refused(refusal::ADDRESS);
    let text = text.trim();
    if text.len() > 2048 || text.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut url = scryer_outbound_http::validate_untrusted_public_http_url(text, reader::LABEL)
        .map_err(|_| invalid())?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid());
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn named(text: &str) -> AppResult<String> {
    let name = text.trim();
    if name.is_empty() || name.chars().nth(120).is_some() || name.chars().any(char::is_control) {
        return Err(refused(refusal::NAME));
    }
    Ok(name.to_owned())
}

pub struct Service {
    store: Arc<dyn Store>,
    reader: Arc<dyn Reader>,
    tests: Semaphore,
    /// The name, address and limit checks read the list before they write.
    writes: Mutex<()>,
}

impl crate::AppUseCase {
    pub fn index_sources(&self) -> AppResult<Arc<Service>> {
        self.services
            .index_sources
            .clone()
            .ok_or_else(|| refused(refusal::MISSING))
    }
}

impl Service {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self::with_reader(store, Arc::new(reader::PublicReader))
    }

    fn with_reader(store: Arc<dyn Store>, reader: Arc<dyn Reader>) -> Self {
        Self {
            store,
            reader,
            tests: Semaphore::new(2),
            writes: Mutex::new(()),
        }
    }

    pub async fn list(&self) -> AppResult<Vec<IndexSource>> {
        self.store.list().await
    }

    async fn current(&self, id: &str) -> AppResult<IndexSource> {
        self.store
            .load(id)
            .await?
            .ok_or_else(|| refused(refusal::MISSING))
    }

    fn settings(
        sources: &[IndexSource],
        id: Option<&str>,
        name: &str,
        base_url: &str,
        password: &PasswordChange,
    ) -> AppResult<Settings> {
        let settings = Settings {
            name: named(name)?,
            base_url: folder(base_url)?.into(),
        };
        if let PasswordChange::Set(Secret(text)) = password
            && (text.is_empty() || text.len() > MAX_PASSWORD || text.chars().any(char::is_control))
        {
            return Err(refused(refusal::PASSWORD_INVALID));
        }
        let name = settings.name.to_lowercase();
        if sources.iter().any(|other| {
            Some(other.id.as_str()) != id
                && (other.base_url == settings.base_url || other.name.to_lowercase() == name)
        }) {
            return Err(refused(refusal::DUPLICATE));
        }
        Ok(settings)
    }

    pub async fn create(
        &self,
        name: &str,
        base_url: &str,
        password: PasswordChange,
    ) -> AppResult<IndexSource> {
        let _guard = self.writes.lock().await;
        let sources = self.store.list().await?;
        let settings = Self::settings(&sources, None, name, base_url, &password)?;
        if sources.len() >= MAX_SOURCES {
            return Err(refused(refusal::LIMIT));
        }
        let password = match password {
            PasswordChange::Set(secret) => Some(secret),
            PasswordChange::Keep | PasswordChange::Remove => None,
        };
        let id = self.store.insert(settings, password).await?;
        self.current(&id).await
    }

    pub async fn update(
        &self,
        id: &str,
        name: &str,
        base_url: &str,
        password: PasswordChange,
    ) -> AppResult<IndexSource> {
        let _guard = self.writes.lock().await;
        let sources = self.store.list().await?;
        let source = sources
            .iter()
            .find(|source| source.id == id)
            .ok_or_else(|| refused(refusal::MISSING))?;
        let settings = Self::settings(&sources, Some(id), name, base_url, &password)?;
        // A saved password never follows the site to another address.
        if matches!(password, PasswordChange::Keep)
            && source.encrypted.is_some()
            && source.base_url != settings.base_url
        {
            return Err(refused(refusal::PASSWORD_REENTER));
        }
        if !self.store.update(source, settings, password).await? {
            return Err(refused(refusal::CONFLICT));
        }
        self.current(id).await
    }

    /// Forgets the registration. The site and its files are not touched.
    pub async fn remove(&self, id: &str) -> AppResult<()> {
        if self.store.remove(id).await? {
            Ok(())
        } else {
            Err(refused(refusal::MISSING))
        }
    }

    /// Reads the first page of the folder and stores the outcome. What the
    /// site answered is a result, not an error.
    pub async fn test(&self, id: &str) -> AppResult<IndexSource> {
        let source = self.current(id).await?;
        let password = self.store.open(&source)?;
        let base = folder(&source.base_url)?;
        let slot = self
            .tests
            .try_acquire()
            .map_err(|_| refused(refusal::BUSY))?;
        let (code, items) = match self.reader.read(&base, password.as_ref()).await {
            Ok(items) => (refusal::READ, i64::try_from(items).ok()),
            Err(code) => (code, None),
        };
        drop(slot);
        if !self.store.record(&source, code, items).await? {
            return Err(refused(refusal::CONFLICT));
        }
        self.current(id).await
    }
}
