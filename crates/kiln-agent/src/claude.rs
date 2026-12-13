//! Claude Code adapter: one `claude -p` process per turn, resumed by session id.
//!
//! The prompt and the answers to permission requests go over stdin as stream
//! JSON, so Claude waits on a request while the user decides.

mod protocol;

use protocol::{
    answered_input, approval, context_request, context_usage, describe_input, parse_line, questions, user_message,
    ASK_TOOL, CONTEXT_REQUEST,
};
use crate::process::{self, Process};
use crate::{visualization, AgentEvent, ApprovalId, ApprovalRequest, BackgroundTask, Reply};
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::{Attachment, ContextUsage};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What Claude is told when the user turns a request down.
const DENIED: &str = "The user denied this action.";
/// What Claude is told when the user puts its questions aside.
const DISMISSED: &str = "The user dismissed the questions without answering.";
/// What Claude is told when Kiln's policy turns a request down.
const BLOCKED: &str = "Kiln's permission policy blocks this action.";

pub struct Turn {
    pub browser_socket: Option<PathBuf>,
    /// A private folder for secrets the agent asks for with `request_secret`;
    /// the tool is offered only with one.
    pub secrets: Option<PathBuf>,
    pub dir: PathBuf,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub resume: Option<String>,
    /// Model alias or full name; `None` uses the agent's configured default.
    pub model: Option<String>,
    /// Reasoning level; `None` uses the agent's configured default.
    pub effort: Option<String>,
    pub permission_mode: PermissionMode,
    /// Decides the requests Claude makes in manual mode.
    pub policy: Policy,
    /// Compact the resumed session's context instead of sending the prompt.
    pub compact: bool,
    /// Start a new session from a copy of `resume` instead of continuing it.
    pub fork: bool,
}

/// The live connection for answering requests and stopping this turn.
#[derive(Clone)]
pub struct Client(Arc<Mutex<Connection>>);

#[derive(Default)]
struct Connection {
    input: Option<process::PipeWriter>,
    active: bool,
    queued_steer: Option<String>,
}

impl Client {
    pub fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        self.answer(request, allow, DENIED)
    }

    pub(crate) fn answer_questions(&self, request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> io::Result<()> {
        match (&request.reply, answers) {
            (Reply::Input(input), Some(answers)) => {
                let input = answered_input(request, input, answers);
                self.answer(&ApprovalRequest { reply: Reply::Input(input), ..request.clone() }, true, "")
            }
            _ => self.answer(request, false, DISMISSED),
        }
    }

    /// Add guidance to the turn in progress; Claude folds a message sent
    /// mid-turn into the same turn and answers with one result.
    pub(crate) fn steer_with(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        self.send(user_message(text, attachments))
    }

    pub(crate) fn steer_queued(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !connection.active {
            return Err(io::Error::other("Claude has no active turn"));
        }
        let uuid = uuid::Uuid::new_v4().to_string();
        let mut message = user_message(text, attachments);
        message["uuid"] = json!(uuid);
        connection.send(message)?;
        connection.queued_steer = Some(uuid);
        Ok(())
    }

    fn set_active(&self, active: bool) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).active = active;
    }

    fn acknowledge_steer(&self, message: &Value) -> bool {
        let mut connection = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let uuid = message["uuid"].as_str();
        if uuid.is_some() && connection.queued_steer.as_deref() == uuid {
            connection.queued_steer = None;
            return true;
        }
        false
    }

    /// Stop one background command; Claude reports it gone through the task list.
    pub(crate) fn stop_background(&self, id: &str) -> io::Result<()> {
        self.send(json!({ "type": "control_request", "request_id": format!("kiln-stop-{id}"),
            "request": { "subtype": "stop_task", "task_id": id } }))
    }

    pub fn stop(&self, process: &Process) {
        process.stop_with(|| {
            self.send(json!({ "type": "control_request", "request_id": "kiln-interrupt",
                "request": { "subtype": "interrupt" } }))
        });
    }

    fn answer(&self, request: &ApprovalRequest, allow: bool, why: &str) -> io::Result<()> {
        let response = match (&request.reply, allow) {
            (Reply::Input(input), true) => json!({ "behavior": "allow", "updatedInput": input }),
            _ => json!({ "behavior": "deny", "message": why }),
        };
        self.send(json!({ "type": "control_response", "response": {
            "subtype": "success", "request_id": request.id.0, "response": response,
        }}))
    }

    fn send(&self, message: Value) -> io::Result<()> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).send(message)
    }

    fn close(&self) {
        // EOF on stdin lets Claude exit once its turn is over.
        self.0.lock().unwrap_or_else(|e| e.into_inner()).input.take();
    }
}

