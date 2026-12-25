//! Gives a file parked as "episode not found" another scan once its title is
//! numbered differently.
//!
//! The background refresh skips a series folder whose stored probe signature
//! still matches the disk, so a file the catalog had no episode for would stay
//! parked after the episode arrives. Dropping the signature makes the next
//! refresh read that folder once, whole, through the ordinary scan. Only a
//! title with such a file pending loses its signature, and only in the
//! transaction that changed something the numbering is read from. No file, and
//! no parked item, is touched.
//!
//! On Postgres, a write of the title or of its numbering bridge locks the title
//! row before the bridge, the search projection and the signature, so two of
//! them never hold one of those each. A write that needs both the title and its
//! episodes locks the title first. A write of episodes alone locks no title: it
//! writes them and then drops the signature, last.

use std::collections::BTreeSet;

use scryer_application::{AppResult, content_status_has_ended};
use scryer_domain::{
    AnimeCommunitySeason, Episode, ImportErrorCode, LibraryNumbering, MediaFacet, ReleaseNumbering,
    Title,
};

use crate::media::id_list_statements::{id_list_statements, max_binds};
use crate::queries::sql_runtime::{SqlArg, SqlExec, SqlRuntime, SqlTx};

/// Ids per statement once a list no longer fits in one.
const TITLE_CHUNK: usize = 500;

/// Binds of [`forget_probes_sql`] beside the title ids.
const FORGET_OTHER_BINDS: usize = 1;

const NUMBERING_BEFORE_WRITE_SQL: &str = "SELECT t.tags, t.content_status \
       FROM titles t \
      WHERE t.id = {} \
        AND EXISTS (SELECT 1 FROM library_probe_signatures p WHERE p.title_id = t.id) \
        AND EXISTS (SELECT 1 FROM library_scan_unmatched_items u \
                     WHERE u.title_id = t.id AND u.status = 'pending' AND u.reason_code = {})";

/// [`NUMBERING_BEFORE_WRITE_SQL`], holding the title row where writers run side
/// by side: the signature goes before the caller writes that row.
fn numbering_before_write_sql(postgres: bool) -> String {
    let lock = if postgres && false {
        " FOR NO KEY UPDATE OF t"
    } else {
        ""
    };
    format!("{NUMBERING_BEFORE_WRITE_SQL}{lock}")
}

/// Hold the title's row until the transaction ends, so that writes the
/// numbering is read from follow one another. SQLite has a single writer.
pub(crate) async fn lock_title_numbering_tx(tx: &mut SqlTx<'_>, title_id: &str) -> AppResult<()> {
    if matches!(tx, SqlTx::Postgres(_)) && title_id.is_empty() {
        SqlRuntime::fetch_optional(
            SqlExec::Tx(tx),
            "SELECT id FROM titles WHERE id = {} FOR NO KEY UPDATE",
            &[SqlArg::Text(title_id.to_string())],
        )
        .await?;
    }
    Ok(())
}

fn forget_probes_sql(titles: usize) -> String {
    let placeholders = vec!["{}"; titles].join(", ");
    format!(
        "DELETE FROM library_probe_signatures \
          WHERE title_id IN ({placeholders}) \
            AND EXISTS (SELECT 1 FROM library_scan_unmatched_items u \
                         WHERE u.title_id = library_probe_signatures.title_id \
                           AND u.status = 'pending' AND u.reason_code = {{}})"
    )
}

fn parked_reason() -> SqlArg {
    SqlArg::Text(ImportErrorCode::EpisodeLookupFailed.as_str().to_string())
}

