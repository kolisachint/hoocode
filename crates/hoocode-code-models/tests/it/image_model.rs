//! The `Image` tool's model (`pick_image_model`), and that an `only` entry is
//! never a chat scope (the list of `only` entries alone is all models).

use hoocode_ai_types::{Model, ModelCost};
use hoocode_code_models::{
    pick_image_model, pick_video_model, resolve_scoped_models, AuthLookup, ModelRegistry,
    ModelSource, RegistryWithAuth,
};
use hoocode_code_settings::{ImageUse, ScopedModel, VideoUse};

fn model(provider: &str, id: &str) -> Model {
    Model {
        id: id.into(),
        name: id.into(),
        api: "openai-completions".into(),
        provider: provider.into(),
        base_url: "https://example.test".into(),
        reasoning: false,
        thinking_level_map: None,
        input: vec!["text".into(), "image".into()],
        cost: ModelCost::default(),
        context_window: 128_000,
        max_tokens: 8_192,
        headers: None,
        compat: None,
    }
}

fn entry(model: &str) -> ScopedModel {
    ScopedModel {
        model: model.into(),
        effort: None,
        category: None,
        alias: None,
        image: None,
        video: None,
    }
}

fn tagged(model: &str, image: ImageUse) -> ScopedModel {
    ScopedModel {
        image: Some(image),
        video: None,
        ..entry(model)
    }
}

/// `openai-codex/gpt-6-luna` is verified (it can edit); `openai/gpt-5` is not.
fn available() -> Vec<Model> {
    vec![
        model("openai-codex", "gpt-6-luna"),
        model("openai", "gpt-5"),
    ]
}

#[test]
fn with_no_image_entry_the_first_verified_model_with_a_login_is_used() {
    let picked = pick_image_model(&[entry("openai/gpt-5")], &available()).unwrap();
    assert_eq!(
        (&*picked.provider, &*picked.id),
        ("openai-codex", "gpt-6-luna")
    );
    // With no login that can make one, the text says which to add.
    let chat_only = [model("openai", "gpt-5")];
    let err = pick_image_model(&[], &chat_only).unwrap_err();
    assert!(
        err.starts_with("No login has a model that makes images"),
        "{err}"
    );
    assert!(err.contains("openai-codex"), "{err}");
}

#[test]
fn a_verified_model_with_a_login_is_picked_either_way() {
    for image in [ImageUse::Also, ImageUse::Only] {
        let entries = vec![
            entry("openai/gpt-5"),
            tagged("openai-codex/gpt-6-luna", image),
        ];
        let picked = pick_image_model(&entries, &available()).unwrap();
        assert_eq!(
            (picked.provider.as_str(), picked.id.as_str()),
            ("openai-codex", "gpt-6-luna")
        );
    }
}

#[test]
fn a_model_whose_provider_has_no_login_names_the_provider() {
    // `opencode-go` is verified, but nothing with that provider is signed in.
    let entries = vec![tagged("opencode-go/grok-4.7", ImageUse::Only)];
    let err = pick_image_model(&entries, &available()).unwrap_err();
    assert!(err.contains("No login for opencode-go"), "{err}");
    assert!(err.contains("/login for opencode-go"), "{err}");
}

#[test]
fn a_model_without_a_provider_says_it_needs_one() {
    let entries = vec![tagged("grok-4.7", ImageUse::Only)];
    let err = pick_image_model(&entries, &available()).unwrap_err();
    assert_eq!(
        err,
        "The image model \"grok-4.7\" needs a provider, like opencode-go/gpt-6-luna."
    );
}

#[test]
fn a_signed_in_provider_without_that_model_is_not_in_the_list() {
    // `openai-codex` has a login, but `gpt-5.6-terra` is not among its models.
    let entries = vec![tagged("openai-codex/gpt-5.6-terra", ImageUse::Also)];
    let err = pick_image_model(&entries, &available()).unwrap_err();
    assert!(err.contains("not in the model list"), "{err}");
}

#[test]
fn an_unverified_model_is_refused_even_with_a_login() {
    // `openai/gpt-5` is signed in, but no live check verified it for images.
    let entries = vec![tagged("openai/gpt-5", ImageUse::Also)];
    let err = pick_image_model(&entries, &available()).unwrap_err();
    assert!(
        err.starts_with("openai/gpt-5 is not verified for images"),
        "{err}"
    );
}

#[test]
fn an_only_entry_never_resolves_for_chat() {
    let entries = vec![tagged("openai-codex/gpt-6-luna", ImageUse::Only)];
    assert!(resolve_scoped_models(&entries, &available()).is_empty());
}

#[test]
fn only_the_chat_entries_of_a_mixed_list_resolve() {
    let entries = vec![
        tagged("openai-codex/gpt-6-luna", ImageUse::Only),
        entry("openai/gpt-5"),
    ];
    let resolved = resolve_scoped_models(&entries, &available());
    let ids: Vec<&str> = resolved.iter().map(|r| r.model.id.as_str()).collect();
    assert_eq!(ids, ["gpt-5"]);
}

