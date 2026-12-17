use crate::acp::AcpId;
use crate::policy::PermissionMode;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Which provider runs a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    OpenCode,
    Antigravity,
    /// An Agent Client Protocol agent the user configured on this computer.
    Acp(AcpId),
}

const ANTIGRAVITY_DEFAULT_MODEL: &str = "antigravity-default";
const CODEX_DEFAULT_MODEL: &str = "gpt-6.3-astra";

/// The model id that leaves a configured ACP agent's model as it starts.
const ACP_DEFAULT_MODEL: &str = "acp-default";

/// The model id that leaves OpenCode's model as the user configured it.
pub const OPENCODE_DEFAULT_MODEL: &str = "opencode-default";

// Visible models reported by Codex CLI 0.177.4's model/list, in its order.
const CODEX_MODELS: &[Model] = &[
    Model { id: CODEX_DEFAULT_MODEL, name: "GPT-6.3-Astra", alias: "default" },
    Model::named("gpt-6.2-astra", "GPT-6.2-Astra"),
    Model::named("gpt-6.2-sol", "GPT-6.2-Sol"),
    Model::named("gpt-6.1-terra", "GPT-6.1 Terra"),
    Model::named("gpt-6.1-sol", "GPT-6.1-Sol"),
    Model::named("gpt-6-astra", "GPT-6-Astra"),
    Model::named("gpt-6-sol", "GPT-6-Sol"),
    Model::named("gpt-6-luna", "GPT-6-Luna"),
    Model::named("gpt-5.6-luna", "GPT-5.6-Luna"),
];

impl Agent {
    /// The providers built into Kiln. Configured ACP agents come from
    /// [`crate::acp::enabled`].
    pub const ALL: [Self; 4] = [Self::Claude, Self::Codex, Self::OpenCode, Self::Antigravity];

    /// Providers whose subscription limits Kiln reads from local CLI sessions.
    pub const USAGE: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    /// Providers whose token and cost history Kiln reads from local session logs.
    pub const HISTORY: [Self; 2] = [Self::Claude, Self::Codex];

