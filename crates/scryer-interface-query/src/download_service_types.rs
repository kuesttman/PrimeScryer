use async_graphql::SimpleObject;
use chrono::{DateTime, Utc};
use scryer_application::download_service as service;
use scryer_interface_media::types::Long;

/// Public settings for the download service.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceConnection {
    /// Display name.
    name: String,
    /// Base URL including the API path.
    base_url: String,
    /// Whether polling is enabled.
    enabled: bool,
    /// Whether the instance holds an access key.
    has_key: bool,
    /// Last change of the test result.
    checked_at: Option<DateTime<Utc>>,
    /// Result code of the last connection test.
    result_code: Option<String>,
}

impl From<service::Connection> for DownloadServiceConnection {
    fn from(value: service::Connection) -> Self {
        Self {
            name: value.settings.name,
            base_url: value.settings.base_url,
            enabled: value.settings.enabled,
            has_key: value.encrypted.is_some(),
            checked_at: value.checked_at,
            result_code: value.result_code,
        }
    }
}

/// Health snapshot from the download service.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceHealth {
    /// Worst check state.
    state: String,
    /// Time of the snapshot.
    checked_at: DateTime<Utc>,
    /// Checks for each component.
    checks: DownloadServiceChecks,
}

impl From<service::Health> for DownloadServiceHealth {
    fn from(value: service::Health) -> Self {
        Self {
            state: value.state,
            checked_at: value.checked_at,
            checks: value.checks.into(),
        }
    }
}

/// Component checks from the same snapshot.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceChecks {
    /// Service and batch status.
    service: DownloadServiceStatus,
    /// Site session status.
    session: DownloadServiceSession,
    /// Upload status.
    drive: DownloadServiceDrive,
    /// Free space and threshold.
    disk: DownloadServiceDisk,
    /// Known files.
    inventory: DownloadServiceInventory,
}

impl From<service::Checks> for DownloadServiceChecks {
    fn from(value: service::Checks) -> Self {
        Self {
            service: value.service.into(),
            session: value.session.into(),
            drive: value.drive.into(),
            disk: value.disk.into(),
            inventory: value.inventory.into(),
        }
    }
}

/// Service status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceStatus {
    /// Current health state.
    state: String,
    /// Service result code.
    code: String,
    /// Current batch state.
    batch: String,
    /// Seconds without progress when stalled.
    quiet_seconds: Option<Long>,
    /// Number of unfinished titles.
    failed_titles: Long,
}

impl From<service::Status> for DownloadServiceStatus {
    fn from(value: service::Status) -> Self {
        Self {
            state: value.state,
            code: value.code,
            batch: value.batch,
            quiet_seconds: value.quiet_seconds.map(Long::from),
            failed_titles: value.failed_titles.into(),
        }
    }
}

/// Site session status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceSession {
    /// Current health state.
    state: String,
    /// Session result code.
    code: String,
}

impl From<service::Session> for DownloadServiceSession {
    fn from(value: service::Session) -> Self {
        Self {
            state: value.state,
            code: value.code,
        }
    }
}

/// Upload status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceDrive {
    /// Current health state.
    state: String,
    /// Upload result code.
    code: String,
    /// Incomplete or failed uploads.
    failed_titles: Long,
    /// Time of the last upload.
    last_upload_at: Option<DateTime<Utc>>,
}

impl From<service::Drive> for DownloadServiceDrive {
    fn from(value: service::Drive) -> Self {
        Self {
            state: value.state,
            code: value.code,
            failed_titles: value.failed_titles.into(),
            last_upload_at: value.last_upload_at,
        }
    }
}

/// Storage status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceDisk {
    /// Current health state.
    state: String,
    /// Storage result code.
    code: String,
    /// Free space in bytes.
    free_bytes: Long,
    /// Free space required for another download.
    limit_bytes: Long,
}

impl From<service::Disk> for DownloadServiceDisk {
    fn from(value: service::Disk) -> Self {
        Self {
            state: value.state,
            code: value.code,
            free_bytes: value.free_bytes.into(),
            limit_bytes: value.limit_bytes.into(),
        }
    }
}

/// Inventory status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceInventory {
    /// Current health state.
    state: String,
    /// Inventory result code.
    code: String,
    /// Known file count, if available.
    files: Option<Long>,
}

impl From<service::Inventory> for DownloadServiceInventory {
    fn from(value: service::Inventory) -> Self {
        Self {
            state: value.state,
            code: value.code,
            files: value.files.map(Long::from),
        }
    }
}

/// Latest scan runs.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceScans {
    /// Full site scan.
    full: DownloadServiceFullScan,
    /// Daily search.
    daily: DownloadServiceDailyScan,
    /// Version replacements.
    reopen: DownloadServiceReopenScan,
}

impl From<service::Scans> for DownloadServiceScans {
    fn from(value: service::Scans) -> Self {
        Self {
            full: value.full.into(),
            daily: value.daily.into(),
            reopen: value.reopen.into(),
        }
    }
}

/// Full site scan.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceFullScan {
    /// Run state.
    state: String,
    /// Units processed.
    done: Option<Long>,
    /// Total units if known.
    total: Option<Long>,
    /// Whether the total is an estimate.
    total_is_estimate: bool,
    /// Unit of progress.
    unit: String,
    /// Start time.
    started_at: Option<DateTime<Utc>>,
    /// Finish time.
    finished_at: Option<DateTime<Utc>>,
    /// Next scheduled run if known.
    next_at: Option<DateTime<Utc>>,
    /// Most recent progress.
    last_progress_at: Option<DateTime<Utc>>,
}

