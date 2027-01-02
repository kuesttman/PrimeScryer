//! GraphQL index site types. The folder password is accepted on input and
//! never returned; a payload says only whether one is stored.
use async_graphql::{ID, InputObject, SimpleObject};
use chrono::{DateTime, Utc};
use scryer_application::index_source::{IndexSource, PasswordChange, Secret};

/// An index site the operator registered.
#[derive(SimpleObject)]
#[graphql(name = "IndexSource")]
pub struct IndexSourcePayload {
    /// Identifier of the site.
    id: ID,
    /// Display name.
    name: String,
    /// Address of the folder, always ending in a slash.
    base_url: String,
    /// Whether the instance holds a folder password.
    has_password: bool,
    /// When the folder was last read.
    checked_at: Option<DateTime<Utc>>,
    /// Result code of the last read, INDEX_SOURCE_READ when it worked.
    result_code: Option<String>,
    /// Entries on the first page of the folder in the last read.
    item_count: Option<i32>,
}

impl From<IndexSource> for IndexSourcePayload {
    fn from(source: IndexSource) -> Self {
        Self {
            id: source.id.into(),
            name: source.name,
            base_url: source.base_url,
            has_password: source.encrypted.is_some(),
            checked_at: source.checked_at,
            result_code: source.result_code,
            item_count: source
                .item_count
                .map(|count| i32::try_from(count).unwrap_or(i32::MAX)),
        }
    }
}

/// Settings of an index site.
#[derive(InputObject)]
pub struct IndexSourceInput {
    /// Display name, unique among the sites.
    pub name: String,
    /// Public HTTP or HTTPS address of the folder, without credentials or a
    /// query.
    pub base_url: String,
    /// New folder password. Omit to keep the current one at the same address.
    #[graphql(secret)]
    password: Option<String>,
    /// Forget the saved password. Ignored when a new one is supplied.
    #[graphql(default)]
    remove_password: bool,
}

impl IndexSourceInput {
    /// The name, the address and what happens to the saved password.
    pub fn into_parts(self) -> (String, String, PasswordChange) {
        let password = match self.password {
            Some(password) => PasswordChange::Set(Secret(password)),
            None if self.remove_password => PasswordChange::Remove,
            None => PasswordChange::Keep,
        };
        (self.name, self.base_url, password)
    }
}
