//! The workspace's settings dialog.

pub(crate) mod acp;
pub(crate) mod providers;
pub(crate) mod spelling;
mod updates;
pub(crate) mod usage;
mod worktrees;

use crate::theme::Theme;
use crate::tooltip::tip;
use crate::workspace::{permission_label, Menu, Workspace};
use crate::{
    assets::{icon, Icon},
    theme::MONO,
};
use gpui::{
    actions, anchored, deferred, div, prelude::*, px, relative, rgba, transparent_black, AnyElement, App, Context, Div,
    ElementId, FocusHandle, Focusable, FontWeight, KeyBinding, KeyDownEvent, PathPromptOptions, SharedString,
    Window,
};
use kiln_core::{
    checkout::BranchPrefix, policy::Decision, settings::AgentModel, Agent, Appearance, Fetch, FollowUp, Palette, Settings, Detail,
};
use std::time::Duration;

/// How long typing pauses before a typed setting is written to disk.
const TYPED_SAVE: Duration = Duration::from_secs(1);

/// The kinds of branch prefix offered, apart from the custom text.
#[derive(Clone, Copy, PartialEq)]
enum PrefixKind {
    Kiln,
    CommitType,
    Custom,
}

/// The tabs of the settings dialog.
#[derive(Clone, Copy, PartialEq)]
enum Page {
    General,
    Composer,
    Providers,
    Projects,
    Environments,
    Usage,
}

impl Page {
    const ALL: [Page; 5] = [Page::General, Page::Composer, Page::Providers, Page::Projects, Page::Environments];

    fn name(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Composer => "Composer",
            Page::Providers => "Providers",
            Page::Projects => "Projects",
            Page::Environments => "Environments",
            Page::Usage => "Usage",
        }
    }
}

actions!(kiln, [OpenSettings]);

pub fn bind_keys(cx: &mut App) {
    let shortcut = if cfg!(target_os = "macos") {
        "cmd-,"
    } else {
        "ctrl-,"
    };
    cx.bind_keys([KeyBinding::new(shortcut, OpenSettings, None)]);
}

pub(crate) struct SettingsModal {
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    page: Page,
    worktrees: worktrees::WorktreesState,
}

