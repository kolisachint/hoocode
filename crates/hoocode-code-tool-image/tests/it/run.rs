//! The background run: the saved file, the ids, every failure class, the request, and the cap.

use std::time::Duration;

use base64::Engine as _;
use hoocode_ai_types::{
    AbortSignal, Content, Context, Message, Model, OnPayload, SimpleStreamOptions, Transport,
    UserContent,
};
use hoocode_code_tool_image::running_images;
use serde_json::json;

use crate::common::*;

fn picker() -> Picker {
    Picker::new("opencode-go", "gpt-6-luna")
}

#[test]
fn a_png_is_saved_and_the_text_names_the_file_size_and_model() {
    let s = session();
    let (def, calls) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "create", "prompt": "a fox", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    let path = images_dir(&s).join("img-1.png");
    assert_eq!(
        bg.placeholder,
        format!(
            "img-1 started. The file does not exist yet, so do not look for it, read it or wait for it. When it is ready, a message comes to you by itself, even after you end your turn. It will be saved to {}. Do other work that is left, or end your turn now.",
            path.display()
        )
    );

    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("the run succeeds");
    assert_eq!(
        text_of(&result),
        format!(
            "img-1 done. Saved to {} (18\u{d7}32, opencode-go/gpt-6-luna). Read it once to check it against the request, then tell the user the path and anything that is wrong. If you cannot view images, say it was not checked. Do not make another unless the user asks.",
            path.display()
        )
    );
    let mut details = result.details.clone();
    let seconds = details.as_object_mut().unwrap().remove("seconds");
    assert!(
        seconds.is_some_and(|s| s.is_number()),
        "the time is recorded"
    );
    assert_eq!(
        details,
        json!({
            "imageId": "img-1",
            "path": path.to_string_lossy(),
            "width": 18,
            "height": 32,
            "model": "opencode-go/gpt-6-luna",
            "action": "create",
        })
    );
    let bytes = std::fs::read(&path).expect("the file is there");
    assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert_eq!(calls.count(), 1, "exactly one provider call per execute");
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn the_result_carries_no_pixels() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    assert_eq!(result.content.len(), 1);
    let text = text_of(&result);
    assert!(!text.contains("iVBOR"), "no base64 of the picture");
    assert!(result.details.get("data").is_none());
}

#[test]
fn a_name_taken_after_the_placeholder_gets_the_next_free_id_and_nothing_is_lost() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    assert!(bg.placeholder.starts_with("img-1 started."));
    // Another process takes img-1 while the run is in progress.
    let theirs = write_png(&images_dir(&s), "img-1.png", 4, 4);
    let theirs_before = std::fs::read(&theirs).unwrap();

    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("the image is saved");
    let saved = images_dir(&s).join("img-2.png");
    assert_eq!(
        text_of(&result),
        format!(
            "img-2 done. Saved to {} (18\u{d7}32, opencode-go/gpt-6-luna). Read it once to check it against the request, then tell the user the path and anything that is wrong. If you cannot view images, say it was not checked. Do not make another unless the user asks. img-1 was taken, so the image is img-2.",
            saved.display()
        )
    );
    assert_eq!(result.details["imageId"], json!("img-2"));
    assert_eq!(result.details["path"], json!(saved.to_string_lossy()));
    assert!(std::fs::read(&saved).unwrap().starts_with(b"\x89PNG"));
    assert_eq!(
        std::fs::read(&theirs).unwrap(),
        theirs_before,
        "not overwritten"
    );
}

#[test]
fn the_real_type_wins_over_the_reserved_extension() {
    let s = session();
    // gpt-6-luna is reserved as png, but the provider sent a JPEG.
    let (def, _) = definition(&picker(), Reply::Image(jpeg_bytes(18, 32)));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    assert!(
        bg.placeholder.contains("img-1.png"),
        "reserved as png: {}",
        bg.placeholder
    );
    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    let saved = images_dir(&s).join("img-1.jpg");
    assert!(
        text_of(&result).contains(&saved.display().to_string()),
        "{}",
        text_of(&result)
    );
    assert!(saved.is_file());
    assert!(!images_dir(&s).join("img-1.png").exists());
}

