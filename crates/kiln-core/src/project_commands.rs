use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Commands supplied by a checkout, the app, or a local project override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CommandConfig {
    pub commands: Vec<ProjectCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectCommand {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub icon: CommandIcon,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub run_on_settle: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stop_on_settle: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_url: Option<String>,
    /// Optional slot for one of the project command keyboard shortcuts (1–3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandIcon {
    #[default]
    Play,
    Test,
    Lint,
    Configure,
    Build,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Setup {
    Wait,
    Background,
}

/// Machine-local settings. An approval covers the exact definition and its source.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalCommands {
    pub config: CommandConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub primary: Option<String>,
    pub approved: BTreeMap<String, String>,
}

impl CommandConfig {
    pub fn parse(json: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(json).map_err(|error| error.to_string())?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut names = BTreeSet::new();
        let mut shortcuts = BTreeSet::new();
        let mut setups = 0;
        for action in &self.commands {
            if action.name.trim().is_empty()
                || action.name.trim() != action.name
                || action.name.chars().any(char::is_control)
                || action.command.trim().is_empty()
                || action.command.contains('\0')
            {
                return Err("Each command needs a name and a shell command.".into());
            }
            if !names.insert(&action.name) {
                return Err(format!("Duplicate command name: {}", action.name));
            }
            if let Some(slot) = action.shortcut {
                if !(1..=3).contains(&slot) || !shortcuts.insert(slot) {
                    return Err("Use each shortcut slot (1, 2, or 3) at most once.".into());
                }
            }
            setups += usize::from(action.setup.is_some());
            if setups > 1 {
                return Err("Choose one setup command.".into());
            }
            if action.setup.is_some() && (action.run_on_settle || action.stop_on_settle)
                || action.run_on_settle && (action.stop_on_settle || action.preview_url.is_some())
            {
                return Err(format!(
                    "Incompatible lifecycle options for {}.",
                    action.name
                ));
            }
            if let Some(url) = &action.preview_url {
                let authority = url
                    .strip_prefix("http://")
                    .or_else(|| url.strip_prefix("https://"))
                    .and_then(|rest| rest.split(['/', '?', '#']).next());
                if authority.is_none_or(|host| host.is_empty() || host.contains(['@', '\\']))
                    || url.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(format!(
                        "Use an HTTP or HTTPS preview URL for {}.",
                        action.name
                    ));
                }
            }
        }
        Ok(())
    }
}
