use async_graphql::Enum;
use scryer_application::missing_inventory::MovieFileReviewReason;

/// Editorial priority for a missing inventory item.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
pub enum MissingInventoryPriority {
    /// Follow the normal catalog order after high-priority items.
    Normal,
    /// Show this item before normal-priority items.
    High,
}

impl MissingInventoryPriority {
    pub fn from_high(high: bool) -> Self {
        if high { Self::High } else { Self::Normal }
    }
}

/// Operator decision about a specific copy of a movie.
#[derive(Clone, Copy, Eq, PartialEq, Enum)]
pub enum MissingMovieFileReviewReason {
    /// The copy is incomplete and is a priority for replacement. It still counts as present.
    CutConfirmed,
    /// The copy is a cinema recording and does not count toward movie presence.
    CamRejected,
}

impl From<MissingMovieFileReviewReason> for MovieFileReviewReason {
    fn from(reason: MissingMovieFileReviewReason) -> Self {
        match reason {
            MissingMovieFileReviewReason::CutConfirmed => Self::CutConfirmed,
            MissingMovieFileReviewReason::CamRejected => Self::CamRejected,
        }
    }
}

impl From<MovieFileReviewReason> for MissingMovieFileReviewReason {
    fn from(reason: MovieFileReviewReason) -> Self {
        match reason {
            MovieFileReviewReason::CutConfirmed => Self::CutConfirmed,
            MovieFileReviewReason::CamRejected => Self::CamRejected,
        }
    }
}
