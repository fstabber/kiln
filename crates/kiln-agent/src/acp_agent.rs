//! Agents the user configured as local Agent Client Protocol commands.
//!
//! The adapter follows the ACP specification and nothing else: whatever an
//! agent does not advertise, Kiln does not offer. Kiln does not sandbox these
//! agents. It answers the permission requests they choose to send, and they
//! run with the user's own access.

use crate::acp::{self, description, forms, request, result};
use crate::process::{self, PipeWriter, Process};
use crate::{AgentEvent, ApprovalRequest};
use kiln_core::acp::AcpAgent;
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::{Agent, Attachment, ProviderOption};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

const INIT: u64 = 1;
const SESSION: u64 = 2;
const MODEL: u64 = 3;
const PROMPT: u64 = 4;
const OPTION: u64 = 5;

/// The only protocol version Kiln speaks.
const PROTOCOL_VERSION: u64 = 1;

/// How long a check waits for the agent to answer `initialize`.
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);

pub struct Turn {
    pub agent: AcpAgent,
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    pub model: String,
    /// Values the user chose for the agent's other options, by option id.
    pub options: Vec<(String, String)>,
    pub policy: Policy,
    pub permission_mode: PermissionMode,
}

#[derive(Clone, Default)]
pub struct Client(Arc<Mutex<Connection>>);

#[derive(Default)]
struct Connection {
    input: Option<PipeWriter>,
    session: Option<String>,
    stopping: bool,
}

impl Connection {
    fn send(&self, message: Value) -> io::Result<()> {
        self.input.as_ref().ok_or_else(|| io::Error::other("The agent's turn has ended"))?.send(message)
    }
}

impl Client {
    fn send(&self, message: Value) -> io::Result<()> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopping {
            return Err(io::Error::other("The agent's turn is stopping"));
        }
        state.send(message)
    }

    pub(crate) fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        self.send(acp::permission_reply(request, allow)?)
    }

    pub(crate) fn answer(&self, request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> io::Result<()> {
        self.send(result(&request.id.0, forms::response(request, answers)?))
    }

    pub(crate) fn stop(&self, process: &Process) {
        process.stop_with(|| {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.stopping = true;
            let Some(session) = state.session.as_deref() else {
                return Err(io::Error::other("The agent's session has not started"));
            };
            state.send(acp::cancel(session))
        });
    }
}

/// The configured agent with `id`, when threads may use it.
pub fn configured(id: kiln_core::acp::AcpId) -> io::Result<AcpAgent> {
    match kiln_core::acp::get(id) {
        Some(agent) if agent.enabled => Ok(agent),
        Some(_) => Err(io::Error::other("the agent is turned off. Turn it on in Settings › Providers")),
        None => Err(io::Error::other("the agent was removed from Settings › Providers")),
    }
}

/// The agent's command, exactly as configured: no shell, literal arguments.
fn command(agent: &AcpAgent) -> Command {
    let mut command = process::command(agent.program.trim());
    command.args(&agent.args);
    command
}

pub fn run(mut turn: Turn) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    turn.dir = turn.dir.canonicalize()?;
    let mut command = command(&turn.agent);
    command.current_dir(&turn.dir);
    let (process, client, events) = run_command(command, turn).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => io::Error::other("its executable was not found. Check the command in Settings › Providers"),
        _ => error,
    })?;
    Ok((process, crate::Client::Acp(client), events))
}

fn run_command(command: Command, turn: Turn) -> io::Result<(Process, Client, async_channel::Receiver<AgentEvent>)> {
    let client = Client::default();
    let wire = client.clone();
    let (process, events) = process::spawn_protocol(command, move |input, output, events| {
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = Some(input);
        let result = drive(&wire, BufReader::new(output), &turn, &|event| {
            events.send_blocking(event).map_err(io::Error::other)
        });
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = None;
        result
    })?;
    Ok((process, client, events))
}

fn initialize() -> Value {
    let mut initialize = acp::initialize(INIT);
    initialize["params"]["clientInfo"] = json!({ "name": "kiln", "version": env!("CARGO_PKG_VERSION") });
    // Agents that ask questions through forms can; others ignore the field.
    initialize["params"]["clientCapabilities"]["elicitation"] = json!({ "form": {} });
    initialize
}

/// How a turn picks up the thread's earlier session.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Continue {
    Resume,
    Load,
    /// The agent can do neither; the turn starts a new session.
    New,
}

fn continuation(capabilities: &Value) -> Continue {
    if !capabilities["sessionCapabilities"]["resume"].is_null() {
        Continue::Resume
    } else if capabilities["loadSession"] == true {
        Continue::Load
    } else {
        Continue::New
    }
}

