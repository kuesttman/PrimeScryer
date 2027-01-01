use super::*;

pub(super) fn text(value: &str, max: usize) -> AppResult<()> {
    if value.len() > max * 4
        || value.trim().is_empty()
        || value.chars().count() > max
        || value.chars().any(char::is_control)
    {
        return Err(AppError::validation_refused(
            refusal::INVALID_TEXT,
            "Invalid external work text",
        ));
    }
    // Inspect every authority, including links embedded in a label, without
    // resolving, logging or otherwise interpreting the supplied text.
    if value.match_indices("://").any(|(i, _)| {
        value[i + 3..]
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|authority| authority.contains('@'))
    }) {
        return Err(AppError::validation_refused(
            refusal::CREDENTIAL_URL,
            "URLs with credentials are not allowed",
        ));
    }
    Ok(())
}

fn optional(value: Option<&str>, max: usize) -> AppResult<()> {
    value.map_or(Ok(()), |value| text(value, max))
}

fn invalid_progress() -> AppError {
    AppError::validation_refused(refusal::INVALID_PROGRESS, "Invalid external work progress")
}

pub(super) fn valid_kind(kind: &str) -> bool {
    kind.len() <= 40
        && kind.starts_with(|c: char| c.is_ascii_uppercase())
        && !kind.ends_with('_')
        && !kind.contains("__")
        && kind
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

impl Start {
    pub(super) fn validate(&self) -> AppResult<()> {
        text(&self.name, 80)?;
        text(&self.kind, 40)?;
        optional(self.key.as_deref(), 128)?;
        optional(self.server.as_deref(), 128)?;
        if !valid_kind(&self.kind) {
            return Err(AppError::validation_refused(
                refusal::INVALID_KIND,
                "Use SCREAMING_SNAKE for the work kind",
            ));
        }
        if self.timeout_minutes.is_some_and(|n| !(1..=60).contains(&n)) {
            return Err(AppError::validation_refused(
                refusal::INVALID_TIMEOUT,
                "Timeout must be between 1 and 60 minutes",
            ));
        }
        if self.total.is_some_and(|total| total < 0) {
            return Err(invalid_progress());
        }
        Ok(())
    }
}

impl Report {
    pub(super) fn validate(&self, total: Option<i64>) -> AppResult<()> {
        if self.done < 0
            || self.failed < 0
            || total.is_some_and(|total| self.done > total)
            || self.rate.is_some_and(|rate| !rate.is_finite() || rate < 0.)
        {
            return Err(invalid_progress());
        }
        optional(self.message.as_deref(), 256)?;
        if self.items.len() > 20 {
            return Err(AppError::validation_refused(
                refusal::TOO_MANY_ITEMS,
                "At most 20 recent items are allowed",
            ));
        }
        for item in &self.items {
            text(&item.name, 256)?;
            optional(item.before.as_deref(), 256)?;
            optional(item.after.as_deref(), 256)?;
            optional(item.error_code.as_deref(), 80)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_work_validates_all_text_including_nested_fields() {
        let bad = "see https://user:pass@example.invalid";
        assert_eq!(
            text(bad, 80).unwrap_err().reason(),
            Some(refusal::CREDENTIAL_URL)
        );
        assert!(text("https://example.invalid/path/@name", 80).is_ok());
        assert!(text(&"á".repeat(80), 80).is_ok());
        assert!(text(&"á".repeat(81), 80).is_err());
        let mut start = Start {
            name: "batch".into(),
            kind: "A_B".into(),
            server: None,
            unit: Unit::Bytes,
            total: None,
            key: None,
            timeout_minutes: Some(60),
        };
        assert!(start.validate().is_ok());
        for field in [0, 1, 2, 3] {
            let mut invalid = start.clone();
            match field {
                0 => invalid.key = Some(bad.into()),
                1 => invalid.name = bad.into(),
                2 => invalid.server = Some(bad.into()),
                _ => invalid.kind = bad.into(),
            }
            assert_eq!(
                invalid.validate().unwrap_err().reason(),
                Some(refusal::CREDENTIAL_URL)
            );
        }
        for timeout in [0, 61] {
            start.timeout_minutes = Some(timeout);
            assert_eq!(
                start.validate().unwrap_err().reason(),
                Some(refusal::INVALID_TIMEOUT)
            );
        }
        start.timeout_minutes = Some(1);
        for kind in ["bad", "_BAD", "BAD__TYPE", "BAD_", "2_TYPE"] {
            start.kind = kind.into();
            assert_eq!(
                start.validate().unwrap_err().reason(),
                Some(refusal::INVALID_KIND)
            );
        }
        let item = Item {
            name: "item".into(),
            result: ItemResult::Skipped,
            before: None,
            after: None,
            error_code: None,
        };
        let mut report = Report {
            items: vec![item.clone(); 20],
            ..Default::default()
        };
        assert!(report.validate(None).is_ok());
        for field in [0, 1, 2, 3, 4] {
            let mut invalid = report.clone();
            match field {
                0 => invalid.message = Some(bad.into()),
                1 => invalid.items[19].name = bad.into(),
                2 => invalid.items[19].before = Some(bad.into()),
                3 => invalid.items[19].after = Some(bad.into()),
                _ => invalid.items[19].error_code = Some(bad.into()),
            }
            assert_eq!(
                invalid.validate(None).unwrap_err().reason(),
                Some(refusal::CREDENTIAL_URL)
            );
        }
        report.items.push(item);
        assert_eq!(
            report.validate(None).unwrap_err().reason(),
            Some(refusal::TOO_MANY_ITEMS)
        );
        for rate in [f64::NAN, -1., f64::INFINITY] {
            assert!(
                Report {
                    rate: Some(rate),
                    ..Default::default()
                }
                .validate(None)
                .is_err()
            );
        }
        assert!(
            Report {
                done: 2,
                ..Default::default()
            }
            .validate(Some(1))
            .is_err()
        );
    }
}
