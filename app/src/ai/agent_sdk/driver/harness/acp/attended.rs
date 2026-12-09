//! Attended desktop Pi experiment, enabled by the local loopback fixture.
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use ai_types::AIConversationId;
use anyhow::{Context as _, Result, anyhow, ensure};
use async_process::Child;
use cloud_object_models::HarnessModelConfig;
use command::Stdio;
use command::r#async::Command;
use futures::FutureExt;
use futures::channel::oneshot;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use warp_core::ui::appearance::Appearance;
use warp_multi_agent_api::response_event::{StreamFinished, stream_finished};
use warp_multi_agent_api::{ResponseEvent, response_event};
use warp_util::path::{EscapeChar, ShellFamily};
use warpui::r#async::executor::{Background, BackgroundTask};
use warpui::elements::{Container, Element, Flex, MouseStateHandle, ParentElement, Text};
use warpui::ui_components::button::ButtonVariant;
use warpui::ui_components::components::UiComponent as _;
use warpui::{AppContext, SingletonEntity, ViewContext, ViewSpawner};

use super::connection::{
    AcpConnection, AgentRequestHandler, InboundRequestId, Notifications, RpcError,
};
use super::mapping::{AcpTurnMapper, TurnEvent};
use super::model_config::configure_model_and_thinking_through_acp;
use super::policy::{PolicyDecision, PolicyRequest};
use super::protocol::{
    self, PermissionOptionKind, PermissionOutcome, PromptResponse, RequestPermissionParams,
    RequestPermissionResponse, SessionUpdateParams, StopReason,
};
use super::turn_driver::stream_finished_for;
use crate::ai::agent::CancellationReason;
use crate::ai::blocklist::agent_view::AgentViewEntryOrigin;
use crate::ai::blocklist::{BlocklistAIHistoryModel, ExternalHarnessCancel, ExternalHarnessTurn};
use crate::terminal::view::{TerminalAction, TerminalView};

#[path = "attended_handoff.rs"]
mod handoff;
#[path = "attended_persistence.rs"]
mod persistence;

const INTERRUPTED_STATUS: &str = "Pi turn interrupted. Any unconfirmed tool outcome is unknown. Check the workspace before using Handoff.";
const PROMPT: &str = "Write the fixture marker in this directory.";

struct TurnPrompt {
    brief: Option<handoff::Brief>,
    display: String,
    text: String,
}

