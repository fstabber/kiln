//! A standing objective for a thread. It lives in the provider: Kiln hands
//! `/goal` to the agent's own goal feature and mirrors the state it reports.
use serde::{Deserialize, Serialize};

/// Longest goal kept, in characters.
pub const MAX_GOAL_CHARS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GoalState {
    Active,
    Paused,
    Achieved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub text: String,
    pub state: GoalState,
    /// How many times the provider checked the goal and found it unmet.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub checks: u32,
    /// What the latest check said about the goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Goal {
    pub fn new(text: String) -> Self {
        Self { text, state: GoalState::Active, checks: 0, last_check: None }
    }

    pub fn is_active(&self) -> bool {
        self.state == GoalState::Active
    }

    /// What `/goal` alone shows.
    pub fn summary(&self) -> String {
        let state = match self.state {
            GoalState::Active => "active",
            GoalState::Paused => "paused",
            GoalState::Achieved => "achieved",
        };
        format!("Goal ({state}): {}", self.text)
    }
}

/// What the composer offers while the user types a `/goal` command: the text
/// to put in the composer and what it does.
pub const SUGGESTIONS: &[(&str, &str)] = &[
    ("/goal ", "Set a goal the agent works toward across turns"),
    ("/goal pause", "Pause the goal"),
    ("/goal resume", "Resume the goal"),
    ("/goal clear", "Clear the goal"),
];

/// The suggestions that complete what is typed so far. Nothing is offered once
/// the text is a complete command or has moved on to a goal's own words.
pub fn suggestions(typed: &str) -> Vec<(&'static str, &'static str)> {
    let typed = typed.trim_start();
    if !typed.starts_with('/') {
        return vec![];
    }
    SUGGESTIONS.iter().copied()
        .filter(|(text, _)| text.starts_with(typed) && text.trim_end() != typed.trim_end())
        .collect()
}

/// What the user typed after `/goal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Show,
    Set(String),
    Pause,
    Resume,
    Clear,
}

/// Read a composer message as a `/goal` command; `None` when it is not one.
pub fn parse_command(input: &str) -> Option<Command> {
    let rest = input.trim().strip_prefix("/goal")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    Some(match rest.trim() {
        "" => Command::Show,
        "pause" => Command::Pause,
        "resume" => Command::Resume,
        "clear" => Command::Clear,
        text => Command::Set(clean(text)?),
    })
}

fn clean(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_matches(|c: char| matches!(c, '"' | '\'' | '`'));
    let goal: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let goal: String = goal.chars().take(MAX_GOAL_CHARS).collect();
    let goal = goal.trim_end().to_string();
    (!goal.is_empty()).then_some(goal)
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_commands() {
        assert_eq!(parse_command("/goal"), Some(Command::Show));
        assert_eq!(parse_command("  /goal pause "), Some(Command::Pause));
        assert_eq!(parse_command("/goal resume"), Some(Command::Resume));
        assert_eq!(parse_command("/goal clear"), Some(Command::Clear));
        assert_eq!(
            parse_command("/goal  ship the  release"),
            Some(Command::Set("ship the release".into()))
        );
        assert_eq!(parse_command("/goals"), None);
        assert_eq!(parse_command("run /goal"), None);
    }

    #[test]
    fn suggests_commands_while_typing() {
        let texts = |typed| suggestions(typed).into_iter().map(|(text, _)| text).collect::<Vec<_>>();
        assert_eq!(texts("/").len(), 4);
        assert_eq!(texts("/go"), ["/goal ", "/goal pause", "/goal resume", "/goal clear"]);
        assert_eq!(texts("/goal "), ["/goal pause", "/goal resume", "/goal clear"]);
        assert_eq!(texts("/goal p"), ["/goal pause"]);
        assert!(texts("/goal pause").is_empty() && texts("/goal ship it").is_empty());
        assert!(texts("hello /").is_empty() && texts("").is_empty());
    }
}
