mod case_only;
pub(super) use case_only::intermediate_name;

use super::*;
use crate::file_journal::{
    FileJournalCloseError, FileMoveBatch, FileMoveIntent, FileMoveOutcome, FileMoveState,
    RecoveryDecision, decide_recovery, refusal,
};

pub(super) struct RenameJournal {
    pub intents: Vec<Option<(String, FileMoveIntent)>>,
    pub batches: HashMap<String, FileMoveBatch>,
    pub folders_failed: HashSet<String>,
    pub moved_titles: HashSet<String>,
    pub refused: HashMap<String, String>,
    pub unowned: HashSet<usize>,
    admitted: HashSet<String>,
}

impl RenameJournal {
    pub(super) fn stage_by_title(&self, plan: &RenamePlan, stage: Vec<usize>) -> Vec<Vec<usize>> {
        let primary = stage
            .iter()
            .filter_map(|&index| {
                let (title, _) = self.intents[index].as_ref()?;
                plan.items[index]
                    .companion_of
                    .is_none()
                    .then_some((plan.items[index].current_path.as_str(), title.as_str()))
            })
            .collect::<HashMap<_, _>>();
        let mut by_title = HashMap::new();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        for index in stage {
            let title = self.intents[index]
                .as_ref()
                .map(|(title, _)| title.as_str())
                .or_else(|| {
                    primary
                        .get(plan.items[index].companion_of.as_deref()?)
                        .copied()
                });
            let position = *by_title.entry(title).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[position].push(index);
        }
        groups
    }
}

pub(super) struct JournalApplication<'a> {
    app: &'a AppUseCase,
    _gate: tokio::sync::MutexGuard<'a, ()>,
    pub(super) touched: bool,
}

impl<'a> JournalApplication<'a> {
    pub(super) async fn lock(app: &'a AppUseCase) -> Self {
        Self {
            app,
            _gate: app.runtime.library.file_journal_gate.lock().await,
            touched: false,
        }
    }
}

impl Drop for JournalApplication<'_> {
    fn drop(&mut self) {
        if self.touched {
            self.app.spawn_file_move_reconciliation();
        }
    }
}

struct RecoveryRoots {
    roots: Vec<PathBuf>,
    verdicts: HashMap<PathBuf, bool>,
}

impl RecoveryRoots {
    async fn load(app: &AppUseCase) -> AppResult<Self> {
        Ok(Self {
            roots: app
                .all_library_root_folders()
                .await?
                .into_iter()
                .map(|root| stored_path_to_path_buf(&root.path))
                .collect(),
            verdicts: HashMap::new(),
        })
    }

    async fn available(&mut self, path: &str) -> bool {
        use crate::library::workflow::{LibraryRootState, library_root_state};
        let Ok(root) =
            crate::fs_safety::containing_root_for_path(&stored_path_to_path_buf(path), &self.roots)
        else {
            return false;
        };
        if let Some(available) = self.verdicts.get(&root) {
            return *available;
        }
        let available = matches!(
            library_root_state(&root).await,
            Ok(LibraryRootState::Populated)
        );
        self.verdicts.insert(root, available);
        available
    }

    /// Close what the readings show absent, now that the roots they were
    /// taken under are read again: a mount that went away in between reads
    /// as absence too. What is not proven stays open.
    async fn settle_absent(&mut self, disk: &Disk, outcomes: &mut [FileMoveOutcome]) {
        self.verdicts.clear();
        let mut staged = HashMap::new();
        for outcome in outcomes.iter_mut().filter(|outcome| {
            outcome.state == FileMoveState::Open
                && outcome.reason_code.as_deref() == Some(refusal::BOTH_PATHS_MISSING)
        }) {
            let intent = &outcome.intent;
            let doubt = if !self.available(&intent.source_path).await
                || !self.available(&intent.destination_path).await
            {
                Some(refusal::ROOT_UNAVAILABLE)
            } else if intent.intermediate_path.is_some() {
                None
            } else {
                let destination = stored_path_to_path_buf(&intent.destination_path);
                let folder = destination.parent().unwrap_or(Path::new(".")).to_owned();
                match staged.get(&folder) {
                    Some(doubt) => *doubt,
                    None => {
                        let doubt = staged_file_doubt(disk, &folder).await;
                        staged.insert(folder, doubt);
                        doubt
                    }
                }
            };
            match doubt {
                Some(doubt) => outcome.reason_code = Some(doubt.into()),
                None => outcome.state = FileMoveState::Failed,
            }
        }
    }
}

