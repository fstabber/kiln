//! OpenCode adapter: one `opencode acp` process per turn, resumed by session id.
//!
//! OpenCode speaks the Agent Client Protocol over newline-delimited JSON-RPC on
//! stdin and stdout, so approvals and questions can wait for the user inside a
//! turn.

mod goal;
mod protocol;

use protocol::{
    cancel, config_option, config_value, description, initialize, is_visualization, model_choices,
    follow_up_request, goal_request, permission, prompt_request, session_request, steering_request, tick, update_event,
    EFFORT, MODEL,
};
use crate::process::{self, Process};
use crate::{visualization, AgentEvent, ApprovalRequest, BackgroundTask};
use kiln_core::goal::{Command as GoalCommand, Goal};
use kiln_core::policy::{Decision, PermissionMode};
use kiln_core::{Attachment, ModelChoice, OPENCODE_DEFAULT_MODEL};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Request id of `initialize`.
const INIT: u64 = 1;
/// Request id of creating or resuming a session.
const SESSION: u64 = 2;
/// Request id of the turn's prompt.
const PROMPT: u64 = 3;
/// Request id of a `/goal` command sent while the goal runs.
const GOAL_CMD: u64 = 7;
const QUEUED_GOAL: u64 = 8;
const QUEUED_STEER: u64 = 99;
/// Request ids at or above this belong to steering, whose refusal must not end the turn.
const STEER: u64 = 100;
/// Request id of the no-op sent to wake a quiet connection.
const TICK: u64 = 6;
/// How long OpenCode may stay silent before what it said on its own is taken as over.
const QUIET: Duration = Duration::from_millis(if cfg!(test) { 150 } else { 6000 });
/// How often a connection that waits on background commands is looked at.
const POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2000 });
/// How often the server is asked how a goal is going.
const GOAL_POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 2000 });

pub struct Turn {
    pub browser_socket: Option<PathBuf>,
    /// Not used: OpenCode does not take Kiln's MCP tools, so it cannot ask for secrets.
    pub secrets: Option<PathBuf>,
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    /// `opencode-default` leaves the model as OpenCode is configured.
    pub model: Option<String>,
    pub effort: String,
    pub permission_mode: PermissionMode,
    pub policy: kiln_core::policy::Policy,
    /// Compact the resumed session's context instead of sending the prompt.
    pub compact: bool,
    /// The prompt is this `/goal` command. OpenCode runs a goal's turns on its
    /// server, so the turn follows the goal there until it is over.
    pub goal: Option<GoalCommand>,
}

/// The live connection for answering requests and stopping this turn.
#[derive(Clone)]
pub struct Client(Arc<Mutex<Connection>>);

struct Connection {
    input: Option<process::PipeWriter>,
    session: Option<String>,
    next_id: u64,
    /// The prompt is answered and only background commands keep the turn open.
    held: bool,
    /// The turn follows a goal on OpenCode's server.
    following: bool,
    /// How following the goal ended, once it has.
    goal_end: Option<Result<(), String>>,
}

impl Default for Connection {
    fn default() -> Self {
        Self { input: None, session: None, next_id: STEER, held: false, following: false, goal_end: None }
    }
}

