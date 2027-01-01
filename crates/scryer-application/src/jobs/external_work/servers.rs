use super::*;
use std::collections::BTreeMap;

pub const MAX_SERVERS: usize = 64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerHealth {
    pub id: String,
    pub name: String,
    pub disk_free_bytes: i64,
    pub disk_total_bytes: i64,
    pub cpu_percent: f64,
    pub memory_percent: f64,
    pub bandwidth_mbps: f64,
}

impl ServerHealth {
    fn validate(&self) -> AppResult<()> {
        validation::text(&self.id, 128)?;
        validation::text(&self.name, 80)?;
        if self.disk_total_bytes <= 0
            || !(0..=self.disk_total_bytes).contains(&self.disk_free_bytes)
            || !(0.0..=100.0).contains(&self.cpu_percent)
            || !(0.0..=100.0).contains(&self.memory_percent)
            || !self.bandwidth_mbps.is_finite()
            || self.bandwidth_mbps < 0.0
        {
            return Err(AppError::validation_refused(
                refusal::INVALID_SERVER,
                "Invalid server readings",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerSnapshot {
    pub health: ServerHealth,
    pub last_report_at: DateTime<Utc>,
}

#[derive(Debug)]
pub struct ServerView {
    pub snapshot: ServerSnapshot,
    pub no_signal: bool,
    pub active_runs: Vec<JobRun>,
}

pub(super) struct ServerSlot {
    live: ServerSnapshot,
    saved: ServerSnapshot,
}
pub(super) type Servers = Mutex<BTreeMap<String, ServerSlot>>;

impl AppUseCase {
    async fn server_slots(&self) -> AppResult<&Servers> {
        self.runtime
            .jobs
            .job_run_tracker
            .operations
            .servers
            .get_or_try_init(|| async {
                let snapshots = self.services.events.job_runs.external_servers().await?;
                let mut slots = BTreeMap::new();
                for saved in snapshots {
                    slots.insert(
                        saved.health.id.clone(),
                        ServerSlot {
                            live: saved.clone(),
                            saved,
                        },
                    );
                }
                Ok(Mutex::new(slots))
            })
            .await
    }

    pub async fn report_external_server(
        &self,
        actor: &User,
        health: ServerHealth,
    ) -> AppResult<ServerSnapshot> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        health.validate()?;
        let app = self.clone();
        tokio::spawn(async move {
            let mut slots = app.server_slots().await?.lock().await;
            let now = app.runtime.environment.now();
            let snapshot = ServerSnapshot {
                health,
                last_report_at: now,
            };
            let id = &snapshot.health.id;
            if let Some(slot) = slots.get_mut(id) {
                if now - slot.saved.last_report_at < WRITE_INTERVAL
                    || slot.saved.health == snapshot.health
                {
                    slot.live = snapshot.clone();
                    return Ok(snapshot);
                }
            } else if slots.len() >= MAX_SERVERS {
                return Err(AppError::validation_refused(
                    refusal::SERVER_CAPACITY,
                    "Too many external servers",
                ));
            }
            app.services
                .events
                .job_runs
                .save_external_server(&snapshot)
                .await?;
            slots.insert(
                id.clone(),
                ServerSlot {
                    live: snapshot.clone(),
                    saved: snapshot.clone(),
                },
            );
            Ok(snapshot)
        })
        .await
        .map_err(write_task_failed)?
    }

    pub async fn external_servers(
        &self,
        actor: &User,
        include_runs: bool,
    ) -> AppResult<Vec<ServerView>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let snapshots: Vec<_> = self
            .server_slots()
            .await?
            .lock()
            .await
            .values()
            .map(|slot| slot.live.clone())
            .collect();
        let mut jobs = if include_runs && !snapshots.is_empty() {
            self.external_checkpoints().await?;
            self.runtime
                .jobs
                .job_run_tracker
                .external_runs_by_server()
                .await
        } else {
            HashMap::new()
        };
        Ok(snapshots
            .into_iter()
            .map(|snapshot| ServerView {
                no_signal: self.external_work_no_signal(snapshot.last_report_at, 5),
                active_runs: jobs.remove(&snapshot.health.id).unwrap_or_default(),
                snapshot,
            })
            .collect())
    }
}
