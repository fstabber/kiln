//! The thread details card that opens from the top-right corner: where the
//! thread works, its branch and changes, and the project's other threads.
use super::*;
use assets::Icon;

/// Threads listed before the card stops adding rows.
const THREAD_ROWS: usize = 6;

/// An app's own icon, or a generic mark while it has none.
pub(crate) fn app_icon(app: &crate::open_in::App, size: f32) -> gpui::AnyElement {
    match &app.icon {
        Some(icon) => img(icon.clone()).flex_shrink_0().size(px(size)).into_any_element(),
        None => assets::icon(Icon::AppWindow, size).into_any_element(),
    }
}

impl Workspace {
    /// The corner buttons: thread details and the right panel.
    pub(super) fn corner_buttons(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let details = self.store.settings.thread_details;
        let panel = self.panel(thread.id).is_none_or(|panel| panel.open);
        let button = |key: &'static str, icon: Icon, on: bool, label: &'static str| {
            div().id(key).flex().items_center().justify_center().size(px(26.)).rounded_md().cursor_pointer()
                .text_color(if on { theme.text } else { theme.muted })
                .when(on, |d| d.bg(theme.selected))
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                .tooltip(crate::tooltip::tip(label, theme))
                .child(assets::icon(icon, 15.))
        };
        div().flex().flex_shrink_0().items_center().gap_0p5().p_0p5().rounded_lg().bg(theme.fill)
            .child(button("toggle-details", Icon::SquareMenu, details, "Thread details  ⌘I")
                .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx))))
            .child(button("toggle-panel", Icon::PanelRight, panel, "Side panel  ⌘B")
                .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx))))
    }

    /// Show or hide the details card. It stays until toggled again, across threads and restarts.
    pub(crate) fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.open_in_expanded = false;
        self.store.settings.thread_details = !self.store.settings.thread_details;
        self.save();
        cx.notify();
    }

    /// The details card floating in the conversation's top-right corner, when shown.
    pub(super) fn floating_details(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        self.store.settings.thread_details.then(|| {
            div().absolute().top_3().right_3().max_h_full()
                .child(self.details_card(thread, cx))
        })
    }

    fn details_card(&self, thread: &Thread, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let id = thread.id;
        let row = |key: SharedString| {
            div().id(key).flex().items_center().gap_2p5().h(px(30.)).px_2().rounded_md().text_sm()
                .text_color(theme.text)
        };
        let section = || div().flex().flex_col().p_1();
        let rule = || div().h(px(1.)).bg(theme.border);
        let mut card = div().id("thread-details").flex().flex_col().w(px(300.)).max_h_full().overflow_y_scroll().rounded(px(12.))
            .bg(theme.card).border_1().border_color(theme.border).shadow_lg().occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        // Where the thread works.
        let dir = self.checkout_dir(id);
        let project = self.store.project_of(id);
        let mut workspace = section();
        if let Some(dir) = dir.clone() {
            let name = project.map(|p| p.name.clone()).unwrap_or_else(|| {
                dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
            });
            let reveal = dir.clone();
            workspace = workspace.child(
                row("details-folder".into())
                    .child(assets::icon(Icon::Folder, 15.).text_color(theme.muted))
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(div().id("details-reveal").p_1().rounded_md().cursor_pointer().text_color(theme.muted)
                        .hover(|d| d.bg(theme.hover).text_color(theme.text))
                        .tooltip(crate::tooltip::tip(if cfg!(target_os = "macos") { "Show in Finder" } else { "Show folder" }, theme))
                        .child(assets::icon(Icon::FolderOpen, 14.))
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal))),
            );
            if let Some(main) = crate::open_in::default(&self.apps, self.store.settings.open_in.as_deref()) {
                let bundle = main.bundle;
                let open_dir = dir.clone();
                let expanded = self.open_in_expanded;
                workspace = workspace.child(
                    row("details-open-in".into()).pr_1().cursor_pointer().hover(|d| d.bg(theme.hover))
                        .child(app_icon(main, 16.))
                        .child(div().flex_1().min_w_0().truncate().child(format!("Open in {}", main.name)))
                        .when(self.apps.len() > 1, |d| d.child(
                            div().id("details-open-in-more").p_1().rounded_md().text_color(theme.muted)
                                .when(expanded, |d| d.bg(theme.selected).text_color(theme.text))
                                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                                .tooltip(crate::tooltip::tip("Other apps", theme))
                                .child(assets::icon(if expanded { Icon::ChevronUp } else { Icon::ChevronDown }, 14.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.open_in_expanded = !this.open_in_expanded;
                                    cx.notify();
                                })),
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(app) = this.apps.iter().find(|a| a.bundle == bundle) {
                                crate::open_in::open(app, &open_dir);
                            }
                            cx.notify();
                        })),
                );
                if expanded {
                    let mut others = div().flex().flex_col().ml_4().pl_2().border_l_1().border_color(theme.border);
                    for app in self.apps.iter().filter(|a| a.bundle != bundle) {
                        let other = app.bundle;
                        let dir = dir.clone();
                        others = others.child(
                            row(format!("details-open-{other}").into()).h(px(28.)).cursor_pointer()
                                .text_color(theme.muted).hover(|d| d.bg(theme.hover).text_color(theme.text))
                                .child(app_icon(app, 15.))
                                .child(div().flex_1().min_w_0().truncate().child(app.name))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                            if let Some(app) = this.apps.iter().find(|a| a.bundle == other) {
                                        crate::open_in::open(app, &dir);
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                    workspace = workspace.child(others);
                }
            }
        } else {
            workspace = workspace.child(row("details-folder".into()).text_color(theme.muted)
                .child(assets::icon(Icon::MessageSquare, 15.)).child(sidebar::NO_PROJECT));
        }
        card = card.child(workspace);

        // Branch and the working tree's changes.
        if let Some(branch) = dir.as_ref().and_then(|dir| self.branches.get(dir)) {
            let (added, removed) = self.changes.totals();
            card = card.child(rule()).child(
                section()
                    .child(row("details-branch".into())
                        .child(assets::icon(Icon::GitBranch, 15.).text_color(theme.muted))
                        .child(div().flex_1().min_w_0().truncate().child(branch.clone())))
                    .child(row("details-changes".into()).cursor_pointer().hover(|d| d.bg(theme.hover))
                        .child(assets::icon(Icon::FileDiff, 15.).text_color(theme.muted))
                        .child(div().flex_1().child("Changes"))
                        .child(div().flex().gap_1p5().font_family(MONO).text_xs()
                            .child(div().text_color(theme.ok).child(format!("+{added}")))
                            .child(div().text_color(theme.danger).child(format!("−{removed}"))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_tab(id, Tab::Changes, cx);
                        }))),
            );
        }

        if self.store.settings.context_meter {
            card = card.child(rule()).child(context_section(thread.context.as_ref(), theme));
        }

        // The project's threads, running ones first.
        if let Some(project) = project.filter(|p| p.threads.len() > 1) {
            let mut threads: Vec<&Thread> = project.threads.iter().filter(|t| !t.settled || t.id == id).collect();
            threads.sort_by_key(|t| (t.status != Status::Running, std::cmp::Reverse(t.updated_at)));
            let running = threads.iter().filter(|t| t.status == Status::Running).count();
            let heading = if running > 0 { format!("Threads · {running} running") } else { "Threads".into() };
            let now = sidebar::now();
            let mut list = section().child(div().px_2().pt_1().pb_1().text_xs().text_color(theme.muted).child(heading));
            for t in threads.into_iter().take(THREAD_ROWS) {
                let other = t.id;
                let state = if t.status == Status::Running {
                    sidebar::working_label(other, theme, self.turns.get(&other).map(|turn| turn.started)).into_any_element()
                } else {
                    div().text_xs().text_color(theme.muted).child(sidebar::age(t.updated_at, now)).into_any_element()
                };
                list = list.child(
                    row(format!("details-thread-{other}").into()).cursor_pointer()
                        .when(other == id, |d| d.bg(theme.selected))
                        .hover(|d| d.bg(theme.hover))
                        .child(agent_icon(t.agent, 14., theme.text))
                        .child(div().flex_1().min_w_0().truncate().child(t.title.clone()))
                        .child(div().text_xs().child(state))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select(Some(other), cx);
                            cx.notify();
                        })),
                );
            }
            card = card.child(rule()).child(list);
        }
        card
    }
}