impl Connection {
    fn send(&self, message: Value) -> io::Result<()> {
        self.input.as_ref().ok_or_else(|| io::Error::other("Claude turn has ended"))?.send(message)
    }
}

/// Start a turn: its process, its connection, and the events it produces. The
/// last event is `Done` or `Stopped`.
pub fn run(turn: Turn) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    run_command(command(&turn), turn)
}

fn run_command(
    cmd: Command,
    turn: Turn,
) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    let client = Client(Arc::default());
    let wire = client.clone();
    let (process, events) = process::spawn_protocol(cmd, move |input, output, events| {
        wire.0.lock().unwrap_or_else(|e| e.into_inner()).input = Some(input);
        let result = drive(&wire, BufReader::new(output), events, &turn);
        wire.close();
        result
    })?;
    Ok((process, crate::Client::Claude(client), events))
}

/// Run `script` with `sh` in Claude's place. It reads the prompt from stdin
/// and speaks Claude's protocol, so previews can show live requests.
#[cfg(feature = "fixture")]
pub fn fixture(
    script: &str,
    dir: PathBuf,
) -> io::Result<(Process, crate::Client, async_channel::Receiver<AgentEvent>)> {
    let mut cmd = Command::new("sh");
    cmd.current_dir(&dir).args(["-c", script]);
    let turn = Turn {
        browser_socket: None, secrets: None, dir, prompt: String::new(), attachments: Vec::new(), resume: None,
        model: None, effort: None, permission_mode: PermissionMode::Manual, policy: Policy::default(), compact: false, fork: false,
    };
    run_command(cmd, turn)
}

