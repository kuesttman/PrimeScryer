//! Drive metadata reads and preparation of a restricted writer.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use async_trait::async_trait;
use scryer_application::drive_connections::domain::{MAX_ACCOUNTS, ParsedKey};
use scryer_application::drive_connections::ports::{
    AuthorizedDriveWrite, DriveGateway, DriveResult, PendingAuthorization,
};
use scryer_application::drive_connections::{
    DriveAbilities, DriveAccountKind, DriveCredential, DriveFolder, DriveFolders, DriveRoot,
    DriveRootCapabilities, SecretText, SharedDriveSummary, SharedDrives, refusal,
};
use scryer_application::intake::{
    DiscardPaths, FilterTarget, IntakeAncestor, IntakeChildren, IntakeItem, IntakePath,
    IntakeScope, MAX_DEPTH, refusal as intake,
};
use scryer_google_drive::{
    DriveCapabilities, DriveClient, DriveClientConfig, DriveError, DriveItem, DriveItemKind,
    DriveReadBudget, DriveScope, DriveWriteRoot, DriveWriter, FolderPage, ItemCapabilities,
    OAuthAuthorization, OAuthClient, OAuthScope, ServiceAccountCredential,
};
use tokio::time::Instant;
use unicode_normalization::UnicodeNormalization;

/// Shared drives per page: the most `drives.list` gives.
const DRIVE_PAGE_SIZE: u32 = 100;
const FOLDER_PAGE_SIZE: u32 = 100;
/// Chosen folders checked at once.
const ROOT_CHECKS: usize = 4;
/// What checking all of them may take, retries included: less than a proxy in
/// front of the panel waits.
pub(super) const ROOT_CHECKS_TIME: Duration = Duration::from_secs(60);
/// What a check is given past the deadline it was told, to answer with what it
/// learned before being dropped.
const ROOT_CHECKS_GRACE: Duration = Duration::from_secs(1);

/// Retirements remembered. An operation still in flight after this many
/// later ones is not a case.
const MAX_RETIRED: usize = 10 * MAX_ACCOUNTS;

#[derive(Default)]
pub(super) struct Clients {
    pub(super) held: HashMap<String, (i64, Arc<DriveClient>)>,
    // A retired writer may still be confirming a write. Keep its budget
    // discoverable for the next credential as long as something uses it.
    budgets: HashMap<String, Weak<DriveReadBudget>>,
    /// The first revision of an account still in use, for retired ones.
    first_live: HashMap<String, i64>,
    retired_order: VecDeque<String>,
}

impl Clients {
    fn check_revision(&self, credential: &DriveCredential) -> DriveResult<()> {
        let id = &credential.account_id;
        if self
            .first_live
            .get(id)
            .is_some_and(|first| credential.revision < *first)
            || self
                .held
                .get(id)
                .is_some_and(|(revision, _)| *revision > credential.revision)
        {
            return Err(refusal::CREDENTIAL_CHANGED);
        }
        Ok(())
    }

    fn read_budget(&mut self, id: &str) -> Arc<DriveReadBudget> {
        if let Some(budget) = self.budgets.get(id).and_then(Weak::upgrade) {
            return budget;
        }
        self.budgets.retain(|_, budget| budget.strong_count() > 0);
        let budget = Arc::new(DriveReadBudget::default());
        self.budgets.insert(id.to_owned(), Arc::downgrade(&budget));
        budget
    }
}

/// One client per account, at the revision it was built for, so its access
/// token is reused while browsing. Never more than the accounts there can be.
#[derive(Default)]
pub struct GoogleDriveGateway {
    clients: Mutex<Clients>,
    /// The token and API addresses of a local fake.
    #[cfg(any(test, feature = "test-drive-endpoints"))]
    pub(super) endpoints: Option<(String, String)>,
}

impl GoogleDriveGateway {
    pub fn new() -> Self {
        Self::default()
    }

    /// Points service-account reads and writes at a local test server.
    #[cfg(feature = "test-drive-endpoints")]
    pub fn with_test_endpoints(token_url: String, api_base_url: String) -> Self {
        Self {
            endpoints: Some((token_url, api_base_url)),
            ..Self::default()
        }
    }