impl TurnPrompt {
    fn pin(task: &str, source: Option<&Path>) -> Result<Self> {
        let Some(path) = source else {
            return Ok(Self {
                brief: None,
                display: task.into(),
                text: task.into(),
            });
        };
        let instructions = std::fs::read_to_string(path)
            .with_context(|| format!("read project instructions from {}", path.display()))?;
        ensure!(
            !instructions.trim().is_empty(),
            "project instructions are empty"
        );
        let hash = format!("{:x}", Sha256::digest(instructions.as_bytes()));
        let display = format!("{task}\n\nProject context {}", &hash[..12]);
        let text = format!("{display}\n{instructions}");
        Ok(Self {
            display,
            text,
            brief: None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestKey {
    conversation: AIConversationId,
    session: String,
    request: InboundRequestId,
    occurrence: Uuid,
}

#[derive(Clone, Copy, Debug)]
pub enum Decision {
    Allow,
    Deny,
    Cancel,
}

#[derive(Clone, Debug)]
pub enum Action {
    Compose,
    OpenSource(AIConversationId),
    Start,
    FollowUp(AIConversationId),
    Handoff(AIConversationId),
    Answer(RequestKey, Decision),
}

struct Pending {
    key: RequestKey,
    description: String,
    allow: Option<String>,
    answer: oneshot::Sender<Decision>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Source {
    brief: handoff::Brief,
    id: AIConversationId,
    cwd: PathBuf,
    goal: String,
    model: Option<String>,
}

pub(crate) struct Pane {
    source: Option<Source>,
    draft: Option<(AIConversationId, PathBuf)>,
    previous: Option<AIConversationId>,
    queued_handoff: Option<TurnPrompt>,
    opening_brief: Option<handoff::Brief>,
    adapter: PathBuf,
    state_dir: PathBuf,
    instructions_path: Option<PathBuf>,
    conversation: Option<AIConversationId>,
    idle_session: Option<PiSession>,
    resume_session: Option<persistence::Session>,
    local_turn: Option<Uuid>,
    cancel: Option<async_channel::Sender<ExternalHarnessCancel>>,
    turn: Option<ExternalHarnessTurn>,
    pending: VecDeque<Pending>,
    cancelling: bool,
    status: String,
    buttons: [MouseStateHandle; 6],
    task: Option<BackgroundTask>,
}

impl Drop for Pane {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Pane {
    pub(crate) fn from_environment() -> Option<Self> {
        let adapter = PathBuf::from(std::env::var_os("WARP_PI_FIXTURE_ADAPTER")?);
        adapter.is_absolute().then(|| Self::new(adapter))
    }

    fn new(adapter: PathBuf) -> Self {
        Self {
            adapter,
            state_dir: persistence::state_dir(),
            source: None,
            draft: None,
            previous: None,
            queued_handoff: None,
            opening_brief: None,
            instructions_path: std::env::var_os("WARP_PI_PROJECT_INSTRUCTIONS").map(PathBuf::from),
            conversation: None,
            idle_session: None,
            resume_session: None,
            local_turn: None,
            cancel: None,
            turn: None,
            pending: VecDeque::new(),
            cancelling: false,
            status: String::new(),
            buttons: Default::default(),
            task: None,
        }
    }

    fn can_follow_up(&self, id: AIConversationId) -> bool {
        self.source.as_ref().is_some_and(|source| source.id == id)
            && (self.idle_session.is_some() || self.resume_session.is_some())
    }

    fn answer(&mut self, key: &RequestKey, decision: Decision) -> bool {
        let Some(request) = self.pending.front() else {
            return false;
        };
        if self.cancelling
            || &request.key != key
            || (matches!(decision, Decision::Allow) && request.allow.is_none())
        {
            return false;
        }
        let request = self.pending.pop_front().unwrap();
        self.cancelling = matches!(decision, Decision::Cancel);
        let _ = request.answer.send(decision);
        if self.cancelling {
            if let Some(cancel) = &self.cancel {
                let _ = cancel.try_send(ExternalHarnessCancel);
            }
            self.pending.clear();
            self.status = "Cancelling Pi turn".into();
        }
        true
    }

    pub(crate) fn render(&self, view: &TerminalView, app: &AppContext) -> Box<dyn Element> {
        let appearance = Appearance::as_ref(app);
        let button = |label: &str, index: usize, action: Action| {
            appearance
                .ui_builder()
                .button(ButtonVariant::Outlined, self.buttons[index].clone())
                .with_text_label(label.to_owned())
                .build()
                .on_click(move |ctx, _, _| {
                    ctx.dispatch_typed_action(TerminalAction::AttendedPi(action.clone()));
                })
                .finish()
        };
        let mut row = Flex::row();
        let mut column = Flex::column();
        let pending = self
            .pending
            .front()
            .filter(|pending| view.active_conversation_id(app) == Some(pending.key.conversation));
        let label = if let Some(request) = pending {
            for (i, (label, decision)) in [
                ("Allow once", Decision::Allow),
                ("Deny", Decision::Deny),
                ("Cancel turn", Decision::Cancel),
            ]
            .into_iter()
            .enumerate()
            {
                if i != 0 || request.allow.is_some() {
                    row.add_child(button(
                        label,
                        i,
                        Action::Answer(request.key.clone(), decision),
                    ));
                }
            }
            &request.description
        } else {
            if self.conversation.is_none() {
                let label = if self.instructions_path.is_some() {
                    "Run Pi context fixture"
                } else {
                    "Run Pi write fixture"
                };
                row.add_child(button("New Pi task", 4, Action::Compose));
                row.add_child(button(label, 0, Action::Start));
                if let Some(id) = view.active_conversation_id(app)
                    && self.can_follow_up(id)
                {
                    row.add_child(button("Run Pi follow-up", 1, Action::FollowUp(id)));
                }
            }
            &self.status
        };
        if let Some(source) = &self.source
            && view.active_conversation_id(app) == Some(source.id)
            && self.conversation.is_none_or(|running| running == source.id)
            && self.queued_handoff.is_none()
        {
            row.add_child(button("Handoff", 3, Action::Handoff(source.id)));
        }
        if let Some(id) = self.previous
            && self
                .source
                .as_ref()
                .is_some_and(|s| Some(s.id) == view.active_conversation_id(app))
        {
            row.add_child(button("Open source", 5, Action::OpenSource(id)));
        }
        if !label.is_empty() {
            column.add_child(
                Text::new(
                    label.clone(),
                    appearance.ui_font_family(),
                    appearance.ui_font_size(),
                )
                .with_color(appearance.theme().foreground().into())
                .soft_wrap(true)
                .finish(),
            );
        }
        column.add_child(row.finish());
        Container::new(column.finish())
            .with_uniform_padding(6.)
            .finish()
    }
}

pub(crate) fn local_session(view: &TerminalView, ctx: &AppContext) -> Option<Value> {
    let pane = view.attended_pi.as_ref()?;
    let source = pane.source.as_ref()?;
    let pending = pane
        .pending
        .front()
        .filter(|request| request.key.conversation == source.id);
    let state = if pending.is_some() {
        "needs_input"
    } else if pane.conversation.is_some() {
        "running"
    } else if pane.status == INTERRUPTED_STATUS {
        "interrupted"
    } else if pane.can_follow_up(source.id) {
        "ready"
    } else {
        "stopped"
    };
    Some(json!({
        "conversation_id": source.id,
        "runtime": "pi",
        "cwd": source.cwd,
        "state": state,
        "status": pane.status,
        "pending_input": pending.map(|request| &request.description),
        "handoff_source": pane.previous,
        "selected_in_pane": view.active_conversation_id(ctx) == Some(source.id),
    }))
}

pub(crate) fn local_read(
    id: AIConversationId,
    offset: usize,
    session: Value,
    ctx: &AppContext,
) -> std::result::Result<Value, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};
    use warp_multi_agent_api::message::Message;

    let history = BlocklistAIHistoryModel::as_ref(ctx);
    let conversation = history.conversation(&id).ok_or_else(|| {
        ControlError::new(ErrorCode::MissingTarget, "Pi transcript is unavailable")
    })?;
    let messages = conversation.all_linearized_messages();
    if offset > messages.len() {
        return Err(ControlError::new(
            ErrorCode::InvalidParams,
            "transcript offset is out of range",
        ));
    }
    let end = messages.len().min(offset.saturating_add(50));
    let text = messages[offset..end]
        .iter()
        .filter_map(|message| match &message.message {
            Some(Message::UserQuery(query)) => Some(json!({ "role": "user", "text": query.query })),
            Some(Message::AgentOutput(output)) => {
                Some(json!({ "role": "assistant", "text": output.text }))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    Ok(
        json!({ "session": session, "messages": text, "next_offset": end, "has_more": end < messages.len() }),
    )
}

fn submission_path(pane: &Pane, id: AIConversationId, turn_id: Uuid) -> PathBuf {
    pane.state_dir
        .join("submissions")
        .join(format!("{id}-{turn_id}"))
}

pub(crate) fn local_turn_status(
    view: &TerminalView,
    id: AIConversationId,
    turn_id: Uuid,
) -> std::result::Result<Value, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};
    use persistence::SubmissionState;

    let pane = view.attended_pi.as_ref().expect("resolved Pi pane");
    let path = submission_path(pane, id, turn_id);
    let state = persistence::submission_state(&path)
        .map_err(|_| ControlError::new(ErrorCode::Internal, "could not read Pi turn status"))?
        .ok_or_else(|| ControlError::new(ErrorCode::MissingTarget, "unknown Pi turn ID"))?;
    let mut pending_input = None;
    let state = if state == SubmissionState::Unknown
        && pane.conversation == Some(id)
        && pane.local_turn == Some(turn_id)
    {
        pending_input = pane.pending.front().map(|request| &request.description);
        if pane.cancelling {
            SubmissionState::Cancelling
        } else if pending_input.is_some() {
            SubmissionState::NeedsInput
        } else if pane.turn.is_some() {
            SubmissionState::Running
        } else {
            SubmissionState::Starting
        }
    } else {
        state
    };
    Ok(json!({
        "conversation_id": id, "turn_id": turn_id, "state": state,
        "pending_input": pending_input,
        "tool_outcome_unknown": matches!(state, SubmissionState::Unknown | SubmissionState::Interrupted),
    }))
}

pub(crate) fn local_stop(
    view: &mut TerminalView,
    id: AIConversationId,
    turn_id: Uuid,
    ctx: &mut ViewContext<TerminalView>,
) -> std::result::Result<Value, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};

    let status = local_turn_status(view, id, turn_id)?;
    if matches!(
        status["state"].as_str(),
        Some("starting" | "running" | "needs_input")
    ) {
        let pane = view.attended_pi.as_mut().expect("resolved Pi pane");
        let cancel = pane.cancel.as_ref().ok_or_else(|| {
            ControlError::new(ErrorCode::TargetStateConflict, "Pi turn is finishing")
        })?;
        cancel.try_send(ExternalHarnessCancel).map_err(|_| {
            ControlError::new(ErrorCode::TargetStateConflict, "Pi turn is finishing")
        })?;
        pane.cancelling = true;
        pane.pending.clear();
        pane.status = "Cancelling Pi turn".into();
        ctx.notify();
        return local_turn_status(view, id, turn_id);
    }
    Ok(status)
}

pub(crate) fn local_send(
    view: &mut TerminalView,
    id: AIConversationId,
    request_id: Uuid,
    message: &str,
    ctx: &mut ViewContext<TerminalView>,
) -> std::result::Result<Value, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};

    if message.trim().is_empty() || message.len() > 32 * 1024 {
        return Err(ControlError::new(
            ErrorCode::InvalidParams,
            "message must contain 1 to 32768 bytes",
        ));
    }
    let pane = view.attended_pi.as_ref().expect("resolved Pi pane");
    let receipt = json!({ "conversation_id": id, "turn_id": request_id, "submission": "recorded" });
    let path = submission_path(pane, id, request_id);
    let digest = prompt_digest(message);
    match std::fs::read(&path) {
        Ok(saved) if saved == digest => return Ok(receipt),
        Ok(_) => {
            return Err(ControlError::new(
                ErrorCode::TargetStateConflict,
                "request ID already belongs to a different message",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return Err(ControlError::new(
                ErrorCode::Internal,
                "could not read Pi submission receipt",
            ));
        }
    }

    if view.active_conversation_id(ctx) != Some(id)
        || !pane.can_follow_up(id)
        || pane.conversation.is_some()
        || view
            .ai_controller()
            .as_ref(ctx)
            .native_prompt_conversation_id()
            .is_some()
    {
        return Err(ControlError::new(
            ErrorCode::TargetStateConflict,
            "select the resumable Pi conversation in its pane and wait for it to be ready",
        ));
    }
    let prompt = TurnPrompt::pin(message, pane.instructions_path.as_deref()).map_err(|_| {
        ControlError::new(
            ErrorCode::TargetStateConflict,
            "could not read Pi project instructions",
        )
    })?;
    persistence::reserve_submission(&path, &digest)
        .map_err(|_| ControlError::new(ErrorCode::Internal, "could not reserve Pi submission"))?;
    view.attended_pi.as_mut().unwrap().local_turn = Some(request_id);
    start_pinned_turn(view, Launch::FollowUp(id), prompt, ctx);
    Ok(receipt)
}

fn start_receipt(
    root: &Path,
    request_id: Uuid,
    cwd: &Path,
    message: &str,
) -> std::result::Result<Option<Value>, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};

    let internal = |_| ControlError::new(ErrorCode::Internal, "could not read Pi start receipt");
    let Some(start) = persistence::load_start(root, request_id).map_err(internal)? else {
        return Ok(None);
    };
    let path = root
        .join("submissions")
        .join(format!("{}-{request_id}", start.conversation));
    let saved = std::fs::read(path).map_err(|error| internal(error.into()))?;
    if start.cwd != cwd || saved != prompt_digest(message) {
        return Err(ControlError::new(
            ErrorCode::TargetStateConflict,
            "request ID already belongs to a different start",
        ));
    }
    Ok(Some(
        json!({ "conversation_id": start.conversation, "turn_id": request_id }),
    ))
}

/// Returns the original IDs when `request_id` already started a conversation.
pub(crate) fn local_start_receipt(
    request_id: Uuid,
    cwd: &Path,
    message: &str,
) -> std::result::Result<Option<Value>, local_control::ControlError> {
    start_receipt(&persistence::state_dir(), request_id, cwd, message)
}

/// Whether this pane can host a new conversation without displacing an existing one.
pub(crate) fn can_start(view: &TerminalView, ctx: &AppContext) -> bool {
    view.attended_pi
        .as_ref()
        .is_some_and(|pane| pane.source.is_none() && pane.conversation.is_none())
        && view
            .ai_controller()
            .as_ref(ctx)
            .native_prompt_conversation_id()
            .is_none()
}

pub(crate) fn local_start(
    view: &mut TerminalView,
    cwd: PathBuf,
    request_id: Uuid,
    message: &str,
    ctx: &mut ViewContext<TerminalView>,
) -> std::result::Result<Value, local_control::ControlError> {
    use local_control::{ControlError, ErrorCode};

    if !cwd.is_dir() {
        return Err(ControlError::new(
            ErrorCode::InvalidParams,
            "cwd must be an existing directory",
        ));
    }
    if !can_start(view, ctx) {
        return Err(ControlError::new(
            ErrorCode::TargetStateConflict,
            "no idle Pi pane is available",
        ));
    }
    let pane = view.attended_pi.as_ref().expect("checked Pi pane");
    let prompt = TurnPrompt::pin(message, pane.instructions_path.as_deref()).map_err(|_| {
        ControlError::new(
            ErrorCode::TargetStateConflict,
            "could not read Pi project instructions",
        )
    })?;
    let root = pane.state_dir.clone();
    compose(view, cwd.clone(), ctx);
    let id = view
        .attended_pi
        .as_ref()
        .and_then(|pane| pane.draft.as_ref())
        .map(|(id, _)| *id)
        .filter(|id| view.active_conversation_id(ctx) == Some(*id))
        .ok_or_else(|| {
            ControlError::new(ErrorCode::Internal, "could not open a Pi conversation")
        })?;
    let pane = view.attended_pi.as_ref().expect("checked Pi pane");
    let reserve = || {
        persistence::reserve_submission(
            &submission_path(pane, id, request_id),
            &prompt_digest(message),
        )?;
        persistence::reserve_start(
            &root,
            request_id,
            &persistence::Start {
                conversation: id,
                cwd: cwd.clone(),
            },
        )
    };
    reserve()
        .map_err(|_| ControlError::new(ErrorCode::Internal, "could not reserve Pi submission"))?;
    view.attended_pi.as_mut().unwrap().local_turn = Some(request_id);
    start_pinned_turn(view, Launch::New(cwd, Some(id)), prompt, ctx);
    if view
        .attended_pi
        .as_ref()
        .is_none_or(|pane| pane.conversation != Some(id))
    {
        return Err(ControlError::new(
            ErrorCode::Internal,
            "Pi turn did not start",
        ));
    }
    Ok(json!({ "conversation_id": id, "turn_id": request_id }))
}

pub(crate) fn restore(
    view: &mut TerminalView,
    conversation_ids: &[AIConversationId],
    ctx: &mut ViewContext<TerminalView>,
) {
    let active = view.active_conversation_id(ctx);
    let Some(pane) = &mut view.attended_pi else {
        return;
    };
    let mut records = HashMap::new();
    let mut attended = Vec::new();
    for &id in conversation_ids {
        match persistence::Conversation::load(&pane.state_dir, id) {
            Ok(Some(record)) => {
                attended.push(id);
                records.insert(id, record);
            }
            Ok(None) => {}
            Err(error) => {
                attended.push(id);
                if active == Some(id) {
                    pane.status = format!("Pi · {error:#}");
                }
            }
        }
    }
    let current = active.or_else(|| {
        let mut destinations = records
            .keys()
            .filter(|&&id| !records.values().any(|record| record.previous == Some(id)));
        let destination = *destinations.next()?;
        destinations.next().is_none().then_some(destination)
    });
    if let Some(mut id) = current {
        for _ in 0..records.len() {
            let mut successors = records
                .values()
                .filter(|record| record.previous == Some(id));
            let Some(destination) = successors.next() else {
                break;
            };
            if successors.next().is_some() {
                break;
            }
            id = destination.source.id;
        }
        if let Some(mut record) = records.remove(&id) {
            if let Some(previous) = record.previous {
                attended.push(previous);
            }
            match record.turn_state {
                persistence::TurnState::Completed => {
                    pane.status = "Pi session restored".into();
                    pane.resume_session = Some(record.session);
                }
                persistence::TurnState::Stopped => {
                    pane.status = "Pi turn stopped".into();
                }
                persistence::TurnState::Interrupted => {
                    pane.status = INTERRUPTED_STATUS.into();
                    record.source.brief.mark_interrupted();
                }
            }
            pane.previous = record.previous;
            pane.source = Some(record.source);
        }
    }
    view.input().update(ctx, |input, _| {
        input.attended_conversations.extend(attended);
    });
}

pub(crate) fn handle_action(
    view: &mut TerminalView,
    action: &Action,
    ctx: &mut ViewContext<TerminalView>,
) {
    match action {
        Action::OpenSource(id) => {
            if view
                .attended_pi
                .as_ref()
                .is_some_and(|pane| pane.previous == Some(*id))
            {
                view.enter_agent_view_for_conversation(
                    None,
                    AgentViewEntryOrigin::ConversationSelector,
                    *id,
                    ctx,
                );
                ctx.dispatch_global_action("workspace:save_app", ());
            }
        }
        Action::Compose => {
            if let Some(cwd) = view.active_session_path_if_local(ctx) {
                compose(view, cwd, ctx);
            }
        }
        Action::Start => {
            if let Some(cwd) = view.active_session_path_if_local(ctx) {
                start_turn(view, Launch::New(cwd, None), fixture_task(view), ctx);
            }
        }
        Action::FollowUp(id) => start_turn(view, Launch::FollowUp(*id), fixture_task(view), ctx),
        Action::Handoff(id) => request_handoff(view, *id, ctx),
        Action::Answer(key, decision) => {
            if view.active_conversation_id(ctx) != Some(key.conversation) {
                return;
            }
            let Some(pane) = &mut view.attended_pi else {
                return;
            };
            if pane.answer(key, *decision) {
                ctx.notify();
            }
        }
    }
}

fn compose(view: &mut TerminalView, cwd: PathBuf, ctx: &mut ViewContext<TerminalView>) {
    if !view
        .attended_pi
        .as_ref()
        .is_some_and(|p| p.conversation.is_none())
    {
        return;
    }
    view.enter_agent_view_for_new_conversation(
        None,
        AgentViewEntryOrigin::ConversationSelector,
        ctx,
    );
    if let Some(id) = view.active_conversation_id(ctx) {
        view.attended_pi.as_mut().unwrap().draft = Some((id, cwd));
        view.input().update(ctx, |input, _| {
            input.attended_conversations.insert(id);
        });
    }
}

pub(crate) fn submit(
    view: &mut TerminalView,
    id: AIConversationId,
    prompt: &str,
    ctx: &mut ViewContext<TerminalView>,
) {
    if view.active_conversation_id(ctx) != Some(id) {
        return;
    }
    let Some(pane) = &view.attended_pi else {
        return;
    };
    let launch = if let Some((_, cwd)) = pane.draft.as_ref().filter(|(draft, _)| *draft == id) {
        Launch::New(cwd.clone(), Some(id))
    } else {
        Launch::FollowUp(id)
    };
    if pane.conversation.is_some() {
        return;
    }
    start_turn(view, launch, prompt, ctx);
    if view
        .attended_pi
        .as_ref()
        .is_some_and(|pane| pane.conversation == Some(id))
    {
        view.input().update(ctx, |input, ctx| {
            if input.buffer_text(ctx) == prompt {
                input.clear_buffer_and_reset_undo_stack(ctx);
            }
        });
    }
}

fn fixture_task(view: &TerminalView) -> &'static str {
    if view
        .attended_pi
        .as_ref()
        .is_some_and(|p| p.instructions_path.is_some())
    {
        "Report the shared project instructions for this turn."
    } else {
        PROMPT
    }
}

