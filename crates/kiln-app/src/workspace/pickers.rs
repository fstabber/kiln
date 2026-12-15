//! The keyboard in the composer's and toolbar's menus: a shortcut opens one
//! with the keyboard in it, arrows move the highlight, Enter picks, Escape
//! closes. The model picker has its own search field and keys.
use super::composer::policy_rows;
use super::{Menu, Workspace};
use gpui::{prelude::*, Context, Focusable, KeyDownEvent, Window};
use kiln_core::checkout::{Checkout, SwitchRequest};
use kiln_core::policy::{Decision, PermissionMode};
use kiln_core::{Effort, Fetch, Status};

/// A row of an open menu that the keyboard can reach.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Pick {
    Effort(Effort),
    Permission(PermissionMode),
    /// A Manual rule, by its row; Enter steps to its next decision.
    Policy(usize),
    /// A standing approval, by its place in the thread's list.
    Revoke(usize),
    ProjectCheckout,
    /// An existing worktree, by its place in the listed choices.
    Worktree(usize),
    NewWorktree { fetch: bool },
    RemoveWorktree,
    /// Opens the branch menu from the checkout menu.
    SwitchBranch,
    /// A local branch, by its place in the listed choices.
    Branch(usize),
}

impl Workspace {
    /// Open `menu` for the shown thread with the keyboard in it, or close it
    /// when it is already open.
    pub(crate) fn open_picker(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        let open = match (self.menu, menu) {
            // The model picker may show another provider than the thread's.
            (Some(Menu::Model { .. }), Menu::Model { .. }) => true,
            (current, _) => current == Some(menu),
        };
        if open {
            return self.close_picker(window, cx);
        }
        let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) else { return };
        if menu == Menu::Effort && thread.agent.efforts(thread.model()).is_empty() {
            return;
        }
        if matches!(menu, Menu::Checkout | Menu::Branch) {
            // The toolbar shows these only for an idle thread in a repository.
            let Some(project) = self.store.project_of(thread.id) else { return };
            let in_repo = self.branches.contains_key(thread.checkout.dir(&project.dir));
            let worktree = matches!(thread.checkout, Checkout::Worktree { .. });
            if thread.status == Status::Running || !(in_repo || menu == Menu::Checkout && worktree) {
                return;
            }
        }
        self.menu = None;
        match menu {
            Menu::Model { .. } => {
                self.toggle_menu(menu, cx);
                return self.model_menu_opened(window, cx);
            }
            Menu::Checkout => self.open_checkout_menu(cx),
            Menu::Branch => self.open_branch_menu(cx),
            _ => self.toggle_menu(menu, cx),
        }
        self.reset_menu_highlight();
        window.focus(&self.menu_focus, cx);
    }

    pub(super) fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    /// The rows of the open menu the keyboard steps through, in the order shown.
    pub(super) fn menu_choices(&self) -> Vec<Pick> {
        let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) else { return vec![] };
        match self.menu {
            Some(Menu::Effort) => thread.agent.efforts(thread.model()).iter().map(|&e| Pick::Effort(e)).collect(),
            Some(Menu::Permissions) => {
                let mut picks: Vec<_> = thread.agent.permission_modes().iter().map(|&m| Pick::Permission(m)).collect();
                if thread.permission_mode == PermissionMode::Manual {
                    picks.extend((0..policy_rows(thread).len()).map(Pick::Policy));
                }
                picks.extend((0..thread.grants.len()).map(Pick::Revoke));
                picks
            }
            Some(Menu::Checkout) => {
                let Some(project) = self.store.project_of(thread.id) else { return vec![] };
                let mut picks = vec![Pick::ProjectCheckout];
                picks.extend(self.checkout_choices.iter().enumerate()
                    .filter(|(_, tree)| tree.path.is_dir() && tree.path != project.dir)
                    .map(|(i, _)| Pick::Worktree(i)));
                if self.branches.contains_key(thread.checkout.dir(&project.dir)) {
                    picks.push(Pick::SwitchBranch);
                }
                match self.store.settings.fetch {
                    Fetch::Ask => picks.extend([Pick::NewWorktree { fetch: false }, Pick::NewWorktree { fetch: true }]),
                    Fetch::Always => picks.push(Pick::NewWorktree { fetch: true }),
                    Fetch::Never => picks.push(Pick::NewWorktree { fetch: false }),
                }
                if matches!(thread.checkout, Checkout::Worktree { .. }) {
                    picks.push(Pick::RemoveWorktree);
                }
                picks
            }
            Some(Menu::Branch) => (0..self.branch_choices.len()).map(Pick::Branch).collect(),
            _ => vec![],
        }
    }

    /// Whether `pick` is the row Enter would pick.
    pub(super) fn highlighted(&self, choices: &[Pick], pick: &Pick) -> bool {
        choices.get(self.menu_highlight) == Some(pick)
    }

    /// Highlight what the thread uses now, or the first row.
    pub(super) fn reset_menu_highlight(&mut self) {
        let choices = self.menu_choices();
        let current = self.selected.and_then(|id| self.store.thread(id)).and_then(|thread| match self.menu {
            Some(Menu::Effort) => Some(Pick::Effort(thread.effort())),
            Some(Menu::Permissions) => Some(Pick::Permission(thread.permission_mode)),
            Some(Menu::Checkout) => {
                let project = self.store.project_of(thread.id)?;
                let dir = thread.checkout.dir(&project.dir);
                Some(match self.checkout_choices.iter().position(|tree| tree.path == dir) {
                    Some(i) if matches!(thread.checkout, Checkout::Worktree { .. }) => Pick::Worktree(i),
                    _ => Pick::ProjectCheckout,
                })
            }
            Some(Menu::Branch) => {
                let dir = self.store.checkout_dir_of(thread.id)?;
                let branch = self.branches.get(&dir)?;
                self.branch_choices.iter().position(|b| b == branch).map(Pick::Branch)
            }
            _ => None,
        });
        self.menu_highlight = current.and_then(|pick| choices.iter().position(|c| *c == pick)).unwrap_or(0);
        self.branch_scroll.scroll_to_item(self.menu_highlight);
    }

    /// Arrows, Enter, Space, and Escape while a menu holds the keyboard.
    /// Shortcuts with a modifier go on to their commands.
    pub(super) fn picker_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = ev.keystroke.modifiers;
        if modifiers.platform || modifiers.alt || modifiers.function {
            return;
        }
        let choices = self.menu_choices();
        let step: isize = match (ev.keystroke.key.as_str(), modifiers.control, modifiers.shift) {
            ("up", false, _) | ("p", true, false) | ("tab", false, true) => -1,
            ("down", false, _) | ("n", true, false) | ("tab", false, false) => 1,
            ("left" | "right", false, false) => {
                let Some(Pick::Policy(row)) = choices.get(self.menu_highlight) else { return };
                cx.stop_propagation();
                self.step_policy(*row, if ev.keystroke.key == "left" { -1 } else { 1 }, cx);
                return;
            }
            ("enter" | "space", false, false) => {
                cx.stop_propagation();
                if let Some(pick) = choices.get(self.menu_highlight).filter(|_| !ev.is_held) {
                    self.apply_pick(pick.clone(), window, cx);
                }
                return;
            }
            ("escape", ..) => {
                cx.stop_propagation();
                if !ev.is_held {
                    self.close_picker(window, cx);
                }
                return;
            }
            _ => return,
        };
        cx.stop_propagation();
        if !choices.is_empty() {
            self.menu_highlight = (self.menu_highlight as isize + step).rem_euclid(choices.len() as isize) as usize;
            if self.menu == Some(Menu::Branch) {
                self.branch_scroll.scroll_to_item(self.menu_highlight);
            }
            cx.notify();
        }
    }

    /// Choose `pick`, as a click on its row does.
    pub(super) fn apply_pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) else { return };
        let id = thread.id;
        let running = thread.status == Status::Running;
        match pick {
            Pick::Effort(effort) => self.set_effort(id, effort, cx),
            // Permissions apply from the next turn, so they stay put while one runs.
            Pick::Permission(_) | Pick::Policy(_) if running => return,
            Pick::Permission(mode) => self.set_permission_mode(id, mode),
            Pick::Policy(row) => return self.step_policy(row, 1, cx),
            Pick::Revoke(index) => {
                if let Some(grant) = thread.grants.get(index).cloned() {
                    self.revoke_grant(id, &grant, cx);
                    self.menu_highlight = self.menu_highlight.min(self.menu_choices().len().saturating_sub(1));
                }
                return;
            }
            Pick::ProjectCheckout => self.return_to_project(id, cx),
            Pick::Worktree(index) => {
                let (Some(tree), Some(project)) = (self.checkout_choices.get(index), self.store.project_dir_of(id)) else {
                    return;
                };
                let request = SwitchRequest { project, worktree: Some(tree.path.clone()) };
                self.switch_context(id, request, false, cx);
            }
            Pick::NewWorktree { fetch } => self.move_to_worktree(id, None, fetch, cx),
            Pick::RemoveWorktree => self.remove_worktree(id, cx),
            Pick::SwitchBranch => return self.open_picker(Menu::Branch, window, cx),
            Pick::Branch(index) => {
                if let Some(branch) = self.branch_choices.get(index).cloned() {
                    self.switch_branch(id, branch, cx);
                }
            }
        }
        self.close_picker(window, cx);
    }

    /// Move a Manual rule `by` places along its decisions.
    fn step_policy(&mut self, row: usize, by: isize, cx: &mut Context<Self>) {
        let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) else { return };
        let Some(&(_, _, current, choices, rule)) = policy_rows(thread).get(row) else { return };
        let at = choices.iter().position(|&c| c == current).unwrap_or(0) as isize;
        let next: Decision = choices[(at + by).rem_euclid(choices.len() as isize) as usize];
        self.set_policy(thread.id, rule, next);
        cx.notify();
    }

    /// Hand the keyboard to an open menu, wrapping its panel.
    pub(super) fn picker_keys(&self, menu: gpui::Stateful<gpui::Div>, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        menu.track_focus(&self.menu_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.picker_key(ev, window, cx)))
    }
}
