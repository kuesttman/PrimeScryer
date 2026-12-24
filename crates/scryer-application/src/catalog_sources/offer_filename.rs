//! Builds the title portion of a download name from stored offer metadata.

use std::fmt::Write as _;

use super::domain::{CatalogOffer, has_forbidden_control};
use super::refusal::{self, CatalogRefusal};
use crate::acquisition::http_grab::http_output_title_component;

/// A safe title, with the offer's year and episode numbering when present.
/// The transfer supplies the container extension after identifying it.
pub fn offer_output_stem(offer: &CatalogOffer) -> Result<String, CatalogRefusal> {
    output_stem(
        &offer.title_raw,
        &offer.title_normalized,
        offer.year,
        offer.season_number.zip(offer.episode_number),
    )
}

fn output_stem(
    title_raw: &str,
    title_normalized: &str,
    year: Option<i64>,
    episode: Option<(i64, i64)>,
) -> Result<String, CatalogRefusal> {
    let invalid = CatalogRefusal::new(refusal::OFFER_FILENAME_INVALID);
    if has_forbidden_control(title_raw) || title_raw.contains(['/', '\\', ':']) {
        return Err(invalid);
    }
    let mut stem = http_output_title_component(title_normalized);
    let first_component = stem.split('.').next().unwrap_or_default();
    let device = first_component.to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || device
            .strip_prefix("COM")
            .or_else(|| device.strip_prefix("LPT"))
            .is_some_and(|number| matches!(number.as_bytes(), [b'1'..=b'9']));
    if stem.is_empty() || reserved {
        return Err(invalid);
    }
    if let Some(year) = year {
        let _ = write!(stem, ".{year}");
    }
    if let Some((season, episode)) = episode {
        let _ = write!(stem, ".S{season:02}E{episode:02}");
    }
    Ok(stem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_uses_the_offer_title_year_and_episode() {
        assert_eq!(
            output_stem("Example Film (2024)", "example film", Some(2024), None).unwrap(),
            "example_film.2024"
        );
        assert_eq!(
            output_stem("Example Show S02E03", "example show", None, Some((2, 3))).unwrap(),
            "example_show.S02E03"
        );
    }

    #[test]
    fn rejects_dangerous_and_empty_names_before_using_episode_numbers() {
        for (raw, normalized) in [
            ("../Escape", "escape"),
            ("CON", "con"),
            (".", "."),
            ("", ""),
        ] {
            assert_eq!(
                output_stem(raw, normalized, Some(2024), Some((1, 1)))
                    .unwrap_err()
                    .reason(),
                refusal::OFFER_FILENAME_INVALID
            );
        }
    }
}