/// The session's model option: the config option in the model category, or
/// one named `model` from agents that predate categories.
fn model_option(options: &[Value]) -> Option<&str> {
    options
        .iter()
        .find(|option| option["category"] == "model")
        .or_else(|| options.iter().find(|option| option["id"] == "model"))
        .and_then(|option| option["id"].as_str())
}

/// What the session reported about its models and other options, and the
/// setup still to do before the prompt. Agents report models either as a
/// config option or as a model list, and modes either as a config option or
/// as session modes.
#[derive(Default)]
struct Models {
    options: Vec<Value>,
    /// Model ids listed under the session's `models` field.
    listed: Vec<String>,
    /// The session's `modes`, for agents that report no mode config option.
    modes: Option<Value>,
    /// The model is selected, or needs no selecting.
    model_set: bool,
    /// How many of the turn's chosen options have been tried.
    tried: usize,
    /// The session mode just requested; session/set_mode answers with nothing.
    pending_mode: Option<String>,
}

impl Models {
    /// Take what `payload` reports and tell the thread.
    fn update(&mut self, payload: &Value, emit: &impl Fn(AgentEvent) -> io::Result<()>) -> io::Result<()> {
        if payload["modes"].is_object() {
            self.modes = Some(payload["modes"].clone());
        }
        let reported = payload["configOptions"].is_array() || payload["modes"].is_object();
        if let Some(options) = payload["configOptions"].as_array() {
            self.options.clone_from(options);
        }
        if reported {
            emit(AgentEvent::Options(self.other_options()))?;
        }
        if payload["configOptions"].is_array() {
            if let Some(id) = model_option(&self.options) {
                emit(AgentEvent::Models(acp::config_choices(&self.options, id)))?;
                if let Some(model) = acp::config_value(&self.options, id) {
                    emit(AgentEvent::Model(model.into()))?;
                }
                return Ok(());
            }
        }
        if let Some(listed) = payload["models"]["availableModels"].as_array() {
            let choices: Vec<_> = listed
                .iter()
                .filter_map(|model| {
                    let id = model["modelId"].as_str()?;
                    Some(kiln_core::ModelChoice { id: id.into(), name: model["name"].as_str().unwrap_or(id).into() })
                })
                .collect();
            self.listed = choices.iter().map(|choice| choice.id.clone()).collect();
            emit(AgentEvent::Models(choices))?;
            if let Some(model) = payload["models"]["currentModelId"].as_str() {
                emit(AgentEvent::Model(model.into()))?;
            }
        }
        Ok(())
    }

    /// The agent's options besides the model, as the thread shows them.
    fn other_options(&self) -> Vec<ProviderOption> {
        options::describe(&self.options, model_option(&self.options), self.modes.as_ref())
    }

    /// A mode the agent switched to on its own.
    fn mode_changed(&mut self, mode: &str, emit: &impl Fn(AgentEvent) -> io::Result<()>) -> io::Result<()> {
        if let Some(modes) = &mut self.modes {
            modes["currentModeId"] = json!(mode);
            emit(AgentEvent::Options(self.other_options()))?;
        }
        Ok(())
    }

    /// The next request that sets the session up as the turn asks, or `None`
    /// once it is ready for the prompt.
    fn next_setup(&mut self, session: &str, turn: &Turn) -> io::Result<Option<Value>> {
        if !self.model_set {
            self.model_set = true;
            if turn.model != Agent::Acp(turn.agent.id).default_model() {
                if let Some(select) = self.select(session, &turn.model).map_err(io::Error::other)? {
                    return Ok(Some(select));
                }
            }
        }
        while let Some((id, value)) = turn.options.get(self.tried) {
            self.tried += 1;
            let offered = self.other_options();
            let Some(option) = offered.iter().find(|option| &option.id == id) else { continue };
            if &option.current == value || !option.accepts(value) {
                continue;
            }
            if id == options::SESSION_MODE {
                self.pending_mode = Some(value.clone());
            }
            return Ok(Some(options::set(OPTION, session, option, value)));
        }
        Ok(None)
    }

    /// The name of the option the last setup request changed.
    fn last_tried(&self, turn: &Turn) -> Option<String> {
        let (id, _) = turn.options.get(self.tried.checked_sub(1)?)?;
        let name = self.other_options().into_iter().find(|option| &option.id == id).map(|option| option.name);
        Some(name.unwrap_or_else(|| id.clone()))
    }

