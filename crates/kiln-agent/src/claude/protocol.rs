use super::Turn;
use crate::{project, visualization, AgentEvent, ApprovalId, ApprovalRequest, Choice, Question, Reply};
use kiln_core::policy::{capability_for_tool, Capability, Decision, PermissionMode, Place};
use kiln_core::{Attachment, AttachmentContent, ContextUsage};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Parse one stream-json line into zero or more events.
pub(super) fn parse_line(line: &str) -> Vec<AgentEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    let mut out = vec![];
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "api_retry" => out.push(AgentEvent::Reconnecting),
        Some("system") if v["subtype"] == "init" => {
            if let Some(id) = v["session_id"].as_str() {
                out.push(AgentEvent::Session(id.to_string()));
            }
            if let Some(model) = v["model"].as_str() {
                out.push(AgentEvent::Model(model.to_string()));
            }
            let mode = match v["permissionMode"].as_str() {
                Some("default" | "manual") => Some(PermissionMode::Manual),
                Some("auto") => Some(PermissionMode::Auto),
                Some("bypassPermissions") => Some(PermissionMode::FullAccess),
                _ => None,
            };
            if let Some(mode) = mode {
                out.push(AgentEvent::PermissionMode(mode));
            }
        }
        Some("system") if v["subtype"] == "status" && v["status"] == "compacting" => {
            out.push(AgentEvent::Compacting);
        }
        Some("system") if v["subtype"] == "compact_boundary" => {
            let meta = &v["compact_metadata"];
            out.push(AgentEvent::Compacted {
                auto: meta["trigger"] == "auto",
                before: meta["pre_tokens"].as_u64(),
                after: meta["post_tokens"].as_u64(),
            });
        }
        // Partial text of the main agent's message; a subagent's would interleave.
        Some("stream_event") if v["parent_tool_use_id"].is_null() => {
            let event = &v["event"];
            if event["type"] == "content_block_delta" && event["delta"]["type"] == "text_delta" {
                if let Some(t) = event["delta"]["text"].as_str() {
                    out.push(AgentEvent::TextDelta(t.to_string()));
                }
            }
        }
        // `/goal` answers as a local command; what it did is the goal, not a reply.
        Some("assistant") if v["local_command_run"]["command"] == "goal" => {
            match v["local_command_run"]["args"].as_str().map(str::trim) {
                Some("clear") => out.push(AgentEvent::Goal(None)),
                Some(text) if !text.is_empty() => {
                    out.push(AgentEvent::Goal(Some(kiln_core::goal::Goal::new(text.to_string()))));
                }
                _ => {}
            }
        }
        Some("assistant") => {
            for block in v["message"]["content"].as_array().into_iter().flatten() {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = block["text"].as_str() {
                            out.push(AgentEvent::Text(t.to_string()));
                        }
                    }
                    Some("image") => {
                        let source = &block["source"];
                        let image = match (source["media_type"].as_str(), source["data"].as_str()) {
                            (Some(mime), Some(data)) if source["type"] == "base64" => {
                                crate::reply_image(mime, data)
                            }
                            _ => AgentEvent::Notice("This reply contains an unsupported image.".into()),
                        };
                        out.push(image);
                    }
                    Some("tool_use") => {
                        if let Some(n) = block["name"].as_str().filter(|n| *n != visualization::CLAUDE_TOOL) {
                            let input = &block["input"];
                            out.push(AgentEvent::Tool {
                                name: n.to_string(),
                                input: describe_input(input),
                                command_bytes: input.get("command").and_then(Value::as_str).map(str::len),
                                id: block["id"].as_str().map(str::to_owned),
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    out
}

/// Why the goal's check found it unmet, from the hook feedback Claude gets back.
pub(super) fn hook_feedback(text: &str) -> Option<String> {
    let (_goal, reason) = text.strip_prefix("Stop hook feedback:\n[")?.split_once("]: ")?;
    Some(reason.trim().to_owned()).filter(|reason| !reason.is_empty())
}

/// Longest argument value shown, in characters. Commands are never cut.
const MAX_ARG_CHARS: usize = 2000;

/// A tool call's arguments as text: the shell command first and in full, then
/// one `name: value` line per remaining argument.
pub(super) fn describe_input(input: &Value) -> String {
    let Some(args) = input.as_object() else {
        return String::new();
    };
    let command = args.get("command").and_then(Value::as_str);
    let mut lines: Vec<String> = command.map(|c| format!("$ {c}")).into_iter().collect();
    // The argument that says what is being touched goes first.
    let main = ["file_path", "path", "pattern", "url", "query"];
    let rank = |key: &str| main.iter().position(|m| *m == key).unwrap_or(main.len());
    let mut rest: Vec<_> = args
        .iter()
        .filter(|(key, _)| command.is_none() || *key != "command")
        .collect();
    rest.sort_by_key(|(key, _)| rank(key));
    for (key, value) in rest {
        let value = match value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let cut = value.char_indices().nth(MAX_ARG_CHARS);
        lines.push(match cut {
            Some((at, _)) => {
                let more = value[at..].chars().count();
                format!("{key}: {}… ({more} more characters)", &value[..at])
            }
            None => format!("{key}: {value}"),
        });
    }
    lines.join("\n")
}

/// The file or folder a file tool call reaches; `None` for other tools and
/// when it cannot be told.
fn target(tool: &str, input: &Value) -> Option<PathBuf> {
    let arg = |name: &str| input[name].as_str().map(PathBuf::from);
    match tool {
        "Read" | "Write" | "Edit" | "MultiEdit" => arg("file_path"),
        "NotebookEdit" => arg("notebook_path"),
        "Grep" => Some(arg("path").unwrap_or_else(|| ".".into())),
        // A glob pattern can leave the search folder by itself.
        "Glob" => {
            let pattern = input["pattern"].as_str()?;
            if ["..", "{/", ",/"].iter().any(|p| pattern.contains(p)) {
                return None;
            }
            let fixed: PathBuf = Path::new(pattern)
                .components()
                .take_while(|c| !c.as_os_str().to_string_lossy().contains(['*', '?', '[', '{']))
                .collect();
            Some(arg("path").unwrap_or_else(|| ".".into()).join(fixed))
        }
        _ => None,
    }
}

/// Asks how full the context is. Claude answers from the last response's
/// usage, without calling the API.
pub(super) const CONTEXT_REQUEST: &str = "kiln-context";

pub(super) fn context_request() -> Value {
    json!({ "type": "control_request", "request_id": CONTEXT_REQUEST,
        "request": { "subtype": "get_context_usage", "detail": "summary" } })
}

/// The answer to `context_request`, or `None` when Claude could not tell.
pub(super) fn context_usage(response: &Value) -> Option<ContextUsage> {
    let usage = &response["response"];
    let window = usage["maxTokens"].as_u64().filter(|w| *w > 0);
    let api = &usage["apiUsage"];
    // The rest are deferred tools, which are not loaded, and room left over.
    let parts = usage["categories"].as_array().into_iter().flatten()
        .filter_map(|part| Some((part["name"].as_str()?, part["tokens"].as_u64()?)))
        .filter(|(name, tokens)| *tokens > 0
            && !name.contains("(deferred)") && !matches!(*name, "Autocompact buffer" | "Free space"))
        .map(|(name, tokens)| (name.to_owned(), tokens))
        .collect();
    Some(ContextUsage {
        used: usage["totalTokens"].as_u64()?,
        window,
        compact_at: usage["autoCompactThreshold"].as_u64().filter(|_| usage["isAutoCompactEnabled"] != false),
        cached: api["cache_read_input_tokens"].as_u64(),
        output: api["output_tokens"].as_u64(),
        parts,
    })
}

pub(super) fn user_message(text: &str, attachments: &[Attachment]) -> Value {
    let text = crate::prompt_text(text, attachments);
    let files = attachments.iter().filter_map(|attachment| match &attachment.content {
        AttachmentContent::Image { mime, base64 } => Some(json!({
            "type": "image", "source": { "type": "base64", "media_type": mime, "data": base64.as_ref() }
        })),
        AttachmentContent::Document { mime, base64 } => Some(json!({
            "type": "document", "title": attachment.name,
            "source": { "type": "base64", "media_type": mime, "data": base64.as_ref() }
        })),
        AttachmentContent::Text(_) | AttachmentContent::Visualization { .. } => None,
    }).collect::<Vec<_>>();
    let content = if files.is_empty() {
        json!(text)
    } else {
        let mut blocks = vec![];
        if !text.is_empty() {
            blocks.push(json!({ "type": "text", "text": text }));
        }
        blocks.extend(files);
        json!(blocks)
    };
    json!({ "type": "user", "message": { "role": "user", "content": content } })
}

/// The tool Claude asks the user questions with.
pub(super) const ASK_TOOL: &str = "AskUserQuestion";

/// Claude's questions as shown to the user; `None` when there are none.
pub(super) fn questions(id: &Value, request: &Value) -> Option<ApprovalRequest> {
    let input = &request["input"];
    let questions: Vec<Question> = input["questions"].as_array()?.iter().filter_map(|question| {
        let text = question["question"].as_str()?;
        Some(Question {
            header: question["header"].as_str().unwrap_or_default().to_owned(),
            text: text.to_owned(),
            options: question["options"].as_array().into_iter().flatten().filter_map(|option| Some(Choice {
                label: option["label"].as_str()?.to_owned(),
                description: option["description"].as_str().unwrap_or_default().to_owned(),
            })).collect(),
            multiple: question["multiSelect"] == true,
            // Claude always takes an answer of the user's own.
            custom: true,
            secret: false,
            key: text.to_owned(),
        })
    }).collect();
    (!questions.is_empty()).then(|| ApprovalRequest {
        id: ApprovalId(id.clone()),
        tool: ASK_TOOL.into(),
        summary: questions.iter().map(|question| question.text.as_str()).collect::<Vec<_>>().join("\n"),
        questions,
        needs: Vec::new(),
        reply: Reply::Input(input.clone()),
    })
}

/// The input Claude runs its question tool with: what it asked, and the
/// answers to each question, several joined by commas.
pub(super) fn answered_input(request: &ApprovalRequest, input: &Value, answers: &[Vec<String>]) -> Value {
    let mut input = input.clone();
    input["answers"] = request.questions.iter().zip(answers)
        .map(|(question, answer)| (question.key.clone(), Value::from(answer.join(", "))))
        .collect::<serde_json::Map<_, _>>()
        .into();
    input
}

/// A permission request as shown to the user, and what the policy says about it.
pub(super) fn approval(id: &Value, request: &Value, turn: &Turn) -> (ApprovalRequest, Decision, &'static str) {
    let tool = request["tool_name"].as_str().unwrap_or("Tool");
    let input = &request["input"];
    let place = target(tool, input).map_or(Place::Outside, |path| {
        let resolved = project::inside(&turn.dir, &path);
        Place::of(resolved.as_deref(), path.strip_prefix(&turn.dir).unwrap_or(&path))
    });
    let capability = capability_for_tool(tool, place);
    let why = match capability {
        Capability::OutsideFiles => "Blocked outside the project",
        _ => "Blocked by policy",
    };
    let request = ApprovalRequest {
        id: ApprovalId(id.clone()),
        tool: tool.to_string(),
        summary: describe_input(input),
        questions: Vec::new(),
        needs: vec![capability],
        reply: Reply::Input(input.clone()),
    };
    (request, turn.policy.decide(capability), why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_payload_keeps_text_and_image_bytes() {
        let attachments = [
            Attachment { name: "notes.txt".into(), content: AttachmentContent::Text("sample".into()) },
            Attachment {
                name: "screenshot.png".into(),
                content: AttachmentContent::Image { mime: "image/png".into(), base64: "AA==".into() },
            },
            Attachment {
                name: "paper.pdf".into(),
                content: AttachmentContent::Document { mime: "application/pdf".into(), base64: "JVBERg==".into() },
            },
        ];
        let message = user_message("Look at these", &attachments);
        let blocks = message["message"]["content"].as_array().unwrap();
        assert!(blocks[0]["text"].as_str().unwrap().contains("notes.txt"));
        assert!(blocks[0]["text"].as_str().unwrap().ends_with("sample"));
        assert_eq!(blocks[1], json!({
            "type": "image",
            "source": { "type": "base64", "media_type": "image/png", "data": "AA==" }
        }));
        assert_eq!(blocks[2], json!({
            "type": "document", "title": "paper.pdf",
            "source": { "type": "base64", "media_type": "application/pdf", "data": "JVBERg==" }
        }));
        let reply = parse_line(&json!({"type": "assistant", "message": {"content": [blocks[1]]}}).to_string());
        assert!(matches!(reply.as_slice(), [AgentEvent::Image(_)]));
    }

    #[test]
    fn questions_carry_their_options_and_answers_join_with_commas() {
        let request = json!({ "tool_name": ASK_TOOL, "input": { "questions": [
            { "question": "Which color?", "header": "Color", "multiSelect": false,
              "options": [{ "label": "Blue", "description": "Calm" }, { "label": "Green", "description": "Fresh" }] },
            { "question": "Which toppings?", "header": "Toppings", "multiSelect": true,
              "options": [{ "label": "Olives", "description": "" }] },
        ]}});
        let asked = questions(&json!("r1"), &request).unwrap();
        assert_eq!(asked.questions.len(), 2);
        assert_eq!(asked.questions[0].options[1], Choice { label: "Green".into(), description: "Fresh".into() });
        assert!(!asked.questions[0].multiple && asked.questions[1].multiple && asked.questions[1].custom);

        let answers = [vec!["Teal".into()], vec!["Olives".into(), "Basil".into()]];
        let input = answered_input(&asked, &request["input"], &answers);
        assert_eq!(input["answers"], json!({ "Which color?": "Teal", "Which toppings?": "Olives, Basil" }));
        assert_eq!(input["questions"], request["input"]["questions"]);
        assert!(questions(&json!("r2"), &json!({ "input": { "questions": [] } })).is_none());
    }

    #[test]
    fn parses_init_text_and_tool() {
        assert_eq!(
            parse_line(r#"{"type":"system","subtype":"init","session_id":"abc","model":"m-1","permissionMode":"default"}"#),
            vec![
                AgentEvent::Session("abc".into()),
                AgentEvent::Model("m-1".into()),
                AgentEvent::PermissionMode(PermissionMode::Manual),
            ]
        );
        assert_eq!(
            parse_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hi"},{"type":"tool_use","name":"Bash","input":{"command":"ls -la","description":"List files"}}]}}"#),
            vec![
                AgentEvent::Text("hi".into()),
                AgentEvent::Tool {
                    name: "Bash".into(),
                    input: "$ ls -la\ndescription: List files".into(),
                    command_bytes: Some(6),
                    id: None,
                }
            ]
        );
    }

    #[test]
    fn streams_only_the_main_agents_text() {
        let delta = |parent: &str, kind: &str| {
            parse_line(&format!(
                r#"{{"type":"stream_event","parent_tool_use_id":{parent},"event":{{"type":"content_block_delta","index":0,"delta":{{"type":"{kind}","text":"he","partial_json":"{{"}}}}}}"#
            ))
        };
        assert_eq!(delta("null", "text_delta"), vec![AgentEvent::TextDelta("he".into())]);
        assert!(delta(r#""toolu_1""#, "text_delta").is_empty());
        assert!(delta("null", "input_json_delta").is_empty());
    }

    #[test]
    fn glob_targets_include_where_the_pattern_leads() {
        let glob = |v: serde_json::Value| target("Glob", &v);
        let at = |pattern: &str| glob(serde_json::json!({ "pattern": pattern, "path": "/p" }));
        assert_eq!(at("src/**/*.rs"), Some("/p/src".into()));
        assert_eq!(at("/etc/*.conf"), Some("/etc".into()));
        assert_eq!(at("../*"), None);
        assert_eq!(at("{/etc,src}/*"), None);
    }

    #[test]
    fn tool_input_keeps_commands_whole_and_caps_other_values() {
        let long = "é".repeat(MAX_ARG_CHARS + 5);
        let command = serde_json::json!({ "command": long });
        assert_eq!(describe_input(&command), format!("$ {long}"));

        let write = serde_json::json!({ "content": long, "file_path": "/p/a" });
        let shown = describe_input(&write);
        assert!(shown.starts_with("file_path: /p/a\ncontent: é"));
        assert!(shown.ends_with("… (5 more characters)"));
    }

    #[test]
    fn reports_compaction_and_context_usage() {
        assert_eq!(parse_line(r#"{"type":"system","subtype":"status","status":"compacting"}"#), vec![AgentEvent::Compacting]);
        assert!(parse_line(r#"{"type":"system","subtype":"status","status":null}"#).is_empty());
        assert_eq!(
            parse_line(r#"{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":171000}}"#),
            vec![AgentEvent::Compacted { auto: true, before: Some(171_000), after: None }]
        );
        let answer = json!({ "subtype": "success", "request_id": CONTEXT_REQUEST, "response": {
            "totalTokens": 19_866, "maxTokens": 1_000_000, "autoCompactThreshold": 967_000, "isAutoCompactEnabled": true,
            "apiUsage": { "input_tokens": 2, "output_tokens": 4, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 19_864 },
            "categories": [
                { "name": "System prompt", "tokens": 2_814 },
                { "name": "System tools (deferred)", "tokens": 12_604 },
                { "name": "Messages", "tokens": 4_044 },
                { "name": "Autocompact buffer", "tokens": 33_000 },
                { "name": "Free space", "tokens": 947_134 },
            ],
        }});
        assert_eq!(context_usage(&answer), Some(ContextUsage {
            used: 19_866, window: Some(1_000_000), compact_at: Some(967_000), cached: Some(19_864), output: Some(4),
            parts: vec![("System prompt".into(), 2_814), ("Messages".into(), 4_044)],
        }));
        let off = json!({ "response": { "totalTokens": 5, "maxTokens": 200_000, "autoCompactThreshold": 167_000, "isAutoCompactEnabled": false }});
        assert_eq!(context_usage(&off).unwrap().compact_at, None);
        assert_eq!(context_usage(&json!({ "subtype": "error", "error": "unsupported" })), None);
    }

    #[test]
    fn reads_goal_commands_as_goal_changes() {
        let line = |args: &str| json!({
            "type": "assistant",
            "message": { "content": [{ "type": "text", "text": "Goal set: x" }] },
            "local_command_run": { "command": "goal", "args": args },
        }).to_string();
        assert_eq!(
            parse_line(&line("ship the release")),
            vec![AgentEvent::Goal(Some(kiln_core::goal::Goal::new("ship the release".into())))]
        );
        assert_eq!(parse_line(&line("clear")), vec![AgentEvent::Goal(None)]);
        assert!(parse_line(&line("")).is_empty());
    }

    #[test]
    fn reads_the_reason_from_hook_feedback() {
        assert_eq!(
            hook_feedback("Stop hook feedback:\n[list fruits]: Only one fruit so far.").as_deref(),
            Some("Only one fruit so far.")
        );
        assert_eq!(hook_feedback("hello"), None);
    }

    #[test]
    fn ignores_noise() {
        assert!(parse_line("not json").is_empty());
        assert!(parse_line(r#"{"type":"rate_limit_event"}"#).is_empty());
    }
}
