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
    /// Google rejected a file listing continuation.
    pub const DRIVE_PAGE_TOKEN_REJECTED: &str = "DRIVE_PAGE_TOKEN_REJECTED";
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

    /// A part of the path does not exist under its parent.
    pub const DRIVE_SOURCE_NOT_FOUND: &str = "DRIVE_SOURCE_NOT_FOUND";
    /// Two or more items share the name in one folder; none is chosen.
    pub const DRIVE_NAME_AMBIGUOUS: &str = "DRIVE_NAME_AMBIGUOUS";
    /// A part of the path is a shortcut.
    pub const DRIVE_SHORTCUT_NOT_FOLLOWED: &str = "DRIVE_SHORTCUT_NOT_FOLLOWED";

    /// The configured root is not a folder.
    pub const DRIVE_ROOT_NOT_FOLDER: &str = "DRIVE_ROOT_NOT_FOLDER";
    /// Warning: the account can delete for good; Content manager is enough.
    pub const DRIVE_ACCOUNT_CAN_DELETE: &str = "DRIVE_ACCOUNT_CAN_DELETE";
    /// Warning: the shared drive could not be read, so its name and
    /// capabilities were not checked.
    pub const DRIVE_DETAILS_UNAVAILABLE: &str = "DRIVE_DETAILS_UNAVAILABLE";

    /// The account sees the folder but may not list what is in it.
    pub const DRIVE_FOLDER_NOT_LISTABLE: &str = "DRIVE_FOLDER_NOT_LISTABLE";

    /// The OAuth client could not be used.
    pub const DRIVE_OAUTH_CLIENT_INVALID: &str = "DRIVE_OAUTH_CLIENT_INVALID";
    /// The OAuth return does not match the pending authorization.
    pub const DRIVE_OAUTH_STATE_INVALID: &str = "DRIVE_OAUTH_STATE_INVALID";
    /// Google did not grant exactly the Drive read-only scope.
    pub const DRIVE_OAUTH_SCOPE_MISMATCH: &str = "DRIVE_OAUTH_SCOPE_MISMATCH";
    /// Google did not accept the authorization or return a refresh token.
    pub const DRIVE_OAUTH_EXCHANGE_FAILED: &str = "DRIVE_OAUTH_EXCHANGE_FAILED";
    /// Google refused the refresh token.
    pub const DRIVE_OAUTH_REVOKED: &str = "DRIVE_OAUTH_REVOKED";

    /// Every code exposed by the read and account connection clients.
    pub const ALL: &[&str] = &[
        DRIVE_CREDENTIAL_INVALID,
        DRIVE_AUTH_FAILED,
        DRIVE_PERMISSION_DENIED,
        DRIVE_ITEM_NOT_FOUND,
        DRIVE_REQUEST_INVALID,
        DRIVE_PAGE_TOKEN_REJECTED,
        DRIVE_RATE_LIMITED,
        DRIVE_DAILY_LIMIT_EXCEEDED,
        DRIVE_UNAVAILABLE,
        DRIVE_RESPONSE_INVALID,
        DRIVE_LISTING_INCOMPLETE,
        DRIVE_SOURCE_NOT_FOUND,
        DRIVE_NAME_AMBIGUOUS,
        DRIVE_SHORTCUT_NOT_FOLLOWED,
        DRIVE_ROOT_NOT_FOLDER,
        DRIVE_FOLDER_NOT_LISTABLE,
        DRIVE_ACCOUNT_CAN_DELETE,
        DRIVE_DETAILS_UNAVAILABLE,
        DRIVE_OAUTH_CLIENT_INVALID,
        DRIVE_OAUTH_STATE_INVALID,
        DRIVE_OAUTH_SCOPE_MISMATCH,
        DRIVE_OAUTH_EXCHANGE_FAILED,
        DRIVE_OAUTH_REVOKED,
    ];
}

