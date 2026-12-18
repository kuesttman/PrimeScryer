use super::*;
use crate::catalog_sources::offer::normalize_entry;
use primescryer_m3u::{M3uItem, M3uParser};

/// Synthetic credential with a character that percent-encoding changes.
const SECRET: &str = "Pa55!word";
const SECRET_ENCODED: &str = "Pa55%21word";
const CLEAN_URL: &str = "https://example.invalid/vod/1.mkv";

fn entries(playlist: &str) -> Vec<M3uEntry> {
    M3uParser::new(playlist.as_bytes())
        .map(|item| item.expect("an in-memory read cannot fail"))
        .filter_map(|item| match item {
            M3uItem::Entry(entry) => Some(*entry),
            _ => None,
        })
        .collect()
}

fn identities(url: &str) -> Vec<String> {
    components_of(url)
        .into_iter()
        .map(|component| component.identity)
        .collect()
}

#[test]
fn sensitive_components_come_from_every_documented_place() {
    let cases: &[(&str, &[&str], &[&str])] = &[
        (
            "https://user1x:pass1x@example.invalid/x",
            &["user1x", "pass1x"],
            &["example.invalid", "x"],
        ),
        (
            "https://example.invalid/get.php?username=user2x&password=pass2x&type=m3u_plus",
            &["user2x", "pass2x", "m3u_plus"],
            &["username", "password", "get.php"],
        ),
        (
            "https://example.invalid/movie/user3x/pass3x/1.mkv",
            &["user3x", "pass3x"],
            &["movie", "1.mkv"],
        ),
        (
            "https://example.invalid/SERIES/user4x/pass4x/2.mp4",
            &["user4x", "pass4x"],
            &[],
        ),
        (
            "https://example.invalid/live/user6x/pass6x/3.ts",
            &["user6x", "pass6x"],
            &[],
        ),
        (
            "https://example.invalid/vod/abc#frag=token5x",
            &["frag=token5x", "token5x"],
            &["abc"],
        ),
        (
            "http://userx:12#34@example.invalid/movie/a/b/1.mkv",
            &["userx", "12#34"],
            &[],
        ),
        (
            "https://example.invalid/movie/onlyuser/1.mkv",
            &[],
            &["onlyuser"],
        ),
        (
            "https://example.invalid/films/movie/user5x/pass5x/1.mkv",
            &[],
            &["user5x", "pass5x"],
        ),
        (
            "https://example.invalid/get.php?username=Us%65r7x",
            &["user7x"],
            &[],
        ),
    ];
    for (url, present, absent) in cases {
        let found = identities(url);
        for expected in *present {
            assert!(
                found.iter().any(|f| f == expected),
                "{url}: {expected} in {found:?}"
            );
        }
        for unexpected in *absent {
            assert!(
                !found.iter().any(|f| f == unexpected),
                "{url}: {unexpected}"
            );
        }
    }
}

#[test]
fn percent_decoding_is_lenient_and_total() {
    for (input, expected) in [
        ("a%40b", Some("a@b")),
        ("%zz", Some("%zz")),
        ("plain", None),
        ("%e2%9c%93", Some("✓")),
        ("%", Some("%")),
        ("%4", Some("%4")),
        ("%ff", Some("\u{FFFD}")),
        ("Pa55%21word", Some("Pa55!word")),
    ] {
        assert_eq!(percent_decode(input).as_deref(), expected, "{input}");
    }
}

/// Where the credential of a case comes from.
#[derive(Debug, Clone, Copy)]
enum Origin {
    OwnUrl,
    ConfigUrl,
    PreviousEntry,
}

/// Which text field carries it.
#[derive(Debug, Clone, Copy)]
enum Field {
    Title,
    Group,
    TvgId,
    TvgName,
}

