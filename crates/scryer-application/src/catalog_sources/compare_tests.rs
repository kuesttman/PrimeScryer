use std::collections::BTreeSet;

use chrono::TimeZone;

use super::*;
use crate::catalog_sources::domain::{AudioHints, OFFER_KEY_HEX_LEN, OfferKey};

const FILM: &str = "fake film";
const SHOW: &str = "fake show";
const OTHER: &str = "another fake film";

const A: &str = "title-a";
const B: &str = "title-b";
const C: &str = "title-c";
const D: &str = "title-d";
const E: &str = "title-e";
const F: &str = "title-f";
const S: &str = "series-s";
const T: &str = "series-t";
const E2: &str = "episode-1-2";
const E3: &str = "episode-1-3";
const E9: &str = "episode-3-9";
const GONE: &str = "title-gone";

const IMDB: &str = "tt1234567";

const LINKED_720: Possession = Possession::Linked {
    max_video_height: Some(720),
};
const LINKED_1080: Possession = Possession::Linked {
    max_video_height: Some(1_080),
};
const LINKED_NO_HEIGHT: Possession = Possession::Linked {
    max_video_height: None,
};

fn at() -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000, 0)
        .single()
        .expect("fixed instant")
}

fn with<V>(mut value: V, change: impl FnOnce(&mut V)) -> V {
    change(&mut value);
    value
}

fn offer(kind: OfferKind, title: &str) -> CatalogOffer {
    CatalogOffer {
        id: "offer-1".into(),
        snapshot_id: "snapshot-1".into(),
        source_id: "source-1".into(),
        ordinal: 1,
        offer_key: OfferKey::parse(&"a".repeat(OFFER_KEY_HEX_LEN)).expect("valid key"),
        key_version: 1,
        duplicate_ordinal: 1,
        kind,
        title_raw: "Fake Title".into(),
        title_normalized: title.into(),
        year: None,
        season_number: None,
        episode_number: None,
        group_title: None,
        tvg_id: None,
        tvg_name: None,
        resolution: Some(Resolution::P1080),
        video_codec: None,
        audio_hints: AudioHints::new(),
    }
}

/// A 1080p film offer from 2001.
fn film_offer() -> CatalogOffer {
    with(offer(OfferKind::Movie, FILM), |o| o.year = Some(2001))
}

/// A 1080p film offer from 2001 whose `tvg-id` is an IMDb id.
fn imdb_offer() -> CatalogOffer {
    with(film_offer(), |o| o.tvg_id = Some(IMDB.into()))
}

/// A 1080p offer of episode 2 of season 1.
fn episode_offer() -> CatalogOffer {
    with(offer(OfferKind::Episode, SHOW), |o| {
        o.season_number = Some(1);
        o.episode_number = Some(2);
    })
}

fn film(id: &str, year: Option<i64>, possession: Possession) -> LocalTitle {
    LocalTitle {
        title_id: id.into(),
        facet: MediaFacet::Movie,
        kind: LocalTitleKind::Movie,
        lookup_form: FILM.into(),
        year,
        imdb_id: None,
        possession,
        episodes: vec![],
    }
}

fn series(id: &str, facet: MediaFacet, episodes: Vec<LocalEpisode>) -> LocalTitle {
    LocalTitle {
        title_id: id.into(),
        facet,
        kind: LocalTitleKind::Series,
        lookup_form: SHOW.into(),
        year: None,
        imdb_id: None,
        possession: Possession::Unknown,
        episodes,
    }
}

fn episode(id: &str, season: i64, number: i64, possession: Possession) -> LocalEpisode {
    LocalEpisode {
        episode_id: id.into(),
        season_number: season,
        episode_number: number,
        possession,
    }
}

#[derive(Debug, Clone)]
struct Expect {
    verdict: MatchVerdict,
    reason: Option<&'static str>,
    confidence: i64,
    target: Option<&'static str>,
    episode: Option<&'static str>,
    facet: Option<MediaFacet>,
    candidates: &'static [(&'static str, i64, &'static str)],
    in_plan: bool,
    in_review: bool,
}

const EXPECT: Expect = Expect {
    verdict: MatchVerdict::Uncertain,
    reason: None,
    confidence: 0,
    target: None,
    episode: None,
    facet: None,
    candidates: &[],
    in_plan: false,
    in_review: false,
};

