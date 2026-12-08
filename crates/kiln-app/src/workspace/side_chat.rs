//! Side chats. `/side`, or its alias `/btw`, starts a thread beside the one in
//! view that continues from its conversation as it stands. The parent is left
//! as it was, even while it runs. A side chat is a thread of its own, with its
//! own turns and approvals. It is shown as a tab in its parent's panel, beside
//! the parent, and is kept out of the sidebar.
use super::panel::Tab;
use super::Workspace;
use crate::tooltip::tip;
use crate::{assets, media, workspace::sidebar::now};
use gpui::{div, prelude::*, px, Context, FontWeight, IntoElement, Window};
use kiln_core::{Attachment, AttachmentContent, Prompt, Role, Status, Thread};

/// What a side chat's first turn is told, so it answers rather than carries on.
pub(super) const NOTE: &str = "<kiln-context>\nYou are in a side chat beside the main thread. \
    The main thread may still be running in the same checkout. Answer the user's messages; do not \
    continue or redo the main thread's task.\n</kiln-context>";

/// Longest transcript added to the parent's message, in bytes.
const ADDED_LIMIT: usize = 48 * 1024;

impl Workspace {
    /// The thread whose conversation fills the main pane: `id` itself, or the
    /// parent of a side chat.
    pub(super) fn host_of(&self, id: u64) -> u64 {
        self.store.thread(id).and_then(|thread| thread.side_of).unwrap_or(id)
    }

    /// The thread in the main pane, which owns the panel.
    pub(crate) fn host(&self) -> Option<u64> {
        self.selected.map(|id| self.host_of(id))
    }

    /// The side chat that `host`'s panel shows now.
    pub(super) fn visible_side_chat(&self, host: u64) -> Option<u64> {
        let panel = self.panel(host).filter(|panel| panel.open)?;
        match panel.active_tab()? {
            Tab::SideChat(id) => Some(*id),
            _ => None,
        }
    }

    /// Make side chat `id` the active tab of its parent's panel, which opens.
    pub(super) fn reveal_side_chat(&mut self, id: u64) {
        let Some(host) = self.store.thread(id).and_then(|thread| thread.side_of) else { return };
        let panel = self.panel_mut(host);
        let index = match panel.tabs.iter().position(|tab| *tab == Tab::SideChat(id)) {
            Some(index) => index,
            None => {
                panel.tabs.push(Tab::SideChat(id));
                panel.tabs.len() - 1
            }
        };
        panel.active = Some(index);
        panel.open = true;
    }

    /// Give the composer to thread `id`, one of the two panes on screen.
    pub(super) fn focus_pane(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(id) {
            return;
        }
        self.select(Some(id), cx);
        window.focus(&gpui::Focusable::focus_handle(&self.input, cx), cx);
    }

    /// Start a side chat of thread `parent` and open it in the panel, sending
    /// `prompt` there when it holds anything.
    pub(super) fn start_side_chat(&mut self, parent: u64, prompt: Prompt, cx: &mut Context<Self>) {
        match self.store.fork_side_chat(parent, now()) {
            Ok(id) => {
                self.select(Some(id), cx);
                if !prompt.is_empty() {
                    self.send(id, prompt, cx);
                }
            }
            Err(message) => self.set_attachment_error(parent, Some(message.into()), cx),
        }
    }

    /// Put the side chat in the parent's next message, as text, and go there.
    fn add_side_chat_to_parent(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(side) = self.store.thread(id) else { return };
        let Some(parent) = side.side_of else { return };
        let text = transcript(side);
        if text.is_empty() {
            return;
        }
        let attachment = Attachment {
            name: format!("{}: {}", Thread::SIDE_CHAT_TITLE, side.title),
            content: AttachmentContent::Text(text.into()),
        };
        let Some(thread) = self.store.thread_mut(parent) else { return };
        let size = attachment.stored_bytes() + thread.draft_attachments.iter().map(Attachment::stored_bytes).sum::<usize>();
        if thread.draft_attachments.len() + 1 > media::COUNT_LIMIT || size > media::TOTAL_LIMIT {
            self.set_attachment_error(id, Some("Remove attachments from the main thread's draft first.".into()), cx);
            return;
        }
        thread.draft_attachments.push(attachment);
        self.focus_pane(parent, window, cx);
        self.save();
    }

