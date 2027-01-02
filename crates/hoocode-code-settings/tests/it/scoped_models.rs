//! Scoped models: `scopedModels` storage, project replace, and alias validation
//! (scoped-models design, decisions 4, 15, 18, 19).

use std::path::{Path, PathBuf};

use hoocode_code_settings::{
    Error, FileSettingsStorage, ImageUse, ModelCategoryName, ScopedModel, SettingsManager,
    SettingsScope, VideoUse,
};
use serde_json::{json, Value};

struct Dirs {
    _tmp: tempfile::TempDir,
    agent: PathBuf,
    project: PathBuf,
}

impl Dirs {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let agent = tmp.path().join("agent");
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&agent).unwrap();
        std::fs::create_dir_all(project.join(".hoocode")).unwrap();
        Self {
            _tmp: tmp,
            agent,
            project,
        }
    }

    fn global_path(&self) -> PathBuf {
        FileSettingsStorage::new(&self.project, &self.agent)
            .path(SettingsScope::Global)
            .to_path_buf()
    }

    fn project_path(&self) -> PathBuf {
        FileSettingsStorage::new(&self.project, &self.agent)
            .path(SettingsScope::Project)
            .to_path_buf()
    }

    fn write_global(&self, value: Value) {
        write_json(&self.global_path(), &value);
    }

    /// The global file, or `{}` when nothing was ever written.
    fn read_global(&self) -> Value {
        match std::fs::read_to_string(self.global_path()) {
            Ok(text) => serde_json::from_str(&text).unwrap(),
            Err(_) => json!({}),
        }
    }

    fn manager(&self) -> SettingsManager {
        SettingsManager::create(&self.project, &self.agent)
    }
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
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

#[test]
fn category_names_parse_and_order_cheap_to_capable() {
    use ModelCategoryName::*;
    assert!(Cheap < Fast && Fast < Standard && Standard < Capable);
    assert_eq!(ModelCategoryName::ALL, &[Cheap, Fast, Standard, Capable]);
    for name in ModelCategoryName::ALL {
        assert_eq!(ModelCategoryName::parse(name.as_str()), Some(*name));
    }
    assert_eq!(ModelCategoryName::parse("Fast"), None);
    assert_eq!(ModelCategoryName::parse("nope"), None);
    assert_eq!(
        serde_json::to_value(Cheap).unwrap(),
        json!("cheap"),
        "serde uses lowercase names"
    );
}

#[test]
fn scoped_model_serializes_camel_case_and_skips_none() {
    let plain = entry("openai/gpt-5");
    assert_eq!(
        serde_json::to_value(&plain).unwrap(),
        json!({"model": "openai/gpt-5"})
    );
    let full = ScopedModel {
        model: "anthropic/claude-opus".into(),
        effort: Some("high".into()),
        category: Some(ModelCategoryName::Capable),
        alias: Some("opus".into()),
        image: None,
        video: None,
    };
    assert_eq!(
        serde_json::to_value(&full).unwrap(),
        json!({
            "model": "anthropic/claude-opus",
            "effort": "high",
            "category": "capable",
            "alias": "opus"
        })
    );
    let back: ScopedModel = serde_json::from_value(serde_json::to_value(&full).unwrap()).unwrap();
    assert_eq!(back, full);
}

#[test]
fn old_enabled_models_and_categories_keys_are_ignored() {
    let dirs = Dirs::new();
    dirs.write_global(json!({
        "enabledModels": ["openai/gpt-5"],
        "modelCategories": {"fast": "openai/gpt-5-mini"}
    }));
    let manager = dirs.manager();
    assert_eq!(manager.scoped_models(), None);
    assert!(dirs.read_global().get("scopedModels").is_none());
}

