//! The thread's standing goal: the `/goal` command, turns Kiln starts while it
//! is active, and the strip that shows it above the composer.
use super::{centered, Workspace, MENU_ROW_HEIGHT};
use crate::tooltip::tip;
use crate::{assets, workspace::sidebar::now};
use gpui::{anchored, deferred, div, prelude::*, px, Anchor, Context, Focusable, FontWeight, IntoElement, Window};
use kiln_core::goal::{self, Command, Goal, GoalState, Report, MAX_AUTO_TURNS};
use kiln_core::{Message, Prompt, Status, Thread};

impl Workspace {
    /// Run a `/goal` command typed in the composer. A new goal returns the
    /// prompt that starts work on it; the other commands finish here.
    pub(super) fn goal_command(&mut self, id: u64, command: Command, cx: &mut Context<Self>) -> Option<Prompt> {
        let thread = self.store.thread_mut(id)?;
        let prompt = match command {
            Command::Show => {
                let note = thread.goal.as_ref().map_or_else(
                    || "No goal is set. Use /goal followed by what you want done.".to_string(),
                    Goal::summary,
                );
                thread.messages.push(Message::notice(note).at(now()));
                None
            }
            Command::Set(text) => {
                let body = format!("Work toward this goal: {text}");
                thread.goal = Some(Goal::new(text));
                Some(Prompt { body, attachments: vec![] })
            }
            Command::Pause => {
                if let Some(goal) = thread.goal.as_mut().filter(|goal| goal.is_active()) {
                    goal.state = GoalState::Paused;
                    thread.messages.push(Message::notice("Goal paused").at(now()));
                }
                None
            }
            Command::Resume => {
                self.resume_goal(id, cx);
                None
            }
            Command::Clear => {
                if thread.goal.take().is_some() {
                    thread.messages.push(Message::notice("Goal cleared").at(now()));
                }
                None
            }
        };
        self.save();
        cx.notify();
        prompt
    }

    /// Make a paused goal active again and carry on toward it.
    pub(super) fn resume_goal(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        let Some(goal) = thread.goal.as_mut().filter(|goal| goal.state == GoalState::Paused) else { return };
        goal.state = GoalState::Active;
        goal.auto_turns = 0;
        goal.briefed = false;
        let body = goal::continue_prompt(goal);
        thread.messages.push(Message::notice("Goal resumed").at(now()));
        if thread.status != Status::Running {
            self.send(id, Prompt { body, attachments: vec![] }, cx);
        }
        self.save();
        cx.notify();
    }

    /// After a turn ended well, start the next one toward an active goal.
    /// A goal that has taken many turns without the user is paused instead.
    pub(super) fn continue_goal(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(thread) = self.store.thread_mut(id) else { return false };
        if thread.status != Status::Idle {
            return false;
        }
        let Some(goal) = thread.goal.as_mut().filter(|goal| goal.is_active()) else { return false };
        if goal.auto_turns >= MAX_AUTO_TURNS {
            goal.state = GoalState::Paused;
            thread.messages.push(Message::notice(format!(
                "Goal paused after {MAX_AUTO_TURNS} turns on its own. Resume it to carry on."
            )).at(now()));
            return false;
        }
        goal.auto_turns += 1;
        let body = goal::continue_prompt(goal);
        self.send(id, Prompt { body, attachments: vec![] }, cx);
        true
    }

    /// The goal as the agent reported it in a reply.
    pub(super) fn apply_goal_reports(thread: &mut Thread, reports: Vec<Report>) {
        for report in reports {
            let note = match report {
                // The agent never replaces a goal that is still in force.
                Report::Set(text) if !thread.goal.as_ref().is_some_and(Goal::is_open) => {
                    let note = format!("Goal set: {text}");
                    thread.goal = Some(Goal { briefed: true, ..Goal::new(text) });
                    note
                }
                Report::Done => match thread.goal.as_mut().filter(|goal| goal.is_open()) {
                    Some(goal) => {
                        goal.state = GoalState::Achieved;
                        format!("Goal achieved: {}", goal.text)
                    }
                    None => continue,
                },
                Report::Pause => match thread.goal.as_mut().filter(|goal| goal.is_active()) {
                    Some(goal) => {
                        goal.state = GoalState::Paused;
                        "Goal paused: the agent needs your input. Reply, then /goal resume.".to_string()
                    }
                    None => continue,
                },
                Report::Set(_) => continue,
            };
            thread.messages.push(Message::notice(note).at(now()));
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
        self.input.update(cx, |input, cx| input.set_text(text, cx));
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
            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(theme.text)
                .child(goal.text.clone()))
            .when(goal.state == GoalState::Active, |d| {
                d.child(button("goal-pause", assets::Icon::Pause, "Pause the goal")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.goal_command(id, Command::Pause, cx);
                    })))
            })
            .when(goal.state == GoalState::Paused, |d| {
                d.child(button("goal-resume", assets::Icon::Play, "Resume the goal")
                    .on_click(cx.listener(move |this, _, _, cx| this.resume_goal(id, cx))))
            })
            .child(button("goal-clear", assets::Icon::X, "Clear the goal")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.goal_command(id, Command::Clear, cx);
                })));
        col.child(centered(panel).flex_shrink_0())
    }
}
