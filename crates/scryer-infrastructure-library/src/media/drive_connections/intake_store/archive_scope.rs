mod catalog;

use std::collections::HashMap;

use scryer_application::drive_connections::refusal as drive_refusal;
use scryer_application::intake::InventorySource;
use scryer_application::intake::archive_scope::{
    ArchiveDrive, ArchiveRepository, ArchiveScope, CatalogPathMatch, CatalogRoot, CatalogSample,
    DiscardPath, LibraryDriveBinding, LibraryDriveBindingSummary, LibraryDriveProof,
};

use scryer_application::intake::execution_review::Proof;

use super::*;

/// The files under a library root, as a range the path index can serve.
///
/// A Postgres language collation can ignore punctuation, so `/lib/A` may sort
/// after `/lib0` and the upper bound would hide files. The constant comparison
/// drops that bound there, and the exact prefix keeps the result the same. It
/// compares digits because some languages sort them after the letters.
fn under_root_sql(postgres: bool, lower: &str, upper: &str, prefix: &str) -> String {
    if postgres {
        format!(
            "file_path >= {lower} AND ('/9' >= '0' OR file_path < {upper})
             AND starts_with(file_path, {prefix})"
        )
    } else {
        format!("file_path >= {lower} AND file_path < {upper}")
    }
}

fn live_sparse_count(postgres: bool) -> String {
    let lower = "rtrim(r.path, '/') || '/'";
    let files = under_root_sql(postgres, lower, "rtrim(r.path, '/') || '0'", lower);
    format!(
        "(SELECT COUNT(*) FROM (
            SELECT 1 FROM media_files WHERE {files} LIMIT 2
        ) AS bounded_sparse_sample)"
    )
}

const OUTSIDE_FILE_CURRENT: &str = "(b.outside_file_path IS NULL OR EXISTS (
    SELECT 1 FROM media_files m
    WHERE m.file_path = b.outside_file_path AND m.size_bytes = b.outside_file_size
))";

fn is_postgres(exec: &SqlExec<'_, '_>) -> bool {
    matches!(
        exec,
        SqlExec::Target(SqlTarget::Postgres(_)) | SqlExec::Tx(SqlTx::Postgres(_))
    )
}

fn root_columns(postgres: bool) -> String {
    let live_sparse_count = live_sparse_count(postgres);
    format!(
        "r.id, r.library_id, r.path,
        b.version, b.folder_id, b.verified, b.scope_id, b.account_id, b.credential_revision,
        b.root_revision, b.proof_id, b.folder_proof, b.sparse_file_count, b.matched_sample_count,
        CASE WHEN b.sparse_file_count IS NOT NULL THEN {live_sparse_count}
             ELSE NULL END AS live_sparse_file_count,
        CASE WHEN {OUTSIDE_FILE_CURRENT} THEN 1 ELSE 0 END AS outside_file_current"
    )
}

pub(super) fn binding_summary_sql(postgres: bool) -> String {
    let live_sparse_count = live_sparse_count(postgres);
    // The root identity is written together with its fingerprint. Compare the
    // identity directly so SQL can evaluate the same evidence as binding().
    format!("SELECT COUNT(*) AS total, COUNT(CASE
        WHEN b.verified = 1 AND b.scope_id = {{}} AND b.account_id = {{}}
         AND b.credential_revision = {{}} AND b.root_library_id = r.library_id AND b.root_path = r.path
         AND CASE WHEN b.sparse_file_count IS NOT NULL
                  THEN b.sparse_file_count = {live_sparse_count} AND {OUTSIDE_FILE_CURRENT}
                  ELSE 1 = 1 END
        THEN 1 END) AS ready {ROOTS}")
}

const ROOTS: &str = "FROM library_roots r LEFT JOIN ps_intake_library_drive_bindings b
    ON b.drive_id = {} AND b.root_id = r.id";