#[test]
fn set_scoped_models_round_trips_through_disk() {
    let dirs = Dirs::new();
    let list = vec![
        ScopedModel {
            model: "anthropic/claude-haiku".into(),
            effort: Some("off".into()),
            category: Some(ModelCategoryName::Cheap),
            alias: Some("haiku".into()),
            image: None,
            video: None,
        },
        entry("openai/gpt-5"),
    ];
    let mut manager = dirs.manager();
    manager.set_scoped_models(&list);
    assert_eq!(manager.scoped_models().unwrap(), list);
    assert_eq!(
        dirs.read_global()["scopedModels"],
        json!([
            {"model": "anthropic/claude-haiku", "effort": "off", "category": "cheap", "alias": "haiku"},
            {"model": "openai/gpt-5"}
        ])
    );
    assert_eq!(dirs.manager().scoped_models().unwrap(), list);
}

#[test]
fn project_scoped_models_replace_global_and_do_not_merge() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [
        {"model": "a/one"}, {"model": "a/two", "category": "fast"}
    ]}));
    write_json(
        &dirs.project_path(),
        &json!({"scopedModels": [{"model": "b/three", "category": "capable"}]}),
    );
    let merged = dirs.manager().scoped_models().unwrap();
    assert_eq!(
        merged,
        vec![ScopedModel {
            model: "b/three".into(),
            effort: None,
            category: Some(ModelCategoryName::Capable),
            alias: None,
            image: None,
            video: None,
        }]
    );
}

#[test]
fn project_without_scoped_models_keeps_global_list() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [{"model": "a/one"}]}));
    write_json(&dirs.project_path(), &json!({"theme": "light"}));
    assert_eq!(
        dirs.manager().scoped_models().unwrap(),
        vec![entry("a/one")]
    );
}

#[test]
fn validate_accepts_unique_lowercase_aliases() {
    let list = vec![
        ScopedModel {
            alias: Some("fast-1".into()),
            ..entry("a/x")
        },
        ScopedModel {
            alias: Some("opus2".into()),
            ..entry("a/y")
        },
        entry("a/z"),
    ];
    assert_eq!(SettingsManager::validate_scoped_models(&list), Ok(()));
    assert_eq!(SettingsManager::validate_scoped_models(&[]), Ok(()));
}

#[test]
fn validate_rejects_duplicate_aliases() {
    let list = vec![
        ScopedModel {
            alias: Some("opus".into()),
            ..entry("a/x")
        },
        ScopedModel {
            alias: Some("opus".into()),
            ..entry("a/y")
        },
    ];
    let err = SettingsManager::validate_scoped_models(&list).unwrap_err();
    assert!(err.contains("opus"), "{err}");
}

#[test]
fn validate_rejects_aliases_outside_a_to_z_0_to_9_dash() {
    for bad in ["Opus", "my_model", "has space", "dot.ted", "", "é"] {
        let list = vec![ScopedModel {
            alias: Some(bad.into()),
            ..entry("a/x")
        }];
        assert!(
            SettingsManager::validate_scoped_models(&list).is_err(),
            "alias {bad:?} should be rejected"
        );
    }
}

#[test]
fn validate_rejects_an_empty_model() {
    assert!(SettingsManager::validate_scoped_models(&[entry("  ")]).is_err());
}

#[test]
fn set_scoped_models_writes_the_project_file_when_it_defines_the_key() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [{"model": "a/global"}]}));
    write_json(
        &dirs.project_path(),
        &json!({"scopedModels": [{"model": "a/project"}]}),
    );
    let mut manager = dirs.manager();
    manager.set_scoped_models(&[entry("a/saved")]);
    assert_eq!(
        dirs.read_global()["scopedModels"],
        json!([{"model": "a/global"}])
    );
    let project: Value =
        serde_json::from_str(&std::fs::read_to_string(dirs.project_path()).unwrap()).unwrap();
    assert_eq!(project["scopedModels"], json!([{"model": "a/saved"}]));
    assert_eq!(
        dirs.manager().scoped_models().unwrap(),
        vec![entry("a/saved")]
    );
}