    pub(super) fn clients(&self) -> MutexGuard<'_, Clients> {
        self.clients.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn client(&self, credential: &DriveCredential) -> DriveResult<Arc<DriveClient>> {
        let id = &credential.account_id;
        let mut clients = self.clients();
        clients.check_revision(credential)?;
        if let Some((revision, client)) = clients.held.get(id)
            && *revision == credential.revision
        {
            return Ok(client.clone());
        }
        let budget = clients.read_budget(id);
        let client = Arc::new(
            self.new_client(credential.kind, &credential.key)?
                .with_read_budget(budget),
        );
        if clients.held.len() >= MAX_ACCOUNTS
            && !clients.held.contains_key(id)
            && let Some(other) = clients.held.keys().next().cloned()
            && let Some((_, evicted)) = clients.held.remove(&other)
        {
            evicted.retire();
        }
        // An operation may still hold the client of an earlier revision, and
        // `retire` would not find it here any more.
        if let Some((_, earlier)) = clients
            .held
            .insert(id.clone(), (credential.revision, client.clone()))
        {
            earlier.retire();
        }
        Ok(client)
    }

    fn new_client(&self, kind: DriveAccountKind, key: &SecretText) -> DriveResult<DriveClient> {
        if kind == DriveAccountKind::OauthUser {
            let credential = OAuthClient::from_stored(key.expose()).map_err(code)?;
            #[cfg(any(test, feature = "test-drive-endpoints"))]
            if let Some((token_url, api_base_url)) = self.endpoints.clone() {
                return Ok(DriveClient::for_oauth_with_endpoints(
                    credential,
                    token_url,
                    api_base_url,
                ));
            }
            return Ok(DriveClient::for_oauth(credential));
        }
        let credential = ServiceAccountCredential::from_json(key.expose()).map_err(code)?;
        // `drives.list` refuses the metadata-only scope. The client has no call
        // that reads content or writes.
        let config = DriveClientConfig {
            scopes: vec![DriveScope::Readonly],
        };
        #[cfg(any(test, feature = "test-drive-endpoints"))]
        if let Some((token_url, api_base_url)) = self.endpoints.clone() {
            return DriveClient::with_endpoints(credential, config, token_url, api_base_url)
                .map_err(code);
        }
        DriveClient::new(credential, config).map_err(code)
    }

    fn end(&self, account_id: &str, revisions_up_to: i64) {
        let mut clients = self.clients();
        if clients
            .held
            .get(account_id)
            .is_some_and(|(revision, _)| *revision <= revisions_up_to)
            && let Some((_, client)) = clients.held.remove(account_id)
        {
            client.retire();
        }
        let first = revisions_up_to.saturating_add(1);
        match clients.first_live.get_mut(account_id) {
            Some(held) => *held = first.max(*held),
            None => {
                clients.first_live.insert(account_id.to_owned(), first);
                clients.retired_order.push_back(account_id.to_owned());
            }
        }
        if clients.retired_order.len() > MAX_RETIRED
            && let Some(oldest) = clients.retired_order.pop_front()
        {
            clients.first_live.remove(&oldest);
        }
    }
}

async fn get_intake_folder(
    client: &DriveClient,
    id: &str,
    deadline: Instant,
) -> DriveResult<DriveItem> {
    client
        .get_item_within(id, deadline.saturating_duration_since(Instant::now()))
        .await
        .map_err(|error| failed(client, intake_folder_code(error)))
}

fn intake_folder_code(error: DriveError) -> &'static str {
    match error {
        DriveError::PermissionDenied => refusal::FOLDER_NOT_LISTABLE,
        _ => code(error),
    }
}

