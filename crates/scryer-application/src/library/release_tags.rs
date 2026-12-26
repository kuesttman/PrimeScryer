//! Pure assembly of the `{release_tags}` and `{episode_code}` rename tokens.

use crate::release_parser::StreamingService;

/// The facts of one file that its release tags are written from. An empty or
/// absent fact leaves its part out.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReleaseTagFacts<'a> {
    pub quality: &'a str,
    pub bitrate_kbps: Option<u64>,
    pub edition: &'a str,
    pub streaming_service: Option<&'a StreamingService>,
    pub source: &'a str,
    pub dynamic_range: &'a str,
    /// Normalized codes of the audio languages.
    pub audio_languages: &'a [String],
    pub portuguese_tracks: usize,
    /// What the release name says, used when no language is known.
    pub dual_audio_hint: bool,
    pub video_codec: &'a str,
    pub audio_codec: &'a str,
    pub audio_channels: &'a str,
    /// Episodes spell the audio channels and tell `MULTi` apart; movies don't.
    pub episodic: bool,
}

pub(crate) fn release_tags(facts: &ReleaseTagFacts<'_>) -> String {
    let quality = match clean(facts.quality) {
        "2160p" => "4K",
        other => other,
    };
    let bitrate = facts
        .bitrate_kbps
        .and_then(bitrate_label)
        .unwrap_or_default();
    let dynamic_range = match clean(facts.dynamic_range) {
        "SDR" => "",
        value if value == "DV" || value.starts_with("DV ") => "Dolby Vision",
        value => value,
    };
    let audio = match (clean(facts.audio_codec), clean(facts.audio_channels)) {
        (codec, channels) if facts.episodic && !codec.is_empty() && !channels.is_empty() => {
            format!("{codec} {channels}")
        }
        (codec, _) => codec.to_string(),
    };
    let video = match clean(facts.video_codec) {
        "H.264" => "x264",
        "H.265" => "x265",
        other => other,
    };
    let blocks = [
        join_present(&[quality, &bitrate]),
        clean(facts.edition).to_string(),
        source_label(facts.streaming_service, clean(facts.source)),
        dynamic_range.to_string(),
        join_present(&[language_label(facts), video, &audio]),
    ];
    blocks
        .iter()
        .filter(|block| !block.is_empty())
        .map(|block| format!("[{}]", block.replace(['[', ']'], "")))
        .collect::<Vec<_>>()
        .join(" ")
}

fn clean(value: &str) -> &str {
    value.trim()
}

fn join_present(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(", ")
}

/// One decimal below 10 Mbps, whole from there up, kbps below 1 Mbps.
fn bitrate_label(kbps: u64) -> Option<String> {
    let tenths = kbps.saturating_add(50) / 100;
    match kbps {
        0 => None,
        1..1_000 => Some(format!("{kbps} kbps")),
        _ if tenths < 100 => Some(format!("{}.{} Mbps", tenths / 10, tenths % 10)),
        _ => Some(format!("{} Mbps", kbps.saturating_add(500) / 1_000)),
    }
}

fn source_label(service: Option<&StreamingService>, source: &str) -> String {
    let source = match source.to_ascii_uppercase().as_str() {
        "WEBDL" | "WEB-DL" => "WEB-DL",
        _ => source,
    };
    let Some(service) = service else {
        return source.to_string();
    };
    // A disc or broadcast source did not come from a streaming service.
    if !matches!(source, "" | "WEB-DL" | "WEBRip") {
        return source.to_string();
    }
    let service = match service {
        StreamingService::Amazon => "AMZN",
        StreamingService::Netflix => "NF",
        StreamingService::AppleTvPlus => "ATVP",
        StreamingService::DisneyPlus => "DSNP",
        StreamingService::HboMax => "HMAX",
        StreamingService::ParamountPlus => "PMTP",
        StreamingService::Peacock => "PCOK",
        StreamingService::Crunchyroll => "CR",
        StreamingService::Hulu => "HULU",
        other => other.as_str(),
    };
    format!("{service} {source}").trim_end().to_string()
}

/// `Dual` is Portuguese beside another language, `LEG` is no Portuguese
/// audio at all.
fn language_label(facts: &ReleaseTagFacts<'_>) -> &'static str {
    if facts.audio_languages.is_empty() {
        return if facts.dual_audio_hint { "Dual" } else { "" };
    }
    let portuguese = |code: &String| {
        ["por", "pob", "pt", "pt-br"]
            .iter()
            .any(|known| code.eq_ignore_ascii_case(known))
    };
    if facts.episodic && facts.portuguese_tracks > 1 {
        "MULTi"
    } else if !facts.audio_languages.iter().any(portuguese) {
        "LEG"
    } else if facts.audio_languages.len() > 1 {
        "Dual"
    } else {
        ""
    }
}

/// The first block of `tags`: what a media server tells two versions apart by.
pub(crate) fn first_block(tags: &str) -> &str {
    tags.find(']').map_or("", |end| &tags[..=end])
}

/// `tags` with the source spelled without a hyphen, for versions that share
/// their first block: Jellyfin cuts a version label at its last `-`.
pub(crate) fn hyphenless_web_dl(tags: &str) -> String {
    tags.replace("WEB-DL]", "WEBDL]")
}

/// `S01E05`, or `S01E02-E03` for a file spanning episodes. Empty without both
/// numbers.
pub(crate) fn episode_code(season: &str, episode: &str) -> String {
    let Ok(season) = season.trim().parse::<u32>() else {
        return String::new();
    };
    let episodes = episode
        .split('-')
        .map(|number| number.trim().parse::<u32>())
        .collect::<Result<Vec<_>, _>>();
    match episodes {
        Ok(episodes) => {
            let episodes = episodes
                .iter()
                .map(|number| format!("E{number:02}"))
                .collect::<Vec<_>>()
                .join("-");
            format!("S{season:02}{episodes}")
        }
        Err(_) => String::new(),
    }
}