fn plant(field: Field, value: &str) -> String {
    match field {
        Field::Title => format!("#EXTINF:-1 group-title=\"Movies\",Fake Film {value}"),
        Field::Group => format!("#EXTINF:-1 group-title=\"Movies {value}\",Fake Film"),
        Field::TvgId => {
            format!("#EXTINF:-1 tvg-id=\"{value}\" group-title=\"Movies\",Fake Film")
        }
        Field::TvgName => {
            format!("#EXTINF:-1 tvg-name=\"{value}\" group-title=\"Movies\",Fake Film")
        }
    }
}

fn sanitize_case(origin: Origin, field: Field, form: &str, url_form: &str) -> SanitizeOutcome {
    let carrier = format!("https://example.invalid/movie/fakeuser/{url_form}/1.mkv");
    let (config, playlist) = match origin {
        Origin::OwnUrl => (None, format!("{}\n{carrier}\n", plant(field, form))),
        Origin::ConfigUrl => (
            Some(format!(
                "https://example.invalid/get.php?username=fakeuser&password={url_form}"
            )),
            format!("{}\n{CLEAN_URL}\n", plant(field, form)),
        ),
        Origin::PreviousEntry => (
            None,
            format!(
                "#EXTINF:-1 group-title=\"Movies\",Other Film\n{carrier}\n{}\n{CLEAN_URL}\n",
                plant(field, form)
            ),
        ),
    };
    let mut sanitizer = SecretSanitizer::new(config.as_deref());
    let mut last = None;
    for entry in entries(&playlist) {
        let own = sanitizer
            .observe(&entry)
            .expect("under the credential limit");
        let offer = normalize_entry(&entry).expect("a movie entry");
        last = Some(sanitizer.sanitize(&own, offer));
    }
    last.expect("at least one entry")
}

#[test]
fn a_planted_credential_is_caught_in_every_field_form_and_set() {
    let forms = [
        SECRET.to_owned(),
        SECRET.to_uppercase(),
        SECRET.to_lowercase(),
        SECRET_ENCODED.to_owned(),
        SECRET
            .bytes()
            .map(|byte| format!("%{byte:02X}"))
            .collect::<String>(),
    ];
    for origin in [Origin::OwnUrl, Origin::ConfigUrl, Origin::PreviousEntry] {
        for url_form in [SECRET, SECRET_ENCODED] {
            for field in [Field::Title, Field::Group, Field::TvgId, Field::TvgName] {
                for form in &forms {
                    let label = format!("{origin:?} {field:?} {form} via {url_form}");
                    match (field, sanitize_case(origin, field, form, url_form)) {
                        (Field::Title, outcome) => assert_eq!(
                            outcome,
                            SanitizeOutcome::Rejected(EntryRejection::SecretInMetadata),
                            "{label}"
                        ),
                        (_, SanitizeOutcome::Redacted { offer, fields }) => {
                            assert_eq!(fields, 1, "{label}");
                            assert_eq!(offer.title_raw, "Fake Film", "{label}");
                            match field {
                                Field::Group => assert_eq!(offer.group_title, None, "{label}"),
                                Field::TvgId => assert_eq!(offer.tvg_id, None, "{label}"),
                                Field::TvgName => assert_eq!(offer.tvg_name, None, "{label}"),
                                Field::Title => unreachable!(),
                            }
                        }
                        (_, other) => panic!("{label}: {other:?}"),
                    }
                }
            }
        }
    }
}

#[test]
fn a_clean_entry_passes_untouched() {
    let playlist = format!(
        "#EXTINF:-1 tvg-id=\"fake.film\" tvg-name=\"Fake Film\" group-title=\"Movies\",Fake Film\n\
         https://example.invalid/movie/fakeuser/{SECRET_ENCODED}/1.mkv\n"
    );
    let entry = entries(&playlist).remove(0);
    let mut sanitizer = SecretSanitizer::new(Some(
        "https://example.invalid/get.php?username=cfguser&password=cfgpass",
    ));
    let own = sanitizer.observe(&entry).expect("under the limit");
    let offer = normalize_entry(&entry).expect("a movie");
    assert_eq!(
        sanitizer.sanitize(&own, offer.clone()),
        SanitizeOutcome::Clean(offer)
    );
}

