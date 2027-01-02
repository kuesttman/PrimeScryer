//! Leave channels and groups the operator picked, one at a time and in the
//! background. No chat, message, saved file or history row is ever deleted.
use super::{
    history::SHORT_WAIT,
    refusal::*,
    service::{Completion, Work, WorkGuard},
    *,
};
use crate::{AppResult, DomainEventActor, domain_events::new_global_domain_event};
use chrono::{DateTime, Duration, Utc};
use scryer_domain::{
    ConfigurationChangeAction, ConfigurationChangedEventData, DomainEventPayload, NewDomainEvent,
};
use std::{collections::HashSet, sync::Arc};
use tokio_util::sync::CancellationToken;

pub const MAX_LEAVE: usize = 100;
/// Audit resource of a departure. The event carries the identifier, no name.
pub const MEMBERSHIP_RESOURCE: &str = "telegram_membership";
/// Telegram titles are shorter. This bounds what the batch keeps and echoes.
const MAX_NAME: usize = 1024;
const PACE: Duration = Duration::seconds(3);
/// Short waits add up to at most this many seconds in one batch.
const WAIT_BUDGET: u32 = 600;

pub struct LeaveRequest {
    pub id: i64,
    /// The name the operator saw when confirming.
    pub name: String,
    pub source_confirmed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveStatus {
    Pending,
    Left,
    AlreadyAbsent,
    Refused,
    /// Not attempted because the batch stopped first.
    Postponed,
}

#[derive(Clone)]
pub struct Departure {
    pub id: i64,
    pub name: String,
    pub status: LeaveStatus,
    pub code: Option<&'static str>,
    pub wait_seconds: Option<u32>,
}

/// The latest batch, kept in memory until the next one.
#[derive(Clone, Default)]
pub struct Departures {
    pub running: bool,
    pub started_at: Option<DateTime<Utc>>,
    pub items: Vec<Departure>,
}

struct Batch {
    revision: i64,
    actor: String,
    client: Box<dyn Client>,
    cancel: CancellationToken,
    /// Every dialog seen in the single traversal this batch may need.
    listed: Option<HashSet<i64>>,
    waited: u32,
}

// Retry the same call after a short wait. A flood refusal means that
// Telegram did not carry the call out.
macro_rules! remote {
    ($service:expr, $batch:expr, $call:expr) => {
        loop {
            let result = $call.await;
            match result {
                Err(Failure {
                    seconds: Some(seconds),
                    ..
                }) => $service.wait_departure($batch, seconds).await?,
                result => break result,
            }
        }
    };
}

impl TelegramService {
    pub fn departures(&self) -> Departures {
        self.departures.borrow().clone()
    }

    pub fn observe_departures(&self) -> tokio::sync::watch::Receiver<Departures> {
        self.departures.subscribe()
    }

