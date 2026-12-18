//! PrimeScryer: the instants of the fork's tables, rewritten on restore into
//! the one form both engines store (domain model, section 3).
//!
//! PostgreSQL exports a `timestamptz` as RFC 3339 with a `+00:00` offset and
//! as many fraction digits as the value needs (none, 3, 6 or 9). SQLite
//! exports the stored `TEXT` as it is, which this build writes as
//! `YYYY-MM-DDTHH:MM:SS.sssZ`. A bundle may come from either engine, from an
//! older build or from an edited file, so every non-null instant of a fork
//! table is parsed and written back as UTC, truncated to milliseconds, in
//! that fixed-width form. SQLite stores the text as it is; PostgreSQL casts it
//! to `timestamptz`, which keeps the same instant at the same precision.

use chrono::{DateTime, Datelike, Timelike, Utc};
use scryer_application::{
    AppError, AppResult, BACKUP_BUNDLE_FORK_INSTANT_COLUMN_FACT,
    BACKUP_BUNDLE_FORK_INSTANT_LINE_FACT, BACKUP_BUNDLE_FORK_INSTANT_TABLE_FACT, RefusalFact,
};
use serde_json::{Map as JsonMap, Value as JsonValue};

/// The canonical text of the instant `value` spells, or `None` when it is not
/// an RFC 3339 instant with an offset, or falls outside the years both
/// engines store in four digits.
pub(crate) fn canonical_instant(value: &str) -> Option<String> {
    let utc = DateTime::parse_from_rfc3339(value)
        .ok()?
        .with_timezone(&Utc);
    // A leap second has no canonical form: chrono keeps it as a nanosecond
    // count past one second, which neither engine stores.
    if !(1..=9999).contains(&utc.year()) || utc.nanosecond() >= 1_000_000_000 {
        return None;
    }
    Some(format!(
        "{}.{:03}Z",
        utc.format("%Y-%m-%dT%H:%M:%S"),
        utc.timestamp_subsec_millis()
    ))
}

