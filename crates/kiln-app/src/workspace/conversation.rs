use super::{agent_icon, centered, Workspace, TRANSCRIPT_PADDING};
use crate::theme::MONO;
use crate::tooltip::tip;
use crate::transcript::{self, markdown, selection, shell, Entry};
use crate::{assets, media, visualization};
use chrono::{Local, TimeZone};
use gpui::{
    div, prelude::*, px, relative, transparent_black, Context, Div, IntoElement, ListAlignment, ListState,
    SharedString, Window,
};
use std::collections::HashMap;
use std::rc::Rc;
use kiln_core::checkout::{self, Checkout};
use kiln_core::{title, Agent, AttachmentContent, Detail, Part, Quote, Role, Status};

/// One thread's transcript as it is shown: the virtual list over its rows, and
/// what is kept so frames do not redo work.
pub(super) struct View {
    /// Virtualized list over `entries`. It follows new output until the user
    /// scrolls up.
    pub(super) list: ListState,
    /// The conversation's rows, in the order shown.
    pub(super) entries: Vec<Entry>,
    /// Message count and whether a turn was running when `entries` was built;
    /// `None` forces a rebuild.
    pub(super) built: Option<(usize, bool, Detail, bool)>,
    /// Parsed replies by message index, so frames do not reparse.
    parsed: HashMap<usize, Rc<[markdown::Block]>>,
    reply_images: HashMap<usize, Vec<(String, media::Picture)>>,
    /// Syntax spans for expanded shell commands.
    shell_highlights: HashMap<usize, Option<Vec<shell::Span>>>,
    pub(super) selection: Rc<selection::Selection>,
}

impl View {
    fn new(cx: &mut gpui::App) -> Self {
        Self {
            list: ListState::new(0, ListAlignment::Bottom, px(400.)),
            entries: Vec::new(),
            built: None,
            parsed: HashMap::new(),
            reply_images: HashMap::new(),
            shell_highlights: HashMap::new(),
            selection: Rc::new(selection::Selection::new(cx)),
        }
    }
}

impl Workspace {
    /// Bring the transcript of each thread on screen up to date, and let go of
    /// the others. A thread shown anew starts at its latest message.
    pub(super) fn sync_transcripts(&mut self, cx: &mut Context<Self>) {
        let shown = self.shown_threads();
        self.views.retain(|id, _| shown.contains(id));
        for id in shown {
            self.sync_transcript(id, cx);
        }
    }

    /// The threads whose transcripts are on screen.
    pub(super) fn shown_threads(&self) -> Vec<u64> {
        let Some(host) = self.host() else { return vec![] };
        let mut shown = vec![host];
        shown.extend(self.visible_side_chat(host));
        shown
    }

    /// Make the rows of thread `id` follow its messages.
    pub(super) fn sync_transcript(&mut self, id: u64, cx: &mut Context<Self>) {
        let thread = self.store.thread(id);
        let mode = self.store.settings.detail;
        let searching = self.find.open;
        let built = thread.map_or((0, false, mode, searching), |t| (t.messages.len(), t.status == Status::Running, mode, searching));
        let fresh = !self.views.contains_key(&id);
        if !fresh && self.views[&id].built == Some(built) {
            return;
        }
        let entries = thread.map_or_else(Vec::new, |t| {
            transcript::entries_with(
                &t.messages,
                built.1,
                transcript::Filter { detail: mode, reveal_all: searching },
                |at| self.open_work.contains(&(t.id, at)),
                |at| self.open_tool_groups.contains(&(t.id, at)),
            )
        });
        if fresh {
            self.views.insert(id, View::new(cx));
        }
        let view = self.views.get_mut(&id).expect("the view was just made");
        if fresh {
            view.list.reset(entries.len());
        } else {
            let same = |(a, b): &(&Entry, &Entry)| match (a, b) {
                // A running group can grow without moving the existing rows.
                (Entry::ToolGroup { start: a, .. }, Entry::ToolGroup { start: b, .. }) => a == b,
                _ => a == b,
            };
            let head = view.entries.iter().zip(&entries).take_while(same).count();
            let tail = view.entries[head..].iter().rev()
                .zip(entries[head..].iter().rev())
                .take_while(same)
                .count();
            let old = head..view.entries.len() - tail;
            let new = entries.len() - tail - head;
            if !old.is_empty() || new > 0 {
                view.list.splice(old, new);
            }
        }
        view.entries = entries;
        view.built = Some(built);
    }

