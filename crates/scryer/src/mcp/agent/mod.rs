//! Panel conversations. No request to the MCP HTTP route and no synthetic API key.
mod execution;
mod impact;
mod policy;
mod prompt;
mod service;
#[cfg(test)]
mod tests;

use super::confirm::{self, Confirmations, Redemption};
use crate::diagnostics_routes::DiagnosticsHost;
use crate::middleware::PanelCaller;
use scryer_infrastructure_datastore::agent as db;
use scryer_interface::agent::{AgentEvent, refusal};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use tokio::sync::{Semaphore, broadcast, oneshot};
use tokio_util::sync::CancellationToken;

type Reason = &'static str;
type Result<T> = std::result::Result<T, Reason>;
type Feed = broadcast::Sender<AgentEvent>;

pub(crate) struct Agent {
    store: db::AgentStore,
    host: OnceLock<Arc<DiagnosticsHost>>,
    slots: Arc<Semaphore>,
    registry: Registry,
}

#[derive(Default)]
struct Registry {
    active: Mutex<HashMap<String, Active>>,
    feeds: Mutex<HashMap<String, Weak<Feed>>>,
    user_slots: Mutex<HashMap<String, Weak<Semaphore>>>,
    confirmations: Confirmations,
}

struct Active {
    user: String,
    cancel: CancellationToken,
    pending: Option<Pending>,
}

struct Pending {
    preview: AgentEvent,
    binding: [u8; 32],
    answer: oneshot::Sender<bool>,
}

impl Agent {
    pub(crate) fn new(store: db::AgentStore) -> Self {
        Self {
            store,
            host: OnceLock::new(),
            slots: Arc::new(Semaphore::new(16)),
            registry: Registry::default(),
        }
    }

    pub(crate) fn attach_diagnostics(&self, host: Arc<DiagnosticsHost>) {
        assert!(self.host.set(host).is_ok());
    }
}

impl Registry {
    fn user_slot(&self, user: &str) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let mut slots = self.user_slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.retain(|_, entry| entry.strong_count() > 0);
        let limit = slots.get(user).and_then(Weak::upgrade).unwrap_or_else(|| {
            let limit = Arc::new(Semaphore::new(2));
            slots.insert(user.into(), Arc::downgrade(&limit));
            limit
        });
        limit.try_acquire_owned().map_err(|_| refusal::BUSY)
    }

    fn feed(&self, user: &str) -> Arc<Feed> {
        let mut feeds = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sender) = feeds.get(user).and_then(Weak::upgrade) {
            return sender;
        }
        feeds.retain(|_, s| s.strong_count() > 0);
        let sender = Arc::new(broadcast::channel(256).0);
        feeds.insert(user.to_owned(), Arc::downgrade(&sender));
        sender
    }

    fn active(&self) -> std::sync::MutexGuard<'_, HashMap<String, Active>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop(&self, user: &str, id: &str) -> bool {
        let mut active = self.active();
        let Some(run) = active.get_mut(id).filter(|a| a.user == user) else {
            return false;
        };
        run.cancel.cancel();
        run.pending = None;
        true
    }

    fn preview(&self, user: &str, id: &str) -> Option<AgentEvent> {
        self.active()
            .get(id)
            .filter(|a| a.user == user)?
            .pending
            .as_ref()
            .map(|p| p.preview.clone())
    }

    fn decide(&self, user: &str, id: &str, token: &str, approve: bool) -> Result<bool> {
        let mut active = self.active();
        let run = active
            .get_mut(id)
            .filter(|a| a.user == user && !a.cancel.is_cancelled())
            .ok_or(refusal::CONFIRMATION)?;
        let pending = run.pending.as_ref().ok_or(refusal::CONFIRMATION)?;
        if self.confirmations.redeem(token, id, user, pending.binding) != Redemption::Accepted
            || pending
                .preview
                .confirmation_id
                .as_ref()
                .map(|id| id.0.as_str())
                != Some(token)
        {
            return Err(refusal::CONFIRMATION);
        }
        let pending = run.pending.take().ok_or(refusal::CONFIRMATION)?;
        pending
            .answer
            .send(approve)
            .map_err(|_| refusal::CONFIRMATION)?;
        Ok(true)
    }

    async fn ask(
        &self,
        user: &str,
        id: &str,
        feed: &Feed,
        cancel: &CancellationToken,
        (operation, variables): (&super::catalog::Operation, Option<&serde_json::Value>),
        impact: &impact::Impact,
    ) -> Result<bool> {
        let binding = impact.binding(operation, variables);
        let token = self.confirmations.issue(id, user, binding);
        let event = AgentEvent {
            conversation_id: id.into(),
            kind: "CONFIRMATION".into(),
            operation: Some(operation.name.clone()),
            skill: operation.skills.first().map(|skill| skill.to_string()),
            purpose: impact.purpose(operation),
            reason: impact.reason.map(str::to_owned),
            affected_count: impact.count,
            affected_names: impact.names.clone(),
            variables: variables.map(|v| confirm::redacted(v).to_string()),
            confirmation_id: Some(token.into()),
            expires_at: Some((chrono::Utc::now() + confirm::CONFIRM_TTL).to_rfc3339()),
            ..Default::default()
        };
        let (answer, recv) = oneshot::channel();
        {
            let mut active = self.active();
            let current = active
                .get_mut(id)
                .filter(|a| a.user == user && !a.cancel.is_cancelled() && a.pending.is_none())
                .ok_or(refusal::STOPPED)?;
            current.pending = Some(Pending {
                preview: event.clone(),
                binding,
                answer,
            });
        }
        let _ = feed.send(event);
        let approved = tokio::select! {
            biased;
            ()=cancel.cancelled()=>return Err(refusal::STOPPED),
            answer=tokio::time::timeout(confirm::CONFIRM_TTL,recv)=>answer.is_ok_and(|r|matches!(r,Ok(true))),
        };
        if let Some(active) = self.active().get_mut(id) {
            active.pending = None
        }
        Ok(approved)
    }
}

