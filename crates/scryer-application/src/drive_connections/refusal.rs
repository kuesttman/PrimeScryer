//! Stable names for the conditions a Google Drive connection request is
//! refused or a test reports. A released code is API: reword the sentence
//! freely, never rename or reuse a code.
//!
//! The first block repeats the codes of the `scryer-google-drive` client, which
//! reach clients unchanged; a test of the gateway keeps them in step.

/// The service account key file cannot be used.
pub const CREDENTIAL_INVALID: &str = "DRIVE_CREDENTIAL_INVALID";
/// Google did not accept the service account.
pub const AUTH_FAILED: &str = "DRIVE_AUTH_FAILED";
/// The account may not do this.
pub const PERMISSION_DENIED: &str = "DRIVE_PERMISSION_DENIED";
/// The item does not exist or the account cannot see it.
pub const ITEM_NOT_FOUND: &str = "DRIVE_ITEM_NOT_FOUND";
/// The request is not acceptable to Drive.
pub const REQUEST_INVALID: &str = "DRIVE_REQUEST_INVALID";
/// A Drive file listing continuation was rejected.
pub const PAGE_TOKEN_REJECTED: &str = "DRIVE_PAGE_TOKEN_REJECTED";
/// The short-term quota stayed exhausted.
pub const RATE_LIMITED: &str = "DRIVE_RATE_LIMITED";
/// The daily quota is exhausted.
pub const DAILY_LIMIT_EXCEEDED: &str = "DRIVE_DAILY_LIMIT_EXCEEDED";
/// Google Drive could not be reached.
pub const UNAVAILABLE: &str = "DRIVE_UNAVAILABLE";
/// Google Drive sent an unexpected answer.
pub const RESPONSE_INVALID: &str = "DRIVE_RESPONSE_INVALID";
/// A listing could not be read whole.
pub const LISTING_INCOMPLETE: &str = "DRIVE_LISTING_INCOMPLETE";
/// A part of a path does not exist.
pub const SOURCE_NOT_FOUND: &str = "DRIVE_SOURCE_NOT_FOUND";
/// Two items share a name in one folder.
pub const NAME_AMBIGUOUS: &str = "DRIVE_NAME_AMBIGUOUS";
/// A part of a path is a shortcut.
pub const SHORTCUT_NOT_FOLLOWED: &str = "DRIVE_SHORTCUT_NOT_FOLLOWED";
/// The chosen root is not a folder.
pub const ROOT_NOT_FOLDER: &str = "DRIVE_ROOT_NOT_FOLDER";
/// The account can delete permanently.
pub const ACCOUNT_CAN_DELETE: &str = "DRIVE_ACCOUNT_CAN_DELETE";
/// The shared drive details could not be read.
pub const DETAILS_UNAVAILABLE: &str = "DRIVE_DETAILS_UNAVAILABLE";
/// The account sees a folder but may not list it.
pub const FOLDER_NOT_LISTABLE: &str = "DRIVE_FOLDER_NOT_LISTABLE";

/// No such stored account.
pub const ACCOUNT_NOT_FOUND: &str = "DRIVE_ACCOUNT_NOT_FOUND";
/// The same key of the same account is already stored.
pub const ACCOUNT_DUPLICATE: &str = "DRIVE_ACCOUNT_DUPLICATE";
/// The instance already keeps the most accounts it may.
pub const ACCOUNT_LIMIT_REACHED: &str = "DRIVE_ACCOUNT_LIMIT_REACHED";
/// More files were sent at once than allowed.
pub const UPLOAD_TOO_MANY_FILES: &str = "DRIVE_UPLOAD_TOO_MANY_FILES";
/// A key file is larger than any real one.
pub const KEY_FILE_TOO_LARGE: &str = "DRIVE_KEY_FILE_TOO_LARGE";
/// The replacement key belongs to another account.
pub const KEY_ACCOUNT_MISMATCH: &str = "DRIVE_KEY_ACCOUNT_MISMATCH";
/// No encryption key is available to store a credential.
pub const ENCRYPTION_KEY_UNAVAILABLE: &str = "DRIVE_ENCRYPTION_KEY_UNAVAILABLE";
/// The stored credential does not open with the instance key.
pub const SECRET_UNREADABLE: &str = "DRIVE_SECRET_UNREADABLE";
/// No account is marked as the one to use.
pub const NO_PRIMARY_ACCOUNT: &str = "DRIVE_NO_PRIMARY_ACCOUNT";
/// The folder is not in the chosen shared drive.
pub const ROOT_NOT_IN_DRIVE: &str = "DRIVE_ROOT_NOT_IN_DRIVE";
/// The instance already has the most roots it may keep.
pub const ROOT_LIMIT_REACHED: &str = "DRIVE_ROOT_LIMIT_REACHED";
/// The main account cannot be removed while folders are chosen.
pub const ACCOUNT_IN_USE: &str = "DRIVE_ACCOUNT_IN_USE";
/// The new credential cannot open every chosen folder.
pub const ROOT_NOT_ACCESSIBLE: &str = "DRIVE_ROOT_NOT_ACCESSIBLE";
/// The connections changed while this request was being checked.
pub const CREDENTIAL_CHANGED: &str = "DRIVE_CREDENTIAL_CHANGED";

/// The approval revision is no longer current.
pub const WRITE_REVISION_CONFLICT: &str = "DRIVE_WRITE_REVISION_CONFLICT";
/// The current credential has no approval to write.
pub const WRITE_DISABLED: &str = "DRIVE_WRITE_DISABLED";

