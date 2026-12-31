use std::collections::HashMap;

use super::{CatalogSourceService, checked_id, not_found, refused, validate_source_name, written};
use crate::AppResult;
use crate::catalog_sources::accounts::{AccountAddress, AccountKind};
use crate::catalog_sources::accounts::{
    AccountEdit, AccountExpiration, AccountInput, CatalogSourceAccount, ExpirationOrigin,
    MAX_ACCOUNT_CONNECTIONS, MAX_SOURCE_ACCOUNTS,
};
use crate::catalog_sources::domain::{CatalogSource, SourceOrigin, check_text};
use crate::catalog_sources::file_analysis::FileReservations;
use crate::catalog_sources::ports::EncryptedSourceUrl;
use crate::catalog_sources::refusal::{self, CatalogRefusal};
use crate::catalog_sources::runtime_ports::SourceChange;
use crate::catalog_sources::secrets::SourceUrl;
use crate::catalog_sources::stored_files::{Activation, StoredFile};
use chrono::{DateTime, Utc};

const MAX_ACCOUNT_LABEL: usize = 120;

pub(super) struct PreparedAccount<Expiration = Option<DateTime<Utc>>> {
    pub(super) input: AccountInput<Expiration>,
    pub(super) url: Option<SourceUrl>,
    pub(super) file: Option<StoredFile>,
}

impl<Expiration> PreparedAccount<Expiration> {
    pub(super) fn new(mut input: AccountInput<Expiration>) -> AppResult<Self> {
        input.label = input.label.trim().to_owned();
        if check_text("label", &input.label, 1, MAX_ACCOUNT_LABEL).is_err() {
            return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
        }
        if !(1..=MAX_ACCOUNT_CONNECTIONS).contains(&input.connections) {
            return Err(refused(refusal::ACCOUNT_CONNECTIONS_INVALID));
        }
        let mut file = None;
        let url = match input.address.take() {
            Some(AccountAddress::File(upload)) if input.kind == AccountKind::File => {
                validate_label(&input.label, None)?;
                file = Some(upload);
                None
            }
            Some(address) => {
                let (kind, url) = address.into_url().map_err(CatalogRefusal::into_app_error)?;
                if kind != input.kind {
                    return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
                }
                validate_label(&input.label, Some(&url))?;
                Some(url)
            }
            None => None,
        };
        Ok(Self { input, url, file })
    }
}

impl CatalogSourceService {
    /// Reads the accounts of a page of sources in one query.
    pub async fn accounts(&self, source_ids: &[String]) -> AppResult<Vec<CatalogSourceAccount>> {
        self.sources.source_accounts(source_ids).await
    }

    /// Applies one account change, guarded by the source revision read before
    /// validation. Position is dense and determined by the order of the list.
    pub async fn edit_accounts(
        &self,
        source_id: &str,
        edit: AccountEdit,
    ) -> AppResult<CatalogSource> {
        self.edit_accounts_with_analyses(source_id, edit, None)
            .await
    }

