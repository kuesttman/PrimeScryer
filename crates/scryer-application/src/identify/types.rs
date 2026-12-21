use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParsedName {
    pub title_clean: String,
    pub year: Option<u64>,
    pub parse_family: String,
    pub season: Option<u64>,
    pub episode_numbers: Vec<u64>,
    pub absolute_episode: Option<u64>,
    pub special_kind: Option<String>,
    pub source: Option<String>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub release_group: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subject {
    pub relative_dir: String,
    pub target_file: String,
    pub parsed: ParsedName,
    pub file_size_bytes: u64,
    pub sidecar_subtitles: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    pub release_key: String,
    pub label: String,
    pub video_count: u64,
    pub regular_episodes: Vec<u64>,
    pub special_or_overflow_files: u64,
    pub median_size_bytes: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationOutlier {
    pub name: String,
    pub duration_s: u64,
    pub ratio_to_median: f64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurationSummary {
    pub probed_count: u64,
    pub median_s: Option<u64>,
    pub min_s: Option<u64>,
    pub max_s: Option<u64>,
    pub dominant_bucket: Option<String>,
    pub outlier_files: Vec<DurationOutlier>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BatchFile {
    pub file_ref: String,
    pub name: String,
    pub release_key: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FolderContext {
    pub parent_folders: Vec<String>,
    pub folder_name: String,
    pub sibling_folders: Vec<String>,
    pub total_video_files: u64,
    pub unique_episode_numbers: Vec<u64>,
    pub releases: Vec<Release>,
    pub duration_summary: Option<DurationSummary>,
    pub file_sample: Vec<String>,
    pub batch_files: Vec<BatchFile>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnownNeighbor {
    pub relation: String,
    pub folder_name: String,
    pub title: String,
    pub year: Option<u64>,
    pub kind: String,
    pub candidate_key: Option<String>,
    pub mapped_season_range: Option<String>,
    pub source: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub source_kind: String,
    pub bytes_read: u64,
    pub container: Option<String>,
    pub duration_s: Option<u64>,
    pub width: Option<u64>,
    pub height: Option<u64>,
    pub video_codec: Option<String>,
    pub audio_languages: Vec<String>,
    pub subtitle_languages: Vec<String>,
    pub chapter_count: Option<u64>,
    pub container_title: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubtitleExcerpt {
    pub origin: String,
    pub language: Option<String>,
    pub window_s: [u64; 2],
    pub chars: u64,
    pub text: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub frame_id: String,
    pub position_pct: u64,
    pub timestamp_s: u64,
    pub width: u64,
    pub height: u64,
    pub sha256: String,
    pub byte_size: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeterministicAttempt {
    pub reason_code: String,
    pub heuristic_leader_key: Option<String>,
    pub heuristic_score: Option<u64>,
    pub notes: Vec<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SeasonSummary {
    pub season: u64,
    pub episode_count: u64,
    pub label: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommunityBridge {
    pub community_season: u64,
    pub tmdb_season: u64,
    pub tmdb_start: u64,
    pub tmdb_end: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpisodeGroup {
    pub group_name: String,
    pub group_type: String,
    pub group_count: u64,
    pub episode_count: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Special {
    pub season: u64,
    pub episode: u64,
    pub name: String,
    pub aired: Option<String>,
    pub runtime_minutes: Option<u64>,
    pub anidb_type: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidate {
    pub key: String,
    pub origin: String,
    pub kind: String,
    pub title: String,
    pub original_title: Option<String>,
    pub aliases: Vec<String>,
    pub year: Option<u64>,
    pub runtime_minutes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overview_short: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seasons_summary: Option<Vec<SeasonSummary>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub community_bridge: Option<Vec<CommunityBridge>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode_groups: Option<Vec<EpisodeGroup>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specials_window: Option<Vec<Special>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DossierDraft {
    pub level: u64,
    pub scope: String,
    pub facet_hint: String,
    pub subject: Subject,
    pub folder_context: FolderContext,
    pub known_neighbors: Vec<KnownNeighbor>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe: Option<Probe>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle_excerpt: Option<SubtitleExcerpt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<Vec<Frame>>,
    pub deterministic_attempt: DeterministicAttempt,
    pub candidates: Vec<Candidate>,
}
