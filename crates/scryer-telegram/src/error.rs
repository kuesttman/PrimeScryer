use grammers_mtsender::InvocationError;

pub mod codes {
    /// Telegram application credentials are invalid.
    pub const TELEGRAM_INVALID_CREDENTIALS: &str = "TELEGRAM_INVALID_CREDENTIALS";
    /// The session is invalid or no longer authorized.
    pub const TELEGRAM_INVALID_SESSION: &str = "TELEGRAM_INVALID_SESSION";
    /// The operation is unavailable in this login state.
    pub const TELEGRAM_INVALID_STATE: &str = "TELEGRAM_INVALID_STATE";
    /// The phone number is invalid.
    pub const TELEGRAM_INVALID_PHONE: &str = "TELEGRAM_INVALID_PHONE";
    /// The verification code is invalid.
    pub const TELEGRAM_INVALID_CODE: &str = "TELEGRAM_INVALID_CODE";
    /// The verification code has expired.
    pub const TELEGRAM_CODE_EXPIRED: &str = "TELEGRAM_CODE_EXPIRED";
    /// The QR login token has expired.
    pub const TELEGRAM_QR_EXPIRED: &str = "TELEGRAM_QR_EXPIRED";
    /// Two-step verification is required.
    pub const TELEGRAM_PASSWORD_REQUIRED: &str = "TELEGRAM_PASSWORD_REQUIRED";
    /// The password is invalid.
    pub const TELEGRAM_INVALID_PASSWORD: &str = "TELEGRAM_INVALID_PASSWORD";
    /// This login requires an unsupported verification method.
    pub const TELEGRAM_UNSUPPORTED_LOGIN: &str = "TELEGRAM_UNSUPPORTED_LOGIN";
    /// Telegram requires another data center.
    pub const TELEGRAM_MIGRATE: &str = "TELEGRAM_MIGRATE";
    /// Telegram requires a delay before retrying.
    pub const TELEGRAM_FLOOD_WAIT: &str = "TELEGRAM_FLOOD_WAIT";
    /// Telegram refused additional transport connections.
    pub const TELEGRAM_CONNECTION_LIMIT: &str = "TELEGRAM_CONNECTION_LIMIT";
    /// A pending login was discarded without confirmed remote revocation.
    pub const TELEGRAM_LOGOUT_UNCONFIRMED: &str = "TELEGRAM_LOGOUT_UNCONFIRMED";
    /// The operation was cancelled.
    pub const TELEGRAM_CANCELLED: &str = "TELEGRAM_CANCELLED";
    /// The Telegram call timed out.
    pub const TELEGRAM_TIMEOUT: &str = "TELEGRAM_TIMEOUT";
    /// Telegram could not be reached.
    pub const TELEGRAM_UNAVAILABLE: &str = "TELEGRAM_UNAVAILABLE";
    /// Telegram returned an unexpected response.
    pub const TELEGRAM_INVALID_RESPONSE: &str = "TELEGRAM_INVALID_RESPONSE";
    /// The session has no access to this channel.
    pub const TELEGRAM_CHANNEL_INACCESSIBLE: &str = "TELEGRAM_CHANNEL_INACCESSIBLE";
    /// This account created the chat and cannot simply leave it.
    pub const TELEGRAM_CHANNEL_OWNED: &str = "TELEGRAM_CHANNEL_OWNED";
    /// This account is not in the chat.
    pub const TELEGRAM_CHANNEL_ABSENT: &str = "TELEGRAM_CHANNEL_ABSENT";
    /// Telegram declined the request.
    pub const TELEGRAM_REJECTED: &str = "TELEGRAM_REJECTED";

