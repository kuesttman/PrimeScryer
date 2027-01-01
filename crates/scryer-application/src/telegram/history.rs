//! Read a bounded batch of enabled dialogs using a single restored session.
//! Access hashes never leave the account-scoped adapter.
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

const AUTOMATIC_PAGES: usize = 20;
const SHORT_WAIT: u32 = 120;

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
    manual: bool,
    listed: bool,
    refreshed: HashSet<i64>,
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
        let mut work = self.acquire_work(channel.is_none(), channel).await?;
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
        let mut client = self.open(&data)?;
        client.resume_history();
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
            manual: channel.is_some(),
            listed: false,
            refreshed: HashSet::new(),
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

    async fn wait_history(&self, pass: &Pass, seconds: u32) -> AppResult<()> {
        self.flood(pass.revision, seconds).await?;
        if seconds > SHORT_WAIT {
            return Err(refused(FLOOD_WAIT));
        }
        tokio::select! {
            biased;
            _ = pass.cancel.cancelled() => Err(refused(CANCELLED)),
            _ = self.await_limit() => Ok(()),
        }
    }

    async fn read_dialogs(&self, pass: &mut Pass) -> AppResult<()> {
        let mut order: Vec<_> = pass.targets.keys().copied().collect();
        // Only untouched dialogs go first. One read by search keeps high == 0
        // forever and must wait for its turn like any other.
        order.sort_unstable_by_key(|id| (pass.targets[id].cursor != HistoryCursor::default(), *id));
        if let Work::History { channels, .. } = &mut *self.work.lock().await {
            *channels = order.iter().copied().collect();
        }
        let mut stopped = HashMap::<_, Vec<_>>::new();
        let mut outcome = Ok(());
        for (index, id) in order.into_iter().enumerate() {
            if pass.cancel.is_cancelled() {
                outcome = Err(refused(CANCELLED));
                break;
            }
            let mut target = pass.targets.remove(&id).expect("scheduled channel");
            if let Work::History { reading, .. } = &mut *self.work.lock().await {
                *reading = Some(id);
            }
            let result = self.read_channel(pass, &mut target).await;
            if let Work::History {
                reading, channels, ..
            } = &mut *self.work.lock().await
            {
                *reading = None;
                channels.remove(&id);
            }
            if let Err(error) = result {
                let code = error.validation_reason().unwrap_or(STORE);
                if code == FLOOD_WAIT && index > 0 {
                    pass.targets.insert(id, target);
                    outcome = Err(error);
                    break;
                }
                stopped.entry(code).or_default().push(target);
                if !matches!(
                    code,
                    REJECTED
                        | CHANNEL_INACCESSIBLE
                        | CHANNEL_ABSENT
                        | HISTORY_WITHHELD
                        | TIMEOUT
                        | INVALID_RESPONSE
                ) {
                    outcome = Err(error);
                    break;
                }
            }
        }
        // In particular, an entire batch can disappear from the inventory.
        if !pass.cancel.is_cancelled() {
            for (code, targets) in stopped {
                self.store
                    .stop_history(pass.revision, &targets, code)
                    .await?;
            }
        }
        outcome
    }

    // One traversal shared by every missing target. The adapter advances
    // its continuation only after a successful page, including empty pages.
    async fn fetch_history(
        &self,
        pass: &mut Pass,
        channel: i64,
        request: &HistoryRequest,
    ) -> AppResult<HistoryPage> {
        loop {
            if pass.cancel.is_cancelled() {
                return Err(refused(CANCELLED));
            }
            if !pass.client.has_peer(channel) {
                if pass.listed {
                    return Err(refused(CHANNEL_ABSENT));
                }
                match pass.client.page(&pass.cancel).await {
                    Ok(page) => {
                        if page.truncated {
                            return Err(refused(TRUNCATED));
                        }
                        pass.listed = !page.more;
                    }
                    Err(Failure {
                        seconds: Some(seconds),
                        ..
                    }) => self.wait_history(pass, seconds).await?,
                    Err(e) => return Err(refused(e.code)),
                }
                continue;
            }
            match pass
                .client
                .history(channel, request.clone(), &pass.cancel)
                .await
            {
                Ok(page) => return Ok(page),
                Err(Failure {
                    seconds: Some(seconds),
                    ..
                }) => self.wait_history(pass, seconds).await?,
                Err(Failure {
                    code: CHANNEL_INACCESSIBLE,
                    ..
                }) => {
                    pass.client.invalidate_peer(channel);
                    if !pass.refreshed.insert(channel) {
                        return Err(refused(CHANNEL_INACCESSIBLE));
                    }
                    pass.listed = false;
                }
                Err(e) => return Err(refused(e.code)),
            }
        }
    }

    async fn read_channel(&self, pass: &mut Pass, target: &mut HistoryTarget) -> AppResult<()> {
        // Revisit only the range committed before this pass. Never request
        // fresh messages again while checking older edits and deletions.
        let previous = target.clone();
        let mut budget = if pass.manual {
            usize::MAX
        } else {
            AUTOMATIC_PAGES
        };
        while budget > 0 {
            budget -= 1;
            let request = HistoryRequest::Window {
                before: if target.cursor.high == 0 {
                    0
                } else {
                    target.cursor.new_before
                },
                above: target.cursor.high,
            };
            let page = self.page_history(pass, target.channel, request).await?;
            let mut cursor = target.cursor.clone();
            if cursor.high == 0 {
                let searched = cursor
                    .new_before
                    .max(cursor.old_before)
                    .max(cursor.document_before)
                    != 0;
                if page.newest == 0 || searched {
                    return self
                        .search_channel(pass, target, &previous, page.newest, budget)
                        .await;
                }
                cursor = HistoryCursor {
                    high: page.newest,
                    old_before: page.oldest,
                    document_before: page.oldest,
                    ..Default::default()
                };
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
        while budget > 0 && !target.cursor.exhausted {
            budget -= 1;
            let mut cursor = target.cursor.clone();
            let request = if cursor.videos_done {
                HistoryRequest::Documents {
                    before: cursor.document_before,
                }
            } else {
                HistoryRequest::Videos {
                    before: cursor.old_before,
                }
            };
            let mut page = self.page_history(pass, target.channel, request).await?;
            if cursor.videos_done {
                if page.oldest == 0 {
                    cursor.exhausted = true;
                } else {
                    cursor.document_before = page.oldest;
                    let ids: Vec<_> = page.files.iter().map(|f| f.id).collect();
                    let known = self.store.known_messages(target, &ids).await?;
                    page.files.retain(|f| !known.contains(&f.id));
                }
            } else if page.oldest == 0 {
                cursor.videos_done = true;
            } else {
                cursor.old_before = page.oldest;
            }
            self.album_photos(pass, target.channel, &mut page.files)
                .await?;
            self.commit_page(pass, target, cursor, page).await?;
        }
        if previous.cursor.high != 0 {
            self.recheck(pass, target, &previous).await?;
        }
        Ok(())
    }

    // Each index descends from its newest message to the mark it already
    // covered. Files and position are saved together and the mark only moves
    // at the end, so an interruption resumes the same descent and never takes
    // the files saved on the way for the covered range.
    async fn search_channel(
        &self,
        pass: &mut Pass,
        target: &mut HistoryTarget,
        previous: &HistoryTarget,
        window: i32,
        mut budget: usize,
    ) -> AppResult<()> {
        // Keep a standing warning out of the page commits. An idle retry must
        // not clear it just to write it again.
        let warned = target
            .stop_reason
            .take_if(|reason| *reason == HISTORY_WITHHELD);
        let from_top = previous.cursor.exhausted && previous.cursor.new_before == 0;
        let mut documents = previous.cursor.videos_done && !from_top;
        let mut complete = false;
        while budget > 0 && !complete {
            budget -= 1;
            let mut cursor = target.cursor.clone();
            let before = cursor.new_before;
            let (request, covered) = if documents {
                (HistoryRequest::Documents { before }, cursor.document_before)
            } else {
                (HistoryRequest::Videos { before }, cursor.old_before)
            };
            let mut page = self.page_history(pass, target.channel, request).await?;
            page.files.retain(|f| f.id > covered);
            let ids: Vec<_> = page.files.iter().map(|f| f.id).collect();
            let known = self.store.known_messages(target, &ids).await?;
            page.files.retain(|f| !known.contains(&f.id));
            let head = cursor.pending_high.max(page.newest).max(covered);
            if page.oldest > covered {
                cursor.pending_high = head;
                cursor.new_before = page.oldest;
                cursor.videos_done = documents;
            } else {
                cursor.pending_high = 0;
                cursor.new_before = 0;
                cursor.videos_done = true;
                if documents {
                    cursor.document_before = head;
                    cursor.exhausted = true;
                    complete = true;
                } else {
                    cursor.old_before = head;
                    documents = true;
                }
            }
            self.album_photos(pass, target.channel, &mut page.files)
                .await?;
            self.commit_page(pass, target, cursor, page).await?;
        }
        let mut cursor = target.cursor.clone();
        let newest = cursor.old_before.max(cursor.document_before);
        if complete && newest == 0 {
            if target.counted > 0 {
                target.stop_reason = warned;
                return Err(refused(HISTORY_WITHHELD));
            }
            if warned.is_some() {
                target.stop_reason = warned;
                self.commit_page(pass, target, cursor, HistoryPage::default())
                    .await?;
            }
        } else if complete && from_top && window != 0 {
            // The window answered before both searches started, so they cover
            // everything up to its head. The next pass continues from there.
            cursor.high = window.min(newest);
            cursor.old_before = 0;
            cursor.document_before = 0;
            self.commit_page(pass, target, cursor, HistoryPage::default())
                .await?;
        }
        if previous.cursor.exhausted {
            self.recheck(pass, target, previous).await?;
        }
        Ok(())
    }

    async fn page_history(
        &self,
        pass: &mut Pass,
        channel: i64,
        request: HistoryRequest,
    ) -> AppResult<HistoryPage> {
        let mut page = self.fetch_history(pass, channel, &request).await?;
        if pass.cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        if page.files.len() + page.deleted.len() > 100 {
            return Err(refused(INVALID_RESPONSE));
        }
        let bounds = match request {
            HistoryRequest::Window { before, above } => Some((before, above)),
            HistoryRequest::Videos { before } | HistoryRequest::Documents { before } => {
                Some((before, 0))
            }
            _ => None,
        };
        if let Some((before, above)) = bounds {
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

    async fn album_photos(
        &self,
        pass: &mut Pass,
        channel: i64,
        files: &mut [MessageFile],
    ) -> AppResult<()> {
        let mut neighbours = std::collections::BTreeSet::new();
        for file in files.iter() {
            if file.grouped_id.is_some()
                && file.caption.trim().is_empty()
                && file.photo_caption.is_none()
            {
                neighbours.extend((file.id - 9).max(1)..=file.id.saturating_add(9));
            }
        }
        for file in files.iter() {
            neighbours.remove(&file.id);
        }
        let ids: Vec<_> = neighbours.into_iter().collect();
        let mut photos = HashMap::new();
        for chunk in ids.chunks(100) {
            let request = HistoryRequest::Album(chunk.to_vec());
            let page = self.fetch_history(pass, channel, &request).await?;
            for (id, group, caption) in page.photos {
                photos.insert((id, group), caption);
            }
        }
        for file in files {
            if let Some(group) = file.grouped_id
                && file.caption.trim().is_empty()
                && file.photo_caption.is_none()
            {
                file.photo_caption = ((file.id - 9).max(1)..=file.id.saturating_add(9))
                    .find_map(|id| photos.get(&(id, group)).cloned());
            }
        }
        Ok(())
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
