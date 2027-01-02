//! Read-only Drive intake filters and inventory.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout_at};
use unicode_normalization::UnicodeNormalization;

use crate::drive_connections::{self, refusal as drive_refusal};
use crate::{AppError, AppResult};
use refusal::refused;

pub mod archive_scope;
mod discard_path;
pub mod execution;
pub mod execution_review;
mod filter;
pub mod identification;
mod inventory;
pub use discard_path::DiscardPaths;
pub use inventory::*;
pub mod refusal;
pub use filter::{FilterAction, FilterResult, FilterRule, FilterSyntax, FilterTarget};

pub const MAX_DEPTH: usize = 64;
pub(crate) const PAGE_BUDGET: Duration = Duration::from_secs(60);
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
    pub md5: Option<String>,
    pub can_list_children: bool,
    pub mime_type: Option<String>,
    pub version: Option<u64>,
}

/// Where the gateway must prove a page belongs before listing it.
pub struct IntakeScope<'a> {
    pub root: &'a drive_connections::DriveRoot,
    pub entry: Option<IntakePath<'a>>,
    pub ancestors: Option<(&'a mut IntakeAncestorCache, chrono::DateTime<chrono::Utc>)>,
}

/// The previously observed relative path from the selected entry to the folder.
pub struct IntakePath<'a> {
    pub folder_id: &'a str,
    pub relative_path: &'a str,
    /// Never listed, and never an entry.
    pub discards: &'a DiscardPaths,
}

#[derive(Debug)]
pub struct IntakeChildren {
    /// Includes skipped shortcuts.
    pub observed: usize,
    pub skipped_ids: Vec<String>,
    pub items: Vec<IntakeItem>,
    pub next_page_token: Option<String>,
}

#[derive(Debug)]
pub struct UnusableIntakeItem {
    pub id: String,
    pub name: String,
    pub code: &'static str,
}

#[derive(Debug)]
pub struct IntakeFilterPage {
    pub items: Vec<IntakeItem>,
    pub unusable_items: Vec<UnusableIntakeItem>,
    pub rule_matches: Vec<u32>,
    pub default_matches: u32,
    pub pruned_directories: u32,
    pub admitted_bytes: i64,
    pub next_cursor: Option<String>,
}

pub(crate) struct Preview {
    filter: filter::Filter,
    slot: Arc<Semaphore>,
    rules_hash: blake3::Hash,
}

impl Preview {
    pub(crate) async fn prepare(rules: Vec<FilterRule>, first: u32) -> AppResult<Self> {
        Self::prepare_with_slot(rules, first, SLOT.clone()).await
    }

    async fn prepare_with_slot(
        rules: Vec<FilterRule>,
        first: u32,
        slot: Arc<Semaphore>,
    ) -> AppResult<Self> {
        if !(1..=MAX_FIRST).contains(&first) {
            return Err(refused(
                refusal::FILTER_LIMIT,
                None,
                Some(("first", MAX_FIRST as usize)),
            ));
        }
        let permit = slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| refused(refusal::FILTER_BUSY, None, None))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let filter = filter::Filter::compile(&rules)?;
            let rules = serde_json::to_vec(&rules).expect("filter rules serialize");
            Ok(Self {
                filter,
                slot,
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
        deadline: Instant,
    ) -> AppResult<IntakeFilterPage> {
        let permit = timeout_at(deadline, self.slot.clone().acquire_owned())
            .await
            .map_err(|_| {
                refused(
                    refusal::FILTER_LIMIT,
                    None,
                    Some(("pageSeconds", PAGE_BUDGET.as_secs() as usize)),
                )
            })?
            .map_err(|_| AppError::Repository("intake preview worker unavailable".into()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let filter = self.filter;
            let mut page = IntakeFilterPage {
                items: Vec::new(),
                unusable_items: Vec::new(),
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
                let directory = item.target == FilterTarget::Directory;
                let path = match preview_path(&item.name, directory) {
                    Ok(path) => path,
                    Err(code) => {
                        page.unusable_items.push(UnusableIntakeItem {
                            id: item.id,
                            name: item.name,
                            code,
                        });
                        continue;
                    }
                };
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

fn preview_path(name: &str, directory: bool) -> Result<String, &'static str> {
    if name.is_empty() || name.contains(['/', '\0']) {
        return Err(refusal::PATH_INVALID);
    }
    let max_name_bytes = MAX_PATH_BYTES - usize::from(directory);
    if name.len() > max_name_bytes {
        return Err(refusal::FILTER_LIMIT);
    }
    let mut path: String = name.nfc().collect();
    if path.len() > max_name_bytes {
        return Err(refusal::FILTER_LIMIT);
    }
    if directory {
        path.push('/');
    }
    Ok(path)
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

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    use super::*;

    #[tokio::test]
    async fn intake_filter_slot_is_released_after_compiling_and_waits_for_evaluation() {
        let slot = Arc::new(Semaphore::new(1));
        let occupied = slot.clone().try_acquire_owned().unwrap();
        let busy = std::pin::pin!(Preview::prepare_with_slot(vec![], 1, slot.clone()));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(busy.poll(&mut cx), Poll::Ready(Err(error))
            if error.validation_reason() == Some(refusal::FILTER_BUSY)));
        drop(occupied);

        tokio::time::timeout(Duration::from_secs(30), async {
            let preview = Preview::prepare_with_slot(vec![], 1, slot.clone())
                .await
                .unwrap();
            let occupied = slot
                .clone()
                .try_acquire_owned()
                .expect("compile released the slot");
            let cursor = || Cursor(blake3::hash(b"fixture scope"));
            let children = || IntakeChildren {
                observed: 0,
                skipped_ids: Vec::new(),
                items: vec![],
                next_page_token: None,
            };
            let mut waiting =
                std::pin::pin!(preview.finish(children(), cursor(), Instant::now() + PAGE_BUDGET));
            assert!(
                waiting
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            drop(occupied);
            waiting.await.unwrap();

            let preview = Preview::prepare_with_slot(vec![], 1, slot.clone())
                .await
                .unwrap();
            let _occupied = slot.try_acquire_owned().unwrap();
            let expired = Instant::now() - Duration::from_secs(1);
            let error = preview
                .finish(children(), cursor(), expired)
                .await
                .unwrap_err();
            assert_eq!(error.validation_reason(), Some(refusal::FILTER_LIMIT));
        })
        .await
        .expect("intake worker test completes");
    }
}
