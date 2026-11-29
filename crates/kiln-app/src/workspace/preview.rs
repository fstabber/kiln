//! Fixture-only preview controls. No provider or persistence calls.
use super::*;
use crate::preview::{Action, View};

impl Workspace {
    pub(crate) fn preview_step(
        &mut self,
        action: &Action,
        progress: f32,
        first: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match action {
            Action::Type { text } => {
                let text = prefix(text, progress);
                self.input.update(cx, |input, cx| input.set_text(&text, cx));
            }
            Action::Submit => {
                let text = self.input.read(cx).text().to_owned();
                let thread = self
                    .selected
                    .and_then(|id| self.store.thread_mut(id))
                    .ok_or("submit needs a conversation scene")?;
                thread.messages.push(Message::user(text));
                self.input.update(cx, |input, cx| input.clear(cx));
                self.transcript_built = None;
            }
            Action::Reply { text } => {
                let thread = self
                    .selected
                    .and_then(|id| self.store.thread_mut(id))
                    .ok_or("reply needs a conversation scene")?;
                if first {
                    thread.messages.push(Message::agent(""));
                }
                thread.messages.last_mut().unwrap().body = prefix(text, progress);
                self.parsed.clear();
                self.transcript_built = None;
            }
            Action::Theme { theme } => self.store.settings.appearance = *theme,
            Action::View { view } => self.preview_view = *view,
            Action::Panel { open } => {
                let id = self.selected.ok_or("panel needs a conversation scene")?;
                self.panel_mut(id).open = *open;
            }
            Action::Scroll { pixels } => self.transcript.scroll_by(px(*pixels)),
            Action::Hold => {}
            Action::Usage { tab, hover, confirm } => self.preview_usage(tab, *hover, *confirm, cx)?,
        }
        cx.notify();
        Ok(())
    }

    pub(super) fn preview_content(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let content = match self.preview_view {
            View::Workspace => return None,
            View::Sidebar => self.sidebar(window, cx).into_any_element(),
            View::Thread => self
                .selected
                .map(|id| self.thread(id, window, cx))
                .unwrap_or_else(|| self.empty_state(cx).into_any_element()),
            View::Composer => {
                let thread = self.selected.and_then(|id| self.store.thread(id))?;
                div()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .size_full()
                    .child(self.composer(thread, window, cx))
                    .into_any_element()
            }
        };
        Some(
            div()
                .size_full()
                .flex()
                .bg(self.theme.window)
                .font_family(self.theme.font)
                .text_color(self.theme.text)
                .child(content)
                .into_any_element(),
        )
    }
}

fn prefix(text: &str, progress: f32) -> String {
    text.chars()
        .take((text.chars().count() as f32 * progress).ceil() as usize)
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn typing_does_not_split_unicode_characters() {
        assert_eq!(super::prefix("a🦀界", 0.5), "a🦀");
        assert_eq!(super::prefix("a🦀界", 1.0), "a🦀界");
    }
}