/// Rewrites each instant column of a fork table's row in canonical form. A
/// column the row does not carry and a null stay as they are. Any other value
/// that is not an instant refuses the restore, naming the table, the column
/// and the line of the part (`line`, counted from 1), never the value.
pub(crate) fn normalize_fork_instants(
    table: &str,
    object: &mut JsonMap<String, JsonValue>,
    instants: &[&'static str],
    line: usize,
) -> AppResult<()> {
    for &column in instants {
        let Some(value) = object.get_mut(column) else {
            continue;
        };
        let canonical = match value {
            JsonValue::Null => continue,
            JsonValue::String(text) => canonical_instant(text),
            _ => None,
        };
        let Some(canonical) = canonical else {
            return Err(invalid_instant(table, column, line));
        };
        *value = JsonValue::String(canonical);
    }
    Ok(())
}

fn invalid_instant(table: &str, column: &str, line_number: usize) -> AppError {
    AppError::validation_refused_with_facts(
        scryer_application::error_reasons::security::BACKUP_BUNDLE_FORK_TABLE_INSTANT_INVALID,
        format!(
            "backup row for {table}:{line_number} holds a value in instant column `{column}` that is not a valid instant"
        ),
        vec![
            RefusalFact::new(BACKUP_BUNDLE_FORK_INSTANT_TABLE_FACT, table),
            RefusalFact::new(BACKUP_BUNDLE_FORK_INSTANT_COLUMN_FACT, column),
            RefusalFact::new(
                BACKUP_BUNDLE_FORK_INSTANT_LINE_FACT,
                line_number.to_string(),
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use scryer_application::RefusalFactValue;
    use serde_json::json;

    use super::*;

    const CANONICAL: &str = "2026-01-01T00:03:00.000Z";

    #[test]
    fn every_spelling_of_one_instant_has_the_same_canonical_text() {
        for spelling in [
            "2026-01-01T00:03:00.000Z",
            "2026-01-01T00:03:00Z",
            "2026-01-01T00:03:00+00:00",
            "2026-01-01T00:03:00.000+00:00",
            "2026-01-01T00:03:00.000000+00:00",
            "2026-01-01T00:03:00.000000000Z",
            "2026-01-01T02:03:00+02:00",
            "2025-12-31T21:03:00.000-03:00",
        ] {
            assert_eq!(
                canonical_instant(spelling).as_deref(),
                Some(CANONICAL),
                "{spelling}"
            );
        }
    }

    #[test]
    fn the_export_forms_of_both_engines_parse() {
        // PostgreSQL: DateTime<Utc>::to_rfc3339 with and without a fraction.
        let exported = DateTime::parse_from_rfc3339("2026-03-04T05:06:07.891Z")
            .unwrap()
            .with_timezone(&Utc)
            .to_rfc3339();
        assert_eq!(exported, "2026-03-04T05:06:07.891+00:00");
        assert_eq!(
            canonical_instant(&exported).as_deref(),
            Some("2026-03-04T05:06:07.891Z")
        );
        let whole = DateTime::parse_from_rfc3339(CANONICAL)
            .unwrap()
            .with_timezone(&Utc)
            .to_rfc3339();
        assert_eq!(canonical_instant(&whole).as_deref(), Some(CANONICAL));
        // SQLite: the canonical text itself.
        assert_eq!(canonical_instant(CANONICAL).as_deref(), Some(CANONICAL));
    }

    #[test]
    fn sub_millisecond_digits_are_truncated_not_rounded() {
        assert_eq!(
            canonical_instant("2026-01-01T00:00:00.999999+00:00").as_deref(),
            Some("2026-01-01T00:00:00.999Z")
        );
        assert_eq!(
            canonical_instant("2026-01-01T00:00:00.1Z").as_deref(),
            Some("2026-01-01T00:00:00.100Z")
        );
    }

    #[test]
    fn instants_before_1970_keep_their_form_and_truncate_the_same_way() {
        assert_eq!(
            canonical_instant("1950-06-15T12:00:00+03:00").as_deref(),
            Some("1950-06-15T09:00:00.000Z")
        );
        // Truncation goes toward the earlier instant, as PostgreSQL's
        // date_trunc does, on both sides of the epoch.
        assert_eq!(
            canonical_instant("1969-12-31T23:59:59.999999Z").as_deref(),
            Some("1969-12-31T23:59:59.999Z")
        );
    }

    #[test]
    fn values_that_are_not_instants_have_no_canonical_text() {
        for value in [
            "",
            " ",
            "not-an-instant",
            "2026-01-01",
            "2026-01-01 00:03:00",
            "2026-01-01T00:03:00",
            "2026-01-01T00:03:00.000",
            "2026-13-01T00:03:00Z",
            "2026-02-30T00:03:00Z",
            "2016-12-31T23:59:60Z",
            "0000-06-01T00:00:00Z",
            "0001-01-01T00:30:00+01:00",
            "9999-12-31T23:30:00-01:00",
            "1767225780",
        ] {
            assert_eq!(canonical_instant(value), None, "{value:?}");
        }
    }

    fn row(value: JsonValue) -> JsonMap<String, JsonValue> {
        let JsonValue::Object(object) = json!({ "id": "decision-a", "decided_at": value }) else {
            unreachable!()
        };
        object
    }

    #[test]
    fn a_row_gets_canonical_instants_and_keeps_nulls_and_other_columns() {
        let mut object = row(json!("2026-01-01T02:03:00+02:00"));
        normalize_fork_instants(
            "ps_catalog_review_decisions",
            &mut object,
            &["decided_at"],
            1,
        )
        .unwrap();
        assert_eq!(object, row(json!(CANONICAL)));

        let mut object = row(JsonValue::Null);
        normalize_fork_instants(
            "ps_catalog_review_decisions",
            &mut object,
            &["decided_at"],
            1,
        )
        .unwrap();
        assert_eq!(object, row(JsonValue::Null));

        let mut object = row(json!(CANONICAL));
        normalize_fork_instants(
            "ps_catalog_review_decisions",
            &mut object,
            &["decided_at", "not_in_this_row"],
            1,
        )
        .unwrap();
        assert_eq!(
            object,
            row(json!(CANONICAL)),
            "canonical text and absent columns are left byte for byte"
        );
    }

    #[test]
    fn an_invalid_instant_is_refused_with_facts_and_without_the_value() {
        for value in [
            json!("not-an-instant-secret"),
            json!(""),
            json!(1_767_225_780),
        ] {
            let mut object = row(value);
            let error = normalize_fork_instants(
                "ps_catalog_review_decisions",
                &mut object,
                &["decided_at"],
                7,
            )
            .expect_err("an invalid instant is refused");
            assert_eq!(
                error.validation_reason(),
                Some(
                    scryer_application::error_reasons::security::BACKUP_BUNDLE_FORK_TABLE_INSTANT_INVALID
                )
            );
            let facts = error
                .refusal_facts()
                .iter()
                .map(|fact| (fact.key, fact.value.clone()))
                .collect::<Vec<_>>();
            assert_eq!(
                facts,
                [
                    (
                        BACKUP_BUNDLE_FORK_INSTANT_TABLE_FACT,
                        RefusalFactValue::Text("ps_catalog_review_decisions".to_string())
                    ),
                    (
                        BACKUP_BUNDLE_FORK_INSTANT_COLUMN_FACT,
                        RefusalFactValue::Text("decided_at".to_string())
                    ),
                    (
                        BACKUP_BUNDLE_FORK_INSTANT_LINE_FACT,
                        RefusalFactValue::Text("7".to_string())
                    ),
                ]
            );
            assert!(!error.to_string().contains("secret"));
            assert!(!error.to_string().contains("1767225780"));
        }
    }
}
