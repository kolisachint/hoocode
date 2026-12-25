//! The verified video model list (`data/video-models.json`) and the video-only catalog rows
//! agree with each other.

use hoocode_ai_models::{get_model, get_models, get_providers, video_model, video_models};

#[test]
fn every_row_is_a_video_only_model_of_the_catalog() {
    assert!(!video_models().is_empty());
    for row in video_models() {
        let model = get_model(&row.provider, &row.id)
            .unwrap_or_else(|| panic!("{}/{} is not in models.json", row.provider, row.id));
        assert!(model.is_video_only() && model.is_media_only());
        assert!(!model.is_image_only());
        assert!(row.max_seconds >= 5, "the default length is 5 seconds");
        assert!(!row.ratios.is_empty());
        assert!(video_model(&row.provider, &row.id).is_some());
    }
}

#[test]
fn every_video_only_catalog_model_is_in_the_list() {
    for provider in get_providers() {
        for model in get_models(provider)
            .into_iter()
            .filter(|m| m.is_video_only())
        {
            assert!(
                video_model(&model.provider, &model.id).is_some(),
                "{}/{} is video-only but not in video-models.json",
                model.provider,
                model.id
            );
        }
    }
}
