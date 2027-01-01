//! Exercise the real cipher and repositories with no Telegram network or timers.
use crate::drive_connections::KeyedDriveSecretCipher;
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::tests::Harness;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::LibraryRepository;
use scryer_application::drive_connections::SecretText;
use scryer_application::telegram::*;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

struct Clock(
    watch::Sender<DateTime<Utc>>,
    watch::Sender<Option<DateTime<Utc>>>,
);

#[async_trait]
impl TelegramClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.borrow()
    }

    async fn until(&self, end: DateTime<Utc>) {
        self.1.send_replace(Some(end));
        self.0
            .subscribe()
            .wait_for(|now| *now >= end)
            .await
            .unwrap();
    }
}

#[derive(Default)]
struct Script {
    history: std::sync::Mutex<std::collections::VecDeque<(HistoryRequest, HistoryStep)>>,
    page_waits: std::sync::Mutex<std::collections::VecDeque<(i64, u32)>>,
    offsets: std::sync::Mutex<Vec<i64>>,
    three_dialogs: AtomicBool,
    history_reads: std::sync::Mutex<Vec<i64>>,
    // Takes precedence over the single dialog script above.
    dialogs: std::sync::Mutex<std::collections::BTreeMap<i64, Dialog>>,
    history_entered: Notify,
    history_cancelled: Notify,
    scan: Notify,
    archive: std::sync::Mutex<Option<Archive>>,
    shorter: AtomicBool,
    missing_dialog: AtomicBool,
    restored: AtomicBool,
    offline: AtomicBool,
    flood_login: AtomicBool,
    unconfirmed: AtomicBool,
    other_account: AtomicBool,
    panic_login: AtomicBool,
    panic_page: AtomicBool,
    entered_page: Notify,
    peer_after_failure: AtomicBool,
    timeouts: AtomicBool,
    recover_third: AtomicBool,
    attempted: std::sync::Mutex<Vec<i64>>,
    truncated: AtomicBool,
    count_error: std::sync::Mutex<Option<&'static str>>,
    sample_error: std::sync::Mutex<Option<&'static str>>,
}

#[derive(Clone, Copy)]
enum Archive {
    Complete,
    Failed,
    Truncated,
}

enum HistoryStep {
    Page(HistoryPage),
    Flood(u32),
    AccessDenied,
    AwaitCancel,
}

type Dialog = std::collections::VecDeque<(HistoryRequest, HistoryStep)>;

#[derive(Default)]
struct Snapshot {
    peers: std::collections::HashSet<i64>,
    next: i64,
}

type Cache = Arc<std::sync::Mutex<Snapshot>>;
struct Fake(Arc<Script>, i64, bool, Cache);

struct Factory(Arc<Script>, Cache);

impl Gateway for Factory {
    fn forget_dialogs(&self) {
        *self.1.lock().unwrap() = Snapshot::default();
    }

    fn open(
        &self,
        _: i64,
        _: Option<i64>,
        _: i32,
        _: SecretText,
        session: Option<SecretText>,
    ) -> Remote<Box<dyn Client>> {
        if let Some(value) = session {
            assert_eq!(value.expose(), "fixture-session");
            self.0.restored.store(true, Ordering::SeqCst);
        }
        Ok(Box::new(Fake(self.0.clone(), 0, false, self.1.clone())))
    }
}

#[async_trait]
impl Client for Fake {
    async fn login(&mut self, step: Step, _: &CancellationToken) -> Remote<Challenge> {
        if self.0.flood_login.load(Ordering::SeqCst) {
            return Err(Failure::flood(u32::MAX));
        }
        if self.0.offline.load(Ordering::SeqCst) {
            return Err(Failure::new(refusal::UNAVAILABLE));
        }
        assert!(!self.0.panic_login.load(Ordering::SeqCst));
        let id = if self.0.other_account.load(Ordering::SeqCst) {
            18
        } else {
            17
        };
        Ok(match step {
            Step::Qr => Challenge::Qr(SecretText::new("fixture-url"), 2_000_000_000),
            Step::Advance => {
                self.0.scan.notified().await;
                Challenge::Authorized(id)
            }
            Step::Phone(_) => Challenge::Code,
            Step::Code(_) => Challenge::Password,
            Step::Password(value) if value.expose() == "correct" => Challenge::Authorized(id),
            Step::Password(_) => return Err(Failure::new(refusal::INVALID_PASSWORD)),
        })
    }

    fn session(&mut self) -> Remote<SecretText> {
        if self.0.offline.load(Ordering::SeqCst) {
            return Err(Failure::new(refusal::INVALID_STATE));
        }
        Ok(SecretText::new("fixture-session"))
    }

    async fn close(&mut self) -> Remote<()> {
        if self.0.unconfirmed.load(Ordering::SeqCst) {
            return Err(Failure::new(refusal::LOGOUT_UNCONFIRMED));
        }
        Ok(())
    }

    async fn public_name(&mut self, _: &CancellationToken) -> Remote<Option<String>> {
        Ok(Some("fixture".into()))
    }

    fn resume_history(&mut self) {
        self.1 = self.3.lock().unwrap().next;
    }

    fn has_peer(&self, id: i64) -> bool {
        self.3.lock().unwrap().peers.contains(&id)
    }

    fn invalidate_peer(&mut self, id: i64) {
        self.3.lock().unwrap().peers.remove(&id);
        self.1 = 0;
    }

    async fn page(&mut self, cancel: &CancellationToken) -> Remote<Page> {
        self.0.offsets.lock().unwrap().push(self.1);
        if let Some((_, seconds)) = self
            .0
            .page_waits
            .lock()
            .unwrap()
            .pop_front_if(|(offset, _)| *offset == self.1)
        {
            return Err(Failure::flood(seconds));
        }
        let page = self.next_page(cancel).await?;
        let mut cache = self.3.lock().unwrap();
        cache.peers.extend(page.channels.iter().map(|p| p.id));
        cache.next = if page.more { self.1 } else { 0 };
        Ok(page)
    }

    async fn history(
        &mut self,
        id: i64,
        request: HistoryRequest,
        cancel: &CancellationToken,
    ) -> Remote<HistoryPage> {
        if self.0.three_dialogs.load(Ordering::SeqCst) {
            if self.2 {
                return Err(Failure::flood(121));
            }
            self.2 = true;
            self.0.history_reads.lock().unwrap().push(id);
            // The first two windows are empty and only the last one has a
            // message. In all of them the second request hits the limit.
            let bound = if id == 4 { 7 } else { 0 };
            return Ok(HistoryPage {
                newest: bound,
                oldest: bound,
                ..Default::default()
            });
        }
        let scripted = {
            let mut dialogs = self.0.dialogs.lock().unwrap();
            (!dialogs.is_empty()).then(|| {
                self.0.history_reads.lock().unwrap().push(id);
                dialogs.get_mut(&id).and_then(|steps| steps.pop_front())
            })
        };
        let next = if let Some(step) = scripted {
            step
        } else {
            let expected_id = if self.0.peer_after_failure.load(Ordering::SeqCst)
                && matches!(&request, HistoryRequest::Window { above: 0, .. })
            {
                2
            } else {
                1
            };
            assert_eq!(id, expected_id);
            self.0.history.lock().unwrap().pop_front()
        };
        let (expected, step) =
            next.unwrap_or_else(|| panic!("unexpected read of {id}: {request:?}"));
        assert_eq!(request, expected);
        match step {
            HistoryStep::Page(page) => Ok(page),
            HistoryStep::Flood(seconds) => Err(Failure::flood(seconds)),
            HistoryStep::AccessDenied => Err(Failure::new(refusal::CHANNEL_INACCESSIBLE)),
            HistoryStep::AwaitCancel => {
                self.0.history_entered.notify_one();
                cancel.cancelled().await;
                self.0.history_cancelled.notify_one();
                Err(Failure::new(refusal::CANCELLED))
            }
        }
    }

    async fn counts(&mut self, id: i64, _: &CancellationToken) -> Remote<Counts> {
        if self.0.timeouts.load(Ordering::SeqCst) {
            self.0.attempted.lock().unwrap().push(id);
            if id != 3 || !self.0.recover_third.load(Ordering::SeqCst) {
                return Err(Failure::new(refusal::TIMEOUT));
            }
        }
        if let Some(code) = self.0.count_error.lock().unwrap().take() {
            return Err(Failure::new(code));
        }
        Ok(Counts {
            videos: if id == 3 {
                0
            } else if self.0.sample_error.lock().unwrap().is_some() {
                99
            } else {
                20
            },
            documents: 0,
            inexact: false,
        })
    }

    async fn sample(&mut self, id: i64, _: &CancellationToken) -> Remote<Vec<suggest::Sample>> {
        if let Some(code) = self.0.sample_error.lock().unwrap().take() {
            return Err(Failure::new(code));
        }
        assert_ne!(id, 3, "a known empty dialog must not be sampled");
        Ok(vec![suggest::Sample {
            name: "Example.2024.1080p.mkv".into(),
            caption: String::new(),
            video: true,
        }])
    }
}

impl Fake {
    async fn next_page(&mut self, cancel: &CancellationToken) -> Remote<Page> {
        if self.0.panic_page.load(Ordering::SeqCst) {
            self.0.entered_page.notify_one();
            cancel.cancelled().await;
            panic!("synthetic failure during discovery cancellation");
        }
        let timeouts = self.0.timeouts.load(Ordering::SeqCst);
        let archive = *self.0.archive.lock().unwrap();
        if archive.is_none() && !timeouts && self.1 == 1 && !self.2 {
            self.2 = true;
            return Err(Failure::flood(60));
        }
        self.1 += 1;
        let peer = |id| Peer {
            id,
            name: format!("Filmes 1080p dublado {id}"),
            username: None,
            description: None,
            kind: suggest::ChannelKind::Channel,
            restricted: false,
            archived: archive.is_some() && self.1 == 2,
            last_message_at: None,
        };
        if let Some(archive) = archive {
            if self.1 == 1 {
                return Ok(Page {
                    channels: vec![peer(2)],
                    more: true,
                    truncated: false,
                });
            }
            assert_eq!(self.1, 2);
            return match archive {
                Archive::Failed => Err(Failure::new(refusal::UNAVAILABLE)),
                Archive::Truncated => Ok(Page {
                    channels: vec![],
                    more: false,
                    truncated: true,
                }),
                Archive::Complete => Ok(Page {
                    channels: vec![peer(1), peer(3)],
                    more: false,
                    truncated: false,
                }),
            };
        }
        if timeouts {
            let ids = if self.1 == 1 { 1..=2 } else { 3..=7 };
            return Ok(Page {
                truncated: false,
                more: self.1 == 1,
                channels: ids.map(peer).collect(),
            });
        }
        if self.0.three_dialogs.load(Ordering::SeqCst) {
            return Ok(Page {
                channels: vec![peer(4), peer(2), peer(3)],
                more: false,
                truncated: false,
            });
        }
        if self.0.missing_dialog.load(Ordering::SeqCst) {
            return Ok(Page {
                channels: vec![],
                more: false,
                truncated: false,
            });
        }
        let mut channels = vec![peer(self.1)];
        if self.0.peer_after_failure.load(Ordering::SeqCst) {
            channels.push(peer(2));
        }
        Ok(Page {
            truncated: self.0.truncated.load(Ordering::SeqCst),
            more: self.1 < 3 && !self.0.shorter.load(Ordering::SeqCst),
            channels,
        })
    }
}

