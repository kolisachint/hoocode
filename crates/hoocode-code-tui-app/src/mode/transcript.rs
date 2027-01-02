//! The chat transcript: rendering messages and tool blocks, streaming, the status and notice
//! rows, and the tool output views.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use crate::status_line::{TurnOutcome, TurnResult};
use hoocode_agent_types::{AgentMessage, BackgroundVerdict, ToolOrigin};
use hoocode_ai_types::{
    AssistantMessage, Content, ImageContent, StopReason, UserContent, UserMessage,
};
use hoocode_ai_util::is_long_retry_delay_error;
use hoocode_code_agent_session::format::{format_duration_secs, format_tokens};
use hoocode_code_agent_session::stats::{
    add_assistant_usage, sum_assistant_usage, AssistantUsageTotals,
};
use hoocode_code_resources::skill_blocks::parse_skill_block;
use hoocode_code_tool_api::{truncate_tail, TruncationOptions, TruncationResult};
use hoocode_code_tui_keybindings::key_text;
use hoocode_code_tui_theme::{get_markdown_theme, theme};
use hoocode_code_tui_widgets::background_notice::{
    parse_background_notice, BackgroundNotice, BackgroundNoticeComponent,
};
use hoocode_code_tui_widgets::bash_execution::BashExecutionComponent;
use hoocode_code_tui_widgets::custom_message::{
    BranchSummaryMessageComponent, CompactionSummaryMessageComponent, CustomMessageComponent,
};
use hoocode_code_tui_widgets::dynamic_border::DynamicBorder;
use hoocode_code_tui_widgets::injected_row::InjectedRowComponent;
use hoocode_code_tui_widgets::outline::{FlightItem, FlightMark, FlightStats};
use hoocode_code_tui_widgets::skill_block::SkillBlockComponent;
use hoocode_code_tui_widgets::tool_chain::ChainState;
use hoocode_code_tui_widgets::tool_chain::{speaking_ends_chain, ToolChainComponent};
use hoocode_code_tui_widgets::tool_execution::{
    ToolExecutionComponent, ToolExecutionOptions, WorkEnd,
};

use hoocode_code_tui_widgets::brief::BriefComponent;
use hoocode_code_tui_widgets::tool_signal::ToolResult;
use hoocode_code_tui_widgets::tools::registered_tool_definition;
use hoocode_code_tui_widgets::trajectory::{self, MissionHeader};
use hoocode_code_tui_widgets::{AssistantMessageComponent, ThinkingDisplay};
use hoocode_tui_components::{Loader, Markdown, MarkdownTheme, Spacer, Text};
use hoocode_tui_render::ComponentHandle;

use crate::expandable_text::ExpandableText;

use crate::answer_row::{is_answer_row, AnswerRow};
use crate::notification_panel::NotificationKind;
use crate::resource_display::show_loaded_resources_with_details;

use super::injected::{injected_row, user_text};
use super::*;

/// The chat transcript: the chat `Container` and the components that track it. Reset
/// (`reset_transcript_view`) replaces the whole value, keeping only the chat container.
pub(super) struct Transcript {
    pub(super) chat: Rc<RefCell<Container>>,
    pub(super) streaming: Option<Rc<RefCell<AssistantMessageComponent>>>,
    pub(super) streaming_message: Option<Rc<AssistantMessage>>,
    /// Tool blocks by call id, until their execution ends.
    pub(super) pending_tools: HashMap<String, Rc<RefCell<ToolExecutionComponent>>>,
    /// The chain collecting tool calls, if the agent is mid-run.
    pub(super) open_chain: Option<Rc<RefCell<ToolChainComponent>>>,
    /// Every chain and assistant message in the transcript, in order.
    pub(super) chains: Vec<Rc<RefCell<ToolChainComponent>>>,
    pub(super) assistant_components: Vec<Rc<RefCell<AssistantMessageComponent>>>,
    pub(super) latest_block: Option<Rc<RefCell<ToolExecutionComponent>>>,
    pub(super) latest_chain: Option<Rc<RefCell<ToolChainComponent>>>,
    /// The last status line, updated in place when nothing followed it.
    pub(super) last_status: RecordRows,
    /// Every custom message in the transcript, for the dial sweep.
    pub(super) custom_messages: Vec<Rc<RefCell<CustomMessageComponent>>>,
    /// Every `<skill>` block in the transcript, for the dial sweep.
    pub(super) skill_blocks: Vec<Rc<RefCell<SkillBlockComponent>>>,
    /// Every background-subagent notice in the transcript, for the dial sweep.
    pub(super) background_notices: Vec<Rc<RefCell<BackgroundNoticeComponent>>>,
    /// Every branch summary in the transcript, for the expand sweep.
    pub(super) branch_summaries: Vec<Rc<RefCell<BranchSummaryMessageComponent>>>,
    /// Every compaction summary in the transcript, for the expand sweep.
    pub(super) compaction_summaries: Vec<Rc<RefCell<CompactionSummaryMessageComponent>>>,
    /// The row of the latest failed attempt, until a retry event takes it out (`retry.rs`).
    pub(super) attempt_error: Option<Rc<RefCell<AssistantMessageComponent>>>,
    /// The auto-retry streak in progress (`retry.rs`).
    pub(super) retry_streak: Option<super::retry::RetryStreak>,
    /// The tool blocks of the latest failed attempt, dropped with its row.
    pub(super) attempt_tools: Vec<hoocode_code_tui_widgets::tool_chain::ToolBlock>,
    /// The last prompt actually sent: empty enter hails it again after
    /// COMMS LOST (M8e1).
    pub(super) last_prompt: Option<LastPrompt>,
    /// Mission Control (M4): one range per `▲ M{n}` header. Steps number
    /// per mission and each mission gets its own landing line; ranges only
    /// grow, and step numbers rebase from them after a retry takes blocks
    /// out.
    pub(super) missions: Vec<MissionRange>,
    /// Where each assistant message's thinking sits in its mission's flight
    /// log (R3), in arrival order. See `ThinkingMark`.
    pub(super) thinking: Vec<ThinkingMark>,
    /// The startup listing's detail block (skills, commands, agents, MCP).
    /// `None` until a listing is shown; a rebuilt transcript drops it with
    /// its rows.
    pub(super) resource_details: Option<Rc<RefCell<ExpandableText>>>,
}

/// The last prompt actually sent, text plus images: empty enter hails it
/// again after COMMS LOST.
#[derive(Debug, Clone, PartialEq, Default)]
pub(super) struct LastPrompt {
    pub(super) text: String,
    pub(super) images: Vec<ImageContent>,
}

/// The prompt a rebuilt user message stands for: its text plus the images
/// recorded with it, so hailing it again resends the whole turn.
pub(super) fn user_prompt(user: &UserMessage) -> LastPrompt {
    let mut prompt = LastPrompt::default();
    match &user.content {
        UserContent::Text(text) => prompt.text = text.clone(),
        UserContent::Blocks(blocks) => {
            for block in blocks {
                match block {
                    Content::Text(text) => prompt.text.push_str(&text.text),
                    Content::Image(image) => prompt.images.push(image.clone()),
                    _ => {}
                }
            }
        }
    }
    prompt
}

/// One turn: its header number, the chain index it starts at, and whether it
/// has ended yet. The shared flight data backs the header and end-line
/// rows; the end line reads the same data.
#[derive(Debug, Clone)]
pub(super) struct MissionRange {
    pub(super) seq: usize,
    pub(super) start: usize,
    pub(super) landed: bool,
    pub(super) flight: Rc<RefCell<FlightStats>>,
    pub(super) landing: Option<Rc<RefCell<trajectory::LandingLine>>>,
    /// The answer the flight data holds: the source message's identity and
    /// revision, `None` while the mission has no answer to show. The answer is
    /// re-read only when this moves.
    pub(super) answer_key: Cell<Option<(usize, u64)>>,
}

/// Where an assistant message's thinking sits in its mission's flight log
/// (R3): after `block` calls of `anchor`'s chain, or at the mission's start
/// when it has no anchor (no chain yet). The gist is read off the message when
/// the flight data refreshes, and a message with no thinking text adds no
/// batch break.
#[derive(Clone)]
pub(super) struct ThinkingMark {
    pub(super) mission: usize,
    pub(super) anchor: Option<Rc<RefCell<ToolChainComponent>>>,
    pub(super) block: usize,
    pub(super) message: Rc<RefCell<AssistantMessageComponent>>,
}

impl Transcript {
    /// An empty transcript over `chat`, the container the TUI tree shows.
    pub(super) fn new(chat: Rc<RefCell<Container>>) -> Self {
        Self {
            chat,
            streaming: None,
            streaming_message: None,
            pending_tools: HashMap::new(),
            open_chain: None,
            chains: Vec::new(),
            assistant_components: Vec::new(),
            latest_block: None,
            latest_chain: None,
            last_status: RecordRows::default(),
            custom_messages: Vec::new(),
            skill_blocks: Vec::new(),
            background_notices: Vec::new(),
            branch_summaries: Vec::new(),
            compaction_summaries: Vec::new(),
            attempt_error: None,
            retry_streak: None,
            attempt_tools: Vec::new(),
            last_prompt: None,
            missions: Vec::new(),
            thinking: Vec::new(),
            resource_details: None,
        }
    }

    /// The view over a cleared chat. A retry still in progress keeps its
    /// streak, so its end still reports how the streak went.
    pub(super) fn reset_view(&mut self) {
        let streak = self.retry_streak.take();
        *self = Transcript::new(self.chat.clone());
        self.retry_streak = streak;
    }

    /// The turns a compaction folds, first to last (`turns 1–3`), for the
    /// compaction row. `None` when the transcript holds no turns.
    pub(super) fn jettisoned_range(&self) -> Option<(usize, usize)> {
        let first = self.missions.first()?.seq;
        let last = self.missions.last()?.seq;
        Some((first, last))
    }
}

/// One turn of a rebuilt session: what its assistant messages spent, and when
/// it started and last settled. The live path reads the same figures from its
/// request anchor and clock.
#[derive(Default)]
struct RebuiltTurn {
    started_ms: i64,
    ended_ms: i64,
    usage: AssistantUsageTotals,
    stop: Option<StopReason>,
}

/// The details a rebuilt result shows its renderer: the tool's own, with the
/// duration the loop recorded on the message (`durationMs`) added, since a
/// rebuild has no clock of its own.
fn rebuilt_details(result: &hoocode_ai_types::ToolResultMessage) -> serde_json::Value {
    let details = result.details.clone().unwrap_or(serde_json::Value::Null);
    let Some(ms) = result.duration_ms else {
        return details;
    };
    let mut map = match details {
        serde_json::Value::Object(map) => map,
        serde_json::Value::Null => serde_json::Map::new(),
        other => return other,
    };
    map.insert("durationMs".into(), ms.into());
    serde_json::Value::Object(map)
}

/// The mission's outcome once its turn has ended: the chains' own reading
/// (`mission_mark`), overridden by how the turn's last message ended. A turn
/// that errored did not land, whatever its steps did; one the user aborted
/// reads `⊘`, whatever its steps did (the abort is the end of it). A turn with
/// no steps has no chain to read, so its end is all there is.
fn settle_mark(chain_mark: FlightMark, stop: Option<StopReason>) -> FlightMark {
    match stop {
        Some(StopReason::Error) => FlightMark::DidNotLand,
        Some(StopReason::Aborted) => FlightMark::Aborted,
        // A mission that is landing is over: a chain still open reads landed.
        _ if chain_mark == FlightMark::InFlight => FlightMark::Landed,
        _ => chain_mark,
    }
}

/// A `{ truncated: true }` result for a `!` row: the row only reads the flag.
pub(super) fn truncated_marker(content: &str) -> TruncationResult {
    TruncationResult {
        truncated: true,
        ..truncate_tail(content, TruncationOptions::default())
    }
}