#[test]
fn an_also_entry_for_the_image_model_still_resolves_for_chat() {
    let entries = vec![tagged("openai-codex/gpt-6-luna", ImageUse::Also)];
    assert_eq!(resolve_scoped_models(&entries, &available()).len(), 1);
}

/// Both image-only providers are picked for images and are not chat models.
#[test]
fn an_image_only_model_is_for_the_image_tool_and_not_for_chat() {
    let registry = ModelRegistry::in_memory();
    let auth = Keys;
    let chat = registry.get_available(&auth);
    assert!(chat.iter().all(|m| !m.is_image_only()));
    let all: Vec<Model> = registry
        .get_available_with_media(&auth)
        .into_iter()
        .cloned()
        .collect();
    for reference in [
        "cloudflare-workers-ai/@cf/black-forest-labs/flux-2-klein-4b",
        "agnes/agnes-image-2.5-flash",
    ] {
        let entries = [tagged(reference, ImageUse::Only)];
        let picked = pick_image_model(&entries, &all).unwrap();
        assert!(picked.is_image_only());
    }
}

/// A models.json provider of the same name is the user's own endpoint: it neither moves
/// the image model nor lends it a key, and its chat model is a chat model.
#[test]
fn a_custom_provider_and_the_image_model_leave_each_other_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("models.json");
    std::fs::write(
        &path,
        r#"{"providers": {"agnes": {"baseUrl": "https://proxy.test/v1", "apiKey": "proxy-key",
            "api": "openai-completions", "models": [{"id": "chat"}]}}}"#,
    )
    .unwrap();
    let registry = ModelRegistry::create(&path);
    assert_eq!(registry.error(), None);
    let picture = registry.find("agnes", "agnes-image-2.5-flash").unwrap();
    assert_eq!(picture.base_url, "https://apihub.agnes-ai.com/v1");
    let chat = registry.find("agnes", "chat").unwrap();
    assert_eq!(chat.api, "openai-completions");
    assert!(!registry.has_configured_auth(picture, &NoKeys));
    let auth = registry.get_api_key_and_headers(picture, &NoKeys).unwrap();
    assert_eq!(auth.api_key, None);
    assert!(registry.has_configured_auth(chat, &NoKeys));

    // Without its own `api`, a custom chat model does not take the image one.
    std::fs::write(
        &path,
        r#"{"providers": {"agnes": {"baseUrl": "https://proxy.test/v1", "apiKey": "k",
            "models": [{"id": "chat"}]}}}"#,
    )
    .unwrap();
    let error = ModelRegistry::create(&path).error().map(str::to_string);
    assert!(error.is_some_and(|e| e.contains("no \"api\" specified")));
}

/// A saved default naming an image-only model is not used for chat.
#[test]
fn the_chat_model_source_does_not_find_an_image_only_model() {
    let registry = ModelRegistry::in_memory();
    let source = RegistryWithAuth {
        registry: &registry,
        auth: &Keys,
    };
    assert!(source
        .find_model("agnes", "agnes-image-2.5-flash")
        .is_none());
}

struct NoKeys;

impl AuthLookup for NoKeys {
    fn api_key(&self, _: &str) -> Option<String> {
        None
    }
}

struct Keys;

impl AuthLookup for Keys {
    fn api_key(&self, provider: &str) -> Option<String> {
        matches!(
            provider,
            "cloudflare-workers-ai" | "agnes" | "magic-hour" | "openai"
        )
        .then(|| "k".to_string())
    }
}

fn video_entry(model: &str) -> ScopedModel {
    ScopedModel {
        video: Some(VideoUse::Only),
        ..entry(model)
    }
}

/// The video model is picked for the `Video` tool and is never a chat model.
#[test]
fn a_video_model_is_for_the_video_tool_and_not_for_chat() {
    let registry = ModelRegistry::in_memory();
    let auth = Keys;
    assert!(registry
        .get_available(&auth)
        .iter()
        .all(|m| !m.is_video_only()));
    let source = RegistryWithAuth {
        registry: &registry,
        auth: &auth,
    };
    assert!(source.find_model("magic-hour", "ltx-2.5").is_none());
    assert!(source.all_models().iter().all(|m| !m.is_video_only()));
    let all: Vec<Model> = registry
        .get_available_with_media(&auth)
        .into_iter()
        .cloned()
        .collect();
    let entries = [video_entry("magic-hour/ltx-2.5")];
    let picked = pick_video_model(&entries, &all).unwrap();
    assert!(picked.is_video_only());
    assert!(resolve_scoped_models(&entries, &all).is_empty());
    let image = pick_image_model(&entries, &all).unwrap();
    assert!(!image.is_video_only(), "{}", image.id);

    // With no video entry, a login that can make one is enough.
    assert!(pick_video_model(&[], &all).unwrap().is_video_only());
    let err = pick_video_model(&[], &[]).unwrap_err();
    assert!(err.contains("Use /login for magic-hour"), "{err}");
    let err = pick_video_model(&[video_entry("openai/gpt-5")], &all).unwrap_err();
    assert!(err.contains("not verified for video"), "{err}");
}