fn request_handoff(
    view: &mut TerminalView,
    id: AIConversationId,
    ctx: &mut ViewContext<TerminalView>,
) {
    if view.active_conversation_id(ctx) != Some(id) {
        return;
    }
    let Some(pane) = view.attended_pi.as_mut() else {
        return;
    };
    let Some(source) = pane.source.as_ref().filter(|s| s.id == id) else {
        return;
    };
    if pane.queued_handoff.is_some() || pane.conversation.is_some_and(|running| running != id) {
        return;
    }
    let Some(history) = BlocklistAIHistoryModel::as_ref(ctx).conversation(&id) else {
        return;
    };
    let prompt = match handoff::snapshot(source, history, pane) {
        Ok(prompt) => prompt,
        Err(error) => {
            pane.status = format!("Pi · {error:#}");
            ctx.notify();
            return;
        }
    };
    if let Some(cancel) = &pane.cancel {
        pane.queued_handoff = Some(prompt);
        pane.cancelling = true;
        // Pending handlers stay blocked until the adapter receives session/cancel.
        for pending in pane.pending.drain(..) {
            let _ = pending.answer.send(Decision::Cancel);
        }
        let _ = cancel.try_send(ExternalHarnessCancel);
        pane.status = "Stopping Pi for handoff".into();
        ctx.notify();
    } else {
        let cwd = source.cwd.clone();
        start_pinned_turn(view, Launch::Handoff(cwd), prompt, ctx);
    }
}

