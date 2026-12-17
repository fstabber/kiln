//! The commands and skills a provider offers in a checkout. Each provider is
//! asked in a short-lived process of its own that starts no session and sends
//! nothing to a model. OpenCode reports its commands only to a session, so
//! they arrive with its turns instead.
use kiln_core::commands::ProviderCommand;
use kiln_core::Agent;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// How long a provider may take to list what it offers.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Claude commands Kiln offers in its own way, or that need Claude's terminal.
const CLAUDE_HIDDEN: &[&str] = &[
    "color", "config", "doctor", "effort", "fast", "focus", "heapdump", "mcp", "model", "output-style",
    "reload-plugins", "rename",
];

/// What `agent` offers in `dir`.
pub fn discover(agent: Agent, dir: &Path) -> Result<Vec<ProviderCommand>, String> {
    match agent {
        Agent::Claude => {
            let mut cmd = crate::process::command("claude");
            cmd.current_dir(dir)
                .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
                .env("DISABLE_TELEMETRY", "1")
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1");
            claude(cmd)
        }
        Agent::Codex => {
            let mut cmd = crate::process::command("codex");
            cmd.current_dir(dir).args([
                "app-server", "--listen", "stdio://", "-c", "analytics.enabled=false", "-c", "feedback.enabled=false",
            ]);
            codex(cmd, dir)
        }
        // ACP agents report their commands once a session starts.
        Agent::OpenCode | Agent::Antigravity | Agent::Acp(_) => Ok(vec![]),
    }
}

/// Claude lists its commands in answer to the SDK's `initialize` request.
fn claude(cmd: Command) -> Result<Vec<ProviderCommand>, String> {
    let request = json!({ "type": "control_request", "request_id": "commands", "request": { "subtype": "initialize" } });
    exchange(cmd, "Claude", request, |message| {
        if message["type"] == "control_response" && message["response"]["request_id"] == "commands" {
            Step::Done(claude_commands(&message["response"]["response"]))
        } else {
            Step::Wait
        }
    })
}

fn claude_commands(response: &Value) -> Vec<ProviderCommand> {
    response["commands"].as_array().into_iter().flatten().filter_map(|command| {
        let name = command["name"].as_str()?;
        let description = command["description"].as_str().unwrap_or_default();
        let gone = description.starts_with("(removed)") || description.starts_with("Renamed to");
        if gone || name.starts_with("__") || CLAUDE_HIDDEN.contains(&name) {
            return None;
        }
        Some(ProviderCommand {
            name: name.to_string(),
            description: description.to_string(),
            hint: command["argumentHint"].as_str().unwrap_or_default().to_string(),
            // What Claude ships is a command; what the user or a plugin added is a skill.
            skill: command["builtin"] != true,
        })
    }).collect()
}

/// Codex has no commands of its own to offer here, only the skills it finds.
fn codex(cmd: Command, dir: &Path) -> Result<Vec<ProviderCommand>, String> {
    let initialize = json!({ "id": 1, "method": "initialize",
        "params": { "clientInfo": { "name": "kiln", "version": env!("CARGO_PKG_VERSION") } } });
    let list = json!({ "id": 2, "method": "skills/list", "params": { "cwds": [dir] } });
    exchange(cmd, "Codex", initialize, |message| match message["id"].as_u64() {
        Some(1) => Step::Send(vec![json!({ "method": "initialized" }), list.clone()]),
        Some(2) => Step::Done(codex_skills(&message["result"])),
        _ => Step::Wait,
    })
}

pub(crate) fn codex_skills(result: &Value) -> Vec<ProviderCommand> {
    let mut skills: Vec<ProviderCommand> = Vec::new();
    for skill in result["data"].as_array().into_iter().flatten().flat_map(|entry| entry["skills"].as_array().into_iter().flatten()) {
        let Some(name) = skill["name"].as_str().filter(|_| skill["enabled"] != false) else { continue };
        if skills.iter().any(|known| known.name == name) {
            continue;
        }
        let description = [&skill["interface"]["shortDescription"], &skill["shortDescription"], &skill["description"]]
            .into_iter().find_map(Value::as_str).unwrap_or_default();
        skills.push(ProviderCommand { name: name.into(), description: description.into(), hint: String::new(), skill: true });
    }
    skills
}

