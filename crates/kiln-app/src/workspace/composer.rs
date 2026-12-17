use super::pickers::Pick;
use super::now;
use super::{centered, permission_label, FileIndex, Menu, Workspace, MENU_ROW_HEIGHT, REFRESH};
use crate::commands::hint;
use crate::theme::Theme;
use crate::tooltip::tip;
use crate::{assets, file_reference, media};
use gpui::{
    anchored, deferred, div, ease_out_quint, prelude::*, px, rgb, Anchor,
    Animation, AnimationExt, ClickEvent, Context, ExternalPaths, Focusable,
    FontWeight, IntoElement,
    PathPromptOptions,
    SharedString, Window,
};
use kiln_core::policy::{Decision, PermissionMode, Policy};
use kiln_core::{Agent, Attachment, Effort, FollowUp, Prompt, Status, Thread};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Picks one rule out of a thread's policy.
type Rule = fn(&mut Policy) -> &mut Decision;
pub(super) type AttachmentLoad = Box<dyn FnOnce() -> Vec<Result<Attachment, String>> + Send>;

const DECISIONS: [Decision; 3] = [Decision::Ask, Decision::Allow, Decision::Deny];

/// The Manual rules the permission menu offers, as key, label, current
/// decision, the decisions to choose from, and the rule.
pub(super) fn policy_rows(thread: &Thread) -> [(&'static str, &'static str, Decision, &'static [Decision], Rule); 4] {
    let codex = thread.agent == Agent::Codex;
    let web = if codex { "Web search" } else { "Web search and fetch" };
    // Codex cannot ask about web search, so asking means no search.
    let network = match thread.policy.network {
        Decision::Ask if codex => Decision::Deny,
        network => network,
    };
    let web_choices: &'static [Decision] = if codex { &[Decision::Allow, Decision::Deny] } else { &DECISIONS };
    [
        ("policy-exec", "Commands", thread.policy.exec, &DECISIONS, |p| &mut p.exec),
        ("policy-project", "Project files", thread.policy.project_files,
            &[Decision::Ask, Decision::Allow], |p| &mut p.project_files),
        ("policy-outside", "Outside the project", thread.policy.outside_files, &DECISIONS, |p| &mut p.outside_files),
        ("policy-web", web, network, web_choices, |p| &mut p.network),
    ]
}

impl Workspace {
    pub(super) fn suggest_files(&mut self, cx: &mut Context<Self>) {
        let query = self.input.read(cx).reference_query();
        if self.dismissed_file_query == query && self.dismissed_file_query.is_some() {
            return;
        }
        self.dismissed_file_query = None;
        self.file_suggestions.clear();
        cx.notify();
        let Some(query) = query else { return };
        let Some(root) = self.selected.and_then(|id| self.checkout_dir(id)) else { return };
        if let Some(index) = self.file_index.as_ref().filter(|index| index.root == root) {
            match &index.files {
                Some(files) => {
                    self.file_suggestions = file_reference::matches(files, &query);
                    if index.loaded_at.elapsed() < REFRESH {
                        return;
                    }
                }
                None => return,
            }
        }

        self.file_index = Some(FileIndex { root: root.clone(), loaded_at: Instant::now(), files: None });
        let dir = root.clone();
        let load = cx.background_executor().spawn(async move { file_reference::index(&dir) });
        self.file_index_load = cx.spawn(async move |this, cx| {
            let files = load.await;
            let _ = this.update(cx, |this, cx| {
                let Some(index) = this.file_index.as_mut().filter(|index| index.root == root) else {
                    return;
                };
                index.files = Some(files);
                index.loaded_at = Instant::now();
                this.suggest_files(cx);
            });
        });
    }

    pub(super) fn suggestions_visible(&self, window: &Window, cx: &Context<Self>) -> bool {
        !self.file_suggestions.is_empty() && self.menu.is_none()
            && self.input.focus_handle(cx).is_focused(window)
            && self.selected.and_then(|id| self.checkout_dir(id)).as_deref()
                == self.file_index.as_ref().map(|index| index.root.as_path())
    }

    pub(super) fn choose_reference(&mut self, id: u64, query: file_reference::Query, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected != Some(id) || self.input.read(cx).reference_query() != Some(query.clone()) {
            return;
        }
        let exists = self.checkout_dir(id).and_then(|root| media::scoped_path(&root, Path::new(path)))
            .is_some_and(|path| path.is_file());
        if exists {
            self.input.update(cx, |input, cx| input.replace_reference(query, path, cx));
            window.focus(&self.input.focus_handle(cx), cx);
        } else {
            self.file_suggestions.retain(|candidate| candidate != path);
            cx.notify();
        }
    }

    fn file_menu(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.suggestions_visible(window, cx) {
            return None;
        }
        let query = self.input.read(cx).reference_query()?;
        let theme = self.theme;
        let width = (window.viewport_size().width - px(328.)).clamp(px(160.), px(440.));
        let menu = self.menu_surface("file-suggestions").w(width).children(
            self.file_suggestions.iter().enumerate().map(|(i, path)| {
                let path = path.clone();
                let query = query.clone();
                div().id(("file-suggestion", i)).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT))
                    .px_2().rounded_md().text_sm().cursor_pointer()
                    .hover(|d| d.bg(theme.hover))
                    .child({
                        let (icon, tint) = file_reference::file_icon(Path::new(&path));
                        assets::icon(icon, 14.).text_color(tint.map_or(theme.muted, rgb))
                    })
                    .child(div().min_w_0().truncate().child(path.clone()))
                    .when(i == 0, |row| {
                        row.bg(theme.hover).child(
                            div().ml_auto().flex_shrink_0().text_xs().text_color(theme.muted).child("Tab"),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.choose_reference(id, query.clone(), &path, window, cx)))
            }),
        );
        Some(div().absolute().top_0().left_0().child(
            deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window().child(menu.mb_2()))
                .with_priority(2),
        ))
    }

    fn pick_files(&mut self, id: u64, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(Ok(Some(paths))) => this.add_files(id, paths, cx),
                Ok(Ok(None)) => {}
                Ok(Err(err)) => this.set_attachment_error(id, Some(format!("Could not open the file picker. {err}")), cx),
                Err(_) => this.set_attachment_error(id, Some("The file picker closed unexpectedly.".into()), cx),
            });
        }).detach();
    }

    pub(super) fn add_files(&mut self, id: u64, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.load_attachments(id, move || {
            paths.into_iter().take(media::COUNT_LIMIT + 1)
                .map(|path| media::attach_file(&path).map_err(|error| {
                    format!("{} · {error}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy())
                })).collect()
        }, cx);
    }

    /// A veil over the window while files from another app hover over it.
    /// Dropping them anywhere attaches them to the open thread's draft.
    pub(super) fn render_file_drop(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        // Kiln's only drag of its own moves a thread; any other is files from outside.
        if !cx.has_active_drag() || self.thread_drag.upgrade().is_some() {
            return None;
        }
        let id = self.selected.filter(|&id| self.store.thread(id).is_some())?;
        let theme = self.theme;
        let icon = assets::icon(assets::Icon::FileUp, 28.).relative().text_color(theme.accent).with_animation(
            "file-drop-icon",
            Animation::new(Duration::from_millis(1400)).repeat(),
            |icon, phase| icon.top(px(-4. * (phase * std::f32::consts::TAU).sin())),
        );
        let card = div().flex().flex_col().items_center().gap_2().px_12().py_8()
            .rounded_xl().border_2().border_dashed().bg(theme.card)
            .child(icon)
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("Drop files to attach"))
            .child(div().text_xs().text_color(theme.muted)
                .child(format!("Text files, images and PDFs, up to {} per message", media::COUNT_LIMIT)))
            .with_animation(
                "file-drop-card",
                Animation::new(Duration::from_millis(1400)).repeat(),
                move |card, phase| {
                    let glow = (1. - (phase * std::f32::consts::TAU).cos()) * 0.5;
                    card.border_color(theme.accent.opacity(0.4 + 0.6 * glow))
                },
            );
        Some(
            div().id("file-drop").absolute().inset_0().occlude().flex().items_center().justify_center()
                .bg(theme.window.opacity(0.8))
                .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                    this.add_files(id, paths.paths().to_vec(), cx);
                }))
                .child(card)
                .with_animation(
                    "file-drop-fade",
                    Animation::new(Duration::from_millis(140)).with_easing(ease_out_quint()),
                    |veil, delta| veil.opacity(delta),
                ),
        )
    }

    pub(super) fn set_attachment_error(&mut self, id: u64, error: Option<String>, cx: &mut Context<Self>) {
        self.attachment_errors.remove(&id);
        if let Some(error) = error.filter(|_| self.store.thread(id).is_some()) {
            self.attachment_errors.insert(id, error);
        }
        cx.notify();
    }

    pub(super) fn load_attachments(
        &mut self,
        id: u64,
        load: impl FnOnce() -> Vec<Result<Attachment, String>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.store.thread(id).is_none() {
            return;
        }
        let load = Box::new(load);
        if let Some(pending) = self.attachment_jobs.get_mut(&id) {
            if pending.len() < media::COUNT_LIMIT {
                pending.push_back(load);
            } else {
                self.set_attachment_error(id, Some("Wait for the current attachments to finish loading.".into()), cx);
            }
            return;
        }
        self.attachment_jobs.insert(id, Default::default());
        self.set_attachment_error(id, None, cx);
        self.start_attachment_load(id, load, cx);
    }

    fn start_attachment_load(&self, id: u64, load: AttachmentLoad, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { load() });
        cx.spawn(async move |this, cx| {
            let loaded = task.await;
            let _ = this.update(cx, |this, cx| {
                let Some(thread) = this.store.thread_mut(id) else {
                    this.attachment_jobs.remove(&id);
                    return;
                };
                let mut errors = vec![];
                let mut exceeded_limit = false;
                let draft = &mut thread.draft_attachments;
                let mut size = draft.iter().map(Attachment::stored_bytes).sum::<usize>();
                for result in loaded {
                    match result {
                        Ok(file) => {
                            let next_size = size + file.stored_bytes();
                            if draft.len() >= media::COUNT_LIMIT || next_size > media::TOTAL_LIMIT {
                                exceeded_limit = true;
                                continue;
                            }
                            size = next_size;
                            draft.push(file);
                        }
                        Err(error) => errors.push(error),
                    }
                }
                if exceeded_limit {
                    errors.push("A draft can hold up to 8 attachments and 20 MiB of stored data.".into());
                }
                this.save();
                if !errors.is_empty() {
                    this.set_attachment_error(id, Some(errors.join("\n")), cx);
                }
                if let Some(next) = this.attachment_jobs.get_mut(&id).and_then(|pending| pending.pop_front()) {
                    this.start_attachment_load(id, next, cx);
                } else {
                    this.attachment_jobs.remove(&id);
                }
                cx.notify();
            });
        }).detach();
    }

    pub(super) fn composer_prompt(&self, thread: &Thread, cx: &Context<Self>) -> Prompt {
        Prompt {
            body: self.input.read(cx).text().trim().to_owned(),
            attachments: thread.draft_attachments.clone(),
            quotes: thread.draft_quotes.clone(),
        }
    }

    pub(super) fn clear_composer(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(thread) = self.store.thread_mut(id) {
            thread.draft.clear();
            thread.draft_attachments.clear();
            thread.draft_quotes.clear();
        }
        self.attachment_errors.remove(&id);
        self.recalled = None;
        self.input.update(cx, |input, cx| input.clear(cx));
    }

    pub(super) fn set_effort(&mut self, id: u64, effort: Effort, cx: &mut Context<Self>) {
        if self.store.select_effort(id, effort) {
            self.save();
            cx.notify();
        }
    }

    /// Reasoning level picker beside the model; applies from the next turn.
    fn effort_picker(&self, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = self.footer_button("effort-picker", Menu::Effort, cx)
            .tooltip(tip(format!("Reasoning effort · {}", hint("shift-e")), self.theme))
            .child(assets::icon(assets::Icon::Brain, 13.).text_color(self.theme.muted))
            .child(div().font_weight(FontWeight::MEDIUM).child(thread.effort().name()));
        if self.menu != Some(Menu::Effort) {
            return self.footer_picker(button, None, window, cx);
        }
        let picks = self.menu_choices();
        let mut menu = self.menu_panel("effort-menu", "Reasoning");
        for &effort in thread.agent.efforts(thread.model()) {
            let key = SharedString::from(format!("effort-{}", effort.id()));
            let pick = Pick::Effort(effort);
            menu = menu.child(
                self.menu_item(key, None, effort.name(), None, thread.effort() == effort)
                    .when(self.highlighted(&picks, &pick), |d| d.bg(self.theme.hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.apply_pick(pick.clone(), window, cx))),
            );
        }
        let menu = self.picker_keys(menu, cx);
        self.footer_picker(button, Some(menu), window, cx)
    }

    /// A dropdown button in the composer footer. The caller adds its label.
    pub(super) fn footer_button(
        &self,
        id: &'static str,
        menu: Menu,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let open = self.menu == Some(menu);
        div().id(id).flex().flex_shrink_0().items_center().gap_1p5().h(px(26.)).px_2()
            .rounded_md().text_xs().cursor_pointer()
            .when(open, |d| d.bg(theme.selected).text_color(theme.text))
            .when(!open, |d| d.text_color(theme.muted).hover(|h| h.bg(theme.hover).text_color(theme.text)))
            .on_click(cx.listener(move |this, _, window, cx| this.open_picker(menu, window, cx)))
    }

    /// Finish a footer dropdown, showing `menu` above its button when open.
    pub(super) fn footer_picker(
        &self,
        button: gpui::Stateful<gpui::Div>,
        menu: Option<gpui::Stateful<gpui::Div>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let button = button.child(div().text_color(self.theme.muted).child("▾"));
        let picker = div().relative().child(button);
        let Some(menu) = menu else {
            return picker;
        };
        // Anchored at the button's top-left corner, so the menu opens above it.
        picker
            .child(self.backdrop(window, cx))
            .child(div().absolute().top_0().left_0().child(
                deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window().child(menu.mb_2()))
                    .with_priority(2),
            ))
    }

    pub(super) fn set_permission_mode(&mut self, id: u64, mode: PermissionMode) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.status == Status::Running
            || thread.permission_mode == mode
            || !thread.agent.permission_modes().contains(&mode)
        {
            return;
        }
        thread.permission_mode = mode;
        self.save();
    }

    pub(super) fn set_policy(&mut self, id: u64, rule: Rule, decision: Decision) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.status == Status::Running || thread.permission_mode != PermissionMode::Manual {
            return;
        }
        *rule(&mut thread.policy) = decision;
        self.save();
    }

    /// Composer picker for the thread's provider mode, Manual policy, and
    /// standing approvals. Settings apply from the next turn; a standing
    /// approval can be revoked at any time.
    pub(super) fn permission_picker(&self, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mode = thread.permission_mode;
        let running = thread.status == Status::Running;
        let (icon, color) = permission_icon(mode, theme);
        let label = div().font_weight(FontWeight::MEDIUM).child(permission_label(mode));
        let button = self.footer_button("permission-picker", Menu::Permissions, cx)
            .tooltip(tip(format!("Permissions · {}", hint("shift-a")), theme))
            .child(assets::icon(icon, 13.).text_color(color))
            .child(label);
        if self.menu != Some(Menu::Permissions) {
            return self.footer_picker(button, None, window, cx).into_any_element();
        }
        let id = thread.id;
        let picks = self.menu_choices();
        let mut menu = self.menu_panel("permission-menu", "Permissions for this thread").w(px(300.));
        let acp = matches!(thread.agent, Agent::Acp(_));
        for &choice in thread.agent.permission_modes() {
            let (key, detail) = match choice {
                PermissionMode::Manual if acp => ("permissions-manual", "Review what the agent asks to do"),
                PermissionMode::Manual => ("permissions-manual", "Review approval requests"),
                PermissionMode::Auto => ("permissions-auto", "Provider reviews actions"),
                PermissionMode::FullAccess if acp => ("permissions-full", "Allow everything the agent asks"),
                PermissionMode::FullAccess => ("permissions-full", "Run tools without asking"),
            };
            let (icon, color) = permission_icon(choice, theme);
            let pick = Pick::Permission(choice);
            menu = menu.child(
                self.icon_menu_item(key, icon, color, permission_label(choice), Some(detail), mode == choice)
                    .when(self.highlighted(&picks, &pick), |d| d.bg(theme.hover))
                    // The mode applies from the next turn, so it stays put while one runs.
                    .when(running, |d| d.opacity(0.5))
                    .when(!running, |d| d.cursor_pointer().hover(|h| h.bg(theme.hover))
                        .on_click(cx.listener(move |this, _, window, cx| this.apply_pick(pick.clone(), window, cx)))),
            );
        }
        if acp {
            menu = menu.child(div().px_2().py_1().text_xs().text_color(theme.muted).child(
                "Kiln does not sandbox this agent. It sees only the requests the agent chooses to send.",
            ));
        }
        if mode == PermissionMode::Manual {
            menu = menu.child(self.menu_heading("Ask before"));
            for (row, (key, label, current, choices, rule)) in policy_rows(thread).into_iter().enumerate() {
                menu = menu.child(self.policy_row(id, key, label, current, choices, rule, !running, cx)
                    .when(self.highlighted(&picks, &Pick::Policy(row)), |d| d.bg(theme.hover)));
            }
        }
        if !thread.grants.is_empty() {
            menu = menu.child(self.menu_heading("Always allowed in this thread"));
            for (n, grant) in thread.grants.iter().enumerate() {
                let revoked = grant.clone();
                menu = menu.child(
                    div().flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().text_sm().text_color(theme.text)
                        .when(self.highlighted(&picks, &Pick::Revoke(n)), |d| d.bg(theme.hover))
                        .child(div().flex_1().min_w_0().truncate().child(grant.tool.clone()))
                        .child(div().text_xs().text_color(theme.muted).child(grant.capability.label()))
                        .child(
                            div().id(SharedString::from(format!("grant-revoke-{n}"))).px_1p5().rounded_md()
                                .text_xs().text_color(theme.muted).cursor_pointer()
                                .hover(|h| h.bg(theme.hover).text_color(theme.text))
                                .tooltip(tip("Revoke: ask again next time", theme))
                                .child("Revoke")
                                .on_click(cx.listener(move |this, _, _, cx| this.revoke_grant(id, &revoked, cx))),
                        ),
                );
            }
        }
        let note = if running { "Settings change after this turn." } else { "Changes apply to the next turn." };
        menu = menu.child(div().px_2().pt_1p5().pb_1().text_xs().text_color(theme.muted).child(note));
        let menu = self.picker_keys(menu, cx);
        self.footer_picker(button, Some(menu), window, cx).into_any_element()
    }

    fn menu_heading(&self, text: &'static str) -> gpui::Div {
        div().mt_1().border_t_1().border_color(self.theme.border)
            .px_2().pt_2().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.muted).child(text)
    }

    /// One policy rule with a choice of decisions.
    #[allow(clippy::too_many_arguments)]
    fn policy_row(
        &self,
        id: u64,
        key: &'static str,
        label: &'static str,
        current: Decision,
        choices: &[Decision],
        rule: Rule,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let theme = self.theme;
        let mut chips = div().flex().flex_shrink_0().gap_0p5().p_0p5().rounded_md().bg(theme.selected);
        for &choice in choices {
            let text = match choice {
                Decision::Ask => "Ask",
                Decision::Allow => "Allow",
                Decision::Deny => "Block",
            };
            let active = choice == current;
            chips = chips.child(
                div().id(SharedString::from(format!("{key}-{text}"))).px_1p5().rounded(px(4.)).text_xs()
                    .when(active, |d| d.bg(theme.card).text_color(theme.text).font_weight(FontWeight::MEDIUM))
                    .when(!active, |d| d.text_color(theme.muted))
                    .when(enabled && !active, |d| {
                        d.cursor_pointer().hover(|h| h.text_color(theme.text))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.set_policy(id, rule, choice);
                                cx.notify();
                            }))
                    })
                    .child(text),
            );
        }
        div().flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().text_sm().text_color(theme.text)
            .when(!enabled, |d| d.opacity(0.6))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(chips)
    }

    /// A menu row led by an interface icon.
    fn icon_menu_item(
        &self,
        id: &'static str,
        icon: assets::Icon,
        color: gpui::Rgba,
        label: &'static str,
        hint: Option<&'static str>,
        active: bool,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        // The caller adds the pointer and hover when the row can be picked.
        div().id(id).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().text_sm()
            .text_color(theme.text)
            .child(assets::icon(icon, 14.).text_color(color))
            .child(div().flex_1().child(label))
            .when_some(hint, |d, hint| d.child(div().text_xs().text_color(theme.muted).child(hint)))
            .child(div().w(px(12.)).text_xs().text_color(theme.accent).child(if active { "✓" } else { "" }))
    }

    /// The round button at the composer's corner. The caller adds its mark.
    fn round_button(&self, id: &'static str, enabled: bool) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        div().id(id).flex().flex_shrink_0().items_center().justify_center()
            .size(px(28.)).rounded_full().text_sm().font_weight(FontWeight::BOLD)
            .when(enabled, |d| {
                d.bg(theme.accent).text_color(theme.on_accent).cursor_pointer()
                    .hover(|h| h.opacity(0.85))
            })
            .when(!enabled, |d| d.bg(theme.selected).text_color(theme.muted))
    }

    fn send_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let ready = self.selected.and_then(|id| self.store.thread(id))
            .is_some_and(|thread| self.composer_ready(thread, cx));
        self.round_button("send", ready)
            .child("↑")
            .tooltip(tip("Send", self.theme))
            .on_click(cx.listener(|this, _, _, cx| this.submit(false, cx)))
    }

    /// Takes the send button's place while a turn runs.
    fn stop_button(&self, id: u64, enabled: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let mark = if enabled { self.theme.on_accent } else { self.theme.muted };
        self.round_button("stop", enabled)
            .child(div().size(px(10.)).rounded(px(2.)).bg(mark))
            .tooltip(tip("Stop", self.theme))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.stop(id, cx);
                // The click took focus; hand it back for the next message.
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    /// The follow-ups waiting for the thread's turn to end.
    pub(super) fn queue_panel(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let id = thread.id;
        let running = thread.status == Status::Running;
        let pending = self.pending_queued_steer(id);
        let mut col = div().flex().flex_col().flex_shrink_0().gap_1().px_6();
        if thread.queue.is_empty() {
            return col;
        }
        let count = thread.queue.len();
        let heading = if running {
            format!("{count} queued")
        } else {
            format!("{count} queued · on hold")
        };
        let mut panel = div().flex().flex_col().gap_1().w_full().p_2().rounded(px(12.))
            .bg(theme.card).border_1().border_color(theme.border)
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.muted)
                .child(heading));
        for (i, prompt) in thread.queue.iter().enumerate() {
            let button = |id: (&'static str, usize), mark: assets::Icon, label: SharedString| {
                div().id(id).flex().flex_shrink_0().items_center().justify_center().size(px(22.))
                    .rounded_md().text_color(theme.muted).cursor_pointer()
                    .hover(|h| h.bg(theme.hover).text_color(theme.text))
                    .tooltip(tip(label, theme))
                    .child(assets::icon(mark, 14.))
            };
            panel = panel.child(
                div().flex().items_center().gap_1().child(
                    div().flex_1().min_w_0().truncate().text_sm().text_color(theme.text)
                        .child(kiln_core::Quote::plain_text(&prompt.body, &prompt.quotes).lines().next()
                            .filter(|line| !line.is_empty()).map_or_else(|| "Attachments".to_owned(), str::to_owned)),
                )
                .when(if running { thread.agent.supports_steering() } else { i == 0 }, |d| {
                    let label = if running && i == 0 {
                        format!("Send now ({})", hint("shift-enter")).into()
                    } else {
                        "Send now".into()
                    };
                    d.child(button(("queued-send", i), assets::Icon::ArrowUp, label)
                        .when(pending.is_some(), |b| b.opacity(0.5).cursor_default())
                        .when(pending.is_none(), |b| b.on_click(cx.listener(move |this, _, _, cx| {
                            if running {
                                this.steer_queued(id, i, cx);
                            } else {
                                this.resume_queue(id, cx);
                            }
                        }))))
                })
                .when(pending == Some(i), |d| {
                    d.child(div().text_xs().text_color(theme.muted).child("Sending…"))
                })
                .when(pending != Some(i), |d| {
                    d.child(button(("queued-edit", i), assets::Icon::Pencil, "Edit".into())
                        .on_click(cx.listener(move |this, _, _, cx| this.edit_queued(id, i, cx))))
                    .child(button(("queued-remove", i), assets::Icon::X, "Remove".into())
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_queued(id, i, cx))))
                }),
            );
        }
        col = col.child(centered(panel).flex_shrink_0());
        col
    }

    pub(super) fn resume_button(&self, id: u64, label: bool, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let blocked = self.store.thread(id).is_some_and(|thread| {
            thread.subscription_limits.iter().any(|limit| limit.blocks(thread.agent, now()))
        });
        div().id("resume").flex().flex_shrink_0().items_center().justify_center().gap_1p5()
            .h(px(28.)).rounded_full().text_xs().font_weight(FontWeight::MEDIUM)
            .when(label, |d| d.px_3())
            .when(!label, |d| d.w(px(28.)))
            .bg(theme.accent).text_color(theme.on_accent)
            .when(blocked, |d| d.opacity(0.45))
            .when(!blocked, |d| d.cursor_pointer().hover(|h| h.opacity(0.85)))
            .child(assets::icon(assets::Icon::Play, 12.))
            .when(label, |d| d.child("Resume"))
            .tooltip(tip(if blocked { "Choose another provider or wait for the usage reset" } else { "Resume" }, self.theme))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.resume(id, cx);
                window.focus(&this.input.focus_handle(cx), cx);
            }))
    }

    /// Shown when the next message will likely make the agent compact first;
    /// a click compacts now instead.
    fn compact_button(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let theme = self.theme;
        let usage = thread.context.as_ref().filter(|usage| usage.compacts_next_turn())?;
        if thread.status == Status::Running || thread.session_id.is_none() || thread.handoff {
            return None;
        }
        let id = thread.id;
        let full = usage.percent().map_or_else(|| "Context is nearly full".into(), |percent| format!("Context is {percent}% full"));
        let detail = format!(
            "Compact the context now\n{full}. {} will likely compact it before answering your next message.",
            thread.agent.name(),
        );
        Some(div().id("compact").flex().flex_shrink_0().items_center().gap_1p5().h(px(26.)).px_2()
            .rounded_md().text_xs().font_weight(FontWeight::MEDIUM).whitespace_nowrap()
            .text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
            .tooltip(tip(detail, theme))
            .child(assets::icon(assets::Icon::FoldVertical, 13.).text_color(theme.warn))
            .child("Compact")
            .child(div().text_color(theme.muted).child(crate::transcript::tokens(usage.used)))
            .on_click(cx.listener(move |this, _, _, cx| { this.compact(id, cx); })))
    }

    fn composer_ready(&self, thread: &Thread, cx: &Context<Self>) -> bool {
        !self.attachment_jobs.contains_key(&thread.id)
            && (!thread.draft_attachments.is_empty() || !self.input.read(cx).text().trim().is_empty())
    }

    fn remove_attachment(&mut self, id: u64, i: usize, cx: &mut Context<Self>) {
        if let Some(thread) = self.store.thread_mut(id) {
            if i < thread.draft_attachments.len() {
                thread.draft_attachments.remove(i);
                self.save();
                self.set_attachment_error(id, None, cx);
            }
        }
    }

    pub(super) fn composer(&self, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let running = thread.status == Status::Running;
        let stopping = self.turns.get(&thread.id).is_some_and(|t| t.process.stop_requested());
        let stopped = thread.resume_prompt().is_some();
        let id = thread.id;
        let loading = self.attachment_jobs.contains_key(&id);
        let typed = self.composer_ready(thread, cx);
        let button = if running && typed && !stopping {
            let mark = match self.follow_up_mode(thread.agent, window.modifiers().control) {
                FollowUp::Steer => assets::Icon::CornerDownRight,
                FollowUp::Queue => assets::Icon::ListEnd,
            };
            let hint = match (thread.agent.supports_steering(), self.store.settings.follow_up) {
                (false, _) => "Queue for after this turn (Enter)",
                (true, FollowUp::Steer) => "Steer the running turn (Enter) · Ctrl+Enter to queue instead",
                (true, FollowUp::Queue) => "Queue for after this turn (Enter) · Ctrl+Enter to steer instead",
            };
            self.round_button("follow-up", true)
                .child(assets::icon(mark, 14.))
                .tooltip(tip(hint, theme))
                .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                    this.submit(ev.modifiers().control, cx);
                }))
                .into_any_element()
        } else if running {
            self.stop_button(thread.id, !stopping, cx).into_any_element()
        } else if stopped && !typed && !loading {
            self.resume_button(thread.id, false, cx).into_any_element()
        } else {
            self.send_button(cx).into_any_element()
        };
        centered(
            div().id("composer-card").relative().flex().flex_col().gap_2().w_full().p_2().rounded(px(16.))
                .bg(theme.card).border_1().border_color(theme.border).shadow_md()
                .on_drop(cx.listener(move |this, files: &ExternalPaths, _, cx| {
                    this.add_files(id, files.paths().to_vec(), cx);
                }))
                .children(thread.subscription_limits.iter()
                    .find(|limit| limit.agent == thread.agent)
                    .filter(|_| stopped)
                    .map(|limit| div().px_2().pt_1().text_xs().text_color(theme.warn).child(limit.summary(now()))))
                .when(!thread.draft_attachments.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap_2().px_2().pt_2()
                        .children(thread.draft_attachments.iter().enumerate().map(|(i, attachment)| {
                            div().relative()
                                .child(media::AttachmentTile::draft(format!("draft-preview-{i}"), attachment, theme))
                                .child(div().id(("remove-attachment", i)).cursor_pointer()
                                    .absolute().top_1().right_1().size(px(20.)).occlude()
                                    .flex().items_center().justify_center().rounded_md()
                                    .bg(theme.card.opacity(0.94)).border_1().border_color(theme.border).text_color(theme.text)
                                    .hover(|h| h.bg(theme.hover))
                                    .tooltip(tip(format!("Remove {}", attachment.name), theme))
                                    .child(assets::icon(assets::Icon::X, 10.))
                                    .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(id, i, cx))))
                        })))
                })
                .when_some(self.attachment_errors.get(&id), |d, error| {
                    d.child(div().px_2().text_xs().text_color(theme.warn).child(error.clone()))
                })
                .when(self.quote_edit.is_some_and(|(thread, _)| thread == id), |d| d.child(self.quote_comment_editor(cx)))
                .children(self.file_menu(id, window, cx))
                .children(self.render_command_menu(window, cx))
                .child(
                    div().id("composer")
                        .on_click(cx.listener(|this, _, window, cx| {
                            window.focus(&this.input.focus_handle(cx), cx)
                        }))
                        .px_2().py_1p5().text_sm().child(self.input.clone()),
                )
                .child(
                    div().flex().items_center().gap_3().pl_0p5()
                        // The pickers give way first, so the send button stays in the card.
                        .child(div().flex().min_w_0().overflow_hidden().items_center().gap_0p5()
                            .child(composer_tool("attach-file", assets::Icon::Paperclip, theme)
                                .tooltip(tip("Attach text files, images or PDFs", theme))
                                .on_click(cx.listener(move |this, _, _, cx| this.pick_files(id, cx))))
                            .child(self.model_picker(thread, window, cx))
                            .when(!thread.agent.efforts(thread.model()).is_empty(), |d| d.child(self.effort_picker(thread, window, cx)))
                            .child(self.permission_picker(thread, window, cx)))
                        .child(div().flex_1().min_w_0().truncate().text_xs()
                            .text_color(theme.muted).text_right()
                            .when(loading, |d| d.child("Adding attachments…"))
                            .when(!loading && running && !stopping, |d| d.child("Esc to stop")))
                        .children(self.compact_button(thread, cx))
                        .when(stopped && (typed || loading), |d| d.child(self.resume_button(id, false, cx)))
                        .child(button),
                ),
        )
        .flex_shrink_0()
        .px_6()
        .pt_1()
        .pb_4()
    }
}