#[test]
fn a_jpeg_model_is_reserved_as_jpg_and_its_picture_is_sized_from_the_header() {
    let s = session();
    let picked = Picker::new("opencode-go", "grok-4.7");
    let (def, _) = definition(&picked, Reply::Image(jpeg_bytes(20, 10)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "create", "prompt": "a wide sky", "aspect_ratio": "16:9"}),
    )
    .expect("preflight");
    assert!(bg.placeholder.contains("img-1.jpg"));
    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    assert_eq!(result.details["width"], json!(20));
    assert_eq!(result.details["height"], json!(10));
    assert!(text_of(&result).contains("(20\u{d7}10, opencode-go/grok-4.7)"));
}

#[test]
fn a_shape_far_from_the_asked_ratio_is_said_in_the_result() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Image(png_bytes(16, 16)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "create", "prompt": "a tile", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    assert!(
        text_of(&result).ends_with(" Asked for 9:16; the model chose another shape."),
        "{}",
        text_of(&result)
    );
}

#[test]
fn ids_go_up_within_a_batch_and_a_resumed_session_never_overwrites() {
    let s = session();
    // A resumed session: img-4 is on disk already.
    write_png(&images_dir(&s), "img-4.png", 4, 4);
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let first = start(&def, &s.ctx, "call-a", create("one")).expect("first");
    let second = start(&def, &s.ctx, "call-b", create("two")).expect("second");
    assert!(
        first.placeholder.starts_with("img-5 started."),
        "{}",
        first.placeholder
    );
    assert!(
        second.placeholder.starts_with("img-6 started."),
        "{}",
        second.placeholder
    );
}

#[test]
fn an_error_for_every_class_says_what_to_do_and_is_not_retried() {
    let cases: Vec<(Reply, &str)> = vec![
        (
            Reply::Error("429 rate limit exceeded".into()),
            "img-1 failed: quota or rate limit reached. Do not try again now; tell the user. Provider message: \"429 rate limit exceeded\". Not retried.",
        ),
        (
            Reply::Error("401 token expired".into()),
            "img-1 failed: the login for opencode-go was refused. Ask the user to run /login. Provider message: \"401 token expired\". Not retried.",
        ),
        (
            Reply::Error("403 content policy violation".into()),
            "img-1 failed: the provider refused this prompt. Do not send it again or reword it to get around the refusal; tell the user. Provider message: \"403 content policy violation\". Not retried.",
        ),
        (
            Reply::Error("400 bad size".into()),
            "img-1 failed: the provider rejected the request. Provider message: \"400 bad size\". Not retried.",
        ),
        (
            Reply::Error("connection reset by peer".into()),
            "img-1 failed: the connection to the provider failed. The provider may still have counted it. Provider message: \"connection reset by peer\". Not retried.",
        ),
        (
            Reply::Aborted,
            "img-1 failed: cancelled. The provider may still have counted it. Not retried.",
        ),
        (
            Reply::StreamError("no route".into()),
            "img-1 failed: the provider returned an error. Provider message: \"no route\". Not retried.",
        ),
        (
            Reply::Text("I cannot draw that.".into()),
            "img-1 failed: the answer had no image. The provider gave no reason. Do not guess one. The model said: \"I cannot draw that.\". This may have used quota. Not retried.",
        ),
        (
            Reply::Diagnostic(serde_json::json!({
                "type": "image_generation_call", "status": "failed",
                "error": {"code": "moderation_blocked", "message": "Rejected by the safety system."},
            })),
            "img-1 failed: the provider refused this prompt. Do not send it again or reword it to get around the refusal; tell the user. Provider message: \"moderation_blocked: Rejected by the safety system.\". This may have used quota. Not retried.",
        ),
    ];
    for (reply, expected) in cases {
        let s = session();
        let (def, calls) = definition(&picker(), reply);
        let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
        let error = error_text(run(&def, &s.ctx, "call-1", &bg.canonical, None));
        assert_eq!(error, expected);
        assert_eq!(calls.count(), 1);
        assert_eq!(
            running_images(s.ctx.session_file.as_deref()),
            0,
            "the slot is freed"
        );
    }
}