pub(super) async fn connected_drive(
    exec: SqlExec<'_, '_>,
    drive: &str,
) -> AppResult<Option<ArchiveDrive>> {
    SqlRuntime::fetch_optional(
        exec,
        "SELECT d.drive_id, d.folder_id, d.archive_scope_id, d.discard_path, d.discard_path_version,
            a.id AS account_id, a.credential_revision, a.kind,
            CASE WHEN a.kind = 'oauth_user' THEN a.key_id ELSE a.email END AS principal
         FROM ps_drive_roots d JOIN ps_drive_accounts a ON a.is_primary = 1
         WHERE d.drive_id = {} AND (a.last_test_reason IS NULL OR a.last_test_reason <> {})",
        &[text(drive), text(drive_refusal::OAUTH_REVOKED)],
    )
    .await?
    .map(|row| {
        let root = row.text("folder_id")?;
        let mut principal = blake3::Hasher::new();
        add_field(&mut principal, &row.text("kind")?);
        add_field(&mut principal, &row.text("principal")?);
        Ok(ArchiveDrive {
            principal: principal.finalize().to_hex().to_string(),
            inventory: InventorySnapshot {
                source: InventorySource {
                    drive_id: row.text("drive_id")?,
                    root_id: root.clone(),
                    folder_id: root,
                    folder_name: None,
                    folder_path: None,
                },
                account_id: row.text("account_id")?,
                credential_revision: row.i64("credential_revision")?,
                rules: Vec::new(),
            },
            scope_id: row.text("archive_scope_id")?,
            discard: DiscardPath {
                path: row.text("discard_path")?,
                version: row.i64("discard_path_version")?,
            },
        })
    })
    .transpose()
}

fn add_field(fingerprint: &mut blake3::Hasher, value: &str) {
    fingerprint.update(&(value.len() as u64).to_le_bytes());
    fingerprint.update(value.as_bytes());
}

fn binding(drive: &ArchiveDrive, row: &SqlRow) -> AppResult<LibraryDriveBinding> {
    let library_id = row.text("library_id")?;
    let path = row.text("path")?;
    let mut revision = blake3::Hasher::new();
    add_field(&mut revision, &library_id);
    add_field(&mut revision, &path);
    let root_revision = revision.finalize().to_hex().to_string();
    let sparse_count = row.opt_i64("sparse_file_count")?;
    let verified = row.opt_i64("verified")? == Some(1)
        && sparse_count == row.opt_i64("live_sparse_file_count")?
        && row.i32("outside_file_current")? == 1
        && row.opt_text("root_revision")?.as_deref() == Some(root_revision.as_str())
        && row.opt_text("scope_id")?.as_deref() == Some(drive.scope_id.as_str())
        && row.opt_text("account_id")?.as_deref() == Some(drive.inventory.account_id.as_str())
        && row.opt_i64("credential_revision")? == Some(drive.inventory.credential_revision);
    Ok(LibraryDriveBinding {
        root_id: row.text("id")?,
        library_id,
        path,
        root_revision,
        folder_id: row.opt_text("folder_id")?,
        version: row.opt_i64("version")?.unwrap_or_default(),
        verified,
        sparse_count,
        matched_sample_count: if verified {
            row.opt_i64("matched_sample_count")?
        } else {
            None
        },
    })
}

async fn page(
    exec: SqlExec<'_, '_>,
    drive: &ArchiveDrive,
    after: &str,
    limit: i64,
) -> AppResult<Vec<SqlRow>> {
    let columns = root_columns(is_postgres(&exec));
    SqlRuntime::fetch_all(
        exec,
        &format!("SELECT {columns} {ROOTS} WHERE r.id > {{}} ORDER BY r.id LIMIT {{}}"),
        &[
            text(&drive.inventory.source.drive_id),
            text(after),
            SqlArg::I64(limit),
        ],
    )
    .await
}

