//! Movies whose measured duration does not fit the official runtime.

use std::collections::HashMap;

use scryer_domain::{LibraryPermission, User};

use super::duration::{
    DurationSuspectReason, DurationVerdict, duration_fingerprint, duration_verdict,
};
use super::duration_page::DurationCursor;
use crate::{AppResult, AppUseCase};

/// Page size when the caller names none.
pub const DURATION_PAGE_DEFAULT: usize = 50;
/// Largest page.
pub const DURATION_PAGE_MAX: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationSuspect {
    pub title_id: String,
    pub title_name: String,
    pub year: Option<i32>,
    pub folder_path: Option<String>,
    pub verdict: DurationVerdict,
    pub fingerprint: String,
}

/// A page of suspects. It can hold fewer items than asked for, even none,
/// while `next` is set: the rule accepts some candidates.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DurationSuspectPage {
    pub items: Vec<DurationSuspect>,
    /// Opaque cursor of the next page.
    pub next: Option<String>,
}

impl AppUseCase {
    /// Computed on each call with two reads, whatever the page holds: the
    /// candidate titles, then their files. The second is skipped when the
    /// caller does not show the items.
    pub async fn duration_suspects(
        &self,
        actor: &User,
        library_id: &str,
        reason: Option<DurationSuspectReason>,
        first: Option<usize>,
        after: Option<&str>,
        with_items: bool,
    ) -> AppResult<DurationSuspectPage> {
        self.require_library_permission(actor, library_id, LibraryPermission::View)
            .await?;
        let first = first
            .unwrap_or(DURATION_PAGE_DEFAULT)
            .clamp(1, DURATION_PAGE_MAX);
        let after = after.map(DurationCursor::decode).transpose()?;
        let titles = &self.services.catalog.titles;
        let mut candidates = titles
            .list_duration_candidates(library_id, after.as_ref(), first + 1)
            .await?;
        let more = candidates.len() > first;
        candidates.truncate(first);
        let next = candidates
            .last()
            .filter(|_| more)
            .map(|candidate| candidate.cursor.encode());
        if !with_items || candidates.is_empty() {
            return Ok(DurationSuspectPage {
                items: Vec::new(),
                next,
            });
        }

        let ids = candidates
            .iter()
            .map(|candidate| candidate.cursor.title_id.clone())
            .collect::<Vec<_>>();
        let mut files = HashMap::<String, Vec<_>>::new();
        for row in titles.list_duration_files(&ids).await? {
            files.entry(row.title_id).or_default().push(row.file);
        }
        let items = candidates
            .into_iter()
            .filter_map(|candidate| {
                let names = std::iter::once(&candidate.title_name)
                    .chain(&candidate.aliases)
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                let files = files.remove(&candidate.cursor.title_id)?;
                let verdict = duration_verdict(Some(candidate.runtime_minutes), &names, &files)?;
                if reason.is_some_and(|reason| reason != verdict.reason) {
                    return None;
                }
                let DurationCursor { title_id, year, .. } = candidate.cursor;
                let fingerprint =
                    duration_fingerprint(&title_id, &candidate.title_name, year, &verdict);
                Some(DurationSuspect {
                    title_id,
                    title_name: candidate.title_name,
                    year,
                    folder_path: candidate.folder_path,
                    verdict,
                    fingerprint,
                })
            })
            .collect();
        Ok(DurationSuspectPage { items, next })
    }
}
