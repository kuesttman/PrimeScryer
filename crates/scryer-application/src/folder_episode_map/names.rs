//! What the words around a title say: in a file name, and in every folder
//! between the title's root and the file.
//!
//! A number is only as good as the name it is written under. `Show - 02` is an
//! episode; the same number in an `OVA` folder, behind `Show Movie` or below
//! `Show Zero` is not. One table lists the words that change what a number
//! means, and one reader applies it to files and folders alike.
//!
//! Pure: the caller parses the name and passes what the library scan already
//! recognizes. A word nobody listed is reported as unknown, never guessed at.

use std::collections::{BTreeSet, HashMap};
use std::ops::Range;

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

/// The form two spellings of one title share: letters and digits only,
/// lowercased, with diacritics folded away. Punctuation, spacing, case and
/// accents are how release names differ from the catalog's, and the parser
/// folds accents out of the title it reads.
pub fn title_key(name: &str) -> String {
    name.nfkd()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

// ── the table ─────────────────────────────────────────────────────────────

/// What a word beside a title does to the numbers written with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Meaning {
    /// Specials, OVAs and films: numbered outside the regular seasons.
    Outside,
    /// Creditless themes, trailers, menus: never an episode.
    Extra,
    /// Another production of the same story.
    Derived,
    /// A stretch that may count from one again.
    Part,
    /// The regular run itself.
    Run,
    /// How a release is packaged; says nothing about its numbers.
    Label,
}

const WORDS: &[(Meaning, &[&str])] = &[
    (
        Meaning::Outside,
        &[
            "ova",
            "ovas",
            "oad",
            "oads",
            "ona",
            "onas",
            "sp",
            "sps",
            "special",
            "specials",
            "special episode",
            "special episodes",
            "especial",
            "especiais",
            "especiales",
            "episodio especial",
            "episodios especiais",
            "movie",
            "movies",
            "film",
            "films",
            "filme",
            "filmes",
            "pelicula",
            "peliculas",
            "gekijouban",
            "gekijoban",
            "recap",
            "recaps",
            "resumo",
            "resumos",
            "picture drama",
        ],
    ),
    (
        Meaning::Extra,
        &[
            "extra",
            "extras",
            "bonus",
            "omake",
            "nc",
            "ncop",
            "ncops",
            "nced",
            "nceds",
            "creditless",
            "op",
            "ops",
            "ed",
            "eds",
            "opening",
            "openings",
            "ending",
            "endings",
            "abertura",
            "aberturas",
            "encerramento",
            "encerramentos",
            "pv",
            "pvs",
            "cm",
            "cms",
            "menu",
            "menus",
            "teaser",
            "teasers",
            "trailer",
            "trailers",
            "preview",
            "previews",
            "promo",
            "promos",
            "sample",
            "samples",
            "clip",
            "clips",
            "featurette",
            "featurettes",
            "making of",
            "behind the scenes",
            "deleted scenes",
            "interview",
            "interviews",
            "entrevista",
            "entrevistas",
            "ost",
            "soundtrack",
        ],
    ),
    (
        Meaning::Derived,
        &["live action", "liveaction", "remake", "spin off", "spinoff"],
    ),
    (Meaning::Part, PART_WORDS),
    (
        Meaning::Run,
        &[
            "tv",
            "tv series",
            "series",
            "serie",
            "complete",
            "complete series",
            "completo",
            "completa",
            "batch",
            "episode",
            "episodes",
            "episodio",
            "episodios",
        ],
    ),
    (
        Meaning::Label,
        &[
            "a",
            "the",
            "o",
            "os",
            "as",
            "ep",
            "eps",
            "anime",
            "animes",
            "dub",
            "dubbed",
            "dublado",
            "dublada",
            "dublados",
            "sub",
            "subs",
            "subbed",
            "legendado",
            "legendada",
            "legendados",
            "dual",
            "dual audio",
            "multi",
            "audio",
            "ptbr",
            "pt br",
            "portugues",
            "portuguese",
            "japones",
            "japanese",
            "ingles",
            "english",
            "versao",
            "version",
            "bd",
            "dvd",
            "web",
            "webdl",
            "webrip",
            "bluray",
            "blu ray",
            "bdrip",
            "dvdrip",
            "hdtv",
            "hd",
            "fullhd",
            "full hd",
            "uhd",
            "remaster",
            "remastered",
            "remasterizado",
            "uncensored",
            "sem censura",
            "uncut",
            "raw",
            "raws",
        ],
    ),
];

