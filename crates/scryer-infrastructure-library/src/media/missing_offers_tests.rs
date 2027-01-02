use std::collections::HashMap;
use std::sync::Arc;

use chrono::TimeDelta;
use scryer_application::missing_offers::{
    Language, MissingOffer, MissingOffers, OfferDoubt, RETENTION_DAYS, SendSummary, refusal,
};
use serde_json::{Value, json};

use super::*;
use crate::media::catalog_sources::tests::{Harness, on_both_engines_with_catalog};

on_both_engines_with_catalog!(
    offers_reach_every_item_their_numbers_name,
    the_same_list_writes_nothing_and_a_new_one_only_the_difference,
    a_refused_send_leaves_the_list_as_it_was,
    the_best_offer_follows_certainty_quality_and_the_source,
    a_list_no_send_renews_is_removed,
    reads_use_their_indexes,
);

/// More than one page of hashes and several write batches.
const MANY: usize = 10_500;

fn now() -> DateTime<Utc> {
    "2030-05-10T12:00:00Z".parse().unwrap()
}

fn offers(harness: &Harness) -> MissingOffers {
    MissingOffers::new(Arc::new(MissingOfferStore::new(harness.datastore.clone())))
}

/// `per_title` episodes in season 1 of each of `series` titles, and the titles
/// the lookups must tell apart.
async fn seed(harness: &Harness, series: usize, per_title: usize) {
    let text = |value: &str| SqlArg::Text(value.into());
    for (id, facet, tmdb) in [
        ("movie", "movie", 1),
        // The same number on TMDB, as a series.
        ("namesake", "series", 1),
        ("gone", "movie", 2),
        // The same series in two libraries, one with padded numbers.
        ("first", "series", 3),
        ("second", "anime", 3),
    ] {
        title(harness, id, facet, tmdb).await;
    }
    harness
        .exec(
            "UPDATE titles SET deleted_at = '2030-01-01T00:00:00Z' WHERE id = 'gone'",
            vec![],
        )
        .await;
    for (id, title_id, season, episode) in [
        ("namesake-1", "namesake", "1", Some("1")),
        ("first-2", "first", "1", Some("2")),
        ("second-2", "second", "01", Some("02")),
        ("second-half", "second", "01", Some("2.5")),
        ("second-none", "second", "01", None),
        ("first-other", "first", "2", Some("2")),
    ] {
        harness
            .exec(
                "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                                       monitored, created_at)
                 VALUES ({}, {}, 'standard', {}, {}, FALSE, '2030-01-01T00:00:00Z')",
                vec![
                    text(id),
                    text(title_id),
                    text(season),
                    SqlArg::OptText(episode.map(Into::into)),
                ],
            )
            .await;
    }
    for number in 0..series {
        title(harness, &format!("s{number}"), "series", 1_000 + number).await;
    }
    if series > 0 {
        let numbers = |count: usize| {
            format!(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {count})"
            )
        };
        harness
            .exec(
                &format!(
                    "INSERT INTO episodes (id, title_id, episode_type, season_number,
                                           episode_number, monitored, created_at)
                     {} SELECT t.id || '-' || n.i, t.id, 'standard', '1', CAST(n.i AS TEXT), FALSE,
                               '2030-01-01T00:00:00Z'
                     FROM titles t CROSS JOIN n WHERE t.id LIKE 's%' AND t.id <> 'second'",
                    numbers(per_title)
                ),
                vec![],
            )
            .await;
    }
}

async fn title(harness: &Harness, id: &str, facet: &str, tmdb: usize) {
    let text = |value: &str| SqlArg::Text(value.into());
    let library = format!("library-of-{id}");
    harness
        .exec(
            "INSERT INTO titles (id, name, name_normalized, facet, monitored, status, tags,
                                 external_ids, created_at, library_id, root_folder_id)
             VALUES ({}, {}, {}, {}, TRUE, 'active', '[]', '[]', '2030-01-01T00:00:00Z', {}, 'root')",
            vec![text(id), text(id), text(id), text(facet), text(&library)],
        )
        .await;
    harness
        .exec(
            "INSERT INTO title_external_ids (id, title_id, library_id, source, external_kind,
                                             external_id, external_key, created_at, updated_at)
             VALUES ({}, {}, {}, 'tmdb', '', {}, {}, '2030-01-01T00:00:00Z', '2030-01-01T00:00:00Z')",
            vec![
                text(&format!("external-{id}")),
                text(id),
                text(&library),
                text(&tmdb.to_string()),
                text(&format!("tmdb:{tmdb}")),
            ],
        )
        .await;
}

