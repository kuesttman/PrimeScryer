use async_graphql::{
    ComplexObject, Context, Enum, ID, InputObject, MaybeUndefined, Object, Result as GqlResult,
    SimpleObject,
};
use scryer_application::library_rules::{
    self as rules, FormatPatch, FormatRules, RulesTarget, Sourced,
};
use scryer_domain::AppPermission::ManageCatalogSettings;
use scryer_interface_core::{
    actor_from_ctx, app_from_ctx, require_config_app_permission, to_gql_error,
};
use scryer_interface_media::types::{Long, MediaFacetValue};

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
#[graphql(remote = "scryer_application::library_rules::AudioScope")]
/// Audio tracks that must use an accepted codec.
enum LibraryRuleAudioScope {
    /// The primary audio track only.
    Primary,
    /// Every audio track in the file.
    Any,
}

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
#[graphql(remote = "scryer_application::library_rules::SeasonContainer")]
/// Container the files of one season should share.
enum LibraryRuleSeasonContainer {
    /// The container most files of the season already use.
    Majority,
    /// The preferred container.
    Preferred,
    /// Any accepted container. The files may differ.
    Any,
}

#[derive(Clone, Copy, Enum, Eq, PartialEq)]
#[graphql(remote = "scryer_application::library_rules::RuleSource")]
/// Scope a rule's value comes from.
enum LibraryRuleSource {
    /// Built-in default. No scope sets the field.
    Default,
    /// Set for the whole instance.
    Global,
    /// Set for the facet.
    Facet,
    /// Set for the library.
    Library,
}

#[derive(SimpleObject)]
/// List of accepted codes in effect.
struct LibraryRuleList {
    /// Canonical codes in alphabetical order.
    values: Vec<String>,
    /// Scope the whole list comes from. Lists are not merged.
    source: LibraryRuleSource,
}

impl From<Sourced<Vec<String>>> for LibraryRuleList {
    fn from(rule: Sourced<Vec<String>>) -> Self {
        Self {
            values: rule.value,
            source: rule.source.into(),
        }
    }
}

#[derive(SimpleObject)]
/// Container code in effect.
struct LibraryRuleContainer {
    /// Canonical container code.
    value: String,
    /// Scope the value comes from.
    source: LibraryRuleSource,
}

impl From<Sourced<String>> for LibraryRuleContainer {
    fn from(rule: Sourced<String>) -> Self {
        Self {
            value: rule.value,
            source: rule.source.into(),
        }
    }
}

#[derive(SimpleObject)]
/// Audio track scope in effect.
struct LibraryRuleAudioScopeChoice {
    /// Audio tracks that must use an accepted codec.
    value: LibraryRuleAudioScope,
    /// Scope the value comes from.
    source: LibraryRuleSource,
}

#[derive(SimpleObject)]
/// Season container choice in effect.
struct LibraryRuleSeasonContainerChoice {
    /// Container the files of one season should share.
    value: LibraryRuleSeasonContainer,
    /// Scope the value comes from.
    source: LibraryRuleSource,
}

#[derive(SimpleObject)]
/// File format rules in effect, each with its source.
struct LibraryFormatRules {
    /// Accepted containers.
    containers: LibraryRuleList,
    /// Accepted video codecs.
    video_codecs: LibraryRuleList,
    /// Accepted audio codecs.
    audio_codecs: LibraryRuleList,
    /// Audio tracks the audio codec list applies to.
    audio_scope: LibraryRuleAudioScopeChoice,
    /// Container to prefer among the accepted ones.
    preferred_container: LibraryRuleContainer,
    /// Container the files of one season should share.
    season_container: LibraryRuleSeasonContainerChoice,
    /// Container to choose when a season has no majority.
    tie_container: LibraryRuleContainer,
}

