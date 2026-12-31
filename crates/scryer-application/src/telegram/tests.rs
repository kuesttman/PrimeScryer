use super::reason;
use super::suggest::{
    Channel, ChannelKind, ChannelText, ContentKind::*, Level, MediaCounts, Sample, Shortlist,
    Suggestion, shortlist, suggest,
};
use Level::{Maybe, None as No, Suggested};

pub(super) fn samples(names: &[&str]) -> Vec<Sample> {
    names
        .iter()
        .map(|name| Sample {
            name: name.to_string(),
            caption: String::new(),
            video: false,
        })
        .collect()
}

#[test]
fn caption_hits_are_per_message_and_reject_non_media_topics() {
    let mut files = samples(&["", "E05.mp4", "Bruma.S01E06.mkv", "notas.pdf"]);
    for file in &mut files {
        file.caption = "🎬 Série: Bruma Rubra\nTemporada: 1\nEp 5".into();
    }
    files[0].video = true;
    fn assess(sample: &[Sample]) -> Suggestion {
        suggest(Channel {
            sample,
            ..channel("Bruma")
        })
    }
    let result = assess(&files);
    assert!(
        result
            .reasons
            .iter()
            .any(|r| r.code == reason::EPISODES && r.count == 3 && r.total == Some(4))
    );
    for topic in ["Curso", "Apostas", "Investimentos"] {
        for file in &mut files {
            file.caption = format!("{topic}\nTítulo: Bruma Rubra\nT01E05");
        }
        assert!(
            assess(&files)
                .reasons
                .iter()
                .any(|r| r.code == reason::NO_MATCHES)
        );
    }
}

fn channel(name: &str) -> Channel<'_> {
    Channel {
        text: ChannelText {
            name,
            username: "",
            description: "",
        },
        kind: ChannelKind::Channel,
        counts: None,
        sample: &[],
    }
}

fn counts(videos: u32, documents: u32) -> MediaCounts {
    MediaCounts { videos, documents }
}

#[test]
fn generic_and_contrary_names_still_get_a_chance_to_show_their_files() {
    for name in ["X", "📦", "Azul", "Condomínio das Flores"] {
        let plan = shortlist(channel(name).text);
        assert_eq!(plan, Shortlist::CountFirst);
        assert!(plan.should_sample(Some(counts(1, 0))));
        assert!(plan.should_sample(Some(counts(0, 1))));
        assert!(!plan.should_sample(Some(counts(0, 0))));
        assert!(!plan.should_sample(None));
    }
    let mut input = channel("X");
    input.text.username = "@cine_norte";
    let plan = shortlist(input.text);
    assert_eq!(plan, Shortlist::Priority);
    assert!(plan.should_sample(None));
    assert!(!plan.should_sample(Some(counts(0, 0))));
}

#[test]
fn strong_words_without_any_file_stay_at_maybe() {
    let mut input = channel("Filmes 1080p dublado");
    assert_eq!(suggest(input).level, Maybe);
    input.counts = Some(counts(1, 0));
    assert_eq!(suggest(input).level, Suggested);
}

#[test]
fn unknown_evidence_differs_from_an_unrecognized_sample() {
    let input = channel("X");
    let unknown = suggest(input);
    assert_eq!(unknown.reasons[0].code, reason::NO_EVIDENCE);
    assert_eq!(unknown.reasons[0].total, None);
    let sampled = suggest(Channel {
        sample: &samples(OTHER),
        ..input
    });
    let reason = &sampled.reasons[0];
    assert_eq!(reason.code, reason::NO_MATCHES);
    assert_eq!((reason.count, reason.total), (0, Some(3)));
    assert_eq!(sampled.score, unknown.score);
}

