//! Stable names for the conditions a catalog source request, sync, entry or
//! comparison is refused or counted on.
//!
//! Each refusal travels beside the English sentence as `extensions.reason` on
//! a `VALIDATION_ERROR`, so a client can say the same thing in its own
//! language instead of showing or matching the sentence. A name states the
//! condition, never the wording, and is API once released: reword a sentence
//! freely, but do not rename or reuse its reason.
//!
//! Two subsets have their own use besides being refusals:
//! - [`ENTRY_REJECTIONS`] are the keys of a snapshot's `rejections_json`
//!   counts: one entry of the list was left out or redacted, the sync went on;
//! - [`COMPARE_REASONS`] are the `reason_code` of a comparison row, at most
//!   48 ASCII characters;
//! - [`EVIDENCE`] are the `reason` of a candidate in a comparison row's
//!   `candidates_json`, at most 48 ASCII characters;
//! - [`COMPARISON_FAILURES`] are the `comparison_failure_reason` of an
//!   active snapshot whose comparison round closed as `failed`.

use crate::{AppError, RefusalFact};

// Source configuration.

/// The source name is missing or blank.
pub const NAME_REQUIRED: &str = "CATALOG_SOURCE_NAME_REQUIRED";
/// The source name is longer than 120 characters or carries a control
/// character.
pub const NAME_INVALID: &str = "CATALOG_SOURCE_NAME_INVALID";
/// Another source already has this name.
pub const NAME_TAKEN: &str = "CATALOG_SOURCE_NAME_TAKEN";
/// The source name repeats a sensitive part of the source URL.
pub const NAME_CONTAINS_SECRET: &str = "CATALOG_SOURCE_NAME_CONTAINS_SECRET";
/// The instance already has the most sources it may keep, archived ones
/// included.
pub const LIMIT_REACHED: &str = "CATALOG_SOURCE_LIMIT_REACHED";
/// A URL source was given no URL.
pub const URL_REQUIRED: &str = "CATALOG_SOURCE_URL_REQUIRED";
/// The source URL is not an absolute URL with a host.
pub const URL_INVALID: &str = "CATALOG_SOURCE_URL_INVALID";
/// The source URL scheme is not `http` or `https`.
pub const URL_SCHEME_UNSUPPORTED: &str = "CATALOG_SOURCE_URL_SCHEME_UNSUPPORTED";
/// The source URL carries a user name or password before the host.
pub const URL_EMBEDDED_CREDENTIALS: &str = "CATALOG_SOURCE_URL_EMBEDDED_CREDENTIALS";
/// The sync interval is outside one hour to thirty days.
pub const INTERVAL_INVALID: &str = "CATALOG_SOURCE_INTERVAL_INVALID";
/// The source is archived.
pub const ARCHIVED: &str = "CATALOG_SOURCE_ARCHIVED";
/// No encryption key is available to store the source URL.
pub const ENCRYPTION_KEY_UNAVAILABLE: &str = "CATALOG_SOURCE_ENCRYPTION_KEY_UNAVAILABLE";
/// The key is present, but the stored source URL does not open with it.
pub const URL_UNREADABLE: &str = "CATALOG_SOURCE_URL_UNREADABLE";
/// Another edit changed the source's URL or network policy after this edit
/// was checked against them; nothing was written.
pub const EDIT_CONFLICT: &str = "CATALOG_SOURCE_EDIT_CONFLICT";

// Network and reading.

/// The source URL resolves to a private or local address.
pub const DESTINATION_PRIVATE: &str = "CATALOG_SOURCE_DESTINATION_PRIVATE";
/// The destination is blocked by the outbound policy.
pub const DESTINATION_BLOCKED: &str = "CATALOG_SOURCE_DESTINATION_BLOCKED";
/// The source host name could not be resolved.
pub const DESTINATION_UNRESOLVED: &str = "CATALOG_SOURCE_DESTINATION_UNRESOLVED";
/// A redirect pointed somewhere the source may not go.
pub const REDIRECT_INVALID: &str = "CATALOG_SOURCE_REDIRECT_INVALID";
/// The source redirected more times than allowed.
pub const REDIRECT_LIMIT_EXCEEDED: &str = "CATALOG_SOURCE_REDIRECT_LIMIT_EXCEEDED";
/// The fetch failed; the HTTP status, when there is one, travels as a fact.
pub const FETCH_FAILED: &str = "CATALOG_SOURCE_FETCH_FAILED";
/// The fetch did not finish in time.
pub const FETCH_TIMEOUT: &str = "CATALOG_SOURCE_FETCH_TIMEOUT";
/// The list is larger than the most bytes a sync reads.
pub const BODY_TOO_LARGE: &str = "CATALOG_SOURCE_BODY_TOO_LARGE";

// Content.