    /// Close the tab of side chat `id`. A side chat that never got a message is deleted with it.
    pub(super) fn close_side_chat(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.store.thread(id).and_then(|thread| thread.side_of) else { return };
        let Some(index) = self.panel(host).and_then(|panel| panel.tabs.iter().position(|tab| *tab == Tab::SideChat(id)))
        else {
            return;
        };
        self.close_tab(host, index, window, cx);
    }

    /// Delete a side chat that is not running, with its tab.
    fn delete_side_chat(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.store.thread(id).and_then(|thread| thread.side_of) else { return };
        if self.store.thread(id).is_none_or(|thread| thread.status == Status::Running) {
            return;
        }
        if self.selected == Some(id) {
            self.focus_pane(host, window, cx);
        }
        if self.discard(id) {
            self.save();
        }
        cx.notify();
    }

    /// Whether side chat `id` has never been written to.
    pub(super) fn side_chat_unused(&self, id: u64) -> bool {
        self.store.thread(id).is_some_and(|thread| !thread.messages.iter().any(|m| m.role == Role::User))
    }

    /// The side chat in the panel: its own bar, then its conversation and composer.
    pub(super) fn side_pane(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let Some(thread) = self.store.thread(id) else {
            return div().flex_1().into_any_element();
        };
        let header = self.side_header(thread, cx).into_any_element();
        self.thread_view(id, Some(header), window, cx)
    }

    /// The bar over a side chat: its title and the ways to use or end it.
    fn side_header(&self, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let id = thread.id;
        let used = !self.side_chat_unused(id);
        let running = thread.status == Status::Running;
        let text_button = |key: &'static str, enabled: bool| {
            div().id(key).flex().flex_shrink_0().items_center().h(px(24.)).px_2().rounded_md().text_xs()
                .text_color(if enabled { theme.text } else { theme.muted })
                .when(enabled, |d| d.cursor_pointer().hover(|h| h.bg(theme.hover)))
        };
        let icon_button = |key: &'static str, mark: assets::Icon, enabled: bool| {
            div().id(key).flex().flex_shrink_0().items_center().justify_center().size(px(24.)).rounded_md()
                .text_color(if enabled { theme.muted } else { theme.border })
                .when(enabled, |d| d.cursor_pointer().hover(|h| h.bg(theme.hover).text_color(theme.text)))
                .child(assets::icon(mark, 14.))
        };
        div().flex().flex_shrink_0().items_center().gap_1().h(px(36.)).pl_3().pr_1()
            .border_b_1().border_color(theme.border)
            .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::MEDIUM).child(thread.title.clone()))
            .child(text_button("side-add", used).child("Add to chat")
                .tooltip(tip(
                    if used { "Adds this side chat to the main thread's next message" } else { "Available after the first message" },
                    theme,
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !this.side_chat_unused(id) {
                        this.add_side_chat_to_parent(id, window, cx);
                    }
                })))
            .children(self.terminal_button(id, cx))
            .child(icon_button("side-delete", assets::Icon::Trash2, !running)
                .tooltip(tip(if running { "Stop the turn to delete this side chat" } else { "Delete side chat" }, theme))
                .on_click(cx.listener(move |this, _, window, cx| this.delete_side_chat(id, window, cx))))
            .child(icon_button("side-close", assets::Icon::X, true)
                .tooltip(tip("Close side chat", theme))
                .on_click(cx.listener(move |this, _, window, cx| this.close_side_chat(id, window, cx))))
    }

    /// The side chats of thread `parent` for its details card, oldest first.
    pub(super) fn side_chat_rows(&self, parent: u64) -> Vec<(u64, String, bool)> {
        self.store.side_chats(parent).into_iter()
            .filter_map(|id| self.store.thread(id))
            .map(|chat| (chat.id, chat.title.clone(), chat.status == Status::Running))
            .collect()
    }
}

