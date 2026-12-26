//! Path to id, from a configured root folder.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;

use crate::client::{DriveClient, checked_id};
use crate::error::DriveError;
use crate::model::{DriveItem, DriveItemKind};

/// A name is expected once; these bounds only stop a runaway listing.
const SEARCH_PAGE_SIZE: u32 = 100;
const MAX_SEARCH_PAGES: usize = 10;

/// Resolves relative paths for one batch. Folders already resolved are kept
/// until it is dropped; the final item is always read again.
///
/// The cached folders are not checked again, so one renamed or replaced during
/// the batch still answers. That is acceptable only while the client reads: a
/// caller that writes must revalidate the whole chain of folders and the item
/// right before writing.
pub struct PathResolver<'a> {
    client: &'a DriveClient,
    root_id: String,
    /// Read on the first resolution of the batch.
    root: Option<Folder>,
    /// (parent id, NFC name) to folder.
    folders: HashMap<(String, String), Folder>,
}

/// What a search needs to know about the folder it looks into.
#[derive(Clone)]
struct Folder {
    id: String,
    drive_id: Option<String>,
}

impl From<DriveItem> for Folder {
    fn from(item: DriveItem) -> Self {
        Self {
            id: item.id,
            drive_id: item.drive_id,
        }
    }
}

impl DriveClient {
    pub fn path_resolver(&self, root_id: &str) -> Result<PathResolver<'_>, DriveError> {
        checked_id(root_id)?;
        Ok(PathResolver {
            client: self,
            root_id: root_id.to_string(),
            root: None,
            folders: HashMap::new(),
        })
    }
}

impl PathResolver<'_> {
    /// Resolves a `/`-separated path below the root, comparing names exactly
    /// in NFC. Never picks between two matches and never follows a shortcut.
    pub async fn resolve(&mut self, relative_path: &str) -> Result<DriveItem, DriveError> {
        let names: Vec<String> = relative_path
            .split('/')
            .map(|name| name.nfc().collect())
            .collect();
        if names
            .iter()
            .any(|name| matches!(name.as_str(), "" | "." | ".."))
        {
            return Err(DriveError::RequestInvalid);
        }
        let mut parent = self.root().await?;
        for (index, name) in names.iter().enumerate() {
            let segment = index + 1;
            let last = segment == names.len();
            let key = (parent.id.clone(), name.clone());
            if !last && let Some(folder) = self.folders.get(&key) {
                parent = folder.clone();
                continue;
            }
            let found = self.child(&parent, name, segment).await?;
            if last {
                return self.confirm(&found.id, &parent.id, name, segment).await;
            }
            if found.kind() != DriveItemKind::Folder {
                return Err(DriveError::SourceNotFound { segment });
            }
            // An unlistable folder would search as empty.
            if !found.capabilities.can_list_children {
                return Err(DriveError::FolderNotListable);
            }
            parent = Folder::from(found);
            self.folders.insert(key, parent.clone());
        }
        Err(DriveError::RequestInvalid)
    }

    async fn root(&mut self) -> Result<Folder, DriveError> {
        if let Some(root) = &self.root {
            return Ok(root.clone());
        }
        let item = self.client.get_item(&self.root_id).await?;
        if item.trashed {
            return Err(DriveError::ItemNotFound);
        }
        if item.kind() != DriveItemKind::Folder {
            return Err(DriveError::RootNotFolder);
        }
        if !item.capabilities.can_list_children {
            return Err(DriveError::FolderNotListable);
        }
        Ok(self.root.insert(Folder::from(item)).clone())
    }

    /// The only child of `parent` with that name.
    async fn child(
        &self,
        parent: &Folder,
        name: &str,
        segment: usize,
    ) -> Result<DriveItem, DriveError> {
        checked_id(&parent.id)?;
        let query = name_query(&parent.id, name);
        let mut matches = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..MAX_SEARCH_PAGES {
            let page = self
                .client
                .search_page(
                    &query,
                    parent.drive_id.as_deref(),
                    page_token.as_deref(),
                    SEARCH_PAGE_SIZE,
                )
                .await?;
            matches.extend(
                page.items
                    .into_iter()
                    .filter(|item| !item.trashed && item.name.nfc().eq(name.chars())),
            );
            page_token = page.next_page_token;
            if page_token.is_none() {
                return match (matches.len(), matches.pop()) {
                    (1, Some(item)) if item.kind() == DriveItemKind::Shortcut => {
                        Err(DriveError::ShortcutNotFollowed { segment })
                    }
                    (1, Some(item)) => Ok(item),
                    (0, _) => Err(DriveError::SourceNotFound { segment }),
                    (count, _) => Err(DriveError::NameAmbiguous {
                        segment,
                        matches: count,
                    }),
                };
            }
        }
        Err(DriveError::ListingIncomplete)
    }

    /// Reads the final item by id: the listing may lag behind a change.
    async fn confirm(
        &self,
        id: &str,
        parent: &str,
        name: &str,
        segment: usize,
    ) -> Result<DriveItem, DriveError> {
        let missing = DriveError::SourceNotFound { segment };
        let item = match self.client.get_item(id).await {
            Err(DriveError::ItemNotFound) => return Err(missing),
            other => other?,
        };
        let moved = !item.parents.iter().any(|p| p == parent);
        if item.trashed || moved || !item.name.nfc().eq(name.chars()) {
            return Err(missing);
        }
        Ok(item)
    }
}

/// Asks for both normalization forms, as either may be stored.
fn name_query(parent: &str, composed: &str) -> String {
    let decomposed: String = composed.nfd().collect();
    let name = if decomposed == composed {
        format!("name = '{}'", escape(composed))
    } else {
        format!(
            "(name = '{}' or name = '{}')",
            escape(composed),
            escape(&decomposed)
        )
    };
    format!("{name} and '{parent}' in parents and trashed = false")
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}
