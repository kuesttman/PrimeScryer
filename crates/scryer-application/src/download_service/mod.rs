//! On-demand reads of the operator's download service. Only an explicit
//! connection test records a result. No timer or worker owns this client.
mod http;
mod model;
pub mod refusal;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use tokio::sync::{Mutex, OnceCell, Semaphore};

use crate::{AppError, AppResult, RefusalFact};
pub use model::*;
use refusal::refused;

pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
}

#[derive(Debug)]
pub struct Connection {
    pub settings: Settings,
    pub encrypted: Option<Secret>,
    pub revision: String,
    pub checked_at: Option<DateTime<Utc>>,
    pub result_code: Option<String>,
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn load(&self) -> AppResult<Option<Connection>>;
    fn open(&self, connection: &Connection) -> AppResult<Secret>;
    async fn save(
        &self,
        settings: Settings,
        key: Option<Secret>,
        revision: Option<&str>,
    ) -> AppResult<()>;
    async fn remove(&self) -> AppResult<()>;
    async fn record(&self, revision: &str, code: &str) -> AppResult<()>;
}

fn base(text: &str) -> AppResult<String> {
    let invalid = || refused(refusal::SETTINGS);
    if text.len() > 2048 || text.chars().any(char::is_control) {
        return Err(invalid());
    }
    let url = url::Url::parse(text).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

#[derive(Clone, Hash, PartialEq, Eq)]
enum Request {
    Health,
    Scans,
    Downloads {
        after: Option<String>,
        limit: i32,
    },
    Logs {
        after: Option<String>,
        level: String,
        limit: i32,
    },
}

impl Request {
    fn validate(&self) -> AppResult<()> {
        let (after, limit) = match self {
            Self::Health | Self::Scans => return Ok(()),
            Self::Downloads { after, limit } => (after, limit),
            Self::Logs {
                after,
                level,
                limit,
            } => {
                if !matches!(level.as_str(), "info" | "warning" | "error") {
                    return Err(refused(refusal::PARAMETERS));
                }
                (after, limit)
            }
        };
        if !(1..=500).contains(limit) || after.as_ref().is_some_and(|s| s.len() > 4096) {
            return Err(refused(refusal::PARAMETERS));
        }
        Ok(())
    }
}

#[derive(Clone)]
enum Reply {
    Health(Health),
    Scans(Scans),
    Downloads(Downloads),
    Logs(Logs),
}

#[derive(Clone, Debug)]
enum Failure {
    Local(&'static str),
    Remote(String),
}

impl Failure {
    fn code(&self) -> &str {
        match self {
            Self::Local(code) => code,
            Self::Remote(code) => code,
        }
    }

    fn error(self) -> AppError {
        match self {
            Self::Local(code) => refused(code),
            Self::Remote(code) => AppError::validation_refused_with_facts(
                refusal::REMOTE,
                "The download service refused this request.",
                vec![RefusalFact::new("serviceCode", code)],
            ),
        }
    }
}

type Flight = OnceCell<Result<Reply, Failure>>;

pub struct Service {
    store: Arc<dyn Store>,
    client: Option<reqwest::Client>,
    slots: Semaphore,
    flights: Mutex<HashMap<(String, Request), Weak<Flight>>>,
    test_lock: Mutex<()>,
}

impl crate::AppUseCase {
    pub fn download_service(&self) -> AppResult<Arc<Service>> {
        self.services
            .download_service
            .clone()
            .ok_or_else(|| refused(refusal::MISSING))
    }
}

impl Service {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            client: http::client().ok(),
            slots: Semaphore::new(4),
            flights: Mutex::new(HashMap::new()),
            test_lock: Mutex::new(()),
        }
    }

    pub async fn connection(&self) -> AppResult<Option<Connection>> {
        self.store.load().await
    }

    async fn current(&self) -> AppResult<Connection> {
        self.connection()
            .await?
            .ok_or_else(|| refused(refusal::MISSING))
    }

    pub async fn save(
        &self,
        mut settings: Settings,
        key: Option<Secret>,
        create: bool,
    ) -> AppResult<()> {
        settings.name = settings.name.trim().to_owned();
        settings.base_url = base(settings.base_url.trim())?;
        if settings.name.is_empty()
            || settings.name.chars().nth(120).is_some()
            || settings.name.chars().any(char::is_control)
        {
            return Err(refused(refusal::SETTINGS));
        }
        let previous = if create {
            None
        } else {
            Some(self.current().await?)
        };
        let existing;
        let secret = match (&key, &previous) {
            (Some(secret), _) => secret,
            (None, Some(old)) if old.settings.base_url == settings.base_url => {
                existing = self.store.open(old)?;
                &existing
            }
            _ => return Err(refused(refusal::KEY)),
        };
        if secret.0.is_empty()
            || secret.0.len() > 4096
            || !secret.0.bytes().all(|b| b.is_ascii_graphic())
            || settings.name.contains(&secret.0)
            || settings.base_url.contains(&secret.0)
        {
            return Err(refused(refusal::KEY));
        }
        self.store
            .save(
                settings,
                key,
                previous.as_ref().map(|c| c.revision.as_str()),
            )
            .await
    }

    pub async fn remove(&self) -> AppResult<()> {
        self.store.remove().await
    }

    // Weak entries cannot keep a successful or failed response alive after
    // the last waiter leaves. Cancellation releases the slot and initializer.
    async fn fetch(&self, c: &Connection, request: Request) -> Result<Reply, Failure> {
        let flight = {
            let mut flights = self.flights.lock().await;
            flights.retain(|_, f| f.strong_count() != 0);
            let entry = flights
                .entry((c.revision.clone(), request.clone()))
                .or_default();
            entry.upgrade().unwrap_or_else(|| {
                let cell = Arc::new(Flight::new());
                *entry = Arc::downgrade(&cell);
                cell
            })
        };
        flight
            .get_or_init(|| async {
                let client = self
                    .client
                    .as_ref()
                    .ok_or(Failure::Local(refusal::UNREACHABLE))?;
                let _slot = self
                    .slots
                    .try_acquire()
                    .map_err(|_| Failure::Local(refusal::BUSY))?;
                let key = self
                    .store
                    .open(c)
                    .map_err(|e| Failure::Local(e.validation_reason().unwrap_or(refusal::VAULT)))?;
                http::fetch(client, &c.settings.base_url, &key, &request).await
            })
            .await
            .clone()
    }

    async fn read(&self, request: Request) -> AppResult<Reply> {
        request.validate()?;
        let c = self.current().await?;
        if !c.settings.enabled {
            return Err(refused(refusal::DISABLED));
        }
        self.fetch(&c, request).await.map_err(Failure::error)
    }

    pub async fn test(&self) -> AppResult<String> {
        let c = self.current().await?;
        let result = self.fetch(&c, Request::Health).await;
        let code: &str = match &result {
            Ok(Reply::Health(health)) => &health.checks.service.code,
            Ok(_) => return Err(refused(refusal::CONTRACT)),
            // The service was never called, so this says nothing about it.
            Err(Failure::Local(code @ (refusal::BUSY | refusal::VAULT))) => {
                return Err(refused(*code));
            }
            Err(error) => error.code(),
        };
        let _guard = self.test_lock.lock().await;
        let latest = self.current().await?;
        if latest.revision != c.revision {
            return Err(refused(refusal::CONFLICT));
        }
        if latest.result_code.as_deref() != Some(code) {
            self.store.record(&c.revision, code).await?;
        }
        Ok(code.to_owned())
    }

    pub async fn health(&self) -> AppResult<Health> {
        match self.read(Request::Health).await? {
            Reply::Health(value) => Ok(value),
            _ => Err(refused(refusal::CONTRACT)),
        }
    }

    pub async fn scans(&self) -> AppResult<Scans> {
        match self.read(Request::Scans).await? {
            Reply::Scans(value) => Ok(value),
            _ => Err(refused(refusal::CONTRACT)),
        }
    }

    pub async fn downloads(&self, after: Option<String>, limit: i32) -> AppResult<Downloads> {
        match self.read(Request::Downloads { after, limit }).await? {
            Reply::Downloads(value) => Ok(value),
            _ => Err(refused(refusal::CONTRACT)),
        }
    }

    pub async fn logs(&self, after: Option<String>, level: String, limit: i32) -> AppResult<Logs> {
        match self
            .read(Request::Logs {
                after,
                level,
                limit,
            })
            .await?
        {
            Reply::Logs(value) => Ok(value),
            _ => Err(refused(refusal::CONTRACT)),
        }
    }
}
