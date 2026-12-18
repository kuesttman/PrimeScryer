use super::*;
use crate::catalog_sources::offer::normalize_entry;
use primescryer_m3u::{M3uItem, M3uParser};

/// Synthetic credential, percent-encoded.
const SECRET_ENCODED: &str = "Pa55%21word";

fn entries(playlist: &str) -> Vec<M3uEntry> {
    M3uParser::new(playlist.as_bytes())
        .map(|item| item.expect("an in-memory read cannot fail"))
        .filter_map(|item| match item {
            M3uItem::Entry(entry) => Some(*entry),
            _ => None,
        })
        .collect()
}

/// A URL, the forms it must yield with their class, and texts it must not.
type ComponentCase = (
    &'static str,
    &'static [(&'static str, Class)],
    &'static [&'static str],
);

/// Every form of every component of `url`, with its class.
fn found(url: &str) -> Vec<(String, Class)> {
    components_of(url, is_unprefixed_xtream(url))
        .into_iter()
        .flat_map(|component| {
            let class = component.class;
            component.forms.into_iter().map(move |form| (form, class))
        })
        .collect()
}

#[test]
fn sensitive_components_come_from_every_documented_place() {
    use Class::{Credential, Other, UnprefixedXtream};
    let cases: &[ComponentCase] = &[
        (
            "https://user1x:pass1x@example.invalid/x",
            &[("user1x", Credential), ("pass1x", Credential)],
            &["example.invalid", "x"],
        ),
        (
            "https://example.invalid/get.php?username=user2x&password=pass2x&type=m3u_plus&id=12345",
            &[
                ("user2x", Credential),
                ("pass2x", Credential),
                ("m3u_plus", Other),
            ],
            &["username", "password", "get.php", "12345", "type"],
        ),
        (
            "https://example.invalid/movie/user3x/pass3x/1.mkv",
            &[("user3x", Credential), ("pass3x", Credential)],
            &["movie", "1.mkv"],
        ),
        (
            "https://example.invalid/SERIES/user4x/pass4x/2.mp4",
            &[("user4x", Credential), ("pass4x", Credential)],
            &[],
        ),
        (
            "https://example.invalid/live/user6x/pass6x/3.ts",
            &[("user6x", Credential), ("pass6x", Credential)],
            &[],
        ),
        (
            "http://example.invalid:8080/userfake/passfake/42.ts",
            &[
                ("userfake", UnprefixedXtream),
                ("passfake", UnprefixedXtream),
            ],
            &["42.ts"],
        ),
        (
            "http://example.invalid:8080/userfake/passfake/42",
            &[
                ("userfake", UnprefixedXtream),
                ("passfake", UnprefixedXtream),
            ],
            &[],
        ),
        (
            "http://example.invalid:8080/abcde/fghij/42.ts",
            &[],
            &["abcde", "fghij"],
        ),
        (
            "https://example.invalid/movie/library/2024/index.m3u8",
            &[],
            &["library", "2024"],
        ),
        (
            "https://example.invalid/series/FakeShow/Season%201/FakeShow.S01E01.mkv",
            &[],
            &["fakeshow", "season%201", "season 1"],
        ),
        (
            "https://example.invalid/movie/user8x/pass8x/1.mkv/extra",
            &[],
            &["user8x", "pass8x"],
        ),
        (
            "https://h.example.invalid?mail=someone@example.invalid",
            &[("someone@example.invalid", Other)],
            &["h.example.invalid?mail=someone", "someone"],
        ),
        (
            "https://example.invalid/vod/2021/123.mp4",
            &[],
            &["vod", "2021"],
        ),
        (
            "https://example.invalid/vod/abc#frag=token5xyz",
            &[("frag=token5xyz", Other)],
            &["abc", "token5xyz"],
        ),
        (
            "http://userx:12#34@example.invalid/movie/a/b/1.mkv",
            &[("userx", Credential), ("12#34", Credential)],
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
            &[("us%65r7x", Credential), ("user7x", Credential)],
            &[],
        ),
        (
            "https://example.invalid/get.php?token=ar;go12&TOKEN=abcd&%74oken=wxyz",
            &[
                ("ar;go12", Credential),
                ("abcd", Credential),
                ("wxyz", Credential),
            ],
            &["ar", "go12"],
        ),
        (
            "https://example.invalid/get.php?pass=ab+cd12",
            &[("ab+cd12", Credential), ("ab cd12", Credential)],
            &[],
        ),
        (
            "https://example.invalid/play.php?id=123456789&type=movie&quality=1080p&note=abcdefg",
            &[("123456789", Other)],
            &["movie", "1080p", "abcdefg"],
        ),
    ];
    for (url, present, absent) in cases {
        let found = found(url);
        for expected in *present {
            assert!(
                found
                    .iter()
                    .any(|(form, class)| form == expected.0 && *class == expected.1),
                "{url}: {expected:?} in {found:?}"
            );
        }
        for unexpected in *absent {
            assert!(
                !found.iter().any(|(form, _)| form == unexpected),
                "{url}: {unexpected}"
            );
        }
    }
}

