//! Text cited from agent replies, waiting in the composer for the next message.

use super::Workspace;
use crate::theme::Theme;
use crate::text_input::QuoteAction;
use crate::transcript::find::Highlight;
use crate::transcript::{selection::{Selected, Selection}, Entry};
use gpui::{
    div, prelude::*, px, Context, Focusable, HighlightStyle, IntoElement, ListOffset, StyledText, Window,
};
use kiln_core::{Quote, QUOTE_COMMENT_LIMIT, QUOTE_TEXT_LIMIT};

/// A draft holds this many quotes.
const MAX_QUOTES: usize = 8;

impl Workspace {
    /// Add a selection of agent reply text to the draft, as a chip at the caret.
    pub(super) fn cite(&mut self, id: u64, selected: &Selected, window: &mut Window, cx: &mut Context<Self>) {
        let text = selected.text.trim();
        if text.is_empty() || text.chars().count() > QUOTE_TEXT_LIMIT {
            return;
        }
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.draft_quotes.len() >= MAX_QUOTES {
            self.set_attachment_error(id, Some(format!("A draft can hold up to {MAX_QUOTES} quotes.")), cx);
            return;
        }
        let next = thread.draft_quotes.iter().map(|quote| quote.id).max().unwrap_or(0) + 1;
        thread.draft_quotes.push(Quote {
            id: next, message: selected.message, text: text.to_owned(), comment: String::new(),
            prefix: selected.prefix.clone(), suffix: selected.suffix.clone(),
        });
        self.sync_quote_labels(cx);
        self.input.update(cx, |input, cx| {
            let at = input.caret().unwrap_or(input.text().len());
            input.replace_range(at..at, &format!("{} ", Quote::token(next)), cx);
        });
        if let Some(view) = self.views.get(&id) {
            view.selection.dismiss();
        }
        self.save();
        self.set_attachment_error(id, None, cx);
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Tell the composer what each chip of the shown draft says.
    pub(super) fn sync_quote_labels(&mut self, cx: &mut Context<Self>) {
        let quotes = self.selected.and_then(|id| self.store.thread(id))
            .map(|thread| thread.draft_quotes.clone()).unwrap_or_default();
        self.input.update(cx, |input, cx| input.set_quotes(quotes, cx));
    }

    /// Chips were pasted into the composer: keep their quotes in the draft.
    pub(super) fn quotes_pasted(&mut self, quotes: Vec<Quote>, cx: &mut Context<Self>) {
        if let Some(thread) = self.selected.and_then(|id| self.store.thread_mut(id)) {
            let room = MAX_QUOTES.saturating_sub(thread.draft_quotes.len());
            thread.draft_quotes.extend(quotes.into_iter().take(room));
        }
        self.sync_quote_labels(cx);
        self.save();
    }

    /// Drop quotes whose chip was deleted from the draft text.
    pub(super) fn prune_quotes(&mut self, text: &str) {
        if let Some(thread) = self.selected.and_then(|id| self.store.thread_mut(id)) {
            thread.draft_quotes.retain(|quote| text.contains(&Quote::token(quote.id)));
        }
    }

    pub(super) fn quote_action(&mut self, action: QuoteAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        match action {
            QuoteAction::Show(quote) => {
                let found = self.store.thread(id).and_then(|t| t.draft_quotes.iter().find(|q| q.id == quote)).cloned();
                if let Some(found) = found {
                    self.reveal_quote_source(id, &found, cx);
                }
            }
            QuoteAction::Comment(quote) => self.edit_quote_comment(id, quote, window, cx),
        }
    }

    /// Tab goes to the cite toolbar while one is showing.
    pub(super) fn focus_cite(&mut self, selection: &Selection, window: &mut Window, cx: &mut Context<Self>) {
        if selection.toolbar_shown() {
            window.focus(&selection.cite_focus, cx);
        } else {
            cx.propagate();
        }
    }

    /// Escape drops a selection the cite toolbar is offering. True when it did.
    pub(super) fn dismiss_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let offering = self.views.values().map(|view| &view.selection).find(|selection| {
            selection.has_selection()
                && (selection.focus.contains_focused(window, cx) || selection.cite_focus.is_focused(window))
        });
        let shown = offering.is_some();
        if let Some(selection) = offering {
            selection.dismiss();
        }
        if shown {
            window.focus(&self.input.focus_handle(cx), cx);
            cx.notify();
        }
        shown
    }

