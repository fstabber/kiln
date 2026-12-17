//! The column beside the model list: the model's reasoning levels under a
//! header, then each other option the provider offers as a row of its own.
//! A select row opens its values in a menu beside the column; a toggle
//! switches in place.

use super::*;
use kiln_core::{Effort, OptionKind, ProviderOption};

/// The column's width in the model picker.
pub(super) const COLUMN_WIDTH: f32 = 208.;

/// Where the reasoning levels come from.
enum Levels<'a> {
    /// Kiln's own levels for a built-in provider.
    Effort(&'static [Effort]),
    /// The provider's reasoning option.
    Option(&'a ProviderOption),
}

/// One row of the column, as the keyboard reaches it.
#[derive(Clone, Copy, PartialEq)]
enum ColumnRow {
    Level(usize),
    /// Another option, by its place in the thread's options.
    Option(usize),
}

/// The open menu of a select row: the option's place in the thread's
/// options and the highlighted value.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct OptionMenu {
    option: usize,
    highlight: usize,
}

fn levels(thread: &Thread) -> Option<Levels<'_>> {
    if let Some(option) = thread.reasoning_option() {
        return Some(Levels::Option(option));
    }
    let efforts = thread.agent.efforts(thread.model());
    (!efforts.is_empty()).then_some(Levels::Effort(efforts))
}

impl Levels<'_> {
    fn header(&self) -> String {
        match self {
            Levels::Effort(_) => "Reasoning".into(),
            Levels::Option(option) => option.name.clone(),
        }
    }

    /// Each level's value and label.
    fn rows(&self) -> Vec<(String, String, Option<String>)> {
        match self {
            Levels::Effort(efforts) => efforts.iter().map(|effort| (effort.id().into(), effort.name().into(), None)).collect(),
            Levels::Option(option) if option.kind == OptionKind::Toggle => {
                vec![("true".into(), "On".into(), None), ("false".into(), "Off".into(), None)]
            }
            Levels::Option(option) => {
                option.values.iter().map(|choice| (choice.id.clone(), choice.name.clone(), choice.description.clone())).collect()
            }
        }
    }

    fn current(&self, thread: &Thread) -> String {
        match self {
            Levels::Effort(_) => thread.effort().id().into(),
            Levels::Option(option) => thread.option_value(&option.id).unwrap_or_default().into(),
        }
    }
}

/// The options shown as rows below the levels, by their place in the thread's options.
fn other_options(thread: &Thread) -> Vec<usize> {
    let reasoning = thread.reasoning_option().map(|option| option.id.as_str());
    (0..thread.options.len()).filter(|&i| Some(thread.options[i].id.as_str()) != reasoning).collect()
}

fn column_rows(thread: &Thread) -> Vec<ColumnRow> {
    let levels = levels(thread).map_or(0, |levels| levels.rows().len());
    (0..levels).map(ColumnRow::Level).chain(other_options(thread).into_iter().map(ColumnRow::Option)).collect()
}

/// What the model button shows after the model's name: the reasoning level.
pub(super) fn reasoning_word(thread: &Thread) -> Option<String> {
    let levels = levels(thread)?;
    let current = levels.current(thread);
    match levels {
        Levels::Effort(_) => Some(thread.effort().name().into()),
        Levels::Option(option) if option.kind == OptionKind::Toggle => {
            Some(format!("{} {}", option.name, option.value_name(&current)))
        }
        Levels::Option(option) => Some(option.value_name(&current).to_owned()).filter(|word| !word.is_empty()),
    }
}

impl Workspace {
    /// The thread whose column the open model picker shows, if it shows one.
    fn column_thread(&self) -> Option<&Thread> {
        let Some(Menu::Model { agent }) = self.menu else { return None };
        let thread = self.selected.and_then(|id| self.store.thread(id))?;
        (thread.agent == agent && !column_rows(thread).is_empty()).then_some(thread)
    }

