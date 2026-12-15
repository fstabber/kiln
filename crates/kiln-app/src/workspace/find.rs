//! Find in the conversation: a field over the transcript that steps through
//! every occurrence in the thread's messages, opening folded work to show one.

use super::{Entry, Workspace};
use crate::assets;
use crate::text_input::TextInput;
use crate::tooltip::tip;
use crate::transcript::find::{self, Highlight, Index, Match};
use gpui::{div, prelude::*, px, Context, Entity, Focusable, KeyDownEvent, ListOffset, Window};
use std::cell::Cell;
use std::rc::Rc;

pub(super) struct Find {
    pub(super) input: Entity<TextInput>,
    pub(super) open: bool,
    /// The thread `index` holds.
    thread: Option<u64>,
    index: Index,
    /// The folded query `matches` were found for.
    query: Rc<str>,
    matches: Vec<Match>,
    current: Option<usize>,
    /// Scroll the current occurrence into view when it is next painted.
    reveal: Rc<Cell<bool>>,
}

impl Find {
    pub(super) fn new(input: Entity<TextInput>) -> Self {
        Self {
            input,
            open: false,
            thread: None,
            index: Index::default(),
            query: "".into(),
            matches: Vec::new(),
            current: None,
            reveal: Rc::default(),
        }
    }
}

