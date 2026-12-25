//! The compare phase of the job and the comparison service over the real
//! store, on both engines.
//!
//! The scenarios with verdicts read a synthetic upstream catalog (titles
//! through the title repository, episodes, files and links with SQL) with the
//! SQL collector; the others run over an empty or scripted local catalog.
//! Every wait on a condition has a failure bound, the clock is fixed and
//! every value is synthetic.

use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use scryer_application::catalog_sources::comparison_ports::{
    BatchWriteOutcome, CatalogComparisonRepository, ClearOutcome, ComparisonBatchWrite,
    ComparisonFields, ComparisonPage, DecisionFields, RecomputeOutcome, RoundCompletion,
    RoundStart, VerdictCounts,
};
use scryer_application::catalog_sources::refusal;
use scryer_application::catalog_sources::{
    CATALOG_COMPARE_V2, CatalogComparisonPhase, CatalogSourceEvent, CatalogSourceJob,
    ComparisonPhasePorts, DecideInput, ImdbRelation, LocalFacts, LocalFactsCollectError,
    LocalFactsCollector, LocalFactsError, LocalFactsRequest, LocalTitle, LocalTitleKind,
    MatchVerdict, Possession, ReviewDecision, SyncRunOutcome, compare,
};
use scryer_application::{AppError, EpisodeMerge, ShowRepository, TitleRepository};
use scryer_domain::title_spelling::title_lookup_form;
use scryer_domain::{AnimeCommunitySeason, AnimeCommunitySeasonRange, MediaFacet, Title};

use super::services::{Area, EmptyCatalog, bounded, films};
use super::{Harness, now};
use crate::media::catalog_local_facts::CatalogLocalFactsStore;
use crate::media::shows::store::ShowStore;
use crate::media::titles::store::TitleStore;
use crate::queries::sql_runtime::{SqlArg, SqlRow};

mod numbering_changes;
mod p0;

on_both_engines_with_catalog!(
    a_tick_compares_the_active_snapshot_end_to_end,
    decisions_end_a_running_round_and_apply_in_the_next,
    an_offer_of_a_merged_episode_is_compared_again,
    service_refusals_are_coded,
    psc77d_v2_comparisons_recompute_within_budget_preserving_user_decisions,
    psc77d_v3_recomputes_an_uncertain_v2_episode,
);

on_both_engines!(
    the_budget_leaves_a_round_running_for_the_next_tick,
    a_round_that_fits_the_budget_exactly_completes_in_the_tick,
    a_decision_between_ticks_restarts_the_round,
    the_budget_rotates_between_sources,
    a_source_the_budget_did_not_reach_goes_first_next_tick,
    the_budget_charges_offers_whose_write_failed,
    collector_failures_fail_the_round_by_type,
    a_stored_decision_the_round_cannot_apply_fails_it,
    a_store_error_leaves_the_round_running,
    a_busy_comparison_lock_skips_the_source_without_writes,
    an_archive_under_the_round_ends_it_without_writes,
    an_idle_tick_writes_nothing,
);

// --- the synthetic upstream catalog ----------------------------------------

const USER: &str = "synthuser";
const PASS: &str = "synthpass";

fn fixture_title(id: &str, name: &str, facet: MediaFacet, year: Option<i32>) -> Title {
    Title {
        id: id.into(),
        library_id: scryer_domain::default_library_id_for_facet(&facet),
        name: name.into(),
        facet,
        monitored: true,
        tags: vec![],
        external_ids: vec![],
        root_folder_id: String::new(),
        created_by: None,
        created_at: Utc
            .timestamp_opt(1_800_000_000, 0)
            .single()
            .expect("fixed instant"),
        year,
        overview: None,
        poster_url: None,
        poster_source_url: None,
        background_url: None,
        background_source_url: None,
        sort_title: None,
        catalog_sort_key: String::new(),
        slug: None,
        imdb_id: None,
        runtime_minutes: None,
        popularity: None,
        canonical_tags: vec![],
        content_status: None,
        language: None,
        first_aired: None,
        network: None,
        studio: None,
        country: None,
        aliases: vec![],
        tagged_aliases: vec![],
        metadata_language: Some("eng".into()),
        metadata_fetched_at: None,
        min_availability: None,
        digital_release_date: None,
        movie_release_dates: None,
        folder_path: None,
    }
}

async fn add_title(harness: &Harness, id: &str, name: &str, facet: MediaFacet, year: Option<i32>) {
    let mut title = fixture_title(id, name, facet, year);
    let root = harness
        .rows(
            "SELECT id FROM library_roots WHERE library_id = {} LIMIT 1",
            &[SqlArg::Text(title.library_id.clone())],
        )
        .await;
    title.root_folder_id = root
        .first()
        .expect("a fresh install has a root for each default library")
        .text("id")
        .expect("root id");
    TitleRepository::create(&TitleStore::new(harness.datastore.clone()), title)
        .await
        .expect("fixture title should be created");
}

async fn add_episode(harness: &Harness, id: &str, title_id: &str, season: &str, episode: &str) {
    harness
        .exec(
            "INSERT INTO episodes (id, title_id, episode_type, season_number, episode_number,
                                   created_at)
             VALUES ({}, {}, 'standard', {}, {}, '2026-01-01T00:00:00Z')",
            vec![
                SqlArg::Text(id.to_owned()),
                SqlArg::Text(title_id.to_owned()),
                SqlArg::Text(season.to_owned()),
                SqlArg::Text(episode.to_owned()),
            ],
        )
        .await;
}

async fn add_file(harness: &Harness, id: &str, title_id: &str, width: i64, height: i64) {
    harness
        .exec(
            "INSERT INTO media_files (id, title_id, file_path, size_bytes, scan_status,
                                      created_at, video_width, video_height)
             VALUES ({}, {}, {}, 100, 'scanned', '2026-01-01T00:00:00Z', {}, {})",
            vec![
                SqlArg::Text(id.to_owned()),
                SqlArg::Text(title_id.to_owned()),
                SqlArg::Text(format!("/synthetic/{id}.mkv")),
                SqlArg::I64(width),
                SqlArg::I64(height),
            ],
        )
        .await;
}

async fn link_file(harness: &Harness, file_id: &str, episode_id: &str) {
    harness
        .exec(
            "INSERT INTO file_episode_map (file_id, episode_id) VALUES ({}, {})",
            vec![
                SqlArg::Text(file_id.to_owned()),
                SqlArg::Text(episode_id.to_owned()),
            ],
        )
        .await;
}

/// A local catalog with one case of each verdict for [`catalog_list`]:
/// an owned film and episode, a film owned at a lower resolution, a film and
/// an episode with no file, two films under one name, and a spare film for a
/// decision.
async fn seed_catalog(harness: &Harness) {
    add_title(
        harness,
        "movie-owned",
        "Quiet Harbor",
        MediaFacet::Movie,
        Some(2001),
    )
    .await;
    add_file(harness, "file-owned", "movie-owned", 1920, 1080).await;
    add_title(
        harness,
        "movie-differs",
        "Amber Coast",
        MediaFacet::Movie,
        Some(2002),
    )
    .await;
    add_file(harness, "file-differs", "movie-differs", 1280, 720).await;
    add_title(
        harness,
        "movie-missing",
        "Silent Field",
        MediaFacet::Movie,
        Some(2003),
    )
    .await;
    add_title(
        harness,
        "movie-twin-a",
        "Twin Lanterns",
        MediaFacet::Movie,
        Some(2004),
    )
    .await;
    add_title(
        harness,
        "movie-twin-b",
        "Twin Lanterns",
        MediaFacet::Movie,
        Some(2004),
    )
    .await;
    add_title(
        harness,
        "movie-spare",
        "Spare Reel",
        MediaFacet::Movie,
        Some(2006),
    )
    .await;
    add_title(
        harness,
        "series-signal",
        "Signal Fire",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(harness, "ep-signal-1", "series-signal", "1", "1").await;
    add_episode(harness, "ep-signal-2", "series-signal", "1", "2").await;
    add_file(harness, "file-signal-1", "series-signal", 1280, 720).await;
    link_file(harness, "file-signal-1", "ep-signal-1").await;
}

/// The list compared with [`seed_catalog`]: seven offers.
fn catalog_list() -> Vec<u8> {
    let entries = [
        ("Movies", "Quiet Harbor (2001) 1080p", "movie"),
        ("Movies", "Amber Coast (2002) 1080p", "movie"),
        ("Movies", "Silent Field (2003)", "movie"),
        ("Movies", "Twin Lanterns (2004)", "movie"),
        ("Movies", "Nowhere Story (2005)", "movie"),
        ("Series", "Signal Fire S01E01", "series"),
        ("Series", "Signal Fire S01E02", "series"),
    ];
    let mut list = String::from("#EXTM3U\n");
    for (n, (group, title, kind)) in entries.iter().enumerate() {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"{group}\",{title}\n\
             https://example.invalid/{kind}/{USER}/{PASS}/{n}.mkv\n"
        );
    }
    list.into_bytes()
}