const PART_WORDS: &[&str] = &[
    "part", "parts", "parte", "partes", "pt", "cour", "cours", "vol", "vols", "volume", "volumes",
    "disc", "discs", "disco", "discos", "disk", "cd",
];

/// Words a season number stands beside, in either order.
const SEASON_WORDS: &[&str] = &[
    "season",
    "seasons",
    "temporada",
    "temporadas",
    "saison",
    "saisons",
    "staffel",
    "staffeln",
    "stagione",
    "stagioni",
    "сезон",
    "сезоны",
];

/// Words that add one more thing to what a name lists (`TV + OVA`).
const JOINING_WORDS: &[&str] = &["and", "e", "y", "et", "com", "with"];

const LONGEST_PHRASE: usize = 3;

fn meaning_of(phrase: &str) -> Option<Meaning> {
    WORDS
        .iter()
        .find(|(_, words)| words.contains(&phrase))
        .map(|(meaning, _)| *meaning)
}

fn is_season_word(word: &str) -> bool {
    SEASON_WORDS.contains(&word)
}

/// `2nd`, `2a` (`2ª`) or a written ordinal, as a season number.
fn ordinal(word: &str) -> Option<u32> {
    let written = match word {
        "first" | "primeira" => 1,
        "second" | "segunda" => 2,
        "third" | "terceira" => 3,
        "fourth" | "quarta" => 4,
        "fifth" | "quinta" => 5,
        _ => {
            let digits = word.trim_end_matches(|ch: char| !ch.is_ascii_digit());
            return matches!(&word[digits.len()..], "st" | "nd" | "rd" | "th" | "a" | "o")
                .then(|| small_number(digits))
                .flatten();
        }
    };
    Some(written)
}

/// A run of digits short enough to number a season or an episode. Four digits
/// are a year or a resolution.
fn small_number(word: &str) -> Option<u32> {
    (matches!(word.len(), 1..=3) && word.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| word.parse().ok())
        .flatten()
}

/// Parts can put the number on either side of the marker.
fn part_number(word: &str) -> Option<u32> {
    small_number(word).or_else(|| ordinal(word)).or_else(|| {
        Some(match word {
            "one" | "um" | "uma" | "primeiro" => 1,
            "two" | "dois" | "duas" | "segundo" => 2,
            "three" | "tres" | "terceiro" => 3,
            "four" | "quatro" | "quarto" => 4,
            "five" | "cinco" | "quinto" => 5,
            "six" | "seis" | "sixth" | "sexto" | "sexta" => 6,
            "seven" | "sete" | "seventh" | "setimo" | "setima" => 7,
            "eight" | "oito" | "eighth" | "oitavo" | "oitava" => 8,
            "nine" | "nove" | "ninth" | "nono" | "nona" => 9,
            "ten" | "dez" | "tenth" | "decimo" | "decima" => 10,
            _ => return roman_part_number(word),
        })
    })
}

fn roman_part_number(mut word: &str) -> Option<u32> {
    let places: &[(u32, &[&str])] = &[
        (1_000, &["", "m", "mm", "mmm"]),
        (
            100,
            &["", "c", "cc", "ccc", "cd", "d", "dc", "dcc", "dccc", "cm"],
        ),
        (
            10,
            &["", "x", "xx", "xxx", "xl", "l", "lx", "lxx", "lxxx", "xc"],
        ),
        (
            1,
            &["", "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix"],
        ),
    ];
    let mut value = 0;
    for (multiplier, forms) in places {
        let (digit, rest) = forms
            .iter()
            .zip(0u32..10)
            .rev()
            .find_map(|(form, digit)| word.strip_prefix(*form).map(|rest| (digit, rest)))?;
        value += digit * multiplier;
        word = rest;
    }
    (word.is_empty() && value > 0).then_some(value)
}

/// `sp02` as `sp` and 2.
fn word_with_number(word: &str) -> Option<(&str, u32)> {
    let letters = word.trim_end_matches(|ch: char| ch.is_ascii_digit());
    (!letters.is_empty())
        .then(|| Some((letters, small_number(&word[letters.len()..])?)))
        .flatten()
}

