use chrono::{DateTime, Duration, Utc};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

use super::{refusal::*, *};
use crate::AppResult;
use crate::drive_connections::{SecretText, ports::DriveSecretCipher};

// Separate authenticated envelope labels. A Drive account, a different
// revision or the other Telegram secret cannot be substituted on opening.
const API: &str = "telegram:api";
const SESSION: &str = "telegram:session";

type Reply = oneshot::Sender<AppResult<()>>;
type Command = (Step, Reply);

struct Attempt {
    owner: String,
    expires: DateTime<Utc>,
    commands: mpsc::Receiver<Command>,
    reply: Option<Reply>,
}

fn accepts(phase: Option<LoginPhase>, step: &Step) -> bool {
    matches!(
        (phase, step),
        (Some(LoginPhase::Code), Step::Code(_)) | (Some(LoginPhase::Password), Step::Password(_))
    )
}

pub(super) enum Work {
    Idle,
    Login {
        owner: String,
        tx: mpsc::Sender<Command>,
        cancel: CancellationToken,
        done: CancellationToken,
    },
    Discovery {
        cancel: CancellationToken,
        done: CancellationToken,
    },
}

pub struct TelegramService {
    pub(super) store: Arc<dyn Repository>,
    cipher: Arc<dyn DriveSecretCipher>,
    gateway: Arc<dyn Gateway>,
    pub(super) clock: Arc<dyn TelegramClock>,
    pub(super) work: Mutex<Work>,
    login: watch::Sender<(String, Login)>,
    pub(super) progress: watch::Sender<Progress>,
}

impl TelegramService {
    pub fn new(
        store: Arc<dyn Repository>,
        cipher: Arc<dyn DriveSecretCipher>,
        gateway: Arc<dyn Gateway>,
        clock: Arc<dyn TelegramClock>,
    ) -> Self {
        Self {
            store,
            cipher,
            gateway,
            clock,
            work: Mutex::new(Work::Idle),
            login: watch::channel(Default::default()).0,
            progress: watch::channel(Progress::default()).0,
        }
    }

    pub fn observe(&self) -> watch::Receiver<Progress> {
        self.progress.subscribe()
    }

    pub async fn connection(&self) -> AppResult<Connection> {
        self.store.connection().await
    }

    pub fn login(&self, actor: &str) -> Login {
        let snapshot = self.login.borrow();
        let mut login = snapshot.1.clone();
        if login.expires_at.is_some_and(|at| at <= self.clock.now()) {
            return Login::default();
        }
        if snapshot.0 != actor || login.qr_expires_at.is_some_and(|at| at <= self.clock.now()) {
            login.qr_url = None;
        }
        login
    }