/// The playlist file could not be stored.
pub const FILE_STORAGE_FAILED: &str = "CATALOG_SOURCE_FILE_STORAGE_FAILED";
/// There is not enough free space to store this playlist.
pub const FILE_SPACE_LOW: &str = "CATALOG_SOURCE_FILE_SPACE_LOW";
/// Unconfirmed uploads have reached their shared limit.
pub const FILE_PENDING_LIMIT: &str = "CATALOG_SOURCE_FILE_PENDING_LIMIT";
/// Upload the playlist again to use this account.
pub const FILE_UPLOAD_REQUIRED: &str = "CATALOG_SOURCE_FILE_UPLOAD_REQUIRED";
/// An unrecognized playlist file was preserved.
pub const FILE_UNKNOWN: &str = "CATALOG_SOURCE_FILE_UNKNOWN";
/// Playlist cleanup is pending and will be retried.
pub const FILE_DISCARD_FAILED: &str = "CATALOG_SOURCE_FILE_DISCARD_FAILED";
/// The upload requires a full session.
pub const FILE_AUTHENTICATION_REQUIRED: &str = "CATALOG_SOURCE_FILE_AUTHENTICATION_REQUIRED";
/// The playlist contains only live channels.
pub const FILE_NO_MOVIES_OR_SERIES: &str = "CATALOG_SOURCE_FILE_NO_MOVIES_OR_SERIES";
/// The upload timed out or ended before the file was received.
pub const FILE_UPLOAD_INTERRUPTED: &str = "CATALOG_SOURCE_FILE_UPLOAD_INTERRUPTED";
/// The file does not describe a single Xtream account.
pub const FILE_NOT_CONVERTIBLE: &str = "CATALOG_SOURCE_FILE_NOT_CONVERTIBLE";
/// The file analysis is missing, expired or already used.
pub const FILE_ANALYSIS_INVALID: &str = "CATALOG_SOURCE_FILE_ANALYSIS_INVALID";
/// Another analysis is running or the file analysis limit was reached.
pub const FILE_ANALYSIS_BUSY: &str = "CATALOG_SOURCE_FILE_ANALYSIS_BUSY";
/// The M3U file is invalid or incomplete.
pub const FILE_INVALID: &str = "CATALOG_SOURCE_FILE_INVALID";
/// The uploaded or expanded file exceeds 512 MiB.
pub const FILE_TOO_LARGE: &str = "CATALOG_SOURCE_FILE_TOO_LARGE";

/// The content is not an M3U playlist.
pub const NOT_M3U: &str = "CATALOG_SOURCE_NOT_M3U";
/// The content is an HLS manifest, not a catalog.
pub const HLS_MANIFEST: &str = "CATALOG_SOURCE_HLS_MANIFEST";
/// A requested key no longer exists in the current playlist.
pub const OFFER_URL_MISSING: &str = "CATALOG_SOURCE_OFFER_URL_MISSING";
/// Multiple distinct URLs match the same requested key.
pub const OFFER_URL_AMBIGUOUS: &str = "CATALOG_SOURCE_OFFER_URL_AMBIGUOUS";
/// The offer cannot supply a safe, meaningful output name.
pub const OFFER_FILENAME_INVALID: &str = "CATALOG_SOURCE_OFFER_FILENAME_INVALID";
/// The requested transfer limit is outside the supported range.
pub const ACQUISITION_CONNECTIONS_INVALID: &str = "CATALOG_SOURCE_ACQUISITION_CONNECTIONS_INVALID";
/// The source has no recoverable playlist to resolve an offer at transfer time.
pub const ACQUISITION_UPLOAD_UNAVAILABLE: &str = "CATALOG_SOURCE_ACQUISITION_UPLOAD_UNAVAILABLE";
/// The number of offers exceeds the acquisition batch limit.
pub const ACQUISITION_OFFER_LIMIT: &str = "CATALOG_SOURCE_ACQUISITION_OFFER_LIMIT";
/// An acquisition target contains more episodes than the limit.
pub const ACQUISITION_EPISODE_LIMIT: &str = "CATALOG_SOURCE_ACQUISITION_EPISODE_LIMIT";
/// The source has not opted in to acquisition, or that authorization was revoked.
pub const ACQUISITION_DISABLED: &str = "CATALOG_SOURCE_ACQUISITION_DISABLED";
/// The offer is no longer in the source's active snapshot.
pub const ACQUISITION_WITHDRAWN: &str = "CATALOG_SOURCE_ACQUISITION_WITHDRAWN";
/// The requested target disagrees with the effective comparison link.
pub const ACQUISITION_TARGET_DIVERGENT: &str = "CATALOG_SOURCE_ACQUISITION_TARGET_DIVERGENT";
/// The offer has no comparison link and needs an explicit target.
pub const ACQUISITION_TARGET_REQUIRED: &str = "CATALOG_SOURCE_ACQUISITION_TARGET_REQUIRED";
/// The target does not match the offer's extent or is inaccessible.
pub const ACQUISITION_TARGET_INVALID: &str = "CATALOG_SOURCE_ACQUISITION_TARGET_INVALID";
/// The offer is not a supported downloadable film or episode.
pub const ACQUISITION_KIND_UNSUPPORTED: &str = "CATALOG_SOURCE_ACQUISITION_KIND_UNSUPPORTED";
/// An existing submission occupies the target's acquisition scope.
pub const ACQUISITION_TARGET_BUSY: &str = "CATALOG_SOURCE_ACQUISITION_TARGET_BUSY";
/// A line of the list is longer than 64 KiB.
pub const LINE_TOO_LONG: &str = "CATALOG_SOURCE_LINE_TOO_LONG";
/// The list has more entries than one snapshot keeps.
pub const TOO_MANY_ENTRIES: &str = "CATALOG_SOURCE_TOO_MANY_ENTRIES";
/// The list carries more distinct credentials than one sync tracks.
pub const TOO_MANY_CREDENTIALS: &str = "CATALOG_SOURCE_TOO_MANY_CREDENTIALS";
/// The list ended before it was complete.
pub const TRUNCATED: &str = "CATALOG_SOURCE_TRUNCATED";
/// The list has no accepted entry.
pub const EMPTY: &str = "CATALOG_SOURCE_EMPTY";
/// The list lost more than half the entries of the active snapshot and the
/// operator did not allow it.
pub const MASS_WITHDRAWAL: &str = "CATALOG_SOURCE_MASS_WITHDRAWAL";

// Sync, query and decision.