pub(super) async fn snapshot(
    mut exec: SqlExec<'_, '_>,
    drive: &ArchiveDrive,
) -> AppResult<ArchiveScope> {
    let mut cursor = String::new();
    let mut fingerprint = blake3::Hasher::new();
    let mut protected_folders = std::collections::BTreeMap::new();
    let mut catalog_roots = std::collections::BTreeMap::new();
    let mut complete = true;
    let mut sparse_reproof_required = false;
    add_field(&mut fingerprint, &drive.scope_id);
    loop {
        let next = match &mut exec {
            SqlExec::Target(target) => SqlExec::Target(*target),
            SqlExec::Tx(tx) => SqlExec::Tx(tx),
        };
        let rows = page(next, drive, &cursor, PRUNE_LIMIT).await?;
        let page_complete = rows.len() < PRUNE_LIMIT as usize;
        for row in rows {
            let root = binding(drive, &row)?;
            for part in [
                &root.root_id,
                &root.root_revision,
                &row.opt_text("proof_id")?.unwrap_or_default(),
            ] {
                add_field(&mut fingerprint, part);
            }
            fingerprint.update(&[u8::from(root.verified)]);
            complete &= root.verified;
            sparse_reproof_required |= root.sparse_count.is_some() && !root.verified;
            cursor = root.root_id;
            let mut catalog_folder = None;
            let outside_drive = root.verified && root.folder_id.is_none();
            if let Some(id) = root.folder_id.filter(|_| root.verified) {
                if let Some(ancestry) = row.opt_text("folder_proof")? {
                    let previous = protected_folders.insert(id.clone(), ancestry.clone());
                    complete &= previous
                        .as_deref()
                        .is_none_or(|proof| proof == ancestry.as_str());
                    if root.sparse_count.is_none() {
                        catalog_folder = Some(id);
                    }
                } else {
                    complete = false;
                }
            }
            let path = root.path.trim_end_matches('/');
            let path = if path.is_empty() { &root.path } else { path };
            catalog_roots.insert(
                path.to_owned(),
                CatalogRoot {
                    library_id: root.library_id,
                    folder_id: catalog_folder,
                    outside_drive,
                },
            );
        }
        if page_complete {
            break;
        }
    }
    Ok(ArchiveScope {
        fingerprint: fingerprint.finalize().to_hex().to_string(),
        complete,
        sparse_reproof_required,
        protected_folders,
        catalog_roots: Some(catalog_roots),
        discard: drive.discard.clone(),
    })
}

async fn one(
    exec: SqlExec<'_, '_>,
    drive: &ArchiveDrive,
    root: &str,
) -> AppResult<LibraryDriveBinding> {
    let columns = root_columns(is_postgres(&exec));
    let row = SqlRuntime::fetch_optional(
        exec,
        &format!("SELECT {columns} {ROOTS} WHERE r.id = {{}}"),
        &[text(&drive.inventory.source.drive_id), text(root)],
    )
    .await?
    .ok_or_else(|| refusal(refusal::EXEC_BINDING_ROOT_NOT_FOUND))?;
    binding(drive, &row)
}

async fn entry_ids(
    mut exec: SqlExec<'_, '_>,
    postgres: bool,
    drive_id: &str,
) -> AppResult<Vec<String>> {
    let (drive, folder) = if postgres {
        (
            "CAST(source AS JSONB) ->> 'drive_id'",
            "CAST(source AS JSONB) ->> 'folder_id'",
        )
    } else {
        (
            "json_extract(source, '$.drive_id')",
            "json_extract(source, '$.folder_id')",
        )
    };
    let statement = format!(
        "SELECT id, {folder} AS folder_id FROM ps_intake_profiles
        WHERE {drive} = {{}} AND id > {{}} ORDER BY id LIMIT 200"
    );
    let mut cursor = String::new();
    let mut entries = std::collections::BTreeSet::new();
    loop {
        let next = match &mut exec {
            SqlExec::Target(target) => SqlExec::Target(*target),
            SqlExec::Tx(tx) => SqlExec::Tx(tx),
        };
        let rows =
            SqlRuntime::fetch_all(next, &statement, &[text(drive_id), text(&cursor)]).await?;
        for row in &rows {
            cursor = row.text("id")?;
            entries.insert(row.text("folder_id")?);
        }
        if rows.len() < 200 {
            return Ok(entries.into_iter().collect());
        }
    }
}

#[async_trait]
impl ArchiveRepository for IntakeStore {
    async fn archive_drive(&self, drive_id: &str) -> AppResult<ArchiveDrive> {
        connected_drive(self.datastore.read_exec(), drive_id)
            .await?
            .ok_or_else(|| refusal(refusal::FOLDER_OUTSIDE_ROOT))
    }

    async fn binding_page(
        &self,
        drive: &ArchiveDrive,
        after: &str,
        first: u32,
    ) -> AppResult<Vec<LibraryDriveBinding>> {
        page(self.datastore.read_exec(), drive, after, i64::from(first))
            .await?
            .iter()
            .map(|row| binding(drive, row))
            .collect()
    }

