//! The toolbar's branch button and its menus, where a thread moves between
//! the project checkout and a worktree of its own, or switches the branch of
//! the checkout it runs in.

use super::pickers::Pick;
use crate::assets::{self, Icon};
use crate::commands::hint;
use crate::tooltip::tip;
use crate::workspace::{Menu, Workspace};
use gpui::{anchored, deferred, div, prelude::*, px, Anchor, Context, Div, SharedString, Window};
use kiln_agent::worktree;
use kiln_core::{Checkout, Fetch, Message, Project, Status, Thread};

impl Workspace {
    pub(super) fn open_checkout_menu(&mut self, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Checkout, cx);
        self.checkout_choices.clear();
        if self.menu != Some(Menu::Checkout) { return; }
        let Some(id) = self.selected else { return };
        let Some(project) = self.store.project_of(id) else { return };
        let repo = project.dir.clone();
        let load = cx.background_executor().spawn(async move { worktree::list_all(&repo) });
        cx.spawn(async move |this, cx| {
            let choices = load.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) && this.menu == Some(Menu::Checkout) {
                    this.checkout_choices = choices;
                    this.reset_menu_highlight();
                    cx.notify();
                }
            });
        }).detach();
    }

    pub(super) fn open_branch_menu(&mut self, cx: &mut Context<Self>) {
        self.toggle_menu(Menu::Branch, cx);
        self.branch_choices.clear();
        if self.menu != Some(Menu::Branch) { return; }
        let Some(id) = self.selected else { return };
        let Some(dir) = self.store.checkout_dir_of(id) else { return };
        let load = cx.background_executor().spawn(async move { worktree::branches(&dir) });
        cx.spawn(async move |this, cx| {
            let choices = load.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if this.selected == Some(id) && this.menu == Some(Menu::Branch) {
                    this.branch_choices = choices;
                    this.reset_menu_highlight();
                    cx.notify();
                }
            });
        }).detach();
    }

    /// Check out `branch` where thread `id` runs. Every thread in that
    /// checkout moves with it, so none of them may be running.
    pub(super) fn switch_branch(&mut self, id: u64, branch: String, cx: &mut Context<Self>) {
        let Some(dir) = self.store.checkout_dir_of(id) else { return };
        if self.branches.get(&dir) == Some(&branch) { return; }
        let busy = self.store.projects.iter().any(|p| {
            p.threads.iter().any(|t| t.status == Status::Running && t.checkout.dir(&p.dir) == dir)
        });
        if busy {
            if let Some(thread) = self.store.thread_mut(id) {
                thread.messages.push(Message::notice(format!(
                    "The branch stays: a thread is running in {}. Switch once it has finished.", dir.display()
                )));
            }
            self.save();
            cx.notify();
            return;
        }
        let at = dir.clone();
        let name = branch.clone();
        let switch = cx.background_executor().spawn(async move { worktree::switch(&at, &name) });
        cx.spawn(async move |this, cx| {
            let switched = switch.await;
            let _ = this.update(cx, |this, cx| {
                let Some(thread) = this.store.thread_mut(id) else { return };
                match switched {
                    // Refreshing notes the change in every thread of the checkout.
                    Ok(()) => if let Checkout::Worktree { branch: kept, .. } = &mut thread.checkout {
                        *kept = branch;
                    },
                    Err(e) => thread.messages.push(Message::notice(format!(
                        "Could not switch to {branch}: {e}\nGit keeps uncommitted work, so commit or stash it first."
                    ))),
                }
                this.save();
                this.refresh(cx);
            });
        }).detach();
    }

    /// The branch the thread runs on; `None` for a project outside Git.
    pub(crate) fn checkout_picker(
        &self,
        project: &Project,
        thread: &Thread,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let theme = self.theme;
        let worktree = matches!(thread.checkout, Checkout::Worktree { .. });
        let branch = self.branches.get(thread.checkout.dir(&project.dir)).cloned();
        if branch.is_none() && !worktree {
            return None;
        }
        let missing = branch.is_none();
        let available = thread.status != Status::Running;
        let open = available && self.menu == Some(Menu::Checkout);
        let branch_open = available && self.menu == Some(Menu::Branch);
        let icon = if worktree { Icon::GitFork } else { Icon::GitBranch };
        let button = div().id("checkout-picker").flex().min_w_0().items_center().gap_1()
            .px_1().rounded_md().text_xs()
            .text_color(if missing { theme.warn } else { theme.muted })
            .when(open || branch_open, |d| d.bg(theme.selected).text_color(theme.text))
            .when(available, |d| d.cursor_pointer()
                .hover(|h| h.bg(theme.hover).text_color(theme.text))
                .tooltip(tip(format!("Checkout · {}\nBranch · {}", hint("shift-x"), hint("shift-b")), theme))
                .on_click(cx.listener(|this, _, window, cx| this.open_picker(Menu::Checkout, window, cx))))
            .child(assets::icon(icon, 11.))
            .child(div().min_w_0().truncate()
                .child(branch.unwrap_or_else(|| "Worktree missing".into())))
            .when(available, |d| d.child(assets::icon(Icon::ChevronDown, 12.)));
        let picker = div().relative().flex().min_w_0().child(button);
        let menu = if branch_open {
            self.branch_menu(thread, cx)
        } else if open {
            self.checkout_menu(project, thread, worktree, cx)
        } else {
            return Some(picker);
        };
        let menu = self.picker_keys(menu, cx);
        // Anchored at the button's bottom-left corner, so the menu opens below it.
        Some(
            picker
                .child(self.backdrop(window, cx))
                .child(div().absolute().bottom_0().left_0().child(
                    deferred(anchored().anchor(Anchor::TopLeft).snap_to_window().child(menu))
                        .with_priority(2),
                )),
        )
    }

    /// A row of the open menu that picks `pick` when clicked.
    fn pick_item(
        &self,
        picks: &[Pick],
        pick: Pick,
        label: impl Into<SharedString>,
        hint: Option<&'static str>,
        active: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.menu_item(format!("pick-{pick:?}"), None, label, hint, active)
            .when(self.highlighted(picks, &pick), |d| d.bg(self.theme.hover))
            .on_click(cx.listener(move |this, _, window, cx| this.apply_pick(pick.clone(), window, cx)))
    }

    fn checkout_menu(&self, project: &Project, thread: &Thread, worktree: bool, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let theme = self.theme;
        let picks = self.menu_choices();
        let mut menu = self.menu_panel("checkout-menu", "Run this thread in").w(px(285.)).mt_1()
            .child(self.pick_item(&picks, Pick::ProjectCheckout, "Project checkout", None, !worktree, cx));
        for (i, tree) in self.checkout_choices.iter().enumerate() {
            if !tree.path.is_dir() || tree.path == project.dir { continue; }
            let branch = tree.branch.clone().unwrap_or_else(|| "detached".into());
            let active = thread.checkout.dir(&project.dir) == tree.path;
            menu = menu.child(self.pick_item(
                &picks, Pick::Worktree(i), branch, Some("existing worktree"), active, cx,
            ));
        }
        if picks.contains(&Pick::SwitchBranch) {
            menu = menu.child(self.pick_item(&picks, Pick::SwitchBranch, "Switch branch…", None, false, cx));
        }
        // Fetching reaches the network, so it happens only as the settings say.
        let mut new_worktree = |label: &'static str, hint, fetch: bool| {
            self.pick_item(&picks, Pick::NewWorktree { fetch }, label, Some(hint), false, cx)
        };
        menu = match self.store.settings.fetch {
            Fetch::Ask => menu
                .child(new_worktree("New worktree", "from local main", false))
                .child(new_worktree("Fetch, then new worktree", "from origin", true)),
            Fetch::Always => menu.child(new_worktree("New worktree", "fetches first", true)),
            Fetch::Never => menu.child(new_worktree("New worktree", "from main", false)),
        };
        if worktree {
            menu = menu.child(self.pick_item(
                &picks, Pick::RemoveWorktree, "Remove worktree", Some("keeps the branch"), false, cx,
            ));
        }
        let detail = match &thread.checkout {
            Checkout::Project => project.dir.display().to_string(),
            Checkout::Worktree { path, base, .. } => format!("{}\nStarted from {base}.", path.display()),
        };
        menu.child(
            div().px_2().pt_1p5().pb_1().text_xs().text_color(theme.muted)
                .child(format!("{detail}\nMoving starts a new session with a recap.")),
        )
    }

    /// The local branches; picking one checks it out where the thread runs.
    fn branch_menu(&self, thread: &Thread, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let theme = self.theme;
        let picks = self.menu_choices();
        let current = self.store.checkout_dir_of(thread.id).and_then(|dir| self.branches.get(&dir));
        let mut list = div().id("branch-list").flex().flex_col().max_h(px(280.)).overflow_y_scroll()
            .track_scroll(&self.branch_scroll);
        for (i, branch) in self.branch_choices.iter().enumerate() {
            let active = current == Some(branch);
            list = list.child(self.pick_item(&picks, Pick::Branch(i), branch.clone(), None, active, cx)
                .flex_shrink_0());
        }
        let shared = matches!(thread.checkout, Checkout::Project);
        let note = match (self.branch_choices.is_empty(), shared) {
            (true, _) => "Reading branches…",
            (_, true) => "Every thread in the project checkout moves to the branch. Uncommitted work stays.",
            _ => "Only this thread's worktree moves to the branch. Uncommitted work stays.",
        };
        self.menu_panel("branch-menu", "Switch branch").w(px(285.)).mt_1()
            .child(list)
            .child(div().px_2().pt_1p5().pb_1().text_xs().text_color(theme.muted).child(note))
    }
}
