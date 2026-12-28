//! Pure pieces of the file naming templates: block groups, the values of the
//! media label tokens, and how a media server cuts version labels.

use super::RenameAudio;
use crate::release_parser::StreamingService;

/// `{[quality_label, bitrate]}`: tokens written inside one pair of brackets,
/// each separator only between parts that have a value.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BlockGroup {
    pub open: char,
    pub close: char,
    /// The text written before each token; empty for the first one.
    pub parts: Vec<(String, String)>,
    /// The index of the closing `}`.
    pub end_index: usize,
}

/// `None` when `chars[start..]` does not open a block, `Some(None)` when it
/// opens one that is not well formed.
pub(crate) fn parse_block_group(chars: &[char], start: usize) -> Option<Option<BlockGroup>> {
    let open = *chars.get(start + 1)?;
    let close = match open {
        '[' => ']',
        '(' => ')',
        _ => return None,
    };
    if chars[start] != '{' {
        return None;
    }
    let is_name = |ch: &char| ch.is_ascii_alphanumeric() || *ch == '_';
    let mut cursor = start + 2;
    let mut parts = Vec::new();
    let mut separator = String::new();
    loop {
        let name: String = chars[cursor..]
            .iter()
            .take_while(|ch| is_name(ch))
            .collect();
        if name.is_empty() {
            return Some(None);
        }
        cursor += name.len();
        parts.push((std::mem::take(&mut separator), name.to_ascii_lowercase()));
        while let Some(ch) = chars.get(cursor) {
            // Brackets close the block; the rest never reaches a file name.
            if is_name(ch) || "{}[]()|:<>\"/\\?*".contains(*ch) {
                break;
            }
            separator.push(*ch);
            cursor += 1;
        }
        match chars.get(cursor) {
            Some(ch) if *ch == close && separator.is_empty() => {
                return Some((chars.get(cursor + 1) == Some(&'}')).then_some(BlockGroup {
                    open,
                    close,
                    parts,
                    end_index: cursor + 1,
                }));
            }
            Some(ch) if is_name(ch) && !separator.is_empty() => {}
            _ => return Some(None),
        }
    }
}

/// Write `block` with the values `value` returns. When a part is missing, the
/// separator that followed the last present part is used. `spaced` writes the
/// separators a media server cuts at as spaces.
pub(crate) fn render_block(
    block: &BlockGroup,
    spaced: bool,
    value: impl Fn(&str) -> String,
) -> Option<String> {
    let mut text = String::new();
    let mut previous: Option<usize> = None;
    for (index, (_, name)) in block.parts.iter().enumerate() {
        let part = value(name).replace(['[', ']'], "");
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some(previous) = previous {
            let separator: &str = &block.parts[previous + 1].0;
            if spaced {
                text.push_str(&separator.replace(['-', '_', '.'], " "));
            } else {
                text.push_str(separator);
            }
        }
        text.push_str(part);
        previous = Some(index);
    }
    (!text.is_empty()).then(|| format!("{}{text}{}", block.open, block.close))
}

/// Join a rendered name split where blocks had no value, removing the space
/// each would leave behind and the ` -`, `,` or `;` that only introduced it.
pub(crate) fn join_around_empty_blocks(pieces: &[String]) -> String {
    fn drop_introducer(out: &mut String) {
        loop {
            let kept = out
                .strip_suffix(" -")
                .or_else(|| out.strip_suffix([',', ';']));
            let Some(length) = kept.map(|kept| kept.trim_end().len()) else {
                break;
            };
            out.truncate(length);
        }
    }
    let Some((first, rest)) = pieces.split_first() else {
        return String::new();
    };
    let mut out = first.clone();
    let mut trailing_empty = false;
    for piece in rest {
        out.truncate(out.trim_end().len());
        let mut piece = piece.trim_start();
        trailing_empty = piece.is_empty();
        if trailing_empty {
            continue;
        }
        if out.is_empty() {
            piece = piece.trim_start_matches([',', ';']).trim_start();
        } else if piece.starts_with(['.', ',', ';']) {
            drop_introducer(&mut out);
        } else {
            if piece.starts_with('-') {
                drop_introducer(&mut out);
            }
            out.push(' ');
        }
        out.push_str(piece);
    }
    if trailing_empty {
        drop_introducer(&mut out);
    }
    out
}

