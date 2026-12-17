//! What the composer offers after `/` and `$`: Kiln's own commands, and the
//! commands and skills the provider reports for the thread's checkout.
use crate::{goal, Agent};
use std::ops::Range;

/// Most suggestions kept for one menu.
const LIMIT: usize = 50;

/// A command or skill the provider reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCommand {
    pub name: String,
    pub description: String,
    /// What the command takes after its name, such as `[file]`.
    pub hint: String,
    pub skill: bool,
}

/// A command Kiln runs itself rather than passing to the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Summarize the conversation in the provider session to free up context.
    Compact,
    /// Leave the provider session and start a fresh one in the same thread.
    Clear,
}

/// Kiln's commands, with what they do, in menu order.
const KILN: &[(&str, Kind, &str)] = &[
    ("goal", Kind::Goal, "Set a goal the agent works toward across turns"),
    ("compact", Kind::Compact, "Summarize the conversation to free up context"),
    ("clear", Kind::Clear, "Start a fresh session in this thread"),
    ("side", Kind::Side, "Open a side chat that continues from this thread"),
    ("btw", Kind::Side, "Same as /side"),
];

/// What `/side` and its alias `/btw` take: the first message of the side chat
/// typed after the command. `Some("")` is the command alone; `None` is any
/// other message.
pub fn side_chat(input: &str) -> Option<&str> {
    let input = input.trim();
    let rest = ["/side", "/btw"].iter().find_map(|name| {
        let head = input.get(..name.len()).filter(|head| head.eq_ignore_ascii_case(name))?;
        input.strip_prefix(head)
    })?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then(|| rest.trim())
}

/// Read a composer message as one of Kiln's commands; `None` when it is not one.
/// `/compact` followed by instructions goes to the provider, which can use them.
pub fn parse(input: &str) -> Option<Command> {
    match input.trim() {
        "/compact" => Some(Command::Compact),
        "/clear" => Some(Command::Clear),
        _ => None,
    }
}

/// What a row of the composer's menu is, which decides its icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Goal,
    GoalPause,
    GoalResume,
    GoalClear,
    Compact,
    Clear,
    Side,
    /// A command of the provider.
    Command,
    Skill,
}

/// One row of the composer's menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub kind: Kind,
    /// What replaces the text the menu completes.
    pub text: String,
    /// What the row shows, such as `/compact`.
    pub label: String,
    /// What the command takes after its name.
    pub hint: String,
    pub about: String,
}

/// What the provider understands as a mention of `skill` inside a message.
pub fn skill_reference(agent: Agent, skill: &str) -> String {
    match agent {
        Agent::Codex => format!("${skill} "),
        Agent::Claude | Agent::OpenCode | Agent::Antigravity | Agent::Acp(_) => format!("/{skill} "),
    }
}

/// The suggestions for a composer that starts with `/`, while its first word
/// is typed. After `/goal ` they are the goal's own words. Nothing is offered
/// once the text is a complete suggestion.
pub fn slash(typed: &str, agent: Agent, provider: &[ProviderCommand], skills: bool) -> Vec<Suggestion> {
    let typed = typed.trim_start();
    let Some(query) = typed.strip_prefix('/') else { return vec![] };
    if query.contains(char::is_whitespace) {
        if !agent.supports_goals() {
            return vec![];
        }
        return goal::suggestions(typed).into_iter()
            .map(|(text, about)| Suggestion {
                kind: match text.trim_end() {
                    "/goal pause" => Kind::GoalPause,
                    "/goal resume" => Kind::GoalResume,
                    "/goal clear" => Kind::GoalClear,
                    _ => Kind::Goal,
                },
                text: text.into(), label: text.trim_end().into(), hint: String::new(), about: about.into(),
            })
            .collect();
    }
    let kiln = KILN.iter()
        .filter(|&&(_, kind, _)| (kind != Kind::Goal || agent.supports_goals()) && (kind != Kind::Compact || agent.compacts()))
        .map(|&(name, kind, about)| Suggestion {
        kind,
        text: if matches!(name, "goal" | "side" | "btw") { format!("/{name} ") } else { format!("/{name}") },
        label: format!("/{name}"),
        hint: match name {
            "goal" => "<what to get done>".into(),
            "side" | "btw" => "<message>".into(),
            _ => String::new(),
        },
        about: about.into(),
    });
    let provider = provider.iter()
        .filter(|command| (skills || !command.skill) && !KILN.iter().any(|(name, kind, _)| {
            *name == command.name
                && (*kind != Kind::Goal || agent.supports_goals())
                && (*kind != Kind::Compact || agent.compacts())
        }))
        .map(|command| Suggestion {
            kind: if command.skill { Kind::Skill } else { Kind::Command },
            text: if command.skill { skill_reference(agent, &command.name) } else { format!("/{} ", command.name) },
            label: format!("/{}", command.name),
            hint: command.hint.clone(),
            about: command.description.clone(),
        });
    let rows: Vec<_> = kiln.chain(provider).collect();
    // A whole command is ready to send, even where a longer one starts with it.
    if rows.iter().any(|row| row.label[1..] == *query) {
        return vec![];
    }
    ranked(rows.into_iter(), query, |row| &row.label[1..])
}

/// The skills that complete `query`, the word after `$`.
pub fn skills(query: &str, agent: Agent, provider: &[ProviderCommand]) -> Vec<Suggestion> {
    let rows = provider.iter().filter(|command| command.skill).map(|command| Suggestion {
        kind: Kind::Skill,
        text: skill_reference(agent, &command.name),
        label: format!("${}", command.name),
        hint: String::new(),
        about: command.description.clone(),
    });
    ranked(rows, query, |row| &row.label[1..])
}

