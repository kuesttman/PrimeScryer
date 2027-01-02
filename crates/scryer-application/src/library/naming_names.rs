use std::{
    collections::{HashMap, HashSet},
    ops::{Deref, DerefMut},
    path::Path,
};

use chrono::Utc;
use scryer_domain::{
    LibraryPermission, MediaFacet, TaggedAlias, Title, User,
    title_naming::{has_only_latin_letters, shown_name, shown_sort_title},
    title_spelling::native_name_language,
};

use crate::{
    AppError, AppResult, AppUseCase, TitleNamingTarget,
    error_reasons::{catalog::TITLE_NOT_FOUND, library::*},
    stored_paths::stored_path_to_path_buf,
};

use super::{
    filename_parser::recorded_folder_title_name,
    rename::{sanitize_filesystem_component, title_rename_guard_key, trailing_title_year_hint},
};

const MAX_NAMING_NAME_BYTES: usize = 255;
const MAX_NAMING_BATCH: usize = 100;

pub(crate) const DEFAULT_NAMING_LANGUAGE_ORDER: [&str; 3] = ["portuguese", "english", "original"];

pub(crate) fn naming_language_order(values: &[String]) -> Option<[&str; 3]> {
    let [first, second, third] = values else {
        return None;
    };
    let order = [first.as_str(), second.as_str(), third.as_str()];
    DEFAULT_NAMING_LANGUAGE_ORDER
        .iter()
        .all(|language| order.contains(language))
        .then_some(order)
}

#[derive(Clone, Copy)]
struct NamingCandidate<'a> {
    name: &'a str,
    language: Option<&'a str>,
    source: &'a str,
}

fn naming_language(language: &str) -> Option<String> {
    if language.eq_ignore_ascii_case("x-jat") {
        return Some("jpn".into());
    }
    crate::normalize_detected_subtitle_language_code(language)
}

fn select_naming_name<'a>(
    order: [&str; 3],
    candidates: &[NamingCandidate<'a>],
    original_language: Option<&str>,
) -> Option<NamingCandidate<'a>> {
    let original_language = original_language.and_then(naming_language);
    candidates
        .iter()
        .filter_map(|candidate| {
            let name = validate_automatic_name(candidate.name)?;
            let priority = candidate
                .language
                .and_then(naming_language)
                .and_then(|language| {
                    order.iter().position(|choice| match *choice {
                        "portuguese" => language == "por",
                        "english" => language == "eng",
                        "original" => original_language.as_ref() == Some(&language),
                        _ => false,
                    })
                });
            // Candidates outside the configured order tie, so the first one
            // wins: the primary name, then aliases in metadata order.
            let key = priority.map_or((order.len(), 0), |priority| {
                let source_priority = match candidate.source {
                    "tmdb" => 0,
                    "imdb" => 1,
                    _ => 2,
                };
                (priority, source_priority)
            });
            Some((key, NamingCandidate { name, ..*candidate }))
        })
        .min_by_key(|(priority, _)| *priority)
        .map(|(_, candidate)| candidate)
}

pub(crate) fn automatic_name_from_metadata(
    update: &crate::TitleMetadataUpdate,
    primary_language: Option<&str>,
    primary_source: &str,
    order: [&str; 3],
) -> Option<(String, String)> {
    let mut candidates = Vec::with_capacity(update.tagged_aliases.len() + update.aliases.len() + 1);
    if let Some(name) = update.name.as_deref() {
        candidates.push(NamingCandidate {
            name,
            language: primary_language,
            source: primary_source,
        });
    }
    // SMG identifies the primary source, but its tagged aliases carry only
    // language. Keep their order without assigning them to either provider.
    candidates.extend(update.tagged_aliases.iter().map(|alias| NamingCandidate {
        name: &alias.name,
        language: Some(&alias.language),
        source: "",
    }));
    candidates.extend(update.aliases.iter().map(|name| NamingCandidate {
        name,
        language: None,
        source: "",
    }));
    let original = match &update.language {
        crate::MetadataFieldUpdate::Set(language) => Some(language.as_str()),
        _ => None,
    };
    let chosen = select_naming_name(order, &candidates, original)?;
    Some((
        chosen
            .language
            .and_then(naming_language)
            .unwrap_or_default(),
        chosen.name.to_owned(),
    ))
}