#[test]
fn an_answer_with_no_image_and_no_text_still_says_it_may_have_used_quota() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Text("   ".into()));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    assert_eq!(
        error_text(run(&def, &s.ctx, "call-1", &bg.canonical, None)),
        "img-1 failed: the answer had no image. The provider gave no reason. Do not guess one. This may have used quota. Not retried."
    );
}

#[test]
fn an_abort_of_the_run_cancels_it_and_frees_the_slot() {
    let s = session();
    let (def, calls) = definition(&picker(), Reply::Hang);
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    let signal = AbortSignal::new();
    let canceller = signal.clone();
    drop(hoocode_runtime::spawn_thread(
        "image-test-cancel",
        move || {
            std::thread::sleep(Duration::from_millis(100));
            canceller.abort();
        },
    ));
    let error = error_text(run(&def, &s.ctx, "call-1", &bg.canonical, Some(signal)));
    assert_eq!(
        error,
        "img-1 failed: cancelled. The provider may still have counted it. Not retried."
    );
    assert_eq!(calls.count(), 1);
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn a_run_aborted_before_it_starts_sends_nothing() {
    let s = session();
    let (def, calls) = definition(&picker(), Reply::Hang);
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    let signal = AbortSignal::new();
    signal.abort();
    let error = error_text(run(&def, &s.ctx, "call-1", &bg.canonical, Some(signal)));
    assert_eq!(
        error,
        "img-1 failed: cancelled before it was sent. Nothing was generated. Not retried."
    );
    assert_eq!(calls.count(), 0);
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn a_model_changed_after_approval_fails_and_nothing_is_sent() {
    let s = session();
    let picked = picker();
    let (def, calls) = definition(&picked, Reply::Image(png_bytes(8, 8)));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    picked.set(Ok(model("openai-codex", "gpt-6-luna")));
    let error = error_text(run(&def, &s.ctx, "call-1", &bg.canonical, None));
    assert_eq!(
        error,
        "img-1 failed: the image model changed after approval (was opencode-go/gpt-6-luna, now openai-codex/gpt-6-luna). Ask the user to approve the call again. Not retried."
    );
    assert_eq!(calls.count(), 0);
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn an_edit_sends_the_source_and_never_changes_it() {
    let s = session();
    let source = write_png(&images_dir(&s), "img-1.png", 18, 32);
    let before = std::fs::read(&source).unwrap();
    let picked = Picker::new("opencode-go", "grok-4.7");
    let (def, calls) = definition(&picked, Reply::Image(png_bytes(18, 32)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "edit", "prompt": "make the sky blue, keep the fox", "source_image": "img-1", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    assert!(
        bg.placeholder.contains("img-2.jpg"),
        "the reserved name: {}",
        bg.placeholder
    );

    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    assert_eq!(result.details["action"], json!("edit"));
    assert!(
        images_dir(&s).join("img-2.png").is_file(),
        "the real type is png"
    );
    assert_eq!(
        std::fs::read(&source).unwrap(),
        before,
        "the source is not changed"
    );

    let call = calls.last();
    let Message::User(user) = call.context.messages.last().expect("a user message") else {
        panic!("the request has a user message");
    };
    let UserContent::Blocks(blocks) = &user.content else {
        panic!("an edit sends blocks");
    };
    let Content::Image(image) = &blocks[0] else {
        panic!("the image comes first");
    };
    assert_eq!(image.media_type, "image/png");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&image.data)
        .unwrap();
    assert!(decoded.starts_with(b"\x89PNG"), "the source image is sent");
    let Content::Text(text) = &blocks[1] else {
        panic!("the text follows");
    };
    assert_eq!(
        text.text,
        "make the sky blue, keep the fox\n\nAspect ratio: 9:16 (tall)."
    );
}

#[test]
fn the_request_follows_the_model_flags_and_has_a_fresh_session() {
    let s = session();
    let (def, calls) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "create", "prompt": "a fox", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");

    let call = calls.last();
    assert_eq!(call.options.max_retries, Some(0));
    assert_eq!(call.options.transport, Some(Transport::Sse));
    assert_eq!(call.options.timeout_ms, Some(240_000));
    assert!(call.options.signal.is_some());
    let session_id = call.options.session_id.clone().expect("a session id");
    assert!(session_id.starts_with("image-"), "{session_id}");

    // gpt-6-luna follows sizes and forces the tool.
    let body =
        json!({"parallel_tool_calls": true, "tools": [], "tool_choice": "none", "input": []});
    let hook = call.options.on_payload.as_ref();
    let shaped = hoocode_runtime::block_on_entry(OnPayload::apply(hook, body, &call.model));
    assert_eq!(
        shaped["tools"],
        json!([{"type": "image_generation", "size": "1024x1824"}])
    );
    assert_eq!(shaped["tool_choice"], json!({"type": "image_generation"}));
    assert!(shaped.get("parallel_tool_calls").is_none());
    assert_eq!(shaped["input"], json!([]));

    let system = call.context.system_prompt.clone();
    assert!(system.contains("image_generation tool exactly once"));
    let Message::User(user) = call.context.messages.last().unwrap() else {
        panic!("a user message");
    };
    assert_eq!(
        user.content,
        UserContent::Text("a fox\n\nAspect ratio: 9:16 (tall).".into())
    );
}

#[test]
fn a_model_without_sizes_gets_no_size_and_auto_choice() {
    let s = session();
    let picked = Picker::new("opencode-go", "gpt-5.6-luna");
    let (def, calls) = definition(&picked, Reply::Image(png_bytes(18, 32)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "create", "prompt": "a fox", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    let call = calls.last();
    let body = json!({"tools": [], "parallel_tool_calls": true});
    let shaped = hoocode_runtime::block_on_entry(OnPayload::apply(
        call.options.on_payload.as_ref(),
        body,
        &call.model,
    ));
    assert_eq!(shaped["tools"], json!([{"type": "image_generation"}]));
    assert_eq!(shaped["tool_choice"], json!("auto"));
}

#[test]
fn a_panic_in_the_run_is_a_failure_and_frees_the_slot() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Panic);
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    assert_eq!(
        error_text(run(&def, &s.ctx, "call-1", &bg.canonical, None)),
        "img-1 failed: the run stopped unexpectedly. Not retried."
    );
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn the_cap_holds_two_and_frees_one_when_a_run_ends() {
    let s = session();
    let (ok, _) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let first = start(&ok, &s.ctx, "call-a", create("one")).expect("first");
    let second = start(&ok, &s.ctx, "call-b", create("two")).expect("second");
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 2);
    assert!(preflight(&ok, &s.ctx, create("three")).is_err());

    run(&ok, &s.ctx, "call-a", &first.canonical, None).expect("first succeeds");
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 1);
    let third = start(&ok, &s.ctx, "call-c", create("three")).expect("a slot is free");
    assert!(third.placeholder.starts_with("img-3 started."));

    let (failing, _) = definition(&picker(), Reply::Error("500 boom".into()));
    run(&failing, &s.ctx, "call-b", &second.canonical, None).expect_err("the second fails");
    assert_eq!(
        running_images(s.ctx.session_file.as_deref()),
        1,
        "a failure frees its slot"
    );
}

#[test]
fn a_panic_frees_its_slot_for_the_cap() {
    let s = session();
    let (reserving, _) = definition(&picker(), Reply::Hang);
    let first = start(&reserving, &s.ctx, "call-a", create("one")).expect("first");
    let _second = start(&reserving, &s.ctx, "call-b", create("two")).expect("second");
    assert!(preflight(&reserving, &s.ctx, create("three")).is_err());

    let (panicking, _) = definition(&picker(), Reply::Panic);
    assert_eq!(
        error_text(run(&panicking, &s.ctx, "call-a", &first.canonical, None)),
        "img-1 failed: the run stopped unexpectedly. Not retried."
    );
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 1);
    let third = start(&reserving, &s.ctx, "call-c", create("three")).expect("a slot is free");
    assert!(third.placeholder.starts_with("img-3 started."));
}

#[test]
fn the_same_call_id_twice_in_one_session_gets_two_ids_and_two_files() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let first = start(&def, &s.ctx, "call_0", create("one")).expect("first");
    let second = start(&def, &s.ctx, "call_0", create("two")).expect("second");
    assert!(
        first.placeholder.starts_with("img-1 started."),
        "{}",
        first.placeholder
    );
    assert!(
        second.placeholder.starts_with("img-2 started."),
        "{}",
        second.placeholder
    );
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 2);
    assert!(
        preflight(&def, &s.ctx, create("three")).is_err(),
        "the cap counts the two reservations"
    );

    let done_first = text_of(&run(&def, &s.ctx, "call_0", &first.canonical, None).expect("one"));
    let done_second = text_of(&run(&def, &s.ctx, "call_0", &second.canonical, None).expect("two"));
    assert!(done_first.starts_with("img-1 done."), "{done_first}");
    assert!(done_second.starts_with("img-2 done."), "{done_second}");
    let mut files: Vec<String> = std::fs::read_dir(images_dir(&s))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    files.sort();
    assert_eq!(files, vec!["img-1.png", "img-2.png"]);
    assert_eq!(running_images(s.ctx.session_file.as_deref()), 0);
}

