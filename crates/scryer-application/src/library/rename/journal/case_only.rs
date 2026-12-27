use super::*;
use std::ffi::OsString;

type Names = HashSet<OsString>;

pub(super) struct CaseListings {
    folders: HashMap<PathBuf, Option<Names>>,
}

pub(super) fn candidate(source: &str, destination: &str) -> Option<String> {
    if source == destination || !crate::stored_paths::paths_match_ignoring_case(source, destination)
    {
        return None;
    }
    let source = stored_path_to_path_buf(source);
    Some(path_to_stored_string(
        source.parent()?.join(Disk::rename_intermediate_name()),
    ))
}

pub(in crate::library::rename) fn intermediate_name(intent: &FileMoveIntent) -> Option<String> {
    let path = stored_path_to_path_buf(intent.intermediate_path.as_deref()?);
    Some(path.file_name()?.to_str()?.to_owned())
}

async fn all_absent(disk: &Disk, paths: [&PathBuf; 3]) -> bool {
    for path in paths {
        if disk.uncached(path.clone()).await.exists() != Some(false) {
            return false;
        }
    }
    true
}

impl CaseListings {
    pub(super) async fn read(disk: &Disk, batch: &FileMoveBatch) -> Self {
        let mut wanted = HashMap::<PathBuf, Names>::new();
        for intent in &batch.operations {
            let Some(intermediate) = &intent.intermediate_path else {
                continue;
            };
            for path in [&intent.source_path, &intent.destination_path, intermediate] {
                let path = stored_path_to_path_buf(path);
                if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
                    wanted
                        .entry(parent.to_owned())
                        .or_default()
                        .insert(name.to_owned());
                }
            }
        }
        let mut folders = HashMap::with_capacity(wanted.len());
        for (folder, names) in wanted {
            let listed = disk
                .list_exact_rename_names(folder.clone(), names)
                .await
                .ok();
            folders.insert(folder, listed);
        }
        Self { folders }
    }

    fn listed(&self, path: &Path) -> Option<bool> {
        let names = self.folders.get(path.parent()?)?.as_ref()?;
        Some(names.contains(path.file_name()?))
    }

    pub(super) async fn settle(
        &mut self,
        disk: &Disk,
        intent: &FileMoveIntent,
        staged: &str,
    ) -> (FileMoveState, Option<&'static str>) {
        let source = stored_path_to_path_buf(&intent.source_path);
        let dest = stored_path_to_path_buf(&intent.destination_path);
        let staged = stored_path_to_path_buf(staged);
        if staged.parent() != source.parent() {
            return (
                FileMoveState::Open,
                Some(refusal::INTERMEDIATE_RESTORE_FAILED),
            );
        }
        let (observed, restoring) = match (
            self.listed(&source),
            self.listed(&dest),
            self.listed(&staged),
        ) {
            (Some(true), Some(false), Some(false)) => {
                return (FileMoveState::Failed, Some(refusal::NOT_MOVED));
            }
            (Some(false), Some(true), Some(false)) => (&dest, false),
            (Some(false), Some(false), Some(true)) => (&staged, true),
            // A folder that is gone lists nothing, and a volume can store a
            // name in another Unicode form than the one looked for. The paths
            // themselves then say whether the file is absent.
            (listed, _, _)
                if listed != Some(true) && all_absent(disk, [&source, &dest, &staged]).await =>
            {
                return (FileMoveState::Open, Some(refusal::BOTH_PATHS_MISSING));
            }
            (None, _, _) | (_, None, _) | (_, _, None) => {
                return (FileMoveState::Open, Some(refusal::LISTING_UNAVAILABLE));
            }
            _ => return (FileMoveState::Open, Some(refusal::AMBIGUOUS_SPELLING)),
        };
        // The listing is the existence check. Read only the unambiguous
        // candidate, to verify its kind and length before changing anything.
        let reading = disk.uncached(observed.clone()).await;
        let expected_size = intent.size_bytes.and_then(|size| u64::try_from(size).ok());
        let companion = intent.primary_operation_id.is_some();
        let verification = if reading.kind().is_none() {
            return (FileMoveState::Open, Some(refusal::LISTING_UNAVAILABLE));
        } else if !reading.is(EntryKind::File) {
            Err(refusal::UNEXPECTED_ENTRY_KIND)
        } else {
            match (expected_size, reading.size()) {
                (Some(expected), Some(actual)) if expected == actual => Ok(None),
                (Some(_), Some(_)) => Err(refusal::SIZE_CHANGED),
                (None, _) if companion => Ok(Some(refusal::PROOF_UNAVAILABLE)),
                _ => Err(refusal::PROOF_UNAVAILABLE),
            }
        };
        let reason = match verification {
            Ok(reason) => reason,
            Err(reason) => return (FileMoveState::Open, Some(reason)),
        };
        if !restoring {
            return (FileMoveState::Done, reason);
        }
        let Some(name) = intermediate_name(intent) else {
            return (
                FileMoveState::Open,
                Some(refusal::INTERMEDIATE_RESTORE_FAILED),
            );
        };
        if let Err(error) = disk.restore_rename_intermediate(source.clone(), name).await {
            warn!(%error, operation_id = %intent.id, "interrupted rename remains at its reserved intermediate");
            return (
                FileMoveState::Open,
                Some(refusal::INTERMEDIATE_RESTORE_FAILED),
            );
        }

        // One directory listing per folder even if a later observation uses
        // this same name. The successful move supplies the new spelling.
        if let Some(Some(names)) = self
            .folders
            .get_mut(staged.parent().unwrap_or(Path::new(".")))
        {
            names.remove(staged.file_name().unwrap_or_default());
        }
        if let Some(Some(names)) = self
            .folders
            .get_mut(source.parent().unwrap_or(Path::new(".")))
        {
            names.insert(source.file_name().unwrap_or_default().to_owned());
        }
        let reason = if reason.is_some() {
            refusal::COMPANION_RESTORED_WITHOUT_PROOF
        } else {
            refusal::INTERMEDIATE_RESTORED
        };
        (FileMoveState::Failed, Some(reason))
    }
}
