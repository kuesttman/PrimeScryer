//! Pure pieces of the file naming templates: block groups, the values of the
//! media label tokens, and how a media server cuts version labels.

use crate::release_parser::StreamingService;

/// Marks a block that had no value, until the whole name is rendered.
pub(crate) const EMPTY_BLOCK: char = '\u{E002}';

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
            if is_name(ch) || "{}[]()".contains(*ch) {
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
) -> String {
    let _ = (block, spaced, value);
    String::new()
}

/// Remove the empty blocks with the space each would leave behind, and the
/// ` -` that only introduced them.
pub(crate) fn strip_empty_blocks(rendered: &str) -> String {
    rendered.to_string()
}

/// Whether Jellyfin would cut the version labels of files named `stems` in the
/// middle of a bracketed block: it drops their common start, stepping back to
/// the last `-`, `_` or `.` that is not a decimal point.
pub(crate) fn version_label_cut_inside_block(stems: &[&str]) -> bool {
    let _ = stems;
    false
}

/// `4K` for 2160p, otherwise the quality as it is.
pub(crate) fn quality_label(quality: &str) -> &str {
    match quality.trim() {
        "2160p" => "4K",
        other => other,
    }
}

/// Whether `name` carries `4K` as the first fact of a block that also gives a
/// bitrate, as in `[4K, 21 Mbps]`. The release parser only reads a lone `[4K]`.
pub(crate) fn names_4k_beside_bitrate(name: &str) -> bool {
    let _ = name;
    false
}

/// One decimal below 10 Mbps, whole from there up, kbps below 1 Mbps.
pub(crate) fn bitrate_label(kbps: u64) -> String {
    let _ = kbps;
    String::new()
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

/// `Dual` is Portuguese beside another language, `LEG` no Portuguese audio,
/// `MULTi` two Portuguese tracks in an episode. `languages` come from the
/// file; without them only `Dual` can be told, from `named_languages`.
pub(crate) fn audio_label(
    languages: &[String],
    portuguese_tracks: usize,
    named_languages: &[String],
    episodic: bool,
) -> &'static str {
    let _ = (languages, portuguese_tracks, named_languages, episodic);
    ""
}

pub(crate) fn is_portuguese(code: &str) -> bool {
    ["por", "pob", "pt", "pt-br"]
        .iter()
        .any(|known| code.eq_ignore_ascii_case(known))
}

/// The short name of a service, one the release parser reads back as the same
/// service.
pub(crate) fn streaming_service_label(service: StreamingService) -> &'static str {
    let _ = service;
    ""
}

/// `S01E05`, or `S01E02-E03` for a file spanning episodes. Empty without both
/// numbers.
pub(crate) fn episode_code(season: &str, episode: &str) -> String {
    let _ = (season, episode);
    String::new()
}