#[test]
fn the_same_call_id_in_two_sessions_saves_to_each_folder() {
    let (def, _) = definition(&picker(), Reply::Image(png_bytes(18, 32)));
    let a = session();
    let b = session();
    let in_a = start(&def, &a.ctx, "call_0", create("a")).expect("a");
    let in_b = start(&def, &b.ctx, "call_0", create("b")).expect("b");
    assert!(
        in_a.placeholder.starts_with("img-1 started."),
        "{}",
        in_a.placeholder
    );
    assert!(
        in_b.placeholder.starts_with("img-1 started."),
        "{}",
        in_b.placeholder
    );
    run(&def, &a.ctx, "call_0", &in_a.canonical, None).expect("a runs");
    run(&def, &b.ctx, "call_0", &in_b.canonical, None).expect("b runs");
    assert!(images_dir(&a).join("img-1.png").is_file());
    assert!(images_dir(&b).join("img-1.png").is_file());
    assert_eq!(running_images(a.ctx.session_file.as_deref()), 0);
    assert_eq!(running_images(b.ctx.session_file.as_deref()), 0);
}

#[test]
fn an_id_is_not_reused_after_its_run_failed() {
    let s = session();
    let (def, _) = definition(&picker(), Reply::Error("500 boom".into()));
    let first = start(&def, &s.ctx, "call_0", create("one")).expect("first");
    run(&def, &s.ctx, "call_0", &first.canonical, None).expect_err("it fails");
    // Nothing was saved for img-1, so the folder has no file for it. The id is still taken.
    let second = start(&def, &s.ctx, "call_0", create("two")).expect("second");
    assert!(
        second.placeholder.starts_with("img-2 started."),
        "{}",
        second.placeholder
    );
}

