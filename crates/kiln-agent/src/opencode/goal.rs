//! Goals in OpenCode. A goal's turns run on OpenCode's server once the prompt
//! that set it is answered, and never reach the ACP connection. Kiln reads
//! them, and the goal itself, from the server's API.

use super::protocol::description;
use crate::AgentEvent;
use kiln_core::goal::{Goal, GoalState};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long one call to the API may take.
const API_TIMEOUT: Duration = Duration::from_secs(20);

/// Failed reads in a row after which the goal is no longer followed.
pub(super) const MAX_FAILURES: u32 = 5;

/// Polls with a finished goal and no end of the turn in sight, after which the
/// turn is taken as over.
pub(super) const MAX_SETTLING: u32 = 5;

/// The directory as OpenCode names it, without Windows' verbatim prefix.
pub(super) fn location(dir: &Path) -> String {
    let text = dir.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
}

/// Call OpenCode's server API through the CLI and read its JSON answer.
fn api(dir: &Path, args: &[&str]) -> Result<Value, String> {
    let mut cmd = crate::process::command("opencode");
    cmd.current_dir(dir)
        .arg("api")
        .args(args)
        .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
        .env("OPENCODE_AUTO_SHARE", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|error| format!("Could not start OpenCode: {error}"))?;
    let mut output = child.stdout.take().ok_or("OpenCode gave no answer.")?;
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
            Ok(None) if start.elapsed() < API_TIMEOUT => thread::sleep(Duration::from_millis(20)),
            _ => {
                // Only the child spawned above is killed.
                let _ = child.kill();
                let _ = child.wait();
                return Err("OpenCode took too long to answer.".into());
            }
        }
    }
    let bytes = rx.recv_timeout(Duration::from_secs(1)).map_err(|_| "OpenCode gave no answer.".to_string())?;
    serde_json::from_slice(&bytes).map_err(|_| refusal(&bytes))
}

/// What OpenCode said when it refused a call: its message from the first line
/// of an error answer, like \`{"message":"No active goal to pause."}\`.
fn refusal(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let first = text.lines().next().unwrap_or_default();
    serde_json::from_str::<Value>(first)
        .ok()
        .and_then(|error| error["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "OpenCode gave an unexpected answer.".to_string())
}

/// The session's goal, or `None` when it has none.
pub(super) fn read_goal(dir: &Path, session: &str) -> Result<Option<Goal>, String> {
    let body = json!({ "location": { "directory": location(dir) }, "input": { "sessionID": session } });
    let reply = api(dir, &["POST", "/api/rpc/opencode.goal/get", "--data", &body.to_string()])?;
    Ok(goal_from(&reply["output"]))
}

/// A goal in OpenCode's terms. One that is blocked or limited waits for the
/// user, so it counts as paused.
fn goal_from(value: &Value) -> Option<Goal> {
    let state = match value["status"].as_str()? {
        "active" => GoalState::Active,
        "complete" => GoalState::Achieved,
        _ => GoalState::Paused,
    };
    Some(Goal {
        state,
        checks: value["rounds"].as_u64().map_or(0, |rounds| u32::try_from(rounds).unwrap_or(u32::MAX)),
        last_check: value["reason"].as_str().filter(|reason| !reason.is_empty()).map(str::to_owned),
        ..Goal::new(value["objective"].as_str()?.to_owned())
    })
}

/// The session's messages, newest first.
pub(super) fn messages(dir: &Path, session: &str) -> Result<Vec<Value>, String> {
    let reply = api(dir, &["GET", &format!("/api/session/{session}/message")])?;
    Ok(reply["data"].as_array().cloned().unwrap_or_default())
}

/// What a poll found in the session's messages.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Found {
    pub events: Vec<AgentEvent>,
    /// The newest message says the session is idle.
    pub idle: bool,
}

/// Events for the replies the session finished since `seen`, oldest first.
/// A reply still being written waits, and so does everything after it.
pub(super) fn new_events(newest_first: &[Value], seen: &mut HashSet<String>) -> Found {
    let mut found = Found {
        idle: newest_first.first().is_some_and(|message| message["type"] == "idle"),
        ..Found::default()
    };
    for message in newest_first.iter().rev() {
        let Some(id) = message["id"].as_str() else { continue };
        if seen.contains(id) {
            continue;
        }
        if message["type"] != "assistant" {
            seen.insert(id.to_owned());
            continue;
        }
        if message["time"]["completed"].is_null() {
            break;
        }
        seen.insert(id.to_owned());
        for part in message["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("text") => {
                    if let Some(text) = part["text"].as_str().filter(|text| !text.trim().is_empty()) {
                        found.events.push(AgentEvent::Text(text.to_owned()));
                    }
                }
                Some("tool") => {
                    let name = part["name"].as_str().unwrap_or("tool");
                    let call = json!({
                        "kind": if name == "shell" { "execute" } else { "" },
                        "name": name,
                        "rawInput": part["state"]["input"],
                    });
                    found.events.push(AgentEvent::Tool {
                        name: description::tool_name(&call).into(),
                        input: description::tool_input(&call),
                        command_bytes: description::command_bytes(&call),
                        id: part["callID"].as_str().map(str::to_owned),
                    });
                    if let (Some(id), "error") = (part["callID"].as_str(), part["state"]["status"].as_str().unwrap_or_default()) {
                        found.events.push(AgentEvent::ToolFailed(id.to_owned()));
                    }
                }
                _ => {}
            }
        }
    }
    found
}