    /// Have the rows of thread `id` rebuilt, keeping the scroll position.
    pub(super) fn rebuild_transcript(&mut self, id: u64) {
        if let Some(view) = self.views.get_mut(&id) {
            view.built = None;
        }
    }

    /// Expand or collapse the work starting at message `at`.
    fn toggle_work(&mut self, id: u64, at: usize, cx: &mut Context<Self>) {
        if !self.open_work.remove(&(id, at)) {
            self.open_work.insert((id, at));
        }
        self.anchor_transcript(id);
        self.rebuild_transcript(id);
        cx.notify();
    }

    /// Keep a disclosure header in view when opening it in a bottom-aligned list.
    fn anchor_transcript(&self, id: u64) {
        let Some(view) = self.views.get(&id) else { return };
        if view.list.logical_scroll_top().item_ix >= view.list.item_count() {
            let height = view.list.viewport_bounds().size.height;
            view.list.scroll_by(px(TRANSCRIPT_PADDING * 2.) - height);
        }
    }

    pub(super) fn entry(&mut self, id: u64, row: usize, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.views.get(&id).and_then(|view| view.entries.get(row)) {
            Some(&Entry::Message(ix)) => self.message(id, ix, false, window, cx),
            Some(&Entry::GroupedTool(ix)) => self.message(id, ix, true, window, cx),
            Some(&Entry::ToolGroup { start, count }) => self.tool_group_row(id, start, count, cx),
            Some(&Entry::Work { start, .. }) => self.work_row(id, start, cx),
            Some(&Entry::Activity) => self.turn_activity(id, cx).into_any_element(),
            Some(&Entry::LiveReply) => self.live_reply(id, window, cx).into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn tool_group_row(&self, id: u64, start: usize, count: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme;
        let open = self.open_tool_groups.contains(&(id, start));
        let chevron = if open { assets::Icon::ChevronDown } else { assets::Icon::ChevronRight };
        centered(
            div().id(("tool-group", start)).flex().items_center().gap_2().px_3().py_1p5()
                .rounded(px(6.))
                .text_xs().text_color(theme.muted).cursor_pointer()
                .hover(|h| h.bg(theme.hover))
                .child(assets::icon(chevron, 12.))
                .child(div().child(format!("{count} tool calls")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.open_tool_groups.remove(&(id, start)) {
                        this.open_tool_groups.insert((id, start));
                    }
                    this.anchor_transcript(id);
                    this.rebuild_transcript(id);
                    cx.notify();
                })),
        )
        .px_6().py_0p5().into_any_element()
    }

    /// Stands for what the agent did before it replied; a click shows or hides
    /// it. Shows how long that took.
    fn work_row(&self, id: u64, start: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme;
        let messages = self.store.thread(id).map_or(&[][..], |t| &t.messages);
        // The user message the work answers is the one just before it.
        let ran = start.checked_sub(1).and_then(|i| messages.get(i)).map_or(0, |m| m.worked_ms);
        let chevron = if self.open_work.contains(&(id, start)) {
            assets::Icon::ChevronDown
        } else {
            assets::Icon::ChevronRight
        };
        // Pulled left by its padding, so the title lines up with the reply.
        let button = div().id(("work", start)).flex().items_center().gap_1().ml(px(-6.))
            .px_1p5().py_0p5().rounded_md().cursor_pointer()
            .hover(|h| h.bg(theme.hover).text_color(theme.text))
            .child(assets::icon(assets::Icon::Clock, 13.))
            .child(transcript::worked(ran))
            .child(assets::icon(chevron, 13.))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_work(id, start, cx)));
        centered(
            div().flex().flex_col().w_full().gap_1p5().text_xs().text_color(theme.muted)
                .child(div().flex().child(button)),
        )
        .px_6()
        .py_1p5()
        .into_any_element()
    }

    fn message(&mut self, id: u64, ix: usize, grouped: bool, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = self.theme;
        let Some(m) = self.store.thread(id).and_then(|t| t.messages.get(ix)) else {
            return div().into_any_element();
        };
        let paused_notice = self.store.thread(id).is_some_and(|t|
            t.status == Status::Paused && ix + 1 == t.messages.len() && m.role == Role::Notice);
        let body = div().min_w_0().text_sm().line_height(relative(1.55));
        let root = m.checkout_dir.clone().or_else(|| self.checkout_dir(id));
        let scratch_dir = self.scratch_dir(id);
        let Some(selected) = self.views.get(&id).map(|view| view.selection.clone()) else {
            return div().into_any_element();
        };
        let mut document = selection::Document::new(selected, ix);
        document.highlight(self.find_highlight(id, ix));
        document.mark(self.cited_marks(id, ix));
        let content = match (&m.tool, m.role) {
            (Some(name), _) => {
                if shell::is_shell(name) && self.open_tools.contains(&(id, ix)) {
                    if let Some(view) = self.views.get_mut(&id) {
                        view.shell_highlights.entry(ix).or_insert_with(|| {
                            shell::highlights(name, &m.body, m.command_bytes)
                        });
                    }
                }
                self.tool_call(id, ix, name, &m.body, &mut document, cx).into_any_element()
            }
            (None, Role::User) => {
                let bubble = body.max_w(px(560.)).px_3p5().py_2().rounded(px(18.))
                    .bg(theme.fill).text_color(theme.text);
                // Each quote sits as a card where its chip was in the composer.
                let mut bubble = bubble;
                if m.quotes.is_empty() {
                    if !m.body.is_empty() {
                        bubble = bubble.child(markdown::render_user(&m.body, theme, root.as_deref(), &scratch_dir, &mut document, window, cx));
                    }
                } else {
                    for (i, part) in Quote::parts(&m.body, &m.quotes).into_iter().enumerate() {
                        match part {
                            Part::Text(text) if text.trim().is_empty() => {}
                            Part::Text(text) => {
                                bubble = bubble.child(markdown::render_user(text.trim(), theme, root.as_deref(), &scratch_dir, &mut document, window, cx));
                            }
                            Part::Quote(quote) => {
                                bubble = bubble.child(div().my_1().child(super::quotes::quote_card(id, ix * 100 + i, quote, theme, cx)));
                            }
                        }
                    }
                }
                let (images, files): (Vec<_>, Vec<_>) = m.attachments.iter().enumerate()
                    .partition(|(_, attachment)| matches!(attachment.content, AttachmentContent::Image { .. }));
                let has_bubble = !m.body.is_empty() || !m.quotes.is_empty() || !files.is_empty();
                let standalone = !has_bubble && images.len() == 1;
                let bubble = bubble.when(!files.is_empty(), |d| {
                    d.child(div().flex().flex_wrap().gap_1().children(files.into_iter().map(|(i, attachment)| {
                        media::attachment_button(format!("sent-{ix}-{i}"), attachment, theme)
                    })))
                });
                div().flex().justify_end()
                    .child(div().min_w_0().flex().flex_col().items_end().gap_2()
                        .when(!images.is_empty(), |d| {
                            d.child(div().flex().flex_wrap().justify_end().gap_2().min_w_0()
                                .max_w(px(if standalone { 320. } else { 210. }))
                                .children(images.into_iter().map(|(i, attachment)| {
                                    media::AttachmentTile::sent(format!("sent-image-{ix}-{i}"), attachment, theme, standalone)
                                })))
                        })
                        .when(has_bubble, |d| d.child(bubble.when(!m.body.is_empty(), |body| {
                            self.with_message_copy(body, id, ix, Role::User, cx)
                        }))))
                    .into_any_element()
            }
            (None, Role::Agent) => {
                let Some(view) = self.views.get_mut(&id) else { return div().into_any_element() };
                let blocks = view.parsed.entry(ix).or_insert_with(|| markdown::parse_at(&m.body, root.as_deref()).into());
                let images = view.reply_images.entry(ix).or_insert_with(|| {
                    m.attachments.iter().filter_map(|attachment| match &attachment.content {
                        AttachmentContent::Image { base64, .. } => {
                            Some((attachment.name.clone(), media::Picture::embedded(base64.clone())))
                        }
                        AttachmentContent::Text(_) | AttachmentContent::Document { .. }
                        | AttachmentContent::Visualization { .. } => None,
                    }).collect()
                });
                document.citable(theme, cx.listener(move |this, selected: &selection::Selected, window, cx| {
                    this.cite(id, selected, window, cx);
                }));
                let reply = body.when(!blocks.is_empty(), |d| {
                    d.child(markdown::render(blocks, theme, root.as_deref(), &scratch_dir, &mut document, window, cx))
                })
                    .children(images.iter().enumerate().map(|(i, (name, picture))| {
                        media::inline(picture.clone(), name.clone(), format!("reply-image-{ix}-{i}").into(), theme)
                    }))
                    .children(m.attachments.iter().enumerate().filter_map(|(i, attachment)| {
                        let AttachmentContent::Visualization { html, preview, dark_preview } = &attachment.content else { return None };
                        Some(visualization::inline(
                            format!("visualization-{ix}-{i}"), attachment.name.clone(), html.clone(), preview, theme,
                            dark_preview.as_ref(),
                        ))
                    }));
                reply.when(!m.body.is_empty(), |body| self.with_message_copy(body, id, ix, Role::Agent, cx))
                    .into_any_element()
            }
            (None, Role::Notice) => {
                let (summary, details) = m.body.split_once('\n').unwrap_or((&m.body, ""));
                let summary_content = if let Some((from, from_model, to, to_model)) = model_switch(summary) {
                    div().flex().flex_wrap().items_center().justify_center().gap_1()
                        .child(document.plain("Switched from"))
                        .child(div().flex().items_center().gap_1()
                            .child(div().relative().top(px(-1.)).flex().items_center().justify_center().h(px(20.))
                                .child(agent_icon(from, 12., theme.muted)))
                            .child(document.plain(format!("{} · {from_model}", from.name()))))
                        .child(document.plain("to"))
                        .child(div().flex().items_center().gap_1()
                            .child(div().relative().top(px(-1.)).flex().items_center().justify_center().h(px(20.))
                                .child(agent_icon(to, 12., theme.muted)))
                            .child(document.plain(format!("{} · {to_model}", to.name()))))
                        .into_any_element()
                } else {
                    div().child(document.plain(summary.to_owned())).into_any_element()
                };
                let rule = || div().flex_1().h(px(1.)).bg(theme.border);
                body.w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1p5()
                    .py_2()
                    .text_xs()
                    .text_center()
                    .text_color(theme.muted)
                    .child(
                        div()
                            .max_w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .w_full()
                            .child(rule())
                            .child(
                                div()
                                    .relative().top(px(-1.)).flex().flex_shrink_0().items_center().justify_center().h(px(20.))
                                    .child(assets::icon(notice_icon(&m.body), 12.)),
                            )
                            .child(div().min_w_0().child(summary_content))
                            .child(rule()),
                    )
                    .when(paused_notice, |d| d.child(self.resume_button(id, true, cx).id("resume-paused")))
                    .when(!details.is_empty(), |d| {
                        d.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .text_size(px(11.))
                                .child(document.plain(details.to_owned())),
                        )
                    })
                    .into_any_element()
            }
            // A rule across the column: what came before it is now a summary.
            (None, Role::Compaction) => {
                let rule = || div().flex_1().h(px(1.)).bg(theme.border);
                body.flex().items_center().gap_3().text_xs().text_color(theme.muted)
                    .child(rule())
                    .child(div().flex().flex_shrink_0().items_center().gap_1p5()
                        .child(assets::icon(assets::Icon::FoldVertical, 13.))
                        .child(document.plain(m.body.clone())))
                    .child(rule())
                    .into_any_element()
            }
        };
        let user = m.role == Role::User && m.tool.is_none();
        let timestamp = (m.tool.is_none() && matches!(m.role, Role::User | Role::Agent) && m.at > 0)
            .then(|| i64::try_from(m.at).ok().and_then(|at| Local.timestamp_opt(at, 0).single()))
            .flatten().map(|at| transcript::clock(at, Local::now()));
        let content = div().flex().flex_col().min_w_0().gap_1p5().child(content)
            .when_some(timestamp, |d, time| {
                d.child(div().text_size(px(11.)).line_height(relative(1.3)).text_color(theme.muted)
                    .when(user, |d| d.self_end().pr_2())
                    .child(time))
            });
        let body = centered(div().when(grouped, |d| d.pl_5()).child(content)).px_6()
            .when(user, |d| d.pt(px(if ix == 0 { 8. } else { 28. })).pb(px(20.)))
            .when(!user && m.tool.is_some(), |d| d.py_0p5())
            .when(!user && m.tool.is_none(), |d| d.py_2());
        document.render(body, theme.accent.opacity(0.3).into()).into_any_element()
    }

    fn with_message_copy(&self, body: Div, id: u64, ix: usize, role: Role, cx: &Context<Self>) -> Div {
        const GROUP: &str = "message-copy";
        const GUTTER: f32 = 24.;
        let theme = self.theme;
        let copy_id: SharedString = format!("copy-message-{id}-{ix}").into();
        let copied = self.views.get(&id).is_some_and(|view| view.selection.copied(&copy_id));
        // Use the transcript's side padding for the button. The group also
        // covers the gutter, so moving onto the button keeps it visible.
        div().relative().group(GROUP).min_w_0().pr(px(GUTTER)).mr(px(-GUTTER))
            .child(body)
            .child(
                div().id(copy_id.clone()).tab_index(0)
                    .role(gpui::Role::Button).aria_label(if copied { "Copied" } else { "Copy message" })
                    .absolute().top_0().right_0().size(px(GUTTER))
                    // Align with the first line inside the sent bubble's padding.
                    .when(role == Role::User, |d| d.top_2())
                    .flex().items_center().justify_center()
                    .rounded_md().border_1().border_color(transparent_black())
                    .text_color(theme.muted).cursor_pointer().opacity(if copied { 1. } else { 0. })
                    .group_hover(GROUP, |s| s.opacity(1.))
                    .focus_visible(|s| s.opacity(1.).border_color(theme.accent))
                    .hover(|s| s.bg(theme.hover).text_color(theme.text))
                    .active(|s| s.bg(theme.selected))
                    .tooltip(tip(if copied { "Copied" } else { "Copy" }, theme))
                    .child(assets::icon(if copied { assets::Icon::Check } else { assets::Icon::Copy }, 14.)
                        .when(copied, |d| d.text_color(theme.ok)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let message = this.store.thread(id).and_then(|t| t.messages.get(ix))
                            .filter(|m| m.tool.is_none() && matches!(m.role, Role::User | Role::Agent));
                        if let Some(message) = message {
                            let text = kiln_core::Quote::plain_text(&message.body, &message.quotes);
                            if let Some(view) = this.views.get(&id) {
                                view.selection.copy_text(copy_id.clone(), &text, window, cx);
                            }
                        }
                    })),
            )
    }

    fn tool_call(
        &self,
        id: u64,
        ix: usize,
        name: &str,
        input: &str,
        document: &mut selection::Document,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let open = self.open_tools.contains(&(id, ix));
        let preview = input.lines().next().unwrap_or_default().trim();
        let chevron = if open { assets::Icon::ChevronDown } else { assets::Icon::ChevronRight };
        let header = div().flex().items_center().gap_2().min_w_0().px_2().py_1p5().rounded(px(6.)).text_xs()
            .child(assets::icon(tool_icon(name), 13.))
            .child(div().flex_shrink_0().child(name.to_string()))
            .child(div().flex_1().min_w_0().truncate().font_family(MONO)
                .when(!open && !preview.is_empty(), |d| {
                    let mut chars = preview.chars();
                    let mut summary: String = chars.by_ref().take(120).collect();
                    if chars.next().is_some() {
                        summary.push('…');
                    }
                    d.child(summary)
                }));
        let header = if input.is_empty() {
            header.into_any_element()
        } else {
            header.id(("tool", ix))
                .cursor_pointer().hover(|h| h.bg(theme.hover))
                .child(assets::icon(chevron, 13.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.open_tools.remove(&(id, ix)) {
                        this.open_tools.insert((id, ix));
                    }
                    this.anchor_transcript(id);
                    if let Some(view) = this.views.get(&id) {
                        if let Some(row) = view.entries.iter().position(|entry| {
                            matches!(*entry, Entry::Message(index) | Entry::GroupedTool(index) if index == ix)
                        }) {
                            view.list.remeasure_items(row..row + 1);
                        }
                    }
                    cx.notify();
                }))
                .into_any_element()
        };
        div().flex().flex_col().w_full().min_w_0()
            .text_color(theme.muted)
            .child(header)
            .when(open, |d| {
                let details = div().ml(px(14.)).pl_4().pr_2().py_2().mb_2().border_l_1().border_color(theme.border)
                    .font_family(MONO).text_xs().line_height(relative(1.6))
                    .text_color(theme.text);
                let details = match self.views.get(&id).and_then(|view| view.shell_highlights.get(&ix)).and_then(Option::as_deref) {
                    Some(spans) => {
                        let styled = shell::render(input, spans, theme);
                        document.track(input.to_owned().into(), &styled, Vec::new());
                        details.child(styled)
                    }
                    None => details.child(document.plain(input.to_owned())),
                };
                d.child(details)
            })
    }

    fn turn_activity(&self, id: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let label = if self.is_stopping(id) {
            div().flex().items_center().gap_2().child(assets::icon(assets::Icon::CircleStop, 13.)).child("Stopping…")
        } else if self.has_live_question(id) {
            div().flex().items_center().gap_2().text_color(theme.accent).child(assets::icon(assets::Icon::MessageCircleQuestionMark, 13.)).child("Waiting for your answer")
        } else if self.has_live_approval(id) {
            div().flex().items_center().gap_2().text_color(theme.warn).child(assets::icon(assets::Icon::ShieldCheck, 13.)).child("Waiting for approval")
        } else if let Some(label) = self.turns.get(&id).and_then(|turn| turn.recovery.label()) {
            div().text_color(theme.warn).child(label)
        } else if self.turns.get(&id).is_some_and(|turn| turn.compacting) {
            div().child(super::sidebar::compacting_label(id, theme))
        } else if let Some(turn) = self.turns.get(&id).filter(|turn| turn.idle && !turn.background.is_empty()) {
            let count = turn.background.len();
            let noun = if count == 1 { "command" } else { "commands" };
            div().flex().items_center().gap_2().child(assets::icon(assets::Icon::Clock, 13.))
                .child(format!("Waiting for {count} background {noun}"))
        } else {
            let turn = self.turns.get(&id);
            let thinking = turn.is_none_or(|turn| turn.stream.shown == 0 && !turn.produced);
            div().child(super::sidebar::activity_label(id, theme, turn.map(|turn| turn.started), thinking))
        };
        let tasks = self.turns.get(&id).map_or(&[][..], |turn| &turn.background[..]);
        let list = div().flex().flex_col().mt_2().rounded(px(6.)).border_1().border_color(theme.border)
            .children(tasks.iter().enumerate().map(|(ix, task)| {
                let toggle_id = task.id.clone();
                let stop_id = task.id.clone();
                let open = self.open_background.contains(&(id, task.id.clone()));
                let chevron = if open { assets::Icon::ChevronDown } else { assets::Icon::ChevronRight };
                // What it has printed lately, so a server or watcher can be seen working.
                let mut shown = task.output.trim_end().lines().rev().take(60).collect::<Vec<_>>();
                shown.reverse();
                let shown = shown.join("\n");
                div().flex().flex_col()
                    .when(ix > 0, |row| row.border_t_1().border_color(theme.border))
                    .child(
                        div().flex().items_center().gap_2().px_2().py_1p5()
                            .child(
                                div().id(("background-task", ix)).flex_1().min_w_0().flex().items_center().gap_2()
                                    .cursor_pointer().hover(|h| h.text_color(theme.text))
                                    .child(assets::icon(chevron, 12.))
                                    .child(assets::icon(assets::Icon::Terminal, 12.))
                                    .child(div().flex_1().min_w_0().truncate().font_family(MONO).child(task.description.clone()))
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_background(id, &toggle_id, cx))),
                            )
                            .when(task.stoppable, |row| {
                                row.child(
                                    div().id(("stop-background", ix)).flex().items_center().gap_1().px_1p5().py_0p5()
                                        .rounded_md().cursor_pointer().hover(|h| h.bg(theme.hover).text_color(theme.text))
                                        .child(assets::icon(assets::Icon::CircleStop, 12.))
                                        .child("Stop")
                                        .on_click(cx.listener(move |this, _, _, cx| this.stop_background(id, &stop_id, cx))),
                                )
                            }),
                    )
                    .when(open, |column| {
                        column.child(
                            div().id(("background-output", ix)).max_h(px(220.)).overflow_y_scroll()
                                .border_t_1().border_color(theme.border).px_3().py_2()
                                .font_family(MONO).line_height(relative(1.5))
                                .when(shown.is_empty(), |d| d.italic().child("No output yet"))
                                .when(!shown.is_empty(), |d| d.text_color(theme.text).child(shown)),
                        )
                    })
            }));
        centered(div().text_xs().text_color(theme.muted).child(label).child(list)).px_6().py_1p5()
    }

    fn live_reply(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        // The streamed reply takes the index its whole message will have.
        let (key, checkout) = self.store.thread(id)
            .map_or((0, Checkout::Project), |t| (t.messages.len(), t.checkout.clone()));
        let root = self.checkout_dir(id);
        let projectless = self.store.project_of(id).is_none();
        let streamed = self.turns.get_mut(&id).filter(|turn| turn.stream.shown > 0).map(|turn| {
            let stream = &mut turn.stream;
            stream.blocks.get_or_insert_with(|| {
                markdown::parse_at(&shown_reply(&stream.text[..stream.shown], &checkout, projectless), root.as_deref()).into()
            }).clone()
        });
        let selected = self.views.get(&id).map(|view| view.selection.clone());
        let mut document = selection::Document::new(selected.unwrap_or_else(|| Rc::new(selection::Selection::new(cx))), key);
        let content = div().flex().flex_col().w_full()
            .when_some(streamed, |d, blocks| {
                d.child(centered(div().min_w_0().text_sm().line_height(relative(1.55))
                    .child(markdown::render(&blocks, theme, root.as_deref(), &self.scratch_dir(id), &mut document, window, cx)))
                    .px_6().py_1p5())
            });
        document.render(content, theme.accent.opacity(0.3).into())
    }
}

