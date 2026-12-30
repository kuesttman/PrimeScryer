use async_graphql::{Enum, ID, InputObject, SimpleObject};
use scryer_application::intake::{
    CurrentInventoryBatch, FilterAction, FilterRule, FilterSyntax, FilterTarget, InventoryBatch,
    InventoryDecision, InventoryItem, InventoryList, InventoryProfile, InventoryState,
};

use super::Long;

/// What an intake filter rule does with the items it matches.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterAction")]
pub enum IntakeFilterAction {
    /// Admit the file or directory.
    Include,
    /// Exclude the file or prune the directory.
    Exclude,
}

/// How an intake filter pattern is written.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterSyntax")]
pub enum IntakeFilterSyntax {
    /// A glob with *, ?, ** and character classes.
    Glob,
    /// A Rust regular expression with bounded compilation.
    Regex,
}

/// Kind of Drive item an intake filter rule applies to.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterTarget")]
pub enum IntakeFilterTarget {
    /// A file other than a shortcut.
    File,
    /// A real directory.
    Directory,
}

/// One ordered intake filter rule. The first applicable rule decides.
#[derive(InputObject)]
pub struct IntakeFilterRuleInput {
    /// Decision when this is the first applicable rule.
    action: IntakeFilterAction,
    /// Kind of item the rule applies to.
    target: IntakeFilterTarget,
    /// Pattern syntax.
    syntax: IntakeFilterSyntax,
    /// Pattern. A leading slash anchors it at the intake folder.
    /// Directory patterns can match with or without a final slash. A match must consume part of the path before that slash.
    pattern: String,
}

impl From<IntakeFilterRuleInput> for FilterRule {
    fn from(rule: IntakeFilterRuleInput) -> Self {
        Self {
            action: rule.action.into(),
            target: rule.target.into(),
            syntax: rule.syntax.into(),
            pattern: rule.pattern,
        }
    }
}

/// The folder and rules to scan.
#[derive(InputObject)]
pub struct StartIntakePreviewInput {
    /// The folder ID of a configured Drive root.
    pub root_id: ID,
    /// The intake folder ID, at or under the configured root.
    pub folder_id: ID,
    /// Optional display name for the intake folder, up to 255 bytes and without control characters.
    pub folder_name: Option<String>,
    /// Optional Drive-relative display path, empty at the Drive root. At most 4096 bytes, with no control characters or empty, "." or ".." segments.
    pub folder_path: Option<String>,
    /// Rules in evaluation order, up to 32.
    pub rules: Vec<IntakeFilterRuleInput>,
    /// A caller-generated key for retrying this request.
    pub request_id: String,
}

/// State of an intake scan.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "InventoryState")]
pub enum IntakeInventoryState {
    /// The batch is scanning Drive.
    Scanning,
    /// The batch can be resumed.
    Paused,
    /// The inventory is complete.
    Ready,
    /// The scan ended with a reason.
    Failed,
    /// The operator cancelled the scan.
    Cancelled,
}

/// What the scan decided about a Drive entry.
#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "InventoryDecision")]
pub enum IntakeInventoryDecision {
    /// The filters admitted the entry.
    Included,
    /// The filters excluded the entry.
    Excluded,
    /// The scan could not use the entry.
    Unusable,
}

/// Progress and counts of one intake scan.
#[derive(SimpleObject)]
pub struct IntakeBatchPayload {
    /// The intake batch ID.
    id: ID,
    /// The current state of the scan.
    state: IntakeInventoryState,
    /// The control revision used to reject stale scan results and profile saves.
    revision: Long,
    /// Distinct Drive entries observed so far, including shortcuts.
    observed: Long,
    /// Matches per rule in input order, indexed from zero.
    rule_matches: Vec<u32>,
    /// Files admitted by default because no rule matched.
    default_matches: u32,
    /// Directories pruned by rules. Their descendants are not counted.
    pruned_directories: u32,
    /// Total known bytes of admitted files.
    admitted_bytes: Long,
    /// Entries the scan could not use.
    unusable: u32,
    /// Stable reason for a failed or interrupted scan.
    reason: Option<String>,
    /// The time when this inventory expires, in RFC 3339.
    expires_at: String,
}

impl From<InventoryBatch> for IntakeBatchPayload {
    fn from(batch: InventoryBatch) -> Self {
        Self {
            id: ID(batch.id),
            state: batch.state.into(),
            revision: Long(batch.revision),
            observed: Long(batch.observed),
            rule_matches: batch.summary.rule_matches,
            default_matches: batch.summary.default_matches,
            pruned_directories: batch.summary.pruned_directories,
            admitted_bytes: Long(batch.summary.admitted_bytes),
            unusable: batch.summary.unusable,
            reason: batch.reason,
            expires_at: batch.expires_at.to_rfc3339(),
        }
    }
}