impl Workspace {
    /// The composer of the pane that does not have the keyboard: the same card,
    /// showing the draft, until a click gives the pane the real one.
    pub(super) fn idle_composer(&self, thread: &Thread) -> impl IntoElement {
        let theme = self.theme;
        let (icon, color) = permission_icon(thread.permission_mode, theme);
        let chip = |mark: gpui::AnyElement, label: String| {
            div().flex().flex_shrink_0().items_center().gap_1p5().h(px(26.)).px_2().text_xs().text_color(theme.muted)
                .child(mark)
                .child(div().font_weight(FontWeight::MEDIUM).child(label))
                .child("▾")
        };
        let draft = thread.draft.trim();
        centered(
            div().id(("idle-composer", thread.id as usize)).flex().flex_col().gap_2().w_full().p_2().rounded(px(16.))
                .bg(theme.card).border_1().border_color(theme.border).shadow_md().cursor_text()
                .child(div().px_2().py_1p5().text_sm().min_h(px(26.)).line_clamp(4)
                    .text_color(if draft.is_empty() { theme.muted } else { theme.text })
                    .child(if draft.is_empty() { "Ask the agent to do something".to_owned() } else { draft.to_owned() }))
                .child(
                    div().flex().items_center().gap_3().pl_0p5()
                        .child(div().flex().min_w_0().overflow_hidden().items_center().gap_0p5()
                            .child(div().flex().flex_shrink_0().items_center().justify_center().size(px(26.))
                                .text_color(theme.muted).child(assets::icon(assets::Icon::Paperclip, 14.)))
                            .child(chip(super::agent_icon(thread.agent, 13., theme.text), thread.model_name().to_string()))
                            .child(chip(assets::icon(assets::Icon::Brain, 13.).text_color(theme.muted).into_any_element(), thread.effort().name().to_string()))
                            .child(chip(assets::icon(icon, 13.).text_color(color).into_any_element(), permission_label(thread.permission_mode).to_string())))
                        .child(div().flex_1())
                        .child(self.round_button("idle-send", false).child("↑")),
                ),
        )
        .flex_shrink_0()
        .px_6()
        .pt_1()
        .pb_4()
    }
}

