use async_graphql::{Enum, ID, InputObject, SimpleObject};
use scryer_application::intake::{
    FilterAction, FilterRule, FilterSyntax, FilterTarget, InventoryBatch, InventoryDecision,
    InventoryItem, InventoryList, InventoryProfile, InventoryState,
};

use super::Long;

#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterAction")]
pub enum IntakeFilterAction {
    /// Admit the file or directory.
    Include,
    /// Exclude the file or prune the directory.
    Exclude,
}

#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterSyntax")]
pub enum IntakeFilterSyntax {
    /// A glob with *, ?, ** and character classes.
    Glob,
    /// A Rust regular expression with bounded compilation.
    Regex,
}

#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "FilterTarget")]
pub enum IntakeFilterTarget {
    /// A file other than a shortcut.
    File,
    /// A real directory.
    Directory,
}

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

#[derive(InputObject)]
pub struct StartIntakePreviewInput {
    /// The folder ID of a configured Drive root.
    pub root_id: ID,
    /// The intake folder ID, at or under the configured root.
    pub folder_id: ID,
    /// Rules in evaluation order, up to 32.
    pub rules: Vec<IntakeFilterRuleInput>,
    /// A caller-generated key for retrying this request.
    pub request_id: String,
}

#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "InventoryState")]
pub enum IntakeInventoryState {
    Scanning,
    Paused,
    Ready,
    Failed,
    Cancelled,
}

#[derive(Enum, Clone, Copy, Eq, PartialEq)]
#[graphql(remote = "InventoryDecision")]
pub enum IntakeInventoryDecision {
    Included,
    Excluded,
    Unusable,
}

#[derive(SimpleObject)]
pub struct IntakeBatchPayload {
    id: ID,
    state: IntakeInventoryState,
    revision: Long,
    /// Entries received from Drive, including repeated entries and shortcuts.
    observed: Long,
    /// Matches per rule in input order, indexed from zero.
    rule_matches: Vec<u32>,
    /// Files admitted by default because no rule matched.
    default_matches: u32,
    /// Directories pruned by rules. Their descendants are not counted.
    pruned_directories: u32,
    /// Total known bytes of admitted files.
    admitted_bytes: Long,
    /// Stable reason for a failed or interrupted scan.
    reason: Option<String>,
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
            reason: batch.reason,
            expires_at: batch.expires_at.to_rfc3339(),
        }
    }
}

#[derive(SimpleObject)]
pub struct IntakeInventoryItemPayload {
    sequence: Long,
    decision: IntakeInventoryDecision,
    /// Index of the first matching rule, starting at zero.
    rule_index: Option<Long>,
    /// Path relative to the intake folder, only for admitted entries.
    path: Option<String>,
    target: Option<IntakeFilterTarget>,
    size_bytes: Option<Long>,
}

impl From<InventoryItem> for IntakeInventoryItemPayload {
    fn from(item: InventoryItem) -> Self {
        Self {
            sequence: Long(item.sequence),
            decision: item.decision.into(),
            rule_index: item.rule_index.map(Long),
            path: item.path,
            target: item.target.map(Into::into),
            size_bytes: item.size_bytes.map(Long),
        }
    }
}

#[derive(SimpleObject)]
pub struct IntakeInventoryItemsPayload {
    items: Vec<IntakeInventoryItemPayload>,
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

#[derive(SimpleObject)]
pub struct IntakeProfileRulePayload {
    action: IntakeFilterAction,
    target: IntakeFilterTarget,
    syntax: IntakeFilterSyntax,
    pattern: String,
}

#[derive(SimpleObject)]
pub struct IntakeProfilePayload {
    id: ID,
    name: String,
    drive_id: ID,
    root_id: ID,
    folder_id: ID,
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
            rules: profile
                .rules
                .into_iter()
                .map(|rule| IntakeProfileRulePayload {
                    action: rule.action.into(),
                    target: rule.target.into(),
                    syntax: rule.syntax.into(),
                    pattern: rule.pattern,
                })
                .collect(),
        }
    }
}

#[derive(SimpleObject)]
pub struct IntakeProfilesPayload {
    items: Vec<IntakeProfilePayload>,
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
