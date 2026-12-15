//! The models Claude Code and Codex report, read without starting a turn.

use crate::usage::{ask, claude_command, codex_command};
use kiln_core::ModelChoice;
use serde_json::{json, Value};

const CLAUDE_REQUEST: &str = "kiln-models";
const CODEX_REQUEST: u64 = 2;
/// A catalog this long is not a model list.
const MAX_PAGES: usize = 5;

/// Claude Code's models, in the order it lists them.
pub fn claude() -> Result<Vec<ModelChoice>, String> {
    let answer = ask(
        claude_command(),
        &[json!({ "type": "control_request", "request_id": CLAUDE_REQUEST, "request": { "subtype": "initialize" } })],
        |m| m["type"] == "control_response" && m["response"]["request_id"] == CLAUDE_REQUEST,
    )
    .map_err(|e| format!("Could not read Claude Code's models ({e})."))?;
    claude_choices(&answer)
}

fn claude_choices(answer: &Value) -> Result<Vec<ModelChoice>, String> {
    let models = answer["response"]["response"]["models"].as_array();
    let mut choices: Vec<ModelChoice> = Vec::new();
    for model in models.into_iter().flatten() {
        // `default` repeats whichever model it resolves to.
        if model["value"] == "default" {
            continue;
        }
        let Some(id) = model["resolvedModel"].as_str().or(model["value"].as_str()) else { continue };
        if choices.iter().any(|choice| choice.id == id) {
            continue;
        }
        // The description opens with the model's full name: `Opus 5.5 · For complex work`.
        let name = model["description"].as_str().and_then(|text| text.split(" · ").next())
            .filter(|name| !name.is_empty() && name.len() < 40)
            .or(model["displayName"].as_str()).unwrap_or(id);
        choices.push(ModelChoice { id: id.to_owned(), name: name.to_owned() });
    }
    if choices.is_empty() {
        return Err("Claude Code did not report any models.".into());
    }
    Ok(choices)
}

/// Codex's visible models, in the order it lists them.
pub fn codex() -> Result<Vec<ModelChoice>, String> {
    let mut choices = Vec::new();
    let mut cursor = Value::Null;
    for _ in 0..MAX_PAGES {
        let answer = ask(
            codex_command(),
            &[
                json!({ "id": 1, "method": "initialize",
                    "params": { "clientInfo": { "name": "kiln", "version": env!("CARGO_PKG_VERSION") } } }),
                json!({ "method": "initialized" }),
                json!({ "id": CODEX_REQUEST, "method": "model/list", "params": { "includeHidden": false, "cursor": cursor } }),
            ],
            |m| m["id"] == CODEX_REQUEST,
        )
        .map_err(|e| format!("Could not read Codex's models ({e})."))?;
        if let Some(error) = answer["error"]["message"].as_str() {
            return Err(format!("Codex could not list its models: {error}."));
        }
        choices.extend(codex_page(&answer["result"]));
        cursor = answer["result"]["nextCursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    if choices.is_empty() {
        return Err("Codex did not report any models.".into());
    }
    Ok(choices)
}

fn codex_page(result: &Value) -> Vec<ModelChoice> {
    result["data"].as_array().into_iter().flatten()
        .filter(|model| model["hidden"] != true)
        .filter_map(|model| {
            let id = model["model"].as_str().or(model["id"].as_str())?;
            Some(ModelChoice { id: id.to_owned(), name: model["displayName"].as_str().unwrap_or(id).to_owned() })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_models_keep_the_cli_order_and_skip_the_default_alias() {
        let answer = json!({ "response": { "response": { "models": [
            { "value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default", "description": "Opus 5.5 · Everyday" },
            { "value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus", "description": "Opus 5.5 · Everyday" },
            { "value": "fable", "resolvedModel": "claude-fable-5-2", "displayName": "Fable", "description": "Fable 5.2 · Toughest" },
        ] } } });
        let names: Vec<_> = claude_choices(&answer).unwrap().into_iter().map(|c| (c.id, c.name)).collect();
        assert_eq!(names, [("claude-opus-5-5".into(), "Opus 5.5".into()), ("claude-fable-5-2".into(), "Fable 5.2".into())]);
        assert!(claude_choices(&json!({})).is_err());
    }

    #[test]
    fn codex_models_keep_the_cli_order_and_skip_hidden_ones() {
        let page = json!({ "data": [
            { "model": "gpt-a", "displayName": "GPT-A", "hidden": false },
            { "model": "gpt-b", "displayName": "GPT-B", "hidden": true },
            { "id": "gpt-c" },
        ] });
        let ids: Vec<_> = codex_page(&page).into_iter().map(|c| c.name).collect();
        assert_eq!(ids, ["GPT-A", "gpt-c"]);
    }
}

/// Needs the signed-in CLIs: `cargo test -p kiln-agent models::live -- --ignored --nocapture`.
#[cfg(test)]
mod live {
    #[test]
    #[ignore]
    fn lists_the_installed_clis_models() {
        println!("{:?}", super::claude());
        println!("{:?}", super::codex());
    }
}