/// The startup recovery of interrupted syncs has not finished yet.
pub const RECOVERY_PENDING: &str = "CATALOG_SOURCE_RECOVERY_PENDING";
/// Another sync of the source is running.
pub const SYNC_IN_PROGRESS: &str = "CATALOG_SOURCE_SYNC_IN_PROGRESS";
/// The source URL or network policy changed while the sync ran.
pub const SYNC_SUPERSEDED: &str = "CATALOG_SOURCE_SYNC_SUPERSEDED";
/// The sync was interrupted by a restart.
pub const SYNC_INTERRUPTED: &str = "CATALOG_SOURCE_SYNC_INTERRUPTED";
/// The page cursor is not one this server issued.
pub const PAGE_CURSOR_INVALID: &str = "CATALOG_SOURCE_PAGE_CURSOR_INVALID";
/// The snapshot the page cursor belongs to is no longer active.
pub const PAGE_CURSOR_STALE: &str = "CATALOG_SOURCE_PAGE_CURSOR_STALE";
/// No catalog source has the id.
pub const NOT_FOUND: &str = "CATALOG_SOURCE_NOT_FOUND";
/// An uploaded source was given a URL; it has none.
pub const UPLOAD_HAS_NO_URL: &str = "CATALOG_SOURCE_UPLOAD_HAS_NO_URL";
/// The uploaded list could not be read from the request.
pub const UPLOAD_INVALID: &str = "CATALOG_SOURCE_UPLOAD_INVALID";
/// A URL source was given an uploaded list; it syncs only from its URL.
pub const UPLOAD_ORIGIN_URL: &str = "CATALOG_SOURCE_UPLOAD_ORIGIN_URL";
/// The sync stopped on an internal failure (the store or the sync task),
/// whose text is never kept.
pub const SYNC_ABORTED: &str = "CATALOG_SOURCE_SYNC_ABORTED";
/// The decision target does not exist, or the episode belongs to another title.
pub const DECISION_TARGET_INVALID: &str = "CATALOG_SOURCE_DECISION_TARGET_INVALID";
/// No offer of the active snapshot has the decided key.
pub const DECISION_OFFER_NOT_ACTIVE: &str = "CATALOG_SOURCE_DECISION_OFFER_NOT_ACTIVE";
/// The comparison the cursor belongs to was recomputed or replaced.
pub const COMPARISON_CURSOR_STALE: &str = "CATALOG_COMPARISON_CURSOR_STALE";
/// An id given to a catalog source request is outside the id domain.
pub const ID_INVALID: &str = "CATALOG_SOURCE_ID_INVALID";
/// An offer key given to a catalog source request is not a key this server
/// computes.
pub const OFFER_KEY_INVALID: &str = "CATALOG_SOURCE_OFFER_KEY_INVALID";
/// The page size asked for is outside the limits of that list; the largest
/// size travels as the [`MAX_FACT`] fact.
pub const PAGE_LIMIT_INVALID: &str = "CATALOG_SOURCE_PAGE_LIMIT_INVALID";

// Comparison round failures, stored as `comparison_failure_reason`.

/// A read of the local catalog failed, so no verdict of the batch could be
/// asserted.
pub const COMPARISON_LOCAL_READ_FAILED: &str = "CATALOG_COMPARISON_LOCAL_READ_FAILED";
/// The local catalog facts read for an offer contradict each other.
pub const COMPARISON_LOCAL_FACTS_INCONSISTENT: &str = "CATALOG_COMPARISON_LOCAL_FACTS_INCONSISTENT";
/// The round asked the local catalog for more offers than one batch holds.
pub const COMPARISON_BATCH_TOO_LARGE: &str = "CATALOG_COMPARISON_BATCH_TOO_LARGE";
/// A stored decision on an offer key of the batch breaks its invariants, so
/// the round cannot apply it.
pub const COMPARISON_DECISION_INVALID: &str = "CATALOG_COMPARISON_DECISION_INVALID";
/// The comparison of an offer of the batch produced a row outside the
/// comparison table's domain, so the batch cannot be written.
pub const COMPARISON_ROW_INVALID: &str = "CATALOG_COMPARISON_ROW_INVALID";

// Entry rejections and redactions, counted in `rejections_json`.

/// The entry is a live channel or a segmented (HLS or DASH) stream.
pub const ENTRY_LIVE_CHANNEL: &str = "CATALOG_SOURCE_ENTRY_LIVE_CHANNEL";
/// The entry has no title.
pub const ENTRY_TITLE_MISSING: &str = "CATALOG_SOURCE_ENTRY_TITLE_MISSING";
/// The entry title is longer than the column allows.
pub const ENTRY_FIELD_TOO_LONG: &str = "CATALOG_SOURCE_ENTRY_FIELD_TOO_LONG";
/// The entry directives are malformed, or its title carries a control
/// character.
pub const ENTRY_DIRECTIVE_MALFORMED: &str = "CATALOG_SOURCE_ENTRY_DIRECTIVE_MALFORMED";
/// A text field of the entry repeated a credential and was left empty.
pub const ENTRY_SECRET_IN_METADATA: &str = "CATALOG_SOURCE_ENTRY_SECRET_IN_METADATA";
/// More than 64 entries share one offer key.
pub const ENTRY_DUPLICATE_LIMIT: &str = "CATALOG_SOURCE_ENTRY_DUPLICATE_LIMIT";

// Comparison reasons.

