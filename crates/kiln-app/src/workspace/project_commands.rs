mod view;

use super::*;
use crate::terminal::{CommandExit, Terminal};
use kiln_core::project_commands::{CommandConfig, CommandIcon, ProjectCommand, Setup};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read};
use std::path::Path;

const CONFIG_FILE: &str = ".kiln/commands.json";
const CONFIG_LIMIT: u64 = 128 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Scope {
    project: PathBuf,
    dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    scope: Scope,
    name: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Checkout,
    App,
    Project,
}

impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Checkout => CONFIG_FILE,
            Self::App => "App defaults",
            Self::Project => "Local project settings",
        }
    }
}

#[derive(Clone)]
struct Action {
    command: ProjectCommand,
    source: Source,
    approval: String,
}

impl Action {
    fn new(command: ProjectCommand, source: Source) -> Self {
        let mut digest = Sha256::new();
        digest.update(source.label().as_bytes());
        digest.update([0]);
        digest.update(serde_json::to_vec(&command).expect("serializable command"));
        Self {
            command,
            source,
            approval: format!("{:x}", digest.finalize()),
        }
    }
}

struct Session {
    terminal: Entity<Terminal>,
    owner: u64,
    action: Action,
    trigger: Trigger,
    stopping: bool,
    observer: Option<Subscription>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Manual,
    Setup,
    Settle,
}

pub(super) struct Editor {
    project: PathBuf,
    app_defaults: bool,
    pub(super) name: Entity<TextInput>,
    pub(super) command: Entity<TextInput>,
    pub(super) preview_url: Entity<TextInput>,
    original: Option<String>,
    action: ProjectCommand,
    advanced: bool,
    error: Option<String>,
}

struct Review {
    id: u64,
    scope: Scope,
    action: Action,
    focus: FocusHandle,
}

#[derive(Default)]
pub(super) struct Commands {
    // The active checkout's configuration, for rendering only. Execution reloads it.
    shown: Option<(Scope, Result<Vec<Action>, String>)>,
    sessions: HashMap<Key, Session>,
    visible: HashMap<u64, Key>,
    waiting: HashMap<u64, (Scope, Prompt)>,
    settle_queue: HashMap<Scope, VecDeque<(u64, Action)>>,
    removing: HashSet<PathBuf>,
    pub(super) editor: Option<Editor>,
    review: Option<Review>,
}

fn read_config(dir: &Path) -> Result<CommandConfig, String> {
    let path = dir.join(CONFIG_FILE);
    let load = || -> io::Result<Vec<u8>> {
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NONBLOCK);
        }
        let file = options.open(&path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Expected a regular file",
            ));
        }
        let mut bytes = Vec::new();
        file.take(CONFIG_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > CONFIG_LIMIT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "File exceeds 128 KiB",
            ));
        }
        Ok(bytes)
    };
    let bytes = match load() {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(CommandConfig::default())
        }
        Err(error) => return Err(format!("{CONFIG_FILE}: {error}")),
    };
    let json = std::str::from_utf8(&bytes).map_err(|error| format!("{CONFIG_FILE}: {error}"))?;
    CommandConfig::parse(json).map_err(|error| format!("{CONFIG_FILE}: {error}"))
}

fn resolve(
    shared: CommandConfig,
    defaults: &CommandConfig,
    local: Option<&CommandConfig>,
) -> Result<Vec<Action>, String> {
    // A name, the setup role, and a shortcut slot belong to the highest-priority definition.
    let mut actions = BTreeMap::<String, Action>::new();
    for (config, source) in [
        (Some(&shared), Source::Checkout),
        (Some(defaults), Source::App),
        (local, Source::Project),
    ] {
        let Some(config) = config else { continue };
        config.validate()?;
        for command in &config.commands {
            if command.setup.is_some() {
                actions.retain(|_, action| action.command.setup.is_none());
            }
            if let Some(slot) = command.shortcut {
                // A higher layer owns this shortcut. The lower command stays available.
                for action in actions
                    .values_mut()
                    .filter(|action| action.command.shortcut == Some(slot))
                {
                    action.command.shortcut = None;
                }
            }
            actions.insert(command.name.clone(), Action::new(command.clone(), source));
        }
    }
    Ok(actions.into_values().collect())
}