/// One Drive entry recorded by an intake scan.
#[derive(SimpleObject)]
pub struct IntakeInventoryItemPayload {
    /// The position assigned on first observation.
    sequence: Long,
    /// The entry ID in Google Drive.
    drive_file_id: ID,
    /// The name observed in Drive.
    name: Option<String>,
    /// The parent path relative to the intake folder, empty for direct children.
    parent_path: Option<String>,
    /// The stable reason code for an unusable entry.
    reason: Option<String>,
    /// The inventory decision for the entry.
    decision: IntakeInventoryDecision,
    /// Index of the first matching rule, starting at zero.
    rule_index: Option<Long>,
    /// Path relative to the intake folder, only for admitted entries.
    path: Option<String>,
    /// Whether the entry is a file or directory.
    target: Option<IntakeFilterTarget>,
    /// Known size in bytes for an admitted file.
    size_bytes: Option<Long>,
}

impl From<InventoryItem> for IntakeInventoryItemPayload {
    fn from(item: InventoryItem) -> Self {
        Self {
            sequence: Long(item.sequence),
            drive_file_id: ID(item.drive_file_id),
            name: item.name,
            parent_path: item.parent_path,
            reason: item.reason,
            decision: item.decision.into(),
            rule_index: item.rule_index.map(Long),
            path: item.path,
            target: item.target.map(Into::into),
            size_bytes: item.size_bytes.map(Long),
        }
    }
}

/// One page of entries recorded by an intake scan.
#[derive(SimpleObject)]
pub struct IntakeInventoryItemsPayload {
    /// The entries in this page.
    items: Vec<IntakeInventoryItemPayload>,
    /// The cursor for the next page, when one exists.
    next_cursor: Option<String>,
}

impl From<InventoryList<InventoryItem>> for IntakeInventoryItemsPayload {
    fn from(page: InventoryList<InventoryItem>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}

/// One filter rule saved in a profile.
#[derive(SimpleObject)]
pub struct IntakeProfileRulePayload {
    /// What to do when this rule matches.
    action: IntakeFilterAction,
    /// The kind of entry this rule matches.
    target: IntakeFilterTarget,
    /// The pattern language used by the rule.
    syntax: IntakeFilterSyntax,
    /// The pattern applied to a relative intake path.
    pattern: String,
}

/// A saved source folder and its filter rules.
#[derive(SimpleObject)]
pub struct IntakeProfilePayload {
    /// The saved profile ID.
    id: ID,
    /// The profile name chosen by the caller.
    name: String,
    /// The shared drive ID.
    drive_id: ID,
    /// The configured root folder ID.
    root_id: ID,
    /// The selected intake folder ID.
    folder_id: ID,
    /// The saved display name of the intake folder, when provided.
    folder_name: Option<String>,
    /// The saved Drive-relative display path, empty at the Drive root and null when unknown.
    folder_path: Option<String>,
    /// The saved rules in evaluation order.
    rules: Vec<IntakeProfileRulePayload>,
}

impl From<InventoryProfile> for IntakeProfilePayload {
    fn from(profile: InventoryProfile) -> Self {
        Self {
            id: ID(profile.id),
            name: profile.name,
            drive_id: ID(profile.source.drive_id),
            root_id: ID(profile.source.root_id),
            folder_id: ID(profile.source.folder_id),
            folder_name: profile.source.folder_name,
            folder_path: profile.source.folder_path,
            rules: profile.rules.into_iter().map(Into::into).collect(),
        }
    }
}

/// One page of saved intake profiles.
#[derive(SimpleObject)]
pub struct IntakeProfilesPayload {
    /// The profiles in this page.
    items: Vec<IntakeProfilePayload>,
    /// The cursor for the next page, when one exists.
    next_cursor: Option<String>,
}

impl From<InventoryList<InventoryProfile>> for IntakeProfilesPayload {
    fn from(page: InventoryList<InventoryProfile>) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next_cursor,
        }
    }
}

impl From<FilterRule> for IntakeProfileRulePayload {
    fn from(rule: FilterRule) -> Self {
        Self {
            action: rule.action.into(),
            target: rule.target.into(),
            syntax: rule.syntax.into(),
            pattern: rule.pattern,
        }
    }
}

/// The caller's latest intake scan with the folder and rules it used.
#[derive(SimpleObject)]
pub struct CurrentIntakeBatchPayload {
    /// The restored batch state and counts.
    batch: IntakeBatchPayload,
    /// The configured root folder ID at the start of the scan.
    root_id: ID,
    /// The selected intake folder ID.
    folder_id: ID,
    /// The display name of the intake folder at the start of the scan, when provided.
    folder_name: Option<String>,
    /// The Drive-relative display path recorded at scan start, empty at the Drive root and null when unknown.
    folder_path: Option<String>,
    /// The rules used to start the scan, in evaluation order.
    rules: Vec<IntakeProfileRulePayload>,
}

impl From<CurrentInventoryBatch> for CurrentIntakeBatchPayload {
    fn from(current: CurrentInventoryBatch) -> Self {
        Self {
            batch: current.batch.into(),
            root_id: ID(current.source.root_id),
            folder_id: ID(current.source.folder_id),
            folder_name: current.source.folder_name,
            folder_path: current.source.folder_path,
            rules: current.rules.into_iter().map(Into::into).collect(),
        }
    }
}