// --- collectors --------------------------------------------------------------

/// A collector that can hold one batch before reading it, so a test can act
/// while a round is between its read and its write.
struct GatedCollector {
    inner: Arc<dyn LocalFactsCollector>,
    armed: AtomicBool,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl GatedCollector {
    fn over(inner: Arc<dyn LocalFactsCollector>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            armed: AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }

    /// The next batch waits for [`Self::open`].
    fn hold_next(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    async fn held(&self) {
        bounded(
            "the held batch reaches the collector",
            self.entered.notified(),
        )
        .await;
    }

    fn open(&self) {
        self.release.notify_one();
    }
}

#[async_trait]
impl LocalFactsCollector for GatedCollector {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            bounded("the release of the held batch", self.release.notified()).await;
        }
        self.inner.collect(requests).await
    }
}

/// What the scripted collector answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Script {
    Empty,
    TooLarge,
    ReadFails,
    Inconsistent,
    TooFewFacts,
    /// Each offer matches one local film whose id is outside the common id
    /// domain, as a row the upstream tables accept but the fork's projection
    /// refuses.
    ForeignLocalId,
}

struct ScriptedCollector(Mutex<Script>);

impl ScriptedCollector {
    fn set(&self, script: Script) {
        *self.0.lock().expect("lock") = script;
    }
}

#[async_trait]
impl LocalFactsCollector for ScriptedCollector {
    async fn collect<'a>(
        &self,
        requests: &[LocalFactsRequest<'a>],
    ) -> Result<Vec<LocalFacts>, LocalFactsCollectError> {
        let script = *self.0.lock().expect("lock");
        let empty = || LocalFacts::new(Vec::new(), 0, 0).expect("empty facts");
        match script {
            Script::Empty => Ok(requests.iter().map(|_| empty()).collect()),
            Script::TooLarge => Err(LocalFactsCollectError::BatchTooLarge {
                offers: requests.len(),
            }),
            Script::ReadFails => Err(LocalFactsCollectError::Read(AppError::Repository(
                "synthetic read failure".to_owned(),
            ))),
            Script::Inconsistent => Err(LocalFactsCollectError::Inconsistent {
                offer: 0,
                error: LocalFactsError::DuplicateTitle {
                    title_id: "synthetic-title".to_owned(),
                },
            }),
            Script::TooFewFacts => Ok(requests.iter().skip(1).map(|_| empty()).collect()),
            Script::ForeignLocalId => Ok(requests
                .iter()
                .map(|_| {
                    let title = LocalTitle {
                        title_id: "not a valid id".to_owned(),
                        facet: MediaFacet::Movie,
                        kind: LocalTitleKind::Movie,
                        under_form: true,
                        imdb: ImdbRelation::Absent,
                        year: Some(2001),
                        possession: Possession::NoLinkedFile,
                        episodes: Vec::new(),
                    };
                    LocalFacts::new(vec![title], 1, 0).expect("one title under the form")
                })
                .collect()),
        }
    }
}

// --- reading the store -------------------------------------------------------

fn snapshot_of(outcome: &SyncRunOutcome) -> String {
    match outcome {
        SyncRunOutcome::Activated { snapshot_id, .. } => snapshot_id.clone(),
        other => panic!("expected an activation, got {other:?}"),
    }
}

/// The comparison columns of a snapshot.
struct SnapshotComparison {
    status: String,
    run: i64,
    cursor: i64,
    policy_version: Option<String>,
    failure_reason: Option<String>,
    counts: [i64; 5],
}

