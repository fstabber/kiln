//! The right panel: one row of tabs per thread holding the changes overview,
//! open diffs, and any number of browsers.
use super::*;
use assets::Icon;
use gpui::{Anchor, CursorStyle, MouseMoveEvent};
use kiln_core::store::SavedTab;

/// Narrowest the panel gets; the thread keeps at least `THREAD_MIN` between the sidebars.
const MIN_WIDTH: f32 = 320.;
const THREAD_MIN: f32 = 380.;
/// Share of the narrowest width below which a dragged panel hides.
const COLLAPSE_AT: f32 = 0.5;
pub(super) const DEFAULT_WIDTH: f32 = 480.;
/// The thread sidebar's width range and default.
const SIDEBAR_MIN: f32 = 200.;
const SIDEBAR_MAX: f32 = 420.;
pub(super) const SIDEBAR_DEFAULT: f32 = 260.;

/// The window edge being dragged to resize.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Edge {
    Sidebar,
    Panel,
}
const TAB_MAX_WIDTH: f32 = 180.;
/// How many closed tabs each panel can reopen.
const CLOSED_LIMIT: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tab {
    Changes,
    /// A changed file, by its path in the checkout.
    Diff(String),
    /// A native browser tab, by its id, titled after its page.
    Browser { id: u64, title: SharedString },
    /// A side chat of the thread, by its thread id.
    SideChat(u64),
}

#[derive(Default)]
pub(super) struct Panel {
    pub open: bool,
    pub tabs: Vec<Tab>,
    pub active: Option<usize>,
    /// Closed tabs, the latest last, for reopening.
    pub closed: Vec<kiln_core::store::SavedTab>,
}

impl Panel {
    pub fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    /// Remove tabs that fail `keep`, keeping the same tab active when it stays.
    pub fn retain(&mut self, keep: impl Fn(&Tab) -> bool) {
        let active = self.active_tab().cloned();
        self.tabs.retain(keep);
        self.active = active
            .and_then(|tab| self.tabs.iter().position(|t| *t == tab))
            .or((!self.tabs.is_empty()).then_some(0));
    }
}

pub(super) fn restore(store: &Store) -> HashMap<u64, Panel> {
    store.workspace.panels.iter().filter(|(id, _)| store.thread(**id).is_some()).map(|(&id, saved)| {
        let tabs: Vec<_> = saved.tabs.iter().filter_map(|tab| Some(match tab {
            SavedTab::Changes => Tab::Changes,
            SavedTab::Diff(path) => Tab::Diff(path.clone()),
            SavedTab::Browser { title, url } => Tab::Browser {
                id: crate::browser::restore(id, url), title: title.clone().into(),
            },
            SavedTab::SideChat(side) => {
                store.thread(*side)?;
                Tab::SideChat(*side)
            }
        })).collect();
        let active = saved.active.filter(|&i| i < tabs.len()).or((!tabs.is_empty()).then_some(0));
        (id, Panel { open: saved.open, tabs, active, closed: Vec::new() })
    }).collect()
}

pub(super) fn snapshot(selected: Option<u64>, panels: &HashMap<u64, Panel>, store: &Store) -> kiln_core::store::WorkspaceLayout {
    use kiln_core::store::{SavedPanel, WorkspaceLayout};
    let panels = panels.iter().filter(|(id, _)| store.thread(**id).is_some()).map(|(&id, panel)| {
        let tabs = panel.tabs.iter().map(|tab| match tab {
            Tab::Changes => SavedTab::Changes,
            Tab::Diff(path) => SavedTab::Diff(path.clone()),
            Tab::Browser { id, title } => SavedTab::Browser { title: title.to_string(), url: crate::browser::url(*id) },
            Tab::SideChat(side) => SavedTab::SideChat(*side),
        }).collect();
        (id, SavedPanel { open: panel.open, tabs, active: panel.active })
    }).collect();
    WorkspaceLayout { selected, panels }
}

/// What the launcher and the + menu can open.
#[derive(Clone, Copy)]
enum Opener {
    Browser,
    Changes,
    SideChat,
}

