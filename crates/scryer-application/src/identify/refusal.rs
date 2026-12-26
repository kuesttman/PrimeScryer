//! Stable identification conditions consumed across the application boundary.

/// Identification condition: disabled.
pub const DISABLED: &str = "IDENTIFY_DISABLED";
/// Identification condition: openrouter key missing.
pub const OPENROUTER_KEY_MISSING: &str = "IDENTIFY_OPENROUTER_KEY_MISSING";
/// Identification condition: forbidden library.
pub const FORBIDDEN_LIBRARY: &str = "IDENTIFY_FORBIDDEN_LIBRARY";
/// Identification condition: budget exceeded.
pub const BUDGET_EXCEEDED: &str = "IDENTIFY_BUDGET_EXCEEDED";
/// Identification condition: budget price unknown.
pub const BUDGET_PRICE_UNKNOWN: &str = "IDENTIFY_BUDGET_PRICE_UNKNOWN";
/// Identification condition: private scope blocked.
pub const PRIVATE_SCOPE_BLOCKED: &str = "IDENTIFY_PRIVATE_SCOPE_BLOCKED";
/// Identification condition: privacy route unverified.
pub const PRIVACY_ROUTE_UNVERIFIED: &str = "IDENTIFY_PRIVACY_ROUTE_UNVERIFIED";
/// Identification condition: model unavailable.
pub const MODEL_UNAVAILABLE: &str = "IDENTIFY_MODEL_UNAVAILABLE";
/// Identification condition: rate limited.
pub const RATE_LIMITED: &str = "IDENTIFY_RATE_LIMITED";
/// Identification condition: upstream timeout.
pub const UPSTREAM_TIMEOUT: &str = "IDENTIFY_UPSTREAM_TIMEOUT";
/// Identification condition: probe failed.
pub const PROBE_FAILED: &str = "IDENTIFY_PROBE_FAILED";
/// Identification condition: remote range unsupported.
pub const REMOTE_RANGE_UNSUPPORTED: &str = "IDENTIFY_REMOTE_RANGE_UNSUPPORTED";
/// Identification condition: frame extraction failed.
pub const FRAME_EXTRACTION_FAILED: &str = "IDENTIFY_FRAME_EXTRACTION_FAILED";
/// Identification condition: probe budget exceeded.
pub const PROBE_BUDGET_EXCEEDED: &str = "IDENTIFY_PROBE_BUDGET_EXCEEDED";
/// Identification condition: dossier too large.
pub const DOSSIER_TOO_LARGE: &str = "IDENTIFY_DOSSIER_TOO_LARGE";
/// Identification condition: ambiguous candidates.
pub const AMBIGUOUS_CANDIDATES: &str = "IDENTIFY_AMBIGUOUS_CANDIDATES";
/// Identification condition: folder season overflow.
pub const FOLDER_SEASON_OVERFLOW: &str = "IDENTIFY_FOLDER_SEASON_OVERFLOW";
/// Identification condition: no candidates.
pub const NO_CANDIDATES: &str = "IDENTIFY_NO_CANDIDATES";
/// Identification condition: special unresolved.
pub const SPECIAL_UNRESOLVED: &str = "IDENTIFY_SPECIAL_UNRESOLVED";
/// Identification condition: split required.
pub const SPLIT_REQUIRED: &str = "IDENTIFY_SPLIT_REQUIRED";
/// Identification condition: special already claimed.
pub const SPECIAL_ALREADY_CLAIMED: &str = "IDENTIFY_SPECIAL_ALREADY_CLAIMED";
/// Identification condition: agent response invalid.
pub const AGENT_RESPONSE_INVALID: &str = "IDENTIFY_AGENT_RESPONSE_INVALID";
/// Identification condition: agent citation invalid.
pub const AGENT_CITATION_INVALID: &str = "IDENTIFY_AGENT_CITATION_INVALID";
/// Identification condition: agent insufficient citations.
pub const AGENT_INSUFFICIENT_CITATIONS: &str = "IDENTIFY_AGENT_INSUFFICIENT_CITATIONS";
/// Identification condition: agent file ref invalid.
pub const AGENT_FILE_REF_INVALID: &str = "IDENTIFY_AGENT_FILE_REF_INVALID";
/// Identification condition: agent hallucinated id.
pub const AGENT_HALLUCINATED_ID: &str = "IDENTIFY_AGENT_HALLUCINATED_ID";
/// Identification condition: verify primary role violation.
pub const VERIFY_PRIMARY_ROLE_VIOLATION: &str = "IDENTIFY_VERIFY_PRIMARY_ROLE_VIOLATION";
/// Identification condition: verify kind mismatch.
pub const VERIFY_KIND_MISMATCH: &str = "IDENTIFY_VERIFY_KIND_MISMATCH";
/// Identification condition: verify coverage incomplete.
pub const VERIFY_COVERAGE_INCOMPLETE: &str = "IDENTIFY_VERIFY_COVERAGE_INCOMPLETE";
/// Identification condition: verify episode out of range.
pub const VERIFY_EPISODE_OUT_OF_RANGE: &str = "IDENTIFY_VERIFY_EPISODE_OUT_OF_RANGE";
/// Identification condition: verify episode collision.
pub const VERIFY_EPISODE_COLLISION: &str = "IDENTIFY_VERIFY_EPISODE_COLLISION";
/// Identification condition: verify extra suspected.
pub const VERIFY_EXTRA_SUSPECTED: &str = "IDENTIFY_VERIFY_EXTRA_SUSPECTED";
/// Identification condition: verify duration mismatch.
pub const VERIFY_DURATION_MISMATCH: &str = "IDENTIFY_VERIFY_DURATION_MISMATCH";
/// Identification condition: verify year mismatch.
pub const VERIFY_YEAR_MISMATCH: &str = "IDENTIFY_VERIFY_YEAR_MISMATCH";
/// Identification condition: verify probe missing warn.
pub const VERIFY_PROBE_MISSING_WARN: &str = "IDENTIFY_VERIFY_PROBE_MISSING_WARN";
/// Identification condition: verify duration warn.
pub const VERIFY_DURATION_WARN: &str = "IDENTIFY_VERIFY_DURATION_WARN";
/// Identification condition: verify year warn.
pub const VERIFY_YEAR_WARN: &str = "IDENTIFY_VERIFY_YEAR_WARN";
/// Identification condition: verify episode metadata incomplete.
pub const VERIFY_EPISODE_METADATA_INCOMPLETE: &str = "IDENTIFY_VERIFY_EPISODE_METADATA_INCOMPLETE";
/// Identification condition: verify sibling show divergence.
pub const VERIFY_SIBLING_SHOW_DIVERGENCE: &str = "IDENTIFY_VERIFY_SIBLING_SHOW_DIVERGENCE";
/// Identification condition: verify switch cap.
pub const VERIFY_SWITCH_CAP: &str = "IDENTIFY_VERIFY_SWITCH_CAP";
/// Identification condition: suggestion not found.
pub const SUGGESTION_NOT_FOUND: &str = "IDENTIFY_SUGGESTION_NOT_FOUND";
/// Identification condition: suggestion stale.
pub const SUGGESTION_STALE: &str = "IDENTIFY_SUGGESTION_STALE";
/// Identification condition: source changed.
pub const SOURCE_CHANGED: &str = "IDENTIFY_SOURCE_CHANGED";
/// Identification condition: source snapshot missing.
pub const SOURCE_SNAPSHOT_MISSING: &str = "IDENTIFY_SOURCE_SNAPSHOT_MISSING";
/// Identification condition: source snapshot stale.
pub const SOURCE_SNAPSHOT_STALE: &str = "IDENTIFY_SOURCE_SNAPSHOT_STALE";
/// Identification condition: decision target invalid.
pub const DECISION_TARGET_INVALID: &str = "IDENTIFY_DECISION_TARGET_INVALID";
/// Identification condition: batch too large.
pub const BATCH_TOO_LARGE: &str = "IDENTIFY_BATCH_TOO_LARGE";
/// Identification condition: batch requires high confidence.
pub const BATCH_REQUIRES_HIGH_CONFIDENCE: &str = "IDENTIFY_BATCH_REQUIRES_HIGH_CONFIDENCE";
/// Identification condition: apply requires operator.
pub const APPLY_REQUIRES_OPERATOR: &str = "IDENTIFY_APPLY_REQUIRES_OPERATOR";