    pub(super) fn edit_quote_comment(&mut self, id: u64, quote: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_quote_comment(true, window, cx);
        let Some(found) = self.store.thread(id).and_then(|t| t.draft_quotes.iter().find(|q| q.id == quote)) else { return };
        let comment = found.comment.clone();
        self.quote_edit = Some((id, quote));
        self.quote_input.update(cx, |input, cx| input.set_text(&comment, cx));
        window.focus(&self.quote_input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Stop editing a comment, keeping it when `save` and it is not too long,
    /// and return to the composer. A comment that is too long stays open.
    pub(super) fn finish_quote_comment(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, quote)) = self.quote_edit else { return };
        if save {
            let comment = self.quote_input.read(cx).text().trim().to_owned();
            if comment.chars().count() > QUOTE_COMMENT_LIMIT {
                return;
            }
            if let Some(quote) = self.store.thread_mut(id).and_then(|t| t.draft_quotes.iter_mut().find(|q| q.id == quote)) {
                if quote.comment != comment {
                    quote.comment = comment;
                    self.save();
                    self.sync_quote_labels(cx);
                }
            }
        }
        self.quote_edit = None;
        if self.quote_input.focus_handle(cx).is_focused(window) {
            window.focus(&self.input.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Save the comment and send the message.
    pub(super) fn save_comment_and_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_quote_comment(true, window, cx);
        if self.quote_edit.is_none() {
            self.submit(false, cx);
        }
    }

    /// Scroll the conversation to the reply a quote was taken from, and mark the
    /// passage for a few seconds.
    pub(super) fn reveal_quote_source(&mut self, id: u64, quote: &Quote, cx: &mut Context<Self>) {
        const MARKED: std::time::Duration = std::time::Duration::from_secs(3);
        let ix = quote.message;
        if self.selected != Some(id) {
            return;
        }
        let lines = quote.text.lines().map(str::trim).filter(|line| !line.is_empty())
            .map(|line| std::rc::Rc::from(crate::transcript::find::fold(line))).collect();
        self.cited = Some((id, ix, lines));
        self.cited_clear = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MARKED).await;
            let _ = this.update(cx, |this, cx| {
                this.cited = None;
                cx.notify();
            });
        });
        if let Some(view) = self.views.get(&id) {
            let row = view.entries.iter().position(|entry| matches!(*entry, Entry::Message(at) if at == ix));
            if let Some(row) = row {
                view.list.remeasure_items(row..row + 1);
                view.list.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.) });
            }
        }
        cx.notify();
    }

    /// The passage of message `ix` a quote was just followed to, as highlights.
    pub(super) fn cited_marks(&self, id: u64, ix: usize) -> Vec<Highlight> {
        let Some((thread, message, lines)) = &self.cited else { return vec![] };
        if (*thread, *message) != (id, ix) {
            return vec![];
        }
        let color: gpui::Hsla = self.theme.accent.opacity(0.35).into();
        lines.iter().map(|query| Highlight { query: query.clone(), current: None, color, current_color: color, reveal: None }).collect()
    }

    /// The comment editor, above the composer card.
    pub(super) fn quote_comment_editor(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let too_long = self.quote_input.read(cx).text().chars().count() > QUOTE_COMMENT_LIMIT;
        let button = |id: &'static str| {
            div().id(id).flex().items_center().justify_center().h(px(24.)).px_2().rounded_md().text_xs().cursor_pointer()
        };
        div().id("quote-comment-editor").absolute().bottom_full().right_0().mb_2().w(px(380.)).p_2()
            .flex().flex_col().gap_2().rounded_lg().border_1().border_color(theme.border).bg(theme.card)
            .text_color(theme.text).shadow_lg()
            .child(div().px_1().py_1p5().text_sm().min_h(px(44.)).child(self.quote_input.clone()))
            .when(too_long, |d| {
                d.child(div().px_1().text_xs().text_color(theme.danger)
                    .child(format!("Comments can contain up to {} characters.", fmt_thousands(QUOTE_COMMENT_LIMIT))))
            })
            .child(div().flex().justify_end().gap_2()
                .child(button("quote-comment-cancel").border_1().border_color(theme.border)
                    .hover(|h| h.bg(theme.hover)).child("Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.finish_quote_comment(false, window, cx))))
                .child(button("quote-comment-save").bg(theme.accent).text_color(theme.on_accent)
                    .when(too_long, |d| d.opacity(0.5))
                    .child(if too_long { "Shorten comment" } else { "Save" })
                    .on_click(cx.listener(|this, _, window, cx| this.finish_quote_comment(true, window, cx)))))
    }
}

