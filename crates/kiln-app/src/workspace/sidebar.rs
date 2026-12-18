//! The sidebar: all threads in one list, pinned ones first, then active
//! ones as cards above the settled ones.
use crate::assets::{self, Icon};
use crate::theme::{Theme, MONO};
use crate::tooltip::tip;
use crate::workspace::{agent_icon, Menu, Workspace, TOOLBAR};
use gpui::{
    anchored, deferred, div, img, list, prelude::*, px, rgb, Anchor, AnchoredPositionMode,
    Animation, AnimationExt, Context, Div, ElementId, Focusable, FontWeight, IntoElement,
    ListOffset, MouseButton, MouseDownEvent, Render, SharedString, Stateful, Window,
};
use kiln_core::{Checkout, Project, Status, Thread};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Hover group of a thread's row, which reveals its actions.
const ROW: &str = "thread-row";
pub(crate) const NO_PROJECT: &str = "No project";

/// A part of the sidebar's list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Pinned,
    Active,
    Settled,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ThreadLocation {
    Local(u64),
    Server(u64),
}

/// One entry of the virtualized list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Row {
    /// The title above a group.
    Header { group: Group },
    /// `group` and `settled` are part of the row so that a change of either,
    /// which changes its layout, remeasures it.
    Thread { location: ThreadLocation, group: Group, settled: bool },
}

/// What a dragged thread row carries: the thread's id.
#[derive(Clone, Copy)]
pub(crate) struct DraggedThread(u64);

/// The title that follows the pointer while a thread is dragged.
pub(crate) struct ThreadDrag {
    title: SharedString,
    theme: Theme,
}

impl Render for ThreadDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div().max_w(px(220.)).px_2().py_1().rounded(px(8.)).bg(theme.card)
            .border_1().border_color(theme.border).shadow_lg()
            .text_sm().text_color(theme.text).truncate()
            .child(self.title.clone())
    }
}

impl Workspace {
    /// Rebuild the list after threads or their visibility change.
    pub(crate) fn sync_rows(&mut self) {
        let mut rows = Vec::new();
        let is_settled = |id| self.store.thread(id).is_some_and(|t| t.settled);
        let pinned = self.store.pinned_ids();
        if !pinned.is_empty() {
            rows.push(Row::Header { group: Group::Pinned });
            if !self.store.pinned_collapsed {
                rows.extend(pinned.into_iter().map(|id| {
                    Row::Thread { location: ThreadLocation::Local(id), group: Group::Pinned, settled: is_settled(id) }
                }));
            }
        }
        for (group, settled) in [(Group::Active, false), (Group::Settled, true)] {
            if settled && self.store.settled_collapsed {
                continue;
            }
            let threads = self.threads_by_activity(settled);
            if !threads.is_empty() {
                rows.push(Row::Header { group });
                rows.extend(threads.into_iter().map(|location| Row::Thread { location, group, settled }));
            }
        }
        // Replace only what changed, so the list keeps its scroll position.
        let (old, new) = (&self.rows, &rows);
        let head = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        if head + tail < old.len().max(new.len()) {
            self.thread_list.splice(head..old.len() - tail, new.len() - tail - head);
        }
        self.rows = rows;
    }

    pub(crate) fn threads_by_activity(&self, settled: bool) -> Vec<ThreadLocation> {
        let local = self.store.threads().filter(|thread| {
            thread.side_of.is_none() && thread.pin.is_none() && thread.settled == settled
        }).map(|thread| (thread.updated_at, thread.id, ThreadLocation::Local(thread.id)));
        let server = self.remote_threads.values().filter(|thread| thread.settled == settled)
            .map(|thread| (thread.updated_at, thread.id, ThreadLocation::Server(thread.id)));
        let mut threads: Vec<_> = local.chain(server).collect();
        threads.sort_unstable_by_key(|&key| std::cmp::Reverse(key));
        threads.into_iter().map(|(_, _, location)| location).collect()
    }