    /// Open the model picker with the keyboard in its column, on the current level.
    pub(crate) fn open_model_column(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) else { return };
        let agent = thread.agent;
        if !matches!(self.menu, Some(Menu::Model { agent: open }) if open == agent) {
            self.open_picker(Menu::Model { agent }, window, cx);
        }
        self.enter_model_column(cx);
    }

    /// Move the keyboard into the column, on the current level.
    fn enter_model_column(&mut self, cx: &mut Context<Self>) {
        let Some(thread) = self.column_thread() else { return };
        let rows = column_rows(thread);
        let current = levels(thread).and_then(|levels| {
            let current = levels.current(thread);
            levels.rows().iter().position(|(value, ..)| *value == current)
        });
        let at = current.and_then(|level| rows.iter().position(|row| *row == ColumnRow::Level(level))).unwrap_or(0);
        self.model_column = Some(at);
        self.option_menu = None;
        cx.notify();
    }

    /// The keyboard in the column, with the values of thread option `open` shown.
    #[cfg(feature = "preview")]
    pub(super) fn preview_model_column(&mut self, open: Option<usize>, cx: &mut Context<Self>) {
        self.enter_model_column(cx);
        if let Some(option) = open {
            let thread = self.selected.and_then(|id| self.store.thread(id));
            let highlight = thread.and_then(|thread| {
                let option = thread.options.get(option)?;
                let value = thread.option_value(&option.id)?;
                option.values.iter().position(|choice| choice.id == value)
            });
            self.option_menu = Some(OptionMenu { option, highlight: highlight.unwrap_or(0) });
        }
    }

    /// Tab moves the keyboard between the model list and the column.
    pub(super) fn toggle_model_column(&mut self, cx: &mut Context<Self>) -> bool {
        if self.model_column.is_some() {
            self.model_column = None;
            self.option_menu = None;
            cx.notify();
            return true;
        }
        if self.column_thread().is_none() {
            return false;
        }
        self.enter_model_column(cx);
        true
    }

    /// Up and Down in the column or its open menu. False when the list has the keyboard.
    pub(super) fn move_in_model_column(&mut self, step: isize, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.model_column else { return false };
        let Some(thread) = self.column_thread() else { return false };
        if let Some(menu) = self.option_menu {
            let count = thread.options.get(menu.option).map_or(0, |option| option.values.len());
            if count > 0 {
                let highlight = (menu.highlight as isize + step).clamp(0, count as isize - 1) as usize;
                self.option_menu = Some(OptionMenu { highlight, ..menu });
            }
        } else {
            let count = column_rows(thread).len();
            self.model_column = Some((at as isize + step).clamp(0, count as isize - 1) as usize);
        }
        cx.notify();
        true
    }

    /// Enter in the column. False when the list has the keyboard.
    pub(super) fn choose_in_model_column(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(at) = self.model_column else { return false };
        let Some(thread) = self.column_thread() else { return false };
        if let Some(menu) = self.option_menu {
            if let Some(choice) = thread.options.get(menu.option).and_then(|option| option.values.get(menu.highlight)) {
                let (id, option, value) = (thread.id, thread.options[menu.option].id.clone(), choice.id.clone());
                self.option_menu = None;
                self.set_agent_option(id, &option, &value, cx);
            }
            return true;
        }
        if let Some(row) = column_rows(thread).get(at).copied() {
            self.pick_column_row(row, cx);
        }
        true
    }

    /// Escape closes an open option menu first. False when nothing was open.
    pub(super) fn close_option_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if self.option_menu.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    fn pick_column_row(&mut self, row: ColumnRow, cx: &mut Context<Self>) {
        let Some(thread) = self.column_thread() else { return };
        let id = thread.id;
        match row {
            ColumnRow::Level(index) => {
                let Some(levels) = levels(thread) else { return };
                match levels {
                    Levels::Effort(efforts) => {
                        if let Some(&effort) = efforts.get(index) {
                            self.set_effort(id, effort, cx);
                        }
                    }
                    Levels::Option(option) => {
                        if let Some((value, ..)) = levels.rows().get(index) {
                            let option = option.id.clone();
                            let value = value.clone();
                            self.set_agent_option(id, &option, &value, cx);
                        }
                    }
                }
            }
            ColumnRow::Option(index) => {
                let Some(option) = thread.options.get(index) else { return };
                let current = thread.option_value(&option.id).unwrap_or_default().to_owned();
                match option.kind {
                    OptionKind::Toggle => {
                        let option = option.id.clone();
                        let value = if current == "true" { "false" } else { "true" };
                        self.set_agent_option(id, &option, value, cx);
                    }
                    OptionKind::Select => {
                        let open = self.option_menu.is_some_and(|menu| menu.option == index);
                        self.option_menu = (!open).then(|| OptionMenu {
                            option: index,
                            highlight: option.values.iter().position(|choice| choice.id == current).unwrap_or(0),
                        });
                        cx.notify();
                    }
                }
            }
        }
    }

    /// The column for `thread`, when it has levels or options.
    pub(super) fn model_column(&self, thread: &Thread, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let theme = self.theme;
        let rows = column_rows(thread);
        if rows.is_empty() {
            return None;
        }
        let keyboard = self.model_column.and_then(|at| rows.get(at).copied());
        let mut column = div().flex().flex_col().gap_0p5().w(px(COLUMN_WIDTH)).flex_shrink_0().p_1()
            .border_l_1().border_color(theme.border);
        let levels = levels(thread);
        if let Some(levels) = &levels {
            let current = levels.current(thread);
            column = column.child(div().px_2().pt_1p5().pb_1().text_xs().font_weight(FontWeight::MEDIUM)
                .text_color(theme.muted).child(levels.header()));
            for (i, (value, label, description)) in levels.rows().into_iter().enumerate() {
                let selected = value == current;
                let row = self.column_row(SharedString::from(format!("level-{i}")), ColumnRow::Level(i), keyboard, cx)
                    .h(px(MENU_ROW_HEIGHT))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when(selected, |d| d.child(assets::icon(assets::Icon::Check, 13.).text_color(theme.accent)))
                    .when_some(description, |d, description| d.tooltip(crate::tooltip::tip(description, theme)));
                column = column.child(row);
            }
        }
        let others = other_options(thread);
        if !others.is_empty() {
            let mut list = div().flex().flex_col().gap_0p5()
                .when(levels.is_some(), |d| d.mt_1().pt_1().border_t_1().border_color(theme.border));
            for index in others {
                let option = &thread.options[index];
                let value = thread.option_value(&option.id).unwrap_or_default();
                let mut row = self.column_row(SharedString::from(format!("option-{index}")), ColumnRow::Option(index), keyboard, cx).py_1()
                    .when_some(option.description.clone(), |d, description| d.tooltip(crate::tooltip::tip(description, theme)));
                row = match option.kind {
                    OptionKind::Toggle => row
                        .child(div().flex_1().min_w_0().truncate().child(option.name.clone()))
                        .child(switch(value == "true", theme)),
                    OptionKind::Select => row
                        .child(div().flex().flex_col().flex_1().min_w_0()
                            .child(div().truncate().text_xs().text_color(theme.muted).child(option.name.clone()))
                            .child(div().truncate().child(option.value_name(value).to_owned())))
                        .child(assets::icon(assets::Icon::ChevronRight, 13.).text_color(theme.muted)),
                };
                let open = self.option_menu.filter(|menu| menu.option == index);
                list = list.child(div().relative().child(row).when_some(open, |d, menu| {
                    // It opens over the model list, beside the column; a window
                    // rarely has room to the column's right.
                    d.child(div().absolute().top_0().left(px(-4.)).child(
                        deferred(anchored().anchor(gpui::Anchor::TopRight)
                            .child(self.option_values_menu(thread, index, menu.highlight, cx)))
                            .with_priority(3),
                    ))
                }));
            }
            column = column.child(list);
        }
        Some(column)
    }

    fn column_row(&self, id: SharedString, row: ColumnRow, keyboard: Option<ColumnRow>, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        div().id(id).flex().items_center().gap_2().w_full().rounded_md().px_2().text_sm().text_color(theme.text)
            .cursor_pointer().hover(|h| h.bg(theme.hover))
            .when(keyboard == Some(row), |d| d.bg(theme.hover))
            .on_click(cx.listener(move |this, _, _, cx| this.pick_column_row(row, cx)))
    }

    /// The values of a select option, beside the column.
    fn option_values_menu(&self, thread: &Thread, index: usize, highlight: usize, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let option = &thread.options[index];
        let current = thread.option_value(&option.id).unwrap_or_default().to_owned();
        let id = thread.id;
        let mut menu = self.menu_surface("option-values").min_w(px(180.)).max_w(px(288.));
        for (i, choice) in option.values.iter().enumerate() {
            let value = choice.id.clone();
            let key = option.id.clone();
            menu = menu.child(
                div().id(("option-value", i)).flex().items_center().gap_3().px_2().py_1().rounded_md().text_sm()
                    .text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
                    .when(i == highlight, |d| d.bg(theme.hover))
                    .child(div().flex().flex_col().flex_1().min_w_0()
                        .child(div().truncate().child(choice.name.clone()))
                        .when_some(choice.description.clone(), |d, description| {
                            d.child(div().text_xs().text_color(theme.muted).line_clamp(2).child(description))
                        }))
                    .when(choice.id == current, |d| d.child(assets::icon(assets::Icon::Check, 13.).text_color(theme.accent)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.option_menu = None;
                        this.set_agent_option(id, &key, &value, cx);
                    })),
            );
        }
        menu
    }
}

