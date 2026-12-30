//! Local authorization of the restricted writer and on-demand root diagnostics.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use scryer_domain::{
    ConfigurationChangeAction, ConfigurationChangedEventData, DomainEvent, DomainEventPayload,
    NewDomainEvent,
};
use scryer_google_drive::DriveWriter;
use tokio::{sync::Mutex, time::Instant};

use super::domain::{DriveRootDiagnostic, MAX_ROOTS, OAuthStart};
use super::ports::{AccountWrite, AuthorizedDriveWrite, WriteAccessChange};
use super::refusal::{self, refused};
use super::service::{DriveConnections, checked_id, require_live, written};
use crate::{AppResult, DomainEventActor, domain_events::new_global_domain_event};

const DIAGNOSTIC_CONCURRENCY: usize = 4;
const DIAGNOSTIC_TIMEOUT: Duration = Duration::from_secs(60);

/// Coordinates issuance with commits that invalidate a held writer. At most
/// one writer per stored account, with its pacing shared across callers.
/// A repository error can arrive after commit, so it invalidates them too.
pub(super) type WriteClients = Arc<Mutex<HeldWriters>>;

#[derive(Default)]
pub(super) struct HeldWriters(HashMap<String, Arc<DriveWriter>>);

impl HeldWriters {
    pub(super) fn retire(&mut self, account_id: &str) {
        if let Some(writer) = self.0.remove(account_id) {
            writer.retire();
        }
    }

    pub(super) fn retire_all(&mut self) {
        for (_, writer) in self.0.drain() {
            writer.retire();
        }
    }
}

/// The same audit event for explicit and indirect changes to write access.
pub fn write_access_event(
    actor_id: &str,
    account_id: &str,
    enabled: bool,
    at: DateTime<Utc>,
) -> NewDomainEvent {
    let mut event = new_global_domain_event(
        DomainEventActor::user_id(actor_id.to_owned()),
        DomainEventPayload::ConfigurationChanged(ConfigurationChangedEventData {
            resource_type: "drive_account_write_access".to_owned(),
            resource_id: Some(account_id.to_owned()),
            action: if enabled {
                ConfigurationChangeAction::Saved
            } else {
                ConfigurationChangeAction::Deleted
            },
        }),
    );
    event.occurred_at = at;
    event
}

impl DriveConnections {
    /// Check the shared account before reserving any work in another run.
    /// Never wait for quota under the writer cache lock.
    pub(crate) async fn dispatch_cooldown(&self, id: &str) -> Option<Duration> {
        let writer = self.write_clients.lock().await.0.get(id).cloned()?;
        writer.quota_remaining()?;
        let _ = writer.wait_for_quota().await;
        writer.quota_remaining()
    }

    /// Applies a local change or starts the write consent of the same Google user.
    pub async fn set_write_access(
        &self,
        actor_id: &str,
        account_id: &str,
        expected_revision: i64,
        enabled: bool,
    ) -> AppResult<(Option<OAuthStart>, Option<DomainEvent>)> {
        checked_id(account_id)?;
        let change = self.write_access_change(actor_id, account_id, expected_revision, enabled);
        let write_clients = self.write_clients.clone();
        let store = self.store.clone();
        let id = account_id.to_owned();
        let (outcome, event) = self
            .to_the_end(async move {
                let mut clients = write_clients.lock().await;
                let result = store.set_write_access(&id, change).await;
                if matches!(&result, Ok((AccountWrite::Done, _)) | Err(_)) {
                    clients.retire(&id);
                }
                result
            })
            .await?;

        if outcome == AccountWrite::WriteConsentRequired {
            let pending = self
                .begin_oauth_with_scope(
                    actor_id,
                    Some(account_id),
                    None,
                    false,
                    Some(expected_revision),
                )
                .await?;
            return Ok((Some(pending), None));
        }
        written(outcome)?;
        Ok((None, event))
    }

    pub(super) fn write_access_change(
        &self,
        actor_id: &str,
        account_id: &str,
        expected_revision: i64,
        enabled: bool,
    ) -> WriteAccessChange {
        WriteAccessChange {
            expected_revision,
            actor_id: actor_id.to_owned(),
            enabled,
            event: write_access_event(actor_id, account_id, enabled, self.clock.now()),
        }
    }

    /// Returns the writer for this exact credential revision and the currently
    /// configured roots. Acquiring it authenticates no request against Google.
    pub async fn write_client(
        &self,
        account_id: &str,
        expected_credential_revision: i64,
    ) -> AppResult<Arc<DriveWriter>> {
        self.get_write_client(account_id, expected_credential_revision, None)
            .await
    }

    pub(crate) async fn write_client_with_revision(
        &self,
        account_id: &str,
        expected_credential_revision: i64,
        expected_write_revision: i64,
    ) -> AppResult<Arc<DriveWriter>> {
        self.get_write_client(
            account_id,
            expected_credential_revision,
            Some(expected_write_revision),
        )
        .await
    }

    async fn get_write_client(
        &self,
        account_id: &str,
        expected_credential_revision: i64,
        expected_write_revision: Option<i64>,
    ) -> AppResult<Arc<DriveWriter>> {
        let mut clients = self.write_clients.lock().await;
        let (account, sealed) = self.stored(account_id).await?;
        if expected_write_revision.is_some_and(|revision| {
            !account.is_primary || account.write_access.revision != revision
        }) {
            return Err(crate::intake::refusal::refused(
                crate::intake::refusal::EXEC_WRITE_GRANT_CHANGED,
                None,
                None,
            ));
        }
        if expected_credential_revision != account.credential_revision {
            return Err(refused(refusal::CREDENTIAL_CHANGED));
        }
        if account.current_write_grant().is_none() {
            return Err(refused(refusal::WRITE_DISABLED));
        }
        require_live(&account)?;
        if let Some(held) = clients.0.get(account_id) {
            return Ok(held.clone());
        }
        let credential = self.credential(&account, &sealed)?;
        let roots = self.store.list_roots().await?;
        let writer = Arc::new(
            self.gateway
                .build_writer(AuthorizedDriveWrite { credential, roots })
                .map_err(refused)?,
        );
        clients.0.insert(account.id, writer.clone());
        Ok(writer)
    }

    /// Reads each configured root on demand and reports individual refusals.
    pub async fn diagnose_roots(&self, account_id: &str) -> AppResult<Vec<DriveRootDiagnostic>> {
        let (account, sealed) = self.stored(account_id).await?;
        require_live(&account)?;
        let roots = self.store.list_roots().await?;
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let credential = self.credential(&account, &sealed)?;
        let deadline = Instant::now() + DIAGNOSTIC_TIMEOUT;
        let diagnostics = stream::iter(roots.into_iter().take(MAX_ROOTS).map(|root| {
            let credential = &credential;
            async move {
                let access = tokio::time::timeout_at(
                    deadline,
                    self.gateway.diagnose_root(credential, &root, deadline),
                )
                .await
                .unwrap_or(Err(refusal::UNAVAILABLE));
                DriveRootDiagnostic {
                    drive_id: root.drive_id,
                    drive_name: root.drive_name,
                    folder_name: root.folder_name,
                    access,
                }
            }
        }))
        .buffered(DIAGNOSTIC_CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        if diagnostics
            .iter()
            .any(|check| matches!(check.access, Err(refusal::OAUTH_REVOKED)))
        {
            self.record_revoked(&credential).await?;
        }
        Ok(diagnostics)
    }
}
