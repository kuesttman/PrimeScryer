//! The send of one source index: newline-delimited JSON with a header, one line
//! per offer and a closing line. Everything is checked before anything is
//! stored, and no refusal quotes what it refused.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::refusal::{self, FORMAT_UNSUPPORTED, UNSAFE_TEXT};
use super::{
    Intent, Language, MAX_BYTES, MAX_OFFERS, MAX_SOURCES, OfferDetails, OfferDoubt, OfferSource,
    ProducerState,
};
use crate::AppResult;

pub const FORMAT: u32 = 1;

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Line {
    Header {
        format: u32,
        built_at: DateTime<Utc>,
        sources: Vec<OfferSource>,
    },
    Offer {
        target: Target,
        /// Key of a source in the header.
        source: String,
        /// The program's own opaque reference.
        offer: String,
        intent: Intent,
        certain: bool,
        #[serde(default)]
        doubt: Option<OfferDoubt>,
        rank: u32,
        #[serde(default)]
        gain: Option<String>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        bitrate_kbps: Option<u32>,
        #[serde(default)]
        video_codec: Option<String>,
        #[serde(default)]
        container: Option<String>,
        #[serde(default)]
        language: Option<Language>,
        #[serde(default)]
        size_bytes: Option<u64>,
        #[serde(default)]
        duration_ms: Option<u64>,
        file_name: String,
        #[serde(default)]
        state: ProducerState,
    },
    End {
        /// Offer lines sent.
        count: usize,
        /// BLAKE3 of every byte before this line, in hexadecimal.
        blake3: String,
    },
}

/// The catalog item an offer is for, by its TMDB numbers.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Hash)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum Target {
    Movie {
        tmdb: u32,
    },
    Episode {
        tmdb: u32,
        season: u32,
        episode: u32,
    },
}

pub(super) struct WireOffer {
    pub target: Target,
    /// Position in the header's sources.
    pub source: usize,
    pub offer_ref: String,
    pub details: OfferDetails,
}

pub(super) struct Received {
    pub built_at: DateTime<Utc>,
    pub sources: Vec<OfferSource>,
    pub offers: Vec<WireOffer>,
    pub digest: String,
}

#[derive(Default)]
pub(super) struct Parser {
    partial: Vec<u8>,
    hasher: blake3::Hasher,
    bytes: usize,
    line: usize,
    header: Option<(DateTime<Utc>, Vec<OfferSource>)>,
    source_places: HashMap<String, usize>,
    offers: Vec<WireOffer>,
    digest: Option<String>,
}

impl Parser {
    pub fn push(&mut self, mut bytes: &[u8]) -> AppResult<()> {
        self.bytes += bytes.len();
        if self.bytes > MAX_BYTES {
            return Err(refusal::too_large());
        }
        while let Some(end) = bytes.iter().position(|byte| *byte == b'\n') {
            self.partial.extend_from_slice(&bytes[..=end]);
            bytes = &bytes[end + 1..];
            let line = std::mem::take(&mut self.partial);
            self.line(&line)?;
        }
        self.partial.extend_from_slice(bytes);
        Ok(())
    }

    pub fn finish(mut self) -> AppResult<Received> {
        let last = std::mem::take(&mut self.partial);
        if !last.is_empty() {
            // A cut line is a cut send, whatever is wrong with it.
            if self.digest.is_none() && serde_json::from_slice::<Line>(&last).is_err() {
                return Err(refusal::incomplete());
            }
            self.line(&last)?;
        }
        match (self.header, self.digest) {
            (Some((built_at, sources)), Some(digest)) => Ok(Received {
                built_at,
                sources,
                offers: self.offers,
                digest,
            }),
            _ => Err(refusal::incomplete()),
        }
    }

