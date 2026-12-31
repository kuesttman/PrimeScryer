//! Read-only wire contract. New codes and enum values remain displayable.
use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer};

// A required nullable field may be null but cannot be omitted.
fn nullable<'de, T: Deserialize<'de>, D: Deserializer<'de>>(d: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(d)
}

fn counts<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Count>, D::Error> {
    let values = BTreeMap::<String, i64>::deserialize(d)?;
    if values.len() > 500 || values.values().any(|v| *v < 0) {
        return Err(serde::de::Error::custom("invalid title counts"));
    }
    Ok(values
        .into_iter()
        .map(|(status, count)| Count { status, count })
        .collect())
}

#[derive(Clone, Deserialize)]
pub struct Health {
    pub state: String,
    pub checked_at: DateTime<Utc>,
    pub checks: Checks,
}

#[derive(Clone, Deserialize)]
pub struct Checks {
    pub service: Status,
    pub session: Session,
    pub drive: Drive,
    pub disk: Disk,
    pub inventory: Inventory,
}

#[derive(Clone, Deserialize)]
pub struct Status {
    pub state: String,
    pub code: String,
    pub batch: String,
    pub quiet_seconds: Option<i64>,
    pub failed_titles: i64,
}

#[derive(Clone, Deserialize)]
pub struct Session {
    pub state: String,
    pub code: String,
}

#[derive(Clone, Deserialize)]
pub struct Drive {
    pub state: String,
    pub code: String,
    pub failed_titles: i64,
    #[serde(deserialize_with = "nullable")]
    pub last_upload_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize)]
pub struct Disk {
    pub state: String,
    pub code: String,
    pub free_bytes: i64,
    pub limit_bytes: i64,
}

#[derive(Clone, Deserialize)]
pub struct Inventory {
    pub state: String,
    pub code: String,
    #[serde(deserialize_with = "nullable")]
    pub files: Option<i64>,
}

#[derive(Clone, Deserialize)]
pub struct Scans {
    pub full: FullScan,
    pub daily: DailyScan,
    pub reopen: ReopenScan,
}

#[derive(Clone, Deserialize)]
pub struct FullScan {
    pub state: String,
    #[serde(deserialize_with = "nullable")]
    pub done: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    pub total: Option<i64>,
    pub total_is_estimate: bool,
    pub unit: String,
    #[serde(deserialize_with = "nullable")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub next_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub last_progress_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize)]
pub struct DailyScan {
    pub state: String,
    #[serde(deserialize_with = "nullable")]
    pub done: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    pub total: Option<i64>,
    pub total_is_estimate: bool,
    pub unit: String,
    #[serde(deserialize_with = "nullable")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub next_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "counts")]
    pub titles: Vec<Count>,
}

#[derive(Clone, Deserialize)]
pub struct Count {
    pub status: String,
    pub count: i64,
}

#[derive(Clone, Deserialize)]
pub struct ReopenScan {
    pub state: String,
    #[serde(deserialize_with = "nullable")]
    pub done: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    pub total: Option<i64>,
    pub total_is_estimate: bool,
    pub unit: String,
    #[serde(deserialize_with = "nullable")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub finished_at: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "nullable")]
    pub next_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize)]
pub struct Downloads {
    pub in_progress: Vec<Transfer>,
    pub queue: Queue,
}

#[derive(Clone, Deserialize)]
pub struct Transfer {
    pub path: String,
    pub stage: String,
    pub bytes_done: i64,
    #[serde(deserialize_with = "nullable")]
    pub bytes_total: Option<i64>,
    #[serde(deserialize_with = "nullable")]
    pub bytes_per_second: Option<i64>,
}

#[derive(Clone, Deserialize)]
pub struct Queue {
    pub items: Vec<QueuedTitle>,
    pub total: i64,
    #[serde(deserialize_with = "nullable")]
    pub next: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct QueuedTitle {
    pub source: String,
    pub status: String,
    #[serde(deserialize_with = "nullable")]
    pub since: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize)]
pub struct Logs {
    pub items: Vec<LogEntry>,
    pub next: String,
}

#[derive(Clone, Deserialize)]
pub struct LogEntry {
    pub at: DateTime<Utc>,
    pub level: String,
    pub source: String,
    pub message: String,
}