    pub(crate) fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        // macOS draws its window buttons over the top of the sidebar, except in
        // fullscreen, where they hide with the menu bar.
        let top = if cfg!(target_os = "macos") && !window.is_fullscreen() { TOOLBAR } else { 12. };
        let (width, height) = assets::LOCKUP_SIZE;
        let brand = div().flex().flex_shrink_0().items_center().justify_between()
            // Lines up with the thread cards below.
            .pl(px(18.)).pr_2p5()
            .child(div().flex().items_center().gap_2()
                .child(img(theme.lockup).flex_shrink_0().w(px(width)).h(px(height)))
                .children(crate::update::release::badge().map(|channel| {
                    let release = crate::update::release::is_release();
                    // A build from source or Nix wears the warning color, never the release accent.
                    let color = if release { theme.accent } else { theme.warn };
                    let note = if release {
                        "Expect missing features and breaking changes between releases."
                    } else {
                        "Not a release: built from source, so it may be ahead of or behind the latest release."
                    };
                    div().id("channel").px_1p5().py(px(1.)).rounded_full().border_1()
                        .border_color(color.opacity(0.45)).bg(color.opacity(0.1))
                        .text_color(color).text_xs().font_weight(gpui::FontWeight::MEDIUM)
                        .child(channel)
                        .tooltip(tip(note, theme))
                })))
            .child(self.new_thread_picker(window, cx));
        let this = cx.entity();
        let threads = list(self.thread_list.clone(), move |ix, _, cx| {
            this.update(cx, |this, cx| this.thread_row(ix, cx))
        })
        .size_full();
        // Pinned rows take a dropped thread first; anywhere else in the list unpins it.
        let threads = div().id("thread-list").flex_1().min_h_0().child(threads)
            .on_drop(cx.listener(|this, &DraggedThread(id), _, cx| this.unpin(id, cx)));
        let drop_to_pin = self.thread_drag.upgrade().is_some() && self.store.pinned_ids().is_empty();
        let footer_button = |id| div().id(id).flex().flex_shrink_0().items_center().gap_2()
            .px_2().h(px(30.)).rounded_md().text_sm().text_color(theme.muted)
            .cursor_pointer().hover(|h| h.bg(theme.hover).text_color(theme.text));
        let add = footer_button("add-project")
            .child(assets::icon(Icon::Plus, 14.)).child("Add Project")
            .on_click(cx.listener(|this, _, _, cx| this.add_project(cx)));
        let usage = footer_button("open-usage")
            .child(assets::icon(Icon::Gauge, 14.)).child("Usage")
            .on_click(cx.listener(|this, _, window, cx| this.open_usage(window, cx)));
        let server = footer_button("open-environment")
            .child(assets::icon(Icon::Server, 14.))
            .child("Environments")
            .on_click(cx.listener(|this, _, window, cx| this.open_environments(window, cx)));
        let settings = footer_button("open-settings")
            .child(assets::icon(Icon::Settings, 14.)).child("Settings")
            .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)));
        // Ready means installed: the click restarts. Otherwise Settings says more.
        let ready = matches!(self.updates.status, crate::update::Status::Ready { .. });
        let update = self.updates.pending().map(|version| {
            footer_button("update-kiln")
                .text_color(theme.accent)
                .child(assets::icon(Icon::CircleArrowUp, 14.))
                .child(if ready { "Restart to update".to_string() } else { format!("Kiln {version} is available") })
                .on_click(cx.listener(move |this, _, window, cx| {
                    if ready {
                        this.restart_to_update(cx);
                    } else {
                        this.open_settings(window, cx);
                    }
                }))
        });
        let show_settled_disclosure = self.store.settled_collapsed
            && (self.store.has_settled_threads() || self.remote_threads.values().any(|thread| thread.settled));
        div().relative().flex().flex_col().flex_shrink_0().gap_2().w(px(self.shown_sidebar_width(window))).h_full().pt(px(top))
            .bg(theme.sidebar).border_r_1().border_color(theme.border)
            .child(Self::titlebar().absolute().top_0().left_0().w_full().h(px(top)))
            .child(self.resize_handle(super::panel::Edge::Sidebar, cx))
            .child(brand)
            .when(drop_to_pin, |d| d.child(self.pin_drop_zone(cx)))
            .child(threads)
            .when(show_settled_disclosure, |d| {
                d.child(div().flex_shrink_0().mx_2p5().child(self.settled_disclosure(cx)))
            })
            .child(div().flex().flex_col().gap_0p5().mx_2p5().mb_2p5().children(update).child(add).child(server).child(usage).child(settings))
            .children(self.undo_notice(cx))
            .children(self.thread_menu(window, cx))
    }

    /// Where a dragged thread can be dropped to pin it while none is pinned.
    fn pin_drop_zone(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = self.theme;
        div().id("pin-drop-zone").flex().flex_shrink_0().items_center().justify_center().gap_1p5()
            .mx_2p5().h(px(36.)).rounded(px(8.)).border_1().border_dashed()
            .border_color(theme.border).text_xs().text_color(theme.muted)
            .drag_over::<DraggedThread>(move |s, _, _, _| {
                s.border_color(theme.accent).text_color(theme.text).bg(theme.hover)
            })
            .on_drop(cx.listener(|this, &DraggedThread(id), _, cx| this.pin(id, None, cx)))
            .child(assets::icon(Icon::Pin, 12.))
            .child("Drop here to pin")
    }

    /// The menu a right click on a thread opens, at the pointer.
    fn thread_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Some(Menu::Thread { id }) = self.menu else { return None };
        let thread = self.store.thread(id)?;
        let theme = self.theme;
        let item = |key, icon, label: &'static str| {
            div().id(SharedString::from(format!("{key}-{id}"))).flex().items_center().gap_2()
                .h(px(24.)).px_2().rounded_md().text_xs().text_color(theme.text).cursor_pointer()
                .hover(|h| h.bg(theme.hover))
                .child(assets::icon(icon, 13.).text_color(theme.muted))
                .child(label)
        };
        let pinned = thread.pin.is_some();
        let mut menu = self.menu_surface("thread-menu").w(px(156.))
            .child(item("thread-pin", if pinned { Icon::PinOff } else { Icon::Pin }, if pinned { "Unpin" } else { "Pin" }).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    if pinned { this.unpin(id, cx) } else { this.pin(id, None, cx) }
                }),
            ))
            .child(item("thread-rename", Icon::Pencil, "Rename").on_click(
                cx.listener(move |this, _, window, cx| this.start_rename(id, window, cx)),
            ));
        if thread.status != Status::Running && !thread.messages.is_empty() {
            menu = menu.child(item("thread-retitle", Icon::Sparkles, "Regenerate title").on_click(
                cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.regenerate_title(id, cx);
                }),
            ));
        }
        let unread = thread.unread;
        menu = menu.child(
            item("thread-unread", if unread { Icon::Circle } else { Icon::CircleDot },
                if unread { "Mark as read" } else { "Mark as unread" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.set_unread(id, !unread, cx);
                })),
        );
        let settled = thread.settled;
        if settled || thread.can_settle() {
            menu = menu.child(item("thread-settle", if settled { Icon::Undo2 } else { Icon::Check },
                if settled { "Unsettle" } else { "Settle" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.menu = None;
                    this.set_settled(id, !settled, cx);
                })));
        }
        if thread.status != Status::Running {
            menu = menu.child(item("thread-delete", Icon::Trash2, "Delete thread")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.menu = None;
                    this.delete_thread(id, window, cx);
                })));
        }
        Some(div().child(self.backdrop(window, cx)).child(
            deferred(
                anchored().position_mode(AnchoredPositionMode::Window).position(self.menu_at)
                    .snap_to_window().child(menu),
            )
            .with_priority(2),
        ))
    }

    /// Pin a thread, or move a pinned one. Only pinning offers Undo.
    pub(crate) fn pin(&mut self, id: u64, at: Option<u64>, cx: &mut Context<Self>) {
        let before = self.store.pinned_ids();
        if self.store.pin(id, at) {
            if !before.contains(&id) {
                self.offer_pin_undo(id, before, cx);
            }
            self.save();
            cx.notify();
        }
    }

    pub(crate) fn unpin(&mut self, id: u64, cx: &mut Context<Self>) {
        let before = self.store.pinned_ids();
        if before.contains(&id) && self.store.unpin(id) {
            self.offer_pin_undo(id, before, cx);
            self.leave_hidden_thread(cx);
            self.save();
            cx.notify();
        }
    }

    /// Edit a thread's title in its sidebar row.
    pub(crate) fn start_rename(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread(id) else { return };
        self.menu = None;
        self.renaming = Some(id);
        let title = thread.title.clone();
        self.rename_input.update(cx, |input, cx| input.set_text(&title, cx));
        window.focus(&self.rename_input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Stop editing a title, keeping the new one when `save` and it is not
    /// empty. An empty title leaves the field open.
    pub(crate) fn finish_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.renaming else { return };
        if save {
            let text = self.rename_input.read(cx).text().to_string();
            let unchanged = self.store.thread(id).is_none_or(|thread| thread.title == text.trim());
            if !unchanged {
                if !self.store.thread_mut(id).is_some_and(|thread| thread.rename(&text)) {
                    return;
                }
                self.save();
            }
        }
        self.renaming = None;
        if self.rename_input.focus_handle(cx).is_focused(window) {
            window.focus(&self.input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn set_unread(&mut self, id: u64, unread: bool, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        thread.unread = unread;
        self.save();
        cx.notify();
    }

    /// The title of a group that can be folded away, with its chevron.
    fn disclosure(&self, id: &'static str, label: &'static str, collapsed: bool) -> Stateful<Div> {
        let theme = self.theme;
        let (chevron, hint) = if collapsed {
            (Icon::ChevronRight, "Expand")
        } else {
            (Icon::ChevronDown, "Collapse")
        };
        div().id(id).flex().items_center().justify_between()
            .px_2().h(px(26.)).rounded_md().text_xs().font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted).cursor_pointer()
            .hover(|h| h.text_color(theme.text))
            .tooltip(tip(hint, theme))
            .child(label)
            .child(assets::icon(chevron, 12.))
    }

    /// The pinned group's title, which folds the group and takes dropped
    /// threads as the first pin.
    fn pinned_disclosure(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = self.theme;
        let first = self.store.pinned_ids().first().copied();
        self.disclosure("toggle-pinned", "Pinned", self.store.pinned_collapsed)
            .drag_over::<DraggedThread>(move |s, _, _, _| s.bg(theme.hover).text_color(theme.text))
            .on_drop(cx.listener(move |this, &DraggedThread(id), _, cx| this.pin(id, first, cx)))
            .on_click(cx.listener(|this, _, _, cx| {
                this.store.pinned_collapsed = !this.store.pinned_collapsed;
                this.save();
                cx.notify();
            }))
    }

    fn settled_disclosure(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        self.disclosure("toggle-settled", "Settled", self.store.settled_collapsed)
            .on_click(cx.listener(|this, _, _, cx| {
                let settled_start = this.rows.len();
                this.store.settled_collapsed = !this.store.settled_collapsed;
                this.leave_hidden_thread(cx);
                this.save();
                if !this.store.settled_collapsed && settled_start < this.rows.len() {
                    this.thread_list.scroll_to(ListOffset {
                        item_ix: settled_start,
                        offset_in_item: px(0.),
                    });
                }
                cx.notify();
            }))
    }

    /// The button that starts a thread. Its menu lists the projects, where one
    /// can also be removed; the provider is picked in the new thread's composer.
    fn new_thread_picker(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let open = self.menu == Some(Menu::NewThread);
        let button = self.icon_button("new-thread", Icon::SquarePen, "New thread", 26.)
            .when(open, |d| d.bg(theme.selected).text_color(theme.text))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_menu(Menu::NewThread, cx)));
        let picker = div().relative().child(button);
        if !open {
            return picker;
        }
        let mut menu = self.menu_panel("new-thread-menu", "New thread in").mt_1()
            .max_h(px(360.)).overflow_y_scroll()
            .child(
                div().id("new-thread-no-project").flex().flex_shrink_0().items_center()
                    .gap_2().h(px(28.)).px_2().rounded_md().text_sm()
                    .text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
                    .child(assets::icon(Icon::MessageSquare, 16.))
                    .child(NO_PROJECT)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.menu = None;
                        this.new_thread(None, cx);
                        window.focus(&this.input.focus_handle(cx), cx);
                    })),
            );
        for (p, project) in self.store.projects.iter().enumerate() {
            let busy = project.threads.iter().any(|t| t.status == Status::Running);
            menu = menu.child(
                div().id(("project-for-new-thread", p)).group(ROW).flex().flex_shrink_0().items_center()
                    .gap_2().h(px(28.)).pl_2().pr_1().rounded_md().text_sm()
                    .text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.menu = None;
                        this.new_thread(Some(p), cx);
                        window.focus(&this.input.focus_handle(cx), cx);
                    }))
                    .child(self.project_mark(project))
                    .child(div().flex_1().min_w_0().truncate().child(project.name.clone()))
                    .when(!busy, |d| {
                        d.child(
                            self.icon_button(("remove-project", p), Icon::X, "Remove project", 20.)
                                .invisible().group_hover(ROW, |s| s.visible())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.menu = None;
                                    this.remove_project(p, cx);
                                })),
                        )
                    }),
            );
        }
        if self.remote.read(cx).name().is_some() {
            menu = menu.child(self.remote.update(cx, |remote, cx| remote.project_picker(cx)));
        }
        // Anchored at the button's bottom-right corner, so the menu opens below it.
        picker
            .child(self.backdrop(window, cx))
            .child(div().absolute().bottom_0().right_0().child(
                deferred(anchored().anchor(Anchor::TopRight).snap_to_window().child(menu))
                    .with_priority(2),
            ))
    }

    fn thread_row(&self, ix: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = match self.rows.get(ix) {
            Some(&Row::Header { group }) => {
                let heading = match group {
                    Group::Pinned => self.pinned_disclosure(cx).into_any_element(),
                    Group::Settled => self.settled_disclosure(cx).into_any_element(),
                    Group::Active => div().px_2().text_xs().font_weight(FontWeight::SEMIBOLD)
                        .text_color(self.theme.muted).child("Active").into_any_element(),
                };
                return div().px_2p5().when(ix > 0, |d| d.pt_3()).pb_1()
                    .child(heading)
                    .into_any_element();
            }
            Some(&Row::Thread { location: ThreadLocation::Local(id), .. }) => self.store.thread(id),
            Some(&Row::Thread { location: ThreadLocation::Server(id), .. }) => {
                return self.remote_thread_row(id, cx).into_any_element();
            }
            None => None,
        };
        let pinned = matches!(self.rows.get(ix), Some(Row::Thread { group: Group::Pinned, .. }));
        let Some(thread) = row else {
            return div().into_any_element();
        };
        let id = thread.id;
        let project = self.store.project_of(id);
        let mark = project.map_or_else(|| assets::icon(Icon::MessageSquare, 16.), |p| self.project_mark(p));
        let theme = self.theme;
        let active = !self.showing_remote && self.host() == Some(id);
        let workspace = cx.weak_entity();
        let base = div().id(("thread", id)).group(ROW).rounded(px(8.)).px_2().cursor_pointer()
            .when(active, |d| d.bg(theme.selected))
            .when(!active, |d| d.hover(|h| h.bg(theme.hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sidebar_thread(ThreadLocation::Local(id), window, cx);
            }))
            // A right click, or a two-finger click or Control-click on macOS.
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                this.menu = Some(Menu::Thread { id });
                this.menu_at = event.position;
                cx.notify();
            }))
            .on_drag(DraggedThread(id), move |_, _, _, cx| {
                let preview = |this: &mut Self, cx: &mut Context<Self>| {
                    let title = this.store.thread(id).map_or_else(SharedString::default, |t| t.title.clone().into());
                    let preview = cx.new(|_| ThreadDrag { title, theme: this.theme });
                    this.thread_drag = preview.downgrade();
                    this.menu = None;
                    preview
                };
                workspace.update(cx, preview).unwrap_or_else(|_| {
                    cx.new(|_| ThreadDrag { title: SharedString::default(), theme })
                })
            })
            .when(pinned, |d| {
                d.drag_over::<DraggedThread>(move |s, _, _, _| s.bg(theme.hover))
                    .on_drop(cx.listener(move |this, &DraggedThread(dragged), _, cx| {
                        this.pin(dragged, Some(id), cx);
                    }))
            });
        let age = age(thread.updated_at, now());
        // Marked unread by hand, or a turn ended unseen without the "Done" label.
        let dot = thread.unread && (thread.settled || thread.status != Status::Idle);
        let status = move |color| div().flex().items_center().gap_1().text_xs().text_color(color)
            .when(dot, |d| d.child(div().size(px(6.)).rounded_full().bg(theme.accent)));
        let status_icon = |color, icon, label| {
            status(color).child(assets::icon(icon, 12.)).child(label)
        };
        let row = if thread.settled {
            base.flex().items_center().gap_2().h(px(30.))
                .child(mark)
                .child(self.title_label(thread, div().text_color(theme.muted)))
                .child(self.row_end(thread, status(theme.muted).child(age), cx))
        } else {
            let state = match thread.status {
                Status::Running if self.is_stopping(id) => {
                    status_icon(theme.muted, Icon::CircleStop, "Stopping…")
                }
                Status::Running if self.has_live_question(id) => {
                    status_icon(theme.accent, Icon::MessageCircleQuestionMark, "Question")
                }
                Status::Running if self.has_live_approval(id) => {
                    status_icon(theme.warn, Icon::Hand, "Approval")
                }
                Status::Running => status(theme.accent).child(working_label(
                    id, theme, self.turns.get(&id).map(|turn| turn.started),
                )),
                Status::NeedsInput => status_icon(theme.warn, Icon::CircleAlert, "Failed"),
                Status::Paused => status_icon(theme.muted, Icon::CircleStop, "Paused"),
                Status::Stopped => status_icon(theme.muted, Icon::CircleStop, "Stopped"),
                Status::Idle if thread.unread => status_icon(theme.accent, Icon::Check, "Done"),
                Status::Idle => status(theme.muted).child(age),
            };
            let branch = project.and_then(|p| self.branches.get(thread.checkout.dir(&p.dir))).cloned();
            let branch_icon = match thread.checkout {
                Checkout::Project => Icon::GitBranch,
                Checkout::Worktree { .. } => Icon::GitFork,
            };
            base.flex().flex_col().gap_1().py_2()
                .child(
                    div().flex().items_center().gap_2()
                        .child(mark)
                        .child(div().flex_1().min_w_0().truncate().text_xs()
                            .text_color(theme.muted)
                            .child(project.map_or_else(|| NO_PROJECT.to_string(), |p| p.name.clone())))
                        .child(self.row_end(thread, state, cx)),
                )
                .child(self.title_label(
                    thread, div().font_weight(FontWeight::MEDIUM).text_color(theme.text),
                ))
                .child(
                    div().flex().items_center().gap_1p5().h(px(16.)).text_xs()
                        .text_color(theme.muted)
                        .child(div().flex().flex_1().min_w_0().items_center().gap_1()
                            .when_some(branch, |d, branch| {
                                d.child(assets::icon(branch_icon, 11.))
                                    .child(div().min_w_0().truncate().child(branch))
                            }))
                        .child(agent_icon(thread.agent, 13., theme.text)),
                )
        };
        div().px_2p5().pb_0p5().child(row).into_any_element()
    }

    fn remote_thread_row(&self, id: u64, cx: &mut Context<Self>) -> Div {
        let Some(thread) = self.remote_threads.get(&id) else { return div() };
        let theme = self.theme;
        let server = self.remote.read(cx);
        let selected = self.showing_remote && server.selected == Some(id);
        let host = server.name().unwrap_or("Kiln Server").to_owned();
        let mark = initials_mark(
            div().flex().flex_shrink_0().items_center().justify_center().size(px(16.)),
            &thread.project,
        );
        let title = div().id(("server-thread-title", id)).flex_1().min_w_0().truncate()
            .text_sm().child(thread.title.clone());
        let row = div().id(("server-thread", id)).rounded(px(8.)).px_2().cursor_pointer()
            .when(selected, |row| row.bg(theme.selected))
            .when(!selected, |row| row.hover(|row| row.bg(theme.hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_sidebar_thread(ThreadLocation::Server(id), window, cx);
            }));
        let age = age(thread.updated_at, now());
        let state = |color| div().flex().items_center().gap_1().flex_shrink_0().text_xs().text_color(color);
        let state_icon = |color, icon, label| state(color).child(assets::icon(icon, 12.)).child(label);
        let row = if thread.settled {
            row.flex().items_center().gap_2().h(px(30.))
                .child(mark)
                .child(title.text_color(theme.muted).tooltip(tip(
                    format!("{} · {} · {host}", thread.title, thread.project), theme,
                )))
                .child(state(theme.muted)
                    .child(div().id(("server-thread-host", id)).tooltip(tip(host, theme))
                        .child(assets::icon(Icon::Server, 11.)))
                    .child(age))
        } else {
            let state = match (thread.status, thread.awaiting_input) {
                (_, true) => state_icon(theme.warn, Icon::Hand, "Needs input"),
                (Status::Running, false) => state(theme.accent).child(working_label(id, theme, None)),
                (Status::NeedsInput, false) => state_icon(theme.warn, Icon::CircleAlert, "Needs input"),
                (Status::Paused, false) => state_icon(theme.muted, Icon::CircleStop, "Paused"),
                (Status::Stopped, false) => state_icon(theme.muted, Icon::CircleStop, "Stopped"),
                (Status::Idle, false) => state(theme.muted).child(age),
            };
            row.flex().flex_col().gap_1().py_2()
                .child(div().flex().items_center().gap_2()
                    .child(mark)
                    .child(div().id(("server-thread-project", id)).flex_1().min_w_0().truncate()
                        .text_xs().text_color(theme.muted)
                        .tooltip(tip(thread.project.clone(), theme)).child(thread.project.clone()))
                    .child(state))
                .child(title.font_weight(FontWeight::MEDIUM)
                    .tooltip(tip(thread.title.clone(), theme)))
                .child(div().flex().items_center().gap_1p5().h(px(16.)).text_xs().text_color(theme.muted)
                    .child(div().id(("server-thread-host", id)).flex().items_center().gap_1()
                        .flex_1().min_w_0().tooltip(tip(host.clone(), theme))
                        .child(assets::icon(Icon::Server, 11.))
                        .child(div().min_w_0().truncate().child(host)))
                    .child(agent_icon(thread.agent, 13., theme.text)))
        };
        div().px_2p5().pb_0p5().child(row)
    }

    /// A thread's title in its row, cut to the row's width with the whole title
    /// in a tooltip, or the field it is edited in.
    fn title_label(&self, thread: &Thread, style: Div) -> impl IntoElement {
        let id = thread.id;
        let theme = self.theme;
        let label = style.flex_1().min_w_0().text_sm();
        if self.renaming == Some(id) {
            // Clicks and drags inside the field must not select or move the row.
            return label.id(("rename", id))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .cursor_text().text_color(theme.text).child(self.rename_input.clone())
                .into_any_element();
        }
        label.id(("title", id)).truncate().tooltip(tip(thread.title.clone(), theme))
            .child(thread.title.clone()).into_any_element()
    }

    /// The end of a row: `label`, which gives way to the thread's actions while
    /// the pointer is over the row.
    fn row_end(
        &self,
        thread: &Thread,
        label: Div,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = thread.id;
        let settled = thread.settled;
        let can_settle = settled || thread.can_settle();
        let can_delete = thread.status != Status::Running;
        let mut actions = div().absolute().top_0().bottom_0().right_0().flex().items_center()
            .invisible().group_hover(ROW, |s| s.visible());
        if can_settle {
            let (icon, label) = if settled {
                (Icon::Undo2, "Unsettle")
            } else {
                (Icon::Check, "Settle")
            };
            actions = actions.child(
                self.icon_button(("settle", id), icon, label, 20.)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_settled(id, !settled, cx);
                    })),
            );
        }
        if can_delete {
            actions = actions.child(
                self.icon_button(("delete", id), Icon::Trash2, "Delete thread", 20.)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.delete_thread(id, window, cx);
                    })),
            );
        }
        let has_actions = can_settle || can_delete;
        // Wide enough for both actions, so showing them moves nothing.
        div().relative().flex().flex_shrink_0().items_center().justify_end()
            .min_w(px(40.)).h(px(16.))
            .child(label.when(has_actions, |d| d.group_hover(ROW, |s| s.invisible())))
            .child(actions)
    }

    /// The project's own icon, or else its initials.
    pub(crate) fn project_mark(&self, project: &Project) -> Div {
        let mark = div().flex().flex_shrink_0().items_center().justify_center().size(px(16.));
        match self.icons.get(&project.dir) {
            Some(icon) => mark.child(img(icon.clone()).size_full().rounded(px(4.))),
            None => initials_mark(mark, &project.name),
        }
    }

    /// A borderless square button holding one icon.
    fn icon_button(
        &self,
        id: impl Into<ElementId>,
        icon: Icon,
        label: &'static str,
        size: f32,
    ) -> Stateful<Div> {
        let theme = self.theme;
        div().id(id).flex().flex_shrink_0().items_center().justify_center().size(px(size))
            .rounded_md().text_color(theme.muted).cursor_pointer()
            .hover(|h| h.bg(theme.hover).text_color(theme.text))
            .tooltip(tip(label, theme))
            .child(assets::icon(icon, 14.))
    }
}

