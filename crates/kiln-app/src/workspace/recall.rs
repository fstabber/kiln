//! Bringing back earlier prompts of a thread in its composer with ArrowUp and ArrowDown.
use super::Workspace;
use crate::text_input::Recall;
use gpui::{Context, Window};
use kiln_core::{Message, Role};

/// The earlier prompt shown in the composer.
pub(crate) struct Recalled {
    thread: u64,
    /// Which prompt it is, counting back from the newest.
    index: usize,
    /// The text as recalled, to tell whether it has been edited since.
    text: String,
    /// The composer says its attachments were left out.
    noted: bool,
}

/// What a key press does, given the prompt shown now (if any) and how many exist.
#[derive(Debug, PartialEq, Eq)]
enum Step {
    /// Show the prompt at this index, counting back from the newest.
    Show(usize),
    /// Go back to the empty composer.
    Empty,
    Stay,
}

fn step(direction: Recall, shown: Option<usize>, count: usize) -> Step {
    match (direction, shown) {
        (Recall::Older, None) if count > 0 => Step::Show(0),
        (Recall::Older, Some(i)) if i + 1 < count => Step::Show(i + 1),
        (Recall::Newer, Some(0)) => Step::Empty,
        (Recall::Newer, Some(i)) => Step::Show(i - 1),
        _ => Step::Stay,
    }
}

/// The prompts the user sent in a thread, newest first.
fn sent(messages: &[Message]) -> impl Iterator<Item = &Message> {
    messages.iter().rev().filter(|message| message.role == Role::User && !message.body.is_empty())
}

impl Workspace {
    /// Move through the shown thread's earlier prompts. Only an empty
    /// composer starts this, and only a prompt left as recalled continues it.
    pub(super) fn recall_prompt(&mut self, direction: Recall, window: &Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let text = self.input.read(cx).text().to_owned();
        let shown = match &self.recalled {
            Some(recalled) if recalled.thread == id && recalled.text == text => Some(recalled.index),
            _ => None,
        };
        // Menus own the arrow keys while they are open, and a draft is the user's own.
        if shown.is_none()
            && (!text.is_empty()
                || self.suggestions_visible(window, cx)
                || self.command_menu(window, cx).is_some())
        {
            return;
        }
        let Some(thread) = self.store.thread(id) else { return };
        let (body, attachments, issued) = match step(direction, shown, sent(&thread.messages).count()) {
            Step::Stay => return,
            Step::Empty => (String::new(), 0, vec![]),
            Step::Show(index) => {
                let Some(message) = sent(&thread.messages).nth(index) else { return };
                // The quotes come back in the draft under new names.
                let (body, issued) = kiln_core::Quote::reissue(&message.body, &message.quotes, &thread.draft_quotes);
                self.recalled = Some(Recalled { thread: id, index, text: body.clone(), noted: false });
                (body, message.attachments.len(), issued)
            }
        };
        if let Some(thread) = self.store.thread_mut(id) {
            thread.draft_quotes.extend(issued);
        }
        self.sync_quote_labels(cx);
        let was_noted = self.recalled.as_ref().is_some_and(|recalled| recalled.noted);
        if body.is_empty() {
            self.recalled = None;
        }
        self.input.update(cx, |input, cx| input.replace_text(&body, cx));
        // Dismiss the menus the recalled text would open, so the next key goes on through the prompts.
        self.dismissed_slash = Some(body);
        self.dismissed_file_query = self.input.read(cx).reference_query();
        self.file_suggestions.clear();
        let note = (attachments > 0).then(|| {
            let (files, these) = if attachments == 1 { ("attachment", "it was") } else { ("attachments", "they were") };
            format!("This prompt had {attachments} {files}; {these} not added again.")
        });
        if let Some(recalled) = &mut self.recalled {
            recalled.noted = note.is_some();
        }
        if note.is_some() || was_noted {
            self.set_attachment_error(id, note, cx);
        }
        cx.notify();
    }

    /// Once the recalled text is edited it is a draft like any other.
    pub(super) fn forget_edited_recall(&mut self, cx: &mut Context<Self>) {
        let Some(recalled) = &self.recalled else { return };
        if self.input.read(cx).text() == recalled.text {
            return;
        }
        let (id, noted) = (recalled.thread, recalled.noted);
        self.recalled = None;
        if noted {
            self.set_attachment_error(id, None, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_prompts_come_newest_first_and_stop_at_the_oldest() {
        assert_eq!(step(Recall::Older, None, 3), Step::Show(0));
        assert_eq!(step(Recall::Older, Some(0), 3), Step::Show(1));
        assert_eq!(step(Recall::Older, Some(2), 3), Step::Stay);
        assert_eq!(step(Recall::Older, None, 0), Step::Stay);
    }

    #[test]
    fn newer_prompts_lead_back_to_the_empty_composer() {
        assert_eq!(step(Recall::Newer, Some(2), 3), Step::Show(1));
        assert_eq!(step(Recall::Newer, Some(0), 3), Step::Empty);
        assert_eq!(step(Recall::Newer, None, 3), Step::Stay);
    }

    #[test]
    fn only_what_the_user_sent_is_recalled() {
        let messages = vec![
            Message::user("first"),
            Message::agent("reply"),
            Message::user(""),
            Message::user("second"),
        ];
        let bodies: Vec<_> = sent(&messages).map(|message| message.body.as_str()).collect();
        assert_eq!(bodies, ["second", "first"]);
    }
}
