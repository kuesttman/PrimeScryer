//! What the duration check reads from the catalog, one page at a time.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

use super::duration::DurationFile;
use super::refusal;
use crate::{AppError, AppResult};

/// Longest cursor accepted from a client.
const CURSOR_MAX_LENGTH: usize = 16 * 1024;

/// Position of a title in the catalog's title order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationCursor {
    pub sort_key: String,
    pub tie_key: String,
    pub year: Option<i32>,
    pub title_id: String,
}

impl DurationCursor {
    /// The opaque form handed to clients.
    pub fn encode(&self) -> String {
        let facts = serde_json::json!([self.sort_key, self.tie_key, self.year, self.title_id]);
        URL_SAFE_NO_PAD.encode(facts.to_string())
    }

    pub fn decode(cursor: &str) -> AppResult<Self> {
        Some(cursor)
            .filter(|cursor| cursor.len() <= CURSOR_MAX_LENGTH)
            .and_then(|cursor| URL_SAFE_NO_PAD.decode(cursor).ok())
            .and_then(|bytes| {
                serde_json::from_slice::<(String, String, Option<i32>, String)>(&bytes).ok()
            })
            // PostgreSQL refuses NUL in text.
            .filter(|(sort_key, tie_key, _, title_id)| {
                ![sort_key, tie_key, title_id]
                    .iter()
                    .any(|key| key.contains('\0'))
            })
            .map(|(sort_key, tie_key, year, title_id)| Self {
                sort_key,
                tie_key,
                year,
                title_id,
            })
            .ok_or_else(|| {
                AppError::validation_refused(
                    refusal::DURATION_CURSOR_INVALID,
                    "the page cursor is not one this list issued",
                )
            })
    }
}

/// A movie with at least one live file outside the duration tolerance. The
/// rule may still accept it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationCandidate {
    pub cursor: DurationCursor,
    pub title_name: String,
    pub aliases: Vec<String>,
    pub runtime_minutes: i32,
}

/// One live file of a candidate title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurationTitleFile {
    pub title_id: String,
    pub file: DurationFile,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_reads_back_and_a_foreign_one_is_refused() {
        let cursor = |sort_key: &str| DurationCursor {
            sort_key: sort_key.into(),
            tie_key: "Film".into(),
            year: None,
            title_id: "t".into(),
        };
        let issued = cursor("film");
        assert_eq!(DurationCursor::decode(&issued.encode()).unwrap(), issued);
        for refused in [
            "not a cursor".to_string(),
            URL_SAFE_NO_PAD.encode("[1]"),
            cursor("fi\0lm").encode(),
            cursor(&"f".repeat(CURSOR_MAX_LENGTH)).encode(),
        ] {
            let error = DurationCursor::decode(&refused).unwrap_err();
            assert_eq!(
                error.validation_reason(),
                Some(refusal::DURATION_CURSOR_INVALID)
            );
        }
    }
}
