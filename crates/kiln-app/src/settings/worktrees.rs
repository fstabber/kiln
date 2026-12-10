//! List the worktrees Kiln made in the Settings dialog, so unused ones can go.

use super::{hint, row_icon, setting_row, settings_button};
use crate::{
    assets::{icon, Icon},
    theme::MONO,
    workspace::Workspace,
};
use gpui::{div, prelude::*, px, rgba, AnyElement, Context, Div, FontWeight};
use kiln_agent::worktree::{self, Listed};
use kiln_core::Checkout;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

/// How long a removal can be undone before the worktree is deleted.
const UNDO_FOR: Duration = Duration::from_secs(6);
/// How many changed files the confirmation lists before summing up the rest.
const LISTED_CHANGES: usize = 6;

#[derive(Default)]
pub(crate) struct WorktreesState {
    /// `None` until the projects have been looked through.
    found: Option<Vec<Found>>,
    removing: HashSet<PathBuf>,
    /// The worktree with local changes the dialog asks about.
    confirming: Option<Confirming>,
    /// A removal waiting out its Undo notice. Its row is hidden meanwhile.
    pending: Option<Pending>,
    next_pending: u64,
    errors: HashMap<PathBuf, String>,
}

struct Confirming {
    repo: PathBuf,
    path: PathBuf,
    /// `None` until they have been read.
    changes: Option<Vec<(char, String)>>,
}

struct Pending {
    id: u64,
    repo: PathBuf,
    path: PathBuf,
    name: String,
    discard: bool,
}

struct Found {
    project: String,
    repo: PathBuf,
    tree: Listed,
}

