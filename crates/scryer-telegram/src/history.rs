//! Only dialog handles obtained from this account can be read. No read receipts.
use crate::{Channel, Error, Result, Telegram, bounded, rpc::HistoryRpc};
use grammers_session::types::{PeerId, PeerKind};
use grammers_tl_types::{
    self as tl,
    enums::{Document, DocumentAttribute, Message, MessageMedia, messages::Messages},
};
use tokio_util::sync::CancellationToken;

pub struct MediaMessage {
    pub id: i32,
    pub date: i32,
    pub name: String,
    pub size: i64,
    pub mime: String,
    pub duration: Option<f64>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub caption: String,
    pub grouped_id: Option<i64>,
    pub photo_caption: Option<String>,
}

#[derive(Default)]
pub struct HistoryPage {
    // Raw bounds include service and non-media messages so filtering never stalls traversal.
    pub newest: i32,
    pub oldest: i32,
    pub files: Vec<MediaMessage>,
    pub deleted: Vec<i32>,
}

impl Telegram {
    /// Exclusive bounds. Zero starts at the current head or has no lower bound.
    pub async fn history(
        &mut self,
        channel: &Channel,
        before: i32,
        above: i32,
        cancel: &CancellationToken,
    ) -> Result<HistoryPage> {
        let request = HistoryRpc::Page(tl::functions::messages::GetHistory {
            peer: channel.peer.into(),
            offset_id: before,
            offset_date: 0,
            add_offset: 0,
            limit: 100,
            max_id: before,
            min_id: above,
            hash: 0,
        });
        let messages = bounded(cancel, self.authorized()?.history(request)).await?;
        project(messages, channel.peer.id, before, above, None)
    }

    /// Revisit known IDs. A missing search hit is never evidence of deletion.
    pub async fn revisit(
        &mut self,
        channel: &Channel,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> Result<HistoryPage> {
        if ids.is_empty() || ids.len() > 100 || ids.iter().any(|id| *id <= 0) {
            return Err(Error::InvalidState);
        }
        let id = ids
            .iter()
            .map(|&id| tl::enums::InputMessage::Id(tl::types::InputMessageId { id }))
            .collect();
        let request = match channel.peer.id.kind() {
            PeerKind::Channel => HistoryRpc::Channel(tl::functions::channels::GetMessages {
                channel: (&channel.peer).into(),
                id,
            }),
            PeerKind::Chat => HistoryRpc::Group(tl::functions::messages::GetMessages { id }),
            PeerKind::User => return Err(Error::InvalidState),
        };
        let messages = bounded(cancel, self.authorized()?.history(request)).await?;
        project(messages, channel.peer.id, 0, 0, Some(ids))
    }
}

pub(crate) fn caption(value: &str) -> String {
    text(value, 4096)
}

fn text(value: &str, limit: usize) -> String {
    value.chars().filter(|c| *c != '\0').take(limit).collect()
}

fn project(
    response: Messages,
    peer: PeerId,
    before: i32,
    above: i32,
    ids: Option<&[i32]>,
) -> Result<HistoryPage> {
    let messages = match response {
        Messages::Messages(m) => m.messages,
        Messages::Slice(m) => m.messages,
        Messages::ChannelMessages(m) => m.messages,
        Messages::NotModified(_) => return Err(Error::InvalidResponse),
    };
    if messages.len() > 100 {
        return Err(Error::InvalidResponse);
    }
    let requested = ids.map(|ids| {
        ids.iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
    });
    let mut page = HistoryPage::default();
    let mut photos = std::collections::HashMap::new();
    for message in messages {
        let (id, source) = match &message {
            Message::Message(m) => (m.id, Some(&m.peer_id)),
            Message::Service(m) => (m.id, Some(&m.peer_id)),
            Message::Empty(m) => (m.id, m.peer_id.as_ref()),
        };
        if id <= above
            || (before != 0 && id >= before)
            || source.is_some_and(|p| PeerId::from(p) != peer)
            || requested.as_ref().is_some_and(|set| !set.contains(&id))
        {
            continue;
        }
        page.newest = page.newest.max(id);
        if page.oldest == 0 || id < page.oldest {
            page.oldest = id;
        }
        // Only an explicit response for a known ID can retire the file.
        // This includes edits replacing a document with a photo or text.
        let Message::Message(m) = message else {
            if ids.is_some() {
                page.deleted.push(id);
            }
            continue;
        };
        let document = match m.media {
            Some(MessageMedia::Document(media)) => media.document,
            Some(MessageMedia::Photo(_)) if !m.message.trim().is_empty() => {
                photos.insert(
                    (m.grouped_id, if m.grouped_id.is_some() { 0 } else { id }),
                    caption(&m.message),
                );
                None
            }
            _ => None,
        };
        let Some(Document::Document(document)) = document else {
            if ids.is_some() {
                page.deleted.push(id);
            }
            continue;
        };
        let mut file = MediaMessage {
            id,
            date: m.date,
            size: document.size,
            mime: text(&document.mime_type, 128),
            caption: caption(&m.message),
            grouped_id: m.grouped_id,
            photo_caption: None,
            name: String::new(),
            duration: None,
            width: None,
            height: None,
        };
        for attribute in document.attributes {
            match attribute {
                DocumentAttribute::Filename(f) => file.name = text(&f.file_name, 255),
                DocumentAttribute::Video(v) => {
                    file.duration =
                        (v.duration.is_finite() && v.duration >= 0.0).then_some(v.duration);
                    file.width = Some(v.w);
                    file.height = Some(v.h);
                }
                DocumentAttribute::Audio(a) => file.duration = Some(f64::from(a.duration)),
                DocumentAttribute::ImageSize(i) => {
                    file.width = Some(i.w);
                    file.height = Some(i.h);
                }
                _ => {}
            }
        }
        page.files.push(file);
    }
    for file in &mut page.files {
        if file.mime.starts_with("video/") || file.duration.is_some() && file.width.is_some() {
            let key = (
                file.grouped_id,
                if file.grouped_id.is_some() {
                    0
                } else {
                    file.id - 1
                },
            );
            file.photo_caption = photos.get(&key).cloned();
        }
    }
    page.files.sort_unstable_by_key(|f| std::cmp::Reverse(f.id));
    page.files.dedup_by_key(|f| f.id);
    Ok(page)
}
