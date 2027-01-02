//! Telegram login, read-only discovery and leaving chats for one account. Keep
//! one client per session. All operations take exclusive access and propagate flood waits.
#![forbid(unsafe_code)]

mod error;
mod history;
mod membership;
mod read;
mod rpc;
mod secret;
mod session;
#[cfg(test)]
mod tests;

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use grammers_session::{Session, updates::UpdatesLike};
use grammers_tl_types::enums::{Update, Updates};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::CancellationToken;

pub use error::{Error, codes};
pub use history::{HistoryPage, MediaFilter, MediaMessage};
pub use membership::Membership;
pub use read::{Channel, ChannelKind, ChannelPage, Cursor, FileSample, MediaCounts};
use rpc::{Action, Outcome, Rpc};
pub use secret::{Credentials, Secret};
use session::Store;

pub type Result<T> = std::result::Result<T, Error>;

async fn bounded<T>(
    cancel: &CancellationToken,
    call: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Error::Cancelled),
        result = timeout(Duration::from_secs(30), call) => result.map_err(|_| Error::Timeout)?,
    }
}

#[derive(Debug)]
pub enum LoginState {
    Idle,
    Qr {
        url: Secret<String>,
        /// Telegram's UTC Unix timestamp in seconds.
        expires_at: i32,
        refresh_at: Instant,
    },
    Code {
        phone: Secret<String>,
        hash: Secret<String>,
    },
    Password,
    Authorized,
    Cancelled,
    LoggedOut,
}

pub struct Telegram {
    rpc: Option<Box<dyn Rpc>>,
    updates: Option<mpsc::Receiver<UpdatesLike>>,
    state: LoginState,
    // Idle can also mean the first request is in flight or its response was lost.
    login_started: bool,
    login_account_id: Option<i64>,
    pending_revocation: Option<Secret<Vec<u8>>>,
    qr_retry_at: Option<Instant>,
}

async fn revoke(rpc: &mut dyn Rpc) -> Result<()> {
    match rpc.auth(Action::Logout).await {
        Ok(Outcome::LoggedOut) | Err(Error::InvalidSession) => Ok(()),
        Ok(_) => Err(Error::InvalidResponse),
        Err(error) => Err(error),
    }
}

impl Telegram {
    /// Creates an idle client inside a Tokio runtime. Networking is lazy.
    pub fn connect(credentials: Credentials) -> Self {
        let (rpc, updates) = rpc::connect(credentials, Store::default());
        Self::new(rpc, updates, LoginState::Idle)
    }

    /// Accept only a previously authenticated, decrypted blob. Telegram can
    /// still reject a revoked session on the first request.
    pub fn restore(credentials: Credentials, blob: Secret<Vec<u8>>) -> Result<Self> {
        let (rpc, _) = rpc::connect(credentials, Store::import(&blob)?);
        Ok(Self {
            rpc: Some(rpc),
            updates: None,
            state: LoginState::Authorized,
            login_started: false,
            login_account_id: None,
            pending_revocation: None,
            qr_retry_at: None,
        })
    }

    fn new(rpc: Box<dyn Rpc>, updates: mpsc::Receiver<UpdatesLike>, state: LoginState) -> Self {
        Self {
            rpc: Some(rpc),
            updates: Some(updates),
            state,
            login_started: false,
            login_account_id: None,
            pending_revocation: None,
            qr_retry_at: None,
        }
    }

    pub fn state(&self) -> &LoginState {
        &self.state
    }

    /// Stable owner returned in the authorization, independent of the public handle.
    pub fn login_account_id(&self) -> Option<i64> {
        self.login_account_id
    }

    /// Keep the key of an unconfirmed cancellation solely for a logout retry.
    pub fn take_pending_revocation(&mut self) -> Option<Secret<Vec<u8>>> {
        self.pending_revocation.take()
    }

    /// Only the public handle. Never expose the profile or the phone number.
    pub async fn public_name(&mut self, cancel: &CancellationToken) -> Result<Option<String>> {
        bounded(cancel, self.authorized()?.public_name()).await
    }

