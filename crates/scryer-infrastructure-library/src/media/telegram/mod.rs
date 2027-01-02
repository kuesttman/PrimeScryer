//! The only adapter that knows Telegram peer handles and continuation tokens.
mod comparison;
mod history;
mod store;
mod terms;
#[cfg(test)]
mod tests;

use crate::drive_connections::KeyedDriveSecretCipher;
use crate::encryption::EncryptionKey;
use crate::queries::sql_runtime::StoreDatastore;
use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::DateTime;
use scryer_application::drive_connections::SecretText;
use scryer_application::telegram::*;
use scryer_telegram::{self as tg, LoginState, Secret};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use store::Store;
use tokio_util::sync::CancellationToken;

pub fn service(
    db: StoreDatastore,
    key: Arc<RwLock<Option<EncryptionKey>>>,
) -> Arc<TelegramService> {
    Arc::new(TelegramService::new(
        Arc::new(Store::new(db)),
        Arc::new(KeyedDriveSecretCipher::new(key)),
        Arc::new(TelegramGateway::default()),
        Arc::new(SystemClock),
    ))
}

// Never serialize, log or clone the directory. The service admits just one
// client at a time. No directory lock is held over a Telegram request.
#[derive(Default)]
struct TelegramGateway(Arc<RwLock<Directory>>);

#[derive(Default)]
struct Directory {
    owner: Option<i64>,
    revision: i64,
    peers: HashMap<i64, Arc<tg::Channel>>,
    next: Option<Arc<tg::Cursor>>,
}

struct ConnectionClient {
    inner: tg::Telegram,
    cursor: Option<Arc<tg::Cursor>>,
    directory: Arc<RwLock<Directory>>,
}

impl ConnectionClient {
    fn peer(&self, id: i64) -> Remote<Arc<tg::Channel>> {
        self.directory
            .read()
            .map_err(|_| Failure::new(refusal::INVALID_STATE))?
            .peers
            .get(&id)
            .cloned()
            .ok_or_else(|| Failure::new(refusal::CHANNEL_ABSENT))
    }
}

fn failure(error: tg::Error) -> Failure {
    match error {
        tg::Error::FloodWait { seconds } => Failure::flood(seconds),
        other => Failure::new(other.code()),
    }
}

impl Gateway for TelegramGateway {
    fn forget_dialogs(&self) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = Directory::default();
    }

    fn open(
        &self,
        revision: i64,
        owner: Option<i64>,
        id: i32,
        hash: SecretText,
        session: Option<SecretText>,
    ) -> Remote<Box<dyn Client>> {
        let credentials =
            tg::Credentials::new(id, Secret::new(hash.expose().to_owned())).map_err(failure)?;
        let inner = match session {
            None => tg::Telegram::connect(credentials),
            Some(session) => {
                let bytes = STANDARD
                    .decode(session.expose())
                    .map_err(|_| Failure::new(refusal::INVALID_SESSION))?;
                tg::Telegram::restore(credentials, Secret::new(bytes)).map_err(failure)?
            }
        };
        let mut directory = self
            .0
            .write()
            .map_err(|_| Failure::new(refusal::INVALID_STATE))?;
        if directory.revision != revision
            || directory.owner != owner
            || owner.is_none()
            || !matches!(inner.state(), LoginState::Authorized)
        {
            *directory = Directory {
                owner,
                revision,
                ..Default::default()
            };
        }
        Ok(Box::new(ConnectionClient {
            inner,
            cursor: None,
            directory: self.0.clone(),
        }))
    }
}

#[async_trait]
impl Client for ConnectionClient {
    async fn login(&mut self, step: Step, cancel: &CancellationToken) -> Remote<Challenge> {
        let secret = |value: SecretText| Secret::new(value.expose().to_owned());
        match step {
            Step::Qr => self.inner.start_qr(cancel).await,
            Step::Advance => self.inner.advance_qr(cancel).await,
            Step::Phone(value) => self.inner.request_code(secret(value), cancel).await,
            Step::Code(value) => self.inner.confirm(secret(value), cancel).await,
            Step::Password(value) => self.inner.password(secret(value), cancel).await,
        }
        .map_err(failure)?;
        match self.inner.state() {
            LoginState::Qr {
                url, expires_at, ..
            } => Ok(Challenge::Qr(
                SecretText::new(url.expose().clone()),
                *expires_at,
            )),
            LoginState::Code { .. } => Ok(Challenge::Code),
            LoginState::Password => Ok(Challenge::Password),
            LoginState::Authorized => {
                let owner = self
                    .inner
                    .login_account_id()
                    .ok_or_else(|| Failure::new(refusal::INVALID_RESPONSE))?;
                self.directory
                    .write()
                    .map_err(|_| Failure::new(refusal::INVALID_STATE))?
                    .owner = Some(owner);
                Ok(Challenge::Authorized(owner))
            }
            _ => Err(Failure::new(refusal::INVALID_STATE)),
        }
    }

    fn session(&mut self) -> Remote<SecretText> {
        let session = match self.inner.take_pending_revocation() {
            Some(key) => key,
            None => self.inner.export_session().map_err(failure)?,
        };
        Ok(SecretText::new(STANDARD.encode(session.expose())))
    }

    async fn close(&mut self) -> Remote<()> {
        if matches!(self.inner.state(), LoginState::Authorized) {
            self.inner
                .logout(&CancellationToken::new())
                .await
                .map_err(failure)
        } else {
            self.inner.cancel().await.map_err(failure)
        }
    }