    pub fn label(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::OpenCode => "opencode",
            Agent::Antigravity => "antigravity",
            Agent::Acp(_) => "acp",
        }
    }

    /// The providers a new thread can use: the built-in ones, then each
    /// configured ACP agent that is enabled.
    pub fn available() -> Vec<Self> {
        Self::ALL.into_iter().chain(crate::acp::enabled()).collect()
    }

    pub fn name(self) -> Cow<'static, str> {
        match self {
            Agent::Claude => "Claude Code".into(),
            Agent::Codex => "Codex".into(),
            Agent::OpenCode => "OpenCode".into(),
            Agent::Antigravity => "Antigravity".into(),
            Agent::Acp(id) => crate::acp::get(id).map_or("Removed ACP agent".into(), |agent| agent.name.into()),
        }
    }

    /// The provider lists its models only once a session starts, and a thread
    /// may keep a model id Kiln has not seen.
    pub fn runtime_models(self) -> bool {
        matches!(self, Agent::OpenCode | Agent::Antigravity | Agent::Acp(_))
    }

    /// The default model id means "whatever the agent picks", so the picker
    /// shows the model the agent reported instead.
    pub fn follows_agent_model(self) -> bool {
        matches!(self, Agent::Antigravity | Agent::Acp(_))
    }

    /// The provider can start a new session from a copy of an existing one.
    /// Others continue a side chat from a recap of the conversation instead.
    pub fn forks_sessions(self) -> bool {
        matches!(self, Agent::Claude | Agent::Codex)
    }

    /// Kiln's `/goal` reaches the provider. ACP agents keep their own goals,
    /// if they have any, behind their own commands.
    pub fn supports_goals(self) -> bool {
        !matches!(self, Agent::Antigravity | Agent::Acp(_))
    }

    /// Kiln can ask the provider to compact its context. ACP has no request
    /// for it; an agent may still offer its own command.
    pub fn compacts(self) -> bool {
        !matches!(self, Agent::Acp(_))
    }

    pub fn supports_steering(self) -> bool {
        !matches!(self, Agent::Antigravity | Agent::Acp(_))
    }

    pub fn permission_modes(self) -> &'static [PermissionMode] {
        match self {
            // Kiln only answers what an ACP agent asks, so it has no automatic
            // judgement to offer: it shows each request, or allows them all.
            Agent::Acp(_) => &[PermissionMode::Manual, PermissionMode::FullAccess],
            _ => &[PermissionMode::Manual, PermissionMode::Auto, PermissionMode::FullAccess],
        }
    }

    /// Model choices shown in the composer. The list is available offline.
    pub fn models(self) -> &'static [Model] {
        match self {
            // Claude Code 2.1.347's model list, in its order.
            Agent::Claude => &[
                Model { id: "claude-opus-5-5", name: "Opus 5.5", alias: "opus" },
                Model { id: "claude-fable-5-2", name: "Fable 5.2", alias: "fable" },
                Model { id: "claude-sonnet-5-5", name: "Sonnet 5.5", alias: "sonnet" },
                Model { id: "claude-haiku-5-5", name: "Haiku 5.5", alias: "haiku" },
            ],
            Agent::Codex => CODEX_MODELS,
            Agent::Antigravity => &[Model { id: ANTIGRAVITY_DEFAULT_MODEL, name: "Antigravity", alias: ANTIGRAVITY_DEFAULT_MODEL }],
            Agent::OpenCode => &[Model { id: OPENCODE_DEFAULT_MODEL, name: "OpenCode default", alias: OPENCODE_DEFAULT_MODEL }],
            Agent::Acp(_) => &[Model { id: ACP_DEFAULT_MODEL, name: "Agent default", alias: ACP_DEFAULT_MODEL }],
        }
    }

    /// Model used until the user picks one.
    pub fn default_model(self) -> &'static str {
        match self {
            Agent::Claude => "claude-opus-5-5",
            Agent::Codex => CODEX_DEFAULT_MODEL,
            Agent::OpenCode => OPENCODE_DEFAULT_MODEL,
            Agent::Antigravity => ANTIGRAVITY_DEFAULT_MODEL,
            Agent::Acp(_) => ACP_DEFAULT_MODEL,
        }
    }

    /// Reasoning levels offered for this model, lowest first.
    pub fn efforts(self, model: &str) -> &'static [Effort] {
        match (self, model) {
            (Agent::Antigravity | Agent::Acp(_), _) => &[],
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

/// A setting the provider offers for its session besides the model, such
/// as a mode or a reasoning level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderOption {
    /// How the provider names the option when it is set.
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub kind: OptionKind,
    /// What the option is for, when Kiln shows it in a place of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<OptionRole>,
    /// The provider's value now: a choice's id, or `true` or `false` for a toggle.
    pub current: String,
    /// The choices of a select; empty for a toggle.
    #[serde(default)]
    pub values: Vec<OptionChoice>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKind {
    #[default]
    Select,
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionRole {
    /// How much the model reasons; shown with the model's reasoning levels.
    Reasoning,
    /// The agent's session mode.
    Mode,
}

/// One value of a select option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionChoice {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl ProviderOption {
    /// Whether `value` is one the option accepts.
    pub fn accepts(&self, value: &str) -> bool {
        match self.kind {
            OptionKind::Toggle => matches!(value, "true" | "false"),
            OptionKind::Select => self.values.iter().any(|choice| choice.id == value),
        }
    }

    /// How `value` reads: its choice's name, or On and Off for a toggle.
    pub fn value_name<'a>(&'a self, value: &'a str) -> &'a str {
        match (self.kind, value) {
            (OptionKind::Toggle, "true") => "On",
            (OptionKind::Toggle, _) => "Off",
            _ => self.values.iter().find(|choice| choice.id == value).map_or(value, |choice| choice.name.as_str()),
        }
    }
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
