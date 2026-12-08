//! Undo for deleting, settling and pinning a thread, and the question asked
//! before a thread with messages is deleted.
use super::Workspace;
use crate::assets::{icon, Icon};
use crate::settings::settings_button;
use gpui::{div, prelude::*, px, rgba, Context, Div, FocusHandle, Focusable, FontWeight, KeyDownEvent, SharedString, Window};
use kiln_core::store::Removed;
use kiln_core::Status;
use std::time::Duration;

/// How long an action can be undone. A deleted thread is let go after it.
const UNDO_FOR: Duration = Duration::from_secs(5);

/// The last thread action, which the Undo notice can take back.
pub(crate) struct Undo {
    /// Tells this notice's timer from that of one it replaced.
    serial: u64,
    verb: &'static str,
    title: SharedString,
    icon: Icon,
    change: Change,
}

enum Change {
    /// The thread is out of the store; what it holds elsewhere is kept until
    /// the notice ends.
    Deleted { removed: Box<Removed>, selected: bool },
    Settled { id: u64, settled: bool, status: Status },
    /// The pinned threads before, in order.
    Pins(Vec<u64>),
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{size, TestAppContext, VisualTestContext};
    use kiln_core::{Agent, Store};

    #[gpui::test]
    fn undo_shortcut_prefers_composer_edits(cx: &mut TestAppContext) {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        let deleted = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        cx.update(|cx| {
            crate::text_input::bind_keys(cx);
            crate::commands::bind_keys(cx);
        });
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| {
            Workspace::preview(store, window, cx)
        });
        let workspace = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        workspace.update(&mut cx, |this, cx| {
            this.remove_thread(deleted, cx);
            this.input.update(cx, |input, cx| input.clear(cx));
        });
        cx.run_until_parked();

        let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        let undo = format!("{modifier}-z");
        cx.simulate_input("draft text");
        cx.simulate_keystrokes(&undo);
        workspace.read_with(&cx, |this, cx| {
            assert_eq!(this.input.read(cx).text(), "");
            assert!(this.store.thread(deleted).is_none());
        });

        cx.simulate_keystrokes(&format!("{modifier}-shift-z"));
        workspace.read_with(&cx, |this, cx| {
            assert_eq!(this.input.read(cx).text(), "draft text");
        });

        cx.simulate_keystrokes(&undo);
        cx.simulate_keystrokes(&undo);
        workspace.read_with(&cx, |this, _| {
            assert!(this.store.thread(deleted).is_some());
        });

        cx.simulate_input("new draft");
        cx.update(|window, cx| {
            workspace.update(cx, |this, cx| {
                this.remove_thread(deleted, cx);
                window.focus(&this.focus, cx);
            });
        });
        cx.simulate_keystrokes(&undo);
        workspace.read_with(&cx, |this, cx| {
            assert_eq!(this.input.read(cx).text(), "new draft");
            assert!(this.store.thread(deleted).is_some());
        });
    }
}

/// The thread a delete is waiting on the user's answer for.
pub(crate) struct ConfirmDelete {
    id: u64,
    focus: FocusHandle,
}