impl Client {
    pub fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        let option = if allow { "once" } else { "reject" };
        self.send(json!({
            "jsonrpc": "2.0",
            "id": request.id.0.clone(),
            "result": { "outcome": { "outcome": "selected", "optionId": option } },
        }))
    }

    /// OpenCode only asks questions through the forms capability, which Kiln
    /// does not advertise, so there is nothing to answer here.
    pub(crate) fn answer_questions(&self, _request: &ApprovalRequest, _answers: Option<&[Vec<String>]>) -> io::Result<()> {
        Ok(())
    }

    /// Add guidance to the turn in progress through OpenCode's steering extension.
    pub(crate) fn steer_with(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let session = connection
            .session
            .clone()
            .ok_or_else(|| io::Error::other("OpenCode turn has not started"))?;
        if connection.following {
            return Err(io::Error::other("a goal is running; the message waits for it"));
        }
        if connection.held {
            // The prompt was answered, so there is no turn to steer: a message starts one.
            connection.held = false;
            return connection.send(follow_up_request(&session, text, attachments));
        }
        let id = connection.next_id;
        connection.next_id += 1;
        let request = steering_request(id, &session, text, attachments);
        connection.send(request)
    }

    pub(crate) fn steer_queued(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if connection.following || connection.held {
            return Err(io::Error::other("OpenCode has no turn that can accept a steer"));
        }
        let session = connection.session.as_deref()
            .ok_or_else(|| io::Error::other("OpenCode turn has not started"))?;
        let mut request = steering_request(QUEUED_STEER, session, text, attachments);
        request["params"]["_meta"]["steering"]["idleBehavior"] = json!("promptRequired");
        connection.send(request)
    }

    /// OpenCode gives a client no way to stop one command; stopping the turn does.
    pub(crate) fn stop_background(&self, _id: &str) -> io::Result<()> {
        Err(io::Error::other("OpenCode cannot stop one command; stop the turn instead"))
    }

    /// Pause, resume or clear the goal while its turns run, as typing the
    /// command would. The change shows up when the goal is read next.
    pub(crate) fn goal(&self, command: &GoalCommand, queued: bool) -> io::Result<()> {
        let text = match command {
            GoalCommand::Pause => "pause",
            GoalCommand::Resume => "resume",
            GoalCommand::Clear => "clear",
            GoalCommand::Set(_) | GoalCommand::Show => {
                return Err(io::Error::other("only pause, resume and clear change a running goal"));
            }
        };
        let connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let session = connection.session.clone().ok_or_else(|| io::Error::other("OpenCode turn has not started"))?;
        let id = if queued { QUEUED_GOAL } else { GOAL_CMD };
        connection.send(goal_request(id, &session, &format!("/goal {text}")))
    }

    /// Follow the goal's turns on the server until it is over.
    fn follow_goal(&self, events: async_channel::Sender<AgentEvent>, dir: PathBuf, session: String, seen: HashSet<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).following = true;
        let wire = self.clone();
        thread::spawn(move || {
            let mut seen = seen;
            let mut last: Option<Goal> = None;
            let (mut failures, mut settling) = (0, 0);
            let end = loop {
                if wire.0.lock().unwrap_or_else(|e| e.into_inner()).input.is_none() {
                    return;
                }
                match (goal::read_goal(&dir, &session), goal::messages(&dir, &session)) {
                    (Ok(goal), Ok(messages)) => {
                        failures = 0;
                        let found = goal::new_events(&messages, &mut seen);
                        for event in found.events {
                            if events.send_blocking(event).is_err() {
                                return;
                            }
                        }
                        if goal != last {
                            let event = AgentEvent::Goal(goal.clone());
                            if (goal.is_some() || last.is_some()) && events.send_blocking(event).is_err() {
                                return;
                            }
                            last.clone_from(&goal);
                        }
                        if goal.as_ref().is_some_and(Goal::is_active) {
                            settling = 0;
                        } else {
                            settling += 1;
                            if found.idle || settling >= goal::MAX_SETTLING {
                                break Ok(());
                            }
                        }
                    }
                    (goal, messages) => {
                        failures += 1;
                        if failures >= goal::MAX_FAILURES {
                            break Err(goal.err().or(messages.err()).unwrap_or_default());
                        }
                    }
                }
                thread::sleep(GOAL_POLL);
            };
            let mut connection = wire.0.lock().unwrap_or_else(|e| e.into_inner());
            connection.goal_end = Some(end);
            // Wake the driver, which is waiting for OpenCode to say something.
            let _ = connection.send(tick(TICK));
        });
    }

    fn take_goal_end(&self) -> Option<Result<(), String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).goal_end.take()
    }

    fn held(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).held
    }

    fn set_held(&self, held: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).held = held;
    }

    pub fn stop(&self, process: &Process) {
        process.stop_with(|| {
            let connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let session = connection
                .session
                .as_ref()
                .ok_or_else(|| io::Error::other("OpenCode turn has not started"))?;
            connection.send(cancel(session))
        });
    }

    fn send(&self, message: Value) -> io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).send(message)
    }
}

impl Connection {
    fn send(&self, message: Value) -> io::Result<()> {
        let input = self
            .input
            .as_ref()
            .ok_or_else(|| io::Error::other("OpenCode turn has ended"))?;
        input.send(message)
    }
}

pub fn run(mut turn: Turn) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    turn.dir = turn.dir.canonicalize()?;
    let (process, client, events) = run_command(command(&turn), turn)?;
    Ok((process, crate::Client::OpenCode(client), events))
}

fn run_command(
    cmd: Command,
    turn: Turn,
) -> io::Result<(Process, Client, async_channel::Receiver<AgentEvent>)> {
    let client = Client(Arc::default());
    let wire = client.clone();
    let (process, events) = process::spawn_protocol(cmd, move |input, output, events| {
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = Some(input);
        // While only background commands keep the turn open OpenCode may stay
        // silent, so ask it something now and then to look at the connection again.
        let poll = wire.clone();
        thread::spawn(move || loop {
            thread::sleep(POLL);
            let connection = poll.0.lock().unwrap_or_else(|e| e.into_inner());
            if connection.input.is_none() {
                break;
            }
            if connection.held {
                let _ = connection.send(tick(TICK));
            }
        });
        let result = drive(&wire, BufReader::new(output), events, turn);
        // Closing stdin asks the ACP server to shut down.
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = None;
        result
    })?;
    Ok((process, client, events))
}

fn command(turn: &Turn) -> Command {
    let mut cmd = crate::process::command("opencode");
    cmd.current_dir(&turn.dir).arg("acp");
    // `opencode acp` starts a private server, but the CLI still checks for
    // updates and can share sessions unless told not to.
    cmd.env("OPENCODE_DISABLE_AUTOUPDATE", "1").env("OPENCODE_AUTO_SHARE", "0");
    cmd
}

/// How long OpenCode may take to list its models.
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

/// The models OpenCode can run, read from its local API without opening a session.
pub fn models() -> Result<Vec<ModelChoice>, String> {
    // The shared server can be starting on the first call, so try once more.
    list_models().or_else(|_| {
        thread::sleep(Duration::from_millis(500));
        list_models()
    })
}

fn list_models() -> Result<Vec<ModelChoice>, String> {
    let mut cmd = crate::process::command("opencode");
    cmd.current_dir(std::env::temp_dir())
        .args(["api", "GET", "/api/model"])
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
        .env("OPENCODE_AUTO_SHARE", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|error| format!("Could not start OpenCode: {error}"))?;
    let mut output = child
        .stdout
        .take()
        .ok_or_else(|| "OpenCode did not report its models.".to_string())?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = output.read_to_end(&mut bytes);
        let _ = tx.send(bytes);
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < MODELS_TIMEOUT => thread::sleep(Duration::from_millis(20)),
            _ => {
                // Only the child spawned above is killed.
                let _ = child.kill();
                let _ = child.wait();
                return Err("OpenCode took too long to list its models.".into());
            }
        }
    }
    let bytes = rx
        .recv_timeout(Duration::from_secs(1))
        .map_err(|_| "OpenCode did not report its models.".to_string())?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "OpenCode printed an unexpected model list.".to_string())?;
    choices_from_api(&value)
}