pub(super) fn working_label(id: u64, theme: Theme, started: Option<std::time::Instant>) -> impl IntoElement {
    let brand = Theme {
        muted: theme.accent,
        text: theme.accent.blend(theme.text.opacity(0.45)),
        ..theme
    };
    div().flex().flex_shrink_0().items_center().gap_1().whitespace_nowrap().text_color(theme.accent)
        .child(assets::icon(Icon::CircleDashed, 12.))
        .child(shimmer_label(id, "Working", brand))
        .when_some(started, |row, started| {
            row.child(div().font_family(MONO).with_animation(
                ("sidebar-working-time", id),
                Animation::new(Duration::from_secs(1)).repeat().with_max_fps(1.),
                move |label, _| {
                    let seconds = started.elapsed().as_secs();
                    let minutes = seconds / 60;
                    let elapsed = if seconds < 60 {
                        format!("{seconds}s")
                    } else if minutes < 60 {
                        format!("{minutes}m")
                    } else {
                        format!("{}h {}m", minutes / 60, minutes % 60)
                    };
                    label.child(elapsed)
                },
            ))
        })
}

pub(super) fn activity_label(
    id: u64,
    theme: Theme,
    started: Option<std::time::Instant>,
    thinking: bool,
) -> impl IntoElement {
    let label = match (thinking, started.is_some()) {
        (true, true) => "Thinking for",
        (false, true) => "Working for",
        (true, false) => "Thinking",
        (false, false) => "Working",
    };
    div().flex().items_center().gap_1p5().flex_shrink_0().whitespace_nowrap()
        .when(thinking, |row| row.child(assets::icon(Icon::Brain, 13.)))
        .child(shimmer_label(id, label, theme))
        .when_some(started, |row, started| {
            row.child(div().font_family(crate::theme::MONO).with_animation(
                ("working-time", id),
                Animation::new(Duration::from_secs(1)).repeat().with_max_fps(1.),
                move |label, _| {
                    let seconds = started.elapsed().as_secs();
                    label.child(crate::transcript::duration(seconds))
                },
            ))
        })
}