/// The OAuth client could not be used.
pub const OAUTH_CLIENT_INVALID: &str = "DRIVE_OAUTH_CLIENT_INVALID";
/// The selected connection is a service account.
pub const OAUTH_ACCOUNT_KIND: &str = "DRIVE_OAUTH_ACCOUNT_KIND";
/// A reconnection was authorized by a different Google account.
pub const OAUTH_ACCOUNT_CHANGED: &str = "DRIVE_OAUTH_ACCOUNT_CHANGED";
/// The return does not match a live authorization.
pub const OAUTH_STATE_INVALID: &str = "DRIVE_OAUTH_STATE_INVALID";
/// Google did not grant exactly the requested Drive scope.
pub const OAUTH_SCOPE_MISMATCH: &str = "DRIVE_OAUTH_SCOPE_MISMATCH";
/// Google did not accept the authorization or return a refresh token.
pub const OAUTH_EXCHANGE_FAILED: &str = "DRIVE_OAUTH_EXCHANGE_FAILED";
/// Google refused the refresh token.
pub const OAUTH_REVOKED: &str = "DRIVE_OAUTH_REVOKED";
/// There are too many authorizations in progress.
pub const OAUTH_LIMIT_REACHED: &str = "DRIVE_OAUTH_LIMIT_REACHED";

/// Every code and its English sentence, the fallback for a client that does
/// not know the code.
pub const ALL: &[(&str, &str)] = &[
    (
        CREDENTIAL_INVALID,
        "the service account key file cannot be used",
    ),
    (AUTH_FAILED, "Google did not accept the service account"),
    (
        WRITE_REVISION_CONFLICT,
        "Drive write access changed. Refresh the account and try again.",
    ),
    (
        WRITE_DISABLED,
        "Writing is disabled for this Drive credential.",
    ),
    (OAUTH_CLIENT_INVALID, "The OAuth client could not be used."),
    (
        OAUTH_ACCOUNT_KIND,
        "Only Google user accounts can reconnect using OAuth.",
    ),
    (
        OAUTH_ACCOUNT_CHANGED,
        "Sign in with the previously connected Google account to reconnect.",
    ),
    (
        OAUTH_STATE_INVALID,
        "The return does not match a live authorization.",
    ),
    (
        OAUTH_SCOPE_MISMATCH,
        "Google did not grant exactly the requested Drive scope.",
    ),
    (
        OAUTH_EXCHANGE_FAILED,
        "Google did not accept the authorization or return a refresh token.",
    ),
    (OAUTH_REVOKED, "Google refused the refresh token."),
    (
        OAUTH_LIMIT_REACHED,
        "There are too many authorizations in progress.",
    ),
    (
        PERMISSION_DENIED,
        "the account is not allowed to do this in Drive",
    ),
    (
        ITEM_NOT_FOUND,
        "the Drive item does not exist or is not visible to the account",
    ),
    (REQUEST_INVALID, "the Drive request is not valid"),
    (
        PAGE_TOKEN_REJECTED,
        "Google rejected the file listing continuation",
    ),
    (
        RATE_LIMITED,
        "Google Drive is limiting requests; try again later",
    ),
    (
        DAILY_LIMIT_EXCEEDED,
        "the daily Google Drive quota is exhausted",
    ),
    (UNAVAILABLE, "Google Drive could not be reached"),
    (RESPONSE_INVALID, "Google Drive sent an unexpected answer"),
    (
        LISTING_INCOMPLETE,
        "the Drive listing could not be read whole",
    ),
    (
        SOURCE_NOT_FOUND,
        "a part of the path was not found in Drive",
    ),
    (NAME_AMBIGUOUS, "more than one Drive item has that name"),
    (
        SHORTCUT_NOT_FOLLOWED,
        "the path goes through a Drive shortcut",
    ),
    (ROOT_NOT_FOLDER, "the chosen root is not a folder"),
    (
        ACCOUNT_CAN_DELETE,
        "the account can delete files permanently",
    ),
    (
        DETAILS_UNAVAILABLE,
        "the shared drive details could not be read",
    ),
    (FOLDER_NOT_LISTABLE, "the account may not list this folder"),
    (ACCOUNT_NOT_FOUND, "the Drive account does not exist"),
    (ACCOUNT_DUPLICATE, "this key is already connected"),
    (ACCOUNT_LIMIT_REACHED, "no more Drive accounts can be added"),
    (
        UPLOAD_TOO_MANY_FILES,
        "too many key files were sent at once",
    ),
    (KEY_FILE_TOO_LARGE, "the key file is too large"),
    (
        KEY_ACCOUNT_MISMATCH,
        "the new key belongs to another account",
    ),
    (
        ENCRYPTION_KEY_UNAVAILABLE,
        "no encryption key is available to store the credential",
    ),
    (
        SECRET_UNREADABLE,
        "the stored credential cannot be read with this key",
    ),
    (
        NO_PRIMARY_ACCOUNT,
        "no Drive account is set as the main one",
    ),
    (ROOT_NOT_IN_DRIVE, "the folder is not in that shared drive"),
    (ROOT_LIMIT_REACHED, "no more shared drives can be added"),
    (
        ACCOUNT_IN_USE,
        "the main account is in use; choose another or remove the folders first",
    ),
    (
        ROOT_NOT_ACCESSIBLE,
        "the account cannot open every chosen folder",
    ),
    (
        CREDENTIAL_CHANGED,
        "the Drive connections changed meanwhile; try again",
    ),
];

/// The sentence of a code.
pub fn describe(code: &str) -> &'static str {
    ALL.iter()
        .find(|(known, _)| *known == code)
        .map_or("the Google Drive request was refused", |(_, sentence)| {
            sentence
        })
}

/// A refusal as the error clients receive.
pub fn refused(code: &'static str) -> crate::AppError {
    if code == ACCOUNT_NOT_FOUND {
        crate::AppError::not_found_reason(code, describe(code))
    } else {
        crate::AppError::validation_refused(code, describe(code))
    }
}