impl Transcript {
    /// Steps and failed steps in `chains[start..end]`.
    fn tally_range(&self, start: usize, end: usize) -> (usize, usize) {
        let mut steps = 0;
        let mut hits = 0;
        for chain in self
            .chains
            .iter()
            .skip(start)
            .take(end.saturating_sub(start))
        {
            for block in chain.borrow().tool_blocks() {
                steps += 1;
                let block = block.borrow();
                if block.is_error() {
                    hits += 1;
                }
                // The calls a subagent's own run saw fail count as the
                // mission's hits too (not as steps): the run's tail is gone
                // once it settles, its failed total is not.
                if block.tool_name() == "Agent" {
                    if let Some(run) = block.agent_run_id() {
                        hits += hoocode_code_subagents::live::failed_total(&run);
                    }
                }
            }
        }
        (steps, hits)
    }

    /// Steps and failed steps in the current (last) mission. Before the
    /// first header, every chain counts.
    pub(super) fn mission_tally(&self) -> (usize, usize) {
        let start = self.missions.last().map_or(0, |m| m.start);
        self.tally_range(start, self.chains.len())
    }

    /// The failed rows of the current mission, without what failed inside an agent.
    fn failed_rows(&self) -> usize {
        let start = self.missions.last().map_or(0, |m| m.start);
        let failed = |chain: &Rc<RefCell<ToolChainComponent>>| {
            let chain = chain.borrow();
            let blocks = chain.tool_blocks();
            blocks.iter().filter(|b| b.borrow().is_error()).count()
        };
        self.chains.iter().skip(start).map(failed).sum()
    }

    /// Steps and failed steps of one mission by header number.
    fn mission_tally_seq(&self, seq: usize) -> (usize, usize) {
        let Some(i) = self.missions.iter().position(|m| m.seq == seq) else {
            return (0, 0);
        };
        let end = self
            .missions
            .get(i + 1)
            .map(|m| m.start)
            .unwrap_or(self.chains.len());
        self.tally_range(self.missions[i].start, end)
    }

    /// The current mission when it still needs its landing line: it has
    /// steps and none is out yet. A new header lands it first, so a queued
    /// follow-up never swallows the running mission.
    pub(super) fn unlanded_current(&self) -> Option<usize> {
        let mission = self.missions.last()?;
        (!mission.landed && self.mission_tally().0 > 0).then_some(mission.seq)
    }

    /// Records where an assistant message sits in its mission's flight log
    /// (R3), for its thinking: after the calls of the open chain, else after
    /// the mission's last chain, else at the mission's start. Called as the
    /// message enters the transcript, before its calls join the chain, so its
    /// thinking reads above the calls it leads to.
    pub(super) fn note_assistant(&mut self, component: &Rc<RefCell<AssistantMessageComponent>>) {
        let Some(mission) = self.current_mission() else {
            return;
        };
        let first_chain = self.missions.last().map_or(0, |m| m.start);
        let anchor = self
            .open_chain
            .clone()
            .filter(|chain| chain.borrow().is_open())
            .or_else(|| {
                (self.chains.len() > first_chain)
                    .then(|| self.chains.last().cloned())
                    .flatten()
            });
        let block = anchor
            .as_ref()
            .map_or(0, |chain| chain.borrow().tool_blocks().len());
        self.thinking.push(ThinkingMark {
            mission,
            anchor,
            block,
            message: component.clone(),
        });
    }

    /// The flight items of mission `seq` over `chains[start..end]` (R3), in
    /// story order. Each chain's calls split at the thinking marks anchored to
    /// it, a thinking mark with a gist becoming one item; a chain closes when
    /// the agent speaks, so each chain is one batch at the least. Thinking with
    /// no call before it (the opening message) comes first.
    fn mission_items(&self, seq: usize, start: usize, end: usize) -> Vec<FlightItem> {
        let end = end.min(self.chains.len());
        let start = start.min(end);
        let gist = |mark: &ThinkingMark| mark.message.borrow().outline_gist();
        let mut by_chain: HashMap<usize, Vec<&ThinkingMark>> = HashMap::new();
        let mut items: Vec<FlightItem> = Vec::new();
        for mark in self.thinking.iter().filter(|mark| mark.mission == seq) {
            match &mark.anchor {
                Some(chain) => by_chain
                    .entry(Rc::as_ptr(chain) as usize)
                    .or_default()
                    .push(mark),
                None => {
                    if let Some(gist) = gist(mark) {
                        items.push(FlightItem::Thinking(gist));
                    }
                }
            }
        }
        for chain in &self.chains[start..end] {
            let chain_ref = chain.borrow();
            let blocks = chain_ref.tool_blocks();
            let mut marks = by_chain
                .remove(&(Rc::as_ptr(chain) as usize))
                .unwrap_or_default();
            marks.sort_by_key(|mark| mark.block);
            let mut cursor = 0;
            for mark in marks {
                let Some(gist) = gist(mark) else {
                    continue;
                };
                let before = mark.block.min(blocks.len());
                if before > cursor {
                    items.push(FlightItem::Batch(blocks[cursor..before].to_vec()));
                    cursor = before;
                }
                items.push(FlightItem::Thinking(gist));
            }
            if cursor < blocks.len() {
                items.push(FlightItem::Batch(blocks[cursor..].to_vec()));
            }
        }
        items
    }

    /// The mission's mark from its chains (M5): an open chain still flies;
    /// else an interrupted chain did not land (`⊗` with failed steps) or
    /// was aborted (`⊘`); settled chains read landed.
    fn mission_mark(&self, start: usize, end: usize) -> FlightMark {
        let end = end.min(self.chains.len());
        let start = start.min(end);
        let chains = &self.chains[start..end];
        if chains.iter().any(|c| c.borrow().is_open()) {
            return FlightMark::InFlight;
        }
        if chains
            .iter()
            .any(|c| c.borrow().chain_state() == ChainState::Interrupted)
        {
            // Hits tally as the landing lines count them.
            return if self.tally_range(start, end).1 > 0 {
                FlightMark::DidNotLand
            } else {
                FlightMark::Aborted
            };
        }
        FlightMark::Landed
    }

    /// Outline prose (R3): a mission's answer, and the reason its message ended
    /// badly, go into its flight data, which its header draws. The answer is
    /// the last message with prose that does not end on a call, and it shows
    /// only once the mission has ended. A mission ends when it lands, or when a
    /// later one opens (a stepless mission never lands before the next one).
    /// No turn anchor is needed: a flying mission never reads as ended. Messages
    /// before the first mission keep their own prose line (`outline_mission` is
    /// `None`).
    pub(super) fn sync_outline_prose(&self) {
        let last_seq = self.missions.last().map(|m| m.seq);
        let mut last_with_prose: HashMap<usize, usize> = HashMap::new();
        for (i, component) in self.assistant_components.iter().enumerate() {
            let component = component.borrow();
            if let Some(seq) = component.outline_mission() {
                if component.has_outline_prose() {
                    last_with_prose.insert(seq, i);
                }
            }
        }
        for component in &self.assistant_components {
            let mut component = component.borrow_mut();
            let shown = component.outline_mission().is_none() && component.has_outline_prose();
            component.set_outline_prose_shown(shown);
        }
        for mission in &self.missions {
            let ended = mission.landed || Some(mission.seq) != last_seq;
            let source = last_with_prose.get(&mission.seq).copied().filter(|_| ended);
            // The answer is re-read only when its source message changed.
            let key = source.map(|i| {
                let revision = self.assistant_components[i].borrow().outline_revision();
                (Rc::as_ptr(&self.assistant_components[i]) as usize, revision)
            });
            if mission.answer_key.get() == key {
                continue;
            }
            mission.answer_key.set(key);
            let (answer, reason) = match source {
                Some(i) => {
                    let component = self.assistant_components[i].borrow();
                    // A message that ends on a call is not the answer: its prose
                    // came before the call, and the turn went on past it.
                    let answer = if component.ends_in_tool_call() {
                        Vec::new()
                    } else {
                        component.outline_answer()
                    };
                    (answer, component.outline_reason())
                }
                None => (Vec::new(), None),
            };
            let mut flight = mission.flight.borrow_mut();
            // The mission header's stamp reads this data (hoocode_tui_render::note_change).
            hoocode_tui_render::note_change();
            flight.answer = answer;
            flight.reason = reason;
        }
    }

    /// Records why the open mission failed (R3): the final error of a streak
    /// whose retries ran out, or of a turn that failed. `None` clears it, as a
    /// retry that succeeds does. It lives in the flight data, so the DID NOT
    /// LAND row keeps its reason after the failed message leaves the chat.
    pub(super) fn set_mission_failure(&self, reason: Option<String>) {
        let Some(mission) = self.missions.last() else {
            return;
        };
        // A landed mission has ended: a failure with no mission of its own
        // (a PromptDone error before any user message, such as "No model
        // selected") must not rewrite how the last landed one ended.
        if mission.landed {
            return;
        }
        let mut flight = mission.flight.borrow_mut();
        if flight.failure != reason {
            // The mission header's stamp reads this data (hoocode_tui_render::note_change).
            hoocode_tui_render::note_change();
            flight.failure = reason;
        }
    }

    /// The sequence number of the mission a new message belongs to.
    pub(super) fn current_mission(&self) -> Option<usize> {
        self.missions.last().map(|m| m.seq)
    }

    /// Refreshes every mission's flight counts and mark from its chains
    /// (M5): steps and hits tally as the landing lines count them, and
    /// unlanded missions read their mark off their chains. Times and costs
    /// land with the mission; the flying mission's come from the mode.
    pub(super) fn refresh_flight_marks(&mut self) {
        let chain_count = self.chains.len();
        let last_landed = self.missions.iter().rposition(|m| m.landed);
        for i in 0..self.missions.len() {
            let end = self
                .missions
                .get(i + 1)
                .map(|m| m.start)
                .unwrap_or(chain_count);
            let start = self.missions[i].start;
            let (steps, hits) = self.tally_range(start, end);
            let landed = self.missions[i].landed;
            let (was_steps, was_hits) = {
                let flight = self.missions[i].flight.borrow();
                (flight.steps, flight.hits)
            };
            let mark = if landed {
                self.missions[i].flight.borrow().mark
            } else {
                self.mission_mark(start, end)
            };
            // A landed mission's calls are read again only when its tally
            // moved (a retry took blocks out); a flying one's every time.
            let moved = steps != was_steps || hits != was_hits;
            let seq = self.missions[i].seq;
            let items = (!landed || moved).then(|| self.mission_items(seq, start, end));
            // An older finished mission folds to its summary once a later one landed.
            let folded = landed && last_landed.is_some_and(|last| last > i);
            let mut flight = self.missions[i].flight.borrow_mut();
            // The mission header's stamp reads this data (hoocode_tui_render::note_change).
            // Only a change moves it: refresh runs on every event.
            let changed = items.is_some()
                || steps != flight.steps
                || hits != flight.hits
                || mark != flight.mark
                || folded != flight.folded;
            if changed {
                hoocode_tui_render::note_change();
            }
            flight.steps = steps;
            flight.hits = hits;
            flight.mark = mark;
            flight.folded = folded;
            if let Some(items) = items {
                flight.items = items;
            }
        }
    }

    /// Opens a turn: the user message over the chat, then its rows. `prompt`
    /// is the user message drawn as the header; `None` opens the turn with no
    /// header, for a turn whose own row is the user's message (a background
    /// notice).
    pub(super) fn begin_mission(&mut self, prompt: Option<&str>) {
        let header = prompt.map(|prompt| handle(MissionHeader::new(prompt)));
        self.push_mission();
        if !self.chat.borrow().children().is_empty() {
            self.chat
                .borrow_mut()
                .add_child(as_component(&handle(Spacer::new(1))));
        }
        if let Some(header) = header {
            self.chat.borrow_mut().add_child(as_component(&header));
        }
    }

    /// Begins a mission that draws nothing: no spacer and no header. An
    /// already-read background notice has its answer in the row above it, so
    /// its turn opens without a row of its own.
    pub(super) fn begin_silent_mission(&mut self) {
        self.push_mission();
    }