#[test]
fn components_under_four_characters_never_trigger() {
    let playlist = concat!(
        "#EXTINF:-1 group-title=\"abc xyz\",abc xyz Film\n",
        "https://example.invalid/movie/abc/xyz/1.mkv?t=abc\n",
    );
    let entry = entries(playlist).remove(0);
    let mut sanitizer = SecretSanitizer::new(Some("https://example.invalid/get.php?u=abc"));
    let own = sanitizer.observe(&entry).expect("under the limit");
    assert_eq!(sanitizer.seen_credentials(), 0);
    let offer = normalize_entry(&entry).expect("a movie");
    assert_eq!(
        sanitizer.sanitize(&own, offer.clone()),
        SanitizeOutcome::Clean(offer)
    );

    let playlist = concat!(
        "#EXTINF:-1 group-title=\"Movies\",abcd Film\n",
        "https://example.invalid/movie/abcd/wxyz/1.mkv\n",
    );
    let entry = entries(playlist).remove(0);
    let mut sanitizer = SecretSanitizer::new(None);
    let own = sanitizer.observe(&entry).expect("under the limit");
    let offer = normalize_entry(&entry).expect("a movie");
    assert_eq!(
        sanitizer.sanitize(&own, offer),
        SanitizeOutcome::Rejected(EntryRejection::SecretInMetadata)
    );
}

#[test]
fn logo_and_referrer_credentials_count_for_their_own_entry() {
    let playlist = concat!(
        "#EXTINF:-1 tvg-logo=\"https://example.invalid/logo.png?key=logokey1\" tvg-name=\"logokey1\" group-title=\"Movies\",Fake Film\n",
        "#EXTVLCOPT:http-referrer=https://example.invalid/r?ref=refkey22\n",
        "https://example.invalid/vod/1.mkv\n",
        "#EXTINF:-1 tvg-name=\"refkey22\" group-title=\"Movies\",Fake Film\n",
        "https://example.invalid/vod/2.mkv\n",
    );
    let mut sanitizer = SecretSanitizer::new(None);
    let outcomes: Vec<SanitizeOutcome> = entries(playlist)
        .iter()
        .map(|entry| {
            let own = sanitizer.observe(entry).expect("under the limit");
            sanitizer.sanitize(&own, normalize_entry(entry).expect("a movie"))
        })
        .collect();
    assert!(matches!(
        &outcomes[0],
        SanitizeOutcome::Redacted { offer, fields: 1 } if offer.tvg_name.is_none()
    ));
    // Logo and referrer components are not credentials of the sync: the next
    // entry is not compared with them.
    assert!(matches!(&outcomes[1], SanitizeOutcome::Clean(_)));
    assert_eq!(sanitizer.seen_credentials(), 0);
}

#[test]
fn reaching_1024_distinct_credentials_fails_the_sync() {
    let playlist: String = (0..MAX_CREDENTIALS_PER_SYNC)
        .map(|index| {
            format!(
                "#EXTINF:-1 group-title=\"Movies\",Film {index}\n\
                 https://example.invalid/vod/{index}.mkv?token=tok{index:05}\n"
            )
        })
        .collect();
    let all = entries(&playlist);
    assert_eq!(all.len(), MAX_CREDENTIALS_PER_SYNC);
    let mut sanitizer = SecretSanitizer::new(Some(
        "https://example.invalid/get.php?username=cfguser&password=cfgpass",
    ));
    let (last, before) = all.split_last().expect("entries");
    for entry in before {
        sanitizer.observe(entry).expect("under the limit");
    }
    assert_eq!(sanitizer.seen_credentials(), MAX_CREDENTIALS_PER_SYNC - 1);
    assert_eq!(
        sanitizer.observe(last).err(),
        Some(CatalogRefusal::new(refusal::TOO_MANY_CREDENTIALS))
    );

    // Repeating known credentials never reaches the limit.
    let mut sanitizer = SecretSanitizer::new(None);
    for entry in &all {
        let repeated = entries(&format!(
            "#EXTINF:-1,Film\nhttps://example.invalid/movie/fakeuser/fakepass/{}.mkv\n",
            entry.line
        ));
        for entry in &repeated {
            sanitizer.observe(entry).expect("two credentials only");
        }
    }
    assert_eq!(sanitizer.seen_credentials(), 2);
}

