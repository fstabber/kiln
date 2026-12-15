use crate::policy::PermissionMode;
use serde::{Deserialize, Serialize};

/// Which provider runs a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    OpenCode,
    Antigravity,
}

const ANTIGRAVITY_DEFAULT_MODEL: &str = "antigravity-default";
const CODEX_DEFAULT_MODEL: &str = "gpt-6.2-sol";

/// The model id that leaves OpenCode's model as the user configured it.
pub const OPENCODE_DEFAULT_MODEL: &str = "opencode-default";

// Visible models reported by Codex CLI 0.171.0's model/list.
const CODEX_MODELS: &[Model] = &[
    Model { id: CODEX_DEFAULT_MODEL, name: "GPT-6.2-Sol", alias: "default" },
    Model::named("gpt-6.2-astra", "GPT-6.2-Astra"),
    Model::named("gpt-6.1-terra", "GPT-6.1 Terra"),
    Model::named("gpt-6.1-sol", "GPT-6.1-Sol"),
    Model::named("gpt-6-astra", "GPT-6-Astra"),
    Model::named("gpt-6-sol", "GPT-6-Sol"),
    Model::named("gpt-6-luna", "GPT-6-Luna"),
    Model::named("gpt-5.6-sol", "GPT-5.6-Sol"),
    Model::named("gpt-5.6-terra", "GPT-5.6-Terra"),
    Model::named("gpt-5.6-luna", "GPT-5.6-Luna"),
    Model::named("gpt-5.5", "GPT-5.5"),
];

impl Agent {
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::OpenCode, Self::Antigravity];

    /// Providers whose subscription limits Kiln reads from local CLI sessions.
    pub const USAGE: [Self; 2] = [Self::Claude, Self::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::OpenCode => "opencode",
            Agent::Antigravity => "antigravity",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::OpenCode => "OpenCode",
            Agent::Antigravity => "Antigravity",
        }
    }

    /// The provider can start a new session from a copy of an existing one.
    /// Others continue a side chat from a recap of the conversation instead.
    pub fn forks_sessions(self) -> bool {
        matches!(self, Agent::Claude | Agent::Codex)
    }

    pub fn supports_steering(self) -> bool {
        self != Self::Antigravity
    }

    pub fn permission_modes(self) -> &'static [PermissionMode] {
        match self {
            Agent::Antigravity => &[PermissionMode::Manual],
            _ => &[PermissionMode::Manual, PermissionMode::Auto, PermissionMode::FullAccess],
        }
    }

    /// Model choices shown in the composer. The list is available offline.
    pub fn models(self) -> &'static [Model] {
        match self {
            Agent::Claude => &[
                Model { id: "claude-fable-5-2", name: "Fable 5.2", alias: "fable" },
                Model { id: "claude-opus-5-5", name: "Opus 5.5", alias: "opus" },
                Model { id: "claude-sonnet-5-5", name: "Sonnet 5.5", alias: "sonnet" },
                Model { id: "claude-haiku-5-5", name: "Haiku 5.5", alias: "haiku" },
            ],
            Agent::Codex => CODEX_MODELS,
            Agent::Antigravity => &[Model { id: ANTIGRAVITY_DEFAULT_MODEL, name: "Antigravity", alias: ANTIGRAVITY_DEFAULT_MODEL }],
            Agent::OpenCode => &[Model { id: OPENCODE_DEFAULT_MODEL, name: "OpenCode default", alias: OPENCODE_DEFAULT_MODEL }],
        }
    }

    /// Model used until the user picks one.
    pub fn default_model(self) -> &'static str {
        match self {
            Agent::Claude => "claude-opus-5-5",
            Agent::Codex => CODEX_DEFAULT_MODEL,
            Agent::OpenCode => OPENCODE_DEFAULT_MODEL,
            Agent::Antigravity => ANTIGRAVITY_DEFAULT_MODEL,
        }
    }

    /// Reasoning levels offered for this model, lowest first.
    pub fn efforts(self, model: &str) -> &'static [Effort] {
        match (self, model) {
            (Agent::Antigravity, _) => &[],
            (Agent::Codex, "gpt-5.5") => &[Effort::Low, Effort::Medium, Effort::High, Effort::XHigh],
            // OpenCode exposes the model's variants, which stop at extra high.
            (Agent::OpenCode, _) => &[Effort::Low, Effort::Medium, Effort::High, Effort::XHigh],
            _ => &[Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max],
        }
    }

    /// Reasoning level used until the user picks one.
    pub fn default_effort(self) -> Effort {
        Effort::Medium
    }

    /// Display name for a model id, or the id itself when it is not listed.
    pub fn model_name(self, id: &str) -> &str {
        self.models().iter().find(|m| m.id == id).map_or(id, |m| m.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Model {
    /// Exact id passed to the provider.
    pub id: &'static str,
    pub name: &'static str,
    /// Moving alias earlier versions stored; mapped to `id` on load.
    pub alias: &'static str,
}

impl Model {
    const fn named(id: &'static str, name: &'static str) -> Self {
        Self { id, name, alias: id }
    }
}

/// A model the provider advertised for a thread, with its display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    pub id: String,
    pub name: String,
}

/// How much the model reasons before it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

impl Effort {
    /// Value passed to the agent.
    pub fn id(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Effort::Low => "Low",
            Effort::Medium => "Medium",
            Effort::High => "High",
            Effort::XHigh => "Extra high",
            Effort::Max => "Max",
        }
    }
}
