use std::sync::Mutex;

use grammers_session::storages::MemorySession;
use grammers_session::types::{DcOption, PeerId, PeerInfo, UpdateState, UpdatesState};
use grammers_session::{BoxFuture, Session, SessionData};
use zeroize::Zeroize;

use crate::{Error, Result, Secret};

/// V1: version byte, home DC byte, 256-byte authorization key. Only the
/// home DC is authorized. Never import endpoints, peers, or update history.
const VERSION: u8 = 1;
const SIZE: usize = 258;

#[derive(Default)]
pub(crate) struct Store {
    data: Mutex<SessionData>,
    // grammers' password helper may cache the account and its update cursor.
    transient: MemorySession,
}

impl Store {
    pub fn import(blob: &Secret<Vec<u8>>) -> Result<Self> {
        let bytes = blob.expose();
        if bytes.len() != SIZE || bytes[0] != VERSION {
            return Err(Error::InvalidSession);
        }
        let mut data = SessionData {
            home_dc: i32::from(bytes[1]),
            ..SessionData::default()
        };
        let dc = data
            .dc_options
            .get_mut(&data.home_dc)
            .ok_or(Error::InvalidSession)?;
        dc.auth_key = Some(bytes[2..].try_into().map_err(|_| Error::InvalidSession)?);
        Ok(Self {
            data: Mutex::new(data),
            transient: MemorySession::default(),
        })
    }

    pub fn has_auth_key(&self) -> Result<bool> {
        let data = self.data.lock().map_err(|_| Error::InvalidSession)?;
        let dc = data
            .dc_options
            .get(&data.home_dc)
            .ok_or(Error::InvalidSession)?;
        Ok(dc.auth_key.is_some())
    }

    pub fn export(&self) -> Result<Secret<Vec<u8>>> {
        let data = self.data.lock().map_err(|_| Error::InvalidSession)?;
        let key = data
            .dc_options
            .get(&data.home_dc)
            .and_then(|dc| dc.auth_key.as_ref())
            .ok_or(Error::InvalidSession)?;
        let mut bytes = Vec::with_capacity(SIZE);
        bytes.push(VERSION);
        bytes.push(u8::try_from(data.home_dc).map_err(|_| Error::InvalidSession)?);
        bytes.extend_from_slice(key);
        Ok(Secret::new(bytes))
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let data = self.data.get_mut().unwrap_or_else(|err| err.into_inner());
        for dc in data.dc_options.values_mut() {
            dc.auth_key.zeroize();
        }
    }
}

impl Session for Store {
    type Error = Error;

    fn home_dc_id(&self) -> Result<i32> {
        Ok(self.data.lock().map_err(|_| Error::InvalidSession)?.home_dc)
    }

    fn set_home_dc_id(&self, id: i32) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            let mut data = self.data.lock().map_err(|_| Error::InvalidSession)?;
            if !(1..=5).contains(&id) || !data.dc_options.contains_key(&id) {
                return Err(Error::InvalidResponse);
            }
            data.home_dc = id;
            Ok(())
        })
    }

    fn dc_option(&self, id: i32) -> Result<Option<DcOption>> {
        let data = self.data.lock().map_err(|_| Error::InvalidSession)?;
        Ok(data.dc_options.get(&id).cloned())
    }

    fn set_dc_option(&self, option: &DcOption) -> BoxFuture<'_, Result<()>> {
        let option = option.clone();
        Box::pin(async move {
            let mut data = self.data.lock().map_err(|_| Error::InvalidSession)?;
            if let Some(mut previous) = data.dc_options.insert(option.id, option) {
                previous.auth_key.zeroize();
            }
            Ok(())
        })
    }

    fn peer(&self, peer: PeerId) -> BoxFuture<'_, Result<Option<PeerInfo>>> {
        Box::pin(async move {
            self.transient
                .peer(peer)
                .await
                .map_err(|_| Error::InvalidSession)
        })
    }

    fn cache_peer(&self, peer: PeerInfo) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.transient
                .cache_peer(peer)
                .await
                .map_err(|_| Error::InvalidSession)
        })
    }

    fn updates_state(&self) -> BoxFuture<'_, Result<UpdatesState>> {
        Box::pin(async move {
            self.transient
                .updates_state()
                .await
                .map_err(|_| Error::InvalidSession)
        })
    }

    fn set_update_state(&self, update: UpdateState) -> BoxFuture<'_, Result<()>> {
        Box::pin(async move {
            self.transient
                .set_update_state(update)
                .await
                .map_err(|_| Error::InvalidSession)
        })
    }
}
