//! Typed failures with stable codes, and the one place that reads Google's
//! `reason` field.

/// Stable reason codes. A released code is API: never rename or repurpose one.
pub mod codes {
    /// The service account JSON cannot be used.
    pub const DRIVE_CREDENTIAL_INVALID: &str = "DRIVE_CREDENTIAL_INVALID";
    /// Google did not accept the service account or its access token.
    pub const DRIVE_AUTH_FAILED: &str = "DRIVE_AUTH_FAILED";
    /// The account may not do this.
    pub const DRIVE_PERMISSION_DENIED: &str = "DRIVE_PERMISSION_DENIED";
    /// The id does not exist or the account cannot see it.
    pub const DRIVE_ITEM_NOT_FOUND: &str = "DRIVE_ITEM_NOT_FOUND";
    /// The request, or a value given to the client, is not acceptable.
    pub const DRIVE_REQUEST_INVALID: &str = "DRIVE_REQUEST_INVALID";
    /// The short-term quota stayed exhausted through every attempt.
    pub const DRIVE_RATE_LIMITED: &str = "DRIVE_RATE_LIMITED";
    /// The daily quota is exhausted.
    pub const DRIVE_DAILY_LIMIT_EXCEEDED: &str = "DRIVE_DAILY_LIMIT_EXCEEDED";
    /// Server errors or network failures outlasted every attempt.
    pub const DRIVE_UNAVAILABLE: &str = "DRIVE_UNAVAILABLE";
    /// The answer is not what the API documents.
    pub const DRIVE_RESPONSE_INVALID: &str = "DRIVE_RESPONSE_INVALID";
    /// A listing could not be read whole, so nothing can be concluded from it.
    pub const DRIVE_LISTING_INCOMPLETE: &str = "DRIVE_LISTING_INCOMPLETE";

    /// Every code, for consumers that map them to translations.
    pub const ALL: &[&str] = &[
        DRIVE_CREDENTIAL_INVALID,
        DRIVE_AUTH_FAILED,
        DRIVE_PERMISSION_DENIED,
        DRIVE_ITEM_NOT_FOUND,
        DRIVE_REQUEST_INVALID,
        DRIVE_RATE_LIMITED,
        DRIVE_DAILY_LIMIT_EXCEEDED,
        DRIVE_UNAVAILABLE,
        DRIVE_RESPONSE_INVALID,
        DRIVE_LISTING_INCOMPLETE,
    ];
}

/// A failed Drive operation. No variant carries Google's text, a URL, a file
/// name or any part of the credential.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DriveError {
    #[error("the service account credential cannot be used")]
    CredentialInvalid,
    #[error("Google did not accept the service account")]
    AuthFailed,
    #[error("the service account is not allowed to do this")]
    PermissionDenied,
    #[error("the Drive item does not exist or is not visible")]
    ItemNotFound,
    #[error("the Drive request is not valid")]
    RequestInvalid,
    #[error("the Drive quota stayed exhausted")]
    RateLimited { attempts: u32 },
    #[error("the daily Drive quota is exhausted")]
    DailyLimitExceeded,
    #[error("Google Drive could not be reached")]
    Unavailable { attempts: u32 },
    #[error("Google Drive sent an unexpected answer")]
    ResponseInvalid,
    #[error("the Drive listing could not be read whole")]
    ListingIncomplete,
}

impl DriveError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::CredentialInvalid => codes::DRIVE_CREDENTIAL_INVALID,
            Self::AuthFailed => codes::DRIVE_AUTH_FAILED,
            Self::PermissionDenied => codes::DRIVE_PERMISSION_DENIED,
            Self::ItemNotFound => codes::DRIVE_ITEM_NOT_FOUND,
            Self::RequestInvalid => codes::DRIVE_REQUEST_INVALID,
            Self::RateLimited { .. } => codes::DRIVE_RATE_LIMITED,
            Self::DailyLimitExceeded => codes::DRIVE_DAILY_LIMIT_EXCEEDED,
            Self::Unavailable { .. } => codes::DRIVE_UNAVAILABLE,
            Self::ResponseInvalid => codes::DRIVE_RESPONSE_INVALID,
            Self::ListingIncomplete => codes::DRIVE_LISTING_INCOMPLETE,
        }
    }
}

/// What a failed answer asks the client to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The access token was refused: renew it once.
    TokenRefused,
    /// Short-term quota: wait and try again.
    Quota,
    /// Server side trouble on a read: wait and try again.
    Transient,
    /// Trying again cannot help.
    Final(DriveError),
}

/// Who answered. The token endpoint refuses a bad assertion with 400.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Token,
    Api,
}

/// The only classification of a Google failure: status and `reason` code,
/// never the message.
pub(crate) fn classify(source: Source, status: u16, reason: Option<&str>) -> Failure {
    match (status, reason) {
        (_, Some("dailyLimitExceeded")) => Failure::Final(DriveError::DailyLimitExceeded),
        (429, _) | (403, Some("rateLimitExceeded" | "userRateLimitExceeded")) => Failure::Quota,
        (500..=599, _) => Failure::Transient,
        (400..=499, _) if source == Source::Token => Failure::Final(DriveError::AuthFailed),
        (401, _) => Failure::TokenRefused,
        (403, _) => Failure::Final(DriveError::PermissionDenied),
        (404, _) => Failure::Final(DriveError::ItemNotFound),
        (400, _) => Failure::Final(DriveError::RequestInvalid),
        _ => Failure::Final(DriveError::ResponseInvalid),
    }
}
