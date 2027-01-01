use super::*;
use chrono::NaiveDate;
use std::collections::BTreeMap;

/// The totals and the corresponding per-run high-water marks are always
/// checkpointed together. Progress JSON is independent and may lag either.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveCheckpoint {
    pub by_kind: BTreeMap<String, i64>,
    pub counters: HashMap<String, i64>,
}

#[derive(Debug)]
pub struct DriveUsage {
    pub day: NaiveDate,
    pub total: i64,
    pub by_kind: BTreeMap<String, i64>,
}

pub(super) struct Ledger {
    day: NaiveDate,
    data: DriveCheckpoint,
    total: i64,
    dirty: bool,
    saved_at: Option<DateTime<Utc>>,
}

fn invalid_bytes() -> AppError {
    AppError::validation_refused(
        refusal::INVALID_DRIVE_BYTES,
        "Drive bytes must be cumulative and fit in a signed 64-bit total",
    )
}

impl Ledger {
    fn record(&mut self, id: &str, kind: &str, bytes: i64) -> AppResult<()> {
        let previous = self.data.counters.get(id).copied().unwrap_or(0);
        if bytes < previous {
            return Err(invalid_bytes());
        }
        if bytes == previous && self.data.counters.contains_key(id) {
            return Ok(());
        }
        let delta = bytes - previous;
        if delta != 0 {
            if self.data.by_kind.len() >= 256 && !self.data.by_kind.contains_key(kind) {
                return Err(AppError::validation_refused(
                    refusal::DRIVE_KIND_CAPACITY,
                    "Too many Drive work kinds today",
                ));
            }
            self.total = self.total.checked_add(delta).ok_or_else(invalid_bytes)?;
            *self.data.by_kind.entry(kind.to_owned()).or_default() += delta;
            self.dirty = true;
        }
        self.data.counters.insert(id.to_owned(), bytes);
        Ok(())
    }

    async fn flush(&mut self, app: &AppUseCase, now: DateTime<Utc>) -> AppResult<()> {
        if !self.dirty {
            return Ok(());
        }
        // Finished runs need no receipt. Take a single snapshot while holding
        // the ledger, without re-entering the admission or per-run locks.
        app.runtime
            .jobs
            .job_run_tracker
            .retain_active_external_counters(&mut self.data.counters)
            .await;
        app.services
            .events
            .job_runs
            .save_drive_checkpoint(self.day, &self.data, self.saved_at.is_none())
            .await?;
        self.saved_at = Some(now);
        self.dirty = false;
        Ok(())
    }
}

impl AppUseCase {
    async fn ledger(
        &self,
        now: DateTime<Utc>,
    ) -> AppResult<tokio::sync::MutexGuard<'_, Option<Ledger>>> {
        let mut ledger = self
            .runtime
            .jobs
            .job_run_tracker
            .operations
            .drive
            .lock()
            .await;
        let day = now.with_timezone(&chrono::Local).date_naive();
        if let Some(current) = ledger.as_mut() {
            if current.day == day {
                return Ok(ledger);
            }
            current.flush(self, now).await?;
        }
        let mut data = self.services.events.job_runs.drive_checkpoint(day).await?;
        if data.by_kind.len() > 256
            || data.counters.len() > MAX_ACTIVE
            || data
                .by_kind
                .values()
                .chain(data.counters.values())
                .any(|&bytes| bytes < 0)
        {
            return Err(invalid_record());
        }
        let total = data
            .by_kind
            .values()
            .try_fold(0i64, |a, &b| a.checked_add(b))
            .ok_or_else(invalid_record)?;
        if let Some(old) = ledger.as_mut() {
            // Preserve even zero-byte producers across a live midnight.
            data.counters = std::mem::take(&mut old.data.counters);
        }
        *ledger = Some(Ledger {
            day,
            data,
            total,
            dirty: false,
            saved_at: None,
        });
        Ok(ledger)
    }

    pub(super) async fn record_drive_bytes(
        &self,
        id: &str,
        kind: &str,
        bytes: Option<i64>,
        now: DateTime<Utc>,
    ) -> AppResult<Option<i64>> {
        let mut slot = self.ledger(now).await?;
        let ledger = slot.as_mut().ok_or_else(invalid_record)?;
        if let Some(bytes) = bytes {
            // Zero-byte registrations never dirty the ledger, so also bound
            // them when many short-lived runs finish between checkpoints.
            if ledger.data.counters.len() >= MAX_ACTIVE && !ledger.data.counters.contains_key(id) {
                self.runtime
                    .jobs
                    .job_run_tracker
                    .retain_active_external_counters(&mut ledger.data.counters)
                    .await;
            }
            ledger.record(id, kind, bytes)?;
        }
        if ledger.saved_at.is_none_or(|at| now - at >= WRITE_INTERVAL) {
            ledger.flush(self, now).await?;
        }
        Ok(ledger
            .data
            .counters
            .contains_key(id)
            .then_some(ledger.total))
    }

    pub(super) async fn flush_drive_usage(&self) -> AppResult<()> {
        let mut slot = self
            .runtime
            .jobs
            .job_run_tracker
            .operations
            .drive
            .lock()
            .await;
        if let Some(ledger) = slot.as_mut() {
            ledger.flush(self, self.runtime.environment.now()).await?;
        }
        Ok(())
    }

    pub async fn external_drive_usage(
        &self,
        actor: &User,
        include_kinds: bool,
    ) -> AppResult<DriveUsage> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let slot = self.ledger(self.runtime.environment.now()).await?;
        let ledger = slot.as_ref().ok_or_else(invalid_record)?;
        Ok(DriveUsage {
            day: ledger.day,
            total: ledger.total,
            by_kind: if include_kinds {
                ledger.data.by_kind.clone()
            } else {
                BTreeMap::new()
            },
        })
    }
}
