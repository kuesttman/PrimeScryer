//! Bounded, single-use authorization flows owned by the Drive connections.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use chrono::{DateTime, TimeDelta, Utc};
use scryer_domain::DomainEvent;
use scryer_google_drive::OAuthScope;

use super::domain::{DriveAccount, DriveAccountKind, OAuthStart, SealedSecret, SecretText};
use super::ports::{AccountWrite, NewDriveAccount};
use super::refusal::{self, refused};
use super::service::{DriveConnections, written};
use crate::AppResult;

const FLOW_TTL: TimeDelta = TimeDelta::minutes(10);
const MAX_PENDING: usize = 32;
const PENDING_REVISION: i64 = 1;

struct Pending {
    actor_id: String,
    state: String,
    expires_at: DateTime<Utc>,
    continuation: SealedSecret,
    replacement: Option<(String, i64)>,
    allow_account_change: bool,
    write_revision: Option<i64>,
}

#[derive(Default)]
pub(super) struct PendingOAuthFlows(Mutex<HashMap<String, Pending>>);

impl DriveConnections {
    /// Starts a new login, or replaces the credentials of a connected Google
    /// account. A replacement can reuse the previously sealed OAuth client.
    /// By default, an existing connection can only reconnect the same account.
    pub async fn begin_oauth(
        &self,
        actor_id: &str,
        account_id: Option<&str>,
        client: Option<SecretText>,
        allow_account_change: bool,
    ) -> AppResult<OAuthStart> {
        self.begin_oauth_with_scope(actor_id, account_id, client, allow_account_change, None)
            .await
    }

    pub(super) async fn begin_oauth_with_scope(
        &self,
        actor_id: &str,
        account_id: Option<&str>,
        client: Option<SecretText>,
        allow_account_change: bool,
        write_revision: Option<i64>,
    ) -> AppResult<OAuthStart> {
        let mut stored_client = None;
        let mut login_hint = None;
        let replacement = if let Some(account_id) = account_id {
            let (account, stored) = self.stored(account_id).await?;
            if account.kind != DriveAccountKind::OauthUser {
                return Err(refused(refusal::OAUTH_ACCOUNT_KIND));
            }
            if write_revision.is_some_and(|revision| revision != account.write_access.revision) {
                return Err(refused(refusal::WRITE_REVISION_CONFLICT));
            }
            if client.is_none() {
                stored_client = Some(
                    self.cipher
                        .open(account_id, account.credential_revision, &stored)
                        .map_err(refused)?,
                );
            }
            if !allow_account_change {
                login_hint = Some(account.email);
            }
            Some((account.id, account.credential_revision))
        } else {
            None
        };

        let flow_id = uuid::Uuid::new_v4().to_string();
        // Distinct from the flow id returned to the panel.
        let state = uuid::Uuid::new_v4().simple().to_string();
        let prepared = self
            .gateway
            .begin_oauth(
                client.as_ref(),
                stored_client.as_ref(),
                &state,
                login_hint.as_deref(),
                if write_revision.is_some() {
                    OAuthScope::Write
                } else {
                    OAuthScope::Readonly
                },
            )
            .map_err(refused)?;
        let continuation = self
            .cipher
            .seal(&flow_id, PENDING_REVISION, &prepared.continuation)
            .map_err(refused)?;

        let mut flows = self
            .pending_oauth
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now();
        flows.retain(|_, flow| flow.expires_at > now);
        if flows.len() >= MAX_PENDING {
            return Err(refused(refusal::OAUTH_LIMIT_REACHED));
        }
        flows.insert(
            flow_id.clone(),
            Pending {
                actor_id: actor_id.to_owned(),
                state,
                expires_at: now + FLOW_TTL,
                continuation,
                replacement,
                allow_account_change,
                write_revision,
            },
        );
        Ok(OAuthStart {
            flow_id,
            authorization_url: prepared.url,
        })
    }

    /// Consumes the flow before contacting Google. Only the starting actor
    /// can consume it, and concurrent submissions cannot exchange it twice.
    pub async fn finish_oauth(
        &self,
        actor_id: &str,
        flow_id: &str,
        response: SecretText,
    ) -> AppResult<Option<DomainEvent>> {
        let flow = {
            let mut flows = self
                .pending_oauth
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let now = self.clock.now();
            flows.retain(|_, flow| flow.expires_at > now);
            flows
                .get(flow_id)
                .filter(|flow| flow.actor_id == actor_id)
                .ok_or_else(|| refused(refusal::OAUTH_STATE_INVALID))?;
            flows
                .remove(flow_id)
                .expect("flow checked under the same lock")
        };
        let replacement = if let Some((id, expected_revision)) = flow.replacement {
            let (account, _) = self.stored(&id).await?;
            if flow
                .write_revision
                .is_some_and(|revision| revision != account.write_access.revision)
            {
                return Err(refused(refusal::WRITE_REVISION_CONFLICT));
            }
            if account.credential_revision != expected_revision {
                return Err(refused(refusal::CREDENTIAL_CHANGED));
            }
            Some(account)
        } else {
            None
        };
        let continuation = self
            .cipher
            .open(flow_id, PENDING_REVISION, &flow.continuation)
            .map_err(refused)?;
        let key = self
            .gateway
            .finish_oauth(&continuation, &flow.state, &response)
            .await
            .map_err(refused)?;
        if let Some(account) = replacement {
            // OAuth stores Google's stable Drive permission id in key_id.
            if !flow.allow_account_change && key.key_id != account.key_id {
                return Err(refused(refusal::OAUTH_ACCOUNT_CHANGED));
            }
            let change = flow
                .write_revision
                .map(|revision| self.write_access_change(actor_id, &account.id, revision, true));
            return self
                .replace_credential(actor_id, account, key, change)
                .await;
        }

        let now = self.clock.now();
        let id = uuid::Uuid::new_v4().to_string();
        let secret = self.cipher.seal(&id, 1, &key.secret).map_err(refused)?;
        let account = DriveAccount {
            id,
            kind: DriveAccountKind::OauthUser,
            email: key.email,
            project_id: None,
            key_id: key.key_id,
            credential_revision: 1,
            write_access: Default::default(),
            is_primary: false,
            last_tested_at: None,
            last_test_reason: None,
            created_at: now,
            updated_at: now,
        };
        let writes = self
            .store
            .insert_accounts(vec![NewDriveAccount {
                account,
                secret,
                created_by_user_id: Some(actor_id.to_owned()),
            }])
            .await?;
        match writes.as_slice() {
            [AccountWrite::LimitReached] => Err(refused(refusal::ACCOUNT_LIMIT_REACHED)),
            [result] => written(*result).map(|_| None),
            _ => Err(refused(refusal::CREDENTIAL_CHANGED)),
        }
    }
}
