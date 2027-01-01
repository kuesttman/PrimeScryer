//! Public refusals. Never interpolate an RPC error or a peer name.

/// Telegram application credentials are invalid.
pub const INVALID_CREDENTIALS: &str = "TELEGRAM_INVALID_CREDENTIALS";
/// The session is invalid or no longer authorized.
pub const INVALID_SESSION: &str = "TELEGRAM_INVALID_SESSION";
/// The operation is unavailable in this login state.
pub const INVALID_STATE: &str = "TELEGRAM_INVALID_STATE";
/// The phone number is invalid.
pub const INVALID_PHONE: &str = "TELEGRAM_INVALID_PHONE";
/// The verification code is invalid.
pub const INVALID_CODE: &str = "TELEGRAM_INVALID_CODE";
/// The verification code has expired.
pub const CODE_EXPIRED: &str = "TELEGRAM_CODE_EXPIRED";
/// The QR login token has expired.
pub const QR_EXPIRED: &str = "TELEGRAM_QR_EXPIRED";
/// Two-step verification is required.
pub const PASSWORD_REQUIRED: &str = "TELEGRAM_PASSWORD_REQUIRED";
/// The password is invalid.
pub const INVALID_PASSWORD: &str = "TELEGRAM_INVALID_PASSWORD";
/// This login requires an unsupported verification method.
pub const UNSUPPORTED_LOGIN: &str = "TELEGRAM_UNSUPPORTED_LOGIN";
/// Telegram requires another data center.
pub const MIGRATE: &str = "TELEGRAM_MIGRATE";
/// Telegram requires a delay before retrying.
pub const FLOOD_WAIT: &str = "TELEGRAM_FLOOD_WAIT";
/// Telegram refused additional connections.
pub const CONNECTION_LIMIT: &str = "TELEGRAM_CONNECTION_LIMIT";
/// Telegram logout could not be confirmed. Retry logout or explicitly forget the session.
pub const LOGOUT_UNCONFIRMED: &str = "TELEGRAM_LOGOUT_UNCONFIRMED";
/// The operation was cancelled.
pub const CANCELLED: &str = "TELEGRAM_CANCELLED";
/// The Telegram call timed out.
pub const TIMEOUT: &str = "TELEGRAM_TIMEOUT";
/// Telegram could not be reached.
pub const UNAVAILABLE: &str = "TELEGRAM_UNAVAILABLE";
/// Telegram returned an unexpected response.
pub const INVALID_RESPONSE: &str = "TELEGRAM_INVALID_RESPONSE";
/// Telegram declined the request.
pub const REJECTED: &str = "TELEGRAM_REJECTED";
/// Another Telegram operation is in progress.
pub const BUSY: &str = "TELEGRAM_BUSY";
/// Telegram reported more dialogs than the client could traverse.
pub const TRUNCATED: &str = "TELEGRAM_TRUNCATED";
/// The ten minute Telegram login window has expired.
pub const LOGIN_EXPIRED: &str = "TELEGRAM_LOGIN_EXPIRED";
/// The encryption key is unavailable.
pub const KEY_UNAVAILABLE: &str = "TELEGRAM_KEY_UNAVAILABLE";
/// The Telegram credential could not be opened.
pub const SECRET_UNREADABLE: &str = "TELEGRAM_SECRET_UNREADABLE";
/// The Telegram inventory cannot exceed 10000 channels and groups.
pub const CHANNEL_LIMIT: &str = "TELEGRAM_CHANNEL_LIMIT";
/// Check the channel, destination and page parameters.
pub const INVALID_REQUEST: &str = "TELEGRAM_INVALID_REQUEST";
/// Configure the Telegram API credentials first.
pub const NOT_CONFIGURED: &str = "TELEGRAM_NOT_CONFIGURED";
/// The Telegram changes could not be saved.
pub const STORE: &str = "TELEGRAM_STORE";

/// The session cannot read this dialog.
pub const CHANNEL_INACCESSIBLE: &str = "TELEGRAM_CHANNEL_INACCESSIBLE";
/// Monitoring was disabled by the operator.
pub const CHANNEL_DISABLED: &str = "TELEGRAM_CHANNEL_DISABLED";
/// The dialog no longer appears in this account.
pub const CHANNEL_ABSENT: &str = "TELEGRAM_CHANNEL_ABSENT";
/// The dialog has counted files, but neither history nor search returned any.
pub const HISTORY_WITHHELD: &str = "TELEGRAM_HISTORY_WITHHELD";
/// The automatic read in progress already includes this dialog.
pub const HISTORY_IN_PROGRESS: &str = "TELEGRAM_HISTORY_IN_PROGRESS";