#[test]
fn fictional_channels_keep_their_level_and_kind_across_case_and_accents() {
    // Name, handle, about, known videos (unknown is different from zero), level and kind.
    let cases = [
        ("Filmes da Enseada", "", "", Some(22), Suggested, Movies),
        ("𝐅𝐢𝐥𝐦𝐞𝐬 🎬", "", "Dublados", Some(2), Suggested, Movies),
        ("Luz", "@movies_by_luz", "", Some(45), Suggested, Movies),
        ("Películas del Valle", "", "", Some(18), Suggested, Movies),
        ("Cinema 🚀 Norte", "", "4K", Some(7), Suggested, Movies),
        ("Faro", "", "Films in HD", Some(12), Suggested, Movies),
        ("Oeste", "@cine_oeste", "WEB-DL", Some(1), Suggested, Movies),
        ("Séries da Vila", "", "", Some(30), Suggested, Series),
        ("SERIE_do_dia", "", "legendada", Some(3), Suggested, Series),
        ("Maré", "@series_do_mar", "", Some(33), Suggested, Series),
        ("Dorama das oito", "", "", Some(25), Suggested, Series),
        (
            "Sol",
            "",
            "Temporadas completas",
            Some(15),
            Suggested,
            Series,
        ),
        ("Episodes • Cloud", "", "dubbed", Some(4), Suggested, Series),
        ("Animes Azuis", "", "", Some(40), Suggested, Anime),
        ("Anime ⛩️ Rio", "", "1080p", Some(6), Suggested, Anime),
        ("Noite", "@anime_da_noite", "", Some(11), Suggested, Anime),
        ("Novelas da Praça", "", "", Some(19), Suggested, Novelas),
        (
            "Telenovela del Sur",
            "",
            "doblada",
            Some(4),
            Suggested,
            Novelas,
        ),
        ("Orla", "", "Telenovelas", Some(32), Suggested, Novelas),
        ("Desenhos do Bosque", "", "", Some(28), Suggested, Cartoons),
        ("Dibujos animados", "", "", Some(14), Suggested, Cartoons),
        (
            "Cartoon Cove",
            "",
            "subtitled",
            Some(5),
            Suggested,
            Cartoons,
        ),
        ("Filmes & Séries", "", "", Some(80), Suggested, Mixed),
        ("Cartoons", "@ponto_animes", "", Some(19), Suggested, Mixed),
        (
            "Nuvem",
            "",
            "Películas y novelas",
            Some(44),
            Suggested,
            Mixed,
        ),
        ("Filme de sábado", "", "", None, Maybe, Movies),
        ("Film club", "", "", Some(2), Maybe, Movies),
        ("Vista", "@pelicula_libre", "", None, Maybe, Movies),
        ("Movie station", "", "720p", None, Maybe, Movies),
        ("Série da noite", "", "", Some(1), Maybe, Series),
        ("Historias", "", "Episodios", None, Maybe, Series),
        ("Doramas do Porto", "", "", None, Maybe, Series),
        ("Animes do Pico", "", "", Some(3), Maybe, Anime),
        ("Jardim", "", "Novela", None, Maybe, Novelas),
        ("Desenho antigo", "", "", None, Maybe, Cartoons),
        ("Vozes", "", "Legendados", Some(1), Maybe, Mixed),
        ("Caixa", "@pack_4k", "", Some(2), Maybe, Mixed),
        ("Horizonte", "", "WEB_DL", Some(7), Maybe, Mixed),
        ("Pacote", "", "Subtituladas", Some(1), Maybe, Mixed),
        ("G", "", "", Some(23), Maybe, Mixed),
        ("📼", "", "", Some(70), Maybe, Mixed),
        ("Séries e filmes", "", "", None, Maybe, Mixed),
        ("Promoções de filmes", "", "4K", Some(20), Maybe, Movies),
        ("Séries de concursos", "", "1080p", Some(15), Maybe, Series),
        ("Seriedade sempre", "", "", None, No, Mixed),
        ("Filmestrada", "", "", Some(1), No, Mixed),
        ("Reanimemos", "", "", None, No, Mixed),
        ("Z", "@microseriesbox", "Novelesco", None, No, Mixed),
        ("Promoções do dia", "", "", Some(100), No, Mixed),
        ("Família da Serra", "", "", Some(40), No, Mixed),
        ("Trabalho em casa", "", "", Some(12), No, Mixed),
        ("Condomínio Sul", "", "", Some(400), No, Mixed),
        ("Apostas da Lua", "", "", Some(33), No, Mixed),
        ("Concursos do Norte", "", "", Some(25), No, Mixed),
        ("Family shelf", "", "", Some(90), No, Mixed),
        ("Work room", "", "", Some(50), No, Mixed),
        ("Betting arena", "", "", Some(85), No, Mixed),
        ("Promociones", "", "", Some(45), No, Mixed),
        ("Trabajo remoto", "", "", Some(20), No, Mixed),
        ("Apuestas al sol", "", "", Some(10), No, Mixed),
        ("Filmes de família", "", "", None, No, Movies),
        ("Séries de trabalho", "", "", Some(18), No, Series),
        ("Anime vazio", "", "", Some(0), No, Anime),
        ("V", "", "", Some(1), No, Mixed),
        ("", "", "", None, No, Mixed),
    ];
    assert!(cases.len() >= 60);
    for (name, username, description, videos, level, kind) in cases {
        let input = Channel {
            text: ChannelText {
                name,
                username,
                description,
            },
            counts: videos.map(|n| counts(n, 0)),
            ..channel(name)
        };
        let result = suggest(input);
        assert_eq!((result.level, result.content), (level, kind), "{name}");
        let upper = |s: &str| s.to_uppercase();
        let accented = |s: &str| s.replace('e', "é").replace('i', "i\u{301}");
        for transform in [upper as fn(&str) -> String, accented] {
            let (name, username, description) =
                (transform(name), transform(username), transform(description));
            let variant = ChannelText {
                name: &name,
                username: &username,
                description: &description,
            };
            assert_eq!(shortlist(variant), shortlist(input.text));
            assert_eq!(
                suggest(Channel {
                    text: variant,
                    ..input
                }),
                result,
                "{name}"
            );
        }
    }
}