    /// Seal these bytes before persisting them.
    pub fn export_session(&self) -> Result<Secret<Vec<u8>>> {
        if !matches!(self.state, LoginState::Authorized) {
            return Err(Error::InvalidState);
        }
        self.rpc
            .as_ref()
            .ok_or(Error::InvalidState)?
            .store()
            .export()
    }

    fn authorized(&mut self) -> Result<&mut (dyn Rpc + 'static)> {
        if !matches!(self.state, LoginState::Authorized) {
            return Err(Error::InvalidState);
        }
        self.rpc.as_deref_mut().ok_or(Error::InvalidState)
    }

    /// Abandon a pending login and dispose of its session and challenges.
    /// An authorized session must instead be revoked with logout.
    /// LogoutUnconfirmed means the remote session may still be active.
    pub async fn cancel(&mut self) -> Result<()> {
        let confirmed = match self.state {
            LoginState::Authorized | LoginState::LoggedOut | LoginState::Cancelled => return Ok(()),
            LoginState::Idle if !self.login_started => true,
            _ => {
                // Cleanup must outlive the login's cancellation token and deadline.
                let rpc = self.rpc.as_deref_mut().ok_or(Error::InvalidState)?;
                // A failed first connection may not even have created a key.
                // Do not open a new connection just to log that one out.
                matches!(rpc.store().has_auth_key(), Ok(false))
                    || matches!(
                        timeout(Duration::from_secs(5), revoke(rpc)).await,
                        Ok(Ok(()))
                    )
            }
        };
        if !confirmed {
            self.pending_revocation = self.rpc.as_ref().and_then(|rpc| rpc.store().export().ok());
        }
        self.state = LoginState::Cancelled;
        self.updates = None;
        self.rpc = None;
        if confirmed {
            Ok(())
        } else {
            Err(Error::LogoutUnconfirmed)
        }
    }

    pub async fn logout(&mut self, cancel: &CancellationToken) -> Result<()> {
        bounded(cancel, revoke(self.authorized()?)).await?;
        self.state = LoginState::LoggedOut;
        self.rpc = None;
        Ok(())
    }

    pub async fn start_qr(&mut self, cancel: &CancellationToken) -> Result<()> {
        if !matches!(self.state, LoginState::Idle) {
            return Err(Error::InvalidState);
        }
        self.export_qr(cancel).await
    }