async fn login_and_wait(app: &Arc<TelegramService>, script: &Script) {
    app.begin("owner", Some(SecretText::new("fixture-phone")))
        .await
        .unwrap();
    app.submit("owner", Step::Code(SecretText::new("fixture-code")))
        .await
        .unwrap();
    assert!(script.shorter.load(Ordering::SeqCst));
    app.submit("owner", Step::Password(SecretText::new("correct")))
        .await
        .unwrap();
    let mut progress = app.observe();
    progress
        .wait_for(|p| !p.running && p.pages == 1 && p.error.is_none())
        .await
        .unwrap();
}

async fn consecutive_channel_timeouts(app: &Arc<TelegramService>, script: &Script) {
    let mut progress = app.observe();
    script.timeouts.store(true, Ordering::SeqCst);
    for recover in [false, true] {
        script.recover_third.store(recover, Ordering::SeqCst);
        script.attempted.lock().unwrap().clear();
        app.refresh().await.unwrap();
        progress.wait_for(|p| !p.running).await.unwrap();
        assert_eq!(progress.borrow().error, Some(refusal::TIMEOUT));
        let expected = if recover { 6 } else { 3 };
        assert_eq!(
            *script.attempted.lock().unwrap(),
            (1..=expected).collect::<Vec<i64>>()
        );
        let rows = app.list(Filter::default()).await.unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|c| c.present));
        assert_eq!(rows[0].videos, Some(20));
    }
    script.timeouts.store(false, Ordering::SeqCst);
}