struct Case {
    name: &'static str,
    offer: CatalogOffer,
    facts: LocalFacts,
    decision: Option<OfferDecision<'static>>,
    policy: ComparePolicy,
    expect: Expect,
}

fn case(name: &'static str, offer: CatalogOffer, titles: Vec<LocalTitle>, expect: Expect) -> Case {
    Case {
        name,
        offer,
        facts: LocalFacts { titles },
        decision: None,
        policy: CATALOG_COMPARE_V1,
        expect,
    }
}

impl Case {
    fn decided(mut self, decision: OfferDecision<'static>) -> Self {
        self.decision = Some(decision);
        self
    }

    fn policy(mut self, change: impl FnOnce(&mut ComparePolicy)) -> Self {
        change(&mut self.policy);
        self
    }

    fn run(&self) -> MatchOutcome {
        compare(
            &CompareOffer::from_offer(&self.offer),
            &self.facts,
            self.decision,
            &self.policy,
        )
    }
}

const fn accept(title_id: &'static str) -> OfferDecision<'static> {
    OfferDecision::Accept {
        title_id,
        episode_id: None,
    }
}

const fn accept_episode(
    title_id: &'static str,
    episode_id: &'static str,
) -> OfferDecision<'static> {
    OfferDecision::Accept {
        title_id,
        episode_id: Some(episode_id),
    }
}

fn five_films_under_the_form() -> Vec<LocalTitle> {
    vec![
        film(A, Some(2001), LINKED_1080),
        film(B, None, LINKED_1080),
        film(C, None, LINKED_1080),
        film(D, None, LINKED_1080),
        film(E, None, LINKED_1080),
    ]
}

fn imdb_film_and_exact_film() -> Vec<LocalTitle> {
    vec![
        with(film(A, Some(2001), LINKED_1080), |t| {
            t.lookup_form = OTHER.into();
            t.imdb_id = Some(IMDB.into());
        }),
        film(B, Some(2001), LINKED_1080),
    ]
}