    /// Records a new mission's range and flight data; the chat is untouched.
    fn push_mission(&mut self) {
        let seq = self.missions.len() + 1;
        let flight = Rc::new(RefCell::new(FlightStats {
            mark: FlightMark::InFlight,
            ..Default::default()
        }));
        self.missions.push(MissionRange {
            seq,
            start: self.chains.len(),
            landed: false,
            flight,
            landing: None,
            answer_key: Cell::new(None),
        });
    }

    /// Ends the turn: its flight data takes the time, cost and outcome, and
    /// its end line goes in the chat. `stop` is how the turn's
    /// last message ended: an error is a turn that failed, an abort one that
    /// was stopped, even with no calls to show it. The end line reads the
    /// shared data, so it shows only for a failed or stopped turn; returns
    /// whether it does.
    pub(super) fn land_mission(
        &mut self,
        seq: usize,
        input: i64,
        output: i64,
        cost: f64,
        secs: f64,
        stop: Option<StopReason>,
    ) -> bool {
        let Some(i) = self.missions.iter().position(|m| m.seq == seq) else {
            return false;
        };
        if self.missions[i].landed {
            return false;
        }
        let (steps, hits) = self.mission_tally_seq(seq);
        let landed_time = format_duration_secs(secs);
        let cost_text = format!(
            "${}",
            hoocode_code_agent_session::format::js_to_fixed(cost, 3)
        );
        // The chains are closed by now, so the mark reads the outcome: a
        // clean mission landed, an interrupted one keeps `⊗` or `⊘`, and the
        // turn's own end overrides it (a failed turn with no steps did not land).
        let start = self.missions[i].start;
        let end = self
            .missions
            .get(i + 1)
            .map(|m| m.start)
            .unwrap_or(self.chains.len());
        let mark = settle_mark(self.mission_mark(start, end), stop);
        let used = input.max(0) + output.max(0);
        let tokens = format!("{} tokens", format_tokens(used as u64));
        let items = self.mission_items(seq, start, end);
        // The end line reads the shared data: it draws nothing for a turn
        // that finished, and its own blank row when it shows.
        let line = handle(trajectory::LandingLine::new(
            self.missions[i].flight.clone(),
        ));
        self.chat.borrow_mut().add_child(as_component(&line));
        self.missions[i].landing = Some(line.clone());
        let mut flight = self.missions[i].flight.borrow_mut();
        // The mission header's stamp reads this data (hoocode_tui_render::note_change).
        hoocode_tui_render::note_change();
        flight.steps = steps;
        flight.hits = hits;
        flight.mark = mark;
        flight.items = items;
        flight.tokens = Some(tokens);
        flight.landed_time = Some(landed_time);
        flight.cost = Some(cost_text);
        flight.started = None;
        drop(flight);
        self.missions[i].landed = true;
        // The reason a failed turn names arrives with the outline prose.
        self.sync_outline_prose();
        let shown = line.borrow().end().is_some();
        shown
    }

    /// Takes a chain out of the chat and the chain list, pulling later
    /// mission starts down so a later mission keeps its first chain.
    /// A mission starting exactly at the removed chain keeps its start:
    /// the next chain slides into that index.
    pub(super) fn remove_chain(&mut self, chain: &Rc<RefCell<ToolChainComponent>>) {
        self.chat.borrow_mut().remove_child(&as_component(chain));
        if let Some(index) = self.chains.iter().position(|c| Rc::ptr_eq(c, chain)) {
            self.chains.remove(index);
            for mission in &mut self.missions {
                if mission.start > index {
                    mission.start -= 1;
                }
            }
        }
        if self
            .open_chain
            .as_ref()
            .is_some_and(|c| Rc::ptr_eq(c, chain))
        {
            self.open_chain = None;
        }
        if self
            .latest_chain
            .as_ref()
            .is_some_and(|c| Rc::ptr_eq(c, chain))
        {
            self.latest_chain = None;
        }
        self.refresh_flight_marks();
    }
}

impl Mode {
    pub(super) fn add_to_chat(&mut self, component: ComponentHandle) {
        self.transcript.chat.borrow_mut().add_child(component);
        self.dirty.set(true);
    }

    /// `showError`: dim band rows in the chat (no fill, no red): the error's
    /// text, then its fix, at most 3 rows — the last ends in `…` when cut.
    /// None of these errors blocks: the turn keeps running and the prompt
    /// keeps working, so nothing here is red (blocking states are the
    /// yellow permission and question dialogs).
    pub(super) fn show_error(&mut self, message: &str) {
        const MAX_ERROR_ROWS: usize = 3;
        let mut lines = message.split('\n');
        let title = lines.next().unwrap_or("");
        let mut body: Vec<&str> = lines.collect();
        // A wait measured in days is a dead end: say what to do about it.
        if is_long_retry_delay_error(Some(message)) {
            body.push(
                "Switch to another model with /model, or wait for the provider's quota to reset.",
            );
        }
        let t = theme();
        let mut rows: Vec<String> = std::iter::once(title)
            .chain(body)
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        if rows.len() > MAX_ERROR_ROWS {
            rows.truncate(MAX_ERROR_ROWS);
            let last = rows.pop().unwrap_or_default();
            rows.push(format!("{last}…"));
        }
        self.add_to_chat(as_component(&handle(Spacer::new(1))));
        for row in rows {
            // A row that already carries escapes keeps its own colour.
            let styled = if row.contains("\x1b[") {
                row
            } else {
                t.fg("dim", &row)
            };
            self.add_to_chat(as_component(&handle(Text::new(styled, 1, 0))));
        }
        self.dirty.set(true);
    }

    /// The startup/reload listing and the session's own state.
    pub(super) fn render_resources(&mut self) {
        let mut listing = (self.listing)(&self.session);
        listing.columns = Some(self.size.get().0 as usize);
        listing.verbose = self.verbose;
        // Single view: the details start collapsed (each block opens on its
        // own toggle); `verbose` opens them, as `show_loaded_resources` reads.
        listing.expanded = false;
        // The start screen's second line counts what loaded.
        listing.summary_in_header = true;
        *self.start_facts.borrow_mut() = crate::start_header::StartFacts {
            cwd: crate::resource_display::format_display_path(
                &self.session.cwd().to_string_lossy(),
            ),
            skills: listing.skills.len(),
            agents: listing.agents.len(),
        };
        let loaded = show_loaded_resources_with_details(&listing, false, true);
        for component in loaded.components {
            self.add_to_chat(component);
        }
        self.transcript.resource_details = loaded.details;
    }

    /// `getMarkdownThemeWithSettings`.
    pub(super) fn markdown_theme(&self) -> Rc<dyn Fn() -> MarkdownTheme> {
        let indent = self.code_block_indent.clone();
        Rc::new(move || MarkdownTheme {
            code_block_indent: Some(indent.clone()),
            ..get_markdown_theme()
        })
    }

    /// Whether thinking traces draw whole, as one line, or not at all.
    pub(super) fn thinking_display(&self) -> ThinkingDisplay {
        if self.hide_thinking_block {
            ThinkingDisplay::Label
        } else {
            ThinkingDisplay::Full
        }
    }

    /// The working indicator: a no-op [`Loader`] with no message and no
    /// frames. It keeps the loader mechanics (start/stop/tick, the status
    /// slot, the deadline plumbing) while drawing nothing: the user said
    /// the `Working...` line is not required.
    pub(super) fn create_working_loader(&self) -> Rc<RefCell<Loader>> {
        use hoocode_tui_components::LoaderIndicatorOptions;
        let mut loader = Loader::new(
            Box::new(|s: &str| theme().fg("accent", s)),
            Box::new(|s: &str| theme().fg("muted", s)),
            String::new(),
            Some(LoaderIndicatorOptions {
                frames: Some(vec![]),
                interval_ms: None,
            }),
        );
        loader.start();
        handle(loader)
    }

    pub(super) fn stop_working_loader(&mut self) {
        if let Some(loader) = self.loader.take() {
            loader.borrow_mut().stop();
        }
        self.status.borrow_mut().clear();
    }

    /// The header opening a user turn: the user message (`None` opens the
    /// turn with no header). A queued follow-up opens its own turn while the
    /// previous one still runs; see `land_previous_mission`.
    fn add_mission_header(&mut self, text: Option<&str>) {
        self.open_mission(|transcript| transcript.begin_mission(text));
    }

    /// Whether the agent loop is running a turn now: the session is streaming
    /// or retrying, or a prompt was spawned and its turn has not begun.
    /// `unlanded_current` is not this: a mission has no steps yet when its turn
    /// starts (so it reads none), and after `PromptDone` it is landed. Replay
    /// is never running: while `render_session_context` rebuilds the saved
    /// history (`replaying`), this reads false, even mid-run, so a saved notice
    /// never folds into the live turn.
    fn turn_running(&self) -> bool {
        !self.replaying
            && (self.session.is_streaming() || self.session.is_retrying() || self.prompt_pending)
    }

    /// Adds a notice that arrived while a turn runs: it folds into that turn,
    /// so no mission begins or lands and the turn keeps its time and cost. The
    /// open chain closes first (as it does when an assistant message speaks),
    /// so the calls after the notice open a new chain below it, not above.
    fn fold_notice_into_turn(&mut self, notice: BackgroundNotice) {
        let component = handle(BackgroundNoticeComponent::new(notice));
        self.transcript.background_notices.push(component.clone());
        self.fold_row_into_turn(as_component(&component));
    }

    /// Adds a row that arrived while a turn runs, folded into that turn (see
    /// `fold_notice_into_turn`).
    fn fold_row_into_turn(&mut self, row: ComponentHandle) {
        self.close_open_chain(ChainState::Done);
        if !self.transcript.chat.borrow().children().is_empty() {
            self.transcript
                .chat
                .borrow_mut()
                .add_child(as_component(&handle(Spacer::new(1))));
        }
        self.add_to_chat(row);
    }

    /// Puts the result that `text` brings into the row of its call: the
    /// newest one with its id that still waits, since some providers use an
    /// id again. The wake for finished shell jobs needs no row of its own
    /// when the jobs have theirs. Returns whether the message is shown so.
    fn settle_work_row(&mut self, text: &str, user: &UserMessage) -> bool {
        if text.trim() == hoocode_agent_types::JOB_WAKE_MESSAGE {
            return self
                .tool_blocks()
                .iter()
                .any(|block| block.borrow().is_background_job());
        }
        let Some(result) = hoocode_agent_types::parse_background_result(text) else {
            return false;
        };
        let Some(block) = self.tool_blocks().into_iter().rev().find(|block| {
            let block = block.borrow();
            block.tool_call_id() == result.call_id && block.awaits_result()
        }) else {
            return false;
        };
        let end = match result.verdict {
            BackgroundVerdict::Done => WorkEnd::Done,
            BackgroundVerdict::Failed => WorkEnd::Failed,
            BackgroundVerdict::Cancelled => WorkEnd::Stopped,
        };
        let blocks = user.content.blocks();
        let images = blocks
            .iter()
            .filter(|content| matches!(content, Content::Image(_)))
            .cloned();
        // An agent's message opens with lines for the model; the row takes the
        // answer, and what ran it.
        let (body, ran_as) = match parse_background_notice(text) {
            Some(notice) => {
                let parts = [Some(notice.label), notice.model, notice.effort];
                let parts: Vec<String> = parts.into_iter().flatten().collect();
                let body = if notice.already_read {
                    "Its answer is in the AgentOutput row.".to_string()
                } else if notice.body.is_empty() {
                    notice.summary
                } else {
                    notice.body
                };
                (body, Some(parts.join(" \u{b7} ")))
            }
            None => (result.body.to_string(), None),
        };
        let content = std::iter::once(Content::text(body)).chain(images).collect();
        block.borrow_mut().settle_background(
            ToolResult {
                content,
                details: serde_json::json!({ "ranAs": ran_as }),
                is_error: end == WorkEnd::Failed,
            },
            end,
        );
        self.dirty.set(true);
        true
    }

    /// Reads how the background work of the rows in the chat stands.
    pub(super) fn sync_work_rows(&mut self) {
        let mut changed = false;
        for block in self.tool_blocks() {
            changed |= block.borrow_mut().sync_background();
        }
        if changed {
            self.dirty.set(true);
        }
    }

