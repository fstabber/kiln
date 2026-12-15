//! Google's Antigravity CLI, using its local Agent Client Protocol server.

mod forms;

use crate::acp::{self, description};
use crate::process::{self, PipeWriter, Process};
use crate::{AgentEvent, ApprovalRequest, Reply};
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::{Agent, Attachment, ModelChoice};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const INIT: u64 = 1;
const SESSION: u64 = 2;
const MODE: u64 = 3;
const MODEL: u64 = 4;
const PROMPT: u64 = 5;

/// How long Antigravity may take to list its models.
const MODELS_TIMEOUT: Duration = Duration::from_secs(20);

const EFFORT_SUFFIXES: &[(&str, &[&str])] = &[
    ("-none", &["(none)"]),
    ("-low", &["(low)"]),
    ("-medium", &["(medium)"]),
    ("-high", &["(high)"]),
    ("-xhigh", &["(xhigh)", "(extra)", "(extra high)"]),
    ("-max", &["(max)"]),
];

pub struct Turn {
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    pub model: String,
    pub policy: Policy,
    pub permission_mode: PermissionMode,
    pub compact: bool,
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
        self.input
            .as_ref()
            .ok_or_else(|| io::Error::other("Antigravity turn has ended"))?
            .send(message)
    }
}

impl Client {
    fn send(&self, message: Value) -> io::Result<()> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopping {
            return Err(io::Error::other("Antigravity turn is stopping"));
        }
        state.send(message)
    }

    pub(crate) fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        let Reply::AcpPermission {
            allow_once,
            reject_once,
        } = &request.reply
        else {
            return Err(io::Error::other(
                "This is not an Antigravity permission request",
            ));
        };
        let outcome = match if allow {
            Some(allow_once)
        } else {
            reject_once.as_ref()
        } {
            Some(option) => json!({ "outcome": "selected", "optionId": option }),
            None => json!({ "outcome": "cancelled" }),
        };
        self.send(result(&request.id.0, json!({ "outcome": outcome })))
    }

    pub(crate) fn answer(
        &self,
        request: &ApprovalRequest,
        answers: Option<&[Vec<String>]>,
    ) -> io::Result<()> {
        self.send(result(&request.id.0, forms::response(request, answers)?))
    }

    pub(crate) fn stop(&self, process: &Process) {
        process.stop_with(|| {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            state.stopping = true;
            let Some(session) = state.session.as_deref() else {
                return Err(io::Error::other("Antigravity session has not started"));
            };
            state.send(acp::cancel(session))
        });
    }
}

pub fn run(
    mut turn: Turn,
) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    turn.dir = turn.dir.canonicalize()?;
    let mut command = process::command("agy");
    command
        .current_dir(&turn.dir)
        .args(["acp", "--disable-telemetry"]);
    // Full access asks nothing and leaves the terminal unrestricted.
    if turn.permission_mode == PermissionMode::FullAccess {
        command.arg("--dangerously-skip-permissions");
    } else {
        command.arg("--sandbox");
    }
    let (process, client, events) = run_command(command, turn)?;
    Ok((process, crate::Client::Antigravity(client), events))
}

/// The models available to the signed-in Antigravity CLI account, read from
/// `agy models` without starting an ACP session.
pub fn models() -> Result<Vec<ModelChoice>, String> {
    let mut command = process::command("agy");
    command.current_dir(std::env::temp_dir()).arg("models");
    models_from_command(command)
}

fn models_from_command(mut command: Command) -> Result<Vec<ModelChoice>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("Could not start Antigravity: {error}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Antigravity did not report its models.".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "Antigravity did not report its models.".to_string())?;
    let (out_tx, out_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = out_tx.send(bytes);
    });
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        let _ = err_tx.send(bytes);
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < MODELS_TIMEOUT => thread::sleep(Duration::from_millis(20)),
            _ => {
                // Only the child spawned above is killed.
                let _ = child.kill();
                let _ = child.wait();
                return Err("Antigravity took too long to list its models.".into());
            }
        }
    };
    let out = out_rx
        .recv_timeout(Duration::from_secs(1))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let err = err_rx
        .recv_timeout(Duration::from_secs(1))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    if !status.success() {
        return Err(models_error(&err, &out));
    }
    choices_from_output(&out)
}