async fn comparison_of(harness: &Harness, snapshot_id: &str) -> SnapshotComparison {
    let rows = harness
        .rows(
            "SELECT comparison_status, comparison_policy_version, comparison_failure_reason,
                    CAST(comparison_run AS BIGINT) AS run,
                    CAST(comparison_cursor AS BIGINT) AS cursor,
                    CAST(owned_count AS BIGINT) AS owned,
                    CAST(missing_count AS BIGINT) AS missing,
                    CAST(version_differs_count AS BIGINT) AS version_differs,
                    CAST(not_in_catalog_count AS BIGINT) AS not_in_catalog,
                    CAST(uncertain_count AS BIGINT) AS uncertain
               FROM ps_catalog_source_snapshots WHERE id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
    let row = rows.first().expect("the snapshot exists");
    let int = |column: &str| row.i64(column).expect("an integer");
    SnapshotComparison {
        status: row.text("comparison_status").expect("status"),
        run: int("run"),
        cursor: int("cursor"),
        policy_version: row.opt_text("comparison_policy_version").expect("text"),
        failure_reason: row.opt_text("comparison_failure_reason").expect("text"),
        counts: [
            int("owned"),
            int("missing"),
            int("version_differs"),
            int("not_in_catalog"),
            int("uncertain"),
        ],
    }
}

/// The comparison rows of a snapshot per verdict, in the order of
/// [`SnapshotComparison::counts`].
async fn rows_per_verdict(harness: &Harness, snapshot_id: &str) -> [i64; 5] {
    let rows = harness
        .rows(
            "SELECT verdict, COUNT(*) AS n FROM ps_catalog_matches
              WHERE snapshot_id = {} GROUP BY verdict",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await;
    let mut counts = [0; 5];
    for row in &rows {
        let slot = match row.text("verdict").expect("verdict").as_str() {
            "owned" => 0,
            "missing" => 1,
            "version_differs" => 2,
            "not_in_catalog" => 3,
            "uncertain" => 4,
            other => panic!("unexpected verdict {other}"),
        };
        counts[slot] = row.i64("n").expect("a count");
    }
    counts
}

async fn match_rows(harness: &Harness, snapshot_id: &str) -> i64 {
    harness
        .count(
            "SELECT COUNT(*) AS n FROM ps_catalog_matches WHERE snapshot_id = {}",
            &[SqlArg::Text(snapshot_id.to_owned())],
        )
        .await
}

/// The key of the offer listed as `name` (and episode number) in the
/// snapshot, found by the name's lookup form.
async fn key_of(
    harness: &Harness,
    snapshot_id: &str,
    normalized: &str,
    episode: Option<i64>,
) -> String {
    let rows = harness
        .rows(
            "SELECT offer_key, CAST(episode_number AS BIGINT) AS episode
               FROM ps_catalog_offers WHERE snapshot_id = {} AND title_normalized = {}",
            &[
                SqlArg::Text(snapshot_id.to_owned()),
                SqlArg::Text(title_lookup_form(normalized)),
            ],
        )
        .await;
    rows.iter()
        .find(|row| row.opt_i64("episode").expect("episode") == episode)
        .unwrap_or_else(|| panic!("an offer {normalized} {episode:?}"))
        .text("offer_key")
        .expect("key")
}

/// The key of the offer at `ordinal` in the snapshot.
async fn key_at(harness: &Harness, snapshot_id: &str, ordinal: i64) -> String {
    harness
        .rows(
            "SELECT offer_key FROM ps_catalog_offers WHERE snapshot_id = {} AND ordinal = {}",
            &[SqlArg::Text(snapshot_id.to_owned()), SqlArg::I64(ordinal)],
        )
        .await
        .first()
        .expect("an offer at the ordinal")
        .text("offer_key")
        .expect("key")
}

/// One comparison row by offer key.
struct MatchRow {
    verdict: String,
    reason_code: Option<String>,
    confidence: i64,
    target_title_id: Option<String>,
    target_episode_id: Option<String>,
    decision: Option<String>,
    in_plan: i64,
    in_review: i64,
    run: i64,
    policy_version: String,
}

async fn match_of(harness: &Harness, snapshot_id: &str, offer_key: &str) -> MatchRow {
    let rows = harness
        .rows(
            "SELECT verdict, reason_code, target_title_id, target_episode_id, decision, policy_version,
                    CAST(confidence AS BIGINT) AS confidence,
                    CAST(in_plan AS BIGINT) AS in_plan,
                    CAST(in_review AS BIGINT) AS in_review,
                    CAST(comparison_run AS BIGINT) AS run
               FROM ps_catalog_matches WHERE snapshot_id = {} AND offer_key = {}",
            &[
                SqlArg::Text(snapshot_id.to_owned()),
                SqlArg::Text(offer_key.to_owned()),
            ],
        )
        .await;
    let row: &SqlRow = rows.first().expect("the offer has a comparison row");
    MatchRow {
        verdict: row.text("verdict").expect("verdict"),
        reason_code: row.opt_text("reason_code").expect("text"),
        confidence: row.i64("confidence").expect("confidence"),
        target_title_id: row.opt_text("target_title_id").expect("text"),
        target_episode_id: row.opt_text("target_episode_id").expect("text"),
        decision: row.opt_text("decision").expect("text"),
        in_plan: row.i64("in_plan").expect("in_plan"),
        in_review: row.i64("in_review").expect("in_review"),
        run: row.i64("run").expect("run"),
        policy_version: row.text("policy_version").expect("policy"),
    }
}

fn completions(area: &Area) -> Vec<CatalogSourceEvent> {
    area.events
        .all()
        .into_iter()
        .filter(|event| matches!(event, CatalogSourceEvent::ComparisonCompleted { .. }))
        .collect()
}

fn keys(page: &ComparisonPage) -> Vec<String> {
    let mut keys: Vec<String> = page
        .rows
        .iter()
        .map(|row| row.offer_key.as_str().to_owned())
        .collect();
    keys.sort();
    keys
}

fn sorted(mut keys: Vec<String>) -> Vec<String> {
    keys.sort();
    keys
}

fn decide(source_id: &str, offer_key: &str, decision: ReviewDecision) -> DecideInput {
    DecideInput {
        source_id: source_id.to_owned(),
        offer_key: offer_key.to_owned(),
        decision,
        target_title_id: None,
        target_episode_id: None,
    }
}

fn accept(source_id: &str, offer_key: &str, title_id: &str) -> DecideInput {
    DecideInput {
        target_title_id: Some(title_id.to_owned()),
        ..decide(source_id, offer_key, ReviewDecision::Accept)
    }
}

/// A job over the area's ports whose compare phase has `budget` offers and
/// reads `collector`.
fn job_with_budget(
    area: &Area,
    collector: Arc<dyn LocalFactsCollector>,
    budget: u64,
) -> CatalogSourceJob {
    CatalogSourceJob::new(
        area.runtime.sync.clone(),
        area.store.clone(),
        area.store.clone(),
        area.clock.clone(),
    )
    .with_comparison(
        CatalogComparisonPhase::new(ComparisonPhasePorts {
            comparisons: area.store.clone(),
            collector,
            events: area.events.clone(),
            clock: area.clock.clone(),
        })
        .with_budget(budget),
    )
}

// --- scenarios ---------------------------------------------------------------

async fn a_tick_compares_the_active_snapshot_end_to_end(harness: &Harness) {
    seed_catalog(harness).await;
    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    let area = Area::with_collector(harness, collector).recovered().await;
    let source = area.source("Catalog list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, catalog_list(), false).await);
    assert_eq!(comparison_of(harness, &snapshot).await.status, "pending");

    // Before the round, the plan is empty and says why.
    let plan = area
        .runtime
        .comparison
        .acquisition_plan(&source.id, None, None, ComparisonFields::ALL, &[])
        .await
        .expect("the plan reads");
    assert!(plan.rows.is_empty());
    assert_eq!(
        plan.warning.map(|w| w.as_str()),
        Some("COMPARISON_INCOMPLETE")
    );

    assert!(area.runtime.job.has_work().await.expect("reads"));
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    assert_eq!(report.offers_compared, 7, "{report:?}");
    assert!(!report.has_failures(), "{report:?}");

    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(state.status, "complete");
    assert_eq!(state.run, 1);
    assert_eq!(state.cursor, 7);
    assert_eq!(state.policy_version.as_deref(), Some("catalog-compare-v3"));
    assert_eq!(state.failure_reason, None);
    // owned, missing, version_differs, not_in_catalog, uncertain.
    assert_eq!(state.counts, [2, 2, 1, 1, 1]);
    assert_eq!(rows_per_verdict(harness, &snapshot).await, state.counts);

    let key = |normalized: &'static str, episode: Option<i64>| {
        let snapshot = snapshot.clone();
        async move { key_of(harness, &snapshot, normalized, episode).await }
    };
    let owned = key("Quiet Harbor", None).await;
    let differs = key("Amber Coast", None).await;
    let missing = key("Silent Field", None).await;
    let twin = key("Twin Lanterns", None).await;
    let nowhere = key("Nowhere Story", None).await;
    let episode_owned = key("Signal Fire", Some(1)).await;
    let episode_missing = key("Signal Fire", Some(2)).await;
    for (offer_key, verdict, target) in [
        (&owned, "owned", Some("movie-owned")),
        (&differs, "version_differs", Some("movie-differs")),
        (&missing, "missing", Some("movie-missing")),
        (&twin, "uncertain", None),
        (&nowhere, "not_in_catalog", None),
        (&episode_owned, "owned", Some("series-signal")),
        (&episode_missing, "missing", Some("series-signal")),
    ] {
        let row = match_of(harness, &snapshot, offer_key).await;
        assert_eq!(row.verdict, verdict, "{offer_key}");
        assert_eq!(row.target_title_id.as_deref(), target, "{offer_key}");
        assert_eq!(row.run, 1);
        assert_eq!(row.policy_version, "catalog-compare-v3");
    }
    let twin_row = match_of(harness, &snapshot, &twin).await;
    assert_eq!(
        twin_row.reason_code.as_deref(),
        Some(refusal::COMPARE_AMBIGUOUS)
    );
    assert_eq!(twin_row.in_review, 1);

    let events = completions(&area);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0],
        CatalogSourceEvent::ComparisonCompleted {
            source_id: source.id.clone(),
            snapshot_id: snapshot.clone(),
            run: 1,
            counts: VerdictCounts {
                owned: 2,
                missing: 2,
                version_differs: 1,
                not_in_catalog: 1,
                uncertain: 1,
            },
        }
    );

    let comparison = &area.runtime.comparison;
    let queue = comparison
        .review_queue(&source.id, None, None, ComparisonFields::ALL)
        .await
        .expect("the queue reads");
    assert_eq!(keys(&queue), vec![twin.clone()]);
    assert!(!queue.partial);
    let missing_page = comparison
        .verdict_page(
            &source.id,
            MatchVerdict::Missing,
            None,
            None,
            ComparisonFields::ALL,
        )
        .await
        .expect("the verdict page reads");
    assert_eq!(
        keys(&missing_page),
        sorted(vec![missing.clone(), episode_missing.clone()])
    );
    let plan = comparison
        .acquisition_plan(&source.id, None, None, ComparisonFields::ALL, &[])
        .await
        .expect("the plan reads");
    assert_eq!(plan.warning, None);
    assert_eq!(
        keys(&plan),
        sorted(vec![
            differs.clone(),
            missing.clone(),
            episode_missing.clone()
        ])
    );
    let films_only = comparison
        .acquisition_plan(
            &source.id,
            None,
            None,
            ComparisonFields::ALL,
            &[MediaFacet::Series],
        )
        .await
        .expect("the plan reads");
    assert_eq!(keys(&films_only), sorted(vec![differs, missing]));
    // A page of one row, then the rest from its cursor.
    let first = comparison
        .acquisition_plan(&source.id, None, Some(1), ComparisonFields::ALL, &[])
        .await
        .expect("the plan reads");
    assert_eq!(first.rows.len(), 1);
    let rest = comparison
        .acquisition_plan(
            &source.id,
            first.next.clone(),
            Some(200),
            ComparisonFields::ALL,
            &[],
        )
        .await
        .expect("the next page reads");
    assert_eq!(rest.rows.len(), 2);

    // Nothing left: the next tick only reads.
    area.store.clear();
    assert!(!area.runtime.job.has_work().await.expect("reads"));
    let idle = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(idle.offers_compared, 0);
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
    assert_eq!(completions(&area).len(), 1);
}