/// More than one local title fits the offer equally well.
pub const COMPARE_AMBIGUOUS: &str = "CATALOG_SOURCE_COMPARE_AMBIGUOUS";
/// The best candidate scores below the automatic-target threshold.
pub const COMPARE_LOW_CONFIDENCE: &str = "CATALOG_SOURCE_COMPARE_LOW_CONFIDENCE";
/// Too many local titles share the offer's search form.
pub const COMPARE_TOO_MANY_CANDIDATES: &str = "CATALOG_SOURCE_COMPARE_TOO_MANY_CANDIDATES";
/// The series exists locally but the episode does not.
pub const COMPARE_EPISODE_UNKNOWN: &str = "CATALOG_SOURCE_COMPARE_EPISODE_UNKNOWN";
/// The offer kind is unknown.
pub const COMPARE_KIND_UNKNOWN: &str = "CATALOG_SOURCE_COMPARE_KIND_UNKNOWN";
/// The accepted decision's target no longer exists.
pub const COMPARE_TARGET_REMOVED: &str = "CATALOG_SOURCE_COMPARE_TARGET_REMOVED";
/// The target is known, but whether the local catalog has a file linked to
/// it now could not be asserted.
pub const COMPARE_POSSESSION_UNKNOWN: &str = "CATALOG_SOURCE_COMPARE_POSSESSION_UNKNOWN";

// Candidate evidence.

/// A film whose IMDb id is the one in the offer's `tvg-id`.
pub const EVIDENCE_IMDB: &str = "CATALOG_SOURCE_EVIDENCE_IMDB";
/// Same lookup form and same year.
pub const EVIDENCE_TITLE_YEAR: &str = "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR";
/// Same lookup form; the offer or the title has no year.
pub const EVIDENCE_TITLE_YEAR_MISSING: &str = "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR_MISSING";
/// Same lookup form; the years are one apart.
pub const EVIDENCE_TITLE_YEAR_ADJACENT: &str = "CATALOG_SOURCE_EVIDENCE_TITLE_YEAR_ADJACENT";
/// A series under the lookup form that has the offer's episode.
pub const EVIDENCE_SERIES_EPISODE: &str = "CATALOG_SOURCE_EVIDENCE_SERIES_EPISODE";
/// A series under the lookup form that does not have the offer's episode.
pub const EVIDENCE_SERIES_WITHOUT_EPISODE: &str = "CATALOG_SOURCE_EVIDENCE_SERIES_WITHOUT_EPISODE";

/// The account label, address or credentials are invalid.
pub const ACCOUNT_INPUT_INVALID: &str = "CATALOG_SOURCE_ACCOUNT_INPUT_INVALID";

/// An account must allow between 1 and 50 connections.
pub const ACCOUNT_CONNECTIONS_INVALID: &str = "CATALOG_SOURCE_ACCOUNT_CONNECTIONS_INVALID";

/// A catalog source can have at most 50 accounts.
pub const ACCOUNT_LIMIT_REACHED: &str = "CATALOG_SOURCE_ACCOUNT_LIMIT_REACHED";

/// The account does not belong to this catalog source.
pub const ACCOUNT_NOT_FOUND: &str = "CATALOG_SOURCE_ACCOUNT_NOT_FOUND";

/// Provide each account ID exactly once, in the desired order.
pub const ACCOUNT_ORDER_INVALID: &str = "CATALOG_SOURCE_ACCOUNT_ORDER_INVALID";

/// No enabled account with a saved, unexpired address is available.
pub const NO_ELIGIBLE_ACCOUNT: &str = "CATALOG_SOURCE_NO_ELIGIBLE_ACCOUNT";

/// The provider rejected authentication for this account.
pub const ACCOUNT_AUTH_REFUSED: &str = "CATALOG_SOURCE_ACCOUNT_AUTH_REFUSED";

/// The provider refused another connection or rate-limited this account.
pub const ACCOUNT_PROVIDER_LIMIT: &str = "CATALOG_SOURCE_ACCOUNT_PROVIDER_LIMIT";

/// The account expired during a download attempt.
pub const ACCOUNT_EXPIRED: &str = "CATALOG_SOURCE_ACCOUNT_EXPIRED";

/// The stored address is not a credentialed Xtream playlist.
pub const ACCOUNT_CHECK_UNSUPPORTED: &str = "CATALOG_SOURCE_ACCOUNT_CHECK_UNSUPPORTED";

/// The provider did not return usable account information.
pub const ACCOUNT_RESPONSE_INVALID: &str = "CATALOG_SOURCE_ACCOUNT_RESPONSE_INVALID";