fn sources() -> Value {
    json!([
        {"key": "list", "kind": "PLAYLIST", "name": "Fonte A", "enabled": true,
         "validUntil": "2030-05-20T00:00:00Z"},
        {"key": "drive", "kind": "DRIVE", "name": "Fonte B", "enabled": true},
        {"key": "off", "kind": "DRIVE", "name": "Fonte C", "enabled": false}
    ])
}

fn movie(tmdb: usize) -> Value {
    json!({"kind": "movie", "tmdb": tmdb})
}

fn episode(tmdb: usize, season: usize, episode: usize) -> Value {
    json!({"kind": "episode", "tmdb": tmdb, "season": season, "episode": episode})
}

/// An offer, with the fields of `more` over the usual ones.
fn offer(source: &str, reference: &str, target: Value, more: Value) -> Value {
    let mut line = json!({
        "type": "offer", "target": target, "source": source, "offer": reference,
        "intent": "MISSING", "certain": true, "rank": 0, "fileName": format!("{reference}.mkv")
    });
    line.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    line
}

fn lines(offers: &[Value]) -> Vec<u8> {
    let mut bytes = json!({
        "type": "header", "format": 1, "builtAt": "2030-05-10T05:10:00.123456Z",
        "sources": sources()
    })
    .to_string()
    .into_bytes();
    bytes.push(b'\n');
    for offer in offers {
        bytes.extend(offer.to_string().into_bytes());
        bytes.push(b'\n');
    }
    let end = json!({
        "type": "end", "count": offers.len(), "blake3": blake3::hash(&bytes).to_hex().to_string()
    });
    bytes.extend(end.to_string().into_bytes());
    bytes
}

async fn send_at(
    offers: &MissingOffers,
    bytes: &[u8],
    allow_shrink: bool,
    at: DateTime<Utc>,
) -> AppResult<SendSummary> {
    let mut send = offers.begin(at)?;
    for chunk in bytes.chunks(64 * 1024) {
        send.push(chunk)?;
    }
    send.finish(allow_shrink).await
}

async fn send(offers: &MissingOffers, lines_of: &[Value]) -> SendSummary {
    send_at(offers, &lines(lines_of), false, now())
        .await
        .expect("the list is accepted")
}

fn many(count: usize, per_title: usize) -> Vec<Value> {
    (0..count)
        .map(|n| {
            offer(
                if n % 2 == 0 { "list" } else { "drive" },
                &format!("ref-{n}"),
                episode(1_000 + n / per_title, 1, n % per_title + 1),
                json!({"height": 1080, "language": "DUAL", "videoCodec": "h264",
                       "container": "mkv", "sizeBytes": 1_600_000_000u64 + n as u64}),
            )
        })
        .collect()
}

async fn stored(harness: &Harness) -> i64 {
    harness
        .count("SELECT COUNT(*) AS n FROM ps_missing_offers", &[])
        .await
}

/// Rows SQLite changed so far. PostgreSQL has no such counter per session.
async fn changes(harness: &Harness) -> Option<i64> {
    if harness.postgres_engine() {
        return None;
    }
    Some(harness.count("SELECT total_changes() AS n", &[]).await)
}

async fn best(offers: &MissingOffers, items: &[OfferItem]) -> HashMap<String, MissingOffer> {
    offers.best(items, now()).await.unwrap()
}

