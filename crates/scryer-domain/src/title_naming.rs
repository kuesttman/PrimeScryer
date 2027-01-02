//! Language-specific naming tokens. Catalog collation is deliberately separate.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
use unicode_segmentation::UnicodeSegmentation;

/// On-disk marker used by the title store for automatic naming state.
pub const AUTOMATIC_NAMING_TAG_PREFIX: &str = "scryer:automatic-naming:";

/// Whether a stored tag holds automatic naming state.
pub fn is_automatic_naming_tag(tag: &str) -> bool {
    tag.starts_with(AUTOMATIC_NAMING_TAG_PREFIX)
}

static NON_LATIN_LETTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[[\p{L}&&\P{Latin}]--[\x{02BB}\x{02BC}]]").expect("non-Latin letter pattern")
});

/// Only letters are restricted by script. Numbers, marks and symbols may
/// appear alongside Latin letters or on their own. The modifier letters
/// turned comma (ʻokina) and apostrophe also occur in Latin spelling.
pub fn has_only_latin_letters(name: &str) -> bool {
    !NON_LATIN_LETTER.is_match(name)
}

/// The name to show when a provider offers `incoming`: the first in Latin
/// letters among it and the fallbacks, else the first one. Blank names count
/// as missing.
pub fn shown_name<'a>(
    incoming: &'a str,
    fallbacks: impl IntoIterator<Item = Option<&'a str>>,
) -> &'a str {
    let mut first = None;
    for name in std::iter::once(incoming).chain(fallbacks.into_iter().flatten()) {
        if name.trim().is_empty() {
            continue;
        }
        if has_only_latin_letters(name) {
            return name;
        }
        first.get_or_insert(name);
    }
    first.unwrap_or(incoming)
}

/// Drop a sort title in another script than the Latin name it sorts.
pub fn shown_sort_title(name: &str, sort_title: Option<String>) -> Option<String> {
    sort_title.filter(|sort| has_only_latin_letters(sort) || !has_only_latin_letters(name))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AutomaticNaming {
    Pending,
    Pinned { language: String, name: String },
}

impl crate::Title {
    /// `None` is a title from before automatic naming. An empty spelling
    /// marks a new title for which no name has been pinned yet.
    pub fn automatic_naming(&self) -> Option<(&str, &str)> {
        match self.automatic_naming.as_ref()? {
            AutomaticNaming::Pending => Some(("", "")),
            AutomaticNaming::Pinned { language, name } => Some((language, name)),
        }
    }

    pub fn awaits_automatic_naming(&self) -> bool {
        self.automatic_naming == Some(AutomaticNaming::Pending)
    }

    /// When updating, call on the current persisted row under its write lock.
    pub fn pin_automatic_naming(&mut self, language: &str, name: &str) {
        if !name.is_empty() && self.awaits_automatic_naming() {
            self.automatic_naming = Some(AutomaticNaming::Pinned {
                language: language.to_owned(),
                name: name.to_owned(),
            });
        }
    }
}

struct Articles {
    aliases: &'static [&'static str],
    words: &'static [&'static str],
    elided: &'static [&'static str],
}

const ARTICLES: &[Articles] = &[
    Articles {
        aliases: &["en", "eng"],
        words: &["the", "a", "an"],
        elided: &[],
    },
    Articles {
        aliases: &["es", "spa"],
        words: &["el", "la", "los", "las", "un", "una", "unos", "unas"],
        elided: &[],
    },
    Articles {
        aliases: &["pt", "por"],
        words: &["o", "a", "os", "as", "um", "uma", "uns", "umas"],
        elided: &[],
    },
    Articles {
        aliases: &["fr", "fra", "fre"],
        words: &["le", "la", "les", "un", "une", "des"],
        elided: &["l'", "l’"],
    },
    Articles {
        aliases: &["it", "ita"],
        words: &["il", "lo", "la", "i", "gli", "le", "un", "uno", "una"],
        elided: &["l'", "l’", "un'", "un’"],
    },
    Articles {
        aliases: &["de", "deu", "ger"],
        words: &["der", "die", "das", "ein", "eine"],
        elided: &[],
    },
    Articles {
        aliases: &["nl", "nld", "dut"],
        words: &["de", "het", "een"],
        elided: &[],
    },
    Articles {
        aliases: &["sv", "swe"],
        words: &["en", "ett"],
        elided: &[],
    },
    Articles {
        aliases: &["da", "dan"],
        words: &["en", "et"],
        elided: &[],
    },
    Articles {
        aliases: &["nb", "nob", "no", "nor"],
        words: &["en", "ei", "et"],
        elided: &[],
    },
    Articles {
        aliases: &["nn", "nno"],
        words: &["ein", "ei", "eit"],
        elided: &[],
    },
];

static LETTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{L}").expect("letter pattern"));
static LETTER_OR_DIGIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[\p{L}\p{Nd}]").expect("letter or digit pattern"));
static LATIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Latin}").expect("Latin pattern"));