    pub const ALL: &[&str] = &[
        TELEGRAM_INVALID_CREDENTIALS,
        TELEGRAM_INVALID_SESSION,
        TELEGRAM_INVALID_STATE,
        TELEGRAM_INVALID_PHONE,
        TELEGRAM_INVALID_CODE,
        TELEGRAM_CODE_EXPIRED,
        TELEGRAM_QR_EXPIRED,
        TELEGRAM_PASSWORD_REQUIRED,
        TELEGRAM_INVALID_PASSWORD,
        TELEGRAM_UNSUPPORTED_LOGIN,
        TELEGRAM_MIGRATE,
        TELEGRAM_FLOOD_WAIT,
        TELEGRAM_CONNECTION_LIMIT,
        TELEGRAM_LOGOUT_UNCONFIRMED,
        TELEGRAM_CANCELLED,
        TELEGRAM_TIMEOUT,
        TELEGRAM_UNAVAILABLE,
        TELEGRAM_INVALID_RESPONSE,
        TELEGRAM_CHANNEL_INACCESSIBLE,
        TELEGRAM_CHANNEL_OWNED,
        TELEGRAM_CHANNEL_ABSENT,
        TELEGRAM_REJECTED,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Telegram application credentials are invalid")]
    InvalidCredentials,
    #[error("The session is invalid or no longer authorized")]
    InvalidSession,
    #[error("The operation is unavailable in this login state")]
    InvalidState,
    #[error("The phone number is invalid")]
    InvalidPhone,
    #[error("The verification code is invalid")]
    InvalidCode,
    #[error("The verification code has expired")]
    CodeExpired,
    #[error("The QR login token has expired")]
    QrExpired,
    #[error("Two-step verification is required")]
    PasswordRequired,
    #[error("The password is invalid")]
    InvalidPassword,
    #[error("This login requires an unsupported verification method")]
    UnsupportedLogin,
    #[error("Telegram requires another data center")]
    Migrate { dc_id: i32 },
    #[error("Telegram requires a delay before retrying")]
    FloodWait { seconds: u32 },
    #[error("Telegram refused additional connections")]
    ConnectionLimit,
    #[error("The login was cancelled locally but Telegram logout could not be confirmed")]
    LogoutUnconfirmed,
    #[error("The operation was cancelled")]
    Cancelled,
    #[error("The Telegram call timed out")]
    Timeout,
    #[error("Telegram could not be reached")]
    Unavailable,
    #[error("Telegram returned an unexpected response")]
    InvalidResponse,
    #[error("Channel access was denied")]
    ChannelInaccessible,
    #[error("This account created the chat")]
    ChannelOwned,
    #[error("This account is not in the chat")]
    NotMember,
    #[error("Telegram declined the request")]
    Rejected,
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidCredentials => codes::TELEGRAM_INVALID_CREDENTIALS,
            Self::InvalidSession => codes::TELEGRAM_INVALID_SESSION,
            Self::InvalidState => codes::TELEGRAM_INVALID_STATE,
            Self::InvalidPhone => codes::TELEGRAM_INVALID_PHONE,
            Self::InvalidCode => codes::TELEGRAM_INVALID_CODE,
            Self::CodeExpired => codes::TELEGRAM_CODE_EXPIRED,
            Self::QrExpired => codes::TELEGRAM_QR_EXPIRED,
            Self::PasswordRequired => codes::TELEGRAM_PASSWORD_REQUIRED,
            Self::InvalidPassword => codes::TELEGRAM_INVALID_PASSWORD,
            Self::UnsupportedLogin => codes::TELEGRAM_UNSUPPORTED_LOGIN,
            Self::Migrate { .. } => codes::TELEGRAM_MIGRATE,
            Self::FloodWait { .. } => codes::TELEGRAM_FLOOD_WAIT,
            Self::ConnectionLimit => codes::TELEGRAM_CONNECTION_LIMIT,
            Self::LogoutUnconfirmed => codes::TELEGRAM_LOGOUT_UNCONFIRMED,
            Self::Cancelled => codes::TELEGRAM_CANCELLED,
            Self::Timeout => codes::TELEGRAM_TIMEOUT,
            Self::Unavailable => codes::TELEGRAM_UNAVAILABLE,
            Self::InvalidResponse => codes::TELEGRAM_INVALID_RESPONSE,
            Self::ChannelInaccessible => codes::TELEGRAM_CHANNEL_INACCESSIBLE,
            Self::ChannelOwned => codes::TELEGRAM_CHANNEL_OWNED,
            Self::NotMember => codes::TELEGRAM_CHANNEL_ABSENT,
            Self::Rejected => codes::TELEGRAM_REJECTED,
        }
    }
}

impl From<InvocationError> for Error {
    fn from(error: InvocationError) -> Self {
        let rpc = match error {
            InvocationError::Rpc(rpc) => rpc,
            InvocationError::Transport(grammers_mtproto::transport::Error::BadStatus {
                status: 429,
            }) => {
                return Self::ConnectionLimit;
            }
            _ => return Self::Unavailable,
        };
        // Only the normalized RPC identifier and numeric parameter cross this boundary.
        match rpc.name.as_str() {
            "FLOOD_WAIT" | "FLOOD_PREMIUM_WAIT" | "FLOOD_TEST_PHONE_WAIT" => match rpc.value {
                Some(seconds) => Self::FloodWait { seconds },
                None => Self::InvalidResponse,
            },
            "PHONE_MIGRATE" | "NETWORK_MIGRATE" | "USER_MIGRATE" => match rpc.value {
                Some(dc @ 1..=5) => Self::Migrate { dc_id: dc as i32 },
                _ => Self::InvalidResponse,
            },
            "SESSION_PASSWORD_NEEDED" => Self::PasswordRequired,
            "PASSWORD_HASH_INVALID" => Self::InvalidPassword,
            "PHONE_NUMBER_INVALID" => Self::InvalidPhone,
            "PHONE_CODE_INVALID" | "PHONE_CODE_EMPTY" => Self::InvalidCode,
            "PHONE_CODE_EXPIRED" | "PHONE_CODE_HASH_EMPTY" => Self::CodeExpired,
            "AUTH_TOKEN_EXPIRED" | "AUTH_TOKEN_INVALID" => Self::QrExpired,
            "API_ID_INVALID" | "API_ID_PUBLISHED_FLOOD" => Self::InvalidCredentials,
            "SESSION_REVOKED"
            | "SESSION_EXPIRED"
            | "AUTH_KEY_UNREGISTERED"
            | "AUTH_KEY_DUPLICATED" => Self::InvalidSession,
            "CHANNEL_PRIVATE"
            | "CHANNEL_INVALID"
            | "PEER_ID_INVALID"
            | "CHAT_FORBIDDEN"
            | "USER_BANNED_IN_CHANNEL" => Self::ChannelInaccessible,
            "USER_CREATOR" => Self::ChannelOwned,
            "USER_NOT_PARTICIPANT" => Self::NotMember,
            _ => Self::Rejected,
        }
    }
}