/// A small on/off switch.
fn switch(on: bool, theme: crate::theme::Theme) -> gpui::Div {
    div().flex().flex_shrink_0().items_center().w(px(26.)).h(px(15.)).p(px(2.)).rounded_full()
        .bg(if on { theme.accent } else { theme.border })
        .when(on, |d| d.justify_end())
        .child(div().size(px(11.)).rounded_full().bg(theme.card))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{OptionChoice, OptionRole};

    fn option(id: &str, kind: OptionKind, role: Option<OptionRole>, values: &[&str]) -> ProviderOption {
        ProviderOption {
            id: id.into(), name: id.into(), description: None, kind, role,
            current: values.first().copied().unwrap_or("false").into(),
            values: values.iter().map(|v| OptionChoice { id: (*v).into(), name: v.to_uppercase(), description: None }).collect(),
        }
    }

    #[test]
    fn reasoning_comes_first_and_other_options_follow() {
        let mut store = kiln_core::Store::default();
        let id = store.add_projectless_thread(Agent::Acp(kiln_core::acp::AcpId(1)), 0);
        let thread = store.thread_mut(id).unwrap();
        thread.options = vec![
            option("mode", OptionKind::Select, Some(OptionRole::Mode), &["ask", "code"]),
            option("effort", OptionKind::Select, Some(OptionRole::Reasoning), &["low", "high"]),
            option("plan", OptionKind::Toggle, None, &[]),
        ];
        let rows = column_rows(thread);
        assert!(rows == [ColumnRow::Level(0), ColumnRow::Level(1), ColumnRow::Option(0), ColumnRow::Option(2)]);
        assert_eq!(reasoning_word(thread).as_deref(), Some("LOW"));
    }

    #[test]
    fn built_in_providers_show_their_effort_levels() {
        let mut store = kiln_core::Store::default();
        let id = store.add_projectless_thread(Agent::Claude, 0);
        let thread = store.thread(id).unwrap();
        assert_eq!(column_rows(thread).len(), Agent::Claude.efforts(thread.model()).len());
        assert_eq!(reasoning_word(thread).as_deref(), Some(thread.effort().name()));
        let id = store.add_projectless_thread(Agent::Acp(kiln_core::acp::AcpId(1)), 0);
        assert!(column_rows(store.thread(id).unwrap()).is_empty());
    }
}
