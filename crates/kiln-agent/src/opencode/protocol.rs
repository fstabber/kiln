//! OpenCode's Agent Client Protocol messages, and what they mean for Kiln.

use super::{Turn, INIT, PROMPT, SESSION};
use crate::{project, visualization, AgentEvent, ApprovalId, ApprovalRequest, Reply};
use kiln_core::policy::{Capability, Decision, Place};
use kiln_core::{Attachment, AttachmentContent, ContextUsage, ModelChoice};
use serde_json::{json, Value};
use std::path::Path;

/// Request id of setting the model.
pub(super) const MODEL: u64 = 4;
/// Request id of setting the reasoning level.
pub(super) const EFFORT: u64 = 5;

pub(super) fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": INIT,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                // Kiln reads and writes no files on the agent's behalf and runs
                // no terminals for it; tools run inside OpenCode.
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
            },
        },
    })
}

pub(super) fn session_request(turn: &Turn, resume: bool) -> Value {
    let mut params = json!({ "cwd": turn.dir, "mcpServers": mcp_servers(turn) });
    if resume {
        params["sessionId"] = json!(turn.resume);
    }
    json!({
        "jsonrpc": "2.0",
        "id": SESSION,
        "method": if resume { "session/resume" } else { "session/new" },
        "params": params,
    })
}

/// The local tools Kiln offers every agent: previews, and the thread's browser.
pub(super) fn mcp_servers(turn: &Turn) -> Vec<Value> {
    let Ok(executable) = std::env::current_exe() else { return vec![] };
    let mut servers = vec![json!({
        "name": visualization::SERVER,
        "command": executable,
        "args": [visualization::SERVER_ARG],
        "env": [],
    })];
    if let Some(socket) = &turn.browser_socket {
        servers.push(json!({
            "name": crate::browser::SERVER,
            "command": executable,
            "args": [crate::browser::SERVER_ARG, socket],
            "env": [],
        }));
    }
    servers
}

pub(super) fn prompt_request(session: &str, turn: &Turn) -> Value {
    let text = if turn.compact { "/compact" } else { &turn.prompt };
    let mut prompt = prompt_content(text, &turn.attachments);
    if prompt.is_empty() {
        prompt.push(json!({ "type": "text", "text": "" }));
    }
    json!({
        "jsonrpc": "2.0",
        "id": PROMPT,
        "method": "session/prompt",
        "params": { "sessionId": session, "prompt": prompt },
    })
}

/// A `/goal` command sent while the goal's turns run. It has its own request
/// id, so its answer is not taken for the end of the turn.
pub(super) fn goal_request(id: u64, session: &str, text: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/prompt",
        "params": { "sessionId": session, "prompt": [{ "type": "text", "text": text }] },
    })
}

/// A prompt that follows the answered one, on the same session.
pub(super) fn follow_up_request(session: &str, text: &str, attachments: &[Attachment]) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": PROMPT,
        "method": "session/prompt",
        "params": { "sessionId": session, "prompt": prompt_content(text, attachments) },
    })
}

/// A request that has no effect, sent to make OpenCode answer so a quiet
/// connection is looked at again.
pub(super) fn tick(id: u64) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "session/list", "params": {} })
}

pub(super) fn steering_request(id: u64, session: &str, text: &str, attachments: &[Attachment]) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "_session/steering",
        "params": { "sessionId": session, "prompt": prompt_content(text, attachments) },
    })
}

pub(super) fn cancel(session: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": session },
    })
}

pub(super) fn config_option(id: u64, session: &str, config_id: &str, value: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_config_option",
        "params": { "sessionId": session, "configId": config_id, "value": value },
    })
}

/// The current value of config option `id`, when the session advertises it.
pub(super) fn config_value<'a>(options: &'a [Value], id: &str) -> Option<&'a str> {
    options.iter().find(|option| option["id"] == id)?["currentValue"].as_str()
}

