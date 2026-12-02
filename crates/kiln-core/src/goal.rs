//! A standing objective for a thread. The user sets it with `/goal`, or the
//! agent sets it with a line of its own that Kiln takes out of the reply.
//! While it is active Kiln starts another turn each time one ends well,
//! until the agent reports it met or blocked, or the user pauses or clears it.
use serde::{Deserialize, Serialize};

/// Starts the line an agent replies with to set a goal. The goal follows it.
pub const GOAL_REQUEST: &str = "KILN_GOAL";
/// The line an agent replies with when the goal is met.
pub const GOAL_DONE: &str = "KILN_GOAL_DONE";
/// The line an agent replies with when it cannot go on without the user.
pub const GOAL_PAUSE: &str = "KILN_GOAL_PAUSE";

/// Longest goal kept, in characters.
pub const MAX_GOAL_CHARS: usize = 500;

/// How many turns Kiln starts on its own after the user last wrote, so a goal
/// the agent cannot finish does not run forever.
pub const MAX_AUTO_TURNS: u32 = 20;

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
    /// Turns Kiln started on its own since the user last wrote or resumed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub auto_turns: u32,
    /// The agent has been told how goals work and what this one is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub briefed: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Goal {
    pub fn new(text: String) -> Self {
        Self { text, state: GoalState::Active, auto_turns: 0, briefed: false }
    }

    pub fn is_active(&self) -> bool {
        self.state == GoalState::Active
    }

    /// Whether a goal is still in force, so the agent may not replace it.
    pub fn is_open(&self) -> bool {
        self.state != GoalState::Achieved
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

/// What an agent reported about the goal in a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    Set(String),
    Done,
    Pause,
}

/// Split an agent's reply into the text to show and what it said about the
/// goal. Only lines of their own count, in the order given.
pub fn take_goal(text: &str) -> (String, Vec<Report>) {
    let mut reports = vec![];
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| {
            let line = line.trim();
            if line == GOAL_DONE {
                reports.push(Report::Done);
            } else if line == GOAL_PAUSE {
                reports.push(Report::Pause);
            } else if let Some(rest) = line.strip_prefix(GOAL_REQUEST)
                .filter(|rest| rest.is_empty() || rest.starts_with([':', ' ']))
            {
                if let Some(goal) = clean(rest.trim_start_matches(':')) {
                    reports.push(Report::Set(goal));
                }
            } else {
                return true;
            }
            false
        })
        .collect();
    (kept.join("\n").trim().to_string(), reports)
}

fn clean(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_matches(|c: char| matches!(c, '"' | '\'' | '`'));
    let goal: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let goal: String = goal.chars().take(MAX_GOAL_CHARS).collect();
    let goal = goal.trim_end().to_string();
    (!goal.is_empty()).then_some(goal)
}

/// The note that tells an agent how goals work and what the current one is.
pub fn note(goal: Option<&Goal>) -> String {
    let current = match goal.filter(|goal| goal.is_active()) {
        Some(goal) => format!(
            "The user's goal for this thread: {}\n\
             Keep working toward it across turns and end each reply with a sentence on your progress. \
             Ask the user before any action beyond the goal's scope.\n",
            goal.text
        ),
        None => String::new(),
    };
    format!(
        "<kiln-context>\n\
         This message comes from Kiln, the app running you, not from the user.\n\
         {current}\
         A thread may have a standing goal. Kiln starts another turn after each reply while the goal \
         is active. Put these on lines of their own in a reply; Kiln takes them out:\n\
         {GOAL_REQUEST} <goal> - set a goal when the user asks for a larger outcome that takes several \
         turns. Do not replace a goal the user set.\n\
         {GOAL_DONE} - the goal is met.\n\
         {GOAL_PAUSE} - you cannot go on without the user, for example to answer a question.\n\
         </kiln-context>"
    )
}

/// What a turn started by Kiln says, in the thread and to the agent.
pub fn continue_prompt(goal: &Goal) -> String {
    format!("Continue working toward the goal: {}", goal.text)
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

    #[test]
    fn takes_goal_lines_out_of_a_reply() {
        let (text, reports) = take_goal("Done with step one.\nKILN_GOAL Ship the release\nKILN_GOAL_DONE");
        assert_eq!(text, "Done with step one.");
        assert_eq!(reports, vec![Report::Set("Ship the release".into()), Report::Done]);
        let (text, reports) = take_goal("KILN_GOAL_PAUSE\nWhich branch?");
        assert_eq!((text.as_str(), reports), ("Which branch?", vec![Report::Pause]));
        let (text, reports) = take_goal("Say KILN_GOAL x\nKILN_GOALS x\nKILN_GOAL_DONE now");
        assert_eq!(text, "Say KILN_GOAL x\nKILN_GOALS x\nKILN_GOAL_DONE now");
        assert!(reports.is_empty());
        assert!(take_goal("KILN_GOAL \"\"").1.is_empty() && take_goal("KILN_GOAL").1.is_empty());
    }

    #[test]
    fn only_an_open_goal_is_protected() {
        let mut goal = Goal::new("x".into());
        assert!(goal.is_open() && goal.is_active());
        goal.state = GoalState::Paused;
        assert!(goal.is_open() && !goal.is_active());
        goal.state = GoalState::Achieved;
        assert!(!goal.is_open());
    }
}