pub const ALL: &[&str] = &[
    CHANNEL_INACCESSIBLE,
    CHANNEL_DISABLED,
    CHANNEL_ABSENT,
    HISTORY_WITHHELD,
    HISTORY_IN_PROGRESS,
    INVALID_CREDENTIALS,
    INVALID_SESSION,
    INVALID_STATE,
    INVALID_PHONE,
    INVALID_CODE,
    CODE_EXPIRED,
    QR_EXPIRED,
    PASSWORD_REQUIRED,
    INVALID_PASSWORD,
    UNSUPPORTED_LOGIN,
    MIGRATE,
    FLOOD_WAIT,
    CONNECTION_LIMIT,
    LOGOUT_UNCONFIRMED,
    CANCELLED,
    TIMEOUT,
    UNAVAILABLE,
    INVALID_RESPONSE,
    REJECTED,
    BUSY,
    LOGIN_EXPIRED,
    KEY_UNAVAILABLE,
    SECRET_UNREADABLE,
    CHANNEL_LIMIT,
    TRUNCATED,
    INVALID_REQUEST,
    NOT_CONFIGURED,
    STORE,
];

pub fn refused(code: &'static str) -> crate::AppError {
    let message = match code {
        INVALID_CREDENTIALS => "Telegram application credentials are invalid.",
        INVALID_SESSION => "The session is invalid or no longer authorized.",
        INVALID_STATE => "The operation is unavailable in this login state.",
        INVALID_PHONE => "The phone number is invalid.",
        INVALID_CODE => "The verification code is invalid.",
        CODE_EXPIRED => "The verification code has expired.",
        QR_EXPIRED => "The QR login token has expired.",
        PASSWORD_REQUIRED => "Two-step verification is required.",
        INVALID_PASSWORD => "The password is invalid.",
        UNSUPPORTED_LOGIN => "This login requires an unsupported verification method.",
        MIGRATE => "Telegram requires another data center.",
        FLOOD_WAIT => "Telegram requires a delay before retrying.",
        CONNECTION_LIMIT => "Telegram refused additional connections.",
        LOGOUT_UNCONFIRMED => {
            "Telegram logout could not be confirmed. Retry logout or explicitly forget the session."
        }
        CANCELLED => "The operation was cancelled.",
        TIMEOUT => "The Telegram call timed out.",
        UNAVAILABLE => "Telegram could not be reached.",
        INVALID_RESPONSE => "Telegram returned an unexpected response.",
        REJECTED => "Telegram declined the request.",
        BUSY => "Another Telegram operation is in progress.",
        LOGIN_EXPIRED => "The ten minute Telegram login window has expired.",
        KEY_UNAVAILABLE => "The encryption key is unavailable.",
        SECRET_UNREADABLE => "The Telegram credential could not be opened.",
        TRUNCATED => "The Telegram dialog list was incomplete. Unseen channels were preserved.",
        CHANNEL_LIMIT => "The Telegram inventory cannot exceed 10000 channels and groups.",
        INVALID_REQUEST => "Check the channel, destination and page parameters.",
        NOT_CONFIGURED => "Configure the Telegram API credentials first.",
        CHANNEL_INACCESSIBLE => "Telegram denied access to this dialog.",
        CHANNEL_DISABLED => "Monitoring is disabled for this dialog.",
        CHANNEL_ABSENT => "This dialog is no longer available.",
        HISTORY_WITHHELD => "Telegram counts files in this dialog but returned none of them.",
        HISTORY_IN_PROGRESS => "The read in progress already includes this dialog.",
        STORE => "The Telegram changes could not be saved.",
        _ => "Telegram is unavailable.",
    };
    crate::AppError::validation_refused(code, message)
}

#[test]
fn codes_are_distinct_and_area_prefixed() {
    let mut seen = std::collections::HashSet::new();
    for &code in ALL {
        assert!(seen.insert(code), "{code}");
        assert!(code.starts_with("TELEGRAM_"));
        assert!(code.split('_').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        }));
    }
}