#[test]
fn a_source_name_may_not_repeat_the_url_secrets() {
    let url =
        "https://example.invalid/get.php?username=fakeuser&password=Pa55%21word&type=m3u_plus";
    for (name, expected) in [
        ("Provider", Ok("Provider")),
        ("abc", Ok("abc")),
        ("My fakeuser list", Err(refusal::NAME_CONTAINS_SECRET)),
        ("FAKEUSER", Err(refusal::NAME_CONTAINS_SECRET)),
        ("fake%75ser", Err(refusal::NAME_CONTAINS_SECRET)),
        ("list pa55!word", Err(refusal::NAME_CONTAINS_SECRET)),
        ("list Pa55%21WORD", Err(refusal::NAME_CONTAINS_SECRET)),
        ("", Err(refusal::NAME_REQUIRED)),
    ] {
        let result = validate_source_name(name, Some(url));
        assert_eq!(
            result
                .map(|name| name.as_str().to_owned())
                .map_err(CatalogRefusal::reason),
            expected.map(str::to_owned),
            "{name}"
        );
    }
    assert!(validate_source_name("fakeuser", None).is_ok());
}

#[test]
fn a_source_url_is_validated_with_codes() {
    for (raw, expected) in [
        (
            "https://example.invalid/get.php?username=u&password=p",
            Ok(()),
        ),
        ("  http://example.invalid:8080/list.m3u  ", Ok(())),
        ("http://h.example.invalid?x=a@b", Ok(())),
        ("http://h.example.invalid/get.php?mail=a@b.example", Ok(())),
        ("http://h.example.invalid/a@b/list.m3u", Ok(())),
        ("", Err(refusal::URL_REQUIRED)),
        ("   ", Err(refusal::URL_REQUIRED)),
        ("not a url", Err(refusal::URL_INVALID)),
        ("https://exa\u{1}mple.invalid/", Err(refusal::URL_INVALID)),
        (
            "ftp://example.invalid/list.m3u",
            Err(refusal::URL_SCHEME_UNSUPPORTED),
        ),
        ("file:///tmp/list.m3u", Err(refusal::URL_SCHEME_UNSUPPORTED)),
        (
            "https://fakeuser:fakepass@example.invalid/x",
            Err(refusal::URL_EMBEDDED_CREDENTIALS),
        ),
        (
            "https://fakeuser@example.invalid/x",
            Err(refusal::URL_EMBEDDED_CREDENTIALS),
        ),
        (
            "http://fakeuser:12#34@example.invalid/x",
            Err(refusal::URL_EMBEDDED_CREDENTIALS),
        ),
    ] {
        assert_eq!(
            SourceUrl::parse(raw)
                .map(|_| ())
                .map_err(CatalogRefusal::reason),
            expected,
            "{raw:?}"
        );
    }
    let url =
        SourceUrl::parse("https://example.invalid/get.php?username=fakeuser&password=fakepass")
            .expect("valid");
    assert_eq!(
        url.expose_raw(),
        "https://example.invalid/get.php?username=fakeuser&password=fakepass"
    );
    for printed in [format!("{url:?}"), url.to_string()] {
        assert!(
            !printed.contains("fakeuser") && !printed.contains("fakepass"),
            "{printed}"
        );
    }
}