    /// Consume reserved analyses only after the store confirms the edit.
    pub async fn edit_accounts_with_analyses(
        &self,
        source_id: &str,
        edit: AccountEdit,
        analyses: Option<FileReservations<'_>>,
    ) -> AppResult<CatalogSource> {
        checked_id(source_id)?;
        let source_ids = [source_id.to_owned()];
        let source = self
            .sources
            .get_source(source_id)
            .await?
            .ok_or_else(not_found)?;
        if source.archived_at.is_some() {
            return Err(refused(refusal::ARCHIVED));
        }
        if source.origin == SourceOrigin::Upload {
            return Err(refused(refusal::UPLOAD_HAS_NO_URL));
        }
        let mut accounts = self.accounts(&source_ids).await?;
        let now = self.clock.now();
        match edit {
            AccountEdit::Add(input) => {
                if accounts.len() >= MAX_SOURCE_ACCOUNTS {
                    return Err(refused(refusal::ACCOUNT_LIMIT_REACHED));
                }
                let input = PreparedAccount::new(input)?;
                validate_source_name(
                    source.name.as_str(),
                    input.url.as_ref().map(SourceUrl::expose_raw),
                )
                .map_err(CatalogRefusal::into_app_error)?;
                accounts.push(self.new_account(source_id, input, accounts.len(), now)?);
            }
            AccountEdit::Update(id, input) => {
                let account = accounts
                    .iter_mut()
                    .find(|account| account.id == id)
                    .ok_or_else(|| refused(refusal::ACCOUNT_NOT_FOUND))?;
                let input = PreparedAccount::new(input)?;
                if account.kind == AccountKind::File && input.input.kind != AccountKind::File {
                    return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
                }
                if let Some(file) = input.file {
                    if file.identity.account_id != account.id
                        || file.activation
                            != Some(Activation::Replace {
                                revision: account.url_revision,
                            })
                    {
                        return Err(refused(refusal::EDIT_CONFLICT));
                    }
                    account.url = Some(EncryptedSourceUrl::local(file));
                    account.url_revision += 1;
                    account.provider = None;
                    account.checked_at = None;
                    account.check_reason = None;
                    if account
                        .expiration
                        .is_some_and(|e| e.origin == ExpirationOrigin::Provider)
                    {
                        account.expiration = None;
                    }
                } else if let Some(url) = &input.url {
                    validate_source_name(source.name.as_str(), Some(url.expose_raw()))
                        .map_err(CatalogRefusal::into_app_error)?;
                    account.url = Some(
                        self.cipher
                            .encrypt(url)
                            .map_err(CatalogRefusal::into_app_error)?,
                    );
                    account.url_revision += 1;
                    account.provider = None;
                    account.checked_at = None;
                    account.check_reason = None;
                    if account
                        .expiration
                        .is_some_and(|expiration| expiration.origin == ExpirationOrigin::Provider)
                    {
                        account.expiration = None;
                    }
                } else {
                    if input.input.kind != account.kind {
                        return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
                    }
                    let url = self.open_account(account)?;
                    validate_label(&input.input.label, url.as_ref())?;
                }
                account.kind = input.input.kind;
                account.label = input.input.label;
                if let Some(at) = input.input.expires_at {
                    account.expiration = manual_expiration(at);
                }
                account.connections = input.input.connections;
                account.enabled = input.input.enabled;
                account.updated_at = now;
            }
            AccountEdit::Remove(id) => {
                let position = accounts
                    .iter()
                    .position(|account| account.id == id)
                    .ok_or_else(|| refused(refusal::ACCOUNT_NOT_FOUND))?;
                accounts.remove(position);
            }
            AccountEdit::Reorder(ids) => {
                if ids.len() != accounts.len() {
                    return Err(refused(refusal::ACCOUNT_ORDER_INVALID));
                }
                let mut by_id: HashMap<_, _> = accounts
                    .into_iter()
                    .map(|account| (account.id.clone(), account))
                    .collect();
                accounts = ids
                    .into_iter()
                    .map(|id| {
                        by_id
                            .remove(&id)
                            .ok_or_else(|| refused(refusal::ACCOUNT_ORDER_INVALID))
                    })
                    .collect::<AppResult<Vec<_>>>()?;
            }
        }
        for (position, account) in accounts.iter_mut().enumerate() {
            if account.position != position as i32 {
                account.position = position as i32;
                account.updated_at = now;
            }
        }
        let activates_file = accounts.iter().any(|account| {
            account
                .url
                .as_ref()
                .and_then(EncryptedSourceUrl::file)
                .is_some_and(|file| file.activation.is_some())
        });
        let result = written(
            self.sources
                .write_source_accounts(&source, accounts, now)
                .await?,
        )?;
        if let Some(analyses) = analyses {
            analyses.commit();
        }
        if let Some(files) = self.files.as_ref().and_then(std::sync::Weak::upgrade) {
            files.signal_cleanup();
            if activates_file && result.enabled {
                files.signal_sync();
            }
        }
        self.changed(source_id, SourceChange::Edited).await;
        Ok(result)
    }

    pub(super) fn open_account(
        &self,
        account: &CatalogSourceAccount,
    ) -> AppResult<Option<SourceUrl>> {
        if account.kind == AccountKind::File {
            return Ok(None);
        }
        account
            .url
            .as_ref()
            .map(|url| self.cipher.decrypt(url))
            .transpose()
            .map_err(CatalogRefusal::into_app_error)
    }

    pub(super) fn new_account(
        &self,
        source_id: &str,
        prepared: PreparedAccount,
        position: usize,
        now: DateTime<Utc>,
    ) -> AppResult<CatalogSourceAccount> {
        let PreparedAccount { input, url, file } = prepared;
        let (id, sealed) = if let Some(file) = file {
            if file.activation != Some(Activation::Create) {
                return Err(refused(refusal::ACCOUNT_INPUT_INVALID));
            }
            (
                file.identity.account_id.clone(),
                EncryptedSourceUrl::local(file),
            )
        } else {
            let url = url.ok_or_else(|| refused(refusal::URL_REQUIRED))?;
            let sealed = self
                .cipher
                .encrypt(&url)
                .map_err(CatalogRefusal::into_app_error)?;
            (uuid::Uuid::new_v4().to_string(), sealed)
        };
        Ok(CatalogSourceAccount {
            id,
            source_id: source_id.to_owned(),
            label: input.label,
            kind: input.kind,
            url: Some(sealed),
            url_revision: 0,
            expiration: manual_expiration(input.expires_at),
            connections: input.connections,
            enabled: input.enabled,
            position: position as i32,
            provider: None,
            checked_at: None,
            check_reason: None,
            created_at: now,
            updated_at: now,
        })
    }
}

fn manual_expiration(at: Option<DateTime<Utc>>) -> Option<AccountExpiration> {
    at.map(|at| AccountExpiration {
        at,
        origin: ExpirationOrigin::Manual,
    })
}

pub(super) fn validate_label(label: &str, url: Option<&SourceUrl>) -> AppResult<()> {
    validate_source_name(label, url.map(SourceUrl::expose_raw))
        .map(|_| ())
        .map_err(|_| refused(refusal::ACCOUNT_INPUT_INVALID))
}
