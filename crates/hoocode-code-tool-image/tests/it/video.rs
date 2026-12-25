//! The `Video` tool against a fake provider: the record before the create, one create call
//! whatever happens, resume, and what each failure tells the model.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hoocode_agent_types::{AgentToolCall, AgentToolResult};
use hoocode_ai_types::{
    AbortSignal, Model, SignedUrl, VideoCost, VideoError, VideoJob, VideoPoll, VideoRequest,
    VideoState,
};
use hoocode_code_tool_api::{ToolDefinition, ToolError, ToolOrigin};
use hoocode_code_tool_image::video::{
    create_video_tool_definition, interrupted_notice, running_videos, Pending, Timing,
    VideoBackend, VideoToolOptions,
};
use serde_json::{json, Value};

use crate::common::{
    error_text, images_dir, model, preflight, session, text_of, write_png, Picker, Session,
};

const SIGNED: &str = "https://cdn.test/v.mp4?sig=s3cret";

fn mp4() -> Vec<u8> {
    b"\0\0\0\x18ftypisom-video-bytes".to_vec()
}

fn queued() -> Result<VideoPoll, VideoError> {
    Ok(VideoPoll {
        state: VideoState::Rendering,
        cost: Some(VideoCost::Credits(120)),
    })
}

fn complete() -> Result<VideoPoll, VideoError> {
    Ok(VideoPoll {
        state: VideoState::Complete {
            url: SignedUrl(SIGNED.into()),
        },
        cost: Some(VideoCost::Credits(120)),
    })
}

#[derive(Default)]
struct Fake {
    estimate: Option<VideoCost>,
    create_error: Option<VideoError>,
    /// Fired by the create call, as a user who stops while it is in flight.
    abort_in_create: Mutex<Option<AbortSignal>>,
    /// The record folder, read while the create call runs.
    records: Mutex<Option<PathBuf>>,
    seen_at_create: Mutex<Option<Value>>,
    /// Makes the record unwritable while the create call runs.
    break_record: bool,
    /// Then "rendering" for ever.
    polls: Mutex<VecDeque<Result<VideoPoll, VideoError>>>,
    download: Option<Vec<u8>>,
    download_error: Option<VideoError>,
    creates: AtomicUsize,
    poll_count: AtomicUsize,
    requests: Mutex<Vec<VideoRequest>>,
}

struct Backend(Arc<Fake>);

fn ready<T: Send + 'static>(value: Result<T, VideoError>) -> Pending<T> {
    Box::pin(std::future::ready(value))
}

impl VideoBackend for Backend {
    fn estimate(&self, _: Model, _: VideoRequest, _: bool) -> Pending<Option<VideoCost>> {
        match self.0.estimate {
            Some(cost) => ready(Ok(Some(cost))),
            None => ready(Err(VideoError::refused("HTTP 500: no estimate"))),
        }
    }

