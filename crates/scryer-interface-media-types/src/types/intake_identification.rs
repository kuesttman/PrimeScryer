use async_graphql::{Enum, ID, InputObject, Lookahead, SimpleObject};
use scryer_application::intake::InventoryList;
use scryer_application::intake::identification::{
    ExistingPair, IntakeKind, PlanDecision, PlanDestination, PlanGroup, PlanState, PlanStatus,
    PlannedItem, RouteSelection,
};

use super::Long;

/// Destination category for an intake identification.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "IntakeKind")]
pub enum IntakeRouteKind {
    /// Feature films.
    Movie,
    /// Series with episodes.
    Series,
    /// Anime films or series in an anime library.
    Anime,
    /// Cartoons in a series library.
    Cartoon,
}

/// Maps a category to a library root and a configured Drive root.
#[derive(InputObject)]
pub struct IntakeRouteInput {
    /// Media category this route covers.
    pub kind: IntakeRouteKind,
    /// Library receiving the proposed files.
    pub library_id: ID,
    /// Root of that library mapped to the selected Drive root.
    pub root_id: ID,
    /// Shared drive containing the configured Drive root.
    pub drive_id: ID,
}

impl From<IntakeRouteInput> for RouteSelection {
    fn from(value: IntakeRouteInput) -> Self {
        Self {
            kind: value.kind.into(),
            library_id: value.library_id.0,
            root_id: value.root_id.0,
            drive_id: value.drive_id.0,
        }
    }
}

/// Requests a plan for a completed inventory.
#[derive(InputObject)]
pub struct StartIntakeIdentificationInput {
    /// Completed inventory to identify.
    pub batch_id: ID,
    /// Completed inventory revision most recently read by the caller.
    pub expected_revision: Long,
    /// Current plan version when rebuilding a preview. Omit for the first plan.
    pub expected_plan_version: Option<Long>,
    /// One to four destination routes, with at most one per category.
    pub routes: Vec<IntakeRouteInput>,
}

/// Corrects one title group's identity or leaves its files in place.
#[derive(InputObject)]
pub struct ResolveIntakeGroupInput {
    /// Inventory batch that owns this group.
    pub batch_id: ID,
    /// Group to recalculate.
    pub group_id: ID,
    /// Group version most recently read by the caller.
    pub expected_version: Long,
    /// Existing title to use instead of the automatic match.
    pub title_id: Option<ID>,
    /// Season to use for episodic files. Zero means specials.
    pub season: Option<i32>,
    /// Destination category from the saved routes, used to resolve the media type.
    pub kind: Option<IntakeRouteKind>,
    /// Leave this group in the intake folder. Exclusive with the other corrections.
    pub keep: bool,
}

/// State of a persisted intake identification.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "PlanState")]
pub enum IntakePlanState {
    /// The worker is preparing or recalculating the preview.
    Resolving,
    /// The groups and decisions are ready to read.
    Ready,
    /// Identification stopped. The checkpoint can be resumed after INTAKE_PLAN_FAILED
    /// or after access to the routes is restored following INTAKE_PLAN_ROUTE.
    Failed,
}

/// Proposed disposition of an observed file.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "PlanDecision")]
pub enum IntakePlanDecision {
    /// The identified title is new to the catalog.
    NewTitle,
    /// The identified season is new to the catalog.
    NewSeason,
    /// The identified episode or movie has no catalogued file.
    NewEpisode,
    /// Proven different bytes can coexist with the existing file.
    AdditionalVersion,
    /// An existing file has the same MD5 and byte count.
    Identical,
    /// The observed file is already the catalogued file.
    AlreadyPresent,
    /// Leave the file in the intake folder.
    Keep,
}

/// A destination route frozen for the plan.
#[derive(SimpleObject)]
pub struct IntakePlanRoutePayload {
    /// Media category mapped by this route.
    kind: IntakeRouteKind,
    /// Destination library.
    library_id: ID,
    /// Destination library root.
    root_id: ID,
    /// Shared drive containing the destination.
    drive_id: ID,
    /// Configured folder representing the library root on that Drive.
    drive_folder_id: ID,
}

/// Current state of a batch's identification.
#[derive(SimpleObject)]
pub struct IntakePlanStatusPayload {
    /// Current worker state.
    state: IntakePlanState,
    /// Current plan version for requesting a rebuild or resuming identification.
    version: Long,
    /// Stable failure reason when the worker stopped.
    reason: Option<String>,
    /// Destination routes saved when identification was requested.
    routes: Vec<IntakePlanRoutePayload>,
}

