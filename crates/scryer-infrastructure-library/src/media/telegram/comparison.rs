//! Only the saved Telegram projection is writable here. Replaying an event
//! after restart is safe because each item records its own catalog watermark.
use super::{history::release, terms};
use crate::{
    media::catalog_local_facts::CatalogLocalFactsStore,
    queries::sql_runtime::{SqlArg, SqlRow, SqlRuntime, StoreDatastore},
};
use SqlArg::{I64, OptText, Text};
use scryer_application::{
    AppResult,
    catalog_sources::LocalFactsRequest,
    telegram::{refusal::*, *},
};
use scryer_domain::MediaFacet;

const EVENT_PAGE: usize = 128;
const FIELDS: &str = "f.channel_id, f.message_id, f.revision, f.parsed, f.parts, f.part_number,
    f.part_total, f.status";

// There is no operator-confirmation field in the Telegram schema. Only
// replace a saved link when it carries a catalog watermark and one of the
// exact linked outcomes produced by ComparisonInput::decide. Preserve any
// other provenance, including legacy links, across every automatic pass.
pub(super) const REPLACEABLE: &str = "(
    (f.matched_title_id IS NULL AND COALESCE(f.episode_ids, '[]') = '[]')
    OR (f.checked_sequence IS NOT NULL AND (
        (f.situation = 'OWNED' AND f.match_reason = 'TELEGRAM_LINKED_FILE')
        OR (f.situation = 'MISSING' AND f.match_reason = 'TELEGRAM_NO_LINKED_FILE')
        OR (f.situation = 'BETTER' AND f.match_reason = 'TELEGRAM_HIGHER_RESOLUTION')
    )))";

// All expressions are internal SQL fragments. Evaluate the guard against
// the row being written, including when another writer won the race.
pub(super) fn invalidate(changed: &str, state: &str, reason: &str) -> String {
    let reset = format!("({changed}) AND {REPLACEABLE}");
    format!(
        "revision = f.revision + CASE WHEN {changed} THEN 1 ELSE 0 END,
        checked_sequence = CASE WHEN {reset} THEN NULL ELSE f.checked_sequence END,
        matched_title_id = CASE WHEN {reset} THEN NULL ELSE f.matched_title_id END,
        episode_ids = CASE WHEN {reset} THEN NULL ELSE f.episode_ids END,
        file_kind = CASE WHEN {reset} THEN 'UNKNOWN' ELSE f.file_kind END,
        situation = CASE WHEN {reset} THEN {state} ELSE f.situation END,
        match_reason = CASE WHEN {reset} THEN {reason} ELSE f.match_reason END"
    )
}

fn mask(disabled: &[MediaFacet]) -> i64 {
    disabled.iter().fold(0, |mask, facet| {
        mask | match facet {
            MediaFacet::Movie => 1,
            MediaFacet::Series => 2,
            MediaFacet::Anime => 4,
        }
    })
}

pub(super) fn pending_query() -> String {
    format!(
        "SELECT {FIELDS} FROM ps_telegram_files f
        WHERE f.account_id = {{}} AND f.status <> 'PART' AND f.checked_sequence IS NULL
        AND {REPLACEABLE}
        ORDER BY f.channel_id, f.message_id LIMIT {COMPARISON_PAGE}"
    )
}

