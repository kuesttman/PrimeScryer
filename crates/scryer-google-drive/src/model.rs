//! The fields of Drive resources this client asks for, and nothing else.

use serde::Deserialize;

pub(crate) const ITEM_FIELDS: &str = "id,name,mimeType,size,md5Checksum,parents,trashed,driveId,version,\
capabilities(canRename,canMoveItemWithinDrive,canTrash,canDelete,canAddChildren,canListChildren,canDeleteChildren)";
pub(crate) const DRIVE_FIELDS: &str = "id,name,\
capabilities(canListChildren,canAddChildren,canRename,canTrashChildren,canDeleteChildren)";

pub(crate) const FOLDER_MIME_TYPE: &str = "application/vnd.google-apps.folder";
const SHORTCUT_MIME_TYPE: &str = "application/vnd.google-apps.shortcut";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveItemKind {
    File,
    Folder,
    Shortcut,
}

/// What the account may do with an item. A capability Google leaves out reads
/// as `false`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ItemCapabilities {
    pub can_copy: bool,
    pub can_rename: bool,
    pub can_move_item_within_drive: bool,
    pub can_trash: bool,
    pub can_delete: bool,
    pub can_add_children: bool,
    pub can_move_children_within_drive: bool,
    pub can_move_children_out_of_drive: bool,
    pub can_list_children: bool,
    pub can_delete_children: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveItem {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    /// Absent for folders, shortcuts and Google documents.
    #[serde(default, deserialize_with = "size_from_string")]
    pub size: Option<u64>,
    #[serde(default, rename = "md5Checksum")]
    pub md5: Option<String>,
    /// The server's monotonically increasing item version.
    #[serde(default, deserialize_with = "size_from_string")]
    pub version: Option<u64>,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub trashed: bool,
    /// Set only for items in a shared drive.
    #[serde(default)]
    pub drive_id: Option<String>,
    #[serde(default)]
    pub capabilities: ItemCapabilities,
}

impl DriveItem {
    pub fn kind(&self) -> DriveItemKind {
        match self.mime_type.as_str() {
            FOLDER_MIME_TYPE => DriveItemKind::Folder,
            SHORTCUT_MIME_TYPE => DriveItemKind::Shortcut,
            _ => DriveItemKind::File,
        }
    }
}

/// One page of the children of a folder.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderPage {
    #[serde(default, rename = "files")]
    pub items: Vec<DriveItem>,
    #[serde(default)]
    pub next_page_token: Option<String>,
    #[serde(default)]
    pub(crate) incomplete_search: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DriveCapabilities {
    pub can_list_children: bool,
    pub can_add_children: bool,
    pub can_rename: bool,
    pub can_trash_children: bool,
    pub can_delete_children: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SharedDrive {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub capabilities: DriveCapabilities,
}

/// One page of the shared drives the account is a member of.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedDrivePage {
    #[serde(default)]
    pub drives: Vec<SharedDrive>,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StartPageToken {
    pub(crate) start_page_token: String,
}

/// Drive sends 64-bit numbers as strings.
fn size_from_string<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(|text| text.parse().map_err(serde::de::Error::custom))
        .transpose()
}
