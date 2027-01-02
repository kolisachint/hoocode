//! Which model an agent runs on ([`select_model`]).
//!
//! The person chooses in `/model`: one model for the main chat, and one for
//! each kind of work (a [`Job`]) that should run on another. An agent runs on
//! the model of its job, or on the main chat's model when the job has none.
//! Nothing is picked by price or by name: an agent never runs on a model that
//! the person did not choose.

use hoocode_ai_types::{Model, ThinkingLevel};
use hoocode_code_models::{clamp_effort, match_scoped_model, parse_thinking_level, ResolvedScoped};
use hoocode_code_settings::Job;

/// What a dispatch asks for, and what its agent definition and the dispatching
/// session offer. The pool fills `pin` from the agent definition itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRequest {
    /// The Agent tool's `model`: a job, or the name of a model the person chose.
    pub ask: Option<String>,
    /// The Agent tool's `effort`: a thinking level name.
    pub effort: Option<String>,
    /// The agent definition's `model:`. A default, not a pin: an explicit `ask`
    /// beats it. `inherit` and an empty value are `None`.
    pub pin: Option<String>,
    /// The dispatching session's own model (`provider/id`).
    pub inherited: Option<String>,
    /// The main chat's model, when the dispatching session is itself an agent.
    /// `None`: `inherited` is the main chat's.
    pub tier_base: Option<String>,
}

/// The model a dispatch runs on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ModelSelection {
    /// `provider/id` for `--model`. `None` only when the main chat's model is
    /// not known and nothing else applies: the child then uses its own default.
    pub model: Option<String>,
    /// The short name of `model`, when the person gave it one.
    pub alias: Option<String>,
    /// The thinking level for `--thinking`: the explicit `effort`, else the one
    /// chosen with the model, clamped to `model`.
    pub effort: Option<ThinkingLevel>,
    /// Why the run is not on the model that was asked for.
    pub note: Option<String>,
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn model_ref(model: &Model) -> String {
    format!("{}/{}", model.provider, model.id)
}

/// A pick before effort is applied.
#[derive(Default)]
struct Pick<'a> {
    model: Option<String>,
    alias: Option<String>,
    /// The effort chosen with the model.
    effort: Option<ThinkingLevel>,
    /// The model the effort is clamped to, when it is known.
    info: Option<&'a Model>,
}

/// The models the person chose, and the main chat's.
struct Chosen<'a> {
    main: Option<&'a str>,
    available: &'a [Model],
    scope: &'a [ResolvedScoped],
}

impl<'a> Chosen<'a> {
    fn scoped(scoped: &'a ResolvedScoped) -> Pick<'a> {
        Pick {
            model: Some(model_ref(&scoped.model)),
            alias: scoped.alias.clone(),
            effort: scoped.effort.clone(),
            info: Some(&scoped.model),
        }
    }

    fn by_ref(&self, reference: &str) -> Pick<'a> {
        Pick {
            model: Some(reference.to_string()),
            info: self.available.iter().find(|m| model_ref(m) == reference),
            ..Pick::default()
        }
    }

    /// The main chat's model. Its own effort goes to the child by other means.
    fn main(&self) -> Pick<'a> {
        self.main.map(|m| self.by_ref(m)).unwrap_or_default()
    }

    fn job(&self, job: Job) -> Pick<'a> {
        self.scope
            .iter()
            .find(|s| s.category.map(Job::of) == Some(job))
            .map_or_else(|| self.main(), Self::scoped)
    }

    /// A job, or a model the person chose, by any of its names.
    fn named(&self, name: &str) -> Option<Pick<'a>> {
        if let Some(job) = Job::parse(name) {
            return Some(self.job(job));
        }
        if let Ok(scoped) = match_scoped_model(name, self.scope) {
            return Some(Self::scoped(scoped));
        }
        let main = self.main?;
        let id = main.split_once('/').map_or(main, |(_, id)| id);
        (name == main || name == id).then(|| self.main())
    }

    /// An agent file's `model:`. When the person chose no models in `/model`,
    /// the file's own choice stands.
    fn pinned(&self, pin: &str) -> Option<Pick<'a>> {
        if let Some(pick) = self.named(pin) {
            return Some(pick);
        }
        if !self.scope.is_empty() {
            return None;
        }
        if self.available.is_empty() {
            return Some(self.by_ref(pin));
        }
        self.available
            .iter()
            .find(|m| m.id == pin || model_ref(m) == pin)
            .map(|m| self.by_ref(&model_ref(m)))
    }
}

/// Chooses the model and effort for one dispatch: what was asked for, else the
/// agent's own `model:`, else the main chat's model. A name that is none of the
/// person's models does not stop the run: it goes to the main chat's model and
/// `note` says so.
pub fn select_model(
    request: &ModelRequest,
    available: &[Model],
    scope: &[ResolvedScoped],
) -> ModelSelection {
    let chosen = Chosen {
        main: non_empty(request.tier_base.as_deref())
            .or_else(|| non_empty(request.inherited.as_deref())),
        available,
        scope,
    };
    let mut note = None;
    let asked = non_empty(request.ask.as_deref()).and_then(|ask| {
        let pick = chosen.named(ask);
        if pick.is_none() {
            note = Some(format!(
                "{ask} is not a model the user chose in /model, so it was not used"
            ));
        }
        pick
    });
    let pick = asked.unwrap_or_else(|| {
        let Some(pin) = non_empty(request.pin.as_deref()) else {
            return chosen.main();
        };
        chosen.pinned(pin).unwrap_or_else(|| {
            let missed = format!("the agent's model {pin} is not one the user chose in /model");
            note = Some(match note.take() {
                Some(first) => format!("{first}; {missed}"),
                None => missed,
            });
            chosen.main()
        })
    });
    let explicit = non_empty(request.effort.as_deref()).and_then(parse_thinking_level);
    let level = explicit.or(pick.effort);
    ModelSelection {
        effort: match (level, pick.info) {
            (Some(level), Some(model)) => Some(clamp_effort(level, model)),
            (level, _) => level,
        },
        model: pick.model,
        alias: pick.alias,
        note,
    }
}
