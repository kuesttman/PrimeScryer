use std::collections::VecDeque;
use std::fmt::Write as _;

use async_trait::async_trait;

use super::*;
use crate::catalog_sources::ports::OfferBatchOutcome;

/// A list of `count` films.
fn films(count: usize) -> Vec<u8> {
    let mut list = String::from("#EXTM3U\n");
    for n in 1..=count {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"Movies\",Fixture Film {n} (2001)\n\
             https://example.invalid/vod/{n}.mkv\n"
        );
    }
    list.into_bytes()
}

/// Builds `list` in memory, recording the size of each written batch.
fn build(list: &[u8], max_total_bytes: u64) -> (Result<Built, BuildStop>, Vec<usize>) {
    let mut batches = Vec::new();
    let limits = M3uLimits {
        max_total_bytes,
        ..M3uLimits::default()
    };
    let result = build_snapshot(list, limits, None, |batch| {
        batches.push(batch.len());
        Ok(OfferBatchOutcome::Written {
            rows: u64::try_from(batch.len()).unwrap_or(0),
        })
    });
    (result, batches)
}

fn refused(result: Result<Built, BuildStop>) -> &'static str {
    match result {
        Err(BuildStop::Refused(refusal, _)) => refusal.reason(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_list_is_written_in_batches_of_one_thousand() {
    let list = films(2_500);
    let (result, batches) = build(&list, MAX_LIST_BYTES);
    let built = result.expect("the list builds");
    assert_eq!(batches, vec![1_000, 1_000, 500]);
    assert_eq!(built.summary.entries_accepted, 2_500);
    assert_eq!(built.bytes_read, i64::try_from(list.len()).expect("small"));
    assert!(built.looks_like_m3u);
    assert!(!built.fingerprint.is_empty());
}

#[test]
fn the_end_of_the_reading_tells_empty_from_foreign() {
    let (header_only, batches) = build(b"#EXTM3U\n", MAX_LIST_BYTES);
    let header_only = header_only.expect("an empty list reads");
    assert!(batches.is_empty());
    assert_eq!(header_only.summary.entries_accepted, 0);
    assert!(header_only.looks_like_m3u, "an empty M3U list is EMPTY");

    let (nothing, _) = build(b"", MAX_LIST_BYTES);
    assert!(nothing.expect("an empty body reads").looks_like_m3u);

    let (html, _) = build(b"<html><body>a page</body></html>\n", MAX_LIST_BYTES);
    assert!(
        !html.expect("a page reads").looks_like_m3u,
        "a page is NOT_M3U"
    );
}

#[test]
fn an_hls_manifest_is_refused() {
    let (result, _) = build(
        b"#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n",
        MAX_LIST_BYTES,
    );
    assert_eq!(refused(result), refusal::HLS_MANIFEST);
}

#[test]
fn a_list_past_the_byte_limit_is_too_large() {
    let list = films(50);
    let (result, _) = build(&list, 1_024);
    assert_eq!(refused(result), refusal::BODY_TOO_LARGE);
}

#[test]
fn a_snapshot_no_longer_building_stops_the_reading() {
    let list = films(1_500);
    let mut calls = 0;
    let result = build_snapshot(&list[..], M3uLimits::default(), None, |_| {
        calls += 1;
        Ok(OfferBatchOutcome::NotBuilding)
    });
    assert!(matches!(result, Err(BuildStop::NotBuilding)));
    assert_eq!(calls, 1, "nothing is written after the stop");

    let result = build_snapshot(&list[..], M3uLimits::default(), None, |_| {
        Err(AppError::Repository("synthetic store failure".to_owned()))
    });
    match result {
        Err(BuildStop::Aborted(counts)) => assert_eq!(counts.entries_accepted, 1_000),
        other => panic!("expected an abort, got {other:?}"),
    }
}

#[test]
fn a_refusal_of_the_body_survives_the_parser() {
    let carried = M3uError::Read(io::Error::other(CatalogRefusal::new(
        refusal::FETCH_TIMEOUT,
    )));
    assert_eq!(read_refusal(&carried).reason(), refusal::FETCH_TIMEOUT);
    let plain = M3uError::Read(io::Error::from(io::ErrorKind::UnexpectedEof));
    assert_eq!(read_refusal(&plain).reason(), refusal::TRUNCATED);
}

/// Chunks, then an optional refusal.
struct Chunks(VecDeque<Vec<u8>>, Option<CatalogRefusal>);

#[async_trait]
impl CatalogListBody for Chunks {
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, CatalogRefusal> {
        match self.0.pop_front() {
            Some(chunk) => Ok(Some(chunk)),
            None => self.1.take().map_or(Ok(None), Err),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_body_reader_feeds_the_parser_across_chunks() {
    let list = films(30);
    let chunks: VecDeque<Vec<u8>> = list.chunks(7).map(<[u8]>::to_vec).collect();
    let handle = Handle::current();
    let built = tokio::task::spawn_blocking(move || {
        let reader = BodyReader::new(Box::new(Chunks(chunks, None)), handle);
        build_snapshot(reader, M3uLimits::default(), None, |batch| {
            Ok(OfferBatchOutcome::Written {
                rows: u64::try_from(batch.len()).unwrap_or(0),
            })
        })
    })
    .await
    .expect("joined")
    .expect("the list builds");
    assert_eq!(built.summary.entries_accepted, 30);

    let cut: VecDeque<Vec<u8>> = list.chunks(64).take(3).map(<[u8]>::to_vec).collect();
    let handle = Handle::current();
    let result = tokio::task::spawn_blocking(move || {
        let reader = BodyReader::new(
            Box::new(Chunks(
                cut,
                Some(CatalogRefusal::new(refusal::FETCH_TIMEOUT)),
            )),
            handle,
        );
        build_snapshot(reader, M3uLimits::default(), None, |_| {
            Ok(OfferBatchOutcome::Written { rows: 0 })
        })
    })
    .await
    .expect("joined");
    assert_eq!(refused(result), refusal::FETCH_TIMEOUT);
}

#[test]
fn inputs_never_print_their_bytes() {
    let input = SyncInput::upload(b"#EXTM3U\nsecret-bytes".to_vec(), false);
    let printed = format!("{input:?}");
    assert!(!printed.contains("secret"));
    assert!(printed.contains("upload_bytes"));
}

#[test]
fn tolerated_extinf_lines_are_counted_without_rejecting_entries() {
    let list = concat!(
        "#EXTM3U\n",
        "#EXTINF:-1,tvg-name=\"Fixture Film (2021)\" tvg-logo=\"https://example.invalid/a.png\" group-title=\"Movies\", Fixture Film (2021)\n",
        "https://example.invalid/movie/u/p/1.mkv\n",
        "#EXTINF:-1,tvg-name=\"Fixture Show (2017) - T1 - E1\" group-title=\"Series\", Fixture Show (2017) - T1 - E1\n",
        "https://example.invalid/series/u/p/2.mkv\n",
    );
    let (result, _) = build(list.as_bytes(), MAX_LIST_BYTES);
    let built = result.expect("the list builds");
    assert_eq!(built.summary.entries_accepted, 2);
    assert_eq!(built.summary.entries_rejected, 0);
    assert_eq!(built.tolerated_extinf, 2);
}