/// Prompt content both for a turn and for steering.
fn prompt_content(text: &str, attachments: &[Attachment]) -> Vec<Value> {
    let text = crate::prompt_text(text, attachments);
    let mut blocks = vec![];
    if !text.is_empty() {
        blocks.push(json!({ "type": "text", "text": text }));
    }
    for attachment in attachments {
        match &attachment.content {
            AttachmentContent::Image { mime, base64 } => {
                blocks.push(json!({ "type": "image", "data": base64, "mimeType": mime }));
            }
            AttachmentContent::Document { mime, base64 } => {
                blocks.push(json!({
                    "type": "resource",
                    "resource": {
                        "uri": format!("data:{mime};base64,{base64}"),
                        "mimeType": mime,
                        "blob": base64,
                    },
                }));
            }
            AttachmentContent::Text(_) | AttachmentContent::Visualization { .. } => {}
        }
    }
    blocks
}

/// The models a session's config options advertise.
pub(super) fn model_choices(options: &[Value]) -> Vec<ModelChoice> {
    let Some(option) = options.iter().find(|option| option["id"] == "model") else {
        return vec![];
    };
    let Some(values) = option["options"].as_array().filter(|values| !values.is_empty()) else {
        return vec![];
    };
    let mut choices = vec![ModelChoice {
        id: kiln_core::OPENCODE_DEFAULT_MODEL.to_owned(),
        name: "OpenCode default".into(),
    }];
    for item in values {
        // A select's values may be grouped.
        for value in item["options"].as_array().map_or_else(|| vec![item], |group| group.iter().collect()) {
            let (Some(id), Some(name)) = (value["value"].as_str(), value["name"].as_str()) else { continue };
            choices.push(ModelChoice { id: id.to_owned(), name: name.to_owned() });
        }
    }
    choices
}

/// A session update as an event, when it is one Kiln shows.
pub(super) fn update_event(update: &Value) -> Option<AgentEvent> {
    match update["sessionUpdate"].as_str() {
        Some("usage_update") => Some(AgentEvent::Context(ContextUsage {
            used: update["used"].as_u64()?,
            window: update["size"].as_u64().filter(|size| *size > 0),
            compact_at: None,
            cached: None,
            output: None,
            parts: vec![],
        })),
        Some("agent_message_chunk") if update["content"]["type"] == "image" => {
            let mime = update["content"]["mimeType"].as_str()?;
            let data = update["content"]["data"].as_str()?;
            Some(crate::reply_image(mime, data))
        }
        _ => None,
    }
}

/// A permission request as the user should see it, and what Kiln decides.
pub(super) fn permission(
    message: &Value,
    tools: &std::collections::HashMap<String, Value>,
    turn: &Turn,
) -> Option<(ApprovalRequest, Decision)> {
    let params = &message["params"];
    let update = &params["toolCall"];
    let id = update["toolCallId"].as_str()?;
    let known = tools.get(id);
    let field = |name: &str| update.get(name).or_else(|| known.and_then(|call| call.get(name)));
    let call = json!({
        "title": field("title"),
        "name": field("name"),
        "kind": field("kind"),
        "rawInput": field("rawInput"),
        "locations": field("locations"),
        "content": field("content"),
    });
    let needs = capabilities(&call, &turn.dir);
    // Reading the thread's own private browser needs no prompt; acting follows the mode.
    let read_only_browser = call["name"].as_str().is_some_and(|name| {
        crate::browser::READ_ONLY_TOOLS.iter().any(|tool| name.contains(tool))
    });
    let decision = match turn.permission_mode {
        _ if read_only_browser => Decision::Allow,
        kiln_core::policy::PermissionMode::FullAccess => Decision::Allow,
        _ if needs.iter().any(|&capability| turn.policy.decide(capability) == Decision::Deny) => Decision::Deny,
        kiln_core::policy::PermissionMode::Auto => Decision::Allow,
        kiln_core::policy::PermissionMode::Manual if needs.is_empty() => Decision::Deny,
        kiln_core::policy::PermissionMode::Manual
            if needs.iter().any(|&capability| turn.policy.decide(capability) == Decision::Ask) => Decision::Ask,
        kiln_core::policy::PermissionMode::Manual => Decision::Allow,
    };
    let mut needed = Vec::new();
    for capability in needs {
        if !needed.contains(&capability) {
            needed.push(capability);
        }
    }
    Some((ApprovalRequest {
        id: ApprovalId(message["id"].clone()),
        tool: description::tool_name(&call).to_owned(),
        summary: summary(&call),
        questions: Vec::new(),
        needs: needed,
        reply: Reply::Decision,
    }, decision))
}