async fn decisions_end_a_running_round_and_apply_in_the_next(harness: &Harness) {
    seed_catalog(harness).await;
    let gate = GatedCollector::over(Arc::new(CatalogLocalFactsStore::new(
        harness.datastore.clone(),
    )));
    let area = Area::with_collector(harness, gate.clone())
        .recovered()
        .await;
    let source = area.source("Catalog list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, catalog_list(), false).await);
    let missing = key_of(harness, &snapshot, "Silent Field", None).await;
    let differs = key_of(harness, &snapshot, "Amber Coast", None).await;
    let twin = key_of(harness, &snapshot, "Twin Lanterns", None).await;
    let nowhere = key_of(harness, &snapshot, "Nowhere Story", None).await;
    let episode_missing = key_of(harness, &snapshot, "Signal Fire", Some(2)).await;

    // A decision lands while the round holds its batch between read and
    // write: the write loses its compare-and-set and writes nothing.
    gate.hold_next();
    let runtime = area.runtime.clone();
    let tick = tokio::spawn(async move { runtime.job.tick().await });
    gate.held().await;
    assert_eq!(comparison_of(harness, &snapshot).await.status, "running");
    area.runtime
        .comparison
        .decide(decide(&source.id, &missing, ReviewDecision::Reject), "user")
        .await
        .expect("the decision is stored");
    gate.open();
    let report = bounded("the held tick", tick)
        .await
        .expect("the tick task")
        .expect("the tick runs");
    assert_eq!(report.comparisons_interrupted, 1, "{report:?}");
    assert_eq!(report.comparisons_completed, 0, "{report:?}");
    assert_eq!(report.offers_compared, 0, "{report:?}");
    assert!(!report.has_failures(), "{report:?}");
    assert_eq!(
        match_rows(harness, &snapshot).await,
        0,
        "nothing was written"
    );
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!((state.status.as_str(), state.run), ("pending", 1));
    assert!(completions(&area).is_empty());

    // The next tick starts a new round that applies the decision.
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    let rejected = match_of(harness, &snapshot, &missing).await;
    assert_eq!(rejected.verdict, "not_in_catalog");
    assert_eq!(rejected.decision.as_deref(), Some("reject"));
    assert_eq!((rejected.in_plan, rejected.in_review), (0, 0));
    assert_eq!(rejected.run, 2);

    // Section 8.1: ignore keeps the heuristic verdict out of the plan,
    // accept takes the decided target, and a removed target is uncertain.
    let comparison = &area.runtime.comparison;
    comparison
        .decide(decide(&source.id, &differs, ReviewDecision::Ignore), "user")
        .await
        .expect("ignored");
    comparison
        .decide(accept(&source.id, &twin, "movie-twin-a"), "user")
        .await
        .expect("accepted");
    comparison
        .decide(accept(&source.id, &nowhere, "movie-spare"), "user")
        .await
        .expect("accepted");
    TitleRepository::delete(&TitleStore::new(harness.datastore.clone()), "movie-spare")
        .await
        .expect("the target is removed");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "pending");
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");

    let ignored = match_of(harness, &snapshot, &differs).await;
    assert_eq!(ignored.verdict, "version_differs");
    assert_eq!(ignored.decision.as_deref(), Some("ignore"));
    assert_eq!((ignored.in_plan, ignored.in_review), (0, 0));
    let accepted = match_of(harness, &snapshot, &twin).await;
    assert_eq!(accepted.verdict, "missing");
    assert_eq!(accepted.target_title_id.as_deref(), Some("movie-twin-a"));
    assert_eq!(accepted.confidence, 100);
    assert_eq!((accepted.in_plan, accepted.in_review), (1, 0));
    let removed = match_of(harness, &snapshot, &nowhere).await;
    assert_eq!(removed.verdict, "uncertain");
    assert_eq!(
        removed.reason_code.as_deref(),
        Some(refusal::COMPARE_TARGET_REMOVED)
    );
    assert_eq!(removed.target_title_id, None);
    assert_eq!(removed.confidence, 100);
    assert_eq!((removed.in_plan, removed.in_review), (0, 0));

    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(state.run, 3);
    assert_eq!(rows_per_verdict(harness, &snapshot).await, state.counts);
    assert!(
        comparison
            .review_queue(&source.id, None, None, ComparisonFields::ALL)
            .await
            .expect("the queue reads")
            .rows
            .is_empty(),
        "every uncertain offer is decided"
    );
    let plan = comparison
        .acquisition_plan(&source.id, None, None, ComparisonFields::ALL, &[])
        .await
        .expect("the plan reads");
    assert_eq!(keys(&plan), sorted(vec![twin.clone(), episode_missing]));

    // Clearing a decision sets the comparison pending again; the plan waits.
    assert_eq!(
        comparison
            .clear_decision(&source.id, &twin)
            .await
            .expect("cleared"),
        ClearOutcome::Cleared
    );
    let plan = comparison
        .acquisition_plan(&source.id, None, None, ComparisonFields::ALL, &[])
        .await
        .expect("the plan reads");
    assert!(plan.rows.is_empty());
    assert_eq!(
        plan.warning.map(|w| w.as_str()),
        Some("COMPARISON_INCOMPLETE")
    );
    let decisions = comparison
        .decisions(&source.id, None, None, DecisionFields::ALL)
        .await
        .expect("the decisions read");
    assert_eq!(decisions.decisions.len(), 3);
}

/// The row a comparison points at was the double of another one and is gone.
/// The stored answer keeps its id, and the next round computes a new one.
async fn an_offer_of_a_merged_episode_is_compared_again(harness: &Harness) {
    seed_catalog(harness).await;
    add_episode(harness, "ep-signal-live", "series-signal", "1", "14").await;
    let area = Area::with_collector(
        harness,
        Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone())),
    )
    .recovered()
    .await;
    let source = area.source("Catalog list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, catalog_list(), false).await);
    let offer = key_of(harness, &snapshot, "Signal Fire", Some(2)).await;
    area.runtime.job.tick().await.expect("the tick runs");
    let before = match_of(harness, &snapshot, &offer).await;
    assert_eq!(before.target_episode_id.as_deref(), Some("ep-signal-2"));

    let merge = [EpisodeMerge {
        from: "ep-signal-2".into(),
        into: "ep-signal-live".into(),
    }];
    let retired = ShowStore::new(harness.datastore.clone())
        .merge_episodes("series-signal", &merge)
        .await
        .expect("the merge commits");
    assert_eq!(retired, ["ep-signal-2"]);
    let asked = area
        .store
        .settle_numbering_changes()
        .await
        .expect("the changes are settled");
    assert_eq!(asked, [source.id.as_str()], "without anyone asking for it");
    area.runtime.job.tick().await.expect("the tick runs");
    let after = match_of(harness, &snapshot, &offer).await;
    assert!(after.run > before.run);
    assert_ne!(after.target_episode_id.as_deref(), Some("ep-signal-2"));
    assert_eq!(
        after.reason_code.as_deref(),
        Some(refusal::COMPARE_EPISODE_UNKNOWN),
        "no numbering says which episode it is now"
    );
    assert_eq!(after.in_plan, 0);
}

