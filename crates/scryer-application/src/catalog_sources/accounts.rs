use std::fmt;

use chrono::{DateTime, Utc};
use zeroize::Zeroizing;

use super::ports::EncryptedSourceUrl;
use super::refusal::{self, CatalogRefusal};
use super::secrets::SourceUrl;

pub const MAX_SOURCE_ACCOUNTS: usize = 50;
pub const MAX_ACCOUNT_CONNECTIONS: i32 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountKind {
    File,
    M3uUrl,
    Xtream,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::M3uUrl => "m3u_url",
            Self::Xtream => "xtream",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "file" => Some(Self::File),
            "m3u_url" => Some(Self::M3uUrl),
            "xtream" => Some(Self::Xtream),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpirationOrigin {
    Manual,
    Provider,
}

impl ExpirationOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Provider => "provider",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "provider" => Some(Self::Provider),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccountExpiration {
    pub at: DateTime<Utc>,
    pub origin: ExpirationOrigin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderStatus {
    Active,
    Expired,
    Blocked,
    Unknown,
}

impl ProviderStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "expired" => Some(Self::Expired),
            "blocked" => Some(Self::Blocked),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderInfo {
    pub status: ProviderStatus,
    pub expires_at: Option<DateTime<Utc>>,
    pub connections: Option<i32>,
    pub active: Option<i32>,
}

/// Only the fields needed to recheck a previously attempted account.
pub struct DueAccountCheck {
    pub id: String,
    pub url_revision: i64,
    pub url: EncryptedSourceUrl,
}

#[derive(Clone)]
pub struct AccountCheck {
    pub id: String,
    pub url_revision: i64,
    pub checked_at: DateTime<Utc>,
    pub result: Result<ProviderInfo, &'static str>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CatalogSourceAccount {
    pub id: String,
    pub source_id: String,
    pub label: String,
    pub kind: AccountKind,
    pub url: Option<EncryptedSourceUrl>,
    pub url_revision: i64,
    pub expiration: Option<AccountExpiration>,
    pub connections: i32,
    pub enabled: bool,
    pub position: i32,
    pub provider: Option<ProviderInfo>,
    pub checked_at: Option<DateTime<Utc>>,
    pub check_reason: Option<&'static str>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub const PROVIDER_RECHECK_SECONDS: i64 = 3_600;
pub const PROVIDER_CHECK_SECONDS: i64 = 86_400;

impl CatalogSourceAccount {
    pub(super) fn check_due(&self, now: DateTime<Utc>) -> bool {
        let urgent = self.provider.is_some_and(|info| {
            matches!(
                info.status,
                ProviderStatus::Expired | ProviderStatus::Blocked
            ) || info.expires_at.is_some_and(|at| at <= now)
        });
        let interval = if urgent {
            PROVIDER_RECHECK_SECONDS
        } else {
            PROVIDER_CHECK_SECONDS
        };
        self.checked_at
            .is_none_or(|at| now - at >= chrono::Duration::seconds(interval))
    }

    pub fn eligible_at(&self, now: DateTime<Utc>) -> bool {
        self.enabled
            && self.url.is_some()
            && self.expiration.is_none_or(|expiry| now < expiry.at)
            && !matches!(
                self.provider.map(|info| info.status),
                Some(ProviderStatus::Expired | ProviderStatus::Blocked)
            )
    }

    pub fn effective_connections(&self) -> i32 {
        self.provider
            .and_then(|info| info.connections)
            .map_or(self.connections, |limit| limit.min(self.connections))
    }
}

impl fmt::Debug for CatalogSourceAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CatalogSourceAccount")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("position", &self.position)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum AccountAddress {
    File(super::stored_files::StoredFile),
    M3uUrl(String),
    Xtream {
        server: Zeroizing<String>,
        username: Zeroizing<String>,
        password: Zeroizing<String>,
    },
}

impl fmt::Debug for AccountAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AccountAddress(<redacted>)")
    }
}

impl AccountAddress {
    pub fn into_url(self) -> Result<(AccountKind, SourceUrl), CatalogRefusal> {
        match self {
            Self::File(_) => Err(CatalogRefusal::new(refusal::ACCOUNT_INPUT_INVALID)),
            Self::M3uUrl(raw) => Ok((AccountKind::M3uUrl, SourceUrl::parse(&raw)?)),
            Self::Xtream {
                server,
                username,
                password,
            } => {
                let invalid = || CatalogRefusal::new(refusal::ACCOUNT_INPUT_INVALID);
                if username.trim().is_empty() || password.trim().is_empty() {
                    return Err(invalid());
                }
                let server = SourceUrl::parse(&server)?;
                let mut url = url::Url::parse(server.expose_raw()).map_err(|_| invalid())?;
                if url.query().is_some() || url.fragment().is_some() {
                    return Err(invalid());
                }
                url.path_segments_mut()
                    .map_err(|_| invalid())?
                    .pop_if_empty()
                    .push("get.php");
                let playlist =
                    SourceUrl::parse(url.as_str())?.with_xtream_credentials(&username, &password);
                Ok((AccountKind::Xtream, playlist))
            }
        }
    }
}

/// Settings supplied by the operator. The expiration type distinguishes
/// creation from an edit that can keep, clear or replace the expiration.
#[derive(Clone, PartialEq, Eq)]
pub struct AccountInput<Expiration = Option<DateTime<Utc>>> {
    pub label: String,
    pub kind: AccountKind,
    pub address: Option<AccountAddress>,
    pub expires_at: Expiration,
    pub connections: i32,
    pub enabled: bool,
}

impl<Expiration> fmt::Debug for AccountInput<Expiration> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountInput")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Account settings on edit. An absent expiration keeps the stored value
/// unless it came from the provider and the address is replaced. An explicit
/// null clears it, and a timestamp sets it.
pub type AccountUpdate = AccountInput<Option<Option<DateTime<Utc>>>>;

/// One operator change to the ordered accounts of a source.
pub enum AccountEdit {
    Add(AccountInput),
    Update(String, AccountUpdate),
    Remove(String),
    Reorder(Vec<String>),
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