async fn archive_discovery(app: &Arc<TelegramService>, script: &Script) {
    let mut progress = app.observe();
    // Login reused its client. Each manual refresh opens the saved session.
    assert!(!script.restored.load(Ordering::SeqCst));
    for (archive, error) in [
        (Archive::Complete, None),
        (Archive::Failed, Some(refusal::UNAVAILABLE)),
        (Archive::Truncated, Some(refusal::TRUNCATED)),
    ] {
        *script.archive.lock().unwrap() = Some(archive);
        app.refresh().await.unwrap();
        assert!(script.restored.swap(false, Ordering::SeqCst));
        progress.wait_for(|p| !p.running).await.unwrap();
        assert_eq!(progress.borrow().error, error);
        let counts = app.counts(None, None).await.unwrap();
        assert_eq!((counts.total, counts.archived, counts.absent), (3, 2, 0));
        let archived = app
            .list(Filter {
                archived: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(archived.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 3]);
        assert!(archived.iter().all(|c| c.present && c.archived));
        assert!(archived[0].enabled);
        assert_eq!(
            archived[0].library_id.as_deref(),
            Some("movie_default_library")
        );
        let main = app
            .list(Filter {
                archived: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(main.len(), 1);
        assert_eq!(main[0].id, 2);
        assert!(!main[0].archived);
    }
    *script.archive.lock().unwrap() = None;
}

async fn scenario(h: &Harness) {
    let script = Arc::new(Script::default());
    let clock = Arc::new(Clock(
        watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
        watch::channel(None).0,
    ));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let build = || {
        Arc::new(TelegramService::new(
            Arc::new(super::Store::new(h.datastore.clone())),
            cipher.clone(),
            Arc::new(Factory(script.clone(), Default::default())),
            clock.clone(),
        ))
    };
    let app = build();
    app.configure(123, SecretText::new("a".repeat(32)))
        .await
        .unwrap();
    script.offline.store(true, Ordering::SeqCst);
    script.unconfirmed.store(true, Ordering::SeqCst);
    assert_eq!(
        app.begin("owner", None)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::UNAVAILABLE)
    );
    let state = app.connection().await.unwrap();
    assert_eq!(state.last_error.as_deref(), Some(refusal::UNAVAILABLE));
    assert!(!state.revocation_pending);
    script.offline.store(false, Ordering::SeqCst);
    script.unconfirmed.store(false, Ordering::SeqCst);
    let mut progress = app.observe();
    let (first, second) = tokio::join!(app.begin("a", None), app.begin("b", None));
    let (winner, refused) = match (first, second) {
        (Ok(()), Err(error)) => ("a", error),
        (Err(error), Ok(())) => ("b", error),
        _ => panic!("exactly one pending login must be admitted"),
    };
    assert_eq!(refused.validation_reason(), Some(refusal::BUSY));
    app.cancel_login(winner).await.unwrap();
    app.begin("owner", None).await.unwrap();
    assert_eq!(app.login("owner").qr_url.unwrap().expose(), "fixture-url");
    assert!(app.login("other").qr_url.is_none());
    assert_eq!(
        app.begin("other", None)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::BUSY)
    );
    assert_eq!(
        app.cancel_login("other")
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::INVALID_STATE)
    );
    app.cancel_login("owner").await.unwrap();
    assert!(app.login("owner").qr_url.is_none());
    app.begin("owner", None).await.unwrap();
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::minutes(10));
    progress
        .wait_for(|p| p.error == Some(refusal::LOGIN_EXPIRED))
        .await
        .unwrap();
    app.begin("owner", None).await.unwrap();
    script.scan.notify_one();
    progress
        .wait_for(|p| p.wait_until.is_some() && p.pages == 1)
        .await
        .unwrap();
    assert_eq!(
        app.refresh().await.unwrap_err().validation_reason(),
        Some(refusal::BUSY)
    );
    assert_eq!(app.list(Filter::default()).await.unwrap().len(), 1);
    assert_eq!(
        app.connection().await.unwrap().public_name.as_deref(),
        Some("fixture")
    );
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::seconds(60));
    progress
        .wait_for(|p| !p.running && p.pages == 3)
        .await
        .unwrap();
    let rows = app
        .list(Filter {
            include_reasons: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|c| !c.reasons.is_empty()));
    assert_eq!(
        app.connection().await.unwrap().public_name.as_deref(),
        Some("fixture")
    );
    assert!(rows.iter().all(|r| !r.enabled));
    assert_eq!(rows[0].level, "SUGGESTED");
    assert_eq!(rows[1].level, "SUGGESTED");
    assert_eq!(rows[2].level, "MAYBE");
    assert_eq!(app.enable_suggested(vec![1, 3]).await.unwrap(), 1);
    let rows = app.list(Filter::default()).await.unwrap();
    assert!(rows[0].enabled && !rows[1].enabled && !rows[2].enabled);
    app.destination(1, Some("movie_default_library".into()))
        .await
        .unwrap();
    archive_discovery(&app, &script).await;
    let filtered = app
        .list(Filter {
            enabled: Some(false),
            kind: Some("CHANNEL".into()),
            level: None,
            search: Some("FILMES".into()),
            offset: Some(1),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, 3);
    let suggested = app
        .list(Filter {
            level: Some("SUGGESTED".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(suggested.len(), 2);
    assert!(filtered[0].reasons.is_empty());
    assert!(
        app.list(Filter {
            search: Some("%".into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .is_empty()
    );
    let stored = h
        .rows(
            "SELECT api_encrypted, session_encrypted FROM ps_telegram_account",
            &[],
        )
        .await;
    assert!(
        !stored[0]
            .text("api_encrypted")
            .unwrap()
            .contains(&"a".repeat(32))
    );
    assert!(
        !stored[0]
            .text("session_encrypted")
            .unwrap()
            .contains("fixture-session")
    );
    let app = build();
    assert!(app.connection().await.unwrap().connected);
    assert!(!app.observe().borrow().running);
    assert!(!script.restored.load(Ordering::SeqCst));
    app.refresh().await.unwrap();
    let mut progress = app.observe();
    progress.wait_for(|p| p.wait_until.is_some()).await.unwrap();
    assert!(script.restored.load(Ordering::SeqCst));
    app.cancel_discovery().await.unwrap();
    assert_eq!(
        app.list(Filter::default())
            .await
            .unwrap()
            .iter()
            .filter(|r| r.present)
            .count(),
        3
    );
    script.shorter.store(true, Ordering::SeqCst);
    let deadline = progress.borrow().wait_until.unwrap();
    let app = build();
    assert_eq!(
        app.discovery_progress(true).await.unwrap().wait_until,
        Some(deadline)
    );
    let without_wait = app.discovery_progress(false).await.unwrap();
    assert_eq!(without_wait.wait_until, None);
    let mut progress = app.observe();
    app.refresh().await.unwrap();
    assert_eq!(progress.borrow().wait_until, Some(deadline));
    assert_eq!(progress.borrow().pages, 0);
    app.cancel_discovery().await.unwrap();
    script.truncated.store(true, Ordering::SeqCst);
    app.refresh().await.unwrap();
    // A manual refresh must still respect the previous flood deadline.
    assert!(progress.borrow().wait_until.is_some());
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::seconds(60));
    progress.wait_for(|p| !p.running).await.unwrap();
    assert_eq!(progress.borrow().error, Some(refusal::TRUNCATED));
    let rows = app.list(Filter::default()).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|c| c.present));
    script.truncated.store(false, Ordering::SeqCst);
    consecutive_channel_timeouts(&app, &script).await;
    for code in [refusal::INVALID_SESSION, refusal::UNAVAILABLE] {
        *script.count_error.lock().unwrap() = Some(code);
        app.refresh().await.unwrap();
        progress
            .wait_for(|p| !p.running && p.error == Some(code))
            .await
            .unwrap();
        assert!(
            app.list(Filter::default())
                .await
                .unwrap()
                .iter()
                .all(|c| c.present)
        );
    }
    script.peer_after_failure.store(true, Ordering::SeqCst);
    let evidence =
        "SELECT reasons, score FROM ps_telegram_channels WHERE account_id = 17 AND id = 1";
    let before = h.rows(evidence, &[]).await;
    for (counts, sample) in [
        (Some(refusal::TIMEOUT), None),
        (Some(refusal::INVALID_RESPONSE), None),
        (None, Some(refusal::TIMEOUT)),
        (None, Some(refusal::REJECTED)),
    ] {
        *script.count_error.lock().unwrap() = counts;
        *script.sample_error.lock().unwrap() = sample;
        app.refresh().await.unwrap();
        progress
            .wait_for(|p| !p.running && p.pages == 1)
            .await
            .unwrap();
        assert_eq!(progress.borrow().error, None);
        let rows = app.list(Filter::default()).await.unwrap();
        assert_eq!((rows[0].videos, rows[0].documents), (Some(20), Some(0)));
        assert!(rows[0].present && rows[0].enabled);
        assert_eq!(rows[0].level, "SUGGESTED");
        let after = h.rows(evidence, &[]).await;
        assert_eq!(
            after[0].text("reasons").unwrap(),
            before[0].text("reasons").unwrap()
        );
        assert_eq!(
            after[0].i64("score").unwrap(),
            before[0].i64("score").unwrap()
        );
        assert_eq!(progress.borrow().processed, 2);
        assert!(rows[1].present && rows[1].videos == Some(20));
    }
    script.peer_after_failure.store(false, Ordering::SeqCst);
    app.refresh().await.unwrap();
    progress
        .wait_for(|p| !p.running && p.pages == 1 && p.error.is_none())
        .await
        .unwrap();
    let rows = app.list(Filter::default()).await.unwrap();
    assert!(rows[0].enabled && rows[0].present && !rows[0].archived && !rows[1].present);
    assert_eq!(rows[0].library_id.as_deref(), Some("movie_default_library"));
    assert_eq!(app.enable_suggested(vec![2]).await.unwrap(), 0);
    let counts = app
        .counts(Some("CHANNEL".into()), Some("@FILMES".into()))
        .await
        .unwrap();
    assert_eq!(
        (counts.total, counts.suggested, counts.maybe, counts.none),
        (3, 2, 1, 0)
    );
    assert_eq!((counts.enabled, counts.absent), (1, 2));
    for search in ["%", "_", "!"] {
        assert_eq!(
            app.counts(None, Some(search.into())).await.unwrap().total,
            0
        );
    }
    assert_eq!(
        app.counts(Some("GROUP".into()), None).await.unwrap().total,
        0
    );
    app.enable(1, false).await.unwrap();
    app.destination(1, None).await.unwrap();
    app.logout(false).await.unwrap();
    assert!(!app.connection().await.unwrap().connected);
    app.begin("owner", Some(SecretText::new("fixture-phone")))
        .await
        .unwrap();
    app.submit("owner", Step::Code(SecretText::new("fixture-code")))
        .await
        .unwrap();
    let err = app
        .submit("owner", Step::Password(SecretText::new("wrong")))
        .await
        .unwrap_err();
    assert_eq!(err.validation_reason(), Some(refusal::INVALID_PASSWORD));
    assert!(!err.to_string().contains("wrong"));
    app.submit("owner", Step::Password(SecretText::new("correct")))
        .await
        .unwrap();
    progress
        .wait_for(|p| !p.running && p.pages == 1 && p.error.is_none())
        .await
        .unwrap();
    app.enable(1, true).await.unwrap();
    app.destination(1, Some("movie_default_library".into()))
        .await
        .unwrap();
    for (alternate, restore) in [
        (false, false),
        (true, false),
        (false, false),
        (true, true),
        (false, false),
    ] {
        app.logout(false).await.unwrap();
        if restore {
            // Portable backups keep the inventory but omit account credentials.
            h.exec("DELETE FROM ps_telegram_account", vec![]).await;
            assert_eq!(app.connection().await.unwrap().revision, 0);
            app.configure(123, SecretText::new("a".repeat(32)))
                .await
                .unwrap();
        }
        script.other_account.store(alternate, Ordering::SeqCst);
        login_and_wait(&app, &script).await;
        let rows = app.list(Filter::default()).await.unwrap();
        if alternate {
            assert_eq!(
                h.count(
                    "SELECT COUNT(*) AS n FROM ps_telegram_channels
                     WHERE account_id = 17 AND id = 1 AND resume_enabled = 1",
                    &[]
                )
                .await,
                1
            );
            assert_eq!(rows.len(), 1);
            assert!(!rows[0].enabled && rows[0].library_id.is_none());
            assert_eq!(app.counts(None, None).await.unwrap().total, 1);
            assert!(
                app.destination(2, Some("movie_default_library".into()))
                    .await
                    .is_err()
            );
            assert_eq!(
                h.count(
                    "SELECT COUNT(*) AS n FROM ps_telegram_channels
                WHERE account_id = 17 AND present = 0 AND enabled = 0",
                    &[]
                )
                .await,
                3
            );
        } else {
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0].library_id.as_deref(), Some("movie_default_library"));
            assert!(rows[0].enabled);
        }
    }
    app.enable(1, false).await.unwrap();
    let libraries = crate::media::libraries::store::LibraryStore::new(h.datastore.clone());
    let mut library = libraries
        .get_by_id("movie_default_library")
        .await
        .unwrap()
        .unwrap();
    library.id = "telegram-target".into();
    library.name = "Telegram target".into();
    library.slug = "telegram-target".into();
    library.is_default = false;
    library.roots.clear();
    libraries.create(library, Vec::new()).await.unwrap();
    app.destination(1, Some("telegram-target".into()))
        .await
        .unwrap();
    app.destination(2, Some("movie_default_library".into()))
        .await
        .unwrap();
    assert!(libraries.delete_library("telegram-target").await.unwrap());
    let rows = app.list(Filter::default()).await.unwrap();
    assert!(rows[0].library_id.is_none());
    assert_eq!(rows[1].library_id.as_deref(), Some("movie_default_library"));
    assert!(
        app.destination(1, Some("telegram-target".into()))
            .await
            .is_err()
    );

    script.panic_page.store(true, Ordering::SeqCst);
    app.refresh().await.unwrap();
    script.entered_page.notified().await;
    assert_eq!(
        app.cancel_discovery()
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::UNAVAILABLE)
    );
    assert!(!progress.borrow().running);
    assert_eq!(progress.borrow().error, Some(refusal::UNAVAILABLE));
    script.panic_page.store(false, Ordering::SeqCst);
    app.logout(false).await.unwrap();
    script.panic_login.store(true, Ordering::SeqCst);
    progress.mark_unchanged();
    assert!(app.begin("owner", None).await.is_err());
    progress.changed().await.unwrap();
    assert_eq!(progress.borrow().error, Some(refusal::UNAVAILABLE));
    script.panic_login.store(false, Ordering::SeqCst);
    login_and_wait(&app, &script).await;
    // Include departed dialogs in the cap. A rejected page must not update
    // even the existing rows that appeared before its first new ID.
    let store = super::Store::new(h.datastore.clone());
    let mut existing = app.list(Filter::default()).await.unwrap()[0].clone();
    h.exec(
        "WITH RECURSIVE ids(n) AS (
            SELECT 4 UNION ALL SELECT n + 1 FROM ids WHERE n < 10000
         ) INSERT INTO ps_telegram_channels
           (account_id, id, kind, name, sort_name, level, content, reasons, generation, seen_at)
         SELECT 17, n, 'GROUP', 'Test', 'test', 'NONE', 'MIXED', '[]', 'seed', {} FROM ids",
        vec![crate::queries::sql_runtime::SqlArg::Timestamp(clock.now())],
    )
    .await;
    existing.name = "Changed".into();
    let mut extra = existing.clone();
    extra.id = 10_001;
    let error = store
        .save_page(1, "overflow", vec![existing, extra])
        .await
        .unwrap_err();
    assert_eq!(error.validation_reason(), Some(refusal::CHANNEL_LIMIT));
    assert_eq!(
        h.count(
            "SELECT COUNT(*) AS n FROM ps_telegram_channels WHERE generation = 'overflow'",
            &[]
        )
        .await,
        0
    );
    script.unconfirmed.store(true, Ordering::SeqCst);
    assert_eq!(
        app.logout(false).await.unwrap_err().validation_reason(),
        Some(refusal::LOGOUT_UNCONFIRMED)
    );
    assert!(!app.connection().await.unwrap().connected);
    let rows = app
        .list(Filter {
            search: Some("Filmes".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(!rows[0].enabled && rows[0].library_id.is_none());
    let app = build();
    assert!(app.connection().await.unwrap().revocation_pending);
    assert!(app.refresh().await.is_err());
    assert!(app.begin("owner", None).await.is_err());
    assert!(
        app.configure(42, SecretText::new("b".repeat(32)))
            .await
            .is_err()
    );
    assert_eq!(
        h.count(
            "SELECT COUNT(*) AS n FROM ps_telegram_account WHERE session_encrypted IS NOT NULL",
            &[]
        )
        .await,
        1
    );
    script.unconfirmed.store(false, Ordering::SeqCst);
    script.restored.store(false, Ordering::SeqCst);
    app.logout(false).await.unwrap();
    assert!(script.restored.load(Ordering::SeqCst));
    assert!(!app.connection().await.unwrap().revocation_pending);

    app.begin("owner", None).await.unwrap();
    script.unconfirmed.store(true, Ordering::SeqCst);
    // Pause this caller until another operation has overwritten progress.
    let cancellation = app.cancel_login("owner");
    tokio::pin!(cancellation);
    tokio::select! {
        biased;
        _ = &mut cancellation => panic!("login has not processed the cancellation yet"),
        _ = std::future::ready(()) => {}
    }
    let mut latest = app.observe();
    latest
        .wait_for(|p| p.error == Some(refusal::LOGOUT_UNCONFIRMED))
        .await
        .unwrap();
    assert!(app.connection().await.unwrap().revocation_pending);
    app.logout(true).await.unwrap();
    script.unconfirmed.store(false, Ordering::SeqCst);
    app.begin("owner", None).await.unwrap();
    app.cancel_login("owner").await.unwrap();
    assert_eq!(latest.borrow().error, Some(refusal::CANCELLED));
    assert_eq!(
        cancellation.await.unwrap_err().validation_reason(),
        Some(refusal::LOGOUT_UNCONFIRMED)
    );
    assert!(!app.connection().await.unwrap().revocation_pending);
    assert_eq!(
        h.count(
            "SELECT COUNT(*) AS n FROM ps_telegram_account WHERE session_encrypted IS NOT NULL",
            &[]
        )
        .await,
        0
    );

    flood_wait_across_restarts(&build, &script, &clock).await;
}

async fn flood_wait_across_restarts(
    build: &impl Fn() -> Arc<TelegramService>,
    script: &Script,
    clock: &Clock,
) {
    // A huge wait stays bounded, survives a restart and cannot be bypassed
    // by rotating just the hash for the same application.
    let app = build();
    script.flood_login.store(true, Ordering::SeqCst);
    let deadline = clock.now() + chrono::Duration::hours(24);
    let err = app.begin("owner", None).await.unwrap_err();
    assert_eq!(err.validation_reason(), Some(refusal::FLOOD_WAIT));
    assert_eq!(app.observe().borrow().wait_until, Some(deadline));
    script.flood_login.store(false, Ordering::SeqCst);
    let app = build();
    assert_eq!(
        app.discovery_progress(true).await.unwrap().wait_until,
        Some(deadline)
    );
    app.configure(123, SecretText::new("b".repeat(32)))
        .await
        .unwrap();
    let app = build();
    clock
        .0
        .send_modify(|at| *at = deadline - chrono::Duration::seconds(1));
    let err = app.begin("owner", None).await.unwrap_err();
    assert_eq!(err.validation_reason(), Some(refusal::FLOOD_WAIT));
    clock.0.send_replace(deadline);
    assert_eq!(app.discovery_progress(true).await.unwrap().wait_until, None);
    assert_eq!(
        build().discovery_progress(true).await.unwrap().wait_until,
        None
    );

    script.flood_login.store(true, Ordering::SeqCst);
    let err = app.begin("owner", None).await.unwrap_err();
    assert_eq!(err.validation_reason(), Some(refusal::FLOOD_WAIT));
    script.flood_login.store(false, Ordering::SeqCst);
    app.configure(456, SecretText::new("b".repeat(32)))
        .await
        .unwrap();
    assert!(app.observe().borrow().wait_until.is_none());
    assert_eq!(
        build().discovery_progress(true).await.unwrap().wait_until,
        None
    );
    app.begin("owner", None).await.unwrap();
    app.cancel_login("owner").await.unwrap();
}

#[tokio::test]
async fn telegram_sqlite() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        scenario(&Harness::sqlite_with_catalog().await).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn telegram_postgres() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::postgres_with_catalog("telegram")
            .await
            .expect("SCRYER_TEST_POSTGRES_URL is required");
        scenario(&h).await;
        h.finish().await;
    })
    .await
    .unwrap();
}

