//! Only dialog handles obtained from this account can be read. No read receipts.
use crate::{Channel, Error, Result, Telegram, bounded, rpc::HistoryRpc};
use grammers_session::types::{PeerId, PeerKind};
use grammers_tl_types::{
    self as tl,
    enums::{Document, DocumentAttribute, Message, MessageMedia, messages::Messages},
};
use tokio_util::sync::CancellationToken;

const PAGE_SIZE: i32 = 100;

#[derive(Clone, Copy)]
pub enum MediaFilter {
    Video,
    Document,
}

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
            limit: PAGE_SIZE,
            max_id: before,
            min_id: above,
            hash: 0,
        });
        let messages = bounded(cancel, self.authorized()?.history(request)).await?;
        project(messages, channel.peer.id, before, above, None)
    }

    /// Backfill a single media index using its own exclusive cursor.
    pub async fn search_history(
        &mut self,
        channel: &Channel,
        filter: MediaFilter,
        before: i32,
        cancel: &CancellationToken,
    ) -> Result<HistoryPage> {
        use tl::enums::MessagesFilter::{InputMessagesFilterDocument, InputMessagesFilterVideo};
        let filter = match filter {
            MediaFilter::Video => InputMessagesFilterVideo,
            MediaFilter::Document => InputMessagesFilterDocument,
        };
        let request = crate::read::media_search(channel, filter, before, PAGE_SIZE);
        let messages = bounded(cancel, self.authorized()?.search(request)).await?;
        project(messages, channel.peer.id, before, 0, None)
    }

    /// Revisit known IDs. A missing search hit is never evidence of deletion.
    pub async fn revisit(
        &mut self,
        channel: &Channel,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> Result<HistoryPage> {
        let messages = self.by_id(channel, ids, cancel).await?;
        project(messages, channel.peer.id, 0, 0, Some(ids))
    }
    // Neighbours can belong to other albums or, in basic chats, other
    // dialogs. They must never produce files or deletion evidence.
    pub async fn album_captions(
        &mut self,
        channel: &Channel,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> Result<Vec<(i32, i64, String)>> {
        let response = self.by_id(channel, ids, cancel).await?;
        let messages = match response {
            Messages::Messages(m) => m.messages,
            Messages::Slice(m) => m.messages,
            Messages::ChannelMessages(m) => m.messages,
            Messages::NotModified(_) => return Err(Error::InvalidResponse),
        };
        if messages.len() > ids.len() {
            return Err(Error::InvalidResponse);
        }
        let requested: std::collections::HashSet<_> = ids.iter().copied().collect();
        Ok(messages
            .into_iter()
            .filter_map(|message| {
                let Message::Message(m) = message else {
                    return None;
                };
                if !requested.contains(&m.id)
                    || PeerId::from(&m.peer_id) != channel.peer.id
                    || m.message.trim().is_empty()
                    || !matches!(m.media, Some(MessageMedia::Photo(_)))
                {
                    return None;
                }
                Some((m.id, m.grouped_id?, caption(&m.message)))
            })
            .collect())
    }

    async fn by_id(
        &mut self,
        channel: &Channel,
        ids: &[i32],
        cancel: &CancellationToken,
    ) -> Result<Messages> {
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
        bounded(cancel, self.authorized()?.history(request)).await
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
    let has_more = |count: i32, offset: Option<i32>, inexact: bool| {
        inexact || count.saturating_sub(offset.unwrap_or(0)) > PAGE_SIZE
    };
    let (messages, more) = match response {
        Messages::Messages(m) => (m.messages, false),
        Messages::Slice(m) => (m.messages, has_more(m.count, m.offset_id_offset, m.inexact)),
        Messages::ChannelMessages(m) => {
            (m.messages, has_more(m.count, m.offset_id_offset, m.inexact))
        }
        Messages::NotModified(_) => return Err(Error::InvalidResponse),
    };
    if messages.len() > PAGE_SIZE as usize {
        return Err(Error::InvalidResponse);
    }
    let requested = ids.map(|ids| {
        ids.iter()
            .copied()
            .collect::<std::collections::HashSet<_>>()
    });
    let full = messages.len() == PAGE_SIZE as usize;
    let mut window = Vec::with_capacity(messages.len());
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
        window.push((id, message));
    }
    // Both backfill and incremental reads walk downwards from an exclusive
    // cursor. Keep the newest edge, and defer the entire oldest album before
    // deriving bounds or discarding photos and service messages.
    if ids.is_none()
        && full
        && more
        && let Some((oldest, Message::Message(last))) = window.iter().min_by_key(|(id, _)| *id)
        && *oldest > above.saturating_add(1)
        && let Some(group) = last.grouped_id
    {
        let mut cutoff = *oldest;
        let mut count = 0;
        for (id, message) in &window {
            if matches!(message, Message::Message(m) if m.grouped_id == Some(group)) {
                cutoff = cutoff.max(*id);
                count += 1;
            }
        }
        if count < 10 && window.iter().any(|(id, _)| *id > cutoff) {
            window.retain(|(id, _)| *id > cutoff);
        }
    }
    let mut page = HistoryPage::default();
    let mut photos = std::collections::HashMap::new();
    for (id, message) in window {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn window(
        before: i32,
        above: i32,
        album: std::ops::RangeInclusive<i32>,
        photo: i32,
    ) -> HistoryPage {
        let end = if before == 0 { 202 } else { before };
        let messages = (above + 1..end)
            .rev()
            .take(100)
            .map(|id| {
                let mut message = crate::tests::file_message(7, id, "E05.mp4");
                if let Message::Message(m) = &mut message {
                    m.message.clear();
                    m.grouped_id = album.contains(&id).then_some(71);
                    if id == photo {
                        m.message = "Órbita Azul".into();
                        m.media = Some(
                            tl::types::MessageMediaPhoto {
                                spoiler: false,
                                live_photo: false,
                                photo: Some(tl::types::PhotoEmpty { id: 41 }.into()),
                                ttl_seconds: None,
                                video: None,
                            }
                            .into(),
                        );
                    }
                }
                message
            })
            .collect();
        let response = tl::types::messages::MessagesSlice {
            inexact: false,
            count: 201,
            next_rate: None,
            offset_id_offset: Some(202 - end),
            search_flood: None,
            messages,
            topics: vec![],
            chats: vec![],
            users: vec![],
        };
        project(
            response.into(),
            PeerId::chat(7).unwrap(),
            before,
            above,
            None,
        )
        .unwrap()
    }

    #[test]
    fn history_and_incremental_windows_keep_albums_and_visit_each_file_once() {
        for above in [0, 90] {
            for photo in [101, 103] {
                let mut before = 0;
                let mut seen = Vec::new();
                for _ in 0..4 {
                    let page = window(before, above, 101..=103, photo);
                    if page.oldest == 0 {
                        break;
                    }
                    if before == 0 {
                        assert_eq!((page.newest, page.oldest), (201, 104));
                    } else {
                        assert!(page.oldest < before);
                    }
                    for file in page.files {
                        assert_eq!(
                            file.photo_caption.as_deref(),
                            file.grouped_id.map(|_| "Órbita Azul")
                        );
                        seen.push(file.id);
                    }
                    before = page.oldest;
                }
                let expected: Vec<_> = (above + 1..=201).rev().filter(|&id| id != photo).collect();
                assert_eq!(seen, expected);
            }
        }
    }

    #[test]
    fn final_windows_and_album_only_windows_advance_without_trimming() {
        for above in [101, 190, 198] {
            let page = window(0, above, above + 1..=above + 3, above + 1);
            assert_eq!((page.newest, page.oldest), (201, above + 1));
            assert_eq!(page.files.len(), (200 - above) as usize);
            assert_eq!(
                page.files.last().unwrap().photo_caption.as_deref(),
                Some("Órbita Azul")
            );
        }
        // The newest edge of a full incremental page must stay in this pass.
        let page = window(0, 90, 192..=201, 201);
        assert_eq!((page.newest, page.oldest), (201, 102));
        assert_eq!(page.files[0].photo_caption.as_deref(), Some("Órbita Azul"));

        // A full ten-message album at the oldest edge cannot continue.
        let page = window(0, 0, 102..=111, 102);
        assert_eq!((page.newest, page.oldest), (201, 102));
        assert_eq!(
            page.files.last().unwrap().photo_caption.as_deref(),
            Some("Órbita Azul")
        );
    }
}