const EPISODES: &[&str] = &[
    "Blue.Pier.S02E01.1080p.WEB-DL.mkv",
    "Blue.Pier.S02E02.1080p.WEB-DL.mp4",
    "Blue.Pier.S02E03.1080p.WEB-DL.MKV",
];
const MOVIES: &[&str] = &[
    "Winter.Pond.2020.1080p.WEB-DL.mkv",
    "Red.Creek.2021.720p.BluRay.mp4",
    "Golden.Cloud.2023.2160p.WEB-DL.mkv",
];
const ANIME: &[&str] = &[
    "[Lua] Silver Meadow - 07 [1080p].mkv",
    "[Lua] Silver Meadow - 08 [1080p].mkv",
    "[Lua] Silver Meadow - 09 [1080p].mkv",
];
const CHAPTERS: &[&str] = &[
    "Vale Rosa Cap 012.mp4",
    "Vale Rosa Cap. 013.mp4",
    "Vale Rosa Capítulo 014.mp4",
];
const PARTS: &[&str] = &[
    "Pier.S01E01.mkv.part1",
    "Pier.S01E02.mp4.001",
    "Pier.S01E03.part1.mkv",
    "Pier.S01E04.001.mp4",
];
const OTHER: &[&str] = &[
    "Pier.S01E01.mkv.apk",
    "Vale Rosa Cap 012.pdf",
    "Winter.Pond.2020.1080p.WEB-DL.mp3",
];

