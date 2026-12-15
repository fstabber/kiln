use super::{goals, media, now, Agent, Context, Message, Prompt, Status, Thread, Workspace};

impl Workspace {
    pub(super) fn try_steer(&self, id: u64, prompt: &Prompt, queued: bool) -> Result<(), String> {
        let turn = self
            .turns
            .get(&id)
            .filter(|turn| !turn.process.stop_requested())
            .ok_or("the turn is ending")?;
        if queued && (turn.idle || turn.compacting) {
            return Err("the agent has no turn that can accept a steer".into());
        }
        let text = kiln_core::Quote::expand_for_provider(&prompt.body, &prompt.quotes);
        let body = match self.store.thread(id).map(|thread| thread.agent) {
            Some(Agent::Codex | Agent::OpenCode) => {
                media::save_documents(&self.scratch_dir(id), &text, &prompt.attachments)?
            }
            _ => text,
        };
        let sent = if queued {
            turn.client.steer_queued(&body, &prompt.attachments)
        } else {
            turn.client.steer(&body, &prompt.attachments)
        };
        sent.map_err(|error| error.to_string())
    }

    pub(super) fn record_steer(&mut self, id: u64, prompt: Prompt) {
        let checkout = self.checkout_dir(id);
        if let Some(thread) = self.store.thread_mut(id) {
            let mut message = Message::user(prompt.body).at(now());
            message.attachments = prompt.attachments;
            message.quotes = prompt.quotes;
            message.checkout_dir = checkout;
            thread.messages.push(message);
        }
        self.views.remove(&id);
    }

    pub(super) fn pending_queued_steer(&self, id: u64) -> Option<usize> {
        self.turns.get(&id).and_then(|turn| turn.queued_steer)
    }

    pub(crate) fn steer_oldest_queued(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected {
            self.steer_queued(id, 0, cx);
        }
    }

    pub(super) fn steer_queued(&mut self, id: u64, index: usize, cx: &mut Context<Self>) {
        let Some(thread) = self
            .store
            .thread(id)
            .filter(|thread| thread.status == Status::Running && thread.agent.supports_steering())
        else {
            return;
        };
        let Some(prompt) = thread.queue.get(index) else {
            return;
        };
        if self.pending_queued_steer(id).is_some() {
            return;
        }
        let goal = goals::parse_command(&prompt.body);
        if goal == Some(goals::Command::Show) {
            self.goal_command(id, goals::Command::Show, cx);
            if let Some(thread) = self.store.thread_mut(id) {
                thread.queue.remove(index);
            }
        } else if goal.is_none() && is_slash_command(&prompt.body) {
            if let Some(thread) = self.store.thread_mut(id) {
                thread.queue[..=index].rotate_right(1);
            }
        } else {
            let result = match goal {
                Some(command)
                    if self
                        .turns
                        .get(&id)
                        .is_some_and(|turn| !turn.process.stop_requested()) =>
                {
                    self.try_goal_command(id, command, true, cx)
                }
                Some(_) => Err("the turn is ending".into()),
                None => self.try_steer(id, prompt, true),
            };
            match result {
                Ok(()) => {
                    if let Some(turn) = self.turns.get_mut(&id) {
                        turn.queued_steer = Some(index);
                    }
                }
                Err(reason) => {
                    if let Some(thread) = self.store.thread_mut(id) {
                        note_refusal(thread, &reason);
                    }
                    self.views.remove(&id);
                }
            }
        }
        self.save();
        cx.notify();
    }

    /// Editing or removing an earlier row shifts the pending row left.
    pub(super) fn queued_entry_removed(&mut self, id: u64, index: usize) {
        if let Some(pending) = self
            .turns
            .get_mut(&id)
            .and_then(|turn| turn.queued_steer.as_mut())
        {
            if index < *pending {
                *pending -= 1;
            }
        }
    }

    pub(super) fn finish_queued_steer(&mut self, id: u64, result: Result<(), String>) {
        let Some(index) = self
            .turns
            .get_mut(&id)
            .and_then(|turn| turn.queued_steer.take())
        else {
            return;
        };
        let Some(thread) = self.store.thread_mut(id) else {
            return;
        };
        if let Some(prompt) = settle_steer(thread, index, result) {
            self.record_steer(id, prompt);
        }
        self.views.remove(&id);
    }

    pub(super) fn hold_unconfirmed_queue(&mut self, id: u64) {
        let Some(thread) = self.store.thread_mut(id) else {
            return;
        };
        // The provider may have accepted the message before its connection
        // closed. Keep it available, but don't send it again automatically.
        if thread.status == Status::Idle {
            thread.status = Status::NeedsInput;
        }
        thread.messages.push(Message::notice(
            "The turn ended before the provider confirmed the steer. The message is still queued and is on hold.",
        ).at(now()));
        self.views.remove(&id);
    }
}

fn note_refusal(thread: &mut Thread, reason: &str) {
    thread.messages.push(
        Message::notice(format!("Message still queued. Could not steer: {reason}")).at(now()),
    );
}

fn settle_steer(thread: &mut Thread, index: usize, result: Result<(), String>) -> Option<Prompt> {
    match result {
        Ok(()) => Some(thread.queue.remove(index)),
        Err(reason) => {
            note_refusal(thread, &reason);
            None
        }
    }
}

pub(super) fn is_slash_command(body: &str) -> bool {
    body.split_whitespace()
        .next()
        .and_then(|word| word.strip_prefix('/'))
        .is_some_and(|name| {
            name.starts_with(|ch: char| ch.is_ascii_alphabetic())
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b':'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::{Attachment, AttachmentContent, Store};

    #[test]
    fn a_refusal_keeps_the_queue_and_acceptance_takes_only_the_selected_prompt() {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        let thread = store.thread_mut(id).unwrap();
        let selected = Prompt {
            body: "second".into(),
            attachments: vec![Attachment {
                name: "notes.txt".into(),
                content: AttachmentContent::Text("Some notes".into()),
            }],
            quotes: vec![],
        };
        thread.enqueue(Prompt {
            body: "first".into(),
            ..Prompt::default()
        });
        thread.enqueue(selected.clone());
        thread.enqueue(Prompt {
            body: "third".into(),
            ..Prompt::default()
        });
        let original_queue = thread.queue.clone();

        assert_eq!(settle_steer(thread, 1, Err("turn is ending".into())), None);
        assert_eq!(thread.queue, original_queue);
        assert!(thread
            .messages
            .last()
            .unwrap()
            .body
            .contains("turn is ending"));
        assert_eq!(settle_steer(thread, 1, Ok(())), Some(selected));
        assert_eq!(
            thread.queue,
            [original_queue[0].clone(), original_queue[2].clone()]
        );
    }

    #[test]
    fn a_slash_command_has_to_start_the_prompt() {
        assert!(is_slash_command("  /compact"));
        assert!(is_slash_command("/plugin:action argument"));
        assert!(!is_slash_command("/tmp/file.txt is ready"));
        assert!(!is_slash_command("Please run /compact"));
        assert!(!is_slash_command("/"));
    }
}