fn message(id: i32, name: &str) -> MessageFile {
    MessageFile {
        id,
        name: name.into(),
        date: 1,
        size: 1234,
        mime: "video/mp4".into(),
        duration: Some(12.5),
        width: Some(800),
        height: Some(600),
        caption: String::new(),
        grouped_id: Some(42),
        photo_caption: None,
    }
}

fn history_page(newest: i32, oldest: i32, files: Vec<MessageFile>) -> HistoryStep {
    HistoryStep::Page(HistoryPage {
        newest,
        oldest,
        files,
        deleted: vec![],
        photos: vec![],
    })
}

async fn changes(h: &Harness) -> Option<i64> {
    use crate::queries::sql_runtime::StoreDatastore;
    match &h.datastore {
        StoreDatastore::Sqlite { pool, .. } => Some(
            sqlx::query_scalar("SELECT total_changes()")
                .fetch_one(pool)
                .await
                .unwrap(),
        ),
        StoreDatastore::Postgres { .. } => None,
    }
}

async fn assert_search(app: &TelegramService, search: &str, expected: &[i32]) {
    let filter = || FileFilter {
        search: Some(search.into()),
        ..Default::default()
    };
    let found = app.files(None, filter()).await.unwrap();
    assert_eq!(
        found.iter().map(|f| f.media.id).collect::<Vec<_>>(),
        expected,
        "{search}"
    );
    let counts = app.filtered_counts(None, filter()).await.unwrap();
    assert_eq!(
        counts.complete + counts.incomplete + counts.deleted,
        expected.len() as i64,
        "{search}"
    );
}

async fn comparison_changes(h: &Harness, app: &TelegramService, cursor: &mut ComparisonCursor) {
    use crate::media::catalog_local_facts::tests::{add_file, add_title};
    use crate::queries::sql_runtime::SqlArg;
    use scryer_domain::MediaFacet;
    let event = |kind: &'static str| {
        h.exec(
            "INSERT INTO domain_events (event_id, occurred_at, title_id, schema_version,
             stream_kind, stream_id, event_type, payload_json)
         VALUES ({}, '2026-01-01T00:00:00Z', 'river', 1, 'title', 'river', {}, {})",
            vec![
                SqlArg::Text(kind.into()),
                SqlArg::Text(kind.into()),
                SqlArg::OptBytes(Some(vec![])),
            ],
        )
    };
    add_title(
        &h.datastore,
        "river",
        "Rivers",
        MediaFacet::Movie,
        Some(2024),
    )
    .await;
    // The lookup alias stays Rivers. The displayed title adds distinct tokens.
    h.exec(
        "UPDATE titles SET name = 'Rivers do Céu' WHERE id = 'river'",
        vec![],
    )
    .await;
    event("title_added").await;
    assert!(app.compare_page(cursor, &[]).await.unwrap());
    let found = app
        .files(
            None,
            FileFilter {
                include_matched_title: true,
                situation: Some("MISSING".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].matched_title.as_deref(), Some("Rivers do Céu"));
    assert_search(app, "ceu 720", &[11]).await;
    assert_search(app, "RÍv cé", &[11]).await;
    assert_eq!(
        app.channel_stats(&[1], false, true).await.unwrap()[&1].missing,
        1
    );
    add_file(&h.datastore, "ordinary", "river", Some(1920), Some(1080)).await;
    event("media_file_imported").await;
    let mut restart = ComparisonCursor::default();
    assert!(app.compare_page(&mut restart, &[]).await.unwrap());
    assert_eq!(app.file_counts(1).await.unwrap().owned, 1);
    assert!(!app.compare_page(&mut restart, &[]).await.unwrap());
    assert!(
        app.compare_page(&mut restart, &[MediaFacet::Movie])
            .await
            .unwrap()
    );
    assert_eq!(app.file_counts(1).await.unwrap().unknown, 2);
    assert!(app.compare_page(&mut restart, &[]).await.unwrap());
    assert_eq!(app.file_counts(1).await.unwrap().owned, 1);
}