#[test]
fn sample_outweighs_the_name_and_never_penalizes_a_channel() {
    let mixed = [MOVIES[0], EPISODES[0], MOVIES[1], EPISODES[1]];
    let cases = [
        ("Família", EPISODES, Suggested, Series),
        ("Séries", MOVIES, Suggested, Movies),
        ("B", ANIME, Suggested, Anime),
        ("Apostas", CHAPTERS, Suggested, Novelas),
        ("Desenhos", EPISODES, Suggested, Cartoons),
        ("C", mixed.as_slice(), Suggested, Mixed),
        ("N", &EPISODES[..1], Maybe, Series),
        ("L", &MOVIES[..2], Maybe, Movies),
        ("Backup", PARTS, No, Mixed),
        ("Músicas", OTHER, No, Mixed),
        (
            "V",
            &["VID_871.mp4", "clip.mov", "passeio.mkv"][..],
            No,
            Mixed,
        ),
    ];
    for (name, sample, level, content) in cases {
        let input = Channel {
            sample: &samples(sample),
            ..channel(name)
        };
        let result = suggest(input);
        assert_eq!((result.level, result.content), (level, content), "{name}");
        for kind in [ChannelKind::Channel, ChannelKind::Group] {
            for counts in [None, Some(counts(0, 0)), Some(counts(45, 20))] {
                let input = Channel {
                    kind,
                    counts,
                    ..input
                };
                let without = suggest(Channel {
                    sample: &[],
                    ..input
                });
                let with = suggest(input);
                assert!(without.level <= with.level, "{name}");
                assert!(without.score <= with.score, "{name}");
            }
        }
    }
}

#[test]
fn strong_sample_beats_even_stale_empty_counts_and_a_contrary_group_name() {
    let input = Channel {
        kind: ChannelKind::Group,
        counts: Some(counts(0, 0)),
        sample: &samples(EPISODES),
        ..channel("Condomínio das Flores")
    };
    let result = suggest(input);
    assert_eq!((result.level, result.content), (Suggested, Series));
    let variant = [
        "blué.pier.s02e01.1080p.web-dl.MKV",
        "BLUE.PIER.S02E02.1080P.WEB-DL.MP4",
        "BluE.Pièr.S02E03.1080p.WEB-DL.mkv",
    ];
    assert_eq!(
        suggest(Channel {
            sample: &samples(&variant),
            ..input
        }),
        result
    );
}

#[test]
fn reasons_expose_counts_and_include_unrecognized_files_in_the_denominator() {
    let files: Vec<_> = (1..=18)
        .map(|n| format!("Blue.Pier.S02E{n:02}.1080p.WEB-DL.mkv"))
        .collect();
    let mut sample: Vec<_> = files.iter().map(String::as_str).collect();
    sample.extend(["notes.pdf", "clip.mp4"]);
    let result = suggest(Channel {
        sample: &samples(&sample),
        counts: Some(counts(18, 2)),
        ..channel("Trabalho")
    });
    assert_eq!((result.level, result.content), (Suggested, Series));
    let episodes = result
        .reasons
        .iter()
        .find(|r| r.code == reason::EPISODES)
        .unwrap();
    assert_eq!((episodes.count, episodes.total), (18, Some(20)));
    assert!(result.reasons.iter().any(|r| r.code == reason::CONTRARY));
    assert!(result.reasons.iter().all(|r| reason::ALL.contains(&r.code)));
    assert_eq!(
        result.score,
        result.reasons.iter().map(|r| r.points).sum::<i32>()
    );

    let sparse = [EPISODES[0], OTHER[0], OTHER[1], OTHER[2]];
    assert_eq!(
        suggest(Channel {
            sample: &samples(&sparse),
            ..channel("Y")
        })
        .level,
        No
    );
}

#[test]
fn bounded_fields_cannot_fabricate_evidence_or_multiply_repeated_words() {
    let mut input = channel("Filmes");
    let base = suggest(input);
    input.text.description = "filmes filme filmes";
    input.text.username = "@filmes_filmes";
    assert_eq!(suggest(input), base);

    let huge = format!("{} filmes", "😀".repeat(4096));
    let long_file = format!("{}.S01E02.mkv", "a".repeat(4096));
    let mut sample = vec![long_file.as_str(); 30];
    sample.extend(EPISODES.iter().copied());
    let input = Channel {
        text: ChannelText {
            name: &huge,
            username: &huge,
            description: &huge,
        },
        sample: &samples(&sample),
        counts: Some(counts(0, u32::MAX)),
        ..channel("")
    };
    let result = suggest(input);
    assert_eq!((result.level, result.content), (No, Mixed));
    assert!(result.reasons.iter().any(|r| r.count == u32::MAX));
    assert_eq!(
        suggest(Channel {
            sample: &samples(&sample[..30]),
            ..input
        }),
        result
    );
}
