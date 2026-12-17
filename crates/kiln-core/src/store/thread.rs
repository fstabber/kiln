use super::agent::{Agent, Effort, ModelChoice, OptionRole, ProviderOption};
use super::message::{Attachment, Message, Prompt, Quote, Role};
use crate::checkout::Checkout;
use crate::goal::{Goal, GoalState};
use crate::policy::{Grant, PermissionMode, Policy};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// What resuming a stopped thread says to its agent, and shows in the thread.
pub const CONTINUE_PROMPT: &str = "Continue working on my last request.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Running,
    NeedsInput,
    Idle,
    Stopped,
    /// A response interrupted by closing Kiln.
    Paused,
}

pub const NEW_THREAD_TITLE: &str = "New thread";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Thread {
    /// Stable across deletes, so a running turn never points at the wrong thread.
    #[serde(default)]
    pub id: u64,
    pub title: String,
    /// The user chose the title, so the agent does not rename the thread.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_locked: bool,
    #[serde(default)]
    pub agent: Agent,
    /// Model requested for the next turn; `None` means the agent's default model.
    #[serde(default)]
    pub model: Option<String>,
    /// Reasoning level requested for the next turn; `None` means the agent's
    /// default level.
    #[serde(default)]
    pub effort: Option<Effort>,
    /// Model the agent reported for its most recent turn.
    #[serde(default)]
    pub reported_model: Option<String>,
    /// Models the provider advertised for this thread, when it does so at runtime.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<ModelChoice>,
    /// Settings besides the model the provider advertised for this thread.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ProviderOption>,
    /// Values the user chose for those settings, by option id, applied
    /// before each turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub option_values: Vec<(String, String)>,
    pub status: Status,
    #[serde(default)]
    pub permission_mode: PermissionMode,
    pub policy: Policy,
    /// Requests the user chose to always allow in this thread.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<Grant>,
    pub messages: Vec<Message>,
    /// Provider session id, used to resume the conversation.
    pub session_id: Option<String>,
    /// Last activity in Unix seconds; 0 when unknown.
    #[serde(default)]
    pub updated_at: u64,
    /// The user set the thread aside as done with.
    #[serde(default)]
    pub settled: bool,
    /// What the user typed in the composer and has not sent yet.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub draft: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_attachments: Vec<Attachment>,
    /// Text cited from the conversation for the next message.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_quotes: Vec<Quote>,
    /// Where the thread's turns run.
    #[serde(default, skip_serializing_if = "is_project_checkout")]
    pub checkout: Checkout,
    /// The thread changed checkout or provider, so the next turn starts a new session
    /// and recaps the conversation to it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handoff: bool,
    /// Follow-ups saved during a turn, sent in order once a turn ends well.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub queue: Vec<Prompt>,
    /// A turn ended while the thread was out of view, and its result has not
    /// been seen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
    /// Place among the pinned threads, lowest first; `None` when not pinned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<u32>,
    /// How full the provider session's context was after its last turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
    /// The standing objective the agent keeps working toward across turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
    /// The thread this one is a side chat of. A side chat is a thread of its own
    /// that continues from its parent's conversation; it stays out of the sidebar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_of: Option<u64>,
    /// The provider session whose copy the first turn starts from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_from: Option<String>,
    /// The parent's conversation up to the side chat's start, for a provider that
    /// cannot copy a session. The first turn recaps it, and it is dropped after.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited: Vec<Message>,
    /// The pull request the thread's work went into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<crate::pull_request::PullRequest>,
    /// Subscription windows that interrupted this thread.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subscription_limits: Vec<crate::usage::SubscriptionLimit>,
    /// The most recent recorded turn diffs for this thread.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_changes: Vec<crate::TurnChanges>,
}

/// Tokens in a provider session's context, as the provider last reported them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub used: u64,
    /// The model's context window; `None` when the provider did not say.
    pub window: Option<u64>,
    /// Where the provider compacts on its own; `None` when it does not.
    pub compact_at: Option<u64>,
    /// Of the last request's input, how much was read from the prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached: Option<u64>,
    /// What the last response added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    /// What the context holds, by kind, when the provider breaks it down.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<(String, u64)>,
}

impl ContextUsage {
    /// Whether the next turn will likely begin by compacting the context:
    /// it is past, or within a tenth of, the point where the provider compacts.
    pub fn compacts_next_turn(&self) -> bool {
        self.compact_at.is_some_and(|at| self.used >= at - at / 10)
    }

