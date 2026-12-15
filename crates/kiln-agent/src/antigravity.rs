//! Google's Antigravity CLI, using its local Agent Client Protocol server.

mod forms;

use crate::acp::{self, description};
use crate::process::{self, PipeWriter, Process};
use crate::{AgentEvent, ApprovalRequest, Reply};
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::{Agent, Attachment};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

const INIT: u64 = 1;
const SESSION: u64 = 2;
const MODE: u64 = 3;
const MODEL: u64 = 4;
const PROMPT: u64 = 5;

pub struct Turn {
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    pub model: String,
    pub policy: Policy,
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
        .args(["acp", "--disable-telemetry", "--sandbox"]);
    let (process, client, events) = run_command(command, turn)?;
    Ok((process, crate::Client::Antigravity(client), events))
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
                                emit(AgentEvent::TextDelta(delta.into()))?;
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
                publish_models(response, &mut options, emit)?;
                let mode = acp::config_value(&options, "mode")
                    .or(response["modes"]["currentModeId"].as_str());
                if mode != Some("default") {
                    wire.send(request(
                        MODE,
                        "session/set_mode",
                        json!({ "sessionId": session, "modeId": "default" }),
                    ))?;
                } else {
                    select_model_or_prompt(wire, &session, turn, &options, &prompt, emit)?;
                }
            }
            MODE => {
                publish_models(response, &mut options, emit)?;
                select_model_or_prompt(wire, &session, turn, &options, &prompt, emit)?;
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
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    let agent = Agent::Antigravity;
    if turn.model == agent.default_model()
        || acp::config_value(options, "model") == Some(turn.model.as_str())
    {
        return send_prompt(wire, session, turn, prompt, emit);
    }
    if !acp::config_choices(options, "model")
        .iter()
        .any(|model| model.id == turn.model)
    {
        return Err(io::Error::other("The selected model is no longer available from Antigravity. Choose an available model and retry."));
    }
    wire.send(acp::config_option(MODEL, session, "model", &turn.model))
}

fn send_prompt(
    wire: &Client,
    session: &str,
    turn: &Turn,
    prompt: &[Value],
    emit: &impl Fn(AgentEvent) -> io::Result<()>,
) -> io::Result<()> {
    emit(AgentEvent::PermissionMode(PermissionMode::Manual))?;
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