    pub async fn configure(&self, id: i32, hash: SecretText) -> AppResult<()> {
        if id <= 0
            || hash.expose().len() != 32
            || !hash.expose().bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(refused(INVALID_CREDENTIALS));
        }
        let guard = self.work.lock().await;
        if !matches!(*guard, Work::Idle) {
            return Err(refused(BUSY));
        }
        let account = self.connection().await?;
        if account.connected {
            return Err(refused(INVALID_STATE));
        }
        let rev = account
            .revision
            .checked_add(1)
            .ok_or_else(|| refused(INVALID_STATE))?;
        let plain = SecretText::new(format!("{id}:{}", hash.expose()));
        let api = self
            .cipher
            .seal(API, rev, &plain)
            .map_err(|_| refused(KEY_UNAVAILABLE))?;
        self.store.configure(rev, api, self.clock.now()).await
    }

    pub(super) fn open(&self, data: &Credentials) -> AppResult<Box<dyn Client>> {
        let api = self
            .cipher
            .open(API, data.revision, &data.api)
            .map_err(|_| refused(SECRET_UNREADABLE))?;
        let (id, hash) = api
            .expose()
            .split_once(':')
            .ok_or_else(|| refused(SECRET_UNREADABLE))?;
        let id = id.parse().map_err(|_| refused(SECRET_UNREADABLE))?;
        let session = data
            .session
            .as_ref()
            .map(|s| self.cipher.open(SESSION, data.revision, s))
            .transpose()
            .map_err(|_| refused(SECRET_UNREADABLE))?;
        self.gateway
            .open(id, SecretText::new(hash), session)
            .map_err(|e| refused(e.code))
    }

    pub(super) async fn credentials(&self) -> AppResult<Credentials> {
        self.store
            .credentials()
            .await?
            .ok_or_else(|| refused(NOT_CONFIGURED))
    }

    pub async fn begin(self: &Arc<Self>, actor: &str, phone: Option<SecretText>) -> AppResult<()> {
        let mut work = self.work.lock().await;
        if !matches!(*work, Work::Idle) {
            return Err(refused(BUSY));
        }
        if self.waiting() {
            return Err(refused(FLOOD_WAIT));
        }
        let data = self.credentials().await?;
        if data.session.is_some() {
            return Err(refused(INVALID_STATE));
        }
        let mut client = self.open(&data)?;
        let owner = actor.to_owned();
        let cancel = CancellationToken::new();
        let done = CancellationToken::new();
        let (tx, rx) = mpsc::channel(1);
        *work = Work::Login {
            owner: owner.clone(),
            tx,
            cancel: cancel.clone(),
            done: done.clone(),
        };
        let expires = self.clock.now() + Duration::minutes(10);
        let (reply, result) = oneshot::channel();
        let mut attempt = Attempt {
            owner,
            expires,
            commands: rx,
            reply: Some(reply),
        };
        let step = phone.map_or(Step::Qr, Step::Phone);
        let service = self.clone();
        tokio::spawn(async move {
            let outcome = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(refused(CANCELLED)),
                _ = service.clock.until(expires) => Err(refused(LOGIN_EXPIRED)),
                result = service.challenge_loop(&mut attempt, client.as_mut(), step, &cancel) => result,
            };
            service.login.send_replace(Default::default());
            let mut work = service.work.lock().await;
            let outcome = match outcome {
                Ok(()) if !cancel.is_cancelled() && service.clock.now() < expires => {
                    service
                        .persist_session(data.revision, client.as_ref())
                        .await
                }
                Ok(()) if cancel.is_cancelled() => Err(refused(CANCELLED)),
                Ok(()) => Err(refused(LOGIN_EXPIRED)),
                Err(error) => Err(error),
            };
            let result = match outcome {
                Ok(()) => {
                    service.launch(&mut work, data.revision, client);
                    Ok(())
                }
                Err(mut error) => {
                    if client.close().await.is_err() {
                        error = refused(LOGOUT_UNCONFIRMED);
                    }
                    let code = error.validation_reason().unwrap_or(STORE);
                    service.failure(data.revision, code).await;
                    *work = Work::Idle;
                    Err(error)
                }
            };
            done.cancel();
            if let Some(reply) = attempt.reply {
                let _ = reply.send(result);
            }
        });
        drop(work);
        result.await.map_err(|_| refused(UNAVAILABLE))?
    }

    async fn persist_session(&self, revision: i64, client: &dyn Client) -> AppResult<()> {
        let session = client.session().map_err(|e| refused(e.code))?;
        let sealed = self
            .cipher
            .seal(SESSION, revision, &session)
            .map_err(|_| refused(KEY_UNAVAILABLE))?;
        self.store
            .session(revision, Some(sealed), None, self.clock.now())
            .await
    }

    async fn challenge_loop(
        &self,
        attempt: &mut Attempt,
        client: &mut dyn Client,
        mut step: Step,
        cancel: &CancellationToken,
    ) -> AppResult<()> {
        let mut phase = None;
        loop {
            let advancing = matches!(step, Step::Advance);
            match client.login(step, cancel).await {
                Ok(Challenge::Authorized) => return Ok(()),
                Ok(challenge) => {
                    let (next, qr_url, qr_expires_at) = match challenge {
                        Challenge::Qr(url, at) => (
                            LoginPhase::Qr,
                            Some(url),
                            DateTime::from_timestamp(i64::from(at), 0),
                        ),
                        Challenge::Code => (LoginPhase::Code, None, None),
                        Challenge::Password => (LoginPhase::Password, None, None),
                        Challenge::Authorized => unreachable!(),
                    };
                    phase = Some(next);
                    self.login.send_replace((
                        attempt.owner.clone(),
                        Login {
                            phase,
                            qr_url,
                            qr_expires_at,
                            expires_at: Some(attempt.expires),
                        },
                    ));
                    if let Some(tx) = attempt.reply.take() {
                        let _ = tx.send(Ok(()));
                    }
                }
                Err(e) => {
                    if let Some(seconds) = e.seconds {
                        self.flood(seconds);
                    }
                    if phase.is_none()
                        || !matches!(e.code, INVALID_CODE | INVALID_PASSWORD | FLOOD_WAIT)
                    {
                        return Err(refused(e.code));
                    }
                    if let Some(tx) = attempt.reply.take() {
                        let _ = tx.send(Err(refused(e.code)));
                    }
                    if advancing {
                        self.await_limit().await;
                    }
                }
            }
            if phase == Some(LoginPhase::Qr) {
                step = Step::Advance;
            } else {
                // A second submission can already be queued when the first
                // one changes the challenge or triggers a rate limit.
                loop {
                    let (command, tx) = attempt
                        .commands
                        .recv()
                        .await
                        .ok_or_else(|| refused(CANCELLED))?;
                    if self.waiting() {
                        let _ = tx.send(Err(refused(FLOOD_WAIT)));
                    } else if accepts(phase, &command) {
                        attempt.reply = Some(tx);
                        step = command;
                        break;
                    } else {
                        let _ = tx.send(Err(refused(INVALID_STATE)));
                    }
                }
            }
        }
    }

    pub async fn submit(&self, actor: &str, step: Step) -> AppResult<()> {
        let (tx, result) = oneshot::channel();
        {
            let work = self.work.lock().await;
            let Work::Login {
                owner,
                tx: commands,
                ..
            } = &*work
            else {
                return Err(refused(INVALID_STATE));
            };
            if actor != owner || !accepts(self.login(actor).phase, &step) {
                return Err(refused(INVALID_STATE));
            }
            if self.waiting() {
                return Err(refused(FLOOD_WAIT));
            }
            commands.try_send((step, tx)).map_err(|_| refused(BUSY))?;
        }
        result.await.map_err(|_| refused(INVALID_STATE))?
    }

    pub async fn cancel_login(&self, actor: &str) -> AppResult<()> {
        let done = {
            let work = self.work.lock().await;
            let Work::Login {
                owner,
                cancel,
                done,
                ..
            } = &*work
            else {
                return Err(refused(INVALID_STATE));
            };
            if owner != actor {
                return Err(refused(INVALID_STATE));
            }
            cancel.cancel();
            done.clone()
        };
        done.cancelled().await;
        if self.progress.borrow().error == Some(LOGOUT_UNCONFIRMED) {
            return Err(refused(LOGOUT_UNCONFIRMED));
        }
        Ok(())
    }

    pub async fn logout(&self) -> AppResult<()> {
        let mut work = self.work.lock().await;
        if let Work::Discovery { cancel, done } = &*work {
            let done = done.clone();
            cancel.cancel();
            drop(work);
            done.cancelled().await;
            work = self.work.lock().await;
        }
        if !matches!(*work, Work::Idle) {
            return Err(refused(BUSY));
        }
        let data = self.credentials().await?;
        if data.session.is_none() {
            return Err(refused(INVALID_STATE));
        }
        let confirmed = match self.open(&data) {
            Ok(mut client) => client.close().await.is_ok(),
            Err(_) => false,
        };
        let error = (!confirmed).then_some(LOGOUT_UNCONFIRMED);
        self.store
            .session(data.revision, None, error, self.clock.now())
            .await?;
        error.map_or(Ok(()), |code| Err(refused(code)))
    }

    pub async fn list(&self, filter: Filter) -> AppResult<Vec<Channel>> {
        if !(1..=200).contains(&filter.limit.unwrap_or(50))
            || !(0..=10_000).contains(&filter.offset.unwrap_or(0))
            || filter.search.as_ref().is_some_and(|q| q.len() > 512)
            || !matches!(
                filter.level.as_deref(),
                None | Some("SUGGESTED" | "MAYBE" | "NONE")
            )
            || !matches!(filter.kind.as_deref(), None | Some("CHANNEL" | "GROUP"))
        {
            return Err(refused(INVALID_REQUEST));
        }
        self.store.list(filter).await
    }

    pub async fn enable_suggested(&self, ids: Vec<i64>) -> AppResult<i32> {
        if ids.is_empty() || ids.len() > MAX_CHANNELS {
            return Err(refused(INVALID_REQUEST));
        }
        self.store.enable(ids, true, true).await
    }

    pub async fn enable(&self, id: i64, enabled: bool) -> AppResult<()> {
        if self.store.enable(vec![id], enabled, false).await? != 1 {
            return Err(refused(INVALID_REQUEST));
        }
        Ok(())
    }

    pub async fn destination(&self, id: i64, library: Option<String>) -> AppResult<()> {
        self.store.destination(id, library).await
    }
}
