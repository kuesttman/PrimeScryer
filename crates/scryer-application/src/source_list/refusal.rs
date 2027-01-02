use crate::AppError;

/// The source left the list, or never was on it.
pub const NOT_FOUND: &str = "SOURCE_LIST_NOT_FOUND";
/// The name or the server of an external program cannot be stored.
pub const PROGRAM_INVALID: &str = "SOURCE_LIST_PROGRAM_INVALID";
/// The instance already keeps the most external programs it may.
pub const PROGRAM_LIMIT: &str = "SOURCE_LIST_PROGRAM_LIMIT";

pub const ALL: &[&str] = &[NOT_FOUND, PROGRAM_INVALID, PROGRAM_LIMIT];

pub fn not_found() -> AppError {
    AppError::not_found_reason(NOT_FOUND, "The source is no longer on the list")
}

pub fn program_invalid() -> AppError {
    AppError::validation_refused(
        PROGRAM_INVALID,
        "Use a name of up to 120 characters without an address",
    )
}

pub fn program_limit() -> AppError {
    AppError::validation_refused(PROGRAM_LIMIT, "Too many external programs")
}