/// Reasons owned by the internal write port.
pub mod write_codes {
    /// A source or destination is outside the configured roots.
    pub const DRIVE_WRITE_OUTSIDE_ROOT: &str = "DRIVE_WRITE_OUTSIDE_ROOT";
    /// Drive did not grant a capability required by the operation.
    pub const DRIVE_WRITE_CAPABILITY_MISSING: &str = "DRIVE_WRITE_CAPABILITY_MISSING";
    /// A different item already has the destination name.
    pub const DRIVE_WRITE_NAME_OCCUPIED: &str = "DRIVE_WRITE_NAME_OCCUPIED";
    /// The intended item is in place, and a different item shares its name.
    pub const DRIVE_WRITE_APPLIED_NAME_DUPLICATE: &str = "DRIVE_WRITE_APPLIED_NAME_DUPLICATE";
    /// The write was sent, but its effect is still not visible.
    pub const DRIVE_WRITE_NOT_YET_CONFIRMED: &str = "DRIVE_WRITE_NOT_YET_CONFIRMED";
    /// The deadline elapsed before the post-write proof completed.
    pub const DRIVE_WRITE_CONFIRMATION_TIMEOUT: &str = "DRIVE_WRITE_CONFIRMATION_TIMEOUT";
    /// The destination has exhausted its storage quota.
    pub const DRIVE_WRITE_STORAGE_QUOTA: &str = "DRIVE_WRITE_STORAGE_QUOTA";

    /// All reasons specific to writes. Common failures use [`super::codes`].
    pub const ALL: &[&str] = &[
        DRIVE_WRITE_OUTSIDE_ROOT,
        DRIVE_WRITE_CAPABILITY_MISSING,
        DRIVE_WRITE_NAME_OCCUPIED,
        DRIVE_WRITE_APPLIED_NAME_DUPLICATE,
        DRIVE_WRITE_NOT_YET_CONFIRMED,
        DRIVE_WRITE_CONFIRMATION_TIMEOUT,
        DRIVE_WRITE_STORAGE_QUOTA,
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
    #[error("Google rejected the file listing continuation")]
    PageTokenRejected,
    #[error("the Drive quota stayed exhausted")]
    RateLimited { attempts: u32 },
    #[error("the daily Drive quota is exhausted")]
    DailyLimitExceeded,
    #[error("the destination storage quota is exhausted")]
    StorageQuotaExceeded,
    #[error("Google Drive could not be reached")]
    Unavailable { attempts: u32 },
    #[error("Google Drive sent an unexpected answer")]
    ResponseInvalid,
    #[error("the Drive listing could not be read whole")]
    ListingIncomplete,
    /// `segment` counts the path parts from 1.
    #[error("a part of the path was not found in Drive")]
    SourceNotFound { segment: usize },
    #[error("more than one Drive item has that name in the folder")]
    NameAmbiguous { segment: usize, matches: usize },
    #[error("the path goes through a Drive shortcut")]
    ShortcutNotFollowed { segment: usize },
    #[error("the configured Drive root is not a folder")]
    RootNotFolder,
    #[error("the account may not list this Drive folder")]
    FolderNotListable,
    #[error("The OAuth client could not be used.")]
    OAuthClientInvalid,
    #[error("The OAuth return does not match the pending authorization.")]
    OAuthStateInvalid,
    #[error("Google did not grant exactly the Drive read-only scope.")]
    OAuthScopeMismatch,
    #[error("Google did not accept the authorization or return a refresh token.")]
    OAuthExchangeFailed,
    #[error("Google refused the refresh token.")]
    OAuthRevoked,
}

impl DriveError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::CredentialInvalid => codes::DRIVE_CREDENTIAL_INVALID,
            Self::AuthFailed => codes::DRIVE_AUTH_FAILED,
            Self::PermissionDenied => codes::DRIVE_PERMISSION_DENIED,
            Self::ItemNotFound => codes::DRIVE_ITEM_NOT_FOUND,
            Self::RequestInvalid => codes::DRIVE_REQUEST_INVALID,
            Self::PageTokenRejected => codes::DRIVE_PAGE_TOKEN_REJECTED,
            Self::RateLimited { .. } => codes::DRIVE_RATE_LIMITED,
            Self::DailyLimitExceeded => codes::DRIVE_DAILY_LIMIT_EXCEEDED,
            Self::StorageQuotaExceeded => write_codes::DRIVE_WRITE_STORAGE_QUOTA,
            Self::Unavailable { .. } => codes::DRIVE_UNAVAILABLE,
            Self::ResponseInvalid => codes::DRIVE_RESPONSE_INVALID,
            Self::ListingIncomplete => codes::DRIVE_LISTING_INCOMPLETE,
            Self::SourceNotFound { .. } => codes::DRIVE_SOURCE_NOT_FOUND,
            Self::NameAmbiguous { .. } => codes::DRIVE_NAME_AMBIGUOUS,
            Self::ShortcutNotFollowed { .. } => codes::DRIVE_SHORTCUT_NOT_FOLLOWED,
            Self::RootNotFolder => codes::DRIVE_ROOT_NOT_FOLDER,
            Self::FolderNotListable => codes::DRIVE_FOLDER_NOT_LISTABLE,
            Self::OAuthClientInvalid => codes::DRIVE_OAUTH_CLIENT_INVALID,
            Self::OAuthStateInvalid => codes::DRIVE_OAUTH_STATE_INVALID,
            Self::OAuthScopeMismatch => codes::DRIVE_OAUTH_SCOPE_MISMATCH,
            Self::OAuthExchangeFailed => codes::DRIVE_OAUTH_EXCHANGE_FAILED,
            Self::OAuthRevoked => codes::DRIVE_OAUTH_REVOKED,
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
    OAuthToken,
    Api,
    ApiContinuation,
    Mutation,
}