const OPENERS: [(Opener, &str, Icon, &str); 3] = [
    (Opener::Browser, "Browser", Icon::Globe, "B"),
    (Opener::Changes, "Changes", Icon::GitCompareArrows, "D"),
    (Opener::SideChat, "Side chat", Icon::MessageCircleQuestion, "S"),
];

impl Workspace {
    pub(super) fn panel(&self, id: u64) -> Option<&Panel> {
        self.panels.get(&id)
    }

    pub(super) fn panel_mut(&mut self, id: u64) -> &mut Panel {
        self.panels.entry(id).or_default()
    }

    /// Whether `id`'s panel shows; new threads start with it closed.
    pub(super) fn panel_open(&self, id: u64) -> bool {
        self.panel(id).is_some_and(|panel| panel.open)
    }

    /// Whether the window has room for the panel at all.
    pub(super) fn panel_fits(&self, window: &Window) -> bool {
        self.panel_room(window) >= MIN_WIDTH
    }

    /// Whether `id`'s panel is on screen: open, and not folded away by a narrow window.
    pub(super) fn panel_shown(&self, id: u64, window: &Window) -> bool {
        self.panel_open(id) && self.panel_fits(window)
    }

    pub(crate) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.host() else { return };
        let panel = self.panel_mut(id);
        panel.open = !panel.open;
        self.hand_composer_to_panel(id, cx);
        self.save();
        cx.notify();
    }

    /// The composer follows the panel: it goes to a side chat the panel shows
    /// and comes back to the main thread when the panel shows something else.
    fn hand_composer_to_panel(&mut self, host: u64, cx: &mut Context<Self>) {
        let Some(selected) = self.selected else { return };
        if selected != host && self.visible_side_chat(host) != Some(selected) {
            self.select(Some(host), cx);
        }
    }

    pub(super) fn activate_tab(&mut self, id: u64, index: usize, cx: &mut Context<Self>) {
        let panel = self.panel_mut(id);
        if index < panel.tabs.len() {
            panel.active = Some(index);
            panel.open = true;
        }
        match self.panel(id).and_then(Panel::active_tab) {
            Some(Tab::SideChat(side)) => {
                let side = *side;
                self.select(Some(side), cx);
            }
            _ => self.hand_composer_to_panel(id, cx),
        }
        self.sync_diff();
        self.save();
        cx.notify();
    }

    /// Show `tab`, adding it after the active tab when it is not open yet.
    pub(super) fn open_tab(&mut self, id: u64, tab: Tab, cx: &mut Context<Self>) {
        let panel = self.panel_mut(id);
        let index = match panel.tabs.iter().position(|t| *t == tab) {
            Some(index) => index,
            None => {
                let at = panel.active.map_or(panel.tabs.len(), |i| i + 1).min(panel.tabs.len());
                panel.tabs.insert(at, tab);
                at
            }
        };
        self.activate_tab(id, index, cx);
    }

    pub(crate) fn new_browser_tab(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.host() else { return };
        let tab = crate::browser::create(id);
        self.open_tab(id, Tab::Browser { id: tab, title: "New tab".into() }, cx);
    }

    fn open(&mut self, opener: Opener, cx: &mut Context<Self>) {
        self.menu = None;
        match opener {
            Opener::Browser => self.new_browser_tab(cx),
            Opener::Changes => {
                if let Some(id) = self.host() {
                    self.open_tab(id, Tab::Changes, cx);
                }
            }
            Opener::SideChat => {
                if let Some(id) = self.host() {
                    self.start_side_chat(id, Prompt::default(), cx);
                }
            }
        }
    }

    pub(super) fn close_tab(&mut self, id: u64, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.panel_mut(id);
        if index >= panel.tabs.len() {
            return;
        }
        let mut side_chat = None;
        #[cfg(target_os = "linux")]
        let return_focus = panel.active == Some(index) && matches!(panel.tabs[index], Tab::Browser { .. });
        let closed = match panel.tabs.remove(index) {
            Tab::Changes => SavedTab::Changes,
            Tab::Diff(path) => SavedTab::Diff(path),
            Tab::Browser { id: tab, title } => {
                let url = crate::browser::url(tab);
                crate::browser::close(tab);
                SavedTab::Browser { title: title.to_string(), url }
            }
            Tab::SideChat(side) => {
                side_chat = Some(side);
                SavedTab::SideChat(side)
            }
        };
        panel.closed.push(closed);
        if panel.closed.len() > CLOSED_LIMIT {
            panel.closed.remove(0);
        }
        // Like a browser: the tab to the right takes over, else the one to the left.
        panel.active = match panel.active {
            _ if panel.tabs.is_empty() => None,
            Some(active) if active > index => Some(active - 1),
            Some(active) => Some(active.min(panel.tabs.len() - 1)),
            None => None,
        };
        if panel.tabs.is_empty() {
            window.focus(&self.panel_focus, cx);
        }
        #[cfg(target_os = "linux")]
        if return_focus {
            window.focus(&self.input.focus_handle(cx), cx);
        }
        if let Some(side) = side_chat {
            // A side chat that never got a message is not worth keeping.
            if self.side_chat_unused(side) {
                self.panel_mut(id).closed.pop();
                self.discard(side);
            }
        }
        self.hand_composer_to_panel(id, cx);
        if let Some(Tab::SideChat(side)) = self.panel(id).filter(|panel| panel.open).and_then(Panel::active_tab) {
            let side = *side;
            self.select(Some(side), cx);
        }
        self.sync_diff();
        self.save();
        cx.notify();
    }

    /// The shown thread's active tab while its panel is open.
    fn shown_tab(&self) -> Option<(u64, usize)> {
        let id = self.host()?;
        Some((id, self.panel(id).filter(|panel| panel.open)?.active?))
    }

    pub(crate) fn can_close_tab(&self) -> bool {
        self.shown_tab().is_some()
    }

    pub(crate) fn can_reopen_tab(&self) -> bool {
        self.host().and_then(|id| self.panel(id)).is_some_and(|panel| !panel.closed.is_empty())
    }

    /// Close the shown thread's active tab while its panel is open.
    pub(crate) fn close_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((id, index)) = self.shown_tab() {
            self.close_tab(id, index, window, cx);
        }
    }

    /// Open the shown thread's most recently closed tab again. A browser
    /// tab comes back at its last address, as a fresh page.
    pub(crate) fn reopen_closed_tab(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.host() else { return };
        let Some(closed) = self.panels.get_mut(&id).and_then(|panel| panel.closed.pop()) else { return };
        let tab = match closed {
            SavedTab::Changes => Tab::Changes,
            SavedTab::Diff(path) => Tab::Diff(path),
            SavedTab::Browser { title, url } => Tab::Browser { id: crate::browser::restore(id, &url), title: title.into() },
            SavedTab::SideChat(side) if self.store.thread(side).is_some() => Tab::SideChat(side),
            SavedTab::SideChat(_) => return,
        };
        self.open_tab(id, tab, cx);
    }

    pub(super) fn apply_browser_event(&mut self, event: crate::browser::Event, _window: &mut Window, cx: &mut Context<Self>) {
        match event {
            #[cfg(target_os = "linux")]
            crate::browser::Event::Command(request) => {
                request.route(self.theme, self.input.focus_handle(cx), _window, cx);
                return;
            }
            crate::browser::Event::Title { tab, title } => {
                let title: SharedString = if title.is_empty() { "New tab".into() } else { title.into() };
                for panel in self.panels.values_mut() {
                    for t in &mut panel.tabs {
                        if let Tab::Browser { id, title: shown } = t {
                            if *id == tab {
                                *shown = title.clone();
                            }
                        }
                    }
                }
            }
            crate::browser::Event::AgentUsed { thread, tab } => {
                // A tab the agent opened shows up; the user's choice of tab otherwise stands.
                let known = self.panel(thread).is_some_and(|panel| {
                    panel.tabs.iter().any(|t| matches!(t, Tab::Browser { id, .. } if *id == tab))
                });
                if !known {
                    self.open_tab(thread, Tab::Browser { id: tab, title: "New tab".into() }, cx);
                }
            }
        }
        self.save();
        cx.notify();
    }

    /// The panel beside the selected thread, if it is open.
    pub(super) fn inspector(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        // Too narrow a window folds the panel away rather than squeezing the thread.
        if !self.panel_shown(id, window) {
            return None;
        }
        let room = self.panel_room(window);
        let theme = self.theme;
        let default = Panel::default();
        let panel = self.panel(id).unwrap_or(&default);
        let width = self.panel_width.clamp(MIN_WIDTH, room);
        let content = match panel.active_tab() {
            None => self.launcher(cx).into_any_element(),
            Some(Tab::Changes) => self.changes_panel(None, window, cx).into_any_element(),
            Some(Tab::Diff(path)) => self.changes_panel(Some(path), window, cx).into_any_element(),
            Some(Tab::SideChat(side)) => self.side_pane(*side, window, cx),
            Some(Tab::Browser { id: tab, .. }) => {
                #[cfg(target_os = "linux")]
                {
                    crate::browser::panel(*tab, &theme, self.input.focus_handle(cx)).into_any_element()
                }
                #[cfg(not(target_os = "linux"))]
                if cfg!(target_os = "macos") {
                    let show = self.settings_modal.is_none() && self.palette.is_none()
                        && !self.project_command_modal_open() && self.image_lightbox.is_none() && self.menu.is_none() && self.resizing.is_none();
                    div().flex_1().min_h_0().when(show, |d| d.child(crate::browser::panel(*tab, &theme)))
                        .into_any_element()
                } else {
                    div().p_4().text_sm().text_color(theme.muted)
                        .child("The browser is currently available on macOS and Linux.").into_any_element()
                }
            }
        };
        let handle = self.resize_handle(Edge::Panel, cx);
        Some(
            div().relative().w(px(width)).h_full().flex_shrink_0().flex().flex_col().bg(theme.window)
                .border_l_1().border_color(theme.border)
                .child(self.tab_strip(id, panel, window, cx))
                .child(content)
                .child(handle),
        )
    }

    /// What the window leaves for the panel once the thread has its minimum.
    fn panel_room(&self, window: &Window) -> f32 {
        f32::from(window.viewport_size().width) - self.shown_sidebar_width(window) - THREAD_MIN
    }

    fn panel_max(&self, window: &Window) -> f32 {
        self.panel_room(window).max(MIN_WIDTH)
    }

    /// The sidebar's width in `window`: narrower than chosen when the thread would get too little.
    pub(super) fn shown_sidebar_width(&self, window: &Window) -> f32 {
        let room = f32::from(window.viewport_size().width) - THREAD_MIN;
        self.sidebar_width().min(room.max(SIDEBAR_MIN))
    }

    pub(super) fn sidebar_width(&self) -> f32 {
        self.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX)
    }

    /// A strip over `edge`'s border that resizes it; a double click restores the default.
    pub(super) fn resize_handle(&self, edge: Edge, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let id = match edge {
            Edge::Sidebar => "sidebar-resize",
            Edge::Panel => "panel-resize",
        };
        div().id(id).absolute().top_0().bottom_0().w(px(6.))
            .map(|d| match edge {
                Edge::Sidebar => d.right(px(-3.)),
                Edge::Panel => d.left(px(-3.)),
            })
            .cursor(CursorStyle::ResizeLeftRight)
            .when(self.resizing == Some(edge), |d| d.bg(theme.accent.opacity(0.4)))
            .hover(|d| d.bg(theme.accent.opacity(0.25)))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                if ev.click_count >= 2 {
                    match edge {
                        Edge::Sidebar => this.sidebar_width = SIDEBAR_DEFAULT,
                        Edge::Panel => this.panel_width = DEFAULT_WIDTH,
                    }
                    this.keep_widths();
                } else {
                    this.resizing = Some(edge);
                }
                cx.notify();
            }))
    }

    fn keep_widths(&mut self) {
        self.store.settings.sidebar_width = Some(self.sidebar_width().round() as u32);
        self.store.settings.panel_width = Some(self.panel_width.round() as u32);
        self.save();
    }

    /// While an edge is dragged, it follows the pointer; the width is kept on release.
    pub(super) fn panel_resizing(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let Some(edge) = self.resizing else { return root };
        root.cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                let x = f32::from(ev.position.x);
                match edge {
                    Edge::Sidebar => this.sidebar_width = x.clamp(SIDEBAR_MIN, SIDEBAR_MAX),
                    Edge::Panel => {
                        let viewport = f32::from(window.viewport_size().width);
                        let wanted = viewport - x;
                        // Dragged well past its narrowest, the panel hides; dragged back, it returns.
                        let open = wanted >= MIN_WIDTH * COLLAPSE_AT;
                        if let Some(id) = this.host() {
                            this.panel_mut(id).open = open;
                            this.hand_composer_to_panel(id, cx);
                        }
                        if open {
                            this.panel_width = wanted.clamp(MIN_WIDTH, this.panel_max(window));
                        }
                    }
                }
                cx.notify();
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.resizing = None;
                this.keep_widths();
                cx.notify();
            }))
    }

    fn tab_strip(&self, id: u64, panel: &Panel, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let change_count = self.changes.file_count();
        let tabs = panel.tabs.iter().enumerate().map(|(index, tab)| {
            let active = panel.active == Some(index);
            let (icon, title, count): (Icon, SharedString, Option<usize>) = match tab {
                Tab::Changes => (Icon::GitCompareArrows, "Changes".into(), (change_count > 0).then_some(change_count)),
                Tab::Diff(path) => {
                    let path = std::path::Path::new(path);
                    let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    (file_reference::file_icon(path).0, name.into(), None)
                }
                Tab::Browser { title, .. } => (Icon::Globe, title.clone(), None),
                Tab::SideChat(side) => {
                    let title = self.store.thread(*side).map_or(String::new(), |thread| thread.title.clone());
                    (Icon::MessageCircleQuestion, title.into(), None)
                }
            };
            div().id(("panel-tab", index)).occlude().group("panel-tab").flex().flex_shrink_0().items_center().gap_1p5()
                .h(px(28.)).max_w(px(TAB_MAX_WIDTH)).pl_2().pr_1().rounded_md().text_xs().cursor_pointer()
                .text_color(if active { theme.text } else { theme.muted })
                .when(active, |d| d.bg(theme.selected))
                .when(!active, |d| d.hover(|d| d.bg(theme.hover)))
                .child(assets::icon(icon, 13.))
                .child(div().min_w_0().truncate().child(title))
                .children(count.map(|n| div().text_color(theme.muted).child(n.to_string())))
                .child(
                    div().id(("close-panel-tab", index)).flex_shrink_0().rounded_sm().p(px(2.))
                        .text_color(theme.muted)
                        .hover(|d| d.bg(theme.hover).text_color(theme.text))
                        .child(assets::icon(Icon::X, 11.))
                        .when(active, |d| d.tooltip(tip(format!("Close · {}", crate::commands::hint("w")), theme)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(id, index, window, cx);
                        })),
                )
                .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                    this.close_tab(id, index, window, cx);
                }))
                .on_click(cx.listener(move |this, _, _, cx| this.activate_tab(id, index, cx)))
        }).collect::<Vec<_>>();
        let icon_button = |key: &'static str, icon: Icon| {
            div().id(key).occlude().flex_shrink_0().p_1p5().rounded_md().cursor_pointer().text_color(theme.muted)
                .hover(|d| d.bg(theme.hover).text_color(theme.text))
                .child(assets::icon(icon, 14.))
        };
        let menu_open = self.menu == Some(Menu::PanelAdd);
        let add = div().relative().flex_shrink_0()
            .child(icon_button("panel-add", Icon::Plus)
                .when(menu_open, |d| d.bg(theme.selected).text_color(theme.text))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_menu(Menu::PanelAdd, cx);
                    if this.menu.is_some() {
                        window.focus(&this.panel_focus, cx);
                    }
                })))
            .when(menu_open, |d| {
                let mut menu = self.menu_panel("panel-add-menu", "Open in panel").mt_1();
                for (opener, label, icon, key) in OPENERS {
                    menu = menu.child(
                        div().id(label).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2()
                            .rounded_md().text_sm().text_color(theme.text).cursor_pointer()
                            .hover(|h| h.bg(theme.hover))
                            .child(assets::icon(icon, 14.).text_color(theme.muted))
                            .child(div().flex_1().child(label))
                            .child(shortcut(key, theme))
                            .on_click(cx.listener(move |this, _, _, cx| this.open(opener, cx))),
                    );
                }
                d.child(self.backdrop(window, cx))
                    .child(div().absolute().bottom_0().left_0().child(
                        deferred(anchored().anchor(Anchor::TopLeft).snap_to_window().child(menu))
                            .with_priority(2),
                    ))
            });
        Self::titlebar().flex().items_center().gap_1().pl_2().pr(px(12. + super::window_controls::INSET)).h(px(TOOLBAR)).flex_shrink_0()
            .border_b_1().border_color(theme.border)
            .track_focus(&self.panel_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.opener_key(ev, cx)))
            .child(div().id("panel-tabs").flex().items_center().gap_1().flex_1().min_w_0()
                .overflow_x_scroll().children(tabs).child(add))
            .child(self.toggle_pill()
                .child(self.toggle_button("toggle-panel", Icon::PanelRight, true, "Side panel  ⌘B")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx)))))
    }

    /// B and D open a tab while the launcher or the + menu has focus.
    fn opener_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let empty = self.host().and_then(|id| self.panel(id)).is_some_and(|p| p.tabs.is_empty());
        if ev.keystroke.modifiers != Default::default() || !(empty || self.menu == Some(Menu::PanelAdd)) {
            return;
        }
        let opener = match ev.keystroke.key.as_str() {
            "b" => Opener::Browser,
            "d" => Opener::Changes,
            "s" => Opener::SideChat,
            _ => return,
        };
        cx.stop_propagation();
        self.open(opener, cx);
    }

    /// Shown when every tab is closed, like a new tab page.
    fn launcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div().id("panel-launcher").flex().flex_1().items_center().justify_center().px_6()
            .track_focus(&self.panel_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| this.opener_key(ev, cx)))
            .child(
                div().flex().flex_col().gap_0p5().w_full().max_w(px(260.))
                    .child(div().mb_3().text_center().text_sm().font_weight(FontWeight::MEDIUM)
                        .text_color(theme.text).child("Open a tab"))
                    .children(OPENERS.map(|(opener, label, icon, key)| {
                        div().id(label).flex().items_center().gap_2p5().h(px(32.)).px_2p5().rounded_md()
                            .text_sm().text_color(theme.text).cursor_pointer().hover(|d| d.bg(theme.hover))
                            .child(assets::icon(icon, 15.).text_color(theme.muted))
                            .child(div().flex_1().child(label))
                            .child(shortcut(key, theme))
                            .on_click(cx.listener(move |this, _, _, cx| this.open(opener, cx)))
                    })),
            )
    }
}

fn shortcut(key: &'static str, theme: Theme) -> impl IntoElement {
    div().px_1p5().rounded_sm().border_1().border_color(theme.border).text_xs()
        .text_color(theme.muted).child(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retain_keeps_the_active_tab() {
        let mut panel = Panel {
            open: true,
            tabs: vec![Tab::Changes, Tab::Diff("a.rs".into()), Tab::Diff("b.rs".into())],
            active: Some(2),
            closed: Vec::new(),
        };
        panel.retain(|tab| *tab != Tab::Diff("a.rs".into()));
        assert_eq!(panel.active_tab(), Some(&Tab::Diff("b.rs".into())));
        panel.retain(|tab| *tab == Tab::Changes);
        assert_eq!(panel.active, Some(0));
        panel.retain(|_| false);
        assert_eq!(panel.active, None);
    }
}