async fn service_refusals_are_coded(harness: &Harness) {
    seed_catalog(harness).await;
    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    let area = Area::with_collector(harness, collector).recovered().await;
    let comparison = &area.runtime.comparison;
    let source = area.source("Catalog list").await;

    // A source with no snapshot yet has nothing to recompute.
    assert_eq!(
        comparison
            .request_recompute(&source.id)
            .await
            .expect("answers"),
        RecomputeOutcome::NoActiveSnapshot
    );
    let unknown = "00000000-0000-4000-8000-000000000000";
    let error = comparison
        .request_recompute(unknown)
        .await
        .expect_err("refused");
    assert_eq!(error.reason(), Some(refusal::NOT_FOUND));
    let error = comparison
        .request_recompute("not an id")
        .await
        .expect_err("refused");
    assert_eq!(error.reason(), Some(refusal::ID_INVALID));

    let snapshot = snapshot_of(&area.sync(&source.id, catalog_list(), false).await);
    area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");
    let missing = key_of(harness, &snapshot, "Silent Field", None).await;
    let episode = key_of(harness, &snapshot, "Signal Fire", Some(2)).await;

    area.store.clear();
    for (input, reason) in [
        (
            decide(&source.id, &"0".repeat(64), ReviewDecision::Reject),
            refusal::DECISION_OFFER_NOT_ACTIVE,
        ),
        (
            accept(&source.id, &missing, "no-such-title"),
            refusal::DECISION_TARGET_INVALID,
        ),
        (
            DecideInput {
                target_episode_id: Some("ep-signal-2".to_owned()),
                ..accept(&source.id, &episode, "movie-missing")
            },
            refusal::DECISION_TARGET_INVALID,
        ),
        (
            DecideInput {
                target_title_id: Some("movie-missing".to_owned()),
                ..decide(&source.id, &missing, ReviewDecision::Reject)
            },
            refusal::DECISION_TARGET_INVALID,
        ),
        (
            decide(unknown, &missing, ReviewDecision::Reject),
            refusal::NOT_FOUND,
        ),
        (
            decide(&source.id, "not-a-key", ReviewDecision::Reject),
            refusal::OFFER_KEY_INVALID,
        ),
    ] {
        let error = comparison.decide(input, "user").await.expect_err("refused");
        assert_eq!(error.reason(), Some(reason));
    }
    assert!(
        area.events
            .all()
            .iter()
            .all(|event| !matches!(event, CatalogSourceEvent::DecisionChanged { .. }))
    );
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");
    assert!(
        comparison
            .decisions(&source.id, None, None, DecisionFields::ALL)
            .await
            .expect("reads")
            .decisions
            .is_empty()
    );

    // An accepted episode of the target series, and the event after it.
    let decided = comparison
        .decide(
            DecideInput {
                target_episode_id: Some("ep-signal-2".to_owned()),
                ..accept(&source.id, &episode, "series-signal")
            },
            "user",
        )
        .await
        .expect("decided");
    assert_eq!(decided.decision, ReviewDecision::Accept);
    assert!(
        area.events
            .all()
            .contains(&CatalogSourceEvent::DecisionChanged {
                source_id: source.id.clone(),
                offer_key: decided.offer_key.clone(),
                decision: Some(ReviewDecision::Accept),
            })
    );
    assert_eq!(comparison_of(harness, &snapshot).await.status, "pending");
    assert_eq!(
        comparison
            .clear_decision(&source.id, &missing)
            .await
            .expect("answers"),
        ClearOutcome::NoDecision
    );

    // Recompute from complete sets pending.
    area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");
    assert_eq!(
        comparison
            .request_recompute(&source.id)
            .await
            .expect("answers"),
        RecomputeOutcome::Requested
    );
    assert_eq!(comparison_of(harness, &snapshot).await.status, "pending");

    // An archived source refuses all three, and its reads are empty.
    area.runtime
        .sources
        .archive(&source.id, Some("user".to_owned()))
        .await
        .expect("archived");
    let error = comparison
        .request_recompute(&source.id)
        .await
        .expect_err("refused");
    assert_eq!(error.reason(), Some(refusal::ARCHIVED));
    let error = comparison
        .decide(decide(&source.id, &missing, ReviewDecision::Ignore), "user")
        .await
        .expect_err("refused");
    assert_eq!(error.reason(), Some(refusal::ARCHIVED));
    let error = comparison
        .clear_decision(&source.id, &episode)
        .await
        .expect_err("refused");
    assert_eq!(error.reason(), Some(refusal::ARCHIVED));
    let page = comparison
        .verdict_page(
            &source.id,
            MatchVerdict::Missing,
            None,
            None,
            ComparisonFields::ALL,
        )
        .await
        .expect("reads");
    assert!(page.state.is_none() && page.rows.is_empty());
}

async fn the_budget_leaves_a_round_running_for_the_next_tick(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Large list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 1_500), false).await);
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 1);

    let first = job.tick().await.expect("the tick runs");
    assert_eq!(first.offers_compared, 1_000, "{first:?}");
    assert_eq!(first.comparisons_completed, 0, "{first:?}");
    assert!(
        first.comparisons_more_work,
        "a full budget with remaining offers should request a follow-up round: {first:?}"
    );
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("running", 1, 1_000)
    );
    assert_eq!(state.counts[3], 1_000);
    assert_eq!(match_rows(harness, &snapshot).await, 1_000);
    assert!(completions(&area).is_empty());

    let second = job.tick().await.expect("the tick runs");
    assert_eq!(second.offers_compared, 500, "{second:?}");
    assert_eq!(second.comparisons_completed, 1, "{second:?}");
    assert!(
        !second.comparisons_more_work,
        "a completed final batch should not request another follow-up: {second:?}"
    );
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("complete", 1, 1_500)
    );
    assert_eq!(state.counts, [0, 0, 0, 1_500, 0], "counted once");
    assert_eq!(rows_per_verdict(harness, &snapshot).await, state.counts);
    assert_eq!(completions(&area).len(), 1);
}

async fn a_round_that_fits_the_budget_exactly_completes_in_the_tick(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Large list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 2_000), false).await);
    // Two full batches and a budget of exactly two batches.
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 2_000);
    area.store.clear();

    let report = job.tick().await.expect("the tick runs");
    assert_eq!(report.offers_compared, 2_000, "{report:?}");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    assert!(
        !report.comparisons_more_work,
        "an exact-budget completion leaves no follow-up work: {report:?}"
    );
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("complete", 1, 2_000)
    );
    assert_eq!(state.counts, [0, 0, 0, 2_000, 0]);
    assert_eq!(completions(&area).len(), 1);
    // The end came from the store's check, not from a third, empty read.
    let calls = area.store.calls();
    let count = |name: &str| calls.iter().filter(|call| **call == name).count();
    assert_eq!(count("read_comparison_batch"), 2, "{calls:?}");
    assert_eq!(count("write_comparison_batch"), 2, "{calls:?}");
    assert_eq!(count("complete_comparison_round"), 1, "{calls:?}");
    assert!(!job.has_work().await.expect("reads"));
}