pub(super) fn compacting_label(id: u64, theme: Theme) -> impl IntoElement {
    div().flex().items_center().gap_1p5().flex_shrink_0().whitespace_nowrap()
        .child(assets::icon(Icon::FoldVertical, 13.))
        .child(shimmer_label(id, "Compacting context", theme))
}

/// Sweep light over a single shaped text run, keeping glyph positions fixed.
fn shimmer_label(id: u64, label: &'static str, theme: Theme) -> impl IntoElement {
    div().relative().text_color(theme.muted).child(label).with_animation(
        ("activity-shimmer", id),
        Animation::new(Duration::from_millis(2200)).repeat().with_max_fps(14.),
        move |text, phase| {
            let phase = (phase * 30.).floor() / 30.;
            text.child(gpui::canvas(
                move |_, window, _| {
                    let style = window.text_style();
                    let font_size = style.font_size.to_pixels(window.rem_size());
                    // A fixed number of paint strips approximates the soft light mask.
                    std::array::from_fn::<_, 12, _>(|strip| {
                        let position = (strip as f32 + 0.5) / 12.;
                        let light = (1. - (position * 2. - 1.).abs()).powf(1.6);
                        let mut run = style.to_run(label.len());
                        run.color = theme.muted.blend(theme.text.opacity(light)).into();
                        window.text_system().shape_line(label.into(), font_size, &[run], None)
                    })
                },
                move |bounds, lines, window, cx| {
                    let width = px(72.);
                    let left = bounds.left() - width + (bounds.size.width + width) * phase;
                    for (strip, line) in lines.into_iter().enumerate() {
                        let mask = gpui::Bounds::new(
                            gpui::point(left + px(strip as f32 * 6.), bounds.top()),
                            gpui::size(px(6.), bounds.size.height),
                        ).intersect(&bounds);
                        if mask.size.width <= px(0.) { continue; }
                        window.with_content_mask(Some(gpui::ContentMask { bounds: mask }), |window| {
                            let _ = line.paint(bounds.origin, bounds.size.height, gpui::TextAlign::Left, None, window, cx);
                        });
                    }
                },
            ).absolute().inset_0())
        },
    )
}

