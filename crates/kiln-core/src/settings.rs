//! App-wide preferences, saved with the rest of the local state.

use crate::checkout::BranchPrefix;
use crate::policy::{Decision, PermissionMode, Policy};
use crate::Agent;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Which palette the window uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Follow the system's light or dark mode.
    #[default]
    System,
    Light,
    Dark,
}

/// The named color palette, shown in light or dark per [`Appearance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Palette {
    /// Warm stone neutrals and a clay accent, drawn from the Kiln mark.
    #[default]
    Kiln,
    /// Cool gray neutrals and a slate blue accent.
    Graphite,
    /// Green-gray neutrals and a sage accent.
    Sage,
}

impl Palette {
    pub const ALL: [Palette; 3] = [Palette::Kiln, Palette::Graphite, Palette::Sage];

    pub fn label(self) -> &'static str {
        match self {
            Palette::Kiln => "Kiln",
            Palette::Graphite => "Graphite",
            Palette::Sage => "Sage",
        }
    }
}

/// A palette this Kiln does not know loads as Kiln rather than failing the settings.
impl<'de> Deserialize<'de> for Palette {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(Palette::ALL
            .into_iter()
            .find(|palette| palette.label().eq_ignore_ascii_case(&name))
            .unwrap_or_default())
    }
}

/// Whether `origin` is fetched before a new worktree is made, which reaches
/// the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Fetch {
    /// The user picks with each worktree they make; the agent's never fetch.
    #[default]
    Ask,
    Always,
    Never,
}

/// What a message typed while a turn runs does by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FollowUp {
    /// Send it to the running turn as guidance.
    Steer,
    /// Keep it for after the turn.
    #[default]
    Queue,
}

impl FollowUp {
    /// The option the default does not pick.
    pub fn other(self) -> Self {
        match self {
            FollowUp::Steer => FollowUp::Queue,
            FollowUp::Queue => FollowUp::Steer,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            FollowUp::Steer => "Steer",
            FollowUp::Queue => "Queue",
        }
    }
}

/// How much of the agent's activity the conversation shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    /// Everything.
    #[default]
    Full,
    /// Tool calls while they run, and afterwards only the ones that failed.
    Problems,
    /// No tool calls; the agent's messages stay.
    Messages,
    /// Your prompt and the agent's final reply.
    Answers,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpellingSettings {
    pub english: bool,
    /// Locale codes for enabled downloaded dictionaries.
    pub languages: Vec<String>,
}

impl Default for SpellingSettings {
    fn default() -> Self {
        Self { english: true, languages: Vec::new() }
    }
}

/// Where a thread's context is compacted unless the user says otherwise.
pub const DEFAULT_AUTO_COMPACT_TOKENS: u64 = 400_000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffSettings {
    pub split: bool,
    pub hide_whitespace: bool,
    pub colorblind: bool,
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub appearance: Appearance,
    pub palette: Palette,
    /// Show system notifications for agent completion and requests for attention.
    pub system_notifications: bool,
    /// Keep the computer from idle sleep while any thread is working.
    pub keep_awake: bool,
    /// Permission mode new threads start with when supported by their provider.
    pub permission_mode: PermissionMode,
    /// Web access new threads start with.
    pub web: Decision,
    /// What the branches of new worktrees start with.
    pub branch_prefix: BranchPrefix,
    /// Fetching before a new worktree is made.
    pub fetch: Fetch,
    /// What the agent is told when it writes a commit message the user left empty.
    pub commit_instructions: String,
    /// The model that writes those commit messages; unset uses the thread's.
    pub commit_model: Option<AgentModel>,
    pub diff: DiffSettings,
    /// What Enter does with a message typed while a turn runs.
    pub follow_up: FollowUp,
    /// How much tool activity the conversation shows.
    pub detail: Detail,
    /// The composer's `/` menu lists skills along with commands.
    pub slash_skills: bool,
    /// Preferred parent folder for new projects. When unset, ask where to put each project.
    pub new_project_root: Option<PathBuf>,
    pub spelling: SpellingSettings,
    /// Show how full the thread's context is in the composer.
    pub context_meter: bool,
    /// Compact a thread's context once it holds this many tokens; unset never does.
    pub auto_compact_tokens: Option<u64>,
    /// The thread details card floats over the conversation.
    pub thread_details: bool,
    pub project_commands: crate::project_commands::CommandConfig,
    /// Bundle id of the app folders open in; unset picks the first installed editor.
    pub open_in: Option<String>,
    /// Width of the thread sidebar in pixels, once the user has resized it.
    pub sidebar_width: Option<u32>,
    /// Width of the right panel in pixels, once the user has resized it.
    pub panel_width: Option<u32>,
    /// Write debug logs to a file on this computer. Unset follows the build:
    /// on in development builds, off in release builds.
    pub debug_logs: Option<bool>,
    /// Where the window was last left, once the user has moved or resized it.
    pub window: Option<WindowFrame>,
    /// Ask GitHub Releases for a newer Kiln now and then. Release builds only.
    pub check_for_updates: bool,
    /// Local Agent Client Protocol agents, in the order they were added.
    pub acp_agents: Vec<crate::acp::AcpAgent>,
}