async fn a_decision_between_ticks_restarts_the_round(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Large list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 1_500), false).await);
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 1);
    job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "running");

    let decided = key_at(harness, &snapshot, 1).await;
    area.runtime
        .comparison
        .decide(decide(&source.id, &decided, ReviewDecision::Reject), "user")
        .await
        .expect("decided");
    // The decision set the comparison pending: the next tick starts a new
    // round from the first offer, with the counts reset.
    let second = job.tick().await.expect("the tick runs");
    assert_eq!(second.offers_compared, 1_000, "{second:?}");
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("running", 2, 1_000)
    );
    assert_eq!(state.counts[3], 1_000, "the counts restarted");
    let third = job.tick().await.expect("the tick runs");
    assert_eq!(third.comparisons_completed, 1, "{third:?}");
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!((state.status.as_str(), state.run), ("complete", 2));
    assert_eq!(state.counts, [0, 0, 0, 1_500, 0]);
    assert_eq!(
        harness
            .count(
                "SELECT COUNT(*) AS n FROM ps_catalog_matches
                  WHERE snapshot_id = {} AND comparison_run = 2",
                &[SqlArg::Text(snapshot.clone())],
            )
            .await,
        1_500
    );
    assert_eq!(
        match_of(harness, &snapshot, &decided)
            .await
            .decision
            .as_deref(),
        Some("reject")
    );
}

async fn the_budget_rotates_between_sources(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let mut snapshots = Vec::new();
    for (name, prefix) in [("First list", "Alpha"), ("Second list", "Beta")] {
        let source = area.source(name).await;
        let snapshot = snapshot_of(&area.sync(&source.id, films(prefix, 1_500), false).await);
        snapshots.push((source.id, snapshot));
    }
    snapshots.sort();
    let (first, second) = (snapshots[0].1.clone(), snapshots[1].1.clone());
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 1);

    job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, &first).await.cursor, 1_000);
    assert_eq!(comparison_of(harness, &second).await.status, "pending");
    // The budget ran out on the first source: the next tick starts after it.
    job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, &first).await.cursor, 1_000);
    assert_eq!(comparison_of(harness, &second).await.cursor, 1_000);
    for _ in 0..2 {
        job.tick().await.expect("the tick runs");
    }
    assert_eq!(comparison_of(harness, &first).await.status, "complete");
    assert_eq!(comparison_of(harness, &second).await.status, "complete");
    assert_eq!(completions(&area).len(), 2);
}

async fn a_source_the_budget_did_not_reach_goes_first_next_tick(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let mut sources = Vec::new();
    for name in ["First list", "Second list", "Third list"] {
        sources.push(area.source(name).await.id);
    }
    sources.sort();
    // The first source in the listing nearly fills a budget of two batches
    // and goes back to pending before every tick.
    let mut snapshots = Vec::new();
    for (source_id, (prefix, count)) in
        sources
            .iter()
            .zip([("Alpha", 1_500), ("Beta", 5), ("Gamma", 5)])
    {
        let outcome = area.sync(source_id, films(prefix, count), false).await;
        snapshots.push(snapshot_of(&outcome));
    }
    let (big, second, third) = (&snapshots[0], &snapshots[1], &snapshots[2]);
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 2_000);

    let first = job.tick().await.expect("the tick runs");
    assert_eq!(first.comparisons_completed, 1, "{first:?}");
    assert_eq!(comparison_of(harness, big).await.status, "complete");
    // Not enough budget was left for a batch: neither was served.
    assert_eq!(comparison_of(harness, second).await.status, "pending");
    assert_eq!(comparison_of(harness, third).await.status, "pending");

    let decided = key_at(harness, big, 1).await;
    area.runtime
        .comparison
        .decide(
            decide(&sources[0], &decided, ReviewDecision::Ignore),
            "user",
        )
        .await
        .expect("decided");
    assert_eq!(comparison_of(harness, big).await.status, "pending");

    // The next tick starts with the sources the budget did not reach, then
    // gets back to the first one.
    let next = job.tick().await.expect("the tick runs");
    assert_eq!(next.comparisons_completed, 2, "{next:?}");
    assert_eq!(comparison_of(harness, second).await.status, "complete");
    assert_eq!(comparison_of(harness, third).await.status, "complete");
    let state = comparison_of(harness, big).await;
    assert_eq!((state.status.as_str(), state.run), ("running", 2));
}

async fn the_budget_charges_offers_whose_write_failed(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let mut sources = Vec::new();
    for name in ["First list", "Second list"] {
        sources.push(area.source(name).await.id);
    }
    sources.sort();
    let mut snapshots = Vec::new();
    for (source_id, prefix) in sources.iter().zip(["Alpha", "Beta"]) {
        snapshots.push(snapshot_of(
            &area.sync(source_id, films(prefix, 5), false).await,
        ));
    }
    let (first, second) = (&snapshots[0], &snapshots[1]);
    // A budget of one batch, and the first write is refused.
    let job = job_with_budget(&area, Arc::new(EmptyCatalog), 1);
    area.store.fail_batch_writes.store(1, Ordering::SeqCst);
    area.store.clear();

    let report = job.tick().await.expect("the tick runs");
    assert_eq!(report.errors, 1, "{report:?}");
    assert_eq!(report.offers_compared, 0, "nothing was written: {report:?}");
    assert!(
        report.comparisons_more_work,
        "the deferred source leaves a healthy one for a follow-up round: {report:?}"
    );
    // The five offers read and compared were charged: no batch fits in what
    // is left, so the second source waits for the next tick.
    let calls = area.store.calls();
    let starts = calls
        .iter()
        .filter(|call| **call == "start_comparison_round")
        .count();
    assert_eq!(starts, 1, "{calls:?}");
    let state = comparison_of(harness, first).await;
    assert_eq!((state.status.as_str(), state.cursor), ("running", 0));
    assert_eq!(comparison_of(harness, second).await.status, "pending");

    let report = job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    assert_eq!(report.offers_compared, 5, "{report:?}");
    assert_eq!(comparison_of(harness, second).await.status, "complete");
    assert_eq!(comparison_of(harness, first).await.status, "running");
    job.tick().await.expect("the tick runs");
    assert_eq!(comparison_of(harness, first).await.status, "complete");
}

async fn collector_failures_fail_the_round_by_type(harness: &Harness) {
    let collector = Arc::new(ScriptedCollector(Mutex::new(Script::Empty)));
    let area = Area::with_collector(harness, collector.clone())
        .recovered()
        .await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);
    for (script, reason) in [
        (Script::TooLarge, refusal::COMPARISON_BATCH_TOO_LARGE),
        (Script::ReadFails, refusal::COMPARISON_LOCAL_READ_FAILED),
        (
            Script::Inconsistent,
            refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT,
        ),
        (
            Script::TooFewFacts,
            refusal::COMPARISON_LOCAL_FACTS_INCONSISTENT,
        ),
        (Script::ForeignLocalId, refusal::COMPARISON_ROW_INVALID),
    ] {
        collector.set(script);
        let report = area.runtime.job.tick().await.expect("the tick runs");
        assert_eq!(report.comparisons_failed, 1, "{script:?}: {report:?}");
        assert!(report.has_failures());
        let state = comparison_of(harness, &snapshot).await;
        assert_eq!(state.status, "failed", "{script:?}");
        assert_eq!(state.failure_reason.as_deref(), Some(reason), "{script:?}");
        assert_eq!(match_rows(harness, &snapshot).await, 0, "{script:?}");
        // Failed is terminal until something reopens it.
        assert!(!area.runtime.job.has_work().await.expect("reads"));
        assert_eq!(
            area.runtime
                .comparison
                .request_recompute(&source.id)
                .await
                .expect("answers"),
            RecomputeOutcome::Requested
        );
    }
    collector.set(Script::Empty);
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(state.status, "complete");
    assert_eq!(state.failure_reason, None);
    assert_eq!(completions(&area).len(), 1);
}

