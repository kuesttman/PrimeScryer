//! Search terms belong to one history revision. Refresh them inside the
//! writer's transaction, only for rows that won the revision check.
use crate::queries::{
    sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx},
    title_search::normalize_title_search_text,
};
use scryer_application::AppResult;
use std::collections::BTreeSet;

// Version the local search projection. The unique index also lets us
// revisit pre-caption keys and find album members across page boundaries.
pub(super) fn item_id(
    owner: i64,
    channel: i64,
    file: &scryer_application::telegram::MessageFile,
) -> String {
    let group = file.grouped_id.map(|g| g.to_string()).unwrap_or_default();
    format!("v2:{owner}:{channel}:{group}:{}", file.id)
}

pub(super) async fn remove_terms(tx: &mut SqlTx<'_>, ids: &[SqlArg]) -> AppResult<()> {
    if !ids.is_empty() {
        let slots = vec!["{}"; ids.len()].join(",");
        tx.execute(
            &format!("DELETE FROM ps_telegram_item_terms WHERE item_id IN ({slots})"),
            ids,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn refresh(tx: &mut SqlTx<'_>, ids: &[SqlArg]) -> AppResult<()> {
    let name = if matches!(tx, SqlTx::Postgres(_)) {
        "f.media::json->>'name'"
    } else {
        "json_extract(f.media, '$.name')"
    };
    for batch in ids.chunks(100) {
        let slots = vec!["{}"; batch.len()].join(",");
        let sql = format!(
            "SELECT f.item_id, {name} AS file_name, t.name AS title
             FROM ps_telegram_files f LEFT JOIN titles t ON t.id = f.matched_title_id
             WHERE f.item_id IN ({slots})"
        );
        let files = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, batch).await?;
        let mut rows = Vec::new();
        for file in files {
            let id = file.text("item_id")?;
            let name = normalize_title_search_text(&file.text("file_name")?);
            let title = normalize_title_search_text(&file.opt_text("title")?.unwrap_or_default());
            let terms: BTreeSet<_> = name
                .split_whitespace()
                .chain(title.split_whitespace())
                // Keep even pathological names within PostgreSQL's B-tree
                // entry limit. The search input itself is at most 512 bytes.
                .map(|word| &word[..word.floor_char_boundary(2048)])
                .collect();
            for term in terms {
                rows.push(vec![
                    SqlArg::Text(id.clone()),
                    SqlArg::Text(term.to_owned()),
                ]);
            }
        }
        remove_terms(tx, batch).await?;
        SqlRuntime::execute_batch_insert(
            tx,
            "INSERT INTO ps_telegram_item_terms (item_id, term)",
            2,
            rows,
            "",
        )
        .await?;
    }
    Ok(())
}

// Drive the join from matching ids, even when the account owns the entire
// history. INTERSECT deduplicates items with several hits for one prefix.
pub(super) fn source(sql: &mut String, search: Option<&str>) -> Vec<SqlArg> {
    let Some(query) = search.map(str::trim).filter(|s| !s.is_empty()) else {
        sql.push_str(" FROM ps_telegram_files f");
        return Vec::new();
    };
    let normalized = normalize_title_search_text(query);
    let words: BTreeSet<_> = normalized.split_whitespace().collect();
    let mut args = Vec::new();
    sql.push_str(" FROM (");
    if words.is_empty() {
        sql.push_str("SELECT CAST(NULL AS TEXT) AS item_id WHERE 1 = 0");
    }
    for word in words {
        if !args.is_empty() {
            sql.push_str(" INTERSECT ");
        }
        // The expression keeps SQLite from walking the whole primary key to get
        // the ids in INTERSECT order instead of seeking the term range.
        sql.push_str(
            "SELECT DISTINCT item_id || '' AS item_id FROM ps_telegram_item_terms
             WHERE term >= {} AND term < {}",
        );
        // Normalized words never contain U+10FFFF. Binary/C collation
        // puts that sentinel after every possible suffix in both engines.
        args.push(SqlArg::Text(word.to_owned()));
        args.push(SqlArg::Text(format!("{word}{}", char::MAX)));
    }
    sql.push_str(") hits JOIN ps_telegram_files f ON f.item_id = hits.item_id");
    args
}