impl Workspace {
    /// Delete a thread with Undo, after asking first when it has messages.
    pub(crate) fn delete_thread(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread(id).filter(|t| t.status != Status::Running) else { return };
        self.menu = None;
        if thread.messages.is_empty() {
            self.remove_thread(id, cx);
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.confirm_delete = Some(ConfirmDelete { id, focus });
        cx.notify();
    }

    /// [`Workspace::delete_thread`] without a window to move the focus in.
    #[cfg(feature = "preview")]
    pub(crate) fn preview_delete(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.store.thread(id).is_some_and(|t| t.messages.is_empty()) {
            self.remove_thread(id, cx);
        } else {
            self.confirm_delete = Some(ConfirmDelete { id, focus: cx.focus_handle() });
        }
    }

    #[cfg(feature = "preview")]
    pub(crate) fn preview_confirm_delete(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let ConfirmDelete { id, .. } = self.confirm_delete.take().ok_or("confirm-delete needs the delete question")?;
        self.remove_thread(id, cx);
        Ok(())
    }

    fn cancel_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirm_delete.take().is_some() {
            window.focus(&self.input.focus_handle(cx), cx);
            cx.notify();
        }
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ConfirmDelete { id, .. }) = self.confirm_delete.take() else { return };
        window.focus(&self.input.focus_handle(cx), cx);
        self.remove_thread(id, cx);
    }

    /// Take the thread out of the sidebar, and let it go once Undo expires.
    fn remove_thread(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(removed) = self.store.take_thread(id) else { return };
        self.terminals.remove(&id);
        let selected = self.host() == Some(id);
        let title = removed.thread.title.clone().into();
        self.offer_undo("Deleted", title, Icon::Trash2, Change::Deleted { removed: Box::new(removed), selected }, cx);
        if selected {
            self.select(self.store.first_thread_id(), cx);
        } else {
            self.save();
        }
    }

    /// Offer Undo after `set_settled` changed thread `id`, which was `before`.
    pub(crate) fn offer_settle_undo(&mut self, id: u64, before: (bool, Status), cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread(id) else { return };
        let verb = if thread.settled { "Settled" } else { "Unsettled" };
        let icon = if thread.settled { Icon::Check } else { Icon::Undo2 };
        let title = thread.title.clone().into();
        let (settled, status) = before;
        self.offer_undo(verb, title, icon, Change::Settled { id, settled, status }, cx);
    }

    /// Offer Undo after thread `id` was pinned or unpinned; `before` is the
    /// pinned order until then.
    pub(crate) fn offer_pin_undo(&mut self, id: u64, before: Vec<u64>, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread(id) else { return };
        let (verb, icon) = if thread.pin.is_some() { ("Pinned", Icon::Pin) } else { ("Unpinned", Icon::PinOff) };
        let title = thread.title.clone().into();
        self.offer_undo(verb, title, icon, Change::Pins(before), cx);
    }

    fn offer_undo(&mut self, verb: &'static str, title: SharedString, icon: Icon, change: Change, cx: &mut Context<Self>) {
        self.finish_undo();
        self.undo_serial += 1;
        let serial = self.undo_serial;
        self.undo = Some(Undo { serial, verb, title, icon, change });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_FOR).await;
            let _ = this.update(cx, |this, cx| {
                if this.undo.as_ref().is_some_and(|undo| undo.serial == serial) {
                    this.finish_undo();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// End the Undo notice, letting go of a deleted thread for good.
    pub(crate) fn finish_undo(&mut self) {
        if let Some(Undo { change: Change::Deleted { removed, .. }, .. }) = self.undo.take() {
            self.forget(removed.thread.id);
        }
    }

    pub(crate) fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.undo.take() else { return };
        match undo.change {
            Change::Deleted { removed, selected } => {
                let id = removed.thread.id;
                if !self.store.put_back(*removed) {
                    // Its project was removed meanwhile.
                    self.forget(id);
                } else if selected {
                    self.select(Some(id), cx);
                }
            }
            Change::Settled { id, settled, status } => {
                if let Some(thread) = self.store.thread_mut(id) {
                    // A turn started since keeps its thread active.
                    if thread.status != Status::Running {
                        thread.settled = settled;
                        thread.status = status;
                    }
                }
            }
            Change::Pins(before) => {
                for id in self.store.pinned_ids() {
                    self.store.unpin(id);
                }
                for (place, id) in (0..).zip(before) {
                    if let Some(thread) = self.store.thread_mut(id) {
                        thread.pin = Some(place);
                    }
                }
            }
        }
        self.leave_hidden_thread(cx);
        self.save();
        cx.notify();
    }

    /// Cmd/Ctrl+Z: undo the last thread action, unless typing in a text field
    /// would expect it. An empty composer, which has the focus most of the
    /// time, does not.
    pub(crate) fn undo_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_modal.is_some() || self.palette.is_some() || self.confirm_delete.is_some() {
            return;
        }
        let in_text_field = window.context_stack().iter().any(|context| context.contains("TextInput"));
        let empty_composer = self.input.focus_handle(cx).is_focused(window) && self.input.read(cx).text().is_empty();
        if !in_text_field || empty_composer {
            self.undo(cx);
        }
    }

    /// The Undo notice, over the foot of the sidebar so it leaves the composer clear.
    pub(crate) fn undo_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let undo = self.undo.as_ref()?;
        let theme = self.theme;
        Some(
            div().absolute().bottom_2p5().left_2p5().right_2p5().child(
                div()
                    .id("thread-undo")
                    .occlude()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_3()
                    .pr_1()
                    .py_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.window)
                    .shadow_lg()
                    .text_sm()
                    .child(icon(undo.icon, 14.).flex_shrink_0().text_color(theme.muted))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .gap_1()
                            .min_w_0()
                            .child(div().flex_shrink_0().child(undo.verb))
                            .child(div().min_w_0().truncate().text_color(theme.muted).child(undo.title.clone())),
                    )
                    .child(
                        div()
                            .id("undo-thread-action")
                            .tab_index(0)
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1()
                            .rounded_md()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.accent)
                            .cursor_pointer()
                            .hover(|d| d.bg(theme.hover))
                            .tooltip(crate::tooltip::tip(crate::commands::hint("z"), theme))
                            .child("Undo")
                            .on_click(cx.listener(|this, _, _, cx| this.undo(cx))),
                    ),
            ),
        )
    }

    /// The question before a thread with messages is deleted.
    pub(crate) fn delete_dialog(&self, cx: &mut Context<Self>) -> Option<Div> {
        let confirm = self.confirm_delete.as_ref()?;
        let thread = self.store.thread(confirm.id)?;
        let theme = self.theme;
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
                        .id("delete-thread-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x00000066))
                        .occlude()
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_delete(window, cx))),
                )
                .child(
                    div()
                        .id("delete-thread-dialog")
                        .track_focus(&confirm.focus)
                        .key_context("DeleteThread")
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            match ev.keystroke.key.as_str() {
                                "escape" => this.cancel_delete(window, cx),
                                "enter" if window.focused(cx).is_some_and(|f| this.confirm_delete.as_ref().is_some_and(|c| c.focus == f)) => {
                                    this.confirm_delete(window, cx)
                                }
                                _ => return,
                            }
                            cx.stop_propagation();
                        }))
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
                                        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("Delete thread?"))
                                        .child(div().text_sm().truncate().child(thread.title.clone()))
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(theme.muted)
                                                .child("Its messages are deleted with it. Undo stays available for a few seconds."),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    settings_button("cancel-delete-thread", theme, false)
                                        .child("Cancel")
                                        .on_click(cx.listener(|this, _, window, cx| this.cancel_delete(window, cx))),
                                )
                                .child(
                                    div()
                                        .id("confirm-delete-thread")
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
                                        .child("Delete thread")
                                        .on_click(cx.listener(|this, _, window, cx| this.confirm_delete(window, cx))),
                                ),
                        ),
                ),
        )
    }
}