impl Workspace {
    /// Look through every project for the worktrees Kiln made.
    pub(crate) fn load_worktrees(&mut self, cx: &mut Context<Self>) {
        let projects: Vec<_> = self
            .store
            .projects
            .iter()
            .map(|p| (p.name.clone(), p.dir.clone(), self.worktree_root(&p.name)))
            .collect();
        let list = cx.background_executor().spawn(async move {
            let mut found = vec![];
            for (project, repo, root) in projects {
                // A project that is not a repository has no worktrees.
                for tree in worktree::list(&repo, &root).unwrap_or_default() {
                    found.push(Found { project: project.clone(), repo: repo.clone(), tree });
                }
            }
            found
        });
        cx.spawn(async move |this, cx| {
            let found = list.await;
            let _ = this.update(cx, |this, cx| {
                let Some(modal) = &mut this.settings_modal else { return };
                modal.worktrees.found = Some(found);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask before removing a worktree with local changes; remove a clean one
    /// straight away, with Undo.
    fn ask_to_remove(&mut self, repo: PathBuf, path: PathBuf, clean: bool, cx: &mut Context<Self>) {
        if clean {
            self.remove_with_undo(repo, path, false, cx);
            return;
        }
        let Some(modal) = &mut self.settings_modal else { return };
        modal.worktrees.errors.remove(&path);
        modal.worktrees.confirming = Some(Confirming { repo, path: path.clone(), changes: None });
        cx.notify();
        let at = path.clone();
        let read = cx.background_executor().spawn(async move { worktree::changes(&at).unwrap_or_default() });
        cx.spawn(async move |this, cx| {
            let changes = read.await;
            let _ = this.update(cx, |this, cx| {
                let Some(modal) = &mut this.settings_modal else { return };
                if let Some(confirming) = modal.worktrees.confirming.as_mut().filter(|c| c.path == path) {
                    confirming.changes = Some(changes);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Close the confirmation dialog; `false` when it was not open.
    pub(crate) fn cancel_worktree_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(modal) = &mut self.settings_modal else { return false };
        let open = modal.worktrees.confirming.take().is_some();
        cx.notify();
        open
    }

    /// Hide the worktree's row and delete it once the Undo notice expires.
    fn remove_with_undo(&mut self, repo: PathBuf, path: PathBuf, discard: bool, cx: &mut Context<Self>) {
        self.finish_worktree_removal(cx);
        let Some(modal) = &mut self.settings_modal else { return };
        let state = &mut modal.worktrees;
        let name = state
            .found
            .iter()
            .flatten()
            .find(|f| f.tree.path == path)
            .and_then(|f| f.tree.branch.clone())
            .unwrap_or_else(|| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
        state.next_pending += 1;
        let id = state.next_pending;
        state.confirming = None;
        state.errors.remove(&path);
        state.pending = Some(Pending { id, repo, path, name, discard });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |this, cx| {
                let due = this.settings_modal.as_ref().and_then(|m| m.worktrees.pending.as_ref()).is_some_and(|p| p.id == id);
                if due {
                    this.finish_worktree_removal(cx);
                }
            });
        })
        .detach();
    }

    fn undo_worktree_removal(&mut self, cx: &mut Context<Self>) {
        if let Some(modal) = &mut self.settings_modal {
            modal.worktrees.pending = None;
            cx.notify();
        }
    }

    /// Delete the worktree waiting out its Undo notice now, as when Settings closes.
    pub(crate) fn finish_worktree_removal(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.settings_modal.as_mut().and_then(|m| m.worktrees.pending.take()) else { return };
        self.remove_listed_worktree(pending.repo, pending.path, pending.discard, cx);
    }

    /// Remove a worktree. Without `discard`, Git refuses one with local changes,
    /// and the row asks for confirmation instead.
    fn remove_listed_worktree(&mut self, repo: PathBuf, path: PathBuf, discard: bool, cx: &mut Context<Self>) {
        if self.worktree_user(&path).is_some() { return; }
        if !self.begin_project_command_cleanup(&path, cx) {
            if let Some(modal) = &mut self.settings_modal {
                modal.worktrees.errors.insert(path, "Stop the project commands in this worktree before removing it.".into());
            }
            cx.notify();
            return;
        }
        if let Some(modal) = &mut self.settings_modal {
            modal.worktrees.removing.insert(path.clone());
            modal.worktrees.errors.remove(&path);
        }
        cx.notify();
        let (at, from) = (path.clone(), repo.clone());
        let remove = cx.background_executor().spawn(async move {
            if discard { worktree::remove_confirmed(&repo, &at) } else { worktree::remove(&repo, &at) }
        });
        cx.spawn(async move |this, cx| {
            let removed = remove.await;
            let _ = this.update(cx, |this, cx| {
                this.finish_project_command_cleanup(&path, removed.is_ok());
                if removed.is_ok() {
                    for thread in this.store.projects.iter_mut().flat_map(|p| &mut p.threads) {
                        if matches!(&thread.checkout, Checkout::Worktree { path: at, .. } if at == &path) {
                            thread.move_to(Checkout::Project);
                        }
                    }
                }
                if let Some(modal) = &mut this.settings_modal {
                    let state = &mut modal.worktrees;
                    state.removing.remove(&path);
                    match removed {
                        Ok(()) => {
                            if let Some(found) = &mut state.found {
                                found.retain(|f| f.tree.path != path);
                            }
                        }
                        // Changes appeared after the list was made.
                        Err(e) if e.to_string().contains("modified or untracked files") => {
                            this.ask_to_remove(from, path, false, cx);
                        }
                        Err(e) => {
                            let reason = e.to_string();
                            let reason = reason.lines().next().unwrap_or_default();
                            state.errors.insert(path, format!("Couldn’t remove this worktree: {reason}"));
                        }
                    }
                }
                this.save();
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// An active thread that still needs this worktree, if any.
    fn worktree_user(&self, path: &Path) -> Option<&str> {
        self.store.projects.iter().flat_map(|p| &p.threads).find_map(|t| match &t.checkout {
            Checkout::Worktree { path: p, .. } if p == path && protects_worktree(t) => Some(t.title.as_str()),
            _ => None,
        })
    }

    /// One row per worktree Kiln made, with a Remove button on those no thread uses.
    pub(crate) fn worktree_settings(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = self.theme;
        let Some(modal) = &self.settings_modal else { return vec![] };
        let state = &modal.worktrees;
        let Some(found) = &state.found else {
            return vec![setting_row(None, hint(theme, "Looking for worktrees…"), None, div())];
        };
        let pending = state.pending.as_ref().map(|p| &p.path);
        let shown: Vec<_> = found.iter().filter(|f| Some(&f.tree.path) != pending).collect();
        if shown.is_empty() {
            return vec![setting_row(None, hint(theme, "Kiln has made no worktrees."), None, div())];
        }
        shown
            .into_iter()
            .enumerate()
            .map(|(i, f)| {
                let path = &f.tree.path;
                let user = self.worktree_user(path);
                let mut about = match user {
                    Some(title) => format!("{} · used by “{title}”", f.project),
                    None => format!("{} · no thread uses it", f.project),
                };
                match f.tree.changed {
                    Some(0) => {}
                    Some(1) => about.push_str(" · 1 changed file"),
                    Some(n) => about.push_str(&format!(" · {n} changed files")),
                    None if !path.exists() => about.push_str(" · folder is gone"),
                    None => {}
                }
                let name = f.tree.branch.clone().unwrap_or_else(|| "detached".into());
                let label = div()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .min_w_0()
                    .child(div().font_family(MONO).truncate().child(name))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_family(MONO)
                            .text_color(theme.muted)
                            .child(path.display().to_string()),
                    );
                let control = if user.is_some() {
                    div().text_xs().text_color(theme.muted).child("In use")
                } else if state.removing.contains(path) {
                    div().text_xs().text_color(theme.muted).child("Removing…")
                } else {
                    let (repo, path) = (f.repo.clone(), path.clone());
                    let clean = f.tree.changed.is_none_or(|n| n == 0);
                    div().child(
                        settings_button(("remove-worktree", i), theme, false)
                            .gap_1p5()
                            .child(icon(Icon::Trash2, 14.))
                            .child("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.ask_to_remove(repo.clone(), path.clone(), clean, cx);
                            })),
                    )
                };
                setting_row(Some(row_icon(theme, Icon::GitFork)), label, Some(hint(theme, about)), control)
                    .children(state.errors.get(path).map(|e| {
                        div()
                            .ml(px(40.))
                            .flex()
                            .items_start()
                            .gap_2()
                            .text_xs()
                            .text_color(theme.danger)
                            .child(div().mt(px(1.)).child(icon(Icon::CircleAlert, 13.)))
                            .child(div().flex_1().min_w_0().child(e.clone()))
                    }))
            })
            .collect()
    }

    /// The confirmation dialog and the Undo notice, drawn over the settings dialog.
    pub(crate) fn worktree_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = self.theme;
        let Some(modal) = &self.settings_modal else { return vec![] };
        let state = &modal.worktrees;
        let mut overlays = vec![];
        if let Some(pending) = &state.pending {
            overlays.push(
                div()
                    .absolute()
                    .bottom_4()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .id("worktree-undo")
                            .occlude()
                            .flex()
                            .items_center()
                            .gap_3()
                            .max_w(px(480.))
                            .pl_3p5()
                            .pr_1p5()
                            .py_1p5()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.window)
                            .shadow_lg()
                            .text_sm()
                            .child(icon(Icon::Trash2, 14.).text_color(theme.muted))
                            .child(
                                div()
                                    .flex()
                                    .gap_1()
                                    .min_w_0()
                                    .child("Removed")
                                    .child(div().font_family(MONO).truncate().child(pending.name.clone())),
                            )
                            .child(
                                div()
                                    .id("undo-remove-worktree")
                                    .tab_index(0)
                                    .px_2p5()
                                    .py_1()
                                    .rounded_md()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.accent)
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme.hover))
                                    .child("Undo")
                                    .on_click(cx.listener(|this, _, _, cx| this.undo_worktree_removal(cx))),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(confirming) = &state.confirming {
            overlays.push(self.removal_dialog(confirming, cx).into_any_element());
        }
        overlays
    }

    fn removal_dialog(&self, confirming: &Confirming, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let branch = self
            .settings_modal
            .iter()
            .flat_map(|m| m.worktrees.found.iter().flatten())
            .find(|f| f.tree.path == confirming.path)
            .and_then(|f| f.tree.branch.clone());
        let about = match &branch {
            Some(_) => "The folder and its uncommitted changes will be deleted. The branch is kept.",
            None => "The folder and its uncommitted changes will be deleted.",
        };
        let changes = match &confirming.changes {
            None => vec![hint(theme, "Reading changes…")],
            Some(changes) => {
                let mut rows: Vec<AnyElement> = changes
                    .iter()
                    .take(LISTED_CHANGES)
                    .map(|(code, file)| {
                        let color = match code {
                            '?' | 'A' => theme.ok,
                            'D' => theme.danger,
                            _ => theme.warn,
                        };
                        let code = if *code == '?' { 'U' } else { *code };
                        div()
                            .flex()
                            .gap_2p5()
                            .child(div().w(px(10.)).flex_shrink_0().text_color(color).child(code.to_string()))
                            .child(div().min_w_0().truncate().child(file.clone()))
                            .into_any_element()
                    })
                    .collect();
                if changes.len() > LISTED_CHANGES {
                    rows.push(hint(theme, format!("and {} more", changes.len() - LISTED_CHANGES)));
                }
                rows
            }
        };
        let (repo, path) = (confirming.repo.clone(), confirming.path.clone());
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .p_4()
            .child(
                div()
                    .id("remove-worktree-backdrop")
                    .absolute()
                    .inset_0()
                    .rounded(px(14.))
                    .bg(rgba(0x00000066))
                    .occlude()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cancel_worktree_dialog(cx);
                    })),
            )
            .child(
                div()
                    .id("remove-worktree-dialog")
                    .occlude()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .w(px(420.))
                    .max_w(gpui::relative(1.))
                    .p_5()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.card)
                    .shadow_lg()
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(px(32.))
                                    .rounded(px(8.))
                                    .bg(theme.danger.opacity(0.14))
                                    .text_color(theme.danger)
                                    .child(icon(Icon::Trash2, 16.)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .min_w_0()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("Delete worktree?"))
                                    .children(branch.map(|b| {
                                        div().text_sm().font_family(MONO).truncate().child(b)
                                    }))
                                    .child(div().text_sm().text_color(theme.muted).child(about)),
                            ),
                    )
                    .child(
                        div()
                            .ml(px(44.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.fill)
                            .text_xs()
                            .font_family(MONO)
                            .children(changes),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                settings_button("cancel-remove-worktree", theme, false)
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_worktree_dialog(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("confirm-remove-worktree")
                                    .tab_index(0)
                                    .flex()
                                    .items_center()
                                    .h(px(30.))
                                    .px_3()
                                    .rounded_md()
                                    .bg(theme.danger)
                                    .text_color(theme.on_accent)
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|d| d.opacity(0.9))
                                    .child("Delete worktree")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_with_undo(repo.clone(), path.clone(), true, cx);
                                    })),
                            ),
                    ),
            )
    }
}

fn protects_worktree(thread: &kiln_core::Thread) -> bool {
    !thread.settled || thread.status == kiln_core::Status::Running
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{Agent, Status, Store};

    #[test]
    fn settled_threads_release_worktrees_but_running_threads_protect_them() {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        let thread = store.thread_mut(id).unwrap();
        assert!(protects_worktree(thread));
        thread.settle();
        assert!(!protects_worktree(thread));
        thread.status = Status::Running;
        assert!(protects_worktree(thread));
    }
}
