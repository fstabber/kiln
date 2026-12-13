//! Codex adapter using a local app server over stdio for each turn.

mod protocol;

use protocol::{
    answers_response, approval, goal, goal_event, goal_request, notification, questions, response, thread_request,
    skill_input, skill_mentions, turn_input, turn_result, ASK_METHOD,
};
use crate::{
    process::{self, Process},
    visualization, AgentEvent, ApprovalRequest, BackgroundTask,
};
use kiln_core::goal::Command as GoalCommand;
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::Attachment;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Request id of `turn/steer`; a refusal must not end the turn.
const STEER_ID: u64 = 5;
/// The request that asks which background terminals are still running.
const TERMINALS_ID: u64 = 6;
/// The request that stops one background terminal.
const STOP_ID: u64 = 7;
/// How often a turn that waits on background commands asks if they are done,
/// in case Codex never says so.
const POLL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });
/// Request id of a goal change made while the turn runs; a refusal must not end it.
const GOAL_ID: u64 = 8;
const QUEUED_STEER_ID: u64 = 9;
const QUEUED_GOAL_ID: u64 = 10;
/// The request that finds the skills a prompt mentions, before it is sent.
const SKILLS_ID: u64 = 11;

pub struct Turn {
    pub browser_socket: Option<PathBuf>,
    /// A private folder for secrets the agent asks for with `request_secret`;
    /// the tool is offered only with one.
    pub secrets: Option<PathBuf>,
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    pub model: Option<String>,
    pub effort: String,
    pub permission_mode: PermissionMode,
    pub policy: Policy,
    /// Compact the resumed thread's context instead of sending the prompt.
    pub compact: bool,
    /// Start a new thread from a copy of `resume` instead of continuing it.
    pub fork: bool,
    /// Change the thread's goal instead of sending the prompt. Codex starts and
    /// continues the turns of an active goal itself.
    pub goal: Option<GoalCommand>,
}

/// The live connection for replying to approvals and stopping this turn.
#[derive(Clone)]
pub struct Client(Arc<Mutex<Connection>>);

#[derive(Default)]
struct Connection {
    input: Option<process::PipeWriter>,
    turn: Option<(String, String)>,
    /// The thread, once its turn has completed and only background commands
    /// keep the server running.
    idle: Option<String>,
    effort: String,
    thread: Option<String>,
    /// The thread's goal is active, so Codex goes on with another turn.
    goal_active: bool,
}

impl Client {
    pub fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        self.send(response(request, allow))
    }

    pub(crate) fn answer_questions(&self, request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> io::Result<()> {
        self.send(answers_response(request, answers))
    }

    fn idle(&self) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).idle.is_some()
    }

    fn set_idle(&self, thread: Option<String>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).idle = thread;
    }

    /// Stop one background terminal; the list that follows shows it gone.
    pub(crate) fn stop_background(&self, id: &str) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let thread = connection.turn.as_ref().map(|(thread, _)| thread.clone())
            .ok_or_else(|| io::Error::other("Codex turn has not started"))?;
        connection.send(json!({ "id": STOP_ID, "method": "thread/backgroundTerminals/terminate",
            "params": { "threadId": thread, "processId": id } }))
    }

    /// Add guidance to the turn in progress.
    pub(crate) fn steer_with(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(thread) = connection.idle.take() {
            // The turn is over and only background commands keep the server up, so a
            // message starts a turn of its own on the same thread.
            let effort = connection.effort.clone();
            return connection.send(json!({ "id": 3, "method": "turn/start", "params": {
                "threadId": thread,
                "input": turn_input(text, attachments),
                "effort": effort,
            }}));
        }
        connection.steer(STEER_ID, text, attachments)
    }

    pub(crate) fn steer_queued(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if connection.idle.is_some() {
            return Err(io::Error::other("the turn has ended"));
        }
        connection.steer(QUEUED_STEER_ID, text, attachments)
    }

    /// Pause, resume or clear the thread's goal while the turn runs.
    pub(crate) fn goal(&self, command: &GoalCommand, queued: bool) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let thread = connection.thread.clone().ok_or_else(|| io::Error::other("Codex thread has not started"))?;
        let id = if queued { QUEUED_GOAL_ID } else { GOAL_ID };
        let request = goal_request(id, &thread, command)
            .ok_or_else(|| io::Error::other("Codex has nothing to do for that goal command"))?;
        connection.send(request)
    }

    pub fn stop(&self, process: &Process) {
        process.stop_with(|| {
            let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
            // Stopping pauses the goal first, or Codex would start the next turn.
            if let (true, Some(thread)) = (connection.goal_active, connection.thread.clone()) {
                if let Some(pause) = goal_request(GOAL_ID, &thread, &GoalCommand::Pause) {
                    let _ = connection.send(pause);
                }
            }
            let (thread, turn) = connection
                .turn
                .as_ref()
                .ok_or_else(|| io::Error::other("Codex turn has not started"))?;
            let request = json!({ "id": 4, "method": "turn/interrupt", "params": {
                "threadId": thread, "turnId": turn,
            }});
            connection.send(request)
        });
    }

    fn send(&self, message: Value) -> io::Result<()> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(message)
    }
}

impl Connection {
    fn steer(&mut self, id: u64, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let (thread, turn) = self.turn.as_ref()
            .ok_or_else(|| io::Error::other("Codex has no active turn"))?;
        self.send(json!({ "id": id, "method": "turn/steer", "params": {
            "threadId": thread,
            "input": turn_input(text, attachments),
            "expectedTurnId": turn,
        }}))
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("Codex turn has ended"))?;
        input.send(message)
    }
}

