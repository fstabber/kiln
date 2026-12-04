//! The thread's standing goal. It lives in the provider: `/goal` goes to the
//! agent's own goal feature, and the goal shown above the composer is the state
//! the provider reports.
use super::{centered, Run, Workspace, MENU_ROW_HEIGHT};
use crate::tooltip::tip;
use crate::{assets, media, workspace::sidebar::now};
use gpui::{anchored, deferred, div, prelude::*, px, Anchor, Context, Focusable, FontWeight, IntoElement, Window};
use kiln_core::goal::{self, Command, Goal, GoalState};
use kiln_core::{Agent, Message, Prompt, Status, Thread, NEW_THREAD_TITLE};

impl Workspace {
    /// Run a `/goal` command typed in the composer or pressed on the goal.
    pub(super) fn goal_command(&mut self, id: u64, command: Command, cx: &mut Context<Self>) {
        let notice = self.try_goal_command(id, command, false, cx).err();
        if let (Some(note), Some(thread)) = (notice, self.store.thread_mut(id)) {
            thread.messages.push(Message::notice(note).at(now()));
        }
        self.transcript_thread = None;
        self.save();
        cx.notify();
    }

    /// Hand a command to the provider; the reason it could not is the error.
    pub(super) fn try_goal_command(
        &mut self, id: u64, command: Command, queued: bool, cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let running = self.turns.contains_key(&id);
        let thread = self.store.thread(id).ok_or("")?;
        let agent = thread.agent;
        let goal = thread.goal.clone();
        if command == Command::Show {
            return Err(goal.as_ref().map_or_else(
                || "No goal is set. Use /goal followed by what you want done.".to_string(),
                Goal::summary,
            ));
        }
        if thread.handoff {
            return Err("Send a message first so the new agent has the conversation, then set the goal.".into());
        }
        // Claude holds a goal until it is met or cleared. It cannot pause one, so
        // a paused goal is resumed by setting it again.
        let command = match (agent, command) {
            (Agent::Claude, Command::Pause) => {
                return Err("Claude cannot pause a goal. Use /goal clear to end it.".into());
            }
            (Agent::Claude, Command::Resume) => match goal.as_ref().filter(|goal| goal.state == GoalState::Paused) {
                Some(goal) => Command::Set(goal.text.clone()),
                None => return Err("There is no paused goal to resume.".into()),
            },
            (_, Command::Resume) if !goal.as_ref().is_some_and(|goal| goal.state == GoalState::Paused) => {
                return Err("There is no paused goal to resume.".into());
            }
            (_, Command::Pause) if !goal.as_ref().is_some_and(Goal::is_active) => {
                return Err("The goal is not active.".into());
            }
            (_, Command::Clear) if goal.is_none() => return Err("No goal is set.".into()),
            (_, command) => command,
        };
        if running {
            // A goal command cannot join a turn as guidance, except for Codex
            // changing the goal it is working on.
            let client = self.turns.get(&id).map(|turn| turn.client.clone());
            return match (&command, client) {
                (Command::Pause | Command::Resume | Command::Clear, Some(client)) => {
                    let sent = if queued { client.queued_goal(&command) } else { client.goal(&command) };
                    sent.map_err(|e| format!("Could not change the goal: {e}"))
                }
                _ => Err("Wait for the turn to finish, or stop it, before setting a goal.".into()),
            };
        }
        let known = thread.session_id.is_some();
        match command {
            Command::Set(text) => self.start_goal(id, Command::Set(text), cx),
            // Nothing in the provider to change before its first turn.
            Command::Pause | Command::Resume | Command::Clear if !known => {
                let thread = self.store.thread_mut(id).ok_or("")?;
                match command {
                    Command::Clear => thread.goal = None,
                    Command::Pause => thread.goal.iter_mut().for_each(|goal| goal.state = GoalState::Paused),
                    _ => thread.goal.iter_mut().for_each(|goal| goal.state = GoalState::Active),
                }
                Ok(())
            }
            command => self.start_goal(id, command, cx),
        }
    }

    /// Run a goal command in a turn of its own. The provider gets it as it is
    /// typed, with none of Kiln's notes ahead of it, or it is no command.
    fn start_goal(&mut self, id: u64, command: Command, cx: &mut Context<Self>) -> Result<(), String> {
        let project_dir = self.store.project_dir_of(id);
        let scratch_dir = self.scratch_dir(id);
        let checkout = self.checkout_dir(id);
        let thread = self.store.thread_mut(id).ok_or("")?;
        let dir = match project_dir {
            Some(project) => Ok(thread.checkout.dir(&project).to_path_buf()),
            None => media::scratch_root(&scratch_dir).ok_or_else(|| format!(
                "Could not open the thread's scratch directory at {}.", scratch_dir.display()
            )),
        };
        let typed = match &command {
            Command::Set(text) => format!("/goal {text}"),
            Command::Clear => "/goal clear".to_string(),
            Command::Pause => "/goal pause".to_string(),
            Command::Resume => "/goal resume".to_string(),
            Command::Show => String::new(),
        };
        if let Command::Set(text) = &command {
            if thread.title == NEW_THREAD_TITLE {
                thread.title = text.chars().take(40).collect();
            }
            let mut message = Message::user(typed.clone()).at(now());
            message.checkout_dir = checkout;
            thread.messages.push(message);
            thread.goal = Some(Goal::new(text.clone()));
        }
        thread.status = Status::Running;
        thread.touch(now());
        let prompt = match thread.agent {
            Agent::Claude | Agent::OpenCode => Prompt { body: typed, attachments: vec![] },
            Agent::Codex => Prompt::default(),
        };
        self.launch(id, dir.map(|dir| (dir, prompt)), Run::Goal(command), cx);
        Ok(())
    }

