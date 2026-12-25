//! Preflight: every message, the problems that come together, and the canonical arguments.

use hoocode_code_tool_image::{create_image_tool_definition, MAX_RUNNING};
use serde_json::{json, Value};

use crate::common::*;

const GOOD: &str = "opencode-go/gpt-6-luna";

fn picker() -> Picker {
    Picker::new("opencode-go", "gpt-6-luna")
}

fn error_of(result: Result<Value, String>) -> String {
    match result {
        Ok(args) => panic!("expected a refusal, got {args}"),
        Err(message) => message,
    }
}

#[test]
fn a_bad_action_says_what_to_send() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "make", "prompt": "a fox"}),
    ));
    assert_eq!(message, "action must be \"create\" or \"edit\".");
}

#[test]
fn a_missing_action_is_the_same_message() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(&def, &s.ctx, json!({"prompt": "a fox"})));
    assert_eq!(message, "action must be \"create\" or \"edit\".");
}

#[test]
fn action_ignores_case_and_spaces_and_the_result_is_canonical() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let canonical = preflight(
        &def,
        &s.ctx,
        json!({"action": " Create ", "prompt": " a fox "}),
    )
    .expect("ok");
    assert_eq!(canonical["action"], json!("create"));
    assert_eq!(canonical["prompt"], json!("a fox"));
    assert_eq!(canonical["model"], json!(GOOD));
    assert!(canonical.get("source_image").is_none());
    assert!(canonical.get("aspect_ratio").is_none());
}

#[test]
fn an_empty_prompt_is_refused() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "   "}),
    ));
    assert_eq!(message, "prompt is empty. Describe the image.");
}

#[test]
fn a_prompt_over_8000_characters_is_refused_and_says_so() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let long = "a".repeat(8001);
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": long}),
    ));
    assert_eq!(
        message,
        "prompt is 8001 characters. The limit is 8000. Shorten it and send again."
    );
    let fits = "a".repeat(8000);
    assert!(preflight(&def, &s.ctx, json!({"action": "create", "prompt": fits})).is_ok());
}

#[test]
fn edit_without_a_source_gives_an_example_and_the_newest_ids() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let dir = images_dir(&s);
    for n in 1..=6 {
        write_png(&dir, &format!("img-{n}.png"), 4, 4);
    }
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "more blue"}),
    ));
    assert_eq!(
        message,
        "edit needs source_image. Example: source_image: \"img-1\". Images in this session: img-6, img-5, img-4, img-3, img-2."
    );
}

#[test]
fn edit_without_images_has_no_list() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": ""}),
    ));
    assert_eq!(
        message,
        "edit needs source_image. Example: source_image: \"img-1\"."
    );
}

#[test]
fn create_with_a_source_is_refused_but_an_empty_or_null_one_is_absent() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "a fox", "source_image": "img-1"}),
    ));
    assert_eq!(
        message,
        "create does not take source_image. To change an image, use action: \"edit\"."
    );
    for absent in [json!(""), Value::Null] {
        let canonical = preflight(
            &def,
            &s.ctx,
            json!({"action": "create", "prompt": "a fox", "source_image": absent, "aspect_ratio": ""}),
        )
        .expect("an empty source on create is absent");
        assert!(canonical.get("source_image").is_none());
        assert!(canonical.get("aspect_ratio").is_none());
    }
}

#[test]
fn a_bad_ratio_names_the_five_and_the_three_spellings_are_accepted() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "a fox", "aspect_ratio": "vertical"}),
    ));
    assert_eq!(
        message,
        "aspect_ratio \"vertical\" is not valid. Use 1:1, 3:2, 2:3, 16:9 or 9:16."
    );
    for spelling in ["16x9", "16/9", "16 : 9"] {
        let canonical = preflight(
            &def,
            &s.ctx,
            json!({"action": "create", "prompt": "a fox", "aspect_ratio": spelling}),
        )
        .expect("accepted");
        assert_eq!(canonical["aspect_ratio"], json!("16:9"), "{spelling}");
    }
    assert!(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "x", "aspect_ratio": "16-9"})
    )
    .is_err());
}