async fn offers_reach_every_item_their_numbers_name(harness: &Harness) {
    seed(harness, 0, 0).await;
    let offers = offers(harness);
    let summary = send(
        &offers,
        &[
            offer(
                "drive",
                "film",
                movie(1),
                json!({"certain": false, "doubt": "IDENTITY", "height": 2160,
                       "bitrateKbps": 9000, "language": "DUBBED", "durationMs": 5_400_000,
                       "sizeBytes": 5_000_000_000u64}),
            ),
            offer("drive", "two-libraries", episode(3, 1, 2), json!({})),
            offer("drive", "no-episode", episode(3, 1, 9), json!({})),
            offer("drive", "deleted", movie(2), json!({})),
            offer("drive", "not-here", movie(99), json!({})),
        ],
    )
    .await;
    assert_eq!(
        summary,
        SendSummary {
            accepted: 3,
            unmatched: 3,
            written: 3,
            removed: 0
        }
    );
    let items = [
        OfferItem::movie("movie"),
        OfferItem::episode("namesake", "namesake-1"),
        OfferItem::episode("first", "first-2"),
        OfferItem::episode("second", "second-2"),
        OfferItem::episode("second", "second-half"),
        OfferItem::episode("first", "first-other"),
    ];
    let found = best(&offers, &items).await;
    let mut keys: Vec<_> = found.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["episode:first-2", "episode:second-2", "movie:movie"]);
    let film = &found["movie:movie"];
    assert_eq!(film.source.name, "Fonte B");
    assert_eq!(film.details.doubt, Some(OfferDoubt::Identity));
    assert_eq!(film.details.language, Some(Language::Dubbed));
    assert_eq!(film.details.height, Some(2160));
    assert_eq!(film.details.bitrate_kbps, Some(9000));
    assert_eq!(film.details.size_bytes, Some(5_000_000_000));
    assert_eq!(film.details.file_name, "film.mkv");
}

async fn the_same_list_writes_nothing_and_a_new_one_only_the_difference(harness: &Harness) {
    let per_title = 500;
    seed(harness, MANY / per_title, per_title).await;
    let offers = offers(harness);
    let store = MissingOfferStore::new(harness.datastore.clone());
    let mut list = many(MANY, per_title);
    let first = send(&offers, &list).await;
    assert_eq!(
        (first.accepted, first.unmatched, first.written),
        (MANY as i64, 0, MANY)
    );
    assert_eq!(stored(harness).await, MANY as i64);
    let index = store.index().await.unwrap().unwrap();

    let before = changes(harness).await;
    let again = send_at(&offers, &lines(&list), false, now() + TimeDelta::hours(23))
        .await
        .unwrap();
    assert_eq!((again.written, again.removed), (0, 0));
    assert_eq!(changes(harness).await, before);
    assert_eq!(store.index().await.unwrap().unwrap(), index);

    // A program that is alive keeps the same list from ageing.
    let later = now() + TimeDelta::days(1);
    send_at(&offers, &lines(&list), false, later).await.unwrap();
    assert_eq!(store.index().await.unwrap().unwrap().received_at, later);

    list[0]["height"] = json!(720);
    list.pop();
    let changed = send(&offers, &list).await;
    assert_eq!((changed.written, changed.removed), (1, 1));
    assert_eq!(stored(harness).await, MANY as i64 - 1);
    let item = OfferItem::episode("s0", "s0-1");
    assert_eq!(
        best(&offers, &[item]).await["episode:s0-1"].details.height,
        Some(720)
    );
}

async fn a_refused_send_leaves_the_list_as_it_was(harness: &Harness) {
    seed(harness, 1, 10).await;
    let offers = offers(harness);
    let list = many(10, 10);
    send(&offers, &list).await;
    let before = changes(harness).await;

    let complete = lines(&list);
    let cut = complete.len() / 2;
    let mut unsafe_list = list.clone();
    unsafe_list[3]["fileName"] = json!("https://example.invalid/a.mkv");
    for (bytes, reason) in [
        (complete[..cut].to_vec(), refusal::INCOMPLETE),
        (lines(&unsafe_list), refusal::UNSAFE_TEXT),
        (lines(&list[..4]), refusal::SHRINK_REFUSED),
    ] {
        let error = send_at(&offers, &bytes, false, now()).await.unwrap_err();
        assert_eq!(error.validation_reason(), Some(reason));
    }
    // A send that is dropped halfway stores nothing and frees its place.
    let mut dropped = offers.begin(now()).unwrap();
    dropped.push(&complete[..cut]).unwrap();
    assert_eq!(
        offers.begin(now()).err().unwrap().validation_reason(),
        Some(refusal::BUSY)
    );
    drop(dropped);
    assert_eq!(stored(harness).await, 10);
    assert_eq!(changes(harness).await, before);

    // Half of the list is still accepted, and less when asked for.
    assert_eq!(send(&offers, &list[..5]).await.removed, 5);
    let summary = send_at(&offers, &lines(&list[..1]), true, now())
        .await
        .unwrap();
    assert_eq!((summary.accepted, summary.removed), (1, 4));
}