/// Move a single lexical article, preserving its spelling and trailing qualifiers.
/// Unknown languages never borrow another language's article vocabulary.
pub fn title_with_article(title: &str, language: Option<&str>) -> String {
    let language = language.unwrap_or("").trim().to_ascii_lowercase();
    let language = language.split(['-', '_']).next().unwrap_or("");
    let Some(table) = ARTICLES
        .iter()
        .find(|table| table.aliases.contains(&language))
    else {
        return title.to_string();
    };
    let normalized: String = title.trim().nfc().collect();
    let mut end = normalized.len();
    while normalized[..end].ends_with(')') {
        let prefix = &normalized[..end];
        let Some(open) = prefix.rfind(" (") else {
            break;
        };
        if prefix[open + 2..prefix.len() - 1].is_empty()
            || prefix[open + 2..prefix.len() - 1].contains(['(', ')'])
        {
            break;
        }
        end = open;
    }
    let body = &normalized[..end];
    let suffix = &normalized[end..];
    let split = body
        .char_indices()
        .find(|(_, c)| c.is_whitespace())
        .and_then(|(index, _)| {
            table
                .words
                .iter()
                .any(|word| body[..index].eq_ignore_ascii_case(word))
                .then_some(index)
        })
        .or_else(|| {
            table.elided.iter().find_map(|article| {
                // Prefixes are ASCII letters followed by an apostrophe. Slice only at
                // verified UTF-8 boundaries in the original spelling.
                body.get(..article.len())
                    .filter(|prefix| prefix.eq_ignore_ascii_case(article))
                    .and_then(|_| body.get(article.len()..))
                    .filter(|rest| LETTER.is_match(rest))
                    .map(|_| article.len())
            })
        });
    let Some(split) = split else {
        return title.to_string();
    };
    let rest = body[split..].trim();
    if rest.is_empty() {
        return title.to_string();
    }
    format!("{rest}, {}{suffix}", &body[..split])
}

/// The first complete letter/digit grapheme after article adjustment.
pub fn title_first_character(title: &str, language: Option<&str>) -> String {
    let adjusted = title_with_article(title, language);
    let initial_source = if adjusted != title {
        adjusted
            .rsplit_once(", ")
            .map(|(body, _)| body)
            .unwrap_or(&adjusted)
    } else {
        &adjusted
    };
    title_initial_character(initial_source, false)
}

/// The first letter in written order, or `0-9` for an initial decimal digit.
pub fn title_initial(title: &str) -> String {
    title_initial_character(title, true)
}