/// Whether Jellyfin would cut the version labels of files named `stems` in the
/// middle of a bracketed block: it drops their common start, stepping back to
/// the last `-`, `_` or `.` that is not a decimal point.
pub(crate) fn version_label_cut_inside_block(stems: &[&str]) -> bool {
    let names = stems
        .iter()
        .map(|stem| stem.chars().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let Some((first, rest)) = names.split_first() else {
        return false;
    };
    let mut length = first.len();
    for name in rest {
        length = first[..length]
            .iter()
            .zip(name)
            .take_while(|(a, b)| a.to_uppercase().eq(b.to_uppercase()))
            .count();
    }
    if rest.is_empty() || names.iter().any(|name| name.len() == length) {
        return false;
    }
    let prefix = &first[..length];
    let digit = |name: &[char], at: usize| name.get(at).is_some_and(char::is_ascii_digit);
    let decimal = |at: usize| {
        prefix[at] == '.'
            && at > 0
            && prefix[at - 1].is_ascii_digit()
            && if at + 1 < length {
                digit(prefix, at + 1)
            } else {
                names.iter().all(|name| digit(name, at + 1))
            }
    };
    let mut cut = length;
    while cut > 0 && (!matches!(prefix[cut - 1], '-' | '_' | '.') || decimal(cut - 1)) {
        cut -= 1;
    }
    if cut == 0 {
        cut = prefix
            .iter()
            .rposition(|ch| *ch == ' ')
            .map_or(0, |at| at + 1);
    }
    let count = |wanted: [char; 2]| {
        prefix[..cut]
            .iter()
            .filter(|ch| wanted.contains(ch))
            .count()
    };
    count(['[', '(']) > count([']', ')'])
}

/// `4K` for 2160p, otherwise the quality as it is.
pub(crate) fn quality_label(quality: &str) -> &str {
    match quality.trim() {
        "2160p" => "4K",
        other => other,
    }
}

/// Words that follow a resolution in a release name or in a generated one.
const AFTER_RESOLUTION: &[&str] = &[
    "web", "webdl", "webrip", "bluray", "blu", "remux", "bdrip", "brrip", "hdtv", "uhd", "dvdrip",
    "x264", "x265", "h264", "h265", "hevc", "avc", "av1", "hdr", "hdr10", "dv", "dual", "multi",
    "leg", "aac", "ac3", "eac3", "ddp", "dts", "truehd", "atmos", "flac", "opus",
];

/// Whether `name` carries `4K` as the resolution, beyond what the title itself
/// says. The release parser only reads a lone `[4K]`, so this is the last
/// resort for a file with no recorded resolution. It counts only where a
/// resolution stands: closing an item of a block, before a number or a source,
/// codec or audio word, or at the end. `from 4K master` or `4K Remaster` tells
/// about the master, not about the file.
pub(crate) fn names_4k(name: &str, title: &str, chosen_name: Option<&str>) -> bool {
    let count = |text: &str| {
        let mut words = Vec::new();
        let mut start = None;
        let mut open_blocks = 0_usize;
        for (at, ch) in text.char_indices().chain([(text.len(), ' ')]) {
            match (ch.is_alphanumeric(), start) {
                (true, None) => start = Some(at),
                (false, Some(from)) => {
                    let closes = match text[at..].trim_start().chars().next() {
                        Some(']' | ')') | None => true,
                        Some(',') => open_blocks > 0,
                        _ => false,
                    };
                    words.push((&text[from..at], closes));
                    start = None;
                }
                _ => {}
            }
            match ch {
                '[' | '(' => open_blocks += 1,
                ']' | ')' => open_blocks = open_blocks.saturating_sub(1),
                _ => {}
            }
        }
        words
            .iter()
            .enumerate()
            .filter(|(at, (word, closes))| {
                word.eq_ignore_ascii_case("4K")
                    && !(*at > 0 && words[at - 1].0.eq_ignore_ascii_case("from"))
                    && (*closes
                        || words.get(at + 1).is_none_or(|(next, _)| {
                            next.starts_with(|ch: char| ch.is_ascii_digit())
                                || AFTER_RESOLUTION
                                    .iter()
                                    .any(|known| next.eq_ignore_ascii_case(known))
                        }))
            })
            .count()
    };
    count(name) > count(title).max(chosen_name.map_or(0, count))
}

/// One decimal below 10 Mbps, whole from there up, kbps below 1 Mbps.
pub(crate) fn bitrate_label(kbps: u64) -> String {
    let tenths = kbps.saturating_add(50) / 100;
    match kbps {
        0 => String::new(),
        1..1_000 => format!("{kbps} kbps"),
        _ if tenths < 100 => format!("{}.{} Mbps", tenths / 10, tenths % 10),
        _ => format!("{} Mbps", kbps.saturating_add(500) / 1_000),
    }
}

pub(super) fn definition_label(measured_quality: Option<&str>) -> &'static str {
    match measured_quality {
        Some("4320p" | "2160p") => "UHD",
        Some("1440p" | "1080p") => "FHD",
        Some("720p") => "HD",
        Some("576p" | "480p") => "SD",
        _ => "",
    }
}

