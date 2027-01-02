//! Rules every library follows, set once for the instance and narrowed by
//! facet or library.
//!
//! Each scope stores only the fields it changes. A field resolves library,
//! then facet, then instance, then the built-in default. Saving a rule only
//! stores configuration: it evaluates, moves and removes nothing.

pub mod refusal;

use std::collections::{BTreeSet, HashMap};

use scryer_domain::file_tags::{
    DEFAULT_AUDIO_CODEC_ALLOWLIST, DEFAULT_CONTAINER_ALLOWLIST, DEFAULT_VIDEO_CODEC_ALLOWLIST,
    analyzed_container,
};
use scryer_domain::{AppPermission, Library, MediaFacet, User};
use serde::{Deserialize, Serialize};

use crate::intake::archive_scope::DiscardPath;
use crate::{
    AppError, AppResult, AppUseCase, AudioCodec, HashDomain, LIBRARY_RULES_KEY, RefusalFact,
    SETTINGS_SCOPE_SYSTEM, SETTINGS_SOURCE_TYPED_GRAPHQL, VideoCodec, blake3_identity_hex,
};

/// Entries one list of accepted formats may hold.
pub const MAX_LIST_ENTRIES: usize = 32;
const MAX_CONTAINER_BYTES: usize = 32;
const DEFAULT_CONTAINER: &str = "MP4";
const FACETS: [MediaFacet; 3] = [MediaFacet::Movie, MediaFacet::Series, MediaFacet::Anime];

/// Audio tracks the audio codec list applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AudioScope {
    Primary,
    Any,
}

/// Container the files of one season should share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SeasonContainer {
    Majority,
    Preferred,
    Any,
}

/// Where a resolved field comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum RuleSource {
    Default,
    Global,
    Facet,
    Library,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Sourced<T> {
    pub value: T,
    pub source: RuleSource,
}

/// Resolved format rules. The lists hold canonical codes in byte order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FormatRules {
    pub containers: Sourced<Vec<String>>,
    pub video_codecs: Sourced<Vec<String>>,
    pub audio_codecs: Sourced<Vec<String>>,
    pub audio_scope: Sourced<AudioScope>,
    pub preferred_container: Sourced<String>,
    pub season_container: Sourced<SeasonContainer>,
    pub tie_container: Sourced<String>,
}

impl FormatRules {
    fn revision(&self) -> AppResult<String> {
        serde_json::to_string(self)
            .map(|rules| blake3_identity_hex(HashDomain::LibraryRules, rules))
            .map_err(|error| AppError::Repository(format!("library rules revision: {error}")))
    }
}

/// Format fields one scope changes. Absent fields are inherited.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct FormatOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    containers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    video_codecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_codecs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_scope: Option<AudioScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preferred_container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    season_container: Option<SeasonContainer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tie_container: Option<String>,
}

/// The stored value of one scope.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct ScopeOverrides {
    formats: FormatOverrides,
}

/// Changes to one scope's format rules. An outer `None` keeps the field, an
/// inner `None` inherits it again.
#[derive(Clone, Debug, Default)]
pub struct FormatPatch {
    pub containers: Option<Option<Vec<String>>>,
    pub video_codecs: Option<Option<Vec<String>>>,
    pub audio_codecs: Option<Option<Vec<String>>>,
    pub audio_scope: Option<Option<AudioScope>>,
    pub preferred_container: Option<Option<String>>,
    pub season_container: Option<Option<SeasonContainer>>,
    pub tie_container: Option<Option<String>>,
}

impl FormatPatch {
    /// The same patch with canonical codes, or the refusal of its first bad
    /// field.
    fn canonical(self) -> AppResult<Self> {
        Ok(Self {
            containers: canonical_list(self.containers, "containers", |raw| {
                canonical_container(raw, "containers")
            })?,
            video_codecs: canonical_list(self.video_codecs, "videoCodecs", |raw| {
                VideoCodec::parse(raw)
                    .map(|codec| codec.as_str().to_owned())
                    .ok_or_else(|| unknown_codec(raw, "videoCodecs"))
            })?,
            audio_codecs: canonical_list(self.audio_codecs, "audioCodecs", |raw| {
                AudioCodec::parse_file(raw)
                    .map(|codec| codec.as_str().to_owned())
                    .ok_or_else(|| unknown_codec(raw, "audioCodecs"))
            })?,
            audio_scope: self.audio_scope,
            preferred_container: canonical_choice(self.preferred_container, "preferredContainer")?,
            season_container: self.season_container,
            tie_container: canonical_choice(self.tie_container, "tieContainer")?,
        })
    }

