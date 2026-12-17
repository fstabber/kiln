//! The options an ACP session advertises besides its model, as Kiln shows
//! them: reasoning beside the model's levels, the rest as rows of their own.

use kiln_core::{OptionChoice, OptionKind, OptionRole, ProviderOption};
use serde_json::{json, Value};

/// The id Kiln gives the session mode of agents that report modes rather
/// than config options. Config option ids are the agent's own.
pub(super) const SESSION_MODE: &str = "kiln:session-mode";

/// Stands for a select value that is the empty string, which Kiln cannot
/// use as an id. Mapped back before it is sent.
const EMPTY_VALUE: &str = "kiln:empty";

const MAX_OPTIONS: usize = 16;
const MAX_CHOICES: usize = 64;
const MAX_TEXT: usize = 256;
const MAX_DESCRIPTION: usize = 1024;

fn bounded(text: Option<&str>, max: usize) -> Option<String> {
    let text: String = text?.trim().chars().take(max).collect();
    (!text.is_empty()).then_some(text)
}

/// An id or value used as it is: not empty, untrimmed or overlong.
fn opaque(value: &str) -> Option<&str> {
    (!value.is_empty() && value == value.trim() && value.len() <= MAX_TEXT).then_some(value)
}

/// The id Kiln uses for an ACP select value, or `None` when it cannot offer it.
fn choice_id(value: &str) -> Option<String> {
    match value {
        "" => Some(EMPTY_VALUE.into()),
        EMPTY_VALUE => None,
        value => opaque(value).map(str::to_owned),
    }
}

/// The ACP value for a Kiln choice id.
fn acp_value(id: &str) -> &str {
    if id == EMPTY_VALUE { "" } else { id }
}

/// ACP reserves `thought_level` for reasoning. Some agents send theirs as a
/// `thinking` select instead.
fn reasoning(option: &Value) -> bool {
    option["category"] == "thought_level" || (option["category"] == "thinking" && option["type"] == "select")
}

/// A select's choices, groups flattened, without duplicates, capped. Past the
/// cap only the current value is added, so a saved choice of it stays known.
fn choices(candidates: impl Iterator<Item = (String, Option<String>, Option<String>)>, current: Option<&str>) -> Vec<OptionChoice> {
    let mut choices: Vec<OptionChoice> = Vec::new();
    for (value, name, description) in candidates {
        let Some(id) = choice_id(&value) else { continue };
        if choices.iter().any(|choice| choice.id == id) {
            continue;
        }
        if choices.len() >= MAX_CHOICES && Some(id.as_str()) != current {
            continue;
        }
        let name = bounded(name.as_deref(), MAX_TEXT).unwrap_or_else(|| if value.is_empty() { id.clone() } else { value.clone() });
        choices.push(OptionChoice { id, name, description: bounded(description.as_deref(), MAX_DESCRIPTION) });
        if choices.len() >= MAX_CHOICES && current.is_none_or(|current| choices.iter().any(|choice| choice.id == current)) {
            break;
        }
    }
    choices
}

fn select_choices(option: &Value, current: Option<&str>) -> Vec<OptionChoice> {
    let flat = option["options"].as_array().into_iter().flatten().flat_map(|item| {
        item["options"].as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(item))
    });
    choices(
        flat.filter_map(|choice| {
            Some((
                choice["value"].as_str()?.to_owned(),
                choice["name"].as_str().map(str::to_owned),
                choice["description"].as_str().map(str::to_owned),
            ))
        }),
        current,
    )
}

/// The options to show for a session: its config options other than the
/// model, then its session modes when no config option is the mode.
/// `model` is the id of the config option Kiln shows as the model.
pub(super) fn describe(config: &[Value], model: Option<&str>, modes: Option<&Value>) -> Vec<ProviderOption> {
    let mut options: Vec<ProviderOption> = Vec::new();
    let mut reasoning_sets: Vec<Vec<String>> = Vec::new();
    let mut has_mode = false;
    for option in config {
        // The model and collaboration choices have controls of their own.
        if matches!(option["category"].as_str(), Some("model" | "collaboration_mode")) || option["id"].as_str() == model {
            continue;
        }
        let Some(id) = option["id"].as_str().and_then(opaque) else { continue };
        if options.iter().any(|known| known.id == id) {
            continue;
        }
        let name = bounded(option["name"].as_str(), MAX_TEXT).unwrap_or_else(|| id.to_owned());
        let description = bounded(option["description"].as_str(), MAX_DESCRIPTION);
        let mode = option["category"] == "mode";
        let described = match option["type"].as_str() {
            Some("boolean") => ProviderOption {
                id: id.into(),
                name,
                description,
                kind: OptionKind::Toggle,
                role: mode.then_some(OptionRole::Mode),
                current: (option["currentValue"] == true).to_string(),
                values: vec![],
            },
            Some("select") => {
                let current = option["currentValue"].as_str().and_then(choice_id);
                let values = select_choices(option, current.as_deref());
                if values.is_empty() {
                    continue;
                }
                let role = if reasoning(option) {
                    reasoning_sets.push(values.iter().map(|choice| choice.id.clone()).collect());
                    Some(OptionRole::Reasoning)
                } else {
                    mode.then_some(OptionRole::Mode)
                };
                let current = current.filter(|current| values.iter().any(|choice| &choice.id == current)).unwrap_or_default();
                ProviderOption { id: id.into(), name, description, kind: OptionKind::Select, role, current, values }
            }
            _ => continue,
        };
        has_mode |= mode;
        options.push(described);
        if options.len() == MAX_OPTIONS {
            return options;
        }
    }
    if let Some(modes) = modes.filter(|_| !has_mode) {
        let current = modes["currentModeId"].as_str().map(str::trim).filter(|id| !id.is_empty()).and_then(choice_id);
        let values = choices(
            modes["availableModes"].as_array().into_iter().flatten().filter_map(|mode| {
                Some((
                    mode["id"].as_str()?.trim().to_owned(),
                    mode["name"].as_str().map(str::to_owned),
                    mode["description"].as_str().map(str::to_owned),
                ))
            }),
            current.as_deref(),
        );
        // Some agents list their reasoning levels as modes too; show them once.
        let mut ids: Vec<String> = values.iter().map(|choice| choice.id.clone()).collect();
        ids.sort();
        let duplicate = reasoning_sets.iter_mut().any(|set| {
            set.sort();
            *set == ids
        });
        if values.len() > 1 && !duplicate {
            let current = current.filter(|current| values.iter().any(|choice| &choice.id == current)).unwrap_or_default();
            options.push(ProviderOption {
                id: SESSION_MODE.into(),
                name: "Mode".into(),
                description: Some("Session mode advertised by the ACP agent.".into()),
                kind: OptionKind::Select,
                role: Some(OptionRole::Mode),
                current,
                values,
            });
        }
    }
    options.truncate(MAX_OPTIONS);
    options
}

