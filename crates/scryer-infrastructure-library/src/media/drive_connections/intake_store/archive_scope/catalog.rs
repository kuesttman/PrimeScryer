use std::collections::HashSet;

use scryer_application::intake::{MAX_DEPTH, archive_scope::BINDING_SAMPLE_LIMIT};
use unicode_normalization::UnicodeNormalization;

use super::*;

pub(super) async fn binding_sample(
    store: &IntakeStore,
    root: &LibraryDriveBinding,
) -> AppResult<Vec<CatalogSample>> {
    let base = root.path.trim_end_matches('/');
    let lower = format!("{base}/");
    let upper = format!("{base}0");
    let postgres = matches!(store.datastore, StoreDatastore::Postgres { .. });
    let read = |last: bool, start: &str| {
        let sql = sample_window_sql(postgres, last);
        let args = sample_window_args(postgres, start, &upper, &lower);
        async move { SqlRuntime::fetch_all(store.datastore.read_exec(), &sql, &args).await }
    };
    let first = read(false, &lower).await?;
    if first.len() < 2 {
        return first.iter().map(|row| sample(row, &lower)).collect();
    }
    let last = read(true, &lower).await?;
    let begin = first[0].text("file_path")?;
    let end = last[0].text("file_path")?;
    // Seek by path at both ends and within the lexical range. An exact
    // median by row number would require walking the preceding files.
    let middle = read(false, &middle_path(&begin, &end)).await?;
    let mut windows = [first.iter(), middle.iter(), last.iter()];
    let mut titles = HashSet::new();
    let mut chosen = Vec::new();
    for _ in 0..BINDING_SAMPLE_LIMIT {
        for row in windows.iter_mut().filter_map(Iterator::next) {
            if titles.insert(row.text("title_id")?) {
                chosen.push(sample(row, &lower)?);
                if chosen.len() == BINDING_SAMPLE_LIMIT {
                    return Ok(chosen);
                }
            }
        }
    }
    // A library with only one sampled title can still prove separate files.
    // Keep spatial coverage instead of taking only consecutive episodes.
    if chosen.len() == 1 {
        for row in [middle.first(), last.first(), first.get(1)]
            .into_iter()
            .flatten()
        {
            let candidate = sample(row, &lower)?;
            if !chosen
                .iter()
                .any(|existing| existing.path == candidate.path)
            {
                chosen.push(candidate);
            }
        }
    }
    Ok(chosen)
}

fn sample_window_sql(postgres: bool, last: bool) -> String {
    let direction = if last { "DESC" } else { "ASC" };
    let files = under_root_sql(postgres, "{}", "{}", "{}");
    format!(
        "SELECT title_id, file_path, size_bytes FROM media_files WHERE {files}
         ORDER BY file_path {direction} LIMIT {{}}"
    )
}

fn sample_window_args(postgres: bool, start: &str, upper: &str, prefix: &str) -> Vec<SqlArg> {
    let mut args = vec![text(start), text(upper)];
    if postgres {
        args.push(text(prefix));
    }
    args.push(SqlArg::I64(BINDING_SAMPLE_LIMIT as i64));
    args
}

fn sample(row: &SqlRow, lower: &str) -> AppResult<CatalogSample> {
    let absolute = row.text("file_path")?;
    let path = absolute
        .strip_prefix(lower)
        .ok_or_else(|| AppError::Repository("catalog sample is outside the library root".into()))?;
    Ok(CatalogSample {
        path: path.into(),
        size: u64::try_from(row.i64("size_bytes")?).unwrap_or_default(),
    })
}

fn middle_path(first: &str, last: &str) -> String {
    let Some(((index, a), b)) = first
        .char_indices()
        .zip(last.chars())
        .find(|((_, a), b)| a != b)
    else {
        return last.to_owned();
    };
    let lower = u32::from(a);
    let upper = u32::from(b);
    if upper.saturating_sub(lower) > 1
        && let Some(mid) = char::from_u32(lower.midpoint(upper))
    {
        return format!("{}{mid}", &first[..index]);
    }
    format!("{first}\u{10ffff}")
}

pub(super) async fn path_matches(
    store: &IntakeStore,
    drive_id: &str,
    inputs: &[(i64, &Proof)],
) -> AppResult<HashMap<i64, Vec<CatalogPathMatch>>> {
    // Three binds per spelling, with two spellings per suffix, keep the largest
    // chunk within SQLite's budget, including the drive and result limit.
    const INPUT_CHUNK: usize = 80;
    const MAX_COMPONENTS: usize = MAX_DEPTH + 1;
    const MAX_MATCHES: usize = INPUT_CHUNK * MAX_COMPONENTS;
    let mut matches: HashMap<i64, Vec<CatalogPathMatch>> = HashMap::new();
    for chunk in inputs.chunks(INPUT_CHUNK) {
        let mut args = Vec::new();
        for (sequence, proof) in chunk {
            let Some(size) = proof.size.filter(|&size| size > 0) else {
                continue;
            };
            let suffixes = std::iter::once(proof.path.as_str()).chain(
                proof
                    .path
                    .match_indices('/')
                    .map(|(index, _)| &proof.path[index + 1..]),
            );
            for (index, suffix) in suffixes.enumerate() {
                if index == MAX_COMPONENTS {
                    return Err(refusal(refusal::EXEC_SOURCE_CATALOG_MATCH));
                }
                let nfc: String = suffix.nfc().collect();
                let nfd: String = suffix.nfd().collect();
                let nfd = (nfd != nfc).then_some(nfd);
                for spelling in std::iter::once(nfc).chain(nfd) {
                    args.extend([SqlArg::I64(*sequence), text(spelling), SqlArg::I64(size)]);
                }
            }
        }
        if args.is_empty() {
            continue;
        }
        let sql = path_matches_sql(args.len() / 3);
        args.extend([text(drive_id), SqlArg::I64(MAX_MATCHES as i64 + 1)]);
        let rows = SqlRuntime::fetch_all(store.datastore.read_exec(), &sql, &args).await?;
        if rows.len() > MAX_MATCHES {
            return Err(refusal(refusal::EXEC_SOURCE_CATALOG_MATCH));
        }
        for row in rows {
            matches
                .entry(row.i64("sequence")?)
                .or_default()
                .push(CatalogPathMatch {
                    folder_id: row.opt_text("folder_id")?,
                    relative_path: row.text("suffix")?,
                });
        }
    }
    Ok(matches)
}