/// The picker's choices from OpenCode's model API: enabled chat models, by name.
fn choices_from_api(value: &Value) -> Result<Vec<ModelChoice>, String> {
    let data = value["data"]
        .as_array()
        .ok_or_else(|| "OpenCode did not return a model list.".to_string())?;
    let mut choices = Vec::new();
    let mut seen = HashSet::new();
    for item in data {
        if item["type"] != "chat" || item["enabled"] == false || item["capabilities"]["tools"] == false {
            continue;
        }
        let (Some(provider), Some(model)) = (item["providerID"].as_str(), item["modelID"].as_str()) else {
            continue;
        };
        let id = format!("{provider}/{model}");
        if !seen.insert(id.clone()) {
            continue;
        }
        let name = item["name"].as_str().unwrap_or(model);
        choices.push(ModelChoice {
            id,
            name: format!("{} / {name}", provider_name(provider)),
        });
    }
    if choices.is_empty() {
        return Err("OpenCode has no models enabled.".into());
    }
    choices.sort_by_key(|choice| choice.name.to_lowercase());
    let mut all = vec![ModelChoice {
        id: OPENCODE_DEFAULT_MODEL.to_owned(),
        name: "OpenCode default".into(),
    }];
    all.extend(choices);
    Ok(all)
}

fn provider_name(id: &str) -> String {
    match id {
        "openrouter" => "OpenRouter".into(),
        "opencode" => "OpenCode".into(),
        "openai" => "OpenAI".into(),
        "anthropic" => "Anthropic".into(),
        "google" => "Google".into(),
        "xai" | "x-ai" => "xAI".into(),
        "deepseek" => "DeepSeek".into(),
        "amazon" => "Amazon".into(),
        "cohere" => "Cohere".into(),
        "mistral" | "mistralai" => "Mistral".into(),
        "meta" | "meta-llama" => "Meta".into(),
        "minimax" => "MiniMax".into(),
        "moonshotai" => "Moonshot".into(),
        "nvidia" => "NVIDIA".into(),
        "perplexity" => "Perplexity".into(),
        "qwen" => "Qwen".into(),
        "z-ai" => "Z.ai".into(),
        _ => {
            let mut chars = id.chars();
            chars.next().map_or_else(|| id.to_owned(), |first| {
                first.to_uppercase().collect::<String>() + chars.as_str()
            })
        }
    }
}

/// State the driver keeps across the turn.
#[derive(Default)]
struct Driven {
    session: String,
    /// Text of the reply not yet published whole.
    text: String,
    /// The message the text belongs to.
    message: Option<String>,
    /// Tool calls seen this turn, by their ACP id.
    tools: HashMap<String, Value>,
    /// Input of visualization tool calls, by their ACP id.
    visualizations: HashMap<String, Value>,
    /// The session's config options, as last advertised.
    options: Vec<Value>,
    /// A resume failed and a new session was started instead.
    retried: bool,
    /// A compaction marker closed the compaction Kiln asked for.
    compacted: bool,
    /// Commands the agent left running in the background.
    jobs: Vec<BackgroundTask>,
    /// Tool calls already counted among `jobs`.
    counted: HashSet<String>,
    /// When OpenCode last spoke on its own, to report a finished command.
    waking: Option<Instant>,
    /// The messages the session held before a goal began, which the goal does not report.
    seen: HashSet<String>,
}