/// Group `agy models` rows the same way `agy acp` exposes its `model` option:
/// families offering multiple effort variants collapse to their base model id
/// and name, while standalone models stay as printed.
fn choices_from_output(output: &str) -> Result<Vec<ModelChoice>, String> {
    let rows: Vec<(&str, &str)> = output
        .lines()
        .filter_map(|line| {
            let line = line.rsplit('\r').next().unwrap_or(line).trim();
            let (id, name) = line
                .split_once('\t')
                .or_else(|| line.split_once(' '))?;
            let (id, name) = (id.trim(), name.trim());
            (!id.is_empty() && !name.is_empty() && !id.chars().any(char::is_whitespace))
                .then_some((id, name))
        })
        .collect();
    let mut base_counts: HashMap<&str, usize> = HashMap::new();
    for &(id, name) in &rows {
        if let Some((base_id, _)) = strip_effort(id, name) {
            *base_counts.entry(base_id).or_default() += 1;
        }
    }
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    for (id, name) in rows {
        let (id, name) = match strip_effort(id, name) {
            Some((base_id, base_name)) if base_counts.get(base_id).copied().unwrap_or(0) > 1 => {
                (base_id, base_name)
            }
            _ => (id, name),
        };
        if seen.insert(id) {
            choices.push(ModelChoice {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
    if choices.is_empty() {
        return Err("Antigravity reported no available models. Check that the CLI is signed in.".into());
    }
    Ok(choices)
}

fn strip_effort<'a>(id: &'a str, name: &'a str) -> Option<(&'a str, &'a str)> {
    for &(id_suffix, labels) in EFFORT_SUFFIXES {
        let Some(base_id) = id.strip_suffix(id_suffix).filter(|base| !base.is_empty()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        for &label in labels {
            if lower.ends_with(label) {
                let prefix = &name[..name.len() - label.len()];
                if prefix.ends_with(char::is_whitespace) {
                    let base_name = prefix.trim_end();
                    if !base_name.is_empty() {
                        return Some((base_id, base_name));
                    }
                }
            }
        }
    }
    None
}

fn models_error(stderr: &str, stdout: &str) -> String {
    let why = stderr
        .lines()
        .chain(stdout.lines())
        .map(|line| line.rsplit('\r').next().unwrap_or(line).trim())
        .rfind(|line| !line.is_empty() && !line.ends_with("Fetching available models..."))
        .map(|line| line.strip_prefix("Error: ").unwrap_or(line).trim());
    match why {
        Some(why) if why.to_ascii_lowercase().contains("authenticat")
            || why.to_ascii_lowercase().contains("sign in")
            || why.to_ascii_lowercase().contains("logged in")
            || why.to_ascii_lowercase().contains("login") =>
        {
            if why.to_ascii_lowercase().contains("sign in") {
                why.to_owned()
            } else {
                format!("{why}. Sign in with the Antigravity CLI and try again.")
            }
        }
        Some(why) => why.to_owned(),
        None => "Antigravity could not list its models. Sign in with the Antigravity CLI and try again.".into(),
    }
}

/// Antigravity's own mode for each Kiln permission mode.
fn acp_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => "default",
        PermissionMode::Auto | PermissionMode::FullAccess => "auto",
    }
}

fn run_command(
    command: Command,
    turn: Turn,
) -> io::Result<(Process, Client, async_channel::Receiver<AgentEvent>)> {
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

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

fn result(id: &Value, value: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": value })
}

fn drive(
    wire: &Client,
    output: impl BufRead,
    turn: &Turn,
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    let mut initialize = acp::initialize(INIT);
    initialize["params"]["clientCapabilities"]["elicitation"] = json!({ "form": {} });
    wire.send(initialize)?;
    let mut session = String::new();
    let mut reply = String::new();
    let mut message_id = None;
    let mut tools = HashMap::new();
    let mut options = Vec::new();
    let mut available_models = Vec::new();
    let mut prompt = acp::prompt_content(
        if turn.compact {
            "/compact"
        } else {
            &turn.prompt
        },
        &turn.attachments,
    );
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
                "session/update" if !session.is_empty() && params["sessionId"] == session => {
                    let update = &params["update"];
                    if let Some(event) = acp::update_event(update) {
                        emit(event)?;
                    }
                    match update["sessionUpdate"].as_str() {
                        Some("agent_message_chunk") => {
                            if let Some(delta) = update["content"]["text"].as_str() {
                                if let Some(id) = update["messageId"].as_str() {
                                    if message_id.as_deref() != Some(id) {
                                        flush(&mut reply, emit)?;
                                        message_id = Some(id.to_owned());
                                    }
                                }
                                reply.push_str(delta);
                                // Antigravity reports its own warnings, such as a usage
                                // limit, as a reply; hold one back until it is whole.
                                if !reply.trim_start().starts_with('⚠') {
                                    emit(AgentEvent::TextDelta(delta.into()))?;
                                }
                            }
                        }
                        Some("available_commands_update") => {
                            emit(AgentEvent::Commands(crate::commands::acp_commands(update)))?;
                        }
                        Some("config_option_update") => {
                            publish_models(update, &mut options, emit)?;
                        }
                        Some("current_model_update") => {
                            if let Some(model) = update["currentModelId"].as_str() {
                                emit(AgentEvent::Model(model.into()))?;
                            }
                        }
                        Some("tool_call" | "tool_call_update") => {
                            if let Some(id) = update["toolCallId"].as_str() {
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
                }
                "session/request_permission" if message.get("id").is_some() => {
                    if let Some(request) = permission(&message, &session, &tools, turn) {
                        if request.needs.iter().any(|&cap| turn.policy.decide(cap) == Decision::Deny) {
                            wire.respond(&request, false)?;
                        } else {
                            emit(AgentEvent::ApprovalRequested(request))?;
                        }
                    } else {
                        wire.send(result(&message["id"], json!({ "outcome": { "outcome": "cancelled" } })))?;
                    }
                }
                "elicitation/create" if message.get("id").is_some() => {
                    if let Some(request) = forms::request(&message, &session) {
                        emit(AgentEvent::ApprovalRequested(request))?;
                    } else {
                        wire.send(result(&message["id"], json!({ "action": "decline" })))?;
                    }
                }
                _ if message.get("id").is_some() => wire.send(json!({
                    "jsonrpc": "2.0", "id": message["id"], "error": { "code": -32601, "message": "Method not supported" },
                }))?,
                _ => {}
            }
            continue;
        }
        let Some(id @ (INIT | SESSION | MODE | MODEL | PROMPT)) = message["id"].as_u64() else {
            continue;
        };
        if let Some(error) = message.get("error") {
            flush(&mut reply, emit)?;
            let why = error["message"]
                .as_str()
                .unwrap_or("Antigravity request failed");
            if error["code"] == -32000 || why.to_ascii_lowercase().contains("authenticat") {
                return Err(io::Error::other(format!(
                    "{why}. Sign in with the Antigravity CLI and try again."
                )));
            }
            return Err(io::Error::other(why.to_owned()));
        }
        let response = &message["result"];
        match id {
            INIT => {
                if response["protocolVersion"] != 1 {
                    return Err(io::Error::other(
                        "Antigravity did not negotiate ACP version 1",
                    ));
                }
                let mut params = json!({ "cwd": turn.dir, "mcpServers": [] });
                let method = if let Some(resume) = &turn.resume {
                    if response["agentCapabilities"]["sessionCapabilities"]["resume"].is_null() {
                        return Err(io::Error::other(
                            "This Antigravity version cannot resume sessions",
                        ));
                    }
                    params["sessionId"] = json!(resume);
                    "session/resume"
                } else {
                    "session/new"
                };
                let capabilities = &response["agentCapabilities"]["promptCapabilities"];
                if prompt.iter().any(|block| block["type"] == "image")
                    && capabilities["image"] != true
                {
                    return Err(io::Error::other(
                        "Antigravity did not advertise image support",
                    ));
                }
                if prompt.iter().any(|block| block["type"] == "resource")
                    && capabilities["embeddedContext"] != true
                {
                    return Err(io::Error::other(
                        "Antigravity did not advertise embedded attachment support",
                    ));
                }
                wire.send(request(SESSION, method, params))?;
            }
            SESSION => {
                session = response["sessionId"]
                    .as_str()
                    .or(turn.resume.as_deref())
                    .ok_or_else(|| io::Error::other("Antigravity did not return a session id"))?
                    .to_owned();
                record_available_models(response, &mut available_models);
                publish_models(response, &mut options, emit)?;
                let mode = acp::config_value(&options, "mode")
                    .or(response["modes"]["currentModeId"].as_str());
                let wanted = acp_mode(turn.permission_mode);
                if mode != Some(wanted) {
                    wire.send(request(
                        MODE,
                        "session/set_mode",
                        json!({ "sessionId": session, "modeId": wanted }),
                    ))?;
                } else {
                    select_model_or_prompt(wire, &session, turn, &options, &available_models, &prompt, emit)?;
                }
            }
            MODE => {
                record_available_models(response, &mut available_models);
                publish_models(response, &mut options, emit)?;
                select_model_or_prompt(wire, &session, turn, &options, &available_models, &prompt, emit)?;
            }
            MODEL => {
                publish_models(response, &mut options, emit)?;
                emit(AgentEvent::Model(turn.model.clone()))?;
                send_prompt(wire, &session, turn, &prompt, emit)?;
            }
            PROMPT => {
                flush(&mut reply, emit)?;
                let reason = response["stopReason"]
                    .as_str()
                    .unwrap_or("missing stop reason");
                match reason {
                    "end_turn" | "max_tokens" | "max_turn_requests" | "cancelled" => {
                        if turn.compact && reason == "end_turn" {
                            emit(AgentEvent::Compacted {
                                auto: false,
                                before: None,
                                after: None,
                            })?;
                        }
                        return Ok(());
                    }
                    _ => return Err(io::Error::other(format!("Antigravity stopped: {reason}"))),
                }
            }
            _ => {}
        }
    }
    flush(&mut reply, emit)?;
    Err(io::Error::other(
        "Antigravity exited without a result. Check that the CLI supports ACP and is signed in.",
    ))
}

fn flush(reply: &mut String, emit: &impl Fn(AgentEvent) -> io::Result<()>) -> io::Result<()> {
    if let Some(warning) = reply.trim_start().strip_prefix('⚠') {
        if kiln_core::usage::SubscriptionLimit::from_error(Agent::Antigravity, warning).is_some() {
            let limit = warning.trim().to_owned();
            reply.clear();
            return Err(io::Error::other(limit));
        }
    }
    if !reply.is_empty() {
        emit(AgentEvent::Text(std::mem::take(reply)))?;
    }
    Ok(())
}

fn select_model_or_prompt(
    wire: &Client,
    session: &str,
    turn: &Turn,
    options: &[Value],
    available_models: &[String],
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    let agent = Agent::Antigravity;
    if turn.model == agent.default_model()
        || acp::config_value(options, "model") == Some(turn.model.as_str())
    {
        return send_prompt(wire, session, turn, prompt, emit);
    }
    let choices = acp::config_choices(options, "model");
    if choices.iter().any(|model| model.id == turn.model) {
        return wire.send(acp::config_option(MODEL, session, "model", &turn.model));
    }
    if available_models.iter().any(|id| id == &turn.model) {
        return wire.send(request(
            MODEL,
            "session/set_model",
            json!({ "sessionId": session, "modelId": turn.model }),
        ));
    }
    if let Some(base) = EFFORT_SUFFIXES
        .iter()
        .find_map(|&(suffix, _)| turn.model.strip_suffix(suffix))
        .filter(|base| choices.iter().any(|model| model.id == *base))
    {
        if acp::config_value(options, "model") == Some(base) {
            return send_prompt(wire, session, turn, prompt, emit);
        }
        return wire.send(acp::config_option(MODEL, session, "model", base));
    }
    Err(io::Error::other(
        "The selected model is no longer available from Antigravity. Choose an available model and retry.",
    ))
}

fn record_available_models(payload: &Value, available_models: &mut Vec<String>) {
    if let Some(items) = payload["models"]["availableModels"].as_array() {
        available_models.clear();
        available_models.extend(
            items
                .iter()
                .filter_map(|item| item["modelId"].as_str().map(str::to_owned)),
        );
    }
}

fn send_prompt(
    wire: &Client,
    session: &str,
    turn: &Turn,
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    emit(AgentEvent::PermissionMode(turn.permission_mode))?;
    if turn.compact {
        emit(AgentEvent::Compacting)?;
    }
    {
        let mut state = wire.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.stopping {
            return Err(io::Error::other("Antigravity turn is stopping"));
        }
        state.send(request(
            PROMPT,
            "session/prompt",
            json!({ "sessionId": session, "prompt": prompt }),
        ))?;
        state.session = Some(session.to_owned());
    }
    emit(AgentEvent::Session(session.to_owned()))
}

fn publish_models(
    payload: &Value,
    options: &mut Vec<Value>,
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(advertised) = payload["configOptions"].as_array() {
        options.clone_from(advertised);
        emit(AgentEvent::Models(acp::config_choices(options, "model")))?;
        if let Some(model) = acp::config_value(options, "model") {
            emit(AgentEvent::Model(model.into()))?;
        }
    }
    Ok(())
}

fn permission(
    message: &Value,
    session: &str,
    tools: &HashMap<String, Value>,
    turn: &Turn,
) -> Option<ApprovalRequest> {
    let params = &message["params"];
    if session.is_empty() || params["sessionId"] != session {
        return None;
    }
    let call = acp::permission_call(&params["toolCall"], tools)?;
    let find = |kind: &str| {
        params["options"]
            .as_array()?
            .iter()
            .find(|option| option["kind"] == kind)?["optionId"]
            .as_str()
            .map(str::to_owned)
    };
    let allow_once = find("allow_once")?;
    let reject_once = find("reject_once");
    // A provider can offer standing rules, but Kiln only selects a one-time outcome.
    let mut request = acp::approval_request(&message["id"], &call, &turn.dir);
    request.reply = Reply::AcpPermission {
        allow_once,
        reject_once,
    };
    Some(request)
}

#[cfg(all(test, unix))]
mod tests;