/// What a side chat said, as plain text for the main thread to read. The end,
/// which holds its conclusions, is kept when it is too long.
fn transcript(thread: &Thread) -> String {
    let mut text = String::new();
    for message in thread.messages.iter().filter(|message| message.tool.is_none()) {
        let who = match message.role {
            Role::User => "User",
            Role::Agent => "Agent",
            Role::Notice | Role::Compaction => continue,
        };
        if message.body.trim().is_empty() {
            continue;
        }
        text.push_str(&format!("{who}: {}\n\n", message.body.trim()));
    }
    if text.len() <= ADDED_LIMIT {
        return text.trim_end().to_owned();
    }
    let start = (text.len() - ADDED_LIMIT..).find(|&at| text.is_char_boundary(at)).unwrap_or(text.len());
    format!("[earlier messages left out]\n{}", text[start..].trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{Agent, Message, Store};

    fn thread() -> Thread {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Claude, 0);
        store.thread(id).unwrap().clone()
    }

    #[test]
    fn the_transcript_keeps_the_conversation_and_drops_tool_calls() {
        let mut thread = thread();
        thread.messages.push(Message::user("why a cache?"));
        let mut call = Message::agent("ls");
        call.tool = Some("Bash".into());
        thread.messages.push(call);
        thread.messages.push(Message::notice("Goal paused"));
        thread.messages.push(Message::agent("Reads dominate."));
        assert_eq!(transcript(&thread), "User: why a cache?\n\nAgent: Reads dominate.");
    }

    #[test]
    fn a_long_transcript_keeps_its_end() {
        let mut thread = thread();
        thread.messages.push(Message::agent("a".repeat(ADDED_LIMIT)));
        thread.messages.push(Message::agent("the answer"));
        let text = transcript(&thread);
        assert!(text.starts_with("[earlier messages left out]"));
        assert!(text.ends_with("Agent: the answer"));
    }
}

#[cfg(all(test, feature = "preview"))]
mod pane_tests {
    use super::*;
    use gpui::{size, Entity, TestAppContext, VisualTestContext};
    use kiln_core::{Agent, Message, Store};

