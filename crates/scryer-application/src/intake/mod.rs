//! A read-only, single-page preview of ordered intake filters.

use std::sync::{Arc, LazyLock};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use unicode_normalization::UnicodeNormalization;

use crate::drive_connections::{self, refusal as drive_refusal};
use crate::{AppError, AppResult};
use refusal::refused;

mod filter;
pub mod refusal;
pub use filter::{FilterAction, FilterResult, FilterRule, FilterSyntax, FilterTarget};

pub const MAX_DEPTH: usize = 64;
const MAX_FIRST: u32 = 100;
const MAX_PATH_BYTES: usize = 4096;
const MAX_TOKEN_BYTES: usize = 4096;
static SLOT: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
static CURSOR_KEY: LazyLock<Option<[u8; 32]>> = LazyLock::new(|| {
    let mut key = [0; 32];
    aws_lc_rs::rand::fill(&mut key).ok()?;
    Some(key)
});

#[derive(Debug)]
pub struct IntakeItem {
    pub id: String,
    pub name: String,
    pub target: FilterTarget,
    pub size_bytes: Option<i64>,
}

#[derive(Debug)]
pub struct IntakeChildren {
    pub items: Vec<IntakeItem>,
    pub next_page_token: Option<String>,
}

#[derive(Debug)]
pub struct IntakeFilterPage {
    pub items: Vec<IntakeItem>,
    pub rule_matches: Vec<u32>,
    pub default_matches: u32,
    pub pruned_directories: u32,
    pub admitted_bytes: i64,
    pub next_cursor: Option<String>,
}

pub(crate) struct Preview {
    filter: filter::Filter,
    permit: OwnedSemaphorePermit,
    rules_hash: blake3::Hash,
}

impl Preview {
    pub(crate) async fn prepare(rules: Vec<FilterRule>, first: u32) -> AppResult<Self> {
        if !(1..=MAX_FIRST).contains(&first) {
            return Err(refused(
                refusal::FILTER_LIMIT,
                None,
                Some(("first", MAX_FIRST as usize)),
            ));
        }
        let permit = SLOT
            .clone()
            .try_acquire_owned()
            .map_err(|_| refused(refusal::FILTER_BUSY, None, None))?;
        tokio::task::spawn_blocking(move || {
            let filter = filter::Filter::compile(&rules)?;
            let rules = serde_json::to_vec(&rules).expect("filter rules serialize");
            Ok(Self {
                filter,
                permit,
                rules_hash: blake3::hash(&rules),
            })
        })
        .await
        .map_err(worker_failed)?
    }

    pub(crate) fn cursor(
        &self,
        root: &drive_connections::DriveRoot,
        folder_id: &str,
        credential: &drive_connections::DriveCredential,
        first: u32,
    ) -> AppResult<Cursor> {
        let key = CURSOR_KEY
            .as_ref()
            .ok_or_else(|| AppError::Repository("intake cursor key unavailable".into()))?;
        let scope = serde_json::to_vec(&(
            &root.folder_id,
            &root.drive_id,
            folder_id,
            &credential.account_id,
            credential.revision,
            first,
            self.rules_hash.to_hex().as_str(),
        ))
        .expect("cursor scope serializes");
        Ok(Cursor(blake3::keyed_hash(key, &scope)))
    }

    pub(crate) async fn finish(
        self,
        children: IntakeChildren,
        cursor: Cursor,
    ) -> AppResult<IntakeFilterPage> {
        tokio::task::spawn_blocking(move || {
            let Self {
                filter,
                permit: _permit,
                ..
            } = self;
            let mut page = IntakeFilterPage {
                items: Vec::new(),
                rule_matches: vec![0; filter.len()],
                default_matches: 0,
                pruned_directories: 0,
                admitted_bytes: 0,
                next_cursor: children
                    .next_page_token
                    .map(|token| cursor.encode(&token))
                    .transpose()?,
            };
            for item in children.items {
                if item.name.is_empty() || item.name.contains('/') {
                    return Err(refused(refusal::PATH_INVALID, None, None));
                }
                let directory = item.target == FilterTarget::Directory;
                let suffix = directory as usize;
                let path_limit = || {
                    refused(
                        refusal::FILTER_LIMIT,
                        None,
                        Some(("pathBytes", MAX_PATH_BYTES)),
                    )
                };
                if item.name.len() + suffix > MAX_PATH_BYTES {
                    return Err(path_limit());
                }
                let mut path: String = item.name.nfc().collect();
                if directory {
                    path.push('/');
                }
                if path.len() > MAX_PATH_BYTES {
                    return Err(path_limit());
                }
                let result = filter.evaluate(item.target, &path);
                if let Some(index) = result.rule_index {
                    page.rule_matches[index] += 1;
                } else if !directory {
                    page.default_matches += 1;
                }
                if result.action == FilterAction::Include {
                    if let Some(size) = item.size_bytes.filter(|_| !directory) {
                        page.admitted_bytes =
                            page.admitted_bytes.checked_add(size).ok_or_else(|| {
                                drive_refusal::refused(drive_refusal::LISTING_INCOMPLETE)
                            })?;
                    }
                    page.items.push(item);
                } else if directory {
                    page.pruned_directories += 1;
                }
            }
            Ok(page)
        })
        .await
        .map_err(worker_failed)?
    }
}

fn worker_failed(_: tokio::task::JoinError) -> AppError {
    AppError::Repository("intake preview worker failed".into())
}

/// Binds the provider continuation to this query and process.
pub(crate) struct Cursor(blake3::Hash);

impl Cursor {
    fn encode(&self, token: &str) -> AppResult<String> {
        if token.len() > MAX_TOKEN_BYTES || token.is_empty() {
            return Err(drive_refusal::refused(drive_refusal::LISTING_INCOMPLETE));
        }
        let tag = blake3::keyed_hash(self.0.as_bytes(), token.as_bytes());
        Ok(format!(
            "{}.{}",
            tag.to_hex(),
            URL_SAFE_NO_PAD.encode(token)
        ))
    }

    pub(crate) fn decode(&self, cursor: &str) -> AppResult<String> {
        let invalid = || refused(refusal::CURSOR_INVALID, None, None);
        if cursor.len() > 65 + (MAX_TOKEN_BYTES * 4).div_ceil(3) {
            return Err(invalid());
        }
        let (tag, token) = cursor.split_once('.').ok_or_else(invalid)?;
        let tag = blake3::Hash::from_hex(tag).map_err(|_| invalid())?;
        let token = URL_SAFE_NO_PAD.decode(token).map_err(|_| invalid())?;
        if tag != blake3::keyed_hash(self.0.as_bytes(), &token) {
            return Err(invalid());
        }
        String::from_utf8(token).map_err(|_| invalid())
    }
}
