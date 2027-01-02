//! Leave a channel or group already listed from this account. Nothing here
//! can delete a chat, its messages or its files, and private chats never
//! produce the handle these calls need.
use crate::rpc::{ChatRpc, LeaveRpc};
use crate::{Channel, Error, Result, Telegram, bounded};
use grammers_session::types::{PeerKind, PeerRef};
use grammers_tl_types::{
    enums::{Chat, InputUser, messages::Chats},
    functions::{channels, messages},
};
use tokio_util::sync::CancellationToken;

/// Where this account stands in a dialog right now.
#[derive(Debug, PartialEq, Eq)]
pub enum Membership {
    Member {
        /// Current title, as Telegram reports it.
        name: String,
        /// Whether this account created the chat.
        owned: bool,
    },
    /// A basic group that became a supergroup, which has another identifier.
    Migrated,
    /// Left, removed or banned, or the group no longer exists.
    Gone,
}

impl Telegram {
    /// Ask Telegram about one dialog instead of trusting the listed copy.
    pub async fn membership(
        &mut self,
        channel: &Channel,
        cancel: &CancellationToken,
    ) -> Result<Membership> {
        let request = match channel.peer.id.kind() {
            PeerKind::Channel => ChatRpc::Channel(channels::GetChannels {
                id: vec![(&channel.peer).into()],
            }),
            PeerKind::Chat => ChatRpc::Group(messages::GetChats {
                id: vec![(&channel.peer).into()],
            }),
            PeerKind::User => return Err(Error::InvalidState),
        };
        let chats = match bounded(cancel, self.authorized()?.chat(request)).await {
            Ok(Chats::Chats(c)) => c.chats,
            Ok(Chats::Slice(c)) => c.chats,
            Err(Error::NotMember) => return Ok(Membership::Gone),
            Err(error) => return Err(error),
        };
        let chat = chats
            .into_iter()
            .find(|chat| PeerRef::from(chat).id == channel.peer.id)
            .ok_or(Error::InvalidResponse)?;
        Ok(match chat {
            Chat::Chat(c) if c.migrated_to.is_some() => Membership::Migrated,
            Chat::Chat(c) if !c.left && !c.deactivated => Membership::Member {
                name: c.title,
                owned: c.creator,
            },
            Chat::Channel(c) if !c.left => Membership::Member {
                name: c.title,
                owned: c.creator,
            },
            Chat::Chat(_) | Chat::Channel(_) | Chat::Forbidden(_) | Chat::ChannelForbidden(_) => {
                Membership::Gone
            }
            _ => return Err(Error::InvalidResponse),
        })
    }

    /// Remove only this account. A basic group keeps its history for everyone.
    pub async fn leave(&mut self, channel: &Channel, cancel: &CancellationToken) -> Result<()> {
        let request = match channel.peer.id.kind() {
            PeerKind::Channel => LeaveRpc::Channel(channels::LeaveChannel {
                channel: (&channel.peer).into(),
            }),
            PeerKind::Chat => LeaveRpc::Group(messages::DeleteChatUser {
                revoke_history: false,
                chat_id: (&channel.peer).into(),
                user_id: InputUser::UserSelf,
            }),
            PeerKind::User => return Err(Error::InvalidState),
        };
        bounded(cancel, self.authorized()?.leave(request)).await
    }
}
