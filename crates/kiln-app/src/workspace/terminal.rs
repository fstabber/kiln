use super::*;
use crate::terminal::Terminal;
use assets::Icon;
use gpui::{CursorStyle, MouseMoveEvent};

const DEFAULT_HEIGHT: f32 = 280.;
const MIN_HEIGHT: f32 = 180.;
const MAX_SPLIT: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Across,
    Down,
}

#[derive(Clone, Copy)]
enum Add {
    Tab,
    Split(Layout),
}

struct Shell {
    number: usize,
    view: Entity<Terminal>,
}

struct Group {
    shells: Vec<Shell>,
    layout: Layout,
    active: usize,
}

pub(super) struct Drawer {
    dir: PathBuf,
    groups: Vec<Group>,
    active: usize,
    next_number: usize,
    visible: bool,
    height: f32,
    error: Option<String>,
}

impl Drawer {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            groups: Vec::new(),
            active: 0,
            next_number: 1,
            visible: true,
            height: DEFAULT_HEIGHT,
            error: None,
        }
    }

    fn add(&mut self, view: Entity<Terminal>, where_to: Add) {
        let shell = Shell {
            number: self.next_number,
            view,
        };
        self.next_number += 1;
        if let Add::Split(layout) = where_to {
            if let Some(group) = self.groups.get_mut(self.active) {
                group.layout = layout;
                group.shells.push(shell);
                group.active = group.shells.len() - 1;
                return;
            }
        }
        self.groups.push(Group {
            shells: vec![shell],
            active: 0,
            layout: Layout::Across,
        });
        self.active = self.groups.len() - 1;
    }

    fn height(&self, window: &Window) -> f32 {
        self.height.clamp(
            MIN_HEIGHT,
            (f32::from(window.viewport_size().height) * 0.62).max(MIN_HEIGHT),
        )
    }

    fn can_split(&self) -> bool {
        self.groups
            .get(self.active)
            .is_some_and(|group| group.shells.len() < MAX_SPLIT)
    }

    fn current(&self) -> Option<&Shell> {
        let group = self.groups.get(self.active)?;
        group.shells.get(group.active)
    }
}

pub(super) struct Resize {
    id: u64,
    y: f32,
    height: f32,
}

impl Workspace {
    pub(super) fn terminal_button(
        &self,
        id: u64,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        self.checkout_dir(id)?;
        Some(
            self.toggle_button(
                "toggle-terminal",
                Icon::SquareTerminal,
                self.project_command_visible(id) || self.terminals.get(&id).is_some_and(|drawer| drawer.visible),
                if cfg!(target_os = "macos") {
                    "Toggle terminal  ⌘J"
                } else {
                    "Toggle terminal  Ctrl+J"
                },
            )
            .on_click(cx.listener(move |this, _, window, cx| this.toggle_terminal(id, window, cx)))
            .into_any_element(),
        )
    }

    pub(crate) fn focused_terminal(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> Option<(u64, usize, usize)> {
        let host = self.host()?;
        let side = self
            .panel_shown(host, window)
            .then(|| self.visible_side_chat(host))
            .flatten();
        [Some(host), side].into_iter().flatten().find_map(|id| {
            let drawer = self.terminals.get(&id).filter(|drawer| drawer.visible)?;
            let group = drawer.groups.get(drawer.active)?;
            group
                .shells
                .iter()
                .position(|shell| shell.view.read(cx).focus.is_focused(window))
                .map(|index| (id, drawer.active, index))
        })
    }

    pub(crate) fn close_terminals(&mut self, cx: &mut Context<Self>) {
        self.close_project_commands(cx);
        for (_, drawer) in self.terminals.drain() {
            for shell in drawer.groups.into_iter().flat_map(|group| group.shells) {
                shell.view.update(cx, |terminal, _| terminal.close());
            }
        }
    }

    /// A checkout change retires its shells. If a thread or pane disappears
    /// while a shell had focus, return keyboard input to the visible composer.
    pub(super) fn sync_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminals.is_empty() {
            return;
        }
        let visible_focus = self.focused_terminal(window, cx).map(|(id, _, _)| id);
        let hidden_focus = visible_focus.is_none()
            && self
                .terminals
                .values()
                .flat_map(|drawer| &drawer.groups)
                .flat_map(|group| &group.shells)
                .any(|shell| shell.view.read(cx).focus.is_focused(window));
        self.terminals.retain(|&id, drawer| {
            let Some(thread) = self.store.thread(id) else {
                return false;
            };
            self.store
                .project_of(id)
                .is_some_and(|project| thread.checkout.dir(&project.dir) == drawer.dir)
        });
        if hidden_focus || visible_focus.is_some_and(|id| !self.terminals.contains_key(&id)) {
            window.focus(&self.input.focus_handle(cx), cx);
        }
    }