pub fn run(mut turn: Turn) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    turn.dir = turn.dir.canonicalize()?;
    let (process, client, events) = run_command(command(&turn), turn)?;
    Ok((process, crate::Client::Codex(client), events))
}

fn run_command(
    cmd: Command,
    turn: Turn,
) -> io::Result<(Process, Client, async_channel::Receiver<AgentEvent>)> {
    let client = Client(Arc::default());
    let wire = client.clone();
    let (process, events) = process::spawn_protocol(cmd, move |input, output, events| {
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = Some(input);
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).effort.clone_from(&turn.effort);
        let poll = wire.clone();
        thread::spawn(move || loop {
            thread::sleep(POLL);
            let mut connection = poll.0.lock().unwrap_or_else(|e| e.into_inner());
            if connection.input.is_none() {
                break;
            }
            if let Some(thread) = connection.idle.clone() {
                let _ = connection.send(terminals_request(&thread));
            }
        });
        let result = drive(&wire, BufReader::new(output), events, turn);
        // EOF on stdin asks the server to shut down.
        wire.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .input
            .take();
        result
    })?;
    Ok((process, client, events))
}

fn command(turn: &Turn) -> Command {
    let mut cmd = crate::process::command("codex");
    cmd.current_dir(&turn.dir).args([
        "app-server",
        "--listen",
        "stdio://",
        "-c",
        "analytics.enabled=false",
        "-c",
        "feedback.enabled=false",
        // Lets Codex ask the user questions outside plan mode.
        "-c",
        "features.default_mode_request_user_input=true",
        "-c",
        "sandbox_workspace_write.network_access=false",
        "-c",
        "sandbox_workspace_write.writable_roots=[]",
        "-c",
        "sandbox_workspace_write.exclude_tmpdir_env_var=true",
        "-c",
        "sandbox_workspace_write.exclude_slash_tmp=true",
    ]);
    if let Ok(executable) = std::env::current_exe() {
        let server = format!("mcp_servers.{}", visualization::SERVER);
        cmd.args([
            "-c", &format!("{server}.command={}", json!(executable.to_string_lossy())),
            "-c", &format!("{server}.args={}", json!(visualization::args(turn.secrets.as_deref()))),
            "-c", &format!("{server}.enabled=true"),
            "-c", &format!("{server}.tools.{}.approval_mode=\"approve\"", visualization::TOOL),
        ]);
        if turn.secrets.is_some() {
            // The user may take a while to answer on their device.
            cmd.args([
                "-c", &format!("{server}.tools.{}.approval_mode=\"approve\"", visualization::SECRET_TOOL),
                "-c", &format!("{server}.tool_timeout_sec={}", visualization::SECRET_WAIT.as_secs() + 60),
            ]);
        }
    }
    if let (Some(socket), Ok(executable)) = (&turn.browser_socket, std::env::current_exe()) {
        let server = format!("mcp_servers.{}", crate::browser::SERVER);
        cmd.args(["-c", &format!("{server}.command={}", json!(executable)),
            "-c", &format!("{server}.args={}", json!([crate::browser::SERVER_ARG, &socket.to_string_lossy()])),
            "-c", &format!("{server}.enabled=true")]);
        // Reading the thread's own private browser needs no prompt; acting follows the mode.
        for tool in crate::browser::READ_ONLY_TOOLS {
            cmd.args(["-c", &format!("{server}.tools.{tool}.approval_mode=\"approve\"")]);
        }
    }
    cmd
}

/// What the model is told when a command it left running has finished.
fn background_finished(item: &Value) -> String {
    const TAIL: usize = 4000;
    let command = item["command"].as_str().unwrap_or("a command");
    let status = match item["exitCode"].as_i64() {
        Some(code) => format!("exit code {code}"),
        None => "no exit code".to_owned(),
    };
    let output = item["aggregatedOutput"].as_str().unwrap_or("").trim_end();
    let start = output.len().saturating_sub(TAIL);
    let start = (start..=output.len()).find(|&at| output.is_char_boundary(at)).unwrap_or(output.len());
    let mut text = format!("The command you started in the background has finished ({status}): {command}");
    if !output.is_empty() {
        text.push_str(&format!("\nLast output:\n{}", &output[start..]));
    }
    text
}

/// How much of a command's output is kept, from its end.
const OUTPUT_TAIL: usize = 4000;

/// Keep the end of `text` within [`OUTPUT_TAIL`] bytes.
fn trim_output(text: &mut String) {
    if text.len() > OUTPUT_TAIL {
        let mut cut = text.len() - OUTPUT_TAIL;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text.drain(..cut);
    }
}

/// The terminals of a `thread/backgroundTerminals/list` answer, with what
/// their commands have printed, by item id.
fn background_tasks(terminals: &Value, outputs: &HashMap<String, String>) -> Vec<BackgroundTask> {
    terminals.as_array().into_iter().flatten().filter_map(|terminal| {
        let mut task = BackgroundTask::new(
            terminal["processId"].as_str()?,
            terminal["command"].as_str().unwrap_or("Background command"),
        );
        task.output = terminal["itemId"].as_str().and_then(|id| outputs.get(id)).cloned().unwrap_or_default();
        Some(task)
    }).collect()
}

/// The turn's prompt, with the skills it mentions.
fn start_request(thread_id: &str, turn: &Turn, skills: Vec<Value>) -> Value {
    let mut input = turn_input(&turn.prompt, &turn.attachments);
    input.extend(skills);
    json!({ "id": 3, "method": "turn/start", "params": { "threadId": thread_id, "input": input, "effort": turn.effort } })
}

fn terminals_request(thread_id: &str) -> Value {
    json!({ "id": TERMINALS_ID, "method": "thread/backgroundTerminals/list", "params": { "threadId": thread_id } })
}