/// The only classification of a Google failure: status and `reason` code,
/// never the message.
pub(crate) fn classify(source: Source, status: u16, reason: Option<&str>) -> Failure {
    match (status, reason) {
        (_, Some("dailyLimitExceeded")) => Failure::Final(DriveError::DailyLimitExceeded),
        (403, Some("storageQuotaExceeded")) if source == Source::Mutation => {
            Failure::Final(DriveError::StorageQuotaExceeded)
        }
        (429, _) | (403, Some("rateLimitExceeded" | "userRateLimitExceeded")) => Failure::Quota,
        (500..=599, _) => Failure::Transient,
        (400..=499, Some("invalid_grant")) if source == Source::OAuthToken => {
            Failure::Final(DriveError::OAuthRevoked)
        }
        (400..=499, Some("invalid_client")) if source == Source::OAuthToken => {
            Failure::Final(DriveError::OAuthClientInvalid)
        }
        (400..=499, _) if matches!(source, Source::Token | Source::OAuthToken) => {
            Failure::Final(DriveError::AuthFailed)
        }
        (400, Some("invalidPageToken" | "pageTokenExpired"))
            if source == Source::ApiContinuation =>
        {
            Failure::Final(DriveError::PageTokenRejected)
        }
        (401, _) => Failure::TokenRefused,
        (403, _) => Failure::Final(DriveError::PermissionDenied),
        (404, _) => Failure::Final(DriveError::ItemNotFound),
        (400, _) => Failure::Final(DriveError::RequestInvalid),
        _ => Failure::Final(DriveError::ResponseInvalid),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_token_reason_only_applies_to_file_continuations() {
        assert_eq!(
            classify(Source::ApiContinuation, 400, Some("invalidPageToken")),
            Failure::Final(DriveError::PageTokenRejected)
        );
        assert_eq!(
            classify(Source::Api, 400, Some("invalidPageToken")),
            Failure::Final(DriveError::RequestInvalid)
        );
        assert_eq!(
            classify(Source::ApiContinuation, 400, Some("invalid")),
            Failure::Final(DriveError::RequestInvalid)
        );
    }
}