/// Whether the title lost its match and waits for the metadata of another
/// work, so its name may belong to the old one. A new title is pending
/// instead, and its name was chosen for the work being fetched.
fn awaits_rematched_metadata(title: &Title) -> bool {
    !title.awaits_automatic_naming()
        && title.metadata_fetched_at.is_none()
        && title.metadata_language.is_none()
}

impl crate::TitleMetadataUpdate {
    /// Stand in for the name a full hydration came without, which a provider
    /// leaves out when it knows none in Latin letters. A readable title keeps
    /// its name; any other goes through the choice of
    /// [`Self::settle_shown_name`]. Call it once the automatic naming
    /// candidate is known.
    pub(crate) fn fill_missing_name(&mut self, title: &Title) {
        if self
            .name
            .as_deref()
            .is_some_and(|name| !name.trim().is_empty())
        {
            return;
        }
        self.name = if awaits_rematched_metadata(title) {
            self.automatic_naming_candidate
                .as_ref()
                .map(|(_, name)| name.clone())
        } else {
            (!has_only_latin_letters(&title.name)).then(|| title.name.clone())
        };
    }

    /// Settle the names of this update against the title it is written to,
    /// before its other fields are applied: pin the automatic disk name and
    /// keep the shown name in Latin letters.
    ///
    /// A provider name in another script is shown only when no Latin name is
    /// known: the title's current one (which an operator may have written),
    /// its pinned disk name, or the provider's best alternative. A refused
    /// name stays as an alias, so releases and searches still find the title.
    pub fn settle_shown_name(&mut self, title: &mut Title) {
        let candidate = self.automatic_naming_candidate.take();
        let rematched = awaits_rematched_metadata(title);
        if let Some((language, name)) = &candidate {
            title.pin_automatic_naming(language, name);
        }

        if let Some(incoming) = self.name.take().filter(|name| !name.trim().is_empty()) {
            let own = (!rematched).then_some(&*title);
            let shown = shown_name(
                &incoming,
                [
                    own.map(|title| title.name.as_str()),
                    own.and_then(|title| title.chosen_name()),
                    candidate.as_ref().map(|(_, name)| name.as_str()),
                ],
            )
            .to_owned();
            if shown != incoming {
                self.keep_refused_name(title, incoming);
            }
            self.name = Some(shown);
        }

        let shown = self.name.as_deref().unwrap_or(&title.name);
        self.sort_title = shown_sort_title(shown, self.sort_title.take());
        title.sort_title = shown_sort_title(shown, title.sort_title.take());
    }

    fn keep_refused_name(&mut self, title: &Title, name: String) {
        // An empty list leaves the stored one in place, so the name is added
        // to whichever list the title ends up with.
        let aliases = if self.aliases.is_empty() {
            &title.aliases
        } else {
            &self.aliases
        };
        let tagged_aliases = if self.tagged_aliases.is_empty() {
            &title.tagged_aliases
        } else {
            &self.tagged_aliases
        };
        if aliases.contains(&name) || tagged_aliases.iter().any(|alias| alias.name == name) {
            return;
        }
        let original = match &self.language {
            crate::MetadataFieldUpdate::Set(language) => Some(language.as_str()),
            crate::MetadataFieldUpdate::Unchanged => title.language.as_deref(),
            crate::MetadataFieldUpdate::Clear => None,
        };
        if let Some(language) = native_name_language(&name, original) {
            let mut tagged_aliases = tagged_aliases.clone();
            tagged_aliases.push(TaggedAlias {
                name,
                language,
                country: None,
            });
            self.tagged_aliases = tagged_aliases;
        } else {
            let mut aliases = aliases.clone();
            aliases.push(name);
            self.aliases = aliases;
        }
    }
}

pub(crate) fn validate_automatic_name(value: &str) -> Option<&str> {
    let name = value.trim();
    (name.len() <= MAX_NAMING_NAME_BYTES
        && has_only_latin_letters(name)
        && !name.chars().any(char::is_control)
        && !sanitize_filesystem_component(trailing_title_year_hint(name).unwrap_or(name))
            .is_empty())
    .then_some(name)
}

fn latin_naming_refusal(reason: &'static str, message: &str) -> AppError {
    AppError::ManualReconciliationRefused {
        message: message.to_owned(),
        reason,
        facts: Vec::new(),
    }
}