/// OpenCode's `available_commands_update`, as ACP describes it.
pub(crate) fn acp_commands(update: &Value) -> Vec<ProviderCommand> {
    update["availableCommands"].as_array().into_iter().flatten().filter_map(|command| {
        Some(ProviderCommand {
            name: command["name"].as_str()?.to_string(),
            description: command["description"].as_str().unwrap_or_default().to_string(),
            hint: command["input"]["hint"].as_str().unwrap_or_default().to_string(),
            skill: false,
        })
    }).collect()
}

enum Step {
    Wait,
    Send(Vec<Value>),
    Done(Vec<ProviderCommand>),
}

/// Start `cmd`, send it `first`, and answer what it prints until `step` is
/// done. The process is stopped either way.
fn exchange(mut cmd: Command, name: &str, first: Value, mut step: impl FnMut(&Value) -> Step) -> Result<Vec<ProviderCommand>, String> {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|error| format!("Could not start {name}: {error}"))?;
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("Could not talk to {name}."));
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let mut send = |message: &Value| writeln!(input, "{message}").and_then(|()| input.flush());
    let deadline = Instant::now() + TIMEOUT;
    let result = send(&first).map_err(|error| format!("Could not talk to {name}: {error}")).and_then(|()| loop {
        let line = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| format!("{name} did not list its commands."))?;
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        match step(&message) {
            Step::Wait => {}
            Step::Send(messages) => {
                for message in &messages {
                    send(message).map_err(|error| format!("Could not talk to {name}: {error}"))?;
                }
            }
            Step::Done(commands) => break Ok(commands),
        }
    });
    drop(input);
    // Only the child spawned above is stopped.
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn script(body: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", body]);
        cmd
    }

    #[test]
    fn claude_lists_its_commands_and_the_skills_that_were_added() {
        let commands = claude(script(r#"
            read line
            case "$line" in *'"subtype":"initialize"'*) ;; *) exit 1 ;; esac
            echo '{"type":"system","subtype":"hook"}'
            echo '{"type":"control_response","response":{"subtype":"success","request_id":"commands","response":{"commands":[{"name":"review","description":"Review the change (user)","argumentHint":""},{"name":"context","description":"Show current context usage","argumentHint":"","builtin":true},{"name":"model","description":"Set the AI model","argumentHint":"<model>","builtin":true},{"name":"agents","description":"(removed) Ask Claude","argumentHint":"","builtin":true},{"name":"__remote","description":"Internal","argumentHint":"","builtin":true}]}}}'
            sleep 5
        "#)).unwrap();
        let names = commands.iter().map(|command| (command.name.as_str(), command.skill)).collect::<Vec<_>>();
        assert_eq!(names, [("review", true), ("context", false)]);
    }

    #[test]
    fn codex_lists_the_skills_it_has_enabled() {
        let commands = codex(script(r#"
            read line
            case "$line" in *'"method":"initialize"'*) ;; *) exit 1 ;; esac
            echo '{"id":1,"result":{}}'
            read line
            read line
            case "$line" in *'"method":"skills/list"'*) ;; *) exit 1 ;; esac
            echo '{"id":2,"result":{"data":[{"cwd":"/p","skills":[{"name":"review","description":"Long","interface":{"shortDescription":"Short"},"enabled":true},{"name":"off","description":"Disabled","enabled":false}]}]}}'
        "#), Path::new("/p")).unwrap();
        assert_eq!(commands, [ProviderCommand { name: "review".into(), description: "Short".into(), hint: String::new(), skill: true }]);
    }

    #[test]
    fn a_provider_that_says_nothing_is_an_error() {
        assert!(claude(script("exit 0")).is_err());
    }

    #[test]
    fn reads_the_commands_of_an_acp_update() {
        let update = json!({ "availableCommands": [{ "name": "init", "description": "Create AGENTS.md", "input": { "hint": "path" } }] });
        let commands = acp_commands(&update);
        assert_eq!((commands[0].name.as_str(), commands[0].hint.as_str(), commands[0].skill), ("init", "path", false));
    }
}