    /// Draws an injected message's row. Mid-run it folds into the running turn;
    /// idle it opens a headerless turn for the run it starts.
    fn add_injected_row(&mut self, row: InjectedRowComponent) {
        let row = as_component(&handle(row));
        if self.turn_running() {
            self.fold_row_into_turn(row);
        } else {
            self.add_mission_header(None);
            self.add_to_chat(row);
        }
    }

    /// Opens a turn that draws no row (an already-read notice).
    fn add_silent_mission(&mut self) {
        self.open_mission(|transcript| transcript.begin_silent_mission());
    }

    fn open_mission(&mut self, begin: impl FnOnce(&mut Transcript)) {
        if let Some(seq) = self.transcript.unlanded_current() {
            self.land_previous_mission(seq);
        }
        begin(&mut self.transcript);
        // The status line drops the last result for the new turn. An attached
        // run's missions are not the session's, so they leave it alone.
        if !self.drawing_run_view() {
            self.last_turn = None;
        }
        self.refresh_flight_stats();
    }

    /// A queued follow-up ends the running turn where its own header opens:
    /// the open chain closes and the turn takes its own time and usage.
    /// Usage since the turn anchor is that turn's; the anchor resets so the
    /// final end at PromptDone counts only the remainder (no double counting).
    fn land_previous_mission(&mut self, seq: usize) {
        self.close_open_chain(ChainState::Done);
        let now = sum_assistant_usage(self.session.session_manager().entries());
        let (input, output, cost, secs) = match self.turn_cost_anchor.take() {
            Some((anchor, at)) => (
                now.input as i64 - anchor.input as i64,
                now.output as i64 - anchor.output as i64,
                now.cost - anchor.cost,
                at.elapsed().as_secs_f64(),
            ),
            None => (0, 0, 0.0, 0.0),
        };
        self.turn_cost_anchor = Some((now, Instant::now()));
        self.transcript
            .land_mission(seq, input, output, cost, secs, None);
        self.refresh_flight_stats();
    }

    /// Refreshes the outline flight rows (M5) after the transcript changed:
    /// counts and marks come off the missions, and the flying mission reads
    /// its elapsed time off the turn anchor and its cost off usage since
    /// the anchor. Landed missions keep the time and cost they landed with.
    pub(super) fn refresh_flight_stats(&mut self) {
        self.transcript.refresh_flight_marks();
        self.transcript.sync_outline_prose();
        let Some(mission) = self.transcript.missions.last() else {
            return;
        };
        if mission.landed {
            return;
        }
        let now = sum_assistant_usage(self.session.session_manager().entries());
        let mut flight = mission.flight.borrow_mut();
        // The mission header's stamp reads this data (hoocode_tui_render::note_change).
        hoocode_tui_render::note_change();
        match &self.turn_cost_anchor {
            Some((anchor, at)) => {
                flight.started = Some(*at);
                // The turn is still running: the mission flies, whatever its
                // closed chains say, until it lands.
                flight.mark = FlightMark::InFlight;
                flight.cost = Some(format!(
                    "${}",
                    hoocode_code_agent_session::format::js_to_fixed(now.cost - anchor.cost, 3)
                ));
            }
            None => {
                flight.started = None;
                flight.cost = None;
            }
        }
    }

    /// `addMessageToChat` for the roles this transcript draws so far.
    pub(super) fn add_message_to_chat(&mut self, message: &AgentMessage, populate_history: bool) {
        match message {
            AgentMessage::User(user) => {
                let text = user_text(user);
                if text.is_empty() {
                    return;
                }
                // Every user turn opens with its header: the user message,
                // the whole prompt wrapped on the surface colour. A background
                // notice and the other injected messages (the shell job wake,
                // a background tool's result or failure) draw their own row
                // instead, so their turn has no header and their text stays out
                // of the prompt history. One that arrives while a turn runs
                // folds into that turn instead of opening one.
                let mut in_history = true;
                match parse_skill_block(&text) {
                    Some(skill) => {
                        let prompt = skill.user_message.as_deref().unwrap_or(&text);
                        self.add_mission_header(Some(prompt));
                        // Single view: the block starts as built (its own
                        // toggle opens it); no dial moves it.
                        let component =
                            handle(SkillBlockComponent::new(&skill.name, &skill.content));
                        self.transcript.skill_blocks.push(component.clone());
                        self.add_to_chat(as_component(&component));
                    }
                    // The answer goes into the row of the call that asked for
                    // it. It opens a turn without a row when none runs.
                    None if self.settle_work_row(&text, user) => {
                        in_history = false;
                        if !self.turn_running() {
                            self.add_silent_mission();
                        }
                    }
                    None => match parse_background_notice(&text) {
                        Some(notice) if notice.already_read => {
                            // The answer is in the AgentOutput row above, so
                            // the notice draws nothing. Idle, its turn still
                            // opens (silently); mid-run, nothing changes.
                            in_history = false;
                            if !self.turn_running() {
                                self.add_silent_mission();
                            }
                        }
                        Some(notice) => {
                            in_history = false;
                            if self.turn_running() {
                                self.fold_notice_into_turn(notice);
                            } else {
                                self.add_mission_header(None);
                                let component = handle(BackgroundNoticeComponent::new(notice));
                                self.transcript.background_notices.push(component.clone());
                                self.add_to_chat(as_component(&component));
                            }
                        }
                        None => match injected_row(&text) {
                            // Not the user's prompt: one dim row, no `›` header.
                            Some(row) => {
                                in_history = false;
                                self.add_injected_row(row);
                            }
                            None if std::mem::take(&mut self.fold_next_user_message) => {
                                self.add_mission_header(None);
                                let brief = handle(BriefComponent::new(&text));
                                self.add_to_chat(as_component(&brief));
                            }
                            None => self.add_mission_header(Some(&text)),
                        },
                    },
                }
                if populate_history && in_history {
                    self.editor.borrow_mut().editor.add_to_history(&text);
                }
            }
            AgentMessage::Assistant(assistant) => {
                let component = handle(AssistantMessageComponent::with_theme(
                    Some(assistant),
                    self.thinking_display(),
                    self.markdown_theme(),
                    DEFAULT_HIDDEN_THINKING_LABEL,
                ));
                component
                    .borrow_mut()
                    .set_outline_mission(self.transcript.current_mission());
                self.transcript.note_assistant(&component);
                self.transcript.assistant_components.push(component.clone());
                self.add_to_chat(as_component(&component));
                self.transcript.sync_outline_prose();
            }
            AgentMessage::Custom(custom) => {
                if custom.display {
                    let component = handle(CustomMessageComponent::new(
                        custom.clone(),
                        self.markdown_theme(),
                    ));
                    self.transcript.custom_messages.push(component.clone());
                    self.add_to_chat(as_component(&component));
                }
            }
            AgentMessage::CompactionSummary(summary) => {
                self.add_to_chat(as_component(&handle(Spacer::new(1))));
                let component = handle(CompactionSummaryMessageComponent::new(
                    summary.clone(),
                    self.markdown_theme(),
                ));
                self.transcript.compaction_summaries.push(component.clone());
                self.add_to_chat(as_component(&component));
            }
            AgentMessage::BranchSummary(summary) => {
                self.add_to_chat(as_component(&handle(Spacer::new(1))));
                let component = handle(BranchSummaryMessageComponent::new(
                    summary.clone(),
                    self.markdown_theme(),
                ));
                self.transcript.branch_summaries.push(component.clone());
                self.add_to_chat(as_component(&component));
            }
            AgentMessage::BashExecution(bash) => {
                let exclude = bash.exclude_from_context.unwrap_or(false);
                let mut component = BashExecutionComponent::new(&bash.command, exclude);
                if !bash.output.is_empty() {
                    component.append_output(&bash.output);
                }
                component.set_complete(
                    bash.exit_code.map(|c| c as i32),
                    bash.cancelled,
                    bash.truncated.then(|| truncated_marker("")),
                    bash.full_output_path.clone(),
                );
                let component = handle(component);
                self.add_to_chat(as_component(&component));
            }
            _ => {}
        }
    }

    /// `renderSessionContext`: the transcript of messages already in the
    /// session, with tool calls drawn as the live path draws them. Every
    /// replay entry (the initial render, a thinking toggle, a settings change,
    /// a compaction end, an attach) comes through here, so `replaying` is set
    /// for all of it and reset on the way out.
    pub(super) fn render_session_context(
        &mut self,
        messages: &[AgentMessage],
        populate_history: bool,
    ) {
        let was_replaying = std::mem::replace(&mut self.replaying, true);
        self.replay_session_messages(messages, populate_history);
        // Work of an earlier process that never reported has stopped. In a
        // run that still works, its report may be on the way.
        if !self.drawing_running_agent() {
            for block in self.tool_blocks() {
                block.borrow_mut().stop_lost_background();
            }
        }
        self.replaying = was_replaying;
    }

    /// The rebuild itself; `render_session_context` holds `replaying` around it.
    fn replay_session_messages(&mut self, messages: &[AgentMessage], populate_history: bool) {
        self.transcript.pending_tools.clear();
        let mut rendered_pending: Vec<(String, Rc<RefCell<ToolExecutionComponent>>)> = Vec::new();
        let mut last_stop_reason = None;
        let mut turn: Option<RebuiltTurn> = None;
        for (i, message) in messages.iter().enumerate() {
            match message {
                AgentMessage::User(user) => {
                    // The hail behind empty enter after COMMS LOST (M8e1):
                    // the last replayed user message stands for the prompt.
                    self.transcript.last_prompt = Some(user_prompt(user));
                    // A new turn: the one before it has ended, and its
                    // per-turn token row goes where the live path drew it.
                    if let Some(ended) = turn.take() {
                        self.show_rebuilt_turn_cost(ended);
                    }
                    turn = Some(RebuiltTurn {
                        started_ms: user.timestamp,
                        ended_ms: user.timestamp,
                        ..RebuiltTurn::default()
                    });
                    self.add_message_to_chat(message, populate_history);
                }
                AgentMessage::Assistant(assistant) => {
                    if let Some(turn) = turn.as_mut() {
                        add_assistant_usage(&mut turn.usage, &assistant.usage);
                        turn.ended_ms = assistant.timestamp;
                        turn.stop = Some(assistant.stop_reason);
                    }
                    // The live path's chain boundary, so a rebuilt history shows
                    // the chains it lived through.
                    if self.opens_new_chain(assistant) {
                        self.close_open_chain(ChainState::Done);
                    }
                    last_stop_reason = Some(assistant.stop_reason);
                    // A failed attempt the session retried is not shown again
                    // (`retry.rs`); the streak that gave up is one Model block.
                    if assistant.stop_reason == StopReason::Error {
                        if retry::attempt_was_retried(messages, i) {
                            continue;
                        }
                        let failed = retry::failed_attempts_before(messages, i);
                        if let Some(first) = failed.first() {
                            let elapsed = (assistant.timestamp - first.timestamp).max(0);
                            let title = assistant
                                .error_message
                                .clone()
                                .filter(|m| !m.is_empty())
                                .unwrap_or_else(|| "Error".into());
                            self.transcript.add_model_error(
                                &title,
                                &retry::model_error_body(
                                    failed.len() as u64 + 1,
                                    std::time::Duration::from_millis(elapsed as u64),
                                    false,
                                ),
                            );
                            // A rebuilt streak that gave up arms empty enter
                            // too, unless no user message is behind it.
                            if self.transcript.last_prompt.is_some() {
                                self.comms_lost.set(failed.len() as u64 + 1 >= 2);
                            }
                            continue;
                        }
                    }
                    self.add_message_to_chat(message, populate_history);
                    let trace = self.transcript.assistant_components.last().cloned();
                    if let Some(trace) = &trace {
                        if assistant
                            .content
                            .iter()
                            .any(|c| matches!(c, Content::ToolCall(_)))
                        {
                            self.place_trace_in_chain(trace);
                        }
                    }
                    for content in &assistant.content {
                        let Content::ToolCall(call) = content else {
                            continue;
                        };
                        // A replayed call takes its origin from the tool the session has now.
                        let definition = self.session.get_tool_definition(&call.name);
                        let block = self.new_tool_block(
                            &call.name,
                            &call.id,
                            call.arguments.clone(),
                            definition.as_ref().map(|d| d.origin.clone()),
                            definition.and_then(|d| d.render),
                        );
                        self.attach_tool_block(block.clone());
                        if matches!(
                            assistant.stop_reason,
                            StopReason::Aborted | StopReason::Error
                        ) {
                            let error = if assistant.stop_reason == StopReason::Aborted {
                                let attempt = self.session.retry_attempt();
                                if attempt > 0 {
                                    format!(
                                        "Aborted after {attempt} retry attempt{}",
                                        if attempt > 1 { "s" } else { "" }
                                    )
                                } else {
                                    "Operation aborted".to_string()
                                }
                            } else {
                                assistant
                                    .error_message
                                    .clone()
                                    .filter(|m| !m.is_empty())
                                    .unwrap_or_else(|| "Error".into())
                            };
                            block.borrow_mut().update_result(
                                ToolResult {
                                    content: vec![Content::text(error)],
                                    details: serde_json::Value::Null,
                                    is_error: true,
                                },
                                false,
                            );
                            if assistant.stop_reason == StopReason::Aborted {
                                block.borrow_mut().set_interrupted();
                            }
                        } else {
                            block.borrow_mut().set_args_complete();
                            rendered_pending.push((call.id.clone(), block));
                        }
                    }
                }
                AgentMessage::ToolResult(result) => {
                    if let Some(turn) = turn.as_mut() {
                        turn.ended_ms = result.timestamp;
                    }
                    if let Some(i) = rendered_pending
                        .iter()
                        .position(|(id, _)| *id == result.tool_call_id)
                    {
                        let (_, block) = rendered_pending.remove(i);
                        block.borrow_mut().update_result(
                            ToolResult {
                                content: result.content.clone(),
                                details: rebuilt_details(result),
                                is_error: result.is_error,
                            },
                            false,
                        );
                    }
                }
                _ => self.add_message_to_chat(message, populate_history),
            }
        }
        // History has no live state: a chain still open is finished, unless
        // calls still wait for results (a resumed run in flight). A turn that
        // has settled gets its token row; one still in flight waits for it.
        // A turn live now (its anchor is set) keeps its chain open and its
        // mission flying: the live stream lands both when the turn ends, so
        // a rebuild mid-turn (a thinking toggle) must not land them early.
        let turn_live = self.turn_cost_anchor.is_some();
        if rendered_pending.is_empty() && !turn_live {
            if let Some(ended) = turn.take() {
                self.show_rebuilt_turn_cost(ended);
            }
            self.close_open_chain(if last_stop_reason == Some(StopReason::Stop) {
                ChainState::Done
            } else {
                ChainState::Interrupted
            });
        }
        self.transcript.pending_tools.extend(rendered_pending);
        // A rebuilt history is as old as the live one after its next tool call:
        // freeze all but the newest blocks now, not at that call.
        self.trim_transcript_memory();
        self.dirty.set(true);
    }