impl Workspace {
    fn command_scope(&self, id: u64) -> Option<Scope> {
        let project = self.store.project_dir_of(id)?;
        let dir = self.checkout_dir(id)?;
        Some(Scope { project, dir })
    }

    fn resolved_actions(&self, scope: &Scope) -> Result<Vec<Action>, String> {
        resolve(
            read_config(&scope.dir)?,
            &self.store.settings.project_commands,
            self.store
                .project_commands
                .get(&scope.project)
                .map(|local| &local.config),
        )
    }

    pub(super) fn reload_project_commands(&mut self) {
        let scope = self.selected.and_then(|id| self.command_scope(id));
        self.project_actions.shown = scope.map(|scope| {
            let actions = self.resolved_actions(&scope);
            (scope, actions)
        });
    }

    pub(super) fn sync_project_commands(&mut self) {
        let current = self.selected.and_then(|id| self.command_scope(id));
        if self.project_actions.shown.as_ref().map(|(scope, _)| scope) != current.as_ref() {
            self.reload_project_commands();
        }
    }

    fn actions_shown(&self, id: u64) -> Option<&Result<Vec<Action>, String>> {
        let scope = self.command_scope(id)?;
        let (shown, actions) = self.project_actions.shown.as_ref()?;
        (*shown == scope).then_some(actions)
    }

    fn approved(&self, scope: &Scope, action: &Action) -> bool {
        self.store
            .project_commands
            .get(&scope.project)
            .and_then(|local| local.approved.get(&action.command.name))
            == Some(&action.approval)
    }

    pub(crate) fn project_command_choices(&self, id: u64) -> Vec<(String, Option<String>)> {
        let mut choices = BTreeMap::new();
        if let Some(Ok(actions)) = self.actions_shown(id) {
            for action in actions {
                choices.insert(
                    action.command.name.clone(),
                    action.command.shortcut.map(shortcut_label),
                );
            }
        }
        if let Some(scope) = self.command_scope(id) {
            for key in self
                .project_actions
                .sessions
                .keys()
                .filter(|key| key.scope == scope)
            {
                choices.entry(key.name.clone()).or_default();
            }
        }
        choices.into_iter().collect()
    }

    pub(crate) fn project_command_shortcut(
        &mut self,
        slot: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_command_modal_open()
            || self.settings_modal.is_some()
            || self.palette.is_some()
        {
            return;
        }
        let Some(id) = self.selected else { return };
        let Some(scope) = self.command_scope(id) else {
            return;
        };
        if let Ok(actions) = self.resolved_actions(&scope) {
            if let Some(action) = actions
                .into_iter()
                .find(|action| action.command.shortcut == Some(slot))
            {
                self.open_project_command(id, &action.command.name, true, window, cx);
            }
        }
    }

    pub(crate) fn run_project_action(
        &mut self,
        id: u64,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let configured = self.actions_shown(id).is_some_and(|actions| {
            actions
                .as_ref()
                .is_ok_and(|actions| actions.iter().any(|action| action.command.name == name))
        });
        self.open_project_command(id, name, configured, window, cx);
    }

    pub(crate) fn open_project_command(
        &mut self,
        id: u64,
        name: &str,
        retry: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.command_scope(id) else {
            return;
        };
        let key = Key {
            scope: scope.clone(),
            name: name.into(),
        };
        if self
            .project_actions
            .sessions
            .get(&key)
            .is_some_and(|session| !retry || session.terminal.read(cx).command_exit().is_none())
        {
            self.show_project_command(id, key, cx);
            return;
        }
        let action = self.resolved_actions(&scope).and_then(|actions| {
            actions
                .into_iter()
                .find(|action| action.command.name == name)
                .ok_or_else(|| format!("{name} is no longer configured in this checkout."))
        });
        self.reload_project_commands();
        let action = match action {
            Ok(action) => action,
            Err(error) => {
                drop(window.prompt(
                    gpui::PromptLevel::Warning,
                    "Couldn’t load project command",
                    Some(&error),
                    &["OK"],
                    cx,
                ));
                cx.notify();
                return;
            }
        };
        if self.approved(&scope, &action) {
            self.run_manual_action(id, scope, action, window, cx);
            return;
        }

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.project_actions.review = Some(Review {
            id,
            scope,
            action,
            focus,
        });
        cx.notify();
    }