    /// Share of the window in use, in whole percent.
    pub fn percent(&self) -> Option<u64> {
        self.window.filter(|w| *w > 0).map(|w| (self.used.saturating_mul(100) / w).min(100))
    }
}

fn is_project_checkout(checkout: &Checkout) -> bool {
    *checkout == Checkout::Project
}

impl Thread {
    pub(super) fn new(id: u64, agent: Agent, now: u64) -> Self {
        Self {
            id,
            title: NEW_THREAD_TITLE.into(),
            title_locked: false,
            agent,
            model: None,
            effort: None,
            reported_model: None,
            choices: vec![],
            options: vec![],
            option_values: vec![],
            status: Status::Idle,
            permission_mode: PermissionMode::default(),
            policy: Policy::default(),
            grants: vec![],
            messages: vec![],
            session_id: None,
            updated_at: now,
            settled: false,
            draft: String::new(),
            draft_attachments: vec![],
            draft_quotes: vec![],
            checkout: Checkout::Project,
            handoff: false,
            queue: vec![],
            unread: false,
            pin: None,
            context: None,
            goal: None,
            side_of: None,
            fork_from: None,
            inherited: vec![],
            pull_request: None,
            subscription_limits: Vec::new(),
            turn_changes: Vec::new(),
        }
    }

    /// Give the thread a title of the user's choosing, which automatic naming
    /// then leaves alone. An empty title is refused.
    pub fn rename(&mut self, title: &str) -> bool {
        let Some(title) = crate::title::clean(title) else { return false };
        self.title = title;
        self.title_locked = true;
        true
    }

    /// Take the agent's title, unless the user chose one.
    pub fn name_by_agent(&mut self, title: String) {
        if !self.title_locked {
            self.title = title;
        }
    }

    /// Name the thread from its first message, as a thread is named before its
    /// agent answers, and hand naming back to the agent.
    pub fn reset_title(&mut self) {
        self.title_locked = false;
        let first = self.messages.iter().find(|m| m.role == Role::User);
        if let Some(label) = first.and_then(|m| crate::title::clean(&m.body)) {
            self.title = label.chars().take(40).collect();
        }
    }

    /// Run later turns in `checkout`. The provider session belongs to the old
    /// folder, so the next turn starts a new one.
    pub fn move_to(&mut self, checkout: Checkout) {
        self.checkout = checkout;
        self.session_id = None;
        self.context = None;
        self.choices.clear();
        self.fork_from = None;
        self.handoff = !self.messages.is_empty() || !self.inherited.is_empty();
    }

    /// After a turn: an ACP agent that kept no session it can pick up again
    /// gets the conversation as a recap with the next turn.
    pub fn hand_off_without_session(&mut self) {
        if matches!(self.agent, Agent::Acp(_)) && self.session_id.is_none() && !self.messages.is_empty() {
            self.handoff = true;
        }
    }

    /// The value option `id` has for the next turn: the user's choice while
    /// the provider still offers it, else the provider's current value.
    pub fn option_value(&self, id: &str) -> Option<&str> {
        let option = self.options.iter().find(|option| option.id == id)?;
        self.option_values.iter()
            .find(|(known, value)| known == id && option.accepts(value))
            .map_or(Some(option.current.as_str()), |(_, value)| Some(value.as_str()))
    }

    /// The user's choices the provider still offers, to apply before a turn.
    pub fn chosen_options(&self) -> Vec<(String, String)> {
        self.option_values.iter()
            .filter(|(id, value)| self.options.iter().any(|option| &option.id == id && option.accepts(value)))
            .cloned()
            .collect()
    }

    /// The provider option that sets how much the model reasons, if any.
    pub fn reasoning_option(&self) -> Option<&ProviderOption> {
        self.options.iter().find(|option| option.role == Some(OptionRole::Reasoning))
    }

    /// Model the next turn runs with.
    pub fn model(&self) -> &str {
        self.model.as_deref().unwrap_or(self.agent.default_model())
    }

    /// The model to highlight in the picker. Antigravity can follow the CLI's
    /// selection while still showing which model it reported for the session.
    pub fn display_model(&self) -> &str {
        let model = self.model();
        if self.agent.follows_agent_model() && model == self.agent.default_model() {
            if let Some(reported) = self.reported_model.as_deref()
                .filter(|&id| self.choices.iter().any(|choice| choice.id == id))
            {
                return reported;
            }
        }
        model
    }