/// A model of a particular agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModel {
    pub agent: Agent,
    pub model: String,
}

/// A window's position and size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowFrame {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Settings {
    /// Whether debug logs are written, after the build's default.
    pub fn debug_logs(&self) -> bool {
        self.debug_logs.unwrap_or(cfg!(debug_assertions))
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            appearance: Appearance::default(),
            palette: Palette::default(),
            system_notifications: true,
            keep_awake: false,
            permission_mode: PermissionMode::default(),
            web: Policy::default().network,
            branch_prefix: BranchPrefix::default(),
            fetch: Fetch::default(),
            commit_instructions: String::new(),
            commit_model: None,
            diff: DiffSettings::default(),
            follow_up: FollowUp::default(),
            detail: Detail::default(),
            slash_skills: true,
            new_project_root: None,
            spelling: SpellingSettings::default(),
            context_meter: true,
            auto_compact_tokens: Some(DEFAULT_AUTO_COMPACT_TOKENS),
            thread_details: false,
            project_commands: Default::default(),
            open_in: None,
            sidebar_width: None,
            panel_width: None,
            debug_logs: None,
            window: None,
            check_for_updates: true,
            acp_agents: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_follow_the_system_and_use_manual_permissions() {
        let s = Settings::default();
        assert_eq!(s.appearance, Appearance::System);
        assert_eq!(s.palette, Palette::Kiln);
        assert!(s.system_notifications);
        assert!(!s.keep_awake);
        assert_eq!(s.permission_mode, PermissionMode::Manual);
        assert_eq!(s.web, Decision::Ask);
        assert_eq!(s.branch_prefix.resolve(None), "kiln");
        assert_eq!(s.fetch, Fetch::Ask);
        assert_eq!(s.follow_up, FollowUp::Queue);
        assert_eq!(s.detail, Detail::Full);
        assert_eq!(FollowUp::Queue.other(), FollowUp::Steer);
        assert_eq!(s.debug_logs(), cfg!(debug_assertions));
    }

    #[test]
    fn notifications_can_be_disabled_and_restored() {
        let settings = Settings { system_notifications: false, ..Settings::default() };
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert!(!restored.system_notifications);
    }

    #[test]
    fn missing_fields_load_as_defaults() {
        let s: Settings =
            serde_json::from_value(serde_json::json!({"appearance": "dark"})).unwrap();
        assert_eq!(
            s,
            Settings {
                appearance: Appearance::Dark,
                ..Settings::default()
            }
        );
    }

    #[test]
    fn palettes_round_trip_and_unknown_ones_fall_back_to_kiln() {
        for palette in Palette::ALL {
            let settings = Settings { palette, ..Settings::default() };
            let restored: Settings =
                serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored.palette, palette);
        }
        let s: Settings =
            serde_json::from_value(serde_json::json!({"palette": "neon", "appearance": "dark"})).unwrap();
        assert_eq!(s.palette, Palette::Kiln);
        assert_eq!(s.appearance, Appearance::Dark);
    }
}