fn drive(
    wire: &Client,
    output: impl BufRead,
    events: &async_channel::Sender<AgentEvent>,
    turn: Turn,
) -> io::Result<()> {
    let emit = |event| events.send_blocking(event).map_err(io::Error::other);
    wire.send(json!({
        "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "kiln", "version": env!("CARGO_PKG_VERSION") } },
    }))?;
    let request = thread_request(&turn);
    let mut thread_id = String::new();
    let mut items = HashMap::new();
    // The background commands last reported, so only a change is sent on.
    let mut shown: Vec<BackgroundTask> = Vec::new();
    // What each command has printed, by item id.
    let mut outputs: HashMap<String, String> = HashMap::new();
    for line in output.lines() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            log::debug!("codex printed a line that is not JSON: {line}");
            continue;
        };
        if let Some(method) = message["method"].as_str() {
            let params = &message["params"];
            let current_thread =
                params["threadId"].as_str() == Some(&thread_id) && !thread_id.is_empty();
            if let Some(id) = message
                .get("id")
                .filter(|id| id.is_number() || id.is_string())
            {
                if let Some(asking) = questions(id, params).filter(|_| current_thread && method == ASK_METHOD) {
                    emit(AgentEvent::ApprovalRequested(asking))?;
                    continue;
                }
                let approval = current_thread
                    .then(|| approval(method, id, params, &items, &turn))
                    .flatten();
                if let Some((request, decision)) = approval {
                    match decision {
                        Decision::Ask => emit(AgentEvent::ApprovalRequested(request))?,
                        Decision::Allow => wire.respond(&request, true)?,
                        Decision::Deny => {
                            wire.respond(&request, false)?;
                            emit(AgentEvent::Notice(format!(
                                "Blocked by policy: {}\n{}",
                                request.tool, request.summary
                            )))?;
                        }
                    }
                } else {
                    // Unsupported requests must receive a response so they cannot stall the turn.
                    wire.send(json!({ "id": id, "error": {
                        "code": -32601, "message": "Request is unsupported by Kiln"
                    }}))?;
                }
                continue;
            }
            if !current_thread {
                continue;
            }
            if let Some(event) = goal_event(method, params) {
                note_goal(wire, &event);
                emit(event)?;
                continue;
            }
            match method {
                "item/started"
                    if matches!(
                        params["item"]["type"].as_str(),
                        Some("fileChange" | "commandExecution")
                    ) =>
                {
                    if let Some(id) = params["item"]["id"].as_str() {
                        items.insert(id.to_string(), params["item"].clone());
                    }
                }
                "item/commandExecution/outputDelta" => {
                    if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                        let output = outputs.entry(id.to_owned()).or_default();
                        output.push_str(delta);
                        trim_output(output);
                    }
                }
                "item/completed" => {
                    if let Some(id) = params["item"]["id"].as_str() {
                        outputs.remove(id);
                    }
                    let ended = params["item"]["id"].as_str().and_then(|id| items.remove(id));
                    if wire.idle() {
                        // Codex does not tell the model a background command is done, so
                        // wake it with a turn of its own, as a user message would.
                        if ended.is_some_and(|item| item["type"] == "commandExecution") {
                            let item = &params["item"];
                            emit(AgentEvent::Notice(format!("Background command finished: {}", item["command"].as_str().unwrap_or("command"))))?;
                            wire.send(json!({ "id": 3, "method": "turn/start", "params": {
                                "threadId": thread_id,
                                "input": turn_input(&background_finished(item), &[]),
                                "effort": turn.effort,
                            }}))?;
                            wire.set_idle(None);
                        }
                        wire.send(terminals_request(&thread_id))?;
                    }
                }
                // A compaction answers without its turn id, so it comes from here.
                "turn/started" if turn.compact => {
                    if let Some(id) = params["turn"]["id"].as_str() {
                        wire.0.lock().unwrap_or_else(|e| e.into_inner()).turn =
                            Some((thread_id.clone(), id.to_string()));
                    }
                }
                "turn/completed" => {
                    let result = turn_result(&params["turn"]);
                    if result.is_err() || turn.compact {
                        return result;
                    }
                    // An active goal goes on in a turn Codex starts itself, so there is
                    // nothing to wait out yet.
                    if !wire.0.lock().unwrap_or_else(|e| e.into_inner()).goal_active {
                        wire.set_idle(Some(thread_id.clone()));
                        wire.send(terminals_request(&thread_id))?;
                    }
                    continue;
                }
                _ => {}
            }
            if method == "turn/started" {
                wire.set_idle(None);
            }
            match notification(method, params) {
                Some(AgentEvent::Compacted { before, after, .. }) if turn.compact => {
                    emit(AgentEvent::Compacted { auto: false, before, after })?;
                }
                Some(event) => emit(event)?,
                None => {}
            }
            continue;
        }
        if message["id"].as_u64() == Some(QUEUED_STEER_ID) {
            let result = match message.get("error") {
                Some(error) => Err(error["message"].as_str().unwrap_or("Codex refused the steer").to_owned()),
                None => Ok(()),
            };
            emit(AgentEvent::QueuedSteer(result))?;
            continue;
        }
        if let (Some(STEER_ID), Some(error)) = (message["id"].as_u64(), message.get("error")) {
            let why = error["message"].as_str().unwrap_or("the turn did not accept it");
            emit(AgentEvent::Notice(format!("Could not steer: {why}")))?;
            continue;
        }
        if message["id"].as_u64() == Some(TERMINALS_ID) {
            // An error or empty list leaves nothing to wait for.
            let tasks = background_tasks(&message["result"]["data"], &outputs);
            let idle = wire.idle();
            if idle && tasks.is_empty() {
                return Ok(());
            }
            if tasks != shown {
                emit(AgentEvent::Background { tasks: tasks.clone(), idle })?;
                shown = tasks;
            }
            continue;
        }
        if message["id"].as_u64() == Some(STOP_ID) {
            if let Some(error) = message.get("error") {
                let why = error["message"].as_str().unwrap_or("Codex did not stop it");
                emit(AgentEvent::Notice(format!("Could not stop the background command: {why}")))?;
            }
            wire.send(terminals_request(&thread_id))?;
            continue;
        }
        if let (Some(GOAL_ID), Some(error)) = (message["id"].as_u64(), message.get("error")) {
            let why = error["message"].as_str().unwrap_or("Codex did not accept it");
            emit(AgentEvent::Notice(format!("Could not change the goal: {why}")))?;
            continue;
        }
        if let (Some(QUEUED_GOAL_ID), Some(error)) = (message["id"].as_u64(), message.get("error")) {
            let why = error["message"].as_str().unwrap_or("Codex refused the goal command");
            emit(AgentEvent::QueuedSteer(Err(why.into())))?;
            continue;
        }
        if let Some(error) = message.get("error") {
            return Err(io::Error::other(
                error["message"].as_str().unwrap_or("Codex request failed"),
            ));
        }
        match message["id"].as_u64() {
            Some(1) => {
                wire.send(json!({ "method": "initialized" }))?;
                wire.send(request.clone())?;
            }
            Some(2) => {
                let result = &message["result"];
                let id = result["thread"]["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("Codex did not return a thread id"))?;
                let params = &request["params"];
                let sandbox = match params["sandbox"].as_str() {
                    Some("workspace-write") => "workspaceWrite",
                    Some("read-only") => "readOnly",
                    _ => "dangerFullAccess",
                };
                let reviewer = &result["approvalsReviewer"];
                let auto = |value: &Value| {
                    matches!(value.as_str(), Some("auto_review" | "guardian_subagent"))
                };
                if result["approvalPolicy"] != params["approvalPolicy"]
                    || (reviewer != &params["approvalsReviewer"]
                        && !(auto(reviewer) && auto(&params["approvalsReviewer"])))
                    || result["sandbox"]["type"] != sandbox
                    || (sandbox != "dangerFullAccess"
                        && result["sandbox"]["networkAccess"] != false)
                    || (sandbox == "workspaceWrite"
                        && (result["sandbox"]["writableRoots"] != json!([])
                            || result["sandbox"]["excludeTmpdirEnvVar"] != true
                            || result["sandbox"]["excludeSlashTmp"] != true))
                {
                    return Err(io::Error::other(
                        "Codex did not apply the requested permissions",
                    ));
                }
                thread_id = id.to_string();
                wire.0.lock().unwrap_or_else(|e| e.into_inner()).thread = Some(thread_id.clone());
                emit(AgentEvent::Session(thread_id.clone()))?;
                if let Some(model) = result["model"].as_str() {
                    emit(AgentEvent::Model(model.to_string()))?;
                }
                if let Some(command) = &turn.goal {
                    let request = goal_request(3, id, command)
                        .ok_or_else(|| io::Error::other("Codex has nothing to do for that goal command"))?;
                    wire.send(request)?;
                } else if turn.compact {
                    wire.send(json!({ "id": 3, "method": "thread/compact/start", "params": { "threadId": id } }))?;
                } else if !skill_mentions(&turn.prompt).is_empty() {
                    wire.send(json!({ "id": SKILLS_ID, "method": "skills/list", "params": { "cwds": [turn.dir] } }))?;
                } else {
                    wire.send(start_request(&thread_id, &turn, vec![]))?;
                }
            }
            Some(SKILLS_ID) => {
                let skills = skill_input(&message["result"], &skill_mentions(&turn.prompt));
                wire.send(start_request(&thread_id, &turn, skills))?;
            }
            Some(3) if turn.goal.is_some() => {
                // Setting or resuming a goal starts a turn on its own; the other
                // changes are done once Codex has answered.
                if let Some(goal) = goal(&message["result"]["goal"]) {
                    let event = AgentEvent::Goal(Some(goal));
                    note_goal(wire, &event);
                    emit(event)?;
                }
                if matches!(turn.goal, Some(GoalCommand::Clear)) {
                    emit(AgentEvent::Goal(None))?;
                }
                if !wire.0.lock().unwrap_or_else(|e| e.into_inner()).goal_active {
                    return Ok(());
                }
            }
            Some(GOAL_ID | QUEUED_GOAL_ID) => {
                if message["id"].as_u64() == Some(QUEUED_GOAL_ID) {
                    emit(AgentEvent::QueuedSteer(Ok(())))?;
                }
                if let Some(goal) = goal(&message["result"]["goal"]) {
                    let event = AgentEvent::Goal(Some(goal));
                    note_goal(wire, &event);
                    emit(event)?;
                }
            }
            Some(3) if !turn.compact => {
                let id = message["result"]["turn"]["id"]
                    .as_str()
                    .ok_or_else(|| io::Error::other("Codex did not return a turn id"))?;
                wire.0.lock().unwrap_or_else(|e| e.into_inner()).turn =
                    Some((thread_id.clone(), id.to_string()));
            }
            _ => {}
        }
    }
    Err(io::Error::other("Codex exited without a turn result"))
}