fn command(turn: &Turn) -> Command {
    let mode = match turn.permission_mode {
        PermissionMode::Manual => "default",
        PermissionMode::Auto => "auto",
        PermissionMode::FullAccess => "bypassPermissions",
    };
    let mut cmd = crate::process::command("claude");
    cmd.current_dir(&turn.dir)
        .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
        .args(["--include-partial-messages", "--replay-user-messages"])
        .args(["--permission-mode", mode])
        // Privacy: no telemetry or non-essential traffic from the child.
        .env("DISABLE_TELEMETRY", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
    let mut allowed = Vec::new();
    if let Ok(executable) = std::env::current_exe() {
        let mut config = json!({ "mcpServers": { (visualization::SERVER): {
            "type": "stdio", "command": executable, "args": visualization::args(turn.secrets.as_deref())
        }}});
        if let Some(socket) = &turn.browser_socket {
            config["mcpServers"][crate::browser::SERVER] = json!({"type":"stdio", "command":executable,
                "args":[crate::browser::SERVER_ARG, socket]});
            // Reading the thread's own private browser needs no prompt; acting follows the mode.
            allowed.extend(crate::browser::CLAUDE_READ_ONLY_TOOLS);
        }
        cmd.args(["--mcp-config", &config.to_string()]);
        allowed.push(visualization::CLAUDE_TOOL);
        if turn.secrets.is_some() {
            // Asking is harmless: the user decides on their device.
            allowed.push(visualization::CLAUDE_SECRET_TOOL);
        }
    }
    // Ask Kiln over stdin instead of refusing what would need a prompt. Claude
    // asks its questions this way in every mode.
    cmd.args(["--permission-prompt-tool", "stdio"]);
    if turn.permission_mode == PermissionMode::Manual {
        let (web_allowed, disallowed) = turn.policy.web_tool_rules();
        allowed.extend(web_allowed.iter().copied());
        if !disallowed.is_empty() {
            cmd.arg("--disallowedTools").args(disallowed);
        }
    }
    if let Some(id) = &turn.resume {
        cmd.args(["--resume", id]);
        if turn.fork {
            cmd.arg("--fork-session");
        }
    }
    if let Some(model) = &turn.model {
        cmd.args(["--model", model]);
    }
    if let Some(effort) = &turn.effort {
        // The variable outranks the flag and would silently undo the choice.
        cmd.args(["--effort", effort]).env_remove("CLAUDE_CODE_EFFORT_LEVEL");
    }
    if !allowed.is_empty() {
        cmd.arg("--allowedTools").args(allowed);
    }
    cmd
}

fn drive(
    wire: &Client,
    output: impl BufRead + Send + 'static,
    events: &async_channel::Sender<AgentEvent>,
    turn: &Turn,
) -> io::Result<()> {
    let emit = |event| events.send_blocking(event).map_err(io::Error::other);
    if turn.compact {
        wire.send(user_message("/compact", &[]))?;
    } else {
        wire.send(user_message(&turn.prompt, &turn.attachments))?;
    }
    wire.set_active(!turn.compact);
    // Tool calls Claude asked about; it lists them again among its denials.
    let mut asked = HashSet::new();
    let mut visualizations = HashMap::new();
    // The commands Claude started in the background that are still running,
    // and whether it has finished its reply and only waits for them.
    let mut tasks: Vec<BackgroundTask> = Vec::new();
    let mut held = false;
    // The files those commands write their output to, by task.
    let mut files: HashMap<String, std::path::PathBuf> = HashMap::new();
    // The goal Claude holds in this session. Claude ends the turn once it is met.
    let mut goal: Option<kiln_core::goal::Goal> = None;
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        let line = line?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            log::debug!("claude printed a line that is not JSON: {line}");
            continue;
        };
        match message["type"].as_str() {
            Some("user") if message["isReplay"] == true => {
                if wire.acknowledge_steer(&message) {
                    emit(AgentEvent::QueuedSteer(Ok(())))?;
                }
            }
            Some("control_request") => {
                let request = &message["request"];
                if request["subtype"] != "can_use_tool" {
                    log::debug!("claude made an unsupported request: {}", request["subtype"]);
                    // Unsupported requests must receive a response so they cannot stall the turn.
                    wire.send(json!({ "type": "control_response", "response": {
                        "subtype": "error", "request_id": message["request_id"],
                        "error": "Request is unsupported by Kiln",
                    }}))?;
                    continue;
                }
                if request["tool_name"] == ASK_TOOL {
                    if let Some(asking) = questions(&message["request_id"], request) {
                        if let Some(id) = request["tool_use_id"].as_str() {
                            asked.insert(id.to_string());
                        }
                        emit(AgentEvent::ApprovalRequested(asking))?;
                        continue;
                    }
                }
                if turn.permission_mode != PermissionMode::Manual {
                    // Outside manual mode Claude decides; what it would ask about stays refused.
                    let (request, _, _) = approval(&message["request_id"], request, turn);
                    wire.answer(&request, false, BLOCKED)?;
                    continue;
                }
                if let Some(id) = request["tool_use_id"].as_str() {
                    asked.insert(id.to_string());
                }
                let (request, decision, why) = approval(&message["request_id"], request, turn);
                match decision {
                    Decision::Ask => emit(AgentEvent::ApprovalRequested(request))?,
                    Decision::Allow => wire.answer(&request, true, "")?,
                    Decision::Deny => {
                        wire.answer(&request, false, BLOCKED)?;
                        emit(AgentEvent::Notice(format!("{why}: {}\n{}", request.tool, request.summary)))?;
                    }
                }
            }
            Some("system") if message["subtype"] == "background_tasks_changed" => {
                tasks = background_tasks(&message["tasks"]);
                for task in &mut tasks {
                    task.output_file = files.get(&task.id).cloned();
                }
                emit(AgentEvent::Background { tasks: tasks.clone(), idle: held })?;
            }
            Some("control_cancel_request") => {
                emit(AgentEvent::ApprovalResolved(ApprovalId(message["request_id"].clone())))?;
            }
            Some("result") => {
                wire.set_active(false);
                let by = match turn.permission_mode {
                    PermissionMode::Manual => "Blocked by the agent's own settings",
                    _ => "Blocked by Claude",
                };
                for denial in message["permission_denials"].as_array().into_iter().flatten() {
                    let unasked = denial["tool_use_id"].as_str().is_none_or(|id| !asked.contains(id));
                    if let (true, Some(tool)) = (unasked, denial["tool_name"].as_str()) {
                        let summary = describe_input(&denial["tool_input"]);
                        emit(AgentEvent::Notice(format!("{by}: {tool}\n{summary}")))?;
                    }
                }
                // Commands Claude started in the background report back as a new turn of
                // this same session, so the turn stays open until they are done.
                if !tasks.is_empty() && message["is_error"] != true {
                    held = true;
                    emit(AgentEvent::Background { tasks: tasks.clone(), idle: true })?;
                    continue;
                }
                if let (Some(held), false) = (goal.take().filter(kiln_core::goal::Goal::is_active), message["is_error"] == true) {
                    emit(AgentEvent::Goal(Some(kiln_core::goal::Goal { state: kiln_core::goal::GoalState::Achieved, ..held })))?;
                }
                if let Some(usage) = context_after_turn(wire, lines) {
                    emit(AgentEvent::Context(usage))?;
                }
                return match message["is_error"] == true {
                    true => Err(io::Error::other(message["result"].as_str().unwrap_or("agent failed"))),
                    false => Ok(()),
                };
            }
            _ => {
                if held && matches!(message["type"].as_str(), Some("assistant" | "stream_event")) {
                    held = false;
                    wire.set_active(true);
                    emit(AgentEvent::Background { tasks: tasks.clone(), idle: false })?;
                }
                if message["parent_tool_use_id"].is_null() {
                    for block in message["message"]["content"].as_array().into_iter().flatten() {
                        match (message["type"].as_str(), block["type"].as_str()) {
                            (Some("assistant"), Some("tool_use")) if block["name"] == visualization::CLAUDE_TOOL => {
                                if let (Some(id), Ok(visual)) = (
                                    block["id"].as_str(),
                                    visualization::Visualization::parse(&block["input"]),
                                ) {
                                    visualizations.insert(id.to_owned(), visual);
                                }
                            }
                            (Some("user"), Some("text")) => {
                                let reason = block["text"].as_str().and_then(protocol::hook_feedback);
                                if let (Some(held), Some(reason)) = (goal.as_mut().filter(|held| held.is_active()), reason) {
                                    held.checks += 1;
                                    held.last_check = Some(reason);
                                    emit(AgentEvent::Goal(Some(held.clone())))?;
                                }
                            }
                            (Some("user"), Some("tool_result")) => {
                                if let (true, Some(id)) = (block["is_error"] == true, block["tool_use_id"].as_str().filter(|id| !visualizations.contains_key(*id))) {
                                    emit(AgentEvent::ToolFailed(id.to_owned()))?;
                                }
                                if let Some((id, path)) = output_file(&result_text(&block["content"])) {
                                    if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
                                        task.output_file = Some(path.clone());
                                        emit(AgentEvent::Background { tasks: tasks.clone(), idle: held })?;
                                    }
                                    files.insert(id, path);
                                }
                                if let Some(visual) = block["tool_use_id"].as_str().and_then(|id| visualizations.remove(id)) {
                                    let accepted = match &block["content"] {
                                        Value::String(text) => text == visualization::ACCEPTED,
                                        Value::Array(content) => content.iter().any(|item| item["text"] == visualization::ACCEPTED),
                                        _ => false,
                                    };
                                    if block["is_error"] != true && accepted {
                                        emit(AgentEvent::Visualization(visual))?;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                for event in parse_line(&line) {
                    if let AgentEvent::Goal(set) = &event {
                        goal.clone_from(set);
                    }
                    emit(event)?;
                }
            }
        }
    }
    Err(io::Error::other("claude exited without a result"))
}

/// Where Claude says a background command writes its output: the result of
/// the call that started it reads "ID: b1. Output is being written to: /x/b1.output."
fn output_file(result: &str) -> Option<(String, std::path::PathBuf)> {
    let id: String = result.split_once("ID: ")?.1.chars().take_while(char::is_ascii_alphanumeric).collect();
    let after = result.split_once("written to: ")?.1;
    let path = &after[..after.find(".output")? + ".output".len()];
    (!id.is_empty()).then(|| (id, path.into()))
}

/// The text of a tool result block.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().filter_map(|item| item["text"].as_str()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    }
}

/// The tasks of a `background_tasks_changed` message.
fn background_tasks(tasks: &Value) -> Vec<BackgroundTask> {
    let text = |task: &Value, keys: &[&str]| {
        keys.iter().find_map(|key| task[*key].as_str().filter(|text| !text.trim().is_empty())).map(str::to_owned)
    };
    tasks.as_array().into_iter().flatten().filter_map(|task| {
        let id = text(task, &["task_id", "id"])?;
        let description = text(task, &["description", "command", "summary"]).unwrap_or_else(|| "Background command".into());
        Some(BackgroundTask::new(id, description))
    }).collect()
}

/// How long the finished turn may take to answer the context question.
const CONTEXT_WAIT: Duration = Duration::from_secs(10);

/// Ask the finished turn how full its context is. Stdin closes with the
/// question, so Claude answers and exits rather than waiting for more input.
/// The answer is not worth a stuck turn: output that never ends, because
/// something Claude started keeps its pipe open, or that never answers, is
/// given up on after a while.
fn context_after_turn<I>(wire: &Client, lines: I) -> Option<ContextUsage>
where
    I: Iterator<Item = io::Result<String>> + Send + 'static,
{
    let sent = wire.send(context_request());
    wire.close();
    sent.ok()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let usage = lines.map_while(Result::ok).find_map(|line| {
            let message = serde_json::from_str::<Value>(&line).ok()?;
            let response = &message["response"];
            (message["type"] == "control_response" && response["request_id"] == CONTEXT_REQUEST)
                .then(|| context_usage(response))
        });
        let _ = tx.send(usage.flatten());
    });
    rx.recv_timeout(CONTEXT_WAIT).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(permission_mode: PermissionMode) -> Turn {
        Turn {
            browser_socket: None, secrets: None,
            dir: ".".into(),
            prompt: "Continue.".into(),
            attachments: vec![],
            resume: Some("session".into()),
            model: None,
            effort: None,
            permission_mode,
            policy: Policy::default(),
            compact: false,
            fork: false,
        }
    }

    #[test]
    fn browser_tool_is_scoped_to_the_turn_socket() {
        let mut turn = turn(PermissionMode::Manual);
        turn.browser_socket = Some("/tmp/thread-browser.sock".into());
        let cmd = command(&turn);
        let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
        let config: serde_json::Value = serde_json::from_str(&args[args.iter().position(|s| s == "--mcp-config").unwrap() + 1]).unwrap();
        assert_eq!(config["mcpServers"]["kiln_browser"]["args"], json!([crate::browser::SERVER_ARG, "/tmp/thread-browser.sock"]));
        let allowed = &args[args.iter().position(|s| s == "--allowedTools").unwrap() + 1..];
        assert!(allowed.iter().any(|s| s == "mcp__kiln_browser__browser_snapshot"));
        assert!(!allowed.iter().any(|s| s == "mcp__kiln_browser__browser_act"));
    }

    #[test]
    fn resumed_turns_set_the_requested_permission_mode() {
        for (permission_mode, expected) in [
            (PermissionMode::Manual, "default"),
            (PermissionMode::Auto, "auto"),
            (PermissionMode::FullAccess, "bypassPermissions"),
        ] {
            let cmd = command(&turn(permission_mode));
            let args: Vec<_> = cmd.get_args().collect();
            assert!(args.windows(2).any(|pair| pair == ["--permission-mode", expected]));
            assert!(args.windows(2).any(|pair| pair == ["--resume", "session"]));
            // Questions come over stdin in every mode.
            assert!(args.windows(2).any(|pair| pair == ["--permission-prompt-tool", "stdio"]));
        }
    }

    #[test]
    fn a_fork_resumes_a_copy_of_the_session() {
        let mut turn = turn(PermissionMode::Manual);
        let plain: Vec<_> = command(&turn).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(!plain.iter().any(|a| a == "--fork-session"));
        turn.fork = true;
        let args: Vec<_> = command(&turn).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(args.windows(2).any(|pair| pair == ["--resume", "session"]));
        assert!(args.iter().any(|a| a == "--fork-session"));
    }

    #[test]
    fn web_tools_follow_the_network_policy_in_manual_mode() {
        let mut turn = turn(PermissionMode::Manual);
        turn.policy.network = Decision::Deny;
        let args: Vec<_> = command(&turn).get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        let at = args.iter().position(|a| a == "--disallowedTools").unwrap();
        assert_eq!(args[at + 1..at + 3], ["WebFetch", "WebSearch"]);
        let at = args.iter().position(|a| a == "--allowedTools").unwrap();
        assert_eq!(args[at + 1..], [visualization::CLAUDE_TOOL]);
    }

    /// Run `script` as Claude after it has read the prompt. Like Claude, it
    /// then drains stdin until Kiln closes it, so the closing question never
    /// meets a finished process.
    fn fixture(script: &str, turn: Turn) -> (Process, crate::Client, async_channel::Receiver<AgentEvent>) {
        let mut cmd = Command::new("sh");
        // `has` fails unless the last line read holds every fragment, in any order.
        let prompt = r#"
            has() { for part; do case "$line" in *"$part"*) ;; *) exit 1 ;; esac; done; }
            IFS= read -r line
            has '"type":"user"' '"role":"user"' '"content":"Continue."'
            echo '{"type":"system","subtype":"init","session_id":"session"}'
        "#;
        cmd.args(["-c", &format!("{prompt}\n{script}\ncat >/dev/null")]);
        let (process, client, events) = run_command(cmd, turn).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Session("session".into()));
        (process, client, events)
    }

    #[test]
    fn reconnects_within_the_original_turn_or_reports_terminal_failure() {
        for failed in [false, true] {
            let (_, _, events) = fixture(&format!(r#"
                echo '{{"type":"system","subtype":"api_retry","attempt":1}}'
                echo '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"Partial"}}}}}}'
                echo '{{"type":"result","is_error":{failed},"result":"connection lost"}}'
            "#), turn(PermissionMode::Manual));
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Reconnecting);
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::TextDelta("Partial".into()));
            assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done {
                error: failed.then(|| "connection lost".into()),
            });
            assert!(events.recv_blocking().is_err());
        }
    }

    #[test]
    fn publishes_only_successful_visualization_calls() {
        let (_, _, events) = fixture(
            r#"
            echo '{"type":"assistant","message":{"content":[
                {"type":"tool_use","id":"rejected","name":"mcp__kiln_visualization__publish_visualization","input":{"html":"<p>Rejected</p>"}},
                {"type":"tool_use","id":"shown","name":"mcp__kiln_visualization__publish_visualization","input":{"html":"<p>Chart</p>","title":"Builds"}}
            ]}}' | tr -d '\n'
            echo
            echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"rejected","is_error":true,"content":"Denied"}]}}'
            echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"shown","content":[{"type":"text","text":"Visualization submitted for display in the conversation."}]}]}}'
            echo '{"type":"result","is_error":false}'
        "#,
            turn(PermissionMode::Manual),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Visualization(visualization::Visualization {
            title: "Builds".into(), html: "<p>Chart</p>".into(),
        }));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_tool_result_that_errors_marks_its_call_failed() {
        let (_, _, events) = fixture(
            r#"
            echo '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"command":"false"}}]}}'
            echo '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","is_error":true,"content":"exit 1"}]}}'
            echo '{"type":"result","is_error":false}'
        "#,
            turn(PermissionMode::Manual),
        );
        assert!(matches!(events.recv_blocking().unwrap(), AgentEvent::Tool { id: Some(id), .. } if id == "c1"));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::ToolFailed("c1".into()));
    }

    #[test]
    fn questions_reach_the_user_in_every_mode_and_other_requests_stay_refused() {
        let (_, client, events) = fixture(
            r#"
            echo '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch a"},"tool_use_id":"t1"}}'
            IFS= read -r line
            has '"request_id":"r1"' '"behavior":"deny"' "Kiln's permission policy"
            echo '{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Which color?","header":"Color","options":[{"label":"Blue","description":""}],"multiSelect":false}]},"tool_use_id":"t2"}}'
            IFS= read -r line
            has '"request_id":"r2"' '"behavior":"allow"' '"answers":{"Which color?":"Teal"}' '"question":"Which color?"'
            echo '{"type":"result","is_error":false,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"touch a"}}]}'
        "#,
            turn(PermissionMode::FullAccess),
        );
        let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
            panic!("expected the questions");
        };
        assert_eq!(request.questions[0].header, "Color");
        client.answer(&request, Some(&[vec!["Teal".into()]])).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Notice("Blocked by Claude: Bash\n$ touch a".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn a_live_request_waits_for_the_user_within_the_turn() {
        let (_, client, events) = fixture(
            r#"
            echo '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch a"},"tool_use_id":"t1"}}'
            IFS= read -r line
            has '"type":"control_response"' '"subtype":"success"' '"request_id":"r1"' '"behavior":"deny"' '"message":"The user denied this action."'
            echo '{"type":"control_request","request_id":"r2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch b"},"tool_use_id":"t2"}}'
            IFS= read -r line
            has '"request_id":"r2"' '"behavior":"allow"' '"updatedInput":{"command":"touch b"}'
            echo '{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}'
            echo '{"type":"result","is_error":false,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"touch a"}}]}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(PermissionMode::Manual),
        );
        for (command, allow) in [("$ touch a", false), ("$ touch b", true)] {
            let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
                panic!("expected a live approval");
            };
            assert_eq!((request.tool.as_str(), request.summary.as_str()), ("Bash", command));
            client.respond(&request, allow).unwrap();
        }
        // The denial the user made is not reported again.
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("done".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn background_output_file_is_read_from_the_start_result() {
        let started = "Command running in background with ID: b56a1odpp. Output is being written to: C:\\Temp\\tasks\\b56a1odpp.output. You will be notified when it completes.";
        assert_eq!(output_file(started), Some(("b56a1odpp".into(), "C:\\Temp\\tasks\\b56a1odpp.output".into())));
        let moved = "Command did not complete within its 600s timeout and was moved to the background (ID: b38f4l1w8). Output is being written to: /tmp/tasks/b38f4l1w8.output. You will be";
        assert_eq!(output_file(moved), Some(("b38f4l1w8".into(), "/tmp/tasks/b38f4l1w8.output".into())));
        assert_eq!(output_file("ok"), None);
    }

    #[test]
    fn turn_stays_open_while_background_commands_run() {
        let (_, client, events) = fixture(
            r#"
            echo '{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"b1","description":"npm run dev"}]}'
            echo '{"type":"result","is_error":false}'
            IFS= read -r line
            case "$line" in *'"subtype":"stop_task"'*'"task_id":"b1"'*) ;; *) exit 1 ;; esac
            echo '{"type":"assistant","message":{"content":[{"type":"text","text":"finished"}]}}'
            echo '{"type":"system","subtype":"background_tasks_changed","tasks":[]}'
            echo '{"type":"result","is_error":false}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(PermissionMode::Manual),
        );
        let task = BackgroundTask::new("b1", "npm run dev");
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Background { tasks: vec![task.clone()], idle: false });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Background { tasks: vec![task.clone()], idle: true });
        client.stop_background("b1").unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Background { tasks: vec![task], idle: false });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("finished".into()));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Background { tasks: vec![], idle: false });
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn steering_sends_another_user_message_into_the_same_turn() {
        let (_, client, events) = fixture(
            r#"
            echo '{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}'
            IFS= read -r line
            has '"type":"user"' '"content":"use tabs"'
            echo '{"type":"result","is_error":false}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(PermissionMode::Manual),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("working".into()));
        client.steer("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn queued_steering_waits_for_the_matching_replay() {
        let (_, client, events) = fixture(
            r#"
            echo '{"type":"assistant","message":{"content":[{"type":"text","text":"working"}]}}'
            IFS= read -r line
            has '"type":"user"' '"content":"use tabs"' '"uuid":'
            echo '{"type":"user","uuid":"another-message","isReplay":true}'
            printf '%s,"isReplay":true}\n' "${line%?}"
            echo '{"type":"result","is_error":false}'
        "#,
            turn(PermissionMode::Manual),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Text("working".into()));
        client.steer_queued("use tabs", &[]).unwrap();
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::QueuedSteer(Ok(())));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: None });
    }

    #[test]
    fn the_policy_answers_what_it_already_decides() {
        let dir = std::env::temp_dir().join(format!("kiln-claude-policy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut turn = turn(PermissionMode::Manual);
        turn.dir = dir.clone();
        let inside = dir.join("a.txt");
        let script = format!(
            r#"
            echo '{{"type":"control_request","request_id":"r1","request":{{"subtype":"can_use_tool","tool_name":"Write","input":{{"file_path":"{inside}"}},"tool_use_id":"t1"}}}}'
            IFS= read -r line
            case "$line" in *'"behavior":"allow"'*) ;; *) exit 1 ;; esac
            echo '{{"type":"control_request","request_id":"r2","request":{{"subtype":"can_use_tool","tool_name":"Read","input":{{"file_path":"/etc/hosts"}},"tool_use_id":"t2"}}}}'
            IFS= read -r line
            case "$line" in *'"behavior":"deny"'*) ;; *) exit 1 ;; esac
            echo '{{"type":"result","is_error":false,"permission_denials":[{{"tool_name":"WebSearch","tool_use_id":"t3","tool_input":{{"query":"q"}}}}]}}'
        "#,
            // Forward slashes keep the path valid inside the JSON a shell echoes.
            inside = inside.display().to_string().replace('\\', "/")
        );
        let (_, _, events) = fixture(&script, turn);
        let rest: Vec<_> = std::iter::from_fn(|| events.recv_blocking().ok()).collect();
        assert_eq!(rest, vec![
            AgentEvent::Notice("Blocked outside the project: Read\nfile_path: /etc/hosts".into()),
            AgentEvent::Notice("Blocked by the agent's own settings: WebSearch\nquery: q".into()),
            AgentEvent::Done { error: None },
        ]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stopping_a_waiting_request_interrupts_the_turn() {
        let (process, client, events) = fixture(
            r#"
            echo '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch a"},"tool_use_id":"t1"}}'
            IFS= read -r line
            case "$line" in *'"subtype":"interrupt"'*) ;; *) exit 1 ;; esac
            echo '{"type":"control_cancel_request","request_id":"r1"}'
            echo '{"type":"result","is_error":true,"permission_denials":[{"tool_name":"Bash","tool_use_id":"t1","tool_input":{"command":"touch a"}}]}'
            if IFS= read -r line; then exit 1; fi
        "#,
            turn(PermissionMode::Manual),
        );
        let AgentEvent::ApprovalRequested(request) = events.recv_blocking().unwrap() else {
            panic!("expected a live approval");
        };
        client.stop(&process);
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::ApprovalResolved(request.id));
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Stopped);
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn unsupported_requests_are_answered() {
        let (_, _, events) = fixture(
            r#"
            echo '{"type":"control_request","request_id":"r1","request":{"subtype":"mcp_message"}}'
            IFS= read -r line
            has '"request_id":"r1"' '"subtype":"error"'
            echo '{"type":"result","is_error":true,"result":"boom"}'
        "#,
            turn(PermissionMode::Manual),
        );
        assert_eq!(events.recv_blocking().unwrap(), AgentEvent::Done { error: Some("boom".into()) });
    }
}