/// Every reason the area can name. Clients key translations on these, so
/// adding, renaming, or removing one must be deliberate.
pub const ALL: &[&str] = &[
    FILE_STORAGE_FAILED,
    FILE_SPACE_LOW,
    FILE_PENDING_LIMIT,
    FILE_UPLOAD_REQUIRED,
    FILE_UNKNOWN,
    FILE_DISCARD_FAILED,
    FILE_AUTHENTICATION_REQUIRED,
    FILE_NO_MOVIES_OR_SERIES,
    FILE_UPLOAD_INTERRUPTED,
    FILE_NOT_CONVERTIBLE,
    FILE_ANALYSIS_INVALID,
    FILE_ANALYSIS_BUSY,
    FILE_INVALID,
    FILE_TOO_LARGE,
    ACCOUNT_INPUT_INVALID,
    ACCOUNT_CONNECTIONS_INVALID,
    ACCOUNT_LIMIT_REACHED,
    ACCOUNT_NOT_FOUND,
    ACCOUNT_ORDER_INVALID,
    NO_ELIGIBLE_ACCOUNT,
    ACCOUNT_AUTH_REFUSED,
    ACCOUNT_PROVIDER_LIMIT,
    ACCOUNT_EXPIRED,
    ACCOUNT_CHECK_UNSUPPORTED,
    ACCOUNT_RESPONSE_INVALID,
    NAME_REQUIRED,
    NAME_INVALID,
    NAME_TAKEN,
    NAME_CONTAINS_SECRET,
    LIMIT_REACHED,
    URL_REQUIRED,
    URL_INVALID,
    URL_SCHEME_UNSUPPORTED,
    URL_EMBEDDED_CREDENTIALS,
    INTERVAL_INVALID,
    ARCHIVED,
    ENCRYPTION_KEY_UNAVAILABLE,
    URL_UNREADABLE,
    EDIT_CONFLICT,
    DESTINATION_PRIVATE,
    DESTINATION_BLOCKED,
    DESTINATION_UNRESOLVED,
    REDIRECT_INVALID,
    REDIRECT_LIMIT_EXCEEDED,
    FETCH_FAILED,
    FETCH_TIMEOUT,
    BODY_TOO_LARGE,
    NOT_M3U,
    HLS_MANIFEST,
    OFFER_URL_MISSING,
    OFFER_URL_AMBIGUOUS,
    OFFER_FILENAME_INVALID,
    ACQUISITION_CONNECTIONS_INVALID,
    ACQUISITION_UPLOAD_UNAVAILABLE,
    ACQUISITION_OFFER_LIMIT,
    ACQUISITION_EPISODE_LIMIT,
    ACQUISITION_DISABLED,
    ACQUISITION_WITHDRAWN,
    ACQUISITION_TARGET_DIVERGENT,
    ACQUISITION_TARGET_REQUIRED,
    ACQUISITION_TARGET_INVALID,
    ACQUISITION_KIND_UNSUPPORTED,
    ACQUISITION_TARGET_BUSY,
    LINE_TOO_LONG,
    TOO_MANY_ENTRIES,
    TOO_MANY_CREDENTIALS,
    TRUNCATED,
    EMPTY,
    MASS_WITHDRAWAL,
    RECOVERY_PENDING,
    SYNC_IN_PROGRESS,
    SYNC_SUPERSEDED,
    SYNC_INTERRUPTED,
    NOT_FOUND,
    UPLOAD_HAS_NO_URL,
    UPLOAD_INVALID,
    UPLOAD_ORIGIN_URL,
    SYNC_ABORTED,
    PAGE_CURSOR_INVALID,
    PAGE_CURSOR_STALE,
    DECISION_TARGET_INVALID,
    DECISION_OFFER_NOT_ACTIVE,
    COMPARISON_CURSOR_STALE,
    ID_INVALID,
    OFFER_KEY_INVALID,
    PAGE_LIMIT_INVALID,
    COMPARISON_LOCAL_READ_FAILED,
    COMPARISON_LOCAL_FACTS_INCONSISTENT,
    COMPARISON_BATCH_TOO_LARGE,
    COMPARISON_DECISION_INVALID,
    COMPARISON_ROW_INVALID,
    ENTRY_LIVE_CHANNEL,
    ENTRY_TITLE_MISSING,
    ENTRY_FIELD_TOO_LONG,
    ENTRY_DIRECTIVE_MALFORMED,
    ENTRY_SECRET_IN_METADATA,
    ENTRY_DUPLICATE_LIMIT,
    COMPARE_AMBIGUOUS,
    COMPARE_LOW_CONFIDENCE,
    COMPARE_TOO_MANY_CANDIDATES,
    COMPARE_EPISODE_UNKNOWN,
    COMPARE_KIND_UNKNOWN,
    COMPARE_TARGET_REMOVED,
    COMPARE_POSSESSION_UNKNOWN,
    EVIDENCE_IMDB,
    EVIDENCE_TITLE_YEAR,
    EVIDENCE_TITLE_YEAR_MISSING,
    EVIDENCE_TITLE_YEAR_ADJACENT,
    EVIDENCE_SERIES_EPISODE,
    EVIDENCE_SERIES_WITHOUT_EPISODE,
];

/// The keys a snapshot's `rejections_json` may count.
pub const ENTRY_REJECTIONS: &[&str] = &[
    ENTRY_LIVE_CHANNEL,
    ENTRY_TITLE_MISSING,
    ENTRY_FIELD_TOO_LONG,
    ENTRY_DIRECTIVE_MALFORMED,
    ENTRY_SECRET_IN_METADATA,
    ENTRY_DUPLICATE_LIMIT,
];

/// The values of a comparison row's `reason_code`.
pub const COMPARE_REASONS: &[&str] = &[
    COMPARE_AMBIGUOUS,
    COMPARE_LOW_CONFIDENCE,
    COMPARE_TOO_MANY_CANDIDATES,
    COMPARE_EPISODE_UNKNOWN,
    COMPARE_KIND_UNKNOWN,
    COMPARE_TARGET_REMOVED,
    COMPARE_POSSESSION_UNKNOWN,
];

/// The evidence a comparison candidate names (`candidates_json.reason`).
pub const EVIDENCE: &[&str] = &[
    EVIDENCE_IMDB,
    EVIDENCE_TITLE_YEAR,
    EVIDENCE_TITLE_YEAR_MISSING,
    EVIDENCE_TITLE_YEAR_ADJACENT,
    EVIDENCE_SERIES_EPISODE,
    EVIDENCE_SERIES_WITHOUT_EPISODE,
];

/// The reasons a comparison round closes as `failed` with
/// (`comparison_failure_reason`).
pub const COMPARISON_FAILURES: &[&str] = &[
    COMPARISON_LOCAL_READ_FAILED,
    COMPARISON_LOCAL_FACTS_INCONSISTENT,
    COMPARISON_BATCH_TOO_LARGE,
    COMPARISON_DECISION_INVALID,
    COMPARISON_ROW_INVALID,
];

/// Longest `reason_code` the comparison table accepts, and longest candidate
/// evidence, in ASCII characters.
pub const MAX_COMPARE_REASON_CHARS: usize = 48;

