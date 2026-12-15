//! OpenCode's Agent Client Protocol messages, and what they mean for Kiln.

use super::{Turn, PROMPT, SESSION};
use crate::acp::{approval_request, permission_call, prompt_content};
use crate::{visualization, ApprovalRequest};
use kiln_core::policy::Decision;
use kiln_core::{Attachment, ModelChoice};
use serde_json::{json, Value};

/// Request id of setting the model.
pub(super) const MODEL: u64 = 4;
/// Request id of setting the reasoning level.
pub(super) const EFFORT: u64 = 5;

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

/// The models a session's config options advertise.
pub(super) fn model_choices(options: &[Value]) -> Vec<ModelChoice> {
    let mut choices = crate::acp::config_choices(options, "model");
    if !choices.is_empty() {
        choices.insert(0, ModelChoice {
            id: kiln_core::OPENCODE_DEFAULT_MODEL.to_owned(),
            name: "OpenCode default".into(),
        });
    }
    choices
}

/// A permission request as the user should see it, and what Kiln decides.
pub(super) fn permission(
    message: &Value,
    tools: &std::collections::HashMap<String, Value>,
    turn: &Turn,
) -> Option<(ApprovalRequest, Decision)> {
    let call = permission_call(&message["params"]["toolCall"], tools)?;
    let request = approval_request(&message["id"], &call, &turn.dir);
    let needs = &request.needs;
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
    Some((request, decision))
}

pub(super) fn is_visualization(call: &Value) -> bool {
    ["name", "title"].iter().any(|field| {
        call[*field].as_str().is_some_and(|text| text.contains(visualization::TOOL) || text.contains("publish visualization"))
    })
}
