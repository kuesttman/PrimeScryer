//! PSC-30 backend acceptance and opt-in scale measurements.
use std::time::{Duration, Instant};

use scryer_application::catalog_sources::comparison_ports::{ComparisonCursor, ComparisonRow};
use scryer_application::catalog_sources::{
    CatalogSourcesRuntime, ComparisonStatus, FetchLimits, HttpCatalogListFetcher, NewSourceInput,
    NewSourceOrigin, NullCatalogSourceEvents, SnapshotStatus, SyncTrigger,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::super::now;
use super::super::services::FixedClock;
use super::*;
use crate::encryption::EncryptionKey;
use crate::media::catalog_sources::KeyedSourceUrlCipher;

const SEED: u64 = 0x0003_0e2e;
const BOUND: Duration = Duration::from_secs(240);
const ANIME: &str = "Estação Celeste";
// The 50,000-offer benchmark crosses a tick boundary in both rounds.
const BENCHMARK_OFFER_BUDGET: u64 = 25_000;

/// Each group adds one version difference, one owned episode, one missing
/// anime episode, one unmatched movie and one ambiguous episode range.
/// The first ten offers give the review actions fixed, identifiable targets.
fn playlist_chunks(seed: u64, offers: usize) -> impl Iterator<Item = String> {
    assert!(offers >= 10);
    let mut list = String::from("#EXTM3U x-tvg-url=\"https://fixture.invalid/guide.xml\"\r\n");
    for (ordinal, (group, title)) in [
        ("Movies", "Quiet Harbor (2001) 1080p"),
        ("Movies", "Amber Coast (2002) 1080p"),
        ("Movies", "Silent Field (2003)"),
        ("Movies", "Twin Lanterns (2004)"),
        ("Movies", "Nowhere Story (2005)"),
        ("Series", "Signal Fire S01E01"),
        ("Series", "Signal Fire S01E02"),
        ("Movies", "Quiet Harbor (2001) 1080p"),
        ("Anime", "Estação Celeste S01E01"),
        ("Anime", "Estação Celeste S01E02"),
    ]
    .into_iter()
    .enumerate()
    {
        writeln!(
            list,
            "#EXTINF:-1 group-title=\"{group}\",{title}\r\nhttps://fixture.invalid/vod/{ordinal}.mkv\r"
        )
        .unwrap();
    }

    const GROUPS_PER_CHUNK: usize = 32;
    let groups = (offers - 10) / 5;
    let batches = (0..groups).step_by(GROUPS_PER_CHUNK).map(move |start| {
        let mut chunk = String::with_capacity(32 * 1024);
        for group in start..(start + GROUPS_PER_CHUNK).min(groups) {
            // A seeded, one-to-one numbering of the synthetic groups.
            let serial = seed.wrapping_add(group as u64);
            let movie = format!("À Deriva Épica {serial:012x} (2010)");
            let range = format!("Crônicas do Céu {serial:012x} S01E01E02");
            for (slot, (category, title)) in [
                ("Movies", "Amber Coast (2002) 1080p"),
                ("Series", "Signal Fire S01E01"),
                ("Anime", "Estação Celeste S01E01"),
                ("Movies", &movie),
                ("Series", &range),
            ]
            .into_iter()
            .enumerate()
            {
                writeln!(
                    chunk,
                    "#EXTINF:-1 tvg-id=\"Fixture-{serial:x}-{slot}\" tvg-name=\"Prévia {slot}\" \
                     tvg-logo=\"https://fixture.invalid/art/{slot}.png\" group-title=\"{category}\",{title}\r\n\
                     https://fixture.invalid/vod/{serial}-{slot}.mkv\r"
                )
                .unwrap();
            }
        }
        chunk
    });
    let mut tail = String::new();
    for ordinal in (10 + groups * 5)..offers {
        writeln!(
            tail,
            "#EXTINF:-1 group-title=\"Movies\",Remainder Reel {ordinal} (2010)\r\n\
             https://fixture.invalid/vod/remainder-{ordinal}.mkv\r"
        )
        .unwrap();
    }
    tail.push_str(
        "#EXTINF:-1,\r\nhttps://fixture.invalid/vod/no-title.mkv\r\n\
         #EXTINF:-1,Live fixture\r\nhttps://fixture.invalid/vod/live.m3u8\r\n",
    );
    std::iter::once(list)
        .chain(batches)
        .chain(std::iter::once(tail))
}

async fn serve_playlist(listener: TcpListener, offers: usize) -> i64 {
    let (mut stream, _) = listener.accept().await.expect("accept fixture connection");
    let mut request = Vec::new();
    let mut chunk = [0; 512];
    while !request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
        let size = stream.read(&mut chunk).await.expect("read fixture request");
        assert!(size > 0 && request.len() + size <= 4096);
        request.extend_from_slice(&chunk[..size]);
    }
    assert!(request.starts_with(b"GET /fixture.m3u8 HTTP/1.1\r\n"));
    // EOF delimits the body, so the fixture can stream without retaining it
    // or generating it twice to compute Content-Length.
    stream
        .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
        .await
        .expect("write header");
    let mut bytes = 0;
    for chunk in playlist_chunks(SEED, offers) {
        stream
            .write_all(chunk.as_bytes())
            .await
            .expect("write playlist chunk");
        bytes += chunk.len() as i64;
    }
    stream.shutdown().await.expect("finish playlist response");
    bytes
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PageRows {
    count: i64,
    // Kept only for the small exact comparison between databases.
    logical_order: Vec<ComparisonRow>,
}

async fn pages<F, Fut>(
    mut read: F,
    capture: bool,
    mut inspect: impl FnMut(&ComparisonRow),
) -> PageRows
where
    F: FnMut(Option<ComparisonCursor>) -> Fut,
    Fut: std::future::Future<Output = scryer_application::AppResult<ComparisonPage>>,
{
    let mut cursor = None;
    let mut previous = None;
    let mut result = PageRows::default();
    loop {
        let page = read(cursor).await.expect("read comparison page");
        for mut row in page.rows {
            inspect(&row);
            let key = (row.sort_key.clone(), row.offer_id.clone());
            assert!(previous.as_ref().is_none_or(|last| last < &key));
            previous = Some(key);
            result.count += 1;
            if capture {
                row.offer_id.clear();
                result.logical_order.push(row);
            }
        }
        let Some(next) = page.next else { break };
        cursor = Some(next);
    }
    // Offer IDs are random per snapshot. Compare the order of the sort-key
    // groups and their exact members. The loop checks the actual ID tiebreak.
    result.logical_order.sort_by(|left, right| {
        (&left.sort_key, left.offer_key.as_str()).cmp(&(&right.sort_key, right.offer_key.as_str()))
    });
    result
}

async fn upstream_counts(harness: &Harness) -> Vec<i64> {
    let mut counts = Vec::new();
    for query in [
        "SELECT COUNT(*) AS n FROM titles",
        "SELECT COUNT(*) AS n FROM episodes",
        "SELECT COUNT(*) AS n FROM media_files",
        "SELECT COUNT(*) AS n FROM file_episode_map",
        "SELECT COUNT(*) AS n FROM wanted_items",
        "SELECT COUNT(*) AS n FROM pending_releases",
        "SELECT COUNT(*) AS n FROM download_queue_commands",
    ] {
        counts.push(harness.count(query, &[]).await);
    }
    counts
}

async fn catalog_contents(harness: &Harness) -> Vec<Vec<String>> {
    // Compare before and after within each engine. These tables contain only
    // the small seeded catalog, so snapshot the fixture rows in key order.
    let json_array = if harness.postgres_engine() {
        "json_build_array"
    } else {
        "json_array"
    };
    let mut tables = Vec::new();
    for (table, key, fields) in [
        (
            "titles",
            "id",
            "id, name, facet, folder_path, library_id, root_folder_id, monitored,
             year, overview, imdb_id, metadata_language, metadata_fetched_at, tags, aliases",
        ),
        (
            "episodes",
            "id",
            "id, title_id, season_number, episode_number, episode_type, title,
             overview, monitored, air_date, duration_seconds",
        ),
        (
            "media_files",
            "id",
            "id, title_id, file_path, original_file_path, size_bytes, scan_status, role,
             video_width, video_height, video_codec, audio_codec, resolution",
        ),
        (
            "file_episode_map",
            "file_id, episode_id",
            "file_id, episode_id, is_filler, role",
        ),
        (
            "title_external_ids",
            "id",
            "id, title_id, source, external_id",
        ),
    ] {
        let sql = format!(
            "SELECT CAST({json_array}({fields}) AS TEXT) AS contents FROM {table} ORDER BY {key}"
        );
        let rows = harness.rows(&sql, &[]).await;
        tables.push(
            rows.iter()
                .map(|row| row.text("contents").expect("fixture row contents"))
                .collect(),
        );
    }
    tables
}

async fn run_round(job: &CatalogSourceJob, offers: u64, activated: u64, benchmark: bool) -> u64 {
    let mut compared = 0;
    let mut tick = 0;
    loop {
        tick += 1;
        let report = job.tick().await.expect("catalog source tick runs");
        assert!(!report.has_failures(), "{report:?}");
        assert_eq!(report.activated, if tick == 1 { activated } else { 0 });
        compared += report.offers_compared;
        assert!(compared <= offers, "{report:?}");
        if report.comparisons_completed > 0 {
            assert_eq!(report.comparisons_completed, 1, "{report:?}");
            assert_eq!(compared, offers, "{report:?}");
            if benchmark && offers > BENCHMARK_OFFER_BUDGET {
                assert!(tick > 1, "the benchmark round must resume on another tick");
            }
            return tick;
        }
        assert!(benchmark, "the regular comparison must finish in one tick");
        assert!(
            report.offers_compared > 0,
            "the round must advance on each tick"
        );
    }
}

fn assert_incomplete_plan(plan: ComparisonPage) {
    assert!(plan.rows.is_empty());
    assert_eq!(
        plan.warning.map(|warning| warning.as_str()),
        Some("COMPARISON_INCOMPLETE")
    );
    let state = plan.state.expect("active snapshot");
    assert_eq!(state.comparison_status, ComparisonStatus::Pending);
    assert_eq!(state.counts, None);
}

#[derive(Debug, PartialEq, Eq)]
struct Scenario {
    fingerprint: String,
    verdicts: Vec<PageRows>,
    queue: PageRows,
    plan: PageRows,
    filtered_plan: PageRows,
}

async fn scenario(harness: &Harness, offers: usize, capture: bool) -> Scenario {
    seed_catalog(harness).await;
    add_title(harness, "anime-celeste", ANIME, MediaFacet::Anime, None).await;
    add_episode(harness, "ep-anime-1", "anime-celeste", "1", "1").await;
    add_episode(harness, "ep-anime-2", "anime-celeste", "1", "2").await;
    let before = upstream_counts(harness).await;
    let catalog_before = catalog_contents(harness).await;
    assert_eq!(&before[4..], &[0, 0, 0]);

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP fixture");
    let address = listener.local_addr().expect("fixture address");
    let server = tokio::spawn(serve_playlist(listener, offers));
    let store = Arc::new(harness.store.clone());
    let events = Arc::new(NullCatalogSourceEvents);
    let clock = Arc::new(FixedClock(Mutex::new(now())));
    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    let mut runtime = CatalogSourcesRuntime::new(
        store.clone(),
        Arc::new(KeyedSourceUrlCipher::new(Arc::new(std::sync::RwLock::new(
            Some(EncryptionKey::generate()),
        )))),
        Arc::new(HttpCatalogListFetcher::for_fixture_ports(
            FetchLimits::default(),
            &[address.port()],
        )),
        events.clone(),
        clock.clone(),
        collector.clone(),
    );
    if !capture {
        let phase = CatalogComparisonPhase::new(ComparisonPhasePorts {
            comparisons: store,
            collector,
            events,
            clock,
        })
        .with_budget(BENCHMARK_OFFER_BUDGET);
        runtime.job = runtime.job.with_comparison(phase);
    }
    let source = runtime
        .sources
        .create(
            NewSourceInput {
                name: "Synthetic P0 playlist".into(),
                origin: NewSourceOrigin::Url(format!("http://{address}/fixture.m3u8")),
                sync_interval_seconds: None,
                enabled: true,
            },
            Some("fixture-operator".into()),
        )
        .await
        .expect("create URL source");
    let source = source.id;
    let comparison = &runtime.comparison;
    let limit = Some(97);
    let fields = ComparisonFields::ALL;
    let groups = ((offers - 10) / 5) as i64;
    let unmatched = groups + ((offers - 10) % 5) as i64;
    let elapsed = Instant::now();
    let initial_ticks = run_round(&runtime.job, offers as u64, 1, !capture).await;
    let bytes = server.await.expect("HTTP fixture served the playlist");
    let snapshots = runtime
        .sources
        .snapshots(&source, None, None)
        .await
        .expect("history");
    assert_eq!(snapshots.len(), 1);
    let snapshot = &snapshots[0];
    assert_eq!(snapshot.status, SnapshotStatus::Active);
    assert_eq!(snapshot.trigger, SyncTrigger::Schedule);
    assert_eq!(snapshot.entries_read, offers as i64 + 2);
    assert_eq!(snapshot.entries_accepted, offers as i64);
    assert_eq!(snapshot.entries_rejected, 2);
    assert_eq!(snapshot.duplicate_entries, 1);
    assert_eq!(snapshot.rejections.get(refusal::ENTRY_TITLE_MISSING), 1);
    assert_eq!(snapshot.rejections.get(refusal::ENTRY_LIVE_CHANNEL), 1);
    assert_eq!(snapshot.bytes_read, bytes);
    assert_eq!(snapshot.comparison_status, ComparisonStatus::Complete);
    assert_eq!(snapshot.comparison_run, 1);
    assert_eq!(snapshot.comparison_cursor, offers as i64);
    assert_eq!(
        comparison_of(harness, &snapshot.id).await.counts,
        [
            3 + groups,
            4 + groups,
            1 + groups,
            1 + unmatched,
            1 + groups
        ]
    );

    let twin_key = key_at(harness, &snapshot.id, 4).await;
    let twin = match_of(harness, &snapshot.id, &twin_key).await;
    assert_eq!(
        twin.reason_code.as_deref(),
        Some(refusal::COMPARE_AMBIGUOUS)
    );
    let review = comparison
        .review_queue(&source, None, limit, fields)
        .await
        .expect("review");
    // Only uncertain offers with at least one persisted candidate enter the
    // review queue (`Twin Lanterns` here); unknown-kind episode ranges with no
    // local namesake stay `uncertain` with `COMPARE_KIND_UNKNOWN` but outside
    // the queue.
    assert_eq!(review.rows.len(), 1);
    assert_eq!(review.rows[0].offer_key.as_str(), twin_key);
    let uncertain = comparison
        .verdict_page(&source, MatchVerdict::Uncertain, None, limit, fields)
        .await
        .expect("uncertain");
    let ignore_ranges: Vec<_> = uncertain
        .rows
        .iter()
        .filter(|row| row.reason_code == Some(refusal::COMPARE_KIND_UNKNOWN))
        .take(50)
        .map(|row| decide(&source, row.offer_key.as_str(), ReviewDecision::Ignore))
        .collect();
    assert_eq!(ignore_ranges.len(), 50);
    let before_review = pages(
        |cursor| comparison.review_queue(&source, cursor, limit, fields),
        false,
        |_| {},
    )
    .await;
    assert_eq!(before_review.count, 1);

    let missing_key = key_at(harness, &snapshot.id, 3).await;
    let upgrade_key = key_at(harness, &snapshot.id, 2).await;
    for action in [
        accept(&source, &twin_key, "movie-twin-a"),
        decide(&source, &missing_key, ReviewDecision::Reject),
        decide(&source, &upgrade_key, ReviewDecision::Ignore),
    ]
    .into_iter()
    .chain(ignore_ranges)
    {
        comparison
            .decide(action, "fixture-operator")
            .await
            .expect("apply review decision");
    }

    assert_incomplete_plan(
        comparison
            .acquisition_plan(&source, None, limit, fields, &[])
            .await
            .expect("pending plan"),
    );
    let queue_start = Instant::now();
    let pending_queue = pages(
        |cursor| comparison.review_queue(&source, cursor, limit, fields),
        false,
        |_| {},
    )
    .await;
    let pending_queue_time = queue_start.elapsed();
    assert_eq!(
        pending_queue.count, 0,
        "decided rows leave the queue before recomparison"
    );

    let review_ticks = run_round(&runtime.job, offers as u64, 0, !capture).await;
    let final_round = comparison_of(harness, &snapshot.id).await;
    assert_eq!(final_round.status, "complete");
    assert_eq!(final_round.run, 2);
    assert_eq!(final_round.cursor, offers as i64);
    assert_eq!(
        final_round.counts,
        [3 + groups, 4 + groups, 1 + groups, 2 + unmatched, groups]
    );
    let accepted = match_of(harness, &snapshot.id, &twin_key).await;
    assert_eq!(accepted.target_title_id.as_deref(), Some("movie-twin-a"));
    assert_eq!(accepted.decision.as_deref(), Some("accept"));
    assert_eq!(accepted.in_plan, 1);

    let verdicts = [
        (MatchVerdict::Owned, 3 + groups),
        (MatchVerdict::Missing, 4 + groups),
        (MatchVerdict::VersionDiffers, 1 + groups),
        (MatchVerdict::NotInCatalog, 2 + unmatched),
        (MatchVerdict::Uncertain, groups),
    ];
    let mut pages_by_verdict = Vec::new();
    for (verdict, expected) in verdicts {
        let rows = pages(
            |cursor| comparison.verdict_page(&source, verdict, cursor, limit, fields),
            capture,
            |_| {},
        )
        .await;
        assert_eq!(rows.count, expected, "{verdict:?}");
        pages_by_verdict.push(rows);
    }

    let queue = pages(
        |cursor| comparison.review_queue(&source, cursor, limit, fields),
        capture,
        |_| {},
    )
    .await;
    assert_eq!(queue.count, 0);
    let mut accepted_in_plan = false;
    let plan = pages(
        |cursor| comparison.acquisition_plan(&source, cursor, limit, fields, &[]),
        capture,
        |row| {
            let key = row.offer_key.as_str();
            assert_ne!(key, missing_key, "rejected offer in plan");
            assert_ne!(key, upgrade_key, "ignored offer in plan");
            if key == twin_key {
                assert_eq!(row.target_title_id.as_deref(), Some("movie-twin-a"));
                accepted_in_plan = true;
            }
        },
    )
    .await;
    assert_eq!(plan.count, 4 + 2 * groups);
    assert!(accepted_in_plan, "accepted offer missing from plan");
    let filter_start = Instant::now();
    let filtered_plan = pages(
        |cursor| comparison.acquisition_plan(&source, cursor, limit, fields, &[MediaFacet::Anime]),
        capture,
        |row| assert_ne!(row.target_facet, Some(MediaFacet::Anime)),
    )
    .await;
    let filtered_plan_time = filter_start.elapsed();
    assert_eq!(filtered_plan.count, plan.count - (2 + groups));
    let duration = elapsed.elapsed();
    assert_eq!(
        before,
        upstream_counts(harness).await,
        "catalog and acquisition tables held their counts"
    );
    assert_eq!(
        catalog_before,
        catalog_contents(harness).await,
        "catalog row contents stayed unchanged"
    );

    if !capture {
        let engine = if harness.postgres_engine() {
            "postgresql"
        } else {
            "sqlite"
        };
        let status = std::fs::read_to_string("/proc/self/status").expect("Linux process status");
        let peak_kib = status
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .and_then(|line| line.split_whitespace().next())
            .expect("peak resident memory in KiB");
        println!(
            "PSC30_BENCH {engine} {offers} {} {peak_kib} {} {} {initial_ticks} {review_ticks}",
            duration.as_millis(),
            pending_queue_time.as_millis(),
            filtered_plan_time.as_millis(),
        );
    }

    Scenario {
        fingerprint: snapshot
            .key_fingerprint
            .clone()
            .expect("snapshot key fingerprint"),
        verdicts: pages_by_verdict,
        queue,
        plan,
        filtered_plan,
    }
}

#[tokio::test]
async fn matches_backend_p0_between_sqlite_and_postgres() {
    tokio::time::timeout(BOUND, async {
        let sqlite = Harness::sqlite_with_catalog().await;
        let expected = scenario(&sqlite, 2_000, true).await;
        sqlite.finish().await;
        let Some(postgres) = Harness::postgres_with_catalog("backend_p0_parity").await else {
            assert!(
                std::env::var_os("GITHUB_ACTIONS").is_none(),
                "P0 parity requires SCRYER_TEST_POSTGRES_URL in GitHub Actions"
            );
            return;
        };
        let actual = scenario(&postgres, 2_000, true).await;
        postgres.finish().await;
        assert_eq!(actual, expected);
    })
    .await
    .expect("P0 parity scenario completes");
}

async fn measure(offers: usize, postgres: bool) {
    tokio::time::timeout(BOUND, async {
        let harness = if postgres {
            Harness::postgres_with_catalog("backend_p0_measurement")
                .await
                .expect("measurement requires the PostgreSQL test database")
        } else {
            Harness::sqlite_with_catalog().await
        };
        scenario(&harness, offers, false).await;
        harness.finish().await;
    })
    .await
    .expect("P0 measurement completes");
}

// Nextest runs each case in its own process, so the HWM is never inherited
// from a different fixture size or backend. It includes DB setup and harness
// overhead, but excludes the separate PostgreSQL server process.
#[tokio::test]
#[ignore = "PSC-30 opt-in Linux measurement"]
async fn measure_p0_sqlite_20k() {
    measure(20_000, false).await;
}

#[tokio::test]
#[ignore = "PSC-30 opt-in Linux measurement"]
async fn measure_p0_sqlite_50k() {
    measure(50_000, false).await;
}

#[tokio::test]
#[ignore = "PSC-30 opt-in Linux measurement"]
async fn measure_p0_postgres_20k() {
    measure(20_000, true).await;
}

#[tokio::test]
#[ignore = "PSC-30 opt-in Linux measurement"]
async fn measure_p0_postgres_50k() {
    measure(50_000, true).await;
}