/// Key of the refusal fact that holds the 1-based line of the list a refusal
/// is about (`CATALOG_SOURCE_LINE_TOO_LONG`). The fact is the number, never
/// the line's text.
pub const LINE_FACT: &str = "line";

/// Key of the refusal fact that holds the HTTP status a source answered with
/// (`CATALOG_SOURCE_FETCH_FAILED`). The fact is the number, never the
/// response's text.
pub const STATUS_FACT: &str = "status";

/// Key of the refusal fact that holds the largest page size a list accepts
/// (`CATALOG_SOURCE_PAGE_LIMIT_INVALID`).
pub const MAX_FACT: &str = "max";

/// A catalog sources refusal: the stable reason and typed facts, never text
/// taken from input.
///
/// Pure code returns this instead of an [`AppError`], so it never carries a
/// sentence built from input. [`CatalogRefusal::into_app_error`] adds the
/// fixed English sentence at the boundary and hands each fact to the client
/// in its own field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CatalogRefusal {
    reason: &'static str,
    line: Option<u64>,
    status: Option<u16>,
    retry_after: Option<std::time::Duration>,
}

impl CatalogRefusal {
    /// A refusal naming `reason`, one of [`ALL`].
    pub const fn new(reason: &'static str) -> Self {
        Self {
            reason,
            line: None,
            status: None,
            retry_after: None,
        }
    }

    /// The same refusal about line `line` of the list (1-based).
    pub const fn at_line(self, line: u64) -> Self {
        Self {
            reason: self.reason,
            line: Some(line),
            status: self.status,
            retry_after: self.retry_after,
        }
    }

    /// The same refusal about the HTTP status `status` a source answered
    /// with.
    pub const fn with_status(self, status: u16) -> Self {
        Self {
            reason: self.reason,
            line: self.line,
            status: Some(status),
            retry_after: self.retry_after,
        }
    }

    /// Records a parsed provider retry delay, without retaining a header.
    pub const fn with_retry_after(mut self, delay: std::time::Duration) -> Self {
        self.retry_after = Some(delay);
        self
    }

    /// A provider-supplied retry delay, when the header was valid.
    pub const fn retry_after(self) -> Option<std::time::Duration> {
        self.retry_after
    }

    /// The HTTP status the refusal is about, when it is about one.
    pub const fn status(self) -> Option<u16> {
        self.status
    }

    /// The stable reason.
    pub const fn reason(self) -> &'static str {
        self.reason
    }

    /// The line of the list the refusal is about, when it is about one.
    pub const fn line(self) -> Option<u64> {
        self.line
    }

    /// The validation error a client receives: the reason, a fixed sentence
    /// that never repeats input, and the facts as [`RefusalFact`]s.
    pub fn into_app_error(self) -> AppError {
        let mut facts = Vec::new();
        if let Some(line) = self.line {
            facts.push(RefusalFact::new(LINE_FACT, line.to_string()));
        }
        if let Some(status) = self.status {
            facts.push(RefusalFact::new(STATUS_FACT, status.to_string()));
        }
        if facts.is_empty() {
            refused(self.reason, describe(self.reason))
        } else {
            AppError::validation_refused_with_facts(self.reason, describe(self.reason), facts)
        }
    }
}

impl std::fmt::Display for CatalogRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason)
    }
}

impl std::error::Error for CatalogRefusal {}

/// A catalog sources validation failure naming `reason`. `message` stays the
/// sentence shown where no translation is known and written to logs; it must
/// never carry list text or a URL.
pub fn refused(reason: &'static str, message: impl Into<String>) -> AppError {
    AppError::validation_refused(reason, message)
}

