use super::*;
use kiln_agent::changes::Destination;
use kiln_agent::{claude, codex, opencode, AgentEvent};
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::Agent;
use std::time::Duration;

#[derive(Default)]
pub(super) struct Handoff {
    form: Option<Form>,
    feedback: Option<Result<String, String>>,
    lookup: Option<Task<()>>,
    action: Option<Task<()>>,
    /// The agent is writing the commit message for an empty message box.
    drafting: bool,
}

impl Handoff {
    pub(super) fn clear(&mut self) {
        self.form = None;
        self.feedback = None;
        self.lookup = None;
    }
}

enum Form {
    Commit {
        input: Entity<TextInput>,
        checkout: CheckoutStatus,
        fingerprint: u64,
        file_count: usize,
        totals: (usize, usize),
    },
    Transfer {
        hash: String,
        subject: String,
        destinations: Option<Vec<Destination>>,
        selected: Option<usize>,
    },
}

struct ActionResult {
    message: String,
    review_commit: Option<String>,
}

impl Workspace {
    fn is_selected_worktree(&self) -> bool {
        self.selected
            .and_then(|id| self.store.thread(id))
            .is_some_and(|thread| matches!(thread.checkout, Checkout::Worktree { .. }))
    }

    fn git_checkout_in_use(&self, path: &std::path::Path) -> bool {
        self.turns
            .keys()
            .any(|id| self.checkout_dir(*id).is_some_and(|dir| dir == path))
    }

    fn open_commit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = &mut self.changes;
        let Some(checkout) = changes.checkout.clone() else {
            return;
        };
        let input = cx.new(|cx| {
            TextInput::new("Leave empty to generate a message", window, cx).with_tab_stop()
        });
        cx.subscribe(&input, |this, _, event, cx| {
            if matches!(event, InputEvent::Submit) {
                this.confirm_git_action(cx);
            }
            cx.notify();
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);
        changes.handoff.clear();
        changes.handoff.form = Some(Form::Commit {
            input,
            checkout,
            fingerprint: git::review_fingerprint(&changes.files),
            file_count: changes.files.len(),
            totals: changes.totals(),
        });
        cx.notify();
    }

