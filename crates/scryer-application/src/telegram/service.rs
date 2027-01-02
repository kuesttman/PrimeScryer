use chrono::{DateTime, Duration, Utc};
use std::sync::{Arc, OnceLock};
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
    revision: i64,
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

#[derive(Clone, Default)]
pub(super) struct Completion {
    done: CancellationToken,
    error: Arc<OnceLock<&'static str>>,
}

impl Completion {
    pub(super) async fn wait(&self) -> AppResult<()> {
        self.done.cancelled().await;
        self.error
            .get()
            .copied()
            .map_or(Ok(()), |code| Err(refused(code)))
    }

    fn finish(self, error: Option<&'static str>) {
        if let Some(code) = error {
            let _ = self.error.set(code);
        }
        self.done.cancel();
    }

    fn interrupted(self, service: &TelegramService, work: &mut Work) {
        *work = Work::Idle;
        service.login.send_replace(Default::default());
        service.progress.send_modify(|p| {
            p.running = false;
            p.error = Some(UNAVAILABLE);
        });
        service.settle_leave(&Failure::new(UNAVAILABLE));
        self.finish(Some(UNAVAILABLE));
    }
}

// The task owns the slot until it publishes completion or hands it off to
// discovery. Panic and task abortion must also release any cancellation waiters.
pub(super) struct WorkGuard {
    service: Arc<TelegramService>,
    completion: Option<Completion>,
}

impl WorkGuard {
    pub(super) fn new(service: &Arc<TelegramService>, done: Completion) -> Self {
        Self {
            service: service.clone(),
            completion: Some(done),
        }
    }

    pub(super) fn finish(mut self, error: Option<&'static str>) {
        if let Some(completion) = self.completion.take() {
            completion.finish(error);
        }
    }
}

impl Drop for WorkGuard {
    fn drop(&mut self) {
        let Some(completion) = self.completion.take() else {
            return;
        };
        if let Ok(mut work) = self.service.work.try_lock() {
            completion.interrupted(&self.service, &mut work);
        } else {
            let service = self.service.clone();
            tokio::spawn(async move {
                let mut work = service.work.lock().await;
                completion.interrupted(&service, &mut work);
            });
        }
    }
}

pub(super) enum Work {
    Idle,
    Login {
        owner: String,
        tx: mpsc::Sender<Command>,
        cancel: CancellationToken,
        done: Completion,
    },
    History {
        automatic: bool,
        cancel: CancellationToken,
        done: Completion,
        channels: std::collections::HashSet<i64>,
        reading: Option<i64>,
    },
    Discovery {
        cancel: CancellationToken,
        done: Completion,
    },
    Leave {
        cancel: CancellationToken,
        /// Outlives `cancel`, to settle a departure already requested.
        check: CancellationToken,
        done: Completion,
    },
}