fn activate_handoff(
    view: &mut TerminalView,
    id: AIConversationId,
    ctx: &mut ViewContext<TerminalView>,
) {
    let pane = view.attended_pi.as_mut().unwrap();
    if let Some(source) = &mut pane.source
        && source.id != id
        && pane.conversation == Some(id)
    {
        source.brief = pane.opening_brief.take().expect("handoff snapshot");
        let previous = source.id;
        source.id = id;
        pane.resume_session = None;
        pane.previous = Some(previous);
        if view.active_conversation_id(ctx) == Some(previous) {
            view.enter_agent_view_for_conversation(
                None,
                AgentViewEntryOrigin::ConversationSelector,
                id,
                ctx,
            );
            ctx.dispatch_global_action("workspace:save_app", ());
        }
    }
}

enum Launch {
    Handoff(PathBuf),
    New(PathBuf, Option<AIConversationId>),
    FollowUp(AIConversationId),
}

fn start_turn(
    view: &mut TerminalView,
    launch: Launch,
    task: &str,
    ctx: &mut ViewContext<TerminalView>,
) {
    let Some(pane) = &view.attended_pi else {
        return;
    };
    let prompt = match TurnPrompt::pin(task, pane.instructions_path.as_deref()) {
        Ok(prompt) => prompt,
        Err(error) => {
            view.attended_pi.as_mut().unwrap().status = format!("Pi · {error:#}");
            ctx.notify();
            return;
        }
    };
    start_pinned_turn(view, launch, prompt, ctx);
}