/// The request that sets `option` to `value` in `session`.
pub(super) fn set(id: u64, session: &str, option: &ProviderOption, value: &str) -> Value {
    let params = match (option.id.as_str(), option.kind) {
        (SESSION_MODE, _) => {
            return super::request(id, "session/set_mode", json!({ "sessionId": session, "modeId": acp_value(value) }));
        }
        (_, OptionKind::Toggle) => {
            json!({ "sessionId": session, "configId": option.id, "type": "boolean", "value": value == "true" })
        }
        (_, OptionKind::Select) => json!({ "sessionId": session, "configId": option.id, "value": acp_value(value) }),
    };
    super::request(id, "session/set_config_option", params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
        json!({
            "id": id, "name": id.to_uppercase(), "category": category, "type": "select", "currentValue": current,
            "options": values.iter().map(|value| json!({ "value": value, "name": value.to_uppercase() })).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn reasoning_and_modes_get_their_roles_and_model_choices_are_left_out() {
        let config = [
            select("model", "model", "a", &["a", "b"]),
            select("collab", "collaboration_mode", "x", &["x", "y"]),
            select("effort", "thought_level", "low", &["low", "high"]),
            select("think", "thinking", "on", &["on", "off"]),
            select("mode", "mode", "ask", &["ask", "code"]),
            json!({ "id": "plan", "name": "Plan", "type": "boolean", "currentValue": true }),
            select("only", "", "one", &["one"]),
        ];
        let options = describe(&config, Some("model"), None);
        let roles: Vec<_> = options.iter().map(|option| (option.id.as_str(), option.role)).collect();
        assert_eq!(roles, [
            ("effort", Some(OptionRole::Reasoning)),
            ("think", Some(OptionRole::Reasoning)),
            ("mode", Some(OptionRole::Mode)),
            ("plan", None),
            ("only", None),
        ]);
        assert_eq!((options[3].kind, options[3].current.as_str()), (OptionKind::Toggle, "true"));
    }

    #[test]
    fn session_modes_show_unless_a_config_option_is_the_mode_or_repeats_reasoning() {
        let modes = json!({ "currentModeId": "ask", "availableModes": [{ "id": "ask", "name": "Ask" }, { "id": "code", "name": "Code" }] });
        let shown = describe(&[], None, Some(&modes));
        assert_eq!((shown[0].id.as_str(), shown[0].current.as_str()), (SESSION_MODE, "ask"));
        assert!(describe(&[select("m", "mode", "a", &["a", "b"])], None, Some(&modes)).iter().all(|option| option.id != SESSION_MODE));
        let mirrored = describe(&[select("effort", "thought_level", "ask", &["code", "ask"])], None, Some(&modes));
        assert_eq!(mirrored.len(), 1);
    }

    #[test]
    fn empty_values_round_trip_and_toggles_send_booleans() {
        let options = describe(&[select("tone", "", "", &["", "terse"])], None, None);
        assert_eq!(options[0].current, EMPTY_VALUE);
        let request = set(5, "s", &options[0], EMPTY_VALUE);
        assert_eq!(request["params"]["value"], "");
        let toggle = describe(&[json!({ "id": "plan", "type": "boolean", "currentValue": false })], None, None);
        let request = set(5, "s", &toggle[0], "true");
        assert_eq!((request["params"]["type"].as_str(), request["params"]["value"].as_bool()), (Some("boolean"), Some(true)));
    }

    #[test]
    fn options_and_choices_are_capped() {
        let many: Vec<String> = (0..100).map(|i| format!("v{i}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let options = describe(&[select("big", "", "v90", &refs)], None, None);
        assert_eq!(options[0].values.len(), MAX_CHOICES + 1);
        assert_eq!(options[0].current, "v90");
        let config: Vec<Value> = (0..20).map(|i| select(&format!("o{i}"), "", "a", &["a", "b"])).collect();
        assert_eq!(describe(&config, None, None).len(), MAX_OPTIONS);
    }
}
