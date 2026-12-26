//! Movies whose measured duration does not fit the official runtime.

use async_graphql::{Context, Enum, ID, Object, Result as GqlResult, SimpleObject};
use scryer_application::identify::duration::{DurationFileVerdict, DurationSuspectReason};
use scryer_application::identify::duration_suspects::DurationSuspect;
use scryer_interface_core::{actor_from_ctx, app_from_ctx, to_gql_error};

/// Why a movie is suspect.
#[derive(Enum, Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DurationSuspectReasonValue {
    /// No file matches the official runtime: the identification looks wrong.
    TitleMismatch,
    /// The file differs while another version of the movie matches.
    VersionMismatch,
    /// The file holds only a piece of the movie.
    FileIncomplete,
}

impl From<DurationSuspectReason> for DurationSuspectReasonValue {
    fn from(reason: DurationSuspectReason) -> Self {
        match reason {
            DurationSuspectReason::TitleMismatch => Self::TitleMismatch,
            DurationSuspectReason::VersionMismatch => Self::VersionMismatch,
            DurationSuspectReason::FileIncomplete => Self::FileIncomplete,
        }
    }
}

impl From<DurationSuspectReasonValue> for DurationSuspectReason {
    fn from(reason: DurationSuspectReasonValue) -> Self {
        match reason {
            DurationSuspectReasonValue::TitleMismatch => Self::TitleMismatch,
            DurationSuspectReasonValue::VersionMismatch => Self::VersionMismatch,
            DurationSuspectReasonValue::FileIncomplete => Self::FileIncomplete,
        }
    }
}

/// One live file of a suspect movie.
#[derive(SimpleObject)]
pub(crate) struct DurationSuspectFilePayload {
    /// Media file identity.
    file_id: ID,
    /// File name, without its folders.
    name: String,
    /// Measured duration rounded to minutes, or null when not measured.
    minutes: Option<i64>,
    /// Edition recorded for the file.
    edition: Option<String>,
    /// Why this file is suspect, or null when it is accepted or cannot be
    /// compared.
    reason: Option<DurationSuspectReasonValue>,
    /// The file is longer than the official runtime by no more than an
    /// extended cut would be, and names no edition.
    longer_cut_possible: bool,
}

impl From<DurationFileVerdict> for DurationSuspectFilePayload {
    fn from(verdict: DurationFileVerdict) -> Self {
        Self {
            file_id: verdict.file.file_id.into(),
            name: verdict.file.file_name,
            minutes: verdict
                .file
                .duration_seconds
                .filter(|seconds| *seconds > 0)
                .map(|seconds| seconds.saturating_add(30) / 60),
            edition: verdict.file.edition,
            reason: verdict.reason.map(Into::into),
            longer_cut_possible: verdict.longer_cut_possible,
        }
    }
}

/// A movie whose files do not fit its official runtime.
#[derive(SimpleObject)]
pub(crate) struct DurationSuspectPayload {
    /// Title identity.
    title_id: ID,
    /// Title name.
    title: String,
    /// Release year.
    year: Option<i32>,
    /// Folder of the title.
    folder_path: Option<String>,
    /// The most serious reason among the files.
    reason: DurationSuspectReasonValue,
    /// Official runtime in minutes.
    official_minutes: i32,
    /// Every live file of the title.
    files: Vec<DurationSuspectFilePayload>,
    /// Identifies what was reviewed; it changes when the title, its runtime or
    /// a suspect file changes.
    fingerprint: String,
}

impl From<DurationSuspect> for DurationSuspectPayload {
    fn from(suspect: DurationSuspect) -> Self {
        Self {
            title_id: suspect.title_id.into(),
            title: suspect.title_name,
            year: suspect.year,
            folder_path: suspect.folder_path,
            reason: suspect.verdict.reason.into(),
            official_minutes: suspect.verdict.official_minutes,
            files: suspect.verdict.files.into_iter().map(Into::into).collect(),
            fingerprint: suspect.fingerprint,
        }
    }
}

/// A page of suspect movies in catalog title order.
#[derive(SimpleObject)]
pub(crate) struct DurationSuspectPagePayload {
    /// The suspects of this page. There can be fewer than asked for, even
    /// none, while another page follows.
    items: Vec<DurationSuspectPayload>,
    /// Cursor for the following page, or null on the last page.
    next_cursor: Option<String>,
}

#[derive(Default)]
pub(crate) struct DurationSuspectQueries;

#[Object]
impl DurationSuspectQueries {
    /// Movies of a library whose measured duration does not fit the official
    /// runtime. Movies without a runtime or a measured file are never listed.
    /// Requires access to the library.
    async fn duration_suspects(
        &self,
        ctx: &Context<'_>,
        #[graphql(desc = "Library to check.")] library_id: ID,
        #[graphql(desc = "Only suspects with this reason.")] reason: Option<
            DurationSuspectReasonValue,
        >,
        #[graphql(
            desc = "Page size; defaults to 50 and is clamped to 1 through 100.",
            default_with = "Some(50)"
        )]
        first: Option<i32>,
        #[graphql(desc = "Cursor returned by the previous page.")] after: Option<String>,
    ) -> GqlResult<DurationSuspectPagePayload> {
        let app = app_from_ctx(ctx)?;
        let actor = actor_from_ctx(ctx)?;
        let page = app
            .duration_suspects(
                &actor,
                library_id.as_ref(),
                reason.map(Into::into),
                first.map(|first| usize::try_from(first).unwrap_or_default()),
                after.as_deref(),
                ctx.look_ahead().field("items").exists(),
            )
            .await
            .map_err(to_gql_error)?;
        Ok(DurationSuspectPagePayload {
            items: page.items.into_iter().map(Into::into).collect(),
            next_cursor: page.next,
        })
    }
}
