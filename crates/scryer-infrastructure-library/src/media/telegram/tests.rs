//! Exercise the real cipher and repositories with no Telegram network or timers.
use crate::drive_connections::KeyedDriveSecretCipher;
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::tests::Harness;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scryer_application::drive_connections::SecretText;
use scryer_application::telegram::*;
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

struct Clock(watch::Sender<DateTime<Utc>>);

#[async_trait]
impl TelegramClock for Clock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.borrow()
    }

    async fn until(&self, end: DateTime<Utc>) {
        self.0
            .subscribe()
            .wait_for(|now| *now >= end)
            .await
            .unwrap();
    }
}

#[derive(Default)]
struct Script {
    scan: Notify,
    shorter: AtomicBool,
    restored: AtomicBool,
    unconfirmed: AtomicBool,
}

struct Fake(Arc<Script>, i64, bool);

struct Factory(Arc<Script>);

impl Gateway for Factory {
    fn open(&self, _: i32, _: SecretText, session: Option<SecretText>) -> Remote<Box<dyn Client>> {
        if let Some(value) = session {
            assert_eq!(value.expose(), "fixture-session");
            self.0.restored.store(true, Ordering::SeqCst);
        }
        Ok(Box::new(Fake(self.0.clone(), 0, false)))
    }
}

#[async_trait]
impl Client for Fake {
    async fn login(&mut self, step: Step, _: &CancellationToken) -> Remote<Challenge> {
        Ok(match step {
            Step::Qr => Challenge::Qr(SecretText::new("fixture-url"), 2_000_000_000),
            Step::Advance => {
                self.0.scan.notified().await;
                Challenge::Authorized
            }
            Step::Phone(_) => Challenge::Code,
            Step::Code(_) => Challenge::Password,
            Step::Password(value) if value.expose() == "correct" => Challenge::Authorized,
            Step::Password(_) => return Err(Failure::new(refusal::INVALID_PASSWORD)),
        })
    }

    fn session(&self) -> Remote<SecretText> {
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

    async fn page(&mut self, _: &CancellationToken) -> Remote<Page> {
        if self.1 == 1 && !self.2 {
            self.2 = true;
            return Err(Failure::flood(60));
        }
        self.1 += 1;
        Ok(Page {
            more: self.1 < 3 && !self.0.shorter.load(Ordering::SeqCst),
            channels: vec![Peer {
                id: self.1,
                name: format!("Filmes 1080p dublado {}", self.1),
                username: None,
                description: None,
                kind: suggest::ChannelKind::Channel,
                restricted: false,
                last_message_at: None,
            }],
        })
    }

    async fn counts(&mut self, id: i64, _: &CancellationToken) -> Remote<Counts> {
        Ok(Counts {
            videos: if id == 3 { 0 } else { 20 },
            documents: 0,
            inexact: false,
        })
    }

    async fn sample(&mut self, id: i64, _: &CancellationToken) -> Remote<Vec<String>> {
        assert_ne!(id, 3, "a known empty dialog must not be sampled");
        Ok(vec!["Example.2024.1080p.mkv".into()])
    }
}

async fn scenario(h: &Harness) {
    let script = Arc::new(Script::default());
    let clock = Arc::new(Clock(
        watch::channel("2026-01-01T00:00:00Z".parse().unwrap()).0,
    ));
    let cipher = Arc::new(KeyedDriveSecretCipher::new(Arc::new(RwLock::new(Some(
        EncryptionKey::generate(),
    )))));
    let build = || {
        Arc::new(TelegramService::new(
            Arc::new(super::Store::new(h.datastore.clone())),
            cipher.clone(),
            Arc::new(Factory(script.clone())),
            clock.clone(),
        ))
    };
    let app = build();
    app.configure(123, SecretText::new("a".repeat(32)))
        .await
        .unwrap();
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
    app.refresh().await.unwrap();
    // A manual refresh must still respect the previous flood deadline.
    assert!(progress.borrow().wait_until.is_some());
    clock
        .0
        .send_modify(|at| *at += chrono::Duration::seconds(60));
    progress
        .wait_for(|p| !p.running && p.pages == 1 && p.error.is_none())
        .await
        .unwrap();
    let rows = app.list(Filter::default()).await.unwrap();
    assert!(rows[0].enabled && rows[0].present && !rows[1].present);
    assert_eq!(rows[0].library_id.as_deref(), Some("movie_default_library"));
    assert_eq!(app.enable_suggested(vec![2]).await.unwrap(), 0);
    app.enable(1, false).await.unwrap();
    app.destination(1, None).await.unwrap();
    app.logout().await.unwrap();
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
    // Include departed dialogs in the cap. A rejected page must not update
    // even the existing rows that appeared before its first new ID.
    let store = super::Store::new(h.datastore.clone());
    let mut existing = app.list(Filter::default()).await.unwrap()[0].clone();
    h.exec(
        "WITH RECURSIVE ids(n) AS (
            SELECT 4 UNION ALL SELECT n + 1 FROM ids WHERE n < 10000
         ) INSERT INTO ps_telegram_channels
           (id, kind, name, sort_name, level, content, reasons, generation, seen_at)
         SELECT n, 'GROUP', 'Test', 'test', 'NONE', 'MIXED', '[]', 'seed', {} FROM ids",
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
        app.logout().await.unwrap_err().validation_reason(),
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
    assert_eq!(
        h.count(
            "SELECT COUNT(*) AS n FROM ps_telegram_account WHERE session_encrypted IS NOT NULL",
            &[]
        )
        .await,
        0
    );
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
async fn telegram_postgres() {
    tokio::time::timeout(std::time::Duration::from_secs(90), async {
        if let Some(h) = Harness::postgres_with_catalog("telegram").await {
            scenario(&h).await;
            h.finish().await;
        }
    })
    .await
    .unwrap();
}