fn start_pinned_turn(
    view: &mut TerminalView,
    launch: Launch,
    mut prompt: TurnPrompt,
    ctx: &mut ViewContext<TerminalView>,
) {
    let Some(pane) = &view.attended_pi else {
        return;
    };
    if pane.conversation.is_some()
        || view
            .ai_controller()
            .as_ref(ctx)
            .native_prompt_conversation_id()
            .is_some()
    {
        return;
    }
    let existing = match &launch {
        Launch::New(..) | Launch::Handoff(_) => None,
        Launch::FollowUp(id) => {
            if view.active_conversation_id(ctx) != Some(*id) || !pane.can_follow_up(*id) {
                return;
            }
            Some(*id)
        }
    };
    let adapter = pane.adapter.clone();
    let escape = view
        .active_session_shell_type(ctx)
        .map(ShellFamily::from)
        .unwrap_or(ShellFamily::Posix)
        .escape_char();
    let conversation = view.ai_controller().update(ctx, |controller, ctx| {
        controller.bind_native_prompt_conversation(
            match &launch {
                Launch::New(_, draft) => *draft,
                _ => existing,
            },
            ctx,
        )
    });
    view.input().update(ctx, |input, _| {
        input.attended_conversations.insert(conversation);
    });
    let pane = view.attended_pi.as_mut().unwrap();
    pane.conversation = Some(conversation);
    pane.cancelling = false;
    pane.status = "Starting Pi".into();
    let is_handoff = matches!(launch, Launch::Handoff(_));
    pane.opening_brief = prompt.brief.take();
    if let Launch::New(cwd, _) = &launch {
        pane.draft = None;
        pane.previous = None;
        pane.resume_session = None;
        pane.source = Some(Source {
            brief: Default::default(),
            id: conversation,
            cwd: cwd.clone(),
            goal: if pane.instructions_path.is_some() {
                prompt
                    .display
                    .rsplit_once("\n\nProject context ")
                    .map_or(&*prompt.display, |(task, _)| task)
            } else {
                &prompt.display
            }
            .to_owned(),
            model: None,
        });
    }
    if !is_handoff && existing.is_none() {
        view.enter_agent_view_for_conversation(
            None,
            AgentViewEntryOrigin::ConversationSelector,
            conversation,
            ctx,
        );
    }
    if !is_handoff && view.active_conversation_id(ctx) != Some(conversation) {
        view.ai_controller().update(ctx, |controller, ctx| {
            controller.unbind_native_prompt_conversation(ctx)
        });
        let pane = view.attended_pi.as_mut().unwrap();
        pane.conversation = None;
        pane.status = "Could not open the Pi conversation".into();
        ctx.notify();
        return;
    }
    let (cancel, cancels) = async_channel::unbounded();
    let pane = view.attended_pi.as_mut().unwrap();
    let mut idle = pane
        .idle_session
        .take()
        .filter(|_| existing.is_some() || is_handoff);
    pane.cancel = Some(cancel.clone());
    view.ai_controller().update(ctx, |controller, _| {
        controller.set_external_harness_cancel_sink(cancel)
    });
    let pane = view.attended_pi.as_ref().unwrap();
    let source = pane.source.as_ref().expect("Pi launch source").clone();
    let resume = pane.resume_session.clone();
    let state_dir = pane.state_dir.clone();
    let submission = pane
        .local_turn
        .map(|id| submission_path(pane, conversation, id));
    let foreground = Arc::new(ctx.spawner());
    let background = ctx.background_executor().clone();
    let task = background.clone().spawn(async move {
        let mut prompt_sent = false;
        let result = async {
            let mut session = match launch {
                Launch::New(cwd, _) | Launch::Handoff(cwd) => {
                    open_session(
                        adapter,
                        &cwd,
                        conversation,
                        escape,
                        foreground.clone(),
                        background,
                        SessionOpen::New(source.model.as_deref()),
                    )
                    .await?
                }
                Launch::FollowUp(_) => {
                    if let Some(prior) = &mut idle
                        && prior.child.try_status()?.is_none()
                        && !prior.notifications.is_closed()
                    {
                        idle.take().expect("idle session")
                    } else {
                        let prior = idle
                            .as_ref()
                            .map(|session| &session.record)
                            .or(resume.as_ref())
                            .context("Pi session ended")?;
                        open_session(
                            adapter,
                            &source.cwd,
                            conversation,
                            escape,
                            foreground.clone(),
                            background,
                            SessionOpen::Restore(prior, source.model.as_deref()),
                        )
                        .await
                        .context("Could not restore the previous Pi session")?
                    }
                }
            };
            if !is_handoff {
                drop(idle.take());
            }
            session
                .record
                .user_history
                .push(prompt_digest(&prompt.text));
            let (reason, unknown_tool_outcome) = run_turn(
                &session,
                prompt,
                existing.is_none(),
                &state_dir,
                &foreground,
                cancels,
                &mut prompt_sent,
            )
            .await?;
            Ok::<_, anyhow::Error>((reason, unknown_tool_outcome, session))
        }
        .await;
        if let Some(path) = submission {
            use persistence::SubmissionState;
            let state = match &result {
                Err(_) if !prompt_sent => SubmissionState::FailedToStart,
                Err(_) | Ok((_, true, _)) => SubmissionState::Interrupted,
                Ok((StopReason::EndTurn, false, _)) => SubmissionState::Completed,
                Ok((StopReason::Cancelled, false, _)) => SubmissionState::Cancelled,
                Ok((_, false, _)) => SubmissionState::Stopped,
            };
            // A missing outcome keeps the receipt in the unknown state after restart.
            let _ = persistence::save_submission_state(&path, state);
        }
        let _ = foreground
            .spawn(move |view, ctx| {
                let pane = view.attended_pi.as_mut().unwrap();
                let turn = pane.turn.take();
                let failed_setup = is_handoff && turn.is_none() && result.is_err();
                pane.cancel = None;
                pane.local_turn = None;
                pane.opening_brief = None;
                pane.idle_session = idle.filter(|session| {
                    pane.source
                        .as_ref()
                        .is_some_and(|s| s.id == session.conversation)
                });
                let unknown_tool_outcome = matches!(&result, Ok((_, true, _)));
                let result = result.map(|(reason, unknown_tool_outcome, session)| {
                    if session_stays_idle(&reason, unknown_tool_outcome) {
                        pane.idle_session = Some(session);
                    }
                    reason
                });
                pane.status = match &result {
                    Ok(_) if unknown_tool_outcome => INTERRUPTED_STATUS.into(),
                    Ok(reason) => format!("Pi · {reason:?}"),
                    Err(error) => format!("Pi · {error:#}"),
                };
                pane.pending.clear();
                pane.conversation = None;
                view.ai_controller().update(ctx, |controller, ctx| {
                    if let Some(turn) = turn {
                        if matches!(result, Ok(StopReason::Cancelled)) {
                            controller.cancel_external_harness_turn(
                                &turn.stream_id,
                                CancellationReason::ManuallyCancelled,
                                ctx,
                            );
                        } else {
                            let finished = match result {
                                Ok(reason) => stream_finished_for(reason),
                                Err(error) => StreamFinished {
                                    reason: Some(stream_finished::Reason::InternalError(
                                        stream_finished::InternalError {
                                            message: error.to_string(),
                                        },
                                    )),
                                    ..Default::default()
                                },
                            };
                            controller.apply_external_harness_event(
                                &turn.stream_id,
                                ResponseEvent {
                                    r#type: Some(response_event::Type::Finished(finished)),
                                },
                                ctx,
                            );
                        }
                    }
                    controller.unbind_native_prompt_conversation(ctx);
                });
                if failed_setup {
                    let terminal_id = view.id();
                    BlocklistAIHistoryModel::handle(ctx).update(ctx, |history, ctx| {
                        history.remove_conversation(conversation, terminal_id, ctx);
                    });
                }
                let active = view.active_conversation_id(ctx);
                let pane = view.attended_pi.as_mut().unwrap();
                if let Some(prompt) = pane.queued_handoff.take()
                    && let Some(source) = &pane.source
                    && active == Some(conversation)
                {
                    let cwd = source.cwd.clone();
                    start_pinned_turn(view, Launch::Handoff(cwd), prompt, ctx);
                }
                ctx.notify();
            })
            .await;
    });
    view.attended_pi.as_mut().unwrap().task = Some(task);
    ctx.notify();
}