async fn the_best_offer_follows_certainty_quality_and_the_source(harness: &Harness) {
    seed(harness, 1, 6).await;
    let offers = offers(harness);
    let target = |number| episode(1_000, 1, number);
    send(
        &offers,
        &[
            // Certain beats a better doubtful copy.
            offer("drive", "1-doubt", target(1), json!({"certain": false})),
            offer("list", "1-sure", target(1), json!({"rank": 5})),
            // Quality beats the order of the sources.
            offer("drive", "2-low", target(2), json!({"rank": 1})),
            offer("list", "2-high", target(2), json!({})),
            // The order of the sources decides a tie.
            offer("list", "3-list", target(3), json!({"state": "QUEUED"})),
            offer("drive", "3-drive", target(3), json!({})),
            // A source that is off offers nothing.
            offer("off", "4-off", target(4), json!({"state": "QUEUED"})),
            // A better copy of something present is not a missing item.
            offer(
                "drive",
                "5-better",
                target(5),
                json!({"intent": "BETTER", "gain": "HEIGHT"}),
            ),
        ],
    )
    .await;
    let items: Vec<_> = (1..=6)
        .map(|n| OfferItem::episode("s0", &format!("s0-{n}")))
        .collect();
    let names = |found: &HashMap<String, MissingOffer>| -> Vec<Option<String>> {
        items
            .iter()
            .map(|item| {
                found
                    .get(&item.scope_key)
                    .map(|offer| offer.details.file_name.clone())
            })
            .collect()
    };
    let found = best(&offers, &items).await;
    let some = |name: &str| Some(format!("{name}.mkv"));
    assert_eq!(
        names(&found),
        [
            some("1-sure"),
            some("2-high"),
            some("3-drive"),
            None,
            None,
            None
        ]
    );
    // Queued through another source, it is still queued.
    assert_eq!(found["episode:s0-3"].item_state, ProducerState::Queued);
    assert_eq!(found["episode:s0-2"].item_state, ProducerState::None);

    // Once the playlist account ends, no new send is needed.
    let ended = offers
        .best(&items, now() + TimeDelta::days(30))
        .await
        .unwrap();
    assert_eq!(
        names(&ended),
        [
            some("1-doubt"),
            some("2-low"),
            some("3-drive"),
            None,
            None,
            None
        ]
    );
    assert_eq!(ended["episode:s0-3"].item_state, ProducerState::None);
}

async fn a_list_no_send_renews_is_removed(harness: &Harness) {
    seed(harness, 1, 10).await;
    let offers = offers(harness);
    let store = MissingOfferStore::new(harness.datastore.clone());
    offers.prune(now()).await.unwrap();
    send(&offers, &many(10, 10)).await;
    let end = now() + TimeDelta::days(RETENTION_DAYS);
    let before = changes(harness).await;
    offers.prune(end).await.unwrap();
    assert_eq!(changes(harness).await, before);
    let receiving = offers.begin(now()).unwrap();
    offers.prune(end + TimeDelta::seconds(1)).await.unwrap();
    assert_eq!(stored(harness).await, 10);
    drop(receiving);
    offers.prune(end + TimeDelta::seconds(1)).await.unwrap();
    assert_eq!(stored(harness).await, 0);
    assert_eq!(store.index().await.unwrap(), None);
}

