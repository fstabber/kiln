use super::*;
use gpui::Div;

impl Workspace {
    pub(in crate::workspace) fn project_run_control(
        &self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let scope = self.command_scope(id)?;
        let theme = self.theme;
        let open = self.menu == Some(Menu::ProjectActions { id });
        let actions = self
            .actions_shown(id)
            .and_then(|actions| actions.as_ref().ok());
        let preferred = self
            .store
            .project_commands
            .get(&scope.project)
            .and_then(|local| local.primary.as_deref());
        let primary = actions.and_then(|actions| {
            actions
                .iter()
                .find(|action| Some(action.command.name.as_str()) == preferred)
                .or_else(|| {
                    actions.iter().find(|action| {
                        action.command.setup.is_none() && !action.command.run_on_settle
                    })
                })
                .or_else(|| actions.first())
        });

        let part = |key| {
            div()
                .id(key)
                .flex()
                .items_center()
                .gap_1p5()
                .h(px(26.))
                .px_2()
                .text_xs()
                .cursor_pointer()
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
        };
        if primary.is_none()
            && self.project_command_choices(id).is_empty()
            && !matches!(self.actions_shown(id), Some(Err(_)))
        {
            return Some(
                div()
                    .flex()
                    .flex_shrink_0()
                    .rounded_md()
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        part("add-first-project-action")
                            .rounded_md()
                            .child(assets::icon(assets::Icon::Plus, 13.).text_color(theme.muted))
                            .child("Add action")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.edit_project_commands(id, false, window, cx)
                            })),
                    ),
            );
        }
        let button = if let Some(action) = primary {
            let name = action.command.name.clone();
            let running = self
                .project_actions
                .sessions
                .get(&Key {
                    scope: scope.clone(),
                    name: name.clone(),
                })
                .is_some_and(|session| session.terminal.read(cx).command_exit().is_none());
            div()
                .flex()
                .items_center()
                .child(
                    part("run-primary-action")
                        .rounded_l_md()
                        .max_w(px(144.))
                        .tooltip(crate::tooltip::tip(format!("Run {name}"), theme))
                        .child(
                            assets::icon(command_icon(action.command.icon), 13.)
                                .text_color(if running { theme.accent } else { theme.muted }),
                        )
                        .child(div().truncate().child(name.clone()))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_project_command(id, &name, true, window, cx);
                        })),
                )
                .child(
                    part("project-run-menu")
                        .rounded_r_md()
                        .border_l_1()
                        .border_color(theme.border)
                        .when(open, |d| d.bg(theme.selected))
                        .tooltip(crate::tooltip::tip("Project actions", theme))
                        .child(assets::icon(assets::Icon::ChevronDown, 13.))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_project_run_menu(id, window, cx)
                        })),
                )
        } else {
            div().child(
                part("project-run-menu")
                    .rounded_md()
                    .when(open, |d| d.bg(theme.selected))
                    .child(assets::icon(assets::Icon::Play, 13.).text_color(theme.muted))
                    .child("Run")
                    .child(assets::icon(assets::Icon::ChevronDown, 12.).text_color(theme.muted))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_project_run_menu(id, window, cx)
                    })),
            )
        };

        Some(
            div()
                .relative()
                .flex()
                .flex_shrink_0()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(button)
                .when(open, |d| {
                    d.child(self.backdrop(window, cx)).child(
                        div().absolute().right_0().bottom_0().child(
                            deferred(
                                anchored()
                                    .anchor(gpui::Anchor::TopRight)
                                    .snap_to_window()
                                    .child(self.project_run_menu(id, &scope, primary, cx).mt_1()),
                            )
                            .with_priority(2),
                        ),
                    )
                }),
        )
    }

    fn open_project_run_menu(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.reload_project_commands();
        self.toggle_menu(Menu::ProjectActions { id }, cx);
        if self.menu.is_some() {
            self.menu_highlight = 0;
            window.focus(&self.menu_focus, cx);
        }
    }

    fn project_run_menu_key(
        &mut self,
        id: u64,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let choices = self.project_command_choices(id);
        let count = choices.len() + 2;
        let index = self.menu_highlight.min(count - 1);
        match event.keystroke.key.as_str() {
            "up" => self.menu_highlight = (index + count - 1) % count,
            "down" => self.menu_highlight = (index + 1) % count,
            "enter" if !event.is_held => {
                if let Some((name, _)) = choices.get(index) {
                    self.menu = None;
                    window.focus(&self.input.focus_handle(cx), cx);
                    self.run_project_action(id, name, window, cx);
                } else {
                    self.edit_project_commands(id, index > choices.len(), window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn project_run_menu(
        &self,
        id: u64,
        scope: &Scope,
        primary: Option<&Action>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let theme = self.theme;
        let count = self.project_command_choices(id).len();
        let row = |index| {
            div()
                .id(("project-action", index))
                .flex()
                .items_center()
                .gap_2()
                .h(px(30.))
                .flex_shrink_0()
                .px_2()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .when(index == self.menu_highlight, |d| d.bg(theme.selected))
                .hover(|d| d.bg(theme.hover))
        };
        let mini = |key| {
            div()
                .id(key)
                .flex()
                .items_center()
                .justify_center()
                .size(px(22.))
                .flex_shrink_0()
                .rounded_md()
                .cursor_pointer()
                .text_color(theme.muted)
                .hover(|d| d.bg(theme.selected).text_color(theme.text))
        };
        let mut menu = self
            .menu_surface("project-actions")
            .w(px(288.))
            .max_h(px(386.))
            .overflow_y_scroll()
            .track_focus(&self.menu_focus)
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.project_run_menu_key(id, event, window, cx)
            }));
        if let Some(Err(error)) = self.actions_shown(id) {
            menu = menu.child(
                div()
                    .px_2()
                    .py_1()
                    .text_xs()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }
        let actions = self
            .actions_shown(id)
            .and_then(|actions| actions.as_ref().ok());
        for (index, (name, shortcut)) in self.project_command_choices(id).into_iter().enumerate() {
            let key = Key {
                scope: scope.clone(),
                name: name.clone(),
            };
            let session = self.project_actions.sessions.get(&key);
            let action = actions
                .and_then(|actions| actions.iter().find(|action| action.command.name == name));
            let icon = action
                .map(|action| action.command.icon)
                .or_else(|| session.map(|session| session.action.command.icon))
                .unwrap_or_default();
            let configured = action.is_some();
            let preferred = primary.is_some_and(|action| action.command.name == name);
            let title = name.clone();
            let edit = name.clone();
            let output = name.clone();
            let star = name.clone();
            menu = menu.child(
                row(index)
                    .child(assets::icon(command_icon(icon), 14.).text_color(theme.muted))
                    .child(div().flex_1().min_w_0().truncate().child(title))
                    .when_some(shortcut, |d, shortcut| {
                        d.child(div().text_xs().text_color(theme.muted).child(shortcut))
                    })
                    .when(session.is_some(), |d| {
                        d.child(
                            mini("action-output")
                                .child(assets::icon(assets::Icon::SquareTerminal, 13.))
                                .tooltip(crate::tooltip::tip("View output", theme))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.menu = None;
                                    window.focus(&this.input.focus_handle(cx), cx);
                                    this.open_project_command(id, &output, false, window, cx);
                                })),
                        )
                    })
                    .when_some(action, |d, action| {
                        let app_default = action.source == Source::App;
                        let project = scope.project.clone();
                        d.child(
                            mini("action-primary")
                                .child(assets::icon(assets::Icon::Star, 13.))
                                .when(preferred, |d| d.text_color(theme.accent))
                                .tooltip(crate::tooltip::tip("Make primary action", theme))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.store
                                        .project_commands
                                        .entry(project.clone())
                                        .or_default()
                                        .primary = Some(star.clone());
                                    this.save();
                                    cx.notify();
                                })),
                        )
                        .child(
                            mini("action-edit")
                                .child(assets::icon(assets::Icon::Settings, 13.))
                                .tooltip(crate::tooltip::tip("Edit action", theme))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_project_action_editor(
                                        id,
                                        Some(&edit),
                                        app_default,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu = None;
                        window.focus(&this.input.focus_handle(cx), cx);
                        this.open_project_command(id, &name, configured, window, cx);
                    })),
            );
        }

        let project = scope.project.clone();
        let has_trust = self
            .store
            .project_commands
            .get(&project)
            .is_some_and(|local| !local.approved.is_empty());
        menu.child(div().mx_1().my_1().h(px(1.)).bg(theme.border))
            .child(
                row(count)
                    .child(assets::icon(assets::Icon::Plus, 14.))
                    .child("Add action…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_project_commands(id, false, window, cx)
                    })),
            )
            .child(
                row(count + 1)
                    .child(assets::icon(assets::Icon::Settings, 14.))
                    .child("Add app default…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.edit_project_commands(id, true, window, cx)
                    })),
            )
            .when(has_trust, |menu| {
                menu.child(
                    row(count + 2)
                        .child(assets::icon(assets::Icon::Shield, 14.))
                        .child("Revoke project trust")
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(local) = this.store.project_commands.get_mut(&project) {
                                local.approved.clear();
                            }
                            this.menu = None;
                            window.focus(&this.input.focus_handle(cx), cx);
                            this.save();
                            cx.notify();
                        })),
                )
            })
    }

    pub(in crate::workspace) fn project_command_visible(&self, id: u64) -> bool {
        self.visible_project_command(id).is_some()
    }

    fn visible_project_command(&self, id: u64) -> Option<(&Key, &Session)> {
        let key = self.project_actions.visible.get(&id)?;
        (self.command_scope(id).as_ref() == Some(&key.scope))
            .then(|| {
                self.project_actions
                    .sessions
                    .get(key)
                    .map(|session| (key, session))
            })
            .flatten()
    }

    pub(crate) fn close_focused_project_command(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(id) = self.selected else {
            return false;
        };
        if !self.project_command_has_focus(id, window, cx) {
            return false;
        }
        self.hide_project_command(id, window, cx);
        true
    }

    pub(in crate::workspace) fn project_command_has_focus(
        &self,
        id: u64,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        self.visible_project_command(id)
            .is_some_and(|(_, session)| session.terminal.read(cx).focus.is_focused(window))
    }

    pub(in crate::workspace) fn hide_project_command(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_actions.visible.remove(&id);
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(in crate::workspace) fn project_command_drawer(
        &self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (key, session) = self.visible_project_command(id)?;
        let key = key.clone();
        let name = key.name.clone();
        let theme = self.theme;
        let exit = session.terminal.read(cx).command_exit();
        let (label, color) = match exit {
            Some(exit) => (
                exit.label(),
                if exit.success() { theme.ok } else { theme.warn },
            ),
            None if session.stopping => ("Stopping…".into(), theme.warn),
            None => ("Running".into(), theme.accent),
        };
        let height = (f32::from(window.viewport_size().height) * 0.42).clamp(155., 300.);
        let header = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(33.))
            .border_b_1()
            .border_color(theme.border)
            .child(
                assets::icon(command_icon(session.action.command.icon), 15.)
                    .text_color(theme.muted),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .truncate()
                    .child(name.clone()),
            )
            .child(
                div()
                    .id("project-command-checkout")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(theme.muted)
                    .font_family(MONO)
                    .tooltip(crate::tooltip::tip(
                        key.scope.dir.display().to_string(),
                        theme,
                    ))
                    .child(
                        key.scope
                            .dir
                            .file_name()
                            .unwrap_or(key.scope.dir.as_os_str())
                            .to_string_lossy()
                            .into_owned(),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(color)
                    .child(label),
            )
            .when(exit.is_some(), |d| {
                d.child(
                    self.toggle_button(
                        "retry-project-command",
                        assets::Icon::RotateCcw,
                        false,
                        "Retry command",
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_project_command(id, &name, true, window, cx)
                    })),
                )
            })
            .when(exit.is_none() && !session.stopping, |d| {
                d.child(
                    self.toggle_button(
                        "stop-project-command",
                        assets::Icon::Square,
                        false,
                        "Stop command",
                    )
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.stop_project_command(&key, cx)),
                    ),
                )
            })
            .child(
                self.toggle_button(
                    "hide-project-command",
                    assets::Icon::X,
                    false,
                    "Hide command output",
                )
                .on_click(
                    cx.listener(move |this, _, window, cx| {
                        this.hide_project_command(id, window, cx)
                    }),
                ),
            );
        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .h(px(height))
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.window)
                .child(header)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .child(session.terminal.clone()),
                )
                .into_any_element(),
        )
    }

    pub(crate) fn edit_project_commands(
        &mut self,
        id: u64,
        app_defaults: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_project_action_editor(id, None, app_defaults, window, cx);
    }

    fn open_project_action_editor(
        &mut self,
        id: u64,
        name: Option<&str>,
        app_defaults: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.command_scope(id) else {
            return;
        };
        let action = if let Some(name) = name {
            let Ok(actions) = self.resolved_actions(&scope) else {
                return;
            };
            let Some(action) = actions
                .into_iter()
                .find(|action| action.command.name == name)
            else {
                return;
            };
            action.command
        } else {
            ProjectCommand {
                name: String::new(),
                command: String::new(),
                icon: CommandIcon::Play,
                setup: None,
                run_on_settle: false,
                stop_on_settle: false,
                preview_url: None,
                shortcut: None,
            }
        };
        let mut field = |placeholder, value: &str| {
            let input = cx.new(|cx| {
                let mut input = TextInput::new(placeholder, window, cx);
                input.set_text(value, cx);
                input
            });
            cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
                InputEvent::Changed => this.project_action_changed(cx),
                InputEvent::Submit | InputEvent::SubmitAlternate => {
                    this.save_project_action(window, cx)
                }
                _ => {}
            })
            .detach();
            input
        };
        let name = field("e.g. Dev server", &action.name);
        let command = field("e.g. npm run dev", &action.command);
        let preview_url = field(
            "http://localhost:5173",
            action.preview_url.as_deref().unwrap_or(""),
        );
        self.menu = None;
        window.focus(&name.focus_handle(cx), cx);
        self.project_actions.editor = Some(Editor {
            project: scope.project,
            app_defaults,
            original: (!action.name.is_empty()).then(|| action.name.clone()),
            action,
            advanced: false,
            name,
            command,
            preview_url,
            error: None,
        });
        cx.notify();
    }

    pub(in crate::workspace) fn cycle_project_action_field(
        &self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(editor) = self.project_actions.editor.as_ref() else {
            return false;
        };
        let fields = [&editor.name, &editor.command, &editor.preview_url];
        let count = if editor.advanced { 3 } else { 2 };
        let focused = fields[..count]
            .iter()
            .position(|field| field.focus_handle(cx).is_focused(window));
        let next = match focused {
            Some(index) if backwards => (index + count - 1) % count,
            Some(index) => (index + 1) % count,
            None if backwards => count - 1,
            None => 0,
        };
        window.focus(&fields[next].focus_handle(cx), cx);
        true
    }

    fn project_action_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(editor) = self.project_actions.editor.as_mut() {
            editor.error = None;
            cx.notify();
        }
    }

    pub(in crate::workspace) fn close_project_command_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.project_actions.editor = None;
        self.project_actions.review = None;
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    fn editor_config(&self, editor: &Editor) -> Option<&CommandConfig> {
        if editor.app_defaults {
            Some(&self.store.settings.project_commands)
        } else {
            self.store
                .project_commands
                .get(&editor.project)
                .map(|local| &local.config)
        }
    }

    fn save_project_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.project_actions.editor.as_ref() else {
            return;
        };
        let mut action = editor.action.clone();
        action.name = editor.name.read(cx).text().trim().to_owned();
        action.command = editor.command.read(cx).text().to_owned();
        let preview_url = editor.preview_url.read(cx).text().trim();
        action.preview_url = (!preview_url.is_empty()).then(|| preview_url.to_owned());

        let mut config = self.editor_config(editor).cloned().unwrap_or_default();
        let previous = config
            .commands
            .iter()
            .position(|action| Some(&action.name) == editor.original.as_ref());
        if let Some(index) = previous {
            config.commands[index] = action.clone();
        } else {
            config.commands.push(action.clone());
        }
        let validation = config.validate().and_then(|()| {
            if serde_json::to_vec(&config)
                .expect("serializable command config")
                .len() as u64
                > CONFIG_LIMIT
            {
                Err("Configuration exceeds 128 KiB.".into())
            } else {
                Ok(())
            }
        });
        if let Err(error) = validation {
            if let Some(editor) = self.project_actions.editor.as_mut() {
                editor.error = Some(error);
            }
            cx.notify();
            return;
        }

        if editor.app_defaults {
            self.store.settings.project_commands = config;
        } else {
            let local = self
                .store
                .project_commands
                .entry(editor.project.clone())
                .or_default();
            if editor.original.is_some() && local.primary == editor.original {
                local.primary = Some(action.name);
            }
            local.config = config;
        }
        self.save();
        self.reload_project_commands();
        self.close_project_command_modal(window, cx);
    }

    fn delete_project_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.project_actions.editor.as_ref() else {
            return;
        };
        let Some(name) = editor.original.as_ref() else {
            return;
        };
        if editor.app_defaults {
            self.store
                .settings
                .project_commands
                .commands
                .retain(|action| &action.name != name);
        } else if let Some(local) = self.store.project_commands.get_mut(&editor.project) {
            local.config.commands.retain(|action| &action.name != name);
            local.approved.remove(name);
            if local.primary.as_ref() == Some(name) {
                local.primary = None;
            }
        }
        self.save();
        self.reload_project_commands();
        self.close_project_command_modal(window, cx);
    }

    pub(crate) fn project_command_modal_open(&self) -> bool {
        self.project_actions.editor.is_some() || self.project_actions.review.is_some()
    }

    pub(in crate::workspace) fn project_command_review(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let review = self.project_actions.review.as_ref()?;
        let theme = self.theme;
        let command = review
            .action
            .command
            .command
            .chars()
            .fold(String::new(), |mut text, c| {
                if c != '\n'
                    && c != '\t'
                    && (c.is_control()
                        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                {
                    text.extend(c.escape_unicode());
                } else {
                    text.push(c);
                }
                text
            });
        let button = |id, label| {
            div()
                .id(id)
                .px_3()
                .py_1()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .hover(|d| d.bg(theme.hover))
                .child(label)
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.30))
                .flex()
                .justify_center()
                .items_center()
                .p_4()
                .child(
                    div()
                        .id("review-project-command")
                        .track_focus(&review.focus)
                        .flex()
                        .flex_col()
                        .gap_3()
                        .w_full()
                        .max_w(px(560.))
                        .p_4()
                        .rounded_lg()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.card)
                        .shadow_lg()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Trust this project command?"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(div().text_sm().child(format!(
                                    "{} · {}",
                                    review.action.command.name,
                                    review.action.source.label()
                                )))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted)
                                        .font_family(MONO)
                                        .child(review.scope.dir.display().to_string()),
                                ),
                        )
                        .child(
                            div()
                                .id("project-command-review-text")
                                .p_2()
                                .max_h(px(180.))
                                .overflow_y_scroll()
                                .border_1()
                                .border_color(theme.border)
                                .rounded_md()
                                .bg(theme.window)
                                .font_family(MONO)
                                .text_sm()
                                .child(command),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted)
                                .child(trust_description(&review.action.command)),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(button("project-command-trust-cancel", "Cancel").on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_project_command_modal(window, cx)
                                    }),
                                ))
                                .child(
                                    button("project-command-trust-accept", "Trust and run")
                                        .bg(theme.selected)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.trust_project_command(window, cx)
                                        })),
                                ),
                        ),
                ),
        )
    }

    pub(in crate::workspace) fn project_command_editor(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let editor = self.project_actions.editor.as_ref()?;
        let theme = self.theme;
        let removable = self.editor_config(editor).is_some_and(|config| {
            config
                .commands
                .iter()
                .any(|action| Some(&action.name) == editor.original.as_ref())
        });
        let title = match (editor.original.is_some(), editor.app_defaults) {
            (false, false) => "Add project action",
            (true, false) => "Edit project action",
            (false, true) => "Add app default",
            (true, true) => "Edit app default",
        };
        let field = |label, input: Entity<TextInput>, mono| {
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(label))
                .child(
                    div()
                        .px_2()
                        .py_1p5()
                        .border_1()
                        .border_color(theme.border)
                        .rounded_md()
                        .bg(theme.window)
                        .text_sm()
                        .when(mono, |d| d.font_family(MONO))
                        .child(input),
                )
        };
        let button = |id, label| {
            div()
                .id(id)
                .px_3()
                .py_1p5()
                .rounded_md()
                .text_sm()
                .cursor_pointer()
                .hover(|d| d.bg(theme.hover))
                .child(label)
        };
        let mut dialog = div()
            .id("project-action-editor")
            .flex()
            .flex_col()
            .gap_3()
            .w_full()
            .max_w(px(460.))
            .max_h_full()
            .overflow_y_scroll()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .bg(theme.card)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        self.toggle_button(
                            "close-project-action-editor",
                            assets::Icon::X,
                            false,
                            "Close",
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_project_command_modal(window, cx)
                        })),
                    ),
            )
            .child(field("Name", editor.name.clone(), false))
            .child(field("Command", editor.command.clone(), true))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .mr_2()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child("Icon"),
                    )
                    .children(
                        [
                            (CommandIcon::Play, "Run"),
                            (CommandIcon::Test, "Test"),
                            (CommandIcon::Lint, "Lint"),
                            (CommandIcon::Configure, "Configure"),
                            (CommandIcon::Build, "Build"),
                            (CommandIcon::Debug, "Debug"),
                        ]
                        .map(|(icon, label)| {
                            self.toggle_button(
                                label,
                                command_icon(icon),
                                icon == editor.action.icon,
                                label,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(editor) = this.project_actions.editor.as_mut() {
                                        editor.action.icon = icon;
                                    }
                                    this.project_action_changed(cx);
                                },
                            ))
                        }),
                    ),
            )
            .child(
                div()
                    .id("project-action-advanced")
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .text_sm()
                    .text_color(theme.muted)
                    .cursor_pointer()
                    .hover(|d| d.text_color(theme.text))
                    .child(assets::icon(
                        if editor.advanced {
                            assets::Icon::ChevronDown
                        } else {
                            assets::Icon::ChevronRight
                        },
                        13.,
                    ))
                    .child("Advanced options")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(editor) = this.project_actions.editor.as_mut() {
                            editor.advanced = !editor.advanced;
                            cx.notify();
                        }
                    })),
            );

        if editor.advanced {
            let chip = |id, label, active| {
                button(id, label)
                    .border_1()
                    .border_color(theme.border)
                    .when(active, |d| d.bg(theme.selected))
            };
            let row = |label| {
                div().flex().flex_wrap().items_center().gap_1().child(
                    div()
                        .w(px(90.))
                        .text_sm()
                        .text_color(theme.muted)
                        .child(label),
                )
            };
            dialog = dialog
                .child(
                    row("Setup").children(
                        [
                            (None, "Off"),
                            (Some(Setup::Wait), "Wait"),
                            (Some(Setup::Background), "Background"),
                        ]
                        .map(|(setup, label)| {
                            chip(label, label, editor.action.setup == setup).on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(editor) = this.project_actions.editor.as_mut() {
                                        editor.action.setup = setup;
                                    }
                                    this.project_action_changed(cx);
                                },
                            ))
                        }),
                    ),
                )
                .child(
                    row("On settle").children(
                        [
                            ("No action", false, false),
                            ("Run", true, false),
                            ("Stop", false, true),
                        ]
                        .map(|(label, run, stop)| {
                            chip(
                                label,
                                label,
                                editor.action.run_on_settle == run
                                    && editor.action.stop_on_settle == stop,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(editor) = this.project_actions.editor.as_mut() {
                                        editor.action.run_on_settle = run;
                                        editor.action.stop_on_settle = stop;
                                    }
                                    this.project_action_changed(cx);
                                },
                            ))
                        }),
                    ),
                )
                .child(
                    row("Shortcut").children(
                        [
                            (None, "None"),
                            (Some(1), "1"),
                            (Some(2), "2"),
                            (Some(3), "3"),
                        ]
                        .map(|(slot, label)| {
                            chip(label, label, editor.action.shortcut == slot).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(editor) = this.project_actions.editor.as_mut() {
                                        editor.action.shortcut = slot;
                                    }
                                    this.project_action_changed(cx);
                                }),
                            )
                        }),
                    ),
                )
                .child(field("Preview URL", editor.preview_url.clone(), true));
        }

        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .when(removable, |d| {
                d.child(
                    button("remove-project-action", "Delete")
                        .text_color(theme.danger)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.delete_project_action(window, cx)
                        })),
                )
            })
            .child(div().flex_1())
            .child(button("cancel-project-action", "Cancel").on_click(
                cx.listener(|this, _, window, cx| this.close_project_command_modal(window, cx)),
            ))
            .child(
                button(
                    "save-project-action",
                    if editor.original.is_some() {
                        "Save changes"
                    } else {
                        "Add action"
                    },
                )
                .bg(theme.selected)
                .font_weight(FontWeight::MEDIUM)
                .on_click(cx.listener(|this, _, window, cx| this.save_project_action(window, cx))),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(gpui::black().opacity(0.30))
                .flex()
                .justify_center()
                .items_center()
                .p_4()
                .child(
                    dialog
                        .when_some(editor.error.clone(), |d, error| {
                            d.child(div().text_xs().text_color(theme.danger).child(error))
                        })
                        .child(footer),
                ),
        )
    }

    pub(in crate::workspace) fn update_project_command_terminals(&self, cx: &mut Context<Self>) {
        for session in self.project_actions.sessions.values() {
            session
                .terminal
                .update(cx, |terminal, cx| terminal.set_theme(self.theme, cx));
        }
    }
}

