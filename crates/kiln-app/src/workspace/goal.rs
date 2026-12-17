//! The thread's standing goal. It lives in the provider: `/goal` goes to the
//! agent's own goal feature, and the goal shown above the composer is the state
//! the provider reports.
use super::{centered, Run, Workspace};
use crate::tooltip::tip;
use crate::{assets, media, workspace::sidebar::now};
use gpui::{div, prelude::*, px, Context, FontWeight, IntoElement};
use kiln_core::goal::{self, Command, Goal, GoalState};
use kiln_core::{Agent, Message, Prompt, Status, Thread, NEW_THREAD_TITLE};

impl Workspace {
    /// Run a `/goal` command typed in the composer or pressed on the goal.
    pub(super) fn goal_command(&mut self, id: u64, command: Command, cx: &mut Context<Self>) {
        let notice = self.try_goal_command(id, command, false, cx).err();
        if let (Some(note), Some(thread)) = (notice, self.store.thread_mut(id)) {
            thread.messages.push(Message::notice(note).at(now()));
        }
        self.views.remove(&id);
        self.save();
        cx.notify();
    }

    /// Hand a command to the provider; the reason it could not is the error.
    pub(super) fn try_goal_command(
        &mut self, id: u64, command: Command, queued: bool, cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let running = self.turns.contains_key(&id);
        let thread = self.store.thread(id).ok_or("")?;
        let command = goal::prepare(thread.agent, thread.goal.as_ref(), thread.handoff, command)?;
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
                goal::change_locally(&mut thread.goal, &command);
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
        let typed = goal::typed(&command);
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
            Agent::Claude | Agent::OpenCode | Agent::Antigravity | Agent::Acp(_) => Prompt { body: typed, attachments: vec![], quotes: vec![] },
            Agent::Codex => Prompt::default(),
        };
        self.launch(id, dir.map(|dir| (dir, prompt)), Run::Goal(command), cx);
        Ok(())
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
