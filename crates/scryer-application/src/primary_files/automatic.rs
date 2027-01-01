use super::*;
use crate::LibraryPrimaryFileChange;
use scryer_domain::DomainEvent;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

pub const PRIMARY_TITLE_PROJECTION: crate::TitleListProjection = crate::TitleListProjection {
    include_external_ids: true,
    include_canonical_tags: false,
    row: crate::TitleRowProjection {
        monitored: false,
        root_folder_id: false,
        created_by: false,
        created_at: false,
        overview: false,
        background: false,
        sort_title: false,
        catalog_sort_key: false,
        slug: false,
        popularity: false,
        content_status: false,
        first_aired: false,
        network: false,
        studio: false,
        aliases: false,
        tagged_aliases: false,
        metadata_language: false,
        metadata_fetched_at: false,
        min_availability: false,
        digital_release_date: false,
        movie_release_dates: false,
        ..crate::TitleRowProjection::ALL
    },
};

pub const AUTOMATIC_PRIMARY_KEY: &str = "media.automatic_primary";

pub(crate) fn selection_unavailable(message: &str) -> AppError {
    AppError::temporary_unavailable_reason(
        crate::error_reasons::jobs::PRIMARY_SELECTION_UNAVAILABLE,
        message,
        None,
    )
}

/// Post-commit notifications. A removed file can no longer be looked up, so
/// its former coverage travels with the notification.
#[derive(Default)]
pub struct PrimaryChanges {
    pub files: Vec<String>,
    pub movies: Vec<String>,
    pub episodes: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ChangedId {
    File(String),
    Movie(String),
    Episode(String),
}

#[derive(Default)]
struct PendingChanges {
    ids: HashSet<ChangedId>,
    order: VecDeque<ChangedId>,
}

/// One entry per distinct pending id. FIFO keeps a busy file from starving
/// other scopes. Writers never wait for the worker to score a batch.
#[derive(Default)]
pub struct PrimaryNotifications {
    pending: Mutex<PendingChanges>,
    ready: Notify,
}

impl PrimaryNotifications {
    pub fn push(&self, changes: PrimaryChanges) {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let was_empty = pending.order.is_empty();
        for id in changes
            .files
            .into_iter()
            .map(ChangedId::File)
            .chain(changes.movies.into_iter().map(ChangedId::Movie))
            .chain(changes.episodes.into_iter().map(ChangedId::Episode))
        {
            if pending.ids.insert(id.clone()) {
                pending.order.push_back(id);
            }
        }
        if was_empty && !pending.order.is_empty() {
            self.ready.notify_one();
        }
    }

    pub fn try_batch(&self) -> Option<PrimaryChanges> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.order.is_empty() {
            return None;
        }
        let mut batch = PrimaryChanges::default();
        for _ in 0..50 {
            let Some(id) = pending.order.pop_front() else {
                break;
            };
            pending.ids.remove(&id);
            match id {
                ChangedId::File(id) => batch.files.push(id),
                ChangedId::Movie(id) => batch.movies.push(id),
                ChangedId::Episode(id) => batch.episodes.push(id),
            }
        }
        Some(batch)
    }

    pub async fn next_batch(&self) -> PrimaryChanges {
        loop {
            if let Some(batch) = self.try_batch() {
                return batch;
            }
            // notify_one retains a permit if a writer raced the empty check.
            self.ready.notified().await;
        }
    }
}

pub struct PrimaryBatch {
    pub titles: HashMap<String, Title>,
    pub episodes: HashMap<String, Vec<String>>,
    pub apply: bool,
    contexts: HashMap<(String, ProfileSlot), ResolvedScoringContext>,
}

pub struct PrimaryEdit {
    pub proposal: PrimaryProposal,
    pub change: LibraryPrimaryFileChange,
}

#[derive(Default)]
pub struct PrimarySelection {
    pub changes: Vec<LibraryPrimaryFileChange>,
    pub events: Vec<DomainEvent>,
}

