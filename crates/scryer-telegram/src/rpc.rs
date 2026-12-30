use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use grammers_client::{
    Client, SignInError,
    client::{ClientConfiguration, PasswordToken},
};
use grammers_mtsender::{ConnectionParams, NoRetries, SenderPool};
use grammers_session::updates::UpdatesLike;
use grammers_tl_types::{self as tl, enums::auth, functions::messages};
use tokio::sync::mpsc;
use zeroize::Zeroize;

use crate::session::Store;
use crate::{Credentials, Error, Result, Secret};

pub(crate) enum Action<'a> {
    Export,
    Import(&'a [u8]),
    Send(&'a str),
    Confirm(&'a str, &'a str, &'a str),
    Password(&'a str),
    Logout,
}

pub(crate) enum Outcome {
    Qr {
        token: Secret<Vec<u8>>,
        expires_at: i32,
    },
    Migrate(i32, Secret<Vec<u8>>),
    Sent(Secret<String>),
    Authorized,
    LoggedOut,
}

#[async_trait]
pub(crate) trait Rpc: Send + Sync {
    fn store(&self) -> &Store;
    fn unix_time(&self) -> i32 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .min(i32::MAX as u64) as i32
    }
    async fn public_name(&mut self) -> Result<Option<String>>;
    async fn auth(&mut self, action: Action<'_>) -> Result<Outcome>;
    async fn dialogs(
        &mut self,
        request: messages::GetDialogs,
    ) -> Result<tl::enums::messages::Dialogs>;
    async fn counters(
        &mut self,
        request: messages::GetSearchCounters,
    ) -> Result<Vec<tl::enums::messages::SearchCounter>>;
    async fn search(&mut self, request: messages::Search) -> Result<tl::enums::messages::Messages>;
}

struct Grammers {
    client: Client,
    credentials: Credentials,
    store: Arc<Store>,
    runner: tokio::task::JoinHandle<()>,
}

pub(crate) fn connection_params() -> ConnectionParams {
    ConnectionParams {
        retry_policy: Box::new(NoRetries),
        ..Default::default()
    }
}

pub(crate) fn connect(
    credentials: Credentials,
    store: Store,
) -> (Box<dyn Rpc>, mpsc::Receiver<UpdatesLike>) {
    let store = Arc::new(store);
    let pool = SenderPool::with_configuration(
        Arc::clone(&store),
        *credentials.id.expose(),
        connection_params(),
    );
    let rpc = Grammers {
        client: Client::with_configuration(
            pool.handle,
            ClientConfiguration {
                auto_cache_peers: false,
            },
        ),
        credentials,
        store,
        runner: tokio::spawn(pool.runner.run()),
    };
    (Box::new(rpc), pool.updates)
}

impl Drop for Grammers {
    fn drop(&mut self) {
        self.client.disconnect();
        self.runner.abort();
    }
}

// Wipe the owned fields required by generated TL structs even on future cancellation.
struct Sensitive<T>(T, fn(&mut T));

impl<T> Drop for Sensitive<T> {
    fn drop(&mut self) {
        (self.1)(&mut self.0);
    }
}

fn authorization(value: auth::Authorization) -> Result<Outcome> {
    match value {
        auth::Authorization::Authorization(mut data) => {
            data.future_auth_token.zeroize();
            Ok(Outcome::Authorized)
        }
        auth::Authorization::SignUpRequired(_) => Err(Error::UnsupportedLogin),
    }
}

fn qr(value: auth::LoginToken) -> Result<Outcome> {
    match value {
        auth::LoginToken::Token(data) => Ok(Outcome::Qr {
            token: Secret::new(data.token),
            expires_at: data.expires,
        }),
        auth::LoginToken::MigrateTo(data) => {
            Ok(Outcome::Migrate(data.dc_id, Secret::new(data.token)))
        }
        auth::LoginToken::Success(data) => authorization(data.authorization),
    }
}

pub(crate) fn sent_code(value: auth::SentCode) -> Result<Outcome> {
    match value {
        auth::SentCode::Code(code) => {
            let hash = Secret::new(code.phone_code_hash);
            if matches!(code.r#type, auth::SentCodeType::SetUpEmailRequired(_)) {
                return Err(Error::UnsupportedLogin);
            }
            Ok(Outcome::Sent(hash))
        }
        auth::SentCode::Success(data) => authorization(data.authorization),
        auth::SentCode::PaymentRequired(mut data) => {
            data.phone_code_hash.zeroize();
            Err(Error::UnsupportedLogin)
        }
    }
}

impl Grammers {
    async fn send_code(&self, phone: &str) -> Result<Outcome> {
        let request = Sensitive(
            tl::functions::auth::SendCode {
                phone_number: phone.into(),
                api_id: *self.credentials.id.expose(),
                api_hash: self.credentials.hash.expose().clone(),
                settings: tl::types::CodeSettings {
                    allow_flashcall: false,
                    current_number: false,
                    allow_app_hash: false,
                    allow_missed_call: false,
                    allow_firebase: false,
                    unknown_number: false,
                    logout_tokens: None,
                    token: None,
                    app_sandbox: None,
                }
                .into(),
            },
            |r| {
                r.phone_number.zeroize();
                r.api_id.zeroize();
                r.api_hash.zeroize();
            },
        );
        sent_code(self.client.invoke(&request.0).await?)
    }

    async fn password(&self, password: &str) -> Result<Outcome> {
        let info: tl::types::account::Password = self
            .client
            .invoke(&tl::functions::account::GetPassword {})
            .await?
            .into();
        if matches!(
            &info.current_algo,
            None | Some(tl::enums::PasswordKdfAlgo::Unknown)
        ) || info.srp_b.is_none()
            || info.srp_id.is_none()
        {
            return Err(Error::UnsupportedLogin);
        }
        // grammers performs the expensive password computation synchronously
        // inside check_password. Keep it off the async worker threads.
        let client = self.client.clone();
        let password = Secret::new(password.to_owned());
        let stop = tokio_util::sync::CancellationToken::new();
        let _guard = stop.clone().drop_guard();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(async {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => Err(Error::Cancelled),
                    result = client.check_password(PasswordToken::new(info), password.expose().as_bytes()) => {
                        match result {
                            Ok(_) => Ok(Outcome::Authorized),
                            Err(SignInError::InvalidPassword(_)) => Err(Error::InvalidPassword),
                            Err(SignInError::Other(error)) => Err(error.into()),
                            Err(_) => Err(Error::UnsupportedLogin),
                        }
                    }
                }
            })
        }).await.map_err(|_| Error::Unavailable)?
    }
}