async fn a_stored_decision_the_round_cannot_apply_fails_it(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);
    let offer_key = key_at(harness, &snapshot, 3).await;
    // An accept without a target, as a damaged row or a bad restore leaves
    // it: never read as "no decision".
    harness
        .exec(
            "INSERT INTO ps_catalog_review_decisions (source_id, offer_key, key_version,
                 decision, offer_title, decided_by_user_id, decided_at)
             VALUES ({}, {}, 1, 'accept', 'fixture title', 'user', {})",
            vec![
                SqlArg::Text(source.id.clone()),
                SqlArg::Text(offer_key),
                harness.at(super::now()),
            ],
        )
        .await;
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_failed, 1, "{report:?}");
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(state.status, "failed");
    assert_eq!(
        state.failure_reason.as_deref(),
        Some(refusal::COMPARISON_DECISION_INVALID)
    );
    assert_eq!(match_rows(harness, &snapshot).await, 0);
}

async fn a_store_error_leaves_the_round_running(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);
    area.store.fail_batch_reads.store(1, Ordering::SeqCst);

    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.errors, 1, "{report:?}");
    assert_eq!(report.comparisons_failed, 0, "{report:?}");
    assert!(report.has_failures());
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run, state.cursor),
        ("running", 1, 0)
    );
    assert_eq!(state.failure_reason, None);

    assert!(area.runtime.job.has_work().await.expect("reads"));
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    assert_eq!(report.errors, 0, "{report:?}");
    let state = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (state.status.as_str(), state.run),
        ("complete", 1),
        "the same round"
    );
    assert_eq!(state.counts, [0, 0, 0, 5, 0]);
}

async fn a_busy_comparison_lock_skips_the_source_without_writes(harness: &Harness) {
    let gate = GatedCollector::over(Arc::new(EmptyCatalog));
    let area = Area::with_collector(harness, gate.clone())
        .recovered()
        .await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);

    gate.hold_next();
    let runtime = area.runtime.clone();
    let holder = tokio::spawn(async move { runtime.job.tick().await });
    gate.held().await;
    // The first tick holds the source's comparison lock; a second tick
    // leaves the source alone and writes nothing.
    area.store.clear();
    let report = area.runtime.job.tick().await.expect("the tick runs");
    assert_eq!(report.comparisons_busy, 1, "{report:?}");
    assert_eq!(report.offers_compared, 0, "{report:?}");
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
    assert!(!area.store.calls().contains(&"read_comparison_batch"));

    gate.open();
    let report = bounded("the holding tick", holder)
        .await
        .expect("the tick task")
        .expect("the tick runs");
    assert_eq!(report.comparisons_completed, 1, "{report:?}");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");
}

async fn an_archive_under_the_round_ends_it_without_writes(harness: &Harness) {
    let gate = GatedCollector::over(Arc::new(EmptyCatalog));
    let area = Area::with_collector(harness, gate.clone())
        .recovered()
        .await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);

    gate.hold_next();
    let runtime = area.runtime.clone();
    let tick = tokio::spawn(async move { runtime.job.tick().await });
    gate.held().await;
    area.runtime
        .sources
        .archive(&source.id, Some("user".to_owned()))
        .await
        .expect("archived");
    area.store.clear();
    gate.open();
    let report = bounded("the held tick", tick)
        .await
        .expect("the tick task")
        .expect("the tick runs");
    assert_eq!(report.comparisons_interrupted, 1, "{report:?}");
    assert_eq!(report.offers_compared, 0, "{report:?}");
    assert!(!report.has_failures(), "{report:?}");
    let calls = area.store.calls();
    assert!(
        !calls.contains(&"complete_comparison_round") && !calls.contains(&"fail_comparison_round"),
        "{calls:?}"
    );
    assert_eq!(match_rows(harness, &snapshot).await, 0);
    assert!(completions(&area).is_empty());
    assert!(
        area.store
            .inner
            .pending_comparisons()
            .await
            .expect("reads")
            .is_empty(),
        "the archived source left the comparison"
    );
}

/// When the snapshot's last comparison round completed.
async fn completed_stamp(harness: &Harness, snapshot: &str) -> Option<chrono::DateTime<Utc>> {
    harness
        .rows(
            "SELECT comparison_completed_at FROM ps_catalog_source_snapshots
              WHERE id = {}",
            &[SqlArg::Text(snapshot.to_owned())],
        )
        .await
        .first()
        .expect("the snapshot")
        .opt_timestamp("comparison_completed_at")
        .expect("an instant")
}

async fn an_idle_tick_writes_nothing(harness: &Harness) {
    let area = Area::new(harness).recovered().await;
    let source = area.source("Fixture list").await;
    let snapshot = snapshot_of(&area.sync(&source.id, films("Alpha", 5), false).await);
    area.runtime.job.tick().await.expect("the tick runs");
    let before = comparison_of(harness, &snapshot).await;
    assert_eq!(before.status, "complete");
    let completed_at = completed_stamp(harness, &snapshot).await;
    assert!(completed_at.is_some());

    area.store.clear();
    for _ in 0..2 {
        assert!(!area.runtime.job.has_work().await.expect("reads"));
        let report = area.runtime.job.tick().await.expect("the tick runs");
        assert_eq!(report, Default::default(), "an idle tick reports nothing");
    }
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
    assert!(
        !area.store.calls().contains(&"start_comparison_round"),
        "{:?}",
        area.store.calls()
    );
    let after = comparison_of(harness, &snapshot).await;
    assert_eq!((after.run, after.cursor), (before.run, before.cursor));
    assert_eq!(completed_stamp(harness, &snapshot).await, completed_at);
}

async fn psc77d_v3_recomputes_an_uncertain_v2_episode(harness: &Harness) {
    add_title(
        harness,
        "series-signal",
        "Signal Fire",
        MediaFacet::Series,
        None,
    )
    .await;
    add_episode(harness, "ep-signal-18", "series-signal", "1", "18").await;
    let seasons = [AnimeCommunitySeason {
        index: 2,
        episode_count: Some(15),
        ranges: vec![AnimeCommunitySeasonRange {
            community_episode_start: 1,
            community_episode_end: Some(15),
            tvdb_season: 1,
            tvdb_episode_start: 14,
            tvdb_episode_end: Some(28),
        }],
        ..Default::default()
    }];
    harness
        .exec(
            "INSERT INTO title_anime_numbering_bridges
         (title_id, generated_on, updated_at, source, seasons_json)
         VALUES ('series-signal', 'fixture', '2026-01-01T00:00:00Z', 'tmdb_release', {})",
            vec![SqlArg::Text(serde_json::to_string(&seasons).unwrap())],
        )
        .await;

    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    let area = Area::with_collector(harness, collector.clone())
        .recovered()
        .await;
    let source = area.source("Release numbering catalog").await;
    let list = format!(
        "#EXTM3U\n#EXTINF:-1 group-title=\"Series\",Signal Fire S02E05\n\
         https://example.invalid/series/{USER}/{PASS}/signal.mkv\n"
    );
    let snapshot = snapshot_of(&area.sync(&source.id, list.into_bytes(), false).await);
    let key = key_of(harness, &snapshot, "Signal Fire", Some(5)).await;
    let store = &harness.store;
    let RoundStart::Started(round) = store
        .start_comparison_round(&source.id, &snapshot)
        .await
        .unwrap()
    else {
        panic!("v2 round should start");
    };
    let batch = store.read_comparison_batch(&round).await.unwrap();
    let [offer] = batch.offers.as_slice() else {
        panic!("expected one offer");
    };
    let request = LocalFactsRequest {
        offer: offer.compare_offer(),
        accepted: None,
    };
    let facts = collector.collect(&[request]).await.unwrap();
    let row = offer
        .match_row(
            compare(&request.offer, &facts[0], None, &CATALOG_COMPARE_V2),
            round.run,
            &CATALOG_COMPARE_V2,
            now(),
        )
        .unwrap();
    let BatchWriteOutcome::Written(round) = store
        .write_comparison_batch(ComparisonBatchWrite {
            round,
            last_ordinal: offer.ordinal,
            rows: vec![row],
        })
        .await
        .unwrap()
    else {
        panic!("v2 batch should be written");
    };
    assert!(matches!(
        store
            .complete_comparison_round(&round, &CATALOG_COMPARE_V2, now())
            .await
            .unwrap(),
        RoundCompletion::Completed(_)
    ));
    let stale = match_of(harness, &snapshot, &key).await;
    assert_eq!(stale.policy_version, "catalog-compare-v2");
    assert_eq!(stale.verdict, "uncertain");
    assert_eq!(stale.target_episode_id, None);

    let tick = area.runtime.job.tick().await.expect("v3 recomputation");
    assert_eq!(tick.comparisons_completed, 1);
    let current = match_of(harness, &snapshot, &key).await;
    assert_eq!(current.policy_version, "catalog-compare-v3");
    assert_eq!(current.run, round.run + 1);
    assert_eq!(current.verdict, "missing");
    assert_eq!(current.target_episode_id.as_deref(), Some("ep-signal-18"));
}