    async fn public_name(&mut self, cancel: &CancellationToken) -> Remote<Option<String>> {
        self.inner.public_name(cancel).await.map_err(failure)
    }

    fn resume_history(&mut self) {
        self.cursor = self
            .directory
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .next
            .clone();
    }

    fn has_peer(&self, id: i64) -> bool {
        self.peer(id).is_ok()
    }

    fn invalidate_peer(&mut self, id: i64) {
        let mut directory = self.directory.write().unwrap_or_else(|e| e.into_inner());
        directory.peers.remove(&id);
        // The invalid handle may have been on an earlier page.
        directory.next = None;
        self.cursor = None;
    }

    async fn page(&mut self, cancel: &CancellationToken) -> Remote<Page> {
        let page = self
            .inner
            .channels(self.cursor.as_deref(), cancel)
            .await
            .map_err(failure)?;
        self.cursor = page.next.map(Arc::new);
        let mut directory = self
            .directory
            .write()
            .map_err(|_| Failure::new(refusal::INVALID_STATE))?;
        directory.next = self.cursor.clone();
        let mut channels = Vec::with_capacity(page.channels.len());
        for mut peer in page.channels {
            let id = peer.id();
            channels.push(Peer {
                id,
                kind: match peer.kind {
                    tg::ChannelKind::Channel => suggest::ChannelKind::Channel,
                    tg::ChannelKind::Group | tg::ChannelKind::Supergroup => {
                        suggest::ChannelKind::Group
                    }
                },
                name: std::mem::take(&mut peer.name),
                username: peer.username.take(),
                description: peer.description.take(),
                restricted: peer.restricted,
                archived: peer.archived,
                last_message_at: peer
                    .last_message_at
                    .and_then(|v| DateTime::from_timestamp(i64::from(v), 0)),
            });
            if directory.peers.len() >= MAX_CHANNELS && !directory.peers.contains_key(&id) {
                return Err(Failure::new(refusal::CHANNEL_LIMIT));
            }
            directory.peers.insert(id, Arc::new(peer));
        }
        Ok(Page {
            channels,
            more: self.cursor.is_some(),
            truncated: page.truncated,
        })
    }

    async fn counts(&mut self, id: i64, cancel: &CancellationToken) -> Remote<Counts> {
        let peer = self.peer(id)?;
        let result = self
            .inner
            .media_counts(&peer, cancel)
            .await
            .map_err(failure)?;
        Ok(Counts {
            videos: result.videos,
            documents: result.documents,
            inexact: result.inexact,
        })
    }

    async fn sample(
        &mut self,
        id: i64,
        cancel: &CancellationToken,
    ) -> Remote<Vec<suggest::Sample>> {
        let peer = self.peer(id)?;
        let files = self.inner.sample(&peer, cancel).await.map_err(failure)?;
        Ok(files
            .into_iter()
            .map(|f| suggest::Sample {
                name: f.name,
                caption: f.caption,
                video: f.video,
            })
            .collect())
    }

    async fn membership(&mut self, id: i64, cancel: &CancellationToken) -> Remote<Membership> {
        let peer = self.peer(id)?;
        Ok(
            match self
                .inner
                .membership(&peer, cancel)
                .await
                .map_err(failure)?
            {
                tg::Membership::Member { name, owned } => Membership::Member { name, owned },
                tg::Membership::Migrated => Membership::Migrated,
                tg::Membership::Gone => Membership::Gone,
            },
        )
    }

    async fn leave(&mut self, id: i64) -> Remote<()> {
        let peer = self.peer(id)?;
        self.inner
            .leave(&peer, &CancellationToken::new())
            .await
            .map_err(failure)
    }

    async fn history(
        &mut self,
        id: i64,
        request: HistoryRequest,
        cancel: &CancellationToken,
    ) -> Remote<HistoryPage> {
        let peer = self.peer(id)?;
        let page = match request {
            HistoryRequest::Window { before, above } => {
                self.inner.history(&peer, before, above, cancel).await
            }
            HistoryRequest::Videos { before } => {
                self.inner
                    .search_history(&peer, tg::MediaFilter::Video, before, cancel)
                    .await
            }
            HistoryRequest::Documents { before } => {
                self.inner
                    .search_history(&peer, tg::MediaFilter::Document, before, cancel)
                    .await
            }
            HistoryRequest::Album(ids) => {
                return Ok(HistoryPage {
                    photos: self
                        .inner
                        .album_captions(&peer, &ids, cancel)
                        .await
                        .map_err(failure)?,
                    ..Default::default()
                });
            }
            HistoryRequest::Revisit(ids) => self.inner.revisit(&peer, &ids, cancel).await,
        }
        .map_err(failure)?;
        Ok(HistoryPage {
            newest: page.newest,
            oldest: page.oldest,
            deleted: page.deleted,
            photos: vec![],
            files: page
                .files
                .into_iter()
                .map(|f| MessageFile {
                    id: f.id,
                    date: f.date,
                    name: f.name,
                    size: f.size,
                    mime: f.mime,
                    duration: f.duration,
                    width: f.width,
                    height: f.height,
                    caption: f.caption,
                    grouped_id: f.grouped_id,
                    photo_caption: f.photo_caption,
                })
                .collect(),
        })
    }
}

#[test]
fn every_telegram_failure_has_an_application_reason() {
    for code in tg::codes::ALL {
        assert!(refusal::ALL.contains(code));
    }
}
