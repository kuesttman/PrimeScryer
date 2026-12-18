//! Items produced by the parser.

use std::fmt;

use crate::classify::Classification;
use crate::stats::Rejection;
use crate::title::TitleInfo;
use crate::url::{SecretUrl, UrlFacts};

/// Playback hints from `#EXTVLCOPT` lines. When an option repeats, the last one
/// wins.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RequestHints {
    /// Value of `http-user-agent`.
    pub user_agent: Option<String>,
    /// Value of `http-referrer` (or `http-referer`). It is a URL, so it is kept
    /// as [`SecretUrl`].
    pub referrer: Option<SecretUrl>,
}

impl fmt::Debug for RequestHints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestHints")
            .field("has_agent", &self.user_agent.is_some())
            .field("referrer", &self.referrer)
            .finish()
    }
}

/// One playlist entry: an optional `#EXTINF` plus the URL line that closes it.
///
/// `Debug` shows the URL in redacted form and omits the values of the extra
/// attributes, because provider playlists put credentials in all of them.
#[derive(Clone, PartialEq)]
pub struct M3uEntry {
    /// 1-based number of the first line of the entry.
    pub line: u64,
    /// Whether an `#EXTINF` came before the URL. `false` means a bare URL: the
    /// title is empty and the entry is marked.
    pub has_extinf: bool,
    /// Duration from `#EXTINF`, in seconds. `-1` is the usual "unknown/live".
    pub duration_secs: Option<f64>,
    /// Title exactly as written after the comma, trimmed.
    pub title: String,
    /// `tvg-id` attribute.
    pub tvg_id: Option<String>,
    /// `tvg-name` attribute.
    pub tvg_name: Option<String>,
    /// `tvg-logo` attribute. A URL, so wrapped.
    pub tvg_logo: Option<SecretUrl>,
    /// `group-title` attribute.
    pub group_title: Option<String>,
    /// Value of the `#EXTGRP` line.
    pub extgrp: Option<String>,
    /// Other attributes: lowercased key and raw value, first occurrence wins.
    pub extra_attributes: Vec<(String, String)>,
    /// Hints from `#EXTVLCOPT` lines.
    pub request_hints: RequestHints,
    /// The stream URL.
    pub url: SecretUrl,
    /// Facts about the URL that carry no secret. The scheme is always `http`
    /// or `https` here: other schemes are rejected.
    pub url_facts: UrlFacts,
    /// The title cleaned of year and season/episode marker. The original stays
    /// in [`title`](Self::title).
    pub title_info: TitleInfo,
    /// What the entry is and which rule decided it.
    pub classification: Classification,
}

impl M3uEntry {
    /// Group of the entry: `group-title`, else the `#EXTGRP` value.
    pub fn group(&self) -> Option<&str> {
        self.group_title.as_deref().or(self.extgrp.as_deref())
    }

    /// Whether the URL is HLS (`.m3u8`) or DASH (`.mpd`). Acquisition refuses
    /// these later.
    pub fn is_segmented_streaming(&self) -> bool {
        self.url_facts.segmented.is_some()
    }
}

impl fmt::Debug for M3uEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let extra_keys: Vec<&str> = self
            .extra_attributes
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        f.debug_struct("M3uEntry")
            .field("line", &self.line)
            .field("has_extinf", &self.has_extinf)
            .field("duration_secs", &self.duration_secs)
            .field("title", &self.title)
            .field("tvg_id", &self.tvg_id)
            .field("tvg_name", &self.tvg_name)
            .field("tvg_logo", &self.tvg_logo)
            .field("group_title", &self.group_title)
            .field("extgrp", &self.extgrp)
            .field("extra_attribute_keys", &extra_keys)
            .field("request_hints", &self.request_hints)
            .field("url", &self.url)
            .field("url_facts", &self.url_facts)
            .field("title_info", &self.title_info)
            .field("classification", &self.classification)
            .finish()
    }
}

/// Attributes of the `#EXTM3U` line.
///
/// `Debug` omits attribute values.
#[derive(Clone, PartialEq, Eq)]
pub struct M3uHeader {
    /// Guide URL from `url-tvg` or `x-tvg-url` (first one found). It may be a
    /// comma-separated list and often carries credentials.
    pub epg_url: Option<SecretUrl>,
    /// Other attributes: lowercased key and raw value.
    pub attributes: Vec<(String, String)>,
}

impl fmt::Debug for M3uHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys: Vec<&str> = self
            .attributes
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        f.debug_struct("M3uHeader")
            .field("epg_url", &self.epg_url)
            .field("attribute_keys", &keys)
            .finish()
    }
}

/// What the parser yields, in input order.
#[derive(Debug, Clone, PartialEq)]
pub enum M3uItem {
    /// The `#EXTM3U` header (only the first one).
    Header(M3uHeader),
    /// An accepted entry.
    Entry(Box<M3uEntry>),
    /// A rejection. It is also counted in the stats.
    Rejected(Rejection),
}
