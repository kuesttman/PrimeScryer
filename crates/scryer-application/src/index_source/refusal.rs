//! Reason codes of the index sites. The second group is also stored as the
//! result of the last read.
use crate::AppError;

/// Supply a name of 1 to 120 characters.
pub const NAME: &str = "INDEX_SOURCE_NAME";
/// Supply a plain HTTP or HTTPS address, without credentials or a query.
pub const ADDRESS: &str = "INDEX_SOURCE_ADDRESS";
/// The password is empty, too long or holds control characters.
pub const PASSWORD_INVALID: &str = "INDEX_SOURCE_PASSWORD_INVALID";
/// The saved password belongs to the previous address.
pub const PASSWORD_REENTER: &str = "INDEX_SOURCE_PASSWORD_REENTER";
/// Passwords cannot be sealed or opened on this server.
pub const VAULT: &str = "INDEX_SOURCE_VAULT";
/// Another site already uses this name or address.
pub const DUPLICATE: &str = "INDEX_SOURCE_DUPLICATE";
/// The list is full.
pub const LIMIT: &str = "INDEX_SOURCE_LIMIT";
/// The site is no longer registered.
pub const MISSING: &str = "INDEX_SOURCE_MISSING";
/// The site changed meanwhile.
pub const CONFLICT: &str = "INDEX_SOURCE_CONFLICT";
/// Other tests are running.
pub const BUSY: &str = "INDEX_SOURCE_BUSY";

/// The first page of the folder was read.
pub const READ: &str = "INDEX_SOURCE_READ";
/// The address leads to a private or local network.
pub const PRIVATE_ADDRESS: &str = "INDEX_SOURCE_PRIVATE_ADDRESS";
/// The site could not be reached.
pub const UNREACHABLE: &str = "INDEX_SOURCE_UNREACHABLE";
/// The site took too long.
pub const TIMEOUT: &str = "INDEX_SOURCE_TIMEOUT";
/// The site sends the reader to another address.
pub const REDIRECT: &str = "INDEX_SOURCE_REDIRECT";
/// The robots.txt of the site excludes this folder.
pub const ROBOTS: &str = "INDEX_SOURCE_ROBOTS";
/// The site asks for a human check.
pub const CHALLENGE: &str = "INDEX_SOURCE_CHALLENGE";
/// The site asks for a sign-in.
pub const LOGIN: &str = "INDEX_SOURCE_LOGIN";
/// The folder password is missing or wrong.
pub const PASSWORD: &str = "INDEX_SOURCE_PASSWORD";
/// The folder does not exist.
pub const NOT_FOUND: &str = "INDEX_SOURCE_NOT_FOUND";
/// The site is limiting requests.
pub const RATE_LIMITED: &str = "INDEX_SOURCE_RATE_LIMITED";
/// The site answered with an error.
pub const SITE_ERROR: &str = "INDEX_SOURCE_SITE_ERROR";
/// The answer is larger than four MiB.
pub const TOO_LARGE: &str = "INDEX_SOURCE_TOO_LARGE";
/// The page is not a known index format.
pub const FORMAT: &str = "INDEX_SOURCE_FORMAT";

pub const ALL: &[&str] = &[
    NAME,
    ADDRESS,
    PASSWORD_INVALID,
    PASSWORD_REENTER,
    VAULT,
    DUPLICATE,
    LIMIT,
    MISSING,
    CONFLICT,
    BUSY,
    READ,
    PRIVATE_ADDRESS,
    UNREACHABLE,
    TIMEOUT,
    REDIRECT,
    ROBOTS,
    CHALLENGE,
    LOGIN,
    PASSWORD,
    NOT_FOUND,
    RATE_LIMITED,
    SITE_ERROR,
    TOO_LARGE,
    FORMAT,
];

pub fn refused(code: &'static str) -> AppError {
    let message = match code {
        NAME => "Supply a name of 1 to 120 characters.",
        ADDRESS => "Supply an HTTP or HTTPS address without credentials or a query.",
        PASSWORD_INVALID => "The password is empty, too long or has invalid characters.",
        PASSWORD_REENTER => "Enter the password again for the new address, or remove it.",
        VAULT => "The password cannot be stored or read on this server.",
        DUPLICATE => "Another site already uses this name or address.",
        LIMIT => "The list of index sites is full.",
        MISSING => "This index site is no longer registered.",
        CONFLICT => "The index site changed. Reload it and try again.",
        BUSY => "Other tests are running. Try again shortly.",
        _ => "Index site unavailable.",
    };
    AppError::validation_refused(code, message)
}

#[test]
fn reasons_are_unique_and_scoped() {
    let mut seen = std::collections::HashSet::new();
    for code in ALL {
        assert!(seen.insert(code));
        assert!(code.starts_with("INDEX_SOURCE_"));
        assert!(code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_'));
    }
}