/// A project's initials on a color that stays the same for its name.
fn initials_mark(mark: Div, name: &str) -> Div {
    const COLORS: [u32; 8] = [
        0xc2255c, 0x9c36b5, 0x6741d9, 0x3b5bdb, 0x1971c2, 0x0c8599, 0x2f9e44, 0xe8590c,
    ];
    let hash = name.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b.into()));
    mark.rounded(px(4.))
        .bg(rgb(COLORS[hash as usize % COLORS.len()])).text_color(rgb(0xffffff))
        .text_size(px(8.)).font_weight(FontWeight::BOLD)
        .child(initials(name))
}

/// The first letters of the first two words, or of a single word's start.
fn initials(name: &str) -> String {
    let mut words = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let Some(first) = words.next() else {
        return String::new();
    };
    let letters: String = match words.next() {
        Some(second) => first.chars().take(1).chain(second.chars().take(1)).collect(),
        None => first.chars().take(2).collect(),
    };
    letters.to_uppercase()
}

/// The current time in Unix seconds.
pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// How long ago `then` was, in its largest whole unit; empty when unknown.
pub(super) fn age(then: u64, now: u64) -> SharedString {
    if then == 0 {
        return "".into();
    }
    let secs = now.saturating_sub(then);
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60).into(),
        3600..86_400 => format!("{}h", secs / 3600).into(),
        _ => format!("{}d", secs / 86_400).into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn age_uses_the_largest_whole_unit() {
        let now = 1_000_000;
        for (ago, shown) in [
            (0, "now"),
            (59, "now"),
            (60, "1m"),
            (3599, "59m"),
            (3600, "1h"),
            (86_399, "23h"),
            (172_800, "2d"),
        ] {
            assert_eq!(age(now - ago, now), shown, "{ago}");
        }
        assert_eq!(age(0, now), "");
        // A clock set back must not underflow.
        assert_eq!(age(now + 5, now), "now");
    }

    #[test]
    fn initials_come_from_the_words_of_a_name() {
        assert_eq!(initials("kiln"), "KI");
        assert_eq!(initials("agent-context"), "AC");
        assert_eq!(initials("my_web.app"), "MW");
        assert_eq!(initials("x"), "X");
        assert_eq!(initials("--"), "");
    }
}