    /// The request that selects `model`, `None` when it is selected already,
    /// or an error when the agent no longer offers it.
    fn select(&self, session: &str, model: &str) -> Result<Option<Value>, String> {
        if let Some(id) = model_option(&self.options) {
            if acp::config_value(&self.options, id) == Some(model) {
                return Ok(None);
            }
            if acp::config_choices(&self.options, id).iter().any(|choice| choice.id == model) {
                return Ok(Some(acp::config_option(MODEL, session, id, model)));
            }
        }
        if self.listed.iter().any(|id| id == model) {
            return Ok(Some(request(MODEL, "session/set_model", json!({ "sessionId": session, "modelId": model }))));
        }
        Err("The selected model is no longer offered by this agent. Choose another model and retry.".into())
    }
}

fn drive(
    wire: &Client,
    output: impl BufRead,
    turn: &Turn,
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    let name = turn.agent.name.as_str();
    wire.send(initialize())?;
    let mut session = String::new();
    // A loaded session replays its history first; that is not this turn's.
    let mut replaying = false;
    // The agent can resume or reload the session in a later turn.
    let mut keep = false;
    let mut reply = String::new();
    let mut message_id = None;
    let mut tools = HashMap::new();
    let mut models = Models::default();
    let mut prompt = acp::prompt_content(&turn.prompt, &turn.attachments);
    if prompt.is_empty() {
        prompt.push(json!({ "type": "text", "text": "" }));
    }
    for line in output.lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(method) = message["method"].as_str() {
            let params = &message["params"];
            match method {
                "session/update" if !replaying && !session.is_empty() && params["sessionId"] == session => {
                    update(&params["update"], &mut reply, &mut message_id, &mut tools, &mut models, emit)?;
                }
                "session/request_permission" if message.get("id").is_some() => {
                    match acp::permission(&message, &session, &tools, &turn.dir) {
                        Some(request) if request.needs.iter().any(|&need| turn.policy.decide(need) == Decision::Deny) => {
                            wire.respond(&request, false)?
                        }
                        Some(request) if turn.permission_mode == PermissionMode::FullAccess => wire.respond(&request, true)?,
                        Some(request) => emit(AgentEvent::ApprovalRequested(request))?,
                        None => wire.send(result(&message["id"], json!({ "outcome": { "outcome": "cancelled" } })))?,
                    }
                }
                "elicitation/create" if message.get("id").is_some() => {
                    match forms::request(&message, &session, name) {
                        Some(request) => emit(AgentEvent::ApprovalRequested(request))?,
                        None => wire.send(result(&message["id"], json!({ "action": "decline" })))?,
                    }
                }
                // Kiln offers no file system or terminal to the agent.
                _ if message.get("id").is_some() => wire.send(json!({
                    "jsonrpc": "2.0", "id": message["id"], "error": { "code": -32601, "message": "Method not supported" },
                }))?,
                _ => {}
            }
            continue;
        }
        let Some(id @ (INIT | SESSION | MODEL | PROMPT | OPTION)) = message["id"].as_u64() else {
            continue;
        };
        if let (OPTION, Some(error)) = (id, message.get("error")) {
            // An option the agent refuses is not worth failing the turn over.
            models.pending_mode = None;
            let option = models.last_tried(turn).unwrap_or_else(|| "an option".into());
            let why = error["message"].as_str().unwrap_or("no reason given");
            emit(AgentEvent::Notice(format!("{name} kept its own setting for {option}: {why}")))?;
            setup_or_prompt(wire, &session, keep, turn, &mut models, &prompt, emit)?;
            continue;
        }
        if let Some(error) = message.get("error") {
            flush(&mut reply, emit)?;
            return Err(io::Error::other(error_text(name, id, error)));
        }
        let response = &message["result"];
        match id {
            INIT => {
                let version = response["protocolVersion"].as_u64();
                if version != Some(PROTOCOL_VERSION) {
                    return Err(io::Error::other(match version {
                        Some(version) => format!("{name} speaks ACP version {version}; Kiln speaks version {PROTOCOL_VERSION}"),
                        None => format!("{name} did not answer as an ACP agent. Check its command and arguments"),
                    }));
                }
                let capabilities = &response["agentCapabilities"];
                let prompts = &capabilities["promptCapabilities"];
                if prompt.iter().any(|block| block["type"] == "image") && prompts["image"] != true {
                    return Err(io::Error::other(format!("{name} does not accept images")));
                }
                if prompt.iter().any(|block| block["type"] == "resource") && prompts["embeddedContext"] != true {
                    return Err(io::Error::other(format!("{name} does not accept attached documents")));
                }
                let mut params = json!({ "cwd": turn.dir, "mcpServers": [] });
                let continues = continuation(capabilities);
                keep = continues != Continue::New;
                let method = match (&turn.resume, continues) {
                    (Some(resume), Continue::Resume) => {
                        params["sessionId"] = json!(resume);
                        "session/resume"
                    }
                    (Some(resume), Continue::Load) => {
                        params["sessionId"] = json!(resume);
                        session.clone_from(resume);
                        replaying = true;
                        "session/load"
                    }
                    _ => "session/new",
                };
                wire.send(request(SESSION, method, params))?;
            }
            SESSION => {
                replaying = false;
                if let Some(id) = response["sessionId"].as_str() {
                    session = id.to_owned();
                } else if let (true, Some(resume)) = (session.is_empty(), &turn.resume) {
                    session.clone_from(resume);
                }
                if session.is_empty() {
                    return Err(io::Error::other(format!("{name} did not start a session")));
                }
                models.update(response, emit)?;
                setup_or_prompt(wire, &session, keep, turn, &mut models, &prompt, emit)?;
            }
            MODEL => {
                models.update(response, emit)?;
                emit(AgentEvent::Model(turn.model.clone()))?;
                setup_or_prompt(wire, &session, keep, turn, &mut models, &prompt, emit)?;
            }
            OPTION => {
                if let Some(mode) = models.pending_mode.take() {
                    models.mode_changed(&mode, emit)?;
                }
                models.update(response, emit)?;
                setup_or_prompt(wire, &session, keep, turn, &mut models, &prompt, emit)?;
            }
            PROMPT => {
                flush(&mut reply, emit)?;
                return match response["stopReason"].as_str() {
                    Some("end_turn" | "cancelled") => Ok(()),
                    Some("max_tokens") => Err(io::Error::other(format!("{name} reached its output limit"))),
                    Some("max_turn_requests") => Err(io::Error::other(format!("{name} reached its limit of requests for one turn"))),
                    Some("refusal") => Err(io::Error::other(format!("{name} refused to continue"))),
                    Some(reason) => Err(io::Error::other(format!("{name} stopped: {reason}"))),
                    None => Err(io::Error::other(format!("{name} ended the turn without saying why"))),
                };
            }
            _ => {}
        }
    }
    flush(&mut reply, emit)?;
    Err(io::Error::other(format!(
        "{name} exited before the turn finished. Check that `{}` starts an ACP agent and that it is signed in",
        turn.agent.command_line()
    )))
}

