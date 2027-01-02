use std::collections::HashSet;

use serde_json::{Value, json};

use super::wire::{Parser, Received, Target};
use super::*;

fn header() -> Value {
    json!({
        "type": "header", "format": 1, "builtAt": "2030-05-10T05:10:00Z",
        "sources": [
            {"key": "a", "kind": "DRIVE", "name": "Fonte A", "enabled": true},
            {"key": "b", "kind": "PLAYLIST", "name": "Fonte B", "enabled": true,
             "validUntil": "2030-06-01T00:00:00Z"}
        ]
    })
}

fn offer() -> Value {
    json!({
        "type": "offer", "target": {"kind": "episode", "tmdb": 7, "season": 1, "episode": 2},
        "source": "b", "offer": "ref-1", "intent": "MISSING", "certain": true, "rank": 0,
        "fileName": "Series S01E02 (1080p).mkv"
    })
}

fn with(mut value: Value, key: &str, field: Value) -> Value {
    value[key] = field;
    value
}

/// The lines with a closing line that matches them.
fn send(lines: &[Value]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for line in lines {
        bytes.extend(line.to_string().into_bytes());
        bytes.push(b'\n');
    }
    let end = json!({
        "type": "end", "count": lines.len() - 1,
        "blake3": blake3::hash(&bytes).to_hex().to_string()
    });
    bytes.extend(end.to_string().into_bytes());
    bytes.push(b'\n');
    bytes
}

fn parse(bytes: &[u8]) -> AppResult<Received> {
    let mut parser = Parser::default();
    parser.push(bytes)?;
    parser.finish()
}

fn refused(bytes: &[u8]) -> AppError {
    parse(bytes).err().expect("the send is refused")
}

fn reason(bytes: &[u8]) -> &'static str {
    refused(bytes).validation_reason().expect("a coded refusal")
}

#[test]
fn refusal_codes_are_distinct_and_named_for_the_area() {
    let codes: HashSet<_> = refusal::ALL.iter().collect();
    assert_eq!(codes.len(), refusal::ALL.len());
    for code in refusal::ALL {
        assert!(code.starts_with("MISSING_OFFERS_"), "{code}");
        assert!(
            code.bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte == b'_'),
            "{code}"
        );
    }
}

#[test]
fn a_send_reads_the_same_however_it_is_split() {
    let bytes = send(&[header(), offer()]);
    for size in [1, 7, bytes.len()] {
        let mut parser = Parser::default();
        for chunk in bytes.chunks(size) {
            parser.push(chunk).unwrap();
        }
        let received = parser.finish().unwrap();
        assert_eq!(received.sources.len(), 2);
        let [offer] = received.offers.as_slice() else {
            panic!("one offer");
        };
        assert_eq!(
            offer.target,
            Target::Episode {
                tmdb: 7,
                season: 1,
                episode: 2
            }
        );
        assert_eq!(offer.source, 1);
        assert_eq!(offer.details.doubt, None);
        assert_eq!(offer.details.state, ProducerState::None);
    }
    // The last line may come without its line break.
    assert!(parse(&bytes[..bytes.len() - 1]).is_ok());
}

#[test]
fn a_send_cut_anywhere_is_incomplete() {
    let bytes = send(&[header(), offer(), with(offer(), "offer", json!("ref-2"))]);
    let complete = bytes.len() - 1;
    for cut in 0..complete {
        assert_eq!(reason(&bytes[..cut]), refusal::INCOMPLETE, "cut at {cut}");
    }
}

#[test]
fn a_closing_line_that_does_not_match_is_incomplete() {
    let text = String::from_utf8(send(&[header(), offer()])).unwrap();
    for changed in [
        text.replace("\"count\":1", "\"count\":2"),
        text.replace("ref-1", "ref-9"),
    ] {
        assert_ne!(changed, text);
        assert_eq!(reason(changed.as_bytes()), refusal::INCOMPLETE);
    }
}