fn intake_ancestor(
    item: DriveItem,
    expected: &str,
    root: &DriveRoot,
) -> DriveResult<IntakeAncestor> {
    if item.id != expected
        || item.trashed
        || item.kind() != DriveItemKind::Folder
        || item.drive_id.as_deref() != Some(root.drive_id.as_str())
    {
        return Err(intake::FOLDER_OUTSIDE_ROOT);
    }
    let parent = match item.parents.as_slice() {
        [parent] => Some(parent.clone()),
        [] if expected == root.folder_id => None,
        _ => return Err(intake::FOLDER_OUTSIDE_ROOT),
    };
    Ok(IntakeAncestor {
        name: item.name,
        parent,
        can_list_children: item.capabilities.can_list_children,
    })
}

fn intake_anchor_reason(reason: &'static str) -> &'static str {
    match reason {
        refusal::FOLDER_NOT_LISTABLE
        | refusal::LISTING_INCOMPLETE
        | intake::FOLDER_OUTSIDE_ROOT
        | refusal::ITEM_NOT_FOUND
        | intake::FILTER_LIMIT => intake::ANCHOR_UNUSABLE,
        _ => reason,
    }
}

/// The folder, and its NFC names from the top of the drive when the scope has an
/// entry and the chain of parents reaches the top.
async fn intake_folder_in_scope(
    client: &DriveClient,
    scope: IntakeScope<'_>,
    folder_id: &str,
    deadline: Instant,
) -> DriveResult<(DriveItem, Option<Vec<String>>)> {
    let root = scope.root;
    let discards = scope.entry.as_ref().map(|anchor| anchor.discards);
    let entry_id = scope.entry.as_ref().map(|anchor| anchor.folder_id);
    let mut entry = scope.entry;
    let mut path = entry
        .as_ref()
        .map_or("", |anchor| anchor.relative_path)
        .trim_end_matches('/');
    let folder = get_intake_folder(client, folder_id, deadline).await?;
    let mut expected = folder_id.to_owned();
    let mut visited = HashSet::new();
    let mut fresh = Vec::new();
    let mut reached_root = false;
    // From the folder upwards until the top of the drive is reached.
    let mut names: Vec<String> = Vec::new();
    let mut location = None;
    for depth in 0..=MAX_DEPTH {
        // Always refresh the target; only its ancestors can be cached.
        let critical = expected == root.folder_id
            || entry_id == Some(expected.as_str())
            || (entry_id.is_some() && entry.is_none());
        let in_scope = |reason| {
            if critical && entry_id.is_some() {
                intake_anchor_reason(reason)
            } else {
                reason
            }
        };
        let cached = if depth > 0 {
            scope
                .ancestors
                .as_ref()
                .and_then(|(cache, now)| cache.get(&expected, *now))
        } else {
            None
        };
        let ancestor = match cached {
            Some(ancestor) => ancestor,
            None => {
                let item = if depth == 0 {
                    folder.clone()
                } else {
                    get_intake_folder(client, &expected, deadline)
                        .await
                        .map_err(in_scope)?
                };
                let ancestor = intake_ancestor(item, &expected, root).map_err(in_scope)?;
                if depth > 0 && scope.ancestors.is_some() {
                    fresh.push((expected.clone(), ancestor.clone()));
                }
                ancestor
            }
        };
        if !visited.insert(expected.clone()) {
            return Err(in_scope(intake::FOLDER_OUTSIDE_ROOT));
        }
        if critical && !ancestor.can_list_children && entry_id.is_some() {
            return Err(in_scope(refusal::FOLDER_NOT_LISTABLE));
        }
        if expected == root.folder_id
            && entry
                .as_ref()
                .is_some_and(|anchor| anchor.folder_id != expected)
        {
            return Err(intake::FOLDER_OUTSIDE_ROOT);
        }
        if let Some(anchor) = &entry {
            if expected == anchor.folder_id {
                if !path.is_empty() {
                    return Err(intake::FOLDER_OUTSIDE_ROOT);
                }
                entry = None;
            } else {
                let (parent_path, name) = path.rsplit_once('/').unwrap_or(("", path));
                if name.is_empty() || !ancestor.name.nfc().eq(name.chars()) {
                    return Err(refusal::LISTING_INCOMPLETE);
                }
                path = parent_path;
            }
        }
        reached_root |= expected == root.folder_id;
        if let Some(discards) = discards
            && location.is_none()
        {
            let top = expected == root.drive_id;
            if !top {
                names.push(ancestor.name.nfc().collect());
            }
            if top || ancestor.parent.as_deref() == Some(root.drive_id.as_str()) {
                names.reverse();
                if discards.cover(&names) {
                    return Err(intake::ANCHOR_UNUSABLE);
                }
                location = Some(std::mem::take(&mut names));
            }
        }
        if reached_root
            && (entry_id.is_none()
                || ancestor
                    .parent
                    .as_deref()
                    .is_none_or(|parent| parent == root.drive_id))
        {
            break;
        }
        let Some(parent) = ancestor.parent else {
            return Err(in_scope(intake::FOLDER_OUTSIDE_ROOT));
        };
        if depth == MAX_DEPTH {
            return Err(in_scope(intake::FILTER_LIMIT));
        }
        expected = parent;
    }
    if let Some((ancestors, now)) = scope.ancestors {
        for (id, ancestor) in fresh {
            ancestors.insert(id, ancestor, now);
        }
    }
    Ok((folder, location))
}

fn code(error: DriveError) -> &'static str {
    error.code()
}