// ── reading one name ──────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    /// `+`, `&` or a comma.
    Join,
}

fn tokens(name: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    for ch in name.nfkd() {
        if ch.is_alphanumeric() {
            word.extend(ch.to_lowercase());
        } else if !is_combining_mark(ch) {
            if !word.is_empty() {
                tokens.push(Token::Word(std::mem::take(&mut word)));
            }
            if matches!(ch, '+' | '&' | ',') {
                tokens.push(Token::Join);
            }
        }
    }
    if !word.is_empty() {
        tokens.push(Token::Word(word));
    }
    tokens
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Item {
    Title,
    Join,
    Season(Option<u32>),
    Meaning(Meaning),
    Number(u32),
    Unknown(String),
}

/// The names a title is known by, as [`title_key`]s, with the key every known
/// spelling collapses to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownTitleNames {
    canonical: String,
    keys: BTreeSet<String>,
    /// Names only a stretch of the title is known by: a cour of its bridge.
    cours: BTreeSet<String>,
}

/// Which known name a text carries, the most telling last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Named {
    #[default]
    Nothing,
    Title,
    /// A name that belongs to one cour, not to the whole title.
    Cour,
}

impl KnownTitleNames {
    pub fn new<'a>(
        name: &str,
        other_names: impl IntoIterator<Item = &'a str>,
        cour_names: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let canonical = title_key(name);
        let mut keys = other_names
            .into_iter()
            .map(title_key)
            .filter(|key| !key.is_empty())
            .collect::<BTreeSet<_>>();
        if !canonical.is_empty() {
            keys.insert(canonical.clone());
        }
        let cours = cour_names
            .into_iter()
            .map(title_key)
            .filter(|key| !key.is_empty() && !keys.contains(key))
            .collect();
        Self {
            canonical,
            keys,
            cours,
        }
    }

    pub(super) fn canonical(&self) -> &str {
        &self.canonical
    }

    pub(super) fn named(&self, key: &str) -> Named {
        if self.keys.contains(key) {
            Named::Title
        } else if self.cours.contains(key) {
            Named::Cour
        } else {
            Named::Nothing
        }
    }

    /// Whether `key` is a piece of a name the title is known by, such as the
    /// half of a two-part name the parser offers on its own.
    fn part_of_a_name(&self, key: &str) -> bool {
        self.keys
            .iter()
            .chain(&self.cours)
            .any(|known| known.contains(key))
    }

    /// Where a known name stands in the text: the longest one, unless that is
    /// only an alias made of a shorter known name and a word of the table
    /// (`Show OVA` beside `Show`), which would hide what the word says.
    fn window(&self, tokens: &[Token]) -> Option<(Range<usize>, Named)> {
        let longest_key = self
            .keys
            .iter()
            .chain(&self.cours)
            .map(String::len)
            .max()
            .unwrap_or(0);
        let mut best = None::<(bool, usize, Range<usize>, Named)>;
        for start in 0..tokens.len() {
            let mut key = String::new();
            let mut tells = false;
            for (end, token) in tokens.iter().enumerate().skip(start) {
                let Token::Word(word) = token else {
                    if end == start {
                        break;
                    }
                    continue;
                };
                key.push_str(word);
                if key.len() > longest_key {
                    break;
                }
                tells |= matches!(
                    meaning_of(word),
                    Some(Meaning::Outside | Meaning::Extra | Meaning::Derived)
                );
                let named = self.named(&key);
                if named == Named::Nothing {
                    continue;
                }
                let plain = !tells || key == self.canonical;
                if best.as_ref().is_none_or(|(kept_plain, length, _, _)| {
                    (plain, key.len()) > (*kept_plain, *length)
                }) {
                    best = Some((plain, key.len(), start..end + 1, named));
                }
            }
        }
        best.map(|(_, _, window, named)| (window, named))
    }
}