async fn history_scenario(h: &Harness) {
    use HistoryRequest::{Documents, Revisit, Videos, Window};
    let script = Arc::new(Script::default());
    script.shorter.store(true, Ordering::SeqCst);
    let clock = Arc::new(Clock(
        watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
        watch::channel(None).0,
    ));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let build = || {
        Arc::new(TelegramService::new(
            Arc::new(super::Store::new(h.datastore.clone())),
            cipher.clone(),
            Arc::new(Factory(script.clone(), Default::default())),
            clock.clone(),
        ))
    };
    let app = build();
    app.configure(123, SecretText::new("a".repeat(32)))
        .await
        .unwrap();
    login_and_wait(&app, &script).await;
    assert_eq!(
        app.request_history(1)
            .await
            .err()
            .unwrap()
            .validation_reason(),
        Some(refusal::CHANNEL_DISABLED)
    );
    app.enable(1, true).await.unwrap();
    let second = message(12, "Orbit.part2.rar");
    let first = message(10, "Orbit.part1.rar");
    let movie = message(11, "Rivers.2024.720p.mkv");
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 0,
            },
            history_page(12, 11, vec![second.clone(), movie.clone(), movie.clone()]),
        ),
        (
            Videos { before: 11 },
            history_page(10, 10, vec![first.clone()]),
        ),
        (
            HistoryRequest::Album((1..=19).filter(|&id| id != 10).collect()),
            history_page(0, 0, vec![]),
        ),
        (Videos { before: 10 }, HistoryStep::Flood(121)),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    let progress = app.history_progress(1).await.unwrap();
    assert_eq!(
        (
            progress.files_read,
            progress.cursor.high,
            progress.cursor.old_before
        ),
        (3, 12, 10)
    );
    assert_eq!(progress.stop_reason.as_deref(), Some(refusal::FLOOD_WAIT));
    let rows = app.files(1, FileFilter::default()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].media.id, rows[0].parts, rows[0].status.as_str()),
        (12, 2, COMPLETE)
    );
    assert!(rows[0].parsed.is_none());
    assert_eq!(rows[0].total_size, 2468);
    assert_search(&app, "720 RÍv riv", &[11]).await;
    assert_search(&app, "ivers", &[]).await;
    assert_search(&app, "orb riv", &[]).await;
    // A bad saved projection must neither block the next movie nor keep
    // requeuing this page. The backfill below restores the original data.
    h.exec(
        "UPDATE ps_telegram_files SET parsed = 'broken' WHERE channel_id = 1 AND message_id = 12",
        vec![],
    )
    .await;
    let mut comparison_cursor = ComparisonCursor::default();
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    let page = app
        .files(
            1,
            FileFilter {
                include_parsed: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.len(), 2);
    assert_eq!(page[0].situation, "UNKNOWN");
    assert_eq!(page[0].reason, comparison_reason::INVALID_PARSED);
    assert!(page[0].parsed.is_none());
    assert!(page[1].parsed.is_some());
    assert_eq!(page[1].reason, comparison_reason::NOT_IN_CATALOG);
    let before = changes(h).await;
    assert!(!app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    assert_eq!(changes(h).await, before);
    let found = app
        .files(
            None,
            FileFilter {
                kind: Some("MOVIE".into()),
                search: Some("RivErs".into()),
                situation: Some("UNKNOWN".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].channel_id, 1);
    assert_eq!(found[0].reason, comparison_reason::NOT_IN_CATALOG);
    assert!(
        app.files(
            None,
            FileFilter {
                search: Some("%_".into()),
                ..Default::default()
            }
        )
        .await
        .unwrap()
        .is_empty()
    );
    let stats = app.channel_stats(&[1], true, true).await.unwrap();
    assert_eq!(stats[&1].progress.files_read, 3);
    assert_eq!(stats[&1].missing, 0);
    comparison_changes(h, &app, &mut comparison_cursor).await;
    h.exec("DELETE FROM ps_telegram_item_terms", vec![]).await;
    // Simulate the projection before 0034 and exercise the local backfill.
    h.exec(
        "UPDATE ps_telegram_files SET item_id = NULL, parsed = 'null' WHERE channel_id = 1",
        vec![],
    )
    .await;
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    assert_eq!(app.file_counts(1).await.unwrap().owned, 1);
    assert_search(&app, "720 ceu", &[11]).await;
    assert_eq!(app.history_progress(1).await.unwrap().files_read, 3);
    let app = build();
    assert_eq!(
        app.request_history(1)
            .await
            .err()
            .unwrap()
            .validation_reason(),
        Some(refusal::FLOOD_WAIT)
    );
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::seconds(121));
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 12,
            },
            history_page(18, 15, vec![message(18, "North.2020.mkv")]),
        ),
        (
            Window {
                before: 15,
                above: 12,
            },
            HistoryStep::Flood(121),
        ),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    let cursor = app.history_progress(1).await.unwrap().cursor;
    assert_eq!(
        (
            cursor.high,
            cursor.new_before,
            cursor.pending_high,
            cursor.old_before
        ),
        (12, 15, 18, 10)
    );
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::seconds(121));
    let app = build();
    let edited = message(11, "Rivers.2025.1080p.mkv");
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 15,
                above: 12,
            },
            history_page(14, 13, vec![]),
        ),
        (Videos { before: 10 }, history_page(0, 0, vec![])),
        (
            Documents { before: 11 },
            history_page(10, 10, vec![first.clone()]),
        ),
        (Documents { before: 10 }, history_page(0, 0, vec![])),
        (
            Revisit(vec![12, 11, 10]),
            HistoryStep::Page(HistoryPage {
                files: vec![edited.clone()],
                deleted: vec![10],
                ..Default::default()
            }),
        ),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    let progress = app.history_progress(1).await.unwrap();
    assert_eq!(progress.cursor.high, 18);
    assert!(progress.cursor.exhausted);
    assert!(progress.stop_reason.is_none());
    assert_eq!(progress.files_read, 4);
    let counts = app.file_counts(1).await.unwrap();
    assert_eq!(
        (counts.complete, counts.incomplete, counts.deleted),
        (2, 1, 1)
    );
    let rows = app
        .files(
            1,
            FileFilter {
                status: Some(COMPLETE.into()),
                limit: Some(1),
                offset: Some(1),
                include_parsed: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].media.id, 11);
    assert_eq!(rows[0].parsed.as_ref().unwrap().year, Some(2025));
    assert!(rows[0].matched_title_id.is_none());
    assert_search(&app, "ceu", &[]).await;
    assert_search(&app, "720", &[]).await;
    assert_search(&app, "1080 riv", &[11]).await;
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    let counts = app.file_counts(1).await.unwrap();
    assert_eq!(
        (counts.incomplete, counts.deleted, counts.missing),
        (1, 1, 0)
    );
    assert!(
        app.files(
            1,
            FileFilter {
                limit: Some(201),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    let before = changes(h).await;
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::minutes(5));
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 18,
            },
            history_page(0, 0, vec![]),
        ),
        (
            Revisit(vec![18, 12, 11]),
            history_page(0, 0, vec![edited, second]),
        ),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    assert_eq!(before, changes(h).await);
    assert_eq!(
        progress.last_read_at,
        app.history_progress(1).await.unwrap().last_read_at
    );
    // The adapter reports the former document as deleted after a photo
    // edit. An omitted ID (18) must remain complete.
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 18,
            },
            history_page(0, 0, vec![]),
        ),
        (
            Revisit(vec![18, 12, 11]),
            HistoryStep::Page(HistoryPage {
                deleted: vec![11],
                ..Default::default()
            }),
        ),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    let counts = app.file_counts(1).await.unwrap();
    assert_eq!(
        (counts.complete, counts.incomplete, counts.deleted),
        (1, 1, 2)
    );
    let rows = app.files(1, FileFilter::default()).await.unwrap();
    assert!(
        rows.iter()
            .any(|row| row.media.id == 11 && row.status == DELETED)
    );
    assert!(
        rows.iter()
            .any(|row| row.media.id == 18 && row.status == COMPLETE)
    );

    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 18,
            },
            HistoryStep::AccessDenied,
        ),
        (
            Window {
                before: 0,
                above: 18,
            },
            HistoryStep::AccessDenied,
        ),
        (
            Window {
                before: 0,
                above: 18,
            },
            HistoryStep::AwaitCancel,
        ),
    ]);
    app.request_history(1).await.unwrap().await.unwrap();
    assert_eq!(
        app.history_progress(1)
            .await
            .unwrap()
            .stop_reason
            .as_deref(),
        Some(refusal::CHANNEL_INACCESSIBLE)
    );
    let store = super::Store::new(h.datastore.clone());
    assert!(store.history_targets(None, None).await.unwrap().is_empty());
    let mut progress = app.observe();
    app.refresh().await.unwrap();
    progress.wait_for(|p| !p.running).await.unwrap();
    // Refresh interrupts the automatic pass and wakes it after discovery.
    let blocked = || {
        (
            Window {
                before: 0,
                above: 18,
            },
            HistoryStep::AwaitCancel,
        )
    };
    script
        .history
        .lock()
        .unwrap()
        .extend([blocked(), blocked(), blocked()]);
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(app.clone().run_history(shutdown.clone()));
    script.history_entered.notified().await;
    app.refresh().await.unwrap();
    script.history_cancelled.notified().await;
    progress
        .wait_for(|p| !p.running && p.error.is_none())
        .await
        .unwrap();
    script.history_entered.notified().await;

    assert!(app.history_progress(1).await.unwrap().reading);
    // A refused preemption must put the automatic reader back to work
    // without advancing the fake clock.
    assert!(app.request_history(2).await.is_err());
    script.history_cancelled.notified().await;
    script.history_entered.notified().await;

    // The running pass already covers this dialog, so it is left alone.
    assert_eq!(
        app.request_history(1)
            .await
            .err()
            .unwrap()
            .validation_reason(),
        Some(refusal::HISTORY_IN_PROGRESS)
    );
    assert!(app.history_progress(1).await.unwrap().reading);
    shutdown.cancel();
    script.history_cancelled.notified().await;
    running.await.unwrap();

    // A second user request during a manual read remains busy, and the
    // worker drains the manual read before it exits.
    let app = build();
    let manual = app.request_history(1).await.unwrap();
    script.history_entered.notified().await;
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(app.clone().run_history(shutdown.clone()));
    assert_eq!(
        app.request_history(1)
            .await
            .err()
            .unwrap()
            .validation_reason(),
        Some(refusal::BUSY)
    );
    assert_eq!(
        app.refresh().await.unwrap_err().validation_reason(),
        Some(refusal::BUSY)
    );
    shutdown.cancel();
    script.history_cancelled.notified().await;
    running.await.unwrap();
    manual.await.unwrap();
    assert_eq!(
        app.request_history(1)
            .await
            .unwrap_err()
            .validation_reason(),
        Some(refusal::CANCELLED)
    );

    // Restart without a pending wake. Disabling the active channel must
    // immediately give the second channel a turn, with no clock advance.
    script.peer_after_failure.store(true, Ordering::SeqCst);
    let app = build();
    let mut progress = app.observe();
    app.refresh().await.unwrap();
    progress.wait_for(|p| !p.running).await.unwrap();
    app.enable(2, true).await.unwrap();
    let app = build();
    script.history.lock().unwrap().extend([
        (
            Window {
                before: 0,
                above: 0,
            },
            HistoryStep::AwaitCancel,
        ),
        blocked(),
    ]);
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(app.clone().run_history(shutdown.clone()));
    script.history_entered.notified().await;
    let stats = app.channel_stats(&[1, 2], true, false).await.unwrap();
    assert!(!stats[&1].progress.reading);
    assert!(stats[&2].progress.reading);
    app.enable(2, false).await.unwrap();
    script.history_cancelled.notified().await;
    script.history_entered.notified().await;
    shutdown.cancel();
    script.history_cancelled.notified().await;
    running.await.unwrap();
    let app = build();
    let mut progress = app.observe();
    app.enable(1, false).await.unwrap();
    script.peer_after_failure.store(false, Ordering::SeqCst);
    assert!(script.history.lock().unwrap().is_empty());
    let stopped = app.history_progress(1).await.unwrap();
    assert_eq!(
        stopped.stop_reason.as_deref(),
        Some(refusal::CHANNEL_DISABLED)
    );
    assert_eq!(stopped.files_read, 4);
    assert!(store.history_targets(None, None).await.unwrap().is_empty());
    app.enable(1, true).await.unwrap();
    script.missing_dialog.store(true, Ordering::SeqCst);
    app.request_history(1).await.unwrap().await.unwrap();
    assert_eq!(
        app.history_progress(1)
            .await
            .unwrap()
            .stop_reason
            .as_deref(),
        Some(refusal::CHANNEL_ABSENT)
    );
    assert!(store.history_targets(None, None).await.unwrap().is_empty());
    assert_eq!(app.files(1, FileFilter::default()).await.unwrap().len(), 4);

    script.three_dialogs.store(true, Ordering::SeqCst);
    app.refresh().await.unwrap();
    progress.wait_for(|p| !p.running).await.unwrap();
    for id in 2..=4 {
        app.enable(id, true).await.unwrap();
    }
    let app = build();
    let shutdown = CancellationToken::new();
    let mut timers = clock.1.subscribe();
    let running = tokio::spawn(app.clone().run_history(shutdown.clone()));
    for expected in [&[2][..], &[2, 3], &[2, 3, 4]] {
        let deadline = clock.now() + chrono::Duration::seconds(121);
        timers.wait_for(|at| *at == Some(deadline)).await.unwrap();
        assert_eq!(script.history_reads.lock().unwrap().as_slice(), expected);
        if expected.len() < 3 {
            clock.0.send_replace(deadline);
        }
    }
    shutdown.cancel();
    running.await.unwrap();
    // A row already checked by 0034 must be reidentified without
    // advancing history. Its previous terms reference the old item key.
    use crate::media::catalog_local_facts::tests::{add_episode, add_title};
    add_title(
        &h.datastore,
        "orbit",
        "Órbita Azul",
        scryer_domain::MediaFacet::Series,
        None,
    )
    .await;
    add_episode(&h.datastore, "orbit-5", "orbit", "2", "5").await;
    add_episode(&h.datastore, "orbit-6", "orbit", "2", "6").await;
    let mut legacy = message(900, "E05.mp4");
    legacy.grouped_id = Some(900);
    legacy.caption = "🎬 Órbita Azul, Temporada 2".into();
    h.exec("INSERT INTO ps_telegram_files (account_id, channel_id, message_id, item_id, media, parsed, parts, status, checked_sequence)
        VALUES (17, 1, 900, '17:1:900', {}, 'null', 1, 'COMPLETE', 0)",
        vec![crate::queries::sql_runtime::SqlArg::Text(serde_json::to_string(&legacy).unwrap())]).await;
    h.exec(
        "INSERT INTO ps_telegram_item_terms (item_id, term) VALUES ('17:1:900','old')",
        vec![],
    )
    .await;
    let before = app.history_progress(1).await.unwrap();
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    let mut next = message(901, "E06.mp4");
    next.grouped_id = Some(900);
    let mut unknown = message(899, "E05.mp4");
    unknown.grouped_id = None;
    unknown.caption = "Bruma Rubra, Temporada 2".into();
    h.exec("INSERT INTO ps_telegram_files (account_id, channel_id, message_id, media, parsed, parts, status)
        VALUES (17, 1, 901, {}, 'null', 1, 'COMPLETE'), (17, 1, 899, {}, 'null', 1, 'COMPLETE')",
        vec![crate::queries::sql_runtime::SqlArg::Text(serde_json::to_string(&next).unwrap()),
             crate::queries::sql_runtime::SqlArg::Text(serde_json::to_string(&unknown).unwrap())]).await;
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    let rows = h.rows("SELECT item_id, parsed FROM ps_telegram_files WHERE account_id = 17 AND channel_id = 1 AND message_id IN (900,901) ORDER BY message_id", &[]).await;
    assert_eq!(rows.len(), 2);
    for (row, (message_id, episode)) in rows.iter().zip([(900, 5), (901, 6)]) {
        assert_eq!(
            row.text("item_id").unwrap(),
            format!("v2:17:1:900:{message_id}")
        );
        let parsed: FileRelease = serde_json::from_str(&row.text("parsed").unwrap()).unwrap();
        assert!(parsed.title.is_empty());
        assert_eq!(parsed.title_candidates, ["Órbita Azul"]);
        assert_eq!((parsed.season, parsed.episode), (Some(2), Some(episode)));
    }
    // Only the comparison can identify an unlabeled heading. The stored
    // evidence must survive for subsequent catalog changes.
    assert!(app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    assert!(!app.compare_page(&mut comparison_cursor, &[]).await.unwrap());
    let files = app
        .files(
            1,
            FileFilter {
                include_parsed: true,
                include_episodes: true,
                limit: Some(3),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(files.len(), 3);
    let review = &files[2];
    assert_eq!(review.media.id, 899);
    assert_eq!(review.situation, "AMBIGUOUS");
    assert_eq!(review.reason, comparison_reason::CONFLICT);
    assert!(review.matched_title_id.is_none());
    assert!(review.episode_ids.is_empty());
    let parsed = review.parsed.as_ref().unwrap();
    assert!(parsed.title.is_empty());
    assert_eq!(
        parsed.identification_source,
        Some(IdentificationSource::Conflict)
    );
    for (file, (message_id, episode)) in files.iter().zip([(901, 6), (900, 5)]) {
        assert_eq!(file.media.id, message_id);
        assert_eq!(file.matched_title_id.as_deref(), Some("orbit"));
        assert_eq!(file.episode_ids, [format!("orbit-{episode}")]);
        let parsed = file.parsed.as_ref().unwrap();
        assert_eq!(parsed.title, "Órbita Azul");
        assert_eq!((parsed.season, parsed.episode), (Some(2), Some(episode)));
    }
    assert!(before.cursor == app.history_progress(1).await.unwrap().cursor);
    history_target_plans(h).await;
    h.exec("DELETE FROM ps_telegram_files WHERE channel_id = 1", vec![])
        .await;
    assert!(
        h.rows(
            "SELECT 1 FROM ps_telegram_item_terms WHERE term = 'rivers' LIMIT 1",
            &[]
        )
        .await
        .is_empty()
    );
}

async fn album_reprojection(h: &Harness) {
    use crate::queries::sql_runtime::SqlArg::Text;
    let store = super::Store::new(h.datastore.clone());
    h.exec(
        "INSERT INTO ps_telegram_account
        (id, revision, api_encrypted, session_encrypted, account_id, state, updated_at)
        VALUES (1, 1, 'fixture', 'fixture', 17, 'CONNECTED', CURRENT_TIMESTAMP)",
        vec![],
    )
    .await;
    h.exec("INSERT INTO ps_telegram_channels
        (account_id, id, kind, name, sort_name, level, content, reasons, generation, seen_at, enabled)
        VALUES (17, 1, 'CHANNEL', 'Nimbo', 'nimbo', 'NONE', 'MIXED', '[]', 'fixture', CURRENT_TIMESTAMP, 1)", vec![]).await;
    let target = store
        .history_targets(Some(1), None)
        .await
        .unwrap()
        .remove(0);
    let mut left = message(10, "E05.mp4");
    left.caption = "Série: Órbita Azul T01E05\n720p".into();
    let mut right = message(11, "E06.mp4");
    right.caption = "Série: Órbita Azul T01E06\n1080p".into();
    let other = message(9, "E07.mp4");
    let whole = analyze_files(vec![right.clone(), left.clone(), other.clone()]);
    // The first legacy projection is unchanged, the second needs reparsing.
    // There is no confirmation mutation. Seed links with non-automatic provenance.
    let legacy = analyze_files(vec![left.clone(), other]);
    for file in legacy {
        let id = file.media.id;
        let parsed = if id == 10 {
            serde_json::to_string(&file.parsed).unwrap()
        } else {
            "null".into()
        };
        h.exec("INSERT INTO ps_telegram_files (account_id, channel_id, message_id, item_id, media, parsed,
            parts, status, checked_sequence, facet_mask, matched_title_id, episode_ids, situation, match_reason, file_kind)
            VALUES (17, 1, {}, {}, {}, {}, 1, 'COMPLETE', 0, 1, 'nimbo', '[\"n5\"]', 'OWNED', 'FIXTURE_CONFIRMED', 'SERIES')",
            vec![crate::queries::sql_runtime::SqlArg::I64(id.into()), Text(format!("17:1:{id}")),
                 Text(serde_json::to_string(&file.media).unwrap()), Text(parsed)]).await;
    }
    let mut cursor = ComparisonCursor::default();
    assert!(store.compare_page(&mut cursor, &[]).await.unwrap());
    let check_links = || {
        h.rows("SELECT message_id, item_id, matched_title_id, episode_ids, situation, match_reason, file_kind
        FROM ps_telegram_files WHERE account_id = 17 AND channel_id = 1 AND message_id IN (9,10) ORDER BY message_id", &[])
    };
    let assert_links = |rows: Vec<crate::queries::sql_runtime::SqlRow>| {
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(
                row.text("item_id").unwrap(),
                format!("v2:17:1:42:{}", row.i64("message_id").unwrap())
            );
            assert_eq!(row.text("matched_title_id").unwrap(), "nimbo");
            assert_eq!(row.text("episode_ids").unwrap(), r#"["n5"]"#);
            assert_eq!(row.text("situation").unwrap(), "OWNED");
            assert_eq!(row.text("match_reason").unwrap(), "FIXTURE_CONFIRMED");
            assert_eq!(row.text("file_kind").unwrap(), "SERIES");
        }
    };
    assert_links(check_links().await);
    // A later page changes the parse of both previous rows. A repeated
    // message must not remove the saved link through the upsert either.
    for page in [vec![right], vec![left]] {
        store
            .save_history(1, target.clone(), analyze_files(page), vec![], Utc::now())
            .await
            .unwrap();
        assert_links(check_links().await);
    }
    assert!(store.compare_page(&mut cursor, &[]).await.unwrap());
    assert!(!store.compare_page(&mut cursor, &[]).await.unwrap());
    assert_links(check_links().await);
    let rows = h
        .rows(
            "SELECT parsed, situation, message_id FROM ps_telegram_files
        WHERE account_id = 17 AND channel_id = 1 ORDER BY message_id DESC",
            &[],
        )
        .await;
    assert_eq!(rows.len(), whole.len());
    assert_eq!(rows[0].text("situation").unwrap(), "AMBIGUOUS");
    for (row, expected) in rows.iter().zip(whole) {
        assert_eq!(row.i64("message_id").unwrap(), i64::from(expected.media.id));
        assert_eq!(
            row.text("parsed").unwrap(),
            serde_json::to_string(&expected.parsed).unwrap()
        );
    }
}

#[tokio::test]
async fn telegram_album_reprojection_sqlite() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        album_reprojection(&Harness::sqlite_with_catalog().await).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn telegram_album_reprojection_postgres() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::postgres_with_catalog("telegram_album")
            .await
            .expect("isolated database");
        album_reprojection(&h).await;
        h.finish().await;
    })
    .await
    .unwrap();
}