pub(super) async fn compare_page(
    db: &StoreDatastore,
    cursor: &mut ComparisonCursor,
    disabled: &[MediaFacet],
) -> AppResult<bool> {
    let Some(row) = SqlRuntime::fetch_optional(
        db.read_exec(),
        "SELECT account_id FROM ps_telegram_account WHERE id = 1 AND account_id IS NOT NULL",
        &[],
    )
    .await?
    else {
        return Ok(false);
    };
    let owner = row.i64("account_id")?;
    if upgrade_saved_page(db, owner).await? {
        return Ok(true);
    }
    let head = SqlRuntime::fetch_optional(
        db.read_exec(),
        "SELECT sequence FROM domain_events ORDER BY sequence DESC LIMIT 1",
        &[],
    )
    .await?
    .map(|r| r.i64("sequence"))
    .transpose()?
    .unwrap_or_default();
    if cursor.owner != Some(owner) {
        let first = SqlRuntime::fetch_optional(db.read_exec(),
            "SELECT checked_sequence FROM ps_telegram_files WHERE account_id = {} AND status <> 'PART'
             AND checked_sequence IS NOT NULL ORDER BY checked_sequence LIMIT 1", &[I64(owner)]).await?;
        cursor.sequence = first
            .map(|r| r.i64("checked_sequence"))
            .transpose()?
            .unwrap_or(head);
        cursor.owner = Some(owner);
    }

    let pending = pending_query();
    let mut rows = SqlRuntime::fetch_all(db.read_exec(), &pending, &[I64(owner)]).await?;
    if rows.is_empty() {
        // Index seeks for the other masks, including re-enabling a facet.
        let sql = format!(
            "SELECT {FIELDS} FROM ps_telegram_files f
            WHERE f.account_id = {{}} AND f.status = 'COMPLETE'
            AND {REPLACEABLE}
            AND f.facet_mask IN ({{}},{{}},{{}},{{}},{{}},{{}},{{}})
            ORDER BY f.facet_mask, f.channel_id, f.message_id LIMIT {COMPARISON_PAGE}"
        );
        let mut args = vec![I64(owner)];
        args.extend((0..8).filter(|n| *n != mask(disabled)).map(I64));
        rows = SqlRuntime::fetch_all(db.read_exec(), &sql, &args).await?;
    }
    if rows.is_empty() && cursor.sequence < head {
        // Keep the idle cursor in memory. Do not advance it past a full
        // page of matches: a single series may own thousands of releases.
        let events = SqlRuntime::fetch_all(
            db.read_exec(),
            &format!(
                "SELECT sequence, title_id, event_type FROM domain_events
                WHERE sequence > {{}} AND sequence <= {{}} ORDER BY sequence LIMIT {EVENT_PAGE}"
            ),
            &[I64(cursor.sequence), I64(head)],
        )
        .await?;
        let mut ids = std::collections::BTreeMap::new();
        for event in &events {
            if matches!(
                event.text("event_type")?.as_str(),
                "title_added"
                    | "title_updated"
                    | "title_deleted"
                    | "title_rematched"
                    | "title_moved"
                    | "metadata_hydration_updated"
                    | "media_file_imported"
                    | "media_file_analyzed"
                    | "media_file_renamed"
                    | "media_file_reassigned"
                    | "media_file_deleted"
                    | "media_file_restored"
                    | "media_file_upgraded"
                    | "film_file_linked"
                    | "film_file_link_broken"
                    | "film_file_link_cleared"
                    | "import_completed"
                    | "library_scan_title_discovered"
                    | "library_scan_delta_recorded"
            ) && let Some(id) = event.opt_text("title_id")?
            {
                ids.insert(id, event.i64("sequence")?);
            }
        }
        let end = events
            .last()
            .map(|r| r.i64("sequence"))
            .transpose()?
            .unwrap_or(head);
        if !ids.is_empty() {
            // Compare each item's watermark to the latest change of that
            // title, not the end of the event page. This matters on replay.
            let changed =
                vec!["SELECT CAST({} AS TEXT) AS tid, CAST({} AS BIGINT) AS seq"; ids.len()]
                    .join(" UNION ALL ");
            let sql = format!("SELECT {FIELDS} FROM ({changed}) e
                CROSS JOIN ps_telegram_candidates c CROSS JOIN ps_telegram_files f
                WHERE c.account_id = {{}} AND c.title_id = e.tid AND c.checked_sequence < e.seq
                  AND f.account_id = c.account_id AND f.channel_id = c.channel_id AND f.message_id = c.message_id
                  AND f.status = 'COMPLETE' AND f.revision = c.revision AND {REPLACEABLE}
                UNION ALL SELECT {FIELDS} FROM ({changed}) e
                CROSS JOIN title_search_terms s CROSS JOIN ps_telegram_files f
                WHERE s.title_id = e.tid AND s.term_kind IN ('name','alias','tagged_alias')
                  AND f.account_id = {{}} AND f.status = 'COMPLETE' AND f.lookup_form IN (s.match_term, s.literal_term)
                  AND f.checked_sequence < e.seq AND {REPLACEABLE} LIMIT {COMPARISON_PAGE}");
            let mut args = Vec::new();
            for (id, seq) in ids {
                args.extend([Text(id), I64(seq)]);
            }
            args.push(I64(owner));
            args.extend_from_within(..);
            rows = SqlRuntime::fetch_all(db.read_exec(), &sql, &args).await?;
            let mut seen = std::collections::HashSet::new();
            let mut unique = Vec::new();
            for row in rows {
                if seen.insert((row.i64("channel_id")?, row.i64("message_id")?)) {
                    unique.push(row);
                }
            }
            rows = unique;
        }
        if rows.is_empty() {
            cursor.sequence = end;
            return Ok(end < head);
        }
    }
    if rows.is_empty() {
        return Ok(false);
    }
    apply(db, owner, rows, disabled, head).await?;
    Ok(true)
}

async fn apply(
    db: &StoreDatastore,
    owner: i64,
    rows: Vec<SqlRow>,
    disabled: &[MediaFacet],
    head: i64,
) -> AppResult<()> {
    let mut inputs = Vec::with_capacity(rows.len());
    for row in &rows {
        let status = row.text("status")?;
        let parsed = release(row, &status, row.i64("parts")?)?;
        inputs.push(ComparisonInput::new(parsed, status));
    }
    let mut requests = Vec::new();
    let mut editions = Vec::new();
    let mut spans = Vec::new();
    for input in &inputs {
        let start = requests.len();
        let offers = input.offers();
        if start + offers.len() > scryer_application::catalog_sources::LOCAL_FACTS_BATCH_MAX {
            break;
        }
        for offer in offers {
            requests.push(LocalFactsRequest::new(offer, None));
            editions.push(input.edition());
        }
        spans.push(start..requests.len());
    }
    let facts = CatalogLocalFactsStore::new(db.clone())
        .collect_telegram(&requests, &editions, disabled)
        .await
        .map_err(|_| refused(STORE))?;
    if facts.len() != requests.len() {
        return Err(refused(STORE));
    }
    let mut candidates = std::collections::HashMap::new();
    let page_len = spans.len();
    let mut args = vec![I64(head), I64(mask(disabled))];
    for ((row, input), span) in rows.iter().zip(&inputs).zip(spans) {
        let item_facts = &facts[span];
        let result = input.decide(item_facts)?;
        // Keep losing candidates too: a removal or rename may resolve an
        // ambiguity after the term disappears from the catalog projection.
        let titles: std::collections::BTreeSet<_> = item_facts
            .iter()
            .flat_map(|f| f.titles().iter().map(|t| t.title_id.clone()))
            .collect();
        if !titles.is_empty() {
            candidates.insert((row.i64("channel_id")?, row.i64("message_id")?), titles);
        }
        args.extend([
            I64(row.i64("channel_id")?),
            I64(row.i64("message_id")?),
            I64(row.i64("revision")?),
            Text(result.situation.into()),
            Text(result.reason.into()),
            Text(result.kind.into()),
            OptText(result.title_id),
            Text(serde_json::to_string(&result.episode_ids).map_err(|_| refused(STORE))?),
            OptText(
                (!item_facts.is_empty() && input.form.len() <= 2048).then(|| input.form.clone()),
            ),
        ]);
    }
    let values = vec!["SELECT CAST({} AS BIGINT) AS cid, CAST({} AS BIGINT) AS mid, CAST({} AS BIGINT) AS rev,
        CAST({} AS TEXT) AS state, CAST({} AS TEXT) AS reason, CAST({} AS TEXT) AS kind,
        CAST({} AS TEXT) AS tid, CAST({} AS TEXT) AS episodes, CAST({} AS TEXT) AS form"; page_len].join(" UNION ALL ");
    args.push(I64(owner));
    let sql = format!(
        "UPDATE ps_telegram_files AS f SET checked_sequence = {{}}, facet_mask = {{}},
        revision = revision + 1, situation = batch.state, match_reason = batch.reason, file_kind = batch.kind,
        matched_title_id = batch.tid, episode_ids = batch.episodes, lookup_form = batch.form
        FROM ({values}) AS batch WHERE account_id = {{}} AND channel_id = batch.cid
        AND message_id = batch.mid AND revision = batch.rev AND status <> 'PART' AND {REPLACEABLE}
        RETURNING channel_id, message_id, revision, item_id"
    );
    SqlRuntime::run_in_transaction(db, "telegram_comparison", move |tx| {
        let (args, sql, candidates) = (args.clone(), sql.clone(), candidates.clone());
        Box::pin(async move {
            use crate::queries::sql_runtime::SqlExec;
            let saved = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
            let mut links = Vec::new();
            let mut term_ids = Vec::new();
            for row in saved {
                term_ids.push(Text(row.text("item_id")?));
                let key = (row.i64("channel_id")?, row.i64("message_id")?);
                if let Some(titles) = candidates.get(&key) {
                    for (slot, id) in titles.iter().enumerate() {
                        links.push(vec![I64(owner), I64(key.0), I64(key.1), I64(slot as i64),
                            I64(row.i64("revision")?), Text(id.clone()), I64(head)]);
                    }
                }
            }
            terms::refresh(tx, &term_ids).await?;
            SqlRuntime::execute_batch_insert(tx, "INSERT INTO ps_telegram_candidates
                (account_id, channel_id, message_id, slot, revision, title_id, checked_sequence)",
                7, links, "ON CONFLICT(account_id, channel_id, message_id, slot) DO UPDATE SET
                    revision = excluded.revision, title_id = excluded.title_id, checked_sequence = excluded.checked_sequence").await?;
            Ok(())
        })
    }).await
}

// Older history has no search projection, edition or episode span. Re-read
// saved metadata once, in channel order, without contacting Telegram or
// changing the history cursor, message bytes or a deletion marker.
async fn upgrade_saved_page(db: &StoreDatastore, owner: i64) -> AppResult<bool> {
    use crate::queries::sql_runtime::{SqlExec, SqlTx};
    let mut rows = SqlRuntime::fetch_all(
        db.read_exec(),
        "SELECT channel_id, media, part_key, item_id, status FROM ps_telegram_files WHERE account_id = {}
         AND item_id IS NULL AND channel_id = (SELECT channel_id FROM ps_telegram_files
            WHERE account_id = {} AND item_id IS NULL ORDER BY channel_id, message_id LIMIT 1)
         ORDER BY message_id LIMIT 40",
        &[I64(owner), I64(owner)],
    )
    .await?;
    if rows.is_empty() {
        // Previously projected rows used owner:channel:message. A prefix
        // seek leaves no scan or watermark write once all keys are current.
        rows = SqlRuntime::fetch_all(
            db.read_exec(),
            "SELECT channel_id, media, part_key, item_id, status FROM ps_telegram_files
             WHERE item_id >= {} AND item_id < {} ORDER BY item_id LIMIT 40",
            &[Text(format!("{owner}:")), Text(format!("{owner};"))],
        )
        .await?;
    }
    let Some(first) = rows.first() else {
        return Ok(false);
    };
    let channel = first.i64("channel_id")?;
    let mut keys = std::collections::HashSet::new();
    let mut messages = Vec::new();
    let mut old_ids = Vec::new();
    for row in rows {
        if row.i64("channel_id")? != channel {
            break;
        }
        keys.extend(row.opt_text("part_key")?);
        old_ids.extend(row.opt_text("item_id")?.map(Text));
        messages.push((row.text("media")?, row.text("status")? == DELETED));
    }
    let files = tokio::task::spawn_blocking(move || {
        let mut live = Vec::new();
        let mut files = Vec::new();
        for (raw, deleted) in messages {
            let file = serde_json::from_str(&raw).map_err(|_| refused(STORE))?;
            if deleted {
                files.push(analyze_file(file));
            } else {
                live.push(file);
            }
        }
        files.extend(analyze_files(live));
        Ok::<_, scryer_application::AppError>(files)
    })
    .await
    .map_err(|_| refused(STORE))??;
    let values = vec![
        "SELECT CAST({} AS BIGINT) AS mid, CAST({} AS TEXT) AS item_key, CAST({} AS TEXT) AS legacy,
        CAST({} AS TEXT) AS parsed_release, CAST({} AS TEXT) AS group_key,
        CAST({} AS BIGINT) AS num, CAST({} AS BIGINT) AS expected";
        files.len()
    ]
    .join(" UNION ALL ");
    let mut args = Vec::new();
    let mut albums = std::collections::HashSet::new();
    for file in files {
        albums.extend(file.media.grouped_id);
        let key = file.part.as_ref().map(|p| p.key.clone());
        keys.extend(key.iter().cloned());
        args.extend([
            I64(file.media.id.into()),
            Text(terms::item_id(owner, channel, &file.media)),
            Text(format!("{owner}:{channel}:{}", file.media.id)),
            Text(serde_json::to_string(&file.parsed).map_err(|_| refused(STORE))?),
            OptText(key),
            SqlArg::OptI64(file.part.as_ref().map(|p| p.number)),
            SqlArg::OptI64(file.part.and_then(|p| p.total)),
        ]);
    }
    args.extend([I64(owner), I64(channel)]);
    // A key-only upgrade keeps the existing comparison and candidate revision.
    let reset = invalidate(
        "f.item_id IS NULL OR f.parsed <> batch.parsed_release OR f.part_key IS NOT NULL OR batch.group_key IS NOT NULL",
        "CASE WHEN f.status = 'DELETED' THEN 'DELETED' ELSE 'UNKNOWN' END",
        "CASE WHEN f.status = 'DELETED' THEN 'TELEGRAM_DELETED' ELSE 'TELEGRAM_PENDING' END",
    );
    let sql = format!(
        "UPDATE ps_telegram_files AS f SET item_id = batch.item_key, parsed = batch.parsed_release,
        part_key = batch.group_key, part_number = batch.num, part_total = batch.expected,
        status = CASE WHEN status = 'DELETED' THEN 'DELETED'
                      WHEN batch.group_key IS NULL THEN 'COMPLETE' ELSE 'PART' END,
        {reset}
        FROM ({values}) AS batch WHERE account_id = {{}} AND channel_id = {{}}
        AND message_id = batch.mid AND (item_id IS NULL OR item_id = batch.legacy) RETURNING item_id"
    );
    SqlRuntime::run_in_transaction(db, "telegram_upgrade_saved", move |tx| {
        let (keys, sql, args) = (keys.clone(), sql.clone(), args.clone());
        let (old_ids, albums) = (old_ids.clone(), albums.clone());
        Box::pin(async move {
            if matches!(tx, SqlTx::Postgres(_)) {
                SqlRuntime::fetch_optional(SqlExec::Tx(tx),
                    "SELECT id FROM ps_telegram_channels WHERE account_id = {} AND id = {} FOR UPDATE",
                    &[I64(owner), I64(channel)]).await?;
            }
            terms::remove_terms(tx, &old_ids).await?;
            let saved = SqlRuntime::fetch_all(SqlExec::Tx(tx), &sql, &args).await?;
            let mut ids = saved.iter().map(|row| row.text("item_id").map(Text)).collect::<AppResult<Vec<_>>>()?;
            super::history::refresh_albums(tx, owner, channel, albums, &mut ids).await?;
            super::history::regroup(tx, owner, channel, keys, ids).await
        })
    }).await?;
    Ok(true)
}
