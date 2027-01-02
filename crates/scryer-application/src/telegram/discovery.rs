use super::{
    refusal::*,
    service::{Completion, Work, WorkGuard},
    *,
};
use crate::AppResult;
use chrono::{DateTime, Duration, Utc};
use std::collections::HashSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

// Recreate only the failed RPC, keeping the page cursor and previous counts.
macro_rules! read {
    ($service:expr, $revision:expr, $cancel:expr, $call:expr) => {{
        loop {
            tokio::select! {
                biased;
                _ = $cancel.cancelled() => return Err(refused(CANCELLED)),
                _ = $service.await_limit() => {}
            }
            match $call.await {
                Ok(value) => break Ok(value),
                Err(Failure {
                    seconds: Some(seconds),
                    ..
                }) => $service.flood($revision, seconds).await?,
                Err(error) => break Err(error.code),
            }
        }
    }};
}

const MAX_WAIT: Duration = Duration::hours(24);

impl TelegramService {
    pub(super) fn active_wait(&self, deadline: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
        let now = self.clock.now();
        // Reject stale or implausible stored deadlines instead of renewing
        // a sliding 24-hour wait on each read.
        deadline.filter(|end| *end > now && *end <= now + MAX_WAIT)
    }

    pub async fn discovery_progress(&self, include_wait: bool) -> AppResult<Progress> {
        let mut progress = self.progress.borrow().clone();
        if include_wait && progress.wait_until.is_none() && !progress.running {
            // Before the first login or refresh after restart, only the
            // database knows the deadline. Never load secrets for this query.
            progress.wait_until = self.store.wait_until().await?;
        }
        progress.wait_until = self.active_wait(progress.wait_until);
        Ok(progress)
    }

    pub(super) async fn flood(&self, revision: i64, seconds: u32) -> AppResult<()> {
        let now = self.clock.now();
        let end = now + Duration::seconds(i64::from(seconds)).min(MAX_WAIT);
        self.progress.send_modify(|p| p.wait_until = Some(end));
        self.store.set_wait_until(revision, end, now).await
    }

    pub(super) fn waiting(&self) -> bool {
        self.progress
            .borrow()
            .wait_until
            .is_some_and(|at| at > self.clock.now())
    }

    pub(super) async fn await_limit(&self) {
        let end = self.progress.borrow().wait_until;
        if let Some(end) = end {
            while self.clock.now() < end {
                self.clock.until(end).await;
            }
            self.progress.send_modify(|p| p.wait_until = None);
        }
    }

    pub(super) async fn failure(&self, revision: i64, code: &'static str) {
        let saved = self
            .store
            .record_error(revision, code, self.clock.now())
            .await;
        self.progress.send_modify(|p| {
            p.running = false;
            p.error = Some(if saved.is_err() && code != LOGOUT_UNCONFIRMED {
                STORE
            } else {
                code
            });
        });
    }

    pub async fn refresh(self: &Arc<Self>) -> AppResult<()> {
        let mut work = self.acquire_work(false, None).await?;
        let data = self.credentials().await?;
        if data.session.is_none() || data.revocation_pending {
            return Err(refused(INVALID_STATE));
        }
        let client = self.open(&data)?;
        self.launch(&mut work, data.revision, client);
        Ok(())
    }

    pub(super) fn launch(
        self: &Arc<Self>,
        work: &mut Work,
        revision: i64,
        mut client: Box<dyn Client>,
    ) {
        let cancel = CancellationToken::new();
        let done = Completion::default();
        *work = Work::Discovery {
            cancel: cancel.clone(),
            done: done.clone(),
        };
        self.progress.send_modify(|p| {
            *p = Progress {
                running: true,
                wait_until: p.wait_until,
                ..Default::default()
            };
        });
        let service = self.clone();
        let guard = WorkGuard::new(self, done);
        tokio::spawn(async move {
            let result = service.discover(revision, client.as_mut(), &cancel).await;
            drop(client);
            let mut work = service.work.lock().await;
            if let Err(error) = result {
                service
                    .failure(revision, error.validation_reason().unwrap_or(STORE))
                    .await;
            } else {
                service.progress.send_modify(|p| p.running = false);
            }
            service.history_wake.notify_one();
            *work = Work::Idle;
            guard.finish(None);
        });
    }

    pub async fn cancel_discovery(&self) -> AppResult<()> {
        let done = {
            let work = self.work.lock().await;
            let Work::Discovery { cancel, done } = &*work else {
                return Err(refused(INVALID_STATE));
            };
            cancel.cancel();
            done.clone()
        };
        done.wait().await
    }

