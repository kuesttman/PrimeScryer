use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use grammers_session::types::{PeerId, PeerKind, PeerRef};
use grammers_tl_types::enums::MessagesFilter::{
    InputMessagesFilterDocument, InputMessagesFilterVideo,
};
use grammers_tl_types::enums::messages::{Dialogs, Messages, SearchCounter};
use grammers_tl_types::enums::{
    Chat, Dialog, Document, DocumentAttribute, InputPeer, Message, MessageMedia, User, Username,
};
use grammers_tl_types::functions::messages::{GetDialogs, GetSearchCounters, Search};
use tokio_util::sync::CancellationToken;

use crate::{Error, Result, Telegram, bounded};

const PAGE_SIZE: i32 = 100;
pub(crate) const MAX_PAGES: usize = 100;
const SAMPLE_SIZE: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelKind {
    Channel,
    Supergroup,
    Group,
}

/// Only the dialog projection below can create a readable peer.
pub struct Channel {
    pub(crate) peer: PeerRef,
    pub kind: ChannelKind,
    pub name: String,
    pub username: Option<String>,
    /// Basic Chat and Channel constructors in this layer carry no about field.
    pub description: Option<String>,
    /// UTC Unix timestamp in seconds, if Telegram supplied the top message.
    pub last_message_at: Option<i32>,
    pub restricted: bool,
    pub archived: bool,
}

impl Channel {
    /// Stable Bot API dialog ID, including the peer namespace.
    pub fn id(&self) -> i64 {
        self.peer.id.bot_api_dialog_id_unchecked()
    }
}

/// In-memory continuation. No Debug or serialization: the last raw dialog
/// may be private even when every public result is a channel.
pub struct Cursor {
    archived: bool,
    offset: Option<Offset>,
    page: usize,
    visited: usize,
    // One entry per dialog, recording the last folder that counted it.
    seen: Arc<Mutex<HashMap<PeerId, bool>>>,
}

#[derive(PartialEq, Eq)]
struct Offset {
    peer: PeerRef,
    message: i32,
    date: i32,
}

impl PartialEq for Cursor {
    fn eq(&self, other: &Self) -> bool {
        self.archived == other.archived && self.offset == other.offset
    }
}

impl Eq for Cursor {}

pub struct ChannelPage {
    pub channels: Vec<Channel>,
    /// Follow this even when the filtered page is empty.
    pub next: Option<Cursor>,
    /// Telegram reported more dialogs but traversal cannot continue safely.
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MediaCounts {
    pub videos: u32,
    pub documents: u32,
    pub inexact: bool,
}

pub struct FileSample {
    pub caption: String,
    pub video: bool,
    pub name: String,
}

pub(crate) fn media_search(
    channel: &Channel,
    filter: grammers_tl_types::enums::MessagesFilter,
    before: i32,
    limit: i32,
) -> Search {
    Search {
        peer: channel.peer.into(),
        q: String::new(),
        from_id: None,
        saved_peer_id: None,
        saved_reaction: None,
        top_msg_id: None,
        filter,
        min_date: 0,
        max_date: 0,
        offset_id: before,
        add_offset: 0,
        limit,
        max_id: before,
        min_id: 0,
        hash: 0,
    }
}

impl Telegram {
    /// Fetch one server page. Follow each continuation once, up to 100 pages per folder.
    pub async fn channels(
        &mut self,
        after: Option<&Cursor>,
        cancel: &CancellationToken,
    ) -> Result<ChannelPage> {
        let offset = after.and_then(|c| c.offset.as_ref());
        let request = GetDialogs {
            exclude_pinned: offset.is_some(),
            folder_id: Some(i32::from(after.is_some_and(|c| c.archived))),
            offset_date: offset.map_or(0, |c| c.date),
            offset_id: offset.map_or(0, |c| c.message),
            offset_peer: offset.map_or(InputPeer::Empty, |c| c.peer.into()),
            limit: PAGE_SIZE,
            hash: 0,
        };
        let response = bounded(cancel, self.authorized()?.dialogs(request)).await?;
        let (dialogs, chats, users, messages, total) = match response {
            Dialogs::Dialogs(d) => (d.dialogs, d.chats, d.users, d.messages, None),
            Dialogs::Slice(d) => {
                let count = usize::try_from(d.count).map_err(|_| Error::InvalidResponse)?;
                (d.dialogs, d.chats, d.users, d.messages, Some(count))
            }
            Dialogs::NotModified(_) => return Err(Error::InvalidResponse),
        };
        let entries = dialogs.into_iter().filter_map(|dialog| match dialog {
            Dialog::Dialog(d) => Some((PeerId::from(d.peer), d.top_message)),
            // Folder summaries can refer to an actual dialog already on a page.
            Dialog::Folder(_) | Dialog::Community(_) => None,
        });
        project(entries, chats, users, messages, total, after)
    }