fn drive(
    wire: &Client,
    output: impl BufRead,
    events: &async_channel::Sender<AgentEvent>,
    turn: Turn,
) -> io::Result<()> {
    let emit = |event| events.send_blocking(event).map_err(io::Error::other);
    wire.send(initialize())?;
    let mut state = Driven::default();
    for line in output.lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            log::debug!("opencode printed a line that is not JSON: {line}");
            continue;
        };
        if let Some(end) = wire.take_goal_end() {
            return end.map_err(io::Error::other);
        }
        // OpenCode wakes the model itself when a background command finishes, and
        // does not say when it is done answering: a pause ends the answer, and
        // the command it was about is one fewer to wait for.
        if wire.held() {
            if state.waking.is_some_and(|at| at.elapsed() >= QUIET) {
                state.waking = None;
                flush(&mut state, &emit)?;
                if !state.jobs.is_empty() {
                    state.jobs.remove(0);
                }
                if state.jobs.is_empty() {
                    return Ok(());
                }
                emit(AgentEvent::Background { tasks: state.jobs.clone(), idle: true })?;
            }
        } else {
            state.waking = None;
        }
        if let Some(method) = message["method"].as_str() {
            let params = &message["params"];
            match method {
                "session/update" => {
                    let update = &params["update"];
                    if wire.held()
                        && matches!(
                            update["sessionUpdate"].as_str(),
                            Some("agent_message_chunk" | "agent_thought_chunk" | "tool_call" | "tool_call_update")
                        )
                    {
                        if state.waking.is_none() {
                            emit(AgentEvent::Background { tasks: state.jobs.clone(), idle: false })?;
                        }
                        state.waking = Some(Instant::now());
                    }
                    if let Some(event) = update_event(update) {
                        emit(event)?;
                    }
                    if update["sessionUpdate"] == "agent_message_chunk" {
                        if let Some(delta) = update["content"]["text"].as_str() {
                            if let Some(id) = update["messageId"].as_str() {
                                if state.message.as_deref() != Some(id) {
                                    flush(&mut state, &emit)?;
                                    state.message = Some(id.to_owned());
                                }
                            }
                            state.text.push_str(delta);
                            emit(AgentEvent::TextDelta(delta.to_owned()))?;
                        }
                    }
                    if update["sessionUpdate"] == "available_commands_update" {
                        emit(AgentEvent::Commands(crate::commands::acp_commands(update)))?;
                    }
                    if update["sessionUpdate"] == "config_option_update" {
                        if let Some(options) = update["configOptions"].as_array() {
                            state.options = options.clone();
                            if let Some(model) = config_value(&state.options, "model") {
                                emit(AgentEvent::Model(model.to_owned()))?;
                            }
                            let choices = model_choices(&state.options);
                            if !choices.is_empty() {
                                emit(AgentEvent::Models(choices))?;
                            }
                        }
                    }
                    if update["sessionUpdate"] == "tool_call" || update["sessionUpdate"] == "tool_call_update" {
                        let id = update["toolCallId"].as_str().unwrap_or_default().to_owned();
                        let known = state.tools.get(&id).cloned();
                        let call = merge(known, update);
                        state.tools.insert(id.clone(), call.clone());
                        if call["rawInput"]["background"] == true
                            && call["status"] == "completed"
                            && state.counted.insert(id.clone())
                        {
                            if let Some(job) = background_job(&call) {
                                state.jobs.push(job);
                                let idle = wire.held() && state.waking.is_none();
                                emit(AgentEvent::Background { tasks: state.jobs.clone(), idle })?;
                            }
                        }
                        if is_visualization(&call) {
                            if let Some(input) = call.get("rawInput") {
                                state.visualizations.insert(id.clone(), input.clone());
                            }
                            if call["status"] == "completed" {
                                if let Some(input) = state.visualizations.remove(&id) {
                                    if let Ok(visual) = visualization::Visualization::parse(&input) {
                                        emit(AgentEvent::Visualization(visual))?;
                                    }
                                }
                            }
                        } else if update["sessionUpdate"] == "tool_call" {
                            emit(AgentEvent::Tool {
                                name: description::tool_name(&call).into(),
                                input: description::tool_input(&call),
                                command_bytes: description::command_bytes(&call),
                                id: Some(id.clone()),
                            })?;
                        }
                        if call["status"] == "failed" {
                            emit(AgentEvent::ToolFailed(id.clone()))?;
                        }
                    }
                    if update["sessionUpdate"] == "session_info_update" {
                        let marker = &update["_meta"]["opencode/compaction"];
                        match marker["status"].as_str() {
                            Some("started") => emit(AgentEvent::Compacting)?,
                            Some("completed") => {
                                state.compacted = true;
                                emit(AgentEvent::Compacted {
                                    auto: marker["reason"] == "auto",
                                    before: None,
                                    after: None,
                                })?;
                            }
                            Some("failed") => {
                                let why = marker["error"]["message"]
                                    .as_str()
                                    .unwrap_or("the provider refused it");
                                emit(AgentEvent::Notice(format!("Could not compact the context: {why}")))?;
                            }
                            _ => {}
                        }
                    }
                }
                "session/request_permission" => {
                    let request = permission(&message, &state.tools, &turn);
                    match request {
                        Some((request, Decision::Ask)) => emit(AgentEvent::ApprovalRequested(request))?,
                        Some((request, Decision::Allow)) => wire.respond(&request, true)?,
                        Some((request, Decision::Deny)) => wire.respond(&request, false)?,
                        None => {
                            // Every request must be answered so it cannot stall the turn.
                            wire.send(json!({ "jsonrpc": "2.0", "id": message["id"].clone(),
                                "result": { "outcome": { "outcome": "cancelled" } } }))?;
                        }
                    }
                }
                // Kiln does not advertise forms, so a question is declined and
                // OpenCode continues without an answer.
                "elicitation/create" => {
                    wire.send(json!({ "jsonrpc": "2.0", "id": message["id"].clone(),
                        "result": { "action": "decline" } }))?;
                }
                _ => {}
            }
            continue;
        }
        let Some(id) = message["id"].as_u64() else { continue };
        if id == QUEUED_GOAL {
            let result = if let Some(error) = message.get("error") {
                Err(error["message"].as_str().unwrap_or("OpenCode refused the goal command").to_owned())
            } else if message["result"]["stopReason"] == "end_turn" {
                Ok(())
            } else {
                Err("OpenCode did not complete the goal command".into())
            };
            emit(AgentEvent::QueuedSteer(result))?;
            continue;
        }
        if id == QUEUED_STEER {
            let result = if let Some(error) = message.get("error") {
                Err(error["message"].as_str().unwrap_or("OpenCode refused the steer").to_owned())
            } else if matches!(message["result"]["outcome"].as_str(), Some("injected" | "startedNewTurn")) {
                // Older adapters can start a turn despite the idle fallback we
                // requested. They consumed the message, so don't send it again.
                Ok(())
            } else if message["result"]["outcome"] == "promptRequired" {
                Err("the turn ended before OpenCode could add the message".into())
            } else {
                Err("OpenCode could not add the message to the current turn".into())
            };
            emit(AgentEvent::QueuedSteer(result))?;
            continue;
        }
        if let Some(error) = message.get("error") {
            let why = error["message"].as_str().unwrap_or("OpenCode request failed").to_owned();
            match id {
                INIT => return Err(io::Error::other(why)),
                SESSION if turn.resume.is_some() && !state.retried => {
                    state.retried = true;
                    emit(AgentEvent::Notice(
                        "Could not resume the OpenCode session; a new one is starting.".into(),
                    ))?;
                    wire.send(session_request(&turn, false))?;
                }
                GOAL_CMD => emit(AgentEvent::Notice(format!("Could not change the goal: {why}")))?,
                SESSION | PROMPT => return Err(io::Error::other(why)),
                id if id >= STEER => emit(AgentEvent::Notice(format!("Could not steer: {why}")))?,
                // A refused config option leaves the session's own choice.
                _ => {}
            }
            continue;
        }
        if id >= STEER {
            if message["result"]["outcome"] == "promptRequired" {
                emit(AgentEvent::Notice(
                    "Could not steer: the turn ended before the message could be added.".into(),
                ))?;
            }
            continue;
        }
        match id {
            INIT => wire.send(session_request(&turn, turn.resume.is_some()))?,
            SESSION => {
                let result = &message["result"];
                // A resumed session reports no id: the client already knows it.
                let resumed = turn.resume.is_some() && !state.retried;
                let session = match result["sessionId"].as_str() {
                    Some(id) => id.to_owned(),
                    None => turn.resume.clone().filter(|_| resumed)
                        .ok_or_else(|| io::Error::other("OpenCode did not return a session id"))?,
                };
                wire.0.lock().unwrap_or_else(|e| e.into_inner()).session = Some(session.clone());
                state.session = session.clone();
                state.options = result["configOptions"].as_array().cloned().unwrap_or_default();
                if let Some(model) = turn.model.as_deref().filter(|model| *model != "opencode-default") {
                    wire.send(config_option(MODEL, &state.session, "model", model))?;
                }
                if state.options.is_empty() || config_value(&state.options, "effort").is_some() {
                    wire.send(config_option(EFFORT, &state.session, "effort", effort(&turn.effort)))?;
                }
                // A goal reports only its own turns, not what the session held before.
                if resumed && matches!(turn.goal, Some(GoalCommand::Set(_) | GoalCommand::Resume)) {
                    state.seen = goal::messages(&turn.dir, &state.session).map(|all| goal::ids(&all)).unwrap_or_default();
                }
                // The prompt goes out before the session is announced, so a
                // steer or stop the app sends on hearing it cannot overtake it.
                wire.send(prompt_request(&state.session, &turn))?;
                emit(AgentEvent::Session(session))?;
                if let Some(model) = config_value(&state.options, "model") {
                    emit(AgentEvent::Model(model.to_owned()))?;
                }
                let choices = model_choices(&state.options);
                if !choices.is_empty() {
                    emit(AgentEvent::Models(choices))?;
                }
                if turn.compact {
                    emit(AgentEvent::Compacting)?;
                }
            }
            PROMPT => {
                flush(&mut state, &emit)?;
                if turn.compact && !state.compacted {
                    emit(AgentEvent::Compacted { auto: false, before: None, after: None })?;
                }
                let stopped = message["result"]["stopReason"].as_str();
                let result = match stopped {
                    Some("cancelled") => Ok(()),
                    Some("end_turn" | "max_tokens" | "max_turn_requests") => Ok(()),
                    Some(reason) => Err(io::Error::other(format!("OpenCode stopped: {reason}"))),
                    None => Ok(()),
                };
                // A goal's turns run on the server after the prompt is answered.
                if let (Some(command), true) = (&turn.goal, result.is_ok() && stopped != Some("cancelled")) {
                    match command {
                        GoalCommand::Set(_) | GoalCommand::Resume => {
                            wire.follow_goal(events.clone(), turn.dir.clone(), state.session.clone(), std::mem::take(&mut state.seen));
                            continue;
                        }
                        GoalCommand::Clear => emit(AgentEvent::Goal(None))?,
                        GoalCommand::Pause | GoalCommand::Show => {
                            if let Ok(Some(goal)) = goal::read_goal(&turn.dir, &state.session) {
                                emit(AgentEvent::Goal(Some(goal)))?;
                            }
                        }
                    }
                    return Ok(());
                }
                // Commands left running wake the model when they finish, over this
                // same connection, so the turn stays open for them.
                if result.is_ok() && stopped != Some("cancelled") && !state.jobs.is_empty() && !turn.compact {
                    wire.set_held(true);
                    state.waking = None;
                    emit(AgentEvent::Background { tasks: state.jobs.clone(), idle: true })?;
                    continue;
                }
                return result;
            }
            _ => {}
        }
    }
    Err(io::Error::other("OpenCode exited without a result"))
}