    fn create(&self, _: Model, request: VideoRequest, _: AbortSignal) -> Pending<VideoJob> {
        let fake = &self.0;
        fake.creates.fetch_add(1, Ordering::SeqCst);
        if let Some(dir) = fake.records.lock().unwrap().as_ref() {
            *fake.seen_at_create.lock().unwrap() = std::fs::read(dir.join("vid-1.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        }
        fake.requests.lock().unwrap().push(request);
        if let (true, Some(dir)) = (fake.break_record, fake.records.lock().unwrap().as_ref()) {
            let record = dir.join("vid-1.json");
            std::fs::remove_file(&record).expect("record");
            std::fs::create_dir_all(record.join("taken")).expect("dir");
        }
        if let Some(signal) = fake.abort_in_create.lock().unwrap().as_ref() {
            signal.abort();
        }
        ready(match &fake.create_error {
            Some(error) => Err(error.clone()),
            None => Ok(VideoJob {
                id: "job_1".into(),
                cost: Some(VideoCost::Credits(120)),
            }),
        })
    }

    fn poll(&self, _: Model, job_id: String) -> Pending<VideoPoll> {
        assert_eq!(job_id, "job_1");
        self.0.poll_count.fetch_add(1, Ordering::SeqCst);
        ready(
            self.0
                .polls
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(queued),
        )
    }

    fn download(&self, url: SignedUrl) -> Pending<Vec<u8>> {
        assert_eq!(url.0, SIGNED);
        match &self.0.download_error {
            Some(error) => ready(Err(error.clone())),
            None => ready(Ok(self.0.download.clone().unwrap_or_else(mp4))),
        }
    }
}

fn video_picker() -> Picker {
    Picker::new("magic-hour", "ltx-2.5")
}

fn tool(fake: &Arc<Fake>, wait: Duration) -> ToolDefinition {
    let picker = video_picker();
    create_video_tool_definition(VideoToolOptions {
        resolve_model: Arc::new(move || picker.0.lock().unwrap().clone()),
        find_model: Arc::new(|provider, id| Ok(model(provider, id))),
        backend: Arc::new(Backend(fake.clone())),
        rows: None,
        timing: Timing {
            first_poll: Duration::from_millis(2),
            max_poll: Duration::from_millis(5),
            wait,
        },
    })
}

fn videos(session: &Session) -> PathBuf {
    session.root.path().join("session").join("videos")
}

fn record(session: &Session, n: u32) -> Value {
    let bytes = std::fs::read(videos(session).join(format!("vid-{n}.json"))).expect("record");
    serde_json::from_slice(&bytes).expect("json")
}

/// Preflight, placeholder and execute, as the loop runs them.
fn call(
    def: &ToolDefinition,
    session: &Session,
    id: &str,
    args: Value,
    signal: Option<AbortSignal>,
) -> Result<AgentToolResult, ToolError> {
    let canonical = preflight(def, &session.ctx, args)?;
    let tool_call = AgentToolCall {
        id: id.into(),
        name: "Video".into(),
        arguments: canonical.clone(),
        origin: ToolOrigin::BuiltIn,
    };
    let text = (def.background_placeholder.as_ref().unwrap())(&tool_call, Some(&session.ctx))
        .expect("placeholder");
    assert!(text.starts_with("vid-"), "{text}");
    (def.execute)(id.into(), canonical, signal, None, Some(&session.ctx))
}

fn create(prompt: &str) -> Value {
    json!({"action": "create", "prompt": prompt})
}

fn resume(id: &str) -> Value {
    json!({"action": "resume", "video": id})
}

const LONG: Duration = Duration::from_secs(20);

#[test]
fn preflight_gives_canonical_arguments_with_the_estimate_or_without_it() {
    let session = session();
    let fake = Arc::new(Fake {
        estimate: Some(VideoCost::Credits(120)),
        ..Default::default()
    });
    let canonical = preflight(&tool(&fake, LONG), &session.ctx, create("a fox")).unwrap();
    assert_eq!(
        canonical,
        json!({
            "action": "create", "prompt": "a fox", "seconds": 5, "resolution": "480p",
            "aspect_ratio": "16:9", "model": "magic-hour/ltx-2.5", "estimate": "120 credits",
        })
    );
    let unknown = Arc::new(Fake::default());
    let canonical = preflight(&tool(&unknown, LONG), &session.ctx, create("a fox")).unwrap();
    assert!(
        canonical.get("estimate").is_none(),
        "unknown cost does not block"
    );
}

#[test]
fn preflight_refuses_bad_values_and_says_the_fix() {
    let session = session();
    let def = tool(&Arc::new(Fake::default()), LONG);
    let refuse = |args: Value| preflight(&def, &session.ctx, args).unwrap_err();
    let err = refuse(json!({"action": "create", "prompt": "a", "seconds": 11, "duration": 3}));
    assert!(err.contains("seconds must be 1 to 10"), "{err}");
    assert!(err.contains("Use seconds."), "{err}");
    let err = refuse(json!({"action": "create", "prompt": "a", "aspect_ratio": "1:1"}));
    assert!(err.contains("not verified"), "{err}");
    let err = refuse(json!({"action": "create", "prompt": " "}));
    assert!(err.contains("prompt is empty"), "{err}");
    let err = refuse(json!({"action": "make"}));
    assert!(err.contains("\"create\" or \"resume\""), "{err}");
    let err = refuse(resume("vid-9"));
    assert!(err.contains("no unfinished video"), "{err}");
}

#[test]
fn a_source_image_is_an_id_or_a_path_and_drops_the_shape() {
    let session = session();
    let png = write_png(&images_dir(&session), "img-1.png", 8, 8);
    let fake = Arc::new(Fake {
        polls: Mutex::new([complete()].into()),
        ..Default::default()
    });
    let def = tool(&fake, LONG);
    let err = preflight(
        &def,
        &session.ctx,
        json!({"action": "create", "prompt": "a", "source_image": "img-1", "aspect_ratio": "16:9"}),
    )
    .unwrap_err();
    assert!(err.contains("Leave aspect_ratio out"), "{err}");
    let args = json!({"action": "create", "prompt": "it runs", "source_image": "img-1"});
    let canonical = preflight(&def, &session.ctx, args.clone()).unwrap();
    assert_eq!(
        canonical["source_image"],
        json!(png.canonicalize().unwrap().to_string_lossy())
    );
    assert!(canonical.get("aspect_ratio").is_none());
    call(&def, &session, "c1", args, None).expect("made");
    let sent = fake.requests.lock().unwrap().remove(0);
    let source = sent.source.expect("the picture");
    assert_eq!(source.media_type, "image/png");
    assert_eq!(source.bytes, std::fs::read(&png).unwrap());
    assert_eq!(sent.aspect_ratio, None);
}

#[test]
fn the_record_is_on_disk_before_the_create_and_the_file_after_it() {
    let session = session();
    let fake = Arc::new(Fake {
        polls: Mutex::new([queued(), complete()].into()),
        ..Default::default()
    });
    *fake.records.lock().unwrap() = Some(videos(&session));
    let result = call(&tool(&fake, LONG), &session, "c1", create("a fox"), None).expect("made");
    let at_create = fake.seen_at_create.lock().unwrap().clone().expect("record");
    assert_eq!(at_create["state"], "creating");
    assert_eq!(
        at_create["idempotencyKey"],
        fake.requests.lock().unwrap()[0].idempotency_key
    );

    let path = videos(&session).join("vid-1.mp4");
    assert_eq!(std::fs::read(&path).unwrap(), mp4());
    let text = text_of(&result);
    assert!(text.starts_with("vid-1 done. Saved to "), "{text}");
    assert!(text.contains("Charged 120 credits."), "{text}");
    let saved = record(&session, 1);
    assert_eq!(saved["state"], "saved");
    assert_eq!(saved["jobId"], "job_1");
    for text in [text, saved.to_string(), result.details.to_string()] {
        assert!(!text.contains("sig="), "{text}");
    }
    assert_eq!(running_videos(session.ctx.session_file.as_deref()), 0);
}

#[test]
fn a_timeout_keeps_the_job_and_resume_fetches_it_with_one_create() {
    let session = session();
    let fake = Arc::new(Fake::default());
    let err = error_text(call(
        &tool(&fake, Duration::from_millis(30)),
        &session,
        "c1",
        create("a fox"),
        None,
    ));
    assert!(err.starts_with("vid-1 stopped: "), "{err}");
    assert!(err.contains("The job continues at the provider"), "{err}");
    assert!(err.contains("you were charged 120 credits"), "{err}");
    assert!(
        err.contains("action \"resume\" and video \"vid-1\""),
        "{err}"
    );
    assert_eq!(record(&session, 1)["state"], "created");

    // A new definition, as after a restart: only the record on disk is known.
    fake.polls.lock().unwrap().push_back(complete());
    let file = session.ctx.session_file.as_deref();
    let notice = interrupted_notice(file).expect("a charged job is waiting");
    assert!(notice.starts_with("Unfinished video: vid-1."), "{notice}");

    let def = tool(&fake, LONG);
    let canonical = preflight(&def, &session.ctx, resume("vid-1")).unwrap();
    let again_call = AgentToolCall {
        id: "c2".into(),
        name: "Video".into(),
        arguments: canonical.clone(),
        origin: ToolOrigin::BuiltIn,
    };
    let text = (def.background_placeholder.as_ref().unwrap())(&again_call, Some(&session.ctx))
        .expect("placeholder");
    assert!(
        text.contains("already paid for; nothing new is charged"),
        "{text}"
    );
    assert!(!text.contains("started"), "{text}");
    assert_eq!(interrupted_notice(file), None, "it is being waited for");
    let result =
        (def.execute)("c2".into(), canonical, None, None, Some(&session.ctx)).expect("fetched");
    assert_eq!(interrupted_notice(file), None, "saved");
    assert!(text_of(&result).starts_with("vid-1 done."));
    assert_eq!(fake.creates.load(Ordering::SeqCst), 1);
    let again = preflight(&tool(&fake, LONG), &session.ctx, resume("vid-1")).unwrap_err();
    assert!(again.contains("already saved"), "{again}");
}

#[test]
fn an_abort_during_the_create_still_saves_the_job_id() {
    let session = session();
    let abort = AbortSignal::new();
    let fake = Arc::new(Fake::default());
    *fake.abort_in_create.lock().unwrap() = Some(abort.clone());
    let err = error_text(call(
        &tool(&fake, LONG),
        &session,
        "c1",
        create("a fox"),
        Some(abort),
    ));
    assert!(err.contains("The job continues at the provider"), "{err}");
    assert!(err.contains("charged 120 credits"), "{err}");
    assert_eq!(record(&session, 1)["jobId"], "job_1");
}

#[test]
fn an_abort_before_the_create_sends_nothing() {
    let session = session();
    let abort = AbortSignal::new();
    abort.abort();
    let fake = Arc::new(Fake::default());
    let err = error_text(call(
        &tool(&fake, LONG),
        &session,
        "c1",
        create("a fox"),
        Some(abort),
    ));
    assert!(err.contains("Nothing was generated or charged"), "{err}");
    assert_eq!(fake.creates.load(Ordering::SeqCst), 0);
    assert!(!videos(&session).join("vid-1.json").exists());
}

#[test]
fn a_lost_create_reply_is_never_sent_again_or_resumed() {
    let session = session();
    let fake = Arc::new(Fake {
        create_error: Some(VideoError {
            message: "connection to the video provider failed: reset".into(),
            may_have_created: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    let def = tool(&fake, LONG);
    let err = error_text(call(&def, &session, "c1", create("a fox"), None));
    assert!(err.contains("It may have been charged"), "{err}");
    assert_eq!(record(&session, 1)["state"], "creating");
    assert_eq!(fake.creates.load(Ordering::SeqCst), 1);
    let resumed = preflight(&def, &session.ctx, resume("vid-1")).unwrap_err();
    assert!(resumed.contains("cannot be resumed"), "{resumed}");
    assert!(resumed.contains("Magic Hour library"), "{resumed}");
    assert!(err.contains("Magic Hour library"), "{err}");
}

#[test]
fn a_refused_create_and_a_failed_job_say_what_happened() {
    let session = session();
    let refused = Arc::new(Fake {
        create_error: Some(VideoError::refused("HTTP 402: insufficient credits")),
        ..Default::default()
    });
    let err = error_text(call(
        &tool(&refused, LONG),
        &session,
        "c1",
        create("a fox"),
        None,
    ));
    assert!(err.contains("No video was made"), "{err}");
    assert!(err.contains("Do not try again now"), "{err}");
    assert_eq!(record(&session, 1)["state"], "failed");

    let failing = Arc::new(Fake {
        polls: Mutex::new(
            [
                Err(VideoError {
                    message: "HTTP 503".into(),
                    transient: true,
                    ..Default::default()
                }),
                Ok(VideoPoll {
                    state: VideoState::Failed("gpu fell over".into()),
                    cost: Some(VideoCost::Credits(0)),
                }),
            ]
            .into(),
        ),
        ..Default::default()
    });
    let err = error_text(call(
        &tool(&failing, LONG),
        &session,
        "c2",
        create("a fox"),
        None,
    ));
    assert!(err.starts_with("vid-2 failed: "), "{err}");
    assert!(err.contains("gpu fell over"), "{err}");
    assert!(err.contains("charged 0 credits"), "{err}");
    assert_eq!(record(&session, 2)["state"], "failed");
    assert_eq!(failing.poll_count.load(Ordering::SeqCst), 2);
}

#[test]
fn a_file_that_is_not_an_mp4_is_not_saved_and_can_be_fetched_again() {
    let session = session();
    let fake = Arc::new(Fake {
        polls: Mutex::new([complete()].into()),
        download: Some(b"<html>".to_vec()),
        ..Default::default()
    });
    let err = error_text(call(
        &tool(&fake, LONG),
        &session,
        "c1",
        create("a fox"),
        None,
    ));
    assert!(err.contains("not an MP4"), "{err}");
    assert!(!videos(&session).join("vid-1.mp4").exists());
    assert_eq!(record(&session, 1)["state"], "created");
}

#[test]
fn one_video_at_a_time() {
    let session = session();
    let fake = Arc::new(Fake::default());
    let def = tool(&fake, LONG);
    let canonical = preflight(&def, &session.ctx, create("a fox")).unwrap();
    let first = AgentToolCall {
        id: "c1".into(),
        name: "Video".into(),
        arguments: canonical,
        origin: ToolOrigin::BuiltIn,
    };
    (def.background_placeholder.as_ref().unwrap())(&first, Some(&session.ctx)).unwrap();
    let err = preflight(&def, &session.ctx, create("another")).unwrap_err();
    assert!(err.contains("already being made"), "{err}");
}

#[test]
fn a_job_id_that_cannot_be_saved_is_still_polled_and_shown() {
    let session = session();
    let fake = Arc::new(Fake {
        break_record: true,
        ..Default::default()
    });
    *fake.records.lock().unwrap() = Some(videos(&session));
    let err = error_text(call(
        &tool(&fake, Duration::from_millis(30)),
        &session,
        "c1",
        create("a fox"),
        None,
    ));
    assert!(err.contains("the job id is job_1"), "{err}");
    assert!(!err.contains("action \"resume\""), "{err}");
    assert!(fake.poll_count.load(Ordering::SeqCst) > 0);
}

#[test]
fn a_linked_source_is_named_by_its_real_path_and_a_changed_one_is_not_uploaded() {
    let session = session();
    let real = write_png(&images_dir(&session), "img-1.png", 8, 8);
    let fake = Arc::new(Fake::default());
    let def = tool(&fake, LONG);
    #[cfg(unix)]
    {
        let link = session.root.path().join("harmless.png");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let args = json!({"action": "create", "prompt": "a", "source_image": "harmless.png"});
        let canonical = preflight(&def, &session.ctx, args).unwrap();
        assert_eq!(
            canonical["source_image"],
            json!(real.canonicalize().unwrap().to_string_lossy())
        );
    }
    let args = json!({"action": "create", "prompt": "a", "source_image": "img-1"});
    let canonical = preflight(&def, &session.ctx, args).unwrap();
    write_png(&images_dir(&session), "img-1.png", 9, 9);
    let err = error_text((def.execute)(
        "c1".into(),
        canonical,
        None,
        None,
        Some(&session.ctx),
    ));
    assert!(err.contains("changed after approval"), "{err}");
    assert_eq!(fake.creates.load(Ordering::SeqCst), 0);
}

#[test]
fn a_finished_video_that_cannot_be_downloaded_is_not_said_to_be_still_running() {
    for (transient, says) in [(true, "action \"resume\""), (false, "Magic Hour library")] {
        let session = session();
        let fake = Arc::new(Fake {
            polls: Mutex::new([complete(), complete(), complete()].into()),
            download_error: Some(VideoError {
                message: "video download failed: HTTP 000".into(),
                transient,
                ..Default::default()
            }),
            ..Default::default()
        });
        let err = error_text(call(&tool(&fake, LONG), &session, "c1", create("a"), None));
        assert!(
            err.contains("finished but could not be downloaded"),
            "{err}"
        );
        assert!(!err.contains("continues"), "{err}");
        assert!(err.contains(says), "{err}");
        assert_eq!(err.contains("action \"resume\""), transient, "{err}");
        // A permanent failure is not offered again, but can still be asked for.
        let file = session.ctx.session_file.as_deref();
        assert_eq!(interrupted_notice(file).is_some(), transient);
        assert!(preflight(&tool(&fake, LONG), &session.ctx, resume("vid-1")).is_ok());
    }
}

#[test]
fn a_deadline_after_the_job_completed_does_not_say_it_continues() {
    let session = session();
    let fake = Arc::new(Fake {
        polls: Mutex::new([complete()].into()),
        download_error: Some(VideoError {
            message: "video download failed: HTTP 503".into(),
            transient: true,
            ..Default::default()
        }),
        ..Default::default()
    });
    // The download fails, then the polls say "rendering" until the deadline.
    let def = tool(&fake, Duration::from_millis(40));
    let err = error_text(call(&def, &session, "c1", create("a"), None));
    assert!(
        err.contains("finished but could not be downloaded"),
        "{err}"
    );
    assert!(!err.contains("continues"), "{err}");
}