/// Where the filesystem has no exclusive rename, a move first takes a hidden
/// name in the destination folder, and an interruption can leave the only
/// copy there. The journal does not know that name, so any such file there
/// keeps the operation open.
async fn staged_file_doubt(disk: &Disk, folder: &Path) -> Option<&'static str> {
    let staged = disk
        .entries(folder, |entry| {
            entry
                .name()
                .to_str()
                .is_some_and(|name| name.starts_with(".scryer-") && name.ends_with(".partial"))
        })
        .await;
    match staged {
        Ok(found) => (!found.is_empty()).then_some(refusal::STAGED_FILE_FOUND),
        Err(_) if disk.uncached(folder).await.exists() == Some(false) => None,
        Err(_) => Some(refusal::LISTING_UNAVAILABLE),
    }
}

impl AppUseCase {
    pub(super) async fn open_rename_journal(
        &self,
        actor: &User,
        plan: &RenamePlan,
        stages: &[Vec<usize>],
        owners: Option<&RenameItemTitleIds>,
    ) -> AppResult<Option<RenameJournal>> {
        let repository = &self.services.library.media_files;
        if !repository.supports_file_journal() {
            return Ok(None);
        }
        let mut journal = RenameJournal {
            intents: vec![None; plan.items.len()],
            batches: HashMap::new(),
            folders_failed: HashSet::new(),
            moved_titles: HashSet::new(),
            refused: HashMap::new(),
            unowned: HashSet::new(),
            admitted: HashSet::new(),
        };
        let mut primary = HashMap::<&str, (String, String)>::new();
        let mut sequence = 0;
        let folders = plan
            .title_folders
            .iter()
            .map(|folder| (folder.title_id.as_str(), folder.folder_path.as_str()))
            .collect::<HashMap<_, _>>();
        let created_at = self.runtime.environment.now();
        for (stage, indexes) in stages.iter().enumerate() {
            for index in indexes
                .iter()
                .filter(|&&index| plan.items[index].companion_of.is_none())
                .chain(
                    indexes
                        .iter()
                        .filter(|&&index| plan.items[index].companion_of.is_some()),
                )
            {
                let item = &plan.items[*index];
                if item.write_action != RenameWriteAction::Move {
                    continue;
                }
                let destination_path = item.proposed_path.clone().ok_or_else(|| {
                    AppError::Repository("rename destination missing from journal plan".into())
                })?;
                let id = scryer_domain::Id::new().0;
                let (title_id, primary_operation_id) = if let Some(parent) = &item.companion_of {
                    let Some((title_id, operation_id)) = primary.get(parent.as_str()) else {
                        journal.unowned.insert(*index);
                        continue;
                    };
                    (title_id.clone(), Some(operation_id.clone()))
                } else {
                    let Some(title_id) = (match owners {
                        Some(owners) => owners
                            .title_id(item.media_file_id.as_deref(), item.collection_id.as_deref())
                            .map(str::to_owned),
                        None => {
                            self.rename_item_title_id(&rename_apply_probe_for_item(item), None)
                                .await
                        }
                    })
                    .or_else(|| plan.title_id.clone()) else {
                        journal.unowned.insert(*index);
                        continue;
                    };
                    primary.insert(item.current_path.as_str(), (title_id.clone(), id.clone()));
                    (title_id, None)
                };
                let batch =
                    journal
                        .batches
                        .entry(title_id.clone())
                        .or_insert_with(|| FileMoveBatch {
                            id: scryer_domain::Id::new().0,
                            title_id: title_id.clone(),
                            actor_user_id: Some(actor.id.clone()),
                            created_at,
                            had_moves: false,
                            destination_folder: folders
                                .get(title_id.as_str())
                                .map(|path| (*path).to_owned()),
                            operations: Vec::new(),
                        });
                let intent = FileMoveIntent {
                    id,
                    sequence,
                    stage: stage as i64,
                    file_id: item.media_file_id.clone(),
                    collection_id: item.collection_id.clone(),
                    primary_operation_id,
                    source_path: item.current_path.clone(),
                    intermediate_path: case_only::candidate(&item.current_path, &destination_path),
                    previous_reason: None,
                    destination_path,
                    size_bytes: item
                        .source_size_bytes
                        .and_then(|size| i64::try_from(size).ok()),
                };
                sequence += 1;
                batch.operations.push(intent.clone());
                journal.intents[*index] = Some((title_id, intent));
            }
        }
        Ok(Some(journal))
    }