fn read_items(tokens: &[Token], title: Option<&Range<usize>>) -> Vec<Item> {
    let mut items = Vec::with_capacity(tokens.len());
    let mut at = 0;
    while at < tokens.len() {
        if let Some(title) = title.filter(|title| title.start == at) {
            items.push(Item::Title);
            at = title.end;
            continue;
        }
        let Token::Word(word) = &tokens[at] else {
            items.push(Item::Join);
            at += 1;
            continue;
        };
        // The words a phrase may still take, stopping at the title.
        let limit = title
            .filter(|title| title.start > at)
            .map_or(tokens.len(), |title| title.start);
        let word_at = |index| match tokens.get(index).filter(|_| index < limit) {
            Some(Token::Word(word)) => Some(word.as_str()),
            _ => None,
        };
        let next = word_at(at + 1);

        if is_season_word(word) {
            let number = next.and_then(small_number);
            at += 1 + usize::from(number.is_some());
            items.push(Item::Season(number));
            continue;
        }
        if next.is_some_and(is_season_word)
            && let Some(number) = ordinal(word).or_else(|| small_number(word))
        {
            items.push(Item::Season(Some(number)));
            at += 2;
            continue;
        }
        if let Some((season, rest)) = season_mark(word) {
            items.push(Item::Season(Some(season)));
            at += 1;
            if let Some(episode) = rest {
                // Past a written episode the name tells that episode's story.
                items.push(Item::Number(episode));
                break;
            }
            continue;
        }
        // In `2 Part 1`, Part 1 is the part marker. The other number
        // remains a separate clue about a sequel or restarted numbering.
        if next.is_some_and(|next| PART_WORDS.contains(&next))
            && word_at(at + 2).and_then(part_number).is_some()
            && let Some(number) = part_number(word)
        {
            items.push(Item::Number(number));
            at += 1;
            continue;
        }
        let part = next.and_then(|next| {
            if PART_WORDS.contains(&word.as_str()) {
                part_number(next)
            } else if PART_WORDS.contains(&next) {
                part_number(word)
            } else {
                None
            }
        });
        if let Some(number) = part {
            items.push(Item::Meaning(Meaning::Part));
            items.push(Item::Number(number));
            at += 2;
            continue;
        }
        let phrase = (1..=LONGEST_PHRASE.min(limit - at))
            .rev()
            .find_map(|count| {
                let words = tokens[at..at + count]
                    .iter()
                    .map(|token| match token {
                        Token::Word(word) => Some(word.as_str()),
                        Token::Join => None,
                    })
                    .collect::<Option<Vec<_>>>()?;
                meaning_of(&words.join(" ")).map(|meaning| (meaning, count))
            });
        if let Some((meaning, count)) = phrase {
            items.push(Item::Meaning(meaning));
            at += count;
            continue;
        }
        at += 1;
        if JOINING_WORDS.contains(&word.as_str()) {
            items.push(Item::Join);
        } else if let Some(number) = small_number(word) {
            items.push(Item::Number(number));
        } else if let Some((letters, number)) = word_with_number(word)
            && (is_season_word(letters)
                || letters == "e"
                || letters == "ep"
                || meaning_of(letters).is_some())
        {
            if is_season_word(letters) {
                items.push(Item::Season(Some(number)));
            } else {
                if let Some(meaning) = meaning_of(letters) {
                    items.push(Item::Meaning(meaning));
                }
                items.push(Item::Number(number));
            }
        } else if !word.bytes().all(|byte| byte.is_ascii_digit()) {
            items.push(Item::Unknown(word.clone()));
        }
    }
    items
}

/// `s02`, `t2` or `s02e05`.
fn season_mark(word: &str) -> Option<(u32, Option<u32>)> {
    let rest = word.strip_prefix('s').or_else(|| word.strip_prefix('t'))?;
    let (season, episode) = rest
        .split_once('e')
        .map_or((rest, None), |(season, episode)| (season, Some(episode)));
    if !matches!(season.len(), 1 | 2) {
        return None;
    }
    let season = small_number(season)?;
    match episode {
        None => Some((season, None)),
        Some(episode) => {
            let digits = episode
                .find(|ch: char| !ch.is_ascii_digit())
                .map_or(episode, |end| &episode[..end]);
            Some((season, Some(small_number(digits)?)))
        }
    }
}

/// What a name says it holds, when that is not the regular run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holds {
    /// Specials, OVAs or films.
    Outside,
    /// Creditless themes, trailers and the like.
    Extra,
}

