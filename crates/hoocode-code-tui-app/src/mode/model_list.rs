//! The saved model list (`scopedModels`) as `/model` edits it: one entry for
//! each kind of work, and the main chat's model so that a new session and the
//! cycle key stay on it. Entries the person wrote by hand stay.

use hoocode_ai_types::Model;
use hoocode_code_models::resolve_scoped_models;
use hoocode_code_settings::{ImageUse, Job, ScopedModel, VideoUse};

/// `provider/id`.
pub(super) fn reference(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

fn entry(model: &str) -> ScopedModel {
    ScopedModel {
        model: model.to_string(),
        effort: None,
        category: None,
        alias: None,
        image: None,
        video: None,
    }
}

fn is_glob(entry: &ScopedModel) -> bool {
    entry.model.contains(['*', '?', '['])
}

fn has_job(entry: &ScopedModel, job: Job) -> bool {
    entry.category.map(Job::of) == Some(job)
}

/// A plain chat entry: it says only that the model is in the list.
fn is_plain(entry: &ScopedModel) -> bool {
    *entry == self::entry(&entry.model) && !is_glob(entry)
}

/// The entry that holds `job`'s model: the first, as an agent's model is found.
pub(super) fn job_entry(saved: &[ScopedModel], job: Job) -> Option<&ScopedModel> {
    saved.iter().find(|e| has_job(e, job))
}

/// The list with no model for `job`. An entry that was there for the job alone
/// goes; one that does more (a glob, an alias, the image model, the main
/// chat's model) keeps the rest.
pub(super) fn without_job(saved: &[ScopedModel], job: Job, main: Option<&str>) -> Vec<ScopedModel> {
    let mut out: Vec<ScopedModel> = Vec::new();
    for old in saved {
        if !has_job(old, job) {
            out.push(old.clone());
            continue;
        }
        let kept = ScopedModel {
            category: None,
            ..old.clone()
        };
        if is_glob(old) || old.alias.is_some() {
            out.push(kept);
        } else if main == Some(old.model.as_str()) {
            if !saved.iter().any(|e| is_plain(e) && e.model == old.model) {
                out.push(ScopedModel {
                    effort: None,
                    ..kept
                });
            }
        } else if old.image.is_some() {
            out.push(ScopedModel {
                image: Some(ImageUse::Only),
                ..entry(&old.model)
            });
        }
    }
    // The main chat's model alone is the same as no list.
    let mut chat = out.iter().filter(|e| e.is_chat());
    if let (Some(only), None) = (chat.next(), chat.next()) {
        if is_plain(only) && main == Some(only.model.as_str()) {
            out.retain(|e| !e.is_chat());
        }
    }
    out
}

/// The list with `model` for `job`, at `effort`.
pub(super) fn with_job(
    saved: &[ScopedModel],
    job: Job,
    model: &str,
    effort: Option<String>,
    main: Option<&str>,
    available: &[Model],
) -> Vec<ScopedModel> {
    let mut out = without_job(saved, job, main);
    out.push(ScopedModel {
        effort,
        category: Some(job.category()),
        ..entry(model)
    });
    with_main(&out, None, main, available)
}

/// The list with `effort` on the entry of `job`.
pub(super) fn with_effort(
    saved: &[ScopedModel],
    job: Job,
    effort: Option<String>,
) -> Vec<ScopedModel> {
    let mut out = saved.to_vec();
    if let Some(entry) = out.iter_mut().find(|e| has_job(e, job)) {
        entry.effort = effort;
    }
    out
}

/// The list with the main chat's model in it. `old` is the model the chat had:
/// its entry makes way when it is the only plain one, so the list does not grow
/// with every switch. An empty list is every model, and stays empty.
pub(super) fn with_main(
    saved: &[ScopedModel],
    old: Option<&str>,
    main: Option<&str>,
    available: &[Model],
) -> Vec<ScopedModel> {
    let mut out = saved.to_vec();
    let Some(main) = main else {
        return out;
    };
    if !out.iter().any(ScopedModel::is_chat) {
        return out;
    }
    let listed = resolve_scoped_models(&out, available)
        .iter()
        .any(|r| reference(&r.model) == main);
    if listed {
        return out;
    }
    let plain: Vec<usize> = (0..out.len()).filter(|i| is_plain(&out[*i])).collect();
    match plain[..] {
        [at] if old == Some(out[at].model.as_str()) => out[at] = entry(main),
        _ => out.insert(0, entry(main)),
    }
    out
}

/// The list with `model` as the one picture model. A model that also chats
/// keeps its chat entry; any other is there for pictures only.
pub(super) fn with_picture(
    saved: &[ScopedModel],
    model: &str,
    available: &[Model],
) -> Vec<ScopedModel> {
    let mut out = without_picture(saved);
    if let Some(existing) = out.iter_mut().find(|e| e.model == model && e.is_chat()) {
        existing.image = Some(ImageUse::Also);
        return out;
    }
    let chats = resolve_scoped_models(&out, available)
        .iter()
        .any(|r| reference(&r.model) == model);
    out.push(ScopedModel {
        image: Some(if chats {
            ImageUse::Also
        } else {
            ImageUse::Only
        }),
        ..entry(model)
    });
    out
}

/// The list with no picture model.
pub(super) fn without_picture(saved: &[ScopedModel]) -> Vec<ScopedModel> {
    saved
        .iter()
        .filter(|e| e.image != Some(ImageUse::Only))
        .map(|e| ScopedModel {
            image: None,
            ..e.clone()
        })
        .collect()
}

/// The list with `model` as the one video model.
pub(super) fn with_video(saved: &[ScopedModel], model: &str) -> Vec<ScopedModel> {
    let mut out = without_video(saved);
    out.retain(|e| e.model != model);
    out.push(ScopedModel {
        video: Some(VideoUse::Only),
        ..entry(model)
    });
    out
}

/// The list with no video model.
pub(super) fn without_video(saved: &[ScopedModel]) -> Vec<ScopedModel> {
    saved
        .iter()
        .filter(|e| e.video.is_none())
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_code_settings::{ModelCategoryName, SettingsManager};
    use serde_json::json;

    const MAIN: Option<&str> = Some("acme/main");

    fn model(id: &str) -> Model {
        serde_json::from_value(json!({
            "id": id, "name": id, "api": "openai-completions", "provider": "acme",
            "baseUrl": "http://x", "contextWindow": 1000, "maxTokens": 100,
        }))
        .unwrap()
    }

    fn available() -> Vec<Model> {
        ["main", "other", "big"].map(model).to_vec()
    }

    fn job(model: &str, job: Job, effort: Option<&str>) -> ScopedModel {
        ScopedModel {
            effort: effort.map(String::from),
            category: Some(job.category()),
            ..entry(model)
        }
    }

    #[test]
    fn a_first_choice_keeps_the_main_chat_on_its_model() {
        let set = with_job(&[], Job::Hard, "acme/big", None, MAIN, &available());
        assert_eq!(
            set,
            [entry("acme/main"), job("acme/big", Job::Hard, None)],
            "a new session and the cycle key start on the main chat's model"
        );
        // Back to none: the list is gone, so every model is in reach again.
        assert!(without_job(&set, Job::Hard, MAIN).is_empty());
    }

    #[test]
    fn a_new_choice_replaces_the_old_one_of_that_work_only() {
        let saved = [
            entry("acme/main"),
            job("acme/other", Job::LookUp, None),
            job("acme/big", Job::Hard, Some("high")),
        ];
        let set = with_job(&saved, Job::LookUp, "acme/big", None, MAIN, &available());
        assert_eq!(
            set,
            [
                entry("acme/main"),
                job("acme/big", Job::Hard, Some("high")),
                job("acme/big", Job::LookUp, None),
            ]
        );
        assert!(SettingsManager::validate_scoped_models(&set).is_ok());
    }

    #[test]
    fn an_older_list_carries_over() {
        // `cheap` and `fast` were two kinds; the first is the one in use, and a
        // new choice replaces both.
        let cheap = ScopedModel {
            category: Some(ModelCategoryName::Cheap),
            ..entry("acme/main")
        };
        let saved = [cheap.clone(), job("acme/other", Job::LookUp, None)];
        assert_eq!(job_entry(&saved, Job::LookUp), Some(&cheap));
        let set = with_job(&saved, Job::LookUp, "acme/big", None, MAIN, &available());
        assert_eq!(
            set,
            [entry("acme/main"), job("acme/big", Job::LookUp, None)]
        );
    }

    #[test]
    fn what_the_person_wrote_by_hand_stays() {
        let named = ScopedModel {
            alias: Some("quick".into()),
            ..job("acme/other", Job::LookUp, Some("low"))
        };
        let glob = job("gone/*", Job::LookUp, None);
        let also = ScopedModel {
            image: Some(ImageUse::Also),
            ..job("acme/big", Job::LookUp, None)
        };
        let left = without_job(&[named.clone(), glob.clone(), also], Job::LookUp, MAIN);
        assert_eq!(
            left,
            [
                ScopedModel {
                    category: None,
                    ..named
                },
                ScopedModel {
                    category: None,
                    ..glob
                },
                ScopedModel {
                    image: Some(ImageUse::Only),
                    ..entry("acme/big")
                },
            ]
        );
    }

    #[test]
    fn the_list_follows_the_main_chat_without_growing() {
        let big = job("acme/big", Job::Hard, None);
        let saved = [entry("acme/main"), big.clone()];
        let moved = with_main(&saved, MAIN, Some("acme/other"), &available());
        assert_eq!(moved, [entry("acme/other"), big.clone()]);
        // A model that is in the list already changes nothing.
        assert_eq!(
            with_main(&saved, MAIN, Some("acme/big"), &available()),
            saved
        );
        // A list of several by hand keeps them all.
        let by_hand = [entry("acme/main"), entry("acme/big")];
        let moved = with_main(&by_hand, MAIN, Some("acme/other"), &available());
        assert_eq!(
            moved,
            [entry("acme/other"), entry("acme/main"), entry("acme/big")]
        );
        // No list is every model.
        assert!(with_main(&[], MAIN, Some("acme/other"), &available()).is_empty());
    }

    #[test]
    fn an_effort_goes_on_the_model_of_that_work() {
        let saved = [entry("acme/main"), job("acme/big", Job::Hard, None)];
        let set = with_effort(&saved, Job::Hard, Some("high".into()));
        assert_eq!(set[1], job("acme/big", Job::Hard, Some("high")));
        assert_eq!(set[0], saved[0]);
    }

    fn picture(model: &str, image: ImageUse) -> ScopedModel {
        ScopedModel {
            image: Some(image),
            ..entry(model)
        }
    }

    #[test]
    fn a_picture_model_never_narrows_the_chat_list() {
        let set = with_picture(&[], "acme/big", &available());
        assert_eq!(set, [picture("acme/big", ImageUse::Only)]);
        assert!(!set.iter().any(ScopedModel::is_chat));
        // One that also chats keeps its chat entry.
        let set = with_picture(&[entry("acme/big")], "acme/big", &available());
        assert_eq!(set, [picture("acme/big", ImageUse::Also)]);
        assert_eq!(without_picture(&set), [entry("acme/big")]);
    }

    #[test]
    fn a_new_picture_model_takes_the_place_of_the_old_one() {
        let saved = [entry("acme/main"), picture("acme/big", ImageUse::Only)];
        let set = with_picture(&saved, "acme/other", &available());
        assert_eq!(
            set,
            [entry("acme/main"), picture("acme/other", ImageUse::Only)]
        );
        assert_eq!(without_picture(&set), [entry("acme/main")]);
    }

    #[test]
    fn a_video_model_is_one_entry_of_its_own() {
        let set = with_video(&with_video(&[entry("acme/main")], "acme/v1"), "acme/v2");
        assert_eq!(set.len(), 2);
        assert_eq!(set[1].model, "acme/v2");
        assert!(set[1].video.is_some());
        assert!(SettingsManager::validate_scoped_models(&set).is_ok());
        assert_eq!(without_video(&set), [entry("acme/main")]);
    }
}