    pub(super) async fn admit_rename_title(&self, journal: &mut RenameJournal, index: usize) {
        let Some((title_id, _)) = &journal.intents[index] else {
            return;
        };
        if !journal.admitted.insert(title_id.clone()) {
            return;
        }
        let repo = &self.services.library.media_files;
        let batch = &journal.batches[title_id];
        let mut result = {
            let holds = &self.runtime.library.rename_holds;
            let _admission = holds.admission.lock().await;
            if holds.contains(title_id) {
                Err(AppError::validation_refused(
                    refusal::TITLE_FILES_IN_REMOVAL,
                    "This title's files are being removed. Preview the rename again.",
                ))
            } else {
                repo.open_file_move_batch(batch).await
            }
        };
        if result
            .as_ref()
            .is_err_and(|error| error.reason() == Some(refusal::TITLE_HAS_OPEN_MOVES))
            && let Ok(Some(previous)) = repo.open_file_move_batch_for_title(title_id).await
            && let Ok(mut roots) = RecoveryRoots::load(self).await
            && self
                .recover_rename_batch(&previous, &mut roots)
                .await
                .is_ok()
            && matches!(repo.has_open_file_move_batch(title_id).await, Ok(false))
        {
            // Recovery can have changed the catalog paths underneath this
            // preview. Admission has not written any intent for it.
            result = Err(AppError::validation_refused(
                crate::error_reasons::library::RENAME_STALE_PLAN,
                "The prior rename was reconciled. Preview this title again.",
            ));
        }
        if let Err(error) = result {
            let reason = error.reason().unwrap_or(refusal::INTENT_REFUSED);
            warn!(%error, %title_id, "file journal did not admit title rename");
            journal.refused.insert(title_id.clone(), reason.to_owned());
        }
    }