fn model_switch(summary: &str) -> Option<(Agent, &str, Agent, &str)> {
    let (from, to) = summary.strip_prefix("Switched from ")?.split_once(" to ")?;
    let (from_agent, from_model) = from.split_once(" · ")?;
    let (to_agent, to_model) = to.split_once(" · ")?;
    let find = |name| Agent::available().into_iter().find(|agent| agent.name() == name);
    Some((find(from_agent)?, from_model, find(to_agent)?, to_model))
}

/// Provider notices are free text; unknown messages keep a neutral information mark.
fn notice_icon(body: &str) -> assets::Icon {
    use assets::Icon;
    let text = body.to_lowercase();
    if text.starts_with("goal paused") {
        Icon::Pause
    } else if text.starts_with("goal achieved") {
        Icon::Check
    } else if text.starts_with("goal") {
        Icon::Target
    } else if body == kiln_core::Thread::CLEARED {
        Icon::MessageSquarePlus
    } else if text.starts_with("error:") || text.starts_with("could not ") || text.contains("unavailable") {
        Icon::TriangleAlert
    } else if text.contains("usage") || text.contains("rate limit") || text.contains("quota") {
        Icon::Gauge
    } else if text.contains("context") || text.contains("compacting") || text.contains("compacted") {
        Icon::Layers
    } else if text.contains("worktree") || text.starts_with("moved ") {
        Icon::GitBranch
    } else if text.contains("permission") {
        Icon::ShieldCheck
    } else {
        Icon::Info
    }
}

