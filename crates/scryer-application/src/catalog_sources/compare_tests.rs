use std::collections::BTreeSet;

use chrono::TimeZone;

use super::*;
use crate::catalog_sources::domain::{AudioHints, OFFER_KEY_HEX_LEN, OfferKey};

const FILM: &str = "fake film";
const SHOW: &str = "fake show";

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
    max_resolution: Some(Resolution::P720),
};
const LINKED_1080: Possession = Possession::Linked {
    max_resolution: Some(Resolution::P1080),
};
const LINKED_NO_CLASS: Possession = Possession::Linked {
    max_resolution: None,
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

/// The relation the collector records for a title whose stored IMDb id is
/// `stored`, against an offer with [`IMDB`].
fn imdb_of(stored: &str) -> ImdbRelation {
    ImdbKeys::from_tvg_id(Some(IMDB))
        .expect("offer id")
        .relation(Some(stored))
}

/// A film under the offer's lookup form.
fn film(id: &str, year: Option<i64>, possession: Possession) -> LocalTitle {
    LocalTitle {
        title_id: id.into(),
        facet: MediaFacet::Movie,
        kind: LocalTitleKind::Movie,
        under_form: true,
        imdb: ImdbRelation::Absent,
        year,
        possession,
        episodes: vec![],
    }
}

/// A film found only by the offer's IMDb id.
fn film_by_imdb(id: &str, year: Option<i64>, possession: Possession) -> LocalTitle {
    with(film(id, year, possession), |t| {
        t.under_form = false;
        t.imdb = ImdbRelation::Same;
    })
}

/// A film found neither way, as an accepted target is.
fn film_elsewhere(id: &str, possession: Possession) -> LocalTitle {
    with(film(id, None, possession), |t| t.under_form = false)
}

/// A series under the offer's lookup form.
fn series(id: &str, facet: MediaFacet, episodes: Vec<LocalEpisode>) -> LocalTitle {
    LocalTitle {
        title_id: id.into(),
        facet,
        kind: LocalTitleKind::Series,
        under_form: true,
        imdb: ImdbRelation::Absent,
        year: None,
        possession: Possession::Unknown,
        episodes,
    }
}

fn series_with_e2(possession: Possession) -> LocalTitle {
    series(S, MediaFacet::Series, vec![episode(E2, 1, 2, possession)])
}

fn episode(id: &str, season: i64, number: i64, possession: Possession) -> LocalEpisode {
    LocalEpisode {
        episode_id: id.into(),
        season_number: season,
        episode_number: number,
        release_numbers: None,
        possession,
    }
}

/// Facts whose counts are exactly the listed titles, below the cap.
fn listed(titles: Vec<LocalTitle>) -> LocalFacts {
    let under_form = titles.iter().filter(|t| t.under_form).count();
    let with_imdb = titles
        .iter()
        .filter(|t| t.imdb == ImdbRelation::Same)
        .count();
    LocalFacts::new(titles, under_form, with_imdb).expect("consistent facts")
}

/// Facts with the collector's own counts.
fn counted(titles: Vec<LocalTitle>, under_form: usize, with_imdb: usize) -> LocalFacts {
    LocalFacts::new(titles, under_form, with_imdb).expect("consistent facts")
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

fn case(name: &'static str, offer: CatalogOffer, facts: LocalFacts, expect: Expect) -> Case {
    Case {
        name,
        offer,
        facts,
        decision: None,
        policy: CATALOG_COMPARE_V3,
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

fn cases() -> Vec<Case> {
    use MatchVerdict::{Missing, NotInCatalog, Owned, Uncertain, VersionDiffers};
    use refusal::{
        COMPARE_AMBIGUOUS, COMPARE_EPISODE_UNKNOWN, COMPARE_KIND_UNKNOWN, COMPARE_LOW_CONFIDENCE,
        COMPARE_POSSESSION_UNKNOWN, COMPARE_TARGET_REMOVED, COMPARE_TOO_MANY_CANDIDATES,
        EVIDENCE_IMDB, EVIDENCE_SERIES_EPISODE, EVIDENCE_SERIES_WITHOUT_EPISODE,
        EVIDENCE_TITLE_YEAR, EVIDENCE_TITLE_YEAR_ADJACENT, EVIDENCE_TITLE_YEAR_MISSING,
    };

    let owned_a = Expect {
        verdict: Owned,
        confidence: 95,
        target: Some(A),
        facet: Some(MediaFacet::Movie),
        candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
        ..EXPECT
    };
    let not_in_catalog = Expect {
        verdict: NotInCatalog,
        ..EXPECT
    };
    let too_many = Expect {
        reason: Some(COMPARE_TOO_MANY_CANDIDATES),
        ..EXPECT
    };

    vec![
        // Verdict table.
        case(
            "film owned at the same resolution",
            film_offer(),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            owned_a.clone(),
        ),
        case(
            "film owned, offer resolution lower",
            with(film_offer(), |o| o.resolution = Some(Resolution::P720)),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            owned_a.clone(),
        ),
        case(
            "film version differs, offer resolution higher",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                verdict: VersionDiffers,
                in_plan: true,
                ..owned_a.clone()
            },
        ),
        case(
            "film owned, offer without resolution",
            with(film_offer(), |o| o.resolution = None),
            listed(vec![film(A, Some(2001), LINKED_720)]),
            owned_a.clone(),
        ),
        case(
            "film owned, linked files without a class",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            listed(vec![film(A, Some(2001), LINKED_NO_CLASS)]),
            owned_a.clone(),
        ),
        case(
            "1920x800 file is 1080p and owns a 1080p offer",
            film_offer(),
            listed(vec![film(
                A,
                Some(2001),
                Possession::Linked {
                    max_resolution: resolution_class(Some(1_920), Some(800)),
                },
            )]),
            owned_a.clone(),
        ),
        case(
            "2560x1440 file differs from a 2160p offer",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            listed(vec![film(
                A,
                Some(2001),
                Possession::Linked {
                    max_resolution: resolution_class(Some(2_560), Some(1_440)),
                },
            )]),
            Expect {
                verdict: VersionDiffers,
                in_plan: true,
                ..owned_a.clone()
            },
        ),
        case(
            "film missing on the asserted fact",
            film_offer(),
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                verdict: Missing,
                in_plan: true,
                ..owned_a.clone()
            },
        ),
        case(
            "film with unknown possession is uncertain, never missing",
            film_offer(),
            listed(vec![film(A, Some(2001), Possession::Unknown)]),
            Expect {
                verdict: Uncertain,
                reason: Some(COMPARE_POSSESSION_UNKNOWN),
                in_review: true,
                ..owned_a.clone()
            },
        ),
        case(
            "nothing local",
            film_offer(),
            listed(vec![]),
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        ),
        case(
            "only a title found neither way",
            film_offer(),
            listed(vec![film_elsewhere(A, LINKED_1080)]),
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with a title under the form",
            offer(OfferKind::Unknown, FILM),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                candidates: &[(A, 85, EVIDENCE_TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with nothing local",
            offer(OfferKind::Unknown, FILM),
            listed(vec![]),
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: false,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with only a series under the form stays out of review",
            offer(OfferKind::Unknown, SHOW),
            listed(vec![series_with_e2(LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: false,
                ..EXPECT
            },
        ),
        case(
            "kind unknown with only a year conflict stays out of review",
            with(offer(OfferKind::Unknown, FILM), |o| o.year = Some(2021)),
            listed(vec![film(A, Some(2010), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_KIND_UNKNOWN),
                in_review: false,
                ..EXPECT
            },
        ),
        // Confidence table.
        case(
            "imdb of the tvg-id, title under another form",
            imdb_offer(),
            listed(vec![film_by_imdb(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "imdb stored without the prefix",
            imdb_offer(),
            listed(vec![with(film(A, None, LINKED_1080), |t| {
                t.under_form = false;
                t.imdb = imdb_of("1234567");
            })]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                ..EXPECT
            },
        ),
        case(
            "imdb stored in capitals",
            imdb_offer(),
            listed(vec![with(film(A, None, LINKED_1080), |t| {
                t.under_form = false;
                t.imdb = imdb_of("TT1234567");
            })]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                ..EXPECT
            },
        ),
        case(
            "imdb stored with a trailing space is another id",
            imdb_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb = imdb_of("tt1234567 ");
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "imdb stored with a trailing tab is another id",
            imdb_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb = imdb_of("tt1234567\t");
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "imdb with the zeros dropped is another id",
            with(film_offer(), |o| o.tvg_id = Some("tt0123456".into())),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb = ImdbKeys::from_tvg_id(Some("tt0123456"))
                    .expect("offer id")
                    .relation(Some("123456"));
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "imdb and form on the same title",
            imdb_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb = ImdbRelation::Same;
            })]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                ..EXPECT
            },
        ),
        case(
            "same form, no year on the offer",
            with(film_offer(), |o| o.year = None),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, EVIDENCE_TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, no year on the title",
            film_offer(),
            listed(vec![film(A, None, LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, EVIDENCE_TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, no year on either side",
            with(film_offer(), |o| o.year = None),
            listed(vec![film(A, None, LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 85,
                candidates: &[(A, 85, EVIDENCE_TITLE_YEAR_MISSING)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, title one year later",
            film_offer(),
            listed(vec![film(A, Some(2002), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, EVIDENCE_TITLE_YEAR_ADJACENT)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "same form, title one year earlier",
            film_offer(),
            listed(vec![film(A, Some(2000), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, EVIDENCE_TITLE_YEAR_ADJACENT)],
                in_review: true,
                ..EXPECT
            },
        ),
        // Hard conflicts drop the title; without surviving candidates the offer
        // is not_in_catalog and stays out of review.
        case(
            "years two apart drop the title",
            film_offer(),
            listed(vec![film(A, Some(2003), LINKED_1080)]),
            not_in_catalog.clone(),
        ),
        case(
            "years five apart drop the title",
            with(film_offer(), |o| o.year = Some(2021)),
            listed(vec![film(A, Some(2016), LINKED_1080)]),
            not_in_catalog.clone(),
        ),
        case(
            "years two apart beside an exact title",
            film_offer(),
            listed(vec![
                film(A, Some(2001), LINKED_1080),
                film(B, Some(1999), LINKED_1080),
            ]),
            owned_a.clone(),
        ),
        case(
            "film offer, series under the form",
            film_offer(),
            listed(vec![series(A, MediaFacet::Series, vec![])]),
            not_in_catalog.clone(),
        ),
        case(
            "film whose kind does not fit its facet",
            film_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.facet = MediaFacet::Series;
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "anime film fits a film offer",
            film_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.facet = MediaFacet::Anime;
            })]),
            Expect {
                facet: Some(MediaFacet::Anime),
                ..owned_a.clone()
            },
        ),
        case(
            "different imdb drops the title",
            imdb_offer(),
            listed(vec![with(film(A, Some(2001), LINKED_1080), |t| {
                t.imdb = imdb_of("tt7654321");
            })]),
            not_in_catalog.clone(),
        ),
        // Contradicting IMDb id.
        case(
            "a dropped film with the offer's imdb blocks the form winner",
            imdb_offer(),
            listed(vec![
                film(A, Some(2001), LINKED_1080),
                film_by_imdb(B, Some(1990), LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 95,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "a series with the offer's imdb blocks the form winner",
            imdb_offer(),
            listed(vec![
                film(A, Some(2001), Possession::NoLinkedFile),
                with(series(B, MediaFacet::Series, vec![]), |t| {
                    t.under_form = false;
                    t.imdb = ImdbRelation::Same;
                }),
            ]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 95,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "other films with the imdb block the imdb winner",
            imdb_offer(),
            listed(vec![
                film_by_imdb(A, Some(2001), Possession::NoLinkedFile),
                film_by_imdb(B, Some(1990), LINKED_1080),
                film_by_imdb(C, Some(1990), LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 100,
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "two films tied on the offer's imdb are ambiguous",
            imdb_offer(),
            listed(vec![
                film_by_imdb(A, Some(2001), LINKED_1080),
                film_by_imdb(B, None, LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 100,
                candidates: &[(A, 100, EVIDENCE_IMDB), (B, 100, EVIDENCE_IMDB)],
                in_review: true,
                ..EXPECT
            },
        ),
        // Automatic target threshold and lead.
        case(
            "best score 94 is low confidence",
            film_offer(),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 94,
                candidates: &[(A, 94, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        )
        .policy(|p| p.title_year = Score::new(94)),
        case(
            "a missing year scored 95 is a target",
            with(film_offer(), |o| o.year = None),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR_MISSING)],
                ..owned_a.clone()
            },
        )
        .policy(|p| p.title_year_missing = Score::new(95)),
        case(
            "lead of 5 is a target",
            imdb_offer(),
            listed(vec![
                film_by_imdb(A, Some(2001), LINKED_1080),
                film(B, Some(2001), LINKED_1080),
            ]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 100, EVIDENCE_IMDB), (B, 95, EVIDENCE_TITLE_YEAR)],
                ..EXPECT
            },
        ),
        case(
            "lead of 4 is ambiguous",
            imdb_offer(),
            listed(vec![
                film_by_imdb(A, Some(2001), LINKED_1080),
                film(B, Some(2001), LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 99,
                candidates: &[(A, 99, EVIDENCE_IMDB), (B, 95, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        )
        .policy(|p| p.imdb = Score::new(99)),
        case(
            "two exact titles are ambiguous",
            film_offer(),
            listed(vec![
                film(B, Some(2001), LINKED_1080),
                film(A, Some(2001), LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 95,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR), (B, 95, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..EXPECT
            },
        ),
        // Titles per lookup form and per IMDb id.
        case(
            "five titles under the form",
            film_offer(),
            listed(five_films_under_the_form()),
            Expect {
                candidates: &[
                    (A, 95, EVIDENCE_TITLE_YEAR),
                    (B, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (C, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (D, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (E, 85, EVIDENCE_TITLE_YEAR_MISSING),
                ],
                ..owned_a.clone()
            },
        ),
        case(
            "six titles under the form",
            film_offer(),
            listed(with(five_films_under_the_form(), |titles| {
                titles.push(film(F, None, LINKED_1080));
            })),
            Expect {
                candidates: &[
                    (A, 95, EVIDENCE_TITLE_YEAR),
                    (B, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (C, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (D, 85, EVIDENCE_TITLE_YEAR_MISSING),
                    (E, 85, EVIDENCE_TITLE_YEAR_MISSING),
                ],
                in_review: true,
                ..too_many.clone()
            },
        ),
        case(
            "six counted under the form, fewer brought",
            film_offer(),
            counted(vec![film(A, Some(2001), Possession::NoLinkedFile)], 6, 0),
            Expect {
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                in_review: true,
                ..too_many.clone()
            },
        ),
        case(
            "six conflicting titles under the form become not_in_catalog",
            film_offer(),
            listed(
                [A, B, C, D, E, F]
                    .into_iter()
                    .map(|id| film(id, Some(2010), LINKED_1080))
                    .collect(),
            ),
            not_in_catalog.clone(),
        ),
        case(
            "six titles counted under the form with zero eligible returned becomes not_in_catalog",
            film_offer(),
            counted(vec![], 6, 0),
            not_in_catalog.clone(),
        ),
        case(
            "six titles with the offer's imdb",
            imdb_offer(),
            listed(vec![
                film_by_imdb(A, Some(2001), Possession::NoLinkedFile),
                film_by_imdb(B, Some(1990), LINKED_1080),
                film_by_imdb(C, Some(1990), LINKED_1080),
                film_by_imdb(D, Some(1990), LINKED_1080),
                film_by_imdb(E, Some(1990), LINKED_1080),
                film_by_imdb(F, Some(1990), LINKED_1080),
            ]),
            Expect {
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                in_review: true,
                ..too_many.clone()
            },
        ),
        case(
            "six fitting titles with the offer's imdb keep the top five in order",
            imdb_offer(),
            listed(vec![
                film_by_imdb(F, None, LINKED_1080),
                film_by_imdb(E, None, LINKED_1080),
                film_by_imdb(D, None, LINKED_1080),
                film_by_imdb(C, None, LINKED_1080),
                film_by_imdb(B, None, LINKED_1080),
                film_by_imdb(A, Some(2001), LINKED_1080),
            ]),
            Expect {
                candidates: &[
                    (A, 100, EVIDENCE_IMDB),
                    (B, 100, EVIDENCE_IMDB),
                    (C, 100, EVIDENCE_IMDB),
                    (D, 100, EVIDENCE_IMDB),
                    (E, 100, EVIDENCE_IMDB),
                ],
                in_review: true,
                ..too_many.clone()
            },
        ),
        case(
            "seven counted with the imdb, one brought",
            imdb_offer(),
            counted(
                vec![film_by_imdb(A, Some(2001), Possession::NoLinkedFile)],
                0,
                6,
            ),
            Expect {
                candidates: &[(A, 100, EVIDENCE_IMDB)],
                in_review: true,
                ..too_many.clone()
            },
        ),
        case(
            "the imdb count does not apply to an episode offer",
            with(episode_offer(), |o| o.tvg_id = Some(IMDB.into())),
            counted(vec![series_with_e2(LINKED_1080)], 1, 6),
            Expect {
                verdict: Owned,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                ..EXPECT
            },
        ),
        // Decision precedence.
        case(
            "accept, target owned",
            film_offer(),
            listed(vec![film_elsewhere(A, LINKED_1080)]),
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
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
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
            listed(vec![film(A, Some(2001), LINKED_1080)]),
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
            listed(vec![film(A, Some(2001), Possession::Unknown)]),
            Expect {
                verdict: Uncertain,
                reason: Some(COMPARE_POSSESSION_UNKNOWN),
                confidence: 100,
                ..owned_a.clone()
            },
        )
        .decided(accept(A)),
        case(
            "accept overrides the heuristic target",
            film_offer(),
            listed(vec![
                film(A, Some(2001), LINKED_1080),
                film_elsewhere(B, Possession::NoLinkedFile),
            ]),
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
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                reason: Some(COMPARE_TARGET_REMOVED),
                confidence: 100,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                ..EXPECT
            },
        )
        .decided(accept(GONE)),
        case(
            "accept, an episode of a film target",
            film_offer(),
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                reason: Some(COMPARE_TARGET_REMOVED),
                confidence: 100,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                ..EXPECT
            },
        )
        .decided(accept_episode(A, E9)),
        case(
            "accept a film on an episode offer",
            episode_offer(),
            listed(vec![film_elsewhere(A, Possession::NoLinkedFile)]),
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                in_plan: true,
                ..EXPECT
            },
        )
        .decided(accept(A)),
        case(
            "accept a film on an offer of unknown kind",
            offer(OfferKind::Unknown, FILM),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(A),
                facet: Some(MediaFacet::Movie),
                candidates: &[(A, 85, EVIDENCE_TITLE_YEAR_MISSING)],
                ..EXPECT
            },
        )
        .decided(accept(A)),
        // A series is no candidate of an unknown offer without numbers, so the
        // stored acceptance stays out of the review queue.
        case(
            "accept a series on an offer of unknown kind",
            offer(OfferKind::Unknown, SHOW),
            listed(vec![series_with_e2(LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                confidence: 100,
                target: Some(S),
                facet: Some(MediaFacet::Series),
                ..EXPECT
            },
        )
        .decided(accept(S)),
        case(
            "accept, episode by id",
            episode_offer(),
            listed(vec![series(
                S,
                MediaFacet::Series,
                vec![episode(E9, 3, 9, Possession::NoLinkedFile)],
            )]),
            Expect {
                verdict: Missing,
                confidence: 100,
                target: Some(S),
                episode: Some(E9),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 0, EVIDENCE_SERIES_WITHOUT_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        )
        .decided(accept_episode(S, E9)),
        case(
            "accept, episode removed",
            episode_offer(),
            listed(vec![series_with_e2(LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_TARGET_REMOVED),
                confidence: 100,
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept_episode(S, E9)),
        case(
            "accept series, the offer's episode",
            episode_offer(),
            listed(vec![series_with_e2(LINKED_1080)]),
            Expect {
                verdict: Owned,
                confidence: 100,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept(S)),
        case(
            "accept series without the offer's episode",
            episode_offer(),
            listed(vec![series(S, MediaFacet::Series, vec![])]),
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                confidence: 100,
                target: Some(S),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 0, EVIDENCE_SERIES_WITHOUT_EPISODE)],
                ..EXPECT
            },
        )
        .decided(accept(S)),
        case(
            "reject over a missing target",
            film_offer(),
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                verdict: NotInCatalog,
                confidence: 100,
                candidates: &[(A, 95, EVIDENCE_TITLE_YEAR)],
                ..EXPECT
            },
        )
        .decided(OfferDecision::Reject),
        case(
            "reject with nothing local",
            film_offer(),
            listed(vec![]),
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
            listed(vec![film(A, Some(2001), Possession::NoLinkedFile)]),
            Expect {
                verdict: Missing,
                ..owned_a.clone()
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps version differs out of the plan",
            with(film_offer(), |o| o.resolution = Some(Resolution::P2160)),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            Expect {
                verdict: VersionDiffers,
                ..owned_a.clone()
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps uncertain out of review",
            film_offer(),
            listed(vec![film(A, Some(2002), LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_LOW_CONFIDENCE),
                confidence: 80,
                candidates: &[(A, 80, EVIDENCE_TITLE_YEAR_ADJACENT)],
                ..EXPECT
            },
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps owned",
            film_offer(),
            listed(vec![film(A, Some(2001), LINKED_1080)]),
            owned_a.clone(),
        )
        .decided(OfferDecision::Ignore),
        case(
            "ignore keeps not in catalog",
            film_offer(),
            listed(vec![]),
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
            listed(vec![series_with_e2(LINKED_720)]),
            Expect {
                verdict: VersionDiffers,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "single anime series has the episode",
            episode_offer(),
            listed(vec![series(
                S,
                MediaFacet::Anime,
                vec![episode(E2, 1, 2, LINKED_1080)],
            )]),
            Expect {
                verdict: Owned,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Anime),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                ..EXPECT
            },
        ),
        case(
            "single series, episode without a linked file",
            episode_offer(),
            listed(vec![series_with_e2(Possession::NoLinkedFile)]),
            Expect {
                verdict: Missing,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "single series, episode possession unknown",
            episode_offer(),
            listed(vec![series_with_e2(Possession::Unknown)]),
            Expect {
                verdict: Uncertain,
                reason: Some(COMPARE_POSSESSION_UNKNOWN),
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "single series without the episode",
            episode_offer(),
            listed(vec![series(
                S,
                MediaFacet::Series,
                vec![episode(E3, 1, 3, LINKED_1080)],
            )]),
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                candidates: &[(S, 0, EVIDENCE_SERIES_WITHOUT_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer without a season",
            with(episode_offer(), |o| o.season_number = None),
            listed(vec![series_with_e2(LINKED_1080)]),
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                candidates: &[(S, 0, EVIDENCE_SERIES_WITHOUT_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "two series under the form, both with the episode",
            episode_offer(),
            listed(vec![
                series(T, MediaFacet::Series, vec![episode(E3, 1, 2, LINKED_1080)]),
                series_with_e2(LINKED_1080),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 80,
                candidates: &[
                    (S, 80, EVIDENCE_SERIES_EPISODE),
                    (T, 80, EVIDENCE_SERIES_EPISODE),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "two series under the form, one with the episode",
            episode_offer(),
            listed(vec![
                series(T, MediaFacet::Anime, vec![]),
                series_with_e2(Possession::NoLinkedFile),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                confidence: 80,
                candidates: &[
                    (S, 80, EVIDENCE_SERIES_EPISODE),
                    (T, 0, EVIDENCE_SERIES_WITHOUT_EPISODE),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "the year drops a namesake series, the other is unique",
            with(episode_offer(), |o| o.year = Some(2019)),
            listed(vec![
                with(series_with_e2(LINKED_1080), |t| t.year = Some(2005)),
                with(
                    series(T, MediaFacet::Series, vec![episode(E3, 1, 2, LINKED_1080)]),
                    |t| t.year = Some(2019),
                ),
            ]),
            Expect {
                verdict: Owned,
                confidence: 95,
                target: Some(T),
                episode: Some(E3),
                facet: Some(MediaFacet::Series),
                candidates: &[(T, 95, EVIDENCE_SERIES_EPISODE)],
                ..EXPECT
            },
        ),
        case(
            "the year drops a namesake series, the survivor misses the file",
            with(episode_offer(), |o| o.year = Some(2001)),
            listed(vec![
                with(series_with_e2(Possession::NoLinkedFile), |t| {
                    t.year = Some(2001);
                }),
                with(
                    series(T, MediaFacet::Series, vec![episode(E3, 1, 2, LINKED_1080)]),
                    |t| t.year = Some(1990),
                ),
            ]),
            Expect {
                verdict: Missing,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
                in_plan: true,
                ..EXPECT
            },
        ),
        case(
            "two surviving series, neither with the episode",
            episode_offer(),
            listed(vec![
                series(S, MediaFacet::Series, vec![episode(E9, 3, 9, LINKED_1080)]),
                series(T, MediaFacet::Anime, vec![]),
            ]),
            Expect {
                reason: Some(COMPARE_AMBIGUOUS),
                candidates: &[
                    (S, 0, EVIDENCE_SERIES_WITHOUT_EPISODE),
                    (T, 0, EVIDENCE_SERIES_WITHOUT_EPISODE),
                ],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer, film under the form",
            episode_offer(),
            listed(vec![film(A, None, LINKED_1080)]),
            not_in_catalog.clone(),
        ),
        case(
            "episode offer, unknown-shape anime stays uncertain in review",
            episode_offer(),
            listed(vec![with(film(A, None, Possession::Unknown), |t| {
                t.facet = MediaFacet::Anime;
            })]),
            Expect {
                reason: Some(COMPARE_EPISODE_UNKNOWN),
                candidates: &[(A, 0, EVIDENCE_SERIES_WITHOUT_EPISODE)],
                in_review: true,
                ..EXPECT
            },
        ),
        case(
            "episode offer, typed anime film is still a hard kind conflict",
            episode_offer(),
            listed(vec![with(film(A, None, LINKED_1080), |t| {
                t.facet = MediaFacet::Anime;
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "episode offer, series years two apart",
            with(episode_offer(), |o| o.year = Some(2001)),
            listed(vec![with(series_with_e2(LINKED_1080), |t| {
                t.year = Some(2010);
            })]),
            not_in_catalog.clone(),
        ),
        case(
            "episode offer, series found only by imdb",
            with(episode_offer(), |o| o.tvg_id = Some(IMDB.into())),
            listed(vec![with(series_with_e2(LINKED_1080), |t| {
                t.under_form = false;
                t.imdb = ImdbRelation::Same;
            })]),
            Expect {
                verdict: NotInCatalog,
                ..EXPECT
            },
        ),
        case(
            "episode offer, a different imdb does not drop the series",
            with(episode_offer(), |o| o.tvg_id = Some(IMDB.into())),
            listed(vec![with(series_with_e2(LINKED_1080), |t| {
                t.imdb = imdb_of("tt7654321");
            })]),
            Expect {
                verdict: Owned,
                confidence: 95,
                target: Some(S),
                episode: Some(E2),
                facet: Some(MediaFacet::Series),
                candidates: &[(S, 95, EVIDENCE_SERIES_EPISODE)],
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
        if outcome.in_review {
            assert!(
                !outcome.candidates.is_empty(),
                "{name}: in_review requires at least one candidate"
            );
            assert!(
                outcome.reason_code.is_some(),
                "{name}: in_review requires a reason code"
            );
        }
    }
}

#[test]
fn every_case_makes_a_valid_row() {
    for case in cases() {
        let name = case.name;
        let row = case
            .run()
            .into_row(&case.offer, 3, &case.policy, at())
            .expect(name);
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
fn a_row_the_table_refuses_is_an_error() {
    let offer = film_offer();
    let facts = listed(vec![film(A, Some(2001), LINKED_1080)]);
    let outcome = compare(
        &CompareOffer::from_offer(&offer),
        &facts,
        None,
        &CATALOG_COMPARE_V3,
    );
    assert_eq!(
        outcome.into_row(&offer, 0, &CATALOG_COMPARE_V3, at()),
        Err(DomainViolation::OutOfRange {
            field: "comparison_run"
        })
    );
}

#[test]
fn the_cases_reach_every_verdict_reason_and_evidence() {
    let mut verdicts = BTreeSet::new();
    let mut reasons = BTreeSet::new();
    let mut evidence = BTreeSet::new();
    for case in cases() {
        let outcome = case.run();
        verdicts.insert(outcome.verdict);
        reasons.extend(outcome.reason_code);
        for candidate in &outcome.candidates {
            evidence.insert(candidate.reason.clone());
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
        evidence,
        refusal::EVIDENCE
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
    let by_imdb = film_by_imdb("title-z", Some(2001), LINKED_1080);
    let facts = listed(ties.chain(std::iter::once(by_imdb)).collect());
    let offer = imdb_offer();
    let outcome = compare(
        &CompareOffer::from_offer(&offer),
        &facts,
        None,
        &CATALOG_COMPARE_V3,
    );
    assert_eq!(
        candidate_triples(&outcome),
        vec![
            ("title-z", 100, refusal::EVIDENCE_IMDB),
            ("title-a", 85, refusal::EVIDENCE_TITLE_YEAR_MISSING),
            ("title-b", 85, refusal::EVIDENCE_TITLE_YEAR_MISSING),
            ("title-c", 85, refusal::EVIDENCE_TITLE_YEAR_MISSING),
            ("title-d", 85, refusal::EVIDENCE_TITLE_YEAR_MISSING),
        ]
    );
    assert_eq!(outcome.verdict, MatchVerdict::Owned);
    assert_eq!(outcome.target_title_id.as_deref(), Some("title-z"));
}

#[test]
fn a_policy_never_keeps_more_than_the_column_allows() {
    let offer = film_offer();
    let facts = listed(five_films_under_the_form());
    let wide = with(CATALOG_COMPARE_V3, |p| p.max_candidates = 50);
    let outcome = compare(&CompareOffer::from_offer(&offer), &facts, None, &wide);
    assert_eq!(outcome.candidates.len(), MAX_CANDIDATES);
    let narrow = with(CATALOG_COMPARE_V3, |p| p.max_candidates = 2);
    let outcome = compare(&CompareOffer::from_offer(&offer), &facts, None, &narrow);
    assert_eq!(
        candidate_triples(&outcome),
        vec![
            (A, 95, refusal::EVIDENCE_TITLE_YEAR),
            (B, 85, refusal::EVIDENCE_TITLE_YEAR_MISSING)
        ]
    );
}

#[test]
fn permuting_the_facts_does_not_change_the_outcome() {
    for case in cases() {
        let name = case.name;
        let expected = case.run();
        let titles = case.facts.titles().to_vec();
        let count = titles.len();
        let mut orders = vec![with(titles.clone(), |t| t.reverse())];
        for shift in 1..count {
            orders.push(with(titles.clone(), |t| t.rotate_left(shift)));
        }
        for order in orders {
            let order = order
                .into_iter()
                .map(|title| with(title, |t| t.episodes.reverse()))
                .collect();
            let facts = LocalFacts::new(
                order,
                case.facts.titles_under_form(),
                case.facts.titles_with_imdb(),
            )
            .expect(name);
            let outcome = compare(
                &CompareOffer::from_offer(&case.offer),
                &facts,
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
fn psc77d_literal_episode_wins_and_two_translations_are_ambiguous() {
    let stored = episode_offer();
    let offer = CompareOffer::from_offer(&stored);
    let translated = with(
        episode("translated", 3, 7, Possession::NoLinkedFile),
        |ep| {
            ep.release_numbers = Some((1, 2));
        },
    );
    let literal = episode(E2, 1, 2, Possession::NoLinkedFile);
    let other_translation = with(translated.clone(), |ep| {
        ep.episode_id = "other-translated".into();
        ep.episode_number = 8;
    });
    let facts = |episodes| listed(vec![series(S, MediaFacet::Series, episodes)]);

    let literal_wins = compare(
        &offer,
        &facts(vec![translated.clone(), literal]),
        None,
        &CATALOG_COMPARE_V3,
    );
    assert_eq!(literal_wins.verdict, MatchVerdict::Missing);
    assert_eq!(literal_wins.target_episode_id.as_deref(), Some(E2));

    let ambiguous = compare(
        &offer,
        &facts(vec![translated, other_translation]),
        None,
        &CATALOG_COMPARE_V3,
    );
    assert_eq!(ambiguous.verdict, MatchVerdict::Uncertain);
    assert_eq!(ambiguous.target_episode_id, None);
}

#[test]
fn psc77d_title_only_accept_uses_translations_for_episodic_offers() {
    let stored = episode_offer();
    let translated = with(
        episode("translated", 3, 7, Possession::NoLinkedFile),
        |ep| {
            ep.release_numbers = Some((1, 2));
        },
    );
    let facts = listed(vec![series(S, MediaFacet::Series, vec![translated])]);

    for (kind, verdict, target) in [
        (OfferKind::Movie, MatchVerdict::Uncertain, None),
        (OfferKind::Unknown, MatchVerdict::Uncertain, None),
        (
            OfferKind::Episode,
            MatchVerdict::Missing,
            Some("translated"),
        ),
    ] {
        let offer = with(CompareOffer::from_offer(&stored), |offer| offer.kind = kind);
        let outcome = compare(&offer, &facts, Some(accept(S)), &CATALOG_COMPARE_V3);
        assert_eq!(outcome.verdict, verdict, "{kind:?}");
        assert_eq!(outcome.target_title_id.as_deref(), Some(S));
        assert_eq!(outcome.target_episode_id.as_deref(), target);
    }
}

#[test]
fn policy_v3_holds_the_numbers_of_the_model() {
    let policy = CATALOG_COMPARE_V3;
    assert_eq!(policy.version(), "catalog-compare-v3");
    assert_eq!(CATALOG_COMPARE_V1.version(), "catalog-compare-v1");
    assert_eq!(policy.imdb.get(), 100);
    assert_eq!(policy.title_year.get(), 95);
    assert_eq!(policy.title_year_missing.get(), 85);
    assert_eq!(policy.title_year_adjacent.get(), 80);
    assert_eq!(policy.series_episode.get(), 95);
    assert_eq!(policy.series_episode_shared.get(), 80);
    assert_eq!(policy.auto_target_min_score.get(), 95);
    assert_eq!(policy.auto_target_min_lead.get(), 5);
    assert_eq!(policy.max_candidates, 5);
    assert_eq!(policy.too_many_titles, 6);
    assert_eq!(TITLES_PER_KEY_CAP, 6);
}

#[test]
#[should_panic(expected = "a score is at most 100")]
fn a_score_above_100_cannot_be_built() {
    let _ = Score::new(101);
}

#[test]
fn five_candidates_with_the_longest_ids_and_evidence_fit_the_column() {
    let longest = refusal::EVIDENCE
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
fn imdb_keys_come_only_from_an_exact_tvg_id() {
    let keys = ImdbKeys::from_tvg_id(Some(" TT0123456 ")).expect("an IMDb id");
    assert_eq!(keys.lookup_keys(), ["tt0123456", "0123456"]);
    let keys = ImdbKeys::from_tvg_id(Some("tt1234567890")).expect("ten digits");
    assert_eq!(keys.lookup_keys(), ["tt1234567890", "1234567890"]);
    for not_imdb in [
        None,
        Some(""),
        Some("1234567"),
        Some("tt123456"),
        Some("tt12345678901"),
        Some("tt123456x"),
        Some("channel.example"),
        Some("imdb-tt1234567"),
    ] {
        assert_eq!(ImdbKeys::from_tvg_id(not_imdb), None, "{not_imdb:?}");
    }
}

#[test]
fn a_stored_imdb_id_matches_one_key_exactly() {
    let keys = ImdbKeys::from_tvg_id(Some("tt0123456")).expect("an IMDb id");
    assert_eq!(keys.relation(Some("tt0123456")), ImdbRelation::Same);
    assert_eq!(keys.relation(Some("0123456")), ImdbRelation::Same);
    assert_eq!(keys.relation(Some("TT0123456")), ImdbRelation::Same);
    assert_eq!(keys.relation(Some("tt0123456 ")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("tt0123456\t")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some(" 0123456")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("123456")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("tt123456")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("tt00123456")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("tt7654321")), ImdbRelation::Different);
    assert_eq!(keys.relation(Some("  ")), ImdbRelation::Absent);
    assert_eq!(keys.relation(None), ImdbRelation::Absent);
}

#[test]
fn resolution_classes_follow_the_upstream_labels() {
    let class = |width, height| resolution_class(Some(width), Some(height));
    assert_eq!(class(1_920, 800), Some(Resolution::P1080));
    assert_eq!(class(1_920, 1_080), Some(Resolution::P1080));
    assert_eq!(class(1_280, 536), Some(Resolution::P720));
    assert_eq!(class(3_840, 1_600), Some(Resolution::P2160));
    assert_eq!(class(2_560, 1_440), Some(Resolution::P1080));
    assert_eq!(class(7_680, 4_320), Some(Resolution::P2160));
    assert_eq!(class(1_024, 576), Some(Resolution::P576));
    assert_eq!(class(720, 480), Some(Resolution::P480));
    assert_eq!(class(0, 0), None);
    assert_eq!(resolution_class(None, None), None);
}

#[test]
fn facts_refuse_a_repeated_title() {
    let result = LocalFacts::new(
        vec![
            film(A, Some(2001), LINKED_1080),
            film(B, Some(2001), LINKED_1080),
            film(A, Some(1990), Possession::NoLinkedFile),
        ],
        3,
        0,
    );
    assert_eq!(
        result,
        Err(LocalFactsError::DuplicateTitle {
            title_id: A.to_owned()
        })
    );
}

#[test]
fn facts_below_the_cap_must_hold_every_counted_title() {
    let one = || vec![film(A, Some(2001), Possession::NoLinkedFile)];
    assert_eq!(
        LocalFacts::new(one(), 2, 0),
        Err(LocalFactsError::UnderFormCountMismatch {
            listed: 1,
            counted: 2
        })
    );
    assert_eq!(
        LocalFacts::new(one(), 0, 0),
        Err(LocalFactsError::UnderFormCountMismatch {
            listed: 1,
            counted: 0
        })
    );
    assert_eq!(
        LocalFacts::new(one(), 1, 1),
        Err(LocalFactsError::ImdbCountMismatch {
            listed: 0,
            counted: 1
        })
    );
    assert!(LocalFacts::new(one(), 6, 0).is_ok());
    assert!(LocalFacts::new(one(), 1, 6).is_ok());
}

#[test]
fn facts_keep_titles_by_id() {
    let facts = listed(vec![
        film(C, None, LINKED_1080),
        film(A, None, LINKED_1080),
        film(B, None, LINKED_1080),
    ]);
    let ids: Vec<&str> = facts.titles().iter().map(|t| t.title_id.as_str()).collect();
    assert_eq!(ids, vec![A, B, C]);
    assert_eq!(facts.titles_under_form(), 3);
    assert_eq!(facts.titles_with_imdb(), 0);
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
        Ok(accept_episode(S, E2))
    );
    let accepted = row(ReviewDecision::Accept, Some(A), None);
    assert_eq!(OfferDecision::from_row(&accepted), Ok(accept(A)));
    let rejected = row(ReviewDecision::Reject, None, None);
    assert_eq!(
        OfferDecision::from_row(&rejected),
        Ok(OfferDecision::Reject)
    );
    let ignored = row(ReviewDecision::Ignore, None, None);
    assert_eq!(OfferDecision::from_row(&ignored), Ok(OfferDecision::Ignore));

    let no_target = row(ReviewDecision::Accept, None, None);
    assert_eq!(
        OfferDecision::from_row(&no_target),
        Err(DomainViolation::Invariant {
            rule: "accept_requires_target"
        })
    );
    let rejected_with_target = row(ReviewDecision::Reject, Some(A), None);
    assert_eq!(
        OfferDecision::from_row(&rejected_with_target),
        Err(DomainViolation::Invariant {
            rule: "reject_and_ignore_have_no_target"
        })
    );
}

#[test]
fn a_decision_names_its_stored_kind() {
    assert_eq!(accept(A).kind(), ReviewDecision::Accept);
    assert_eq!(accept_episode(S, E2).kind(), ReviewDecision::Accept);
    assert_eq!(OfferDecision::Reject.kind(), ReviewDecision::Reject);
    assert_eq!(OfferDecision::Ignore.kind(), ReviewDecision::Ignore);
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