    fn open_transfer_form(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Comparison::Commit(hash)) =
            (self.changes.root.clone(), &self.changes.comparison)
        else {
            return;
        };
        let hash = hash.clone();
        let subject = self
            .changes
            .status
            .commits
            .iter()
            .find(|(commit, _)| commit == &hash)
            .map(|(_, subject)| subject.clone())
            .unwrap_or_default();
        self.changes.handoff.clear();
        self.changes.handoff.form = Some(Form::Transfer {
            hash,
            subject,
            destinations: None,
            selected: None,
        });
        let source = root.clone();
        let lookup = cx
            .background_executor()
            .spawn(async move { git::destinations(&source) });
        self.changes.handoff.lookup = Some(cx.spawn(async move |this, cx| {
            let result = lookup.await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.changes;
                if state.root.as_ref() != Some(&root) {
                    return;
                }
                state.handoff.lookup = None;
                if let Some(Form::Transfer { destinations, .. }) = &mut state.handoff.form {
                    match result {
                        Ok(choices) => *destinations = Some(choices),
                        Err(error) => {
                            *destinations = Some(Vec::new());
                            state.handoff.feedback = Some(Err(error.to_string()));
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn confirm_git_action(&mut self, cx: &mut Context<Self>) {
        let state = &self.changes;
        let Some(root) = state.root.clone() else {
            return;
        };
        if state.handoff.action.is_some() || self.git_checkout_in_use(&root) {
            return;
        }
        let source = root.clone();
        let mut drafting = false;
        let job = match &state.handoff.form {
            Some(Form::Commit {
                input,
                checkout,
                fingerprint,
                ..
            }) => {
                let message = input.read(cx).text().trim().to_owned();
                let writer = message.is_empty().then(|| {
                    let (agent, model) = match &self.store.settings.commit_model {
                        Some(chosen) => (chosen.agent, chosen.model.clone()),
                        None => {
                            let thread = self.selected.and_then(|id| self.store.thread(id))?;
                            (thread.agent, thread.model().to_string())
                        }
                    };
                    let effort = agent.efforts(&model).first()?.id().to_owned();
                    Some(Writer {
                        agent,
                        model,
                        effort,
                        instructions: self.store.settings.commit_instructions.trim().to_owned(),
                        diff: diff_excerpt(&state.files),
                    })
                });
                let writer = match writer {
                    Some(None) => return,
                    Some(Some(writer)) => Some(writer),
                    None => None,
                };
                drafting = writer.is_some();
                let checkout = checkout.clone();
                let fingerprint = *fingerprint;
                let worktree = self.is_selected_worktree();
                cx.background_executor().spawn(async move {
                    let message = match writer {
                        Some(writer) => writer.write(&source).await?,
                        None => message,
                    };
                    let hash = git::commit_reviewed(&source, &checkout, fingerprint, &message)?;
                    Ok(ActionResult {
                        message: format!(
                            "Committed on {}: {message}",
                            checkout.branch.unwrap_or_default()
                        ),
                        review_commit: hash.filter(|_| worktree),
                    })
                })
            }
            Some(Form::Transfer {
                hash,
                destinations: Some(destinations),
                selected: Some(index),
                ..
            }) => {
                let Some(destination) = destinations.get(*index).cloned() else {
                    return;
                };
                if self.git_checkout_in_use(&destination.path) {
                    self.changes.handoff.feedback = Some(Err(
                        "An agent is working in the destination checkout.".into(),
                    ));
                    cx.notify();
                    return;
                }
                let hash = hash.clone();
                cx.background_executor().spawn(async move {
                    git::transfer_commit(&source, &destination, &hash)?;
                    Ok(ActionResult {
                        message: format!("Transferred {} to {}", &hash[..7], destination.branch),
                        review_commit: None,
                    })
                })
            }
            _ => return,
        };
        let comparison = state.comparison.clone();
        self.changes.handoff.feedback = None;
        self.changes.handoff.drafting = drafting;
        self.changes.handoff.action = Some(cx.spawn(async move |this, cx| {
            let result: std::io::Result<ActionResult> = job.await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.changes;
                state.handoff.action = None;
                state.handoff.drafting = false;
                if state.root.as_ref() != Some(&root) {
                    this.refresh_changes(cx);
                    return;
                }
                if state.comparison == comparison
                    && (result.is_ok() || matches!(state.handoff.form, Some(Form::Transfer { .. })))
                {
                    state.handoff.form = None;
                }
                if let Some(hash) = result
                    .as_ref()
                    .ok()
                    .and_then(|result| result.review_commit.clone())
                    .filter(|_| state.comparison == comparison)
                {
                    this.select_comparison(Comparison::Commit(hash), cx);
                } else {
                    this.refresh_changes(cx);
                }
                this.changes.handoff.feedback = Some(
                    result
                        .map(|result| result.message)
                        .map_err(|error| error.to_string()),
                );
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn changes_handoff(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &self.changes;
        let handoff = &state.handoff;
        let theme = self.theme;
        let worktree = self.is_selected_worktree();
        let busy = handoff.action.is_some();
        let running = state
            .root
            .as_ref()
            .is_some_and(|root| self.git_checkout_in_use(root));
        let status = state.checkout.as_ref();
        let branch = match status {
            Some(status) => status.branch.as_deref().unwrap_or("Detached HEAD"),
            None => "Checkout",
        };
        let (dot, summary) = match status {
            None => (theme.muted, "Status unavailable"),
            Some(status) if status.busy => (theme.warn, "Git operation in progress"),
            Some(status) if status.dirty => (theme.warn, "Uncommitted changes"),
            Some(_) => (theme.ok, "Clean"),
        };
        let commit = state.comparison == Comparison::WorkingTree;
        let show_action = commit || (worktree && matches!(state.comparison, Comparison::Commit(_)));
        let enabled = !busy
            && !running
            && !state.loading
            && status.is_some_and(|status| {
                status.branch.is_some()
                    && (!commit
                        || (!status.busy && !state.files.is_empty() && state.error.is_none()))
            });
        let (action, action_icon) = if commit {
            ("Commit", Icon::GitCommitHorizontal)
        } else {
            ("Transfer", Icon::CornerDownRight)
        };

        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(40.))
                    .pl_3()
                    .pr_2()
                    .text_xs()
                    .child(
                        assets::icon(Icon::GitBranch, 14.)
                            .text_color(theme.muted)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(branch.to_owned()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .rounded_sm()
                            .bg(theme.fill)
                            .text_color(theme.muted)
                            .child(if worktree { "Worktree" } else { "Local" }),
                    )
                    .child(
                        div()
                            .id("checkout-status")
                            .flex_shrink_0()
                            .size(px(6.))
                            .rounded_full()
                            .bg(dot)
                            .tooltip(tip(summary, theme)),
                    )
                    .child(div().flex_1())
                    .when(show_action && handoff.form.is_none(), |row| {
                        row.child(
                            action_button(
                                "open-git-action",
                                Some(action_icon),
                                if busy { "Working…" } else { action },
                                Style::Subtle,
                                enabled,
                                theme,
                            )
                            .when(enabled, |button| {
                                button.on_click(cx.listener(move |this, _, window, cx| {
                                    if commit {
                                        this.open_commit_form(window, cx);
                                    } else {
                                        this.open_transfer_form(cx);
                                    }
                                }))
                            }),
                        )
                    }),
            )
            .when_some(handoff.form.as_ref(), |panel, form| {
                panel.child(self.git_action_form(form, busy, running, window, cx))
            })
            .when_some(handoff.feedback.as_ref(), |panel, feedback| {
                let (message, color, icon) = match feedback {
                    Ok(message) => (message, theme.ok, Icon::Check),
                    Err(message) => (message, theme.danger, Icon::CircleAlert),
                };
                panel.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .mx_3()
                        .mb_2()
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(theme.fill)
                        .text_xs()
                        .text_color(theme.text)
                        .child(
                            assets::icon(icon, 13.)
                                .mt(px(2.))
                                .flex_shrink_0()
                                .text_color(color),
                        )
                        .child(
                            div()
                                .id("git-action-feedback")
                                .flex_1()
                                .min_w_0()
                                .max_h(px(100.))
                                .overflow_y_scroll()
                                .child(message.clone()),
                        )
                        .child(
                            div()
                                .id("close-git-feedback")
                                .flex_shrink_0()
                                .p_0p5()
                                .rounded_sm()
                                .cursor_pointer()
                                .text_color(theme.muted)
                                .tooltip(tip("Dismiss", theme))
                                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                                .child(assets::icon(Icon::X, 12.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.changes.handoff.feedback = None;
                                    cx.notify();
                                })),
                        ),
                )
            })
    }

    fn git_action_form(
        &self,
        form: &Form,
        busy: bool,
        running: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let muted = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_color(theme.muted)
                .child(text)
        };
        let (title, aside, body, hint, enabled, button) = match form {
            Form::Commit {
                input,
                file_count,
                totals,
                ..
            } => {
                input.update(cx, |input, _| {
                    input.colors = text_input::Colors {
                        text: theme.text.into(),
                        placeholder: theme.muted.into(),
                        caret: theme.accent.into(),
                        selection: theme.accent.opacity(0.3).into(),
                        ..Default::default()
                    };
                });
                let focused = input.focus_handle(cx).is_focused(window);
                let files = if *file_count == 1 {
                    "1 file".to_owned()
                } else {
                    format!("{file_count} files")
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(muted(format!("{files} reviewed")))
                    .child(
                        div()
                            .id("git-commit-message")
                            .flex()
                            .items_center()
                            .h(px(30.))
                            .px_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if focused { theme.accent } else { theme.border })
                            .bg(theme.window)
                            .text_size(px(12.))
                            .child(input.clone()),
                    );
                (
                    "Commit changes",
                    diff_counts(*totals, 11., theme).into_any_element(),
                    body,
                    "⏎ to commit",
                    true,
                    "Commit".to_owned(),
                )
            }
            Form::Transfer {
                hash,
                subject,
                destinations,
                selected,
            } => {
                let short = hash[..7.min(hash.len())].to_owned();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(muted(subject.clone()))
                    .child(self.destination_list(destinations.as_deref(), *selected, busy, cx));
                let target = selected
                    .and_then(|index| destinations.as_ref()?.get(index))
                    .map(|destination| destination.branch.clone());
                (
                    "Transfer commit",
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(theme.window)
                        .font_family(MONO)
                        .text_xs()
                        .text_color(theme.muted)
                        .child(short)
                        .into_any_element(),
                    body,
                    "",
                    target.is_some(),
                    target.map_or("Cherry-pick".to_owned(), |branch| {
                        format!("Cherry-pick to {branch}")
                    }),
                )
            }
        };
        let enabled = enabled && !busy && !running;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .mx_3()
            .mb_3()
            .p_3()
            .rounded_lg()
            .bg(theme.fill)
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .child(aside),
            )
            .child(body)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pt_1()
                    .child(muted(hint.to_owned()).flex_1())
                    .child(
                        action_button(
                            "cancel-git-action",
                            None,
                            "Cancel",
                            Style::Ghost,
                            !busy,
                            theme,
                        )
                        .when(!busy, |button| {
                            button.on_click(cx.listener(|this, _, _, cx| {
                                this.changes.handoff.clear();
                                cx.notify();
                            }))
                        }),
                    )
                    .child(
                        action_button(
                            "confirm-git-action",
                            None,
                            if self.changes.handoff.drafting {
                                "Writing message…"
                            } else if busy {
                                "Working…"
                            } else {
                                &button
                            },
                            Style::Primary,
                            enabled,
                            theme,
                        )
                        .max_w(px(220.))
                        .when(enabled, |button| {
                            button
                                .on_click(cx.listener(|this, _, _, cx| this.confirm_git_action(cx)))
                        }),
                    ),
            )
    }

    fn destination_list(
        &self,
        destinations: Option<&[Destination]>,
        selected: Option<usize>,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let label = |message| {
            div()
                .py_1()
                .text_xs()
                .text_color(theme.muted)
                .child(message)
        };
        let Some(destinations) = destinations else {
            return label("Finding other checkouts…").into_any_element();
        };
        if destinations.is_empty() {
            return label("No other checked-out branches in this repository.").into_any_element();
        }
        div()
            .id("git-destinations")
            .flex()
            .flex_col()
            .p_0p5()
            .rounded_md()
            .bg(theme.window)
            .max_h(px(132.))
            .overflow_y_scroll()
            .children(destinations.iter().enumerate().map(|(index, destination)| {
                let blocked = if destination.status.busy {
                    Some("Busy")
                } else if destination.status.dirty {
                    Some("Uncommitted changes")
                } else {
                    None
                };
                let selected = selected == Some(index);
                let path = destination.path.display().to_string();
                div()
                    .id(SharedString::from(format!("git-destination-{index}")))
                    .flex()
                    .items_center()
                    .gap_2()
                    .h(px(28.))
                    .px_2()
                    .flex_shrink_0()
                    .rounded_sm()
                    .text_xs()
                    .when(selected, |d| d.bg(theme.selected))
                    .tooltip(tip(path.clone(), theme))
                    .child(
                        assets::icon(
                            if selected {
                                Icon::CircleDot
                            } else {
                                Icon::Circle
                            },
                            13.,
                        )
                        .flex_shrink_0()
                        .text_color(if selected {
                            theme.accent
                        } else {
                            theme.muted
                        }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(180.))
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(destination.branch.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted)
                            .child(path),
                    )
                    .when_some(blocked, |row, reason| {
                        row.opacity(0.55)
                            .child(div().flex_shrink_0().text_color(theme.warn).child(reason))
                    })
                    .when(blocked.is_none() && !busy, |row| {
                        row.role(gpui::Role::Button)
                            .tab_index(0)
                            .focus_visible(|d| d.bg(theme.hover))
                            .cursor_pointer()
                            .when(!selected, |d| d.hover(|d| d.bg(theme.hover)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(Form::Transfer { selected, .. }) =
                                    &mut this.changes.handoff.form
                                {
                                    *selected = Some(index);
                                    this.changes.handoff.feedback = None;
                                    cx.notify();
                                }
                            }))
                    })
            }))
            .into_any_element()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Primary,
    Subtle,
    Ghost,
}

fn action_button(
    id: &'static str,
    icon: Option<Icon>,
    label: &str,
    style: Style,
    enabled: bool,
    theme: Theme,
) -> gpui::Stateful<gpui::Div> {
    let primary = style == Style::Primary;
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1p5()
        .flex_shrink_0()
        .h(px(26.))
        .px_2p5()
        .rounded_md()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .map(|d| match style {
            Style::Primary => d.bg(theme.accent).text_color(theme.on_accent),
            Style::Subtle => d.bg(theme.fill).text_color(theme.text),
            Style::Ghost => d.text_color(theme.muted),
        })
        .when(!enabled, |d| d.opacity(0.45))
        .when(enabled, |d| {
            d.role(gpui::Role::Button)
                .tab_index(0)
                .cursor_pointer()
                .focus_visible(|d| d.border_1().border_color(theme.text))
                .hover(move |d| {
                    if primary {
                        d.opacity(0.88)
                    } else {
                        d.bg(theme.hover).text_color(theme.text)
                    }
                })
        })
        .when_some(icon, |d, icon| d.child(assets::icon(icon, 13.)))
        .child(div().truncate().child(label.to_owned()))
}

/// The longest diff sent to the agent that writes a commit message.
const DIFF_LIMIT: usize = 60_000;

fn diff_excerpt(files: &[FileChange]) -> String {
    let mut diff = String::new();
    for line in files.iter().flat_map(|file| &file.lines) {
        if diff.len() + line.len() > DIFF_LIMIT {
            diff.push_str("[diff truncated]\n");
            break;
        }
        diff.push_str(line);
        diff.push('\n');
    }
    diff
}

/// A one-off run of the thread's agent, in a new session that may not use any
/// tool, that writes a commit message for the reviewed diff.
struct Writer {
    agent: Agent,
    model: String,
    effort: String,
    /// The user's own instructions from Settings, replacing the default style.
    instructions: String,
    diff: String,
}

impl Writer {
    async fn write(self, dir: &std::path::Path) -> std::io::Result<String> {
        let style = if self.instructions.is_empty() {
            "Write one line in Conventional Commits form, `type(scope): summary`, in the \
             imperative mood and at most 72 characters."
                .to_owned()
        } else {
            format!("Follow these instructions:\n{}", self.instructions)
        };
        let prompt = format!(
            "Write a git commit message for the diff below. {style}\n\nReply with the commit \
             message only, without quotes, code fences or commentary. Do not use any tools.\
             \n\n{}",
            self.diff
        );
        let policy = Policy {
            project_files: Decision::Deny,
            outside_files: Decision::Deny,
            network: Decision::Deny,
            exec: Decision::Deny,
        };
        let dir = dir.to_path_buf();
        let mode = PermissionMode::Manual;
        let (process, _client, events) = match self.agent {
            Agent::Claude => claude::run(claude::Turn {
                browser_socket: None, secrets: None,
                dir,
                prompt,
                attachments: Vec::new(),
                resume: None,
                model: Some(self.model),
                effort: Some(self.effort),
                permission_mode: mode,
                policy,
                compact: false,
                fork: false,
            }),
            Agent::Codex => codex::run(codex::Turn {
                browser_socket: None, secrets: None,
                dir,
                prompt,
                attachments: Vec::new(),
                resume: None,
                model: Some(self.model),
                effort: self.effort,
                permission_mode: mode,
                policy,
                compact: false,
                fork: false,
                goal: None,
            }),
            Agent::OpenCode => opencode::run(opencode::Turn {
                browser_socket: None, secrets: None,
                dir,
                prompt,
                attachments: Vec::new(),
                resume: None,
                model: Some(self.model),
                effort: self.effort,
                permission_mode: mode,
                policy,
                compact: false,
                goal: None,
            }),
        }
        .map_err(|error| {
            std::io::Error::other(format!("Could not start {}: {error}", self.agent.name()))
        })?;
        // Give up on an agent that does not answer.
        let watchdog = process.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(120));
            watchdog.stop();
        });
        let mut reply = String::new();
        let mut failure = None;
        while let Ok(event) = events.recv().await {
            match event {
                AgentEvent::Text(text) => reply.push_str(&text),
                AgentEvent::ApprovalRequested(_) => {
                    failure = Some("The agent asked to use a tool.".to_owned());
                    break;
                }
                AgentEvent::Done { error } => {
                    failure = error;
                    break;
                }
                _ => {}
            }
        }
        process.stop();
        let message = commit_message(&reply);
        match (message, failure) {
            (Some(message), _) => Ok(message),
            (None, Some(error)) => Err(std::io::Error::other(format!(
                "Could not write a commit message: {error}"
            ))),
            (None, None) => Err(std::io::Error::other(
                "The agent did not write a commit message.",
            )),
        }
    }
}

/// The commit message in an agent's reply, without a code fence or quotes
/// around it.
fn commit_message(reply: &str) -> Option<String> {
    let lines: Vec<&str> = reply
        .trim()
        .lines()
        .filter(|line| !line.trim_start().starts_with("```"))
        .collect();
    let message = lines.join("\n");
    let message = message.trim().trim_matches(['`', '"', '\'']).trim();
    (!message.is_empty()).then(|| message.to_owned())
}

#[cfg(test)]
mod tests {
    use super::commit_message;

    #[test]
    fn takes_the_message_out_of_fences_and_quotes() {
        assert_eq!(
            commit_message("```\nfix: keep the cursor\n```").as_deref(),
            Some("fix: keep the cursor")
        );
        assert_eq!(
            commit_message("\"feat: add handoff\"").as_deref(),
            Some("feat: add handoff")
        );
        assert_eq!(
            commit_message("feat: add\n\nWhy it matters.").as_deref(),
            Some("feat: add\n\nWhy it matters.")
        );
        assert_eq!(commit_message("  \n"), None);
    }
}