    async fn binding_summary(&self, drive: &ArchiveDrive) -> AppResult<LibraryDriveBindingSummary> {
        let row = SqlRuntime::fetch_optional(
            self.datastore.read_exec(),
            &binding_summary_sql(matches!(self.datastore, StoreDatastore::Postgres { .. })),
            &[
                text(&drive.scope_id),
                text(&drive.inventory.account_id),
                SqlArg::I64(drive.inventory.credential_revision),
                text(&drive.inventory.source.drive_id),
            ],
        )
        .await?
        .ok_or_else(|| AppError::Repository("missing intake binding counts".into()))?;
        let total = row.i64("total")?;
        let ready = row.i64("ready")?;
        Ok(LibraryDriveBindingSummary {
            total,
            ready,
            pending: total - ready,
        })
    }

    async fn library_drive_binding(
        &self,
        drive: &ArchiveDrive,
        root: &str,
    ) -> AppResult<LibraryDriveBinding> {
        one(self.datastore.read_exec(), drive, root).await
    }

    async fn binding_sample(&self, root: &LibraryDriveBinding) -> AppResult<Vec<CatalogSample>> {
        catalog::binding_sample(self, root).await
    }

    async fn catalog_path_matches(
        &self,
        drive_id: &str,
        inputs: &[(i64, &Proof)],
    ) -> AppResult<HashMap<i64, Vec<CatalogPathMatch>>> {
        catalog::path_matches(self, drive_id, inputs).await
    }

    async fn save_library_drive_binding(
        &self,
        drive: ArchiveDrive,
        root: LibraryDriveBinding,
        proof: LibraryDriveProof,
    ) -> AppResult<LibraryDriveBinding> {
        SqlRuntime::run_in_transaction(&self.datastore, "save_intake_library_drive_binding", move |tx| {
            let (drive, root, proof) = (drive.clone(), root.clone(), proof.clone());
            Box::pin(async move {
                super::super::store::lock(tx).await?;
                let id = &drive.inventory.source.drive_id;
                if connected_drive(SqlExec::Tx(tx), id).await?.as_ref() != Some(&drive) {
                    return Err(refusal(refusal::EXEC_REVIEW_STALE));
                }
                let current = one(SqlExec::Tx(tx), &drive, &root.root_id).await?;
                if current.version != root.version {
                    return Err(refusal(refusal::EXEC_VERSION_CHANGED));
                }
                if current.root_revision != root.root_revision {
                    return Err(refusal(refusal::EXEC_REVIEW_STALE));
                }
                let (folder_id, ancestry, sparse_count, outside_path, outside_size, matched_sample_count) = match proof {
                    LibraryDriveProof::Folder(folder) => (Some(folder.id), Some(folder.ancestry), folder.sparse_count, None, None, folder.matched_sample_count),
                    LibraryDriveProof::OutsideDrive => (None, None, None, None, None, Some(0)),
                    LibraryDriveProof::EmptyOutsideDrive => (None, None, Some(0), None, None, Some(0)),
                    LibraryDriveProof::SingleFileOutsideDrive(file) => {
                        let size = i64::try_from(file.size).map_err(|_| refusal(refusal::EXEC_REVIEW_STALE))?;
                        let path = format!("{}/{}", current.path.trim_end_matches('/'), file.path);
                        (None, None, Some(1), Some(path), Some(size), Some(0))
                    }
                };
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "INSERT INTO ps_intake_library_drive_bindings
                     (drive_id, root_id, root_revision, root_library_id, root_path,
                      account_id, credential_revision, scope_id, proof_id, folder_id, folder_proof,
                      sparse_file_count, outside_file_path, outside_file_size, matched_sample_count, verified)
                     VALUES ({}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, 1)
                     ON CONFLICT (drive_id, root_id) DO UPDATE SET
                        version = ps_intake_library_drive_bindings.version + 1,
                        root_revision = excluded.root_revision, root_library_id = excluded.root_library_id,
                        root_path = excluded.root_path, account_id = excluded.account_id,
                        credential_revision = excluded.credential_revision, scope_id = excluded.scope_id,
                        proof_id = excluded.proof_id, folder_id = excluded.folder_id,
                        folder_proof = excluded.folder_proof,
                        sparse_file_count = excluded.sparse_file_count,
                        outside_file_path = excluded.outside_file_path,
                        outside_file_size = excluded.outside_file_size,
                        matched_sample_count = excluded.matched_sample_count, verified = 1",
                    &[
                        text(id), text(&root.root_id), text(&root.root_revision),
                        text(&current.library_id), text(&current.path), text(&drive.inventory.account_id), SqlArg::I64(drive.inventory.credential_revision),
                        text(&drive.scope_id), text(uuid::Uuid::new_v4().to_string()),
                        SqlArg::OptText(folder_id), SqlArg::OptText(ancestry),
                        SqlArg::OptI64(sparse_count),
                        SqlArg::OptText(outside_path), SqlArg::OptI64(outside_size),
                        SqlArg::OptI64(matched_sample_count),
                    ],
                )
                .await?;
                let saved = one(SqlExec::Tx(tx), &drive, &root.root_id).await?;
                if !saved.verified {
                    return Err(refusal(refusal::EXEC_REVIEW_STALE));
                }
                Ok(saved)
            })
        })
        .await
    }

    async fn archive_scope(&self, drive: &ArchiveDrive) -> AppResult<ArchiveScope> {
        snapshot(self.datastore.read_exec(), drive).await
    }

    async fn profile_entry_ids(&self, drive_id: &str) -> AppResult<Vec<String>> {
        let postgres = matches!(self.datastore, StoreDatastore::Postgres { .. });
        entry_ids(self.datastore.read_exec(), postgres, drive_id).await
    }

    async fn save_discard_path(
        &self,
        drive: ArchiveDrive,
        scope: ArchiveScope,
        entries: Vec<String>,
        path: String,
    ) -> AppResult<DiscardPath> {
        SqlRuntime::run_in_transaction(&self.datastore, "save_intake_discard_path", move |tx| {
            let (drive, scope, entries, path) = (drive.clone(), scope.clone(), entries.clone(), path.clone());
            Box::pin(async move {
                lock(tx).await?;
                super::super::store::lock(tx).await?;
                let id = &drive.inventory.source.drive_id;
                let current = connected_drive(SqlExec::Tx(tx), id).await?
                    .ok_or_else(|| refusal(refusal::EXEC_REVIEW_STALE))?;
                if current.discard.version != drive.discard.version {
                    return Err(refusal(refusal::EXEC_VERSION_CHANGED));
                }
                let postgres = matches!(tx, SqlTx::Postgres(_));
                if current != drive || snapshot(SqlExec::Tx(tx), &current).await? != scope
                    || entry_ids(SqlExec::Tx(tx), postgres, id).await? != entries
                {
                    return Err(refusal(refusal::EXEC_REVIEW_STALE));
                }
                if current.discard.path == path {
                    return Ok(current.discard);
                }
                SqlRuntime::execute(
                    SqlExec::Tx(tx),
                    "UPDATE ps_drive_roots SET discard_path = {}, discard_path_version = discard_path_version + 1
                     WHERE drive_id = {}",
                    &[text(&path), text(id)],
                )
                .await?;
                Ok(DiscardPath { path, version: drive.discard.version + 1 })
            })
        })
        .await
    }
}