#[test]
fn an_edit_of_a_model_that_cannot_edit_is_refused_at_preflight() {
    let s = session();
    write_png(&images_dir(&s), "img-1.png", 8, 8);
    let (def, _) = definition(&picker(), Reply::Text(String::new()));
    let refused = preflight(
        &def,
        &s.ctx,
        json!({"action": "edit", "prompt": "x", "source_image": "img-1"}),
    );
    assert!(refused
        .unwrap_err()
        .contains("is not verified for editing."));
}

#[test]
fn a_call_without_checked_arguments_fails_without_a_slot() {
    let s = session();
    let (def, calls) = definition(&picker(), Reply::Image(png_bytes(8, 8)));
    let error = error_text(run(&def, &s.ctx, "call-1", &json!({"prompt": "x"}), None));
    assert!(error.starts_with("Image failed:"), "{error}");
    assert_eq!(calls.count(), 0);
}

/// An image-only model (a REST endpoint): the ratio is a body field, not words, and a large
/// source is scaled to what the model takes.
#[test]
fn an_image_only_model_gets_the_ratio_as_a_field_and_a_small_source() {
    let s = session();
    write_png(&images_dir(&s), "img-1.png", 1024, 512);
    let mut flux = model(
        "cloudflare-workers-ai",
        "@cf/black-forest-labs/flux-2-klein-4b",
    );
    flux.api = "cloudflare-workers-ai-images".into();
    let picked = picker();
    picked.set(Ok(flux));
    let (def, calls) = definition(&picked, Reply::Image(png_bytes(18, 32)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "edit", "prompt": "make it dusk", "source_image": "img-1", "aspect_ratio": "9:16"}),
    )
    .expect("preflight");
    run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");

    let call = calls.last();
    let shaped = hoocode_runtime::block_on_entry(OnPayload::apply(
        call.options.on_payload.as_ref(),
        json!({"prompt": "make it dusk"}),
        &call.model,
    ));
    assert_eq!(
        shaped,
        json!({"prompt": "make it dusk", "aspect_ratio": "9:16"})
    );
    let Message::User(user) = call.context.messages.last().unwrap() else {
        panic!("a user message");
    };
    let UserContent::Blocks(blocks) = &user.content else {
        panic!("an edit sends blocks");
    };
    let (Content::Image(image), Content::Text(text)) = (&blocks[0], &blocks[1]) else {
        panic!("the image, then the text");
    };
    assert_eq!(text.text, "make it dusk");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&image.data)
        .unwrap();
    let side = |at: usize| u32::from_be_bytes(decoded[at..at + 4].try_into().unwrap());
    assert!(decoded.starts_with(b"\x89PNG"), "still a PNG");
    assert_eq!((side(16), side(20)), (511, 256));
}