/// What one name says beside the title it carries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameReading {
    pub named: Named,
    pub season: Option<u32>,
    pub holds: Option<Holds>,
    /// It names a part past the first, which may count from one again.
    pub later_part: bool,
    pub derived: bool,
    /// A lone number right after the title: an episode, or a sequel's.
    pub number: Option<u32>,
    /// The words nothing explains, as one key. Empty when there are none.
    pub unknown: String,
}

impl NameReading {
    fn from_items(items: &[Item], named: Named) -> Self {
        let has = |wanted: Meaning| items.contains(&Item::Meaning(wanted));
        // Several seasons, or a season and a number after it (`Season 1-3`),
        // list a span and claim none.
        let mut seasons = BTreeSet::new();
        let mut span = false;
        for (at, item) in items.iter().enumerate() {
            if let Item::Season(season) = item {
                seasons.extend(*season);
                span |= season.is_some() && matches!(items.get(at + 1), Some(Item::Number(_)));
            }
        }
        let holds = [Meaning::Outside, Meaning::Extra]
            .into_iter()
            .zip([Holds::Outside, Holds::Extra])
            .find_map(|(meaning, holds)| has(meaning).then_some(holds))
            .filter(|_| !lists_the_regular_run(items));
        let later_part = items_have_later_part(items);
        let number = items
            .iter()
            .position(|item| *item == Item::Title)
            .and_then(|title| match &items[title + 1..] {
                // `Show 2 01-12`: a sequel, then its run.
                [Item::Number(sequel), Item::Number(_), Item::Number(_), ..] => Some(*sequel),
                [Item::Number(_), Item::Number(_), ..] => None,
                [Item::Number(number), ..] => Some(*number),
                _ => None,
            });
        Self {
            named,
            season: (!span && seasons.len() == 1)
                .then(|| seasons.first().copied())
                .flatten(),
            holds,
            later_part,
            derived: has(Meaning::Derived),
            number,
            unknown: String::new(),
        }
    }
}

fn items_have_later_part(items: &[Item]) -> bool {
    items.iter().enumerate().any(|(at, item)| {
        *item == Item::Meaning(Meaning::Part)
            && (matches!(items.get(at + 1), Some(Item::Number(number)) if *number != 1)
                || matches!(at.checked_sub(1).and_then(|previous| items.get(previous)),
                    Some(Item::Number(number)) if *number > 1))
    })
}

/// The parser can set a part marker aside from the projected title. Retain
/// that clue when it still appears directly after a known title in the name.
pub(super) fn file_name_has_later_part(raw: &str, known: &KnownTitleNames) -> bool {
    if !raw.split(|ch: char| !ch.is_alphanumeric()).any(|word| {
        PART_WORDS
            .iter()
            .any(|part| word.eq_ignore_ascii_case(part))
    }) {
        return false;
    }
    let words = tokens(raw);
    let Some((title, _)) = known.window(&words) else {
        return false;
    };
    let items = read_items(&words[title.end..], None);
    let markers = items
        .iter()
        .position(|item| {
            !matches!(
                item,
                Item::Number(_) | Item::Meaning(Meaning::Part) | Item::Season(_)
            )
        })
        .unwrap_or(items.len());
    items_have_later_part(&items[..markers])
}

/// `TV + OVA`, `Season 1 + Specials`, `Show + Movie`: one of the listed things
/// is the regular run, so the name does not say which one a file is.
fn lists_the_regular_run(items: &[Item]) -> bool {
    items.contains(&Item::Join)
        && items.split(|item| *item == Item::Join).any(|entry| {
            let regular = entry.iter().any(|item| {
                matches!(
                    item,
                    Item::Title | Item::Season(_) | Item::Meaning(Meaning::Run)
                )
            });
            let other = entry.iter().any(|item| {
                matches!(
                    item,
                    Item::Meaning(Meaning::Outside | Meaning::Extra | Meaning::Derived)
                )
            });
            regular && !other
        })
}

/// The unexplained words of a title, as one key. A season opens its own
/// subtitle, so what follows one (`2ª Temporada - …`) names nothing else.
fn unknown_words(items: &[Item]) -> String {
    items
        .iter()
        .take_while(|item| !matches!(item, Item::Season(_)))
        .filter_map(|item| match item {
            Item::Unknown(word) => Some(word.as_str()),
            _ => None,
        })
        .collect()
}