fn title_initial_character(title: &str, group_digits: bool) -> String {
    let normalized: String = title.nfc().collect();
    let Some(grapheme) = normalized
        .graphemes(true)
        .find(|part| LETTER_OR_DIGIT.is_match(part))
    else {
        return "_".into();
    };
    if group_digits && !LETTER.is_match(grapheme) {
        return "0-9".into();
    }
    if !LATIN.is_match(grapheme) {
        return grapheme.to_uppercase();
    }
    let upper = grapheme.to_uppercase();
    let first = upper.chars().next().unwrap_or('_');
    let mapped = match first {
        'Æ' => Some('A'),
        'Œ' | 'Ø' => Some('O'),
        'Ł' => Some('L'),
        'Ð' | 'Đ' => Some('D'),
        'Þ' => Some('T'),
        'ẞ' => Some('S'),
        _ => None,
    };
    if let Some(mapped) = mapped {
        return mapped.to_string();
    }
    let folded: String = upper.nfd().filter(|c| !is_combining_mark(*c)).collect();
    if let Some(first) = folded.chars().next().filter(char::is_ascii_alphabetic) {
        first.to_string()
    } else {
        upper
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_name_prefers_latin_letters() {
        for (incoming, fallbacks, expected) in [
            ("Harbor Kiln", [Some("Older Name"), None], "Harbor Kiln"),
            ("灯の旅", [None, Some("Viagem da Luz")], "Viagem da Luz"),
            ("Огни гавани", [Some("항구의 등불"), Some("Luzes")], "Luzes"),
            ("बंदरगाह", [Some(" "), None], "बंदरगाह"),
            // A provider with no readable name sends a blank one.
            ("", [None, Some("Viagem da Luz")], "Viagem da Luz"),
            (
                " ",
                [Some("灯の旅"), Some("Viagem da Luz")],
                "Viagem da Luz",
            ),
            ("", [Some("灯の旅"), None], "灯の旅"),
            ("", [Some(" "), None], ""),
        ] {
            assert_eq!(shown_name(incoming, fallbacks), expected);
        }
    }

    #[test]
    fn shown_sort_title_follows_the_script_of_the_name() {
        for (name, sort, expected) in [
            ("Viagem da Luz", "ともしびのたび", None),
            ("Viagem da Luz", "Viagem", Some("Viagem")),
            ("灯の旅", "ともしびのたび", Some("ともしびのたび")),
        ] {
            assert_eq!(
                shown_sort_title(name, Some(sort.into())).as_deref(),
                expected
            );
        }
    }

    #[test]
    fn latin_title_names_accept_modifier_apostrophes() {
        assert!(has_only_latin_letters("Hawai\u{02BB}i"));
        assert!(has_only_latin_letters("Hawai\u{02BC}i"));
    }

    #[test]
    fn latin_title_names_accept_non_letters_and_reject_other_scripts() {
        for valid in [
            "Re:Zero",
            "86",
            "Pokémon",
            "WALL·E",
            "★",
            "Poke\u{301}mon",
            "Łódź",
        ] {
            assert!(has_only_latin_letters(valid), "{valid}");
        }
        for invalid in [
            "灯の旅",
            "Light 여행",
            "Light мир",
            "Light ω",
            "Light \u{3005}",
        ] {
            assert!(!has_only_latin_letters(invalid), "{invalid}");
        }
    }

    #[test]
    fn naming_articles_do_not_consume_contractions_or_language_collisions() {
        for (language, title) in [
            ("de", "Den Beispiel"),
            ("de", "Dem Beispiel"),
            ("de", "Des Beispiel"),
            ("it", "Del Esempio"),
            ("it", "Della Esempio"),
            ("it", "Nel Esempio"),
            ("es", "Al Ejemplo"),
            ("fr", "Du Exemple"),
            ("pt", "Do Exemplo"),
            ("pt", "Dos Exemplos"),
            ("da", "Ei Eksempel"),
            ("nn", "En Eksempel"),
            ("en", "[The Example]"),
            ("en", "The (2001) (Extended)"),
        ] {
            assert_eq!(title_with_article(title, Some(language)), title);
        }
        assert_eq!(
            title_with_article("The A Example", Some("en")),
            "A Example, The"
        );
        assert_eq!(
            title_with_article("Un’Avventura", Some("ita")),
            "Avventura, Un’"
        );
        assert_eq!(
            title_with_article("L'exemple (Extended) (2001)", Some("FRE")),
            "exemple, L' (Extended) (2001)"
        );
        assert_eq!(
            title_with_article("Des exemples", Some("fr")),
            "exemples, Des"
        );
        assert_eq!(title_with_article("The Example", None), "The Example");
    }

    #[test]
    fn naming_articles_follow_the_title_language() {
        for (language, title, expected) in [
            ("eng", "The Example (2001)", "Example, The (2001)"),
            ("en", "A Lantern of Clouds", "Lantern of Clouds, A"),
            ("es", "A Ciegas", "A Ciegas"),
            ("es", "Los Ejemplos", "Ejemplos, Los"),
            ("pt-BR", "A Vida", "Vida, A"),
            ("es", "A Vida", "A Vida"),
            ("fr", "De nuages et d'or", "De nuages et d'or"),
            ("fr", "Les Exemples", "Exemples, Les"),
            ("it", "I Esempi", "Esempi, I"),
            ("en", "I, Example", "I, Example"),
            ("de", "Das Beispiel", "Beispiel, Das"),
            ("en", "Das Beispiel", "Das Beispiel"),
            ("en", "Die Quietly", "Die Quietly"),
            ("nl", "De Voorbeelden", "Voorbeelden, De"),
            ("sv", "Ett exempel", "exempel, Ett"),
            ("da", "Et eksempel", "eksempel, Et"),
            ("nb", "Ei bok", "bok, Ei"),
            ("nn", "Eit døme", "døme, Eit"),
            ("it", "L’Esempio (2001)", "Esempio, L’ (2001)"),
            ("en", "L'Esempio", "L'Esempio"),
            ("en", "The Example  (2001)", "Example, The (2001)"),
            ("fr", "Le (2019)", "Le (2019)"),
            ("en", "The", "The"),
            ("en", "\"The Example\"", "\"The Example\""),
            ("und", "The Example", "The Example"),
        ] {
            assert_eq!(
                title_with_article(title, Some(language)),
                expected,
                "{language}: {title}"
            );
        }
    }

    #[test]
    fn naming_initial_keeps_complete_unicode_graphemes() {
        for (title, expected) in [
            ("The Éxample", "E"),
            ("... Æther", "A"),
            ("Øresund", "O"),
            ("Łódź", "L"),
            ("ßeta", "S"),
            ("\"42 Stories\"", "4"),
            ("😀... привет", "П"),
            ("鋼の物語", "鋼"),
            ("\u{0915}\u{094d}\u{0937} Example", "क्ष"),
            ("عَالم", "عَ"),
            ("", "_"),
            ("...", "_"),
        ] {
            assert_eq!(
                title_first_character(title, Some("en")),
                expected,
                "{title}"
            );
        }
    }

    #[test]
    fn naming_title_initial_uses_written_order_and_groups_digits() {
        for (title, expected) in [
            ("A Certain Dark Item", "A"),
            ("The Boys", "T"),
            ("O Exorcista", "O"),
            ("Ágata", "A"),
            ("Øresund", "O"),
            ("86 EIGHTY-SIX", "0-9"),
            ("... ８６", "0-9"),
            ("#I'm", "I"),
            ("!!!", "_"),
        ] {
            assert_eq!(title_initial(title), expected, "{title}");
        }

        let japanese = "鋼の物語";
        assert_eq!(
            title_initial(japanese),
            title_first_character(japanese, Some("ja"))
        );
    }
}
