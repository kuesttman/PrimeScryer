use scryer_domain::{AppPermission, User};
use scryer_google_drive::{DriveItem, DriveItemKind};
use unicode_normalization::UnicodeNormalization;

use super::archive_scope::{DEFAULT_DISCARD_PATH, DiscardPath};
use super::execution_review::{Block, Reads, ReviewDrive, single_parent};
use super::refusal;
use crate::library::recycle_bin::RECYCLE_DIR_NAME;
use crate::{AppError, AppResult, AppUseCase, RECYCLE_BIN_PATH_KEY, SETTINGS_SCOPE_MEDIA};

const MAX_DISCARD_COMPONENTS: usize = super::MAX_DEPTH - 2;

pub(super) fn parse_discard_path(path: &str) -> AppResult<Vec<String>> {
    let parts = path.split('/').collect::<Vec<_>>();
    if path.len() > super::MAX_PATH_BYTES
        || parts.len() > MAX_DISCARD_COMPONENTS
        || parts.iter().any(|part| {
            part.trim().is_empty()
                || matches!(*part, "." | "..")
                || part.eq_ignore_ascii_case(RECYCLE_DIR_NAME)
                || part.chars().any(|ch| ch.is_control() || ch == '\\')
        })
    {
        return Err(refused(refusal::EXEC_DISCARD_PATH_INVALID));
    }
    Ok(parts.iter().map(|part| part.nfc().collect()).collect())
}

/// The discards folders of one shared drive, which no intake may list or enter:
/// the default one always, and the configured one.
#[derive(Clone, Debug)]
pub struct DiscardPaths(Vec<Vec<String>>);

impl DiscardPaths {
    pub fn protecting(configured: &str) -> AppResult<Self> {
        let mut paths = vec![parse_discard_path(DEFAULT_DISCARD_PATH)?];
        let configured = parse_discard_path(configured)?;
        if !paths.contains(&configured) {
            paths.push(configured);
        }
        Ok(Self(paths))
    }

    /// Whether `folder`, its NFC names from the top of the drive, is a discards
    /// folder or inside one.
    pub fn cover(&self, folder: &[String]) -> bool {
        self.0.iter().any(|path| folder.starts_with(path))
    }

    /// Whether the child `name` of `parent` is a discards folder.
    pub fn name_child(&self, parent: &[String], name: &str) -> bool {
        self.0.iter().any(|path| {
            path.split_last()
                .is_some_and(|(last, above)| above == parent && name.nfc().eq(last.chars()))
        })
    }
}

/// Resolves the extant prefix and stops at the first missing segment.
pub(super) async fn resolve_discard_path(
    reads: &mut Reads<'_>,
    drive_id: &str,
    path: &[String],
) -> Result<Vec<DriveItem>, Block> {
    let mut folders = vec![reads.folder(drive_id).await?];
    extend_folder_path(reads, &mut folders, path).await?;
    Ok(folders)
}

pub(super) async fn extend_folder_path(
    reads: &mut Reads<'_>,
    folders: &mut Vec<DriveItem>,
    path: &[String],
) -> Result<(), Block> {
    for name in path {
        let parent = folders
            .last()
            .ok_or(Block(refusal::EXEC_DESTINATION_MISSING))?;
        let Some(listed) = reads.child(parent, name).await? else {
            break;
        };
        if listed.kind() != DriveItemKind::Folder {
            return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
        }
        let folder = reads.folder(&listed.id).await?;
        if folder.name.nfc().ne(name.chars()) || single_parent(&folder) != Some(parent.id.as_str())
        {
            return Err(Block(refusal::PLAN_DESTINATION_CONFLICT));
        }
        folders.push(folder);
    }
    Ok(())
}

pub(super) async fn prove_discard_path(
    drive: &dyn ReviewDrive,
    drive_id: &str,
    root_id: &str,
    path: &[String],
    libraries: &[String],
    entries: &[String],
) -> AppResult<()> {
    let mut reads = Reads::new(drive, drive_id);
    let folders = resolve_discard_path(&mut reads, drive_id, path)
        .await
        .map_err(|block| refused(block.0))?;
    if !folders.iter().any(|folder| folder.id == root_id) {
        return Err(refused(refusal::EXEC_DESTINATION_MISSING));
    }
    let ids: std::collections::HashSet<_> =
        folders.iter().map(|folder| folder.id.as_str()).collect();
    let target = folders.last().filter(|_| folders.len() == path.len() + 1);
    for protected in libraries.iter().chain(entries) {
        if ids.contains(protected.as_str()) {
            return Err(refused(refusal::EXEC_AREA_OVERLAP));
        }
        if let Some(target) = target
            && reads
                .chain(protected)
                .await
                .map_err(|block| refused(block.0))?
                .iter()
                .any(|ancestor| ancestor.id == target.id)
        {
            return Err(refused(refusal::EXEC_AREA_OVERLAP));
        }
    }
    Ok(())
}