async fn history_target_plans(h: &Harness) {
    use crate::queries::sql_runtime::{SqlRuntime, StoreDatastore};
    // A sparse monitored subset at inventory scale, with room for two pages.
    let seed = "WITH RECURSIVE ids(n) AS (
        SELECT 100 UNION ALL SELECT n + 1 FROM ids WHERE n < 8099
    ) INSERT INTO ps_telegram_channels
        (account_id, id, kind, name, sort_name, level, content, reasons, generation, seen_at, enabled)
        SELECT 17, n, 'CHANNEL', 'fixture', 'fixture', 'NONE', 'MIXED', '[]', 'fixture',
               CURRENT_TIMESTAMP, CASE WHEN n % 20 = 0 THEN 1 ELSE 0 END FROM ids";
    for sql in [seed, "ANALYZE ps_telegram_channels"] {
        SqlRuntime::execute_write(&h.datastore, "telegram_plan_fixture", sql, vec![])
            .await
            .unwrap();
    }
    let (explain, column) = match &h.datastore {
        StoreDatastore::Postgres { .. } => ("EXPLAIN", "QUERY PLAN"),
        StoreDatastore::Sqlite { .. } => ("EXPLAIN QUERY PLAN", "detail"),
    };
    for after in [None, Some(2100)] {
        let (sql, args) = super::history::target_query(None, after);
        let rows =
            SqlRuntime::fetch_all(h.datastore.read_exec(), &format!("{explain} {sql}"), &args)
                .await
                .unwrap();
        let plan = rows
            .iter()
            .map(|row| row.text(column).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains("ps_idx_telegram_monitored"), "{plan}");
        assert!(
            !plan.contains("TEMP B-TREE") && !plan.contains("Sort Key: c."),
            "{plan}"
        );
    }
    if matches!(&h.datastore, StoreDatastore::Sqlite { .. }) {
        file_plans_sqlite(h).await;
    }
}

async fn file_plans_sqlite(h: &Harness) {
    use crate::queries::sql_runtime::SqlArg;
    h.exec(
        "WITH RECURSIVE ids(n) AS (
            SELECT 1 UNION ALL SELECT n + 1 FROM ids WHERE n < 8000
        ) INSERT INTO ps_telegram_files
          (account_id, channel_id, message_id, item_id, media, parsed, parts, status, situation, checked_sequence)
          SELECT 17, 100 + n % 40, n, 'fixture:' || n, 'fixture', 'fixture', 1,
          CASE n % 7 WHEN 0 THEN 'PART' WHEN 1 THEN 'INCOMPLETE' WHEN 2 THEN 'DELETED' ELSE 'COMPLETE' END,
          CASE WHEN n % 11 = 0 THEN 'MISSING' ELSE 'UNKNOWN' END,
          CASE WHEN n % 101 <> 0 THEN n END FROM ids",
        vec![],
    ).await;
    h.exec(
        "INSERT INTO ps_telegram_item_terms (item_id, term)
         SELECT item_id, 'word' || message_id FROM ps_telegram_files WHERE channel_id >= 100",
        vec![],
    )
    .await;
    h.exec("ANALYZE ps_telegram_item_terms", vec![]).await;
    h.exec("ANALYZE ps_telegram_files", vec![]).await;
    let filter = FileFilter {
        search: Some("word12 word1".into()),
        ..Default::default()
    };
    for (sql, args) in [
        super::history::files_query(None, &filter),
        super::history::counts_query(None, &filter),
    ] {
        let plan = h
            .rows(&format!("EXPLAIN QUERY PLAN {sql}"), &args)
            .await
            .iter()
            .map(|r| r.text("detail").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            plan.matches("ps_idx_telegram_term (term>? AND term<?)")
                .count(),
            2,
            "{sql}\n{plan}"
        );
        assert!(plan.contains("ps_idx_telegram_item_id"), "{sql}\n{plan}");
    }
    let list = |channel, status: Option<&str>, situation: Option<&str>| {
        super::history::files_query(
            channel,
            &FileFilter {
                status: status.map(str::to_owned),
                situation: situation.map(str::to_owned),
                ..Default::default()
            },
        )
    };
    for ((sql, args), index) in [
        (list(None, None, None), "ps_idx_telegram_feed"),
        (
            list(None, None, Some("MISSING")),
            "ps_idx_telegram_situation",
        ),
        (list(Some(101), None, None), "ps_idx_telegram_items"),
        (
            list(Some(101), Some(INCOMPLETE), None),
            "ps_idx_telegram_status",
        ),
        (
            list(Some(101), None, Some("MISSING")),
            "ps_idx_telegram_channel_situation",
        ),
        (
            (super::comparison::pending_query(), vec![SqlArg::I64(17)]),
            "ps_idx_telegram_check",
        ),
    ] {
        let plan = h
            .rows(&format!("EXPLAIN QUERY PLAN {sql}"), &args)
            .await
            .iter()
            .map(|r| r.text("detail").unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plan.contains(index), "{sql}\n{plan}");
        assert!(!plan.contains("TEMP B-TREE"), "{sql}\n{plan}");
    }
}

