//! The verified image model list (`data/image-models.json`). These checks are
//! the CI proof of the list. The rows themselves come from a live check
//! (`scripts/live/check_image_models.py`), never from a guess.

use std::collections::HashSet;

use hoocode_ai_models::{get_model, get_models, get_providers, image_model, image_models};

fn valid_date(date: &str) -> bool {
    let parts: Vec<&str> = date.split('-').collect();
    let [year, month, day] = parts.as_slice() else {
        return false;
    };
    let digits =
        |part: &str, len: usize| part.len() == len && part.bytes().all(|b| b.is_ascii_digit());
    if !(digits(year, 4) && digits(month, 2) && digits(day, 2)) {
        return false;
    }
    let month: u32 = month.parse().unwrap_or(0);
    let day: u32 = day.parse().unwrap_or(0);
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

#[test]
fn the_list_is_not_empty() {
    assert!(!image_models().is_empty());
}

#[test]
fn every_row_is_a_catalog_model_that_can_take_the_request() {
    for row in image_models() {
        let model = get_model(&row.provider, &row.id)
            .unwrap_or_else(|| panic!("{}/{} is in models.json", row.provider, row.id));
        assert!(
            model.is_image_only()
                || matches!(
                    model.api.as_str(),
                    "openai-responses" | "openai-codex-responses"
                ),
            "{}/{} has api {}",
            row.provider,
            row.id,
            model.api
        );
        if row.edit {
            assert!(
                model.input.iter().any(|i| i == "image"),
                "{}/{} is marked edit but takes no image input",
                row.provider,
                row.id
            );
        }
    }
}

#[test]
fn every_row_returns_png_or_jpeg() {
    for row in image_models() {
        assert!(
            matches!(row.format.as_str(), "png" | "jpeg"),
            "{}/{} has format {}",
            row.provider,
            row.id,
            row.format
        );
    }
}

/// Every row makes 1K. Only an image-only model can be asked for more: the hosted tool has no
/// field for it.
#[test]
fn every_row_has_known_resolutions() {
    for row in image_models() {
        let name = format!("{}/{}", row.provider, row.id);
        assert_eq!(
            row.resolutions.first().map(String::as_str),
            Some("1K"),
            "{name}"
        );
        assert!(
            row.resolutions
                .iter()
                .all(|r| matches!(r.as_str(), "1K" | "2K" | "4K")),
            "{name} has resolutions {:?}",
            row.resolutions
        );
        if row.resolutions.len() > 1 {
            assert!(
                get_model(&row.provider, &row.id).is_some_and(|m| m.is_image_only()),
                "{name} is not image-only"
            );
        }
    }
}

#[test]
fn every_row_has_a_valid_verified_date() {
    for row in image_models() {
        assert!(
            valid_date(&row.verified),
            "{}/{} has verified {:?}, want YYYY-MM-DD",
            row.provider,
            row.id,
            row.verified
        );
    }
}

#[test]
fn no_provider_and_id_pair_is_listed_twice() {
    let mut seen = HashSet::new();
    for row in image_models() {
        assert!(
            seen.insert((row.provider.as_str(), row.id.as_str())),
            "{}/{} is listed twice",
            row.provider,
            row.id
        );
    }
}

/// An image-only model can do nothing but make images, so it must be on the list.
#[test]
fn every_image_only_catalog_model_is_listed() {
    for model in get_providers()
        .into_iter()
        .flat_map(get_models)
        .filter(|m| m.is_image_only())
    {
        assert!(
            image_model(&model.provider, &model.id).is_some(),
            "{}/{} is image-only but not in image-models.json",
            model.provider,
            model.id
        );
    }
}