    /// Display name for the model the next turn runs with.
    pub fn model_name(&self) -> &str {
        let model = self.display_model();
        self.choices
            .iter()
            .find(|choice| choice.id == model)
            .map_or_else(|| self.agent.model_name(model), |choice| choice.name.as_str())
    }

    /// Reasoning level the next turn runs with.
    pub fn effort(&self) -> Effort {
        self.effort.filter(|effort| self.agent.efforts(self.model()).contains(effort))
            .unwrap_or(self.agent.default_effort())
    }

    pub fn can_change_agent(&self) -> bool {
        self.status == Status::Idle && self.messages.is_empty()
            && self.session_id.is_none()
    }

    /// Nothing was sent or typed, so leaving the thread loses nothing.
    pub fn is_untouched(&self) -> bool {
        self.can_change_agent() && self.draft.trim().is_empty() && self.draft_attachments.is_empty()
            && self.draft_quotes.is_empty()
    }

    /// What a side chat is called until the user renames it.
    pub const SIDE_CHAT_TITLE: &str = "Side chat";

    /// What a side chat's first turn is told, so it answers rather than carries on.
    pub const SIDE_CHAT_NOTE: &str = "<kiln-context>\nYou are in a side chat beside the main thread. \
        The main thread may still be running in the same checkout. Answer the user's messages; do not \
        continue or redo the main thread's task.\n</kiln-context>";

    /// Fold the provider's report of the goal into the thread, saying what changed.
    pub fn apply_goal(&mut self, new: Option<Goal>, now: u64) {
        if self.goal == new {
            return;
        }
        // Another check of the same goal changes the count, not the story.
        if let (Some(old), Some(goal)) = (&self.goal, &new) {
            if old.text == goal.text && old.state == goal.state {
                self.goal = new;
                return;
            }
        }
        let note = match (&self.goal, &new) {
            (None, None) => return,
            (_, None) => "Goal cleared".to_string(),
            (Some(old), Some(goal)) if old.text == goal.text => match goal.state {
                GoalState::Active => "Goal resumed".to_string(),
                GoalState::Paused => "Goal paused".to_string(),
                GoalState::Achieved => format!("Goal achieved: {}", goal.text),
            },
            (_, Some(goal)) => match goal.state {
                GoalState::Achieved => format!("Goal achieved: {}", goal.text),
                _ => format!("Goal set: {}", goal.text),
            },
        };
        self.goal = new;
        self.messages.push(Message::notice(note).at(now));
    }

    /// A Codex or OpenCode turn that ends without the goal being met leaves it
    /// waiting for the user. Claude keeps its goal set and checks it again
    /// after the next message.
    pub fn pause_goal_after_stop(&mut self, now: u64) {
        if self.agent == Agent::Claude {
            return;
        }
        if let Some(goal) = self.goal.as_mut().filter(|goal| goal.is_active()) {
            goal.state = GoalState::Paused;
            self.messages.push(Message::notice("Goal paused").at(now));
        }
    }

    /// The conversation a recap hands to a new provider session: what a side
    /// chat inherited from its parent, then its own messages.
    pub fn recap_messages(&self) -> Vec<Message> {
        self.inherited.iter().chain(&self.messages).cloned().collect()
    }

    /// Record activity at `now`, which makes a settled thread active again.
    pub fn touch(&mut self, now: u64) {
        self.updated_at = now;
        self.settled = false;
    }

    /// What the transcript shows where `/clear` started a fresh session.
    pub const CLEARED: &str = "New session. The agent does not see the messages above.";

    /// Leave the provider session, so the next turn starts a fresh one with
    /// none of the conversation. The transcript keeps it, below a divider.
    /// What the old session held, its goal and how full it was, goes with it.
    pub fn clear_session(&mut self, now: u64) {
        self.session_id = None;
        self.fork_from = None;
        self.inherited.clear();
        self.handoff = false;
        self.context = None;
        self.goal = None;
        self.messages.push(Message::notice(Self::CLEARED).at(now));
        self.touch(now);
    }

    /// Whether nothing is running, so nothing can be waiting for the user.
    pub fn can_settle(&self) -> bool {
        self.status != Status::Running
    }