impl Workspace {
    pub(crate) fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() || self.palette.is_some() || self.settings_modal.is_some()
            || self.image_lightbox.is_some()
        {
            return;
        }
        if self.diff_has_focus(window, cx) {
            self.open_diff_find(window, cx);
            return;
        }
        self.menu = None;
        self.find.open = true;
        self.find.input.update(cx, |input, cx| input.select_everything(cx));
        window.focus(&self.find.input.focus_handle(cx), cx);
        self.refresh_find();
        if self.find.current.is_some() {
            self.reveal_match(cx);
        }
        cx.notify();
    }

    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.open = false;
        self.find.reveal.set(false);
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    /// The query was edited: show the first occurrence from where the reader is.
    pub(super) fn find_changed(&mut self, cx: &mut Context<Self>) {
        self.find.query = find::fold(self.find.input.read(cx).text()).into();
        self.find.matches = self.find.index.search(&self.find.query);
        let from = self.top_message().unwrap_or(0);
        self.find.current = (!self.find.matches.is_empty()).then(|| {
            self.find.matches.iter().position(|m| m.message >= from).unwrap_or(0)
        });
        if self.find.current.is_some() {
            self.reveal_match(cx);
        }
        cx.notify();
    }

    /// Show the occurrence `by` places on, wrapping around.
    pub(crate) fn step_find(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.find.matches.len();
        if !self.find.open || count == 0 {
            return;
        }
        let next = match self.find.current {
            Some(at) => (at as isize + by).rem_euclid(count as isize) as usize,
            None if by > 0 => 0,
            None => count - 1,
        };
        self.find.current = Some(next);
        self.reveal_match(cx);
        cx.notify();
    }

    /// Keep the results in step with the shown thread. New output updates the
    /// count and keeps the current occurrence, but never scrolls.
    pub(super) fn refresh_find(&mut self) {
        if !self.find.open {
            return;
        }
        let switched = self.find.thread != self.selected;
        if switched {
            self.find.thread = self.selected;
            self.find.index.clear();
            self.find.current = None;
        }
        let messages = self.selected.and_then(|id| self.store.thread(id)).map_or(&[][..], |t| &t.messages);
        if !self.find.index.update(messages) && !switched {
            return;
        }
        let kept = self.find.current.and_then(|at| self.find.matches.get(at)).copied();
        self.find.matches = self.find.index.search(&self.find.query);
        let count = self.find.matches.len();
        self.find.current = (count > 0).then(|| match kept {
            Some(kept) => self.find.matches.partition_point(|m| *m < kept).min(count - 1),
            None => 0,
        });
    }

    /// The first message at the top of the transcript.
    fn top_message(&self) -> Option<usize> {
        let view = self.views.get(&self.selected?)?;
        let row = view.list.logical_scroll_top().item_ix;
        view.entries[row.min(view.entries.len())..].iter().find_map(|entry| match *entry {
            Entry::Message(ix) | Entry::GroupedTool(ix) => Some(ix),
            Entry::Work { start, .. } | Entry::ToolGroup { start, .. } => Some(start),
            Entry::Activity | Entry::LiveReply => None,
        })
    }

    /// Open whatever folds the current occurrence's message and scroll to it.
    fn reveal_match(&mut self, cx: &mut Context<Self>) {
        let (Some(id), Some(m)) = (self.selected, self.find.current.and_then(|at| self.find.matches.get(at)).copied())
        else {
            return;
        };
        if self.store.thread(id).and_then(|t| t.messages.get(m.message)).is_some_and(|m| m.tool.is_some()) {
            self.open_tools.insert((id, m.message));
        }
        let shows = |entries: &[Entry]| entries.iter().position(|entry| {
            matches!(*entry, Entry::Message(ix) | Entry::GroupedTool(ix) if ix == m.message)
        });
        // Opening the work can reveal a folded tool group, which then opens too.
        let mut row = None;
        for _ in 0..3 {
            self.rebuild_transcript(id);
            self.sync_transcript(id, cx);
            let entries = self.views.get(&id).map_or_else(Vec::new, |view| view.entries.clone());
            row = shows(&entries);
            if row.is_some() {
                break;
            }
            for entry in &entries {
                match *entry {
                    Entry::Work { start, reply } if (start..=reply).contains(&m.message) => {
                        self.open_work.insert((id, start));
                    }
                    Entry::ToolGroup { start, count } if (start..start + count).contains(&m.message) => {
                        self.open_tool_groups.insert((id, start));
                    }
                    _ => {}
                }
            }
        }
        let (Some(row), Some(view)) = (row, self.views.get(&id)) else { return };
        // The row may now hold an opened tool call.
        view.list.remeasure_items(row..row + 1);
        let shown = view.list.bounds_for_item(row)
            .is_some_and(|bounds| bounds.intersects(&view.list.viewport_bounds()));
        if !shown {
            view.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
        }
        self.find.reveal.set(true);
        cx.notify();
    }

    /// What message `ix` paints for the open search, if it has occurrences.
    pub(super) fn find_highlight(&self, id: u64, ix: usize) -> Option<Highlight> {
        if !self.find.open || self.selected != Some(id) {
            return None;
        }
        let matches = &self.find.matches;
        let first = matches.partition_point(|m| m.message < ix);
        matches.get(first).filter(|m| m.message == ix)?;
        let current = self.find.current.and_then(|at| matches.get(at)).filter(|m| m.message == ix);
        let theme = self.theme;
        let list = self.views.get(&id)?.list.clone();
        let pending = self.find.reveal.clone();
        Some(Highlight {
            query: self.find.query.clone(),
            current: current.map(|m| m.nth),
            color: theme.warn.opacity(0.2).into(),
            current_color: theme.warn.opacity(0.7).into(),
            reveal: current.map(|_| -> find::Reveal {
                Rc::new(move |bounds: gpui::Bounds<gpui::Pixels>, window: &mut Window| {
                    if !pending.replace(false) {
                        return;
                    }
                    let view = list.viewport_bounds();
                    let margin = px(32.);
                    if bounds.top() < view.top() + margin || bounds.bottom() > view.bottom() - margin {
                        list.scroll_by(bounds.top() - view.top() - view.size.height / 3.);
                        window.refresh();
                    }
                })
            }),
        })
    }

    pub(super) fn find_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.find.open {
            return None;
        }
        let theme = self.theme;
        let count = self.find.matches.len();
        let status = match self.find.current {
            Some(at) => format!("{} of {count}", at + 1),
            None if self.find.query.is_empty() => String::new(),
            None => "No results".into(),
        };
        let button = |id: &'static str, icon, label: &'static str| {
            div().id(id).flex().items_center().justify_center().size(px(24.)).rounded_md()
                .text_color(theme.muted)
                .when(count > 0 || id == "find-close", |d| {
                    d.cursor_pointer().hover(|h| h.bg(theme.hover).text_color(theme.text))
                })
                .when(count == 0 && id != "find-close", |d| d.opacity(0.5))
                .tooltip(tip(label, theme))
                .child(assets::icon(icon, 14.))
        };
        let mac = cfg!(target_os = "macos");
        Some(
            div().id("find-bar").key_context("FindBar").occlude()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "escape" {
                        cx.stop_propagation();
                        if !ev.is_held {
                            this.close_find(window, cx);
                        }
                    }
                }))
                .flex().items_center().gap_1().w(px(340.)).max_w_full().h(px(36.)).pl_2p5().pr_1()
                .rounded(px(10.)).bg(theme.card).border_1().border_color(theme.border).shadow_lg()
                .text_sm()
                .child(div().flex_shrink_0().text_color(theme.muted).child(assets::icon(assets::Icon::Search, 14.)))
                .child(div().flex_1().min_w_0().child(self.find.input.clone()))
                .child(div().flex_shrink_0().text_xs().text_color(theme.muted).child(status))
                .child(button("find-previous", assets::Icon::ChevronUp,
                    if mac { "Previous · ⇧↩" } else { "Previous · Shift+Enter" })
                    .on_click(cx.listener(|this, _, _, cx| this.step_find(-1, cx))))
                .child(button("find-next", assets::Icon::ChevronDown, if mac { "Next · ↩" } else { "Next · Enter" })
                    .on_click(cx.listener(|this, _, _, cx| this.step_find(1, cx))))
                .child(button("find-close", assets::Icon::X, "Close · Esc")
                    .on_click(cx.listener(|this, _, window, cx| this.close_find(window, cx)))),
        )
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{size, TestAppContext, VisualTestContext};
    use kiln_core::{Agent, Message, Store};

    #[gpui::test]
    fn find_opens_folded_work_to_show_an_occurrence(cx: &mut TestAppContext) {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        store.thread_mut(id).unwrap().messages = vec![
            Message::user("Look for the Needle"),
            Message::tool_call("Bash", "$ rg needle\nsrc/lib.rs: needle"),
            Message::agent("Found it."),
        ];
        cx.update(|cx| {
            crate::text_input::bind_keys(cx);
            crate::commands::bind_keys(cx);
        });
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| Workspace::preview(store, window, cx));
        let workspace = window.root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.simulate_keystrokes(&format!("{modifier}-f"));
        cx.simulate_input("needle");
        cx.run_until_parked();
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.find.matches.len(), 3);
            assert_eq!(this.find.current, Some(0));
            assert!(!this.open_work.contains(&(id, 1)));
        });

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        workspace.read_with(&cx, |this, _| {
            assert_eq!(this.find.current, Some(1));
            assert!(this.open_work.contains(&(id, 1)));
            assert!(this.open_tools.contains(&(id, 1)));
            assert!(this.views[&id].entries.contains(&Entry::Message(1)));
        });

        cx.simulate_keystrokes("shift-enter shift-enter");
        workspace.read_with(&cx, |this, _| assert_eq!(this.find.current, Some(2)));

        cx.simulate_keystrokes("escape");
        workspace.read_with(&cx, |this, _| assert!(!this.find.open));
    }
}
