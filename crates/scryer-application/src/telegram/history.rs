//! Read a bounded batch of enabled dialogs using a single restored session.
//! Access hashes never leave the adapter or survive this pass.
use super::{
    refusal::*,
    service::{Completion, Work, WorkGuard},
    *,
};
use crate::AppResult;
use chrono::Duration;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio_util::sync::CancellationToken;

const NEW_PAGES: usize = 4;
const OLD_PAGES: usize = 2;

// SQL selects a bounded page by id, but Telegram presents its peers in
// dialog order. Keep only the unfinished IDs across a rate limit, never
// peer handles, stored cursors or an idle-channel heartbeat.
#[derive(Default)]
struct Rotation {
    after: Option<i64>,
    pending: HashSet<(i64, i64)>,
    last_warning: Option<&'static str>,
}

impl Rotation {
    fn new_warning(&mut self, code: &'static str) -> bool {
        !matches!(code, BUSY | CANCELLED | FLOOD_WAIT)
            && self.last_warning.replace(code) != Some(code)
    }
}

struct Pass {
    revision: i64,
    targets: HashMap<i64, HistoryTarget>,
    client: Box<dyn Client>,
    cancel: CancellationToken,
    guard: WorkGuard,
}

impl TelegramService {
    fn validate_files(filter: &FileFilter) -> AppResult<()> {
        if !matches!(
            filter.situation.as_deref(),
            None | Some(
                "MISSING" | "BETTER" | "OWNED" | "UNKNOWN" | "AMBIGUOUS" | INCOMPLETE | DELETED
            )
        ) || !matches!(
            filter.kind.as_deref(),
            None | Some("MOVIE" | "SERIES" | "ANIME" | "UNKNOWN")
        ) || filter
            .search
            .as_ref()
            .is_some_and(|q| q.len() > 512 || q.contains('\0'))
        {
            return Err(refused(INVALID_REQUEST));
        }
        if !matches!(
            filter.status.as_deref(),
            None | Some(COMPLETE | INCOMPLETE | DELETED)
        ) || !(1..=200).contains(&filter.limit.unwrap_or(50))
            || filter.offset.unwrap_or_default() < 0
        {
            return Err(refused(INVALID_REQUEST));
        }
        Ok(())
    }

    pub async fn files(
        &self,
        channel: impl Into<Option<i64>>,
        filter: FileFilter,
    ) -> AppResult<Vec<FileItem>> {
        Self::validate_files(&filter)?;
        self.store.files(channel.into(), filter).await
    }

    pub async fn file_counts(&self, channel: i64) -> AppResult<FileCounts> {
        self.filtered_counts(Some(channel), FileFilter::default())
            .await
    }

    pub async fn filtered_counts(
        &self,
        channel: Option<i64>,
        filter: FileFilter,
    ) -> AppResult<FileCounts> {
        Self::validate_files(&filter)?;
        self.store.file_counts(channel, filter).await
    }

    pub async fn channel_stats(
        &self,
        ids: &[i64],
        history: bool,
        missing: bool,
    ) -> AppResult<HashMap<i64, ChannelStats>> {
        if ids.len() > 200 {
            return Err(refused(INVALID_REQUEST));
        }
        if ids.is_empty() || !(history || missing) {
            return Ok(HashMap::new());
        }
        let mut stats = self.store.channel_stats(ids, history, missing).await?;
        if history
            && let Work::History {
                reading: Some(id), ..
            } = &*self.work.lock().await
            && let Some(row) = stats.get_mut(id)
        {
            row.progress.reading = true;
        }
        Ok(stats)
    }

    pub async fn history_progress(&self, channel: i64) -> AppResult<HistoryProgress> {
        let mut progress = self.store.history_progress(channel).await?;
        progress.reading = matches!(&*self.work.lock().await, Work::History { reading: Some(id), .. } if *id == channel);
        Ok(progress)
    }

    pub async fn request_history(
        self: &Arc<Self>,
        channel: i64,
    ) -> AppResult<tokio::task::JoinHandle<()>> {
        let pass = self
            .prepare_history(Some(channel), None, self.history_shutdown.child_token())
            .await?
            .ok_or_else(|| refused(INVALID_STATE))?;
        let service = self.clone();
        Ok(tokio::spawn(async move {
            service.finish_history(pass, &mut Rotation::default()).await;
            service.history_wake.notify_one();
        }))
    }