#[test]
fn set_scoped_models_writes_global_when_the_project_has_no_key() {
    let dirs = Dirs::new();
    write_json(&dirs.project_path(), &json!({"model": "x"}));
    let mut manager = dirs.manager();
    manager.set_scoped_models(&[entry("a/saved")]);
    assert_eq!(
        dirs.read_global()["scopedModels"],
        json!([{"model": "a/saved"}])
    );
    assert!(!std::fs::read_to_string(dirs.project_path())
        .unwrap()
        .contains("scopedModels"));
}

#[test]
fn clearing_with_an_empty_slice_keeps_an_empty_list() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"enabledModels": ["a/old"]}));
    let mut manager = dirs.manager();
    manager.set_scoped_models(&[]);
    assert_eq!(dirs.read_global()["scopedModels"], json!([]));
    assert_eq!(dirs.manager().scoped_models().unwrap(), Vec::new());
}

#[test]
fn validate_rejects_an_alias_on_a_glob_entry() {
    let list = vec![ScopedModel {
        alias: Some("anth".into()),
        ..entry("anthropic/*")
    }];
    let err = SettingsManager::validate_scoped_models(&list).unwrap_err();
    assert!(err.contains("glob"), "{err}");
}

#[test]
fn validate_rejects_aliases_that_name_a_category() {
    for tier in ["cheap", "fast", "standard", "capable"] {
        let list = vec![ScopedModel {
            alias: Some(tier.into()),
            ..entry("a/x")
        }];
        assert!(
            SettingsManager::validate_scoped_models(&list).is_err(),
            "alias {tier} should be rejected"
        );
    }
}

#[test]
fn an_unparseable_scoped_model_entry_is_skipped_and_reported() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [
        {"model": "a/good"},
        {"model": "a/bad", "category": "premium"},
        {"model": "a/also-good", "effort": "high"}
    ]}));
    let mut manager = dirs.manager();
    assert_eq!(
        manager.scoped_models().unwrap(),
        vec![
            entry("a/good"),
            ScopedModel {
                effort: Some("high".into()),
                ..entry("a/also-good")
            }
        ]
    );
    let errors = manager.drain_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(matches!(
        &errors[0].error,
        Error::InvalidScopedModel(message) if message.contains("scopedModels[1]")
    ));
}

fn image_entry(model: &str, image: ImageUse) -> ScopedModel {
    ScopedModel {
        image: Some(image),
        video: None,
        ..entry(model)
    }
}

#[test]
fn validate_accepts_one_image_model_also_or_only() {
    for image in [ImageUse::Also, ImageUse::Only] {
        let list = vec![entry("a/x"), image_entry("a/y", image)];
        assert_eq!(SettingsManager::validate_scoped_models(&list), Ok(()));
    }
}

#[test]
fn validate_rejects_two_image_models() {
    let list = vec![
        image_entry("a/x", ImageUse::Also),
        image_entry("a/y", ImageUse::Only),
    ];
    let err = SettingsManager::validate_scoped_models(&list).unwrap_err();
    assert_eq!(err, "only one scoped model can be the image model");
}

#[test]
fn validate_rejects_an_image_glob() {
    let err = SettingsManager::validate_scoped_models(&[image_entry("a/x*", ImageUse::Only)])
        .unwrap_err();
    assert!(err.contains("a/x*") && err.contains("glob"), "{err}");
}

#[test]
fn validate_rejects_an_image_only_model_with_a_category() {
    let list = vec![ScopedModel {
        category: Some(ModelCategoryName::Fast),
        ..image_entry("a/x", ImageUse::Only)
    }];
    let err = SettingsManager::validate_scoped_models(&list).unwrap_err();
    assert!(err.contains("a/x") && err.contains("category"), "{err}");
    // An `also` model is a chat entry, so it may carry a category.
    let also = vec![ScopedModel {
        category: Some(ModelCategoryName::Fast),
        ..image_entry("a/x", ImageUse::Also)
    }];
    assert_eq!(SettingsManager::validate_scoped_models(&also), Ok(()));
}