/// Agnes made a square of a wide source when the edit named no ratio: the source's ratio is
/// sent now, and a result that still lost the shape says so.
#[test]
fn an_edit_without_a_ratio_sends_the_source_shape_and_warns_when_it_is_lost() {
    let edit = json!({"action": "edit", "prompt": "make it dusk", "source_image": "img-1"});
    for (reply, warns) in [((164, 92), false), ((64, 64), true)] {
        let s = session();
        write_png(&images_dir(&s), "img-1.png", 164, 92);
        let (def, calls) = definition(&agnes(), Reply::Image(png_bytes(reply.0, reply.1)));
        let bg = start(&def, &s.ctx, "call-1", edit.clone()).expect("preflight");
        let text = text_of(&run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok"));
        assert_eq!(
            shaped(&calls.last(), json!({"prompt": "make it dusk"})),
            json!({"prompt": "make it dusk", "aspect_ratio": "16:9"})
        );
        assert_eq!(
            text.ends_with(" The source is 164\u{d7}92, so the result has another shape: the model chose it. Tell the user."),
            warns,
            "{text}"
        );
        assert!(!text.contains("Asked for"), "{text}");
    }
}

/// A 3:1 source is reshaped to the closest ratio, and the result says why.
#[test]
fn a_source_far_from_every_ratio_is_not_reshaped_in_silence() {
    let s = session();
    write_png(&images_dir(&s), "img-1.png", 300, 100);
    let (def, _) = definition(&agnes(), Reply::Image(png_bytes(160, 90)));
    let bg = start(
        &def,
        &s.ctx,
        "call-1",
        json!({"action": "edit", "prompt": "x", "source_image": "img-1"}),
    )
    .expect("preflight");
    let text = text_of(&run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok"));
    assert!(
        text.ends_with(" The source is 300\u{d7}100, so the result has another shape: 16:9 is the closest one the tool has. Tell the user."),
        "{text}"
    );
}

#[test]
fn a_size_reaches_the_request_and_is_absent_when_not_asked() {
    for (size, expected) in [
        (None, json!({"prompt": "a fox"})),
        (Some("4k"), json!({"prompt": "a fox", "size": "4K"})),
    ] {
        let s = session();
        let (def, calls) = definition(&agnes(), Reply::Image(png_bytes(8, 8)));
        let mut args = create("a fox");
        if let Some(size) = size {
            args["size"] = json!(size);
        }
        let bg = start(&def, &s.ctx, "call-1", args).expect("preflight");
        run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
        assert_eq!(shaped(&calls.last(), json!({"prompt": "a fox"})), expected);
    }
}

fn fail_on_quota(health: &std::sync::Arc<FakeHealth>) {
    let s = session();
    let failing = definition_with(
        &picker(),
        Reply::Error("429 daily images used".into()),
        health.clone(),
    );
    let bg = start(&failing, &s.ctx, "call-1", create("a fox")).expect("preflight");
    run(&failing, &s.ctx, "call-1", &bg.canonical, None).expect_err("the quota is used");
}

#[test]
fn after_a_quota_failure_the_next_call_is_refused_before_the_user_is_asked() {
    let health = FakeHealth::new(Duration::from_secs(45));
    fail_on_quota(&health);
    let s = session();
    let def = definition_with(&picker(), Reply::Image(png_bytes(8, 8)), health.clone());
    let refused = preflight(&def, &s.ctx, create("a fox")).expect_err("refused");
    assert!(
        refused.starts_with("opencode-go/gpt-6-luna just refused a 1K image: quota or rate limit reached. Provider message: \"429 daily images used\". Nothing was sent. Tell the user. Do not try this size again for 4"),
        "{refused}"
    );
    // Another provider is not held back.
    let other = definition_with(&agnes(), Reply::Text(String::new()), health);
    assert!(preflight(&other, &s.ctx, create("a fox")).is_ok());
}

#[test]
fn a_limit_on_one_size_leaves_the_others_open() {
    let health = FakeHealth::new(Duration::from_secs(45));
    let s = session();
    let sized = |size: &str| {
        let mut args = create("a fox");
        args["size"] = json!(size);
        args
    };
    let failing = definition_with(
        &agnes(),
        Reply::Error("429 rate_limit_exceeded".into()),
        health.clone(),
    );
    let bg = start(&failing, &s.ctx, "call-1", sized("4K")).expect("preflight");
    run(&failing, &s.ctx, "call-1", &bg.canonical, None).expect_err("limited");

    let def = definition_with(&agnes(), Reply::Image(png_bytes(8, 8)), health);
    assert!(preflight(&def, &s.ctx, sized("4K")).is_err());
    assert!(preflight(&def, &s.ctx, sized("2K")).is_ok());
    // No size is 1K. One that works does not clear the 4K limit.
    let bg = start(&def, &s.ctx, "call-2", create("a fox")).expect("preflight");
    run(&def, &s.ctx, "call-2", &bg.canonical, None).expect("ok");
    assert!(preflight(&def, &s.ctx, sized("4K")).is_err());
}

#[test]
fn a_quota_limit_ends_after_its_time() {
    let health = FakeHealth::new(Duration::ZERO);
    fail_on_quota(&health);
    let s = session();
    let def = definition_with(&picker(), Reply::Text(String::new()), health);
    assert!(preflight(&def, &s.ctx, create("a fox")).is_ok());
}

#[test]
fn an_image_that_works_clears_the_limit_and_other_failures_set_none() {
    let health = FakeHealth::new(Duration::from_secs(45));
    let s = session();
    let def = definition_with(&picker(), Reply::Image(png_bytes(8, 8)), health.clone());
    // Approved before the limit was known, so it still runs.
    let approved = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    fail_on_quota(&health);
    assert!(preflight(&def, &s.ctx, create("two")).is_err());
    run(&def, &s.ctx, "call-1", &approved.canonical, None).expect("ok");
    assert!(preflight(&def, &s.ctx, create("two")).is_ok());

    let broken = definition_with(&picker(), Reply::Error("500 boom".into()), health);
    let bg = start(&broken, &s.ctx, "call-2", create("three")).expect("preflight");
    run(&broken, &s.ctx, "call-2", &bg.canonical, None).expect_err("fails");
    assert!(preflight(&broken, &s.ctx, create("four")).is_ok());
}

#[test]
fn the_usage_a_provider_reports_is_in_the_details() {
    let s = session();
    let inner = fake_stream(Reply::Image(png_bytes(8, 8))).0;
    let reporting: hoocode_code_tool_image::ImageStreamFn = std::sync::Arc::new(
        move |model: Model, context: Context, options: SimpleStreamOptions| {
            let mut answer = inner(model, context, options)
                .expect("it starts")
                .result_blocking();
            answer.usage.output = 1200;
            answer.usage.total_tokens = 1200;
            let stream = hoocode_ai_stream::create_assistant_message_event_stream();
            stream.end(Some(answer));
            Ok(stream)
        },
    );
    let def =
        hoocode_code_tool_image::create_image_tool_definition(options(&picker(), reporting, None));
    let bg = start(&def, &s.ctx, "call-1", create("a fox")).expect("preflight");
    let result = run(&def, &s.ctx, "call-1", &bg.canonical, None).expect("ok");
    assert_eq!(result.details["usage"]["output"], json!(1200));
    assert_eq!(result.details["usage"]["totalTokens"], json!(1200));
}