/// Naming helpers can render catalog titles and titles with an operator choice.
pub(crate) trait NamingTitle: Sync {
    fn metadata(&self) -> &Title;

    fn chosen_name(&self) -> Option<&str> {
        self.metadata()
            .automatic_naming()
            .and_then(|(_, name)| (!name.is_empty()).then_some(name))
    }

    fn naming_name(&self) -> &str {
        self.chosen_name().unwrap_or(&self.metadata().name)
    }

    fn naming_language(&self) -> Option<&str> {
        self.metadata()
            .automatic_naming()
            .and_then(|(language, name)| {
                (!language.is_empty() && Some(name) == self.chosen_name()).then_some(language)
            })
            .or(self.metadata().metadata_language.as_deref())
    }

    fn optional_naming_text<'a>(&self, text: &'a str) -> &'a str {
        if self.metadata().automatic_naming().is_some() && !has_only_latin_letters(text) {
            ""
        } else {
            text
        }
    }

    fn require_latin_naming_name(&self) -> AppResult<()> {
        let title = self.metadata();
        if (title.awaits_automatic_naming() && self.chosen_name().is_none())
            || (title.automatic_naming().is_some() && !has_only_latin_letters(self.naming_name()))
        {
            return Err(latin_naming_refusal(
                RENAME_CHOSEN_NAME_INVALID,
                "No usable Latin-script title name. Set a name for folders and files to continue.",
            ));
        }
        Ok(())
    }

    fn require_latin_naming_path(&self, path: &Path) -> AppResult<()> {
        if self.metadata().automatic_naming().is_some()
            && !has_only_latin_letters(&path.to_string_lossy())
        {
            return Err(latin_naming_refusal(
                RENAME_NON_LATIN_PATH,
                "The generated folder or file name contains non-Latin letters. Check the naming template and its values.",
            ));
        }
        Ok(())
    }

    fn require_latin_destination(
        &self,
        base: &Path,
        destination: &Path,
        rename_file: bool,
    ) -> AppResult<()> {
        // The base folder and an explicitly preserved source filename are
        // outside the name being generated.
        if rename_file {
            if let Ok(relative) = destination.strip_prefix(base) {
                return self.require_latin_naming_path(relative);
            }
            if let Some(filename) = destination.file_name() {
                return self.require_latin_naming_path(Path::new(filename));
            }
        } else if let Some(relative_parent) = destination
            .parent()
            .and_then(|parent| parent.strip_prefix(base).ok())
        {
            return self.require_latin_naming_path(relative_parent);
        }
        Ok(())
    }
}

impl NamingTitle for Title {
    fn metadata(&self) -> &Title {
        self
    }
}

#[derive(Clone)]
pub(crate) struct TitleForNaming {
    pub(super) title: Title,
    pub(super) chosen_name: Option<String>,
}

pub(crate) fn intake_naming_title(title: &Title, chosen_name: Option<String>) -> TitleForNaming {
    TitleForNaming {
        title: title.clone(),
        chosen_name,
    }
}

impl NamingTitle for TitleForNaming {
    fn metadata(&self) -> &Title {
        &self.title
    }

    fn chosen_name(&self) -> Option<&str> {
        self.chosen_name
            .as_deref()
            .or_else(|| self.title.chosen_name())
    }
}

impl Deref for TitleForNaming {
    type Target = Title;

    fn deref(&self) -> &Title {
        &self.title
    }
}

impl DerefMut for TitleForNaming {
    fn deref_mut(&mut self) -> &mut Title {
        &mut self.title
    }
}

pub struct TitleNamingChoiceResult {
    pub title_id: String,
    pub chosen_name: Option<String>,
    pub reason_code: Option<&'static str>,
}

fn validate_chosen_name(value: &str) -> AppResult<&str> {
    let name = value.trim();
    if name.len() > MAX_NAMING_NAME_BYTES
        || value
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
        || sanitize_filesystem_component(trailing_title_year_hint(name).unwrap_or(name)).is_empty()
    {
        return Err(AppError::validation_refused(
            RENAME_CHOSEN_NAME_INVALID,
            "chosen name must contain 1 to 255 bytes, with no path separators or control characters, and render a non-empty name",
        ));
    }
    Ok(name)
}