async fn psc77d_v2_comparisons_recompute_within_budget_preserving_user_decisions(
    harness: &Harness,
) {
    seed_catalog(harness).await;
    let collector = Arc::new(CatalogLocalFactsStore::new(harness.datastore.clone()));
    let area = Area::with_collector(harness, collector.clone())
        .recovered()
        .await;
    let source = area.source("Legacy v2 catalog").await;

    // 1 500 offers: the first 5 exercise comparison rules (five-year mismatch,
    // movie-vs-series conflict, ambiguous twins, and decided keys) plus
    // 1 495 filler movies so recomputation crosses the 1 000-offer budget.
    let mut list = String::from("#EXTM3U\n");
    let head_entries = [
        ("Movies", "Quiet Harbor (2006) 1080p", "movie"),
        ("Movies", "Signal Fire (2001) 1080p", "movie"),
        ("Movies", "Twin Lanterns (2004)", "movie"),
        ("Movies", "Silent Field (2003)", "movie"),
        ("Movies", "Amber Coast (2002) 1080p", "movie"),
    ];
    for (n, (group, title, kind)) in head_entries.iter().enumerate() {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"{group}\",{title}\n\
             https://example.invalid/{kind}/{USER}/{PASS}/head-{n}.mkv\n"
        );
    }
    for n in 1..=1_495 {
        let _ = write!(
            list,
            "#EXTINF:-1 group-title=\"Movies\",Filler Reel {n} (2020)\n\
             https://example.invalid/movie/{USER}/{PASS}/filler-{n}.mkv\n"
        );
    }
    let snapshot = snapshot_of(&area.sync(&source.id, list.into_bytes(), false).await);

    let year_conflict = key_of(harness, &snapshot, "Quiet Harbor", None).await;
    let kind_conflict = key_of(harness, &snapshot, "Signal Fire", None).await;
    let twin = key_of(harness, &snapshot, "Twin Lanterns", None).await;
    let missing = key_of(harness, &snapshot, "Silent Field", None).await;
    let differs = key_of(harness, &snapshot, "Amber Coast", None).await;

    // Store one user decision of each kind before recomputation.
    area.runtime
        .comparison
        .decide(accept(&source.id, &twin, "movie-twin-a"), "user")
        .await
        .expect("accept stored");
    area.runtime
        .comparison
        .decide(decide(&source.id, &missing, ReviewDecision::Reject), "user")
        .await
        .expect("reject stored");
    area.runtime
        .comparison
        .decide(decide(&source.id, &differs, ReviewDecision::Ignore), "user")
        .await
        .expect("ignore stored");

    // Run a full round with the current job, then stamp it as completed under
    // catalog-compare-v2 (simulating rows persisted before upgrading to v3).
    area.runtime.job.tick().await.expect("initial round runs");
    assert_eq!(comparison_of(harness, &snapshot).await.status, "complete");
    harness
        .exec(
            "UPDATE ps_catalog_source_snapshots
                SET comparison_policy_version = 'catalog-compare-v2'
              WHERE id = {}",
            vec![SqlArg::Text(snapshot.clone())],
        )
        .await;
    harness
        .exec(
            "UPDATE ps_catalog_matches
                SET policy_version = 'catalog-compare-v2',
                    verdict = 'uncertain',
                    reason_code = 'CATALOG_SOURCE_COMPARE_LOW_CONFIDENCE',
                    in_review = 1,
                    candidates_json = '[]'
              WHERE snapshot_id = {} AND offer_key IN ({}, {})",
            vec![
                SqlArg::Text(snapshot.clone()),
                SqlArg::Text(year_conflict.clone()),
                SqlArg::Text(kind_conflict.clone()),
            ],
        )
        .await;

    // A job with a 1 000-offer budget picks up the stale v2 snapshot and
    // recomputes it across two bounded ticks.
    let job = job_with_budget(&area, collector, 1_000);
    assert!(job.has_work().await.expect("reads"));

    let first = job.tick().await.expect("first v3 tick");
    assert_eq!(first.offers_compared, 1_000, "{first:?}");
    assert_eq!(first.comparisons_completed, 0, "{first:?}");
    let mid = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (mid.status.as_str(), mid.run, mid.cursor),
        ("running", 2, 1_000)
    );

    let second = job.tick().await.expect("second v3 tick");
    assert_eq!(second.offers_compared, 500, "{second:?}");
    assert_eq!(second.comparisons_completed, 1, "{second:?}");
    let done = comparison_of(harness, &snapshot).await;
    assert_eq!(
        (done.status.as_str(), done.run, done.cursor),
        ("complete", 2, 1_500)
    );
    assert_eq!(done.policy_version.as_deref(), Some("catalog-compare-v3"));

    // Hard conflicts moved out of review and became not_in_catalog under v3.
    for key in [&year_conflict, &kind_conflict] {
        let row = match_of(harness, &snapshot, key).await;
        assert_eq!(row.verdict, "not_in_catalog", "{key}");
        assert_eq!(row.reason_code, None, "{key}");
        assert_eq!(row.in_review, 0, "{key}");
        assert_eq!(row.policy_version, "catalog-compare-v3", "{key}");
    }

    // Every stored user decision survived and stayed applied in v3.
    let accepted = match_of(harness, &snapshot, &twin).await;
    assert_eq!(accepted.verdict, "missing");
    assert_eq!(accepted.target_title_id.as_deref(), Some("movie-twin-a"));
    assert_eq!(accepted.decision.as_deref(), Some("accept"));
    assert_eq!((accepted.in_plan, accepted.in_review), (1, 0));
    assert_eq!(accepted.policy_version, "catalog-compare-v3");

    let rejected = match_of(harness, &snapshot, &missing).await;
    assert_eq!(rejected.verdict, "not_in_catalog");
    assert_eq!(rejected.decision.as_deref(), Some("reject"));
    assert_eq!((rejected.in_plan, rejected.in_review), (0, 0));
    assert_eq!(rejected.policy_version, "catalog-compare-v3");

    let ignored = match_of(harness, &snapshot, &differs).await;
    assert_eq!(ignored.verdict, "version_differs");
    assert_eq!(ignored.decision.as_deref(), Some("ignore"));
    assert_eq!((ignored.in_plan, ignored.in_review), (0, 0));
    assert_eq!(ignored.policy_version, "catalog-compare-v3");

    let decisions = area
        .runtime
        .comparison
        .decisions(&source.id, None, None, DecisionFields::ALL)
        .await
        .expect("decisions read");
    assert_eq!(decisions.decisions.len(), 3);

    // Once on v3, the job is idle and performs no writes.
    area.store.clear();
    assert!(!job.has_work().await.expect("reads"));
    let idle = job.tick().await.expect("idle tick");
    assert_eq!(idle, Default::default());
    assert!(area.store.writes().is_empty(), "{:?}", area.store.calls());
}