#[test]
fn an_edit_without_a_ratio_takes_the_closest_to_its_source() {
    let (def, _) = definition(&agnes(), Reply::Text(String::new()));
    let s = session();
    for (width, height, ratio) in [
        (164, 92, "16:9"),
        (92, 164, "9:16"),
        (64, 64, "1:1"),
        (300, 100, "16:9"),
        (100, 300, "9:16"),
    ] {
        write_png(s.root.path(), "photo.png", width, height);
        let edit = json!({"action": "edit", "prompt": "x", "source_image": "photo.png"});
        let canonical = preflight(&def, &s.ctx, edit.clone()).expect("ok");
        assert_eq!(canonical["aspect_ratio"], json!(ratio), "{width}x{height}");
        assert_eq!(canonical["aspect_ratio_from"], json!("source"));

        let mut explicit = edit;
        explicit["aspect_ratio"] = json!("3:2");
        let canonical = preflight(&def, &s.ctx, explicit).expect("ok");
        assert_eq!(
            canonical["aspect_ratio"],
            json!("3:2"),
            "the asked one wins"
        );
        assert!(canonical.get("aspect_ratio_from").is_none());
    }
    let canonical = preflight(&def, &s.ctx, create("a fox")).expect("ok");
    assert!(canonical.get("aspect_ratio").is_none(), "create is as sent");
}

#[test]
fn a_model_that_gets_the_shape_in_words_is_not_told_the_source_shape() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    write_png(s.root.path(), "photo.png", 164, 92);
    let canonical = preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "photo.png"}),
    )
    .expect("ok");
    assert!(canonical.get("aspect_ratio").is_none());
    assert!(canonical.get("aspect_ratio_from").is_none());
}

#[test]
fn a_size_is_taken_only_from_a_model_that_makes_it() {
    let s = session();
    let sized = |size: &str| json!({"action": "create", "prompt": "a fox", "size": size});

    let (def, _) = definition(&agnes(), Reply::Text(String::new()));
    let canonical = preflight(&def, &s.ctx, sized("2k")).expect("Agnes makes 2K");
    assert_eq!(canonical["size"], json!("2K"));
    let canonical = preflight(&def, &s.ctx, create("a fox")).expect("ok");
    assert!(canonical.get("size").is_none(), "no size is the default");

    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let message = error_of(preflight(&def, &s.ctx, sized("4K")));
    assert_eq!(
        message,
        "opencode-go/gpt-6-luna does not make 4K images. It takes size 1K. Leave size out, or ask the user to tag another image model in /scoped-models."
    );
    assert!(preflight(&def, &s.ctx, sized("1K")).is_ok());
}

#[test]
fn the_source_of_a_ratio_is_not_a_parameter() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let mut args = create("a fox");
    args["aspect_ratio_from"] = json!("source");
    let message = error_of(preflight(&def, &s.ctx, args));
    assert!(
        message.starts_with("Unknown parameter \"aspect_ratio_from\"."),
        "{message}"
    );
}

#[test]
fn unknown_parameters_are_refused_with_their_fix() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let cases = [
        ("resolution", "Use size: 1K, 2K or 4K."),
        (
            "width",
            "Use aspect_ratio for the shape and size for the resolution.",
        ),
        ("path", "Use source_image."),
        ("images", "Use source_image."),
        (
            "output",
            "The file name is chosen for you; copy the file afterwards.",
        ),
        (
            "filename",
            "The file name is chosen for you; copy the file afterwards.",
        ),
        ("n", "One image per call."),
        ("count", "One image per call."),
        ("model", "The user picks the model."),
        ("quality", "Put it in the prompt."),
        ("style", "Put it in the prompt."),
    ];
    for (key, fix) in cases {
        let mut args = json!({"action": "create", "prompt": "a fox"});
        args[key] = json!("x");
        let message = error_of(preflight(&def, &s.ctx, args));
        assert_eq!(message, format!("Unknown parameter \"{key}\". {fix}"));
    }
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "a fox", "colour": "red"}),
    ));
    assert_eq!(
        message,
        "Unknown parameter \"colour\". Valid parameters: action, prompt, source_image, aspect_ratio, size."
    );
}

#[test]
fn an_id_resolves_to_the_absolute_file_in_the_session_folder() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let dir = images_dir(&s);
    let path = write_png(&dir, "img-2.png", 8, 8);
    let canonical = preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "blue", "source_image": "img-2"}),
    )
    .expect("ok");
    assert_eq!(canonical["source_image"], json!(path.to_string_lossy()));
    assert!(std::path::Path::new(canonical["source_image"].as_str().unwrap()).is_absolute());
}

#[test]
fn a_path_resolves_relative_to_the_cwd_and_must_be_an_image() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    write_png(s.root.path(), "photo.png", 8, 8);
    let canonical = preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "blue", "source_image": "photo.png"}),
    )
    .expect("ok");
    assert!(canonical["source_image"]
        .as_str()
        .unwrap()
        .ends_with("photo.png"));

    std::fs::write(
        s.root.path().join("notes.png"),
        b"plain text, not a picture",
    )
    .unwrap();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "notes.png"}),
    ));
    assert!(
        message.contains("is not a PNG, JPEG, GIF or WebP image."),
        "{message}"
    );
}

