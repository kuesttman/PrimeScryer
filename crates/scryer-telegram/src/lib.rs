//! Telegram login and read-only discovery for one account. Keep one client per
//! session. All operations take exclusive access and propagate flood waits.
#![forbid(unsafe_code)]

mod error;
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
        })
    }

    fn new(rpc: Box<dyn Rpc>, updates: mpsc::Receiver<UpdatesLike>, state: LoginState) -> Self {
        Self {
            rpc: Some(rpc),
            updates: Some(updates),
            state,
        }
    }

    pub fn state(&self) -> &LoginState {
        &self.state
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
    pub fn cancel(&mut self) {
        if matches!(
            self.state,
            LoginState::Idle
                | LoginState::Qr { .. }
                | LoginState::Code { .. }
                | LoginState::Password
        ) {
            self.state = LoginState::Cancelled;
            self.updates = None;
            self.rpc = None;
        }
    }

    pub async fn logout(&mut self, cancel: &CancellationToken) -> Result<()> {
        match bounded(cancel, self.authorized()?.auth(Action::Logout)).await? {
            Outcome::LoggedOut => {
                self.state = LoginState::LoggedOut;
                self.rpc = None;
                Ok(())
            }
            _ => Err(Error::InvalidResponse),
        }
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
        let updates = self.updates.as_mut().ok_or(Error::InvalidState)?;
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    self.cancel();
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
        let rpc = self.rpc.as_mut().ok_or(Error::InvalidState)?;
        let result = match bounded(cancel, rpc.auth(Action::Export)).await {
            Ok(Outcome::Migrate(dc, token)) => {
                // Client::invoke reads home_dc_id on every call, including
                // ImportLoginToken and the following password challenge.
                rpc.store().set_home_dc_id(dc).await?;
                bounded(cancel, rpc.auth(Action::Import(token.expose()))).await
            }
            other => other,
        };
        self.transition(result, None)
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
        let result = match bounded(cancel, rpc.auth(Action::Send(phone.expose()))).await {
            Err(Error::Migrate { dc_id }) => {
                rpc.store().set_home_dc_id(dc_id).await?;
                bounded(cancel, rpc.auth(Action::Send(phone.expose()))).await
            }
            other => other,
        };
        self.transition(result, Some(phone))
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
        self.transition(result, None)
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
        let result = bounded(cancel, rpc.auth(Action::Password(value.expose()))).await;
        self.transition(result, None)
    }

    fn transition(&mut self, result: Result<Outcome>, phone: Option<Secret<String>>) -> Result<()> {
        self.state = match result {
            Ok(Outcome::Qr { token, expires_at }) => {
                let now = self.rpc.as_ref().ok_or(Error::InvalidState)?.unix_time();
                let ttl = expires_at.saturating_sub(now);
                if ttl <= 1 || token.expose().is_empty() {
                    self.state = LoginState::Idle;
                    return Err(Error::QrExpired);
                }
                let mut url = String::with_capacity(32 + token.expose().len() * 2);
                url.push_str("tg://login?token=");
                URL_SAFE_NO_PAD.encode_string(token.expose(), &mut url);
                LoginState::Qr {
                    url: Secret::new(url),
                    expires_at,
                    refresh_at: Instant::now() + Duration::from_secs((ttl - 5).clamp(1, 60) as u64),
                }
            }
            Ok(Outcome::Sent(hash)) => LoginState::Code {
                phone: phone.ok_or(Error::InvalidResponse)?,
                hash,
            },
            Ok(Outcome::Authorized) => {
                self.updates = None;
                LoginState::Authorized
            }
            Ok(_) => return Err(Error::InvalidResponse),
            Err(Error::PasswordRequired) => LoginState::Password,
            Err(error) => {
                match error {
                    Error::Cancelled => self.cancel(),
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