    /// Fold the provider's report of the goal into the thread, saying what changed.
    pub(super) fn apply_goal(thread: &mut Thread, new: Option<Goal>) {
        if thread.goal == new {
            return;
        }
        // Another check of the same goal changes the count, not the story.
        if let (Some(old), Some(goal)) = (&thread.goal, &new) {
            if old.text == goal.text && old.state == goal.state {
                thread.goal = new;
                return;
            }
        }
        let note = match (&thread.goal, &new) {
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
        thread.goal = new;
        thread.messages.push(Message::notice(note).at(now()));
    }

    /// A Codex turn that ends without the goal being met leaves it waiting for
    /// the user. Claude keeps its goal set and checks it again after the next message.
    pub(super) fn pause_goal_after_stop(thread: &mut Thread) {
        if thread.agent == Agent::Claude {
            return;
        }
        if let Some(goal) = thread.goal.as_mut().filter(|goal| goal.is_active()) {
            goal.state = GoalState::Paused;
            thread.messages.push(Message::notice("Goal paused").at(now()));
        }
    }

    /// The commands that complete what the composer holds, when it holds a
    /// slash command and the user has not dismissed them.
    pub(super) fn slash_suggestions(&self, window: &Window, cx: &Context<Self>) -> Vec<(&'static str, &'static str)> {
        let input = self.input.read(cx);
        // The hidden preview window is never focused.
        let focused = cfg!(feature = "preview") || input.focus_handle(cx).is_focused(window);
        if self.menu.is_some() || !focused
            || self.dismissed_slash.as_deref() == Some(input.text())
        {
            return vec![];
        }
        goal::suggestions(input.text())
    }

    /// Put a suggested command in the composer.
    pub(super) fn choose_slash(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.replace_text(text, cx));
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn slash_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let suggestions = self.slash_suggestions(window, cx);
        if suggestions.is_empty() {
            return None;
        }
        let theme = self.theme;
        let width = (window.viewport_size().width - px(328.)).clamp(px(160.), px(440.));
        let menu = self.menu_surface("slash-suggestions").w(width).children(
            suggestions.into_iter().enumerate().map(|(i, (text, about))| {
                div().id(("slash-suggestion", i)).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT))
                    .px_2().rounded_md().text_sm().cursor_pointer()
                    .hover(|d| d.bg(theme.hover))
                    .child(div().flex_shrink_0().child(text.trim_end().to_string()))
                    .child(div().min_w_0().truncate().text_xs().text_color(theme.muted).child(about))
                    .when(i == 0, |row| {
                        row.bg(theme.hover).child(
                            div().ml_auto().flex_shrink_0().text_xs().text_color(theme.muted).child("Tab"),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.choose_slash(text, window, cx)))
            }),
        );
        Some(div().absolute().top_0().left_0().child(
            deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window().child(menu.mb_2()))
                .with_priority(2),
        ))
    }

    /// The goal, shown above the composer with the ways to change it.
    pub(super) fn goal_panel(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let id = thread.id;
        let col = div().flex().flex_col().flex_shrink_0().gap_1().px_6();
        let Some(goal) = &thread.goal else { return col };
        let (mark, label) = match goal.state {
            GoalState::Active => (assets::Icon::Target, "Goal"),
            GoalState::Paused => (assets::Icon::Pause, "Goal · paused"),
            GoalState::Achieved => (assets::Icon::Check, "Goal · achieved"),
        };
        let label = match goal.checks {
            0 => label.to_string(),
            1 => format!("{label} · 1 check"),
            checks => format!("{label} · {checks} checks"),
        };
        // The latest check's verdict, or the whole goal where it is cut short.
        let hover = goal.last_check.clone().unwrap_or_else(|| goal.text.clone());
        let button = |key: &'static str, mark: assets::Icon, label: &'static str| {
            div().id(key).flex().flex_shrink_0().items_center().justify_center().size(px(22.))
                .rounded_md().text_color(theme.muted).cursor_pointer()
                .hover(|h| h.bg(theme.hover).text_color(theme.text))
                .tooltip(tip(label, theme))
                .child(assets::icon(mark, 14.))
        };
        let panel = div().flex().items_center().gap_2().w_full().py_1().px_2().rounded(px(12.))
            .bg(theme.card).border_1().border_color(theme.border)
            .child(div().text_color(theme.muted).child(assets::icon(mark, 14.)))
            .child(div().flex_shrink_0().text_xs().font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted).child(label))
            .child(div().id("goal-text").flex_1().min_w_0().truncate().text_sm().text_color(theme.text)
                .tooltip(tip(hover, theme))
                .child(goal.text.clone()))
            .when(goal.state == GoalState::Active && thread.agent != Agent::Claude, |d| {
                d.child(button("goal-pause", assets::Icon::Pause, "Pause the goal")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.goal_command(id, Command::Pause, cx);
                    })))
            })
            .when(goal.state == GoalState::Paused, |d| {
                d.child(button("goal-resume", assets::Icon::Play, "Resume the goal")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.goal_command(id, Command::Resume, cx);
                    })))
            })
            .child(button("goal-clear", assets::Icon::X, "Clear the goal")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.goal_command(id, Command::Clear, cx);
                })));
        col.child(centered(panel).flex_shrink_0())
    }
}