fn chosen_name_from_folder(folder: Option<&str>) -> Option<String> {
    let path = stored_path_to_path_buf(folder?);
    let name = recorded_folder_title_name(path.file_name()?.to_str()?)?;
    validate_chosen_name(&name).ok().map(str::to_owned)
}

fn naming_target_changed() -> AppError {
    AppError::validation_refused(
        RENAME_NAMING_TARGET_CHANGED,
        "title or recorded folder changed before the chosen name could be saved",
    )
}

impl AppUseCase {
    pub async fn load_title_naming_names(
        &self,
        ids: &[String],
    ) -> AppResult<HashMap<String, String>> {
        self.services.catalog.titles.title_naming_names(ids).await
    }

    pub async fn set_title_naming_name(
        &self,
        actor: &User,
        title_id: &str,
        facet: MediaFacet,
        name: Option<&str>,
    ) -> AppResult<Option<String>> {
        let ids = [title_id.to_owned()];
        let mut targets = self.naming_targets(actor, &ids, &facet).await?;
        let _guard = self
            .runtime
            .jobs
            .interactive_operation_guards
            .try_acquire(&title_rename_guard_key(title_id))
            .await
            .ok_or_else(|| {
                AppError::validation_refused(
                    RENAME_ALREADY_RUNNING,
                    "a rename is already running for this title",
                )
            })?;
        let name = name
            .map(validate_chosen_name)
            .transpose()?
            .map(str::to_owned);
        let written = self
            .services
            .catalog
            .titles
            .write_title_naming_names(
                &[(targets.remove(0), name.clone())],
                &actor.id,
                Utc::now(),
                false,
            )
            .await?;
        if !written.contains(title_id) {
            return Err(naming_target_changed());
        }
        Ok(name)
    }

    pub async fn fix_title_naming_names_from_folders(
        &self,
        actor: &User,
        ids: &[String],
        facet: MediaFacet,
    ) -> AppResult<Vec<TitleNamingChoiceResult>> {
        if ids.len() > MAX_NAMING_BATCH {
            return Err(AppError::validation_refused(
                RENAME_NAMING_BATCH_TOO_LARGE,
                "at most 100 titles may be submitted in one naming request",
            ));
        }
        let targets = self.naming_targets(actor, ids, &facet).await?;
        let mut choices = Vec::new();
        let mut guards = Vec::new();
        let mut results = Vec::with_capacity(targets.len());
        for title in targets {
            let mut result = TitleNamingChoiceResult {
                title_id: title.id.clone(),
                chosen_name: None,
                reason_code: Some(RENAME_FOLDER_NAME_UNCLEAR),
            };
            if let Some(name) = chosen_name_from_folder(title.folder_path.as_deref()) {
                if let Some(guard) = self
                    .runtime
                    .jobs
                    .interactive_operation_guards
                    .try_acquire(&title_rename_guard_key(&title.id))
                    .await
                {
                    guards.push(guard);
                    result.chosen_name = Some(name.clone());
                    result.reason_code = None;
                    choices.push((title, Some(name)));
                } else {
                    result.reason_code = Some(RENAME_ALREADY_RUNNING);
                }
            }
            results.push(result);
        }
        if choices.is_empty() {
            return Ok(results);
        }
        let written = self
            .services
            .catalog
            .titles
            .write_title_naming_names(&choices, &actor.id, Utc::now(), true)
            .await?;
        for result in &mut results {
            if result.chosen_name.is_some() && !written.contains(&result.title_id) {
                result.chosen_name = None;
                result.reason_code = Some(RENAME_NAMING_TARGET_CHANGED);
            }
        }
        Ok(results)
    }