impl Workspace {
    pub(crate) fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_at(Page::General, window, cx);
    }

    /// Open settings on the page that shows which providers are installed.
    pub(crate) fn open_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_at(Page::Providers, window, cx);
    }

    pub(crate) fn open_environments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_at(Page::Environments, window, cx);
    }

    pub(crate) fn environments_open(&self) -> bool {
        self.settings_modal.as_ref().is_some_and(|modal| modal.page == Page::Environments)
    }

    pub(crate) fn reset_settings_restore_focus(&mut self) {
        if let Some(modal) = &mut self.settings_modal {
            modal.previous_focus = None;
        }
    }

    /// Open the standalone usage dialog.
    pub(crate) fn open_usage(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings_at(Page::Usage, window, cx);
    }

    fn open_settings_at(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = &mut self.settings_modal {
            modal.page = page;
            self.show_settings_page(cx);
            return;
        }
        self.palette = None;
        self.menu = None;
        let custom = match &self.store.settings.branch_prefix {
            BranchPrefix::Custom(text) => text.clone(),
            _ => String::new(),
        };
        self.prefix_input
            .update(cx, |input, cx| input.set_text(&custom, cx));
        let instructions = self.store.settings.commit_instructions.clone();
        self.commit_instructions_input
            .update(cx, |input, cx| input.set_text(&instructions, cx));
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        window.focus(&focus, cx);
        self.settings_modal = Some(SettingsModal {
            focus,
            previous_focus,
            page,
            worktrees: Default::default(),
        });
        self.load_worktrees(cx);
        self.show_settings_page(cx);
    }

    /// Bring the current page's data up to date.
    fn show_settings_page(&mut self, cx: &mut Context<Self>) {
        match self.settings_modal.as_ref().map(|modal| modal.page) {
            Some(Page::Usage) => self.refresh_usage_if_stale(cx),
            Some(Page::Providers) => {
                self.detect_providers(cx);
                self.check_acp_agents(cx);
            }
            Some(Page::Environments) => self.remote.update(cx, |remote, cx| remote.connect_if_needed(cx)),
            _ => {}
        }
        cx.notify();
    }

    /// Use the typed text as the branch prefix, and write it once typing pauses.
    pub(crate) fn keep_branch_prefix(&mut self, cx: &mut Context<Self>) {
        let BranchPrefix::Custom(text) = &mut self.store.settings.branch_prefix else {
            return;
        };
        let typed = self.prefix_input.read(cx).text().replace('\n', "");
        if *text == typed {
            return;
        }
        *text = typed;
        cx.notify();
        self.prefix_save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPED_SAVE).await;
            let _ = this.update(cx, |this, _| this.save());
        });
    }

    /// Keep the typed commit message instructions, and write them once typing pauses.
    pub(crate) fn keep_commit_instructions(&mut self, cx: &mut Context<Self>) {
        let typed = self.commit_instructions_input.read(cx).text().to_owned();
        if self.store.settings.commit_instructions == typed {
            return;
        }
        self.store.settings.commit_instructions = typed;
        cx.notify();
        self.commit_instructions_save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TYPED_SAVE).await;
            let _ = this.update(cx, |this, _| this.save());
        });
    }

    /// Give the keyboard back to the settings dialog, as a closed menu does.
    pub(crate) fn focus_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(modal) = &self.settings_modal {
            window.focus(&modal.focus, cx);
        }
    }

    /// The commit message model's display name, as the providers name it.
    fn commit_model_name(&self, chosen: &AgentModel) -> String {
        let advertised = match self.discovered_models(chosen.agent) {
            Some(Ok(models)) => models.iter().find(|m| m.id == chosen.model).map(|m| m.name.clone()),
            _ => None,
        };
        advertised.unwrap_or_else(|| chosen.agent.model_name(&chosen.model).to_owned())
    }

    pub(crate) fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.menu, Some(Menu::CommitModel { .. })) {
            self.menu = None;
        }
        // Closing ends the Undo notice, so a removal waiting on it happens now.
        self.finish_worktree_removal(cx);
        if let Some(modal) = self.settings_modal.take() {
            let focus = modal
                .previous_focus
                .unwrap_or_else(|| self.input.focus_handle(cx));
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    fn pick_new_project_root(&mut self, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose a folder for new projects".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.store.settings.new_project_root = Some(dir);
                this.save();
                cx.notify();
            });
        })
        .detach();
    }

    #[cfg(feature = "preview")]
    pub(crate) fn preview_update(&mut self, state: &str, cx: &mut Context<Self>) -> Result<(), String> {
        self.updates.preview(state)?;
        if self.settings_modal.is_none() {
            self.settings_modal = Some(SettingsModal {
                focus: cx.focus_handle(), previous_focus: None, page: Page::General, worktrees: Default::default(),
            });
        }
        Ok(())
    }

    pub(crate) fn render_settings(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let modal = self.settings_modal.as_ref()?;
        if modal.page == Page::Usage { return Some(self.usage_modal(cx)); }
        let theme = self.theme;
        let settings = &self.store.settings;

        let appearance = setting_row(
            Some(row_icon(theme, Icon::SunMoon)),
            "Appearance",
            None,
            self.segmented(
                "appearance",
                settings.appearance,
                [
                    (Appearance::System, "System", Some(Icon::Monitor)),
                    (Appearance::Light, "Light", Some(Icon::Sun)),
                    (Appearance::Dark, "Dark", Some(Icon::Moon)),
                ],
                |s, value| s.appearance = value,
                cx,
            ),
        );
        let palette = setting_row(
            Some(row_icon(theme, Icon::Palette)),
            "Theme",
            None,
            self.palette_picker(settings.palette, cx),
        );
        let notifications = setting_row(
            Some(row_icon(theme, Icon::Bell)),
            "System notifications",
            Some(hint(theme, "When an agent finishes, fails, or needs approval.")),
            self.segmented(
                "system-notifications",
                settings.system_notifications,
                [(true, "On", None), (false, "Off", None)],
                |s, value| s.system_notifications = value,
                cx,
            ),
        );
        let keep_awake = crate::keep_awake::SUPPORTED.then(|| {
            setting_row(
                Some(row_icon(theme, Icon::Coffee)),
                "Keep awake while working",
                Some(hint(theme, "The Mac and its display stay awake while a thread works.")),
                self.segmented(
                    "keep-awake",
                    settings.keep_awake,
                    [(true, "On", None), (false, "Off", None)],
                    |s, value| s.keep_awake = value,
                    cx,
                ),
            )
        });
        let debug_logs = setting_row(
            Some(row_icon(theme, Icon::Bug)),
            "Debug logs",
            Some(hint(
                theme,
                format!(
                    "Kept only on this computer, in {}",
                    self.log_dir().display()
                ),
            )),
            self.segmented(
                "debug-logs",
                settings.debug_logs(),
                [(true, "On", None), (false, "Off", None)],
                |s, value| s.debug_logs = Some(value),
                cx,
            ),
        );
        let context_meter = setting_row(
            Some(row_icon(theme, Icon::ChartPie)),
            "Context window",
            Some(hint(theme, "Show how full the thread's context is in thread details.")),
            self.segmented(
                "context-meter",
                settings.context_meter,
                [(true, "Shown", None), (false, "Hidden", None)],
                |s, value| s.context_meter = value,
                cx,
            ),
        );
        let auto_compact = setting_row(
            Some(row_icon(theme, Icon::FoldVertical)),
            "Compact long threads",
            Some(hint(
                theme,
                "Compact a thread's context automatically once it holds this many tokens.",
            )),
            self.segmented(
                "auto-compact",
                settings.auto_compact_tokens,
                [
                    (None, "Never", None),
                    (Some(200_000), "200k", None),
                    (Some(400_000), "400k", None),
                    (Some(800_000), "800k", None),
                ],
                |s, value| s.auto_compact_tokens = value,
                cx,
            ),
        );
        let detail = setting_row(
            Some(row_icon(theme, Icon::Wrench)),
            "Agent activity",
            Some(hint(
                theme,
                match settings.detail {
                    Detail::Full => "Everything the agent does stays in the conversation.",
                    Detail::Problems => "Tool calls show while they run and stay only if they fail.",
                    Detail::Messages => "Tool calls are hidden; the agent's messages stay.",
                    Detail::Answers => "Only your prompt and the agent's final reply stay.",
                },
            )),
            self.segmented(
                "agent-detail",
                settings.detail,
                [
                    (Detail::Full, "Full", None),
                    (Detail::Problems, "Problems", None),
                    (Detail::Messages, "Messages", None),
                    (Detail::Answers, "Answers", None),
                ],
                |s, value| s.detail = value,
                cx,
            ),
        );
        let follow_up = setting_row(
            Some(row_icon(theme, Icon::CornerDownLeft)),
            "While an agent works, Enter",
            Some(hint(
                theme,
                match settings.follow_up {
                    FollowUp::Queue => {
                        "Enter saves the message for after the turn; Ctrl+Enter steers."
                    }
                    FollowUp::Steer => {
                        "Enter sends the message to the running turn; Ctrl+Enter queues it."
                    }
                },
            )),
            self.segmented(
                "follow-up",
                settings.follow_up,
                [
                    (FollowUp::Queue, "Queues", None),
                    (FollowUp::Steer, "Steers", None),
                ],
                |s, value| s.follow_up = value,
                cx,
            ),
        );
        let slash_skills = setting_row(
            Some(row_icon(theme, Icon::SquareSlash)),
            "Skills in the / menu",
            Some(hint(theme, "Skills are always listed after $.")),
            self.segmented(
                "slash-skills",
                settings.slash_skills,
                [(true, "Shown", None), (false, "Hidden", None)],
                |s, value| s.slash_skills = value,
                cx,
            ),
        );

        let permissions = setting_row(
            Some(row_icon(theme, Icon::ShieldCheck)),
            "Permission mode",
            None,
            self.segmented(
                "permission-mode",
                settings.permission_mode,
                Agent::default()
                    .permission_modes()
                    .iter()
                    .copied()
                    .map(|mode| (mode, permission_label(mode), None)),
                |s, value| s.permission_mode = value,
                cx,
            ),
        );
        let web = setting_row(
            Some(row_icon(theme, Icon::Globe)),
            "Web access in Manual mode",
            None,
            self.segmented(
                "web-access",
                settings.web,
                [
                    (Decision::Ask, "Ask first", None),
                    (Decision::Allow, "Allow", None),
                    (Decision::Deny, "Block", None),
                ],
                |s, value| s.web = value,
                cx,
            ),
        );

        let folder = settings.new_project_root.as_ref().map_or_else(
            || hint(theme, "Ask for a folder each time"),
            |dir| {
                div()
                    .text_xs()
                    .font_family(MONO)
                    .text_color(theme.muted)
                    .child(dir.display().to_string())
                    .into_any_element()
            },
        );
        let projects = setting_row(
            Some(row_icon(theme, Icon::Folder)),
            "Folder for new projects",
            Some(folder),
            div()
                .flex()
                .gap_1p5()
                .when(settings.new_project_root.is_some(), |d| {
                    d.child(
                        settings_button("reset-project-folder", theme, false)
                            .child("Ask each time")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.settings.new_project_root = None;
                                this.save();
                                cx.notify();
                            })),
                    )
                })
                .child(
                    settings_button("choose-project-folder", theme, false)
                        .gap_1p5()
                        .child(icon(Icon::FolderOpen, 14.))
                        .child(if settings.new_project_root.is_some() {
                            "Change…"
                        } else {
                            "Choose…"
                        })
                        .on_click(cx.listener(|this, _, _, cx| this.pick_new_project_root(cx))),
                ),
        );

        let kind = match &settings.branch_prefix {
            BranchPrefix::Kiln => PrefixKind::Kiln,
            BranchPrefix::CommitType => PrefixKind::CommitType,
            BranchPrefix::Custom(_) => PrefixKind::Custom,
        };
        let custom_text = self.prefix_input.read(cx).text().replace('\n', "");
        let example = match kind {
            PrefixKind::CommitType => {
                "The agent names the type of its work. Worktrees you make use feat/.".to_string()
            }
            _ => match settings.branch_prefix.resolve(None) {
                p if p.is_empty() => "Branches get no prefix.".to_string(),
                p => format!("Branches look like {p}/add-sidebar."),
            },
        };
        let prefix = setting_row(
            Some(row_icon(theme, Icon::GitBranch)),
            "Branch prefix",
            Some(hint(theme, example)),
            self.segmented(
                "branch-prefix",
                kind,
                [
                    (PrefixKind::Kiln, "kiln/", None),
                    (PrefixKind::CommitType, "feat/, fix/, …", None),
                    (PrefixKind::Custom, "Custom", None),
                ],
                move |s, kind| {
                    s.branch_prefix = match kind {
                        PrefixKind::Kiln => BranchPrefix::Kiln,
                        PrefixKind::CommitType => BranchPrefix::CommitType,
                        PrefixKind::Custom => BranchPrefix::Custom(custom_text.clone()),
                    }
                },
                cx,
            ),
        )
        .when(kind == PrefixKind::Custom, |d| {
            d.child(
                div()
                    .id("branch-prefix-input")
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.prefix_input.focus_handle(cx), cx)
                    }))
                    .px_2p5()
                    .py_1p5()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.window)
                    .text_sm()
                    .font_family(MONO)
                    .child(self.prefix_input.clone()),
            )
        });

        let picking = matches!(self.menu, Some(Menu::CommitModel { .. }));
        let commit_button = settings_button("commit-model", theme, picking)
            .gap_1p5()
            .max_w(px(220.))
            .map(|d| match &settings.commit_model {
                Some(chosen) => d
                    .child(crate::workspace::agent_icon(chosen.agent, 13., theme.text))
                    .child(div().truncate().child(self.commit_model_name(chosen))),
                None => d.child("Thread's model"),
            })
            .child(icon(Icon::ChevronDown, 13.).text_color(theme.muted))
            .on_click(cx.listener(|this, _, window, cx| this.open_commit_model_picker(window, cx)));
        let commit_menu = match self.menu {
            Some(Menu::CommitModel { agent }) => {
                let thread = self.selected.and_then(|id| self.store.thread(id));
                let chosen = settings.commit_model.as_ref()
                    .filter(|chosen| chosen.agent == agent)
                    .map(|chosen| chosen.model.clone());
                Some(self.model_menu(thread, false, agent, chosen, window, cx))
            }
            _ => None,
        };
        let commit_model = setting_row(
            Some(row_icon(theme, Icon::Sparkles)),
            "Commit message model",
            Some(hint(
                theme,
                if settings.commit_model.is_some() {
                    "Writes every generated commit message, at its lowest effort."
                } else {
                    "The thread's model writes the message, at its lowest effort."
                },
            )),
            div()
                .flex()
                .gap_1p5()
                .when(settings.commit_model.is_some(), |d| {
                    d.child(
                        settings_button("reset-commit-model", theme, false)
                            .child("Use thread's")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.store.settings.commit_model = None;
                                this.save();
                                cx.notify();
                            })),
                    )
                })
                .child(
                    div().relative().child(commit_button).when_some(commit_menu, |d, menu| {
                        d.child(self.backdrop(window, cx)).child(
                            div().absolute().top_0().right_0().child(
                                deferred(
                                    anchored()
                                        .anchor(gpui::Anchor::BottomRight)
                                        .snap_to_window()
                                        .child(menu.mb_1()),
                                )
                                .with_priority(2),
                            ),
                        )
                    }),
                ),
        );

        let commit_instructions = setting_row(
            Some(row_icon(theme, Icon::GitCommitHorizontal)),
            "Commit message instructions",
            Some(hint(
                theme,
                "When you commit with an empty message, the commit message model writes one following these.",
            )),
            div(),
        )
        .child(
            div()
                .id("commit-instructions-input")
                .on_click(cx.listener(|this, _, window, cx| {
                    window.focus(&this.commit_instructions_input.focus_handle(cx), cx)
                }))
                .min_h(px(56.))
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.window)
                .text_sm()
                .child(self.commit_instructions_input.clone()),
        );

        let chosen = crate::open_in::default(&self.apps, settings.open_in.as_deref()).map(|app| app.bundle);
        let open_in = (!self.apps.is_empty()).then(|| {
            setting_row(
                Some(row_icon(theme, Icon::SquareArrowOutUpRight)),
                "Open folders in",
                Some(hint(theme, "The thread details card opens the folder here; its menu lists the others.")),
                div(),
            )
            .child(div().flex().flex_wrap().gap_1p5().pl(px(40.)).children(self.apps.iter().map(|app| {
                let bundle = app.bundle;
                settings_button(bundle, theme, chosen == Some(bundle))
                    .gap_1p5()
                    .child(crate::workspace::app_icon(app, 16.))
                    .child(app.name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.settings.open_in = Some(bundle.to_owned());
                        this.save();
                        cx.notify();
                    }))
            })))
        });

        let fetch = setting_row(
            Some(row_icon(theme, Icon::CloudDownload)),
            "Fetch origin first",
            Some(hint(
                theme,
                match settings.fetch {
                    Fetch::Ask => "The branch menu offers both. Agents' worktrees do not fetch.",
                    Fetch::Always => "Every new worktree, also an agent's, fetches origin first.",
                    Fetch::Never => "New worktrees start from what was fetched before.",
                },
            )),
            self.segmented(
                "fetch",
                settings.fetch,
                [
                    (Fetch::Ask, "Ask each time", None),
                    (Fetch::Always, "Always", None),
                    (Fetch::Never, "Never", None),
                ],
                |s, value| s.fetch = value,
                cx,
            ),
        );

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .id("settings-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x00000055))
                        .occlude()
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_settings(window, cx)),
                        ),
                )
                .child(
                    div()
                        .id("settings-dialog")
                        .track_focus(&modal.focus)
                        .tab_group()
                        .tab_stop(false)
                        .occlude()
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            match ev.keystroke.key.as_str() {
                                "escape" => {
                                    cx.stop_propagation();
                                    if matches!(this.menu, Some(Menu::CommitModel { .. })) {
                                        this.menu = None;
                                        this.focus_settings(window, cx);
                                        cx.notify();
                                    } else if !ev.is_held && !this.cancel_worktree_dialog(cx) {
                                        this.close_settings(window, cx);
                                    }
                                }
                                "tab" => {
                                    cx.stop_propagation();
                                    if ev.keystroke.modifiers.shift {
                                        window.focus_prev(cx);
                                    } else {
                                        window.focus_next(cx);
                                    }
                                }
                                _ => {}
                            }
                        }))
                        .flex()
                        .flex_col()
                        .w(px(580.))
                        // Fixed, so switching tabs does not resize the dialog.
                        .h(px(600.))
                        .max_w(relative(1.))
                        .max_h(relative(1.))
                        .rounded(px(14.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.card)
                        .shadow_lg()
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .items_center()
                                .justify_between()
                                .px_5()
                                .py_3()
                                .border_b_1()
                                .border_color(theme.border)
                                .child(
                                    div()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Settings"),
                                )
                                .child(
                                    div()
                                        .id("close-settings")
                                        .tab_index(0)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(28.))
                                        .rounded_md()
                                        .border_1()
                                        .border_color(transparent_black())
                                        .text_color(theme.muted)
                                        .cursor_pointer()
                                        .hover(|d| d.bg(theme.hover).text_color(theme.text))
                                        .focus_visible(|d| d.border_color(theme.accent))
                                        .tooltip(tip("Close (Esc)", theme))
                                        .child(icon(Icon::X, 16.))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.close_settings(window, cx);
                                        })),
                                ),
                        )
                        .child(self.settings_tabs(modal.page, cx))
                        .child(
                            div()
                                .id("settings-content")
                                .min_h_0()
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap_5()
                                .px_5()
                                .pt_4()
                                .pb_5()
                                .map(|d| match modal.page {
                                    Page::General => d
                                        .child(settings_card(
                                            theme,
                                            [appearance, palette, detail, notifications].into_iter().chain(keep_awake).chain(open_in).chain([debug_logs]),
                                        ))
                                        .child(settings_section(theme, "Version", self.update_settings(cx))),
                                    Page::Composer => d.child(settings_card(
                                        theme,
                                        [follow_up, slash_skills, context_meter, auto_compact, self.spelling_settings(cx)],
                                    )),
                                    Page::Providers => d
                                        .child(settings_section(
                                            theme,
                                            "Permissions for new threads",
                                            [permissions, web],
                                        ))
                                        .child(settings_section(
                                            theme,
                                            "Agent tools",
                                            self.provider_settings(cx),
                                        ))
                                        .child(settings_section(
                                            theme,
                                            "Local ACP agents",
                                            self.acp_settings(cx),
                                        )),
                                    Page::Projects => d
                                        .child(settings_card(theme, [projects, prefix, fetch, commit_model, commit_instructions]))
                                        .child(settings_section(
                                            theme,
                                            "Worktrees",
                                            self.worktree_settings(cx),
                                        )),
                                    Page::Environments => d.child(self.environment_settings(cx)),
                                    Page::Usage => d,
                                }),
                        )
                        .children(self.worktree_overlays(cx)),
                ),
        )
    }

    /// The row of tabs under the dialog's title.
    fn settings_tabs(&self, current: Page, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_shrink_0()
            .gap_1()
            .px_4()
            .border_b_1()
            .border_color(theme.border)
            .children(Page::ALL.into_iter().map(|page| {
                let on = page == current;
                div()
                    .id(page.name())
                    .tab_index(0)
                    .px_2p5()
                    .py_2()
                    .border_b_2()
                    .text_sm()
                    .cursor_pointer()
                    .when(on, |d| d.border_color(theme.accent).text_color(theme.text))
                    .when(!on, |d| {
                        d.border_color(transparent_black())
                            .text_color(theme.muted)
                            .hover(|d| d.text_color(theme.text))
                    })
                    .focus_visible(|d| d.underline())
                    .child(page.name())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(modal) = &mut this.settings_modal {
                            modal.page = page;
                            this.show_settings_page(cx);
                        }
                    }))
            }))
    }

    /// A segmented control that writes the chosen value to the settings.
    /// A swatch of each palette, drawn as a tiny window in the current light or dark mode.
    fn palette_picker(&self, current: Palette, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        div().flex().gap_2().children(Palette::ALL.map(|palette| {
            let look = Theme::of(palette, theme.dark, theme.font);
            let on = current == palette;
            let line = |width: f32, color| div().h(px(3.)).w(px(width)).rounded_full().bg(color);
            let swatch = div()
                .flex()
                .w(px(64.))
                .h(px(40.))
                .rounded(px(6.))
                .overflow_hidden()
                .border_1()
                .border_color(look.border)
                .bg(look.window)
                .child(div().w(px(16.)).h_full().bg(look.sidebar).border_r_1().border_color(look.border))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .justify_end()
                        .gap(px(4.))
                        .p(px(6.))
                        .child(line(28., look.muted))
                        .child(line(20., look.text))
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .child(div().size(px(8.)).rounded_full().bg(look.accent)),
                        ),
                );
            div()
                .id(palette.label())
                .tab_index(0)
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .p(px(3.))
                .rounded(px(9.))
                .border_1()
                .border_color(if on { theme.accent.into() } else { transparent_black() })
                .cursor_pointer()
                .focus_visible(|d| d.border_color(theme.accent))
                .child(swatch)
                .child(
                    div()
                        .text_xs()
                        .text_color(if on { theme.text } else { theme.muted })
                        .child(palette.label()),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.store.settings.palette = palette;
                    this.save();
                    cx.notify();
                }))
        }))
    }

    fn segmented<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        current: T,
        choices: impl IntoIterator<Item = (T, &'static str, Option<Icon>)>,
        set: impl Fn(&mut Settings, T) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let theme = self.theme;
        div()
            .id(id)
            .flex()
            .flex_shrink_0()
            .p(px(2.))
            .gap(px(2.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.window)
            .children(choices.into_iter().map(|(value, name, glyph)| {
                let set = set.clone();
                let on = current == value;
                div()
                    .id(name)
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .h(px(24.))
                    .px_2p5()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(transparent_black())
                    .text_sm()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme.selected).text_color(theme.text))
                    .when(!on, |d| {
                        d.text_color(theme.muted)
                            .hover(|d| d.text_color(theme.text))
                    })
                    .focus_visible(|d| d.border_color(theme.accent))
                    .children(glyph.map(|glyph| icon(glyph, 13.)))
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        set(&mut this.store.settings, value);
                        this.save();
                        cx.notify();
                    }))
            }))
    }
}

