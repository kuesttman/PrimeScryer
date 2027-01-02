use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

use crate::{ParsedReleaseMetadata, normalize_detected_audio_language_code};

const DEFAULT_NON_ANIME_AUDIO_LANGUAGE: &str = "eng";
const DEFAULT_ANIME_AUDIO_LANGUAGE: &str = "jpn";
pub(crate) const ORIGINAL_AUDIO_LANGUAGE_REQUIREMENT: &str = "original";
pub(crate) const PORTUGUESE_AUDIO_LANGUAGE: &str = "por";
/// Scoring-log code of a release whose Portuguese audio is only probable; see
/// [`probable_audio_language`].
pub(crate) const AUDIO_LANGUAGE_PROBABLE_CODE: &str = "audio_language_probable";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TitleAudioLanguageContext {
    pub original_language: Option<String>,
    pub original_country: Option<String>,
    pub inferred_original_audio_language: String,
    pub is_anime: bool,
}

pub(crate) fn normalize_required_audio_languages(
    languages: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut normalized = Vec::new();
    for language in languages {
        if let Some(code) = normalize_detected_audio_language_code(&language)
            && !normalized.contains(&code)
        {
            normalized.push(code);
        }
    }
    normalized
}

/// Normalize configured audio requirements without confusing the dynamic
/// `original` selector with an observed language code.
pub(crate) fn normalize_required_audio_requirements(
    requirements: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut normalized = Vec::new();
    for requirement in requirements {
        let value = if requirement
            .trim()
            .eq_ignore_ascii_case(ORIGINAL_AUDIO_LANGUAGE_REQUIREMENT)
        {
            Some(ORIGINAL_AUDIO_LANGUAGE_REQUIREMENT.to_string())
        } else {
            normalize_detected_audio_language_code(&requirement)
        };
        if let Some(value) = value
            && !normalized.contains(&value)
        {
            normalized.push(value);
        }
    }
    normalized
}

/// Expand configured requirements into concrete per-title language codes.
/// Multiple requirements retain their existing AND semantics.
pub(crate) fn resolve_required_audio_requirements(
    requirements: &[String],
    title_context: &TitleAudioLanguageContext,
) -> Vec<String> {
    let resolved = requirements.iter().filter_map(|requirement| {
        if requirement.eq_ignore_ascii_case(ORIGINAL_AUDIO_LANGUAGE_REQUIREMENT) {
            Some(title_context.inferred_original_audio_language.clone())
        } else {
            normalize_detected_audio_language_code(requirement)
        }
    });
    normalize_required_audio_languages(resolved)
}

pub(crate) fn normalize_title_country_code(country: &str) -> Option<String> {
    let normalized = country
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_uppercase();
    if normalized.is_empty() {
        return None;
    }

    let country = match normalized.as_str() {
        "AR" | "ARG" | "ARGENTINA" => "AR",
        "AU" | "AUS" | "AUSTRALIA" => "AU",
        "BE" | "BEL" | "BELGIUM" => "BE",
        "BR" | "BRA" | "BRAZIL" => "BR",
        "CA" | "CAN" | "CANADA" => "CA",
        "CH" | "CHE" | "SWITZERLAND" => "CH",
        "CN" | "CHN" | "CHINA" => "CN",
        "DE" | "DEU" | "GERMANY" => "DE",
        "DK" | "DNK" | "DENMARK" => "DK",
        "ES" | "ESP" | "SPAIN" => "ES",
        "FI" | "FIN" | "FINLAND" => "FI",
        "FR" | "FRA" | "FRANCE" => "FR",
        "GB" | "GBR" | "UK" | "UNITEDKINGDOM" | "GREATBRITAIN" => "GB",
        "HK" | "HKG" | "HONGKONG" => "HK",
        "IE" | "IRL" | "IRELAND" => "IE",
        "IN" | "IND" | "INDIA" => "IN",
        "IT" | "ITA" | "ITALY" => "IT",
        "JP" | "JPN" | "JAPAN" => "JP",
        "KR" | "KOR" | "SOUTHKOREA" => "KR",
        "MX" | "MEX" | "MEXICO" => "MX",
        "NL" | "NLD" | "NETHERLANDS" => "NL",
        "NO" | "NOR" | "NORWAY" => "NO",
        "NZ" | "NZL" | "NEWZEALAND" => "NZ",
        "PH" | "PHL" | "PHILIPPINES" => "PH",
        "PL" | "POL" | "POLAND" => "PL",
        "PT" | "PRT" | "PORTUGAL" => "PT",
        "RU" | "RUS" | "RUSSIA" => "RU",
        "SE" | "SWE" | "SWEDEN" => "SE",
        "TH" | "THA" | "THAILAND" => "TH",
        "TR" | "TUR" | "TURKEY" => "TR",
        "TW" | "TWN" | "TAIWAN" => "TW",
        "US" | "USA" | "UNITEDSTATES" | "UNITEDSTATESOFAMERICA" => "US",
        _ => return None,
    };

    Some(country.to_string())
}

fn inferred_audio_language_for_country(country: &str) -> Option<&'static str> {
    match country {
        "AR" | "ES" | "MX" => Some("spa"),
        "AU" | "GB" | "IE" | "NZ" | "US" => Some("eng"),
        "BR" | "PT" => Some("por"),
        "CN" | "HK" | "TW" => Some("zho"),
        "DE" => Some("deu"),
        "DK" => Some("dan"),
        "FI" => Some("fin"),
        "FR" => Some("fra"),
        "IT" => Some("ita"),
        "JP" => Some("jpn"),
        "KR" => Some("kor"),
        "NL" => Some("nld"),
        "NO" => Some("nor"),
        "PL" => Some("pol"),
        "RU" => Some("rus"),
        "SE" => Some("swe"),
        "TH" => Some("tha"),
        "TR" => Some("tur"),
        _ => None,
    }
}

fn is_anime_context(category: Option<&str>, title_tags: &[String]) -> bool {
    category.is_some_and(|value| value.eq_ignore_ascii_case("anime"))
        || title_tags.iter().any(|tag| tag_marks_anime(tag))
}

/// Whether a title tag marks the title as anime. Matches the bare `anime` tag
/// as well as namespaced variants such as `anime-hd`. The search facet (and the
/// `category` hint derived from it) collapses anime movies and series-movie
/// links to `movie`, so tag-based detection is the fallback signal when the
/// category alone no longer carries the anime origin.
pub(crate) fn tag_marks_anime(tag: &str) -> bool {
    let tag = tag.trim();
    tag.eq_ignore_ascii_case("anime")
        || tag
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("anime-"))
}