#[tokio::test]
async fn telegram_history_sqlite() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        history_scenario(&Harness::sqlite_with_catalog().await).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn telegram_history_postgres() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::postgres_with_catalog("telegram_history")
            .await
            .expect("isolated database");
        history_scenario(&h).await;
        h.finish().await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn telegram_archived_history_resumes_and_reuses_peer() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::sqlite_with_catalog().await;
        let script = Arc::new(Script::default());
        script.shorter.store(true, Ordering::SeqCst);
        let clock = Arc::new(Clock(
            watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
            watch::channel(None).0,
        ));
        let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        )))));
        use HistoryRequest::{Album, Documents, Revisit, Videos, Window};
        let build = |cache| {
            Arc::new(TelegramService::new(
                Arc::new(super::Store::new(h.datastore.clone())),
                cipher.clone(),
                Arc::new(Factory(script.clone(), cache)),
                clock.clone(),
            ))
        };
        let app = build(Default::default());
        app.configure(123, SecretText::new("a".repeat(32)))
            .await
            .unwrap();
        login_and_wait(&app, &script).await;
        app.enable(1, true).await.unwrap();
        *script.archive.lock().unwrap() = Some(Archive::Complete);
        script.offsets.lock().unwrap().clear();
        script.page_waits.lock().unwrap().push_back((1, 120));
        let app = build(Default::default());
        let window = Window {
            before: 0,
            above: 50,
        };
        let neighbours = Album((11..=29).filter(|&id| id != 20).collect());
        let video = message(20, "E04.mp4");
        let mut doc = message(8, "Nebula.2024.mkv");
        doc.grouped_id = None;
        script.history.lock().unwrap().extend([
            (
                Window {
                    before: 0,
                    above: 0,
                },
                history_page(50, 45, vec![]),
            ),
            (
                Videos { before: 45 },
                history_page(20, 20, vec![video.clone()]),
            ),
            (neighbours.clone(), HistoryStep::Flood(20)),
            (
                neighbours,
                HistoryStep::Page(HistoryPage {
                    photos: vec![
                        (11, 77, "Other".into()),
                        (29, 42, "Nebula, Temporada 3".into()),
                    ],
                    ..Default::default()
                }),
            ),
            (Videos { before: 20 }, history_page(0, 0, vec![])),
            (
                Documents { before: 45 },
                history_page(20, 8, vec![video, doc]),
            ),
            (Documents { before: 8 }, history_page(0, 0, vec![])),
            (window.clone(), history_page(0, 0, vec![])),
            (Revisit(vec![20, 8]), history_page(0, 0, vec![])),
        ]);
        let mut timers = clock.1.subscribe();
        let read = app.request_history(1).await.unwrap();
        for seconds in [120, 20] {
            let deadline = clock.now() + chrono::Duration::seconds(seconds);
            timers.wait_for(|at| *at == Some(deadline)).await.unwrap();
            assert_eq!(
                app.discovery_progress(true).await.unwrap().wait_until,
                Some(deadline)
            );
            assert!(app.history_progress(1).await.unwrap().reading);
            clock
                .0
                .send_replace(deadline - chrono::Duration::seconds(1));
            assert_eq!(
                app.discovery_progress(true).await.unwrap().wait_until,
                Some(deadline)
            );
            clock.0.send_replace(deadline);
        }
        read.await.unwrap();
        let progress = app.history_progress(1).await.unwrap();
        assert_eq!(
            (
                progress.files_read,
                progress.cursor.high,
                progress.cursor.old_before,
                progress.cursor.document_before
            ),
            (2, 50, 20, 8)
        );
        assert!(progress.cursor.videos_done && progress.cursor.exhausted);
        assert_eq!(
            app.files(1, FileFilter::default()).await.unwrap()[0]
                .media
                .photo_caption
                .as_deref(),
            Some("Nebula, Temporada 3")
        );
        assert_eq!(*script.offsets.lock().unwrap(), [0, 1, 1]);
        let before = changes(&h).await;
        app.request_history(1).await.unwrap().await.unwrap();
        assert_eq!(changes(&h).await, before);
        assert_eq!(*script.offsets.lock().unwrap(), [0, 1, 1]);
        assert!(script.history.lock().unwrap().is_empty());

        // A different process has to walk again. A long wait must preserve
        // the archive offset, and cancellation must leave its deadline intact.
        let cache = Cache::default();
        let app = build(cache.clone());
        script.offsets.lock().unwrap().clear();
        script.page_waits.lock().unwrap().push_back((1, 121));
        app.request_history(1).await.unwrap().await.unwrap();
        assert_eq!(
            app.history_progress(1)
                .await
                .unwrap()
                .stop_reason
                .as_deref(),
            Some(refusal::FLOOD_WAIT)
        );
        assert_eq!(
            app.request_history(1)
                .await
                .unwrap_err()
                .validation_reason(),
            Some(refusal::FLOOD_WAIT)
        );
        clock
            .0
            .send_modify(|now| *now += chrono::Duration::seconds(121));
        script
            .history
            .lock()
            .unwrap()
            .push_back((window, HistoryStep::Flood(15)));
        let end = clock.now() + chrono::Duration::seconds(15);
        let read = app.request_history(1).await.unwrap();
        timers.wait_for(|at| *at == Some(end)).await.unwrap();
        assert_eq!(*script.offsets.lock().unwrap(), [0, 1, 1]);
        assert!(cache.lock().unwrap().peers.contains(&1));
        app.enable(1, false).await.unwrap();
        read.await.unwrap();
        assert_eq!(
            app.discovery_progress(true).await.unwrap().wait_until,
            Some(end)
        );
        assert!(!app.history_progress(1).await.unwrap().reading);
        clock.0.send_replace(end);
        app.logout(false).await.unwrap();
        assert!(cache.lock().unwrap().peers.is_empty());
        *script.archive.lock().unwrap() = None;
        script.other_account.store(true, Ordering::SeqCst);
        login_and_wait(&app, &script).await;
        assert_eq!(cache.lock().unwrap().peers.len(), 1);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn telegram_history_automatic_yields_and_manual_drains_both_indexes() {
    use HistoryRequest::{Documents, Videos, Window};
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::sqlite_with_catalog().await;
        let script = Arc::new(Script::default());
        script.shorter.store(true, Ordering::SeqCst);
        let clock = Arc::new(Clock(
            watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
            watch::channel(None).0,
        ));
        let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
            EncryptionKey::generate(),
        )))));
        let build = || {
            Arc::new(TelegramService::new(
                Arc::new(super::Store::new(h.datastore.clone())),
                cipher.clone(),
                Arc::new(Factory(script.clone(), Default::default())),
                clock.clone(),
            ))
        };
        let app = build();
        app.configure(123, SecretText::new("a".repeat(32)))
            .await
            .unwrap();
        login_and_wait(&app, &script).await;
        app.enable(1, true).await.unwrap();
        let pages = |before| {
            (
                Videos { before },
                history_page(before - 1, before - 1, vec![]),
            )
        };
        let head = Window {
            before: 0,
            above: 0,
        };
        script
            .history
            .lock()
            .unwrap()
            .push_back((head, history_page(60, 60, vec![])));
        script
            .history
            .lock()
            .unwrap()
            .extend((42..=60).rev().map(pages));
        let app = build();
        let shutdown = CancellationToken::new();
        let mut timers = clock.1.subscribe();
        let worker = tokio::spawn(app.clone().run_history(shutdown.clone()));
        timers
            .wait_for(|at| *at == Some(clock.now() + chrono::Duration::minutes(5)))
            .await
            .unwrap();
        shutdown.cancel();
        worker.await.unwrap();
        let cursor = app.history_progress(1).await.unwrap().cursor;
        assert_eq!((cursor.old_before, cursor.document_before), (41, 60));
        assert!(!cursor.videos_done && !cursor.exhausted);

        let app = build();
        script.history.lock().unwrap().push_back((
            Window {
                before: 0,
                above: 60,
            },
            history_page(0, 0, vec![]),
        ));
        script
            .history
            .lock()
            .unwrap()
            .extend((2..=41).rev().map(pages));
        script.history.lock().unwrap().extend([
            (Videos { before: 1 }, history_page(0, 0, vec![])),
            (Documents { before: 60 }, history_page(25, 25, vec![])),
            (Documents { before: 25 }, HistoryStep::Flood(121)),
        ]);
        app.request_history(1).await.unwrap().await.unwrap();
        let cursor = app.history_progress(1).await.unwrap().cursor;
        assert_eq!((cursor.old_before, cursor.document_before), (1, 25));
        assert!(cursor.videos_done && !cursor.exhausted);
        clock
            .0
            .send_modify(|at| *at += chrono::Duration::seconds(121));
        let app = build();
        script.history.lock().unwrap().extend([
            (
                Window {
                    before: 0,
                    above: 60,
                },
                history_page(0, 0, vec![]),
            ),
            (Documents { before: 25 }, history_page(0, 0, vec![])),
        ]);
        app.request_history(1).await.unwrap().await.unwrap();
        assert!(app.history_progress(1).await.unwrap().cursor.exhausted);
        assert!(script.history.lock().unwrap().is_empty());
    })
    .await
    .unwrap();
}

fn video(id: i32) -> MessageFile {
    let mut file = message(id, &format!("North.S01E{id}.mkv"));
    file.grouped_id = None;
    file
}

fn hits(newest: i32, oldest: i32, ids: &[i32]) -> HistoryStep {
    history_page(newest, oldest, ids.iter().copied().map(video).collect())
}