/// How full the session's context is: a bar that fills with the window, then the counts.
fn context_section(usage: Option<&kiln_core::ContextUsage>, theme: Theme) -> impl IntoElement {
    use crate::transcript::tokens;
    let percent = usage.and_then(kiln_core::ContextUsage::percent);
    let compacts = usage.is_some_and(kiln_core::ContextUsage::compacts_next_turn);
    let color = if compacts { theme.warn } else { theme.accent };
    let mut lines = vec![];
    match usage {
        Some(usage) => {
            lines.push(match usage.window {
                Some(window) => format!("{} of {} tokens", tokens(usage.used), tokens(window)),
                None => format!("{} tokens", tokens(usage.used)),
            });
            let mut split = vec![];
            if let Some(cached) = usage.cached {
                split.push(format!("Cached {}", tokens(cached)));
                let fresh = usage.used.saturating_sub(cached).saturating_sub(usage.output.unwrap_or(0));
                split.push(format!("New input {}", tokens(fresh)));
            }
            if let Some(output) = usage.output {
                split.push(format!("Output {}", tokens(output)));
            }
            if !split.is_empty() {
                lines.push(split.join(" · "));
            }
            lines.extend(usage.parts.iter().map(|(name, n)| format!("{name}: {}", tokens(*n))));
            lines.push(match usage.compact_at {
                Some(_) if compacts => "The next turn will likely compact first".into(),
                Some(at) => format!("Compacts automatically at about {}", tokens(at)),
                None => "Automatic compaction is off".into(),
            });
        }
        None => lines.push("Usage shows once the agent finishes its next turn".into()),
    }
    let filled = percent.map_or(0., |p| p as f32 / 100.);
    div().flex().flex_col().gap_1p5().px_3().py_2p5()
        .child(div().flex().items_center().gap_2p5().text_sm()
            .child(assets::icon(Icon::ChartPie, 15.).text_color(theme.muted))
            .child(div().flex_1().child("Context window"))
            .children(percent.map(|p| div().text_xs().font_family(MONO)
                .text_color(if compacts { theme.warn } else { theme.muted }).child(format!("{p}%")))))
        .child(div().h(px(4.)).w_full().rounded_full().bg(theme.border)
            .child(div().h_full().rounded_full().bg(color).w(gpui::relative(filled))))
        .children(lines.into_iter().map(|line| div().text_xs().text_color(theme.muted).child(line)))
}