    pub async fn run_history(self: Arc<Self>, shutdown: CancellationToken) {
        let mut rotation = Rotation::default();
        while !shutdown.is_cancelled() {
            match self
                .prepare_history(None, rotation.after, shutdown.child_token())
                .await
            {
                Ok(Some(pass)) => self.finish_history(pass, &mut rotation).await,
                Ok(None) => {
                    if rotation.after.is_none() {
                        rotation.last_warning = None;
                    }
                    rotation.after = None;
                    rotation.pending.clear();
                }
                Err(e) => {
                    let code = e.validation_reason().unwrap_or(STORE);
                    if rotation.new_warning(code) {
                        tracing::warn!(code, "Telegram history pass unavailable");
                    }
                }
            }
            let wait = self.active_wait(self.progress.borrow().wait_until);
            let next = wait.unwrap_or_else(|| self.clock.now() + Duration::minutes(5));
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = self.history_wake.notified(), if wait.is_none() => {},
                _ = self.clock.until(next) => {},
            }
        }
        // A manual pass runs in its own task. Fence new requests, cancel
        // existing ones and drain the slot before the restore worker exits.
        self.history_shutdown.cancel();
        let work = self.work.lock().await;
        if let Work::History { done, .. } = &*work {
            let done = done.clone();
            drop(work);
            let _ = done.wait().await;
        }
    }

    async fn prepare_history(
        self: &Arc<Self>,
        channel: Option<i64>,
        after: Option<i64>,
        cancel: CancellationToken,
    ) -> AppResult<Option<Pass>> {
        let mut work = self.acquire_work(channel.is_none()).await?;
        if cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        let targets = self.store.history_targets(channel, after).await?;
        if targets.is_empty() {
            if let Some(id) = channel {
                let reason = self.store.history_progress(id).await?.stop_reason;
                return Err(refused(match reason.as_deref() {
                    Some(CHANNEL_DISABLED) => CHANNEL_DISABLED,
                    Some(CHANNEL_ABSENT) => CHANNEL_ABSENT,
                    _ => INVALID_STATE,
                }));
            }
            return Ok(None);
        }
        let data = self.credentials().await?;
        if self.waiting() {
            return Err(refused(FLOOD_WAIT));
        }
        if data.session.is_none() || data.revocation_pending {
            return Err(refused(INVALID_STATE));
        }
        let client = self.open(&data)?;
        let done = Completion::default();
        *work = Work::History {
            automatic: channel.is_none(),
            reading: channel,
            cancel: cancel.clone(),
            done: done.clone(),
            channels: targets.iter().map(|t| t.channel).collect(),
        };
        Ok(Some(Pass {
            revision: data.revision,
            cancel,
            client,
            guard: WorkGuard::new(self, done),
            targets: targets.into_iter().map(|t| (t.channel, t)).collect(),
        }))
    }

    async fn finish_history(&self, mut pass: Pass, rotation: &mut Rotation) {
        let next = if pass.targets.len() == 100 {
            pass.targets.keys().max().copied()
        } else {
            None
        };
        if !rotation.pending.is_empty() {
            pass.targets
                .retain(|_, t| rotation.pending.contains(&(t.owner, t.channel)));
            rotation.pending.clear();
        }
        if let Err(e) = self.read_dialogs(&mut pass).await {
            let code = e.validation_reason().unwrap_or(STORE);
            if matches!(code, FLOOD_WAIT | CANCELLED) {
                rotation
                    .pending
                    .extend(pass.targets.values().map(|t| (t.owner, t.channel)));
            }
            if !pass.cancel.is_cancelled() && !pass.targets.is_empty() {
                let remaining: Vec<_> = pass.targets.into_values().collect();
                if self
                    .store
                    .stop_history(pass.revision, &remaining, code)
                    .await
                    .is_err()
                {
                    tracing::warn!("Could not record Telegram history interruption");
                }
            }
            if rotation.new_warning(code) {
                tracing::warn!(code, "Telegram history stopped");
            }
        } else {
            rotation.last_warning = None;
        }
        if rotation.pending.is_empty() {
            rotation.after = next;
        }
        drop(pass.client);
        let mut work = self.work.lock().await;
        *work = Work::Idle;
        pass.guard.finish(None);
    }

    async fn remote<T>(&self, revision: i64, reply: Remote<T>) -> AppResult<T> {
        match reply {
            Ok(value) => Ok(value),
            Err(Failure {
                seconds: Some(seconds),
                ..
            }) => {
                self.flood(revision, seconds).await?;
                Err(refused(FLOOD_WAIT))
            }
            Err(e) => Err(refused(e.code)),
        }
    }

    async fn read_dialogs(&self, pass: &mut Pass) -> AppResult<()> {
        // Walk dialogs once, never once per channel. Peers expire on the next page.
        let initial = pass.targets.len();
        while !pass.targets.is_empty() {
            if pass.cancel.is_cancelled() {
                return Err(refused(CANCELLED));
            }
            let reply = pass.client.page(&pass.cancel).await;
            let page = self.remote(pass.revision, reply).await?;
            for peer in page.channels {
                let Some(mut target) = pass.targets.remove(&peer.id) else {
                    continue;
                };
                if let Work::History { reading, .. } = &mut *self.work.lock().await {
                    *reading = Some(peer.id);
                }
                let result = self.read_channel(pass, &mut target).await;
                if let Work::History { reading, .. } = &mut *self.work.lock().await {
                    *reading = None;
                }
                if let Err(error) = result {
                    let code = error.validation_reason().unwrap_or(STORE);
                    // Retry the interrupted channel first next time. If it
                    // already had the first turn, let the other peers run.
                    if code == FLOOD_WAIT && pass.targets.len() + 1 < initial {
                        pass.targets.insert(peer.id, target);
                        return Err(error);
                    }
                    if !pass.cancel.is_cancelled() {
                        self.store
                            .stop_history(pass.revision, std::slice::from_ref(&target), code)
                            .await?;
                    }
                    if !matches!(
                        code,
                        REJECTED
                            | CHANNEL_INACCESSIBLE
                            | CHANNEL_ABSENT
                            | TIMEOUT
                            | INVALID_RESPONSE
                    ) {
                        return Err(error);
                    }
                }
            }
            if page.truncated {
                return Err(refused(TRUNCATED));
            }
            if !page.more {
                if pass.cancel.is_cancelled() {
                    return Err(refused(CANCELLED));
                }
                let missing: Vec<_> = pass.targets.drain().map(|(_, t)| t).collect();
                self.store
                    .stop_history(pass.revision, &missing, CHANNEL_ABSENT)
                    .await?;
                break;
            }
        }
        Ok(())
    }

    async fn read_channel(&self, pass: &mut Pass, target: &mut HistoryTarget) -> AppResult<()> {
        // Revisit only the range committed before this pass. Never request
        // fresh messages again while checking older edits and deletions.
        let previous = target.clone();
        for _ in 0..NEW_PAGES {
            let request = HistoryRequest::Window {
                before: target.cursor.new_before,
                above: target.cursor.high,
            };
            let page = self.page_history(pass, target.channel, request).await?;
            let mut cursor = target.cursor.clone();
            if cursor.high == 0 {
                if page.newest == 0 {
                    return self.commit_page(pass, target, cursor, page).await;
                }
                cursor.high = page.newest;
                cursor.old_before = page.oldest;
            } else {
                // Do not promote the tentative high watermark until the entire
                // gap has been crossed, even across a restart or a flood wait.
                cursor.pending_high = cursor.pending_high.max(page.newest);
                if page.oldest <= cursor.high.saturating_add(1) {
                    cursor.high = cursor.high.max(cursor.pending_high);
                    cursor.pending_high = 0;
                    cursor.new_before = 0;
                } else {
                    cursor.new_before = page.oldest;
                }
            }
            self.commit_page(pass, target, cursor, page).await?;
            if target.cursor.new_before == 0 {
                break;
            }
        }
        if target.cursor.new_before != 0 {
            return Ok(());
        }
        for _ in 0..OLD_PAGES {
            if target.cursor.exhausted {
                break;
            }
            let request = HistoryRequest::Window {
                before: target.cursor.old_before,
                above: 0,
            };
            let page = self.page_history(pass, target.channel, request).await?;
            let mut cursor = target.cursor.clone();
            if page.oldest == 0 {
                cursor.exhausted = true;
            } else {
                cursor.old_before = page.oldest;
            }
            self.commit_page(pass, target, cursor, page).await?;
        }
        if previous.cursor.high != 0 {
            self.recheck(pass, target, &previous).await?;
        }
        Ok(())
    }

    async fn page_history(
        &self,
        pass: &mut Pass,
        channel: i64,
        request: HistoryRequest,
    ) -> AppResult<HistoryPage> {
        if pass.cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        let reply = pass
            .client
            .history(channel, request.clone(), &pass.cancel)
            .await;
        let mut page = self.remote(pass.revision, reply).await?;
        if pass.cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        if page.files.len() + page.deleted.len() > 100 {
            return Err(refused(INVALID_RESPONSE));
        }
        if let HistoryRequest::Window { before, above } = request {
            if page.newest < page.oldest
                || (page.oldest == 0) != (page.newest == 0)
                || (page.oldest != 0 && page.oldest <= above)
                || (before != 0 && page.newest >= before)
            {
                return Err(refused(INVALID_RESPONSE));
            }
            page.files
                .retain(|f| f.id > above && f.id >= page.oldest && f.id <= page.newest);
            page.deleted.clear();
        }
        let mut seen = HashSet::new();
        page.files.retain(|f| seen.insert(f.id));
        page.deleted.retain(|&id| seen.insert(id));
        Ok(page)
    }

    // Rotate the audit in memory. Restarting it is safe and an idle pass
    // never has to persist a heartbeat or a verification cursor.
    async fn recheck(
        &self,
        pass: &mut Pass,
        target: &mut HistoryTarget,
        previous: &HistoryTarget,
    ) -> AppResult<()> {
        let key = (target.owner, target.channel);
        let before = self.revisits.lock().await.get(&key).copied();
        let stored = self.store.revisit_files(previous, before).await?;
        if stored.is_empty() {
            self.revisits.lock().await.remove(&key);
            return Ok(());
        }
        let ids = stored.iter().map(|m| m.id).collect();
        let next = (stored.len() == 100).then(|| stored[99].id);
        let known: HashMap<_, _> = stored.into_iter().map(|m| (m.id, m)).collect();
        let mut page = self
            .page_history(pass, target.channel, HistoryRequest::Revisit(ids))
            .await?;
        // A revisit requests document IDs only. It provides no new evidence
        // about an adjacent photo that was seen on the history page.
        page.files.retain_mut(|f| {
            known.get(&f.id).is_some_and(|old| {
                if f.grouped_id == old.grouped_id && f.photo_caption.is_none() {
                    f.photo_caption.clone_from(&old.photo_caption);
                }
                old != f
            })
        });
        page.deleted.retain(|id| known.contains_key(id));
        let cursor = target.cursor.clone();
        self.commit_page(pass, target, cursor, page).await?;
        let mut rotation = self.revisits.lock().await;
        if let Some(id) = next {
            rotation.insert(key, id);
        } else {
            rotation.remove(&key);
        }
        Ok(())
    }

    async fn commit_page(
        &self,
        pass: &Pass,
        target: &mut HistoryTarget,
        cursor: HistoryCursor,
        page: HistoryPage,
    ) -> AppResult<()> {
        if cursor == target.cursor
            && page.files.is_empty()
            && page.deleted.is_empty()
            && target.stop_reason.is_none()
        {
            return Ok(());
        }
        let files = if page.files.is_empty() {
            Vec::new()
        } else {
            tokio::task::spawn_blocking(move || analyze_files(page.files))
                .await
                .map_err(|_| refused(INVALID_RESPONSE))?
        };
        if pass.cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        target.cursor = cursor;
        self.store
            .save_history(
                pass.revision,
                target.clone(),
                files,
                page.deleted,
                self.clock.now(),
            )
            .await?;
        self.compare_wake.notify_one();
        target.stop_reason = None;
        Ok(())
    }
}

#[test]
fn repeated_session_failures_warn_only_on_change_or_after_recovery() {
    let mut rotation = Rotation::default();
    assert!(rotation.new_warning(INVALID_SESSION));
    assert!(!rotation.new_warning(INVALID_SESSION));
    assert!(!rotation.new_warning(BUSY));
    assert!(!rotation.new_warning(INVALID_SESSION));
    assert!(rotation.new_warning(STORE));
    assert!(rotation.new_warning(INVALID_SESSION));
    rotation.last_warning = None;
    assert!(rotation.new_warning(INVALID_SESSION));
}