/// The failure of a call made with a stored credential. Once the client is
/// retired, that is why it failed.
fn failed(client: &DriveClient, code: &'static str) -> &'static str {
    if client.is_retired() {
        refusal::CREDENTIAL_CHANGED
    } else {
        code
    }
}

/// Asks whether every chosen folder can be listed.
async fn check_roots(client: Arc<DriveClient>, roots: &[DriveRoot]) -> DriveResult<()> {
    check_all(roots, move |root, budget| {
        let client = client.clone();
        async move {
            let item = client
                .get_item_within(&root.folder_id, budget)
                .await
                .map_err(|error| root_refusal(code(error)))?;
            let folder = folder_of(item).map_err(root_refusal)?;
            if folder.drive_id.as_deref() != Some(root.drive_id.as_str()) || !folder.abilities.read
            {
                return Err(refusal::ROOT_NOT_ACCESSIBLE);
            }
            Ok(())
        }
    })
    .await
}

/// Runs a check on every folder, a few at a time, under one deadline.
pub(super) async fn check_all<F, Fut>(roots: &[DriveRoot], check: F) -> DriveResult<()>
where
    F: Fn(DriveRoot, Duration) -> Fut,
    Fut: Future<Output = DriveResult<()>> + Send + 'static,
{
    // Every folder is asked about, so the code depends neither on which answer
    // came first nor on the order of the folders.
    let deadline = Instant::now() + ROOT_CHECKS_TIME;
    let mut refused = Vec::new();
    let mut waiting = roots.iter();
    let mut checks = tokio::task::JoinSet::new();
    loop {
        // A place is filled as soon as it is free: a slow folder holds only its own.
        while checks.len() < ROOT_CHECKS && Instant::now() < deadline {
            let Some(root) = waiting.next() else { break };
            let budget = deadline.saturating_duration_since(Instant::now());
            let check = check(root.clone(), budget);
            checks.spawn(async move {
                tokio::time::timeout_at(deadline + ROOT_CHECKS_GRACE, check)
                    .await
                    .unwrap_or(Err(refusal::UNAVAILABLE))
            });
        }
        let Some(done) = checks.join_next().await else {
            break;
        };
        if let Err(code) = done.unwrap_or(Err(refusal::UNAVAILABLE)) {
            refused.push(code);
        }
    }
    // What was not asked in time counts as Drive not answering.
    if waiting.next().is_some() {
        refused.push(refusal::UNAVAILABLE);
    }
    gravest(refused).map_or(Ok(()), Err)
}

/// What the key cannot open is said as such; a failure to ask keeps its code.
pub(super) fn root_refusal(code: &'static str) -> &'static str {
    match code {
        refusal::ITEM_NOT_FOUND
        | refusal::PERMISSION_DENIED
        | refusal::ROOT_NOT_FOLDER
        | refusal::FOLDER_NOT_LISTABLE => refusal::ROOT_NOT_ACCESSIBLE,
        other => other,
    }
}

/// Of several failures, the one to report. What stops Google from being asked
/// comes before a folder refusal: until it is solved, nothing was learned about
/// the folders.
pub(super) fn gravest(codes: Vec<&'static str>) -> Option<&'static str> {
    let rank = |code: &str| match code {
        refusal::OAUTH_REVOKED => 0,
        refusal::AUTH_FAILED => 0,
        refusal::DAILY_LIMIT_EXCEEDED => 1,
        refusal::RATE_LIMITED => 2,
        refusal::UNAVAILABLE => 3,
        refusal::ROOT_NOT_ACCESSIBLE => 5,
        _ => 4,
    };
    codes.into_iter().min_by_key(|code| (rank(code), *code))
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

    fn begin_oauth(
        &self,
        input: Option<&SecretText>,
        stored: Option<&SecretText>,
        state: &str,
        login_hint: Option<&str>,
        scope: OAuthScope,
    ) -> DriveResult<PendingAuthorization> {
        let (url, authorization) = match (scope, input, stored) {
            (OAuthScope::Readonly, Some(input), _) => {
                OAuthAuthorization::begin(input.expose(), state, login_hint)
            }
            (_, None, Some(stored)) => {
                OAuthAuthorization::resume_with_scope(stored.expose(), state, login_hint, scope)
            }
            _ => return Err(refusal::OAUTH_CLIENT_INVALID),
        }
        .map_err(code)?;
        let continuation = SecretText::new(authorization.for_sealing().map_err(code)?);
        Ok(PendingAuthorization { url, continuation })
    }

    async fn finish_oauth(
        &self,
        continuation: &SecretText,
        state: &str,
        response: &SecretText,
    ) -> DriveResult<ParsedKey> {
        let authorization =
            OAuthAuthorization::from_sealed_text(continuation.expose()).map_err(code)?;
        #[cfg(any(test, feature = "test-drive-endpoints"))]
        let connected = if let Some((token_url, api_base_url)) = self.endpoints.clone() {
            authorization
                .connect_with_endpoints(response.expose(), state, token_url, api_base_url)
                .await
        } else {
            authorization.connect(response.expose(), state).await
        };
        #[cfg(not(any(test, feature = "test-drive-endpoints")))]
        let connected = authorization.connect(response.expose(), state).await;
        let (email, key_id, secret) = connected.map_err(code)?.into_parts();
        Ok(ParsedKey {
            email,
            key_id,
            project_id: None,
            secret: SecretText::new(secret),
        })
    }

    fn build_writer(&self, approval: AuthorizedDriveWrite) -> DriveResult<DriveWriter> {
        let (credential, roots) = approval.into_parts();
        let budget = {
            let mut clients = self.clients();
            clients.check_revision(&credential)?;
            clients.read_budget(&credential.account_id)
        };
        let roots = roots
            .into_iter()
            .map(|root| DriveWriteRoot {
                drive_id: root.drive_id,
                folder_id: root.folder_id,
            })
            .collect();
        let secret = credential.key.expose();
        match credential.kind {
            DriveAccountKind::ServiceAccount => {
                let key = ServiceAccountCredential::from_json(secret).map_err(code)?;
                #[cfg(any(test, feature = "test-drive-endpoints"))]
                if let Some((token_url, api_base_url)) = self.endpoints.clone() {
                    return DriveWriter::for_service_account_with_endpoints(
                        key,
                        roots,
                        token_url,
                        api_base_url,
                    )
                    .map(|writer| writer.with_read_budget(budget))
                    .map_err(code);
                }
                DriveWriter::for_service_account(key, roots)
            }
            DriveAccountKind::OauthUser => {
                let key = OAuthClient::from_stored(secret).map_err(code)?;
                DriveWriter::for_oauth(key, roots)
            }
        }
        .map(|writer| writer.with_read_budget(budget))
        .map_err(code)
    }

    async fn diagnose_root(
        &self,
        credential: &DriveCredential,
        root: &DriveRoot,
        deadline: Instant,
    ) -> DriveResult<DriveRootCapabilities> {
        let client = self.client(credential)?;
        let report = client
            .diagnose_root(&root.folder_id, &root.drive_id, deadline.into_std())
            .await
            .map_err(|error| failed(&client, code(error)))?;
        if report.root.drive_id.as_deref() != Some(root.drive_id.as_str()) {
            return Err(refusal::ROOT_NOT_IN_DRIVE);
        }
        let caps = report.root.capabilities;
        let warnings: Vec<_> = report
            .warnings
            .iter()
            .map(|warning| warning.code())
            .collect();
        Ok(DriveRootCapabilities {
            can_add_children: caps.can_add_children,
            can_move_children_within_drive: caps.can_move_children_within_drive,
            can_move_children_out_of_drive: caps.can_move_children_out_of_drive,
            can_rename: caps.can_rename,
            can_copy: caps.can_copy,
            can_delete: if warnings.contains(&refusal::ACCOUNT_CAN_DELETE) {
                Some(true)
            } else if warnings.contains(&refusal::DETAILS_UNAVAILABLE) {
                None
            } else {
                Some(false)
            },
            warnings,
        })
    }

    async fn check_account(&self, credential: &DriveCredential) -> DriveResult<SharedDrives> {
        let client = self.client(credential)?;
        client
            .authenticate()
            .await
            .map_err(|error| failed(&client, code(error)))?;
        self.shared_drives(credential, None).await
    }

    async fn shared_drives(
        &self,
        credential: &DriveCredential,
        page_token: Option<&str>,
    ) -> DriveResult<SharedDrives> {
        let client = self.client(credential)?;
        let page = client
            .list_shared_drives_page(page_token, DRIVE_PAGE_SIZE)
            .await
            .map_err(|error| failed(&client, code(error)))?;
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

    async fn shared_drive_name(
        &self,
        credential: &DriveCredential,
        drive_id: &str,
    ) -> DriveResult<String> {
        let client = self.client(credential)?;
        let drive = client
            .get_shared_drive(drive_id)
            .await
            .map_err(|error| failed(&client, code(error)))?;
        Ok(drive.name)
    }

    async fn folder(
        &self,
        credential: &DriveCredential,
        folder_id: &str,
    ) -> DriveResult<DriveFolder> {
        let client = self.client(credential)?;
        let item = client
            .get_item(folder_id)
            .await
            .map_err(|error| failed(&client, code(error)))?;
        folder_of(item)
    }

    async fn intake_page(
        &self,
        credential: &DriveCredential,
        scope: IntakeScope<'_>,
        folder_id: &str,
        first: u32,
        page_token: Option<&str>,
        deadline: Instant,
    ) -> DriveResult<IntakeChildren> {
        let client = self.client(credential)?;
        let discards = scope.entry.as_ref().map(|anchor| anchor.discards);
        let (folder, location) =
            intake_folder_in_scope(&client, scope, folder_id, deadline).await?;
        let discards = discards.zip(location.as_deref());
        let page = tokio::time::timeout_at(
            deadline,
            client.list_folder_page(&folder, page_token, first),
        )
        .await
        .map_err(|_| failed(&client, refusal::UNAVAILABLE))?
        .map_err(|error| failed(&client, intake_folder_code(error)))?;
        if page.items.len() > first as usize {
            return Err(refusal::LISTING_INCOMPLETE);
        }
        let mut observed = page.items.len();
        let mut items = Vec::new();
        let mut skipped_ids = Vec::new();
        for item in page.items {
            if item.trashed
                || item.id.is_empty()
                || item.id.len() > 128
                || !item
                    .id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
                || item.drive_id != folder.drive_id
                || item.parents.len() != 1
                || item.parents[0] != folder_id
            {
                return Err(refusal::LISTING_INCOMPLETE);
            }
            if item.kind() == DriveItemKind::Folder
                && discards.is_some_and(|(paths, parent)| paths.name_child(parent, &item.name))
            {
                observed -= 1;
                continue;
            }
            let target = match item.kind() {
                DriveItemKind::File => FilterTarget::File,
                DriveItemKind::Folder => FilterTarget::Directory,
                DriveItemKind::Shortcut => {
                    skipped_ids.push(item.id);
                    continue;
                }
            };
            let size_bytes = item
                .size
                .map(i64::try_from)
                .transpose()
                .map_err(|_| refusal::LISTING_INCOMPLETE)?;
            items.push(IntakeItem {
                id: item.id,
                name: item.name,
                target,
                size_bytes,
                md5: item.md5,
                can_list_children: item.capabilities.can_list_children,
                mime_type: Some(item.mime_type),
                version: item.version,
            });
        }
        Ok(IntakeChildren {
            observed,
            skipped_ids,
            items,
            next_page_token: page.next_page_token,
        })
    }

    async fn review_item(
        &self,
        credential: &DriveCredential,
        id: &str,
        deadline: Instant,
    ) -> DriveResult<DriveItem> {
        let client = self.client(credential)?;
        get_intake_folder(&client, id, deadline).await
    }

    async fn review_children(
        &self,
        credential: &DriveCredential,
        parent: &DriveItem,
        after: Option<&str>,
        deadline: Instant,
    ) -> DriveResult<FolderPage> {
        let client = self.client(credential)?;
        tokio::time::timeout_at(
            deadline,
            client.list_folder_page(parent, after, scryer_application::intake::INVENTORY_PAGE),
        )
        .await
        .map_err(|_| refusal::UNAVAILABLE)?
        .map_err(|error| failed(&client, code(error)))
    }

    async fn review_named(
        &self,
        credential: &DriveCredential,
        drive_id: &str,
        name: &str,
        after: Option<&str>,
        deadline: Instant,
    ) -> DriveResult<FolderPage> {
        let client = self.client(credential)?;
        tokio::time::timeout_at(
            deadline,
            client.list_drive_name_page(
                drive_id,
                name,
                after,
                scryer_application::intake::INVENTORY_PAGE,
            ),
        )
        .await
        .map_err(|_| refusal::UNAVAILABLE)?
        .map_err(|error| failed(&client, code(error)))
    }

    async fn check_intake_anchor(
        &self,
        credential: &DriveCredential,
        root: &DriveRoot,
        entry_id: &str,
        discards: &DiscardPaths,
        deadline: Instant,
    ) -> DriveResult<()> {
        let client = self.client(credential)?;
        intake_folder_in_scope(
            &client,
            IntakeScope {
                root,
                entry: Some(IntakePath {
                    folder_id: entry_id,
                    relative_path: "",
                    discards,
                }),
                ancestors: None,
            },
            entry_id,
            deadline,
        )
        .await
        .map(|_| ())
        .map_err(intake_anchor_reason)
    }

    async fn check_key(&self, key: &SecretText) -> DriveResult<()> {
        self.new_client(DriveAccountKind::ServiceAccount, key)?
            .authenticate()
            .await
            .map_err(code)
    }

    async fn open_folders(
        &self,
        kind: DriveAccountKind,
        key: &SecretText,
        roots: &[DriveRoot],
    ) -> DriveResult<()> {
        check_roots(Arc::new(self.new_client(kind, key)?), roots).await
    }

    async fn open_stored_folders(
        &self,
        credential: &DriveCredential,
        roots: &[DriveRoot],
    ) -> DriveResult<()> {
        let client = self.client(credential)?;
        check_roots(client.clone(), roots)
            .await
            .map_err(|code| failed(&client, code))
    }

    fn retire(&self, account_id: &str, revisions_up_to: i64) {
        self.end(account_id, revisions_up_to);
    }

    async fn folders(
        &self,
        credential: &DriveCredential,
        parent_id: &str,
        page_token: Option<&str>,
    ) -> DriveResult<DriveFolders> {
        let client = self.client(credential)?;
        let parent = client
            .get_item(parent_id)
            .await
            .map_err(|error| failed(&client, code(error)))?;
        let page = client
            .list_child_folders_page(&parent, page_token, FOLDER_PAGE_SIZE)
            .await
            .map_err(|error| failed(&client, code(error)))?;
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