impl IntakeStore {
    pub(super) async fn prune_orphan_bindings(&self) -> AppResult<bool> {
        let rows = SqlRuntime::fetch_all(
            self.datastore.read_exec(),
            "SELECT b.drive_id, b.root_id FROM ps_intake_library_drive_bindings b
             WHERE NOT EXISTS (SELECT 1 FROM library_roots r WHERE r.id = b.root_id)
             ORDER BY b.drive_id, b.root_id LIMIT 200",
            &[],
        )
        .await?;
        if rows.is_empty() {
            return Ok(false);
        }
        let keys: Vec<_> = rows
            .iter()
            .map(|row| Ok((row.text("drive_id")?, row.text("root_id")?)))
            .collect::<AppResult<_>>()?;
        SqlRuntime::run_in_transaction(
            &self.datastore,
            "prune_intake_library_drive_bindings",
            move |tx| {
                let keys = keys.clone();
                Box::pin(async move {
                    let conditions = vec!["({}, {})"; keys.len()].join(", ");
                    let args: Vec<_> = keys
                        .into_iter()
                        .flat_map(|(drive, root)| [text(drive), text(root)])
                        .collect();
                    let removed = SqlRuntime::execute(
                        SqlExec::Tx(tx),
                        &format!(
                            "DELETE FROM ps_intake_library_drive_bindings
                        WHERE (drive_id, root_id) IN (VALUES {conditions})
                        AND NOT EXISTS (SELECT 1 FROM library_roots r
                            WHERE r.id = ps_intake_library_drive_bindings.root_id)"
                        ),
                        &args,
                    )
                    .await?;
                    Ok(removed > 0)
                })
            },
        )
        .await
    }
}
