//! The home view, shown when no thread is open: ways to start, and the
//! threads that were active last.
use super::*;
use crate::commands::{hint, Command};
use assets::Icon;

/// Active threads listed before the view stops adding rows.
const RECENT_ROWS: usize = 5;
/// Width of the centered column.
const COLUMN: f32 = 460.;

impl Workspace {
    pub(super) fn home(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let action = |key: &'static str, glyph: Icon, label: &'static str, chord: &'static str, command: Command| {
            div().id(key).flex().items_center().gap_2p5().h(px(34.)).px_2p5().rounded_md()
                .text_sm().text_color(theme.text).cursor_pointer().hover(|d| d.bg(theme.hover))
                .child(div().text_color(theme.muted).child(assets::icon(glyph, 15.)))
                .child(div().flex_1().child(label))
                .child(div().text_xs().text_color(theme.muted).child(hint(chord)))
                .on_click(cx.listener(move |this, _, window, cx| this.run(command, window, cx)))
        };
        let actions = div().flex().flex_col().p_1().rounded(px(12.)).bg(theme.card)
            .border_1().border_color(theme.border)
            .child(action("home-new-thread", Icon::SquarePen, "New thread", "n", Command::NewThread))
            .child(action("home-go-to", Icon::Search, "Go to thread", "k", Command::GoTo))
            .child(action("home-add-project", Icon::FolderPlus, "Add project", "o", Command::AddProject));

        let mut column = div().flex().flex_col().w(px(COLUMN)).max_w_full().gap_6()
            .child(div().flex().flex_col().items_center().gap_3()
                .child(img(theme.logo).flex_shrink_0().size(px(assets::LOGO_SIZE)))
                .child(div().flex().flex_col().items_center().gap_1()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("What are we firing today?"))
                    .child(div().text_sm().text_color(theme.muted)
                        .child("Shape the task. Agents fire it right here, on this machine."))))
            .child(actions);

        let recent = self.store.pinned_ids().into_iter().chain(self.store.thread_ids(false))
            .filter_map(|id| self.store.thread(id))
            .filter(|t| !t.settled)
            .take(RECENT_ROWS)
            .collect::<Vec<_>>();
        if !recent.is_empty() {
            let now = sidebar::now();
            let mut list = div().flex().flex_col()
                .child(div().px_2p5().pb_1().text_xs().font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted).child("Recent"));
            for t in recent {
                let id = t.id;
                let project = self.store.project_of(id).map_or(sidebar::NO_PROJECT, |p| &p.name);
                let state = if t.status == Status::Running {
                    sidebar::working_label(id, theme, self.turns.get(&id).map(|turn| turn.started)).into_any_element()
                } else {
                    div().text_xs().text_color(theme.muted).child(sidebar::age(t.updated_at, now)).into_any_element()
                };
                list = list.child(
                    div().id(SharedString::from(format!("home-thread-{id}"))).flex().items_center().gap_2p5()
                        .h(px(34.)).px_2p5().rounded_md().text_sm().cursor_pointer().hover(|d| d.bg(theme.hover))
                        .child(agent_icon(t.agent, 14., theme.text))
                        .child(div().flex().flex_1().min_w_0().items_baseline().gap_2()
                            .child(div().min_w_0().truncate().child(t.title.clone()))
                            .child(div().flex_shrink_0().text_xs().text_color(theme.muted).child(project.to_owned())))
                        .when(t.unread, |d| d.child(div().size(px(6.)).rounded_full().bg(theme.accent)))
                        .child(state)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select(Some(id), cx);
                            window.focus(&this.input.focus_handle(cx), cx);
                        })),
                );
            }
            column = column.child(list);
        }

        let hidden = if self.store.settled_collapsed { self.store.thread_ids(true).len() } else { 0 };
        if hidden > 0 {
            let label = match hidden {
                1 => "1 settled thread is hidden".to_owned(),
                n => format!("{n} settled threads are hidden"),
            };
            column = column.child(
                div().flex().justify_center().gap_1().text_xs().text_color(theme.muted)
                    .child(label).child("·")
                    .child(div().id("home-show-settled").cursor_pointer().text_color(theme.accent)
                        .hover(|d| d.underline()).child("Show")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.settled_collapsed = false;
                            this.save();
                            cx.notify();
                        }))),
            );
        }

        div().relative().flex().flex_col().flex_1().h_full().items_center().justify_center().px_6()
            .bg(theme.window)
            .child(Self::titlebar().absolute().top_0().left_0().w_full().h(px(TOOLBAR)))
            .child(column)
    }
}