fn composer_tool(id: &'static str, icon: assets::Icon, theme: Theme) -> gpui::Stateful<gpui::Div> {
    div().id(id).flex().flex_shrink_0().items_center().justify_center()
        .size(px(26.)).rounded_md().text_color(theme.muted).cursor_pointer()
        .hover(|h| h.bg(theme.hover).text_color(theme.text))
        .child(assets::icon(icon, 14.))
}

/// The mark and color of a permission mode: cautious, delegated, unrestricted.
fn permission_icon(mode: PermissionMode, theme: Theme) -> (assets::Icon, gpui::Rgba) {
    match mode {
        PermissionMode::Manual => (assets::Icon::Hand, theme.ok),
        PermissionMode::Auto => (assets::Icon::ShieldCheck, theme.accent),
        PermissionMode::FullAccess => (assets::Icon::ShieldAlert, theme.warn),
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{point, size, ClipboardEntry, ClipboardItem, FileDropEvent, TestAppContext, VisualTestContext};
    use kiln_core::{AttachmentContent, Store};

    #[gpui::test]
    fn picker_drop_and_paste_add_images_to_the_same_draft(cx: &mut TestAppContext) {
        let files = tempfile::tempdir().unwrap();
        let png = |name| {
            let path = files.path().join(name);
            image::RgbaImage::new(8, 8).save(&path).unwrap();
            path
        };
        let picked = png("picked.png");
        let dropped = png("dropped.png");
        let copied = png("copied.png");
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        cx.update(crate::text_input::bind_keys);
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| Workspace::preview(store, window, cx));

        window.update(cx, |workspace, _, cx| workspace.pick_files(id, cx)).unwrap();
        cx.simulate_path_prompt_response(|_| Some(vec![picked.clone()]));
        cx.run_until_parked();

        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let position = point(px(650.), px(360.));
        cx.simulate_event(FileDropEvent::Entered {
            position, paths: ExternalPaths([dropped].into_iter().collect()),
        });
        cx.simulate_event(FileDropEvent::Submit { position });
        let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.simulate_input("Compare these.");
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths([copied.clone()].into_iter().collect()))],
        });
        cx.simulate_keystrokes(&format!("{modifier}-v"));
        let bitmap = gpui::Image::from_bytes(gpui::ImageFormat::Png, std::fs::read(copied).unwrap());
        cx.write_to_clipboard(ClipboardItem::new_image(&bitmap));
        cx.simulate_keystrokes(&format!("{modifier}-v"));
        cx.run_until_parked();

        window.update(&mut cx, |workspace, _, cx| {
            let thread = workspace.store.thread(id).unwrap();
            let draft = workspace.composer_prompt(thread, cx);
            assert_eq!(draft.body, "Compare these.");
            let names: Vec<_> = draft.attachments.iter().map(|file| file.name.as_str()).collect();
            assert_eq!(names, ["picked.png", "dropped.png", "copied.png", "Clipboard image"]);
            assert!(draft.attachments.iter().all(|file| matches!(file.content, AttachmentContent::Image { .. })));
            workspace.remove_attachment(id, 1, cx);
            assert_eq!(workspace.store.thread(id).unwrap().draft_attachments[1].name, "copied.png");
        }).unwrap();
    }
}
