use super::*;

#[test]
fn validates_file_tag_vocabulary_and_batch_limits() {
    assert!(validate_code("SYNTHETIC_TAG_1").is_ok());
    for invalid in ["", "1_TAG", "synthetic-tag", "TAG NAME", "ÉTIQUETA"] {
        assert_eq!(
            validate_code(invalid).unwrap_err().validation_reason(),
            Some(INVALID_CODE)
        );
    }
    assert_eq!(normalize_name("  Synthetic  ").unwrap(), "Synthetic");
    assert_eq!(
        normalize_name(" ").unwrap_err().validation_reason(),
        Some(INVALID_NAME)
    );
    assert!(validate_style(Some("green"), Some("language")).is_ok());
    for (color, symbol) in [("#00ff00", "tag"), ("gray", "custom")] {
        assert_eq!(
            validate_style(Some(color), Some(symbol))
                .unwrap_err()
                .validation_reason(),
            Some(INVALID_STYLE)
        );
    }
    assert_eq!(
        validate_batch(&[]).unwrap_err().validation_reason(),
        Some(BATCH_SIZE)
    );
    let too_many = vec!["same-file".into(); MAX_FILE_TAG_BATCH + 1];
    assert_eq!(
        validate_batch(&too_many).unwrap_err().validation_reason(),
        Some(BATCH_SIZE)
    );
}

#[test]
fn file_tag_reasons_are_stable_and_distinct() {
    let reasons: std::collections::HashSet<_> = ALL.iter().copied().collect();
    assert_eq!(reasons.len(), ALL.len());
    assert!(reasons.iter().all(|reason| reason.starts_with("FILE_TAG_")
        && reason.bytes().all(|c| c.is_ascii_uppercase() || c == b'_')));
}