fn command_icon(icon: CommandIcon) -> assets::Icon {
    use assets::Icon;
    match icon {
        CommandIcon::Play => Icon::Play,
        CommandIcon::Test => Icon::FlaskConical,
        CommandIcon::Lint => Icon::ListChecks,
        CommandIcon::Configure => Icon::Settings,
        CommandIcon::Build => Icon::Hammer,
        CommandIcon::Debug => Icon::Bug,
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::size;

    #[gpui::test]
    fn editing_an_action_uses_project_settings_and_keeps_the_primary_action(
        cx: &mut gpui::TestAppContext,
    ) {
        let project = tempfile::tempdir().unwrap();
        let mut store = Store::default();
        let index = store.add_project(project.path());
        let id = store.add_thread(index, Agent::Codex, 0).unwrap();
        store.workspace.selected = Some(id);
        cx.update(crate::commands::bind_keys);
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            Workspace::preview(store, window, cx)
        });
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.edit_project_commands(id, false, window, cx);
                let editor = workspace.project_actions.editor.as_ref().unwrap();
                editor
                    .name
                    .update(cx, |input, cx| input.set_text("Tests", cx));
                editor
                    .command
                    .update(cx, |input, cx| input.set_text("cargo test", cx));
                workspace.save_project_action(window, cx);
                assert!(!workspace.project_command_modal_open());
                assert_eq!(
                    workspace.project_command_choices(id),
                    vec![("Tests".into(), None)]
                );

                workspace
                    .store
                    .project_commands
                    .get_mut(project.path())
                    .unwrap()
                    .primary = Some("Tests".into());
                workspace.open_project_action_editor(id, Some("Tests"), false, window, cx);
                let editor = workspace.project_actions.editor.as_ref().unwrap();
                editor
                    .name
                    .update(cx, |input, cx| input.set_text("Unit tests", cx));
                workspace.save_project_action(window, cx);

                let local = &workspace.store.project_commands[project.path()];
                assert_eq!(local.primary.as_deref(), Some("Unit tests"));
                assert_eq!(local.config.commands[0].command, "cargo test");
                assert!(
                    local.approved.is_empty(),
                    "Saving an action must not approve it"
                );
            })
            .unwrap();
        assert_eq!(project.path().read_dir().unwrap().count(), 0);
    }
}
