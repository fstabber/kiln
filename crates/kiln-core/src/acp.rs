//! Agent Client Protocol agents the user configured on this computer.
//!
//! Each runs as a local command that speaks ACP over stdio. Kiln starts only
//! what the user entered: no registry, no downloads, no shell.

use crate::Agent;
use serde::{Deserialize, Serialize};
use std::sync::RwLock;

/// Names a configured agent for as long as it exists. Never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AcpId(pub u32);

/// A local command that speaks ACP, as the user entered it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpAgent {
    pub id: AcpId,
    /// What Kiln calls the agent.
    pub name: String,
    /// The executable, as a path or a name looked up on PATH.
    pub program: String,
    /// Passed as they are, one argument each, with no shell expansion.
    #[serde(default)]
    pub args: Vec<String>,
    /// Threads can use it. A new agent starts disabled until the user turns it on.
    #[serde(default)]
    pub enabled: bool,
}

impl AcpAgent {
    /// What the user typed as one line, for display.
    pub fn command_line(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .map(|part| if part.is_empty() || part.contains(char::is_whitespace) { format!("{part:?}") } else { part.to_owned() })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Why the entry cannot be saved, if it cannot.
    pub fn problem(&self) -> Option<&'static str> {
        if self.name.trim().is_empty() {
            Some("Give the agent a name.")
        } else if self.program.trim().is_empty() {
            Some("Enter the executable to run.")
        } else {
            None
        }
    }
}

/// The agents as the settings last listed them, so a provider's name can be
/// found wherever an `Agent` is shown.
static CONFIGURED: RwLock<Vec<AcpAgent>> = RwLock::new(Vec::new());

/// Replace the configured agents. Called whenever the settings change.
pub fn configure(agents: &[AcpAgent]) {
    let mut configured = CONFIGURED.write().unwrap_or_else(|e| e.into_inner());
    if configured.as_slice() != agents {
        *configured = agents.to_vec();
    }
}

/// The configured agent with `id`, enabled or not.
pub fn get(id: AcpId) -> Option<AcpAgent> {
    CONFIGURED.read().unwrap_or_else(|e| e.into_inner()).iter().find(|agent| agent.id == id).cloned()
}

/// The agents threads can use now, in the order the user added them.
pub fn enabled() -> Vec<Agent> {
    CONFIGURED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|agent| agent.enabled)
        .map(|agent| Agent::Acp(agent.id))
        .collect()
}

/// An id no agent in `agents` has had, assuming ids only grow.
pub fn next_id(agents: &[AcpAgent]) -> AcpId {
    AcpId(agents.iter().map(|agent| agent.id.0 + 1).max().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: u32, program: &str, args: &[&str]) -> AcpAgent {
        AcpAgent {
            id: AcpId(id),
            name: format!("Agent {id}"),
            program: program.into(),
            args: args.iter().map(|arg| (*arg).into()).collect(),
            enabled: false,
        }
    }

    #[test]
    fn command_lines_quote_only_what_needs_it() {
        assert_eq!(agent(1, "dsh", &["--profile", "acp"]).command_line(), "dsh --profile acp");
        assert_eq!(agent(1, "/Apps/My Agent/agent", &["", "a b"]).command_line(), r#""/Apps/My Agent/agent" "" "a b""#);
    }

    #[test]
    fn ids_grow_past_every_existing_one() {
        assert_eq!(next_id(&[]), AcpId(1));
        assert_eq!(next_id(&[agent(4, "a", &[]), agent(2, "b", &[])]), AcpId(5));
    }

    #[test]
    fn entries_need_a_name_and_a_program() {
        assert!(agent(1, "dsh", &[]).problem().is_none());
        assert!(agent(1, " ", &[]).problem().is_some());
        let mut unnamed = agent(1, "dsh", &[]);
        unnamed.name = String::new();
        assert!(unnamed.problem().is_some());
    }

    // The only test that changes the configured agents, which are shared.
    #[test]
    fn configured_agents_are_providers_until_turned_off_or_removed() {
        let mut dev = agent(9001, "dsh", &["acp"]);
        dev.enabled = true;
        configure(std::slice::from_ref(&dev));
        let provider = Agent::Acp(dev.id);
        assert_eq!(provider.name(), "Agent 9001");
        assert!(Agent::available().ends_with(&[provider]));
        assert_eq!(provider.permission_modes(), [crate::policy::PermissionMode::Manual, crate::policy::PermissionMode::FullAccess]);

        let mut store = crate::Store::default();
        let id = store.add_projectless_thread(provider, 0);
        let json = serde_json::to_string(&store).unwrap();
        let restored: crate::Store = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.thread(id).unwrap().agent, provider);

        dev.enabled = false;
        configure(&[dev]);
        assert!(!Agent::available().contains(&provider));
        configure(&[]);
        assert_eq!(provider.name(), "Removed ACP agent");
    }

    #[test]
    fn a_thread_without_a_kept_session_hands_the_conversation_over() {
        let mut store = crate::Store::default();
        let id = store.add_projectless_thread(Agent::Acp(AcpId(1)), 0);
        let thread = store.thread_mut(id).unwrap();
        thread.hand_off_without_session();
        assert!(!thread.handoff, "nothing to hand over yet");
        thread.messages.push(crate::Message::user("Hello"));
        thread.hand_off_without_session();
        assert!(thread.handoff);
        thread.handoff = false;
        thread.session_id = Some("kept".into());
        thread.hand_off_without_session();
        assert!(!thread.handoff);
    }

    #[test]
    fn a_chosen_option_applies_while_the_agent_still_offers_it() {
        use crate::{OptionChoice, OptionKind, ProviderOption};
        let mut store = crate::Store::default();
        let id = store.add_projectless_thread(Agent::Acp(AcpId(1)), 0);
        let value = |id: &str| OptionChoice { id: id.into(), name: id.to_uppercase(), description: None };
        store.thread_mut(id).unwrap().options = vec![
            ProviderOption {
                id: "mode".into(), name: "Mode".into(), description: None, kind: OptionKind::Select, role: None,
                current: "ask".into(), values: vec![value("ask"), value("code")],
            },
            ProviderOption {
                id: "plan".into(), name: "Plan first".into(), description: None, kind: OptionKind::Toggle, role: None,
                current: "false".into(), values: vec![],
            },
        ];
        assert!(store.select_option(id, "plan", "true"));
        assert!(!store.select_option(id, "plan", "maybe"));
        assert!(!store.select_option(id, "mode", "plan"), "not offered");
        assert!(!store.select_option(id, "mode", "ask"), "already current");
        assert!(store.select_option(id, "mode", "code"));
        let thread = store.thread_mut(id).unwrap();
        assert_eq!(thread.option_value("mode"), Some("code"));
        assert_eq!(thread.chosen_options(), [("plan".to_owned(), "true".to_owned()), ("mode".to_owned(), "code".to_owned())]);
        thread.options[0].values.pop();
        assert_eq!(thread.option_value("mode"), Some("ask"));
        assert_eq!(thread.chosen_options(), [("plan".to_owned(), "true".to_owned())]);
    }

    #[test]
    fn entries_load_disabled_without_arguments_when_unset() {
        let loaded: AcpAgent = serde_json::from_str(r#"{"id":3,"name":"Dev","program":"dsh"}"#).unwrap();
        assert_eq!(loaded, AcpAgent { name: "Dev".into(), ..agent(3, "dsh", &[]) });
    }
}