    /// `renderInitialMessages`: the loaded session's transcript, and how often
    /// it was compacted.
    pub(super) fn render_initial_messages(&mut self) {
        let messages = self.session.messages();
        // The plan is the session's own: rebuilt from its last TodoWrite, so a
        // resumed or reloaded session shows the plan it ended with. That call
        // may sit before a compaction, so the whole branch is read, not the
        // compacted context.
        let branch: Vec<AgentMessage> = self
            .session
            .session_manager()
            .branch(None)
            .into_iter()
            .filter_map(|e| match e {
                hoocode_code_session::FileEntry::Message { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect();
        hoocode_code_tools_optin::restore_plan(hoocode_code_task_store::task_store(), &branch);
        self.render_session_context(&messages, true);
        let compactions = self
            .session
            .session_manager()
            .entries()
            .iter()
            .filter(|e| matches!(e, hoocode_code_session::FileEntry::Compaction { .. }))
            .count();
        if compactions > 0 {
            let times = if compactions == 1 {
                "1 time".to_string()
            } else {
                format!("{compactions} times")
            };
            self.show_status(&format!("Session compacted {times}"));
        }
        // A charged video a restart left behind: said once per load, never fetched by itself.
        // A follow view cannot ask for it (and re-renders often): it shows after takeover.
        let session_file = self.session.session_file();
        if let Some(notice) =
            hoocode_code_tool_image::video::interrupted_notice(session_file.as_deref())
                .filter(|_| !self.is_following())
        {
            // A line of its own: the next record must not replace it.
            self.transcript.last_status.reset();
            self.show_record(&notice);
            self.transcript.last_status.reset();
        }
    }

    /// Re-render the in-flight message now, or once the throttle window passes.
    pub(super) fn schedule_streaming_render(&mut self) {
        let due = self
            .stream_render_at
            .is_none_or(|at| at.elapsed() >= STREAM_RENDER_THROTTLE);
        if due {
            self.run_streaming_render();
        } else {
            self.stream_render_pending = true;
        }
    }

    pub(super) fn run_streaming_render(&mut self) {
        self.stream_render_pending = false;
        self.stream_render_at = Some(Instant::now());
        if let (Some(component), Some(message)) = (
            &self.transcript.streaming,
            &self.transcript.streaming_message,
        ) {
            component.borrow_mut().update_shared(message.clone(), true);
            // While an attached view is on screen, the session's text is not drawn.
            if self.attached.is_none() {
                self.dirty.set(true);
            }
        }
    }

    /// A tool block. `origin` and `render` come from the session's report of the call (the
    /// start event, or the tool definition for a replayed call); `None` for a call that
    /// streams in before its start.
    pub(super) fn new_tool_block(
        &self,
        name: &str,
        id: &str,
        args: serde_json::Value,
        origin: Option<ToolOrigin>,
        render: Option<String>,
    ) -> Rc<RefCell<ToolExecutionComponent>> {
        // A registered tool always has a definition, renderers or not; only an
        // unknown name gets the bare text rendering.
        let definition = self
            .session
            .get_tool_definition(name)
            .map(|_| registered_tool_definition(name));
        handle(ToolExecutionComponent::with_origin(
            name,
            id,
            args,
            // Single view: blocks start collapsed; the per-block toggle
            // opens them.
            ToolExecutionOptions {
                show_images: self.show_images,
                image_width_cells: self.image_width_cells,
                // No store in the inline screen: a late picture cannot
                // replace its line in the terminal's scrollback.
                kitty_images: self.tui.fullscreen().then(|| self.kitty_image_store()),
            },
            definition,
            &self.session.cwd().to_string_lossy(),
            origin,
            render,
        ))
    }

    /// `attachToolBlock`: into the open chain (a new one when none is open),
    /// marking the newest call and run.
    pub(super) fn attach_tool_block(&mut self, block: Rc<RefCell<ToolExecutionComponent>>) {
        let chain = match &self.transcript.open_chain {
            Some(chain) if chain.borrow().is_open() => chain.clone(),
            _ => {
                let chain = handle(ToolChainComponent::new());
                self.add_to_chat(as_component(&chain));
                self.transcript.chains.push(chain.clone());
                self.transcript.open_chain = Some(chain.clone());
                chain
            }
        };
        chain.borrow_mut().add(block.clone());
        self.transcript.latest_block.replace(block.clone());
        self.transcript.latest_chain.replace(chain.clone());
        self.refresh_flight_stats();
        self.dirty.set(true);
    }

    /// Moves a message's trace into the open chain, above the calls it is
    /// about to add, so thinking reads above the call it led to. Skipped when
    /// no chain is open: the trace then sits above the chain it opens.
    pub(super) fn place_trace_in_chain(
        &mut self,
        component: &Rc<RefCell<AssistantMessageComponent>>,
    ) {
        let Some(chain) = self.transcript.open_chain.clone() else {
            return;
        };
        if !chain.borrow().is_open() || chain.borrow().has_lead_in(component) {
            return;
        }
        self.transcript
            .chat
            .borrow_mut()
            .remove_child(&as_component(component));
        chain.borrow_mut().add_lead_in(component.clone());
    }

    /// The streaming message speaks after its calls joined the open chain:
    /// its trace goes back into the transcript, after the chain, so its text
    /// is not drawn inside the run.
    pub(super) fn release_streaming_trace(&mut self) {
        let (Some(chain), Some(component)) = (
            self.transcript.open_chain.clone(),
            self.transcript.streaming.clone(),
        ) else {
            return;
        };
        if chain.borrow_mut().take_lead_in(&component) {
            self.add_to_chat(as_component(&component));
        }
    }

    /// `closeOpenChain`: settle the chain collecting calls.
    pub(super) fn close_open_chain(&mut self, outcome: ChainState) {
        let Some(chain) = self.transcript.open_chain.take() else {
            return;
        };
        if chain.borrow().is_empty() {
            self.transcript.remove_chain(&chain);
        } else {
            chain.borrow_mut().close(outcome);
        }
        self.refresh_flight_stats();
        self.dirty.set(true);
    }

    /// `opensNewChain`: speaking ends the run. A trace never does, in either
    /// view: thinking sits inside the chain it belongs to.
    pub(super) fn opens_new_chain(&self, message: &AssistantMessage) -> bool {
        speaking_ends_chain(&message.content)
    }

    /// `trimTranscriptMemory`: freeze all but the newest live tool blocks.
    pub(super) fn trim_transcript_memory(&mut self) {
        let freezable: Vec<_> = self
            .transcript
            .chains
            .iter()
            .flat_map(|c| c.borrow().tool_blocks().to_vec())
            .filter(|b| b.borrow().is_freezable())
            .collect();
        let excess = freezable.len().saturating_sub(LIVE_TOOL_WINDOW);
        for block in &freezable[..excess] {
            block.borrow_mut().freeze();
        }
    }

    /// Every tool block in the transcript.
    pub(super) fn tool_blocks(&self) -> Vec<Rc<RefCell<ToolExecutionComponent>>> {
        let mut blocks: Vec<_> = self
            .transcript
            .chains
            .iter()
            .flat_map(|c| c.borrow().tool_blocks().to_vec())
            .collect();
        for block in self.transcript.pending_tools.values() {
            if !blocks.iter().any(|b| Rc::ptr_eq(b, block)) {
                blocks.push(block.clone());
            }
        }
        blocks
    }

    /// A bordered page in the chat: accent title over markdown
    /// (`handleHotkeys`, `handleChangelog`, the startup "What's New").
    pub(super) fn show_bordered_markdown(&mut self, title: &str, markdown: &str) {
        let t = theme();
        self.add_to_chat(as_component(&handle(Spacer::new(1))));
        self.add_to_chat(as_component(&handle(DynamicBorder::new(None))));
        self.add_to_chat(as_component(&handle(Text::new(
            t.bold(&t.fg("accent", title)),
            1,
            0,
        ))));
        self.add_to_chat(as_component(&handle(Spacer::new(1))));
        self.add_to_chat(as_component(&handle(Markdown::new(
            markdown,
            1,
            0,
            (self.markdown_theme())(),
            None,
        ))));
        self.add_to_chat(as_component(&handle(DynamicBorder::new(None))));
    }

    /// `toggleThinkingBlockVisibility`: hide or show thinking traces, saved,
    /// and the transcript rebuilt with the new display.
    pub(super) fn toggle_thinking_block_visibility(&mut self) {
        self.hide_thinking_block = !self.hide_thinking_block;
        self.session
            .settings()
            .set_hide_thinking_block(self.hide_thinking_block);
        let streaming = self.transcript.streaming.clone();
        let streaming_message = self.transcript.streaming_message.clone();
        self.reset_transcript_view();
        let messages = self.session.messages();
        self.render_session_context(&messages, false);
        // A message still streaming goes back on with the new display. The
        // rebuild dropped its registration, so it registers as MessageStart
        // does: its thinking marks its mission and its prose joins the outline
        // rows. Guarded, so a component the rebuild still holds is not added twice.
        if let (Some(component), Some(message)) = (streaming, streaming_message) {
            {
                let mut c = component.borrow_mut();
                c.set_thinking_display(self.thinking_display());
                c.update_shared(message.clone(), true);
                c.set_outline_mission(self.transcript.current_mission());
            }
            let registered = self
                .transcript
                .assistant_components
                .iter()
                .any(|c| Rc::ptr_eq(c, &component));
            if !registered {
                self.transcript.note_assistant(&component);
                self.transcript.assistant_components.push(component.clone());
            }
            self.add_to_chat(as_component(&component));
            self.transcript.streaming = Some(component);
            self.transcript.streaming_message = Some(message);
            self.transcript.sync_outline_prose();
        }
        let status = if self.hide_thinking_block {
            "Thinking blocks: hidden".to_string()
        } else {
            "Thinking blocks: visible".to_string()
        };
        self.show_status(&status);
    }

    /// `resetTranscriptView`: drop every view reference into the transcript.
    /// The rows are gone, so a pinned view has nothing to hold: it follows the
    /// tail again, and the `N new` count starts over.
    pub(super) fn reset_transcript_view(&mut self) {
        self.transcript.chat.borrow_mut().clear();
        self.transcript.reset_view();
        // A fresh transcript is not a lost mission.
        self.comms_lost.set(false);
        self.tui.scroll_to_live();
        self.tui.reset_new_lines_count();
    }

    /// `renderCurrentSessionState`: the transcript of the session just
    /// swapped in, after its resource listing.
    pub(super) fn render_current_session_state(&mut self) {
        // A different session's pictures leave with its transcript;
        // jobs still running for it are ignored by generation.
        self.clear_kitty_images();
        self.reset_transcript_view();
        self.render_resources();
        self.render_initial_messages();
    }

    /// `showStatus`: a passing status in the notification band above the
    /// prompt (the first line is the title, the rest its body).
    pub(super) fn show_status(&mut self, message: &str) {
        self.notify(NotificationKind::Info, message);
    }

    /// `showWarning`: on the notification band, not in the transcript.
    pub(super) fn show_warning(&mut self, message: &str) {
        self.notify(NotificationKind::Warning, message);
    }

    pub(super) fn notify(&mut self, kind: NotificationKind, message: &str) {
        let mut lines = message.split('\n');
        let title = lines.next().unwrap_or("");
        let body: Vec<&str> = lines.collect();
        self.notifications
            .borrow_mut()
            .notify(kind, title, &body, None, None, None);
        self.dirty.set(true);
    }

    /// `showRecord`: a dim line in the chat that stays; back-to-back records
    /// update the previous line instead of stacking.
    pub(super) fn show_record(&mut self, message: &str) {
        let styled = if message.contains("\x1b[") {
            message.to_string()
        } else {
            theme().fg("dim", message)
        };
        self.transcript
            .last_status
            .show(&mut self.transcript.chat.borrow_mut(), styled);
        self.dirty.set(true);
    }

    /// The answer to a command that changed something: one row that stays in
    /// the chat (` \u{25cf} Timer set: check the build  every 30 min`).
    pub(super) fn show_answer(&mut self, what: &str, fact: &str) {
        let row = as_component(&handle(AnswerRow::new(what, fact)));
        let chat = self.transcript.chat.clone();
        // Answers in a row stay together.
        let follows = chat
            .borrow()
            .children()
            .last()
            .is_some_and(|last| last.try_borrow().is_ok_and(|c| is_answer_row(&*c)));
        if !follows {
            self.add_to_chat(as_component(&handle(Spacer::new(1))));
        }
        self.add_to_chat(row);
        self.dirty.set(true);
    }

    /// `showDialStep`: the stop a dial landed on, and (the first time) how to
    /// step back.
    pub(super) fn show_dial_step(&mut self, backward: &'static str, message: &str) {
        let taught = !self.dial_reverse_taught.insert(backward);
        let topic = backward
            .strip_suffix(".cycleForward")
            .or_else(|| backward.strip_suffix(".cycleBackward"))
            .unwrap_or(backward);
        let note = (!taught).then(|| format!("{} steps back", key_text(backward)));
        self.notifications.borrow_mut().notify(
            NotificationKind::Info,
            message,
            &[],
            note.as_deref(),
            None,
            Some(topic),
        );
        self.dirty.set(true);
    }

    /// `showTurnCost`: this request's own tokens, time and cost. `stop` is how
    /// the turn ended (`None` while unknown), for the mission's outcome.
    pub(super) fn show_turn_cost(&mut self, stop: Option<StopReason>) {
        let Some((anchor, at)) = self.turn_cost_anchor.take() else {
            return;
        };
        let now = sum_assistant_usage(self.session.session_manager().entries());
        self.show_turn_cost_row(
            now.input as i64 - anchor.input as i64,
            now.output as i64 - anchor.output as i64,
            now.cost - anchor.cost,
            at.elapsed().as_secs_f64(),
            stop,
        );
    }

    /// True while an attached run's transcript, not the session's, is the one
    /// being drawn into.
    fn drawing_run_view(&self) -> bool {
        self.attached
            .as_ref()
            .is_some_and(super::attach::Attached::shows_run)
    }

    /// Whether the transcript is that of an agent that still works.
    fn drawing_running_agent(&self) -> bool {
        self.attached
            .as_ref()
            .filter(|attached| attached.shows_run())
            .is_some_and(|attached| attached.is_running())
    }

    /// Records how the turn that just settled ended, for the status line's
    /// left slot (`● done · 11s · 23k tokens`) until the next prompt.
    fn record_mission_outcome(&mut self, secs: f64, tokens: u64) {
        // An attached run's history is drawn through the same turn rows. Its
        // missions are the run's, not the session's: they must not replace how
        // the session's own last mission ended (the title lost its "1 step"
        // whenever a run's history was read after the session had landed).
        if self.drawing_run_view() {
            return;
        }
        let Some(mission) = self.transcript.missions.last() else {
            return;
        };
        let flight = mission.flight.borrow();
        let failed = flight.failure.is_some() || flight.reason.is_some();
        let outcome = match flight.mark {
            FlightMark::Aborted => TurnOutcome::Stopped,
            FlightMark::DidNotLand if failed => TurnOutcome::Failed,
            _ => TurnOutcome::Done,
        };
        // Only the calls that show red here: an agent's own are inside it.
        let failed_calls = if outcome == TurnOutcome::Done {
            self.transcript.failed_rows()
        } else {
            0
        };
        let result = TurnResult {
            outcome,
            elapsed: std::time::Duration::from_secs_f64(secs.max(0.0)),
            tokens,
            failed_calls,
        };
        drop(flight);
        self.last_turn = Some(result);
    }

    /// The per-turn row of a settled turn in a rebuilt transcript: the same
    /// row `show_turn_cost` draws after a live turn.
    fn show_rebuilt_turn_cost(&mut self, turn: RebuiltTurn) {
        let outcome = if turn.stop == Some(StopReason::Stop) {
            ChainState::Done
        } else {
            ChainState::Interrupted
        };
        self.close_open_chain(outcome);
        let secs = (turn.ended_ms - turn.started_ms).max(0) as f64 / 1000.0;
        self.show_turn_cost_row(
            turn.usage.input as i64,
            turn.usage.output as i64,
            turn.usage.cost,
            secs,
            turn.stop,
        );
    }

    /// The row itself: tokens in and out, the turn's time, and its cost.
    fn show_turn_cost_row(
        &mut self,
        input: i64,
        output: i64,
        cost: f64,
        secs: f64,
        stop: Option<StopReason>,
    ) {
        // Mission Control (M4): tally first. A mission always lands with its
        // outcome, even at zero usage (`0 tokens · $0.000`) and with no steps:
        // the landing line is the turn's end in peek and full, as the mission
        // row is in outline. Only a stepless turn that landed clean and used
        // nothing stays silent. With no mission (a rebuilt session with no
        // user turn) the old accounting row is all there is.
        if let Some(seq) = self.transcript.missions.last().map(|m| m.seq) {
            let open = self.transcript.missions.last().is_some_and(|m| !m.landed);
            self.transcript
                .land_mission(seq, input, output, cost, secs, stop);
            self.refresh_flight_stats();
            self.record_mission_outcome(secs, (input.max(0) + output.max(0)) as u64);
            // Landed here, with a row or silently: nothing more to print.
            if open {
                return;
            }
        }
        self.refresh_flight_stats();
        self.record_mission_outcome(secs, (input.max(0) + output.max(0)) as u64);
        // Nothing was accounted: stay silent rather than print zeroes.
        if input <= 0 && output <= 0 {
            return;
        }
        self.add_to_chat(as_component(&handle(Spacer::new(1))));
        let t = theme();
        let mut segs = vec![
            format!(
                "{}{}{}{}",
                t.fg("dim", "↑"),
                t.fg("muted", &format_tokens(input.max(0) as u64)),
                t.fg("dim", " ↓"),
                t.fg("muted", &format_tokens(output.max(0) as u64)),
            ),
            t.fg("muted", &format_duration_secs(secs)),
        ];
        if cost > 0.0 {
            segs.push(t.fg(
                "muted",
                &format!(
                    "${}",
                    hoocode_code_agent_session::format::js_to_fixed(cost, 3)
                ),
            ));
        }
        let separator = t.fg("dim", " · ");
        self.add_to_chat(as_component(&handle(Text::new(
            segs.join(&separator),
            1,
            0,
        ))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoocode_ai_types::{Content, ToolResultMessage};
    use hoocode_code_tui_widgets::outline::FlightItem;
    use hoocode_code_tui_widgets::tool_chain::{ToolBlock, ToolChainComponent};
    use hoocode_code_tui_widgets::tool_signal::ToolResult;
    use hoocode_tui_util::strip_vt_control_characters;
    use serde_json::{json, Value};

    fn fresh_transcript() -> Transcript {
        hoocode_code_tui_theme::init_theme(Some("dark"), false);
        Transcript::new(Rc::new(RefCell::new(Container::new())))
    }

    /// A outline-tagged assistant message of the current mission, in the transcript.
    fn outline_prose_message(
        t: &mut Transcript,
        text: &str,
    ) -> Rc<RefCell<AssistantMessageComponent>> {
        let message = hoocode_ai_types::AssistantMessage {
            content: vec![Content::text(text)],
            ..Default::default()
        };
        let component = Rc::new(RefCell::new(AssistantMessageComponent::new(
            Some(&message),
            ThinkingDisplay::Omit,
        )));
        component
            .borrow_mut()
            .set_outline_mission(t.current_mission());
        t.assistant_components.push(component.clone());
        component
    }

    /// The text a outline message draws (empty when its prose is held back).
    fn outline_text(component: &Rc<RefCell<AssistantMessageComponent>>) -> String {
        strip_vt_control_characters(&component.borrow_mut().render(60).join("\n"))
    }

    #[test]
    fn outline_prose_shows_one_line_once_the_mission_ends() {
        // A mission's answer is drawn by its flight-log block (R3): the message
        // itself draws nothing in outline, and the answer goes into the mission's
        // flight data once the mission has ended.
        let answer =
            |t: &Transcript, seq: usize| t.missions[seq - 1].flight.borrow().answer.join(" ");
        let mut t = fresh_transcript();
        t.begin_mission(Some("run alpha"));
        let running = outline_prose_message(&mut t, "Running alpha.");
        let last = outline_prose_message(&mut t, "Alpha printed.");

        // In flight: neither the intermediate message nor the last one is the answer.
        t.sync_outline_prose();
        assert!(answer(&t, 1).is_empty());
        assert!(!outline_text(&running).contains("Running alpha."));
        assert!(!outline_text(&last).contains("Alpha printed."));

        // Ended (landed): only the last message's prose is the answer.
        t.land_mission(1, 0, 0, 0.0, 0.1, None);
        t.sync_outline_prose();
        assert_eq!(answer(&t, 1), "Alpha printed.");
        assert!(!outline_text(&running).contains("Running alpha."));
        assert!(!outline_text(&last).contains("Alpha printed."));

        // A later mission opens: the ended one keeps its answer, the open one has none.
        t.begin_mission(Some("run beta"));
        let beta = outline_prose_message(&mut t, "Beta is running.");
        t.sync_outline_prose();
        assert_eq!(answer(&t, 1), "Alpha printed.");
        assert!(answer(&t, 2).is_empty());
        assert!(!outline_text(&beta).contains("Beta is running."));
    }

    /// The answer the flight data of mission `seq` holds, joined.
    fn answer_of(t: &Transcript, seq: usize) -> String {
        t.missions[seq - 1].flight.borrow().answer.join(" ")
    }

    /// An assistant message of the current mission with `content`, noted for
    /// its thinking and listed as the transcript lists a message.
    fn mission_message(
        t: &mut Transcript,
        content: Vec<Content>,
        stop_reason: StopReason,
    ) -> Rc<RefCell<AssistantMessageComponent>> {
        let message = hoocode_ai_types::AssistantMessage {
            content,
            stop_reason,
            ..Default::default()
        };
        let component = Rc::new(RefCell::new(AssistantMessageComponent::new(
            Some(&message),
            ThinkingDisplay::Omit,
        )));
        component
            .borrow_mut()
            .set_outline_mission(t.current_mission());
        t.note_assistant(&component);
        t.chat.borrow_mut().add_child(as_component(&component));
        t.assistant_components.push(component.clone());
        component
    }

    fn thinking(text: &str) -> Content {
        Content::Thinking(hoocode_ai_types::ThinkingContent {
            thinking: text.into(),
            ..Default::default()
        })
    }

    fn tool_call(name: &str) -> Content {
        Content::ToolCall(hoocode_ai_types::ToolCallContent {
            id: format!("{name}-1"),
            name: name.into(),
            arguments: json!({"command": "ls"}),
            thought_signature: None,
        })
    }

    /// The flight items of mission 1, as the transcript last refreshed them.
    fn items_of(t: &Transcript) -> Vec<FlightItem> {
        t.missions[0].flight.borrow().items.clone()
    }

    #[test]
    fn a_thinking_message_with_calls_and_no_text_splits_the_open_chain() {
        // Thinking and calls with no text open no new chain: the message's
        // thinking sits between the calls it came before and the ones after.
        let mut t = fresh_transcript();
        t.begin_mission(Some("do it"));
        let chain = chain_with(2);
        t.chains.push(chain.clone());
        t.open_chain = Some(chain.clone());
        mission_message(
            &mut t,
            vec![thinking("Check the lexer first"), tool_call("Shell")],
            StopReason::Stop,
        );
        chain.borrow_mut().add(shell_block("call-2"));
        t.refresh_flight_marks();
        let items = items_of(&t);
        assert_eq!(items.len(), 3, "{items:?}");
        assert!(
            matches!(&items[0], FlightItem::Batch(blocks) if blocks.len() == 2),
            "{items:?}"
        );
        assert!(
            matches!(&items[1], FlightItem::Thinking(gist) if gist == "Check the lexer first"),
            "{items:?}"
        );
        assert!(
            matches!(&items[2], FlightItem::Batch(blocks) if blocks.len() == 1),
            "{items:?}"
        );
    }

    #[test]
    fn a_retry_drops_the_thinking_mark_of_the_attempt_it_takes_out() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("try it"));
        let failed = mission_message(&mut t, vec![thinking("Try the build")], StopReason::Error);
        t.keep_attempt_error(failed, Vec::new());
        assert_eq!(t.thinking.len(), 1);
        t.start_retry("529 upstream overloaded");
        assert!(t.thinking.is_empty());
    }

    #[test]
    fn the_opening_messages_thinking_comes_first() {
        // Thinking before any call (no chain yet) leads the mission's items.
        let mut t = fresh_transcript();
        t.begin_mission(Some("do it"));
        mission_message(&mut t, vec![thinking("Plan the change")], StopReason::Stop);
        let chain = chain_with(2);
        t.chains.push(chain.clone());
        t.refresh_flight_marks();
        let items = items_of(&t);
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(
            matches!(&items[0], FlightItem::Thinking(gist) if gist == "Plan the change"),
            "{items:?}"
        );
        assert!(
            matches!(&items[1], FlightItem::Batch(blocks) if blocks.len() == 2),
            "{items:?}"
        );
    }

    #[test]
    fn the_answer_is_read_again_after_its_message_changes() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("run it"));
        let message = outline_prose_message(&mut t, "First draft.");
        t.land_mission(1, 0, 0, 0.0, 0.1, None);
        t.sync_outline_prose();
        assert_eq!(answer_of(&t, 1), "First draft.");
        // The message changes: its revision moves, and the answer follows.
        let revised = hoocode_ai_types::AssistantMessage {
            content: vec![Content::text("Final answer.")],
            ..Default::default()
        };
        message.borrow_mut().update_content(&revised, false);
        t.sync_outline_prose();
        assert_eq!(answer_of(&t, 1), "Final answer.");
    }

    #[test]
    fn a_message_that_ends_on_a_call_is_not_the_answer() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("run it"));
        mission_message(
            &mut t,
            vec![Content::text("Let me check the file."), tool_call("Read")],
            StopReason::Stop,
        );
        t.land_mission(1, 0, 0, 0.0, 0.1, None);
        t.sync_outline_prose();
        assert!(answer_of(&t, 1).is_empty(), "{}", answer_of(&t, 1));
    }

