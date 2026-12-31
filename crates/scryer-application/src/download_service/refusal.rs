use crate::AppError;

/// Supply a valid name and an HTTP or HTTPS base URL.
pub const SETTINGS: &str = "DOWNLOAD_SERVICE_SETTINGS";
/// Supply an access key for this address.
pub const KEY: &str = "DOWNLOAD_SERVICE_KEY";
/// The stored access key is unavailable.
pub const VAULT: &str = "DOWNLOAD_SERVICE_VAULT";
/// The connection is disabled.
pub const DISABLED: &str = "DOWNLOAD_SERVICE_DISABLED";
/// Configure a connection first.
pub const MISSING: &str = "DOWNLOAD_SERVICE_MISSING";
/// The connection changed. Reload it and try again.
pub const CONFLICT: &str = "DOWNLOAD_SERVICE_CONFLICT";
/// Check the page size, cursor and minimum log level.
pub const PARAMETERS: &str = "DOWNLOAD_SERVICE_PARAMETERS";
/// The download service timed out.
pub const TIMEOUT: &str = "DOWNLOAD_SERVICE_TIMEOUT";
/// Could not reach the download service.
pub const UNREACHABLE: &str = "DOWNLOAD_SERVICE_UNREACHABLE";
/// The download service returned a redirect.
pub const REDIRECT: &str = "DOWNLOAD_SERVICE_REDIRECT";
/// The response exceeds four MiB.
pub const TOO_LARGE: &str = "DOWNLOAD_SERVICE_TOO_LARGE";
/// The response does not match the service contract.
pub const CONTRACT: &str = "DOWNLOAD_SERVICE_CONTRACT";
/// The download service refused this request.
pub const REMOTE: &str = "DOWNLOAD_SERVICE_REMOTE";
/// All four calls are in use.
pub const BUSY: &str = "DOWNLOAD_SERVICE_BUSY";

pub const ALL: &[&str] = &[
    SETTINGS,
    KEY,
    VAULT,
    DISABLED,
    MISSING,
    CONFLICT,
    PARAMETERS,
    TIMEOUT,
    UNREACHABLE,
    REDIRECT,
    TOO_LARGE,
    CONTRACT,
    REMOTE,
    BUSY,
];

pub fn refused(code: &'static str) -> AppError {
    let message = match code {
        SETTINGS => "Supply a valid name and an HTTP or HTTPS base URL.",
        KEY => "Supply an access key for this address.",
        VAULT => "The stored access key is unavailable.",
        DISABLED => "The connection is disabled.",
        MISSING => "Configure a connection first.",
        CONFLICT => "The connection changed. Reload it and try again.",
        PARAMETERS => "Check the page size, cursor and minimum log level.",
        TIMEOUT => "The download service timed out.",
        UNREACHABLE => "Could not reach the download service.",
        REDIRECT => "The download service returned a redirect.",
        TOO_LARGE => "The response exceeds four MiB.",
        CONTRACT => "The response does not match the service contract.",
        REMOTE => "The download service refused this request.",
        BUSY => "All four calls are in use.",
        _ => "Download service unavailable.",
    };
    AppError::validation_refused(code, message)
}

#[test]
fn reasons_are_unique_and_scoped() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(seen.insert(code));
        assert!(code.starts_with("DOWNLOAD_SERVICE_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
}