async fn search_only_scenario(h: &Harness) {
    use HistoryRequest::{Documents, Revisit, Videos, Window};
    let script = Arc::new(Script::default());
    script.shorter.store(true, Ordering::SeqCst);
    let clock = Arc::new(Clock(
        watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
        watch::channel(None).0,
    ));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let build = || {
        Arc::new(TelegramService::new(
            Arc::new(super::Store::new(h.datastore.clone())),
            cipher.clone(),
            Arc::new(Factory(script.clone(), Default::default())),
            clock.clone(),
        ))
    };
    let app = build();
    app.configure(123, SecretText::new("a".repeat(32)))
        .await
        .unwrap();
    login_and_wait(&app, &script).await;
    // Discovery counts 20 videos in dialogs 1 and 2, and none in 3.
    *script.archive.lock().unwrap() = Some(Archive::Complete);
    let mut progress = app.observe();
    app.refresh().await.unwrap();
    progress.wait_for(|p| !p.running).await.unwrap();
    for id in 1..=3 {
        app.enable(id, true).await.unwrap();
    }
    let window = |above| Window { before: 0, above };
    let empty = || hits(0, 0, &[]);
    let plan = |id, steps: Vec<(HistoryRequest, HistoryStep)>| {
        script
            .dialogs
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .extend(steps);
    };
    let drained = || {
        script
            .dialogs
            .lock()
            .unwrap()
            .values()
            .all(|d| d.is_empty())
    };
    // Each read uses a new process, past any wait left by the previous one.
    let read = async |id| {
        clock
            .0
            .send_modify(|at| *at += chrono::Duration::seconds(121));
        let app = build();
        app.request_history(id).await.unwrap().await.unwrap();
        assert!(drained());
        app.history_progress(id).await.unwrap()
    };

    // The window is empty but both searches have files. Resume halfway.
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(40, 31, &[40, 31])),
            (Videos { before: 31 }, HistoryStep::Flood(121)),
        ],
    );
    let state = read(1).await;
    assert_eq!(state.stop_reason.as_deref(), Some(refusal::FLOOD_WAIT));
    assert_eq!(state.files_read, 2);
    assert!(
        state.cursor
            == HistoryCursor {
                pending_high: 40,
                new_before: 31,
                ..Default::default()
            }
    );
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 31 }, hits(30, 25, &[25])),
            (Videos { before: 25 }, empty()),
            (Documents { before: 0 }, hits(42, 20, &[42, 31, 20])),
            (Documents { before: 20 }, empty()),
        ],
    );
    let state = read(1).await;
    let complete = |old_before, document_before| HistoryCursor {
        old_before,
        document_before,
        videos_done: true,
        exhausted: true,
        ..Default::default()
    };
    assert!(state.cursor == complete(40, 42));
    assert!(state.stop_reason.is_none());
    assert_eq!(state.files_read, 5);

    // An idle pass asks once per index, revisits old files and writes nothing.
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(40, 25, &[40, 31, 25])),
            (Documents { before: 0 }, hits(42, 20, &[42, 31, 20])),
            (Revisit(vec![42, 40, 31, 25, 20]), empty()),
        ],
    );
    let before = changes(h).await;
    let idle = read(1).await;
    assert_eq!(changes(h).await, before);
    assert_eq!(idle.last_read_at, state.last_read_at);

    // Files saved before the interruption are not the covered mark. The next
    // process continues below them instead of stopping at the top.
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(90, 71, &[90, 71])),
            (Videos { before: 71 }, HistoryStep::Flood(121)),
        ],
    );
    let state = read(1).await;
    assert_eq!(
        (
            state.cursor.pending_high,
            state.cursor.new_before,
            state.cursor.old_before
        ),
        (90, 71, 40)
    );
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 71 }, hits(60, 31, &[60, 31])),
            (Documents { before: 0 }, hits(80, 42, &[80, 42])),
            (Revisit(vec![42, 40, 31, 25, 20]), empty()),
        ],
    );
    let state = read(1).await;
    assert!(state.cursor == complete(90, 80));
    assert_eq!(state.files_read, 9);

    // The same holds for documents, without repeating the finished videos.
    plan(
        1,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(90, 90, &[90])),
            (Documents { before: 0 }, hits(140, 121, &[140, 121])),
            (Documents { before: 121 }, HistoryStep::Flood(121)),
        ],
    );
    assert_eq!(read(1).await.cursor.document_before, 80);
    plan(
        1,
        vec![
            (window(0), empty()),
            (Documents { before: 121 }, hits(120, 80, &[120, 80])),
            (Revisit(vec![90, 80, 71, 60, 42, 40, 31, 25, 20]), empty()),
        ],
    );
    let state = read(1).await;
    assert!(state.cursor == complete(90, 140));
    assert_eq!(state.files_read, 12);

    // The window is back. Search covers up to 145 and the window the rest.
    let mut saved = vec![140, 121, 120, 90, 80, 71, 60, 42, 40, 31, 25, 20];
    plan(
        1,
        vec![
            (window(0), hits(150, 141, &[150, 145])),
            (Videos { before: 0 }, hits(145, 90, &[145, 90])),
            (Documents { before: 0 }, hits(140, 140, &[140])),
            (Revisit(saved.clone()), empty()),
        ],
    );
    let state = read(1).await;
    assert_eq!((state.cursor.high, state.files_read), (145, 13));
    saved.insert(0, 145);
    plan(
        1,
        vec![
            (window(145), hits(150, 146, &[150])),
            (Revisit(saved.clone()), empty()),
        ],
    );
    let state = read(1).await;
    saved.insert(0, 150);
    assert!(
        state.cursor
            == HistoryCursor {
                high: 150,
                ..complete(0, 0)
            }
    );
    assert_eq!(state.files_read, 14);
    let rows = app.files(1, FileFilter::default()).await.unwrap();
    assert_eq!(rows.iter().map(|f| f.media.id).collect::<Vec<_>>(), saved);

    // Nothing was delivered. Warn only where discovery counted files, write
    // the warning once, and let a later answer clear it.
    for (id, warning) in [(2, Some(refusal::HISTORY_WITHHELD)), (3, None)] {
        let mut before = None;
        for attempt in 0..2 {
            plan(
                id,
                vec![
                    (window(0), empty()),
                    (Videos { before: 0 }, empty()),
                    (Documents { before: 0 }, empty()),
                ],
            );
            let state = read(id).await;
            assert_eq!(state.stop_reason.as_deref(), warning);
            assert_eq!(state.files_read, 0);
            assert!(state.cursor == complete(0, 0));
            let after = changes(h).await;
            if attempt == 1 {
                assert_eq!(after, before);
            }
            before = after;
        }
    }
    plan(
        2,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(5, 5, &[5])),
            (Videos { before: 5 }, empty()),
            (Documents { before: 0 }, empty()),
        ],
    );
    let state = read(2).await;
    assert!(state.stop_reason.is_none());
    assert_eq!(state.files_read, 1);

    fair_turns(&build, &script, &clock, &saved).await;
}

// Dialog 1 uses the window, 2 finished its search and 3 is in the middle of it.
async fn fair_turns(
    build: &impl Fn() -> Arc<TelegramService>,
    script: &Script,
    clock: &Clock,
    saved: &[i32],
) {
    use HistoryRequest::{Documents, Revisit, Videos, Window};
    let window = |above| Window { before: 0, above };
    let empty = || hits(0, 0, &[]);
    let plan = |id, steps: Vec<(HistoryRequest, HistoryStep)>| {
        script
            .dialogs
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .extend(steps);
    };
    let others = || {
        plan(
            1,
            vec![(window(150), empty()), (Revisit(saved.to_vec()), empty())],
        );
        plan(
            2,
            vec![
                (window(0), empty()),
                (Videos { before: 0 }, hits(5, 5, &[5])),
                (Documents { before: 0 }, empty()),
                (Revisit(vec![5]), empty()),
            ],
        );
    };
    let turns = || {
        let mut ids = std::mem::take(&mut *script.history_reads.lock().unwrap());
        ids.dedup();
        ids
    };
    turns();
    others();
    plan(
        3,
        vec![
            (window(0), empty()),
            (Videos { before: 0 }, hits(900, 900, &[900])),
            (Videos { before: 900 }, HistoryStep::Flood(121)),
            // Only the interrupted dialog is left in this round.
            (window(0), empty()),
            (Videos { before: 900 }, HistoryStep::Flood(121)),
        ],
    );
    let app = build();
    let shutdown = CancellationToken::new();
    let mut timers = clock.1.subscribe();
    let worker = tokio::spawn(app.clone().run_history(shutdown.clone()));
    for expected in [&[1, 2, 3][..], &[3]] {
        let deadline = clock.now() + chrono::Duration::seconds(121);
        timers.wait_for(|at| *at == Some(deadline)).await.unwrap();
        assert_eq!(turns(), expected);
        if expected.len() == 1 {
            // A new round starts with the others, and a long search stops
            // at the page limit: the window plus 19 pages.
            others();
            plan(3, vec![(window(0), empty())]);
            plan(
                3,
                (882..=900)
                    .rev()
                    .map(|before| (Videos { before }, hits(before - 1, before - 1, &[])))
                    .collect(),
            );
        }
        clock.0.send_replace(deadline);
    }
    let deadline = clock.now() + chrono::Duration::minutes(5);
    timers.wait_for(|at| *at == Some(deadline)).await.unwrap();
    assert_eq!(turns(), [1, 2, 3]);
    let cursor = app.history_progress(3).await.unwrap().cursor;
    assert_eq!((cursor.pending_high, cursor.new_before), (900, 881));
    assert!(!cursor.videos_done);
    shutdown.cancel();
    worker.await.unwrap();

    // The pass covers the dialog being read and those still waiting, but a
    // request for one it already finished takes over the slot.
    let finished = || vec![(window(150), empty()), (Revisit(saved.to_vec()), empty())];
    let blocked = || vec![(window(0), HistoryStep::AwaitCancel)];
    plan(1, finished());
    plan(2, blocked());
    let app = build();
    let shutdown = CancellationToken::new();
    let worker = tokio::spawn(app.clone().run_history(shutdown.clone()));
    script.history_entered.notified().await;
    for id in [2, 3] {
        assert_eq!(
            app.request_history(id)
                .await
                .err()
                .unwrap()
                .validation_reason(),
            Some(refusal::HISTORY_IN_PROGRESS)
        );
    }
    assert!(app.history_progress(2).await.unwrap().reading);
    plan(1, finished());
    plan(3, blocked());
    app.request_history(1).await.unwrap().await.unwrap();
    script.history_cancelled.notified().await;
    script.history_entered.notified().await;
    assert!(app.history_progress(3).await.unwrap().reading);
    shutdown.cancel();
    script.history_cancelled.notified().await;
    worker.await.unwrap();
}

#[tokio::test]
async fn telegram_search_only_history_sqlite() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        search_only_scenario(&Harness::sqlite_with_catalog().await).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires SCRYER_TEST_POSTGRES_URL pointing to an isolated PostgreSQL test database"]
async fn telegram_search_only_history_postgres() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        let h = Harness::postgres_with_catalog("telegram_search_only")
            .await
            .expect("isolated database");
        search_only_scenario(&h).await;
        h.finish().await;
    })
    .await
    .unwrap();
}