    fn trust_project_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Review {
            id, scope, action, ..
        }) = self.project_actions.review.take()
        else {
            return;
        };
        window.focus(&self.input.focus_handle(cx), cx);
        let still_matches = self.command_scope(id).as_ref() == Some(&scope)
            && self.resolved_actions(&scope).is_ok_and(|actions| {
                actions
                    .iter()
                    .any(|current| current.approval == action.approval)
            });
        if !still_matches {
            self.reload_project_commands();
            cx.notify();
            drop(window.prompt(
                gpui::PromptLevel::Warning,
                "Command changed",
                Some("Open the command again to review the current definition."),
                &["OK"],
                cx,
            ));
            return;
        }
        self.store
            .project_commands
            .entry(scope.project.clone())
            .or_default()
            .approved
            .insert(action.command.name.clone(), action.approval.clone());
        self.save();
        self.run_manual_action(id, scope, action, window, cx);
        cx.notify();
    }

    fn run_manual_action(
        &mut self,
        id: u64,
        scope: Scope,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let trigger =
            if action.command.setup.is_some() && self.store.pending_setup.contains(&scope.dir) {
                Trigger::Setup
            } else {
                Trigger::Manual
            };
        if let Err(error) = self.launch_project_command(id, scope, action, trigger, cx) {
            drop(window.prompt(
                gpui::PromptLevel::Warning,
                "Couldn’t start project command",
                Some(&error),
                &["OK"],
                cx,
            ));
        }
    }

    fn launch_project_command(
        &mut self,
        id: u64,
        scope: Scope,
        action: Action,
        trigger: Trigger,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.project_actions.removing.contains(&scope.dir) {
            return Err("The checkout is being removed.".into());
        }
        if !self.approved(&scope, &action) {
            return Err(format!(
                "Review and trust {} in the Run menu.",
                action.command.name
            ));
        }
        let key = Key {
            scope,
            name: action.command.name.clone(),
        };
        if let Some(session) = self.project_actions.sessions.get(&key) {
            if session.terminal.read(cx).command_exit().is_none() {
                let same = session.action.approval == action.approval && session.trigger == trigger;
                if trigger != Trigger::Settle {
                    self.show_project_command(id, key, cx);
                }
                return if same {
                    Ok(())
                } else {
                    Err("Stop the running command before starting this definition.".into())
                };
            }
        }
        let view = Terminal::run_command(&key.scope.dir, &action.command.command, self.theme, cx)
            .map_err(|error| error.to_string())?;
        let observed = key.clone();
        let observer = cx.observe(&view, move |this, view, cx| {
            if let Some(exit) = view.read(cx).command_exit() {
                this.project_command_finished(&observed, exit, cx);
            }
        });
        if let Some(url) = action
            .command
            .preview_url
            .as_deref()
            .filter(|_| cfg!(target_os = "macos"))
        {
            let tab = crate::browser::restore(id, url);
            self.open_tab(
                id,
                Tab::Browser {
                    id: tab,
                    title: action.command.name.clone().into(),
                },
                cx,
            );
        }
        let foreground = trigger == Trigger::Manual
            || trigger == Trigger::Setup && action.command.setup != Some(Setup::Background);
        self.project_actions.sessions.insert(
            key.clone(),
            Session {
                terminal: view,
                owner: id,
                action,
                trigger,
                stopping: false,
                observer: Some(observer),
            },
        );
        if foreground {
            self.show_project_command(id, key, cx);
        }
        cx.notify();
        Ok(())
    }

    fn show_project_command(&mut self, id: u64, key: Key, cx: &mut Context<Self>) {
        self.project_actions.visible.insert(id, key);
        cx.notify();
    }

    fn stop_project_command(&mut self, key: &Key, cx: &mut Context<Self>) {
        if let Some(session) = self.project_actions.sessions.get_mut(key) {
            if session.terminal.read(cx).command_exit().is_none() {
                session.stopping = true;
                session
                    .terminal
                    .update(cx, |terminal, _| terminal.stop_command());
                cx.notify();
            }
        }
    }

    fn project_command_finished(&mut self, key: &Key, exit: CommandExit, cx: &mut Context<Self>) {
        let Some(session) = self.project_actions.sessions.get_mut(key) else {
            return;
        };
        // Status is terminal state, while these effects must run exactly once.
        session.observer.take();
        let id = session.owner;
        let trigger = session.trigger;
        let was_stopping = session.stopping;
        match trigger {
            Trigger::Manual => {}
            Trigger::Setup => {
                let waiting: Vec<_> = self
                    .project_actions
                    .waiting
                    .iter()
                    .filter(|(_, (scope, _))| scope == &key.scope)
                    .map(|(id, _)| *id)
                    .collect();
                if exit.success() {
                    let still_setup = self.resolved_actions(&key.scope).is_ok_and(|actions| {
                        actions.iter().any(|action| {
                            action.command.setup.is_some()
                                && action.approval
                                    == self.project_actions.sessions[key].action.approval
                                && self.approved(&key.scope, action)
                        })
                    });
                    if still_setup {
                        self.store.pending_setup.remove(&key.scope.dir);
                    }
                }
                for waiting_id in waiting.iter().copied() {
                    let Some((scope, prompt)) = self.project_actions.waiting.remove(&waiting_id)
                    else {
                        continue;
                    };
                    if self.command_scope(waiting_id).as_ref() != Some(&scope) {
                        continue;
                    }
                    if exit.success() && !self.store.pending_setup.contains(&scope.dir) {
                        self.start_turn(waiting_id, prompt, cx);
                    } else {
                        let reason = if exit.success() {
                            "The setup definition changed while it was running.".into()
                        } else {
                            exit.label()
                        };
                        self.setup_notice(
                            waiting_id,
                            format!(
                                "Project setup did not complete. {}. The agent has not started.",
                                reason.trim_end_matches('.')
                            ),
                            true,
                            cx,
                        );
                        self.show_project_command(waiting_id, key.clone(), cx);
                    }
                }
                if waiting.is_empty() && !exit.success() {
                    self.setup_notice(
                        id,
                        format!("Project setup did not complete. {}.", exit.label()),
                        false,
                        cx,
                    );
                    if self.command_scope(id).as_ref() == Some(&key.scope) {
                        self.show_project_command(id, key.clone(), cx);
                    }
                }
            }
            Trigger::Settle if exit.success() => {
                self.project_actions.sessions.remove(key);
                self.project_actions.visible.retain(|_, shown| shown != key);
                self.start_settle_command(&key.scope, cx);
            }
            Trigger::Settle => {
                self.project_actions.settle_queue.remove(&key.scope);
                self.setup_notice(id, format!("{} · {}", key.name, exit.label()), false, cx);
                if self.command_scope(id).as_ref() == Some(&key.scope) {
                    self.show_project_command(id, key.clone(), cx);
                }
            }
        }
        if was_stopping && trigger != Trigger::Settle {
            self.start_settle_command(&key.scope, cx);
        }
        self.save();
        cx.notify();
    }

    pub(super) fn setup_notice(
        &mut self,
        id: u64,
        text: String,
        blocked: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(thread) = self.store.thread_mut(id) {
            if blocked {
                thread.status = Status::NeedsInput;
            }
            thread.unread |= self.selected != Some(id);
            thread.messages.push(Message::notice(text).at(now()));
            self.views.remove(&id);
        }
        self.save();
        cx.notify();
    }

    pub(super) fn setup_created_checkout(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(scope) = self.command_scope(id) else {
            return;
        };
        match self.resolved_actions(&scope) {
            Ok(actions) => {
                let Some(action) = actions
                    .into_iter()
                    .find(|action| action.command.setup.is_some())
                else {
                    return;
                };
                if action.command.setup == Some(Setup::Wait) {
                    self.store.pending_setup.insert(scope.dir.clone());
                }
                if let Err(error) =
                    self.launch_project_command(id, scope, action, Trigger::Setup, cx)
                {
                    self.setup_notice(id, error, false, cx);
                }
            }
            Err(error) => {
                self.store.pending_setup.insert(scope.dir);
                self.setup_notice(
                    id,
                    format!("Couldn’t load project setup. {error}"),
                    false,
                    cx,
                );
            }
        }
        self.save();
    }

    /// Returns true while a new checkout needs blocking setup before this prompt.
    pub(super) fn wait_for_project_setup(
        &mut self,
        id: u64,
        request: &Prompt,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(scope) = self.command_scope(id) else {
            return false;
        };
        if !self.store.pending_setup.contains(&scope.dir) {
            return false;
        }
        let action = match self.resolved_actions(&scope) {
            Ok(actions) => match actions
                .into_iter()
                .find(|action| action.command.setup.is_some())
            {
                Some(action) => action,
                None => {
                    self.store.pending_setup.remove(&scope.dir);
                    return false;
                }
            },
            Err(error) => {
                self.setup_notice(
                    id,
                    format!("Couldn’t load project setup. {error}"),
                    true,
                    cx,
                );
                return true;
            }
        };
        let background = action.command.setup == Some(Setup::Background);
        if background {
            self.store.pending_setup.remove(&scope.dir);
        } else {
            let key = Key {
                scope: scope.clone(),
                name: action.command.name.clone(),
            };
            if self
                .project_actions
                .sessions
                .get(&key)
                .is_some_and(|session| {
                    session.trigger == Trigger::Setup
                        && session.action.approval == action.approval
                        && session
                            .terminal
                            .read(cx)
                            .command_exit()
                            .is_some_and(|exit| !exit.success())
                })
            {
                self.setup_notice(
                    id,
                    "Retry project setup in the command output before starting the agent.".into(),
                    true,
                    cx,
                );
                self.show_project_command(id, key, cx);
                return true;
            }
        }
        match self.launch_project_command(id, scope.clone(), action, Trigger::Setup, cx) {
            Ok(()) if !background => {
                self.project_actions
                    .waiting
                    .insert(id, (scope, request.clone()));
                if let Some(thread) = self.store.thread_mut(id) {
                    thread.status = Status::Running;
                }
                self.save();
                cx.notify();
            }
            Ok(()) => {}
            Err(error) => self.setup_notice(id, error, !background, cx),
        }
        !background
    }

    pub(super) fn stop_waiting_setup(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((scope, _)) = self.project_actions.waiting.get(&id) else {
            return;
        };
        let keys: Vec<_> = self
            .project_actions
            .sessions
            .iter()
            .filter(|(key, session)| &key.scope == scope && session.trigger == Trigger::Setup)
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            self.stop_project_command(&key, cx);
        }
    }

    pub(super) fn project_commands_on_settle(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(scope) = self.command_scope(id) else {
            return;
        };
        let stopping: Vec<_> = self
            .project_actions
            .sessions
            .iter()
            .filter(|(key, session)| {
                key.scope == scope && session.owner == id && session.action.command.stop_on_settle
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in stopping {
            self.stop_project_command(&key, cx);
        }
        if !self
            .store
            .thread(id)
            .is_some_and(|thread| matches!(thread.checkout, Checkout::Worktree { .. }))
        {
            return;
        }
        let actions = match self.resolved_actions(&scope) {
            Ok(actions) => actions,
            Err(error) => {
                self.setup_notice(id, error, false, cx);
                return;
            }
        };
        let mut queued = VecDeque::new();
        for action in actions
            .into_iter()
            .filter(|action| action.command.run_on_settle)
        {
            if self.approved(&scope, &action) {
                queued.push_back((id, action));
            } else {
                self.setup_notice(
                    id,
                    format!(
                        "{} was skipped. Trust it in the Run menu to run it when settling.",
                        action.command.name
                    ),
                    false,
                    cx,
                );
            }
        }
        if !queued.is_empty() {
            self.project_actions
                .settle_queue
                .entry(scope.clone())
                .or_default()
                .append(&mut queued);
            self.start_settle_command(&scope, cx);
        }
    }

    fn start_settle_command(&mut self, scope: &Scope, cx: &mut Context<Self>) {
        let active = self.project_actions.sessions.iter().any(|(key, session)| {
            &key.scope == scope
                && session.terminal.read(cx).command_exit().is_none()
                && (session.trigger == Trigger::Settle || session.stopping)
        });
        if active {
            return;
        }
        while let Some((id, action)) = self
            .project_actions
            .settle_queue
            .get_mut(scope)
            .and_then(VecDeque::pop_front)
        {
            if self.command_scope(id).as_ref() != Some(scope) {
                continue;
            }
            if !self.resolved_actions(scope).is_ok_and(|actions| {
                actions
                    .iter()
                    .any(|current| current.approval == action.approval)
            }) {
                self.setup_notice(
                    id,
                    format!("{} changed before it could run.", action.command.name),
                    false,
                    cx,
                );
                continue;
            }
            if let Err(error) =
                self.launch_project_command(id, scope.clone(), action, Trigger::Settle, cx)
            {
                self.setup_notice(id, error, false, cx);
                continue;
            }
            return;
        }
        self.project_actions.settle_queue.remove(scope);
    }

    pub(super) fn close_project_commands(&mut self, cx: &mut Context<Self>) {
        self.project_actions.waiting.clear();
        self.project_actions.settle_queue.clear();
        for (_, session) in self.project_actions.sessions.drain() {
            session.terminal.update(cx, |terminal, _| terminal.close());
        }
    }

    pub(super) fn forget_project_commands(&mut self, project: &Path, cx: &mut Context<Self>) {
        self.project_actions
            .waiting
            .retain(|_, (scope, _)| scope.project != project);
        self.project_actions
            .visible
            .retain(|_, key| key.scope.project != project);
        self.project_actions
            .settle_queue
            .retain(|scope, _| scope.project != project);
        self.project_actions.sessions.retain(|key, session| {
            if key.scope.project != project {
                return true;
            }
            session.terminal.update(cx, |terminal, _| terminal.close());
            false
        });
        if let Some(local) = self.store.project_commands.get_mut(project) {
            local.approved.clear();
        }
    }

    pub(crate) fn begin_project_command_cleanup(
        &mut self,
        dir: &Path,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.project_actions.sessions.iter().any(|(key, session)| {
            key.scope.dir == dir && session.terminal.read(cx).command_exit().is_none()
        }) {
            return false;
        }
        self.project_actions.removing.insert(dir.to_path_buf())
    }

    pub(crate) fn finish_project_command_cleanup(&mut self, dir: &Path, removed: bool) {
        self.project_actions.removing.remove(dir);
        if removed {
            self.store.pending_setup.remove(dir);
            self.project_actions
                .sessions
                .retain(|key, _| key.scope.dir != dir);
            self.project_actions
                .visible
                .retain(|_, key| key.scope.dir != dir);
            self.project_actions
                .settle_queue
                .retain(|scope, _| scope.dir != dir);
        }
    }
}

fn trust_description(action: &ProjectCommand) -> String {
    let mut contexts =
        vec!["Kiln can run this command in this project with your local account’s access."];
    if action.setup.is_some() {
        contexts.push("Runs automatically in newly created worktrees.");
    }
    if action.run_on_settle {
        contexts.push("Runs automatically when settling a thread in its worktree.");
    }
    if action.preview_url.is_some() {
        contexts.push("Opens the configured preview URL when it starts.");
    }
    let mut text = contexts.join("\n");
    if let Some(url) = &action.preview_url {
        text.push('\n');
        text.push_str(url);
    }
    text
}

fn shortcut_label(slot: u8) -> String {
    if cfg!(target_os = "macos") {
        format!("⌘⌥{slot}")
    } else {
        format!("Ctrl+Alt+{slot}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(json: &str) -> CommandConfig {
        CommandConfig::parse(json).unwrap()
    }

    #[test]
    fn resolves_project_overrides_and_keeps_other_commands() {
        let shared = config(
            r#"{"commands":[
            {"name":"Install","command":"shared-install","setup":"wait"},
            {"name":"Dev","command":"shared-dev","shortcut":1},
            {"name":"Test","command":"shared-test"}
        ]}"#,
        );
        let defaults = config(
            r#"{"commands":[
            {"name":"Test","command":"default-test"}
        ]}"#,
        );
        let local = config(
            r#"{"commands":[
            {"name":"Setup","command":"local-setup","setup":"background"},
            {"name":"Debug","command":"local-debug","shortcut":1}
        ]}"#,
        );
        let actions = resolve(shared, &defaults, Some(&local)).unwrap();
        let actual: Vec<_> = actions
            .iter()
            .map(|action| {
                (
                    action.command.name.as_str(),
                    action.command.command.as_str(),
                    action.command.shortcut,
                )
            })
            .collect();
        assert_eq!(
            actual,
            [
                ("Debug", "local-debug", Some(1)),
                ("Dev", "shared-dev", None),
                ("Setup", "local-setup", None),
                ("Test", "default-test", None),
            ]
        );
    }

    #[test]
    fn approval_changes_with_script_source_and_lifecycle() {
        let command = config(r#"{"commands":[{"name":"Dev","command":"npm run dev"}]}"#)
            .commands
            .remove(0);
        let base = Action::new(command.clone(), Source::Checkout);
        let mut edited = command.clone();
        edited.command.push_str(" -- --port 8080");
        assert_ne!(
            base.approval,
            Action::new(edited, Source::Checkout).approval
        );
        assert_ne!(
            base.approval,
            Action::new(command.clone(), Source::Project).approval
        );
        let mut automatic = command;
        automatic.setup = Some(Setup::Wait);
        assert_ne!(
            base.approval,
            Action::new(automatic, Source::Checkout).approval
        );
    }

    #[cfg(all(feature = "preview", unix))]
    #[gpui::test]
    fn new_checkout_holds_agent_until_trusted_setup_succeeds(cx: &mut gpui::TestAppContext) {
        use gpui::{size, VisualTestContext};

        cx.executor().allow_parking();
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("worktree with spaces");
        std::fs::create_dir_all(checkout.join(".kiln")).unwrap();
        let path = checkout.join(CONFIG_FILE);
        let write = |command: &str| {
            let config = serde_json::json!({"commands":[{"name":"Setup", "command": command, "setup":"wait"}]});
            std::fs::write(&path, config.to_string()).unwrap();
        };
        write("touch setup-started; exit 23");

        let mut store = Store::default();
        let project = store.add_project(temp.path());
        let id = store.add_thread(project, Agent::Codex, 0).unwrap();
        store.thread_mut(id).unwrap().move_to(Checkout::Worktree {
            path: checkout.clone(),
            branch: "feature".into(),
            base: "main".into(),
        });
        store.workspace.selected = Some(id);
        cx.update(crate::commands::bind_keys);
        let window = cx.open_window(size(px(1200.), px(800.)), |window, cx| {
            Workspace::preview(store, window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        window
            .update(&mut cx, |workspace, window, cx| {
                workspace.setup_created_checkout(id, cx);
                assert!(workspace.store.pending_setup.contains(&checkout));
                assert!(workspace.project_actions.sessions.is_empty());
                workspace.open_project_command(id, "Setup", false, window, cx);
                assert!(workspace.project_command_modal_open());
                assert!(workspace.project_actions.sessions.is_empty());
                workspace.trust_project_command(window, cx);
                workspace.send(
                    id,
                    Prompt {
                        body: "Work on my request".into(),
                        ..Prompt::default()
                    },
                    cx,
                );
                assert_eq!(workspace.store.thread(id).unwrap().status, Status::Running);
                assert!(workspace.turns.is_empty());
            })
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let failed = window
                .update(&mut cx, |workspace, _, _| {
                    workspace.store.thread(id).unwrap().status == Status::NeedsInput
                })
                .unwrap();
            if failed {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Expected setup failure before the agent started"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(checkout.join("setup-started").exists());
        assert!(!temp.path().join("setup-started").exists());
        write("touch setup-finished");
        window
            .update(&mut cx, |workspace, window, cx| {
                assert!(workspace.turns.is_empty());
                assert_eq!(
                    workspace
                        .store
                        .thread(id)
                        .unwrap()
                        .resume_prompt()
                        .unwrap()
                        .body,
                    "Work on my request"
                );
                workspace.open_project_command(id, "Setup", true, window, cx);
                assert!(
                    workspace.project_command_modal_open(),
                    "The edited setup needs fresh approval"
                );
                workspace.trust_project_command(window, cx);
            })
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = window
                .update(&mut cx, |workspace, _, _| {
                    !workspace.store.pending_setup.contains(&checkout)
                })
                .unwrap();
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "Expected successful retry to clear the setup gate"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(checkout.join("setup-finished").exists());
    }
}