fn tool_icon(name: &str) -> assets::Icon {
    use assets::Icon;

    match name {
        name if shell::is_shell(name) => Icon::Terminal,
        "File change" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => Icon::FilePen,
        "Read" => Icon::FileText,
        "Glob" | "Grep" => Icon::FileSearch,
        "Web search" | "WebSearch" | "WebFetch" => Icon::Globe,
        _ => Icon::Wrench,
    }
}

/// Agent text with Kiln's control lines removed.
pub(super) fn shown_reply(text: &str, place: &Checkout, projectless: bool) -> String {
    let text = title::take_title(text).0;
    let text = checkout::take_switch_request(&text).0;
    if projectless {
        return checkout::take_project_request(&text).0;
    }
    match place {
        Checkout::Project => checkout::take_move_request(&text).0,
        Checkout::Worktree { .. } => text,
    }
}

#[cfg(all(test, feature = "preview"))]
mod tests {
    use super::*;
    use gpui::{size, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};
    use kiln_core::{Message, Store};

    #[gpui::test]
    fn tab_and_enter_copy_original_message_text(cx: &mut TestAppContext) {
        let sent = "**Prompt**\n\nSecond paragraph.";
        let received = "A [link](https://example.com)\n\n```sh\nprintf 'hello'\n```";
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.workspace.selected = Some(id);
        store.thread_mut(id).unwrap().messages = vec![Message::user(sent), Message::agent(received)];

        cx.update(crate::text_input::bind_keys);
        let window = cx.open_window(size(px(1000.), px(700.)), |window, cx| {
            Workspace::preview(store, window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        for expected in [sent, received] {
            cx.simulate_keystrokes("tab enter");
            cx.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse("enter").unwrap(),
            });
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            assert_eq!(copied.as_deref(), Some(expected));
        }
    }
}