pub(crate) fn title_audio_language_context(
    title_language: Option<&str>,
    title_country: Option<&str>,
    category: Option<&str>,
    title_tags: &[String],
) -> TitleAudioLanguageContext {
    let original_language = title_language.and_then(normalize_detected_audio_language_code);
    let original_country = title_country.and_then(normalize_title_country_code);
    let is_anime = is_anime_context(category, title_tags);
    let inferred_original_audio_language = original_language
        .clone()
        .or_else(|| {
            original_country
                .as_deref()
                .and_then(inferred_audio_language_for_country)
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            if is_anime {
                DEFAULT_ANIME_AUDIO_LANGUAGE.to_string()
            } else {
                DEFAULT_NON_ANIME_AUDIO_LANGUAGE.to_string()
            }
        });

    TitleAudioLanguageContext {
        original_language,
        original_country,
        inferred_original_audio_language,
        is_anime,
    }
}

/// A title's original language as a normalized code: the stated language,
/// else the language its origin country implies. Unlike
/// [`title_audio_language_context`] it never falls back to a default, so
/// `None` means neither the language nor the country says.
pub(crate) fn known_original_language(
    title_language: Option<&str>,
    title_country: Option<&str>,
) -> Option<String> {
    title_language
        .and_then(crate::normalize_known_audio_language_code)
        .or_else(|| {
            title_country
                .and_then(normalize_title_country_code)
                .as_deref()
                .and_then(inferred_audio_language_for_country)
                .map(str::to_string)
        })
}

fn push_language(normalized: &mut Vec<String>, language: &str) {
    if !normalized.iter().any(|existing| existing == language) {
        normalized.push(language.to_string());
    }
}

/// The audio languages the indexer itself listed, normalized.
fn indexer_audio_languages(indexer_languages: Option<&[String]>) -> Vec<String> {
    normalize_required_audio_languages(indexer_languages.into_iter().flatten().cloned())
}

/// Whether the indexer listed `language` among the release's audio tracks.
pub(crate) fn indexer_reports_audio_language(
    indexer_languages: Option<&[String]>,
    language: &str,
) -> bool {
    indexer_audio_languages(indexer_languages)
        .iter()
        .any(|reported| reported == language)
}

/// A dual or multi-audio marker on a name that says no audio language.
fn has_unnamed_audio_marker(parsed: &ParsedReleaseMetadata) -> bool {
    (parsed.is_dual_audio || parsed.is_multi_audio)
        && normalize_required_audio_languages(parsed.languages_audio.iter().cloned()).is_empty()
}

/// Words only a Portuguese-speaking uploader writes beside the marker. The
/// parser already reads the ones that name the track (`Dublado`, `PT-BR`).
/// Tokens are stored without accents, so the accent that tells Portuguese
/// `Áudio` from `audio` in every other language is read off the raw name.
fn has_portuguese_wording(parsed: &ParsedReleaseMetadata) -> bool {
    parsed
        .normalized_tokens
        .iter()
        .any(|token| matches!(token.as_str(), "LEGENDADO" | "LEGENDADA"))
        || parsed
            .raw_title
            .as_str()
            .nfc()
            .collect::<String>()
            .to_lowercase()
            .contains("áudio")
}

/// The dub an unnamed `DUAL` or `MULTi` marker may stand for.
///
/// Brazilian groups write the bare marker for Portuguese beside the original
/// audio, but others use it for other pairs. The language is therefore never
/// added to what the release claims: it only keeps the release from being
/// refused for lacking Portuguese, and ranks it between one that names
/// Portuguese and one that does not carry it. The file's tracks settle it after
/// the download.
///
/// `None` when something else already answers: the name or the indexer lists
/// the languages, the wording is Portuguese, or the title's original language
/// is Portuguese, which the marker claims by itself.
pub(crate) fn probable_audio_language(
    parsed: &ParsedReleaseMetadata,
    indexer_languages: Option<&[String]>,
    title_language_context: Option<&TitleAudioLanguageContext>,
) -> Option<&'static str> {
    (has_unnamed_audio_marker(parsed)
        && indexer_audio_languages(indexer_languages).is_empty()
        && !has_portuguese_wording(parsed)
        && title_language_context.is_none_or(|context| {
            context.inferred_original_audio_language != PORTUGUESE_AUDIO_LANGUAGE
        }))
    .then_some(PORTUGUESE_AUDIO_LANGUAGE)
}

pub(crate) fn release_audio_language_hints_for_title(
    parsed: &ParsedReleaseMetadata,
    indexer_languages: Option<&[String]>,
    title_language_context: Option<&TitleAudioLanguageContext>,
    infer_unlabeled_audio: bool,
) -> Vec<String> {
    let mut normalized = normalize_required_audio_languages(parsed.languages_audio.clone());

    if let Some(indexer_languages) = indexer_languages {
        for language in indexer_languages {
            if let Some(code) = normalize_detected_audio_language_code(language)
                && !normalized.contains(&code)
            {
                normalized.push(code);
            }
        }
    }

    if parsed.is_dual_audio && normalized.is_empty() {
        // A "dual audio" release ships two audio tracks: English plus the
        // title's original-language audio. Use the title's inferred original
        // language for the second track (which defaults to Japanese for anime),
        // and fall back to the canonical anime pairing when we have no context.
        // This applies to non-anime titles too, so an unlabeled dual-audio
        // release is not falsely treated as having zero audio languages.
        push_language(&mut normalized, "eng");
        let original_language = title_language_context
            .map(|context| context.inferred_original_audio_language.as_str())
            .unwrap_or(DEFAULT_ANIME_AUDIO_LANGUAGE);
        push_language(&mut normalized, original_language);
    }

    let indexer_reported_audio = indexer_languages.is_some_and(|languages| {
        languages
            .iter()
            .any(|language| normalize_detected_audio_language_code(language).is_some())
    });
    if parsed.is_multi_audio && !parsed.is_dual_audio && !indexer_reported_audio {
        // A multi-audio release keeps the original-language track next to
        // its dubs. French and German groups use the marker for their own
        // dub plus the original and name that dub, so a named language is
        // taken at its word and English is not added. A release that names
        // no language at all is the streaming-service kind, which carries
        // the English dub among its tracks.
        // An indexer that lists the audio tracks is the better witness, so
        // the marker only fills in when it reported none.
        if normalized.is_empty() {
            push_language(&mut normalized, "eng");
        }
        if let Some(context) = title_language_context {
            push_language(&mut normalized, &context.inferred_original_audio_language);
        }
    }

    if normalized.is_empty()
        && !parsed.is_dual_audio
        && infer_unlabeled_audio
        && let Some(context) = title_language_context
    {
        push_language(&mut normalized, &context.inferred_original_audio_language);
    }

    if has_unnamed_audio_marker(parsed) && has_portuguese_wording(parsed) {
        push_language(&mut normalized, PORTUGUESE_AUDIO_LANGUAGE);
    }

    normalized
}