    fn line(&mut self, bytes: &[u8]) -> AppResult<()> {
        self.line += 1;
        let number = self.line;
        let refused = |reason| refusal::at_line(reason, number);
        let unsupported = || refused(FORMAT_UNSUPPORTED);
        if self.digest.is_some() {
            return Err(unsupported());
        }
        let line = serde_json::from_slice(bytes).map_err(|_| unsupported())?;
        match line {
            Line::Header {
                format,
                built_at,
                sources,
            } => {
                if self.header.is_some() || format != FORMAT {
                    return Err(unsupported());
                }
                if sources.len() > MAX_SOURCES {
                    return Err(refusal::too_large());
                }
                for (place, source) in sources.iter().enumerate() {
                    if !opaque(&source.key, 200) || !short(&source.name, 120) {
                        return Err(unsupported());
                    }
                    if unsafe_text(&source.name) {
                        return Err(refused(UNSAFE_TEXT));
                    }
                    if self
                        .source_places
                        .insert(source.key.clone(), place)
                        .is_some()
                    {
                        return Err(unsupported());
                    }
                }
                self.header = Some((built_at, sources));
            }
            Line::Offer {
                target,
                source,
                offer,
                intent,
                certain,
                doubt,
                rank,
                gain,
                height,
                bitrate_kbps,
                video_codec,
                container,
                language,
                size_bytes,
                duration_ms,
                file_name,
                state,
            } => {
                let source = *self.source_places.get(&source).ok_or_else(unsupported)?;
                let texts = [&gain, &video_codec, &container];
                let sizes = [size_bytes, duration_ms];
                if !opaque(&offer, 128)
                    || !short(&file_name, 500)
                    || texts
                        .iter()
                        .any(|t| t.as_ref().is_some_and(|t| !opaque(t, 40)))
                    || sizes.iter().any(|n| n.is_some_and(|n| n > i64::MAX as u64))
                    || (certain && doubt.is_some())
                {
                    return Err(unsupported());
                }
                if unsafe_text(&file_name) {
                    return Err(refused(UNSAFE_TEXT));
                }
                if self.offers.len() == MAX_OFFERS {
                    return Err(refusal::too_large());
                }
                self.offers.push(WireOffer {
                    target,
                    source,
                    offer_ref: offer,
                    details: OfferDetails {
                        intent,
                        doubt: (!certain).then(|| doubt.unwrap_or(OfferDoubt::Other)),
                        rank,
                        gain,
                        height,
                        bitrate_kbps,
                        video_codec,
                        container,
                        language,
                        size_bytes,
                        duration_ms,
                        file_name,
                        state,
                    },
                });
            }
            Line::End { count, blake3 } => {
                let digest = self.hasher.finalize().to_hex();
                if self.header.is_none()
                    || count != self.offers.len()
                    || !digest.as_str().eq_ignore_ascii_case(&blake3)
                {
                    return Err(refusal::incomplete());
                }
                self.digest = Some(digest.to_string());
            }
        }
        self.hasher.update(bytes);
        Ok(())
    }
}

/// An identifier or a code: nothing an address, a login or a path needs.
fn opaque(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'+'))
}

fn short(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.chars().nth(max).is_none()
}

/// Whether a name carries an address, a login, a key, a path or a control
/// character. Names are stored and shown, so they are refused rather than
/// cleaned: only the program knows what it meant to send.
fn unsafe_text(text: &str) -> bool {
    const SECRETS: [&str; 10] = [
        "password=",
        "passwd=",
        "pass=",
        "username=",
        "user=",
        "token=",
        "key=",
        "secret=",
        "signature=",
        "auth=",
    ];
    let lower = text.to_ascii_lowercase();
    text.chars()
        .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        || lower.contains("%2f")
        || SECRETS.iter().any(|secret| lower.contains(secret))
        || text.split_whitespace().any(|word| {
            word.split_once('@').is_some_and(|(login, host)| {
                !host.is_empty()
                    && login
                        .split_once(':')
                        .is_some_and(|(user, password)| !user.is_empty() && !password.is_empty())
            })
        })
}