#[test]
fn a_missing_source_or_folder_says_so() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let missing = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "gone.png"}),
    ));
    assert!(
        missing.starts_with("source_image \"gone.png\" does not exist."),
        "{missing}"
    );
    let folder = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "."}),
    ));
    assert!(folder.contains("is not a file"), "{folder}");
}

#[cfg(unix)]
#[test]
fn an_unreadable_source_says_it_cannot_be_read() {
    use std::os::unix::fs::PermissionsExt;
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let locked = write_png(s.root.path(), "locked.png", 8, 8);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
    let refused = preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "locked.png"}),
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Root can read any file; then the check is not meaningful, so only the message is checked.
    if let Err(message) = refused {
        assert!(
            message.starts_with("source_image \"locked.png\" cannot be read: "),
            "{message}"
        );
    }
}

#[test]
fn a_source_over_64_mb_is_refused_before_it_is_read() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let big = s.root.path().join("big.png");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(65 * 1024 * 1024).unwrap();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "big.png"}),
    ));
    assert_eq!(
        message,
        "source_image \"big.png\" is 65.0 MB. The limit is 64 MB."
    );
}

#[test]
fn an_unverified_model_is_refused_and_so_is_one_that_cannot_edit() {
    let s = session();
    let unverified = Picker::new("opencode-go", "not-a-model");
    let (def, _) = definition(&unverified, Reply::Text(String::new()));
    let message = error_of(preflight(&def, &s.ctx, create("a fox")));
    assert_eq!(
        message,
        "opencode-go/not-a-model is not verified for images. Ask the user to tag another image model in /scoped-models."
    );

    // gpt-6-luna on opencode-go makes images but does not edit them.
    write_png(&images_dir(&s), "img-1.png", 8, 8);
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "img-1"}),
    ));
    assert_eq!(
        message,
        "opencode-go/gpt-6-luna is not verified for editing. Ask the user to tag another image model in /scoped-models."
    );
}

#[test]
fn the_model_resolvers_own_text_is_passed_on() {
    let picked = Picker::new("opencode-go", "gpt-6-luna");
    picked.set(Err(
        "No image model is tagged. Tag one in /scoped-models.".into()
    ));
    let (def, _) = definition(&picked, Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(&def, &s.ctx, create("a fox")));
    assert_eq!(
        message,
        "No image model is tagged. Tag one in /scoped-models."
    );
}

#[test]
fn every_problem_comes_back_together_each_with_its_fix() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "paint", "prompt": "", "size": "big"}),
    ));
    let lines: Vec<&str> = message.lines().collect();
    assert_eq!(lines.len(), 3, "{message}");
    assert_eq!(lines[0], "action must be \"create\" or \"edit\".");
    assert_eq!(lines[1], "prompt is empty. Describe the image.");
    assert_eq!(
        lines[2],
        "size \"big\" is not valid. Use 1K, 2K or 4K. The shape is aspect_ratio."
    );
}

#[test]
fn the_third_image_of_a_session_is_refused_until_one_finishes() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let first = start(&def, &s.ctx, "call-a", create("one")).expect("first");
    let second = start(&def, &s.ctx, "call-b", create("two")).expect("second");
    assert!(first.placeholder.starts_with("img-1 started."));
    assert!(second.placeholder.starts_with("img-2 started."));
    let message = error_of(preflight(&def, &s.ctx, create("three")));
    assert_eq!(
        message,
        format!("{MAX_RUNNING} images are already being made. Wait for a result message, then try again.")
    );
    // Another session's folder has its own cap.
    let other = session();
    assert!(preflight(&def, &other.ctx, create("elsewhere")).is_ok());
}

