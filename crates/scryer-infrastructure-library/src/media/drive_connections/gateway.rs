//! The read-only Drive client behind the application's port.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use scryer_application::drive_connections::domain::ParsedKey;
use scryer_application::drive_connections::ports::{DriveGateway, DriveResult};
use scryer_application::drive_connections::{
    DriveAbilities, DriveFolder, DriveFolders, SecretText, SharedDriveSummary, SharedDrives,
    refusal,
};
use scryer_google_drive::{
    DriveCapabilities, DriveClient, DriveClientConfig, DriveError, DriveItem, DriveItemKind,
    DriveScope, ItemCapabilities, ServiceAccountCredential,
};

/// Shared drives per page: the most `drives.list` gives.
const DRIVE_PAGE_SIZE: u32 = 100;
const FOLDER_PAGE_SIZE: u32 = 100;

/// One client per stored key, so its access token is reused while browsing.
#[derive(Default)]
pub struct GoogleDriveGateway {
    clients: Mutex<HashMap<(String, String), Arc<DriveClient>>>,
}

impl GoogleDriveGateway {
    pub fn new() -> Self {
        Self::default()
    }

    fn client(&self, key: &SecretText) -> DriveResult<Arc<DriveClient>> {
        let credential = ServiceAccountCredential::from_json(key.expose()).map_err(code)?;
        let identity = (
            credential.client_email().to_owned(),
            credential.private_key_id().to_owned(),
        );
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(client) = clients.get(&identity) {
            return Ok(client.clone());
        }
        // `drives.list` refuses the metadata-only scope. The client has no
        // call that reads content or writes.
        let config = DriveClientConfig {
            scopes: vec![DriveScope::Readonly],
        };
        let client = Arc::new(DriveClient::new(credential, config).map_err(code)?);
        clients.insert(identity, client.clone());
        Ok(client)
    }
}

fn code(error: DriveError) -> &'static str {
    error.code()
}

fn drive_abilities(capabilities: DriveCapabilities) -> DriveAbilities {
    DriveAbilities {
        read: capabilities.can_list_children,
        create: capabilities.can_add_children,
        rename_and_move: capabilities.can_rename,
        trash: capabilities.can_trash_children,
        delete_permanently: capabilities.can_delete_children,
    }
}

fn folder_abilities(capabilities: ItemCapabilities) -> DriveAbilities {
    DriveAbilities {
        read: capabilities.can_list_children,
        create: capabilities.can_add_children,
        rename_and_move: capabilities.can_rename && capabilities.can_move_item_within_drive,
        trash: capabilities.can_trash,
        delete_permanently: capabilities.can_delete || capabilities.can_delete_children,
    }
}

fn folder_of(item: DriveItem) -> DriveResult<DriveFolder> {
    if item.trashed {
        return Err(refusal::ITEM_NOT_FOUND);
    }
    if item.kind() != DriveItemKind::Folder {
        return Err(refusal::ROOT_NOT_FOLDER);
    }
    Ok(DriveFolder {
        abilities: folder_abilities(item.capabilities),
        id: item.id,
        name: item.name,
        drive_id: item.drive_id,
    })
}

#[async_trait]
impl DriveGateway for GoogleDriveGateway {
    fn parse_key(&self, key_file: &str) -> DriveResult<ParsedKey> {
        let (credential, stored) =
            ServiceAccountCredential::from_json_with_stored_form(key_file).map_err(code)?;
        Ok(ParsedKey {
            email: credential.client_email().to_owned(),
            project_id: credential.project_id().map(str::to_owned),
            key_id: credential.private_key_id().to_owned(),
            secret: SecretText::new(stored.expose()),
        })
    }

    async fn shared_drives(
        &self,
        key: &SecretText,
        page_token: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        let page = self
            .client(key)?
            .list_shared_drives_page(page_token, DRIVE_PAGE_SIZE)
            .await
            .map_err(code)?;
        Ok(SharedDrives {
            drives: page
                .drives
                .into_iter()
                .map(|drive| SharedDriveSummary {
                    abilities: drive_abilities(drive.capabilities),
                    id: drive.id,
                    name: drive.name,
                })
                .collect(),
            next_page_token: page.next_page_token,
        })
    }

    async fn shared_drive_name(&self, key: &SecretText, drive_id: &str) -> DriveResult<String> {
        let drive = self
            .client(key)?
            .get_shared_drive(drive_id)
            .await
            .map_err(code)?;
        Ok(drive.name)
    }

    async fn folder(&self, key: &SecretText, folder_id: &str) -> DriveResult<DriveFolder> {
        let item = self.client(key)?.get_item(folder_id).await.map_err(code)?;
        folder_of(item)
    }

    async fn folders(
        &self,
        key: &SecretText,
        parent_id: &str,
        page_token: Option<&str>,
    ) -> DriveResult<DriveFolders> {
        let client = self.client(key)?;
        let parent = client.get_item(parent_id).await.map_err(code)?;
        let page = client
            .list_child_folders_page(&parent, page_token, FOLDER_PAGE_SIZE)
            .await
            .map_err(code)?;
        Ok(DriveFolders {
            folders: page
                .items
                .into_iter()
                .map(folder_of)
                .collect::<DriveResult<_>>()?,
            next_page_token: page.next_page_token,
        })
    }
}