/// The row named `query`, then rows whose name starts with it, then those
/// that only contain it, in their given order within each group.
fn ranked(rows: impl Iterator<Item = Suggestion>, query: &str, name: impl Fn(&Suggestion) -> &str) -> Vec<Suggestion> {
    let query = query.to_lowercase();
    let (mut exact, mut first, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    for row in rows {
        let lower = name(&row).to_lowercase();
        if lower == query {
            exact.push(row);
        } else if lower.starts_with(&query) {
            first.push(row);
        } else if lower.contains(&query) {
            rest.push(row);
        }
    }
    exact.extend(first);
    exact.extend(rest);
    exact.truncate(LIMIT);
    exact
}

fn skill_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')
}

/// The `$word` the caret is in, as the range it covers and the word typed
/// before the caret. A `$` only starts one at the start of the text or after
/// a space, so prices and shell variables inside words are left alone.
pub fn skill_token(text: &str, caret: usize) -> Option<(Range<usize>, &str)> {
    let before = text.get(..caret)?;
    let start = before.rfind(|c: char| !skill_char(c))?;
    if !before[start..].starts_with('$') || before[..start].ends_with(|c: char| !c.is_whitespace()) {
        return None;
    }
    let after = &text[caret..];
    let end = caret + after.find(|c: char| !skill_char(c)).unwrap_or(after.len());
    Some((start..end, &text[start + 1..caret]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, skill: bool) -> ProviderCommand {
        ProviderCommand { name: name.into(), description: format!("About {name}"), hint: String::new(), skill }
    }

    fn labels(rows: Vec<Suggestion>) -> Vec<String> {
        rows.into_iter().map(|row| row.label).collect()
    }

    #[test]
    fn reads_kiln_commands() {
        assert_eq!(parse(" /compact "), Some(Command::Compact));
        assert_eq!(parse("/clear"), Some(Command::Clear));
        assert_eq!(parse("/compact keep the test results"), None);
        assert_eq!(parse("/clearly"), None);
    }

    #[test]
    fn reads_a_side_chat_command() {
        assert_eq!(side_chat("/side"), Some(""));
        assert_eq!(side_chat("/btw"), Some(""));
        assert_eq!(side_chat(" /BTW  why the cache? "), Some("why the cache?"));
        assert_eq!(side_chat("/side\nline one\nline two"), Some("line one\nline two"));
        assert_eq!(side_chat("/sidebar"), None);
        assert_eq!(side_chat("/btwx"), None);
        assert_eq!(side_chat("tell me /btw"), None);
    }

    #[test]
    fn filters_kiln_and_provider_commands_as_they_are_typed() {
        let provider = [command("context", false), command("compact", false), command("review", true)];
        assert_eq!(
            labels(slash("/", Agent::Claude, &provider, true)),
            ["/goal", "/compact", "/clear", "/side", "/btw", "/context", "/review"],
        );
        assert_eq!(labels(slash("/co", Agent::Claude, &provider, true)), ["/compact", "/context"]);
        // Containing the text ranks below starting with it.
        assert_eq!(labels(slash("/view", Agent::Claude, &provider, true)), ["/review"]);
        assert_eq!(labels(slash("/", Agent::Claude, &provider, false)), ["/goal", "/compact", "/clear", "/side", "/btw", "/context"]);
        assert!(slash("/compact", Agent::Claude, &provider, true).is_empty());
        // Enter sends a whole command rather than taking a longer one.
        let usage = [command("usage", false), command("usage-credits", false)];
        assert!(slash("/usage", Agent::Claude, &usage, true).is_empty());
        assert_eq!(labels(slash("/usa", Agent::Claude, &usage, true)), ["/usage", "/usage-credits"]);
        assert!(slash("hello /", Agent::Claude, &provider, true).is_empty());
    }

    #[test]
    fn goal_words_follow_the_goal_command() {
        assert_eq!(labels(slash("/goal p", Agent::Codex, &[], true)), ["/goal pause"]);
        assert_eq!(slash("/goal r", Agent::Codex, &[], true)[0].kind, Kind::GoalResume);
        assert!(slash("/context now", Agent::Claude, &[command("context", false)], true).is_empty());
    }

    #[test]
    fn a_skill_is_mentioned_the_way_its_provider_reads_it() {
        let provider = [command("review", true), command("usage", false)];
        let texts = |agent| skills("re", agent, &provider).into_iter().map(|row| row.text).collect::<Vec<_>>();
        assert_eq!(texts(Agent::Codex), ["$review "]);
        assert_eq!(texts(Agent::Claude), ["/review "]);
        assert_eq!(slash("/rev", Agent::Codex, &provider, true)[0].text, "$review ");
        assert_eq!(slash("/us", Agent::Codex, &provider, true)[0].kind, Kind::Command);
        assert_eq!(skills("re", Agent::Codex, &provider)[0].kind, Kind::Skill);
        // A whole skill name still offers its mention, ahead of longer names.
        let both = [command("review-pr", true), command("review", true)];
        assert_eq!(labels(skills("review", Agent::Claude, &both)), ["$review", "$review-pr"]);
    }

    #[test]
    fn finds_the_skill_word_at_the_caret() {
        assert_eq!(skill_token("$re", 3), Some((0..3, "re")));
        assert_eq!(skill_token("use $rev now", 8), Some((4..8, "rev")));
        assert_eq!(skill_token("use $review now", 6), Some((4..11, "r")));
        assert_eq!(skill_token("costs a$b", 9), None);
        assert_eq!(skill_token("no skill", 8), None);
        assert_eq!(skill_token("$", 1), Some((0..1, "")));
    }
}