fn capabilities(call: &Value, dir: &Path) -> Vec<Capability> {
    let kind = call["kind"].as_str().unwrap_or("other");
    let mut needs = Vec::new();
    for location in call["locations"].as_array().into_iter().flatten() {
        if let Some(path) = location["path"].as_str() {
            needs.push(file_capability(dir, path));
        }
    }
    match kind {
        "execute" => needs.push(Capability::Exec),
        "fetch" => needs.push(Capability::Network),
        "read" | "search" | "edit" | "delete" | "move" if needs.is_empty() => {
            // OpenCode runs inside the session's working directory, so a file
            // operation that names no path is still within the project.
            needs.push(Capability::ProjectFiles)
        }
        _ if needs.is_empty() => needs.push(Capability::Exec),
        _ => {}
    }
    needs
}

/// The capability a file path needs, given the project directory.
fn file_capability(dir: &Path, path: &str) -> Capability {
    let path = Path::new(path);
    let resolved = project::inside(dir, path);
    match Place::of(resolved.as_deref(), path.strip_prefix(dir).unwrap_or(path)) {
        Place::Inside => Capability::ProjectFiles,
        Place::Control => Capability::Exec,
        Place::Outside => Capability::OutsideFiles,
    }
}

pub(super) fn is_visualization(call: &Value) -> bool {
    ["name", "title"].iter().any(|field| {
        call[*field].as_str().is_some_and(|text| text.contains(visualization::TOOL) || text.contains("publish visualization"))
    })
}

/// The request's title, the tool's input, and where it reaches.
fn summary(call: &Value) -> String {
    let mut lines = vec![];
    if let Some(title) = call["title"].as_str().filter(|title| !title.is_empty()) {
        lines.push(title.to_owned());
    }
    let input = description::tool_input(call);
    if !input.is_empty() && !lines.iter().any(|line| line == &input) {
        lines.push(input);
    }
    for location in call["locations"].as_array().into_iter().flatten() {
        if let Some(path) = location["path"].as_str() {
            let line = match location["line"].as_u64() {
                Some(line) => format!("{path}:{line}"),
                None => path.to_owned(),
            };
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
    }
    for item in call["content"].as_array().into_iter().flatten() {
        if item["type"] != "diff" {
            continue;
        }
        let Some(path) = item["path"].as_str() else { continue };
        if lines.iter().any(|line| line == path) {
            continue;
        }
        lines.push(path.to_owned());
    }
    let summary = lines.join("\n");
    let cut = summary.char_indices().nth(2000);
    match cut {
        Some((at, _)) => format!("{}…", &summary[..at]),
        None => summary,
    }
}

pub(crate) mod description {
    use super::Value;

    /// A stable name for the tool, so approvals group the same work together.
    pub(crate) fn tool_name(call: &Value) -> &str {
        match call["kind"].as_str() {
            Some("execute") => "Shell",
            Some("edit" | "delete" | "move") => "File change",
            Some("read") => "Read",
            Some("search") => "Search",
            Some("fetch") => "Web",
            _ => call["name"].as_str().unwrap_or("Tool"),
        }
    }

    /// The tool's call as text: its command, its main argument, or its input.
    pub(crate) fn tool_input(call: &Value) -> String {
        let raw = &call["rawInput"];
        let mut lines = vec![];
        if let Some(command) = raw["command"].as_str() {
            lines.push(format!("$ {command}"));
        }
        for key in ["filePath", "path", "pattern", "query", "url", "description"] {
            if let Some(value) = raw.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()) {
                lines.push(value.to_owned());
            }
        }
        if lines.is_empty() && !raw.is_null() {
            lines.push(raw.to_string());
        }
        let input = lines.join("\n");
        let cut = input.char_indices().nth(2000);
        match cut {
            Some((at, _)) => format!("{}…", &input[..at]),
            None => input,
        }
    }

    /// Length of a shell command, so its syntax can be highlighted in full.
    pub(crate) fn command_bytes(call: &Value) -> Option<usize> {
        call["rawInput"]["command"].as_str().map(str::len)
    }
}