/// Movie duration check: no file of the title matches its official runtime.
pub const DURATION_TITLE_MISMATCH: &str = "IDENTIFY_DURATION_TITLE_MISMATCH";
/// Movie duration check: the file differs while another version of the title matches.
pub const DURATION_VERSION_MISMATCH: &str = "IDENTIFY_DURATION_VERSION_MISMATCH";
/// Movie duration check: the file holds only a piece of the movie.
pub const DURATION_FILE_INCOMPLETE: &str = "IDENTIFY_DURATION_FILE_INCOMPLETE";
/// Movie duration check: the page cursor was not issued by this list.
pub const DURATION_CURSOR_INVALID: &str = "IDENTIFY_DURATION_CURSOR_INVALID";

/// All identification reason codes, including the shared facet guard.
pub const ALL: &[&str] = &[
    crate::error_reasons::settings::FACET_DISABLED,
    DISABLED,
    OPENROUTER_KEY_MISSING,
    FORBIDDEN_LIBRARY,
    BUDGET_EXCEEDED,
    BUDGET_PRICE_UNKNOWN,
    PRIVATE_SCOPE_BLOCKED,
    PRIVACY_ROUTE_UNVERIFIED,
    MODEL_UNAVAILABLE,
    RATE_LIMITED,
    UPSTREAM_TIMEOUT,
    PROBE_FAILED,
    REMOTE_RANGE_UNSUPPORTED,
    FRAME_EXTRACTION_FAILED,
    PROBE_BUDGET_EXCEEDED,
    DOSSIER_TOO_LARGE,
    AMBIGUOUS_CANDIDATES,
    FOLDER_SEASON_OVERFLOW,
    NO_CANDIDATES,
    SPECIAL_UNRESOLVED,
    SPLIT_REQUIRED,
    SPECIAL_ALREADY_CLAIMED,
    AGENT_RESPONSE_INVALID,
    AGENT_CITATION_INVALID,
    AGENT_INSUFFICIENT_CITATIONS,
    AGENT_FILE_REF_INVALID,
    AGENT_HALLUCINATED_ID,
    VERIFY_PRIMARY_ROLE_VIOLATION,
    VERIFY_KIND_MISMATCH,
    VERIFY_COVERAGE_INCOMPLETE,
    VERIFY_EPISODE_OUT_OF_RANGE,
    VERIFY_EPISODE_COLLISION,
    VERIFY_EXTRA_SUSPECTED,
    VERIFY_DURATION_MISMATCH,
    VERIFY_YEAR_MISMATCH,
    VERIFY_PROBE_MISSING_WARN,
    VERIFY_DURATION_WARN,
    VERIFY_YEAR_WARN,
    VERIFY_EPISODE_METADATA_INCOMPLETE,
    VERIFY_SIBLING_SHOW_DIVERGENCE,
    VERIFY_SWITCH_CAP,
    SUGGESTION_NOT_FOUND,
    SUGGESTION_STALE,
    SOURCE_CHANGED,
    SOURCE_SNAPSHOT_MISSING,
    SOURCE_SNAPSHOT_STALE,
    DECISION_TARGET_INVALID,
    BATCH_TOO_LARGE,
    BATCH_REQUIRES_HIGH_CONFIDENCE,
    APPLY_REQUIRES_OPERATOR,
    DURATION_TITLE_MISMATCH,
    DURATION_VERSION_MISMATCH,
    DURATION_FILE_INCOMPLETE,
    DURATION_CURSOR_INVALID,
];

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeLevel {
    N1,
    N2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateScopeReason {
    Private,
    Indeterminate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchemaErrorKind {
    JsonParse,
    SchemaViolation,
    VariantConflict,
    SizeLimit,
}

// Facts keep their types and units throughout the application. The API
// adapter can serialize these directly as JSON extensions in the UI slice.
macro_rules! facts {
    ($( $name:ident { $( $field:ident: $ty:ty ),* } )*) => {
        $(
            #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
            #[serde(rename_all = "camelCase")]
            pub struct $name { $(pub $field: $ty),* }
        )*
    };
}

facts! {
    FacetFacts { facet: String }
    LibraryFacts { library_id: String }
    BudgetFacts { budget_id: String, cap_micros: u64, remaining_micros: u64 }
    ModelFacts { model_id: String }
    PrivacyFacts { reason_kind: PrivateScopeReason }
    UpstreamFacts { model_id: String, http_status: Option<u16>, retry_after_sec: Option<u64> }
    ProbeFacts { bytes_read: u64, level: ProbeLevel }
    ProbeBudgetFacts { bytes_read: u64, budget_bytes: u64, level: ProbeLevel }
    DossierSizeFacts { bytes: u64, max_bytes: u64 }
    CandidateFacts { candidate_count: u32 }
    SpecialFacts { season: Option<u32>, file_count: Option<u32> }
    SpecialClaimFacts { tmdb_id: i64, special_episode: Option<u32> }
    ResponseFacts { schema_error_kind: SchemaErrorKind }
    CitationFacts { field: Option<String>, file_ref: Option<String>, provider: Option<String> }
    KindFacts { expected_kind: String, observed_kind: String }
    EpisodeRangeFacts { file_ref: String, observed_season: i32, observed_episode: i32, expected_max_episode: i32 }
    DurationFacts { file_ref: String, expected_seconds: i64, observed_seconds: i64, delta_pct: f64 }
    YearFacts { expected_year: i32, observed_year: i32, delta_years: i32 }
    CollisionFacts { file_ref: String, release_key: String, season: i32, episode: i32 }
    CoverageFacts { missing_count: i32 }
    FileFacts { file_ref: String }
    OptionalFileFacts { file_ref: Option<String> }
    DurationWarningFacts { expected_seconds: Option<i64>, observed_seconds: i64, delta_pct: Option<f64> }
    SwitchFacts { heuristic_score: i32, heuristic_leader_key: String }
    SuggestionFacts { suggestion_id: Option<String> }
    StaleSuggestionFacts { suggestion_id: String, expected_version: i32, actual_version: i32 }
    SourceChangedFacts { changed_count: i32, removed_count: i32, added_count: i32 }
    StaleSnapshotFacts { scan_session_id: String, snapshot_age_sec: i64 }
    BatchSizeFacts { requested_count: i32, max_batch_size: i32 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn reason_codes_are_distinct_and_namespaced() {
        let mut seen = BTreeSet::new();
        for &code in ALL {
            assert!(seen.insert(code), "{code}");
            assert!(
                code.starts_with("IDENTIFY_")
                    || code == crate::error_reasons::settings::FACET_DISABLED
            );
            assert!(
                code.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            );
        }
    }
}