impl AppUseCase {
    pub async fn intake_discard_path(
        &self,
        actor: &User,
        drive_id: &str,
    ) -> AppResult<DiscardPath> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let store = &self.drive_connections()?.intake_execution_review()?.store;
        Ok(store.archive_drive(drive_id).await?.discard)
    }

    pub async fn set_intake_discard_path(
        &self,
        actor: &User,
        drive_id: &str,
        expected_version: i64,
        path: &str,
    ) -> AppResult<DiscardPath> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        let segments = parse_discard_path(path)?;
        let drive = self.drive_connections()?;
        let store = &drive.intake_execution_review()?.store;
        let connection = store.archive_drive(drive_id).await?;
        if connection.discard.version != expected_version {
            return Err(refused(refusal::EXEC_VERSION_CHANGED));
        }
        self.ensure_intake_recycle_disjoint().await?;
        let scope = store.archive_scope(&connection).await?;
        if !scope.complete {
            return Err(refused(refusal::EXEC_ROOT_BINDING_REQUIRED));
        }
        let entries = store.profile_entry_ids(drive_id).await?;
        let reader = drive.review_reader(&connection.inventory).await?;
        super::archive_scope::verify_live_folders(&reader, drive_id, &scope).await?;
        let libraries: Vec<_> = scope.protected_folders.keys().cloned().collect();
        prove_discard_path(
            &reader,
            drive_id,
            &connection.inventory.source.root_id,
            &segments,
            &libraries,
            &entries,
        )
        .await?;
        let _dispatch = self.intake_dispatch_guard().await;
        self.ensure_intake_recycle_disjoint().await?;
        store
            .save_discard_path(connection, scope, entries, segments.join("/"))
            .await
    }

    pub(super) async fn ensure_intake_recycle_disjoint(&self) -> AppResult<()> {
        let custom = self
            .read_setting_string_value_for_scope(SETTINGS_SCOPE_MEDIA, RECYCLE_BIN_PATH_KEY, None)
            .await?;
        if custom.is_some_and(|path| !path.trim().is_empty()) {
            return Err(refused(refusal::EXEC_DISCARD_RECYCLE_UNPROVED));
        }
        Ok(())
    }
}

fn refused(code: &'static str) -> AppError {
    refusal::execution_boundary(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &str) -> Vec<String> {
        path.split('/')
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_configured_path_adds_to_the_default_one() {
        let standard = DiscardPaths::protecting(DEFAULT_DISCARD_PATH).unwrap();
        // Saved as NFC; Drive may answer with the decomposed form.
        let custom = DiscardPaths::protecting("Downloads/Ja\u{301} vistos").unwrap();
        for paths in [&standard, &custom] {
            assert!(paths.cover(&folder("Downloads/Descartados")));
            assert!(paths.cover(&folder("Downloads/Descartados/Title/Season 1")));
            assert!(paths.name_child(&folder("Downloads"), "Descartados"));
            assert!(!paths.cover(&folder("")));
            assert!(!paths.cover(&folder("Downloads")));
            // The same name anywhere else is an ordinary folder.
            assert!(!paths.cover(&folder("Descartados")));
            assert!(!paths.cover(&folder("Downloads/Other/Descartados")));
            assert!(!paths.name_child(&folder(""), "Descartados"));
            assert!(!paths.name_child(&folder("Downloads/Other"), "Descartados"));
        }
        assert!(!standard.cover(&folder("Downloads/J\u{e1} vistos")));
        assert!(custom.cover(&folder("Downloads/J\u{e1} vistos/Title")));
        for name in ["J\u{e1} vistos", "Ja\u{301} vistos"] {
            assert!(!standard.name_child(&folder("Downloads"), name));
            assert!(custom.name_child(&folder("Downloads"), name));
        }
    }

    #[test]
    fn a_path_that_cannot_be_read_is_refused_instead_of_ignored() {
        assert_eq!(
            DiscardPaths::protecting("Downloads/../Archive")
                .unwrap_err()
                .validation_reason(),
            Some(refusal::EXEC_DISCARD_PATH_INVALID)
        );
    }
}