impl From<FormatRules> for LibraryFormatRules {
    fn from(formats: FormatRules) -> Self {
        Self {
            containers: formats.containers.into(),
            video_codecs: formats.video_codecs.into(),
            audio_codecs: formats.audio_codecs.into(),
            audio_scope: LibraryRuleAudioScopeChoice {
                value: formats.audio_scope.value.into(),
                source: formats.audio_scope.source.into(),
            },
            preferred_container: formats.preferred_container.into(),
            season_container: LibraryRuleSeasonContainerChoice {
                value: formats.season_container.value.into(),
                source: formats.season_container.source.into(),
            },
            tie_container: formats.tie_container.into(),
        }
    }
}

#[derive(SimpleObject)]
/// Library rules in effect for the instance, a facet or a library.
struct LibraryRules {
    /// Facet of the scope. Null for the whole instance.
    facet: Option<MediaFacetValue>,
    /// Library of the scope. Null for the instance and for a facet.
    library_id: Option<ID>,
    /// Library name. Null for the instance and for a facet.
    library_name: Option<String>,
    /// Digest of the rules in effect and their sources. Send it back when saving.
    revision: String,
    /// File format rules.
    formats: LibraryFormatRules,
}

impl From<rules::LibraryRules> for LibraryRules {
    fn from(rules: rules::LibraryRules) -> Self {
        let facet = rules.scope.facet().cloned();
        let (library_id, library_name) = match rules.scope {
            rules::RulesScope::Library { id, name, .. } => (Some(ID(id)), Some(name)),
            rules::RulesScope::Global | rules::RulesScope::Facet(_) => (None, None),
        };
        Self {
            facet: facet.map(MediaFacetValue::from_domain),
            library_id,
            library_name,
            revision: rules.revision,
            formats: rules.formats.into(),
        }
    }
}

#[derive(SimpleObject)]
/// Archive path of one connected shared drive.
struct LibraryRuleDiscardPath {
    /// Connected shared drive ID.
    drive_id: ID,
    /// Path relative to the shared drive root.
    path: String,
    /// Version of the saved path.
    version: Long,
}

#[derive(SimpleObject)]
#[graphql(complex)]
/// Everything a program outside Scryer needs to follow the library rules.
struct ExternalLibraryRules {
    /// Digest of the rules of every library. Archive paths have their own versions.
    revision: String,
    /// Rules in effect for each library, ordered by library ID.
    libraries: Vec<LibraryRules>,
}

#[ComplexObject]
impl ExternalLibraryRules {
    /// Archive path of each connected shared drive, at most 50. Empty while Google Drive is not set up. Requires MANAGE_SYSTEM_SETTINGS.
    async fn discards(&self, ctx: &Context<'_>) -> GqlResult<Vec<LibraryRuleDiscardPath>> {
        let paths = app_from_ctx(ctx)?
            .library_discard_paths(&actor_from_ctx(ctx)?)
            .await
            .map_err(to_gql_error)?;
        Ok(paths
            .into_iter()
            .map(|(drive_id, discard)| LibraryRuleDiscardPath {
                drive_id: ID(drive_id),
                path: discard.path,
                version: Long(discard.version),
            })
            .collect())
    }
}

#[derive(InputObject)]
/// Scope of the library rules. Leave both fields out for the whole instance.
struct LibraryRulesScopeInput {
    /// Facet to read or change. Do not combine with libraryId.
    facet: Option<MediaFacetValue>,
    /// Library to read or change. Do not combine with facet.
    library_id: Option<ID>,
}

impl From<LibraryRulesScopeInput> for RulesTarget {
    fn from(scope: LibraryRulesScopeInput) -> Self {
        Self {
            facet: scope.facet.map(MediaFacetValue::into_domain),
            library_id: scope.library_id.map(|id| id.0),
        }
    }
}