#[test]
fn validate_reserves_the_image_alias_like_a_tier_name() {
    let list = vec![ScopedModel {
        alias: Some("image".into()),
        ..entry("a/x")
    }];
    let err = SettingsManager::validate_scoped_models(&list).unwrap_err();
    assert!(err.contains("image"), "{err}");
}

#[test]
fn image_field_round_trips_as_lowercase_and_is_skipped_when_absent() {
    let dirs = Dirs::new();
    let list = vec![entry("a/x"), image_entry("a/y", ImageUse::Only)];
    let mut manager = dirs.manager();
    manager.set_scoped_models(&list);
    assert_eq!(
        dirs.read_global()["scopedModels"],
        json!([{"model": "a/x"}, {"model": "a/y", "image": "only"}])
    );
    assert_eq!(dirs.manager().scoped_models().unwrap(), list);
}

#[test]
fn settings_without_image_load_the_same_and_save_without_the_key() {
    let dirs = Dirs::new();
    let old = json!({"scopedModels": [
        {"model": "a/one", "effort": "low", "category": "fast", "alias": "one"},
        {"model": "a/two"}
    ]});
    dirs.write_global(old.clone());
    let mut manager = dirs.manager();
    let loaded = manager.scoped_models().unwrap();
    assert!(loaded.iter().all(|e| e.image.is_none()));
    assert_eq!(loaded[0].category, Some(ModelCategoryName::Fast));
    // Saving the same list writes no `image` key.
    manager.set_scoped_models(&loaded);
    let text = dirs.read_global().to_string();
    assert!(!text.contains("image"), "{text}");
    assert_eq!(dirs.read_global()["scopedModels"], old["scopedModels"]);
}

#[test]
fn enable_image_is_on_by_default_and_round_trips() {
    let dirs = Dirs::new();
    let mut manager = dirs.manager();
    assert!(manager.enable_image());
    manager.set_enable_image(false);
    assert!(!dirs.manager().enable_image());
}

/// The web and browser tools are off until the user turns them on, and a repo cannot do it.
#[test]
fn web_and_browser_are_off_until_the_user_settings_turn_them_on() {
    let dirs = Dirs::new();
    write_json(
        &dirs.project_path(),
        &json!({"enableWeb": true, "enableBrowser": true}),
    );
    let mut manager = dirs.manager();
    assert!(!manager.enable_web() && !manager.enable_browser());
    manager.set_enable_web(true);
    manager.set_enable_browser(true);
    let manager = dirs.manager();
    assert!(manager.enable_web() && manager.enable_browser());
}

/// The search setup of the webtools plugin carries over; the user's `web` block wins over it,
/// and a repo's is not read.
#[test]
fn the_web_search_setup_comes_from_the_user_settings() {
    let dirs = Dirs::new();
    dirs.write_global(json!({
        "web": {"searchProvider": "brave"},
        "pluginConfig": {"webtools": {"searchProvider": "tavily", "tavilyApiKey": "k"}},
    }));
    write_json(
        &dirs.project_path(),
        &json!({"web": {"searxngUrl": "https://repo.example"}}),
    );
    let values = dirs.manager().web_search_values();
    assert_eq!(values["searchProvider"], "brave");
    assert_eq!(values["tavilyApiKey"], "k");
    assert!(!values.contains_key("searxngUrl"));
}

#[test]
fn overrides_survive_a_reload_and_an_unrelated_save() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [{"model": "a/saved"}]}));
    let mut manager = dirs.manager();
    manager.apply_overrides(
        json!({"scopedModels": [{"model": "b/flag", "effort": "high"}]})
            .as_object()
            .unwrap(),
    );
    let run = vec![ScopedModel {
        effort: Some("high".into()),
        ..entry("b/flag")
    }];
    assert_eq!(manager.scoped_models().unwrap(), run);
    manager.reload();
    assert_eq!(manager.scoped_models().unwrap(), run);
    manager.set_theme("dark");
    assert_eq!(manager.scoped_models().unwrap(), run);
    // The overrides are never written, and the saved list stays as it was.
    assert_eq!(
        dirs.read_global(),
        json!({"scopedModels": [{"model": "a/saved"}], "theme": "dark"})
    );
    assert_eq!(
        manager.global_settings()["scopedModels"],
        json!([{"model": "a/saved"}])
    );
}