impl From<PlanStatus> for IntakePlanStatusPayload {
    fn from(status: PlanStatus) -> Self {
        Self {
            state: status.state.into(),
            version: Long(status.version),
            reason: status.reason,
            routes: status
                .routes
                .into_iter()
                .map(|route| IntakePlanRoutePayload {
                    kind: route.selection.kind.into(),
                    library_id: ID(route.selection.library_id),
                    root_id: ID(route.selection.root_id),
                    drive_id: ID(route.selection.drive_id),
                    drive_folder_id: ID(route.drive_folder_id),
                })
                .collect(),
        }
    }
}

/// Count of identified files for one decision.
#[derive(SimpleObject)]
pub struct IntakePlanCountPayload {
    /// Decision counted.
    decision: IntakePlanDecision,
    /// Number of files with that decision.
    count: Long,
}

impl From<(PlanDecision, i64)> for IntakePlanCountPayload {
    fn from((decision, count): (PlanDecision, i64)) -> Self {
        Self {
            decision: decision.into(),
            count: Long(count),
        }
    }
}

/// Files that share a probable title identity.
#[derive(SimpleObject)]
pub struct IntakePlanGroupPayload {
    /// Stable group identifier within the batch.
    id: ID,
    /// Probable title or filename for an unidentified entry.
    label: String,
    /// Confirmed or manually selected catalog title, if present.
    title_id: Option<ID>,
    /// Version required when submitting a correction.
    version: Long,
}