    async fn discover(
        &self,
        revision: i64,
        client: &mut dyn Client,
        cancel: &CancellationToken,
    ) -> AppResult<()> {
        let generation = uuid::Uuid::new_v4().to_string();
        let mut seen = HashSet::new();
        let mut consecutive_timeouts = 0;
        let public_name =
            read!(self, revision, cancel, client.public_name(cancel)).map_err(refused)?;
        self.store
            .public_name(revision, public_name, self.clock.now())
            .await?;
        loop {
            let page = read!(self, revision, cancel, client.page(cancel)).map_err(refused)?;
            let mut rows = Vec::with_capacity(page.channels.len());
            for peer in page.channels {
                if !seen.insert(peer.id) {
                    continue;
                }
                if seen.len() > MAX_CHANNELS {
                    return Err(refused(CHANNEL_LIMIT));
                }
                let text = suggest::ChannelText {
                    name: &peer.name,
                    username: peer.username.as_deref().unwrap_or_default(),
                    description: peer.description.as_deref().unwrap_or_default(),
                };
                let counts = read!(self, revision, cancel, client.counts(peer.id, cancel));
                let assessment = match counts {
                    Ok(counts) => {
                        let media = suggest::MediaCounts {
                            videos: counts.videos,
                            documents: counts.documents,
                        };
                        if suggest::shortlist(text).should_sample(Some(media)) {
                            read!(self, revision, cancel, client.sample(peer.id, cancel))
                                .map(|files| (counts, media, files))
                        } else {
                            Ok((counts, media, Vec::new()))
                        }
                    }
                    Err(code) => Err(code),
                };
                // Count consecutive failed channels across page boundaries.
                // A partial read cannot replace a previous assessment.
                if matches!(assessment, Err(TIMEOUT)) {
                    consecutive_timeouts += 1;
                    if consecutive_timeouts >= 3 {
                        return Err(refused(TIMEOUT));
                    }
                } else {
                    consecutive_timeouts = 0;
                }
                let (counts, media, files) = match assessment {
                    Ok((counts, media, files)) => (Some(counts), Some(media), files),
                    Err(
                        REJECTED | CHANNEL_INACCESSIBLE | CHANNEL_ABSENT | INVALID_RESPONSE
                        | TIMEOUT,
                    ) => (None, None, Vec::new()),
                    Err(code) => return Err(refused(code)),
                };
                // Up to 30 long captions and release parses per dialog.
                let (peer, suggestion) = tokio::task::spawn_blocking(move || {
                    let suggestion = suggest::suggest(suggest::Channel {
                        text: suggest::ChannelText {
                            name: &peer.name,
                            username: peer.username.as_deref().unwrap_or_default(),
                            description: peer.description.as_deref().unwrap_or_default(),
                        },
                        kind: peer.kind,
                        counts: media,
                        sample: &files,
                    });
                    (peer, suggestion)
                })
                .await
                .map_err(|_| refused(INVALID_RESPONSE))?;
                rows.push(Channel {
                    id: peer.id,
                    name: peer.name,
                    username: peer.username,
                    kind: match peer.kind {
                        suggest::ChannelKind::Channel => "CHANNEL",
                        suggest::ChannelKind::Group => "GROUP",
                    }
                    .into(),
                    restricted: peer.restricted,
                    archived: peer.archived,
                    videos: counts.as_ref().map(|c| i64::from(c.videos)),
                    documents: counts.as_ref().map(|c| i64::from(c.documents)),
                    inexact: counts.is_some_and(|c| c.inexact),
                    level: match suggestion.level {
                        suggest::Level::None => "NONE",
                        suggest::Level::Maybe => "MAYBE",
                        suggest::Level::Suggested => "SUGGESTED",
                    }
                    .into(),
                    content: match suggestion.content {
                        suggest::ContentKind::Movies => "MOVIES",
                        suggest::ContentKind::Series => "SERIES",
                        suggest::ContentKind::Anime => "ANIME",
                        suggest::ContentKind::Novelas => "NOVELAS",
                        suggest::ContentKind::Cartoons => "CARTOONS",
                        suggest::ContentKind::Mixed => "MIXED",
                    }
                    .into(),
                    score: suggestion.score,
                    reasons: suggestion
                        .reasons
                        .into_iter()
                        .map(|r| Evidence {
                            code: r.code.into(),
                            count: r.count,
                            total: r.total,
                            points: r.points,
                        })
                        .collect(),
                    present: true,
                    enabled: false,
                    library_id: None,
                    last_message_at: peer.last_message_at,
                    seen_at: self.clock.now(),
                });
            }
            if cancel.is_cancelled() {
                return Err(refused(CANCELLED));
            }
            if !rows.is_empty() {
                self.store.save_page(revision, &generation, rows).await?;
            }
            self.progress.send_modify(|p| {
                p.pages += 1;
                p.processed = seen.len() as i32;
            });
            if page.truncated {
                return Err(refused(TRUNCATED));
            }
            if !page.more {
                break;
            }
        }
        if cancel.is_cancelled() {
            return Err(refused(CANCELLED));
        }
        self.store
            .finish(revision, &generation, self.clock.now())
            .await
    }
}