pub(super) fn trim_decimal(value: String) -> String {
    value
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

pub(super) fn file_size_label(size_bytes: i64) -> String {
    if size_bytes <= 0 {
        return String::new();
    }
    let mut value = size_bytes as f64;
    let mut unit = "B";
    let mut larger_units = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"].into_iter();
    while value >= 1024.0
        && let Some(next) = larger_units.next()
    {
        value /= 1024.0;
        unit = next;
    }
    let rounded = format!("{value:.1}");
    if rounded == "1024.0"
        && let Some(next) = larger_units.next()
    {
        return format!("1 {next}");
    }
    format!("{} {unit}", trim_decimal(rounded))
}

/// The source of a file, a remux named as such.
pub(crate) fn source_label(source: &str, is_remux: bool) -> String {
    let source = source.trim();
    if is_remux || source.eq_ignore_ascii_case("remux") {
        "Remux".to_string()
    } else if source.eq_ignore_ascii_case("webdl") || source.eq_ignore_ascii_case("web-dl") {
        "WEB-DL".to_string()
    } else {
        source.to_string()
    }
}

/// Dynamic range without SDR, Dolby Vision whatever its base layer.
pub(crate) fn dynamic_range_label(dynamic_range: &str) -> &str {
    match dynamic_range.trim() {
        "SDR" => "",
        value if value == "DV" || value.starts_with("DV ") => "Dolby Vision",
        value => value,
    }
}

pub(crate) fn video_codec_label(video_codec: &str) -> &str {
    match video_codec.trim() {
        "H.264" => "x264",
        "H.265" => "x265",
        other => other,
    }
}

/// `LEG`: every track has a proven language and none is Portuguese, unless
/// repeated language tags conflict with a dual or multi marker. An
/// episode with other audio counts tracks: two are `Dual`, more (or two
/// Portuguese dubs) `MULTi`, whether or not each states its language. A film
/// is `Dual` with Portuguese beside any other track. Where the tracks leave
/// Portuguese open, a film keeps the marker its name carries.
/// `names` starts with the current filename, followed by recorded release names.
pub(crate) fn audio_label<'a>(
    audio: &crate::audio_requirements::ResolvedFileAudio,
    stream_count: usize,
    names: impl IntoIterator<Item = &'a crate::ParsedReleaseMetadata>,
    title: &str,
    chosen_name: Option<&str>,
    episodic: bool,
) -> RenameAudio {
    let has_portuguese = audio.languages.iter().any(|code| code == "por");
    // A file analyzed before track details were kept only lists languages.
    let tracks = if audio.track_count == 0 && has_portuguese {
        audio.languages.len()
    } else {
        audio.track_count
    };
    let main_tracks = if audio.track_count == 0 {
        stream_count
    } else {
        audio.track_count
    };
    if !audio.languages.is_empty() && !has_portuguese && !audio.has_unproven_tracks {
        if audio.track_count > 1 && audio.languages.len() == 1 {
            // Only the current name can override repeated language tags.
            return names
                .into_iter()
                .next()
                .and_then(|parsed| {
                    named_audio_label(
                        &parsed.raw_title,
                        title,
                        chosen_name,
                        &[RenameAudio::Dual, RenameAudio::Multi],
                    )
                })
                .unwrap_or(RenameAudio::Leg);
        }
        RenameAudio::Leg
    } else if episodic && tracks > 1 {
        if tracks > 2 || audio.portuguese_tracks > 1 {
            RenameAudio::Multi
        } else {
            RenameAudio::Dual
        }
    } else if has_portuguese {
        if tracks > audio.portuguese_tracks.max(1) {
            RenameAudio::Dual
        } else {
            RenameAudio::PortugueseAudio
        }
    } else {
        let labels: &[RenameAudio] = if main_tracks == 1 {
            &[RenameAudio::Leg]
        } else {
            &[RenameAudio::Dual, RenameAudio::Leg]
        };
        names
            .into_iter()
            .find_map(|parsed| named_audio_label(&parsed.raw_title, title, chosen_name, labels))
            .unwrap_or(RenameAudio::Unproven)
    }
}