pub struct TelegramService {
    pub(super) store: Arc<dyn Repository>,
    cipher: Arc<dyn DriveSecretCipher>,
    gateway: Arc<dyn Gateway>,
    pub(super) clock: Arc<dyn TelegramClock>,
    pub(super) work: Mutex<Work>,
    pub(super) compare_wake: tokio::sync::Notify,
    pub(super) history_wake: tokio::sync::Notify,
    pub(super) history_shutdown: CancellationToken,
    history_admission: Mutex<()>,
    pub(super) revisits: Mutex<std::collections::HashMap<(i64, i64), i32>>,
    login: watch::Sender<(String, Login)>,
    pub(super) progress: watch::Sender<Progress>,
    pub(super) departures: watch::Sender<Departures>,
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
            compare_wake: Default::default(),
            history_wake: Default::default(),
            history_shutdown: CancellationToken::new(),
            history_admission: Mutex::new(()),
            revisits: Default::default(),
            login: watch::channel(Default::default()).0,
            progress: watch::channel(Progress::default()).0,
            departures: watch::channel(Departures::default()).0,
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
        let previous = self.store.credentials().await?;
        let mut wait_until = None;
        if let Some(data) = &previous {
            if data.session.is_some() || data.revocation_pending {
                return Err(refused(INVALID_STATE));
            }
            wait_until = self
                .active_wait(data.wait_until)
                .or_else(|| self.active_wait(self.progress.borrow().wait_until));
            // If the old envelope is unreadable, keep the bounded wait.
            if wait_until.is_some()
                && self
                    .open_api(data)
                    .is_ok_and(|(previous_id, _)| previous_id != id)
            {
                wait_until = None;
            }
        }
        let rev = previous
            .as_ref()
            .map_or(0, |data| data.revision)
            .checked_add(1)
            .ok_or_else(|| refused(INVALID_STATE))?;
        let plain = SecretText::new(format!("{id}:{}", hash.expose()));
        let api = self
            .cipher
            .seal(API, rev, &plain)
            .map_err(|_| refused(KEY_UNAVAILABLE))?;
        self.store
            .configure(rev, api, wait_until, self.clock.now())
            .await?;
        self.gateway.forget_dialogs();
        self.progress.send_modify(|p| p.wait_until = wait_until);
        Ok(())
    }

    fn open_api(&self, data: &Credentials) -> AppResult<(i32, SecretText)> {
        let api = self
            .cipher
            .open(API, data.revision, &data.api)
            .map_err(|_| refused(SECRET_UNREADABLE))?;
        let (id, hash) = api
            .expose()
            .split_once(':')
            .ok_or_else(|| refused(SECRET_UNREADABLE))?;
        let id = id.parse().map_err(|_| refused(SECRET_UNREADABLE))?;
        Ok((id, SecretText::new(hash)))
    }

    pub(super) fn open(&self, data: &Credentials) -> AppResult<Box<dyn Client>> {
        let (id, hash) = self.open_api(data)?;
        let session = data
            .session
            .as_ref()
            .map(|s| self.cipher.open(SESSION, data.revision, s))
            .transpose()
            .map_err(|_| refused(SECRET_UNREADABLE))?;
        self.gateway
            .open(data.revision, data.owner, id, hash, session)
            .map_err(|e| refused(e.code))
    }

    pub(super) async fn credentials(&self) -> AppResult<Credentials> {
        let data = self
            .store
            .credentials()
            .await?
            .ok_or_else(|| refused(NOT_CONFIGURED))?;
        if let Some(deadline) = self.active_wait(data.wait_until) {
            self.progress.send_modify(|p| p.wait_until = Some(deadline));
        }
        Ok(data)
    }

    pub async fn begin(self: &Arc<Self>, actor: &str, phone: Option<SecretText>) -> AppResult<()> {
        let mut work = self.work.lock().await;
        if !matches!(*work, Work::Idle) {
            return Err(refused(BUSY));
        }
        let data = self.credentials().await?;
        if data.session.is_some() || data.revocation_pending {
            return Err(refused(INVALID_STATE));
        }
        if self.waiting() {
            return Err(refused(FLOOD_WAIT));
        }
        let mut client = self.open(&data)?;
        let owner = actor.to_owned();
        let cancel = CancellationToken::new();
        let done = Completion::default();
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
            revision: data.revision,
            expires,
            commands: rx,
            reply: Some(reply),
        };
        let step = phone.map_or(Step::Qr, Step::Phone);
        let service = self.clone();
        let guard = WorkGuard::new(self, done);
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
                Ok(id) if !cancel.is_cancelled() && service.clock.now() < expires => {
                    match client.session() {
                        Ok(session) => {
                            service
                                .persist_session(data.revision, Some(id), session)
                                .await
                        }
                        Err(e) => Err(refused(e.code)),
                    }
                }
                Ok(_) if cancel.is_cancelled() => Err(refused(CANCELLED)),
                Ok(_) => Err(refused(LOGIN_EXPIRED)),
                Err(error) => Err(error),
            };
            let result = match outcome {
                Ok(()) => {
                    service.launch(&mut work, data.revision, client);
                    Ok(())
                }
                Err(mut error) => {
                    if client.close().await.is_err()
                        || error.validation_reason() == Some(LOGOUT_UNCONFIRMED)
                    {
                        // A lost authorization reply can leave a live key even
                        // when the last local state was a login challenge.
                        match client.session() {
                            // A closed client without a retained key has no
                            // session to save. Keep the original login failure.
                            Err(e) if e.code == INVALID_STATE => {}
                            Err(e) => error = refused(e.code),
                            Ok(session) => {
                                error = service
                                    .persist_session(data.revision, None, session)
                                    .await
                                    .err()
                                    .unwrap_or_else(|| refused(LOGOUT_UNCONFIRMED));
                            }
                        }
                    }
                    let code = error.validation_reason().unwrap_or(STORE);
                    service.failure(data.revision, code).await;
                    *work = Work::Idle;
                    Err(error)
                }
            };
            let cancellation_error = result
                .as_ref()
                .err()
                .and_then(|error| error.validation_reason())
                .filter(|code| *code != CANCELLED);
            guard.finish(cancellation_error);
            if let Some(reply) = attempt.reply {
                let _ = reply.send(result);
            }
        });
        drop(work);
        result.await.map_err(|_| refused(UNAVAILABLE))?
    }

    async fn persist_session(
        &self,
        revision: i64,
        account_id: Option<i64>,
        session: SecretText,
    ) -> AppResult<()> {
        let sealed = self
            .cipher
            .seal(SESSION, revision, &session)
            .map_err(|_| refused(KEY_UNAVAILABLE))?;
        match account_id {
            Some(id) => {
                self.store
                    .connect(revision, id, sealed, self.clock.now())
                    .await
            }
            None => {
                self.store
                    .pending_revocation(revision, sealed, self.clock.now())
                    .await
            }
        }
    }

    async fn challenge_loop(
        &self,
        attempt: &mut Attempt,
        client: &mut dyn Client,
        mut step: Step,
        cancel: &CancellationToken,
    ) -> AppResult<i64> {
        let mut phase = None;
        loop {
            let advancing = matches!(step, Step::Advance);
            match client.login(step, cancel).await {
                Ok(Challenge::Authorized(id)) => return Ok(id),
                Ok(challenge) => {
                    let (next, qr_url, qr_expires_at) = match challenge {
                        Challenge::Qr(url, at) => (
                            LoginPhase::Qr,
                            Some(url),
                            DateTime::from_timestamp(i64::from(at), 0),
                        ),
                        Challenge::Code => (LoginPhase::Code, None, None),
                        Challenge::Password => (LoginPhase::Password, None, None),
                        Challenge::Authorized(_) => unreachable!(),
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
                        self.flood(attempt.revision, seconds).await?;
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
        done.wait().await
    }

    // Serialize admission across the gap where we must drop the work lock
    // for Completion. A pending wake cannot reclaim the automatic slot.
    // A manual read never interrupts a pass that will still read its dialog.
    pub(super) async fn acquire_work(
        &self,
        automatic: bool,
        channel: Option<i64>,
    ) -> AppResult<tokio::sync::MutexGuard<'_, Work>> {
        let _admission = self.history_admission.lock().await;
        let mut work = self.work.lock().await;
        if !automatic
            && let Work::History {
                automatic: true,
                cancel,
                done,
                channels,
                ..
            } = &*work
        {
            if !cancel.is_cancelled() && channel.is_some_and(|id| channels.contains(&id)) {
                return Err(refused(HISTORY_IN_PROGRESS));
            }
            let done = done.clone();
            cancel.cancel();
            // The admission lock keeps the automatic worker out until the
            // caller has the slot, even if the manual request is refused.
            self.history_wake.notify_one();
            drop(work);
            done.wait().await?;
            work = self.work.lock().await;
        }
        if !matches!(*work, Work::Idle) {
            return Err(refused(BUSY));
        }
        Ok(work)
    }

    pub async fn logout(&self, forget: bool) -> AppResult<()> {
        let mut work = self.work.lock().await;
        if let Work::Discovery { cancel, done }
        | Work::Leave {
            check: cancel,
            done,
            ..
        }
        | Work::History { cancel, done, .. } = &*work
        {
            let done = done.clone();
            cancel.cancel();
            drop(work);
            done.wait().await?;
            work = self.work.lock().await;
        }
        if !matches!(*work, Work::Idle) {
            return Err(refused(BUSY));
        }
        let data = self.credentials().await?;
        let session = data
            .session
            .as_ref()
            .ok_or_else(|| refused(INVALID_STATE))?;
        // Fence off reads before the RPC, including if the caller disconnects.
        if !data.revocation_pending {
            self.store
                .pending_revocation(data.revision, session.clone(), self.clock.now())
                .await?;
        }
        self.gateway.forget_dialogs();
        self.departures.send_replace(Departures::default());
        self.revisits.lock().await.clear();
        let confirmed = match self.open(&data) {
            Ok(mut client) => client.close().await.is_ok(),
            Err(_) => false,
        };
        if !confirmed && !forget {
            return Err(refused(LOGOUT_UNCONFIRMED));
        }
        self.store.disconnect(data.revision, self.clock.now()).await
    }

    fn validate_search(kind: Option<&str>, search: Option<&str>) -> AppResult<()> {
        if search.is_some_and(|q| q.len() > 512)
            || !matches!(kind, None | Some("CHANNEL" | "GROUP"))
        {
            return Err(refused(INVALID_REQUEST));
        }
        Ok(())
    }

    pub async fn counts(
        &self,
        kind: Option<String>,
        search: Option<String>,
    ) -> AppResult<ChannelCounts> {
        Self::validate_search(kind.as_deref(), search.as_deref())?;
        self.store.counts(kind, search).await
    }

    pub async fn list(&self, filter: Filter) -> AppResult<Vec<Channel>> {
        Self::validate_search(filter.kind.as_deref(), filter.search.as_deref())?;
        if !(1..=200).contains(&filter.limit.unwrap_or(50))
            || !(0..=10_000).contains(&filter.offset.unwrap_or(0))
            || !matches!(
                filter.level.as_deref(),
                None | Some("SUGGESTED" | "MAYBE" | "NONE")
            )
        {
            return Err(refused(INVALID_REQUEST));
        }
        self.store.list(filter).await
    }

    // The batch read which dialogs are sources when it was confirmed. One
    // enabled after that would be left without the operator's word.
    fn refuse_while_leaving(work: &Work) -> AppResult<()> {
        match work {
            Work::Leave { .. } => Err(refused(BUSY)),
            _ => Ok(()),
        }
    }

    pub async fn enable_suggested(&self, ids: Vec<i64>) -> AppResult<i32> {
        if ids.is_empty() || ids.len() > MAX_CHANNELS {
            return Err(refused(INVALID_REQUEST));
        }
        let work = self.work.lock().await;
        Self::refuse_while_leaving(&work)?;
        let count = self.store.enable(ids, true, true).await?;
        if count > 0 {
            self.history_wake.notify_one();
        }
        Ok(count)
    }

    pub async fn enable(&self, id: i64, enabled: bool) -> AppResult<()> {
        let work = self.work.lock().await;
        if enabled {
            Self::refuse_while_leaving(&work)?;
        }
        if self.store.enable(vec![id], enabled, false).await? != 1 {
            return Err(refused(INVALID_REQUEST));
        }
        if !enabled
            && let Work::History {
                cancel, channels, ..
            } = &*work
            && channels.contains(&id)
        {
            cancel.cancel();
        }
        self.history_wake.notify_one();
        Ok(())
    }

    pub async fn destination(&self, id: i64, library: Option<String>) -> AppResult<()> {
        self.store.destination(id, library).await
    }
}
