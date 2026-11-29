//! List the worktrees Kiln made in the Settings dialog, so unused ones can go.

use super::{hint, row_icon, setting_row, settings_button};
use crate::{
    assets::{icon, Icon},
    theme::MONO,
    workspace::Workspace,
};
use gpui::{div, prelude::*, px, Context, Div};
use kiln_agent::worktree::{self, Listed};
use kiln_core::Checkout;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(crate) struct WorktreesState {
    /// `None` until the projects have been looked through.
    found: Option<Vec<Found>>,
    removing: HashSet<PathBuf>,
    confirming: Option<PathBuf>,
    errors: HashMap<PathBuf, String>,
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

    fn remove_listed_worktree(&mut self, repo: PathBuf, path: PathBuf, cx: &mut Context<Self>) {
        if self.worktree_user(&path).is_some() { return; }
        let Some(modal) = &mut self.settings_modal else { return };
        if !modal.worktrees.removing.insert(path.clone()) {
            return;
        }
        modal.worktrees.confirming = None;
        modal.worktrees.errors.remove(&path);
        cx.notify();
        let at = path.clone();
        let remove = cx.background_executor().spawn(async move { worktree::remove_confirmed(&repo, &at) });
        cx.spawn(async move |this, cx| {
            let removed = remove.await;
            let _ = this.update(cx, |this, cx| {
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
                        Err(e) => { state.errors.insert(path, e.to_string()); }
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
        if found.is_empty() {
            return vec![setting_row(None, hint(theme, "Kiln has made no worktrees."), None, div())];
        }
        found
            .iter()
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
                    let path = path.clone();
                    div().child(
                        settings_button(("remove-worktree", i), theme, false)
                            .gap_1p5()
                            .child(icon(Icon::Trash2, 14.))
                            .child("Remove")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(modal) = &mut this.settings_modal {
                                    modal.worktrees.confirming = Some(path.clone());
                                    modal.worktrees.errors.remove(&path);
                                }
                                cx.notify();
                            })),
                    )
                };
                setting_row(Some(row_icon(theme, Icon::GitFork)), label, Some(hint(theme, about)), control)
                    .children((state.confirming.as_ref() == Some(path) && user.is_none()).then(|| {
                        let (repo, path) = (f.repo.clone(), path.clone());
                        div().pl(px(40.)).flex().flex_col().gap_2()
                            .child(div().text_xs().text_color(theme.warn).child(
                                "Delete this worktree? All files in this folder, including modified and untracked files, will be permanently deleted. The branch will be kept."
                            ))
                            .child(div().flex().gap_2()
                                .child(settings_button(("cancel-remove-worktree", i), theme, false)
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(modal) = &mut this.settings_modal {
                                            modal.worktrees.confirming = None;
                                        }
                                        cx.notify();
                                    })))
                                .child(settings_button(("confirm-remove-worktree", i), theme, false)
                                    .text_color(theme.warn)
                                    .child("Delete worktree and changes")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.remove_listed_worktree(repo.clone(), path.clone(), cx);
                                    }))))
                    }))
                    .children(state.errors.get(path).map(|e| {
                        div().pl(px(40.)).text_xs().text_color(theme.warn).child(e.clone())
                    }))
            })
            .collect()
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