    /// Call again while in Qr. Each step waits for Telegram's scan signal
    /// or the renewal deadline, then exposes the new challenge or state.
    pub async fn advance_qr(&mut self, cancel: &CancellationToken) -> Result<()> {
        let LoginState::Qr { refresh_at, .. } = self.state else {
            return Err(Error::InvalidState);
        };
        // A flood deadline takes precedence over any queued scan signal.
        if self.qr_retry_at.is_some() {
            return self.export_qr(cancel).await;
        }
        let updates = self.updates.as_mut().ok_or(Error::InvalidState)?;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancel().await?;
                    return Err(Error::Cancelled);
                }
                _ = sleep_until(refresh_at) => break,
                item = updates.recv() => match item {
                    Some(update) if login_signal(&update) => break,
                    Some(_) => continue,
                    None => return Err(Error::Unavailable),
                }
            }
        }
        self.export_qr(cancel).await
    }

    async fn export_qr(&mut self, cancel: &CancellationToken) -> Result<()> {
        if let Some(deadline) = self.qr_retry_at {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancel().await?;
                    return Err(Error::Cancelled);
                }
                _ = sleep_until(deadline) => self.qr_retry_at = None,
            }
        }
        let rpc = self.rpc.as_mut().ok_or(Error::InvalidState)?;
        let result = match bounded(cancel, async {
            self.login_started = true;
            rpc.auth(Action::Export).await
        })
        .await
        {
            Ok(Outcome::Migrate(dc, token)) => {
                // Client::invoke reads home_dc_id on every call, including
                // ImportLoginToken and the following password challenge.
                rpc.store().set_home_dc_id(dc).await?;
                bounded(cancel, rpc.auth(Action::Import(token.expose()))).await
            }
            other => other,
        };
        if let Err(Error::FloodWait { seconds }) = result {
            let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
            self.qr_retry_at = Some(deadline);
            if let LoginState::Qr { refresh_at, .. } = &mut self.state {
                *refresh_at = deadline;
            }
        }
        self.transition(result, None).await
    }

    pub async fn request_code(
        &mut self,
        phone: Secret<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if !matches!(self.state, LoginState::Idle) {
            return Err(Error::InvalidState);
        }
        if phone.expose().trim().is_empty() {
            return Err(Error::InvalidPhone);
        }
        let rpc = self.rpc.as_mut().ok_or(Error::InvalidState)?;
        let result = match bounded(cancel, async {
            self.login_started = true;
            rpc.auth(Action::Send(phone.expose())).await
        })
        .await
        {
            Err(Error::Migrate { dc_id }) => {
                rpc.store().set_home_dc_id(dc_id).await?;
                bounded(cancel, rpc.auth(Action::Send(phone.expose()))).await
            }
            other => other,
        };
        self.transition(result, Some(phone)).await
    }

    pub async fn confirm(
        &mut self,
        code: Secret<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        let LoginState::Code { phone, hash } = &self.state else {
            return Err(Error::InvalidState);
        };
        let rpc = self.rpc.as_mut().ok_or(Error::InvalidState)?;
        let action = Action::Confirm(phone.expose(), hash.expose(), code.expose());
        let result = bounded(cancel, rpc.auth(action)).await;
        self.transition(result, None).await
    }

    pub async fn password(
        &mut self,
        value: Secret<String>,
        cancel: &CancellationToken,
    ) -> Result<()> {
        if !matches!(self.state, LoginState::Password) {
            return Err(Error::InvalidState);
        }
        let rpc = self.rpc.as_mut().ok_or(Error::InvalidState)?;
        let result = bounded(cancel, rpc.auth(Action::Password(value.expose(), cancel))).await;
        self.transition(result, None).await
    }

    async fn transition(
        &mut self,
        result: Result<Outcome>,
        phone: Option<Secret<String>>,
    ) -> Result<()> {
        self.state = match result {
            Ok(Outcome::Qr { token, expires_at }) => {
                let now = self.rpc.as_ref().ok_or(Error::InvalidState)?.unix_time();
                let ttl = expires_at.saturating_sub(now);
                // QR tokens normally live for about 30 seconds. With large
                // clock skew, renew on a short monotonic deadline instead.
                let skewed = !(-60..=120).contains(&ttl);
                if (!skewed && ttl <= 1) || token.expose().is_empty() {
                    self.state = LoginState::Idle;
                    return Err(Error::QrExpired);
                }
                let mut url = String::with_capacity(32 + token.expose().len() * 2);
                url.push_str("tg://login?token=");
                URL_SAFE_NO_PAD.encode_string(token.expose(), &mut url);
                LoginState::Qr {
                    url: Secret::new(url),
                    expires_at,
                    refresh_at: Instant::now()
                        + Duration::from_secs(if skewed {
                            25
                        } else {
                            (ttl - 5).clamp(1, 60) as u64
                        }),
                }
            }
            Ok(Outcome::Sent(hash)) => LoginState::Code {
                phone: phone.ok_or(Error::InvalidResponse)?,
                hash,
            },
            Ok(Outcome::Authorized(id)) => {
                self.login_account_id = Some(id);
                self.updates = None;
                LoginState::Authorized
            }
            Ok(_) => return Err(Error::InvalidResponse),
            Err(Error::PasswordRequired) => LoginState::Password,
            Err(error) => {
                match error {
                    Error::Cancelled | Error::Timeout => self.cancel().await?,
                    Error::QrExpired | Error::CodeExpired => self.state = LoginState::Idle,
                    _ => {}
                }
                return Err(error);
            }
        };
        Ok(())
    }
}

fn login_signal(update: &UpdatesLike) -> bool {
    let is_login = |u: &Update| matches!(u, Update::LoginToken);
    match update {
        UpdatesLike::Updates(Updates::UpdateShort(data)) => is_login(&data.update),
        UpdatesLike::Updates(Updates::Combined(data)) => data.updates.iter().any(is_login),
        UpdatesLike::Updates(Updates::Updates(data)) => data.updates.iter().any(is_login),
        _ => false,
    }
}