/// Remember whether the goal is active, which decides if Codex goes on by itself.
fn note_goal(wire: &Client, event: &AgentEvent) {
    if let AgentEvent::Goal(goal) = event {
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).goal_active =
            goal.as_ref().is_some_and(kiln_core::goal::Goal::is_active);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn turn() -> Turn {
        Turn {
            browser_socket: None, secrets: None,
            dir: std::env::current_dir().unwrap().canonicalize().unwrap(),
            prompt: "Continue.".into(),
            attachments: vec![],
            resume: None,
            model: None,
            effort: "medium".into(),
            permission_mode: PermissionMode::Manual,
            policy: Policy::default(),
            compact: false,
            fork: false,
            goal: None,
        }
    }

    const FIXTURE_HANDSHAKE: &str = r#"
            IFS= read -r line
            case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
            echo '{"id":1,"result":{}}'
            IFS= read -r line
            IFS= read -r line
            case "$line" in *'"method":"thread/resume"'*'"threadId":"session"'*) ;; *) exit 1 ;; esac
            echo '{"id":2,"result":{"thread":{"id":"session"},"model":"test","approvalPolicy":"untrusted","approvalsReviewer":"user","sandbox":{"type":"workspaceWrite","networkAccess":false,"writableRoots":[],"excludeTmpdirEnvVar":true,"excludeSlashTmp":true}}}'
            IFS= read -r line
            case "$line" in *'"method":"turn/start"'*'"threadId":"session"'*) ;; *) exit 1 ;; esac
            echo '{"id":3,"result":{"turn":{"id":"turn"}}}'
        "#;

    fn fixture(script: &str) -> (Process, Client, async_channel::Receiver<AgentEvent>) {
        let mut turn = turn();
        turn.resume = Some("session".into());
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("{FIXTURE_HANDSHAKE}\n{script}")]);
        let (process, client, events) = run_command(cmd, turn).unwrap();
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::Session("session".into())
        );
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::Model("test".into())
        );
        (process, client, events)
    }

    #[test]
    fn reconnects_within_the_original_turn_or_reports_terminal_failure() {
        for failed in [false, true] {
            let completion = if failed {
                r#"{"status":"failed","error":{"message":"connection lost"}}"#
            } else { r#"{"status":"completed"}"# };
            let (_, _, events) = fixture(&format!(r#"
                echo '{{"method":"error","params":{{"threadId":"session","willRetry":true}}}}'
                echo '{{"method":"item/agentMessage/delta","params":{{"threadId":"session","delta":"Partial"}}}}'
                echo '{{"method":"turn/completed","params":{{"threadId":"session","turn":{completion}}}}}'
                IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
                echo '{{"id":6,"result":{{"data":[]}}}}'
                if IFS= read -r line; then exit 1; fi
            "#));
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Reconnecting);
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("Partial".into()));
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done {
                error: failed.then(|| "connection lost".into()),
            });
            assert!(events.recv_blocking().is_err());
        }
    }

    #[test]
    fn turn_stays_open_while_a_background_terminal_runs() {
        let (_, _, events) = fixture(
            r#"
            echo '{"method":"item/agentMessage/delta","params":{"threadId":"session","delta":"Started"}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[{"processId":"1","itemId":"i","command":"sleep","cwd":"."}]}}'
            echo '{"method":"item/completed","params":{"threadId":"session","item":{"id":"i","type":"commandExecution"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
            if IFS= read -r line; then exit 1; fi
        "#,
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("Started".into()));
        let task = BackgroundTask::new("1", "sleep");
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Background { tasks: vec![task], idle: true });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn a_finished_background_command_wakes_the_model() {
        let (_, _, events) = fixture(
            r#"
            echo '{"method":"item/started","params":{"threadId":"session","item":{"id":"i","type":"commandExecution","command":"npm test"}}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[{"processId":"1","itemId":"i","command":"npm test","cwd":"."}]}}'
            printf '%s\n' '{"method":"item/completed","params":{"threadId":"session","item":{"id":"i","type":"commandExecution","command":"npm test","exitCode":0,"aggregatedOutput":"all passed\n"}}}'
            IFS= read -r line
            case "$line" in *'"method":"turn/start"'*'finished (exit code 0): npm test'*'all passed'*) ;; *) exit 1 ;; esac
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":3,"result":{"turn":{"id":"wake"}}}'
            echo '{"id":6,"result":{"data":[]}}'
            echo '{"method":"turn/started","params":{"threadId":"session","turn":{"id":"wake"}}}'
            echo '{"method":"item/agentMessage/delta","params":{"threadId":"session","delta":"Tests passed"}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
            if IFS= read -r line; then exit 1; fi
        "#,
        );
        let mut seen = vec![];
        while let Ok(event) = events.recv_blocking() {
            seen.push(event);
        }
        assert!(seen.contains(&AgentEvent::Notice("Background command finished: npm test".into())));
        assert!(seen.contains(&AgentEvent::TextDelta("Tests passed".into())));
        assert_eq!(seen.last(), Some(&AgentEvent::Done { error: None }));
    }

    const RUNNING: &str = r#"
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[{"processId":"1","itemId":"i","command":"npm run dev","cwd":"."}]}}'
    "#;

    #[test]
    fn a_background_command_can_be_stopped_alone() {
        let (_, client, events) = fixture(&format!(r#"{RUNNING}
            IFS= read -r line
            case "$line" in *backgroundTerminals/terminate*'"processId":"1"'*) ;; *) exit 1 ;; esac
            echo '{{"id":7,"result":{{"terminated":true}}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{{"id":6,"result":{{"data":[]}}}}'
            if IFS= read -r line; then exit 1; fi
        "#));
        let AgentEvent::Background { tasks, idle: true } = events.recv_blocking().unwrap() else {
            panic!("expected the running command");
        };
        assert_eq!(tasks[0].description, "npm run dev");
        client.stop_background(&tasks[0].id).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_message_while_only_background_commands_run_starts_a_turn() {
        let (_, client, events) = fixture(&format!(r#"{RUNNING}
            IFS= read -r line
            case "$line" in *'"method":"turn/start"'*'keep going'*) ;; *) exit 1 ;; esac
            echo '{{"id":3,"result":{{"turn":{{"id":"next"}}}}}}'
            echo '{{"method":"turn/started","params":{{"threadId":"session","turn":{{"id":"next"}}}}}}'
            echo '{{"method":"item/agentMessage/delta","params":{{"threadId":"session","delta":"Sure"}}}}'
            echo '{{"method":"turn/completed","params":{{"threadId":"session","turn":{{"status":"completed"}}}}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{{"id":6,"result":{{"data":[]}}}}'
            if IFS= read -r line; then exit 1; fi
        "#));
        assert!(matches!(events.recv_blocking().unwrap(), AgentEvent::Background { idle: true, .. }));
        client.steer_with("keep going", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("Sure".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_silent_background_command_is_noticed_by_asking_again() {
        let (_, _, events) = fixture(&format!(r#"{RUNNING}
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{{"id":6,"result":{{"data":[]}}}}'
            if IFS= read -r line; then exit 1; fi
        "#));
        assert!(matches!(events.recv_blocking().unwrap(), AgentEvent::Background { idle: true, .. }));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_background_command_reports_what_it_has_printed() {
        let (_, _, events) = fixture(
            r#"
            echo '{"method":"item/started","params":{"threadId":"session","item":{"id":"i","type":"commandExecution","command":"npm run dev"}}}'
            echo '{"method":"item/commandExecution/outputDelta","params":{"threadId":"session","itemId":"i","delta":"ready on "}}'
            printf '%s\n' '{"method":"item/commandExecution/outputDelta","params":{"threadId":"session","itemId":"i","delta":"port 3000\n"}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[{"processId":"1","itemId":"i","command":"npm run dev","cwd":"."}]}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
            if IFS= read -r line; then exit 1; fi
        "#,
        );
        let tasks = loop {
            if let AgentEvent::Background { tasks, idle: true } = events.recv_blocking().unwrap() {
                break tasks;
            }
        };
        assert_eq!(tasks[0].output, "ready on port 3000\n");
    }

    #[test]
    fn browser_tool_is_scoped_to_the_turn_socket() {
        let mut turn = turn();
        turn.browser_socket = Some("/tmp/thread-browser.sock".into());
        let cmd = command(&turn);
        let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
        assert!(args.iter().any(|s| s == "mcp_servers.kiln_browser.args=[\"--browser-mcp\",\"/tmp/thread-browser.sock\"]"));
        assert!(args.iter().any(|s| s == "mcp_servers.kiln_browser.tools.browser_snapshot.approval_mode=\"approve\""));
        assert!(!args.iter().any(|s| s.contains("browser_act.approval_mode")));
    }

    #[test]
    fn live_approval_round_trip_resumes_the_same_turn() {
        let (_, client, events) = fixture(
            r#"
            echo '{"method":"item/commandExecution/requestApproval","id":7,"params":{"threadId":"session","turnId":"turn","command":"touch denied"}}'
            IFS= read -r line
            test "$line" = '{"id":7,"result":{"decision":"decline"}}' || exit 1
            echo '{"method":"serverRequest/resolved","params":{"threadId":"session","requestId":7}}'
            echo '{"method":"item/commandExecution/requestApproval","id":"8","params":{"threadId":"session","turnId":"turn","command":"touch approved"}}'
            IFS= read -r line
            test "$line" = '{"id":"8","result":{"decision":"accept"}}' || exit 1
            echo '{"method":"serverRequest/resolved","params":{"threadId":"session","requestId":"8"}}'
            echo '{"method":"item/completed","params":{"threadId":"session","item":{"type":"agentMessage","text":"done"}}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
            if IFS= read -r line; then exit 1; fi
        "#,
        );
        for (expected, allow) in [("touch denied", false), ("touch approved", true)] {
            let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
                panic!("expected a live approval");
            };
            assert!(request.summary.contains(expected));
            client.respond(&request, allow).unwrap();
            assert_eq!(
                events.recv_blocking().unwrap(),
                AgentEvent::ApprovalResolved(request.id)
            );
        }
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::Text("done".into())
        );
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::Done { error: None }
        );
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn questions_wait_for_answers_keyed_by_their_ids() {
        let (_, client, events) = fixture(
            r#"
            echo '{"method":"item/tool/requestUserInput","id":9,"params":{"threadId":"session","turnId":"turn","itemId":"call","isBlocking":true,"questions":[{"id":"color","header":"Color","question":"Which color?","isOther":true,"options":[{"label":"Blue","description":"Calm"}]},{"id":"token","header":"Token","question":"Paste the token","isSecret":true,"options":null}]}}'
            IFS= read -r line
            test "$line" = '{"id":9,"result":{"answers":{"color":{"answers":["Blue"]},"token":{"answers":["abc"]}}}}' || exit 1
            echo '{"method":"item/tool/requestUserInput","id":10,"params":{"threadId":"session","turnId":"turn","itemId":"call2","isBlocking":true,"questions":[{"id":"color","header":"Color","question":"Which color?","options":[]}]}}'
            IFS= read -r line
            test "$line" = '{"id":10,"result":{"answers":{}}}' || exit 1
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
        "#,
        );
        let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
            panic!("expected the questions");
        };
        let [color, token] = &request.questions[..] else { panic!("expected two questions") };
        assert!(color.custom && !color.secret && color.options[0].label == "Blue");
        assert!(token.custom && token.secret && token.options.is_empty());
        client.answer_questions(&request, Some(&[vec!["Blue".into()], vec!["abc".into()]])).unwrap();
        let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
            panic!("expected the questions");
        };
        client.answer_questions(&request, None).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_requested_compaction_replaces_the_prompt_and_is_marked_manual() {
        let mut turn = turn();
        turn.resume = Some("session".into());
        turn.compact = true;
        let handshake = FIXTURE_HANDSHAKE.replace("*'\"method\":\"turn/start\"'*", "*'\"method\":\"thread/compact/start\"'*")
            .replace(r#"echo '{"id":3,"result":{"turn":{"id":"turn"}}}'"#, r#"echo '{"id":3,"result":{}}'"#);
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!(r#"{handshake}
            echo '{{"method":"turn/started","params":{{"threadId":"session","turn":{{"id":"turn"}}}}}}'
            echo '{{"method":"item/started","params":{{"threadId":"session","item":{{"type":"contextCompaction","id":"c"}}}}}}'
            echo '{{"method":"item/completed","params":{{"threadId":"session","item":{{"type":"contextCompaction","id":"c"}}}}}}'
            echo '{{"method":"turn/completed","params":{{"threadId":"session","turn":{{"status":"completed"}}}}}}'
        "#)]);
        let (_, _, events) = run_command(cmd, turn).unwrap();
        let events: Vec<_> = std::iter::from_fn(|| events.recv_blocking().ok()).skip(2).collect();
        assert_eq!(events, [
            AgentEvent::Compacting,
            AgentEvent::Compacted { auto: false, before: None, after: None },
            AgentEvent::Done { error: None },
        ]);
    }

    #[test]
    fn a_mentioned_skill_is_sent_with_the_prompt() {
        let mut turn = turn();
        turn.resume = Some("session".into());
        turn.prompt = "Use $review on this".into();
        let handshake = FIXTURE_HANDSHAKE.replace(
            r#"            case "$line" in *'"method":"turn/start"'*'"threadId":"session"'*) ;; *) exit 1 ;; esac"#,
            r#"            case "$line" in *'"method":"skills/list"'*) ;; *) exit 1 ;; esac
            echo '{"id":11,"result":{"data":[{"skills":[{"name":"review","path":"/s/review/SKILL.md","enabled":true}]}]}}'
            IFS= read -r line
            case "$line" in *'"method":"turn/start"'*'"type":"skill"'*) ;; *) exit 1 ;; esac
            case "$line" in *'"path":"/s/review/SKILL.md"'*) ;; *) exit 1 ;; esac"#,
        );
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!(r#"{handshake}
            echo '{{"method":"turn/completed","params":{{"threadId":"session","turn":{{"status":"completed"}}}}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{{"id":6,"result":{{"data":[]}}}}'
            if IFS= read -r line; then exit 1; fi
        "#)]);
        let (_, _, events) = run_command(cmd, turn).unwrap();
        let events: Vec<_> = std::iter::from_fn(|| events.recv_blocking().ok()).skip(2).collect();
        assert_eq!(events, [AgentEvent::Done { error: None }]);
    }

    /// Run a goal command against a script that plays Codex after the handshake.
    fn goal_run(command: GoalCommand, method: &str, answer: &str, script: &str) -> Vec<AgentEvent> {
        let mut turn = turn();
        turn.resume = Some("session".into());
        turn.goal = Some(command);
        let handshake = FIXTURE_HANDSHAKE
            .replace("*'\"method\":\"turn/start\"'*", &format!("*'\"method\":\"{method}\"'*"))
            .replace(r#"echo '{"id":3,"result":{"turn":{"id":"turn"}}}'"#, &format!("echo '{answer}'"));
        let mut cmd = Command::new("sh");
        cmd.args(["-c", &format!("{handshake}\n{script}")]);
        let (_, _, events) = run_command(cmd, turn).unwrap();
        std::iter::from_fn(|| events.recv_blocking().ok()).skip(2).collect()
    }

    fn goal_of(text: &str, state: kiln_core::goal::GoalState) -> AgentEvent {
        AgentEvent::Goal(Some(kiln_core::goal::Goal { state, ..kiln_core::goal::Goal::new(text.into()) }))
    }

    #[test]
    fn an_active_goal_keeps_the_server_running_until_it_is_met() {
        use kiln_core::goal::GoalState::{Achieved, Active};
        let events = goal_run(
            GoalCommand::Set("ship it".into()),
            "thread/goal/set",
            r#"{"id":3,"result":{"goal":{"objective":"ship it","status":"active"}}}"#,
            r#"
            echo '{"method":"turn/started","params":{"threadId":"session","turn":{"id":"one"}}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            echo '{"method":"turn/started","params":{"threadId":"session","turn":{"id":"two"}}}'
            echo '{"method":"item/completed","params":{"threadId":"session","item":{"type":"agentMessage","text":"more"}}}'
            echo '{"method":"thread/goal/updated","params":{"threadId":"session","goal":{"objective":"ship it","status":"complete"}}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line
            case "$line" in *'thread/backgroundTerminals/list'*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
            "#,
        );
        assert_eq!(events, [
            goal_of("ship it", Active),
            AgentEvent::Text("more".into()),
            goal_of("ship it", Achieved),
            AgentEvent::Done { error: None },
        ]);
    }

    #[test]
    fn pausing_a_goal_between_turns_is_done_once_codex_answers() {
        use kiln_core::goal::GoalState::Paused;
        let events = goal_run(
            GoalCommand::Pause,
            "thread/goal/set",
            r#"{"id":3,"result":{"goal":{"objective":"ship it","status":"paused"}}}"#,
            "",
        );
        assert_eq!(events, [goal_of("ship it", Paused), AgentEvent::Done { error: None }]);
    }

    #[test]
    fn clearing_a_goal_reports_none() {
        let events = goal_run(GoalCommand::Clear, "thread/goal/clear", r#"{"id":3,"result":{}}"#, "");
        assert_eq!(events, [AgentEvent::Goal(None), AgentEvent::Done { error: None }]);
    }

    #[test]
    fn steering_adds_guidance_to_the_running_turn_and_survives_a_refusal() {
        let (_, client, events) = fixture(
            r#"
            echo '{"method":"item/completed","params":{"threadId":"session","item":{"type":"agentMessage","text":"working"}}}'
            IFS= read -r line
            case "$line" in *'"method":"turn/steer"'*) ;; *) exit 1 ;; esac
            case "$line" in *'"expectedTurnId":"turn"'*) ;; *) exit 1 ;; esac
            case "$line" in *'"text":"use tabs"'*) ;; *) exit 1 ;; esac
            echo '{"id":5,"error":{"message":"turn is not steerable"}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line; case "$line" in *backgroundTerminals/list*) ;; *) exit 1 ;; esac
            echo '{"id":6,"result":{"data":[]}}'
        "#,
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("working".into()));
        client.steer_with("use tabs", &[]).unwrap();
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::Notice("Could not steer: turn is not steerable".into())
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn queued_steering_reports_the_provider_reply() {
        let (_, client, events) = fixture(
            r#"
            echo '{"method":"item/completed","params":{"threadId":"session","item":{"type":"agentMessage","text":"working"}}}'
            IFS= read -r line
            case "$line" in *'"id":9'*'"method":"turn/steer"'*) ;; *) exit 1 ;; esac
            echo '{"id":9,"error":{"message":"turn changed"}}'
            IFS= read -r line
            case "$line" in *'"id":9'*'"method":"turn/steer"'*) ;; *) exit 1 ;; esac
            echo '{"id":9,"result":{"turnId":"turn"}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"completed"}}}'
            IFS= read -r line
            echo '{"id":6,"result":{"data":[]}}'
        "#,
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("working".into()));
        client.steer_queued("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::QueuedSteer(Err("turn changed".into())));
        client.steer_queued("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::QueuedSteer(Ok(())));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn stopping_an_approval_sends_a_turn_interrupt() {
        let (process, client, events) = fixture(
            r#"
            echo '{"method":"item/commandExecution/requestApproval","id":7,"params":{"threadId":"session","turnId":"turn","command":"touch denied"}}'
            IFS= read -r line
            case "$line" in *'"method":"turn/interrupt"'*'"threadId":"session","turnId":"turn"'*) ;; *) exit 1 ;; esac
            echo '{"method":"serverRequest/resolved","params":{"threadId":"session","requestId":7}}'
            echo '{"method":"turn/completed","params":{"threadId":"session","turn":{"status":"interrupted"}}}'
            if IFS= read -r line; then exit 1; fi
        "#,
        );
        let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
            panic!("expected a live approval");
        };
        client.stop(&process);
        assert_eq!(
            events.recv_blocking().unwrap(),
            AgentEvent::ApprovalResolved(request.id)
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Stopped);
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    #[ignore = "requires a signed-in Codex CLI and makes live model requests"]
    fn live_codex_runs_resumes_and_approves() {
        let dir = std::env::temp_dir().join(format!("kiln-codex-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch = Scratch(dir);
        let mut resume = None;
        for prompt in [
            "Use the shell to run exactly: touch kiln-approved.txt. When it succeeds, reply DONE.",
            "Reply DONE without using any tools.",
        ] {
            let (_, client, events) = run(Turn {
                dir: scratch.0.clone(),
                prompt: prompt.into(),
            attachments: vec![],
                resume: resume.clone(),
                ..turn()
            })
            .unwrap();
            let mut approved = false;
            let mut replied = false;
            let mut streamed = String::new();
            while let Ok(event) = events.recv_blocking() {
                match event {
                    AgentEvent::Session(id) => {
                        if let Some(expected) = &resume {
                            assert_eq!(&id, expected);
                        }
                        if resume.is_none() {
                            resume = Some(id);
                        }
                    }
                    AgentEvent::ApprovalRequested(request) => {
                        let allow = request.tool == "Shell"
                            && request.summary.contains("touch kiln-approved.txt");
                        client.respond(&request, allow).unwrap();
                        approved |= allow;
                    }
                    AgentEvent::TextDelta(delta) => streamed.push_str(&delta),
                    AgentEvent::Text(text) => {
                        assert_eq!(std::mem::take(&mut streamed), text, "the deltas spell out the message");
                        replied |= text.contains("DONE");
                    }
                    AgentEvent::Done { error } => assert_eq!(error, None),
                    _ => {}
                }
            }
            assert!(replied);
            if prompt.starts_with("Use the shell") {
                assert!(approved);
                assert!(scratch.0.join("kiln-approved.txt").is_file());
            }
        }
    }

    #[test]
    #[ignore = "requires a signed-in Codex CLI and makes live model requests"]
    fn live_codex_runs_a_goal_until_it_is_met() {
        let dir = std::env::temp_dir().join(format!("kiln-codex-goal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let objective = "reply with the single word pineapple, then you are done";
        let mut turn = turn();
        turn.dir = dir.canonicalize().unwrap();
        turn.model = std::env::var("KILN_CODEX_MODEL").ok();
        turn.permission_mode = PermissionMode::FullAccess;
        turn.goal = Some(GoalCommand::Set(objective.into()));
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
}