    #[test]
    fn a_did_not_land_reason_survives_its_failed_attempt_leaving_the_chat() {
        use hoocode_code_tui_widgets::outline::FlightMark;

        let mut t = fresh_transcript();
        t.begin_mission(Some("try it"));
        // The last attempt fails with no prose. The streak's retries run out,
        // which takes the failed attempt out of the chat.
        let failed = mission_message(&mut t, Vec::new(), StopReason::Error);
        failed.borrow_mut().update_content(
            &hoocode_ai_types::AssistantMessage {
                stop_reason: StopReason::Error,
                error_message: Some("529 upstream overloaded".into()),
                ..Default::default()
            },
            false,
        );
        t.keep_attempt_error(failed, Vec::new());
        t.end_retry(false, 7, Some("529 upstream overloaded"));
        t.land_mission(1, 0, 0, 0.0, 0.5, Some(StopReason::Error));
        t.sync_outline_prose();
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.mark, FlightMark::DidNotLand);
        assert_eq!(
            flight.did_not_land_reason().as_deref(),
            Some("529 upstream overloaded")
        );
    }

    #[test]
    fn a_failed_turn_with_no_error_message_still_names_its_reason() {
        // The turn's error arrives with PromptDone: the last message carries
        // no error of its own (it stopped clean), so the failure is the reason.
        let mut t = fresh_transcript();
        t.begin_mission(Some("try it"));
        mission_message(&mut t, Vec::new(), StopReason::Stop);
        // A retry that succeeds clears a failure the open mission had recorded.
        t.set_mission_failure(Some("529 upstream overloaded".into()));
        t.set_mission_failure(None);
        assert_eq!(t.missions[0].flight.borrow().did_not_land_reason(), None);
        t.set_mission_failure(Some("connection reset\nby peer".into()));
        t.land_mission(1, 0, 0, 0.0, 0.5, Some(StopReason::Error));
        t.sync_outline_prose();
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.mark, FlightMark::DidNotLand);
        assert_eq!(
            flight.did_not_land_reason().as_deref(),
            Some("connection reset")
        );
    }

    #[test]
    fn a_failure_after_the_mission_landed_keeps_its_reason() {
        // "No model selected" ends a turn before any user message opens a
        // mission, so the last mission is the one that already landed.
        let mut t = fresh_transcript();
        t.begin_mission(Some("try it"));
        mission_message(&mut t, Vec::new(), StopReason::Stop);
        t.set_mission_failure(Some("529 upstream overloaded".into()));
        t.land_mission(1, 0, 0, 0.0, 0.5, Some(StopReason::Error));
        t.set_mission_failure(Some("No model selected".into()));
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.mark, FlightMark::DidNotLand);
        assert_eq!(
            flight.did_not_land_reason().as_deref(),
            Some("529 upstream overloaded")
        );
    }

    fn user_message(content: UserContent) -> UserMessage {
        UserMessage {
            content,
            timestamp: 0,
        }
    }

    #[test]
    fn user_prompt_reads_plain_text() {
        let prompt = user_prompt(&user_message(UserContent::Text("hail me".into())));
        assert_eq!(prompt.text, "hail me");
        assert!(prompt.images.is_empty());
    }

    #[test]
    fn user_prompt_reads_blocks_with_images() {
        let prompt = user_prompt(&user_message(UserContent::Blocks(vec![
            Content::Text(hoocode_ai_types::TextContent {
                text: "look ".into(),
                text_signature: None,
            }),
            Content::Image(ImageContent {
                data: "aGVsbG8=".into(),
                media_type: "image/png".into(),
            }),
        ])));
        assert_eq!(prompt.text, "look ");
        assert_eq!(prompt.images.len(), 1);
        assert_eq!(prompt.images[0].media_type, "image/png");
    }

    #[test]
    fn reset_view_clears_the_last_prompt() {
        let mut transcript = fresh_transcript();
        transcript.last_prompt = Some(LastPrompt {
            text: "hail me".into(),
            images: Vec::new(),
        });
        transcript.reset_view();
        assert_eq!(transcript.last_prompt, None);
    }

    /// The chat as plain text, 100 columns.
    fn chat_text(chat: &Rc<RefCell<Container>>) -> String {
        let mut lines = Vec::new();
        for child in chat.borrow().children().iter() {
            lines.extend(child.borrow_mut().render(100));
        }
        strip_vt_control_characters(&lines.join("\n"))
    }

    fn shell_block(id: &str) -> ToolBlock {
        let mut block = ToolExecutionComponent::new(
            "Shell",
            id,
            json!({"command": "echo hi"}),
            ToolExecutionOptions::default(),
            None,
            "/",
        );
        block.update_result(
            ToolResult {
                content: vec![Content::text("hi")],
                details: json!({}),
                is_error: false,
            },
            false,
        );
        Rc::new(RefCell::new(block))
    }

    fn chain_with(n: usize) -> Rc<RefCell<ToolChainComponent>> {
        let chain = Rc::new(RefCell::new(ToolChainComponent::new()));
        for i in 0..n {
            chain.borrow_mut().add(shell_block(&format!("call-{i}")));
        }
        chain
    }

    /// The flight row reads the mission's own tally: steps and hits count
    /// as the landing line counts them, and landing stores the time, cost
    /// and mark (no duplicate counting).
    #[test]
    fn flight_stats_land_with_the_mission() {
        use hoocode_code_tui_widgets::outline::FlightMark;

        let mut t = fresh_transcript();
        t.begin_mission(Some("do it"));
        let chain = chain_with(2);
        t.chains.push(chain.clone());
        t.refresh_flight_marks();
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.steps, 2);
        assert_eq!(flight.hits, 0);
        assert_eq!(flight.mark, FlightMark::InFlight);
        drop(flight);
        chain.borrow_mut().close(ChainState::Done);
        // A turn that finished has no end line: its result is the status line's.
        assert!(!t.land_mission(1, 100, 200, 0.002, 0.5, None));
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.steps, 2);
        assert_eq!(flight.hits, 0);
        assert_eq!(flight.mark, FlightMark::Landed);
        assert!(flight.landed_time.is_some());
        assert!(flight.cost.is_some());
        assert!(flight.started.is_none());
    }

    /// A finished turn whose tally moves (a retry took a block out) keeps
    /// its counts current for the status line.
    #[test]
    fn landed_counts_follow_a_removed_block() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("do it"));
        let chain = chain_with(2);
        t.chains.push(chain.clone());
        chain.borrow_mut().close(ChainState::Done);
        t.land_mission(1, 100, 200, 0.002, 0.5, None);
        let dropped = chain.borrow().tool_blocks()[0].clone();
        t.remove_tool_block(&dropped);
        let flight = t.missions[0].flight.borrow();
        assert_eq!((flight.steps, flight.hits), (1, 0));
    }

    /// An interrupted mission keeps `⊗` when a step failed, `⊘` when none did.
    #[test]
    fn flight_mark_reads_the_outcome_off_interrupted_chains() {
        use hoocode_code_tui_widgets::outline::FlightMark;

        let mut t = fresh_transcript();
        t.begin_mission(Some("run it"));
        let mut failed = ToolExecutionComponent::new(
            "Shell",
            "call-bad",
            json!({"command": "exit 3"}),
            ToolExecutionOptions::default(),
            None,
            "/",
        );
        failed.update_result(
            ToolResult {
                content: vec![Content::text("boom")],
                details: json!({}),
                is_error: true,
            },
            false,
        );
        let chain = Rc::new(RefCell::new(ToolChainComponent::new()));
        chain.borrow_mut().add(Rc::new(RefCell::new(failed)));
        t.chains.push(chain.clone());
        chain.borrow_mut().close(ChainState::Interrupted);
        t.refresh_flight_marks();
        assert_eq!(t.missions[0].flight.borrow().mark, FlightMark::DidNotLand);

        let mut t = fresh_transcript();
        t.begin_mission(Some("run it"));
        let clean = chain_with(1);
        t.chains.push(clean.clone());
        clean.borrow_mut().close(ChainState::Interrupted);
        t.refresh_flight_marks();
        assert_eq!(t.missions[0].flight.borrow().mark, FlightMark::Aborted);
    }

    /// A queued follow-up ends the running turn where its own header opens:
    /// two turns, each with its own steps and its own usage (no double
    /// counting), and no end line for either, since both finished.
    #[test]
    fn a_queued_follow_up_lands_each_mission_with_its_own_steps() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("first prompt"));
        let first = chain_with(2);
        t.chains.push(first.clone());
        t.open_chain = Some(first);
        // The follow-up's header finds turn 1 open with steps: the mode
        // closes the chain and ends it with the usage known so far.
        assert_eq!(t.unlanded_current(), Some(1));
        t.chains[0].borrow_mut().close(ChainState::Done);
        t.open_chain = None;
        assert!(!t.land_mission(1, 100, 200, 0.002, 0.5, None));
        t.begin_mission(Some("second prompt"));
        assert_eq!(t.unlanded_current(), None);
        let second = chain_with(1);
        t.chains.push(second.clone());
        t.open_chain = Some(second);
        assert!(!t.land_mission(2, 50, 60, 0.001, 0.3, None));
        let stats = |i: usize| {
            let flight = t.missions[i].flight.borrow();
            (flight.steps, flight.tokens.clone().unwrap_or_default())
        };
        assert_eq!(stats(0), (2, format!("{} tokens", format_tokens(300))));
        assert_eq!(stats(1), (1, format!("{} tokens", format_tokens(110))));
        let text = chat_text(&t.chat);
        assert!(!text.contains('⊗'), "{text}");
    }

    /// A turn with steps ends even when nothing was used: its time and
    /// tokens are recorded for the status line.
    #[test]
    fn a_mission_with_steps_lands_even_when_nothing_was_used() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("do it"));
        t.chains.push(chain_with(1));
        t.land_mission(1, 0, 0, 0.0, 0.5, None);
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.mark, FlightMark::Landed);
        assert_eq!(flight.tokens.as_deref(), Some("0 tokens"));
        assert_eq!(flight.cost.as_deref(), Some("$0.000"));
    }

    /// A stepless turn that finished ends silently, used tokens or not; its
    /// time still reads in the status line.
    #[test]
    fn a_stepless_mission_that_finished_stays_silent() {
        for (input, output) in [(10, 20), (0, 0)] {
            let mut t = fresh_transcript();
            t.begin_mission(Some("just talking"));
            assert!(!t.land_mission(1, input, output, 0.01, 0.5, Some(StopReason::Stop)));
            let text = chat_text(&t.chat);
            assert!(!text.contains('⊗'), "{text}");
            let flight = t.missions[0].flight.borrow();
            assert_eq!(flight.mark, FlightMark::Landed);
            assert!(flight.landed_time.is_some());
        }
    }

    /// The end line and the outline mark come from one mark: an errored turn
    /// failed and an aborted one was stopped, with steps or without; a turn
    /// that finished has no end line.
    #[test]
    fn the_turns_end_sets_the_outcome_on_the_end_line_and_the_outline() {
        let end_text = |stop: StopReason, steps: usize| {
            let mut t = fresh_transcript();
            t.begin_mission(Some("do it"));
            if steps > 0 {
                let chain = chain_with(steps);
                chain.borrow_mut().close(ChainState::Done);
                t.chains.push(chain);
            }
            if stop == StopReason::Error {
                t.set_mission_failure(Some("connection reset by peer".into()));
            }
            let shown = t.land_mission(1, 10, 20, 0.01, 0.5, Some(stop));
            let mark = t.missions[0].flight.borrow().mark;
            (chat_text(&t.chat), mark, shown)
        };
        for steps in [0, 2] {
            let (text, mark, shown) = end_text(StopReason::Error, steps);
            assert!(shown && text.contains("⊗ failed · 0.5s"), "{text}");
            assert_eq!(mark, FlightMark::DidNotLand);
            let (text, mark, shown) = end_text(StopReason::Aborted, steps);
            assert!(shown && text.contains("⊗ stopped · 0.5s"), "{text}");
            assert_eq!(mark, FlightMark::Aborted);
            let (text, mark, shown) = end_text(StopReason::Stop, steps);
            assert!(!shown && !text.contains('⊗'), "{text}");
            assert_eq!(mark, FlightMark::Landed);
        }
    }

    /// The user's abort ends the mission: it reads aborted even when a step
    /// failed on the way, and the step the abort cut short is no hit.
    #[test]
    fn an_abort_wins_over_a_failed_step_and_is_no_hit() {
        use hoocode_code_tui_widgets::outline::FlightMark;

        let mut t = fresh_transcript();
        t.begin_mission(Some("run it"));
        let chain = Rc::new(RefCell::new(ToolChainComponent::new()));
        for (id, interrupted) in [("failed", false), ("cut", true)] {
            let mut block = ToolExecutionComponent::new(
                "Shell",
                id,
                json!({"command": "make"}),
                ToolExecutionOptions::default(),
                None,
                "/",
            );
            block.update_result(
                ToolResult {
                    content: vec![Content::text("Operation aborted")],
                    details: json!({}),
                    is_error: true,
                },
                false,
            );
            if interrupted {
                block.set_interrupted();
            }
            chain.borrow_mut().add(Rc::new(RefCell::new(block)));
        }
        chain.borrow_mut().close(ChainState::Interrupted);
        t.chains.push(chain);
        assert_eq!(t.mission_tally(), (2, 1), "only the real failure is a hit");
        assert!(t.land_mission(1, 10, 20, 0.01, 0.5, Some(StopReason::Aborted)));
        let flight = t.missions[0].flight.borrow();
        assert_eq!(flight.mark, FlightMark::Aborted);
        assert_eq!((flight.steps, flight.hits), (2, 1));
        let text = chat_text(&t.chat);
        assert!(text.contains("⊗ stopped"), "{text}");
    }

    /// Calls a subagent's own run saw fail count as the mission's hits, not
    /// as steps, and keep counting once the run has settled.
    #[test]
    fn a_subagents_failed_calls_count_toward_the_missions_hits() {
        use hoocode_code_subagents::live;

        let mut t = fresh_transcript();
        t.begin_mission(Some("delegate it"));
        let mut agent = ToolExecutionComponent::new(
            "Agent",
            "call-agent-hits",
            json!({"subagent_type": "general-purpose", "description": "check", "prompt": "check"}),
            ToolExecutionOptions::default(),
            None,
            "/",
        );
        agent.update_result(
            ToolResult {
                content: vec![Content::text("done")],
                details: json!({"poolTaskId": "task-agent-hits"}),
                is_error: false,
            },
            false,
        );
        let chain = Rc::new(RefCell::new(ToolChainComponent::new()));
        chain.borrow_mut().add(Rc::new(RefCell::new(agent)));
        t.chains.push(chain);
        assert_eq!(t.mission_tally(), (1, 0));

        live::apply("task-agent-hits", &json!({"type": "task_started"}));
        for id in ["s1", "s2"] {
            live::apply(
                "task-agent-hits",
                &json!({"type": "tool_execution_start", "toolCallId": id, "toolName": "Read", "args": {"path": "x"}}),
            );
            live::apply(
                "task-agent-hits",
                &json!({"type": "tool_execution_end", "toolCallId": id, "isError": true,
                        "result": {"content": [{"type": "text", "text": "nope"}]}}),
            );
        }
        // Two failed sub-steps are two hits; the one Agent call is one step.
        assert_eq!(t.mission_tally(), (1, 2));
        live::apply("task-agent-hits", &json!({"type": "task_done"}));
        t.refresh_flight_marks();
        assert_eq!(t.mission_tally(), (1, 2));
        let flight = t.missions[0].flight.borrow();
        assert_eq!((flight.steps, flight.hits), (1, 2));
    }

    /// A removed chain pulls later turn starts down: turn 2 keeps its first
    /// chain and still ends with its own step.
    #[test]
    fn removing_a_whole_chain_keeps_the_later_missions_start() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("first"));
        let failed = chain_with(1);
        t.chains.push(failed.clone());
        t.open_chain = Some(failed.clone());
        t.begin_mission(Some("second"));
        assert_eq!(t.missions[1].start, 1);
        // The failed attempt's chain leaves after M2 began.
        let block = failed.borrow().tool_blocks()[0].clone();
        t.remove_tool_block(&block);
        assert!(t.chains.iter().all(|c| !Rc::ptr_eq(c, &failed)));
        assert_eq!(t.missions[1].start, 0);
        // Turn 2 still ends with its own step.
        let m2 = chain_with(1);
        t.chains.push(m2.clone());
        t.land_mission(2, 10, 20, 0.001, 0.2, None);
        assert_eq!(t.missions[1].flight.borrow().steps, 1);
        let rendered = strip_vt_control_characters(&m2.borrow_mut().render(100).join("\n"));
        // Tool rows carry no step number now: the chain still draws its call.
        assert!(rendered.contains(" ● "), "{rendered}");
        assert!(!rendered.contains(" 01 "), "{rendered}");
    }

    /// Taking a block out leaves the later chain drawing its calls (rows
    /// carry no number).
    #[test]
    fn removing_a_block_renumbers_the_later_steps() {
        let mut t = fresh_transcript();
        t.begin_mission(Some("m"));
        let first = chain_with(2);
        let second = chain_with(1);
        t.chains.push(first.clone());
        t.chains.push(second.clone());
        let dropped = first.borrow().tool_blocks()[0].clone();
        t.remove_tool_block(&dropped);
        let rendered = strip_vt_control_characters(&second.borrow_mut().render(100).join("\n"));
        assert!(rendered.contains(" ● "), "{rendered}");
        assert!(
            !rendered.contains(" 02 ") && !rendered.contains(" 03 "),
            "{rendered}"
        );
    }

    fn result(details: Option<Value>, duration_ms: Option<u64>) -> ToolResultMessage {
        ToolResultMessage {
            tool_call_id: "call-1".into(),
            tool_name: "Shell".into(),
            content: vec![Content::text("ok")],
            details,
            is_error: false,
            timestamp: 0,
            duration_ms,
        }
    }

    #[test]
    fn rebuilt_details_carry_the_stored_duration_into_the_tool_details() {
        let details = rebuilt_details(&result(Some(json!({"truncation": null})), Some(42)));
        assert_eq!(details, json!({"truncation": null, "durationMs": 42}));
        assert_eq!(
            rebuilt_details(&result(None, Some(7))),
            json!({"durationMs": 7})
        );
    }

    #[test]
    fn rebuilt_details_without_a_duration_are_the_tools_own() {
        assert_eq!(rebuilt_details(&result(None, None)), Value::Null);
        assert_eq!(
            rebuilt_details(&result(Some(json!({"k": 1})), None)),
            json!({"k": 1})
        );
        // Non-object details cannot carry a duration and are kept as they are.
        assert_eq!(
            rebuilt_details(&result(Some(json!("text")), Some(7))),
            json!("text")
        );
    }
}

pub(super) mod focus;

#[cfg(test)]
mod layer_goldens;