fn effort(effort: &str) -> &str {
    // OpenCode's variants stop at extra high.
    if effort == "max" { "xhigh" } else { effort }
}

/// Publish the accumulated reply as one message, so the app can settle it.
fn flush(
    state: &mut Driven,
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    let text = std::mem::take(&mut state.text);
    state.message = None;
    if !text.is_empty() {
        emit(AgentEvent::Text(text))?;
    }
    Ok(())
}

/// A command OpenCode moved to the background, from its finished tool call.
fn background_job(call: &Value) -> Option<BackgroundTask> {
    let command = call["rawInput"]["command"].as_str().or_else(|| call["title"].as_str())?;
    // "Command moved to the background (shell ID: sh_…)".
    let named = call["content"].as_array().into_iter().flatten()
        .filter_map(|part| part["content"]["text"].as_str())
        .find_map(|text| text.split_once("shell ID: ").map(|(_, rest)| rest))
        .map(|rest| rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect::<String>())
        .filter(|id| !id.is_empty());
    let mut task = BackgroundTask::new(named.unwrap_or_else(|| command.to_owned()), command);
    task.stoppable = false;
    Some(task)
}

/// A later update of a tool call, with what was known of it before.
fn merge(known: Option<Value>, update: &Value) -> Value {
    let mut merged = known.unwrap_or_else(|| json!({}));
    let Some(fields) = update.as_object() else { return merged };
    let Some(target) = merged.as_object_mut() else { return update.clone() };
    for (key, value) in fields {
        if key == "sessionUpdate" || (value.is_null() && target.contains_key(key)) {
            continue;
        }
        target.insert(key.clone(), value.clone());
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::policy::Policy;

    fn turn() -> Turn {
        Turn {
            browser_socket: None, secrets: None,
            dir: std::env::current_dir().unwrap().canonicalize().unwrap(),
            prompt: "Continue.".into(),
            attachments: vec![],
            resume: Some("session".into()),
            model: Some("opencode-default".into()),
            effort: "medium".into(),
            permission_mode: PermissionMode::Manual,
            policy: Policy::default(),
            compact: false,
            goal: None,
        }
    }

    /// Start `script` as OpenCode, after it answered `initialize`.
    fn fixture(script: &str, turn: Turn) -> (Process, Client, async_channel::Receiver<AgentEvent>) {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!(
            r#"
            IFS= read -r line
            case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
            echo '{{"jsonrpc":"2.0","id":1,"result":{{"protocolVersion":1}}}}'
            {script}
            "#
        )]);
        let (process, client, events) = run_command(cmd, turn).unwrap();
        (process, client, events)
    }

    /// Answer the session request with `reply`, then run `script`.
    fn session_fixture(script: &str, turn: Turn) -> (Process, Client, async_channel::Receiver<AgentEvent>) {
        let reply = r#"echo '{"jsonrpc":"2.0","id":2,"result":{"configOptions":[{"id":"model","currentValue":"test/model"},{"id":"effort","currentValue":"default"}]}}'"#;
        let request = r#"
            IFS= read -r line
            case "$line" in *'"method":"session/resume"'*'"sessionId":"session"'*) ;; *) exit 1 ;; esac
        "#;
        let config = r#"
            IFS= read -r line
            case "$line" in *'"method":"session/set_config_option"'*) ;; *) exit 1 ;; esac
        "#;
        let prompt = r#"
            IFS= read -r line
            case "$line" in *'"method":"session/prompt"'*) ;; *) exit 1 ;; esac
        "#;
        fixture(&format!("{request}\n{reply}\n{config}\n{prompt}\n{script}"), turn)
    }

    #[test]
    fn streams_text_and_reports_the_session_and_model() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"hel"}}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"agent_message_chunk","messageId":"m1","content":{"type":"text","text":"lo"}}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("hel".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("lo".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("hello".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn the_turn_waits_for_a_command_moved_to_the_background() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawInput":{"command":"npm run dev","background":true},"content":[{"type":"content","content":{"type":"text","text":"Command moved to the background (shell ID: sh_abc123). Use it later."}}]}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
            sleep 0.4
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"agent_message_chunk","messageId":"m2","content":{"type":"text","text":"Server is up"}}}}'
            while IFS= read -r line; do
                case "$line" in *session/list*) echo '{"jsonrpc":"2.0","id":6,"error":{"message":"unsupported"}}' ;; esac
            done
        "#,
            turn(),
        );
        let mut seen = vec![];
        while let Ok(event) = events.recv_blocking() {
            seen.push(event);
        }
        let job = BackgroundTask { stoppable: false, ..BackgroundTask::new("sh_abc123", "npm run dev") };
        assert_eq!(seen, vec![
            AgentEvent::Session("session".into()),
            AgentEvent::Model("test/model".into()),
            AgentEvent::Background { tasks: vec![job.clone()], idle: false },
            AgentEvent::Background { tasks: vec![job.clone()], idle: true },
            AgentEvent::Background { tasks: vec![job], idle: false },
            AgentEvent::TextDelta("Server is up".into()),
            AgentEvent::Text("Server is up".into()),
            AgentEvent::Done { error: None },
        ]);
    }

    #[test]
    fn a_message_while_only_background_commands_run_starts_a_prompt() {
        let (_, client, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"completed","rawInput":{"command":"npm run dev","background":true},"content":[]}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
            while IFS= read -r line; do
                case "$line" in
                    *'"method":"session/prompt"'*'keep going'*)
                        echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}'
                        exit 0 ;;
                esac
            done
        "#,
            turn(),
        );
        assert!(matches!(events.recv_blocking().unwrap(), AgentEvent::Session(_)));
        loop {
            if matches!(events.recv_blocking().unwrap(), AgentEvent::Background { idle: true, .. }) {
                break;
            }
        }
        client.steer_with("keep going", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn approvals_wait_for_the_user_and_resume_the_same_turn() {
        let (_, client, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call","toolCallId":"t1","title":"Run tests","kind":"execute","rawInput":{"command":"cargo test"},"status":"pending"}}}'
            echo '{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"session","toolCall":{"toolCallId":"t1"},"options":[{"optionId":"once","kind":"allow_once","name":"Allow once"},{"optionId":"reject","kind":"reject_once","name":"Reject"}]}}'
            IFS= read -r line
            case "$line" in *'"id":7'*'"optionId":"reject"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":8,"method":"session/request_permission","params":{"sessionId":"session","toolCall":{"toolCallId":"t1"},"options":[]}}'
            IFS= read -r line
            case "$line" in *'"id":8'*'"optionId":"once"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Tool {
            name: "Shell".into(),
            input: "$ cargo test".into(),
            command_bytes: Some(10),
            id: Some("t1".into()),
        });
        for allow in [false, true] {
            let event = events.recv_blocking().unwrap();
            let AgentEvent::ApprovalRequested(request) = event else {
                panic!("expected a live approval, got {event:?}");
            };
            assert!(request.needs.contains(&kiln_core::policy::Capability::Exec));
            client.respond(&request, allow).unwrap();
        }
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn stopping_a_turn_cancels_the_session() {
        let (process, client, events) = session_fixture(
            r#"
            IFS= read -r line
            case "$line" in *'"method":"session/cancel"'*'"sessionId":"session"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"cancelled"}}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        client.stop(&process);
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Stopped);
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn steering_uses_the_extension_without_ending_the_turn() {
        let (_, client, events) = session_fixture(
            r#"
            IFS= read -r line
            case "$line" in *'"_session/steering"'*'"text":"use tabs"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":100,"result":{"outcome":"injected"}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        client.steer_with("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn queued_steering_distinguishes_a_required_prompt_from_injection() {
        let (_, client, events) = session_fixture(
            r#"
            IFS= read -r line
            case "$line" in *'"id":99'*'"_session/steering"'*'"idleBehavior":"promptRequired"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":99,"result":{"outcome":"promptRequired"}}'
            IFS= read -r line
            case "$line" in *'"id":99'*'"_session/steering"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":99,"result":{"outcome":"injected"}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        client.steer_queued("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::QueuedSteer(Err(
            "the turn ended before OpenCode could add the message".into(),
        )));
        client.steer_queued("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::QueuedSteer(Ok(())));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn usage_and_compaction_reach_the_thread() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"usage_update","used":1200,"size":200000}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"session_info_update","_meta":{"opencode/compaction":{"status":"started","reason":"auto"}}}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"session_info_update","_meta":{"opencode/compaction":{"status":"completed","reason":"auto"}}}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Context(kiln_core::ContextUsage {
            used: 1200, window: Some(200000), ..Default::default()
        }));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Compacting);
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Compacted {
            auto: true, before: None, after: None
        });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn the_session_reports_its_commands() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"available_commands_update","availableCommands":[{"name":"init","description":"Create AGENTS.md"}]}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Commands(vec![kiln_core::commands::ProviderCommand {
            name: "init".into(), description: "Create AGENTS.md".into(), hint: String::new(), skill: false,
        }]));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_failed_prompt_is_reported() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","id":3,"error":{"code":-32603,"message":"provider needs a sign-in"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done {
            error: Some("provider needs a sign-in".into())
        });
    }

    #[test]
    fn a_refused_resume_starts_a_new_session() {
        let (_, _, events) = fixture(
            r#"
            IFS= read -r line
            case "$line" in *'"method":"session/resume"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"unknown session"}}'
            IFS= read -r line
            case "$line" in *'"method":"session/new"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"fresh","configOptions":[]}}'
            IFS= read -r line
            case "$line" in *'"method":"session/set_config_option"'*) ;; *) exit 1 ;; esac
            IFS= read -r line
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Notice(
            "Could not resume the OpenCode session; a new one is starting.".into()
        ));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("fresh".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn published_visualizations_replace_their_tool_call() {
        let (_, _, events) = session_fixture(
            r#"
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call","toolCallId":"v1","name":"kiln_visualization_publish_visualization","title":"Publish chart","rawInput":{"html":"<p>Chart</p>","title":"Builds"},"status":"in_progress"}}}'
            echo '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"session","update":{"sessionUpdate":"tool_call_update","toolCallId":"v1","status":"completed"}}}'
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn(),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Model("test/model".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Visualization(visualization::Visualization {
            title: "Builds".into(), html: "<p>Chart</p>".into(),
        }));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_compaction_requested_by_kiln_is_marked_manual() {
        let mut turn = turn();
        turn.compact = true;
        let (_, _, events) = fixture(
            r#"
            IFS= read -r line
            case "$line" in *'"method":"session/resume"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"session","configOptions":[{"id":"effort","currentValue":"default"}]}}'
            IFS= read -r line
            case "$line" in *'"method":"session/set_config_option"'*) ;; *) exit 1 ;; esac
            IFS= read -r line
            case "$line" in *'"method":"session/prompt"'*'"text":"/compact"'*) ;; *) exit 1 ;; esac
            echo '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
        "#,
            turn,
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Compacting);
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Compacted {
            auto: false, before: None, after: None
        });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn advertised_models_keep_their_names_and_the_configured_default() {
        let options = json!([{ "id": "model", "currentValue": "a/b", "options": [
            { "value": "a/b", "name": "A / B" },
            { "group": "more", "name": "More", "options": [{ "value": "c/d", "name": "C / D" }] },
        ]}]);
        let choices = model_choices(options.as_array().unwrap());
        assert_eq!(choices[0].id, kiln_core::OPENCODE_DEFAULT_MODEL);
        assert!(choices.iter().any(|choice| choice.id == "a/b" && choice.name == "A / B"));
        assert!(choices.iter().any(|choice| choice.id == "c/d" && choice.name == "C / D"));
        assert!(model_choices(&[]).is_empty());
    }

    #[test]
    fn the_model_api_lists_enabled_chat_models_by_name() {
        let value = json!({ "data": [
            { "providerID": "openrouter", "modelID": "openai/gpt-6.2-sol", "name": "GPT-6.2 Sol", "type": "chat", "enabled": true },
            { "providerID": "openrouter", "modelID": "off", "name": "Off", "type": "chat", "enabled": false },
            { "providerID": "openrouter", "modelID": "image", "name": "Image", "type": "image", "enabled": true },
            { "providerID": "openrouter", "modelID": "plain", "name": "Plain", "type": "chat", "capabilities": { "tools": false } },
            { "providerID": "opencode", "modelID": "beam-free", "name": "Beam Free", "type": "chat" },
        ]});
        let choices = choices_from_api(&value).unwrap();
        assert_eq!(choices[0].id, kiln_core::OPENCODE_DEFAULT_MODEL);
        assert!(choices.iter().any(|choice| {
            choice.id == "openrouter/openai/gpt-6.2-sol" && choice.name == "OpenRouter / GPT-6.2 Sol"
        }));
        assert!(choices.iter().any(|choice| choice.id == "opencode/beam-free"));
        assert!(!choices.iter().any(|choice| choice.id == "openrouter/off"));
        assert!(!choices.iter().any(|choice| choice.id == "openrouter/image"));
        assert!(!choices.iter().any(|choice| choice.id == "openrouter/plain"));
    }

    #[test]
    #[ignore = "requires the OpenCode CLI"]
    fn live_opencode_lists_models() {
        let choices = models().unwrap();
        assert!(choices.len() > 1, "the picker needs more than the configured default");
        assert!(choices.iter().any(|choice| choice.id == kiln_core::OPENCODE_DEFAULT_MODEL));
    }

    #[test]
    #[ignore = "requires a signed-in OpenCode CLI and makes live model requests"]
    fn live_opencode_runs_and_resumes_a_turn() {
        let dir = std::env::temp_dir().join(format!("kiln-opencode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let model = std::env::var("KILN_OPENCODE_MODEL").ok();
        let mut resume = None;
        for (prompt, expected) in [("Reply with the single word: ok", "ok"), ("Reply with the single word: two", "two")] {
            let turn = Turn {
                browser_socket: None, secrets: None,
                dir: dir.clone(),
                prompt: prompt.into(),
                attachments: vec![],
                resume: resume.clone(),
                model: model.clone(),
                effort: "low".into(),
                permission_mode: PermissionMode::Manual,
                policy: Policy::default(),
                compact: false,
                goal: None,
            };
            let (_process, client, events) = run(turn).unwrap();
            let mut session = None;
            let mut streamed = String::new();
            let mut text = None;
            while let Ok(event) = events.recv_blocking() {
                match event {
                    AgentEvent::Session(id) => session = Some(id),
                    AgentEvent::ApprovalRequested(request) => client.respond(&request, true).unwrap(),
                    AgentEvent::TextDelta(delta) => streamed.push_str(&delta),
                    AgentEvent::Text(full) => {
                        assert_eq!(std::mem::take(&mut streamed), full, "the deltas spell out the message");
                        text = Some(full);
                    }
                    AgentEvent::Done { error } => assert_eq!(error, None),
                    _ => {}
                }
            }
            let session = session.expect("the turn reports its session");
            if let Some(expected) = &resume {
                assert_eq!(&session, expected, "a resumed turn keeps its session");
            }
            resume = Some(session);
            assert!(text.as_deref().is_some_and(|text| text.to_lowercase().contains(expected)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires a signed-in OpenCode CLI and makes live model requests"]
    fn live_opencode_follows_a_goal_to_the_end() {
        let dir = std::env::temp_dir().join(format!("kiln-opencode-goal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let objective = "reply with the single word pineapple, then you are done";
        let turn = Turn {
            browser_socket: None, secrets: None,
            dir: dir.clone(),
            prompt: format!("/goal {objective}"),
            attachments: vec![],
            resume: None,
            model: std::env::var("KILN_OPENCODE_MODEL").ok(),
            effort: "low".into(),
            permission_mode: PermissionMode::Manual,
            policy: Policy::default(),
            compact: false,
            goal: Some(GoalCommand::Set(objective.into())),
        };
        let (_process, _client, events) = run(turn).unwrap();
        let mut goals = vec![];
        let mut replies = vec![];
        let mut done = None;
        while let Ok(event) = events.recv_blocking() {
            match event {
                AgentEvent::Goal(goal) => goals.push(goal.map(|goal| goal.state)),
                AgentEvent::Text(text) => replies.push(text),
                AgentEvent::Done { error } => done = Some(error),
                _ => {}
            }
        }
        assert_eq!(done, Some(None));
        assert!(replies.iter().any(|text| text.to_lowercase().contains("pineapple")), "{replies:?}");
        assert_eq!(goals.last(), Some(&Some(kiln_core::goal::GoalState::Achieved)), "{goals:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires a signed-in OpenCode CLI and makes live model requests"]
    fn live_opencode_pauses_a_running_goal() {
        let dir = std::env::temp_dir().join(format!("kiln-opencode-pause-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let objective = "create files f1.txt through f8.txt in the current directory, each containing its own number, creating exactly one file per tool call, then say FINISHED";
        let turn = Turn {
            browser_socket: None, secrets: None,
            dir: dir.clone(),
            prompt: format!("/goal {objective}"),
            attachments: vec![],
            resume: None,
            model: std::env::var("KILN_OPENCODE_MODEL").ok(),
            effort: "low".into(),
            permission_mode: PermissionMode::FullAccess,
            policy: Policy::default(),
            compact: false,
            goal: Some(GoalCommand::Set(objective.into())),
        };
        let (_process, client, events) = run(turn).unwrap();
        let mut paused = false;
        let mut states = vec![];
        let mut done = None;
        while let Ok(event) = events.recv_blocking() {
            match event {
                AgentEvent::ApprovalRequested(request) => client.respond(&request, true).unwrap(),
                AgentEvent::Goal(goal) => {
                    states.push(goal.map(|goal| goal.state));
                    if !paused {
                        paused = true;
                        std::thread::sleep(Duration::from_secs(4));
                        client.goal(&GoalCommand::Pause).unwrap();
                    }
                }
                AgentEvent::Done { error } => done = Some(error),
                _ => {}
            }
        }
        assert_eq!(done, Some(None));
        assert_eq!(states.last(), Some(&Some(kiln_core::goal::GoalState::Paused)), "{states:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