async fn reads_use_their_indexes(harness: &Harness) {
    let per_title = 20;
    seed(harness, 100, per_title).await;
    send(&offers(harness), &many(2_000, per_title)).await;
    for table in [
        "titles",
        "title_external_ids",
        "episodes",
        "ps_missing_offers",
    ] {
        harness.exec(&format!("ANALYZE {table}"), vec![]).await;
    }
    let postgres = harness.postgres_engine();
    let json = |value: Value| SqlArg::Json(value);
    let (title_index, primary) = if postgres {
        ("ps_idx_missing_offers_title", "ps_missing_offers_pkey")
    } else {
        (
            "ps_idx_missing_offers_title",
            "sqlite_autoindex_ps_missing_offers_1",
        )
    };
    for (sql, args, table, index) in [
        (
            best_sql(postgres),
            vec![
                json(json!([["s0", "episode:s0-1"], ["s0", "episode:s0-2"]])),
                json(json!(["drive", "list"])),
                SqlArg::Text("MISSING".into()),
            ],
            "ps_missing_offers",
            title_index,
        ),
        (
            HASHES_SQL.to_owned(),
            vec![SqlArg::Text("8".into()), SqlArg::I64(100)],
            "ps_missing_offers",
            primary,
        ),
        (
            titles_sql(postgres, false),
            vec![json(json!(["1000", "1001"]))],
            "title_external_ids",
            "idx_title_external_ids_source_value_nocase",
        ),
        (
            episodes_sql(postgres),
            vec![json(json!([["s0", "1", "01", "001"]]))],
            "episodes",
            "idx_episodes_title",
        ),
    ] {
        let plan = harness.plan(&sql, args).await;
        assert!(
            plan.iter().any(|line| line.contains(index)),
            "{table} without {index}: {plan:?}"
        );
        assert!(
            !plan
                .iter()
                .any(|line| line.contains(&format!("Seq Scan on {table}"))
                    || line.starts_with("SCAN o")
                    || line.starts_with("SCAN x")
                    || line.starts_with("SCAN e")),
            "{table}: {plan:?}"
        );
    }
}

/// Times a list of the size the programs send. Run by hand:
/// `-E 'test(/measure_a_full_list/)' --run-ignored only --no-capture`.
#[tokio::test]
#[ignore = "a measurement, not a check"]
async fn measure_a_full_list() {
    let Some(harness) = Harness::postgres_with_catalog("measure_a_full_list").await else {
        return;
    };
    // 45,000 offers over 1,450 titles, in a catalog with ten times as many
    // episodes.
    let (titles, per_title, count) = (1_450, 310, 45_000);
    seed(&harness, titles, per_title).await;
    // Seasons of 31 episodes, one of them in the list.
    harness
        .exec(
            "UPDATE episodes
             SET season_number = CAST((CAST(episode_number AS INTEGER) - 1) / 31 + 1 AS TEXT),
                 episode_number = CAST((CAST(episode_number AS INTEGER) - 1) % 31 + 1 AS TEXT)
             WHERE id LIKE 's%-%' AND title_id <> 'second'",
            vec![],
        )
        .await;
    for table in ["titles", "title_external_ids", "episodes"] {
        harness.exec(&format!("ANALYZE {table}"), vec![]).await;
    }
    let list: Vec<_> = (0..count)
        .map(|n| {
            let mut line = many(1, per_title).remove(0);
            line["offer"] = json!(format!("ref-{n}"));
            line["target"] = episode(1_000 + n % titles, 1, n / titles + 1);
            line
        })
        .collect();
    let bytes = lines(&list);
    let offers = offers(&harness);
    eprintln!("list: {} offers, {} bytes", count, bytes.len());
    for step in ["first send", "same list", "one line changed"] {
        let bytes = if step == "one line changed" {
            let mut list = list.clone();
            list[0]["height"] = json!(720);
            lines(&list)
        } else {
            bytes.clone()
        };
        let started = std::time::Instant::now();
        let mut send = offers.begin(now()).unwrap();
        send.push(&bytes).unwrap();
        let parsed = started.elapsed();
        let summary = send.finish(false).await.unwrap();
        let stored = started.elapsed() - parsed;
        eprintln!("{step}: {parsed:?} to parse, {stored:?} to store, {summary:?}");
    }
    harness.exec("ANALYZE ps_missing_offers", vec![]).await;
    let items: Vec<_> = (1..=100)
        .map(|n| OfferItem::episode(&format!("s{n}"), &format!("s{n}-1")))
        .collect();
    let mut times = Vec::new();
    for _ in 0..50 {
        let started = std::time::Instant::now();
        let found = offers.best(&items, now()).await.unwrap();
        times.push(started.elapsed());
        assert_eq!(found.len(), 100);
    }
    times.sort_unstable();
    eprintln!(
        "best source of a page of 100: median {:?}, slowest {:?}",
        times[25], times[49]
    );
    let size = harness
        .count(
            "SELECT pg_total_relation_size('ps_missing_offers') AS n",
            &[],
        )
        .await;
    eprintln!("table with indexes: {size} bytes");
    harness.finish().await;
}
