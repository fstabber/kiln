//! The composer's menu of commands after `/` and of skills after `$`, and the
//! commands Kiln runs itself.
use super::{now, Workspace, MENU_ROW_HEIGHT};
use crate::assets::{self, Icon};
use gpui::{anchored, deferred, div, prelude::*, px, Anchor, Context, Focusable, IntoElement, Window};
use kiln_core::commands::{self, Command, Kind, ProviderCommand, Suggestion};
use kiln_core::{Agent, Message};
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// How long what a provider listed is used before it is asked again.
const STALE: Duration = Duration::from_secs(300);
/// Rows shown at once; the list moves to keep the chosen one in view.
const VISIBLE: usize = 8;

/// What a provider offers in one checkout.
#[derive(Default)]
pub(super) struct CommandList {
    commands: Vec<ProviderCommand>,
    /// When the provider last listed them; `None` while it is being asked.
    fetched: Option<Instant>,
}

/// The menu open in the composer: its rows, and the text a row replaces.
pub(super) struct CommandMenu {
    rows: Vec<Suggestion>,
    range: Range<usize>,
}

impl Workspace {
    fn command_key(&self, id: u64) -> Option<(Agent, PathBuf)> {
        Some((self.store.thread(id)?.agent, self.checkout_dir(id)?))
    }

    /// Ask the provider what it offers once the composer opens a menu and
    /// what it listed before is missing or old.
    pub(super) fn discover_commands(&mut self, cx: &mut Context<Self>) {
        self.command_row = 0;
        let Some(id) = self.selected else { return };
        let input = self.input.read(cx);
        let text = input.text();
        let skill = input.caret().and_then(|caret| commands::skill_token(text, caret));
        if !text.trim_start().starts_with('/') && skill.is_none() {
            return;
        }
        let Some(key) = self.command_key(id) else { return };
        // OpenCode lists its commands only to a session, so they come with its
        // turns. Previews start no provider.
        if matches!(key.0, Agent::OpenCode | Agent::Antigravity | Agent::Acp(_)) || cfg!(feature = "preview") {
            return;
        }
        if let Some(list) = self.command_lists.get(&key) {
            if list.fetched.is_none_or(|at| at.elapsed() < STALE) {
                return;
            }
        }
        self.command_lists.entry(key.clone()).or_default().fetched = None;
        let (agent, dir) = key.clone();
        let found = cx.background_executor().spawn(async move { kiln_agent::commands::discover(agent, &dir) });
        cx.spawn(async move |this, cx| {
            let found = found.await;
            let _ = this.update(cx, |this, cx| {
                let list = this.command_lists.entry(key).or_default();
                match found {
                    Ok(commands) => list.commands = commands,
                    Err(error) => log::warn!("could not list what {} offers: {error}", agent.name()),
                }
                list.fetched = Some(Instant::now());
                cx.notify();
            });
        })
        .detach();
    }

    /// What the provider reported in a turn replaces what it listed before.
    pub(super) fn provider_commands(&mut self, id: u64, commands: Vec<ProviderCommand>) {
        if let Some(key) = self.command_key(id) {
            self.command_lists.insert(key, CommandList { commands, fetched: Some(Instant::now()) });
        }
    }

    /// The menu for what the composer holds: commands while a leading `/`
    /// command is typed, skills while the caret is in a `$` word.
    pub(super) fn command_menu(&self, window: &Window, cx: &Context<Self>) -> Option<CommandMenu> {
        let id = self.selected?;
        let input = self.input.read(cx);
        // The hidden preview window is never focused.
        let focused = cfg!(feature = "preview") || input.focus_handle(cx).is_focused(window);
        if self.menu.is_some() || !focused || self.dismissed_slash.as_deref() == Some(input.text()) {
            return None;
        }
        let key = self.command_key(id)?;
        let provider = self.command_lists.get(&key).map_or(&[][..], |list| &list.commands);
        let text = input.text();
        let (rows, range) = if text.trim_start().starts_with('/') {
            (commands::slash(text, key.0, provider, self.store.settings.slash_skills), 0..text.len())
        } else {
            let (range, query) = commands::skill_token(text, input.caret()?)?;
            (commands::skills(query, key.0, provider), range)
        };
        (!rows.is_empty()).then_some(CommandMenu { rows, range })
    }

