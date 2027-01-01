use super::*;
use crate::scripts::schedule::{
    parse_local_time_of_day, resolve_scheduled_time_in, to_chrono_weekday,
};
use chrono::{Datelike, TimeZone};
use scryer_domain::ScheduleWeekday;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum QuotaAction {
    Pause,
    #[default]
    Warn,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bandwidth {
    pub server_id: String,
    pub mbps: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseWindow {
    pub name: String,
    pub days: Vec<ScheduleWeekday>,
    pub from: String,
    pub until: String,
    pub kind: Option<String>,
    pub enabled: bool,
}

fn valid_time(time: &str) -> bool {
    time.len() == 5
        && time.as_bytes()[2] == b':'
        && time
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 2 || b.is_ascii_digit())
        && parse_local_time_of_day(time).is_ok()
}

impl PauseWindow {
    fn matches<Tz: TimeZone>(&self, now: DateTime<Utc>, kind: &str, tz: &Tz) -> bool {
        if !self.enabled || self.kind.as_deref().is_some_and(|k| k != kind) {
            return false;
        }
        let (Ok(from), Ok(until)) = (
            parse_local_time_of_day(&self.from),
            parse_local_time_of_day(&self.until),
        ) else {
            return false;
        };
        let today = now.with_timezone(tz).date_naive();
        // An overnight window belongs to the day on which it starts.
        [Some(today), today.pred_opt()]
            .into_iter()
            .flatten()
            .any(|day| {
                if !self
                    .days
                    .iter()
                    .any(|d| to_chrono_weekday(*d) == day.weekday())
                {
                    return false;
                }
                let end_day = if from < until {
                    Some(day)
                } else {
                    day.succ_opt()
                };
                let start = resolve_scheduled_time_in(tz, day, from.0, from.1);
                let end = end_day.and_then(|d| resolve_scheduled_time_in(tz, d, until.0, until.1));
                start.zip(end).is_some_and(|(a, b)| a <= now && now < b)
            })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OperationsLimits {
    pub drive_quota_gb: Option<i32>,
    pub quota_action: QuotaAction,
    pub bandwidth: Vec<Bandwidth>,
    pub pauses: Vec<PauseWindow>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Directive {
    Continue,
    Pause,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PauseReason {
    Operator,
    Schedule,
    DriveQuota,
}

#[derive(Debug)]
pub struct Decision {
    pub command: Directive,
    pub reason: Option<PauseReason>,
    pub bandwidth_mbps: Option<i32>,
    pub quota_reached: bool,
}

impl OperationsLimits {
    fn validate(&self) -> AppResult<()> {
        if self.drive_quota_gb.is_some_and(|n| n <= 0) {
            return Err(AppError::validation_refused(
                refusal::INVALID_QUOTA,
                "Drive quota must be positive",
            ));
        }
        let mut ids = HashSet::new();
        if self.bandwidth.len() > MAX_SERVERS
            || self.bandwidth.iter().any(|b| {
                b.mbps <= 0
                    || validation::text(&b.server_id, 128).is_err()
                    || !ids.insert(&b.server_id)
            })
        {
            return Err(AppError::validation_refused(
                refusal::INVALID_BANDWIDTH,
                "Invalid or duplicate server bandwidth limit",
            ));
        }
        if self.pauses.len() > 64
            || self.pauses.iter().any(|p| {
                validation::text(&p.name, 80).is_err()
                    || p.days.is_empty()
                    || p.days.len() > 7
                    || p.days.iter().collect::<HashSet<_>>().len() != p.days.len()
                    || p.kind
                        .as_deref()
                        .is_some_and(|k| !validation::valid_kind(k))
                    || !valid_time(&p.from)
                    || !valid_time(&p.until)
                    || p.from == p.until
            })
        {
            return Err(AppError::validation_refused(
                refusal::INVALID_WINDOW,
                "Invalid pause window",
            ));
        }
        Ok(())
    }

    pub(super) fn decide(
        &self,
        run: &JobRun,
        kind: &str,
        now: DateTime<Utc>,
        used: Option<i64>,
    ) -> Decision {
        let quota_reached = self
            .drive_quota_gb
            .zip(used)
            .is_some_and(|(gb, bytes)| bytes >= i64::from(gb) * 1_000_000_000);
        let (command, reason) = match run.status {
            JobRunStatus::Cancelling => (Directive::Stop, None),
            JobRunStatus::Paused => (Directive::Pause, Some(PauseReason::Operator)),
            _ if self
                .pauses
                .iter()
                .any(|p| p.matches(now, kind, &chrono::Local)) =>
            {
                (Directive::Pause, Some(PauseReason::Schedule))
            }
            _ if quota_reached && self.quota_action == QuotaAction::Pause => {
                (Directive::Pause, Some(PauseReason::DriveQuota))
            }
            _ => (Directive::Continue, None),
        };
        let bandwidth_mbps = run.activity.runs_on.worker().and_then(|id| {
            self.bandwidth
                .iter()
                .find(|b| b.server_id == id)
                .map(|b| b.mbps)
        });
        Decision {
            command,
            reason,
            bandwidth_mbps,
            quota_reached,
        }
    }
}

impl AppUseCase {
    pub(super) async fn current_limits(&self) -> AppResult<&Mutex<OperationsLimits>> {
        self.runtime
            .jobs
            .job_run_tracker
            .operations
            .limits
            .get_or_try_init(|| async {
                let limits = self.services.events.job_runs.operations_limits().await?;
                limits.validate()?;
                Ok(Mutex::new(limits))
            })
            .await
    }

    pub async fn operations_limits(&self, actor: &User) -> AppResult<OperationsLimits> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        Ok(self.current_limits().await?.lock().await.clone())
    }

    pub async fn set_operations_limits(
        &self,
        actor: &User,
        limits: OperationsLimits,
    ) -> AppResult<OperationsLimits> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        limits.validate()?;
        let app = self.clone();
        tokio::spawn(async move {
            let mut current = app.current_limits().await?.lock().await;
            if *current != limits {
                app.services
                    .events
                    .job_runs
                    .save_operations_limits(&limits)
                    .await?;
                *current = limits.clone();
            }
            Ok(limits)
        })
        .await
        .map_err(write_task_failed)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> PauseWindow {
        PauseWindow {
            name: "Test".into(),
            days: vec![ScheduleWeekday::Saturday],
            from: "20:00".into(),
            until: "22:00".into(),
            kind: Some("COPY".into()),
            enabled: true,
        }
    }

    #[test]
    fn external_work_windows_use_the_start_day_and_exclusive_end() {
        let mut pause = window();
        let matches = |p: &PauseWindow, time: &str, kind| {
            p.matches(
                chrono::NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H:%M")
                    .unwrap()
                    .and_utc(),
                kind,
                &Utc,
            )
        };
        assert!(!matches(&pause, "2026-01-03 19:59", "COPY"));
        assert!(matches(&pause, "2026-01-03 20:00", "COPY"));
        assert!(!matches(&pause, "2026-01-03 20:00", "UPLOAD"));
        assert!(!matches(&pause, "2026-01-03 22:00", "COPY"));
        pause.until = "02:00".into();
        pause.kind = None;
        assert!(matches(&pause, "2026-01-03 23:30", "UPLOAD"));
        assert!(matches(&pause, "2026-01-04 01:59", "COPY"));
        assert!(!matches(&pause, "2026-01-04 02:00", "COPY"));
        assert!(!matches(&pause, "2026-01-03 01:59", "COPY"));
        pause.enabled = false;
        assert!(!matches(&pause, "2026-01-04 01:59", "COPY"));
    }

    #[test]
    fn external_work_refuses_invalid_limits() {
        for pause in [
            PauseWindow {
                days: vec![],
                ..window()
            },
            PauseWindow {
                from: "2:00".into(),
                ..window()
            },
            PauseWindow {
                days: vec![ScheduleWeekday::Monday; 2],
                ..window()
            },
            PauseWindow {
                from: "24:00".into(),
                ..window()
            },
            PauseWindow {
                until: "20:00".into(),
                ..window()
            },
            PauseWindow {
                kind: Some("bad".into()),
                ..window()
            },
        ] {
            assert_eq!(
                OperationsLimits {
                    pauses: vec![pause],
                    ..Default::default()
                }
                .validate()
                .unwrap_err()
                .reason(),
                Some(refusal::INVALID_WINDOW)
            );
        }
        assert_eq!(
            OperationsLimits {
                drive_quota_gb: Some(0),
                ..Default::default()
            }
            .validate()
            .unwrap_err()
            .reason(),
            Some(refusal::INVALID_QUOTA)
        );
        let entry = Bandwidth {
            server_id: "worker".into(),
            mbps: 1,
        };
        assert_eq!(
            OperationsLimits {
                bandwidth: vec![entry.clone(), entry],
                ..Default::default()
            }
            .validate()
            .unwrap_err()
            .reason(),
            Some(refusal::INVALID_BANDWIDTH)
        );
    }
}
