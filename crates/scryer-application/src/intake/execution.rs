//! Exact approval and bounded journal reads. No execution is scheduled here.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_domain::{
    DomainEventPayload, IntakeExecutionApprovedEventData, LibraryPermission, NewDomainEvent, User,
};
use serde::{Deserialize, Serialize};

use super::execution_review::Snapshot;
use super::identification::{check_group_id, page, page_after};
use super::inventory::{check_first, check_id};
use super::{InventoryList, refusal};
use crate::{
    AppError, AppResult, AppUseCase, DomainEventActor, domain_events::new_user_domain_event,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Mode {
    AllEligible,
    Selected,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub preview_id: String,
    pub expected_plan_version: i64,
    pub expected_selection_version: i64,
    pub mode: Mode,
    pub request_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Copying,
    Approved,
    Interrupted,
}

#[derive(Debug)]
pub struct Run {
    pub id: String,
    pub batch_id: String,
    pub review_id: Option<String>,
    pub state: RunState,
    pub effect_count: i64,
    pub reason: Option<String>,
    pub created_at: DateTime<Utc>,
    pub library_ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Intent {
    pub group_version: i64,
    pub snapshot: Snapshot,
    pub destination_key: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EffectState {
    Pending,
}

#[derive(Debug)]
pub struct Effect {
    pub sequence: i64,
    pub group_id: String,
    pub state: EffectState,
    pub intent: Intent,
    pub reason: Option<String>,
}

#[async_trait]
pub trait Repository: Send + Sync {
    async fn seal(
        &self,
        owner: &str,
        approval: &Approval,
        allowed_libraries: &[String],
        now: DateTime<Utc>,
    ) -> AppResult<Run>;

    async fn copy_page(&self, owner: &str, id: &str, now: DateTime<Utc>) -> AppResult<Run>;
    async fn get(&self, owner: &str, id: &str) -> AppResult<Run>;
    async fn history(
        &self,
        owner: &str,
        libraries: &[String],
        after: Option<&str>,
        limit: u32,
    ) -> AppResult<Vec<Run>>;

    async fn effects(
        &self,
        id: &str,
        group: Option<&str>,
        after: i64,
        limit: u32,
    ) -> AppResult<Vec<Effect>>;
}

pub struct Execution {
    store: Arc<dyn Repository>,
}

impl Execution {
    pub fn new(store: Arc<dyn Repository>) -> Self {
        Self { store }
    }

    pub async fn approve(
        &self,
        app: &AppUseCase,
        actor: &User,
        approval: Approval,
    ) -> AppResult<Run> {
        check_id(&approval.preview_id, refusal::EXEC_REVIEW_NOT_FOUND)?;
        if approval.request_id.is_empty()
            || approval.request_id.len() > 128
            || approval.request_id.chars().any(char::is_control)
        {
            return Err(crate::drive_connections::refusal::refused(
                crate::drive_connections::refusal::REQUEST_INVALID,
            ));
        }
        let libraries = libraries(app, actor).await?;
        let drive = app.drive_connections()?;
        let review = drive.intake_execution_review()?;
        let mut run = self
            .store
            .seal(&actor.id, &approval, &libraries, drive.intake_now())
            .await?;
        if run.state == RunState::Copying {
            review.wake();
        }
        while run.state == RunState::Copying {
            run = self
                .store
                .copy_page(&actor.id, &run.id, drive.intake_now())
                .await?;
        }
        Ok(run)
    }

    pub async fn get(&self, app: &AppUseCase, actor: &User, id: &str) -> AppResult<Run> {
        check_id(id, refusal::EXEC_NOT_FOUND)?;
        let run = self.store.get(&actor.id, id).await?;
        check_access(&libraries(app, actor).await?, &run.library_ids)?;
        Ok(run)
    }

    pub async fn history(
        &self,
        app: &AppUseCase,
        actor: &User,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Run>> {
        check_first(first)?;
        if let Some(id) = after {
            check_id(id, refusal::CURSOR_INVALID)?;
        }
        let libraries = libraries(app, actor).await?;
        let mut items = self
            .store
            .history(&actor.id, &libraries, after, first + 1)
            .await?;
        let more = items.len() > first as usize;
        items.truncate(first as usize);
        let next_cursor = items.last().filter(|_| more).map(|run| run.id.clone());
        Ok(InventoryList { items, next_cursor })
    }

    pub async fn effects(
        &self,
        app: &AppUseCase,
        actor: &User,
        id: &str,
        group: Option<&str>,
        after: Option<&str>,
        first: u32,
    ) -> AppResult<InventoryList<Effect>> {
        if let Some(group) = group {
            check_group_id(group)?;
        }
        let scope = format!("{id}:effects:{}:", group.unwrap_or_default());
        let after = page_after(&scope, after, first)?;
        let run = self.get(app, actor, id).await?;
        let rows = if run.state == RunState::Approved {
            self.store.effects(id, group, after, first + 1).await?
        } else {
            Vec::new()
        };
        Ok(page(rows, first, &scope, |effect| effect.sequence))
    }
}

async fn libraries(app: &AppUseCase, actor: &User) -> AppResult<Vec<String>> {
    app.authorized_library_ids(actor, None, LibraryPermission::ManageLibrary)
        .await
}

pub fn check_access(allowed: &[String], required: &[String]) -> AppResult<()> {
    if required.iter().all(|id| allowed.contains(id)) {
        Ok(())
    } else {
        Err(refusal::refused(refusal::PLAN_ROUTE, None, None))
    }
}

pub fn approval_event(owner: &str, run: &Run, now: DateTime<Utc>) -> AppResult<NewDomainEvent> {
    let review_id = run
        .review_id
        .clone()
        .ok_or_else(|| AppError::Repository("approved intake execution has no review ID".into()))?;
    let mut event = new_user_domain_event(
        DomainEventActor::user_id(owner.to_owned()),
        owner,
        DomainEventPayload::IntakeExecutionApproved(IntakeExecutionApprovedEventData {
            execution_id: run.id.clone(),
            batch_id: run.batch_id.clone(),
            review_id,
            effect_count: run.effect_count,
        }),
    );
    event.occurred_at = now;
    Ok(event)
}