    pub async fn media_counts(
        &mut self,
        channel: &Channel,
        cancel: &CancellationToken,
    ) -> Result<MediaCounts> {
        let request = GetSearchCounters {
            peer: channel.peer.into(),
            saved_peer_id: None,
            top_msg_id: None,
            filters: vec![InputMessagesFilterVideo, InputMessagesFilterDocument],
        };
        counts(bounded(cancel, self.authorized()?.counters(request)).await?)
    }

    /// Merge two bounded server-side media searches, newest message first.
    pub async fn sample(
        &mut self,
        channel: &Channel,
        cancel: &CancellationToken,
    ) -> Result<Vec<FileSample>> {
        let rpc = self.authorized()?;
        let mut rows = Vec::with_capacity(2 * SAMPLE_SIZE);
        for filter in [InputMessagesFilterVideo, InputMessagesFilterDocument] {
            let request = media_search(channel, filter, 0, SAMPLE_SIZE as i32);
            let messages = match bounded(cancel, rpc.search(request)).await? {
                Messages::Messages(m) => m.messages,
                Messages::Slice(m) => m.messages,
                Messages::ChannelMessages(m) => m.messages,
                Messages::NotModified(_) => return Err(Error::InvalidResponse),
            };
            for message in messages.into_iter().take(SAMPLE_SIZE) {
                let Message::Message(m) = message else {
                    continue;
                };
                if PeerId::from(&m.peer_id) != channel.peer.id {
                    continue;
                }
                let Some(MessageMedia::Document(media)) = m.media else {
                    continue;
                };
                let Some(Document::Document(document)) = media.document else {
                    continue;
                };
                let video = document.mime_type.starts_with("video/")
                    || document
                        .attributes
                        .iter()
                        .any(|a| matches!(a, DocumentAttribute::Video(_)));
                let name = document.attributes.into_iter().find_map(|attr| match attr {
                    DocumentAttribute::Filename(f) if !f.file_name.is_empty() => Some(f.file_name),
                    _ => None,
                });
                let caption = crate::history::caption(&m.message);
                if name.is_some() || (video && !caption.trim().is_empty()) {
                    rows.push((
                        m.id,
                        FileSample {
                            name: name.unwrap_or_default(),
                            caption,
                            video,
                        },
                    ));
                }
            }
        }
        Ok(recent(rows))
    }
}

pub(crate) fn recent(mut rows: Vec<(i32, FileSample)>) -> Vec<FileSample> {
    rows.sort_unstable_by_key(|(id, _)| std::cmp::Reverse(*id));
    rows.dedup_by_key(|(id, _)| *id);
    rows.into_iter()
        .take(SAMPLE_SIZE)
        .map(|(_, file)| file)
        .collect()
}

pub(crate) fn counts(rows: Vec<SearchCounter>) -> Result<MediaCounts> {
    let (mut videos, mut documents, mut inexact) = (None, None, false);
    for SearchCounter::Counter(row) in rows {
        let count = u32::try_from(row.count).map_err(|_| Error::InvalidResponse)?;
        inexact |= row.inexact;
        match row.filter {
            InputMessagesFilterVideo => videos = Some(count),
            InputMessagesFilterDocument => documents = Some(count),
            _ => return Err(Error::InvalidResponse),
        }
    }
    Ok(MediaCounts {
        videos: videos.ok_or(Error::InvalidResponse)?,
        documents: documents.ok_or(Error::InvalidResponse)?,
        inexact,
    })
}

pub(crate) fn project(
    entries: impl Iterator<Item = (PeerId, i32)>,
    chats: Vec<Chat>,
    users: Vec<User>,
    messages: Vec<Message>,
    total: Option<usize>,
    after: Option<&Cursor>,
) -> Result<ChannelPage> {
    let mut chats: HashMap<_, _> = chats
        .into_iter()
        .map(|chat| (PeerRef::from(&chat).id, chat))
        .collect();
    let dates: HashMap<_, _> = messages
        .into_iter()
        .filter_map(|message| match message {
            Message::Message(m) => Some(((PeerId::from(m.peer_id), m.id), m.date)),
            Message::Service(m) => Some(((PeerId::from(m.peer_id), m.id), m.date)),
            Message::Empty(_) => None,
        })
        .collect();

    let archived = after.is_some_and(|c| c.archived);
    let mut visited = after.map_or(0, |cursor| cursor.visited);
    let page = after.map_or(1, |cursor| cursor.page + 1);
    let seen = after
        .map(|cursor| Arc::clone(&cursor.seen))
        .unwrap_or_default();
    let mut folders = seen.lock().map_err(|_| Error::InvalidState)?;
    let mut channels = Vec::new();
    let mut last = None;
    let mut offset = after
        .and_then(|c| c.offset.as_ref())
        .map_or((0, 0), |o| (o.message, o.date));
    let mut advanced = false;
    for (id, message) in entries {
        let date = dates.get(&(id, message)).copied();
        if let Some(date) = date {
            offset = (message, date);
        }
        let peer = chats
            .get(&id)
            .map(PeerRef::from)
            .unwrap_or_else(|| id.to_ambient_ref());
        last = Some(peer);
        // A peer that moved since the main pass advances the archive's
        // slice count, but its channel must be yielded only once.
        let previous = folders.insert(id, archived);
        if previous == Some(archived) {
            continue;
        }
        visited += 1;
        advanced = true;
        if previous.is_some() {
            continue;
        }
        // Every user (including bots and self) is outside the Chat namespace.
        let (kind, name, username, restricted) = match chats.remove(&id) {
            Some(Chat::Chat(c)) if !c.left && !c.deactivated && c.migrated_to.is_none() => {
                (ChannelKind::Group, c.title, None, c.noforwards)
            }
            Some(Chat::Channel(c)) if !c.left && !c.monoforum => {
                let kind = if c.megagroup || c.gigagroup {
                    ChannelKind::Supergroup
                } else {
                    ChannelKind::Channel
                };
                let username = c.username.or_else(|| {
                    c.usernames?.into_iter().find_map(|Username::Username(u)| {
                        (u.active && !u.expired).then_some(u.username)
                    })
                });
                (kind, c.title, username, c.noforwards)
            }
            _ => continue,
        };
        channels.push(Channel {
            peer,
            kind,
            name,
            username,
            description: None,
            last_message_at: date,
            restricted,
            archived,
        });
    }

    // The slice count covers all dialogs, including filtered private peers.
    let more = total.is_some_and(|count| visited < count);
    drop(folders);
    let next = if !more {
        // Keep the global deduplication set but reset offsets, pinned
        // handling, page budget and the distinct count for the archive.
        (!archived).then_some(Cursor {
            archived: true,
            offset: None,
            page: 0,
            visited: 0,
            seen,
        })
    } else if let Some(peer) = last
        && advanced
        && page < MAX_PAGES
    {
        let mut offset = Offset {
            peer,
            message: offset.0,
            date: offset.1,
        };
        if offset.peer.id.kind() == PeerKind::User
            && let Some(peer) = users
                .iter()
                .map(PeerRef::from)
                .find(|p| p.id == offset.peer.id)
        {
            offset.peer = peer;
        }
        let cursor = Cursor {
            archived,
            offset: Some(offset),
            page,
            visited,
            seen,
        };
        (Some(&cursor) != after).then_some(cursor)
    } else {
        None
    };
    Ok(ChannelPage {
        channels,
        truncated: more && next.is_none(),
        next,
    })
}