    async fn recover_rename_batch(
        &self,
        batch: &FileMoveBatch,
        roots: &mut RecoveryRoots,
    ) -> AppResult<bool> {
        let repository = &self.services.library.media_files;
        let disk = Disk::process();
        let mut previous_moves = batch.had_moves;
        let mut reads = HashMap::new();
        let mut not_moved_sources = if batch.operations.last().is_some_and(|op| op.stage > 0) {
            repository.not_moved_file_move_sources(&batch.id).await?
        } else {
            HashMap::new()
        };
        let mut listings = case_only::CaseListings::read(&disk, batch).await;
        for level in batch.operations.chunk_by(|a, b| a.stage == b.stage) {
            let mut outcomes = Vec::with_capacity(level.len());
            for intent in level {
                let (state, reason) = if !roots.available(&intent.source_path).await
                    || !roots.available(&intent.destination_path).await
                {
                    (FileMoveState::Open, Some(refusal::ROOT_UNAVAILABLE))
                } else if let Some(staged) = &intent.intermediate_path {
                    listings.settle(&disk, intent, staged).await
                } else {
                    for path in [&intent.source_path, &intent.destination_path] {
                        if !reads.contains_key(path) {
                            reads.insert(path, disk.uncached(stored_path_to_path_buf(path)).await);
                        }
                    }
                    let source = reads[&intent.source_path];
                    let destination = reads[&intent.destination_path];
                    let held_by_predecessor = not_moved_sources
                        .get(&intent.destination_path)
                        .is_some_and(|stage| *stage < intent.stage);
                    let decision =
                        match (held_by_predecessor, source.exists(), destination.exists()) {
                            (true, Some(true), Some(true))
                                if !source.is(EntryKind::Directory)
                                    && !destination.is(EntryKind::Directory) =>
                            {
                                RecoveryDecision::NotMoved
                            }
                            // The file at the predecessor's source cannot prove this
                            // move when this operation's own source is missing.
                            (true, Some(false), Some(true)) => {
                                RecoveryDecision::Ambiguous(refusal::PROOF_UNAVAILABLE)
                            }
                            _ => decide_recovery(
                                source,
                                destination,
                                intent.size_bytes.and_then(|size| u64::try_from(size).ok()),
                                intent.primary_operation_id.is_some(),
                            ),
                        };
                    match decision {
                        RecoveryDecision::Moved { reason } => (FileMoveState::Done, reason),
                        RecoveryDecision::NotMoved => {
                            (FileMoveState::Failed, Some(refusal::NOT_MOVED))
                        }
                        RecoveryDecision::Ambiguous(reason) => (FileMoveState::Open, Some(reason)),
                    }
                };
                outcomes.push(FileMoveOutcome {
                    intent: intent.clone(),
                    state,
                    reason_code: reason.map(str::to_owned),
                });
            }
            if outcomes
                .iter()
                .any(|outcome| outcome.reason_code.as_deref() == Some(refusal::BOTH_PATHS_MISSING))
            {
                roots.settle_absent(&disk, &mut outcomes).await;
            }
            let pending = outcomes
                .iter()
                .any(|outcome| outcome.state == FileMoveState::Open);
            outcomes.retain(|outcome| {
                outcome.state != FileMoveState::Open
                    || outcome.reason_code != outcome.intent.previous_reason
            });
            if outcomes.is_empty() {
                return Ok(pending);
            }
            let folder = if pending {
                None
            } else {
                self.journal_folder_write(batch, &mut outcomes, previous_moves)
                    .await?
                    .0
            };
            previous_moves |= outcomes
                .iter()
                .any(|outcome| outcome.state == FileMoveState::Done);
            if let Err(error) = repository
                .close_file_move_level(batch, &outcomes, folder, self.runtime.environment.now())
                .await
            {
                let error = match error {
                    FileJournalCloseError::BeforeCommit(error)
                    | FileJournalCloseError::CommitUnknown(error) => error,
                };
                if error.reason() != Some(refusal::CATALOG_CONFLICT) {
                    return Err(error);
                }
                for outcome in &mut outcomes {
                    outcome.state = FileMoveState::Open;
                    outcome.reason_code = Some(refusal::CATALOG_CONFLICT.into());
                }
                repository
                    .close_file_move_level(batch, &outcomes, None, self.runtime.environment.now())
                    .await
                    .map_err(|error| match error {
                        FileJournalCloseError::BeforeCommit(error)
                        | FileJournalCloseError::CommitUnknown(error) => error,
                    })?;
                return Ok(false);
            }
            if pending {
                return Ok(pending);
            }
            for outcome in outcomes {
                if outcome.state == FileMoveState::Failed
                    && outcome.reason_code.as_deref() == Some(refusal::NOT_MOVED)
                {
                    not_moved_sources.insert(outcome.intent.source_path, outcome.intent.stage);
                }
            }
        }
        Ok(false)
    }

    pub async fn recover_interrupted_renames(&self) -> AppResult<()> {
        let _gate = self.runtime.library.file_journal_gate.lock().await;
        let result = self.reconcile_file_move_pass(false).await;
        if !matches!(result, Ok(false)) {
            self.spawn_file_move_reconciliation();
        }
        result.map(|_| ())
    }