/// A session update for this turn.
fn update(
    update: &Value,
    reply: &mut String,
    message_id: &mut Option<String>,
    tools: &mut HashMap<String, Value>,
    models: &mut Models,
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(event) = acp::update_event(update) {
        emit(event)?;
    }
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") => {
            if let Some(delta) = update["content"]["text"].as_str() {
                if let Some(id) = update["messageId"].as_str() {
                    if message_id.as_deref() != Some(id) {
                        flush(reply, emit)?;
                        *message_id = Some(id.to_owned());
                    }
                }
                reply.push_str(delta);
                emit(AgentEvent::TextDelta(delta.into()))?;
            }
        }
        Some("available_commands_update") => emit(AgentEvent::Commands(crate::commands::acp_commands(update)))?,
        Some("config_option_update") => models.update(update, emit)?,
        Some("current_mode_update") => {
            if let Some(mode) = update["currentModeId"].as_str() {
                models.mode_changed(mode, emit)?;
            }
        }
        Some("tool_call" | "tool_call_update") => {
            if let Some(id) = update["toolCallId"].as_str() {
                // A message after a tool call is a new message.
                flush(reply, emit)?;
                let call = acp::merge_tool_call(tools.remove(id), update);
                if update["sessionUpdate"] == "tool_call" {
                    let input = description::tool_input(&call);
                    emit(AgentEvent::Tool {
                        name: description::tool_name(&call).into(),
                        input: if input.is_empty() { call["title"].as_str().unwrap_or_default().into() } else { input },
                        command_bytes: description::command_bytes(&call),
                        id: Some(id.into()),
                    })?;
                }
                if update["status"] == "failed" {
                    emit(AgentEvent::ToolFailed(id.into()))?;
                }
                tools.insert(id.into(), call);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Send the next setup request, or the prompt once there is none.
fn setup_or_prompt(
    wire: &Client,
    session: &str,
    keep: bool,
    turn: &Turn,
    models: &mut Models,
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    match models.next_setup(session, turn)? {
        Some(setup) => wire.send(setup),
        None => send_prompt(wire, session, keep, turn, prompt, emit),
    }
}

fn flush(reply: &mut String, emit: &impl Fn(AgentEvent) -> io::Result<()>) -> io::Result<()> {
    if !reply.is_empty() {
        emit(AgentEvent::Text(std::mem::take(reply)))?;
    }
    Ok(())
}

/// An error response as a sentence. Kiln never signs in for an agent.
fn error_text(name: &str, id: u64, error: &Value) -> String {
    let why = error["message"].as_str().unwrap_or("request failed");
    if error["code"] == -32000 {
        return format!("{name} needs you to sign in. Sign in with the agent outside Kiln and try again");
    }
    match id {
        SESSION => format!("{name} could not start a session: {why}"),
        MODEL => format!("{name} could not switch models: {why}"),
        _ => format!("{name}: {why}"),
    }
}

fn send_prompt(
    wire: &Client,
    session: &str,
    keep: bool,
    turn: &Turn,
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    emit(AgentEvent::PermissionMode(turn.permission_mode))?;
    {
        let mut state = wire.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopping {
            return Err(io::Error::other("The agent's turn is stopping"));
        }
        state.send(request(PROMPT, "session/prompt", json!({ "sessionId": session, "prompt": prompt })))?;
        state.session = Some(session.to_owned());
    }
    // A session the agent cannot pick up again is not kept: the next turn
    // starts a new one with a recap instead.
    if keep {
        emit(AgentEvent::Session(session.to_owned()))?;
    }
    Ok(())
}

/// What a configured agent said about itself when asked to initialize.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Report {
    /// The agent's own name and version, when it gave them.
    pub info: Option<String>,
    /// It can pick up an earlier session, by resuming or reloading it.
    pub sessions: bool,
    pub images: bool,
    pub documents: bool,
    /// It asks the user to sign in with one of these methods.
    pub sign_in: Vec<String>,
}

impl Report {
    fn from_initialize(response: &Value) -> Result<Self, String> {
        match response["protocolVersion"].as_u64() {
            Some(PROTOCOL_VERSION) => {}
            Some(version) => return Err(format!("Speaks ACP version {version}; Kiln speaks version {PROTOCOL_VERSION}.")),
            None => return Err("Did not answer as an ACP agent. Check the command and arguments.".into()),
        }
        let capabilities = &response["agentCapabilities"];
        let info = &response["agentInfo"];
        let info = info["title"].as_str().or(info["name"].as_str()).map(|name| match info["version"].as_str() {
            Some(version) => format!("{name} {version}"),
            None => name.to_owned(),
        });
        Ok(Self {
            info,
            sessions: continuation(capabilities) != Continue::New,
            images: capabilities["promptCapabilities"]["image"] == true,
            documents: capabilities["promptCapabilities"]["embeddedContext"] == true,
            sign_in: response["authMethods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|method| method["name"].as_str().map(str::to_owned))
                .collect(),
        })
    }
}

/// Start the agent, ask it to initialize, and stop it. Nothing else is sent,
/// so no session is made. Runs a process; call off the main thread.
pub fn check(agent: &AcpAgent) -> Result<Report, String> {
    let mut command = command(agent);
    command.current_dir(std::env::temp_dir());
    check_command(command)
}

fn check_command(mut command: Command) -> Result<Report, String> {
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => "The executable was not found.".to_string(),
        io::ErrorKind::PermissionDenied => "The executable cannot be run.".to_string(),
        _ => format!("Could not start it: {error}."),
    })?;
    let mut input = child.stdin.take().ok_or("Could not talk to it.")?;
    let output = child.stdout.take().ok_or("Could not talk to it.")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if message["id"] == INIT && message.get("method").is_none() {
                let _ = tx.send(message);
                return;
            }
        }
    });
    let sent = serde_json::to_writer(&mut input, &initialize()).is_ok() && io::Write::write_all(&mut input, b"\n").is_ok();
    let answer = if sent { rx.recv_timeout(CHECK_TIMEOUT).ok() } else { None };
    drop(input);
    // Only the child spawned above is stopped.
    let _ = child.kill();
    let _ = child.wait();
    let answer = answer.ok_or("It did not answer as an ACP agent. Check the command and arguments.")?;
    if let Some(error) = answer.get("error") {
        return Err(format!("It refused to initialize: {}.", error["message"].as_str().unwrap_or("no reason given")));
    }
    Report::from_initialize(&answer["result"])
}

mod options;

#[cfg(all(test, unix))]
mod tests;