/// A page of intake title groups.
#[derive(SimpleObject)]
pub struct IntakePlanGroupsPayload {
    /// Groups ordered by the first observation in each group.
    groups: Vec<IntakePlanGroupPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl From<InventoryList<PlanGroup>> for IntakePlanGroupsPayload {
    fn from(page: InventoryList<PlanGroup>) -> Self {
        Self {
            groups: page
                .items
                .into_iter()
                .map(|group| IntakePlanGroupPayload {
                    id: ID(group.id),
                    label: group.label,
                    title_id: group.title_id.map(ID),
                    version: Long(group.version),
                })
                .collect(),
            next_cursor: page.next_cursor,
        }
    }
}

/// Proposed location of an intake file.
#[derive(SimpleObject)]
pub struct IntakePlanDestinationPayload {
    /// Destination library.
    library_id: ID,
    /// Destination library root.
    root_id: ID,
    /// Destination shared drive.
    drive_id: ID,
    /// Configured destination Drive folder.
    drive_folder_id: ID,
    /// Directory relative to the destination root, empty for the root itself.
    relative_path: String,
    /// Proposed filename, including its extension.
    name: String,
}

impl From<PlanDestination> for IntakePlanDestinationPayload {
    fn from(value: PlanDestination) -> Self {
        Self {
            library_id: ID(value.library_id),
            root_id: ID(value.root_id),
            drive_id: ID(value.drive_id),
            drive_folder_id: ID(value.drive_folder_id),
            relative_path: value.relative_path,
            name: value.name,
        }
    }
}

/// Existing file considered when classifying an intake file.
#[derive(SimpleObject)]
pub struct IntakePlanPairPayload {
    /// Existing catalog file ID, when the catalog supplied the pair.
    media_file_id: Option<ID>,
    /// Observed Drive object ID, when the inventory supplied it.
    drive_file_id: Option<ID>,
    /// Catalog path or path relative to the intake folder.
    path: String,
}

impl From<ExistingPair> for IntakePlanPairPayload {
    fn from(value: ExistingPair) -> Self {
        Self {
            media_file_id: value.media_file_id.map(ID),
            drive_file_id: value.drive_file_id.map(ID),
            path: value.path,
        }
    }
}

/// Persisted identification and proposed filename for one observed file.
#[derive(SimpleObject)]
pub struct IntakePlanItemPayload {
    /// Drive ID of the observed file.
    drive_file_id: ID,
    /// Original filename.
    source_name: String,
    /// Original path relative to the intake folder.
    source_path: String,
    /// Catalog title when confidently matched or manually selected.
    title_id: Option<ID>,
    /// Identified or probable title.
    title: Option<String>,
    /// Identified or probable release year.
    year: Option<i32>,
    /// Season number, with zero denoting specials.
    season: Option<Long>,
    /// Episode number in the season.
    episode: Option<Long>,
    /// Matching catalog episode, when one was found.
    episode_id: Option<ID>,
    /// Proposed disposition.
    decision: IntakePlanDecision,
    /// Stable code explaining the disposition.
    reason: String,
    /// Existing file considered by the decision.
    pair: Option<IntakePlanPairPayload>,
    /// Proposed location and filename for a file that can be added.
    destination: Option<IntakePlanDestinationPayload>,
}

impl From<PlannedItem> for IntakePlanItemPayload {
    fn from(item: PlannedItem) -> Self {
        let d = item.details;
        Self {
            drive_file_id: ID(item.file.drive_file_id),
            source_name: item.file.name,
            source_path: item.file.path,
            title_id: d.title_id.map(ID),
            title: d.title,
            year: d.year,
            season: d.season.map(|n| Long(n.into())),
            episode: d.episode.map(|n| Long(n.into())),
            episode_id: d.episode_id.map(ID),
            decision: item.decision.into(),
            reason: item.reason,
            pair: d.pair.map(Into::into),
            destination: d.destination.map(Into::into),
        }
    }
}

/// A page of the files in one intake title group.
#[derive(SimpleObject)]
pub struct IntakePlanItemsPayload {
    /// Files ordered by observation.
    items: Vec<IntakePlanItemPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl From<InventoryList<PlannedItem>> for IntakePlanItemsPayload {
    fn from(page: InventoryList<PlannedItem>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}

use scryer_application::intake::execution_review::{
    Action, ExecutionReview, Group, Item, Review, Segment, SelectionTotals, State,
};

/// Proposed action for one file in an execution review.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "Action")]
pub enum IntakeExecutionAction {
    /// Leave the file where it is, for the given reason.
    Keep,
    /// Move the file to the archive because an identical file is retained.
    ArchiveIdentical,
    /// Move the file into the library.
    Publish,
}

/// State of the read-only execution review.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "State")]
pub enum IntakeExecutionState {
    /// Drive proofs are being collected.
    Building,
    /// Review is available for selection and approval.
    Ready,
    /// Selection and proofs are frozen by an approval.
    Sealed,
    /// The review no longer matches the inventory or plan.
    Stale,
    /// Review preparation failed.
    Failed,
}

/// A review and its independent selection version.
#[derive(SimpleObject)]
pub struct IntakeExecutionPreviewPayload {
    /// The review ID.
    id: ID,
    /// The intake batch under review.
    batch_id: ID,
    /// The inventory revision the review reads.
    inventory_revision: Long,
    /// The plan version the review reads.
    plan_version: Long,
    /// The version to send with the next selection change.
    selection_version: Long,
    /// Current state of the review.
    state: IntakeExecutionState,
    /// Stable reason code, if any, including why a retry is pending.
    reason: Option<String>,
    /// When the review expires, as an RFC 3339 instant.
    expires_at: String,
    /// Selected archival files, their size, and planned new folders for this selection version, when available.
    selection_totals: Option<IntakeExecutionSelectionTotalsPayload>,
}

impl From<Review> for IntakeExecutionPreviewPayload {
    fn from(review: Review) -> Self {
        Self {
            id: ID(review.id),
            batch_id: ID(review.batch),
            inventory_revision: Long(review.inventory_revision),
            plan_version: Long(review.plan_version),
            selection_version: Long(review.selection_version),
            state: review.state.into(),
            reason: review.reason,
            expires_at: review.expires_at.to_rfc3339(),
            selection_totals: None,
        }
    }
}

/// Totals over all eligible groups selected for archival in a review.
#[derive(SimpleObject)]
pub struct IntakeExecutionSelectionTotalsPayload {
    /// The number of selected files that can be archived.
    file_count: Long,
    /// The number of distinct new folders planned for selected files.
    folder_count: Long,
    /// The sum of recorded file sizes in bytes, or null if a size is unavailable.
    total_bytes: Option<Long>,
}

impl From<SelectionTotals> for IntakeExecutionSelectionTotalsPayload {
    fn from(totals: SelectionTotals) -> Self {
        Self {
            file_count: Long(totals.file_count),
            folder_count: Long(totals.folder_count.unwrap_or_default()),
            total_bytes: totals.total_bytes.map(Long),
        }
    }
}

impl IntakeExecutionPreviewPayload {
    /// Resolves selection totals only when selected on an authorized review.
    pub async fn for_review(
        service: &ExecutionReview,
        review: Review,
        fields: Lookahead<'_>,
    ) -> scryer_application::AppResult<Self> {
        let (payload, error) = Self::for_saved_review(service, review, fields).await;
        error.map_or(Ok(payload), Err)
    }

    /// Keeps a selection that was already saved when only its totals cannot be read.
    pub async fn for_saved_review(
        service: &ExecutionReview,
        review: Review,
        fields: Lookahead<'_>,
    ) -> (Self, Option<scryer_application::AppError>) {
        let totals = fields.field("selectionTotals");
        let read = if totals.exists() {
            service
                .selection_totals(
                    &review,
                    totals.field("totalBytes").exists(),
                    totals.field("folderCount").exists(),
                )
                .await
        } else {
            Ok(None)
        };
        let (selected, error) = match read {
            Ok(selected) => (selected, None),
            Err(error) => (None, Some(error)),
        };
        let mut payload = Self::from(review);
        payload.selection_totals = selected.map(Into::into);
        (payload, error)
    }
}

/// Number of files per proposed action, including blocked files.
#[derive(SimpleObject)]
pub struct IntakeExecutionCountPayload {
    /// The proposed action.
    action: IntakeExecutionAction,
    /// The number of files with this action.
    count: Long,
}

impl From<(Action, i64)> for IntakeExecutionCountPayload {
    fn from((action, count): (Action, i64)) -> Self {
        Self {
            action: action.into(),
            count: Long(count),
        }
    }
}

/// The group is the unit of selection.
#[derive(SimpleObject)]
pub struct IntakeExecutionGroupPayload {
    /// The title group ID.
    id: ID,
    /// The group name shown to the operator.
    label: String,
    /// The version of the plan group the review reads.
    source_version: Long,
    /// Whether the group can be selected: it has an action and nothing in it is blocked.
    eligible: bool,
    /// Whether the group is selected.
    selected: bool,
}

/// One page of execution groups.
#[derive(SimpleObject)]
pub struct IntakeExecutionGroupsPayload {
    /// Groups in review order.
    items: Vec<IntakeExecutionGroupPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl From<InventoryList<Group>> for IntakeExecutionGroupsPayload {
    fn from(page: InventoryList<Group>) -> Self {
        Self {
            items: page
                .items
                .into_iter()
                .map(|group| IntakeExecutionGroupPayload {
                    id: ID(group.id),
                    label: group.label,
                    source_version: Long(group.source_version),
                    eligible: group.eligible,
                    selected: group.selected,
                })
                .collect(),
            next_cursor: page.next_cursor,
        }
    }
}

/// One folder in an archive path. An absent ID means it would be created.
#[derive(SimpleObject)]
pub struct IntakeExecutionSegmentPayload {
    /// The folder name.
    name: String,
    /// The Drive folder ID, if the folder already exists.
    id: Option<ID>,
}

impl From<Segment> for IntakeExecutionSegmentPayload {
    fn from(segment: Segment) -> Self {
        Self {
            name: segment.name,
            id: segment.id.map(ID),
        }
    }
}

/// One reviewed file and its proposed effect.
#[derive(SimpleObject)]
pub struct IntakeExecutionItemPayload {
    /// The Drive file ID.
    id: ID,
    /// The current path of the file.
    source_path: String,
    /// The Drive ID of the folder that holds the file.
    source_parent_id: Option<ID>,
    /// The observed Drive version of the file.
    source_version: Option<String>,
    /// The proposed action.
    action: IntakeExecutionAction,
    /// The exact path after the move, when it is known.
    destination_path: Option<String>,
    /// The library destination proposed by the plan.
    proposed_destination: Option<IntakePlanDestinationPayload>,
    /// The Drive ID of the existing folder where the destination path starts.
    destination_anchor_id: Option<ID>,
    /// Folders of the archive path below the anchor, from the outermost.
    folders: Vec<IntakeExecutionSegmentPayload>,
    /// The Drive ID of the identical file that is retained.
    survivor_id: Option<ID>,
    /// The path of the identical file that is retained.
    survivor_path: Option<String>,
    /// The library file the plan paired with this one.
    proposed_survivor: Option<IntakePlanPairPayload>,
    /// Stable reason code for the proposed action, if any.
    reason: Option<String>,
}

/// One page of reviewed files in a group.
#[derive(SimpleObject)]
pub struct IntakeExecutionItemsPayload {
    /// Files in review order.
    items: Vec<IntakeExecutionItemPayload>,
    /// Cursor for the next page, if any.
    next_cursor: Option<String>,
}

impl From<InventoryList<Item>> for IntakeExecutionItemsPayload {
    fn from(page: InventoryList<Item>) -> Self {
        Self {
            items: page
                .items
                .into_iter()
                .map(|item| {
                    let snapshot = item.snapshot;
                    let (survivor_id, survivor_path) = snapshot
                        .survivor
                        .map(|proof| (Some(ID(proof.id)), Some(proof.path)))
                        .unwrap_or_default();
                    IntakeExecutionItemPayload {
                        id: ID(snapshot.before.id),
                        source_path: snapshot.before.path,
                        source_parent_id: snapshot.before.parent_id.map(ID),
                        source_version: snapshot.before.version,
                        action: item.action.into(),
                        destination_path: snapshot.destination_path,
                        proposed_destination: snapshot.proposed.map(Into::into),
                        destination_anchor_id: snapshot.destination_anchor_id.map(ID),
                        folders: snapshot.folders.into_iter().map(Into::into).collect(),
                        survivor_id,
                        survivor_path,
                        proposed_survivor: snapshot.proposed_survivor.map(Into::into),
                        reason: item.reason,
                    }
                })
                .collect(),
            next_cursor: page.next_cursor,
        }
    }
}