impl PrimaryBatch {
    /// Run on the blocking pool, using the roles and preferences read in
    /// the store's transaction. An inactive slot has no scoring context.
    pub fn evaluate(
        &self,
        files: Vec<EpisodeScopedMediaFile>,
        runtimes: HashMap<String, i32>,
        manual: ManualPrimaries,
        protected: HashSet<String>,
    ) -> Vec<PrimaryEdit> {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let mut paths = HashMap::new();
        for file in files {
            let row = &file.media_file;
            paths.insert(row.id.clone(), row.file_path.clone());
            groups
                .entry((row.title_id.clone(), row.profile_slot.clone()))
                .or_default()
                .push(file);
        }
        let mut edits = Vec::new();
        for (key, files) in groups {
            let Some(context) = self.contexts.get(&key) else {
                continue;
            };
            let title = &self.titles[&key.0];
            let page = self
                .episodes
                .get(&key.0)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for proposal in preview(title, context, files, page, &runtimes, &manual, &protected) {
                let change = LibraryPrimaryFileChange {
                    title_id: title.id.clone(),
                    title_name: title.name.clone(),
                    episode_id: proposal.episode_id.clone(),
                    previous_path: proposal
                        .current_file_id
                        .as_ref()
                        .map(|id| paths[id].clone()),
                    selected_path: paths[&proposal.proposed_file_id].clone(),
                };
                edits.push(PrimaryEdit { proposal, change });
            }
        }
        edits
    }