struct PiSession {
    model: Option<String>,
    child: Child,
    record: persistence::Session,
    connection: AcpConnection,
    notifications: Notifications,
    id: String,
    conversation: AIConversationId,
}

enum SessionOpen<'a> {
    New(Option<&'a str>),
    Restore(&'a persistence::Session, Option<&'a str>),
}

#[derive(Deserialize)]
struct OpenedSession {
    #[serde(flatten)]
    session: protocol::NewSessionResponse,
    models: Option<SelectedModel>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SelectedModel {
    current_model_id: String,
}

async fn open_session(
    adapter: PathBuf,
    cwd: &Path,
    conversation: AIConversationId,
    escape: EscapeChar,
    foreground: Arc<ViewSpawner<TerminalView>>,
    background: Arc<Background>,
    open: SessionOpen<'_>,
) -> Result<PiSession> {
    let mut child = Command::new(adapter)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let session = Arc::new(OnceLock::new());
    let handler = handler(foreground, conversation, session.clone(), escape);
    let (connection, notifications) = AcpConnection::new(
        child.stdout.take().context("Pi stdout")?,
        child.stdin.take().context("Pi stdin")?,
        handler,
        &background,
    );
    let (record, model) = tokio::time::timeout(super::HANDSHAKE_TIMEOUT, async {
        let init: protocol::InitializeResponse = connection
            .request(
                protocol::METHOD_INITIALIZE,
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await?;
        ensure!(
            init.protocol_version == protocol::PROTOCOL_VERSION,
            "unsupported Pi ACP version"
        );
        if let SessionOpen::Restore(prior, model) = open {
            ensure!(
                init.agent_capabilities.load_session,
                "Pi cannot load saved sessions"
            );
            let _: Option<protocol::LoadSessionResponse> = connection
                .request(
                    protocol::METHOD_SESSION_LOAD,
                    protocol::LoadSessionParams {
                        session_id: prior.id.clone(),
                        cwd: cwd.display().to_string(),
                        mcp_servers: vec![],
                    },
                )
                .await?;
            // Pi can open an empty transcript at a missing session path. Check its replay
            // before sending new work, and keep replayed actions out of Warp's history.
            let mut replay = Vec::new();
            while let Ok(note) = notifications.try_recv() {
                if note.method == protocol::METHOD_SESSION_UPDATE
                    && note.params["sessionId"].as_str() == Some(prior.id.as_str())
                    && note
                        .params
                        .pointer("/update/sessionUpdate")
                        .and_then(Value::as_str)
                        == Some("user_message_chunk")
                    && let Some(text) = note
                        .params
                        .pointer("/update/content/text")
                        .and_then(Value::as_str)
                {
                    replay.push(prompt_digest(text));
                }
            }
            ensure!(
                replay == prior.user_history,
                "saved Pi user history does not match this conversation"
            );
            return Ok((prior.clone(), model.map(str::to_owned)));
        }
        let mut opened: OpenedSession = connection
            .request(
                protocol::METHOD_SESSION_NEW,
                protocol::NewSessionParams {
                    cwd: cwd.display().to_string(),
                    mcp_servers: vec![],
                },
            )
            .await?;
        let mut model = opened.models.map(|m| m.current_model_id);
        if let SessionOpen::New(Some(expected)) = open
            && model.as_deref() != Some(expected)
        {
            let config = HarnessModelConfig {
                model_id: expected.to_owned(),
                reasoning_level: None,
            };
            configure_model_and_thinking_through_acp(
                &connection,
                &mut opened.session,
                Some(&config),
            )
            .await?;
            model = Some(expected.to_owned());
        }
        Ok::<_, anyhow::Error>((
            persistence::Session {
                id: opened.session.session_id,
                task_id: Uuid::new_v4().to_string(),
                user_history: Vec::new(),
            },
            model,
        ))
    })
    .await??;
    session.set(record.id.clone()).expect("single session");
    Ok(PiSession {
        model,
        child,
        id: record.id.clone(),
        record,
        connection,
        notifications,
        conversation,
    })
}

fn prompt_digest(text: &str) -> [u8; 32] {
    Sha256::digest(text.trim().as_bytes()).into()
}

async fn run_turn(
    session: &PiSession,
    prompt: TurnPrompt,
    initial: bool,
    state_dir: &Path,
    foreground: &ViewSpawner<TerminalView>,
    cancels: async_channel::Receiver<ExternalHarnessCancel>,
    prompt_sent: &mut bool,
) -> Result<(StopReason, bool)> {
    let conversation = session.conversation;
    let connection = &session.connection;
    let notifications = &session.notifications;
    let id = &session.id;
    let model = session.model.clone();
    let record = session.record.clone();
    let (request_id, mut awaiting_handoff, mut saved) = foreground
        .spawn(move |view, ctx| {
            let turn = view
                .ai_controller()
                .update(ctx, |controller, ctx| {
                    controller.begin_external_harness_turn(conversation, None, ctx)
                })
                .map_err(|e| anyhow!("{e}"))?;
            let request = turn.request_id.clone();
            let pane = view.attended_pi.as_mut().unwrap();
            let source = pane.source.as_mut().context("missing Pi conversation")?;
            let awaiting_handoff = source.id != conversation;
            let previous = if awaiting_handoff {
                Some(source.id)
            } else {
                source.model.clone_from(&model);
                pane.previous
            };
            let mut source = source.clone();
            if awaiting_handoff {
                source.brief = pane
                    .opening_brief
                    .clone()
                    .context("missing handoff snapshot")?;
                source.id = conversation;
                source.model = model;
            }
            let saved = persistence::Conversation {
                source,
                previous,
                session: record,
                turn_state: persistence::TurnState::Interrupted,
            };
            pane.turn = Some(turn);
            pane.status = "Pi is running".into();
            ctx.notify();
            Ok::<_, anyhow::Error>((request, awaiting_handoff, saved))
        })
        .await??;
    let mut mapper = AcpTurnMapper::new(
        session.record.task_id.clone(),
        request_id,
        Default::default(),
    );
    let opening = if initial {
        mapper.initial_actions(&prompt.display, None)
    } else {
        vec![mapper.user_query_action(&prompt.display, None)]
    };
    if cancels.try_recv().is_ok() {
        return Ok((StopReason::Cancelled, false));
    }
    saved.save(state_dir)?;
    apply(
        foreground,
        conversation,
        &mut mapper,
        vec![TurnEvent::Actions(opening)],
    )
    .await?;
    foreground
        .spawn(move |view, ctx| {
            // Startup filters out conversations without persisted tasks, including an interrupted first turn.
            BlocklistAIHistoryModel::handle(ctx).update(ctx, |history, ctx| {
                if let Some(task) = history.conversation_mut(&conversation) {
                    task.write_updated_conversation_state(ctx);
                }
            });
            if !awaiting_handoff {
                ctx.dispatch_global_action("workspace:save_app", ());
                view.attended_pi.as_mut().unwrap().resume_session = None;
            }
        })
        .await?;
    *prompt_sent = true;
    let submission = connection
        .send_request::<_, PromptResponse>(
            protocol::METHOD_SESSION_PROMPT,
            protocol::PromptParams {
                session_id: id.clone(),
                prompt: vec![protocol::ContentBlock::Text { text: prompt.text }],
            },
        )
        .await;
    let show_destination =
        || foreground.spawn(move |view, ctx| activate_handoff(view, conversation, ctx));
    let mut response = match submission {
        Ok(response) => response,
        Err(error) => {
            if awaiting_handoff {
                show_destination().await?;
            }
            return Err(error.context(
                "Pi prompt delivery is uncertain. Inspect this conversation before retrying.",
            ));
        }
    };
    let update = |note: super::connection::InboundNotification,
                  mapper: &mut AcpTurnMapper|
     -> Result<Vec<TurnEvent>> {
        if note.method != protocol::METHOD_SESSION_UPDATE
            || note.params.get("sessionId").and_then(Value::as_str) != Some(id.as_str())
        {
            return Ok(vec![]);
        }
        let params: SessionUpdateParams = serde_json::from_value(note.params)?;
        Ok(mapper.map_update(params.update))
    };
    let result = async {
        loop {
            tokio::select! {
                answer = &mut response => break answer,
                note = notifications.recv() => {
                    let events = update(note?, &mut mapper)?;
                    if awaiting_handoff && !events.is_empty() {
                        show_destination().await?;
                        awaiting_handoff = false;
                    }
                    apply(foreground, conversation, &mut mapper, events).await?;
                }
                Ok(ExternalHarnessCancel) = cancels.recv() => {
                    foreground.spawn(|view, ctx| {
                        let pane = view.attended_pi.as_mut().unwrap();
                        pane.cancelling = true;
                        pane.pending.clear();
                        pane.status = "Cancelling Pi turn".into();
                        ctx.notify();
                    }).await?;
                    connection.notify(protocol::METHOD_SESSION_CANCEL, protocol::CancelParams {session_id: id.clone()}).await?;
                    connection.cancel_pending_permission_requests(id).await;
                    break tokio::time::timeout(Duration::from_secs(15), &mut response).await?;
                }
            }
        }
    }
    .await;
    while let Ok(note) = notifications.try_recv() {
        let events = update(note, &mut mapper)?;
        apply(foreground, conversation, &mut mapper, events).await?;
    }
    if awaiting_handoff && matches!(&result, Err(error) if error.is::<RpcError>()) {
        persistence::Conversation::remove(state_dir, conversation)?;
    } else if awaiting_handoff {
        // A disconnected adapter may already have accepted the prompt. Keep its receipt visible.
        show_destination().await?;
    }
    let result = result.with_context(|| {
        if mapper.unfinished_tool_call_ids().next().is_some() {
            "Pi turn interrupted before a tool result arrived. The tool outcome is unknown. Check the workspace before retrying."
        } else {
            "Pi turn interrupted before completion."
        }
    })?;
    let unknown_tool_outcome = matches!(result.stop_reason, StopReason::Cancelled)
        && mapper.unfinished_tool_call_ids().next().is_some();
    let events = mapper.finish_events();
    apply(foreground, conversation, &mut mapper, events).await?;
    saved.turn_state = match result.stop_reason {
        StopReason::EndTurn => persistence::TurnState::Completed,
        StopReason::Cancelled if unknown_tool_outcome => persistence::TurnState::Interrupted,
        StopReason::Cancelled
        | StopReason::MaxTokens
        | StopReason::MaxTurnRequests
        | StopReason::Refusal
        | StopReason::Unknown => persistence::TurnState::Stopped,
    };
    saved.save(state_dir)?;
    Ok((result.stop_reason, unknown_tool_outcome))
}

/// A completed turn, or a cancelled turn with no unfinished tool call, leaves the Pi
/// session idle, so the conversation can take a follow-up without replaying the prompt.
fn session_stays_idle(reason: &StopReason, unknown_tool_outcome: bool) -> bool {
    match reason {
        StopReason::EndTurn => true,
        StopReason::Cancelled => !unknown_tool_outcome,
        _ => false,
    }
}

async fn apply(
    foreground: &ViewSpawner<TerminalView>,
    conversation: AIConversationId,
    mapper: &mut AcpTurnMapper,
    events: Vec<TurnEvent>,
) -> Result<()> {
    for event in events {
        let request = foreground
            .spawn(move |view, ctx| {
                let controller = view.ai_controller().clone();
                let pane = view.attended_pi.as_mut().unwrap();
                let turn = pane.turn.as_mut().context("Pi turn ended")?;
                controller.update(ctx, |controller, ctx| {
                    let kind = match event {
                        TurnEvent::Actions(actions) => {
                            response_event::Type::ClientActions(response_event::ClientActions {
                                actions,
                            })
                        }
                        TurnEvent::SegmentBoundary => {
                            controller.apply_external_harness_event(
                                &turn.stream_id,
                                ResponseEvent {
                                    r#type: Some(response_event::Type::Finished(
                                        stream_finished_for(StopReason::EndTurn),
                                    )),
                                },
                                ctx,
                            );
                            *turn = controller
                                .begin_external_harness_turn(conversation, None, ctx)
                                .map_err(|e| anyhow!("{e}"))?;
                            return Ok(Some(turn.request_id.clone()));
                        }
                    };
                    controller.apply_external_harness_event(
                        &turn.stream_id,
                        ResponseEvent { r#type: Some(kind) },
                        ctx,
                    );
                    Ok::<_, anyhow::Error>(None)
                })
            })
            .await??;
        if let Some(request) = request {
            mapper.start_segment(request);
        }
    }
    Ok(())
}

fn handler(
    foreground: Arc<ViewSpawner<TerminalView>>,
    conversation: AIConversationId,
    session: Arc<OnceLock<String>>,
    escape: EscapeChar,
) -> AgentRequestHandler {
    Arc::new(move |request, method, params| {
        if method != protocol::METHOD_REQUEST_PERMISSION {
            return futures::future::ready(Err(RpcError::method_not_found(method))).boxed();
        }
        let foreground = foreground.clone();
        let session = session.get().cloned();
        async move {
            let session = session
                .filter(|s| params.get("sessionId").and_then(Value::as_str) == Some(s.as_str()))
                .ok_or_else(|| RpcError::internal("unexpected Pi session"))?;
            let params: RequestPermissionParams =
                serde_json::from_value(params).map_err(RpcError::internal)?;
            let option = |kind| {
                params
                    .options
                    .iter()
                    .find(|o| o.kind == kind)
                    .map(|o| o.option_id.clone())
            };
            let allow = option(PermissionOptionKind::AllowOnce);
            let reject = option(PermissionOptionKind::RejectOnce)
                .or_else(|| option(PermissionOptionKind::RejectAlways));
            let (answer, wait) = oneshot::channel();
            let mut description = params
                .tool_call
                .title
                .clone()
                .unwrap_or_else(|| "Pi requests permission".into());
            if let Some(message) = params
                .tool_call
                .raw_input
                .as_ref()
                .and_then(|input| input.get("message"))
                .and_then(Value::as_str)
            {
                description.push('\n');
                description.push_str(message);
            }
            for item in params.tool_call.content.iter().flatten() {
                if let protocol::ToolCallContent::Content { content } = item {
                    description.push('\n');
                    description.push_str(&content.as_text());
                }
            }
            let policy = PolicyRequest::for_tool_call(&params.tool_call);
            let pending = Pending {
                key: RequestKey {
                    conversation,
                    session,
                    request,
                    occurrence: Uuid::new_v4(),
                },
                description,
                allow: allow.clone(),
                answer,
            };
            let shown = foreground
                .spawn(move |view, ctx| {
                    let controller = view.ai_controller().as_ref(ctx);
                    if controller.native_prompt_conversation_id() != Some(conversation)
                        || policy.is_some_and(|p| {
                            matches!(
                                p.evaluate(controller, view.id(), escape, ctx),
                                PolicyDecision::Deny { .. }
                            )
                        })
                    {
                        return false;
                    }
                    let pane = view.attended_pi.as_mut().unwrap();
                    if pane.conversation != Some(conversation)
                        || pane.cancelling
                        || pane.turn.is_none()
                    {
                        return false;
                    }
                    pane.pending.push_back(pending);
                    activate_handoff(view, conversation, ctx);
                    ctx.notify();
                    true
                })
                .await
                .map_err(RpcError::internal)?;
            let selected = if shown {
                match wait.await {
                    Ok(Decision::Allow) => allow,
                    Ok(Decision::Deny) => reject,
                    Ok(Decision::Cancel) => return futures::future::pending().await,
                    Err(_) => None,
                }
            } else {
                reject
            };
            let outcome = selected.map_or(PermissionOutcome::Cancelled, |option_id| {
                PermissionOutcome::Selected { option_id }
            });
            serde_json::to_value(RequestPermissionResponse { outcome }).map_err(RpcError::internal)
        }
        .boxed()
    })
}

#[cfg(test)]
#[path = "attended_tests.rs"]
mod tests;