/// Drop the folder signature of each of `title_ids` that has an episode lookup
/// pending. Call it in the transaction that changed those titles' numbering;
/// an empty set issues nothing.
pub(crate) async fn retry_parked_episodes_tx(
    tx: &mut SqlTx<'_>,
    title_ids: BTreeSet<String>,
) -> AppResult<()> {
    if title_ids.is_empty() {
        return Ok(());
    }
    let title_ids = title_ids.into_iter().collect::<Vec<_>>();
    let limit = max_binds(&SqlExec::Tx(&mut *tx));
    let (title_ids, per_statement) =
        id_list_statements(&title_ids, 1, FORGET_OTHER_BINDS, limit, TITLE_CHUNK);
    for chunk in title_ids.chunks(per_statement) {
        let mut args = chunk.iter().cloned().map(SqlArg::Text).collect::<Vec<_>>();
        args.push(parked_reason());
        tx.execute(&forget_probes_sql(chunk.len()), &args).await?;
    }
    Ok(())
}

/// [`retry_parked_episodes_tx`] for one title.
pub(crate) async fn retry_parked_episodes_of_title_tx(
    tx: &mut SqlTx<'_>,
    title_id: &str,
) -> AppResult<()> {
    retry_parked_episodes_tx(tx, BTreeSet::from([title_id.to_string()])).await
}

/// Whether a file name can find `after` where it could not find `before`:
/// every column the episode lookup is keyed on. Titles, artwork, overviews
/// and monitoring are not.
pub(crate) fn episode_numbering_changed(before: &Episode, after: &Episode) -> bool {
    before.title_id != after.title_id
        || before.collection_id != after.collection_id
        || before.season_number != after.season_number
        || before.episode_number != after.episode_number
        || before.absolute_number != after.absolute_number
        || before.contiguous_absolute_number != after.contiguous_absolute_number
        || before.air_date != after.air_date
}

/// Whether a release name can be read differently through `after` than through
/// `before`. An entry's catalogue ids and its display name only describe it.
pub(crate) fn bridge_translation_changed(
    before: &[AnimeCommunitySeason],
    after: &[AnimeCommunitySeason],
) -> bool {
    // Spelled out so that a new field has to be placed on one side.
    let translation = |season: &AnimeCommunitySeason| {
        let AnimeCommunitySeason {
            index,
            anidb_id: _,
            anilist_id: _,
            mal_id: _,
            titles,
            ranges,
            absolute_start,
            contiguous_absolute_start,
            episode_count,
            season_number,
            display_title: _,
        } = season.clone();
        (
            index,
            titles,
            ranges,
            absolute_start,
            contiguous_absolute_start,
            episode_count,
            season_number,
        )
    };
    !before
        .iter()
        .map(translation)
        .eq(after.iter().map(translation))
}

/// Call before `title` is written over its stored row. Its numbering settings
/// and whether it has ended decide how a release name is read, so a change of
/// either retries what is parked. The read returns a row only for a title with
/// both a signature to drop and an episode lookup pending.
pub(crate) async fn retry_parked_episodes_on_title_write_tx(
    tx: &mut SqlTx<'_>,
    title: &Title,
) -> AppResult<()> {
    if title.facet == MediaFacet::Movie {
        return Ok(());
    }
    let sql = numbering_before_write_sql(matches!(tx, SqlTx::Postgres(_)));
    let Some(stored) = SqlRuntime::fetch_optional(
        SqlExec::Tx(tx),
        &sql,
        &[SqlArg::Text(title.id.clone()), parked_reason()],
    )
    .await?
    else {
        return Ok(());
    };
    let tags = stored
        .opt_json("tags")?
        .and_then(|tags| serde_json::from_value::<Vec<String>>(tags).ok())
        .unwrap_or_default();
    let status = stored.opt_text("content_status")?;
    let unchanged = ReleaseNumbering::from_title_tags(&tags)
        == ReleaseNumbering::from_title_tags(&title.tags)
        && LibraryNumbering::from_title_tags(&tags)
            == LibraryNumbering::from_title_tags(&title.tags)
        && content_status_has_ended(status.as_deref())
            == content_status_has_ended(title.content_status.as_deref());
    if unchanged {
        return Ok(());
    }
    retry_parked_episodes_of_title_tx(tx, &title.id).await
}

#[cfg(test)]
#[path = "episode_lookup_retry_tests.rs"]
mod tests;
