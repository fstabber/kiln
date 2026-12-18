//! Fixture-only preview controls. No provider or persistence calls.
use super::*;
use crate::preview::{Action, View};

impl Workspace {
    /// Give fixture projects a branch and an icon without reading their folders.
    pub(crate) fn preview_projects(&mut self, projects: &[(PathBuf, &str, &[u8])]) {
        for (dir, branch, icon) in projects {
            self.branches.insert(dir.clone(), (*branch).into());
            if let Some(icon) = project_icon::picture(icon) {
                self.icons.insert(dir.clone(), icon);
            }
        }
    }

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
                let mut message = Message::user(text);
                message.attachments = std::mem::take(&mut thread.draft_attachments);
                message.quotes = std::mem::take(&mut thread.draft_quotes);
                thread.messages.push(message);
                self.quote_edit = None;
                self.input.update(cx, |input, cx| input.clear(cx));
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::AttachImages { single } => {
                let thread = self.selected.and_then(|id| self.store.thread_mut(id))
                    .ok_or("attach_images needs a conversation scene")?;
                let attachments = crate::preview::sample_attachments();
                thread.draft_attachments = if *single { attachments[..1].to_vec() } else { attachments.to_vec() };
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
                if let Some(id) = self.selected { self.views.remove(&id); }
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::Theme { theme } => self.store.settings.appearance = *theme,
            Action::View { view } => self.preview_view = *view,
            Action::Panel { open } => {
                let id = self.selected.ok_or("panel needs a conversation scene")?;
                self.panel_mut(id).open = *open;
            }
            Action::Changes { split, wide } => self.preview_changes(*split, *wide, cx)?,
            Action::Scroll { pixels } => {
                if let Some(view) = self.selected.and_then(|id| self.views.get(&id)) {
                    view.list.scroll_by(px(*pixels));
                }
            }
            Action::Find { text, next } => {
                self.selected.ok_or("find needs a conversation scene")?;
                self.find.open = true;
                self.refresh_find();
                self.find.input.update(cx, |input, cx| input.set_text(&prefix(text, progress), cx));
                self.find_changed(cx);
                for _ in 0..*next {
                    self.step_find(1, cx);
                }
            }
            Action::Question => self.preview_request(QUESTIONS)?,
            Action::Approval => self.preview_request(COMMAND)?,
            Action::Background => {
                self.preview_request(BACKGROUND)?;
                let id = self.selected.ok_or("background needs a conversation scene")?;
                let task = |id: &str, description: &str| kiln_agent::BackgroundTask::new(id, description);
                let mut dev = task("1", "npm run dev");
                dev.output = "VITE v6.0 ready in 312 ms

  Local:   http://localhost:5173/".into();
                let tasks = vec![dev, task("2", "cargo watch -x test")];
                self.apply(id, AgentEvent::Background { tasks, idle: true }, PermissionMode::Manual);
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::Always => {
                let id = self.selected.ok_or("always needs a conversation scene")?;
                let turn = self.turns.get(&id).ok_or("always needs an approval request")?;
                let request = turn.approvals.first().ok_or("always needs an approval request")?.id.clone();
                let started = turn.started;
                self.decide(id, started, &request, Answer::Always, cx);
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::Permissions => self.menu = Some(Menu::Permissions),
            Action::AcpOptions => {
                let id = self.selected.ok_or("acp_options needs a conversation scene")?;
                self.preview_acp_agents();
                let agent = Agent::Acp(kiln_core::acp::AcpId(1));
                let value = |id: &str, name: &str| ModelChoice { id: id.into(), name: name.into() };
                let choice = |id: &str, name: &str, description: Option<&str>| kiln_core::OptionChoice {
                    id: id.into(), name: name.into(), description: description.map(Into::into),
                };
                let thread = self.store.thread_mut(id).ok_or("acp_options needs a thread")?;
                thread.agent = agent;
                thread.model = Some(agent.default_model().into());
                thread.choices = vec![value("dev-large", "Dev Large"), value("dev-small", "Dev Small")];
                thread.reported_model = Some("dev-large".into());
                thread.options = vec![
                    kiln_core::ProviderOption {
                        id: "thinking".into(), name: "Thinking".into(), description: None,
                        kind: kiln_core::OptionKind::Select, role: Some(kiln_core::OptionRole::Reasoning), current: "medium".into(),
                        values: vec![choice("low", "Low", None), choice("medium", "Medium", None), choice("high", "High", None)],
                    },
                    kiln_core::ProviderOption {
                        id: "mode".into(), name: "Mode".into(), description: None,
                        kind: kiln_core::OptionKind::Select, role: Some(kiln_core::OptionRole::Mode), current: "ask".into(),
                        values: vec![
                            choice("ask", "Ask", Some("Answers questions without changing files")),
                            choice("architect", "Architect", Some("Plans changes before making them")),
                            choice("code", "Code", Some("Edits files and runs commands")),
                        ],
                    },
                    kiln_core::ProviderOption {
                        id: "plan".into(), name: "Plan before acting".into(), description: None,
                        kind: kiln_core::OptionKind::Toggle, role: None, current: "true".into(), values: vec![],
                    },
                ];
                thread.option_values = vec![("mode".into(), "code".into())];
                thread.permission_mode = kiln_core::policy::PermissionMode::Manual;
                self.menu = Some(Menu::Model { agent });
                self.preview_model_column(Some(1), cx);
            }
            Action::Effort { down } => {
                let id = self.selected.ok_or("effort needs a conversation scene")?;
                let agent = self.store.thread(id).ok_or("effort needs a thread")?.agent;
                self.menu = Some(Menu::Model { agent });
                self.preview_model_column(None, cx);
                for _ in 0..*down {
                    self.move_in_model_column(1, cx);
                }
            }
            Action::Models { search, antigravity: true } => {
                let id = self.selected.ok_or("models needs a conversation scene")?;
                let agent = Agent::Antigravity;
                let choices = [
                    ("gemini-4-neon", "Gemini 4 Neon"),
                    ("gemini-4-carbon", "Gemini 4 Carbon"),
                    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
                    ("gemini-pro-orchestrator-neon", "Orchestrator (Neon)"),
                    ("gemini-pro-orchestrator", "Orchestrator (Carbon)"),
                    ("claude-opus-5-5", "Claude Opus 5.5"),
                    ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
                ].map(|(id, name)| ModelChoice { id: id.into(), name: name.into() }).to_vec();
                self.antigravity_models = Some(Ok(choices));
                if let Some(thread) = self.store.thread_mut(id) {
                    if thread.agent == agent {
                        thread.reported_model = Some("gemini-4-neon".into());
                    }
                }
                self.model_search.update(cx, |input, cx| input.set_text(search, cx));
                self.menu = Some(Menu::Model { agent });
                self.model_reveal.set(true);
            }
            Action::Models { search, antigravity: false } => {
                let direct = [
                    ("anthropic", "Anthropic", ["Claude Opus 4.5", "Claude Sonnet 4.5", "Claude Haiku 4.5"].as_slice()),
                    ("openai", "OpenAI", ["GPT-5", "GPT-5 mini", "o4-mini"].as_slice()),
                    ("google", "Google", ["Gemini 2.5 Pro", "Gemini 2.5 Flash"].as_slice()),
                ];
                let mut choices = vec![ModelChoice { id: "default".into(), name: "OpenCode default".into() }];
                let slug = |name: &str| name.to_lowercase().replace(' ', "-");
                for (key, vendor, names) in direct {
                    for name in names {
                        choices.push(ModelChoice { id: format!("{key}/{}", slug(name)), name: format!("{vendor} / {name}") });
                    }
                }
                // An OpenRouter-sized catalog, to show the list stays light at thousands of rows.
                let routed = [
                    ("anthropic", "Anthropic", "Claude"), ("deepseek", "DeepSeek", "DeepSeek"),
                    ("moonshotai", "Moonshot AI", "Kimi"), ("qwen", "Qwen", "Qwen3"), ("z-ai", "Z.ai", "GLM"),
                    ("x-ai", "xAI", "Grok"), ("meta-llama", "Meta", "Llama"), ("mistralai", "Mistral", "Mistral"),
                ];
                for (index, (key, maker, family)) in routed.iter().cycle().take(4000).enumerate() {
                    let name = format!("{family} {}.{}", 1 + index / 80, index % 10);
                    choices.push(ModelChoice {
                        id: format!("openrouter/{key}/{}-{index}", slug(&name)),
                        name: format!("OpenRouter / {maker}: {name}"),
                    });
                }
                self.opencode_models = Some(Ok(choices));
                self.model_search.update(cx, |input, cx| input.set_text(search, cx));
                self.menu = Some(Menu::Model { agent: Agent::OpenCode });
                self.model_reveal.set(true);
            }
            Action::Pick { choice } => {
                let id = self.selected.ok_or("pick needs a conversation scene")?;
                let request = self.turns.get(&id).and_then(|turn| turn.approvals.first())
                    .ok_or("pick needs a question")?.id.clone();
                self.pick_answer(id, &request, *choice, cx);
            }
            Action::Settle => {
                let id = self.selected.ok_or("settle needs a shown thread")?;
                self.set_settled(id, true, cx);
            }
            Action::Pin => {
                let id = self.selected.ok_or("pin needs a shown thread")?;
                self.pin(id, None, cx);
            }
            Action::ThreadMenu => {
                let id = self.selected.ok_or("thread_menu needs a shown thread")?;
                self.menu = Some(Menu::Thread { id });
                self.menu_at = gpui::point(gpui::px(120.), gpui::px(150.));
                cx.notify();
            }
            Action::Image { menu, notice } => {
                let image = image::RgbaImage::from_fn(640, 400, |x, y| {
                    image::Rgba([(x * 255 / 640) as u8, (y * 255 / 400) as u8, 170, 255])
                });
                let mut png = Vec::new();
                image
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .map_err(|err| err.to_string())?;
                let data = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png);
                let picture = crate::media::Picture::embedded(data.into());
                let focus = cx.focus_handle();
                let lightbox = crate::media::image_lightbox::ImageLightbox::preview("sunrise.png".into(), picture.clone(), focus);
                self.image_lightbox = Some(lightbox);
                if *menu {
                    self.show_image_menu("sunrise.png".into(), picture, gpui::point(gpui::px(560.), gpui::px(300.)), cx);
                }
                if let Some(text) = notice {
                    self.notify_save(text.clone(), cx);
                }
                cx.notify();
            }
            Action::Rename { text } => {
                let id = self.selected.ok_or("rename needs a shown thread")?;
                self.renaming = Some(id);
                self.rename_input.update(cx, |input, cx| input.set_text(text, cx));
                cx.notify();
            }
            Action::Delete => {
                let id = self.selected.ok_or("delete needs a shown thread")?;
                self.preview_delete(id, cx);
            }
            Action::ConfirmDelete => self.preview_confirm_delete(cx)?,
            Action::Hold => {}
            Action::Usage { tab, hover, confirm } => self.preview_usage(tab, *hover, *confirm, cx)?,
            Action::Update { state } => self.preview_update(state, cx)?,
            Action::Detail { mode } => {
                self.store.settings.detail = *mode;
                self.views.clear();
            }
            Action::Tools => {
                let id = self.selected.ok_or("tools needs a conversation scene")?;
                let thread = self.store.thread_mut(id).unwrap();
                let at = thread.messages.len().saturating_sub(1).max(1);
                let failed = Message { failed: true, ..Message::tool_call("Bash", "$ cargo test -p kiln-core\n") };
                let calls = [
                    Message::tool_call("Read", "file_path: src/calendar.rs"),
                    failed,
                    Message::tool_call("Edit", "file_path: src/calendar.rs"),
                ];
                thread.messages.splice(at..at, calls);
                self.open_work.insert((id, 1));
                self.views.clear();
            }
            Action::Providers => self.preview_providers(cx),
            Action::Details => self.store.settings.thread_details = true,
            Action::Terminal => {
                let id = self.selected.filter(|&id| self.checkout_dir(id).is_some())
                    .ok_or("Terminal preview needs a thread with a project. Use --scene readme.")?;
                self.preview_terminal(id, cx);
            }
            Action::SideChat { prompt, reply, stay, running } => {
                let parent = self.selected.ok_or("side_chat needs a conversation scene")?;
                let id = self.store.fork_side_chat(parent, 0).map_err(str::to_owned)?;
                let chat = self.store.thread_mut(id).ok_or("the side chat is gone")?;
                chat.title = prompt.chars().take(40).collect();
                chat.messages.push(Message::user(prompt.clone()));
                chat.messages.push(Message::agent(reply.clone()));
                if *running {
                    chat.messages.pop();
                    chat.status = Status::Running;
                }
                if let Some(id) = self.selected { self.views.remove(&id); }
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
                if *stay {
                    self.reveal_side_chat(id);
                } else {
                    self.select(Some(id), cx);
                }
            }
            Action::Goal { state } => {
                use kiln_core::goal::{Goal, GoalState};
                let id = self.selected.ok_or("goal needs a conversation scene")?;
                let thread = self.store.thread_mut(id).unwrap();
                let mut goal = Goal::new("Make the release build pass on all three platforms".into());
                goal.state = match state.as_str() {
                    "active" => GoalState::Active,
                    "paused" => GoalState::Paused,
                    "achieved" => GoalState::Achieved,
                    other => return Err(format!("unknown goal state {other}")),
                };
                thread.messages.push(Message::notice(format!("Goal set: {}", goal.text)));
                thread.goal = Some(goal);
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::Commands => {
                let id = self.selected.ok_or("commands needs a conversation scene")?;
                let command = |name: &str, hint: &str, description: &str, skill| kiln_core::commands::ProviderCommand {
                    name: name.into(), description: description.into(), hint: hint.into(), skill,
                };
                self.provider_commands(id, vec![
                    command("context", "", "Show current context usage", false),
                    command("code-review", "[low|medium|high]", "Review the current diff for correctness bugs", false),
                    command("init", "", "Initialize a new CLAUDE.md file with codebase documentation", false),
                    command("usage", "", "Show session cost, plan usage, and what's contributing to it", false),
                    command("release-notes", "", "Draft release notes from the merged pull requests", true),
                    command("frontend-design", "", "Guidance for distinctive, intentional visual design", true),
                ]);
            }
            Action::Paste { text } => {
                let id = self.selected.ok_or("paste needs a conversation scene")?;
                self.store.thread_mut(id).unwrap().draft_attachments.push(media::pasted_text(text));
            }
            Action::Cite { text, comment, prefix, suffix, editing } => {
                let id = self.selected.ok_or("cite needs a conversation scene")?;
                let thread = self.store.thread_mut(id).unwrap();
                let message = thread.messages.iter().rposition(|m| m.role == kiln_core::Role::Agent && m.tool.is_none())
                    .ok_or("cite needs an agent reply")?;
                let quote_id = thread.draft_quotes.iter().map(|q| q.id).max().unwrap_or(0) + 1;
                thread.draft_quotes.push(kiln_core::Quote { id: quote_id, message, text: text.clone(), comment: comment.clone().unwrap_or_default(), prefix: prefix.clone().unwrap_or_default(), suffix: suffix.clone().unwrap_or_default() });
                self.sync_quote_labels(cx);
                let typed = self.input.read(cx).text().to_owned();
                self.input.update(cx, |input, cx| input.set_text(&format!("{typed}{} ", kiln_core::Quote::token(quote_id)), cx));
                let thread = self.store.thread_mut(id).unwrap();
                if *editing == Some(true) {
                    let comment = comment.clone().unwrap_or_default();
                    self.quote_edit = Some((id, thread.draft_quotes.last().map_or(0, |q| q.id)));
                    self.quote_input.update(cx, |input, cx| input.set_text(&comment, cx));
                }
            }
            Action::FollowQuote => {
                let id = self.selected.ok_or("follow needs a conversation scene")?;
                let quote = self.store.thread(id)
                    .and_then(|t| t.messages.iter().rev().find_map(|m| m.quotes.first())).cloned()
                    .ok_or("follow needs a sent quote")?;
                self.reveal_quote_source(id, &quote, cx);
            }
            Action::MenuDown => self.command_row += 1,
            Action::Clear => {
                let id = self.selected.ok_or("clear needs a conversation scene")?;
                self.store.thread_mut(id).unwrap().clear_session(0);
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
            Action::Interrupted | Action::Paused => {
                let id = self.selected.ok_or("interrupted needs a conversation scene")?;
                let thread = self.store.thread_mut(id).unwrap();
                thread.status = Status::NeedsInput;
                thread.session_id = Some("preview-session".into());
                thread.messages.push(Message::agent("The first part of the change is ready. I was checking the remaining cases…"));
                thread.messages.push(Message::notice("Connection lost. The turn ended before the request was finished."));
                thread.enqueue(Prompt { body: "Check the keyboard shortcuts too.".into(), attachments: vec![], quotes: vec![] });
                if matches!(action, Action::Paused) {
                    thread.messages.pop();
                    thread.status = Status::Running;
                    self.store.recover_interrupted_turns();
                }
                if let Some(id) = self.selected { self.rebuild_transcript(id); }
            }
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
                .unwrap_or_else(|| self.home(cx).into_any_element()),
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

/// Sample questions, as Claude asks them.
const QUESTIONS: &str = r#"{"type":"control_request","request_id":"preview","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"preview","input":{"questions":[
{"question":"Which storage should the sync service use?","header":"Storage","multiSelect":false,"options":[
{"label":"SQLite","description":"One local file, no server to run."},
{"label":"Postgres","description":"Shared by several machines."},
{"label":"Plain files","description":"JSON next to the project."}]},
{"question":"Which platforms should the first release support?","header":"Platforms","multiSelect":true,"options":[
{"label":"macOS","description":""},{"label":"Linux","description":""},{"label":"Windows","description":""}]}]}}}"#;

/// A sample command for approval, as Claude asks for it.
const COMMAND: &str = r#"{"type":"control_request","request_id":"preview-command","request":{"subtype":"can_use_tool","tool_name":"Bash","tool_use_id":"preview-command","input":{"command":"cargo test -p kiln-core","description":"Run the core tests"}}}"#;

/// Sample commands left running, as Claude reports them.
const BACKGROUND: &str = r#"{"type":"system","subtype":"background_tasks_changed","tasks":[{"task_id":"1","description":"npm run dev"}]}"#;

impl Workspace {
    /// Start a stand-in turn on the shown thread that sends `request`.
    fn preview_request(&mut self, request: &str) -> Result<(), String> {
        let id = self.selected.ok_or("this action needs a conversation scene")?;
        let line = request.replace('\n', "");
        // Read the prompt, ask, then wait until Kiln closes the input.
        let script = format!("IFS= read -r line; echo '{line}'; cat >/dev/null");
        let (process, client, events) = kiln_agent::claude::fixture(&script, std::env::temp_dir())
            .map_err(|e| e.to_string())?;
        let asked = events.recv_blocking().map_err(|e| e.to_string())?;
        self.turns.insert(id, RunningTurn {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            _browser: None,
            process, client, started: Instant::now(), approvals: Vec::new(), answers: None, move_request: None,
            stream: Stream::default(), compacting: false, retitle: false, produced: false,
            recovery: Default::default(), checkpoint: 0, background: Vec::new(), idle: false,
            queued_steer: None,
        });
        if let Some(thread) = self.store.thread_mut(id) {
            thread.status = Status::Running;
        }
        self.apply(id, asked, PermissionMode::Manual);
        if let Some(id) = self.selected { self.rebuild_transcript(id); }
        Ok(())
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