    /// Set the thread aside, which also dismisses a failed turn. Refused while
    /// the thread still needs attention.
    pub fn settle(&mut self) -> bool {
        if !self.can_settle() {
            return false;
        }
        self.status = Status::Idle;
        self.settled = true;
        true
    }

    /// Count time the agent ran toward the latest user message. A resumed
    /// turn adds to it.
    pub fn record_work(&mut self, ran: Duration) {
        if let Some(m) = self.messages.iter_mut().rev().find(|m| m.role == Role::User) {
            let ms = u64::try_from(ran.as_millis()).unwrap_or(u64::MAX);
            m.worked_ms = m.worked_ms.saturating_add(ms);
        }
    }

    /// Save a follow-up for after the running turn. Blank text is ignored.
    pub fn enqueue(&mut self, prompt: Prompt) -> bool {
        if prompt.is_empty() {
            return false;
        }
        self.queue.push(prompt);
        true
    }

    /// Take the next queued follow-up, but only when the last turn ended well.
    /// A failed, stopped, or still running turn keeps the queue for the user.
    pub fn next_queued(&mut self) -> Option<Prompt> {
        (self.status == Status::Idle && !self.queue.is_empty()).then(|| self.queue.remove(0))
    }

    /// End a turn the user stopped.
    pub fn stop_turn(&mut self) {
        self.status = Status::Stopped;
        self.messages.push(Message::notice("Stopped"));
    }

    /// Ask the provider session to carry on, or send the latest request again
    /// if the turn stopped before there was a session to resume.
    pub fn resume_prompt(&self) -> Option<Prompt> {
        if !matches!(self.status, Status::Stopped | Status::NeedsInput | Status::Paused) {
            return None;
        }
        let request = self.retry_prompt()?;
        Some(if self.session_id.is_some() {
            Prompt { body: CONTINUE_PROMPT.into(), attachments: vec![], quotes: vec![] }
        } else {
            request
        })
    }
    /// Keep the original request and attachments available for an explicit retry.
    pub fn retry_prompt(&self) -> Option<Prompt> {
        let request = self.messages.iter().rev()
            .find(|m| m.role == Role::User && m.body != CONTINUE_PROMPT)?;
        Some(Prompt { body: request.body.clone(), attachments: request.attachments.clone(), quotes: request.quotes.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::{Agent, ContextUsage, Message, Thread};

    #[test]
    fn warns_within_a_tenth_of_the_compaction_point() {
        let usage = |used| ContextUsage { used, window: Some(200_000), compact_at: Some(167_000), ..Default::default() };
        assert!(!usage(150_000).compacts_next_turn());
        assert!(usage(150_300).compacts_next_turn());
        assert!(usage(180_000).compacts_next_turn());
        assert_eq!(usage(180_000).percent(), Some(90));
        let manual = ContextUsage { compact_at: None, ..usage(199_000) };
        assert!(!manual.compacts_next_turn());
    }

    #[test]
    fn clearing_starts_a_fresh_session_below_a_divider() {
        let mut thread = Thread::new(1, Agent::Codex, 0);
        thread.messages.push(Message::user("Hello"));
        thread.session_id = Some("session".into());
        thread.handoff = true;
        thread.context = Some(ContextUsage { used: 10, ..Default::default() });
        thread.goal = Some(crate::goal::Goal::new("Ship it".into()));
        thread.clear_session(5);
        assert_eq!((thread.session_id.as_deref(), thread.handoff), (None, false));
        assert!(thread.context.is_none() && thread.goal.is_none());
        assert_eq!(thread.messages.len(), 2);
        assert_eq!(thread.messages[1].body, Thread::CLEARED);
    }

    #[test]
    fn a_chosen_title_is_kept_until_naming_is_reset() {
        let mut thread = Thread::new(1, Agent::Claude, 0);
        thread.messages.push(Message::user("Fix the login redirect"));
        assert!(!thread.rename("   "));
        assert_eq!((thread.title.as_str(), thread.title_locked), ("New thread", false));
        assert!(thread.rename("  My   title "));
        assert_eq!(thread.title, "My title");
        thread.name_by_agent("Agent title".into());
        assert_eq!(thread.title, "My title");
        thread.reset_title();
        assert_eq!((thread.title.as_str(), thread.title_locked), ("Fix the login redirect", false));
        thread.name_by_agent("Agent title".into());
        assert_eq!(thread.title, "Agent title");
    }
}
