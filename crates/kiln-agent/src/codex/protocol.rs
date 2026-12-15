use super::Turn;
use crate::{project, visualization, AgentEvent, ApprovalId, ApprovalRequest, Choice, Question, Reply};
use kiln_core::policy::{Capability, Decision, PermissionMode, Place};
use kiln_core::{Attachment, AttachmentContent, ContextUsage};
use serde_json::{json, Value};
use std::{collections::HashMap, io, path::Path};

pub(super) fn turn_input(text: &str, attachments: &[Attachment]) -> Vec<Value> {
    let text = crate::prompt_text(text, attachments);
    let mut input = vec![];
    if !text.is_empty() {
        input.push(json!({ "type": "text", "text": text, "text_elements": [] }));
    }
    input.extend(attachments.iter().filter_map(|attachment| match &attachment.content {
        AttachmentContent::Image { mime, base64 } => Some(json!({
            "type": "image", "url": format!("data:{mime};base64,{base64}")
        })),
        // Codex takes no PDF input, so Kiln saves PDFs where Codex can read them.
        AttachmentContent::Text(_) | AttachmentContent::Document { .. } | AttachmentContent::Visualization { .. } => None,
    }));
    input
}

/// The skills `text` mentions as `$name`, the way Codex's own composer writes them.
pub(super) fn skill_mentions(text: &str) -> Vec<&str> {
    let skill_char = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.');
    text.split_whitespace()
        .filter_map(|word| word.strip_prefix('$'))
        .map(|word| word[..word.find(|c| !skill_char(c)).unwrap_or(word.len())].trim_end_matches(['.', ':']))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The `skills/list` entries of the skills `mentioned`, as turn input.
pub(super) fn skill_input(list: &Value, mentioned: &[&str]) -> Vec<Value> {
    let mut input: Vec<Value> = Vec::new();
    let skills = list["data"].as_array().into_iter().flatten()
        .flat_map(|entry| entry["skills"].as_array().into_iter().flatten());
    for skill in skills.filter(|skill| skill["enabled"] != false) {
        let (Some(name), Some(path)) = (skill["name"].as_str(), skill["path"].as_str()) else { continue };
        if mentioned.contains(&name) && !input.iter().any(|known| known["name"] == name) {
            input.push(json!({ "type": "skill", "name": name, "path": path }));
        }
    }
    input
}

pub(super) fn response(request: &ApprovalRequest, allow: bool) -> Value {
    let result = match &request.reply {
        Reply::Permissions(permissions) => json!({
            "permissions": if allow { permissions.clone() } else { json!({}) },
            "scope": "turn",
        }),
        _ => json!({ "decision": if allow { "accept" } else { "decline" } }),
    };
    json!({ "id": request.id.0, "result": result })
}

/// The request Codex asks the user questions with.
pub(super) const ASK_METHOD: &str = "item/tool/requestUserInput";

/// Codex's questions as shown to the user; `None` when there are none.
pub(super) fn questions(id: &Value, params: &Value) -> Option<ApprovalRequest> {
    let questions: Vec<Question> = params["questions"].as_array()?.iter().filter_map(|question| Some(Question {
        header: question["header"].as_str().unwrap_or_default().to_owned(),
        text: question["question"].as_str()?.to_owned(),
        options: question["options"].as_array().into_iter().flatten().filter_map(|option| Some(Choice {
            label: option["label"].as_str()?.to_owned(),
            description: option["description"].as_str().unwrap_or_default().to_owned(),
        })).collect(),
        multiple: false,
        // A question without options can only be answered in words.
        custom: question["isOther"] == true || question["options"].as_array().is_none_or(Vec::is_empty),
        secret: question["isSecret"] == true,
        key: question["id"].as_str()?.to_owned(),
    })).collect();
    (!questions.is_empty()).then(|| ApprovalRequest {
        id: ApprovalId(id.clone()),
        tool: "Question".into(),
        summary: questions.iter().map(|question| question.text.as_str()).collect::<Vec<_>>().join("\n"),
        questions,
        needs: Vec::new(),
        reply: Reply::Answers,
    })
}

/// The answers to `request`; dismissed questions go back unanswered.
pub(super) fn answers_response(request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> Value {
    let answers: serde_json::Map<_, _> = request.questions.iter().zip(answers.unwrap_or_default())
        .map(|(question, answer)| (question.key.clone(), json!({ "answers": answer })))
        .collect();
    json!({ "id": request.id.0, "result": { "answers": answers } })
}

pub(super) fn thread_request(turn: &Turn) -> Value {
    let (approval, reviewer, sandbox) = match turn.permission_mode {
        PermissionMode::Manual => {
            let sandbox = if turn.policy.project_files == Decision::Allow {
                "workspace-write"
            } else {
                "read-only"
            };
            ("untrusted", "user", sandbox)
        }
        PermissionMode::Auto => ("on-request", "auto_review", "workspace-write"),
        PermissionMode::FullAccess => ("never", "user", "danger-full-access"),
    };
    let mut params = json!({
        "cwd": turn.dir,
        "model": turn.model,
        "approvalPolicy": approval,
        "approvalsReviewer": reviewer,
        "sandbox": sandbox,
    });
    if turn.permission_mode == PermissionMode::Manual {
        let web = if turn.policy.network == Decision::Allow {
            "live"
        } else {
            "disabled"
        };
        params["config"] = json!({ "web_search": web });
    }
    let method = if let Some(id) = &turn.resume {
        params["threadId"] = json!(id);
        params["excludeTurns"] = json!(true);
        if turn.fork { "thread/fork" } else { "thread/resume" }
    } else {
        "thread/start"
    };
    json!({ "id": 2, "method": method, "params": params })
}

pub(super) fn turn_result(turn: &Value) -> io::Result<()> {
    match turn["status"].as_str() {
        Some("completed") => Ok(()),
        Some("interrupted") => Err(io::Error::other("Codex interrupted the turn")),
        _ => {
            let error = &turn["error"];
            let message = error["message"].as_str().unwrap_or("Codex turn failed");
            let message = if error["codexErrorInfo"] == "usageLimitExceeded" {
                format!("Subscription usage limit reached. {message}")
            } else {
                message.to_owned()
            };
            Err(io::Error::other(message))
        }
    }
}

/// The request that makes Codex apply a goal command to the thread. Showing
/// the goal needs none: Kiln already holds it.
pub(super) fn goal_request(id: u64, thread: &str, command: &kiln_core::goal::Command) -> Option<Value> {
    use kiln_core::goal::Command;
    let set = |params: Value| json!({ "id": id, "method": "thread/goal/set", "params": params });
    Some(match command {
        Command::Set(text) => set(json!({
            "threadId": thread, "objective": text, "status": "active", "origin": "user",
        })),
        Command::Pause => set(json!({ "threadId": thread, "status": "paused", "origin": "user" })),
        Command::Resume => set(json!({ "threadId": thread, "status": "active", "origin": "user" })),
        Command::Clear => json!({ "id": id, "method": "thread/goal/clear", "params": { "threadId": thread } }),
        Command::Show => return None,
    })
}

/// The thread's goal as Codex reports it. A goal that is blocked or out of
/// budget is paused as far as the user can tell: it waits for them.
pub(super) fn goal_event(method: &str, params: &Value) -> Option<AgentEvent> {
    match method {
        "thread/goal/cleared" => Some(AgentEvent::Goal(None)),
        "thread/goal/updated" => Some(AgentEvent::Goal(Some(goal(&params["goal"])?))),
        _ => None,
    }
}

/// A goal in Codex's own terms.
pub(super) fn goal(value: &Value) -> Option<kiln_core::goal::Goal> {
    use kiln_core::goal::{Goal, GoalState};
    let state = match value["status"].as_str()? {
        "active" => GoalState::Active,
        "complete" => GoalState::Achieved,
        _ => GoalState::Paused,
    };
    Some(Goal { state, ..Goal::new(value["objective"].as_str()?.to_string()) })
}

pub(super) fn notification(method: &str, params: &Value) -> Option<AgentEvent> {
    let item = &params["item"];
    let kind = item["type"].as_str();
    let (name, input) = match (method, kind) {
        ("error", _) if params["willRetry"] == true => return Some(AgentEvent::Reconnecting),
        ("thread/tokenUsage/updated", _) => {
            let usage = &params["tokenUsage"];
            let last = &usage["last"];
            let window = usage["modelContextWindow"].as_u64().filter(|w| *w > 0);
            return Some(AgentEvent::Context(ContextUsage {
                used: last["totalTokens"].as_u64()?,
                window,
                // Codex compacts at nine tenths of the model's window unless
                // configured otherwise; it does not report the limit.
                compact_at: window.map(|w| w / 10 * 9),
                cached: last["cachedInputTokens"].as_u64(),
                output: last["outputTokens"].as_u64(),
                parts: vec![],
            }));
        }
        ("item/started", Some("contextCompaction")) => return Some(AgentEvent::Compacting),
        // The driver marks the compactions Kiln asked for.
        ("item/completed", Some("contextCompaction")) => {
            return Some(AgentEvent::Compacted { auto: true, before: None, after: None });
        }
        ("item/agentMessage/delta", _) => {
            return Some(AgentEvent::TextDelta(params["delta"].as_str()?.to_string()));
        }
        ("item/completed", Some("agentMessage")) => {
            return Some(AgentEvent::Text(item["text"].as_str()?.to_string()));
        }
        ("item/completed", Some("imageGeneration")) => {
            if let Some(data) = item["result"].as_str().filter(|s| !s.is_empty()) {
                // Older versions send the bytes inline.
                let (mime, data) = data.strip_prefix("data:")
                    .and_then(|url| url.split_once(";base64,"))
                    .unwrap_or(("image/png", data));
                return Some(crate::reply_image(mime, data));
            }
            return Some(match item["savedPath"].as_str() {
                Some(path) => AgentEvent::ImageFile(path.into()),
                None => AgentEvent::Notice("The generated image is unavailable.".into()),
            });
        }
        ("item/started", Some("commandExecution")) => {
            let command = item["command"].as_str()?;
            return Some(AgentEvent::Tool {
                name: "Shell".into(),
                input: format!("$ {command}"),
                command_bytes: Some(command.len()),
                id: item["id"].as_str().map(str::to_owned),
            });
        }
        ("item/started", Some("fileChange")) => {
            ("File change", file_paths(&item["changes"]).join("\n"))
        }
        (_, Some("mcpToolCall"))
            if item["server"] == visualization::SERVER && item["tool"] == visualization::TOOL =>
        {
            return (method == "item/completed" && item["status"] == "completed"
                && item["result"]["content"][0]["text"] == visualization::ACCEPTED)
                .then(|| visualization::Visualization::parse(&item["arguments"]).ok())
                .flatten()
                .map(AgentEvent::Visualization);
        }
        ("item/completed", Some("commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall")) => {
            let failed = item["status"] == "failed" || item["exitCode"].as_i64().is_some_and(|code| code != 0);
            return failed.then(|| item["id"].as_str().map(|id| AgentEvent::ToolFailed(id.to_owned()))).flatten();
        }
        ("item/started", Some("mcpToolCall" | "dynamicToolCall")) => {
            (item["tool"].as_str()?, item["arguments"].to_string())
        }
        ("item/completed", Some("webSearch")) => {
            ("Web search", item["query"].as_str()?.to_string())
        }
        ("serverRequest/resolved", _) => {
            return Some(AgentEvent::ApprovalResolved(ApprovalId(
                params.get("requestId")?.clone(),
            )));
        }
        _ => return None,
    };
    Some(AgentEvent::Tool {
        name: name.to_string(),
        input,
        command_bytes: None,
        id: item["id"].as_str().map(str::to_owned),
    })
}

fn file_paths(changes: &Value) -> Vec<&str> {
    changes
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["path"].as_str())
        .collect()
}

fn file_capability(dir: &Path, path: &str) -> Capability {
    let path = Path::new(path);
    let resolved = project::inside(dir, path);
    match Place::of(resolved.as_deref(), path.strip_prefix(dir).unwrap_or(path)) {
        Place::Inside => Capability::ProjectFiles,
        Place::Control => Capability::Exec,
        Place::Outside => Capability::OutsideFiles,
    }
}

pub(super) fn approval(
    method: &str,
    id: &Value,
    params: &Value,
    items: &HashMap<String, Value>,
    turn: &Turn,
) -> Option<(ApprovalRequest, Decision)> {
    let mut needed = Vec::new();
    let mut permissions = None;
    let item = params["itemId"].as_str().and_then(|id| items.get(id));
    let (tool, mut summary) = match method {
        "item/commandExecution/requestApproval" => {
            if let Some(host) = params["networkApprovalContext"]["host"].as_str() {
                needed.push(Capability::Network);
                let protocol = params["networkApprovalContext"]["protocol"]
                    .as_str()
                    .unwrap_or("network");
                ("Network access", format!("{host} ({protocol})"))
            } else {
                needed.push(Capability::Exec);
                // Stdin approvals must show the new input, not the original command.
                let command = params["command"].as_str().or_else(|| {
                    if params["kind"] == "writeStdin" {
                        None
                    } else {
                        item?["command"].as_str()
                    }
                })?;
                let cwd = params["cwd"].as_str().or_else(|| item?["cwd"].as_str());
                let summary = if let Some(cwd) = cwd {
                    if file_capability(&turn.dir, cwd) == Capability::OutsideFiles {
                        needed.push(Capability::OutsideFiles);
                    }
                    format!("$ {command}\nWorking directory: {cwd}")
                } else {
                    format!("$ {command}")
                };
                ("Shell", summary)
            }
        }
        "item/fileChange/requestApproval" => {
            let changes = item?["changes"].as_array()?;
            let mut files = Vec::new();
            for change in changes {
                let path = change["path"].as_str()?;
                needed.push(file_capability(&turn.dir, path));
                let diff = change["diff"].as_str().unwrap_or_default();
                files.push(format!("{path}\n{diff}"));
                if let Some(destination) = change["kind"]["move_path"].as_str() {
                    needed.push(file_capability(&turn.dir, destination));
                    files.push(format!("Move to {destination}"));
                }
            }
            if let Some(root) = params["grantRoot"].as_str() {
                needed.push(file_capability(&turn.dir, root));
                files.push(format!("Requested write root: {root}"));
            }
            ("File change", files.join("\n"))
        }
        "item/permissions/requestApproval" => {
            let requested = Value::Object(
                params["permissions"]
                    .as_object()?
                    .iter()
                    .filter(|(key, value)| {
                        matches!(key.as_str(), "network" | "fileSystem") && !value.is_null()
                    })
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            permission_capabilities(&requested, &turn.dir, &mut needed)?;
            let summary = serde_json::to_string_pretty(&requested).ok()?;
            permissions = Some(requested);
            ("Additional permissions", summary)
        }
        _ => return None,
    };
    if let Some(extra) = params
        .get("additionalPermissions")
        .filter(|value| !value.is_null())
    {
        permission_capabilities(extra, &turn.dir, &mut needed)?;
        summary.push_str("\n\n");
        summary.push_str(&serde_json::to_string_pretty(extra).ok()?);
    }
    if let Some(reason) = params["reason"].as_str() {
        summary.push_str("\n\n");
        summary.push_str(reason);
    }
    let decision = if needed.is_empty()
        || needed
            .iter()
            .any(|&c| turn.policy.decide(c) == Decision::Deny)
    {
        Decision::Deny
    } else if needed
        .iter()
        .any(|&c| turn.policy.decide(c) == Decision::Ask)
    {
        Decision::Ask
    } else {
        Decision::Allow
    };
    let mut needs = Vec::new();
    for capability in needed {
        if !needs.contains(&capability) {
            needs.push(capability);
        }
    }
    let request = ApprovalRequest {
        id: ApprovalId(id.clone()),
        tool: tool.to_string(),
        summary,
        questions: Vec::new(),
        needs,
        reply: permissions.map_or(Reply::Decision, Reply::Permissions),
    };
    Some((request, decision))
}

fn permission_capabilities(
    permissions: &Value,
    dir: &Path,
    needed: &mut Vec<Capability>,
) -> Option<()> {
    if !permissions["network"].is_null() {
        needed.push(Capability::Network);
    }
    let files = &permissions["fileSystem"];
    for name in ["read", "write"] {
        for path in files[name].as_array().into_iter().flatten() {
            needed.push(file_capability(dir, path.as_str()?));
        }
    }
    for entry in files["entries"].as_array().into_iter().flatten() {
        let capability = match entry["path"]["type"].as_str() {
            Some("path") => file_capability(dir, entry["path"]["path"].as_str()?),
            _ => Capability::OutsideFiles,
        };
        needed.push(capability);
    }
    Some(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn mentioned_skills_join_the_turn_input() {
        let mentioned = skill_mentions("Use $review, then $docs:write. Costs $5 and a$b");
        assert_eq!(mentioned, ["review", "docs:write", "5"]);
        let list = json!({ "data": [{ "skills": [
            { "name": "review", "path": "/s/review/SKILL.md", "enabled": true },
            { "name": "docs:write", "path": "/s/docs/SKILL.md", "enabled": false },
            { "name": "other", "path": "/s/other/SKILL.md" },
        ]}]});
        assert_eq!(skill_input(&list, &mentioned), [json!({ "type": "skill", "name": "review", "path": "/s/review/SKILL.md" })]);
    }

    use super::*;
    use crate::codex::tests::turn;

    #[test]
    fn attachment_payload_keeps_text_and_image_bytes() {
        let attachments = [
            Attachment { name: "notes.txt".into(), content: AttachmentContent::Text("sample".into()) },
            Attachment {
                name: "screenshot.png".into(),
                content: AttachmentContent::Image { mime: "image/png".into(), base64: "AA==".into() },
            },
        ];
        let input = turn_input("Look at these", &attachments);
        assert!(input[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert!(input[0]["text"].as_str().unwrap().ends_with("sample"));
        assert_eq!(input[1], json!({"type": "image", "url": "data:image/png;base64,AA=="}));
        let inline = json!({"item": {"type": "imageGeneration", "result": "AA=="}});
        assert!(matches!(notification("item/completed", &inline), Some(AgentEvent::Image(_))));
        let saved = json!({"item": {"type": "imageGeneration", "savedPath": "/example.png"}});
        assert_eq!(notification("item/completed", &saved), Some(AgentEvent::ImageFile("/example.png".into())));
    }

    #[test]
    fn maps_replies_tools_errors_and_resolved_requests() {
        let reply = json!({ "item": { "type": "agentMessage", "text": "hello" } });
        assert_eq!(notification("item/started", &reply), None);
        assert_eq!(
            notification("item/completed", &reply),
            Some(AgentEvent::Text("hello".into()))
        );
        let shell = json!({ "item": { "type": "commandExecution", "command": "pwd" } });
        assert_eq!(
            notification("item/started", &shell),
            Some(AgentEvent::Tool {
                name: "Shell".into(),
                input: "$ pwd".into(),
                command_bytes: Some(3),
                id: None,
            })
        );
        assert_eq!(notification("item/completed", &shell), None);
        assert_eq!(
            notification("serverRequest/resolved", &json!({"requestId":"a"})),
            Some(AgentEvent::ApprovalResolved(ApprovalId(json!("a"))))
        );
        assert_eq!(
            notification("item/agentMessage/delta", &json!({"delta":"h"})),
            Some(AgentEvent::TextDelta("h".into()))
        );
        assert!(turn_result(&json!({ "status": "completed" })).is_ok());
        let error = json!({ "status": "failed", "error": { "message": "sign in" } });
        assert_eq!(turn_result(&error).unwrap_err().to_string(), "sign in");
    }

    #[test]
    fn reports_compaction_and_context_usage() {
        let compaction = json!({ "item": { "type": "contextCompaction", "id": "c" } });
        assert_eq!(notification("item/started", &compaction), Some(AgentEvent::Compacting));
        assert_eq!(notification("item/completed", &compaction), Some(AgentEvent::Compacted { auto: true, before: None, after: None }));
        let usage = json!({ "tokenUsage": {
            "total": { "totalTokens": 42_959 },
            "last": { "totalTokens": 21_507, "cachedInputTokens": 20_224, "outputTokens": 28 },
            "modelContextWindow": 258_400,
        }});
        assert_eq!(
            notification("thread/tokenUsage/updated", &usage),
            Some(AgentEvent::Context(ContextUsage {
                used: 21_507, window: Some(258_400), compact_at: Some(232_560),
                cached: Some(20_224), output: Some(28), parts: vec![],
            }))
        );
    }

    #[test]
    fn publishes_visualizations_after_the_tool_accepts_them() {
        let mut call = json!({ "item": {
            "type": "mcpToolCall", "server": visualization::SERVER, "tool": visualization::TOOL,
            "status": "completed", "arguments": { "html": "<p>Chart</p>" },
            "result": { "content": [{ "type": "text", "text": visualization::ACCEPTED }] }
        }});
        assert_eq!(notification("item/started", &call), None);
        assert_eq!(notification("item/completed", &call), Some(AgentEvent::Visualization(visualization::Visualization {
            title: "Visualization".into(), html: "<p>Chart</p>".into(),
        })));
        call["item"]["status"] = json!("failed");
        assert_eq!(notification("item/completed", &call), None);
    }

    #[test]
    fn applies_policy_and_returns_only_scoped_decisions() {
        let mut turn = turn();
        let id = json!("approval");
        let items = HashMap::new();
        let method = "item/commandExecution/requestApproval";
        let params = json!({ "command": "touch kiln-test", "cwd": turn.dir });
        let (request, decision) = approval(method, &id, &params, &items, &turn).unwrap();
        assert_eq!(decision, Decision::Ask);
        assert!(request.summary.contains("touch kiln-test"));
        assert_eq!(request.needs, vec![Capability::Exec]);
        assert_eq!(
            response(&request, true),
            json!({ "id": id, "result": { "decision": "accept" } })
        );
        assert_eq!(
            response(&request, false),
            json!({ "id": id, "result": { "decision": "decline" } })
        );

        let params =
            json!({ "networkApprovalContext": { "host": "example.com", "protocol": "https" } });
        turn.policy.network = Decision::Deny;
        assert_eq!(
            approval(method, &id, &params, &items, &turn).unwrap().1,
            Decision::Deny
        );
        turn.policy.network = Decision::Allow;
        let (request, decision) = approval(method, &id, &params, &items, &turn).unwrap();
        assert_eq!(decision, Decision::Allow);
        assert!(request.summary.contains("example.com"));

        let method = "item/permissions/requestApproval";
        let permissions = json!({ "network": { "enabled": true } });
        let params = json!({ "permissions": permissions });
        let (request, decision) = approval(method, &id, &params, &items, &turn).unwrap();
        assert_eq!(decision, Decision::Allow);
        assert_eq!(
            response(&request, true),
            json!({
                "id": id, "result": { "permissions": permissions, "scope": "turn" }
            })
        );
        assert_eq!(
            response(&request, false),
            json!({
                "id": id, "result": { "permissions": {}, "scope": "turn" }
            })
        );

        let params = json!({ "permissions": {
            "network": { "enabled": true },
            "fileSystem": { "write": [turn.dir.join("../outside")] },
        }});
        assert_eq!(
            approval(method, &id, &params, &items, &turn).unwrap().1,
            Decision::Deny
        );
    }

    #[test]
    fn file_approval_checks_every_target_including_moves() {
        let turn = turn();
        let mut items = HashMap::from([(
            "patch".into(),
            json!({ "changes": [{
                "path": "src/example.rs", "diff": "+fn sample() {}", "kind": { "type": "add" }
            }]}),
        )]);
        let params = json!({ "itemId": "patch" });
        let id = json!(3);
        let method = "item/fileChange/requestApproval";
        let (request, decision) = approval(method, &id, &params, &items, &turn).unwrap();
        assert_eq!(decision, Decision::Allow);
        assert!(request.summary.contains("+fn sample() {}"));
        items.get_mut("patch").unwrap()["changes"][0]["kind"] =
            json!({ "type": "update", "move_path": "../outside.rs" });
        assert_eq!(
            approval(method, &id, &params, &items, &turn).unwrap().1,
            Decision::Deny
        );
    }

    #[test]
    fn a_fork_starts_a_thread_from_a_copy_with_the_same_permissions() {
        let mut turn = turn();
        turn.resume = Some("session".into());
        turn.fork = true;
        let request = thread_request(&turn);
        assert_eq!(request["method"], "thread/fork");
        assert_eq!(request["params"]["threadId"], "session");
        assert_eq!(request["params"]["approvalPolicy"], "untrusted");
        assert_eq!(request["params"]["sandbox"], "workspace-write");
    }

    #[test]
    fn resume_reapplies_permissions_and_web_settings() {
        let mut turn = turn();
        assert_eq!(thread_request(&turn)["method"], "thread/start");
        turn.resume = Some("session".into());
        let request = thread_request(&turn);
        assert_eq!(request["method"], "thread/resume");
        assert_eq!(request["params"]["threadId"], "session");
        assert_eq!(request["params"]["approvalPolicy"], "untrusted");
        assert_eq!(request["params"]["config"]["web_search"], "disabled");
        turn.policy.network = Decision::Allow;
        assert_eq!(
            thread_request(&turn)["params"]["config"]["web_search"],
            "live"
        );
        turn.permission_mode = PermissionMode::Auto;
        assert_eq!(
            thread_request(&turn)["params"]["approvalsReviewer"],
            "auto_review"
        );
        turn.permission_mode = PermissionMode::FullAccess;
        assert_eq!(
            thread_request(&turn)["params"]["sandbox"],
            "danger-full-access"
        );
    }
}