impl From<service::FullScan> for DownloadServiceFullScan {
    fn from(value: service::FullScan) -> Self {
        Self {
            state: value.state,
            done: value.done.map(Long::from),
            total: value.total.map(Long::from),
            total_is_estimate: value.total_is_estimate,
            unit: value.unit,
            started_at: value.started_at,
            finished_at: value.finished_at,
            next_at: value.next_at,
            last_progress_at: value.last_progress_at,
        }
    }
}

/// Daily search.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceDailyScan {
    /// Run state.
    state: String,
    /// Units processed.
    done: Option<Long>,
    /// Total units if known.
    total: Option<Long>,
    /// Whether the total is an estimate.
    total_is_estimate: bool,
    /// Unit of progress.
    unit: String,
    /// Start time.
    started_at: Option<DateTime<Utc>>,
    /// Finish time.
    finished_at: Option<DateTime<Utc>>,
    /// Next scheduled run if known.
    next_at: Option<DateTime<Utc>>,
    /// Title counts by status.
    titles: Vec<DownloadServiceCount>,
}

impl From<service::DailyScan> for DownloadServiceDailyScan {
    fn from(value: service::DailyScan) -> Self {
        Self {
            state: value.state,
            done: value.done.map(Long::from),
            total: value.total.map(Long::from),
            total_is_estimate: value.total_is_estimate,
            unit: value.unit,
            started_at: value.started_at,
            finished_at: value.finished_at,
            next_at: value.next_at,
            titles: value.titles.into_iter().map(Into::into).collect(),
        }
    }
}

/// Title count for a service status.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceCount {
    /// Service status.
    status: String,
    /// Number of titles.
    count: Long,
}

impl From<service::Count> for DownloadServiceCount {
    fn from(value: service::Count) -> Self {
        Self {
            status: value.status,
            count: value.count.into(),
        }
    }
}

/// Rescan for version replacements.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceReopenScan {
    /// Run state.
    state: String,
    /// Units processed.
    done: Option<Long>,
    /// Total units if known.
    total: Option<Long>,
    /// Whether the total is an estimate.
    total_is_estimate: bool,
    /// Unit of progress.
    unit: String,
    /// Start time.
    started_at: Option<DateTime<Utc>>,
    /// Finish time.
    finished_at: Option<DateTime<Utc>>,
    /// Next scheduled run if known.
    next_at: Option<DateTime<Utc>>,
}

impl From<service::ReopenScan> for DownloadServiceReopenScan {
    fn from(value: service::ReopenScan) -> Self {
        Self {
            state: value.state,
            done: value.done.map(Long::from),
            total: value.total.map(Long::from),
            total_is_estimate: value.total_is_estimate,
            unit: value.unit,
            started_at: value.started_at,
            finished_at: value.finished_at,
            next_at: value.next_at,
        }
    }
}

/// Transfers and one page of queued titles.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceDownloads {
    /// Current transfers.
    in_progress: Vec<DownloadServiceTransfer>,
    /// Page of queued titles.
    queue: DownloadServiceQueue,
}

impl From<service::Downloads> for DownloadServiceDownloads {
    fn from(value: service::Downloads) -> Self {
        Self {
            in_progress: value.in_progress.into_iter().map(Into::into).collect(),
            queue: value.queue.into(),
        }
    }
}

/// One active transfer.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceTransfer {
    /// Temporary path.
    path: String,
    /// Transfer stage.
    stage: String,
    /// Bytes transferred.
    bytes_done: Long,
    /// Total size if known.
    bytes_total: Option<Long>,
    /// Mean speed if available.
    bytes_per_second: Option<Long>,
}

impl From<service::Transfer> for DownloadServiceTransfer {
    fn from(value: service::Transfer) -> Self {
        Self {
            path: value.path,
            stage: value.stage,
            bytes_done: value.bytes_done.into(),
            bytes_total: value.bytes_total.map(Long::from),
            bytes_per_second: value.bytes_per_second.map(Long::from),
        }
    }
}

/// One page of queued titles.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceQueue {
    /// Titles on this page.
    items: Vec<DownloadServiceQueuedTitle>,
    /// Current queue length.
    total: Long,
    /// Cursor for the next page.
    next: Option<String>,
}

impl From<service::Queue> for DownloadServiceQueue {
    fn from(value: service::Queue) -> Self {
        Self {
            items: value.items.into_iter().map(Into::into).collect(),
            total: value.total.into(),
            next: value.next,
        }
    }
}

/// Queued title.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceQueuedTitle {
    /// Source path.
    source: String,
    /// Queue status.
    status: String,
    /// Time the title entered this state.
    since: Option<DateTime<Utc>>,
}

impl From<service::QueuedTitle> for DownloadServiceQueuedTitle {
    fn from(value: service::QueuedTitle) -> Self {
        Self {
            source: value.source,
            status: value.status,
            since: value.since,
        }
    }
}

/// Service log page.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceLogs {
    /// Entries in service order.
    items: Vec<DownloadServiceLogEntry>,
    /// Cursor to keep even for an empty page.
    next: String,
}

impl From<service::Logs> for DownloadServiceLogs {
    fn from(value: service::Logs) -> Self {
        Self {
            items: value.items.into_iter().map(Into::into).collect(),
            next: value.next,
        }
    }
}

/// One service log entry.
#[derive(SimpleObject)]
pub(super) struct DownloadServiceLogEntry {
    /// Entry timestamp.
    at: DateTime<Utc>,
    /// Severity.
    level: String,
    /// Emitting process.
    source: String,
    /// Log text for display.
    message: String,
}

impl From<service::LogEntry> for DownloadServiceLogEntry {
    fn from(value: service::LogEntry) -> Self {
        Self {
            at: value.at,
            level: value.level,
            source: value.source,
            message: value.message,
        }
    }
}