    /// A workspace showing a Claude thread with a session, and that thread's id.
    fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext, u64) {
        let mut store = Store::default();
        let parent = store.add_projectless_thread(Agent::Claude, 0);
        let thread = store.thread_mut(parent).unwrap();
        thread.messages = vec![Message::user("Add a cache"), Message::agent("Done.")];
        thread.session_id = Some("session".into());
        store.workspace.selected = Some(parent);
        cx.update(|cx| {
            crate::text_input::bind_keys(cx);
            crate::commands::bind_keys(cx);
        });
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| Workspace::preview(store, window, cx));
        let workspace = window.root(cx).unwrap();
        let cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        (workspace, cx, parent)
    }

    #[gpui::test]
    fn a_side_chat_opens_beside_its_parent_and_takes_the_composer(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        cx.run_until_parked();
        workspace.read_with(&cx, |this, _| {
            let side = this.store.side_chats(parent)[0];
            assert_eq!(this.selected, Some(side));
            assert_eq!((this.host(), this.visible_side_chat(parent)), (Some(parent), Some(side)));
            assert_eq!(this.shown_threads(), vec![parent, side]);
            assert_eq!(this.panel(parent).unwrap().tabs, vec![Tab::SideChat(side)]);
            assert!(this.views.contains_key(&parent) && this.views.contains_key(&side));
        });
    }

    #[gpui::test]
    fn the_composer_moves_between_the_panes_without_closing_either(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        let side = workspace.read_with(&cx, |this, _| this.store.side_chats(parent)[0]);
        workspace.update_in(&mut cx, |this, window, cx| this.focus_pane(parent, window, cx));
        cx.run_until_parked();
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.selected, Some(parent));
            assert_eq!(this.visible_side_chat(parent), Some(side));
            // An empty side chat that lost the composer is still there.
            assert!(this.store.thread(side).is_some());
        });
        workspace.update_in(&mut cx, |this, window, cx| this.focus_pane(side, window, cx));
        workspace.read_with(&cx, |this, _| assert_eq!(this.selected, Some(side)));
    }

    #[gpui::test]
    fn each_pane_keeps_its_own_draft(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        let side = workspace.read_with(&cx, |this, _| this.store.side_chats(parent)[0]);
        cx.simulate_input("side question");
        workspace.update_in(&mut cx, |this, window, cx| this.focus_pane(parent, window, cx));
        cx.simulate_input("main note");
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.store.thread(side).unwrap().draft, "side question");
            assert_eq!(this.store.thread(parent).unwrap().draft, "main note");
        });
    }

    #[gpui::test]
    fn closing_an_unused_side_chat_deletes_it_and_a_used_one_stays(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        let unused = workspace.read_with(&cx, |this, _| this.store.side_chats(parent)[0]);
        workspace.update_in(&mut cx, |this, window, cx| this.close_side_chat(unused, window, cx));
        workspace.read_with(&cx, |this, _| {
            assert!(this.store.thread(unused).is_none());
            assert!(this.panel(parent).unwrap().tabs.is_empty());
            assert_eq!(this.selected, Some(parent));
        });

        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        let used = workspace.read_with(&cx, |this, _| this.store.side_chats(parent)[0]);
        workspace.update(&mut cx, |this, _| {
            this.store.thread_mut(used).unwrap().messages.push(Message::user("why?"));
        });
        workspace.update_in(&mut cx, |this, window, cx| this.close_side_chat(used, window, cx));
        workspace.read_with(&cx, |this, _| {
            assert!(this.store.thread(used).is_some());
            assert!(this.panel(parent).unwrap().tabs.is_empty());
            assert_eq!(this.selected, Some(parent));
            assert_eq!(this.shown_threads(), vec![parent]);
            // It is still listed for the details card, and reopening restores the tab.
            assert_eq!(this.side_chat_rows(parent).len(), 1);
        });
        workspace.update(&mut cx, |this, cx| this.reopen_closed_tab(cx));
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.visible_side_chat(parent), Some(used));
            assert_eq!(this.selected, Some(used));
        });
    }

    #[gpui::test]
    fn another_tab_takes_the_composer_back_to_the_main_thread(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        workspace.update(&mut cx, |this, cx| this.open_tab(parent, Tab::Changes, cx));
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.selected, Some(parent));
            assert_eq!(this.visible_side_chat(parent), None);
            assert_eq!(this.shown_threads(), vec![parent]);
        });
        // Choosing the side chat's tab again gives it the composer.
        workspace.update(&mut cx, |this, cx| this.activate_tab(parent, 0, cx));
        workspace.read_with(&cx, |this, _| {
            let side = this.store.side_chats(parent)[0];
            assert_eq!(this.selected, Some(side));
        });
    }

    #[gpui::test]
    fn hiding_the_panel_returns_the_composer_to_the_main_thread(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        workspace.update(&mut cx, |this, cx| this.toggle_panel(cx));
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.selected, Some(parent));
            assert_eq!(this.shown_threads(), vec![parent]);
        });
    }

    #[gpui::test]
    fn the_side_chat_tab_is_saved_with_the_layout(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        workspace.read_with(&cx, |this, _| {
            let side = this.store.side_chats(parent)[0];
            let saved = super::super::panel::snapshot(this.host(), &this.panels, &this.store);
            // The main thread is what a restart selects; its panel still holds the tab.
            assert_eq!(saved.selected, Some(parent));
            assert!(matches!(saved.panels[&parent].tabs[..], [kiln_core::store::SavedTab::SideChat(id)] if id == side));
        });
    }

    #[gpui::test]
    fn a_side_chat_cannot_start_another(cx: &mut TestAppContext) {
        let (workspace, mut cx, parent) = open(cx);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(parent, Prompt::default(), cx));
        let side = workspace.read_with(&cx, |this, _| this.store.side_chats(parent)[0]);
        workspace.update(&mut cx, |this, cx| this.start_side_chat(side, Prompt::default(), cx));
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.store.side_chats(parent).len(), 1);
            assert_eq!(this.store.side_chats(side).len(), 0);
        });
    }
}