    /// Starts a batch and returns. Items are refused one by one, the call
    /// only for what concerns the whole request.
    pub async fn leave(
        self: &Arc<Self>,
        actor: &str,
        requests: Vec<LeaveRequest>,
        confirmed: bool,
    ) -> AppResult<()> {
        if !confirmed {
            return Err(refused(LEAVE_UNCONFIRMED));
        }
        let ids: Vec<_> = requests.iter().map(|r| r.id).collect();
        if ids.is_empty()
            || ids.len() > MAX_LEAVE
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
            || requests.iter().any(|r| r.name.len() > MAX_NAME)
        {
            return Err(refused(INVALID_REQUEST));
        }
        let mut work = self.acquire_work(false, None).await?;
        let cancel = self.history_shutdown.child_token();
        if cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        let data = self.credentials().await?;
        if data.session.is_none() || data.revocation_pending {
            return Err(refused(INVALID_STATE));
        }
        if self.waiting() {
            return Err(refused(FLOOD_WAIT));
        }
        let targets = self.store.leave_targets(&ids).await?;
        let client = self.open(&data)?;
        let items = requests
            .into_iter()
            .map(|request| {
                let (status, code) = match targets.get(&request.id) {
                    None => (LeaveStatus::Refused, Some(CHANNEL_UNKNOWN)),
                    Some(target) if !target.present => (LeaveStatus::AlreadyAbsent, None),
                    Some(target) if target.enabled && !request.source_confirmed => {
                        (LeaveStatus::Refused, Some(LEAVE_SOURCE_UNCONFIRMED))
                    }
                    Some(_) => (LeaveStatus::Pending, None),
                };
                Departure {
                    id: request.id,
                    name: request.name,
                    status,
                    code,
                    wait_seconds: None,
                }
            })
            .collect();
        let done = Completion::default();
        *work = Work::Leave {
            cancel: cancel.clone(),
            done: done.clone(),
        };
        self.departures.send_replace(Departures {
            running: true,
            started_at: Some(self.clock.now()),
            items,
        });
        let mut batch = Batch {
            revision: data.revision,
            actor: actor.to_owned(),
            client,
            cancel,
            listed: None,
            waited: 0,
        };
        let service = self.clone();
        let guard = WorkGuard::new(self, done);
        tokio::spawn(async move {
            let stop = match service.leave_pending(&mut batch).await {
                Ok(()) => Failure::new(CANCELLED),
                Err(failure) => {
                    tracing::warn!(code = failure.code, "Telegram departures stopped early");
                    failure
                }
            };
            drop(batch);
            let mut work = service.work.lock().await;
            service.settle_leave(&stop);
            service.history_wake.notify_one();
            *work = Work::Idle;
            guard.finish(None);
        });
        Ok(())
    }

    pub async fn cancel_leave(&self) -> AppResult<()> {
        let done = {
            let work = self.work.lock().await;
            let Work::Leave { cancel, done } = &*work else {
                return Err(refused(INVALID_STATE));
            };
            cancel.cancel();
            done.clone()
        };
        done.wait().await
    }

    /// Close the batch. Whatever was not attempted keeps the reason.
    pub(super) fn settle_leave(&self, stop: &Failure) {
        self.departures.send_if_modified(|batch| {
            if !batch.running {
                return false;
            }
            batch.running = false;
            for item in &mut batch.items {
                if item.status == LeaveStatus::Pending {
                    item.status = LeaveStatus::Postponed;
                    item.code = Some(stop.code);
                    item.wait_seconds = stop.seconds;
                }
            }
            true
        });
    }

    fn record_departure(&self, index: usize, status: LeaveStatus, code: Option<&'static str>) {
        self.departures.send_modify(|batch| {
            let item = &mut batch.items[index];
            item.status = status;
            item.code = code;
        });
    }

    async fn leave_pending(&self, batch: &mut Batch) -> Remote<()> {
        let pending: Vec<_> = self
            .departures
            .borrow()
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.status == LeaveStatus::Pending)
            .map(|(index, item)| (index, item.id, item.name.clone()))
            .collect();
        if pending.iter().any(|(_, id, _)| !batch.client.has_peer(*id)) {
            self.list_dialogs(batch).await?;
        }
        for (position, (index, id, name)) in pending.into_iter().enumerate() {
            if position > 0 {
                let next = self.clock.now() + PACE;
                tokio::select! {
                    biased;
                    _ = batch.cancel.cancelled() => {}
                    _ = self.clock.until(next) => {}
                }
            }
            if batch.cancel.is_cancelled() {
                return Err(Failure::new(CANCELLED));
            }
            match self.leave_one(batch, id, &name).await {
                Ok(left) => {
                    let status = if left {
                        LeaveStatus::Left
                    } else {
                        LeaveStatus::AlreadyAbsent
                    };
                    self.record_departure(index, status, None);
                    batch.client.invalidate_peer(id);
                    // Each departure is final and seconds apart, so it is
                    // saved at once instead of waiting for the batch.
                    let event = left.then(|| departure_event(&batch.actor, id, self.clock.now()));
                    self.store
                        .mark_left(batch.revision, id, event)
                        .await
                        .map_err(|_| Failure::new(STORE))?;
                }
                Err(failure) if failure.seconds.is_some() || failure.code == CANCELLED => {
                    return Err(failure);
                }
                Err(failure) => {
                    self.record_departure(index, LeaveStatus::Refused, Some(failure.code));
                    if !matches!(
                        failure.code,
                        CHANNEL_OWNED
                            | CHANNEL_CHANGED
                            | CHANNEL_INACCESSIBLE
                            | REJECTED
                            | INVALID_RESPONSE
                    ) {
                        return Err(failure);
                    }
                }
            }
        }
        Ok(())
    }

