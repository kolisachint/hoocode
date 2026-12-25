//! The chat models verified to generate images (`data/image-models.json`).
//!
//! A chat model with a hosted image tool is listed as text only, so nothing upstream can tell
//! us; an image-only model is in the catalog under an `IMAGE_ONLY_APIS` api. Every row, and
//! every `true` in it, comes from a live check (`scripts/live/check_image_models.py`): a model or
//! a feature that was not checked is not offered.

use std::sync::OnceLock;

use serde::Deserialize;

/// One verified image model.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageModel {
    pub provider: String,
    /// The catalog id (`models.json` has the same provider and id).
    pub id: String,
    /// Takes an input image and changes it.
    pub edit: bool,
    /// Follows the hosted tool's `size`. Otherwise the shape goes in the prompt only.
    pub sizes: bool,
    /// Accepts `tool_choice: {"type": "image_generation"}`. Otherwise `auto`.
    pub force_tool: bool,
    /// The file type it returns: `png` or `jpeg`.
    pub format: String,
    /// The longest side of a source image it takes; a larger one is scaled down first.
    #[serde(default)]
    pub max_source: Option<u32>,
    /// The resolutions it takes (`1K`, `2K`, `4K`), smallest first. Only 1K when the row has none.
    #[serde(default = "only_1k")]
    pub resolutions: Vec<String>,
    /// The day of the last live check (`YYYY-MM-DD`).
    pub verified: String,
}

fn only_1k() -> Vec<String> {
    vec!["1K".into()]
}

/// Every verified image model, in order of preference.
pub fn image_models() -> &'static [ImageModel] {
    static MODELS: OnceLock<Vec<ImageModel>> = OnceLock::new();
    MODELS.get_or_init(|| {
        serde_json::from_str(crate::catalog::IMAGE_MODELS_JSON)
            .expect("the embedded image model list matches the ImageModel shape")
    })
}

/// The verified entry of `provider/id`, if it has one.
pub fn image_model(provider: &str, id: &str) -> Option<&'static ImageModel> {
    image_models()
        .iter()
        .find(|m| m.provider == provider && m.id == id)
}