#[async_trait]
impl Rpc for Grammers {
    async fn public_name(&mut self) -> Result<Option<String>> {
        // get_me asserts the response length. Reject a malformed reply
        // without panicking in the discovery task.
        let users = self
            .client
            .invoke(&tl::functions::users::GetUsers {
                id: vec![tl::enums::InputUser::UserSelf],
            })
            .await?;
        match users.as_slice() {
            [tl::enums::User::User(me)] => Ok(me.username.clone()),
            _ => Err(Error::InvalidResponse),
        }
    }

    fn store(&self) -> &Store {
        &self.store
    }

    async fn auth(&mut self, action: Action<'_>) -> Result<Outcome> {
        match action {
            Action::Export => {
                let request = Sensitive(
                    tl::functions::auth::ExportLoginToken {
                        api_id: *self.credentials.id.expose(),
                        api_hash: self.credentials.hash.expose().clone(),
                        except_ids: vec![],
                    },
                    |r| {
                        r.api_id.zeroize();
                        r.api_hash.zeroize();
                    },
                );
                qr(self.client.invoke(&request.0).await?)
            }
            Action::Import(token) => {
                let request = Sensitive(
                    tl::functions::auth::ImportLoginToken {
                        token: token.to_vec(),
                    },
                    |r| r.token.zeroize(),
                );
                qr(self.client.invoke(&request.0).await?)
            }
            Action::Send(phone) => self.send_code(phone).await,
            Action::Confirm(phone, hash, code) => {
                let request = Sensitive(
                    tl::functions::auth::SignIn {
                        phone_number: phone.into(),
                        phone_code_hash: hash.into(),
                        phone_code: Some(code.into()),
                        email_verification: None,
                    },
                    |r| {
                        r.phone_number.zeroize();
                        r.phone_code_hash.zeroize();
                        r.phone_code.zeroize();
                    },
                );
                authorization(self.client.invoke(&request.0).await?)
            }
            Action::Password(password) => self.password(password).await,
            Action::Logout => {
                let auth::LoggedOut::Out(mut data) = self.client.sign_out().await?;
                data.future_auth_token.zeroize();
                Ok(Outcome::LoggedOut)
            }
        }
    }

    async fn dialogs(
        &mut self,
        request: messages::GetDialogs,
    ) -> Result<tl::enums::messages::Dialogs> {
        Ok(self.client.invoke(&request).await?)
    }

    async fn counters(
        &mut self,
        request: messages::GetSearchCounters,
    ) -> Result<Vec<tl::enums::messages::SearchCounter>> {
        Ok(self.client.invoke(&request).await?)
    }

    async fn search(&mut self, request: messages::Search) -> Result<tl::enums::messages::Messages> {
        Ok(self.client.invoke(&request).await?)
    }
}