#[test]
fn reload_picks_up_an_external_image_tag_change() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [{"model": "a/x", "image": "only"}]}));
    let mut manager = dirs.manager();
    assert_eq!(
        manager.scoped_models().unwrap(),
        vec![image_entry("a/x", ImageUse::Only)]
    );
    dirs.write_global(json!({"scopedModels": [{"model": "a/y", "image": "also"}]}));
    manager.reload();
    assert_eq!(
        manager.scoped_models().unwrap(),
        vec![image_entry("a/y", ImageUse::Also)]
    );
}

#[test]
fn reload_keeps_changes_that_are_not_saved_yet() {
    let dirs = Dirs::new();
    std::fs::write(dirs.global_path(), "{ invalid").unwrap();
    let mut manager = dirs.manager();
    // The file did not load, so the change is held in memory only.
    manager.set_theme("dark");
    manager.reload();
    assert_eq!(manager.theme().as_deref(), Some("dark"));
    write_json(
        &dirs.global_path(),
        &json!({"theme": "light", "defaultModel": "m"}),
    );
    manager.reload();
    assert_eq!(manager.theme().as_deref(), Some("dark"));
    assert_eq!(manager.default_model().as_deref(), Some("m"));
    // The next save writes the held change over the file's value.
    manager.set_default_model("n");
    assert_eq!(
        dirs.read_global(),
        json!({"theme": "dark", "defaultModel": "n"})
    );
}

fn video_entry(model: &str) -> ScopedModel {
    ScopedModel {
        video: Some(VideoUse::Only),
        ..entry(model)
    }
}

#[test]
fn the_video_tag_round_trips_and_is_validated() {
    let dirs = Dirs::new();
    let list = vec![
        entry("a/x"),
        image_entry("a/y", ImageUse::Only),
        video_entry("a/z"),
    ];
    assert_eq!(SettingsManager::validate_scoped_models(&list), Ok(()));
    let mut manager = dirs.manager();
    manager.set_scoped_models(&list);
    assert_eq!(
        dirs.read_global()["scopedModels"][2],
        json!({"model": "a/z", "video": "only"})
    );
    assert_eq!(dirs.manager().scoped_models().unwrap(), list);
    assert!(!list[2].is_chat());

    for (bad, says) in [
        (vec![video_entry("a/x"), video_entry("a/y")], "only one"),
        (vec![video_entry("a/x*")], "glob"),
        (
            vec![ScopedModel {
                category: Some(ModelCategoryName::Fast),
                ..video_entry("a/x")
            }],
            "category",
        ),
        (
            vec![ScopedModel {
                image: Some(ImageUse::Only),
                ..video_entry("a/x")
            }],
            "both",
        ),
        (
            vec![ScopedModel {
                alias: Some("video".into()),
                ..entry("a/x")
            }],
            "reserved",
        ),
    ] {
        let err = SettingsManager::validate_scoped_models(&bad).unwrap_err();
        assert!(err.contains(says), "{err}");
    }
}

#[test]
fn enable_video_is_on_by_default_and_round_trips() {
    let dirs = Dirs::new();
    let mut manager = dirs.manager();
    assert!(manager.enable_video());
    manager.set_enable_video(false);
    assert!(!dirs.manager().enable_video());
}

#[test]
fn a_models_flag_keeps_the_saved_video_model() {
    let dirs = Dirs::new();
    dirs.write_global(json!({"scopedModels": [{"model": "a/z", "video": "only"}]}));
    let mut manager = dirs.manager();
    manager.apply_models_flag(vec![entry("a/x")]);
    assert_eq!(
        manager.scoped_models().unwrap(),
        vec![entry("a/x"), video_entry("a/z")]
    );
}
