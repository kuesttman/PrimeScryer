//! Builds the title portion of a download name from stored offer metadata.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::Path;

use super::domain::{CatalogOffer, has_forbidden_control};
use super::refusal::{self, CatalogRefusal};
use super::secrets::percent_decode;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// A safe title, with the offer's year and episode numbering when present.
/// The transfer supplies the container extension after identifying it.
pub fn offer_output_stem(offer: &CatalogOffer) -> Result<String, CatalogRefusal> {
    output_stem(
        &offer.title_raw,
        &offer.title_normalized,
        offer.year,
        offer.season_number.zip(offer.episode_number),
    )
}

/// Bytes sufficient for the supported container signature checks.
pub const OFFER_CONTAINER_PREFIX_BYTES: usize = 4096;

/// Identifies the container without retaining a name supplied by the server.
/// The returned extension always comes from the application's video allowlist.
pub fn offer_video_extension(
    content_disposition: Option<&str>,
    content_type: Option<&str>,
    prefix: &[u8],
) -> Option<&'static str> {
    content_disposition
        .and_then(disposition_video_extension)
        .or_else(|| content_type.and_then(video_type_extension))
        .or_else(|| signature_video_extension(prefix))
}

fn disposition_video_extension(header: &str) -> Option<&'static str> {
    // The filename is never used as a path. Only its recognized suffix can
    // leave this function.
    header.split(';').skip(1).find_map(|parameter| {
        let (key, name) = parameter.trim().split_once('=')?;
        let name = match key.trim().to_ascii_lowercase().as_str() {
            "filename" => Cow::Borrowed(name.trim().trim_matches('"')),
            "filename*" => {
                let (charset, value) = name.trim().split_once('\'')?;
                if !charset.eq_ignore_ascii_case("utf-8") {
                    return None;
                }
                let (_, value) = value.split_once('\'')?;
                Cow::Owned(percent_decode(value)?)
            }
            _ => return None,
        };
        let path = Path::new(&*name);
        if scryer_domain::is_disc_image(path) {
            return None;
        }
        scryer_domain::canonical_video_extension(path).filter(|extension| *extension != "strm")
    })
}

fn video_type_extension(value: &str) -> Option<&'static str> {
    let mime = value.split(';').next()?.trim().to_ascii_lowercase();
    match mime.as_str() {
        "video/x-matroska" => Some("mkv"),
        "video/webm" => Some("webm"),
        "video/mp4" => Some("mp4"),
        "video/quicktime" => Some("mov"),
        "video/mp2t" => Some("ts"),
        "video/x-msvideo" | "video/avi" => Some("avi"),
        _ => None,
    }
}

fn signature_video_extension(prefix: &[u8]) -> Option<&'static str> {
    let prefix = prefix.get(..prefix.len().min(OFFER_CONTAINER_PREFIX_BYTES))?;
    if prefix.starts_with(b"RIFF") && prefix.get(8..12) == Some(b"AVI ") {
        return Some("avi");
    }
    if prefix.get(4..8) == Some(b"ftyp") {
        return match prefix.get(8..12) {
            Some(b"qt  ") => Some("mov"),
            Some(
                b"isom" | b"iso2" | b"iso4" | b"iso5" | b"iso6" | b"mp41" | b"mp42" | b"avc1"
                | b"M4V " | b"dash" | b"MSNV",
            ) => Some("mp4"),
            _ => None,
        };
    }
    if prefix.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        // The EBML document type element encodes these short strings with
        // a one-byte size. EBML magic alone is shared by other document types.
        if prefix.windows(7).any(|part| part == b"\x42\x82\x84webm") {
            return Some("webm");
        }
        if prefix
            .windows(11)
            .any(|part| part == b"\x42\x82\x88matroska")
        {
            return Some("mkv");
        }
    }
    if [0, 188, 376]
        .into_iter()
        .all(|offset| prefix.get(offset) == Some(&0x47))
        || [4, 196, 388]
            .into_iter()
            .all(|offset| prefix.get(offset) == Some(&0x47))
    {
        return Some("ts");
    }
    None
}