    pub(crate) fn terminal_shortcut(
        &mut self,
        vertical: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((id, _, _)) = self.focused_terminal(window, cx) {
            let where_to = match vertical {
                Some(true) => Add::Split(Layout::Down),
                Some(false) => Add::Split(Layout::Across),
                None => Add::Tab,
            };
            self.add_terminal(id, where_to, window, cx);
        }
    }

    pub(crate) fn close_focused_terminal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((id, group, shell)) = self.focused_terminal(window, cx) else {
            return false;
        };
        self.close_terminal(id, group, shell, window, cx);
        true
    }

    pub(crate) fn cycle_terminal(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((id, group, shell)) = self.focused_terminal(window, cx) else {
            return;
        };
        let drawer = &self.terminals[&id];
        let flat: Vec<_> = drawer
            .groups
            .iter()
            .enumerate()
            .flat_map(|(group, data)| (0..data.shells.len()).map(move |shell| (group, shell)))
            .collect();
        let current = flat
            .iter()
            .position(|&at| at == (group, shell))
            .unwrap_or(0);
        let next = if backwards {
            (current + flat.len() - 1) % flat.len()
        } else {
            (current + 1) % flat.len()
        };
        let (group, shell) = flat[next];
        self.focus_terminal(id, group, shell, window, cx);
    }

    pub(crate) fn toggle_terminal(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_command_visible(id) {
            self.hide_project_command(id, window, cx);
            return;
        }
        if let Some(drawer) = self.terminals.get_mut(&id) {
            drawer.visible = !drawer.visible;
            if drawer.visible {
                if let Some(shell) = drawer.current() {
                    window.focus(&shell.view.read(cx).focus.clone(), cx);
                }
            } else {
                window.focus(&self.input.focus_handle(cx), cx);
            }
            cx.notify();
        } else {
            self.add_terminal(id, Add::Tab, window, cx);
        }
    }

    fn add_terminal(
        &mut self,
        id: u64,
        where_to: Add,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dir) = self.checkout_dir(id) else {
            return;
        };
        let drawer = self
            .terminals
            .entry(id)
            .or_insert_with(|| Drawer::new(dir.clone()));
        if drawer.dir != dir {
            *drawer = Drawer::new(dir.clone());
        }
        drawer.visible = true;
        if matches!(where_to, Add::Split(_)) && !drawer.can_split() {
            return;
        }
        match Terminal::open(&dir, self.theme, cx) {
            Ok(view) => {
                let focus = view.read(cx).focus.clone();
                drawer.add(view, where_to);
                drawer.error = None;
                window.focus(&focus, cx);
            }
            Err(error) => {
                drawer.error = Some(format!(
                    "Couldn't open a shell in {}. {error}",
                    dir.display()
                ))
            }
        }
        cx.notify();
    }

    fn close_terminal(
        &mut self,
        id: u64,
        group: usize,
        shell: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(drawer) = self.terminals.get_mut(&id) else {
            return;
        };
        let Some(data) = drawer.groups.get_mut(group) else {
            return;
        };
        if shell >= data.shells.len() {
            return;
        }
        data.shells
            .remove(shell)
            .view
            .update(cx, |terminal, _| terminal.close());
        if data.shells.is_empty() {
            drawer.groups.remove(group);
            if drawer.active > group {
                drawer.active -= 1;
            }
        } else if data.active > shell {
            data.active -= 1;
        } else {
            data.active = data.active.min(data.shells.len() - 1);
        }
        if drawer.groups.is_empty() {
            self.terminals.remove(&id);
            window.focus(&self.input.focus_handle(cx), cx);
        } else {
            drawer.active = drawer.active.min(drawer.groups.len() - 1);
            if let Some(shell) = drawer.current() {
                window.focus(&shell.view.read(cx).focus.clone(), cx);
            }
        }
        cx.notify();
    }

    fn focus_terminal(
        &mut self,
        id: u64,
        group: usize,
        shell: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected != Some(id) {
            self.select(Some(id), cx);
        }
        let Some(drawer) = self.terminals.get_mut(&id) else {
            return;
        };
        let Some(data) = drawer.groups.get_mut(group) else {
            return;
        };
        let Some(view) = data.shells.get(shell) else {
            return;
        };
        drawer.active = group;
        data.active = shell;
        window.focus(&view.view.read(cx).focus.clone(), cx);
        cx.notify();
    }

    pub(super) fn terminal_resizing(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        if self.terminal_resize.is_none() {
            return root;
        }
        root.cursor(CursorStyle::ResizeUpDown)
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                let Some(resize) = &this.terminal_resize else {
                    return;
                };
                if let Some(drawer) = this.terminals.get_mut(&resize.id) {
                    drawer.height = (resize.height + resize.y - f32::from(event.position.y)).clamp(
                        MIN_HEIGHT,
                        (f32::from(window.viewport_size().height) * 0.62).max(MIN_HEIGHT),
                    );
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.terminal_resize = None;
                    cx.notify();
                }),
            )
    }

    pub(super) fn terminal_drawer(
        &self,
        id: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let drawer = self.terminals.get(&id).filter(|drawer| drawer.visible)?;
        let theme = self.theme;
        let can_split = drawer.can_split();
        let button = |key, icon, label| self.toggle_button(key, icon, false, label);
        let close = drawer
            .groups
            .get(drawer.active)
            .map(|group| (drawer.active, group.active));
        let header = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .h(px(33.))
            .gap_1()
            .px_2()
            .bg(theme.window)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_color(theme.muted)
                    .child(assets::icon(Icon::SquareTerminal, 15.)),
            )
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Terminal"),
            )
            .child(
                div()
                    .id("terminal-checkout")
                    .tooltip(crate::tooltip::tip(drawer.dir.display().to_string(), theme))
                    .ml_1()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_family(crate::theme::MONO)
                    .text_color(theme.muted)
                    .child(
                        drawer
                            .dir
                            .file_name()
                            .unwrap_or(drawer.dir.as_os_str())
                            .to_string_lossy()
                            .into_owned(),
                    ),
            )
            .when(drawer.current().is_some(), |d| {
                d.child(
                    button(
                        "split-terminal-across",
                        Icon::SquareSplitHorizontal,
                        if can_split {
                            "Split terminal side by side"
                        } else {
                            "Up to four terminals per split"
                        },
                    )
                    .when(!can_split, |d| d.opacity(0.35).cursor(CursorStyle::Arrow))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_terminal(id, Add::Split(Layout::Across), window, cx)
                    })),
                )
                .child(
                    button(
                        "split-terminal-down",
                        Icon::SquareSplitVertical,
                        if can_split {
                            "Split terminal top and bottom"
                        } else {
                            "Up to four terminals per split"
                        },
                    )
                    .when(!can_split, |d| d.opacity(0.35).cursor(CursorStyle::Arrow))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_terminal(id, Add::Split(Layout::Down), window, cx)
                    })),
                )
            })
            .child(button("new-terminal", Icon::Plus, "New terminal").on_click(
                cx.listener(move |this, _, window, cx| this.add_terminal(id, Add::Tab, window, cx)),
            ))
            .when_some(close, |d, (group, shell)| {
                d.child(
                    button("close-terminal", Icon::Trash2, "Close terminal").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.close_terminal(id, group, shell, window, cx)
                        },
                    )),
                )
            })
            .child(
                button("hide-terminal", Icon::ChevronDown, "Hide terminal drawer").on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_terminal(id, window, cx)),
                ),
            );
        let mut contents = div().flex().flex_1().min_h_0().overflow_hidden();
        if let Some(group) = drawer.groups.get(drawer.active) {
            let group_index = drawer.active;
            let mut panes = div()
                .flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .when(group.layout == Layout::Down, |d| d.flex_col());
            for (index, shell) in group.shells.iter().enumerate() {
                shell
                    .view
                    .update(cx, |terminal, cx| terminal.set_theme(theme, cx));
                let pane = div()
                    .id(("terminal-pane", shell.number))
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(index > 0, |d| {
                        d.border_color(theme.border)
                            .when(group.layout == Layout::Across, |d| d.border_l_1())
                            .when(group.layout == Layout::Down, |d| d.border_t_1())
                    })
                    .on_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.focus_terminal(id, group_index, index, window, cx);
                    }))
                    .child(shell.view.clone());
                panes = panes.child(pane);
            }
            contents = contents.child(panes);
        }
        let multiple = drawer.groups.len() > 1
            || drawer
                .groups
                .first()
                .is_some_and(|group| group.shells.len() > 1);
        if multiple {
            let mut list = div()
                .id(("terminal-sessions", id))
                .flex()
                .flex_col()
                .gap_0p5()
                .p_1()
                .w(px(130.))
                .flex_shrink_0()
                .overflow_y_scroll()
                .bg(theme.window)
                .border_l_1()
                .border_color(theme.border);
            for (group_index, group) in drawer.groups.iter().enumerate() {
                for (index, shell) in group.shells.iter().enumerate() {
                    let active = group_index == drawer.active && index == group.active;
                    list = list.child(
                        div()
                            .id(("terminal-session", shell.number))
                            .flex()
                            .items_center()
                            .gap_1()
                            .pl_1()
                            .h(px(24.))
                            .flex_shrink_0()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(if active { theme.text } else { theme.muted })
                            .when(active, |d| d.bg(theme.selected))
                            .hover(|h| h.bg(theme.hover))
                            .child(assets::icon(Icon::SquareTerminal, 13.))
                            .child(div().flex_1().child(format!("Terminal {}", shell.number)))
                            .child(
                                button("close-session", Icon::X, "Close shell")
                                    .size(px(22.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close_terminal(id, group_index, index, window, cx);
                                    })),
                            )
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_terminal(id, group_index, index, window, cx);
                            })),
                    );
                }
            }
            contents = contents.child(list);
        }
        let height = drawer.height(window);
        Some(
            div()
                .id(("terminal-drawer", id))
                .relative()
                .flex()
                .flex_col()
                .h(px(height))
                .flex_shrink_0()
                .bg(theme.fill)
                .border_t_1()
                .border_color(theme.border)
                .child(header)
                .children(drawer.error.as_ref().map(|message| {
                    div()
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(message.clone())
                }))
                .child(contents)
                .child(
                    div()
                        .id("terminal-resize")
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(5.))
                        .cursor(CursorStyle::ResizeUpDown)
                        .hover(|d| d.bg(theme.accent.opacity(0.35)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.click_count > 1 {
                                    if let Some(drawer) = this.terminals.get_mut(&id) {
                                        drawer.height = DEFAULT_HEIGHT;
                                    }
                                } else {
                                    this.terminal_resize = Some(Resize {
                                        id,
                                        y: f32::from(event.position.y),
                                        height,
                                    });
                                }
                                cx.notify();
                            }),
                        ),
                )
                .into_any_element(),
        )
    }

    #[cfg(feature = "preview")]
    pub(super) fn preview_terminal(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(dir) = self.checkout_dir(id) else {
            return;
        };
        let mut drawer = Drawer::new(dir);
        let theme = self.theme;
        let first = cx.new(|cx| {
            Terminal::fixture(
                theme,
                "\x1b[32mOutlap\x1b[0m on \x1b[36mfeature/cache\x1b[0m $ cargo test\r\n\
             \x1b[32m    Finished\x1b[0m test profile in 0.36s\r\n\
             \x1b[32m     Running\x1b[0m unittests src/lib.rs\r\n\r\n\
             running 12 tests\r\n\
             test cache::retains_recent_entries ... \x1b[32mok\x1b[0m\r\n\
             test cache::expires_stale_entries ... \x1b[32mok\x1b[0m\r\n\r\n\
             test result: \x1b[32mok\x1b[0m. 12 passed; 0 failed\r\n\r\n\
             \x1b[32mOutlap\x1b[0m on \x1b[36mfeature/cache\x1b[0m $ ",
                cx,
            )
        });
        let second = cx.new(|cx| {
            Terminal::fixture(
                theme,
                "\x1b[32mOutlap\x1b[0m on \x1b[36mfeature/cache\x1b[0m $ git status -s\r\n\
             \x1b[33m M\x1b[0m src/cache.rs\r\n\
             \x1b[33m M\x1b[0m tests/cache.rs\r\n\r\n\
             \x1b[32mOutlap\x1b[0m on \x1b[36mfeature/cache\x1b[0m $ ",
                cx,
            )
        });
        drawer.add(first, Add::Tab);
        drawer.add(second, Add::Split(Layout::Across));
        self.terminals.insert(id, drawer);
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext, size};

    #[gpui::test]
    fn switching_threads_keeps_their_terminal_drawers_and_sessions(cx: &mut TestAppContext) {
        let project = tempfile::tempdir().unwrap();
        let checkout = project.path().join("worktree");
        let mut store = Store::default();
        let project = store.add_project(project.path());
        let first = store.add_thread(project, Agent::Codex, 0).unwrap();
        let second = store.add_thread(project, Agent::Codex, 0).unwrap();
        store
            .thread_mut(second)
            .unwrap()
            .move_to(Checkout::Worktree {
                path: checkout.clone(),
                branch: "feature".into(),
                base: "main".into(),
            });
        store.workspace.selected = Some(first);
        cx.update(crate::commands::bind_keys);
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            Workspace::preview(store, window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let workspace = window.root(&mut cx).unwrap();
        cx.run_until_parked();

        let (one, two) = window
            .update(&mut cx, |workspace, _, cx| {
                workspace.preview_terminal(first, cx);
                workspace.select(Some(second), cx);
                workspace.preview_terminal(second, cx);
                assert_eq!(workspace.terminals[&second].dir, checkout);
                (
                    workspace.terminals[&first].current().unwrap().view.clone(),
                    workspace.terminals[&second].current().unwrap().view.clone(),
                )
            })
            .unwrap();
        assert_ne!(one, two);
        cx.run_until_parked();
        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.select(Some(first), cx);
                assert_eq!(workspace.terminals[&first].current().unwrap().view, one);
                window.focus(&one.read(cx).focus.clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();

        let toggle = if cfg!(target_os = "macos") {
            "cmd-j"
        } else {
            "ctrl-j"
        };
        cx.simulate_keystrokes(toggle);
        workspace.read_with(&cx, |workspace, _| {
            assert!(!workspace.terminals[&first].visible)
        });
        cx.simulate_keystrokes(toggle);
        workspace.read_with(&cx, |workspace, _| {
            assert!(workspace.terminals[&first].visible)
        });
        window
            .update(&mut cx, |workspace, _, cx| {
                workspace.select(Some(second), cx)
            })
            .unwrap();
        cx.run_until_parked();
        window
            .update(&mut cx, |workspace, window, cx| {
                assert!(workspace.input.focus_handle(cx).is_focused(window));
                workspace.select(Some(first), cx);
                window.focus(&one.read(cx).focus.clone(), cx);
            })
            .unwrap();
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-w"
        } else {
            "ctrl-w"
        });
        workspace.read_with(&cx, |workspace, _| {
            assert_eq!(workspace.terminals[&first].groups[0].shells.len(), 1);
            assert_eq!(workspace.terminals[&second].current().unwrap().view, two);
        });
    }
}
