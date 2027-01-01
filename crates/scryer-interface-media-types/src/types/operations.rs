use super::{JobRunPayload, Long, ScheduleWeekdayValue};
use async_graphql::{Enum, InputObject, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::external_work as work;

/// Action for Drive uploads once the daily quota is reached.
#[derive(Enum, Clone, Copy, PartialEq, Eq)]
pub enum DriveQuotaAction {
    /// Pause uploads until local midnight or a settings change.
    Pause,
    /// Keep uploading and signal that the quota was reached.
    Warn,
}

/// Bandwidth cap for one external server.
#[derive(InputObject, SimpleObject)]
#[graphql(input_name = "OperationsBandwidthInput")]
pub struct OperationsBandwidth {
    /// Stable server identifier, up to 128 characters.
    pub server_id: String,
    /// Positive maximum in megabits per second.
    pub mbps: i32,
}

/// Weekly pause window in the local time of the instance.
#[derive(InputObject, SimpleObject)]
#[graphql(input_name = "OperationsPauseInput")]
pub struct OperationsPause {
    /// Display name, up to 80 characters.
    pub name: String,
    /// Distinct weekdays on which the window starts, at least one.
    pub days: Vec<ScheduleWeekdayValue>,
    /// Inclusive start in 24-hour HH:MM format.
    pub from: String,
    /// Exclusive end in HH:MM format. An earlier end is on the following day.
    pub until: String,
    /// External work kind to pause, or null for all kinds.
    pub kind: Option<String>,
    /// Whether the window is in effect.
    pub enabled: bool,
}

/// Complete set of limits for external work.
#[derive(InputObject, SimpleObject)]
#[graphql(input_name = "OperationsLimitsInput")]
pub struct OperationsLimits {
    /// Positive daily quota in decimal gigabytes, or null for unlimited uploads.
    pub drive_quota_gb: Option<i32>,
    /// What to do when the quota is reached.
    pub quota_action: DriveQuotaAction,
    /// Up to 64 distinct servers. Omitted servers have no cap.
    pub bandwidth: Vec<OperationsBandwidth>,
    /// Up to 64 weekly pause windows.
    pub pauses: Vec<OperationsPause>,
}

impl From<OperationsLimits> for work::OperationsLimits {
    fn from(value: OperationsLimits) -> Self {
        Self {
            drive_quota_gb: value.drive_quota_gb,
            quota_action: match value.quota_action {
                DriveQuotaAction::Pause => work::QuotaAction::Pause,
                DriveQuotaAction::Warn => work::QuotaAction::Warn,
            },
            bandwidth: value
                .bandwidth
                .into_iter()
                .take(65)
                .map(|b| work::Bandwidth {
                    server_id: b.server_id,
                    mbps: b.mbps,
                })
                .collect(),
            pauses: value
                .pauses
                .into_iter()
                .take(65)
                .map(|p| work::PauseWindow {
                    name: p.name,
                    days: p.days.into_iter().take(8).map(Into::into).collect(),
                    from: p.from,
                    until: p.until,
                    kind: p.kind,
                    enabled: p.enabled,
                })
                .collect(),
        }
    }
}

impl From<work::OperationsLimits> for OperationsLimits {
    fn from(value: work::OperationsLimits) -> Self {
        Self {
            drive_quota_gb: value.drive_quota_gb,
            quota_action: match value.quota_action {
                work::QuotaAction::Pause => DriveQuotaAction::Pause,
                work::QuotaAction::Warn => DriveQuotaAction::Warn,
            },
            bandwidth: value
                .bandwidth
                .into_iter()
                .map(|b| OperationsBandwidth {
                    server_id: b.server_id,
                    mbps: b.mbps,
                })
                .collect(),
            pauses: value
                .pauses
                .into_iter()
                .map(|p| OperationsPause {
                    name: p.name,
                    days: p.days.into_iter().map(Into::into).collect(),
                    from: p.from,
                    until: p.until,
                    kind: p.kind,
                    enabled: p.enabled,
                })
                .collect(),
        }
    }
}

/// Last reported health and live work of an external server.
#[derive(SimpleObject)]
pub struct ExternalServer {
    /// Stable identifier matching the server of an external run.
    pub id: String,
    /// Display name supplied by the producer.
    pub name: String,
    /// Available disk space in bytes.
    pub disk_free_bytes: Long,
    /// Total disk space in bytes.
    pub disk_total_bytes: Long,
    /// CPU utilization from 0 to 100.
    pub cpu_percent: f64,
    /// Memory utilization from 0 to 100.
    pub memory_percent: f64,
    /// Current traffic in megabits per second.
    pub bandwidth_mbps: f64,
    /// UTC instant at which the last report arrived.
    pub last_report_at: DateTime<Utc>,
    /// True after five minutes without a report.
    pub no_signal: bool,
    /// Active external runs on this server, oldest first.
    pub active_runs: Vec<JobRunPayload>,
}

/// Drive uploads for one work kind on one local day.
#[derive(SimpleObject)]
pub struct ExternalDriveKindUsage {
    /// External work kind.
    pub kind: String,
    /// Bytes sent to Drive by runs of this kind.
    pub bytes: Long,
}

/// Drive uploads for the current local day of the instance.
#[derive(SimpleObject)]
pub struct ExternalDriveUsage {
    /// Local calendar date in YYYY-MM-DD format.
    pub day: String,
    /// Bytes sent across all kinds.
    pub total_bytes: Long,
    /// Breakdown by work kind, up to 256 distinct kinds.
    pub by_kind: Vec<ExternalDriveKindUsage>,
}