fn cases() -> Vec<Case> {
    use MatchVerdict::{Missing, NotInCatalog, Owned, Uncertain, VersionDiffers};
    use refusal::{
        COMPARE_AMBIGUOUS, COMPARE_EPISODE_UNKNOWN, COMPARE_KIND_UNKNOWN, COMPARE_LOW_CONFIDENCE,
        COMPARE_TARGET_REMOVED, COMPARE_TOO_MANY_CANDIDATES,
    };

    let owned_a = Expect {
        verdict: Owned,
        confidence: 95,
        target: Some(A),
        facet: Some(MediaFacet::Movie),
        candidates: &[(A, 95, evidence::TITLE_YEAR)],
        ..EXPECT
    };
    let series_with_e2 =
        |possession| series(S, MediaFacet::Series, vec![episode(E2, 1, 2, possession)]);

    vec![
        // Verdict table.
        case(
            "film owned at the same resolution",
            film_offer(),
            vec![film(A, Some(2001), LINKED_1080)],
            owned_a.clone(),
        ),
        case(
            "film owned, offer resolution lower",
            with(film_offer(), |o| o.resolution = Some(Resolution::P720)),
            vec![film(A, Some(2001), LINKED_1080)],
            owned_a.clone(),
        ),
        case(
            "film version differs, offer resolution higher",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                verdict: VersionDiffers,
                in_plan: true,
                ..owned_a.clone()
            },
        ),
        case(
            "film owned, offer without resolution",
            with(film_offer(), |o| o.resolution = None),
            vec![film(A, Some(2001), LINKED_720)],
            owned_a.clone(),
        ),
        case(
            "film owned, linked files without height",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            vec![film(A, Some(2001), LINKED_NO_HEIGHT)],
            owned_a.clone(),
        ),
        case(
            "film missing on the asserted fact",
            film_offer(),
            vec![film(A, Some(2001), Possession::NoLinkedFile)],
            Expect {
                verdict: Missing,
                in_plan: true,
                ..owned_a.clone()
            },
        ),
        case(
            "film with unknown possession is uncertain, never missing",
            film_offer(),
            vec![film(A, Some(2001), Possession::Unknown)],
            Expect {
                verdict: Uncertain,
                in_review: true,
                ..owned_a.clone()
            },
        ),
        case(
            "nothing local",
            film_offer(),
            vec![],
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        ),
        case(
            "only unrelated local titles",
            film_offer(),
            vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.lookup_form = OTHER.into();
            })],
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with a title under the form",
            offer(OfferKind::Unknown, FILM),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with nothing local",
            offer(OfferKind::Unknown, FILM),
            vec![],
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with a series under the form",
            offer(OfferKind::Unknown, SHOW),
            vec![series_with_e2(LINKED_1080)],
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: true,
                ..EXPECT
            },
        ),
        // Confidence table.
        case(
            "imdb of the tvg-id, title under another form",
            imdb_offer(),
            vec![with(film(A, Some(2001), Possession::NoLinkedFile), |t| {
                t.lookup_form = OTHER.into();
                t.imdb_id = Some(IMDB.into());
            })],
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, evidence::IMDB)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "imdb stored bare and unpadded",
            with(film_offer(), |o| o.tvg_id = Some("TT0123456".into())),
            vec![with(film(A, None, LINKED_1080), |t| {
                t.lookup_form = OTHER.into();
                t.imdb_id = Some("123456".into());
            })],
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, evidence::IMDB)],
                ..EXPECT
            },
        ),
        case(
            "imdb and form on the same title",
            imdb_offer(),
            vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb_id = Some(IMDB.into());
            })],
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, evidence::IMDB)],
                ..EXPECT
            },
        ),
        case(
            "same form, no year on the offer",
            with(film_offer(), |o| o.year = None),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, evidence::TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, no year on the title",
            film_offer(),
            vec![film(A, None, LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, evidence::TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, no year on either side",
            with(film_offer(), |o| o.year = None),
            vec![film(A, None, LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, evidence::TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, title one year later",
            film_offer(),
            vec![film(A, Some(2002), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, evidence::TITLE_YEAR_ADJACENT)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, title one year earlier",
            film_offer(),
            vec![film(A, Some(2000), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, evidence::TITLE_YEAR_ADJACENT)],
                in_review: true,
                ..EXPECT
            },
        ),
        // Hard conflicts.
        case(
            "years two apart drop the title",
            film_offer(),
            vec![film(A, Some(2003), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "years two apart beside an exact title",
            film_offer(),
            vec![
                film(A, Some(2001), LINKED_1080),
                film(B, Some(1999), LINKED_1080),
            ],
            owned_a.clone(),
        ),
        case(
            "film offer, series under the form",
            film_offer(),
            vec![with(series(A, MediaFacet::Series, vec![]), |t| {
                t.lookup_form = FILM.into();
            })],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "film whose kind does not fit its facet",
            film_offer(),
            vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.facet = MediaFacet::Series;
            })],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "anime film fits a film offer",
            film_offer(),
            vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.facet = MediaFacet::Anime;
            })],
            Expect {
                facet: Some(MediaFacet::Anime),
                ..owned_a.clone()
            },
        ),
        case(
            "different imdb drops the title",
            imdb_offer(),
            vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb_id = Some("tt7654321".into());
            })],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        // Automatic target threshold and lead.
        case(
            "best score 94 is low confidence",
            film_offer(),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 94,
                candidates: &[(A, 94, evidence::TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        )
        .policy(|p| p.scores.title_year = 94),
        case(
            "best score 95 is a target",
            film_offer(),
            vec![film(A, Some(2001), LINKED_1080)],
            owned_a.clone(),
        )
        .policy(|p| p.scores.title_year = 95),
        case(
            "lead of 5 is a target",
            imdb_offer(),
            imdb_film_and_exact_film(),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, evidence::IMDB), (B, 95, evidence::TITLE_YEAR)],
                ..EXPECT
            },
        ),
        case(
            "lead of 4 is ambiguous",
            imdb_offer(),
            imdb_film_and_exact_film(),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 99,
                candidates: &[(A, 99, evidence::IMDB), (B, 95, evidence::TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        )
        .policy(|p| p.scores.imdb = 99),
        case(
            "two exact titles are ambiguous",
            film_offer(),
            vec![
                film(B, Some(2001), LINKED_1080),
                film(A, Some(2001), LINKED_1080),
            ],
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 95,
                candidates: &[(A, 95, evidence::TITLE_YEAR), (B, 95, evidence::TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        ),
        // Titles under one form.
        case(
            "five titles under the form",
            film_offer(),
            five_films_under_the_form(),
            Expect {
                candidates: &[
                    (A, 95, evidence::TITLE_YEAR),
                    (B, 85, evidence::TITLE_YEAR_MISSING),
                    (C, 85, evidence::TITLE_YEAR_MISSING),
                    (D, 85, evidence::TITLE_YEAR_MISSING),
                    (E, 85, evidence::TITLE_YEAR_MISSING),
                ],
                ..owned_a.clone()
            },
        ),
        case(
            "six titles under the form",
            film_offer(),
            with(five_films_under_the_form(), |titles| {
                titles.push(film(F, None, LINKED_1080));
            }),
            Expect {
                reason: Some(COMPARE_TOO_MANY_CANDIDATES),
                confidence: 95,
                candidates: &[
                    (A, 95, evidence::TITLE_YEAR),
                    (B, 85, evidence::TITLE_YEAR_MISSING),
                    (C, 85, evidence::TITLE_YEAR_MISSING),
                    (D, 85, evidence::TITLE_YEAR_MISSING),
                    (E, 85, evidence::TITLE_YEAR_MISSING),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "six titles under the form, one with the imdb",
            imdb_offer(),
            with(five_films_under_the_form(), |titles| {
                titles.push(film(F, None, LINKED_1080));
                if let Some(first) = titles.first_mut() {
                    first.imdb_id = Some(IMDB.into());
                }
            }),
            Expect {
                reason: Some(COMPARE_TOO_MANY_CANDIDATES),
                confidence: 100,
                candidates: &[
                    (A, 100, evidence::IMDB),
                    (B, 85, evidence::TITLE_YEAR_MISSING),
                    (C, 85, evidence::TITLE_YEAR_MISSING),
                    (D, 85, evidence::TITLE_YEAR_MISSING),
                    (E, 85, evidence::TITLE_YEAR_MISSING),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "six conflicting titles under the form still count",
            film_offer(),
            [A, B, C, D, E, F]
                .into_iter()
                .map(|id| film(id, Some(2010), LINKED_1080))
                .collect(),
            Expect {
                reason: Some(COMPARE_TOO_MANY_CANDIDATES),
                in_review: true,
                ..EXPECT
            },
        ),
        // Decision precedence.
        case(
            "accept, target owned",
            film_offer(),
            vec![with(film(A, None, LINKED_1080), |t| {
                t.lookup_form = OTHER.into();
            })],
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                ..EXPECT
            },
        )
        .decided(accept(A)),
        case(
            "accept, target missing",
            film_offer(),
            vec![film(A, Some(2001), Possession::NoLinkedFile)],
            Expect {
                verdict: Missing,
                confidence: 100,
                in_plan: true,
                ..owned_a.clone()
            },
        )
        .decided(accept(A)),
        case(
            "accept, target version differs",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                verdict: VersionDiffers,
                confidence: 100,
                in_plan: true,
                ..owned_a.clone()
            },
        )
        .decided(accept(A)),
        case(
            "accept, target possession unknown",
            film_offer(),
            vec![film(A, Some(2001), Possession::Unknown)],
            Expect {
                verdict: Uncertain,
                confidence: 100,
                ..owned_a.clone()
            },
        )
        .decided(accept(A)),
        case(
            "accept overrides the heuristic target",
            film_offer(),
            vec![
                film(A, Some(2001), LINKED_1080),
                with(film(B, None, Possession::NoLinkedFile), |t| {
                    t.lookup_form = OTHER.into();
                }),
            ],
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(B),
                in_plan: true,
                ..owned_a.clone()
            },
        )
        .decided(accept(B)),
        case(
            "accept, target removed",
            film_offer(),
            vec![film(A, Some(2001), Possession::NoLinkedFile)],
            Expect {
                reason: Some(COMPARE_TARGET_REMOVED),
                candidates: &[(A, 95, evidence::TITLE_YEAR)],
                ..EXPECT
            },
        )
        .decided(accept(GONE)),
        case(
            "accept, episode by id",
            episode_offer(),
            vec![series(
                S,
                MediaFacet::Series,
                vec![episode(E9, 3, 9, Possession::NoLinkedFile)],
            )],
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(S),
                episode: Some(E9),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 0, evidence::SERIES_WITHOUT_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        )
        .decided(accept_episode(S, E9)),
        case(
            "accept, episode removed",
            episode_offer(),
            vec![series_with_e2(LINKED_1080)],
            Expect {
                reason: Some(COMPARE_TARGET_REMOVED),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept_episode(S, E9)),
        case(
            "accept series, the offer's episode",
            episode_offer(),
            vec![series_with_e2(LINKED_1080)],
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept(S)),
        case(
            "accept series without the offer's episode",
            episode_offer(),
            vec![series(S, MediaFacet::Series, vec![])],
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                confidence: 100,
                target: Some(S),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 0, evidence::SERIES_WITHOUT_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept(S)),
        case(
            "reject over a missing target",
            film_offer(),
            vec![film(A, Some(2001), Possession::NoLinkedFile)],
            Expect {
                verdict: NotInCatalog,
                confidence: 100,
                candidates: &[(A, 95, evidence::TITLE_YEAR)],
                ..EXPECT
            },
        )
        .decided(OfferDecision::Reject),
        case(
            "reject with nothing local",
            film_offer(),
            vec![],
            Expect {
                verdict: NotInCatalog,
                confidence: 100,
                ..EXPECT
            },
        )
        .decided(OfferDecision::Reject),
        case(
            "ignore keeps missing out of the plan",
            film_offer(),
            vec![film(A, Some(2001), Possession::NoLinkedFile)],
            Expect {
                verdict: Missing,
                ..owned_a.clone()
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps version differs out of the plan",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            vec![film(A, Some(2001), LINKED_1080)],
            Expect {
                verdict: VersionDiffers,
                ..owned_a.clone()
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps uncertain out of review",
            film_offer(),
            vec![film(A, Some(2002), LINKED_1080)],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, evidence::TITLE_YEAR_ADJACENT)],
                ..EXPECT
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps owned",
            film_offer(),
            vec![film(A, Some(2001), LINKED_1080)],
            owned_a.clone(),
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps not in catalog",
            film_offer(),
            vec![],
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        )
        .decided(OfferDecision::Ignore),
        // Episodes.
        case(
            "single series has the episode at a lower resolution",
            episode_offer(),
            vec![series_with_e2(LINKED_720)],
            Expect {
                verdict: VersionDiffers,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "single anime series has the episode",
            episode_offer(),
            vec![series(
                S,
                MediaFacet::Anime,
                vec![episode(E2, 1, 2, LINKED_1080)],
            )],
            Expect {
                verdict: Owned,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Anime),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                ..EXPECT
            },
        ),
        case(
            "single series, episode without a linked file",
            episode_offer(),
            vec![series_with_e2(Possession::NoLinkedFile)],
            Expect {
                verdict: Missing,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "single series, episode possession unknown",
            episode_offer(),
            vec![series_with_e2(Possession::Unknown)],
            Expect {
                verdict: Uncertain,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, evidence::SERIES_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "single series without the episode",
            episode_offer(),
            vec![series(
                S,
                MediaFacet::Series,
                vec![episode(E3, 1, 3, LINKED_1080)],
            )],
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                candidates: &[(S, 0, evidence::SERIES_WITHOUT_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer without a season",
            with(episode_offer(), |o| o.season_number = None),
            vec![series_with_e2(LINKED_1080)],
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                candidates: &[(S, 0, evidence::SERIES_WITHOUT_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "two series under the form, both with the episode",
            episode_offer(),
            vec![
                series(T, MediaFacet::Series, vec![episode(E3, 1, 2, LINKED_1080)]),
                series_with_e2(LINKED_1080),
            ],
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 95,
                candidates: &[
                    (S, 95, evidence::SERIES_EPISODE),
                    (T, 95, evidence::SERIES_EPISODE),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "two series under the form, one with the episode",
            episode_offer(),
            vec![
                series(T, MediaFacet::Anime, vec![]),
                series_with_e2(Possession::NoLinkedFile),
            ],
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 95,
                candidates: &[
                    (S, 95, evidence::SERIES_EPISODE),
                    (T, 0, evidence::SERIES_WITHOUT_EPISODE),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer, film under the form",
            episode_offer(),
            vec![with(film(A, None, LINKED_1080), |t| {
                t.lookup_form = SHOW.into();
            })],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer, series years two apart",
            with(episode_offer(), |o| o.year = Some(2001)),
            vec![with(series_with_e2(LINKED_1080), |t| t.year = Some(2010))],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer, series found only by imdb",
            with(episode_offer(), |o| o.tvg_id = Some(IMDB.into())),
            vec![with(series_with_e2(LINKED_1080), |t| {
                t.lookup_form = OTHER.into();
                t.imdb_id = Some(IMDB.into());
            })],
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                in_review: true,
                ..EXPECT
            },
        ),
    ]
}

fn candidate_triples(outcome: &MatchOutcome) -> Vec<(&str, i64, &str)> {
    outcome
        .candidates
        .iter()
        .map(|c| (c.title_id.as_str(), c.score, c.reason.as_str()))
        .collect()
}

#[test]
fn every_case_matches_the_tables() {
    for case in cases() {
        let name = case.name;
        let outcome = case.run();
        let expect = &case.expect;
        assert_eq!(outcome.verdict, expect.verdict, "{name}: verdict");
        assert_eq!(outcome.reason_code, expect.reason, "{name}: reason");
        assert_eq!(outcome.confidence, expect.confidence, "{name}: confidence");
        assert_eq!(
            outcome.target_title_id.as_deref(),
            expect.target,
            "{name}: target"
        );
        assert_eq!(
            outcome.target_episode_id.as_deref(),
            expect.episode,
            "{name}: episode"
        );
        assert_eq!(outcome.target_facet, expect.facet, "{name}: facet");
        assert_eq!(
            candidate_triples(&outcome),
            expect.candidates.to_vec(),
            "{name}: candidates"
        );
        assert_eq!(
            outcome.decision,
            case.decision.map(OfferDecision::kind),
            "{name}: decision"
        );
        assert_eq!(outcome.in_plan, expect.in_plan, "{name}: in_plan");
        assert_eq!(outcome.in_review, expect.in_review, "{name}: in_review");
    }
}

#[test]
fn review_and_plan_follow_the_decision_rules_in_every_case() {
    for case in cases() {
        let name = case.name;
        let outcome = case.run();
        let uncertain = outcome.verdict == MatchVerdict::Uncertain;
        let plannable = matches!(
            outcome.verdict,
            MatchVerdict::Missing | MatchVerdict::VersionDiffers
        );
        let set_aside = matches!(
            case.decision,
            Some(OfferDecision::Reject | OfferDecision::Ignore)
        );
        assert_eq!(
            outcome.in_review,
            uncertain && case.decision.is_none(),
            "{name}"
        );
        assert_eq!(outcome.in_plan, plannable && !set_aside, "{name}");
        assert!(!(outcome.in_plan && outcome.in_review), "{name}");
        if outcome.reason_code.is_some() {
            assert!(uncertain, "{name}: only uncertain carries a reason");
        }
        if outcome.target_episode_id.is_some() {
            assert!(outcome.target_title_id.is_some(), "{name}");
        }
    }
}

#[test]
fn every_case_makes_a_valid_row() {
    for case in cases() {
        let name = case.name;
        let row = case.run().into_row(&case.offer, 3, &case.policy, at());
        assert_eq!(row.validate(), Ok(()), "{name}");
        assert_eq!(row.offer_id, case.offer.id, "{name}");
        assert_eq!(row.snapshot_id, case.offer.snapshot_id, "{name}");
        assert_eq!(row.offer_key, case.offer.offer_key, "{name}");
        assert_eq!(row.sort_key, case.offer.title_normalized, "{name}");
        assert_eq!(row.comparison_run, 3, "{name}");
        assert_eq!(row.policy_version, POLICY_VERSION, "{name}");
        assert_eq!(
            row.target_facet.as_deref(),
            case.expect.facet.as_ref().map(MediaFacet::as_str),
            "{name}"
        );
    }
}

#[test]
fn the_cases_reach_every_verdict_reason_and_evidence() {
    let mut verdicts = BTreeSet::new();
    let mut reasons = BTreeSet::new();
    let mut evidence_codes = BTreeSet::new();
    for case in cases() {
        let outcome = case.run();
        verdicts.insert(outcome.verdict);
        reasons.extend(outcome.reason_code);
        for candidate in &outcome.candidates {
            evidence_codes.insert(candidate.reason.clone());
        }
    }
    assert_eq!(
        verdicts,
        MatchVerdict::ALL.iter().copied().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        reasons,
        refusal::COMPARE_REASONS
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(
        evidence_codes,
        evidence::ALL
            .iter()
            .map(|code| (*code).to_owned())
            .collect::<BTreeSet<_>>()
    );
}

#[test]
fn candidates_order_ties_by_title_id_and_keep_five() {
    let ties = ["title-e", "title-b", "title-d", "title-a", "title-c"]
        .into_iter()
        .map(|id| film(id, None, LINKED_1080));
    let by_imdb = with(film("title-z", Some(2001), LINKED_1080), |t| {
        t.lookup_form = OTHER.into();
        t.imdb_id = Some(IMDB.into());
    });
    let facts = LocalFacts {
        titles: ties.chain(std::iter::once(by_imdb)).collect(),
    };
    let offer = imdb_offer();
    let outcome = compare(
        &CompareOffer::from_offer(&offer),
        &facts,
        None,
        &CATALOG_COMPARE_V1,
    );
    assert_eq!(
        candidate_triples(&outcome),
        vec![
            ("title-z", 100, evidence::IMDB),
            ("title-a", 85, evidence::TITLE_YEAR_MISSING),
            ("title-b", 85, evidence::TITLE_YEAR_MISSING),
            ("title-c", 85, evidence::TITLE_YEAR_MISSING),
            ("title-d", 85, evidence::TITLE_YEAR_MISSING),
        ]
    );
    assert_eq!(outcome.verdict, MatchVerdict::Owned);
    assert_eq!(outcome.target_title_id.as_deref(), Some("title-z"));
}

#[test]
fn a_policy_never_keeps_more_than_the_column_allows() {
    let offer = film_offer();
    let facts = LocalFacts {
        titles: five_films_under_the_form(),
    };
    let wide = with(CATALOG_COMPARE_V1, |p| p.max_candidates = 50);
    let outcome = compare(&CompareOffer::from_offer(&offer), &facts, None, &wide);
    assert_eq!(outcome.candidates.len(), MAX_CANDIDATES);
    let narrow = with(CATALOG_COMPARE_V1, |p| p.max_candidates = 2);
    let outcome = compare(&CompareOffer::from_offer(&offer), &facts, None, &narrow);
    assert_eq!(
        candidate_triples(&outcome),
        vec![
            (A, 95, evidence::TITLE_YEAR),
            (B, 85, evidence::TITLE_YEAR_MISSING)
        ]
    );
}

#[test]
fn permuting_the_facts_does_not_change_the_outcome() {
    for case in cases() {
        let name = case.name;
        let expected = case.run();
        let count = case.facts.titles.len();
        let mut orders = vec![with(case.facts.titles.clone(), |t| t.reverse())];
        for shift in 1..count {
            orders.push(with(case.facts.titles.clone(), |t| t.rotate_left(shift)));
        }
        for titles in orders {
            let titles = titles
                .into_iter()
                .map(|title| with(title, |t| t.episodes.reverse()))
                .collect();
            let outcome = compare(
                &CompareOffer::from_offer(&case.offer),
                &LocalFacts { titles },
                case.decision,
                &case.policy,
            );
            assert_eq!(outcome, expected, "{name}");
        }
    }
}

#[test]
fn the_same_input_gives_the_same_outcome() {
    for case in cases() {
        assert_eq!(case.run(), case.run(), "{}", case.name);
    }
}

#[test]
fn policy_v1_holds_the_numbers_of_the_model() {
    let policy = ComparePolicy::default();
    assert_eq!(policy, CATALOG_COMPARE_V1);
    assert_eq!(policy.version, "catalog-compare-v1");
    assert_eq!(policy.scores.imdb, 100);
    assert_eq!(policy.scores.title_year, 95);
    assert_eq!(policy.scores.title_year_missing, 85);
    assert_eq!(policy.scores.title_year_adjacent, 80);
    assert_eq!(policy.scores.series_episode, 95);
    assert_eq!(policy.auto_target_min_score, 95);
    assert_eq!(policy.auto_target_min_lead, 5);
    assert_eq!(policy.max_candidates, 5);
    assert_eq!(policy.too_many_titles, 6);
}

#[test]
fn evidence_codes_are_distinct_area_names_that_fit_the_column() {
    let distinct: BTreeSet<_> = evidence::ALL.iter().collect();
    assert_eq!(distinct.len(), evidence::ALL.len());
    for code in evidence::ALL {
        assert!(code.starts_with("CATALOG_COMPARE_"), "{code}");
        assert!(
            code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'),
            "{code}"
        );
        assert!(code.len() <= refusal::MAX_COMPARE_REASON_CHARS, "{code}");
        assert!(!refusal::ALL.contains(code), "{code}");
    }
}

#[test]
fn five_candidates_with_the_longest_ids_and_codes_fit_the_column() {
    let longest = evidence::ALL
        .iter()
        .copied()
        .max_by_key(|code| code.len())
        .expect("codes");
    let candidates: Vec<MatchCandidate> = (0..MAX_CANDIDATES)
        .map(|index| MatchCandidate {
            title_id: format!("{index}").repeat(64),
            score: 100,
            reason: longest.to_owned(),
        })
        .collect();
    assert!(MatchCandidate::encode_all(&candidates).is_ok());
}

#[test]
fn offer_imdb_ids_come_only_from_an_exact_tvg_id() {
    assert_eq!(
        offer_imdb_id(Some("tt1234567")).as_deref(),
        Some("tt1234567")
    );
    assert_eq!(
        offer_imdb_id(Some(" TT0123456 ")).as_deref(),
        Some("tt0123456")
    );
    assert_eq!(
        offer_imdb_id(Some("tt12345678")).as_deref(),
        Some("tt12345678")
    );
    for not_imdb in [
        None,
        Some(""),
        Some("1234567"),
        Some("tt123456"),
        Some("tt12345678901"),
        Some("tt0000000"),
        Some("tt123456x"),
        Some("channel.example"),
        Some("imdb-tt1234567"),
    ] {
        assert_eq!(offer_imdb_id(not_imdb), None, "{not_imdb:?}");
    }
}

#[test]
fn decisions_read_from_stored_rows() {
    let row = |decision, target_title_id: Option<&str>, target_episode_id: Option<&str>| {
        CatalogReviewDecision {
            source_id: "source-1".into(),
            offer_key: OfferKey::parse(&"b".repeat(OFFER_KEY_HEX_LEN)).expect("valid key"),
            key_version: 1,
            decision,
            target_title_id: target_title_id.map(str::to_owned),
            target_episode_id: target_episode_id.map(str::to_owned),
            offer_title: FILM.into(),
            decided_by_user_id: "user-1".into(),
            decided_at: at(),
        }
    };
    let accepted = row(ReviewDecision::Accept, Some(S), Some(E2));
    assert_eq!(
        OfferDecision::from_row(&accepted),
        Some(accept_episode(S, E2))
    );
    let accepted = row(ReviewDecision::Accept, Some(A), None);
    assert_eq!(OfferDecision::from_row(&accepted), Some(accept(A)));
    let rejected = row(ReviewDecision::Reject, None, None);
    assert_eq!(
        OfferDecision::from_row(&rejected),
        Some(OfferDecision::Reject)
    );
    let ignored = row(ReviewDecision::Ignore, None, None);
    assert_eq!(
        OfferDecision::from_row(&ignored),
        Some(OfferDecision::Ignore)
    );
    let broken = row(ReviewDecision::Accept, None, None);
    assert_eq!(OfferDecision::from_row(&broken), None);
    for decision in ReviewDecision::ALL {
        let kind = match decision {
            ReviewDecision::Accept => accept(A).kind(),
            ReviewDecision::Reject => OfferDecision::Reject.kind(),
            ReviewDecision::Ignore => OfferDecision::Ignore.kind(),
        };
        assert_eq!(kind, *decision);
    }
}

#[test]
fn compared_fields_come_from_the_stored_offer() {
    let stored = with(episode_offer(), |o| {
        o.year = Some(2001);
        o.tvg_id = Some(IMDB.into());
    });
    let compared = CompareOffer::from_offer(&stored);
    assert_eq!(compared.kind, OfferKind::Episode);
    assert_eq!(compared.title_normalized, SHOW);
    assert_eq!(compared.year, Some(2001));
    assert_eq!(compared.season_number, Some(1));
    assert_eq!(compared.episode_number, Some(2));
    assert_eq!(compared.tvg_id, Some(IMDB));
    assert_eq!(compared.resolution, Some(Resolution::P1080));
}
