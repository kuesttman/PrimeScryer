//! Single-account Telegram connection, read-only discovery and leaving chats.

mod caption;
pub mod reason;
pub mod suggest;

#[cfg(test)]
mod tests;

mod comparison;
pub mod comparison_reason;
pub use comparison::*;
mod discovery;
mod files;
mod history;
mod leave;
pub use files::*;
pub use leave::*;
mod ports;
pub mod refusal;
mod service;

pub use ports::*;
pub use service::TelegramService;

impl crate::AppUseCase {
    pub fn telegram(&self) -> crate::AppResult<&std::sync::Arc<TelegramService>> {
        self.services
            .telegram
            .as_ref()
            .ok_or_else(|| refusal::refused(refusal::UNAVAILABLE))
    }
}