    async fn reconcile_file_move_pass(&self, automatic: bool) -> AppResult<bool> {
        let repository = &self.services.library.media_files;
        let mut after = String::new();
        let mut roots = None;
        let mut retry = false;
        while let Some(batch) = repository.next_open_file_move_batch(&after, false).await? {
            after.clone_from(&batch.id);
            if automatic
                && batch
                    .operations
                    .iter()
                    .any(|op| op.previous_reason.as_deref() == Some(refusal::CATALOG_CONFLICT))
            {
                continue;
            }
            if roots.is_none() {
                roots = Some(RecoveryRoots::load(self).await?);
            }
            match self
                .recover_rename_batch(&batch, roots.as_mut().expect("roots loaded"))
                .await
            {
                Ok(again) => retry |= again,
                Err(error) => {
                    retry = true;
                    warn!(%error, batch_id = %batch.id, "file journal could not reconcile this batch");
                }
            }
        }
        Ok(retry)
    }
}

impl AppUseCase {
    pub(super) async fn close_rename_journal_level(
        &self,
        journal: &mut RenameJournal,
        stage: &[usize],
        slots: &mut [Option<RenameApplyItemResult>],
    ) {
        let repository = &self.services.library.media_files;
        let mut groups = BTreeMap::<&str, Vec<(usize, FileMoveOutcome)>>::new();
        for &index in stage {
            let Some((title, intent)) = &journal.intents[index] else {
                continue;
            };
            if journal.refused.contains_key(title) {
                continue;
            }
            let Some(result) = &slots[index] else {
                continue;
            };
            let applied = result.status == RenameApplyStatus::Applied;
            groups.entry(title).or_default().push((
                index,
                FileMoveOutcome {
                    intent: intent.clone(),
                    state: if applied {
                        FileMoveState::Done
                    } else if matches!(
                        result.reason_code.as_str(),
                        refusal::INTERMEDIATE_LEFT
                            | refusal::DISK_OUTCOME_UNKNOWN
                            | refusal::SOURCE_UNREADABLE
                    ) {
                        FileMoveState::Open
                    } else {
                        FileMoveState::Failed
                    },
                    reason_code: if !applied {
                        Some(result.reason_code.clone())
                    } else if intent.primary_operation_id.is_some() && intent.size_bytes.is_none() {
                        Some(refusal::PROOF_UNAVAILABLE.into())
                    } else {
                        None
                    },
                },
            ));
        }
        for (title_id, mut group) in groups {
            self.keep_unproven_absences_open(&mut group).await;
            let batch = &journal.batches[title_id];
            let mut outcomes = group
                .iter()
                .map(|(_, outcome)| outcome.clone())
                .collect::<Vec<_>>();
            let moved = outcomes
                .iter()
                .any(|outcome| outcome.state == FileMoveState::Done);
            let outcome = match self
                .journal_folder_write(
                    batch,
                    &mut outcomes,
                    journal.moved_titles.contains(title_id),
                )
                .await
            {
                Ok((folder, folder_failed)) => {
                    if folder_failed {
                        journal.folders_failed.insert(title_id.to_owned());
                    }
                    repository
                        .close_file_move_level(
                            batch,
                            &outcomes,
                            folder,
                            self.runtime.environment.now(),
                        )
                        .await
                }
                Err(error) => Err(FileJournalCloseError::BeforeCommit(error)),
            };
            let (error, known_rollback, reason) = match outcome {
                Ok(folder_refused) => {
                    if folder_refused {
                        journal.folders_failed.insert(title_id.to_owned());
                    }
                    if moved {
                        journal.moved_titles.insert(title_id.to_owned());
                    }
                    if let Some(open) = outcomes
                        .iter()
                        .find(|outcome| outcome.state == FileMoveState::Open)
                    {
                        let reason = open.reason_code.as_deref();
                        journal.refused.insert(
                            title_id.to_owned(),
                            reason.unwrap_or(refusal::DISK_OUTCOME_UNKNOWN).into(),
                        );
                        self.spawn_file_move_reconciliation();
                    }
                    continue;
                }
                Err(FileJournalCloseError::BeforeCommit(error)) => {
                    let reason = error.reason().unwrap_or(refusal::CLOSE_FAILED);
                    (error, reason != refusal::FOLDER_RETRY, reason)
                }
                Err(FileJournalCloseError::CommitUnknown(error)) => {
                    (error, false, refusal::COMMIT_UNKNOWN)
                }
            };
            if !known_rollback {
                for (index, _) in &group {
                    let result = slots[*index].as_mut().expect("journaled result");
                    if result.status == RenameApplyStatus::Applied {
                        result.status = RenameApplyStatus::Failed;
                        result.reason_code = reason.into();
                        result.error_message = Some(error.to_string());
                    }
                }
                journal
                    .refused
                    .insert(title_id.to_owned(), reason.to_owned());
                self.spawn_file_move_reconciliation();
                continue;
            }

            let mut by_primary = BTreeMap::<String, Vec<(usize, FileMoveOutcome)>>::new();
            for (index, outcome) in group {
                let principal = outcome
                    .intent
                    .primary_operation_id
                    .as_ref()
                    .unwrap_or(&outcome.intent.id)
                    .clone();
                by_primary
                    .entry(principal)
                    .or_default()
                    .push((index, outcome));
            }
            let groups = by_primary.into_values().collect::<Vec<_>>();
            let probes = groups
                .iter()
                .map(|group| group.iter().map(|(_, outcome)| outcome.clone()).collect())
                .collect::<Vec<_>>();
            let refused = repository
                .refused_file_move_groups(&batch.id, &probes, self.runtime.environment.now())
                .await
                .unwrap_or_default()
                .into_iter()
                .collect::<HashSet<_>>();
            // No individually refused group means the failure was systemic
            // or depended on the level as a whole. Restore the entire level.
            let rollback_all = refused.is_empty() || refused.len() == groups.len();
            let mut retry = Vec::new();
            let mut unresolved = probes
                .iter()
                .flatten()
                .any(|outcome| outcome.state == FileMoveState::Open);
            for (position, group) in groups.into_iter().enumerate() {
                if !rollback_all && !refused.contains(&position) {
                    retry.extend(group.into_iter().map(|(_, outcome)| outcome));
                    continue;
                }
                // The old outcome order is retained in slots. Restore the
                // media first, then its companions, as the legacy path did.
                let mut restored_companions = 0;
                let mut failed_companions = 0;
                let mut primary_result = None;
                for (index, mut outcome) in group {
                    let result = slots[index].as_mut().expect("journaled result");
                    if result.status != RenameApplyStatus::Applied {
                        retry.push(outcome);
                        continue;
                    }
                    let restored = self
                        .rollback_rename_item(
                            result,
                            &RenamePersistenceState::default(),
                            intermediate_name(&outcome.intent).as_deref(),
                        )
                        .await;
                    result.status = RenameApplyStatus::Failed;
                    if outcome.intent.primary_operation_id.is_some() {
                        if restored.fully_restored {
                            restored_companions += 1;
                            result.reason_code = "companion_rolled_back_with_primary".into();
                            result.error_message = Some(
                                "companion restored because its media file was rolled back".into(),
                            );
                        } else {
                            failed_companions += 1;
                            result.reason_code = "companion_rollback_failed".into();
                            result.error_message = Some(restored.detail);
                        }
                    } else {
                        primary_result = Some((index, restored.detail));
                        result.reason_code = "db_update_failed".into();
                    }
                    if restored.fully_restored {
                        result.final_path = Some(result.current_path.clone());
                        outcome.state = FileMoveState::Failed;
                        outcome.reason_code = Some(refusal::REVERTED.into());
                        retry.push(outcome);
                    } else {
                        unresolved = true;
                    }
                }
                if let Some((index, detail)) = primary_result {
                    let result = slots[index].as_mut().expect("journaled primary result");
                    let mut detail = format!("{error}; {detail}");
                    if restored_companions != 0 {
                        detail.push_str(&format!("; {restored_companions} companion(s) restored"));
                    }
                    if failed_companions != 0 {
                        detail.push_str(&format!(
                            "; {failed_companions} companion(s) could not be restored"
                        ));
                    }
                    result.error_message = Some(detail);
                }
            }
            retry.sort_unstable_by_key(|operation| operation.intent.sequence);
            let folder = self
                .journal_folder_write(batch, &mut retry, journal.moved_titles.contains(title_id))
                .await;
            let folder = match folder {
                Ok((folder, failed)) => {
                    if failed {
                        journal.folders_failed.insert(title_id.to_owned());
                    }
                    folder
                }
                Err(error) => {
                    warn!(%error, %title_id, "file journal will retry folder reconciliation");
                    journal
                        .refused
                        .insert(title_id.to_owned(), refusal::FOLDER_RETRY.into());
                    let pending = retry
                        .iter()
                        .map(|outcome| outcome.intent.id.as_str())
                        .collect::<HashSet<_>>();
                    for &index in stage {
                        if journal.intents[index]
                            .as_ref()
                            .is_some_and(|(_, intent)| pending.contains(intent.id.as_str()))
                            && let Some(result) = &mut slots[index]
                            && result.status == RenameApplyStatus::Applied
                        {
                            result.status = RenameApplyStatus::Failed;
                            result.reason_code = refusal::FOLDER_RETRY.into();
                        }
                    }
                    continue;
                }
            };
            let mut retry_committed = false;
            let mut unresolved_reason = refusal::CLOSE_FAILED;
            if !retry.is_empty() {
                match repository
                    .close_file_move_level(batch, &retry, folder, self.runtime.environment.now())
                    .await
                {
                    Ok(folder_refused) => {
                        retry_committed = true;
                        if folder_refused {
                            journal.folders_failed.insert(title_id.to_owned());
                        }
                    }
                    Err(FileJournalCloseError::CommitUnknown(error)) => {
                        unresolved = true;
                        unresolved_reason = refusal::COMMIT_UNKNOWN;
                        warn!(%error, batch_id = %batch.id, "file journal retry commit is uncertain");
                    }
                    Err(FileJournalCloseError::BeforeCommit(error))
                        if error.reason() == Some(refusal::FOLDER_RETRY) =>
                    {
                        unresolved = true;
                        unresolved_reason = refusal::FOLDER_RETRY;
                    }
                    Err(FileJournalCloseError::BeforeCommit(error)) => {
                        let by_intent = stage
                            .iter()
                            .filter_map(|&index| {
                                let (_, intent) = journal.intents[index].as_ref()?;
                                Some((intent.id.as_str(), index))
                            })
                            .collect::<HashMap<_, _>>();
                        let mut closed = Vec::new();
                        for mut outcome in retry.drain(..) {
                            if outcome.state == FileMoveState::Done {
                                let index = by_intent[outcome.intent.id.as_str()];
                                let result = slots[index].as_mut().expect("journaled result");
                                let restored = self
                                    .rollback_rename_item(
                                        result,
                                        &RenamePersistenceState::default(),
                                        intermediate_name(&outcome.intent).as_deref(),
                                    )
                                    .await;
                                result.status = RenameApplyStatus::Failed;
                                result.reason_code = "db_update_failed".into();
                                result.error_message =
                                    Some(format!("{error}; {}", restored.detail));
                                if !restored.fully_restored {
                                    unresolved = true;
                                    continue;
                                }
                                result.final_path = Some(result.current_path.clone());
                                outcome.state = FileMoveState::Failed;
                                outcome.reason_code = Some(refusal::REVERTED.into());
                            }
                            closed.push(outcome);
                        }
                        if !closed.is_empty()
                            && repository
                                .close_file_move_level(
                                    batch,
                                    &closed,
                                    None,
                                    self.runtime.environment.now(),
                                )
                                .await
                                .is_err()
                        {
                            unresolved = true;
                        }
                    }
                }
            }
            if unresolved {
                journal
                    .refused
                    .insert(title_id.to_owned(), unresolved_reason.into());
                for &index in stage {
                    if !retry_committed
                        && journal.intents[index]
                            .as_ref()
                            .is_some_and(|(title, _)| title == title_id)
                        && let Some(result) = &mut slots[index]
                        && result.status == RenameApplyStatus::Applied
                    {
                        result.status = RenameApplyStatus::Failed;
                        result.reason_code = unresolved_reason.into();
                    }
                }
                self.spawn_file_move_reconciliation();
            } else if retry
                .iter()
                .any(|outcome| outcome.state == FileMoveState::Done)
            {
                journal.moved_titles.insert(title_id.to_owned());
            }
        }
    }
}

