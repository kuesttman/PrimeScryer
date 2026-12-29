//! What the account can see and do at the configured root folder.

use crate::client::DriveClient;
use crate::error::{DriveError, codes};
use crate::model::{DriveItem, DriveItemKind, SharedDrive};

const ROOT_DIAGNOSTIC_FIELDS: &str = "id,name,mimeType,trashed,driveId,capabilities(\
canAddChildren,canMoveChildrenWithinDrive,canMoveChildrenOutOfDrive,\
canRename,canCopy,canDelete,canDeleteChildren)";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessWarning {
    /// The account can delete permanently. The recommended role, Content
    /// manager, cannot.
    CanDeletePermanently,
    /// The shared drive was refused, so only the folder was checked.
    DriveDetailsUnavailable,
}

impl AccessWarning {
    pub fn code(&self) -> &'static str {
        match self {
            Self::CanDeletePermanently => codes::DRIVE_ACCOUNT_CAN_DELETE,
            Self::DriveDetailsUnavailable => codes::DRIVE_DETAILS_UNAVAILABLE,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessReport {
    /// The root folder, with its name and capabilities.
    pub root: DriveItem,
    /// Absent outside a shared drive, or when its details were refused.
    pub drive: Option<SharedDrive>,
    pub warnings: Vec<AccessWarning>,
}

impl DriveClient {
    /// Reads the root folder and its shared drive.
    pub async fn check_access(&self, root_id: &str) -> Result<AccessReport, DriveError> {
        let root = self.get_item(root_id).await?;
        self.access_report(root, None).await
    }

    /// Reads the selected folder with the capabilities used by the settings diagnostic.
    pub async fn diagnose_root(
        &self,
        root_id: &str,
        drive_id: &str,
        deadline: std::time::Instant,
    ) -> Result<AccessReport, DriveError> {
        let root = self
            .item_with_fields(root_id, ROOT_DIAGNOSTIC_FIELDS, Some(deadline))
            .await?;
        self.access_report(root, Some((drive_id, deadline))).await
    }

    async fn access_report(
        &self,
        root: DriveItem,
        expected: Option<(&str, std::time::Instant)>,
    ) -> Result<AccessReport, DriveError> {
        if root.trashed {
            return Err(DriveError::ItemNotFound);
        }
        if root.kind() != DriveItemKind::Folder {
            return Err(DriveError::RootNotFolder);
        }
        if expected.is_none() && !root.capabilities.can_list_children {
            return Err(DriveError::FolderNotListable);
        }
        let mut warnings = Vec::new();
        let mut drive = None;
        if let Some(drive_id) = &root.drive_id
            && expected.is_none_or(|(expected_id, _)| expected_id == drive_id)
        {
            match self
                .shared_drive_before(drive_id, expected.map(|(_, deadline)| deadline))
                .await
            {
                Ok(found) => drive = Some(found),
                Err(DriveError::PermissionDenied | DriveError::ItemNotFound) => {
                    warnings.push(AccessWarning::DriveDetailsUnavailable);
                }
                Err(error) => return Err(error),
            }
        }
        let can_delete = root.capabilities.can_delete
            || root.capabilities.can_delete_children
            || drive
                .as_ref()
                .is_some_and(|drive| drive.capabilities.can_delete_children);
        if can_delete {
            warnings.push(AccessWarning::CanDeletePermanently);
        }
        Ok(AccessReport {
            root,
            drive,
            warnings,
        })
    }
}