#[cfg(test)]
mod live {
    use std::path::Path;
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiln-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn turn(dir: &Path, prompt: &str, resume: Option<String>) -> Turn {
        Turn {
            browser_socket: None, secrets: None,
            dir: dir.to_path_buf(),
            prompt: prompt.into(),
            attachments: vec![],
            resume,
            model: None,
            effort: None,
            permission_mode: PermissionMode::Manual,
            policy: Policy::default(),
            compact: false,
            fork: false,
        }
    }

    /// Answer every live request with `allow`, and collect the turn's events.
    fn answer_all(turn: Turn, allow: bool) -> Vec<AgentEvent> {
        let (_process, client, rx) = run(turn).unwrap();
        let mut events = vec![];
        while let Ok(event) = rx.recv_blocking() {
            if let AgentEvent::ApprovalRequested(request) = &event {
                client.respond(request, allow).unwrap();
            }
            events.push(event);
        }
        events
    }

    /// A denied command does not run; an approved one runs in the same turn.
    #[test]
    #[ignore]
    fn live_approval_within_the_turn() {
        let dir = temp("approval");
        let prompt = "run the shell command: touch approved.txt";
        let denied = answer_all(turn(&dir, prompt, None), false);
        assert!(!dir.join("approved.txt").exists());
        if !denied.iter().any(|e| matches!(e, AgentEvent::ApprovalRequested(_))) {
            // Claude's own rules decided not to ask in this directory; nothing to approve.
            eprintln!("no request in this directory; skipping approval half");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let approved = answer_all(turn(&dir, prompt, None), true);
        assert_eq!(approved.last(), Some(&AgentEvent::Done { error: None }));
        assert!(dir.join("approved.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stop a turn while its shell command runs: the process and the command end,
    /// and the session still resumes.
    #[test]
    #[ignore]
    fn live_stop_then_resume() {
        let dir = temp("stop");
        std::fs::write(dir.join("slow.sh"), "sleep 20\ntouch finished.txt\n").unwrap();
        let prompt = "run this shell command in the foreground: bash slow.sh";
        let (process, client, rx) = run(turn(&dir, prompt, None)).unwrap();
        let mut session = None;
        loop {
            match rx.recv_blocking().expect("ended before running a tool") {
                AgentEvent::Session(id) => session = Some(id),
                AgentEvent::ApprovalRequested(request) => client.respond(&request, true).unwrap(),
                AgentEvent::Tool { .. } => break,
                _ => {}
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(3));
        client.stop(&process);
        let after: Vec<_> = std::iter::from_fn(|| rx.recv_blocking().ok()).collect();
        assert_eq!(after.last(), Some(&AgentEvent::Stopped));
        // Long enough for the command to finish, had it been left running.
        std::thread::sleep(std::time::Duration::from_secs(22));
        assert!(!dir.join("finished.txt").exists());

        let events = answer_all(turn(&dir, "reply with the single word: ok", session), false);
        assert_eq!(events.last(), Some(&AgentEvent::Done { error: None }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs the `claude` CLI and network: `cargo test -p kiln-agent -- --ignored`.
    #[test]
    #[ignore]
    fn live_turn_streams_session_text_and_done() {
        let prompt = "reply with the words one to ten, one per line, and no tools";
        let events = answer_all(turn(&std::env::temp_dir(), prompt, None), false);
        assert!(events.iter().any(|e| matches!(e, AgentEvent::Session(_))));
        let streamed: String = events.iter()
            .filter_map(|e| match e { AgentEvent::TextDelta(t) => Some(t.as_str()), _ => None })
            .collect();
        let text = events.iter().find_map(|e| match e { AgentEvent::Text(t) => Some(t), _ => None });
        assert_eq!(Some(&streamed), text, "the deltas spell out the whole message");
        assert_eq!(events.last(), Some(&AgentEvent::Done { error: None }));
    }

    #[test]
    #[ignore = "requires a signed-in Claude CLI and makes live model requests"]
    fn live_claude_runs_a_goal_until_it_is_met() {
        let dir = std::env::temp_dir().join(format!("kiln-claude-goal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let turn = Turn {
            browser_socket: None, secrets: None,
            dir: dir.canonicalize().unwrap(),
            prompt: "/goal list three fruits, one per reply turn, then say DONE".into(),
            attachments: vec![],
            resume: None,
            model: Some("haiku".into()),
            effort: None,
            permission_mode: PermissionMode::FullAccess,
            policy: Policy::default(),
            compact: false,
            fork: false,
        };
        let (_process, _client, events) = run(turn).unwrap();
        let mut goals = vec![];
        let mut replies = vec![];
        let mut done = None;
        while let Ok(event) = events.recv_blocking() {
            match event {
                AgentEvent::Goal(goal) => goals.push(goal),
                AgentEvent::Text(text) => replies.push(text),
                AgentEvent::Done { error } => done = Some(error),
                _ => {}
            }
        }
        assert_eq!(done, Some(None));
        assert!(replies.iter().any(|text| text.contains("DONE")), "{replies:?}");
        assert!(!replies.iter().any(|text| text.starts_with("Goal set")), "the command's own reply is hidden");
        use kiln_core::goal::GoalState::{Achieved, Active};
        assert_eq!(goals.first().and_then(|goal| goal.as_ref()).map(|goal| goal.state), Some(Active));
        let last = goals.last().cloned().flatten().expect("the goal ends set");
        assert_eq!(last.state, Achieved);
        assert!(last.checks >= 1 && last.last_check.is_some(), "{last:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