struct Run {
    agent: Arc<Agent>,
    panel: PanelCaller,
    id: String,
    feed: Arc<Feed>,
    cancel: CancellationToken,
}

impl Run {
    fn user(&self) -> &str {
        &self.panel.caller.user().id
    }

    fn event(&self, kind: &str) -> AgentEvent {
        AgentEvent {
            conversation_id: self.id.clone().into(),
            kind: kind.to_owned(),
            ..Default::default()
        }
    }

    fn emit(&self, event: AgentEvent) {
        let _ = self.feed.send(event);
    }

    async fn live(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            return Err(refusal::STOPPED);
        }
        check_session(&self.panel).await
    }
}

fn session_matches(
    expected: Option<&str>,
    current: Option<&str>,
    exp: Option<i64>,
    now: i64,
) -> bool {
    expected == current && exp.is_none_or(|deadline| now < deadline)
}

async fn current_version(panel: &PanelCaller) -> Result<Option<String>> {
    panel
        .auth
        .app
        .current_actor_auth_session_version(panel.caller.user())
        .await
        .map_err(|_| refusal::SESSION)
}

async fn check_session(panel: &PanelCaller) -> Result<()> {
    let current = current_version(panel).await?;
    if !valid(panel)
        || !session_matches(
            panel.session_version.as_deref(),
            current.as_deref(),
            panel.expires_at,
            chrono::Utc::now().timestamp(),
        )
    {
        return Err(refusal::SESSION);
    }
    Ok(())
}

fn valid(panel: &PanelCaller) -> bool {
    panel.caller.full_session()
        && panel
            .expires_at
            .map_or(panel.authless, |exp| chrono::Utc::now().timestamp() < exp)
        && !panel.revocation.is_revoked()
        && panel.auth.auth_runtime.snapshot().epoch == panel.epoch
}

fn stored(err: db::StoreError) -> Reason {
    match err {
        db::StoreError::Missing => refusal::MISSING,
        db::StoreError::Invalid => refusal::INVALID,
        db::StoreError::Busy => refusal::BUSY,
        db::StoreError::Budget => refusal::BUDGET,
        db::StoreError::Unavailable => refusal::UNAVAILABLE,
    }
}