#[test]
fn credential_query_keys_are_one_closed_list() {
    assert_eq!(CREDENTIAL_QUERY_KEYS.len(), 21);
    let distinct: std::collections::HashSet<&str> = CREDENTIAL_QUERY_KEYS.into_iter().collect();
    assert_eq!(distinct.len(), CREDENTIAL_QUERY_KEYS.len());
    for key in CREDENTIAL_QUERY_KEYS {
        assert_eq!(key, key.to_ascii_lowercase());
        assert!(is_credential_key(key), "{key}");
        assert!(is_credential_key(&key.to_ascii_uppercase()), "{key}");
    }
    for key in [
        "id",
        "type",
        "output",
        "quality",
        "username2",
        "passkey",
        "",
    ] {
        assert!(!is_credential_key(key), "{key}");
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
        SanitizeOutcome::Clean(SanitizedOffer(offer))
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
        SanitizeOutcome::Clean(SanitizedOffer(offer))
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
        SanitizeOutcome::Redacted { offer, fields: 1 } if offer.offer().tvg_name.is_none()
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
fn credentials_are_told_apart_by_their_whole_value_with_two_forms_each() {
    let shared = "a".repeat(130);
    let playlist: String = (0..5)
        .map(|index| {
            format!(
                "#EXTINF:-1 group-title=\"Movies\",Film {index}\n\
                 https://example.invalid/vod/{index}.mkv?token={shared}{index}\n"
            )
        })
        .collect();
    let mut sanitizer = SecretSanitizer::new(None);
    for entry in entries(&playlist) {
        sanitizer.observe(&entry).expect("under the limit");
    }
    assert_eq!(sanitizer.seen_credentials(), 5);
    // The five share one clipped form.
    assert_eq!(sanitizer.seen.len(), 1);

    let playlist = concat!(
        "#EXTINF:-1,Film\nhttps://example.invalid/vod/1.mkv?token=Abcd1234\n",
        "#EXTINF:-1,Film\nhttps://example.invalid/vod/2.mkv?token=%41bcd1234\n",
        "#EXTINF:-1,Film\nhttps://example.invalid/vod/3.mkv?token=%41%42%43%44%31%32%33%34\n",
        "#EXTINF:-1,Film\nhttps://example.invalid/vod/4.mkv?token=ABCD1234\n",
    );
    let mut sanitizer = SecretSanitizer::new(None);
    for entry in entries(playlist) {
        sanitizer.observe(&entry).expect("under the limit");
    }
    assert_eq!(sanitizer.seen_credentials(), 1);
    assert!(sanitizer.seen.len() <= 2, "{}", sanitizer.seen.len());
}

#[test]
fn ordinary_query_values_never_count_toward_the_limit() {
    let playlist: String = (0..MAX_CREDENTIALS_PER_SYNC + 10)
        .map(|index| {
            format!(
                "#EXTINF:-1 group-title=\"Movies\",Film {index}\n\
                 https://example.invalid/play.php?id=id{index:08}&type=movie\n"
            )
        })
        .collect();
    let mut sanitizer = SecretSanitizer::new(None);
    for entry in entries(&playlist) {
        sanitizer.observe(&entry).expect("ids are not credentials");
    }
    assert_eq!(sanitizer.seen_credentials(), 0);
    assert_eq!(sanitizer.seen.len(), 0);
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