/// A titled group of setting rows on one card.
pub(crate) fn settings_section(
    theme: Theme,
    title: &'static str,
    rows: impl IntoIterator<Item = Div>,
) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .gap_2()
        .child(
            div()
                .px_1()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.muted)
                .child(title.to_uppercase()),
        )
        .child(settings_card(theme, rows))
}

/// Setting rows on one card, divided by lines.
fn settings_card(theme: Theme, rows: impl IntoIterator<Item = Div>) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .rounded(px(10.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.fill)
        .children(
            rows.into_iter()
                .enumerate()
                .map(|(i, row)| row.when(i > 0, |d| d.border_t_1().border_color(theme.border))),
        )
}

/// One setting: an icon, its label and hint on the left, its control on the right.
pub(crate) fn setting_row(
    lead: Option<Div>,
    label: impl IntoElement,
    hint: Option<AnyElement>,
    control: impl IntoElement,
) -> Div {
    div().flex().flex_col().gap_2().px_3p5().py_2p5().child(
        div()
            .flex()
            .items_center()
            .gap_3()
            .children(lead)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .child(label)
                    .children(hint),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .ml_1()
                    .child(control),
            ),
    )
}

/// The tile at the start of a setting row.
fn row_tile(theme: Theme) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(28.))
        .rounded(px(7.))
        .bg(theme.selected)
        .text_color(theme.muted)
}

/// A row tile holding an icon.
pub(crate) fn row_icon(theme: Theme, glyph: Icon) -> Div {
    row_tile(theme).child(icon(glyph, 15.))
}

/// Muted explanatory text under a setting's label.
pub(crate) fn hint(theme: Theme, text: impl Into<SharedString>) -> AnyElement {
    div()
        .text_xs()
        .text_color(theme.muted)
        .child(text.into())
        .into_any_element()
}

pub(crate) fn settings_button(
    id: impl Into<ElementId>,
    theme: Theme,
    selected: bool,
) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .tab_index(0)
        .flex()
        .items_center()
        .h(px(30.))
        .px_2p5()
        .rounded_md()
        .border_1()
        .text_sm()
        .cursor_pointer()
        .when(selected, |d| {
            d.bg(theme.selected)
                .text_color(theme.text)
                .border_color(theme.accent)
        })
        .when(!selected, |d| {
            d.bg(theme.fill)
                .border_color(theme.border)
                .hover(|d| d.bg(theme.hover))
        })
        .focus_visible(|d| d.border_color(theme.accent).underline())
}
