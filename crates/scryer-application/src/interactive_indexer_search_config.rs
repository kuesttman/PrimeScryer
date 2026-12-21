use std::env::{self, VarError};

pub const DEFAULT_INTERACTIVE_INDEXER_SEARCH_CONCURRENCY_LIMIT: usize = 24;
const SEARCH_CONCURRENCY_ENV: &str = "SCRYER_INTERACTIVE_INDEXER_SEARCH_CONCURRENCY_LIMIT";

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{SEARCH_CONCURRENCY_ENV}: expected an integer from 4 to 32")]
pub struct InteractiveIndexerSearchConcurrencyConfigError;

pub fn interactive_indexer_search_concurrency_from_env()
-> Result<usize, InteractiveIndexerSearchConcurrencyConfigError> {
    parse_search_concurrency(env::var(SEARCH_CONCURRENCY_ENV))
}

fn parse_search_concurrency(
    value: Result<String, VarError>,
) -> Result<usize, InteractiveIndexerSearchConcurrencyConfigError> {
    match value {
        Err(VarError::NotPresent) => Ok(DEFAULT_INTERACTIVE_INDEXER_SEARCH_CONCURRENCY_LIMIT),
        Ok(raw) => raw
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|limit| (4..=32).contains(limit))
            .ok_or(InteractiveIndexerSearchConcurrencyConfigError),
        Err(VarError::NotUnicode(_)) => Err(InteractiveIndexerSearchConcurrencyConfigError),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_concurrency_defaults_and_rejects_values_outside_the_range() {
        assert_eq!(parse_search_concurrency(Err(VarError::NotPresent)), Ok(24));
        assert_eq!(parse_search_concurrency(Ok(" 4 ".into())), Ok(4));
        assert_eq!(parse_search_concurrency(Ok("32".into())), Ok(32));
        for invalid in ["", "-1", "3", "33", "invalid"] {
            assert_eq!(
                parse_search_concurrency(Ok(invalid.into())),
                Err(InteractiveIndexerSearchConcurrencyConfigError)
            );
        }
    }
}