fn path_matches_sql(keys: usize) -> String {
    // One row per spelling leaves a plain equality, which the path index serves
    // in both engines. Postgres needs a bitmap for an OR of two paths.
    let placeholders = vec!["(CAST({} AS BIGINT), CAST({} AS TEXT), CAST({} AS BIGINT))"; keys];
    format!(
        "WITH wanted(sequence, path, file_size) AS (VALUES {})
         SELECT w.sequence, substr(m.file_path, length(rtrim(r.path, '/')) + 2) AS suffix, b.folder_id
         FROM wanted w CROSS JOIN library_roots r
         JOIN media_files m ON m.file_path = rtrim(r.path, '/') || '/' || w.path
                           AND m.size_bytes = w.file_size
         LEFT JOIN ps_intake_library_drive_bindings b ON b.drive_id = {{}} AND b.root_id = r.id
         LIMIT {{}}",
        placeholders.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};

    use super::*;

    on_both_engines_with_catalog!(catalog_archive_queries_use_media_path_index);

    async fn catalog_archive_queries_use_media_path_index(harness: &Harness) {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            let datastore = &harness.datastore;
            let postgres = harness.postgres_engine();
            let range = || sample_window_args(postgres, "/fixtures/", "/fixtures0", "/fixtures/");
            let mut tx = if let StoreDatastore::Postgres { pool } = datastore {
                let mut tx = SqlTx::Postgres(pool.begin().await.unwrap());
                // An empty table makes every plan cost the same. Give the
                // planner a catalog where only the path index is cheap.
                for setting in [
                    "INSERT INTO library_roots (id, library_id, path, normalized_path,
                        is_default, created_at, updated_at)
                     VALUES ('plan-root', 'movie_default_library', '/fixtures', '/fixtures',
                        false, now(), now())",
                    "INSERT INTO titles (id, library_id, root_folder_id, name, facet, created_at)
                     VALUES ('plan-title', 'movie_default_library', 'plan-root', 'Plan', 'movie',
                        now())",
                    "INSERT INTO media_files (id, title_id, file_path, size_bytes, created_at)
                     SELECT 'plan-' || n, 'plan-title', '/fixtures/' || n || '.mkv', 10, now()
                     FROM generate_series(1, 5000) n",
                    "ANALYZE media_files",
                    "ANALYZE library_roots",
                    "SET LOCAL enable_seqscan = off",
                    "SET LOCAL enable_bitmapscan = off",
                    "SET LOCAL enable_sort = off",
                ] {
                    SqlRuntime::execute(SqlExec::Tx(&mut tx), setting, &[])
                        .await
                        .unwrap();
                }
                Some(tx)
            } else {
                None
            };
            for (sql, args, sqlite_condition) in [
                (
                    sample_window_sql(postgres, false),
                    range(),
                    "(file_path>? AND file_path<?)",
                ),
                (
                    sample_window_sql(postgres, true),
                    range(),
                    "(file_path>? AND file_path<?)",
                ),
                (
                    path_matches_sql(2),
                    vec![
                        SqlArg::I64(1),
                        text("Title/Épisode.mkv"),
                        SqlArg::I64(10),
                        SqlArg::I64(1),
                        text("Title/E\u{301}pisode.mkv"),
                        SqlArg::I64(10),
                        text("drive"),
                        SqlArg::I64(20),
                    ],
                    "(file_path=?)",
                ),
            ] {
                let (exec, explain, column) = if let Some(tx) = tx.as_mut() {
                    (SqlExec::Tx(tx), "EXPLAIN", "QUERY PLAN")
                } else {
                    (datastore.read_exec(), "EXPLAIN QUERY PLAN", "detail")
                };
                let plan = SqlRuntime::fetch_all(exec, &format!("{explain} {sql}"), &args)
                    .await
                    .unwrap()
                    .iter()
                    .map(|row| row.text(column).unwrap())
                    .collect::<Vec<_>>()
                    .join("\n");
                if tx.is_some() {
                    assert!(plan.contains("media_files_file_path_key"), "{plan}");
                    assert!(
                        plan.contains("Index Cond: (") && plan.contains("file_path"),
                        "{plan}"
                    );
                    assert!(
                        !plan.contains("Seq Scan on media_files") && !plan.contains("Sort Key:"),
                        "{plan}"
                    );
                } else {
                    assert!(plan.contains(sqlite_condition), "{plan}");
                    assert!(!plan.contains("USE TEMP B-TREE"), "{plan}");
                }
            }
        })
        .await
        .expect("catalog query plans finish");
    }
}