pub(crate) fn missing_required_audio_languages<'a>(
    required: &'a [String],
    actual: &'a [String],
) -> Vec<String> {
    let actual_languages: Vec<String> = normalize_required_audio_languages(actual.iter().cloned());

    let mut missing = Vec::new();
    for required_language in required {
        let Some(normalized) = normalize_detected_audio_language_code(required_language) else {
            continue;
        };
        if !actual_languages
            .iter()
            .any(|actual_language| actual_language == &normalized)
        {
            missing.push(normalized);
        }
    }

    missing
}

pub(crate) fn required_audio_languages_match(required: &[String], actual: &[String]) -> bool {
    missing_required_audio_languages(required, actual).is_empty()
}

/// Track names can use common ISO codes, full language names, or scene aliases.
/// Bare two-letter words are ambiguous. Only accept the Brazilian release
/// marker BR when bracketed, since it otherwise names a country.
pub(crate) fn resolve_audio_languages_from_track_title(title: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut remaining = title;
    let mut previous_delimiter = None;
    while !remaining.is_empty() {
        let end = remaining
            .find(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
            .unwrap_or(remaining.len());
        let (token, suffix) = remaining.split_at(end);
        let delimiter = suffix.chars().next();
        let length = token.chars().count();
        if token.eq_ignore_ascii_case("br")
            && previous_delimiter == Some('[')
            && delimiter == Some(']')
        {
            push_language(&mut found, "por");
        } else if length >= 3
            && let Some(code) = crate::normalize_known_audio_language_code(token)
            && (length > 3 || common_audio_language(&code))
        {
            push_language(&mut found, &code);
        }
        previous_delimiter = delimiter;
        remaining = &suffix[delimiter.map_or(0, char::len_utf8)..];
    }
    found
}

/// Use the metadata picker plus languages frequently distributed as
/// original or dubbed cinema/TV audio. Other ISO tags need corroboration
/// from the title's original language to be conclusive.
fn common_audio_language(code: &str) -> bool {
    crate::media::language::METADATA_LANGUAGE_CODES.contains(&code)
        || matches!(
            code,
            "ara"
                | "ben"
                | "bul"
                | "cat"
                | "cmn"
                | "fas"
                | "fil"
                | "heb"
                | "hin"
                | "hrv"
                | "ind"
                | "mal"
                | "msa"
                | "slk"
                | "tam"
                | "tel"
                | "tgl"
                | "tha"
                | "urd"
                | "vie"
                | "yue"
        )
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolvedAudioTrack {
    Tagged(String),
    Named(Vec<String>),
    /// A valid but uncommon tag that the title's original language does not corroborate.
    DoubtfulTag(String),
    Unspecified,
}

impl ResolvedAudioTrack {
    pub(crate) fn proven_languages(&self) -> &[String] {
        match self {
            Self::Tagged(code) => std::slice::from_ref(code),
            Self::Named(codes) => codes,
            Self::DoubtfulTag(_) | Self::Unspecified => &[],
        }
    }

    /// The pair exposed by the audio stream API: tag and name inference.
    pub fn into_language_fields(self) -> (Option<String>, Option<String>) {
        match self {
            Self::Tagged(code) | Self::DoubtfulTag(code) => (Some(code), None),
            Self::Named(codes) => (None, codes.into_iter().next()),
            Self::Unspecified => (None, None),
        }
    }
}

pub fn resolve_audio_track(
    language: Option<&str>,
    name: Option<&str>,
    original_language: Option<&str>,
) -> ResolvedAudioTrack {
    let tag = language.and_then(crate::normalize_known_audio_language_code);
    if let Some(code) = tag.as_deref()
        && (common_audio_language(code) || Some(code) == original_language)
    {
        return ResolvedAudioTrack::Tagged(code.to_string());
    }
    let languages = name.map_or_default(resolve_audio_languages_from_track_title);
    if !languages.is_empty() {
        ResolvedAudioTrack::Named(languages)
    } else if let Some(code) = tag {
        ResolvedAudioTrack::DoubtfulTag(code)
    } else {
        ResolvedAudioTrack::Unspecified
    }
}

pub fn inferred_audio_track_language(language: Option<&str>, name: Option<&str>) -> Option<String> {
    resolve_audio_track(language, name, None)
        .into_language_fields()
        .1
}

pub(crate) fn resolved_track_language(
    stream: &crate::AudioStreamDetail,
    original_language: Option<&str>,
) -> ResolvedAudioTrack {
    resolve_audio_track(
        stream.language.as_deref(),
        stream.name.as_deref(),
        original_language,
    )
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedFileAudio {
    pub languages: Vec<String>,
    pub track_count: usize,
    pub portuguese_tracks: usize,
    pub has_unproven_tracks: bool,
    /// The stored summary is nonempty and every listed code is known.
    pub has_valid_legacy_language_list: bool,
}

/// Read existing analysis. Stream detail preserves both track order and
/// uncertainty. The old distinct-language summary can rank preferences,
/// but lacks the track coverage needed to prove absence.
pub(crate) fn resolve_file_audio(
    streams: &[crate::AudioStreamDetail],
    details: &scryer_media_types::AnalysisDetails,
    legacy_languages: &[String],
    original_language: Option<&str>,
) -> ResolvedFileAudio {
    let mut audio = ResolvedFileAudio::default();
    for stream in crate::media::release_labels::main_audio_streams(streams, details) {
        audio.track_count += 1;
        let track = resolved_track_language(stream, original_language);
        let languages = track.proven_languages();
        if languages.is_empty() {
            audio.has_unproven_tracks = true;
        }
        if languages.iter().any(|code| code == "por") {
            audio.portuguese_tracks += 1;
        }
        for code in languages {
            push_language(&mut audio.languages, code);
        }
    }
    if audio.track_count == 0 {
        audio.has_unproven_tracks = true;
        if streams.is_empty() {
            audio.has_valid_legacy_language_list = !legacy_languages.is_empty();
            for tag in legacy_languages {
                if let Some(code) = crate::normalize_known_audio_language_code(tag) {
                    push_language(&mut audio.languages, &code);
                } else {
                    audio.has_valid_legacy_language_list = false;
                }
            }
        }
    }
    audio
}

/// Language list for file projections that lack title context.
pub fn observed_file_audio_languages(
    streams: &[crate::AudioStreamDetail],
    details: &scryer_media_types::AnalysisDetails,
    legacy_languages: &[String],
) -> Vec<String> {
    resolve_file_audio(streams, details, legacy_languages, None).languages
}

/// Verdict for the post-download required-audio-language gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RequiredAudioVerdict {
    /// Every required language is present.
    Satisfied,
    /// Required language(s) are provably absent: every audio track's language is
    /// known (via tag or track name) and none supply them.
    Missing(Vec<String>),
    /// Required language(s) can be neither confirmed present nor proven absent,
    /// because one or more audio tracks carry no usable language signal.
    Indeterminate(Vec<String>),
}

/// Classify whether a probed file satisfies the required audio languages.
///
/// An unverified track leaves any unmatched requirement indeterminate.
pub(crate) fn classify_required_audio(
    required: &[String],
    audio_streams: &[crate::AudioStreamDetail],
    original_language: Option<&str>,
) -> RequiredAudioVerdict {
    let required: Vec<String> = normalize_required_audio_languages(required.iter().cloned());
    let mut resolved = Vec::new();
    let mut has_unresolved_track = audio_streams.is_empty();
    for stream in audio_streams {
        let track = resolved_track_language(stream, original_language);
        let languages = track.proven_languages();
        has_unresolved_track |= languages.is_empty();
        for code in languages {
            push_language(&mut resolved, code);
        }
    }

    let missing: Vec<String> = required
        .into_iter()
        .filter(|lang| !resolved.contains(lang))
        .collect();

    if missing.is_empty() {
        RequiredAudioVerdict::Satisfied
    } else if has_unresolved_track {
        RequiredAudioVerdict::Indeterminate(missing)
    } else {
        RequiredAudioVerdict::Missing(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RequiredAudioVerdict, classify_required_audio, missing_required_audio_languages,
        normalize_required_audio_languages, normalize_required_audio_requirements,
        normalize_title_country_code, probable_audio_language,
        release_audio_language_hints_for_title, required_audio_languages_match,
        resolve_audio_languages_from_track_title, resolve_required_audio_requirements,
        title_audio_language_context,
    };
    use crate::AudioStreamDetail;
    use crate::normalize_detected_audio_language_code;
    use crate::release_parser::parse_release_metadata;

    fn audio_stream(language: Option<&str>, name: Option<&str>) -> AudioStreamDetail {
        AudioStreamDetail {
            codec: None,
            profile: None,
            channels: None,
            language: language.map(str::to_string),
            name: name.map(str::to_string),
            bitrate_kbps: None,
        }
    }

    #[test]
    fn inferred_track_language_only_applies_to_untagged_tracks() {
        use super::inferred_audio_track_language;

        assert_eq!(
            inferred_audio_track_language(None, Some("English / DTS-HD MA / 7.1")).as_deref(),
            Some("eng")
        );
        assert_eq!(
            inferred_audio_track_language(Some("und"), Some("Japanese")).as_deref(),
            Some("jpn")
        );
        assert_eq!(
            inferred_audio_track_language(Some("jpn"), Some("English")),
            None
        );
        assert_eq!(
            inferred_audio_track_language(None, Some("Surround 5.1")),
            None
        );
        assert_eq!(inferred_audio_track_language(None, None), None);
    }

    #[test]
    fn dual_audio_without_explicit_languages_implies_english_and_japanese() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, None, Some("anime"), &[]);
        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string(), "jpn".to_string()]
        );
    }

    #[test]
    fn explicit_languages_prevent_dual_audio_fallback() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO ENG 1080p");
        let context = title_audio_language_context(None, None, Some("anime"), &[]);
        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string()]
        );
    }

    #[test]
    fn multi_audio_adds_the_original_language_and_english_only_when_no_language_is_named() {
        let anime = title_audio_language_context(None, None, Some("anime"), &[]);

        // A French group's multi release: French dub plus the original.
        let parsed = parse_release_metadata(
            "Example Title S01E08 MULTi 1080p WEB x265 E-AC-3 -GRP (VF, FRENCH, VOSTFR, Multi-Subs, Multi-Audio)",
        );
        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&anime), false),
            vec!["fra".to_string(), "jpn".to_string()]
        );

        // A German group's multi release naming only its dub.
        let parsed = parse_release_metadata(
            "[Enc] Example Title - S01 (BD 720p x264 DTS 5.1) (Multi-Audio) (German/Deutsch)",
        );
        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&anime), false),
            vec!["deu".to_string(), "jpn".to_string()]
        );

        // No language named: English next to the original. Name structures
        // taken from real anime listings, with the titles swapped.
        for raw in [
            "Example Title S02E02 1080p CR WEB-DL MULTi AAC2.0 H.264-GRP (Multi-Audio, Multi-Subs)",
            "[Enc] Example Title S01E06 1080p AMZN WEB-DL MULTi DDP5.1 H.264 (Example Title, Multi-Audio, Multi-Subs)",
            "[Enc] Example Title (Season 2) [1080p][HEVC x265 10bit][Multi-Audio][Multi-Subs] (Batch)",
            "[Enc] Example Title - S01E06 [WEB.1080p.AV1] | Example Title (Multi-Audio, Multi-Subs) (Weekly)",
        ] {
            let parsed = parse_release_metadata(raw);
            assert_eq!(
                release_audio_language_hints_for_title(&parsed, None, Some(&anime), false),
                vec!["eng".to_string(), "jpn".to_string()],
                "{raw}"
            );
            assert_eq!(
                release_audio_language_hints_for_title(&parsed, None, None, false),
                vec!["eng".to_string()],
                "{raw}"
            );
            // An indexer that lists the tracks is believed over the marker.
            assert_eq!(
                release_audio_language_hints_for_title(
                    &parsed,
                    Some(&["Japanese".to_string(), "German".to_string()]),
                    Some(&anime),
                    false,
                ),
                vec!["jpn".to_string(), "deu".to_string()],
                "{raw}"
            );
        }
    }

    #[test]
    fn an_unnamed_audio_marker_makes_portuguese_probable_and_never_claims_it() {
        let movie = title_audio_language_context(Some("en"), None, Some("movie"), &[]);
        for raw in [
            "Example.Title.2024.1080p.WEB-DL.DUAL.H.264-GRP",
            "Example Title 2024 1080p WEB-DL Dual Audio H.264-GRP",
            "Example.Title.2024.1080p.WEB-DL.MULTi.H.264-GRP",
        ] {
            let parsed = parse_release_metadata(raw);
            assert_eq!(
                probable_audio_language(&parsed, None, Some(&movie)),
                Some("por"),
                "{raw}"
            );
            assert!(
                !release_audio_language_hints_for_title(&parsed, None, Some(&movie), true)
                    .contains(&"por".to_string()),
                "{raw}"
            );
        }
        // No marker, no doubt: the name says nothing that could mean Portuguese.
        let unmarked = parse_release_metadata("Example.Title.2024.1080p.WEB-DL.H.264-GRP");
        assert_eq!(probable_audio_language(&unmarked, None, Some(&movie)), None);
    }

    #[test]
    fn named_or_reported_languages_replace_the_probable_one() {
        let movie = title_audio_language_context(Some("en"), None, Some("movie"), &[]);
        let bare = parse_release_metadata("Example.Title.2024.1080p.WEB-DL.DUAL.H.264-GRP");

        // The name lists other languages: the marker is about those.
        let named = parse_release_metadata("[Group] Example Title DUAL AUDIO ENG 1080p");
        assert_eq!(probable_audio_language(&named, None, Some(&movie)), None);
        // So does the indexer, whichever way it answers.
        for reported in ["Japanese", "Portuguese"] {
            assert_eq!(
                probable_audio_language(&bare, Some(&[reported.to_string()]), Some(&movie)),
                None,
                "{reported}"
            );
        }
        assert!(
            release_audio_language_hints_for_title(
                &bare,
                Some(&["Portuguese".to_string()]),
                Some(&movie),
                true
            )
            .contains(&"por".to_string())
        );
        // An original in Portuguese is already one of the marker's two tracks.
        let brazilian = title_audio_language_context(None, Some("BR"), Some("movie"), &[]);
        assert_eq!(probable_audio_language(&bare, None, Some(&brazilian)), None);
    }

    #[test]
    fn portuguese_wording_beside_the_marker_names_portuguese() {
        let movie = title_audio_language_context(Some("en"), None, Some("movie"), &[]);
        for raw in [
            "Example.Title.2024.1080p.WEB-DL.Dual.Áudio.H.264-GRP",
            "Example.Title.2024.1080p.WEB-DL.Dual.A\u{301}udio.H.264-GRP",
            "Example.Title.2024.1080p.WEB-DL.DUAL.Legendado.H.264-GRP",
            "Example.Title.2024.1080p.WEB-DL.DUAL.Dublado.H.264-GRP",
        ] {
            let parsed = parse_release_metadata(raw);
            assert!(
                release_audio_language_hints_for_title(&parsed, None, Some(&movie), true)
                    .contains(&"por".to_string()),
                "{raw}"
            );
            assert_eq!(
                probable_audio_language(&parsed, None, Some(&movie)),
                None,
                "{raw}"
            );
        }
        // `Legendado` alone is a subtitle word and says nothing about audio.
        let subtitled =
            parse_release_metadata("Example.Title.2024.1080p.WEB-DL.Legendado.H.264-GRP");
        assert!(
            !release_audio_language_hints_for_title(&subtitled, None, Some(&movie), true)
                .contains(&"por".to_string())
        );
    }

    #[test]
    fn indexer_languages_are_merged_with_release_languages() {
        let parsed = parse_release_metadata("[Group] Example Title 1080p");
        let context = title_audio_language_context(None, None, Some("movie"), &[]);
        assert_eq!(
            release_audio_language_hints_for_title(
                &parsed,
                Some(&["English".to_string(), "Japanese".to_string()]),
                Some(&context),
                false,
            ),
            vec!["eng".to_string(), "jpn".to_string()]
        );
    }

    #[test]
    fn required_audio_languages_are_normalized() {
        assert_eq!(
            normalize_required_audio_languages(vec![
                "English".to_string(),
                "eng".to_string(),
                "ja-JP".to_string(),
            ]),
            vec!["eng".to_string(), "jpn".to_string()]
        );
    }

    #[test]
    fn configured_audio_requirements_preserve_original_selector() {
        assert_eq!(
            normalize_required_audio_requirements(vec![
                "Original".to_string(),
                "original".to_string(),
                "English".to_string(),
            ]),
            vec!["original".to_string(), "eng".to_string()]
        );
    }

    #[test]
    fn original_requirement_resolves_and_keeps_and_semantics() {
        let context = title_audio_language_context(Some("jpn"), None, Some("movie"), &[]);
        assert_eq!(
            resolve_required_audio_requirements(
                &["original".to_string(), "eng".to_string()],
                &context,
            ),
            vec!["jpn".to_string(), "eng".to_string()]
        );
    }

    #[test]
    fn original_requirement_deduplicates_matching_concrete_language() {
        let context = title_audio_language_context(Some("eng"), None, Some("movie"), &[]);
        assert_eq!(
            resolve_required_audio_requirements(
                &["original".to_string(), "eng".to_string()],
                &context,
            ),
            vec!["eng".to_string()]
        );
    }

    #[test]
    fn japanese_original_requirement_accepts_unlabeled_original_and_rejects_explicit_english() {
        let context = title_audio_language_context(Some("jpn"), None, Some("anime"), &[]);
        let required = resolve_required_audio_requirements(&["original".to_string()], &context);

        let unlabeled = parse_release_metadata("[Group] Example Title 1080p");
        let unlabeled_audio =
            release_audio_language_hints_for_title(&unlabeled, None, Some(&context), true);
        assert!(required_audio_languages_match(&required, &unlabeled_audio));

        let english = parse_release_metadata("[Group] Example Title ENG 1080p");
        let english_audio =
            release_audio_language_hints_for_title(&english, None, Some(&context), true);
        assert!(!required_audio_languages_match(&required, &english_audio));
    }

    #[test]
    fn japanese_original_and_english_requirement_needs_dual_audio() {
        let context = title_audio_language_context(Some("jpn"), None, Some("anime"), &[]);
        let required = resolve_required_audio_requirements(
            &["original".to_string(), "eng".to_string()],
            &context,
        );

        let dual = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let dual_audio = release_audio_language_hints_for_title(&dual, None, Some(&context), true);
        assert!(required_audio_languages_match(&required, &dual_audio));

        let unlabeled = parse_release_metadata("[Group] Example Title 1080p");
        let unlabeled_audio =
            release_audio_language_hints_for_title(&unlabeled, None, Some(&context), true);
        assert!(!required_audio_languages_match(&required, &unlabeled_audio));
    }

    #[test]
    fn language_aliases_normalize_to_canonical_audio_codes() {
        assert_eq!(
            normalize_detected_audio_language_code("en").as_deref(),
            Some("eng")
        );
        assert_eq!(
            normalize_detected_audio_language_code("English").as_deref(),
            Some("eng")
        );
        assert_eq!(
            normalize_detected_audio_language_code("fre").as_deref(),
            Some("fra")
        );
        assert_eq!(
            normalize_detected_audio_language_code("fr-FR").as_deref(),
            Some("fra")
        );
        assert_eq!(
            normalize_detected_audio_language_code("ja-JP").as_deref(),
            Some("jpn")
        );
        assert_eq!(
            normalize_detected_audio_language_code("Ger").as_deref(),
            Some("deu")
        );
        assert_eq!(normalize_detected_audio_language_code("und"), None);
    }

    #[test]
    fn title_countries_normalize_to_uppercase_alpha2_codes() {
        assert_eq!(normalize_title_country_code(" fr ").as_deref(), Some("FR"));
        assert_eq!(normalize_title_country_code("FRA").as_deref(), Some("FR"));
        assert_eq!(
            normalize_title_country_code("France").as_deref(),
            Some("FR")
        );
        assert_eq!(normalize_title_country_code("jp").as_deref(), Some("JP"));
        assert_eq!(normalize_title_country_code("JPN").as_deref(), Some("JP"));
        assert_eq!(normalize_title_country_code("Japan").as_deref(), Some("JP"));
        assert_eq!(normalize_title_country_code("not-a-country"), None);
    }

    #[test]
    fn title_audio_context_prefers_explicit_language() {
        let context = title_audio_language_context(Some("fre"), Some("Japan"), Some("movie"), &[]);

        assert_eq!(context.original_language.as_deref(), Some("fra"));
        assert_eq!(context.original_country.as_deref(), Some("JP"));
        assert_eq!(context.inferred_original_audio_language, "fra");
        assert!(!context.is_anime);
    }

    #[test]
    fn title_audio_context_uses_high_confidence_country_fallback() {
        let context = title_audio_language_context(None, Some("France"), Some("movie"), &[]);

        assert_eq!(context.original_country.as_deref(), Some("FR"));
        assert_eq!(context.inferred_original_audio_language, "fra");
    }

    #[test]
    fn title_audio_context_defaults_unknown_non_anime_to_english() {
        let context = title_audio_language_context(None, Some("Canada"), Some("movie"), &[]);

        assert_eq!(context.original_country.as_deref(), Some("CA"));
        assert_eq!(context.inferred_original_audio_language, "eng");
    }

    #[test]
    fn title_audio_context_defaults_unknown_anime_to_japanese() {
        let context = title_audio_language_context(None, None, Some("anime"), &[]);

        assert_eq!(context.inferred_original_audio_language, "jpn");
        assert!(context.is_anime);
    }

    #[test]
    fn unlabeled_french_origin_release_infers_french_audio() {
        let parsed = parse_release_metadata("[Group] Example Title 1080p");
        let context = title_audio_language_context(None, Some("France"), Some("movie"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), true),
            vec!["fra".to_string()]
        );
    }

    #[test]
    fn unlabeled_unknown_non_anime_release_infers_english_audio() {
        let parsed = parse_release_metadata("[Group] Example Title 1080p");
        let context = title_audio_language_context(None, None, Some("movie"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), true),
            vec!["eng".to_string()]
        );
    }

    #[test]
    fn unlabeled_release_does_not_infer_audio_when_required_gating_is_disabled() {
        let parsed = parse_release_metadata("[Group] Example Title 1080p");
        let context = title_audio_language_context(None, Some("France"), Some("movie"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            Vec::<String>::new()
        );
    }

    #[test]
    fn anime_dual_audio_uses_english_plus_inferred_original_language() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, Some("South Korea"), Some("anime"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string(), "kor".to_string()]
        );
    }

    #[test]
    fn non_anime_dual_audio_infers_english_plus_origin_language() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, Some("France"), Some("movie"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string(), "fra".to_string()]
        );
    }

    #[test]
    fn non_anime_dual_audio_unknown_origin_implies_english() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, None, Some("movie"), &[]);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string()]
        );
    }

    #[test]
    fn dual_audio_without_title_context_defaults_to_english_and_japanese() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, None, false),
            vec!["eng".to_string(), "jpn".to_string()]
        );
    }

    #[test]
    fn anime_tagged_movie_dual_audio_infers_english_and_japanese() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        // Anime movies / series-movie links collapse to the "movie" search
        // category but carry an anime-* tag; detection must still treat them as
        // anime so dual-audio infers eng+jpn rather than just eng.
        let context =
            title_audio_language_context(None, None, Some("movie"), &["anime-hd".to_string()]);
        assert!(context.is_anime);

        assert_eq!(
            release_audio_language_hints_for_title(&parsed, None, Some(&context), false),
            vec!["eng".to_string(), "jpn".to_string()]
        );
    }

    #[test]
    fn anime_tag_variants_drive_anime_detection() {
        assert!(
            title_audio_language_context(None, None, Some("movie"), &["anime-hd".to_string()])
                .is_anime
        );
        assert!(
            title_audio_language_context(None, None, Some("movie"), &["Anime".to_string()])
                .is_anime
        );
        // Substrings that merely start with "anime" but are not the anime marker
        // must not be misdetected.
        assert!(
            !title_audio_language_context(None, None, Some("movie"), &["animation".to_string()])
                .is_anime
        );
    }

    #[test]
    fn subtitle_language_markers_do_not_satisfy_required_audio() {
        let parsed = parse_release_metadata("[Group] Example Title GER SUBS ENG 1080p");
        let context = title_audio_language_context(None, Some("Germany"), Some("series"), &[]);
        let actual = release_audio_language_hints_for_title(&parsed, None, Some(&context), true);

        assert!(actual.contains(&"deu".to_string()));
        assert!(!required_audio_languages_match(
            &["eng".to_string()],
            &actual
        ));
    }

    #[test]
    fn missing_languages_are_reported_in_canonical_form() {
        assert_eq!(
            missing_required_audio_languages(
                &["English".to_string(), "Japanese".to_string()],
                &["eng".to_string()]
            ),
            vec!["jpn".to_string()]
        );
    }

    #[test]
    fn dual_audio_matches_required_english() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, None, Some("anime"), &[]);
        let actual = release_audio_language_hints_for_title(&parsed, None, Some(&context), false);
        assert!(required_audio_languages_match(
            &["eng".to_string()],
            &actual
        ));
    }

    #[test]
    fn dual_audio_matches_required_japanese() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO 1080p");
        let context = title_audio_language_context(None, None, Some("anime"), &[]);
        let actual = release_audio_language_hints_for_title(&parsed, None, Some(&context), false);
        assert!(required_audio_languages_match(
            &["jpn".to_string()],
            &actual
        ));
    }

    #[test]
    fn explicit_english_audio_does_not_imply_japanese() {
        let parsed = parse_release_metadata("[Group] Example Title DUAL AUDIO ENG 1080p");
        let context = title_audio_language_context(None, None, Some("anime"), &[]);
        let actual = release_audio_language_hints_for_title(&parsed, None, Some(&context), false);
        assert!(!required_audio_languages_match(
            &["jpn".to_string()],
            &actual
        ));
    }

    #[test]
    fn real_track_titles_resolve_only_language_evidence() {
        for (code, names) in [
            (
                "eng",
                &[
                    "English",
                    "Inglês",
                    "Inglês 5.1",
                    "Ingle\u{302}s 5.1",
                    "INGLÊS 5.1",
                    "Áudio Inglês",
                    "English [Original]",
                    "@RK [ENG] Dolby Digital 5.1",
                ][..],
            ),
            (
                "por",
                &[
                    "Português",
                    "Portugue\u{302}s 2.0",
                    "Português 2.0 - by Interligado",
                    "PTBR aplicado delay -19723",
                    "WWW.BLUDV.COM 5.1 [br]",
                    "por Yatogam1",
                ][..],
            ),
            ("jpn", &["Japanese"][..]),
            ("spa", &["Espanhol 2.0"][..]),
        ] {
            for name in names {
                assert_eq!(
                    resolve_audio_languages_from_track_title(name),
                    [code],
                    "{name}"
                );
            }
        }
        for name in [
            "Stereo",
            "Surround",
            "COMANDOTORRENTS.COM",
            "LAPUMiA",
            "AC3 5.1 384Kbps",
            "TDF",
            "eo",
            "Original",
            "@FG4LL4RD0",
            "BR group",
            "AAC new mix",
        ] {
            assert!(
                resolve_audio_languages_from_track_title(name).is_empty(),
                "{name}"
            );
        }
    }

    #[test]
    fn classify_invalid_and_doubtful_tags_without_proving_absence() {
        for tag in [
            None,
            Some(""),
            Some("und"),
            Some("unk"),
            Some("mis"),
            Some("mul"),
            Some("zxx"),
            Some("bog"),
            Some("not a language"),
            Some("new"),
            Some("yao"),
            Some("zul"),
        ] {
            assert_eq!(
                classify_required_audio(&["jpn".into()], &[audio_stream(tag, None)], Some("jpn")),
                RequiredAudioVerdict::Indeterminate(vec!["jpn".into()]),
                "{tag:?}",
            );
        }
        assert_eq!(
            classify_required_audio(
                &["new".into()],
                &[audio_stream(Some("new"), None)],
                Some("new")
            ),
            RequiredAudioVerdict::Satisfied,
        );
        assert_eq!(
            classify_required_audio(
                &["eng".into()],
                &[audio_stream(Some("mul"), Some("Áudio Inglês"))],
                None
            ),
            RequiredAudioVerdict::Satisfied,
        );
    }

    #[test]
    fn contextual_tag_precedes_the_name_and_doubtful_tag_follows_it() {
        use super::{ResolvedAudioTrack, resolve_audio_track};

        assert_eq!(
            resolve_audio_track(Some("new"), Some("Japanese"), Some("jpn")),
            ResolvedAudioTrack::Named(vec!["jpn".into()]),
        );
        assert_eq!(
            resolve_audio_track(Some("new"), Some("Japanese"), Some("new")),
            ResolvedAudioTrack::Tagged("new".into()),
        );
        assert_eq!(
            resolve_audio_track(Some("new"), None, Some("jpn")),
            ResolvedAudioTrack::DoubtfulTag("new".into()),
        );
        assert_eq!(
            resolve_audio_track(Some("zxx"), None, Some("jpn")),
            ResolvedAudioTrack::Unspecified,
        );
    }

    #[test]
    fn track_title_resolves_language_tokens_and_ignores_codecs() {
        assert_eq!(
            resolve_audio_languages_from_track_title("English 5.1"),
            vec!["eng".to_string()]
        );
        assert_eq!(
            resolve_audio_languages_from_track_title("Eng DTS-HD MA"),
            vec!["eng".to_string()]
        );
        assert_eq!(
            resolve_audio_languages_from_track_title("Eng+Jpn"),
            vec!["eng".to_string(), "jpn".to_string()]
        );
        // Pure codec / non-language titles must not resolve to a language.
        assert!(resolve_audio_languages_from_track_title("DTS-HD MA").is_empty());
        assert!(resolve_audio_languages_from_track_title("Commentary").is_empty());
        assert!(resolve_audio_languages_from_track_title("").is_empty());
    }

    #[test]
    fn classify_tagged_track_satisfies_requirement() {
        let verdict = classify_required_audio(
            &["eng".to_string()],
            &[audio_stream(Some("eng"), None)],
            None,
        );
        assert_eq!(verdict, RequiredAudioVerdict::Satisfied);
    }

    #[test]
    fn classify_untagged_track_resolved_by_title_is_satisfied() {
        // English track tagged "und" (so language=None after normalization) but
        // titled "English" must satisfy a required-English profile.
        let verdict = classify_required_audio(
            &["eng".to_string()],
            &[audio_stream(None, Some("English"))],
            None,
        );
        assert_eq!(verdict, RequiredAudioVerdict::Satisfied);
    }

    #[test]
    fn classify_all_tracks_known_but_missing_is_provable_absence() {
        // Every track is tagged and none is English → provably absent → reject.
        let verdict = classify_required_audio(
            &["eng".to_string()],
            &[audio_stream(Some("jpn"), None)],
            None,
        );
        assert_eq!(
            verdict,
            RequiredAudioVerdict::Missing(vec!["eng".to_string()])
        );
    }

    #[test]
    fn inferred_unlabeled_original_cannot_override_known_conflicting_track() {
        let context = title_audio_language_context(Some("jpn"), None, Some("movie"), &[]);
        let parsed = parse_release_metadata("Example Title 1080p");
        let inferred = release_audio_language_hints_for_title(&parsed, None, Some(&context), true);
        assert_eq!(inferred, vec!["jpn".to_string()]);

        let verdict = classify_required_audio(
            &["jpn".to_string()],
            &[audio_stream(Some("eng"), None)],
            Some("jpn"),
        );
        assert_eq!(
            verdict,
            RequiredAudioVerdict::Missing(vec!["jpn".to_string()])
        );
    }

    #[test]
    fn classify_untagged_track_is_indeterminate_not_rejected() {
        // One jpn track plus one untagged track: English can be neither confirmed
        // nor proven absent → accept + flag, never a hard reject.
        let verdict = classify_required_audio(
            &["eng".to_string()],
            &[audio_stream(Some("jpn"), None), audio_stream(None, None)],
            None,
        );
        assert_eq!(
            verdict,
            RequiredAudioVerdict::Indeterminate(vec!["eng".to_string()])
        );
    }

    #[test]
    fn release_name_cannot_prove_an_untagged_track() {
        let parsed =
            parse_release_metadata("Synthetic.Show.S01E03.1080p.WEB-DL.DUAL.AAC2.0.H.264-GRP");
        assert!(
            release_audio_language_hints_for_title(&parsed, None, None, false)
                .contains(&"eng".to_string())
        );
        let verdict = classify_required_audio(
            &["eng".to_string()],
            &[audio_stream(Some("jpn"), None), audio_stream(None, None)],
            None,
        );
        assert_eq!(
            verdict,
            RequiredAudioVerdict::Indeterminate(vec!["eng".into()])
        );
    }

    #[test]
    fn classify_zero_audio_streams_is_indeterminate() {
        let verdict = classify_required_audio(&["eng".to_string()], &[], None);
        assert_eq!(
            verdict,
            RequiredAudioVerdict::Indeterminate(vec!["eng".to_string()])
        );
    }

    #[test]
    fn classify_empty_required_is_satisfied() {
        let verdict = classify_required_audio(&[], &[audio_stream(Some("jpn"), None)], None);
        assert_eq!(verdict, RequiredAudioVerdict::Satisfied);
    }

    #[test]
    fn track_title_ignores_short_ambiguous_tokens_and_subtags() {
        // 2-letter markers/words must NOT resolve to obscure ISO languages
        // (previously "VO"->vol, "is"->isl, "it"->ita, "no"->nor).
        assert!(resolve_audio_languages_from_track_title("VO 5.1").is_empty());
        assert!(resolve_audio_languages_from_track_title("VO").is_empty());
        assert_eq!(
            resolve_audio_languages_from_track_title("This is the English mix"),
            vec!["eng".to_string()]
        );
        // Hyphenated descriptive names must not subtag-split into a language
        // (previously "no-audio"->nor, "to-be-confirmed"->ton).
        assert!(resolve_audio_languages_from_track_title("no-audio").is_empty());
        assert!(resolve_audio_languages_from_track_title("to-be-confirmed").is_empty());
    }

    #[test]
    fn track_title_lat_resolves_to_spanish_not_latin() {
        assert_eq!(
            resolve_audio_languages_from_track_title("LAT"),
            vec!["spa".to_string()]
        );
    }

    #[test]
    fn classify_junk_tag_is_treated_as_unresolved() {
        // A non-ISO junk tag (e.g. a codec mis-stored in the language field) is
        // unresolved -> Indeterminate, not a bogus known language -> Missing.
        assert_eq!(
            classify_required_audio(
                &["eng".to_string()],
                &[audio_stream(Some("dts"), None)],
                None,
            ),
            RequiredAudioVerdict::Indeterminate(vec!["eng".to_string()])
        );
    }

    #[test]
    fn classify_two_letter_iso_tag_still_resolves() {
        // A legitimate 2-letter ISO tag resolves via the strict resolver.
        assert_eq!(
            classify_required_audio(
                &["eng".to_string()],
                &[audio_stream(Some("en"), None)],
                None,
            ),
            RequiredAudioVerdict::Satisfied
        );
    }

    #[test]
    fn classify_tag_beats_conflicting_title() {
        // A jpn-tagged track titled "English" resolves to jpn (tag wins).
        assert_eq!(
            classify_required_audio(
                &["jpn".to_string()],
                &[audio_stream(Some("jpn"), Some("English"))],
                None,
            ),
            RequiredAudioVerdict::Satisfied
        );
        assert_eq!(
            classify_required_audio(
                &["eng".to_string()],
                &[audio_stream(Some("jpn"), Some("English"))],
                None,
            ),
            RequiredAudioVerdict::Missing(vec!["eng".to_string()])
        );
    }

    #[test]
    fn classify_multiple_required_languages_partial_coverage() {
        assert_eq!(
            classify_required_audio(
                &["eng".to_string(), "jpn".to_string()],
                &[
                    audio_stream(Some("eng"), None),
                    audio_stream(Some("jpn"), None)
                ],
                None,
            ),
            RequiredAudioVerdict::Satisfied
        );
        assert_eq!(
            classify_required_audio(
                &["eng".to_string(), "jpn".to_string()],
                &[audio_stream(Some("eng"), None)],
                None,
            ),
            RequiredAudioVerdict::Missing(vec!["jpn".to_string()])
        );
    }

    #[test]
    fn classify_unnormalizable_required_collapses_to_satisfied() {
        // A required code that does not normalize (e.g. "und") is dropped; an
        // all-unnormalizable requirement collapses to no requirement -> Satisfied.
        assert_eq!(
            classify_required_audio(
                &["und".to_string()],
                &[audio_stream(Some("jpn"), None)],
                None,
            ),
            RequiredAudioVerdict::Satisfied
        );
    }
}
