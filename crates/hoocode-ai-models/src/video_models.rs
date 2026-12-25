//! The verified video models (`data/video-models.json`).
//!
//! A video model is in the catalog under a `VIDEO_ONLY_APIS` api. Every row, and every value in
//! it, comes from a live check (`scripts/live/check_video_models.py`): a shape or a feature that
//! was not checked is not offered. `maxSeconds` is hoocode's own cap, not the provider's.

use std::sync::OnceLock;

use serde::Deserialize;

/// One verified video model.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VideoModel {
    pub provider: String,
    /// The catalog id (`models.json` has the same provider and id).
    pub id: String,
    /// The longest clip a call may ask for.
    pub max_seconds: u32,
    /// The only resolution a call uses, such as `480p`.
    pub resolution: String,
    /// The shapes a text-to-video call may ask for, the default first.
    pub ratios: Vec<String>,
    /// Makes a video from a source picture.
    pub from_image: bool,
    /// The day of the last live check (`YYYY-MM-DD`).
    pub verified: String,
}

/// Every verified video model, in order of preference.
pub fn video_models() -> &'static [VideoModel] {
    static MODELS: OnceLock<Vec<VideoModel>> = OnceLock::new();
    MODELS.get_or_init(|| {
        serde_json::from_str(crate::catalog::VIDEO_MODELS_JSON)
            .expect("the embedded video model list matches the VideoModel shape")
    })
}

/// The verified entry of `provider/id`, if it has one.
pub fn video_model(provider: &str, id: &str) -> Option<&'static VideoModel> {
    video_models()
        .iter()
        .find(|m| m.provider == provider && m.id == id)
}