/// A quote as the transcript shows it: a card with the passage among the words
/// around it, which jumps to the reply, and the comment as text below.
pub(super) fn quote_card(
    id: u64, key: usize, quote: &Quote, theme: Theme, cx: &mut Context<Workspace>,
) -> gpui::AnyElement {
    let cited = quote.clone();
    // Runs of whitespace become one space, keeping the edges so the context abuts the passage.
    let flat = |text: &str| {
        let mut out = String::new();
        for c in text.chars() {
            if !c.is_whitespace() || !out.ends_with(' ') {
                out.push(if c.is_whitespace() { ' ' } else { c });
            }
        }
        out
    };
    let (text, mark) = if quote.prefix.is_empty() && quote.suffix.is_empty() {
        (flat(&quote.text), None)
    } else {
        let before = if quote.prefix.is_empty() { String::new() } else { format!("…{}", flat(&quote.prefix)) };
        let after = if quote.suffix.is_empty() { String::new() } else { format!("{}…", flat(&quote.suffix)) };
        let passage = flat(quote.text.trim());
        let range = before.len()..before.len() + passage.len();
        (format!("{before}{passage}{after}"), Some(range))
    };
    let styled = match mark {
        Some(range) => StyledText::new(text).with_highlights([(range, HighlightStyle {
            color: Some(theme.text.into()),
            background_color: Some(theme.text.opacity(0.12).into()),
            ..HighlightStyle::default()
        })]),
        None => StyledText::new(text),
    };
    div().flex().flex_col().gap_1p5().min_w_0()
        .child(
            div().id(("quote-card", key)).role(gpui::Role::Link).tab_index(0)
                .aria_label(format!("Go to quoted response: {}", quote.label()))
                .min_w_0().px(px(10.)).py(px(6.)).rounded_lg().bg(theme.text.opacity(0.06))
                .text_sm().text_color(theme.muted).cursor_pointer()
                .hover(|h| h.bg(theme.text.opacity(0.1)))
                .focus_visible(|s| s.border_1().border_color(theme.accent))
                .child(div().line_clamp(2).child(styled))
                    .on_click(cx.listener(move |this, _, _, cx| this.reveal_quote_source(id, &cited, cx))),
        )
        .when(!quote.comment.is_empty(), |d| d.child(div().whitespace_normal().child(quote.comment.clone())))
        .into_any_element()
}

fn fmt_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{size, TestAppContext, VisualTestContext};
    use kiln_core::{Agent, Message, Store};

    fn selected(text: &str) -> Selected {
        Selected { message: 1, text: text.into(), prefix: "First. ".into(), suffix: String::new() }
    }

    #[gpui::test]
    fn cited_text_is_sent_as_a_quote_with_its_comment(cx: &mut TestAppContext) {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        store.thread_mut(id).unwrap().messages = vec![Message::user("hi"), Message::agent("First. Second.")];
        cx.update(crate::text_input::bind_keys);
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| Workspace::preview(store, window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        window.update(&mut cx, |workspace, window, cx| {
            workspace.input.update(cx, |input, cx| input.set_text("see ", cx));
            workspace.cite(id, &selected("Second."), window, cx);
            let quote = workspace.store.thread(id).unwrap().draft_quotes[0].id;
            workspace.edit_quote_comment(id, quote, window, cx);
            workspace.quote_input.update(cx, |input, cx| input.set_text("why?", cx));
            workspace.finish_quote_comment(true, window, cx);
            assert!(!workspace.store.thread(id).unwrap().is_untouched());
            workspace.input.update(cx, |input, cx| input.replace_range(input.text().len()..input.text().len(), "because", cx));
            let thread = workspace.store.thread(id).unwrap().clone();
            let prompt = workspace.composer_prompt(&thread, cx);
            assert_eq!(prompt.body, format!("see {} because", Quote::token(quote)));
            assert_eq!(prompt.quotes[0].comment, "why?");
            assert_eq!(prompt.quotes[0].prefix, "First. ");
            // Deleting the chip's text drops the quote.
            workspace.input.update(cx, |input, cx| input.replace_text("gone", cx));
        }).unwrap();
        cx.run_until_parked();
        window.update(&mut cx, |workspace, _, cx| {
            assert!(workspace.store.thread(id).unwrap().draft_quotes.is_empty());
            workspace.clear_composer(id, cx);
        }).unwrap();
    }

    #[gpui::test]
    fn pasting_copied_chips_brings_their_quotes_back(cx: &mut TestAppContext) {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        store.thread_mut(id).unwrap().messages = vec![Message::user("hi"), Message::agent("First. Second.")];
        cx.update(crate::text_input::bind_keys);
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| Workspace::preview(store, window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        window.update(&mut cx, |workspace, window, cx| {
            workspace.cite(id, &selected("Second."), window, cx);
        }).unwrap();
        cx.run_until_parked();
        let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
        cx.simulate_keystrokes(&format!("{modifier}-a {modifier}-c"));
        window.update(&mut cx, |workspace, _, cx| {
            workspace.input.update(cx, |input, cx| input.replace_text("", cx));
        }).unwrap();
        cx.run_until_parked();
        window.update(&mut cx, |workspace, _, _| {
            assert!(workspace.store.thread(id).unwrap().draft_quotes.is_empty());
        }).unwrap();
        cx.simulate_keystrokes(&format!("{modifier}-v"));
        cx.run_until_parked();
        window.update(&mut cx, |workspace, _, cx| {
            let thread = workspace.store.thread(id).unwrap();
            assert_eq!(thread.draft_quotes.len(), 1);
            assert_eq!(thread.draft_quotes[0].text, "Second.");
            assert!(workspace.input.read(cx).text().contains(&Quote::token(thread.draft_quotes[0].id)));
        }).unwrap();
    }

    #[test]
    fn thousands_are_grouped() {
        assert_eq!(fmt_thousands(8_000), "8,000");
        assert_eq!(fmt_thousands(120), "120");
    }
}