    fn apply(self, formats: &mut FormatOverrides) {
        fn set<T>(field: &mut Option<T>, change: Option<Option<T>>) {
            if let Some(value) = change {
                *field = value;
            }
        }
        set(&mut formats.containers, self.containers);
        set(&mut formats.video_codecs, self.video_codecs);
        set(&mut formats.audio_codecs, self.audio_codecs);
        set(&mut formats.audio_scope, self.audio_scope);
        set(&mut formats.preferred_container, self.preferred_container);
        set(&mut formats.season_container, self.season_container);
        set(&mut formats.tie_container, self.tie_container);
    }
}

/// The start of a refused entry, enough for a client to name it.
fn refused_value(raw: &str) -> RefusalFact {
    RefusalFact::new("value", raw.trim().chars().take(64).collect::<String>())
}

fn unknown_codec(raw: &str, field: &'static str) -> AppError {
    AppError::validation_refused_with_facts(
        refusal::UNKNOWN_CODEC,
        "the codec is not one Scryer recognizes",
        vec![RefusalFact::new("field", field), refused_value(raw)],
    )
}

fn canonical_container(raw: &str, field: &'static str) -> AppResult<String> {
    analyzed_container(raw)
        .filter(|code| {
            code.len() <= MAX_CONTAINER_BYTES && code.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .ok_or_else(|| {
            AppError::validation_refused_with_facts(
                refusal::INVALID_CONTAINER,
                "the container code does not identify a video container",
                vec![RefusalFact::new("field", field), refused_value(raw)],
            )
        })
}

fn canonical_choice(
    change: Option<Option<String>>,
    field: &'static str,
) -> AppResult<Option<Option<String>>> {
    Ok(match change {
        Some(Some(raw)) => Some(Some(canonical_container(&raw, field)?)),
        kept_or_inherited => kept_or_inherited,
    })
}

/// Canonical codes without repeats in byte order, so the same set is always
/// the same value.
fn canonical_list(
    change: Option<Option<Vec<String>>>,
    field: &'static str,
    canonical: impl Fn(&str) -> AppResult<String>,
) -> AppResult<Option<Option<Vec<String>>>> {
    let values = match change {
        Some(Some(values)) => values,
        kept_or_inherited => return Ok(kept_or_inherited),
    };
    if values.is_empty() {
        return Err(AppError::validation_refused_with_facts(
            refusal::EMPTY_ALLOWLIST,
            "a list of accepted formats needs at least one entry",
            vec![RefusalFact::new("field", field)],
        ));
    }
    if values.len() > MAX_LIST_ENTRIES {
        return Err(AppError::validation_refused_with_facts(
            refusal::LIMIT_OUT_OF_RANGE,
            "the list of accepted formats is too long",
            vec![
                RefusalFact::new("field", field),
                RefusalFact::new("maximum", MAX_LIST_ENTRIES.to_string()),
            ],
        ));
    }
    values
        .iter()
        .map(|raw| canonical(raw))
        .collect::<AppResult<BTreeSet<_>>>()
        .map(|codes| Some(Some(codes.into_iter().collect())))
}

/// What a caller names. Neither field means the whole instance.
#[derive(Clone, Debug, Default)]
pub struct RulesTarget {
    pub facet: Option<MediaFacet>,
    pub library_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RulesScope {
    Global,
    Facet(MediaFacet),
    Library {
        id: String,
        facet: MediaFacet,
        name: String,
    },
}

impl From<Library> for RulesScope {
    fn from(library: Library) -> Self {
        Self::Library {
            id: library.id,
            facet: library.facet,
            name: library.name,
        }
    }
}

impl RulesScope {
    pub fn facet(&self) -> Option<&MediaFacet> {
        match self {
            Self::Global => None,
            Self::Facet(facet) | Self::Library { facet, .. } => Some(facet),
        }
    }

    pub fn library_id(&self) -> Option<&str> {
        match self {
            Self::Library { id, .. } => Some(id),
            Self::Global | Self::Facet(_) => None,
        }
    }

    /// Settings scope id of this scope's own row.
    fn scope_id(&self) -> Option<&str> {
        self.library_id()
            .or_else(|| self.facet().map(MediaFacet::as_str))
    }
}

/// The rules in effect for one scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryRules {
    pub scope: RulesScope,
    /// Digest of the resolved fields and their sources.
    pub revision: String,
    pub formats: FormatRules,
}

/// The rules of every library, for programs outside Scryer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalLibraryRules {
    /// Digest of every library id with its revision.
    pub revision: String,
    pub libraries: Vec<LibraryRules>,
}

/// The first layer that sets a field, or the default.
fn resolve<T: Clone>(
    layers: &[(RuleSource, &FormatOverrides)],
    field: impl Fn(&FormatOverrides) -> &Option<T>,
    default: impl FnOnce() -> T,
) -> Sourced<T> {
    layers
        .iter()
        .find_map(|(source, layer)| {
            field(layer).clone().map(|value| Sourced {
                value,
                source: *source,
            })
        })
        .unwrap_or_else(|| Sourced {
            value: default(),
            source: RuleSource::Default,
        })
}

/// Stored changes by settings scope id. `None` is the instance.
#[derive(Default)]
struct StoredRules(HashMap<Option<String>, FormatOverrides>);

impl StoredRules {
    fn overrides(&self, scope: &RulesScope) -> Option<&FormatOverrides> {
        self.0.get(&scope.scope_id().map(str::to_owned))
    }

    fn formats(&self, scope: &RulesScope) -> FormatRules {
        // Most specific first.
        let mut layers = Vec::with_capacity(3);
        if scope.library_id().is_some() {
            layers.extend(self.overrides(scope).map(|own| (RuleSource::Library, own)));
        }
        if let Some(facet) = scope.facet() {
            let facet = RulesScope::Facet(facet.clone());
            layers.extend(self.overrides(&facet).map(|own| (RuleSource::Facet, own)));
        }
        let global = self.overrides(&RulesScope::Global);
        layers.extend(global.map(|own| (RuleSource::Global, own)));

        let list = |codes: &str| codes.split(',').map(str::to_owned).collect::<Vec<_>>();
        FormatRules {
            containers: resolve(
                &layers,
                |own| &own.containers,
                || list(DEFAULT_CONTAINER_ALLOWLIST),
            ),
            video_codecs: resolve(
                &layers,
                |own| &own.video_codecs,
                || list(DEFAULT_VIDEO_CODEC_ALLOWLIST),
            ),
            audio_codecs: resolve(
                &layers,
                |own| &own.audio_codecs,
                || list(DEFAULT_AUDIO_CODEC_ALLOWLIST),
            ),
            audio_scope: resolve(&layers, |own| &own.audio_scope, || AudioScope::Primary),
            preferred_container: resolve(
                &layers,
                |own| &own.preferred_container,
                || DEFAULT_CONTAINER.to_owned(),
            ),
            season_container: resolve(
                &layers,
                |own| &own.season_container,
                || SeasonContainer::Majority,
            ),
            tie_container: resolve(
                &layers,
                |own| &own.tie_container,
                || DEFAULT_CONTAINER.to_owned(),
            ),
        }
    }

    fn rules(&self, scope: RulesScope) -> AppResult<LibraryRules> {
        let formats = self.formats(&scope);
        Ok(LibraryRules {
            revision: formats.revision()?,
            formats,
            scope,
        })
    }
}

/// Refuses a scope whose preferred or tie container it would not accept.
fn check_chosen_containers(scope: &RulesScope, formats: &FormatRules) -> AppResult<()> {
    for (field, chosen) in [
        ("preferredContainer", &formats.preferred_container),
        ("tieContainer", &formats.tie_container),
    ] {
        if formats.containers.value.contains(&chosen.value) {
            continue;
        }
        let mut facts = vec![
            RefusalFact::new("field", field),
            RefusalFact::new("value", chosen.value.clone()),
        ];
        if let Some(facet) = scope.facet() {
            facts.push(RefusalFact::new(
                "facet",
                facet.as_str().to_ascii_uppercase(),
            ));
        }
        if let Some(id) = scope.library_id() {
            facts.push(RefusalFact::new("libraryId", id));
        }
        return Err(AppError::validation_refused_with_facts(
            refusal::CONTAINER_NOT_ALLOWED,
            "the chosen container must be among the accepted containers",
            facts,
        ));
    }
    Ok(())
}

impl AppUseCase {
    /// The rules in effect for the instance, a facet or a library.
    pub async fn library_rules(
        &self,
        actor: &User,
        target: RulesTarget,
    ) -> AppResult<LibraryRules> {
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        let scope = self.library_rules_scope(target).await?;
        self.stored_library_rules(std::slice::from_ref(&scope))
            .await?
            .rules(scope)
    }

    /// The rules of every library in one read, for the programs that follow
    /// them and for the users who set them.
    pub async fn external_library_rules(&self, actor: &User) -> AppResult<ExternalLibraryRules> {
        if !self
            .has_app_permission(actor, AppPermission::RunExternalWork)
            .await?
        {
            self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
                .await?;
        }
        let mut scopes: Vec<RulesScope> = self
            .services
            .catalog
            .libraries
            .list(None)
            .await?
            .into_iter()
            .map(Into::into)
            .collect();
        // By id, so a rename changes neither the order nor the revision.
        scopes.sort_by(|a, b| a.library_id().cmp(&b.library_id()));
        let stored = self.stored_library_rules(&scopes).await?;
        let libraries = scopes
            .into_iter()
            .map(|scope| stored.rules(scope))
            .collect::<AppResult<Vec<_>>>()?;
        let identity: Vec<_> = libraries
            .iter()
            .map(|rules| (rules.scope.library_id(), rules.revision.as_str()))
            .collect();
        let identity = serde_json::to_string(&identity)
            .map_err(|error| AppError::Repository(format!("library rules revision: {error}")))?;
        Ok(ExternalLibraryRules {
            revision: blake3_identity_hex(HashDomain::LibraryRules, identity),
            libraries,
        })
    }

    /// The archive path of each connected shared drive, by drive id. Empty
    /// while Google Drive is not set up.
    pub async fn library_discard_paths(
        &self,
        actor: &User,
    ) -> AppResult<Vec<(String, DiscardPath)>> {
        self.require_app_permission(actor, AppPermission::ManageSystemSettings)
            .await?;
        match &self.services.drive_connections {
            Some(drive) => drive.discard_paths_by_drive().await,
            None => Ok(Vec::new()),
        }
    }

    /// Changes one scope's rules if `expected_revision` is still current.
    /// A change that leaves the stored fields as they are writes nothing.
    pub async fn set_library_rules(
        &self,
        actor: &User,
        target: RulesTarget,
        expected_revision: &str,
        patch: FormatPatch,
    ) -> AppResult<LibraryRules> {
        self.require_app_permission(actor, AppPermission::ManageCatalogSettings)
            .await?;
        let patch = patch.canonical()?;
        let scope = self.library_rules_scope(target).await?;
        let _guard = self.runtime.catalog.library_rules_write_lock.lock().await;
        // The edited scope and every scope that inherits from it.
        let mut affected = vec![scope.clone()];
        let inheriting = match &scope {
            RulesScope::Global => {
                affected.extend(FACETS.map(RulesScope::Facet));
                self.services.catalog.libraries.list(None).await?
            }
            RulesScope::Facet(facet) => {
                let facet = Some(facet.clone());
                self.services.catalog.libraries.list(facet).await?
            }
            RulesScope::Library { .. } => Vec::new(),
        };
        affected.extend(inheriting.into_iter().map(Into::into));
        let mut stored = self.stored_library_rules(&affected).await?;

        let current = stored.rules(scope.clone())?;
        if current.revision != expected_revision {
            return Err(AppError::validation_refused_with_facts(
                refusal::STALE_REVISION,
                "the library rules changed since they were read",
                vec![RefusalFact::new("currentRevision", current.revision)],
            ));
        }
        let before = stored.overrides(&scope).cloned().unwrap_or_default();
        let mut formats = before.clone();
        patch.apply(&mut formats);
        if formats == before {
            return Ok(current);
        }
        let scope_id = scope.scope_id().map(str::to_owned);
        stored.0.insert(scope_id.clone(), formats.clone());
        for inheriting in &affected {
            check_chosen_containers(inheriting, &stored.formats(inheriting))?;
        }

        let settings = &self.services.config.settings;
        if formats == FormatOverrides::default() {
            settings
                .delete_setting_value(SETTINGS_SCOPE_SYSTEM, LIBRARY_RULES_KEY, scope_id.clone())
                .await?;
        } else {
            let value = serde_json::to_string(&ScopeOverrides { formats })
                .map_err(|error| AppError::Repository(format!("library rules: {error}")))?;
            settings
                .upsert_setting_json(
                    SETTINGS_SCOPE_SYSTEM,
                    LIBRARY_RULES_KEY,
                    scope_id.clone(),
                    value,
                    SETTINGS_SOURCE_TYPED_GRAPHQL,
                    Some(actor.id.clone()),
                )
                .await?;
        }
        self.emit_settings_saved(
            actor,
            "library_rules",
            scope_id,
            vec![LIBRARY_RULES_KEY.to_owned()],
        )
        .await;
        stored.rules(scope)
    }

    /// The formats each of `libraries` accepts, by library id, for work the
    /// host does on its own. One read serves a whole pass or request.
    pub(crate) async fn accepted_formats(
        &self,
        libraries: Vec<Library>,
    ) -> AppResult<HashMap<String, FormatRules>> {
        let scopes: Vec<(String, RulesScope)> = libraries
            .into_iter()
            .map(|library| (library.id.clone(), library.into()))
            .collect();
        let named: Vec<RulesScope> = scopes.iter().map(|(_, scope)| scope.clone()).collect();
        let stored = self.stored_library_rules(&named).await?;
        Ok(scopes
            .into_iter()
            .map(|(id, scope)| {
                let formats = stored.formats(&scope);
                (id, formats)
            })
            .collect())
    }

    async fn library_rules_scope(&self, target: RulesTarget) -> AppResult<RulesScope> {
        match (target.facet, target.library_id) {
            (None, None) => Ok(RulesScope::Global),
            (Some(facet), None) => Ok(RulesScope::Facet(facet)),
            (None, Some(id)) => self
                .services
                .catalog
                .libraries
                .get_by_id(&id)
                .await?
                .map(Into::into)
                .ok_or_else(|| {
                    AppError::validation_refused(
                        refusal::SCOPE_NOT_FOUND,
                        "the library does not exist",
                    )
                }),
            (Some(_), Some(_)) => Err(AppError::validation_refused(
                refusal::SCOPE_AMBIGUOUS,
                "name a facet or a library, not both",
            )),
        }
    }

    /// The stored changes `scopes` resolve from, in at most two reads.
    async fn stored_library_rules(&self, scopes: &[RulesScope]) -> AppResult<StoredRules> {
        let ids: BTreeSet<String> = scopes
            .iter()
            .flat_map(|scope| [scope.library_id(), scope.facet().map(MediaFacet::as_str)])
            .flatten()
            .map(str::to_owned)
            .collect();
        let ids: Vec<String> = ids.into_iter().collect();
        let settings = &self.services.config.settings;
        let mut rows: Vec<(Option<String>, String)> = settings
            .get_setting_json_explicit(SETTINGS_SCOPE_SYSTEM, LIBRARY_RULES_KEY, None)
            .await?
            .map(|value| (None, value))
            .into_iter()
            .collect();
        if !ids.is_empty() {
            rows.extend(
                settings
                    .list_setting_json_explicit_for_scope_ids(
                        SETTINGS_SCOPE_SYSTEM,
                        LIBRARY_RULES_KEY,
                        &ids,
                    )
                    .await?
                    .into_iter()
                    .map(|(id, value)| (Some(id), value)),
            );
        }
        rows.into_iter()
            .map(|(id, value)| {
                // A value that cannot be read must not pass for the defaults.
                serde_json::from_str::<ScopeOverrides>(&value)
                    .map(|own| (id, own.formats))
                    .map_err(|error| {
                        AppError::Repository(format!("stored library rules are invalid: {error}"))
                    })
            })
            .collect::<AppResult<HashMap<_, _>>>()
            .map(StoredRules)
    }
}