/// What a file's own title says beyond the names the title is known by.
///
/// The parser anchors a name on the title it was given, and keeps what it set
/// aside (`Show Zero`, `Show Movie 02`) among the title's variants.
pub fn read_file_titles<'a>(
    variants: impl IntoIterator<Item = &'a str>,
    known: &KnownTitleNames,
) -> NameReading {
    let mut whole = NameReading::default();
    for variant in variants {
        let key = title_key(variant);
        let exact = known.named(&key);
        // The parser offers the title itself beside a cour's longer name.
        whole.named = whole.named.max(exact);
        if exact != Named::Nothing {
            continue;
        }
        if key.is_empty() || known.part_of_a_name(&key) {
            continue;
        }
        let tokens = tokens(variant);
        let Some((window, named)) = known.window(&tokens) else {
            continue;
        };
        let items = read_items(&tokens, Some(&window));
        let reading = NameReading::from_items(&items, named);
        whole.named = whole.named.max(named);
        whole.season = whole.season.or(reading.season);
        whole.holds = whole.holds.max(reading.holds);
        whole.later_part |= reading.later_part;
        whole.derived |= reading.derived;
        whole.number = whole.number.or(reading.number);
        if whole.unknown.is_empty() {
            whole.unknown = unknown_words(&items);
        }
    }
    whole
}

/// `(Movie)`, `[OVA 2]`: a bracket that holds nothing but such words.
pub fn bracketed_holds(name: &str) -> Option<Holds> {
    name.split(['[', '('])
        .skip(1)
        .filter_map(|rest| rest.split([']', ')']).next())
        .filter_map(|inside| {
            let items = read_items(&tokens(inside), None);
            items
                .iter()
                .all(|item| {
                    matches!(
                        item,
                        Item::Meaning(Meaning::Outside | Meaning::Extra) | Item::Number(_)
                    )
                })
                .then(|| NameReading::from_items(&items, Named::Nothing).holds)
                .flatten()
        })
        .max()
}

// ── reading the folders above a file ──────────────────────────────────────

/// What the rest of the application already reads off a folder's name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderHints<'a> {
    /// The title the release parser reads with no title in mind.
    pub title: &'a str,
    pub release_group: Option<&'a str>,
    pub year: Option<i32>,
    /// The season the library scan recognizes in the name.
    pub season: Option<u32>,
    /// The library scan skips folders of this name as extras.
    pub skipped_as_extra: bool,
}

/// One folder's name.
pub fn read_folder(
    folder: &str,
    hints: &FolderHints<'_>,
    known: &KnownTitleNames,
    title_year: Option<i32>,
) -> NameReading {
    // A group's name is not about the title (`[Extra Subs] Show`).
    let bare = match hints.release_group.filter(|group| !group.is_empty()) {
        Some(group) => folder.replacen(group, " ", 1),
        None => folder.to_string(),
    };
    let words = tokens(&bare);
    let window = known.window(&words);
    let named = window.as_ref().map_or(Named::Nothing, |(_, named)| *named);
    let items = read_items(&words, window.as_ref().map(|(window, _)| window));
    let mut reading = NameReading::from_items(&items, named);
    if let Some(season) = hints.season {
        reading.season = Some(season);
    }
    if hints.skipped_as_extra {
        reading.holds = Some(Holds::Extra);
    }
    if reading.season == Some(0) {
        // Season zero holds specials, and only a file that writes it itself
        // says which one it is.
        reading.season = None;
        reading.holds = reading.holds.or(Some(Holds::Outside));
    }

    // Only the title the parser kept can hold a name: the rest of the text is
    // resolutions, codecs and groups.
    let title = tokens(hints.title);
    let title_window = known.window(&title);
    let title_key = title_key(hints.title);
    if title_window.is_some() || !known.part_of_a_name(&title_key) {
        let mut items = read_items(&title, title_window.as_ref().map(|(window, _)| window));
        // Beside the title, square brackets hold who released it and how.
        let outside = tokens(&without_square_brackets(&bare));
        if known.window(&outside).is_some() {
            items.retain(|item| {
                !matches!(item, Item::Unknown(word)
                    if !outside.contains(&Token::Word(word.clone())))
            });
        }
        reading.unknown = unknown_words(&items);
    }
    if named == Named::Nothing && !reading.unknown.is_empty() {
        // Nothing here is the title, so the name is the whole of it.
        reading.unknown = title_key;
    }

    let another_year = reading.season.is_none()
        && named != Named::Nothing
        && hints
            .year
            .zip(title_year)
            .is_some_and(|(written, expected)| {
                let written_as = written.to_string();
                let in_the_title = window.as_ref().is_some_and(|(window, _)| {
                    words[window.clone()].contains(&Token::Word(written_as.clone()))
                });
                written != expected && !in_the_title && words.contains(&Token::Word(written_as))
            });
    reading.derived |= another_year;
    reading
}