    async fn naming_targets(
        &self,
        actor: &User,
        ids: &[String],
        facet: &MediaFacet,
    ) -> AppResult<Vec<TitleNamingTarget>> {
        if ids.is_empty() {
            return Err(AppError::validation_refused(
                TITLE_REQUIRED,
                "at least one title is required",
            ));
        }
        let distinct = ids.iter().collect::<HashSet<&String>>();
        if distinct.len() != ids.len() {
            return Err(AppError::validation_refused(
                TITLE_ID_RENAME_REQUEST_DUPLICATED,
                "duplicate title id in naming request",
            ));
        }
        let mut loaded = self
            .services
            .catalog
            .titles
            .title_naming_targets(ids)
            .await?
            .into_iter()
            .map(|title| (title.id.clone(), title))
            .collect::<HashMap<String, TitleNamingTarget>>();
        let permissions = self.library_permission_context(actor, None).await?;
        let mut targets = Vec::with_capacity(ids.len());
        for id in ids {
            let title = loaded.remove(id).ok_or_else(|| {
                AppError::not_found_reason(TITLE_NOT_FOUND, format!("title {id}"))
            })?;
            if !permissions.allows(&title.library_id, LibraryPermission::ManageTitles) {
                return Err(AppError::unauthorized_reason(
                    crate::error_reasons::authorization::LIBRARY_ACCESS_DENIED,
                    "You do not have access to this library",
                ));
            }
            if &title.facet != facet {
                return Err(AppError::validation_refused(
                    REQUESTED_FACET_DOES_NOT_MATCH_TITLE_FACET,
                    "requested facet does not match title facet",
                ));
            }
            targets.push(title);
        }
        if !self.resolve_rename_enabled(facet).await? {
            return Err(AppError::validation_refused(
                RENAMER_DISABLED,
                "renamer_disabled",
            ));
        }
        Ok(targets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scryer_domain::title_naming::AutomaticNaming;

    #[test]
    fn automatic_naming_falls_back_to_latin_primary_in_any_language() {
        let update = crate::TitleMetadataUpdate {
            name: Some("Die Reise".into()),
            language: crate::MetadataFieldUpdate::Set("eng".into()),
            ..Default::default()
        };
        for (language, expected_language) in [(Some("deu"), "deu"), (None, "")] {
            assert_eq!(
                automatic_name_from_metadata(
                    &update,
                    language,
                    "tmdb",
                    DEFAULT_NAMING_LANGUAGE_ORDER,
                ),
                Some((expected_language.into(), "Die Reise".into())),
            );
        }
    }

    #[test]
    fn automatic_naming_uses_first_latin_alias_when_primary_is_unusable() {
        let mut update = crate::TitleMetadataUpdate {
            name: Some("灯の旅".into()),
            language: crate::MetadataFieldUpdate::Set("jpn".into()),
            tagged_aliases: [
                ("灯の旅", "jpn"),
                ("Die Reise", "deu"),
                ("Le voyage", "fra"),
            ]
            .map(|(name, language)| scryer_domain::TaggedAlias {
                name: name.into(),
                language: language.into(),
                country: None,
            })
            .into(),
            aliases: vec!["Lichtreise".into()],
            ..Default::default()
        };
        let select = |update: &crate::TitleMetadataUpdate| {
            automatic_name_from_metadata(update, Some("jpn"), "tmdb", DEFAULT_NAMING_LANGUAGE_ORDER)
        };
        assert_eq!(select(&update), Some(("deu".into(), "Die Reise".into())));
        update.tagged_aliases.truncate(1);
        assert_eq!(select(&update), Some(("".into(), "Lichtreise".into())));
        update.aliases.clear();
        assert_eq!(select(&update), None);
    }

    fn named_title(name: &str, naming: Option<AutomaticNaming>) -> Title {
        Title {
            id: "title-1".to_string(),
            library_id: scryer_domain::default_library_id_for_facet(&MediaFacet::Anime),
            name: name.to_owned(),
            facet: MediaFacet::Anime,
            monitored: true,
            tags: vec![],
            external_ids: vec![],
            root_folder_id: String::new(),
            created_by: None,
            created_at: Utc::now(),
            year: None,
            overview: None,
            poster_url: None,
            poster_source_url: None,
            background_url: None,
            background_source_url: None,
            sort_title: None,
            catalog_sort_key: String::new(),
            slug: None,
            imdb_id: None,
            runtime_minutes: None,
            popularity: None,
            canonical_tags: vec![],
            content_status: None,
            language: None,
            first_aired: None,
            network: None,
            studio: None,
            country: None,
            aliases: vec![],
            tagged_aliases: vec![],
            metadata_language: Some("por".into()),
            metadata_fetched_at: None,
            min_availability: None,
            digital_release_date: None,
            automatic_naming: naming,
            movie_release_dates: None,
            folder_path: None,
        }
    }

    fn pinned(name: &str) -> Option<AutomaticNaming> {
        Some(AutomaticNaming::Pinned {
            language: "eng".into(),
            name: name.into(),
        })
    }

    fn settled(
        title: &mut Title,
        name: &str,
        candidate: Option<&str>,
    ) -> crate::TitleMetadataUpdate {
        let mut update = crate::TitleMetadataUpdate {
            name: Some(name.into()),
            automatic_naming_candidate: candidate.map(|name| ("por".into(), name.into())),
            ..Default::default()
        };
        update.settle_shown_name(title);
        update
    }

    #[test]
    fn shown_name_order_is_current_then_pinned_then_provider_candidate() {
        for (current, naming, incoming, candidate, expected) in [
            (
                "Nome Corrigido",
                pinned("Disk Name"),
                "灯の旅",
                Some("Viagem"),
                "Nome Corrigido",
            ),
            (
                "灯の旅",
                pinned("Disk Name"),
                "灯の旅",
                Some("Viagem"),
                "Disk Name",
            ),
            ("灯の旅", None, "灯の旅", Some("Viagem"), "Viagem"),
            ("灯の旅", None, "Огни гавани", None, "Огни гавани"),
            (
                "Nome Corrigido",
                None,
                "New Provider Name",
                None,
                "New Provider Name",
            ),
        ] {
            let mut title = named_title(current, naming.clone());
            let update = settled(&mut title, incoming, candidate);
            assert_eq!(
                update.name.as_deref(),
                Some(expected),
                "{current} / {incoming}"
            );
            assert_eq!(title.automatic_naming, naming, "the disk name never moves");
        }
    }

    #[test]
    fn a_pending_title_pins_and_shows_the_provider_candidate() {
        let mut title = named_title("灯の旅", Some(AutomaticNaming::Pending));
        let update = settled(&mut title, "灯の旅", Some("Viagem"));
        assert_eq!(update.name.as_deref(), Some("Viagem"));
        assert_eq!(title.automatic_naming(), Some(("por", "Viagem")));
    }

    #[test]
    fn a_rematched_title_takes_the_name_of_its_new_work() {
        for (candidate, expected) in [(Some("Viagem"), "Viagem"), (None, "灯の旅")] {
            let mut title = named_title("Old Work", pinned("Old Work"));
            title.metadata_language = None;
            let update = settled(&mut title, "灯の旅", candidate);
            assert_eq!(update.name.as_deref(), Some(expected));
        }
        // A new title was named for the work being fetched.
        let mut title = named_title("New Work", Some(AutomaticNaming::Pending));
        title.metadata_language = None;
        let update = settled(&mut title, "灯の旅", Some("Viagem"));
        assert_eq!(update.name.as_deref(), Some("New Work"));
    }

    #[test]
    fn a_refused_name_joins_the_aliases_once() {
        let tagged = |name: &str, language: &str| TaggedAlias {
            name: name.into(),
            language: language.into(),
            country: None,
        };
        // The stored lists are kept when the provider sends none.
        let mut title = named_title("Viagem", None);
        title.language = Some("jpn".into());
        title.tagged_aliases = vec![tagged("Light Trip", "eng")];
        let update = settled(&mut title, "灯の旅", None);
        assert_eq!(
            update.tagged_aliases,
            [tagged("Light Trip", "eng"), tagged("灯の旅", "jpn")]
        );
        assert!(update.aliases.is_empty());

        title.tagged_aliases = update.tagged_aliases;
        assert!(
            settled(&mut title, "灯の旅", None)
                .tagged_aliases
                .is_empty()
        );

        // A script the original language does not write gets no language tag.
        let mut title = named_title("Viagem", None);
        title.language = Some("eng".into());
        title.aliases = vec!["Light Trip".into()];
        let update = settled(&mut title, "Огни гавани", None);
        assert_eq!(update.aliases, ["Light Trip", "Огни гавани"]);
        assert!(update.tagged_aliases.is_empty());
    }

    #[test]
    fn a_hydration_without_a_name_replaces_only_an_unreadable_one() {
        for (current, naming, candidate, expected) in [
            ("Nome Corrigido", None, Some("Viagem"), "Nome Corrigido"),
            ("灯の旅", pinned("Disk Name"), None, "Disk Name"),
            ("灯の旅", None, Some("Viagem"), "Viagem"),
            ("灯の旅", None, None, "灯の旅"),
        ] {
            let mut title = named_title(current, naming);
            let mut update = crate::TitleMetadataUpdate {
                automatic_naming_candidate: candidate.map(|name| ("por".into(), name.into())),
                ..Default::default()
            };
            update.fill_missing_name(&title);
            update.settle_shown_name(&mut title);
            assert_eq!(
                update.name.as_deref().unwrap_or(&title.name),
                expected,
                "{current}"
            );
        }

        // A rematched title is named after its new work, not the old one.
        let mut title = named_title("Old Work", pinned("Old Work"));
        title.metadata_language = None;
        let mut update = crate::TitleMetadataUpdate {
            automatic_naming_candidate: Some(("por".into(), "Viagem".into())),
            ..Default::default()
        };
        update.fill_missing_name(&title);
        update.settle_shown_name(&mut title);
        assert_eq!(update.name.as_deref(), Some("Viagem"));
        assert!(update.aliases.is_empty() && update.tagged_aliases.is_empty());
    }

    #[test]
    fn a_partial_update_leaves_the_name_alone() {
        let mut title = named_title("灯の旅", pinned("Disk Name"));
        let mut update = crate::TitleMetadataUpdate::default();
        update.settle_shown_name(&mut title);
        assert_eq!(update.name, None);
        assert_eq!(title.name, "灯の旅");
    }

    #[test]
    fn selects_latin_names_in_language_and_provider_order() {
        let candidates = [
            ("Luz IMDb", "pt-BR", "imdb"),
            ("Luz TMDB", "por", "tmdb"),
            ("Light IMDb", "en-US", "imdb"),
            ("Light TMDB", "eng", "tmdb"),
            ("灯の旅", "ja", ""),
            ("Akari no Tabi", "ja-Latn", ""),
        ]
        .map(|(name, language, source)| NamingCandidate {
            name,
            language: Some(language),
            source,
        });
        for (available, expected) in [
            (&candidates[..], Some("Luz TMDB")),
            (&candidates[2..], Some("Light TMDB")),
            (&candidates[4..], Some("Akari no Tabi")),
            (&candidates[..1], Some("Luz IMDb")),
            (&candidates[2..3], Some("Light IMDb")),
            (&candidates[4..5], None),
        ] {
            assert_eq!(
                select_naming_name(DEFAULT_NAMING_LANGUAGE_ORDER, available, Some("jpn"))
                    .map(|candidate| candidate.name),
                expected,
            );
        }
        assert_eq!(
            select_naming_name(
                ["original", "english", "portuguese"],
                &candidates,
                Some("ja"),
            )
            .map(|candidate| candidate.name),
            Some("Akari no Tabi"),
        );
    }

    #[test]
    fn validates_title_naming_names() {
        let oversized = "é".repeat(128);
        for invalid in [
            "", "  ", ".", " . . ", "a/b", "a\\b", "a\0b", " name\n", "???", ":", ": (2020)",
            &oversized,
        ] {
            assert_eq!(
                validate_chosen_name(invalid)
                    .unwrap_err()
                    .validation_reason(),
                Some(RENAME_CHOSEN_NAME_INVALID),
                "{invalid:?}",
            );
        }
        assert_eq!(
            validate_chosen_name("  O Nome: Parte II  ").unwrap(),
            "O Nome: Parte II"
        );
        assert!(validate_chosen_name(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn reads_title_naming_names_from_folder_spelling() {
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show (2024) [tvdbid=1234]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show (2024) [tt12345 391]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/The A.B Show [anidb-1234]")).as_deref(),
            Some("The A.B Show"),
        );
        assert_eq!(
            chosen_name_from_folder(Some("/library/1917")).as_deref(),
            Some("1917"),
        );
        for folder in [
            "/library/[tvdbid=1234]",
            "/library/(2024)",
            "/library/___",
            "/library/Synthetic Show (2024) 93077",
            "/library/Name (2020) [1080p]",
            "/library/Synthetic Show [ 2024 ] 93077 (2025)",
        ] {
            assert!(chosen_name_from_folder(Some(folder)).is_none(), "{folder}");
        }
    }
}