#[test]
fn the_schema_names_the_values_and_leaves_unknown_keys_to_preflight() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    assert_eq!(
        def.parameters["properties"]["action"]["enum"],
        json!(["create", "edit"]),
        "the model sees the values"
    );
    assert_eq!(
        def.parameters["properties"]["aspect_ratio"]["enum"],
        json!(["1:1", "3:2", "2:3", "16:9", "9:16"])
    );
    assert_eq!(
        def.parameters["properties"]["size"]["enum"],
        json!(["1K", "2K", "4K"])
    );
    assert_eq!(
        def.parameters["properties"]["action"]["description"],
        json!("\"create\" = make a new image. \"edit\" = change source_image.")
    );
    assert_eq!(
        def.parameters["properties"]["aspect_ratio"]["description"],
        json!("Shape of the image. Leave out unless the user cares: 9:16 phone, 16:9 wide screen, 1:1 icon. An edit without it keeps the source's shape where it can.")
    );
    assert!(
        !def.parameters.to_string().contains("additionalProperties"),
        "unknown keys must reach preflight"
    );
    assert_eq!(def.parameters["required"], json!(["action", "prompt"]));
    assert!(
        def.prompt_guidelines.is_empty(),
        "the guideline is not repeated"
    );
    assert!(def.background);
    assert!(def.background_placeholder.is_some());
    assert!(def.preflight.is_some());
    assert_eq!(def.name, "Image");
}

#[test]
fn a_call_with_missing_fields_reaches_preflight_as_text() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let prepared = (def.prepare_arguments.as_ref().unwrap())(json!({"action": null}));
    assert_eq!(
        prepared,
        json!({"action": "create", "prompt": "", "__bad_action": ""})
    );
    let message = error_of(preflight(&def, &s.ctx, json!({})));
    assert_eq!(
        message,
        "action must be \"create\" or \"edit\".\nprompt is empty. Describe the image."
    );
}

#[test]
fn a_refused_action_is_always_refused_even_when_all_else_is_right() {
    let (def, calls) = definition(&picker(), Reply::Image(png_bytes(8, 8)));
    let s = session();
    for action in [json!("make"), json!(""), json!(3), Value::Null] {
        let message = error_of(preflight(
            &def,
            &s.ctx,
            json!({"action": action, "prompt": "a fox", "aspect_ratio": "16:9"}),
        ));
        assert_eq!(
            message, "action must be \"create\" or \"edit\".",
            "{action}"
        );
    }
    // A source does not turn a refused action into the stand-in's `create` error.
    let message = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "make", "prompt": "a fox", "source_image": "img-1"}),
    ));
    assert!(message.starts_with("action must be"), "{message}");
    assert!(!message.contains("create does not take"), "{message}");
    assert_eq!(calls.count(), 0, "nothing is sent");
}

#[test]
fn a_refused_ratio_is_refused_by_its_own_message_and_never_runs_as_no_ratio() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    for ratio in [json!("vertical"), json!(16), json!("16-9"), json!("4:3")] {
        let message = error_of(preflight(
            &def,
            &s.ctx,
            json!({"action": "create", "prompt": "a fox", "aspect_ratio": ratio}),
        ));
        assert!(
            message.starts_with("aspect_ratio \"")
                && message.ends_with(" is not valid. Use 1:1, 3:2, 2:3, 16:9 or 9:16."),
            "{message}"
        );
    }
}

#[test]
fn private_keys_never_reach_the_canonical_args_or_the_unknown_list() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let canonical = preflight(
        &def,
        &s.ctx,
        json!({"action": "create", "prompt": "a fox", "__bad_action": "forged", "__private": 1}),
    )
    .expect("a model's private keys are dropped, not refused");
    let object = canonical.as_object().expect("an object");
    assert!(
        object.keys().all(|key| !key.starts_with("__")),
        "{canonical}"
    );
    assert_eq!(canonical["action"], json!("create"));
}

#[test]
fn an_unknown_source_id_names_the_images_there_are() {
    let (def, _) = definition(
        &Picker::new("opencode-go", "grok-4.7"),
        Reply::Text(String::new()),
    );
    let s = session();
    let none = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "img-9"}),
    ));
    assert_eq!(
        none,
        "source_image \"img-9\" does not exist. Use a file path or an id like img-1. There are no images in this session yet."
    );
    for n in 1..=3 {
        write_png(&images_dir(&s), &format!("img-{n}.png"), 4, 4);
    }
    let some = error_of(preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "img-9"}),
    ));
    assert_eq!(
        some,
        "source_image \"img-9\" does not exist. Use a file path or an id like img-1. Images in this session: img-3, img-2, img-1."
    );
}

#[test]
fn the_prompt_limit_counts_characters_not_bytes() {
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let s = session();
    let accents = "\u{e9}".repeat(8000);
    assert!(accents.len() > 8000);
    assert!(preflight(&def, &s.ctx, json!({"action": "create", "prompt": accents})).is_ok());
}

#[test]
fn the_definition_builds_with_no_rows() {
    let def = create_image_tool_definition(options(
        &picker(),
        fake_stream(Reply::Text(String::new())).0,
        None,
    ));
    assert_eq!(def.label, "Image");
}
