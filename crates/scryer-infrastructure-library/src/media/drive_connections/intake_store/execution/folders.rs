use std::collections::HashMap;

use scryer_application::intake::execution::{
    FOLDER_KEY_PREFIX,
    worker::{Receipt, ReceiptProgress},
};
use scryer_application::intake::execution_review::{Proof, Snapshot};

use super::*;

fn expand_folders(mut intent: Intent, page_keys: &mut HashSet<String>) -> Vec<Intent> {
    let snapshot = &mut intent.snapshot;
    let mut parents = Vec::with_capacity(snapshot.folders.len());
    let mut additions = Vec::new();
    let mut path = String::new();
    for segment in &mut snapshot.folders {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(&segment.name);
        if segment.id.is_some() {
            parents.push(segment.clone());
            continue;
        }
        let digest = blake3::hash(path.as_bytes()).to_hex();
        let key = format!("{FOLDER_KEY_PREFIX}{digest}");
        if page_keys.insert(key.clone()) {
            let folder = Snapshot {
                format: snapshot.format,
                before: Proof {
                    id: key.clone(),
                    name: segment.name.clone(),
                    path: path.clone(),
                    parent_id: None,
                    mime_type: None,
                    version: None,
                    md5: None,
                    size: None,
                },
                destination_path: Some(path.clone()),
                proposed: None,
                destination_anchor_id: snapshot.destination_anchor_id.clone(),
                folders: parents.clone(),
                survivor: None,
                proposed_survivor: None,
            };
            additions.push(Intent {
                group_version: intent.group_version,
                snapshot: folder,
                destination_key: None,
                create_folder: true,
                undo_destination: None,
            });
        }
        segment.id = Some(key);
        parents.push(segment.clone());
    }
    additions.push(intent);
    additions
}

pub(super) async fn prepare_page(
    tx: &mut SqlTx<'_>,
    run: &Run,
    drive_id: &str,
    items: Vec<(String, Intent)>,
) -> AppResult<Vec<Vec<SqlArg>>> {
    let mut keys = HashSet::new();
    let mut expanded = Vec::with_capacity(items.len());
    for (group, file) in items {
        expanded.extend(
            expand_folders(file, &mut keys)
                .into_iter()
                .map(|intent| (group.clone(), intent)),
        );
    }
    let rows = folder_rows(
        SqlExec::Tx(tx),
        &run.id,
        drive_id,
        keys.iter().map(String::as_str).collect(),
        false,
    )
    .await?;
    let copied = rows
        .iter()
        .map(|row| row.text("drive_file_id"))
        .collect::<AppResult<HashSet<_>>>()?;
    // A copy started on 5B used sparse review sequences in the journal.
    let sequence = if run.effect_count == 0 {
        0
    } else {
        SqlRuntime::fetch_optional(SqlExec::Tx(tx),
            "SELECT sequence FROM ps_intake_exec_effects WHERE run_id = {} ORDER BY sequence DESC LIMIT 1",
            &[text(&run.id)],
        ).await?.ok_or_else(|| refusal(refusal::EXEC_STATE))?.i64("sequence")?
    };
    let mut values = Vec::with_capacity(expanded.len());
    for (group, intent) in expanded {
        let id = &intent.snapshot.before.id;
        if intent.create_folder && copied.contains(id) {
            continue;
        }
        values.push(vec![
            text(&run.id),
            SqlArg::I64(sequence + values.len() as i64 + 1),
            text(group),
            text(drive_id),
            text(id),
            text("PENDING"),
            serialize(&intent)?,
        ]);
    }
    Ok(values)
}

pub(super) async fn resolve_page(
    store: &IntakeStore,
    run_id: &str,
    drive_id: &str,
    cursor: i64,
    effects: &mut Vec<Effect>,
) -> AppResult<()> {
    // Files after this folder must read its durable proof in a new page.
    if let Some(index) = effects
        .iter()
        .position(|effect| effect.intent.create_folder)
    {
        effects.truncate(index.max(1));
    }
    let keys = effects
        .iter()
        .flat_map(|effect| &effect.intent.snapshot.folders)
        .filter_map(|segment| segment.id.as_deref())
        .filter(|id| id.starts_with(FOLDER_KEY_PREFIX))
        .collect();
    let rows = folder_rows(store.datastore.read_exec(), run_id, drive_id, keys, true).await?;
    let mut resolved = HashMap::with_capacity(rows.len());
    for row in rows {
        let receipt: Receipt = deserialize(&row, "proof")?;
        if (row.i64("sequence")? <= cursor || receipt.progress == ReceiptProgress::Advance)
            && let (Some(id), Some(after)) = (receipt.folder_id, receipt.after)
            && id == after.id
        {
            resolved.insert(row.text("drive_file_id")?, id);
        }
    }
    for effect in effects {
        for segment in &mut effect.intent.snapshot.folders {
            if let Some(id) = segment
                .id
                .as_deref()
                .filter(|id| id.starts_with(FOLDER_KEY_PREFIX))
            {
                segment.id = resolved.get(id).cloned();
                effect.created_parents.extend(segment.id.iter().cloned());
            }
        }
    }
    Ok(())
}

async fn folder_rows(
    exec: SqlExec<'_, '_>,
    run: &str,
    drive: &str,
    keys: HashSet<&str>,
    confirmed: bool,
) -> AppResult<Vec<SqlRow>> {
    if keys.is_empty() {
        return Ok(vec![]);
    }
    let binds = vec!["{}"; keys.len()].join(", ");
    let (columns, filter) = if confirmed {
        (
            "drive_file_id, sequence, proof",
            "AND state = 'DRIVE_CONFIRMED'",
        )
    } else {
        ("drive_file_id", "")
    };
    let mut args = vec![text(drive), text(run)];
    args.extend(keys.into_iter().map(text));
    SqlRuntime::fetch_all(
        exec,
        &format!(
            "SELECT {columns} FROM ps_intake_exec_effects
         WHERE drive_id = {{}} AND run_id = {{}} AND drive_file_id IN ({binds}) {filter}"
        ),
        &args,
    )
    .await
}