#[derive(InputObject)]
/// Changes to one scope's format rules. Omitted fields stay as they are; null inherits the field again.
struct LibraryFormatRulesInput {
    /// Accepted containers, 1 to 32 codes. Replaces the whole list.
    containers: MaybeUndefined<Vec<String>>,
    /// Accepted video codecs, 1 to 32 names. Replaces the whole list.
    video_codecs: MaybeUndefined<Vec<String>>,
    /// Accepted audio codecs, 1 to 32 names. Replaces the whole list.
    audio_codecs: MaybeUndefined<Vec<String>>,
    /// Audio tracks the audio codec list applies to.
    audio_scope: MaybeUndefined<LibraryRuleAudioScope>,
    /// Container to prefer. Must be accepted in this scope and in every scope that inherits it.
    preferred_container: MaybeUndefined<String>,
    /// Container the files of one season should share.
    season_container: MaybeUndefined<LibraryRuleSeasonContainer>,
    /// Container to choose when a season has no majority. Must be accepted like the preferred one.
    tie_container: MaybeUndefined<String>,
}

fn change<T, U>(value: MaybeUndefined<T>, into: impl FnOnce(T) -> U) -> Option<Option<U>> {
    match value {
        MaybeUndefined::Undefined => None,
        MaybeUndefined::Null => Some(None),
        MaybeUndefined::Value(value) => Some(Some(into(value))),
    }
}

impl From<LibraryFormatRulesInput> for FormatPatch {
    fn from(input: LibraryFormatRulesInput) -> Self {
        Self {
            containers: change(input.containers, |value| value),
            video_codecs: change(input.video_codecs, |value| value),
            audio_codecs: change(input.audio_codecs, |value| value),
            audio_scope: change(input.audio_scope, Into::into),
            preferred_container: change(input.preferred_container, |value| value),
            season_container: change(input.season_container, Into::into),
            tie_container: change(input.tie_container, |value| value),
        }
    }
}

#[derive(InputObject)]
/// Changes to the library rules of one scope.
struct SetLibraryRulesInput {
    /// Scope to change.
    scope: LibraryRulesScopeInput,
    /// Revision of this scope from the latest read. A different current revision is refused.
    expected_revision: String,
    /// Format rules to change.
    formats: LibraryFormatRulesInput,
}

#[derive(Default)]
pub struct LibraryRulesQueries;

#[Object]
impl LibraryRulesQueries {
    /// Library rules in effect for the instance, a facet or a library. Requires MANAGE_CATALOG_SETTINGS.
    async fn library_rules(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Scope to read.")] scope: LibraryRulesScopeInput,
    ) -> GqlResult<LibraryRules> {
        app_from_ctx(ctx)?
            .library_rules(&actor_from_ctx(ctx)?, scope.into())
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }

    /// Library rules of every library, for programs outside Scryer. Requires RUN_EXTERNAL_WORK or MANAGE_CATALOG_SETTINGS.
    async fn external_library_rules(&self, ctx: &Context<'_>) -> GqlResult<ExternalLibraryRules> {
        let all = app_from_ctx(ctx)?
            .external_library_rules(&actor_from_ctx(ctx)?)
            .await
            .map_err(to_gql_error)?;
        Ok(ExternalLibraryRules {
            revision: all.revision,
            libraries: all.libraries.into_iter().map(Into::into).collect(),
        })
    }
}

#[derive(Default)]
pub struct LibraryRulesMutations;

#[Object]
impl LibraryRulesMutations {
    /// Save library rules for one scope. Only stores the rules: no file is evaluated, moved or removed.
    async fn set_library_rules(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Scope, expected revision and fields to change.")]
        input: SetLibraryRulesInput,
    ) -> GqlResult<LibraryRules> {
        let actor = require_config_app_permission(ctx, ManageCatalogSettings).await?;
        app_from_ctx(ctx)?
            .set_library_rules(
                &actor,
                input.scope.into(),
                &input.expected_revision,
                input.formats.into(),
            )
            .await
            .map(Into::into)
            .map_err(to_gql_error)
    }
}