pub(super) fn output_stem(
    title_raw: &str,
    title_normalized: &str,
    year: Option<i64>,
    episode: Option<(i64, i64)>,
) -> Result<String, CatalogRefusal> {
    let invalid = CatalogRefusal::new(refusal::OFFER_FILENAME_INVALID);
    if has_forbidden_control(title_raw)
        || title_raw.starts_with("./")
        || title_raw.starts_with("../")
        || title_raw.starts_with(".\\")
        || title_raw.starts_with("..\\")
    {
        return Err(invalid);
    }
    let mut stem = String::new();
    for ch in title_normalized.nfc() {
        let keep = ch.is_alphanumeric()
            || (!stem.is_empty() && is_combining_mark(ch))
            || matches!(ch, '.' | '-' | '_');
        if keep {
            if stem.len() + ch.len_utf8() > 120 {
                break;
            }
            stem.push(ch);
        } else if !stem.is_empty() && !stem.ends_with(['.', '-', '_']) {
            stem.push('_');
        }
    }
    let mut stem = stem.trim_matches(['.', '-', '_']).to_owned();
    let first_component = stem.split('.').next().unwrap_or_default();
    let device = first_component.to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || device
            .strip_prefix("COM")
            .or_else(|| device.strip_prefix("LPT"))
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']));
    if !stem.chars().any(char::is_alphanumeric) || reserved {
        return Err(invalid);
    }
    if let Some(year) = year {
        let _ = write!(stem, ".{year}");
    }
    if let Some((season, episode)) = episode {
        let _ = write!(stem, ".S{season:02}E{episode:02}");
    }
    Ok(stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_uses_the_offer_title_year_and_episode() {
        assert_eq!(
            output_stem("Example Film (2024)", "example film", Some(2024), None).unwrap(),
            "example_film.2024"
        );
        assert_eq!(
            output_stem("Example Show S02E03", "example show", None, Some((2, 3))).unwrap(),
            "example_show.S02E03"
        );
    }

    #[test]
    fn normalizes_punctuation_and_preserves_unicode_letters() {
        for (raw, normalized, expected) in [
            (
                "Missão: Impossível (1996)",
                "missa\u{303}o: impossível",
                "missão_impossível.1996",
            ),
            ("Face/Off", "face/off", "face_off.1996"),
            ("Face\\Off", "face\\off", "face_off.1996"),
            ("Фильм", "фильм", "фильм.1996"),
            ("映画", "映画", "映画.1996"),
            ("映画", "映\u{202e}画", "映_画.1996"),
        ] {
            assert_eq!(
                output_stem(raw, normalized, Some(1996), None).unwrap(),
                expected
            );
        }
        let long = "映".repeat(100);
        assert_eq!(
            output_stem(&long, &long, Some(1996), None).unwrap().len(),
            125
        );
    }

    #[test]
    fn rejects_dangerous_and_empty_names_before_using_episode_numbers() {
        for (raw, normalized) in [
            ("../Escape", "escape"),
            ("CON", "con"),
            (".", "."),
            ("", ""),
        ] {
            assert_eq!(
                output_stem(raw, normalized, Some(2024), Some((1, 1)))
                    .unwrap_err()
                    .reason(),
                refusal::OFFER_FILENAME_INVALID
            );
        }
    }

    #[test]
    fn detects_only_a_video_extension_from_headers_or_a_bounded_signature() {
        assert_eq!(
            offer_video_extension(
                Some("attachment; filename=\"secret-name.mkv\""),
                Some("application/octet-stream"),
                b"",
            ),
            Some("mkv")
        );
        assert_eq!(
            offer_video_extension(None, Some("Video/WebM"), b""),
            Some("webm")
        );
        for (prefix, expected) in [
            (b"RIFF\0\0\0\0AVI ".as_slice(), "avi"),
            (b"\0\0\0\x18ftypisom".as_slice(), "mp4"),
            (b"\0\0\0\x18ftypiso4".as_slice(), "mp4"),
            (b"\0\0\0\x18ftypdash".as_slice(), "mp4"),
            (b"\0\0\0\x18ftypMSNV".as_slice(), "mp4"),
            (b"\0\0\0\x18ftypqt  ".as_slice(), "mov"),
            (b"\x1a\x45\xdf\xa3\x42\x82\x84webm".as_slice(), "webm"),
            (b"\x1a\x45\xdf\xa3\x42\x82\x88matroska".as_slice(), "mkv"),
        ] {
            assert_eq!(
                offer_video_extension(None, Some("application/octet-stream"), prefix),
                Some(expected)
            );
        }
        let mut ts = [0; 377];
        for index in [0, 188, 376] {
            ts[index] = 0x47;
        }
        assert_eq!(offer_video_extension(None, None, &ts), Some("ts"));
        assert_eq!(
            offer_video_extension(
                Some("attachment; filename=video.iso"),
                None,
                b"\0\0\0\x18ftypavif"
            ),
            None
        );
    }
}