fn named_audio_label(
    name: &str,
    title: &str,
    chosen_name: Option<&str>,
    labels: &[RenameAudio],
) -> Option<RenameAudio> {
    let count = |text: &str, marker: &str| {
        text.split(|ch: char| !ch.is_alphanumeric())
            .filter(|word| word.eq_ignore_ascii_case(marker))
            .count()
    };
    let mut words = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .peekable();
    while let Some(word) = words.next() {
        let label = match word.to_lowercase().as_str() {
            "dual" | "dualaudio" | "dualáudio" => RenameAudio::Dual,
            "multi"
                if words.peek().is_some_and(|next| {
                    matches!(
                        next.to_ascii_lowercase().as_str(),
                        "sub" | "subs" | "subtitle" | "subtitles" | "subbed"
                    )
                }) =>
            {
                continue;
            }
            "multi" | "multiaudio" => RenameAudio::Multi,
            "leg" | "legendado" => RenameAudio::Leg,
            _ => continue,
        };
        // A film may be called "Dual": the title's own words are no marker.
        if labels.contains(&label)
            && count(name, word)
                > count(title, word).max(chosen_name.map_or(0, |name| count(name, word)))
        {
            return Some(label);
        }
    }
    None
}

/// The short name of a service, one the release parser reads back as the same
/// service.
pub(crate) fn streaming_service_label(service: StreamingService) -> &'static str {
    use StreamingService as S;
    match service {
        S::Amazon => "AMZN",
        S::Netflix => "NF",
        S::AppleTvPlus => "ATVP",
        S::DisneyPlus => "DSNP",
        S::HboMax => "HMAX",
        S::ParamountPlus => "PMTP",
        S::Peacock => "PCOK",
        S::Hulu => "HULU",
        S::Crunchyroll => "CR",
        S::Funimation => "FUNI",
        S::Hidive => "HIDIVE",
        S::Stan => "STAN",
        S::Itunes => "iTunes",
        S::Bilibili => "BILI",
        S::Hotstar => "HOTSTAR",
        S::BbcIplayer => "BBC",
        S::Youtube => "YOUTUBE",
        S::Abema => "ABEMA",
        S::AbcIview => "AUBC",
        S::Adn => "ADN",
        S::Atv => "ATV",
        S::Bcore => "BCORE",
        S::BGlobal => "BGLOBAL",
        S::CanalPlus => "CNLP",
        S::CbcGem => "CBC",
        S::Channel4 => "4OD",
        S::CoupangPlay => "CPNG",
        S::Crave => "CRAV",
        S::DcUniverse => "DCU",
        S::DiscoveryPlus => "DSCP",
        S::DisneyPlusHotstar => "DSNPHS",
        S::DmmTv => "DMM",
        S::Fod => "FOD",
        S::FridayVideo => "FRIDAY",
        S::HamiVideo => "HAMI",
        S::Iqiyi => "IQIY",
        S::Itvx => "ITVX",
        S::Kktv => "KKTV",
        S::Kocowa => "KCW",
        S::LineTv => "LINETV",
        S::My5 => "MY5",
        S::MyTvSuper => "MYTVSUPER",
        S::Nlziet => "NLZ",
        S::Now => "NOW",
        S::OvidTv => "OVID",
        S::PatheThuis => "PATHE",
        S::Play => "PLAY",
        S::Quibi => "QIBI",
        S::RokuChannel => "ROKU",
        S::Salto => "SALTO",
        S::Showtime => "SHO",
        S::StarPlus => "STRP",
        S::Syfy => "SYFY",
        S::Tver => "TVER",
        S::Tving => "TVING",
        S::Videoland => "VDL",
        S::Viki => "VIKI",
        S::Viu => "VIU",
        S::Vrv => "VRV",
        S::Wakanim => "WKN",
        S::Wavve => "WAVVE",
        S::WeTv => "WETV",
        S::Youku => "YOUKU",
        S::YoutubePremium => "RED",
    }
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
