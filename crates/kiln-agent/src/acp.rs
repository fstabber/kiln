//! Shared Agent Client Protocol messages and event translation.

pub(crate) mod forms;

use crate::{project, AgentEvent, ApprovalId, ApprovalRequest, Reply};
use kiln_core::policy::{Capability, Place};
use kiln_core::{Attachment, AttachmentContent, ContextUsage};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::path::Path;

pub(crate) fn request(id: u64, method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
}

pub(crate) fn result(id: &Value, value: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": value })
}

/// The reply to a permission request: the one-time option the user chose,
/// or cancelled when no option says no.
pub(crate) fn permission_reply(request: &ApprovalRequest, allow: bool) -> io::Result<Value> {
    let Reply::AcpPermission { allow_once, reject_once } = &request.reply else {
        return Err(io::Error::other("This is not an ACP permission request"));
    };
    let outcome = match if allow { Some(allow_once) } else { reject_once.as_ref() } {
        Some(option) => json!({ "outcome": "selected", "optionId": option }),
        None => json!({ "outcome": "cancelled" }),
    };
    Ok(result(&request.id.0, json!({ "outcome": outcome })))
}

/// A `session/request_permission` for `session` as a request Kiln can show.
/// `None` when it names another session or offers no one-time allow.
pub(crate) fn permission(
    message: &Value,
    session: &str,
    tools: &HashMap<String, Value>,
    dir: &Path,
) -> Option<ApprovalRequest> {
    let params = &message["params"];
    if session.is_empty() || params["sessionId"] != session {
        return None;
    }
    let call = permission_call(&params["toolCall"], tools)?;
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
    let mut request = approval_request(&message["id"], &call, dir);
    request.reply = Reply::AcpPermission { allow_once, reject_once };
    Some(request)
}

pub(crate) fn initialize(id: u64) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {
                // Kiln reads and writes no files on the agent's behalf and runs
                // no terminals for it; tools run inside the provider.
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
            },
        },
    })
}

pub(crate) fn cancel(session: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/cancel",
        "params": { "sessionId": session },
    })
}

pub(crate) fn config_option(id: u64, session: &str, config_id: &str, value: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "session/set_config_option",
        "params": { "sessionId": session, "configId": config_id, "value": value },
    })
}

/// The current value of config option `id`, when the session advertises it.
pub(crate) fn config_value<'a>(options: &'a [Value], id: &str) -> Option<&'a str> {
    options.iter().find(|option| option["id"] == id)?["currentValue"].as_str()
}

/// The values advertised for a select option, including groups.
pub(crate) fn config_choices(options: &[Value], id: &str) -> Vec<kiln_core::ModelChoice> {
    let values = options
        .iter()
        .find(|option| option["id"] == id)
        .and_then(|option| option["options"].as_array());
    values
        .into_iter()
        .flatten()
        .flat_map(|item| {
            item["options"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(item))
        })
        .filter_map(|value| {
            Some(kiln_core::ModelChoice {
                id: value["value"].as_str()?.to_owned(),
                name: value["name"].as_str()?.to_owned(),
            })
        })
        .collect()
}

/// Prompt content both for a turn and for steering.
pub(crate) fn prompt_content(text: &str, attachments: &[Attachment]) -> Vec<Value> {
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

/// A session update as an event, when it is one Kiln shows.
pub(crate) fn update_event(update: &Value) -> Option<AgentEvent> {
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

/// Merge a permission request's fields with the tool call already reported.
pub(crate) fn permission_call(update: &Value, tools: &HashMap<String, Value>) -> Option<Value> {
    let id = update["toolCallId"].as_str()?;
    let known = tools.get(id);
    let field = |name: &str| {
        update
            .get(name)
            .or_else(|| known.and_then(|call| call.get(name)))
    };
    Some(json!({
        "title": field("title"),
        "name": field("name"),
        "kind": field("kind"),
        "rawInput": field("rawInput"),
        "locations": field("locations"),
        "content": field("content"),
    }))
}

pub(crate) fn approval_request(id: &Value, call: &Value, dir: &Path) -> ApprovalRequest {
    let needs = capabilities(call, dir);
    let mut needed = Vec::new();
    for capability in needs {
        if !needed.contains(&capability) {
            needed.push(capability);
        }
    }
    ApprovalRequest {
        id: ApprovalId(id.clone()),
        tool: description::tool_name(call).to_owned(),
        summary: summary(call),
        questions: Vec::new(),
        needs: needed,
        reply: Reply::Decision,
    }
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
        let Some(path) = item["path"].as_str() else {
            continue;
        };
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
            if let Some(value) = raw
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
            {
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

/// A later update of a tool call, with what was known of it before.
pub(crate) fn merge_tool_call(known: Option<Value>, update: &Value) -> Value {
    let mut merged = known.unwrap_or_else(|| json!({}));
    let Some(fields) = update.as_object() else {
        return merged;
    };
    let Some(target) = merged.as_object_mut() else {
        return update.clone();
    };
    for (key, value) in fields {
        if key == "sessionUpdate" || (value.is_null() && target.contains_key(key)) {
            continue;
        }
        target.insert(key.clone(), value.clone());
    }
    merged
}