impl AppUseCase {
    /// The renamer reports a missing source before it moves anything. That
    /// closes the operation only while the file's library root is there and
    /// populated: under a lost mount every file reads as missing.
    async fn keep_unproven_absences_open(&self, group: &mut [(usize, FileMoveOutcome)]) {
        let mut roots = None;
        for (_, outcome) in group.iter_mut().filter(|(_, outcome)| {
            outcome.state == FileMoveState::Failed
                && outcome.reason_code.as_deref() == Some(crate::RENAME_SOURCE_MISSING)
        }) {
            if roots.is_none() {
                roots = RecoveryRoots::load(self).await.ok();
            }
            let proven = match &mut roots {
                Some(roots) => roots.available(&outcome.intent.source_path).await,
                None => false,
            };
            if !proven {
                outcome.state = FileMoveState::Open;
                outcome.reason_code = Some(refusal::ROOT_UNAVAILABLE.into());
            }
        }
    }

    async fn journal_folder_write(
        &self,
        batch: &FileMoveBatch,
        outcomes: &mut [FileMoveOutcome],
        previous_moves: bool,
    ) -> AppResult<(Option<crate::TitleFolderWrite>, bool)> {
        if outcomes
            .iter()
            .any(|outcome| outcome.state == FileMoveState::Open)
        {
            return Ok((None, false));
        }
        let Some(path) = &batch.destination_folder else {
            return Ok((None, false));
        };
        if batch.operations.last().map(|op| op.stage) != outcomes.last().map(|op| op.intent.stage)
            || (!previous_moves && !outcomes.iter().any(|op| op.state == FileMoveState::Done))
        {
            return Ok((None, false));
        }
        let planned = RenamePlanTitleFolder {
            title_id: batch.title_id.clone(),
            folder_path: path.clone(),
            preserve_source_folder: false,
        };
        let moved_files = outcomes
            .iter()
            .filter(|op| op.state == FileMoveState::Done)
            .filter_map(|op| {
                Some((
                    op.intent.file_id.as_deref()?,
                    op.intent.destination_path.as_str(),
                ))
            })
            .collect::<HashMap<_, _>>();
        match self
            .plan_rename_title_folder_write(&planned, &moved_files)
            .await
        {
            Ok((write, reason)) => {
                if let Some(reason) = reason {
                    for operation in outcomes.iter_mut().filter(|op| op.reason_code.is_none()) {
                        operation.reason_code = Some(reason.into());
                    }
                }
                Ok((write, false))
            }
            Err(error) => {
                let Some(reason) = error.validation_reason() else {
                    return Err(AppError::RepositoryFailed {
                        message: error.to_string(),
                        reason: refusal::FOLDER_RETRY,
                    });
                };
                for operation in outcomes.iter_mut().filter(|op| op.reason_code.is_none()) {
                    operation.reason_code = Some(reason.into());
                }
                warn!(%error, title_id = %batch.title_id, "file journal keeps previous title folder");
                Ok((None, true))
            }
        }
    }
}

impl AppUseCase {
    fn spawn_file_move_reconciliation(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        if self.runtime.library.file_journal_worker.swap(true, SeqCst) {
            return;
        }
        let app = self.clone();
        tokio::spawn(async move {
            let mut delay = std::time::Duration::from_millis(250);
            loop {
                {
                    let _gate = app.runtime.library.file_journal_gate.lock().await;
                    match app.reconcile_file_move_pass(true).await {
                        Ok(false) => {
                            app.runtime.library.file_journal_worker.store(false, SeqCst);
                            return;
                        }
                        Ok(true) => {}
                        Err(error) => warn!(%error, "retrying file journal reconciliation"),
                    }
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(30));
            }
        });
    }
}