#[test]
fn unsafe_names_are_refused_without_being_quoted() {
    for name in [
        "https://example.invalid/film.mkv",
        "Folder/film.mkv",
        "Folder\\film.mkv",
        "user:password@example.invalid",
        "film.mkv?token=abc",
        "film password=abc.mkv",
        "https%3A%2F%2Fexample.invalid",
        "film\u{7}.mkv",
    ] {
        let error = refused(&send(&[header(), with(offer(), "fileName", json!(name))]));
        assert_eq!(
            error.validation_reason(),
            Some(refusal::UNSAFE_TEXT),
            "{name}"
        );
        assert!(!format!("{error:?}").contains(name));
        assert_eq!(error.refusal_facts()[0].key, refusal::LINE_FACT);

        let mut sources = header();
        sources["sources"][0]["name"] = json!(name);
        assert_eq!(reason(&send(&[sources])), refusal::UNSAFE_TEXT, "{name}");
    }
    for name in [
        "Film: The Return (2020) [1080p] @ 60 fps.mkv",
        "[Group] Série - 01 (Dual 5.1).mkv",
        "映画 第1話.mkv",
    ] {
        assert!(
            parse(&send(&[header(), with(offer(), "fileName", json!(name))])).is_ok(),
            "{name}"
        );
    }
}

#[test]
fn lines_this_version_does_not_read_are_refused() {
    let twice = {
        let mut header = header();
        header["sources"][1]["key"] = json!("a");
        header
    };
    for lines in [
        vec![with(header(), "format", json!(2))],
        vec![twice],
        vec![header(), header()],
        vec![header(), with(offer(), "source", json!("unknown"))],
        vec![header(), with(offer(), "offer", json!("https://x"))],
        vec![header(), with(offer(), "offer", json!(""))],
        vec![header(), with(offer(), "url", json!("x"))],
        vec![header(), with(offer(), "doubt", json!("NUMBERING"))],
        vec![header(), with(offer(), "fileName", json!(" "))],
        vec![header(), with(offer(), "sizeBytes", json!(u64::MAX))],
    ] {
        assert_eq!(reason(&send(&lines)), refusal::FORMAT_UNSUPPORTED);
    }
}

#[test]
fn a_doubt_is_kept_even_when_its_code_is_new() {
    let doubtful = with(offer(), "certain", json!(false));
    for (sent, doubt) in [
        (doubtful.clone(), OfferDoubt::Other),
        (
            with(doubtful.clone(), "doubt", json!("NUMBERING")),
            OfferDoubt::Numbering,
        ),
        (
            with(doubtful, "doubt", json!("SOMETHING_NEW")),
            OfferDoubt::Other,
        ),
    ] {
        let received = parse(&send(&[header(), sent])).unwrap();
        assert_eq!(received.offers[0].details.doubt, Some(doubt));
    }
}

#[test]
fn a_send_past_the_size_limit_is_refused_before_it_ends() {
    let mut parser = Parser::default();
    let error = parser.push(&vec![b' '; MAX_BYTES + 1]).unwrap_err();
    assert_eq!(error.validation_reason(), Some(refusal::TOO_LARGE));
}

#[test]
fn only_enabled_sources_within_their_validity_are_usable_in_kind_order() {
    let now: DateTime<Utc> = "2030-05-10T12:00:00Z".parse().unwrap();
    let source = |key: &str, kind, enabled, valid_until| OfferSource {
        key: key.into(),
        kind,
        name: key.into(),
        enabled,
        valid_until,
    };
    let index = OfferIndex {
        built_at: now,
        received_at: now,
        digest: String::new(),
        accepted: 0,
        unmatched: 0,
        sources: vec![
            source("public", OfferSourceKind::PublicIndexer, true, None),
            source("off", OfferSourceKind::Drive, false, None),
            source("ended", OfferSourceKind::Playlist, true, Some(now)),
            source(
                "playlist",
                OfferSourceKind::Playlist,
                true,
                Some(now + TimeDelta::days(1)),
            ),
            source("drive", OfferSourceKind::Drive, true, None),
        ],
    };
    let keys: Vec<_> = index.usable(now).iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["drive", "playlist", "public"]);
}