    /// `false` means that the account was already out of the dialog.
    async fn leave_one(&self, batch: &mut Batch, id: i64, name: &str) -> Remote<bool> {
        let membership = loop {
            if batch
                .listed
                .as_ref()
                .is_some_and(|listed| !listed.contains(&id))
            {
                return Ok(false);
            }
            match remote!(self, batch, batch.client.membership(id, &batch.cancel)) {
                // A saved handle can be stale. List once, then believe it.
                Err(failure) if failure.code == CHANNEL_INACCESSIBLE && batch.listed.is_none() => {
                    batch.client.invalidate_peer(id);
                    self.list_dialogs(batch).await?;
                }
                result => break result?,
            }
        };
        match membership {
            Membership::Gone => return Ok(false),
            Membership::Migrated => return Err(Failure::new(CHANNEL_CHANGED)),
            Membership::Member { name: current, .. } if current != name => {
                return Err(Failure::new(CHANNEL_CHANGED));
            }
            Membership::Member { owned: true, .. } => return Err(Failure::new(CHANNEL_OWNED)),
            Membership::Member { .. } => {}
        }
        match remote!(self, batch, batch.client.leave(id)) {
            Ok(()) => Ok(true),
            Err(failure) if failure.code == CHANNEL_ABSENT => Ok(false),
            // The request may have been carried out before its reply was
            // lost. Ask before reporting a failure.
            Err(failure) if matches!(failure.code, TIMEOUT | UNAVAILABLE | INVALID_RESPONSE) => {
                match batch.client.membership(id, &batch.cancel).await {
                    Ok(Membership::Gone) => Ok(true),
                    _ => Err(failure),
                }
            }
            Err(failure) => Err(failure),
        }
    }

    // From the first page, so that a dialog missing here is really gone.
    async fn list_dialogs(&self, batch: &mut Batch) -> Remote<()> {
        let mut listed = HashSet::new();
        loop {
            if batch.cancel.is_cancelled() {
                return Err(Failure::new(CANCELLED));
            }
            let page = remote!(self, batch, batch.client.page(&batch.cancel))?;
            listed.extend(page.channels.iter().map(|peer| peer.id));
            if page.truncated {
                return Err(Failure::new(TRUNCATED));
            }
            if !page.more {
                batch.listed = Some(listed);
                return Ok(());
            }
        }
    }

    async fn wait_departure(&self, batch: &mut Batch, seconds: u32) -> Remote<()> {
        self.flood(batch.revision, seconds)
            .await
            .map_err(|_| Failure::new(STORE))?;
        batch.waited = batch.waited.saturating_add(seconds);
        if seconds > SHORT_WAIT || batch.waited > WAIT_BUDGET {
            return Err(Failure::flood(seconds));
        }
        tokio::select! {
            biased;
            _ = batch.cancel.cancelled() => Err(Failure::new(CANCELLED)),
            _ = self.await_limit() => Ok(()),
        }
    }
}

fn departure_event(actor: &str, id: i64, at: DateTime<Utc>) -> NewDomainEvent {
    let mut event = new_global_domain_event(
        DomainEventActor::user_id(actor.to_owned()),
        DomainEventPayload::ConfigurationChanged(ConfigurationChangedEventData {
            resource_type: MEMBERSHIP_RESOURCE.to_owned(),
            resource_id: Some(id.to_string()),
            action: ConfigurationChangeAction::Deleted,
        }),
    );
    event.occurred_at = at;
    event
}