/// The ids of the messages a session holds, so a goal reports only its own turns.
pub(super) fn ids(messages: &[Value]) -> HashSet<String> {
    messages.iter().filter_map(|message| message["id"].as_str()).map(str::to_owned).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant(id: &str, done: bool, parts: Value) -> Value {
        json!({ "id": id, "type": "assistant", "time": { "completed": done.then_some(1) }, "content": parts })
    }

    #[test]
    fn reads_how_often_the_goal_was_checked() {
        let goal = goal_from(&json!({ "objective": "ship", "status": "active", "rounds": 3, "reason": "tests fail" })).unwrap();
        assert_eq!((goal.checks, goal.last_check.as_deref()), (3, Some("tests fail")));
    }

    #[test]
    fn reads_the_goal_status() {
        let read = |status: &str| goal_from(&json!({ "objective": "ship", "status": status })).map(|goal| goal.state);
        assert_eq!(read("active"), Some(GoalState::Active));
        assert_eq!(read("complete"), Some(GoalState::Achieved));
        assert_eq!(read("blocked"), Some(GoalState::Paused));
        assert_eq!(goal_from(&Value::Null), None);
    }

    #[test]
    fn reports_finished_replies_once_and_oldest_first() {
        let messages = vec![
            json!({ "id": "idle", "type": "idle" }),
            assistant("b", true, json!([{ "type": "text", "text": "Done." }])),
            assistant("a", true, json!([
                { "type": "reasoning", "text": "hmm" },
                { "type": "tool", "name": "shell", "state": { "input": { "command": "echo hi" } } },
            ])),
            json!({ "id": "goal", "type": "synthetic" }),
        ];
        let mut seen = HashSet::new();
        let found = new_events(&messages, &mut seen);
        assert!(found.idle);
        assert_eq!(found.events, vec![
            AgentEvent::Tool { name: "Shell".into(), input: "$ echo hi".into(), command_bytes: Some(7), id: None },
            AgentEvent::Text("Done.".into()),
        ]);
        assert!(new_events(&messages, &mut seen).events.is_empty());
    }

    #[test]
    fn a_reply_still_being_written_holds_back_what_follows() {
        let messages = vec![
            assistant("b", true, json!([{ "type": "text", "text": "later" }])),
            assistant("a", false, json!([{ "type": "text", "text": "partial" }])),
        ];
        let mut seen = HashSet::new();
        let found = new_events(&messages, &mut seen);
        assert!(found.events.is_empty() && !found.idle);
        assert!(seen.is_empty());
    }

    #[test]
    fn what_the_session_held_before_is_not_reported() {
        let before = vec![assistant("old", true, json!([{ "type": "text", "text": "old" }]))];
        let mut seen = ids(&before);
        let mut now = vec![assistant("new", true, json!([{ "type": "text", "text": "new" }]))];
        now.extend(before);
        assert_eq!(new_events(&now, &mut seen).events, vec![AgentEvent::Text("new".into())]);
    }

    #[test]
    fn the_location_drops_the_verbatim_prefix() {
        assert_eq!(location(Path::new(r"\\?\C:\work\app")), r"C:\work\app");
        assert_eq!(location(Path::new("/work/app")), "/work/app");
    }
}