/// The fixed English sentence for a reason. It names the condition and never
/// repeats input.
pub fn describe(reason: &str) -> &'static str {
    match reason {
        FILE_STORAGE_FAILED => "The playlist file could not be stored.",
        FILE_PENDING_LIMIT => {
            "Confirm a pending playlist or wait for it to expire before uploading another."
        }
        FILE_SPACE_LOW => "There is not enough free space to store this playlist.",
        FILE_UPLOAD_REQUIRED => "Upload the playlist again to use this account.",
        FILE_UNKNOWN => "An unrecognized playlist file was preserved.",
        FILE_DISCARD_FAILED => "Playlist cleanup is pending and will be retried.",
        FILE_AUTHENTICATION_REQUIRED => "A full session is required to analyze a file.",
        FILE_NO_MOVIES_OR_SERIES => {
            "This playlist contains only live channels, with no movies or series."
        }
        FILE_UPLOAD_INTERRUPTED => "The file upload was interrupted or timed out. Try again.",
        FILE_NOT_CONVERTIBLE => "The file does not describe a single Xtream account.",
        FILE_ANALYSIS_INVALID => "The file analysis is missing, expired or already used.",
        FILE_ANALYSIS_BUSY => "Another analysis is running or the file analysis limit was reached.",
        FILE_INVALID => "The M3U file is invalid or incomplete.",
        FILE_TOO_LARGE => "The uploaded or expanded file exceeds 512 MiB.",
        ACCOUNT_INPUT_INVALID => "The account label, address or credentials are invalid.",
        ACCOUNT_CONNECTIONS_INVALID => "An account must allow between 1 and 50 connections.",
        ACCOUNT_LIMIT_REACHED => "A catalog source can have at most 50 accounts.",
        ACCOUNT_NOT_FOUND => "The account does not belong to this catalog source.",
        ACCOUNT_ORDER_INVALID => "Provide each account ID exactly once, in the desired order.",
        NO_ELIGIBLE_ACCOUNT => "No enabled account with a saved, unexpired address is available.",
        ACCOUNT_AUTH_REFUSED => "The provider refused this account’s credentials.",
        ACCOUNT_PROVIDER_LIMIT => "The provider limited this account’s connections.",
        ACCOUNT_EXPIRED => "The account expired during the download.",
        ACCOUNT_CHECK_UNSUPPORTED => "This address does not support Xtream account checks.",
        ACCOUNT_RESPONSE_INVALID => "The provider returned invalid account information.",
        NAME_REQUIRED => "the catalog source needs a name",
        NAME_INVALID => "the catalog source name is too long or contains a control character",
        NAME_TAKEN => "another catalog source already has this name",
        NAME_CONTAINS_SECRET => {
            "the catalog source name repeats a sensitive part of the source URL"
        }
        LIMIT_REACHED => "the instance already has the most catalog sources it may keep",
        URL_REQUIRED => "the catalog source needs a URL",
        URL_INVALID => "the catalog source URL is not a valid absolute URL",
        URL_SCHEME_UNSUPPORTED => "the catalog source URL must use http or https",
        URL_EMBEDDED_CREDENTIALS => {
            "the catalog source URL must not carry a user name or password before the host"
        }
        INTERVAL_INVALID => "the sync interval must be between one hour and thirty days",
        ARCHIVED => "the catalog source is archived",
        ENCRYPTION_KEY_UNAVAILABLE => {
            "no encryption key is available to store or read the source URL"
        }
        URL_UNREADABLE => "the stored source URL does not open with the encryption key",
        EDIT_CONFLICT => "the catalog source changed while it was being edited; try again",
        DESTINATION_PRIVATE => "the catalog source points to a private or local address",
        DESTINATION_BLOCKED => "the catalog source destination is blocked",
        DESTINATION_UNRESOLVED => "the catalog source host could not be resolved",
        REDIRECT_INVALID => "the catalog source redirected to a destination it may not use",
        REDIRECT_LIMIT_EXCEEDED => "the catalog source redirected too many times",
        FETCH_FAILED => "the catalog source could not be fetched",
        FETCH_TIMEOUT => "the catalog source did not answer in time",
        BODY_TOO_LARGE => "the catalog list is larger than a sync reads",
        NOT_M3U => "the catalog source is not an M3U playlist",
        HLS_MANIFEST => "the catalog source is an HLS manifest, not a catalog",
        OFFER_URL_MISSING => "the offer is missing from the current playlist",
        OFFER_URL_AMBIGUOUS => "the offer matches multiple URLs in the current playlist",
        OFFER_FILENAME_INVALID => "the offer does not supply a safe output filename",
        ACQUISITION_CONNECTIONS_INVALID => {
            "the source transfer limit is outside the supported range"
        }
        ACQUISITION_UPLOAD_UNAVAILABLE => {
            "the uploaded source has no recoverable playlist for acquisition"
        }
        LINE_TOO_LONG => "a line of the catalog list is too long",
        ACQUISITION_OFFER_LIMIT => "the request contains too many offers",
        ACQUISITION_EPISODE_LIMIT => "an acquisition target contains too many episodes",
        ACQUISITION_DISABLED => "acquisition is disabled for this source",
        ACQUISITION_WITHDRAWN => "the offer is no longer in the active snapshot",
        ACQUISITION_TARGET_DIVERGENT => {
            "the requested target disagrees with the offer's current link"
        }
        ACQUISITION_TARGET_REQUIRED => "the offer needs an explicit local target",
        ACQUISITION_TARGET_INVALID => {
            "the local target is inaccessible or does not match the offer"
        }
        ACQUISITION_KIND_UNSUPPORTED => "the offer is not a supported downloadable film or episode",
        ACQUISITION_TARGET_BUSY => "an existing download already occupies this acquisition target",
        TOO_MANY_ENTRIES => "the catalog list has more entries than a snapshot keeps",
        TOO_MANY_CREDENTIALS => "the catalog list carries too many distinct credentials",
        TRUNCATED => "the catalog list ended before it was complete",
        EMPTY => "the catalog list has no usable entry",
        MASS_WITHDRAWAL => {
            "the catalog list lost more than half of its entries; allow the withdrawal to accept it"
        }
        RECOVERY_PENDING => "catalog sources are still recovering from a restart",
        SYNC_IN_PROGRESS => "the catalog source is already syncing",
        SYNC_SUPERSEDED => "the catalog source changed while it was syncing",
        SYNC_INTERRUPTED => "the catalog sync was interrupted",
        NOT_FOUND => "no catalog source has this id",
        UPLOAD_HAS_NO_URL => "an uploaded catalog source has no URL",
        UPLOAD_INVALID => "the uploaded list could not be read",
        UPLOAD_ORIGIN_URL => "a URL catalog source syncs only from its URL",
        SYNC_ABORTED => "the catalog sync stopped on an internal failure",
        PAGE_CURSOR_INVALID => "the page cursor is not valid",
        PAGE_CURSOR_STALE => "the snapshot of this page is no longer active",
        DECISION_TARGET_INVALID => "the decision target does not exist or does not match",
        DECISION_OFFER_NOT_ACTIVE => "no active offer has this key",
        COMPARISON_CURSOR_STALE => "the comparison of this page was recomputed",
        ID_INVALID => "an id of the request is not valid",
        OFFER_KEY_INVALID => "the offer key is not valid",
        PAGE_LIMIT_INVALID => "the page size is outside the limits of this list",
        COMPARISON_LOCAL_READ_FAILED => "reading the local catalog for the comparison failed",
        COMPARISON_LOCAL_FACTS_INCONSISTENT => {
            "the local catalog facts read for an offer are inconsistent"
        }
        COMPARISON_BATCH_TOO_LARGE => "the comparison asked for more offers than one batch holds",
        COMPARISON_DECISION_INVALID => "a stored decision of the comparison batch is not valid",
        COMPARISON_ROW_INVALID => "the comparison of an offer produced a row that is not valid",
        ENTRY_LIVE_CHANNEL => "the entry is a live channel or a segmented stream",
        ENTRY_TITLE_MISSING => "the entry has no title",
        ENTRY_FIELD_TOO_LONG => "the entry title is too long",
        ENTRY_DIRECTIVE_MALFORMED => "the entry is malformed",
        ENTRY_SECRET_IN_METADATA => "an entry field repeated a credential",
        ENTRY_DUPLICATE_LIMIT => "too many entries share one offer key",
        COMPARE_AMBIGUOUS => "more than one local title fits the offer",
        COMPARE_LOW_CONFIDENCE => "the best local title is not a confident match",
        COMPARE_TOO_MANY_CANDIDATES => "too many local titles share the offer title",
        COMPARE_EPISODE_UNKNOWN => "the episode is not in the local catalog",
        COMPARE_KIND_UNKNOWN => "the offer kind is unknown",
        COMPARE_TARGET_REMOVED => "the accepted target no longer exists",
        COMPARE_POSSESSION_UNKNOWN => {
            "whether the local catalog has a file for the target now is not known"
        }
        EVIDENCE_IMDB => "the local film has the IMDb id of the offer",
        EVIDENCE_TITLE_YEAR => "the local title has the offer title and year",
        EVIDENCE_TITLE_YEAR_MISSING => "the local title has the offer title; a year is missing",
        EVIDENCE_TITLE_YEAR_ADJACENT => {
            "the local title has the offer title; the years are one apart"
        }
        EVIDENCE_SERIES_EPISODE => "the local series has the offer title and episode",
        EVIDENCE_SERIES_WITHOUT_EPISODE => {
            "the local series has the offer title but not the episode"
        }
        _ => "the catalog source request was refused",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn is_area_name(reason: &str) -> bool {
        reason.starts_with("CATALOG_SOURCE_") || reason.starts_with("CATALOG_COMPARISON_")
    }

    #[test]
    fn every_reason_is_a_distinct_area_name_in_screaming_snake() {
        let distinct = ALL.iter().collect::<BTreeSet<_>>();
        assert_eq!(distinct.len(), ALL.len(), "a reason is listed twice");
        for reason in ALL {
            assert!(is_area_name(reason), "{reason}");
            assert!(
                reason
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{reason}"
            );
            assert!(!reason.ends_with('_') && !reason.contains("__"), "{reason}");
        }
    }

    #[test]
    fn every_subset_is_listed_in_all() {
        for subset in [
            ENTRY_REJECTIONS,
            COMPARE_REASONS,
            EVIDENCE,
            COMPARISON_FAILURES,
        ] {
            let distinct = subset.iter().collect::<BTreeSet<_>>();
            assert_eq!(distinct.len(), subset.len());
            for reason in subset {
                assert!(ALL.contains(reason), "{reason}");
            }
        }
        for reason in ENTRY_REJECTIONS {
            assert!(reason.starts_with("CATALOG_SOURCE_ENTRY_"), "{reason}");
        }
        for reason in COMPARE_REASONS {
            assert!(reason.starts_with("CATALOG_SOURCE_COMPARE_"), "{reason}");
        }
        for evidence in EVIDENCE {
            assert!(
                evidence.starts_with("CATALOG_SOURCE_EVIDENCE_"),
                "{evidence}"
            );
            assert!(!COMPARE_REASONS.contains(evidence), "{evidence}");
        }
        for failure in COMPARISON_FAILURES {
            assert!(failure.starts_with("CATALOG_COMPARISON_"), "{failure}");
            assert!(!COMPARE_REASONS.contains(failure), "{failure}");
        }
    }

    #[test]
    fn comparison_reasons_and_evidence_fit_their_columns() {
        for reason in COMPARE_REASONS.iter().chain(EVIDENCE) {
            assert!(reason.is_ascii(), "{reason}");
            assert!(reason.len() <= MAX_COMPARE_REASON_CHARS, "{reason}");
        }
    }

    #[test]
    fn every_reason_has_its_own_sentence() {
        let fallback = describe("NOT_A_REASON");
        let mut sentences = BTreeSet::new();
        for reason in ALL {
            let sentence = describe(reason);
            assert_ne!(sentence, fallback, "{reason}");
            assert!(sentences.insert(sentence), "{reason} shares a sentence");
        }
    }

    #[test]
    fn a_refusal_becomes_a_coded_validation_failure_with_its_facts() {
        let error = CatalogRefusal::new(NAME_TAKEN).into_app_error();
        assert_eq!(error.validation_reason(), Some(NAME_TAKEN));
        assert!(error.refusal_facts().is_empty());
        assert_eq!(CatalogRefusal::new(EMPTY).to_string(), EMPTY);

        let refusal = CatalogRefusal::new(LINE_TOO_LONG).at_line(42);
        assert_eq!(refusal.reason(), LINE_TOO_LONG);
        assert_eq!(refusal.line(), Some(42));
        let error = refusal.into_app_error();
        assert_eq!(error.validation_reason(), Some(LINE_TOO_LONG));
        assert_eq!(
            error.refusal_facts(),
            &[RefusalFact::new(LINE_FACT, "42")][..]
        );

        let refusal = CatalogRefusal::new(FETCH_FAILED).with_status(503);
        assert_eq!(refusal.status(), Some(503));
        assert_eq!(refusal.line(), None);
        let error = refusal.into_app_error();
        assert_eq!(error.validation_reason(), Some(FETCH_FAILED));
        assert_eq!(
            error.refusal_facts(),
            &[RefusalFact::new(STATUS_FACT, "503")][..]
        );
    }
}