    /// Create history only for changes that were written, never for a preview.
    pub fn event(&self, edit: &PrimaryEdit) -> NewDomainEvent {
        let PrimaryEdit { proposal, change } = edit;
        let title = &self.titles[&proposal.title_id];
        new_title_domain_event(
            DomainEventActor::system(),
            title,
            DomainEventPayload::PrimaryFileChanged(PrimaryFileChangedEventData {
                title: title_context_snapshot(title),
                previous_file_ids: proposal.current_file_id.iter().cloned().collect(),
                file_id: proposal.proposed_file_id.clone(),
                episode_ids: proposal.episode_id.iter().cloned().collect(),
                manual: false,
                automatic: true,
                previous_path: change.previous_path.clone(),
                selected_path: Some(change.selected_path.clone()),
            }),
        )
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub(crate) struct PrimaryPageCursor {
    titles_after: Option<(String, String)>,
    episodes_after: Option<(String, String)>,
}

impl AppUseCase {
    pub async fn automatic_primary_enabled(&self) -> AppResult<bool> {
        Ok(self
            .read_setting_bool_value(AUTOMATIC_PRIMARY_KEY, None)
            .await?
            .unwrap_or(true))
    }

    /// Internal entry point for the authorized library preview and job.
    /// Keep the title cursor fixed until every episode page has been scored.
    pub(crate) async fn library_primary_files_batch(
        &self,
        library_id: &str,
        after: Option<&PrimaryPageCursor>,
        apply: bool,
    ) -> AppResult<(Option<PrimaryPageCursor>, Vec<LibraryPrimaryFileChange>)> {
        let start = after.and_then(|cursor| cursor.titles_after.as_ref());
        let episode_after = after.and_then(|cursor| cursor.episodes_after.as_ref());
        let (next, mut titles) = self.primary_library_titles(library_id, start).await?;
        let disabled = self.disabled_facets().await?;
        titles.retain(|t| t.library_id == library_id && !disabled.contains(&t.facet));
        let ids = titles
            .iter()
            .filter(|t| t.facet != MediaFacet::Movie)
            .map(|t| t.id.clone())
            .collect::<Vec<_>>();
        let mut episodes = if ids.is_empty() {
            Vec::new()
        } else {
            self.services
                .library
                .media_files
                .primary_library_episodes(&ids, episode_after)
                .await?
        };
        let cursor = if episodes.len() > 200 {
            episodes.pop();
            Some(PrimaryPageCursor {
                titles_after: start.cloned(),
                episodes_after: episodes.last().cloned(),
            })
        } else {
            next.map(|key| PrimaryPageCursor {
                titles_after: Some(key),
                episodes_after: None,
            })
        };
        let mut page = HashMap::<String, Vec<String>>::new();
        for (title, episode) in episodes {
            page.entry(title).or_default().push(episode);
        }
        titles.retain(|t| {
            if t.facet == MediaFacet::Movie {
                episode_after.is_none()
            } else {
                page.contains_key(&t.id)
            }
        });
        Ok((cursor, self.select_primaries(titles, page, apply).await?))
    }

    async fn select_primaries(
        &self,
        mut titles: Vec<Title>,
        episodes: HashMap<String, Vec<String>>,
        apply: bool,
    ) -> AppResult<Vec<LibraryPrimaryFileChange>> {
        // Keep the same ownership boundary as a manual change. A move on
        // one title must not prevent selection on unrelated titles.
        let mut guards = Vec::new();
        if apply && !titles.is_empty() {
            let ids = titles.iter().map(|t| t.id.clone()).collect::<Vec<_>>();
            let admissions = self
                .acquire_location_title_mutations(
                    &crate::location::ownership_guard::AUTOMATIC_PRIMARY_ENTRY,
                    &ids,
                )
                .await;
            let mut admitted = Vec::with_capacity(titles.len());
            for (title, admission) in titles.into_iter().zip(admissions) {
                match admission {
                    Ok(guard) if !self.title_is_being_deleted(&title.id) => {
                        guards.push(guard);
                        admitted.push(title);
                    }
                    Ok(_) | Err(AppError::LocationOperationBusy(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            titles = admitted;
        }
        if titles.is_empty() {
            return Ok(Vec::new());
        }
        let contexts = self.primary_scoring_contexts(&titles).await?;
        if contexts.is_empty() {
            return Ok(Vec::new());
        }
        let batch = PrimaryBatch {
            titles: titles.into_iter().map(|t| (t.id.clone(), t)).collect(),
            episodes,
            contexts,
            apply,
        };
        let result = self
            .services
            .library
            .media_files
            .select_primary_files(batch)
            .await?;
        drop(guards);
        if !result.events.is_empty() {
            self.publish_stored_domain_events(&result.events).await;
        }
        Ok(result.changes)
    }

    #[cfg(feature = "test-support")]
    pub async fn process_primary_changes_for_test(&self, changes: PrimaryChanges) -> AppResult<()> {
        self.changed_primaries(changes).await
    }

    async fn changed_primaries(&self, changes: PrimaryChanges) -> AppResult<()> {
        if !self.automatic_primary_enabled().await? {
            return Ok(());
        }
        let scopes = self
            .services
            .library
            .media_files
            .changed_primary_scopes(changes)
            .await?;
        let mut page = HashMap::<String, Vec<String>>::new();
        for (title, episode) in scopes {
            page.entry(title).or_default().extend(episode);
        }
        if page.is_empty() {
            return Ok(());
        }
        let ids = page.keys().cloned().collect::<Vec<_>>();
        let titles = self
            .services
            .catalog
            .titles
            .get_by_ids_with_projection(&ids, PRIMARY_TITLE_PROJECTION)
            .await?;
        let disabled = self.disabled_facets().await?;
        let mut libraries = HashMap::<String, Vec<Title>>::new();
        for title in titles {
            if !disabled.contains(&title.facet)
                && (title.facet == MediaFacet::Movie || !page[&title.id].is_empty())
            {
                libraries
                    .entry(title.library_id.clone())
                    .or_default()
                    .push(title);
            }
        }
        for titles in libraries.into_values() {
            let episodes = titles
                .iter()
                .filter_map(|t| page.remove(&t.id).map(|e| (t.id.clone(), e)))
                .collect();
            self.select_primaries(titles, episodes, true).await?;
        }
        Ok(())
    }
}

/// Subscribe synchronously before the server accepts writes. No startup
/// inventory, interval, watermark or database writes while idle.
pub fn start_primary_worker(
    app: AppUseCase,
    shutdown: tokio_util::sync::CancellationToken,
) -> impl std::future::Future<Output = ()> + Send {
    let pending = Arc::new(PrimaryNotifications::default());
    app.services
        .library
        .media_files
        .watch_primary_changes(pending.clone());
    async move {
        loop {
            let batch = tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                batch = pending.next_batch() => batch,
            };
            if let Err(error) = app.changed_primaries(batch).await {
                tracing::warn!(%error, "automatic primary selection failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn burst_without_a_reader_is_deduplicated_and_drained_in_bounded_batches() {
        let pending = PrimaryNotifications::default();
        for i in 0..600 {
            pending.push(PrimaryChanges {
                files: vec![i.to_string(), i.to_string()],
                movies: vec!["same".into()],
                episodes: vec!["same".into()],
            });
        }
        let mut files = HashSet::new();
        let mut scopes = 0;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            for _ in 0..13 {
                let batch = pending.next_batch().await;
                let count = batch.files.len() + batch.movies.len() + batch.episodes.len();
                assert!((1..=50).contains(&count));
                scopes += batch.movies.len() + batch.episodes.len();
                for file in batch.files {
                    assert!(files.insert(file));
                }
            }
            assert_eq!(files.len(), 600);
            assert_eq!(scopes, 2);
            assert!(pending.try_batch().is_none());
            pending.push(PrimaryChanges {
                files: vec!["0".into()],
                ..Default::default()
            });
            assert_eq!(pending.next_batch().await.files, ["0"]);
        })
        .await
        .expect("all pending ids drain without a second wake");
    }
}