    /// Move the chosen row; false when no menu is open.
    pub(super) fn move_command_row(&mut self, down: bool, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.command_menu(window, cx) else { return false };
        let count = menu.rows.len();
        let row = self.command_row.min(count - 1);
        self.command_row = if down { (row + 1) % count } else { (row + count - 1) % count };
        cx.notify();
        true
    }

    /// Put the chosen row in the composer; false when no menu is open.
    pub(super) fn accept_command_row(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.command_menu(window, cx) else { return false };
        let row = &menu.rows[self.command_row.min(menu.rows.len() - 1)];
        self.choose_command(menu.range, &row.text.clone(), window, cx);
        true
    }

    /// Close the menu until the composer's text changes; false when none is open.
    pub(super) fn dismiss_command_menu(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if self.command_menu(window, cx).is_none() {
            return false;
        }
        self.dismissed_slash = Some(self.input.read(cx).text().to_string());
        cx.notify();
        true
    }

    fn choose_command(&mut self, range: Range<usize>, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.replace_range(range, text, cx));
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    /// Run one of Kiln's own commands. True when it started a turn.
    pub(super) fn kiln_command(&mut self, id: u64, command: Command, cx: &mut Context<Self>) -> bool {
        match command {
            Command::Compact if self.compact(id, cx) => return true,
            Command::Compact => {
                if let Some(thread) = self.store.thread_mut(id) {
                    thread.messages.push(Message::notice("There is nothing to compact yet.").at(now()));
                }
            }
            Command::Clear => {
                if let Some(thread) = self.store.thread_mut(id) {
                    thread.clear_session(now());
                }
            }
        }
        self.views.remove(&id);
        self.save();
        cx.notify();
        false
    }

    pub(super) fn render_command_menu(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let CommandMenu { rows, range } = self.command_menu(window, cx)?;
        let theme = self.theme;
        let chosen = self.command_row.min(rows.len() - 1);
        let first = (chosen + 1).saturating_sub(VISIBLE);
        let width = (window.viewport_size().width - px(328.)).clamp(px(160.), px(440.));
        let menu = self.menu_surface("command-menu").w(width).children(
            rows.into_iter().enumerate().skip(first).take(VISIBLE).map(|(i, row)| {
                let range = range.clone();
                let Suggestion { kind, text, label, hint, about } = row;
                div().id(("command-row", i)).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT))
                    .px_2().rounded_md().text_sm().cursor_pointer()
                    .hover(|d| d.bg(theme.hover))
                    .child(div().flex_shrink_0().text_color(theme.muted).child(assets::icon(icon(kind), 12.)))
                    .child(div().flex_shrink_0().child(label))
                    .when(!hint.is_empty(), |row| {
                        row.child(div().flex_shrink_0().max_w(px(140.)).truncate().text_xs().text_color(theme.muted).child(hint))
                    })
                    .child(div().min_w_0().truncate().text_xs().text_color(theme.muted).child(about))
                    .when(i == chosen, |row| {
                        row.bg(theme.hover).child(
                            div().ml_auto().flex_shrink_0().text_xs().text_color(theme.muted).child("Tab"),
                        )
                    })
                    .on_click(cx.listener(move |this, _, window, cx| this.choose_command(range.clone(), &text, window, cx)))
            }),
        );
        Some(div().absolute().top_0().left_0().child(
            deferred(anchored().anchor(Anchor::BottomLeft).snap_to_window().child(menu.mb_2()))
                .with_priority(2),
        ))
    }
}

fn icon(kind: Kind) -> Icon {
    match kind {
        Kind::Goal => Icon::Target,
        Kind::GoalPause => Icon::Pause,
        Kind::GoalResume => Icon::Play,
        Kind::GoalClear => Icon::X,
        Kind::Compact => Icon::FoldVertical,
        Kind::Clear => Icon::MessageSquarePlus,
        Kind::Side => Icon::MessageCircleQuestion,
        Kind::Command => Icon::SquareSlash,
        Kind::Skill => Icon::Sparkles,
    }
}