fn without_square_brackets(name: &str) -> String {
    name.split('[')
        .enumerate()
        .map(|(at, part)| match part.split_once(']') {
            Some((_, after)) if at > 0 => after,
            _ => part,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// What every folder between the title's root and a file says, together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FolderFacts {
    pub season: Option<u32>,
    pub seasons_disagree: bool,
    pub holds: Option<Holds>,
    /// A folder carries the title's name and more, or another year: a sequel,
    /// a remake, a spin-off.
    pub other_work: bool,
    /// A folder names a part past the first, or a cour by its own name.
    pub later_part: bool,
    /// Names of folders that are neither the title nor any word of the table.
    pub unfamiliar: Vec<String>,
    /// Lone numbers folders write right after the title.
    pub numbers: Vec<u32>,
}

impl FolderFacts {
    pub fn add(&mut self, folder: &NameReading) {
        if let Some(season) = folder.season {
            self.seasons_disagree |= self.season.is_some_and(|known| known != season);
            self.season = Some(season);
        }
        self.holds = self.holds.max(folder.holds);
        self.later_part |= folder.later_part || folder.named == Named::Cour;
        self.numbers.extend(folder.number);
        let strange = !folder.unknown.is_empty();
        self.other_work |= folder.derived
            || (strange && (folder.named != Named::Nothing || folder.season.is_some()));
        if strange && folder.named == Named::Nothing {
            self.unfamiliar.push(folder.unknown.clone());
        }
    }
}

/// The folders of one title, each distinct name read once.
#[derive(Default)]
pub struct FolderChains<'a> {
    names: HashMap<&'a str, NameReading>,
    chains: HashMap<&'a str, FolderFacts>,
}

impl<'a> FolderChains<'a> {
    /// The facts of the folders in `parents`, a path below the title's root.
    /// `read` is called once per folder name however many files sit below it.
    pub fn facts(
        &mut self,
        parents: &'a str,
        mut read: impl FnMut(&'a str) -> NameReading,
    ) -> &FolderFacts {
        let names = &mut self.names;
        self.chains.entry(parents).or_insert_with(|| {
            let mut facts = FolderFacts::default();
            for folder in parents
                .split(['/', '\\'])
                .filter(|folder| !folder.is_empty())
            {
                facts.add(names.entry(folder).or_insert_with(|| read(folder)));
            }
            facts
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> KnownTitleNames {
        KnownTitleNames::new(
            "Iron Kestrel",
            ["Kestrel of Iron", "Iron Kestrel OVA"],
            ["Iron Kestrel Rising Moon"],
        )
    }

    fn folder(name: &str, title: &str) -> NameReading {
        let hints = FolderHints {
            title,
            ..Default::default()
        };
        read_folder(name, &hints, &known(), Some(2020))
    }

    #[test]
    fn every_word_of_the_table_is_listed_once_and_written_as_tokens() {
        let mut seen = BTreeSet::new();
        for word in WORDS.iter().flat_map(|(_, words)| *words) {
            assert!(seen.insert(*word), "{word} is listed twice");
            assert!(!is_season_word(word), "{word} is a season word");
            let written = tokens(word)
                .into_iter()
                .map(|token| match token {
                    Token::Word(word) => word,
                    Token::Join => "+".to_string(),
                })
                .collect::<Vec<_>>();
            assert!(written.len() <= LONGEST_PHRASE, "{word}");
            assert_eq!(written.join(" "), *word);
        }
    }

    #[test]
    fn seasons_are_read_in_the_ways_folders_write_them() {
        for (name, season) in [
            ("Season 2", Some(2)),
            ("2ª Temporada", Some(2)),
            ("2ª Temporada - A Volta do Falcão", Some(2)),
            ("Temporada 02", Some(2)),
            ("Iron Kestrel 2nd Season", Some(2)),
            ("Iron.Kestrel.S02.1080p.BluRay.x264-GRP", Some(2)),
            ("Iron Kestrel T2", Some(2)),
            ("S01-S03", None),
            ("Season 1-3", None),
            ("Season 1 & Season 2", None),
            ("Iron Kestrel [1080p]", None),
        ] {
            assert_eq!(folder(name, "").season, season, "{name}");
        }
    }

    #[test]
    fn a_folder_that_lists_the_regular_run_claims_nothing_about_a_file() {
        for (name, holds) in [
            ("OVA", Some(Holds::Outside)),
            ("Filmes e OVAs", Some(Holds::Outside)),
            ("Season 01 Extras", Some(Holds::Extra)),
            ("Season 2 OVA", Some(Holds::Outside)),
            ("Iron Kestrel OVA", Some(Holds::Outside)),
            ("Iron Kestrel OVA + Movie", Some(Holds::Outside)),
            ("NCOP + NCED", Some(Holds::Extra)),
            ("Iron Kestrel (TV + OVA)", None),
            ("Iron Kestrel S01+OVA [BD 1080p]", None),
            ("Iron Kestrel + Movie", None),
            ("Temporada 1 e Especiais", None),
        ] {
            assert_eq!(folder(name, "").holds, holds, "{name}");
        }
    }

    #[test]
    fn a_title_word_is_never_taken_for_a_word_of_the_table() {
        let known = KnownTitleNames::new("Remake Our Voyage!", ["Special A"], []);
        for name in ["Remake Our Voyage! [BD 1080p]", "Special A [DVD]"] {
            let reading = read_folder(name, &FolderHints::default(), &known, None);
            assert_eq!(reading.named, Named::Title, "{name}");
            assert!(!reading.derived && reading.holds.is_none(), "{name}");
        }
        let remade = read_folder(
            "Remake Our Voyage! Live Action",
            &FolderHints::default(),
            &known,
            None,
        );
        assert!(remade.derived);
    }

    #[test]
    fn a_group_in_square_brackets_is_no_part_of_the_name() {
        let unknown = |name: &str, title: &str| folder(name, title).unknown;
        assert_eq!(
            unknown("Iron Kestrel [Otto] [BD 720p]", "IRON KESTREL OTTO"),
            ""
        );
        assert_eq!(
            unknown("[Otto] Iron Kestrel Zero [BD]", "OTTO IRON KESTREL ZERO"),
            "zero"
        );
        assert_eq!(unknown("[Iron Kestrel Zero]", "IRON KESTREL ZERO"), "zero");
    }

    #[test]
    fn a_file_title_keeps_what_the_parser_set_aside() {
        let read = |variant: &str| read_file_titles(["IRON KESTREL", variant], &known());
        assert_eq!(read("IRON KESTREL ZERO").unknown, "zero");
        assert_eq!(read("IRON KESTREL 2").number, Some(2));
        assert_eq!(read("IRON KESTREL SP02").holds, Some(Holds::Outside));
        assert_eq!(read("IRON KESTREL MOVIE 02").holds, Some(Holds::Outside));
        assert_eq!(read("IRON KESTREL PV").holds, Some(Holds::Extra));
        assert_eq!(read("IRON KESTREL 2A TEMPORADA").season, Some(2));
        assert!(read("IRON KESTREL REMAKE").derived);
        assert_eq!(
            read("IRON KESTREL TV"),
            NameReading {
                named: Named::Title,
                ..Default::default()
            }
        );
        // Half of a known name is not another name.
        assert_eq!(read("OF IRON").unknown, "");
    }

    #[test]
    fn each_folder_name_is_read_once_however_many_paths_hold_it() {
        let mut chains = FolderChains::default();
        let mut reads = 0;
        for parents in ["a/b", "a/c", "a/b", "c/a", ""] {
            chains.facts(parents, |_| {
                reads += 1;
                NameReading::default()
            });
        }
        assert_eq!(reads, 3);
    }
}
