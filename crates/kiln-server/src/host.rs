//! The server's projects and threads, the agent turns it runs for them, and
//! the ordered changes its clients follow.
//!
//! Turns belong to the server, not to a connection: a client may come and go
//! while a turn runs, and finds its transcript and waiting requests when it
//! returns. State is saved shortly after every change. A turn that a restart
//! cut short continues on its own, unless it waited for the user or the
//! server crashed repeatedly while it ran; then it waits, paused.

use crate::auth::{now, random_hex};
use crate::config::write_private;
use kiln_agent::{antigravity, claude, codex, opencode, AgentEvent, ApprovalRequest, Client};
use kiln_agent::process::Process;
use kiln_agent::project_commands::{read_config, resolve, Action};
use kiln_core::goal::{self, Command as GoalCommand, Goal};
use kiln_core::policy;
use kiln_core::project_commands::{CommandConfig, Setup};
use kiln_core::remote::{
    self, Answer, Approval, Change, CommandOutput, CommandRun, Decision, GoalAction, NewCheckout, NewThread,
    ProjectSummary, SecretAnswer, SecretRequest, Sent, ServerInfo, Snapshot, ThreadDetail, ThreadSummary,
};
use kiln_core::{Agent, Attachment, AttachmentContent, Checkout, Message, Prompt, Role, Status, Store, Thread};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const STATE_FILE: &str = "state.json";
/// Changes kept for clients that reconnect; older ones need a new snapshot.
const LOG_EVENTS: usize = 20_000;
const LOG_BYTES: usize = 64 << 20;
/// The most a single batch of changes carries.
const BATCH_BYTES: usize = 8 << 20;
/// Retried requests are recognized for this long.
const REQUEST_MEMORY_SECS: u64 = 24 * 60 * 60;
const MAX_REQUESTS: usize = 2_000;
const SAVE_EVERY: Duration = Duration::from_millis(250);
/// Crash recoveries in a row after which a thread waits for the user.
const MAX_RECOVERIES: u32 = 3;
/// How often the secrets folders are checked for requests.
const SECRETS_EVERY: Duration = Duration::from_millis(400);
const SECRETS_DIR: &str = "secrets";

/// A request the server could not carry out, with how to put it to the client.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    NotFound(String),
    Conflict(String),
    Invalid(String),
    Failed(String),
}

type Result<T> = std::result::Result<T, Refusal>;

/// What is saved: the store, and what must survive a restart besides it.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    store: Store,
    /// Threads with an agent running, so a restart can report them interrupted.
    #[serde(default)]
    live: BTreeSet<u64>,
    /// Of those, the ones waiting for the user: an approval, an answer or a secret.
    #[serde(default)]
    waiting: BTreeSet<u64>,
    #[serde(default)]
    requests: Vec<Remembered>,
    /// The server stopped on request, rather than crashing.
    #[serde(default)]
    clean: bool,
    /// Crash recoveries in a row of each thread whose turn has not ended since.
    #[serde(default)]
    recoveries: BTreeMap<u64, u32>,
}

/// How the server treats its threads.
#[derive(Clone, Debug)]
pub struct Options {
    /// Continue turns a restart cut short.
    pub resume_after_restart: bool,
    pub secrets: crate::config::Secrets,
}

impl Default for Options {
    fn default() -> Self {
        Self { resume_after_restart: true, secrets: crate::config::Secrets::default() }
    }
}

/// The outcome of a request a client may retry.
#[derive(Clone, Serialize, Deserialize)]
struct Remembered {
    key: String,
    at: u64,
    response: serde_json::Value,
}

/// What a turn does.
enum Run {
    /// Answer the prompt, which is already in the transcript.
    Turn(Prompt),
    /// Hand a `/goal` command to the provider as it was typed.
    Goal(GoalCommand),
    /// Have the agent name the thread again, outside the conversation.
    Retitle,
}

struct Turn {
    /// Tells this turn's events from those of an earlier one.
    token: u64,
    process: Process,
    client: Client,
    started: Instant,
    dir: PathBuf,
    approvals: Vec<(u64, ApprovalRequest)>,
    /// Secrets the agent waits for.
    secrets: Vec<SecretRequest>,
    text: String,
    background: Vec<kiln_agent::BackgroundTask>,
}

#[derive(Default)]
struct Log {
    seq: u64,
    events: VecDeque<(u64, Arc<str>)>,
    bytes: usize,
}

impl Log {
    fn push(&mut self, change: Change) {
        self.seq += 1;
        let event = remote::Event { seq: self.seq, change };
        let json: Arc<str> = serde_json::to_string(&event).unwrap_or_default().into();
        self.bytes += json.len();
        self.events.push_back((self.seq, json));
        while self.events.len() > LOG_EVENTS || self.bytes > LOG_BYTES {
            let Some((_, old)) = self.events.pop_front() else { break };
            self.bytes -= old.len();
        }
    }

    /// The oldest change a client can still continue from.
    fn first(&self) -> u64 {
        self.events.front().map_or(self.seq + 1, |(seq, _)| *seq)
    }
}

struct Inner {
    store: Store,
    turns: HashMap<u64, Turn>,
    log: Log,
    requests: Vec<Remembered>,
    /// Messages of each thread that clients have been told about.
    published: HashMap<u64, usize>,
    summaries: HashMap<u64, ThreadSummary>,
    next_approval: u64,
    next_token: u64,
    dirty: bool,
    stopping: bool,
    /// Project commands by checkout folder and name: running, or their last run.
    commands: HashMap<(PathBuf, String), crate::commands::Run>,
    /// Threads whose first request waits for their checkout's setup to succeed.
    waiting: HashMap<u64, Prompt>,
    recoveries: BTreeMap<u64, u32>,
}

pub struct Host {
    inner: Mutex<Inner>,
    changed: Condvar,
    saving: Mutex<()>,
    data: PathBuf,
    pub info: ServerInfo,
    pub epoch: String,
    pub agents: Vec<Agent>,
    /// Renders visualization previews, when the server has a browser.
    browser: Option<crate::visualize::Browser>,
    options: Options,
}

impl Host {
    /// Load the saved state from `data`, continuing or reporting turns a restart cut short.
    pub fn open(
        data: &Path,
        info: ServerInfo,
        agents: Vec<Agent>,
        browser: Option<crate::visualize::Browser>,
        options: Options,
    ) -> std::result::Result<Arc<Self>, String> {
        let path = data.join(STATE_FILE);
        let mut saved: Saved = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| format!("{} is damaged and was left as it is: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
        };
        saved.store.normalize();
        let recovered = recover(&mut saved, options.resume_after_restart);
        let interrupted = recovered.paused + recovered.resume.len();
        let published = saved.store.projects.iter().flat_map(|p| &p.threads)
            .map(|t| (t.id, t.messages.len())).collect();
        let inner = Inner {
            store: saved.store,
            turns: HashMap::new(),
            log: Log::default(),
            requests: saved.requests,
            published,
            summaries: HashMap::new(),
            next_approval: 1,
            next_token: 1,
            dirty: interrupted > 0,
            stopping: false,
            commands: HashMap::new(),
            waiting: HashMap::new(),
            recoveries: saved.recoveries,
        };
        if recovered.paused > 0 {
            log::warn!("{} turn(s) were interrupted when the server last stopped; they wait, paused", recovered.paused);
        }
        if !recovered.resume.is_empty() {
            log::info!("continuing {} turn(s) the last stop interrupted", recovered.resume.len());
        }
        let host = Arc::new(Self {
            inner: Mutex::new(inner),
            changed: Condvar::new(),
            saving: Mutex::new(()),
            data: data.to_path_buf(),
            info,
            epoch: random_hex::<8>(),
            agents,
            browser,
            options,
        });
        host.save()?;
        for id in recovered.resume {
            if let Err(e) = host.resume(id) {
                log::warn!("thread {id}: could not continue: {e:?}");
            }
        }
        let watcher = Arc::downgrade(&host);
        std::thread::spawn(move || {
            let mut swept = Instant::now() - Duration::from_secs(3600);
            loop {
                std::thread::sleep(SECRETS_EVERY);
                let Some(host) = watcher.upgrade() else { return };
                host.watch_secrets();
                if swept.elapsed() > Duration::from_secs(600) {
                    host.sweep_secrets();
                    swept = Instant::now();
                }
            }
        });
        let saver = Arc::downgrade(&host);
        std::thread::spawn(move || loop {
            std::thread::sleep(SAVE_EVERY);
            let Some(host) = saver.upgrade() else { return };
            if let Err(e) = host.save_if_dirty() {
                log::error!("{e}");
            }
        });
        Ok(host)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` on the state, waking clients that wait for changes it made.
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut inner = self.lock();
        let before = inner.log.seq;
        let result = f(&mut inner);
        if inner.log.seq != before {
            self.changed.notify_all();
        }
        result
    }

    fn save_if_dirty(&self) -> std::result::Result<(), String> {
        if self.lock().dirty { self.save() } else { Ok(()) }
    }

    /// Write the state now.
    pub fn save(&self) -> std::result::Result<(), String> {
        let _saving = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let json = {
            let mut inner = self.lock();
            inner.dirty = false;
            let cutoff = now().saturating_sub(REQUEST_MEMORY_SECS);
            inner.requests.retain(|r| r.at >= cutoff);
            let excess = inner.requests.len().saturating_sub(MAX_REQUESTS);
            inner.requests.drain(..excess);
            #[derive(Serialize)]
            struct SavedRef<'a> {
                store: &'a Store,
                live: BTreeSet<u64>,
                waiting: BTreeSet<u64>,
                requests: &'a [Remembered],
                clean: bool,
                recoveries: &'a BTreeMap<u64, u32>,
            }
            serde_json::to_vec(&SavedRef {
                store: &inner.store,
                live: inner.turns.keys().copied().collect(),
                waiting: inner.turns.iter()
                    .filter(|(_, turn)| !turn.approvals.is_empty() || !turn.secrets.is_empty())
                    .map(|(id, _)| *id).collect(),
                requests: &inner.requests,
                clean: inner.stopping,
                recoveries: &inner.recoveries,
            })
        };
        let json = json.map_err(|e| format!("Could not save the server's state: {e}"))?;
        write_private(&self.data.join(STATE_FILE), &json)
            .map_err(|e| format!("Could not save the server's state in {}: {e}", self.data.display()))
    }

    /// Stop every running agent and save, so the next start continues them.
    pub fn shut_down(&self) {
        let processes: Vec<Process> = self.with(|inner| {
            inner.stopping = true;
            for run in inner.commands.values() {
                run.stop();
            }
            inner.turns.values().map(|turn| turn.process.clone()).collect()
        });
        if let Err(e) = self.save() {
            log::error!("{e}");
        }
        for process in &processes {
            process.stop();
        }
        // Give the agents a moment to exit before the service manager ends what remains.
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !self.lock().turns.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let inner = self.lock();
        Snapshot {
            seq: inner.log.seq,
            epoch: self.epoch.clone(),
            server: self.info.clone(),
            agents: self.agents.clone(),
            projects: inner.store.projects.iter().map(|project| ProjectSummary {
                dir: project.dir.display().to_string(),
                name: project.name.clone(),
                threads: project.threads.iter().filter_map(|t| summary(&inner, t.id)).collect(),
            }).collect(),
        }
    }

    pub fn thread(&self, id: u64) -> Result<ThreadDetail> {
        let inner = self.lock();
        let thread = inner.store.thread(id).ok_or_else(|| gone(id))?;
        let turn = inner.turns.get(&id);
        Ok(ThreadDetail {
            seq: inner.log.seq,
            epoch: self.epoch.clone(),
            thread: summary(&inner, id).ok_or_else(|| gone(id))?,
            messages: thread.messages.clone(),
            approvals: approvals(thread, turn),
            secrets: turn.map(|t| t.secrets.clone()).unwrap_or_default(),
            live_text: turn.map(|t| shown_text(&t.text)).unwrap_or_default(),
            background: turn.map(|t| background(&t.background)).unwrap_or_default(),
        })
    }

    /// Inspect the known checkout without holding the host lock during Git I/O.
    pub fn checkout_changes(&self, id: u64) -> Result<remote::CheckoutChanges> {
        let (_, dir) = scope(&self.lock(), id)?;
        use kiln_agent::changes;
        if !changes::is_work_tree(&dir).map_err(|error| {
            Refusal::Conflict(format!("Could not inspect the server checkout: {error}"))
        })? {
            return Err(Refusal::Conflict("This checkout is not in a Git working tree.".into()));
        }
        let files = changes::read(&dir).map_err(|error| {
            Refusal::Conflict(format!("Could not read the server checkout changes: {error}"))
        })?;
        let mut response = remote::CheckoutChanges { files: Vec::new(), truncated: false };
        let mut remaining: usize = 512 * 1024;
        for file in files {
            let Some(budget) = remaining.checked_sub(file.path.len() + 1) else {
                response.truncated = true;
                break;
            };
            let mut patch = String::new();
            for line in file.lines {
                let available = budget - patch.len();
                if line.len() >= available {
                    if patch.is_empty() {
                        patch.push_str(&line[..line.floor_char_boundary(available)]);
                    }
                    response.truncated = true;
                    break;
                }
                patch.push_str(&line);
                patch.push('\n');
            }
            remaining = budget - patch.len();
            response.files.push(remote::CheckoutFileChange { path: file.path, patch });
            if response.truncated {
                break;
            }
        }
        Ok(response)
    }

    /// The changes after `after`, waiting up to `wait` for one. `None` when the
    /// client must take a new snapshot. The result is a JSON array.
    pub fn changes(&self, epoch: &str, after: u64, wait: Duration) -> Option<(u64, String)> {
        let deadline = Instant::now() + wait;
        let mut inner = self.lock();
        if epoch != self.epoch || after > inner.log.seq || after + 1 < inner.log.first() {
            return None;
        }
        while inner.log.seq == after && !inner.stopping {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            inner = self.changed.wait_timeout(inner, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        if after + 1 < inner.log.first() {
            return None;
        }
        let mut json = String::from("[");
        let mut last = after;
        for (seq, event) in inner.log.events.iter().skip_while(|(seq, _)| *seq <= after) {
            if last != after && json.len() + event.len() > BATCH_BYTES {
                break;
            }
            if last != after {
                json.push(',');
            }
            json.push_str(event);
            last = *seq;
        }
        json.push(']');
        Some((last, json))
    }

    /// Remember the outcome of a request a client may send again.
    fn remembered(&self, key: Option<String>) -> Option<serde_json::Value> {
        let key = key?;
        self.lock().requests.iter().find(|r| r.key == key).map(|r| r.response.clone())
    }

    fn remember(inner: &mut Inner, key: Option<String>, response: &impl Serialize) {
        if let (Some(key), Ok(response)) = (key, serde_json::to_value(response)) {
            inner.requests.push(Remembered { key, at: now(), response });
            inner.dirty = true;
        }
    }

    pub fn add_project(&self, dir: &str) -> Result<ProjectSummary> {
        let dir = Path::new(dir.trim());
        if !dir.is_absolute() {
            return Err(Refusal::Invalid("Give the project's folder as an absolute path on the server.".into()));
        }
        let dir = dir.canonicalize().map_err(|e| {
            Refusal::Invalid(format!("The server cannot open {}: {e}", dir.display()))
        })?;
        if !dir.is_dir() {
            return Err(Refusal::Invalid(format!("{} is not a folder.", dir.display())));
        }
        Ok(self.with(|inner| {
            let known = inner.store.projects.iter().any(|p| p.dir == dir);
            let index = inner.store.add_project(&dir);
            let project = &inner.store.projects[index];
            let summary = ProjectSummary {
                dir: project.dir.display().to_string(),
                name: project.name.clone(),
                threads: project.threads.iter().filter_map(|t| summary(inner, t.id)).collect(),
            };
            if !known {
                inner.log.push(Change::Project { dir: summary.dir.clone(), name: summary.name.clone() });
                inner.dirty = true;
            }
            summary
        }))
    }

    pub fn new_thread(self: &Arc<Self>, request: NewThread) -> Result<ThreadSummary> {
        let key = request.request_id.as_ref().map(|id| format!("thread:{id}"));
        if let Some(response) = self.remembered(key.clone()) {
            return serde_json::from_value(response).map_err(|e| Refusal::Failed(e.to_string()));
        }
        let dir = PathBuf::from(&request.project);
        let (project_name, prefix) = self.with(|inner| {
            let project = inner.store.projects.iter().find(|p| p.dir == dir)?;
            Some((project.name.clone(), inner.store.settings.branch_prefix.resolve(None)))
        }).ok_or_else(|| Refusal::NotFound(format!("The server has no project at {}.", request.project)))?;
        if let Agent::Acp(_) = request.agent {
            return Err(Refusal::Invalid(LOCAL_ACP.into()));
        }
        if let Some(mode) = request.permission_mode {
            if !request.agent.permission_modes().contains(&mode) {
                return Err(Refusal::Invalid(format!("{} does not offer that permission mode.", request.agent.name())));
            }
        }
        // Git may take a moment; nothing else waits for it.
        let checkout = match request.checkout {
            NewCheckout::Project => Checkout::Project,
            NewCheckout::Worktree => {
                let plan = kiln_agent::worktree::Plan {
                    branch: kiln_core::checkout::branch_name(&prefix, "", kiln_core::NEW_THREAD_TITLE),
                    base: kiln_agent::worktree::Base::Head,
                    carry_changes: false,
                    fetch: false,
                };
                let root = kiln_agent::worktree::root(&self.data, &project_name);
                kiln_agent::worktree::create(&dir, &root, &plan)
                    .map_err(|e| Refusal::Failed(format!("Could not make a worktree: {e}")))?
                    .checkout
            }
        };
        self.with(|inner| {
            if let Some(response) = key.as_ref().and_then(|key| inner.requests.iter().find(|r| &r.key == key)) {
                return serde_json::from_value(response.response.clone()).map_err(|e| Refusal::Failed(e.to_string()));
            }
            let index = inner.store.projects.iter().position(|p| p.dir == dir)
                .ok_or_else(|| Refusal::NotFound(format!("The server has no project at {}.", request.project)))?;
            let id = inner.store.add_thread(index, request.agent, now()).ok_or_else(|| gone(0))?;
            let thread = inner.store.thread_mut(id).ok_or_else(|| gone(id))?;
            if let Some(model) = request.model.filter(|m| !m.trim().is_empty()) {
                thread.model = Some(model);
            }
            if request.effort.is_some() {
                thread.effort = request.effort;
            }
            if let Some(mode) = request.permission_mode {
                thread.permission_mode = mode;
            }
            let worktree = checkout != Checkout::Project;
            thread.checkout = checkout;
            if worktree {
                self.set_up_checkout(inner, id);
            }
            inner.published.insert(id, 0);
            publish(inner, id);
            let summary = summary(inner, id).ok_or_else(|| gone(id))?;
            Self::remember(inner, key, &summary);
            inner.dirty = true;
            Ok(summary)
        })
    }

    /// Send `text` to thread `id`: start a turn, or queue it behind the running
    /// one. A `/goal` command goes to the provider's goal instead.
    pub fn send(self: &Arc<Self>, id: u64, request: remote::SendMessage) -> Result<Sent> {
        if let Some(command) = goal::parse_command(&request.text).filter(|_| request.attachments.is_empty()) {
            let manages_goal = self.with(|inner| {
                Ok(inner.store.thread(id).ok_or_else(|| gone(id))?.agent.supports_goals())
            })?;
            if manages_goal {
                self.goal_command(id, command)?;
                return Ok(Sent::Started);
            }
        }
        let key = request.request_id.as_ref().map(|r| format!("send:{id}:{r}"));
        if let Some(response) = self.remembered(key.clone()) {
            return serde_json::from_value(response).map_err(|e| Refusal::Failed(e.to_string()));
        }
        let prompt = Prompt { body: request.text, attachments: request.attachments, quotes: vec![] };
        if prompt.is_empty() {
            return Err(Refusal::Invalid("The message is empty.".into()));
        }
        for attachment in &prompt.attachments {
            if matches!(attachment.content, AttachmentContent::Visualization { .. }) {
                return Err(Refusal::Invalid("Visualizations cannot be sent to an agent.".into()));
            }
        }
        self.with(|inner| {
            if let Some(response) = key.as_ref().and_then(|key| inner.requests.iter().find(|r| &r.key == key)) {
                return serde_json::from_value(response.response.clone()).map_err(|e| Refusal::Failed(e.to_string()));
            }
            if inner.stopping {
                return Err(Refusal::Conflict("The server is shutting down.".into()));
            }
            let busy = inner.turns.contains_key(&id) || inner.waiting.contains_key(&id);
            let thread = inner.store.thread_mut(id).ok_or_else(|| gone(id))?;
            let sent = if busy {
                thread.enqueue(prompt);
                Sent::Queued
            } else {
                let mut message = Message::user(prompt.body.clone()).at(now());
                message.attachments = prompt.attachments.clone();
                thread.messages.push(message);
                thread.touch(now());
                self.begin(inner, id, prompt);
                Sent::Started
            };
            publish(inner, id);
            Self::remember(inner, key, &sent);
            inner.dirty = true;
            Ok(sent)
        })
    }

    /// Continue a stopped, failed or interrupted turn.
    pub fn resume(self: &Arc<Self>, id: u64) -> Result<()> {
        self.with(|inner| {
            if inner.turns.contains_key(&id) || inner.waiting.contains_key(&id) {
                return Err(Refusal::Conflict("The thread is already running.".into()));
            }
            let thread = inner.store.thread_mut(id).ok_or_else(|| gone(id))?;
            let prompt = thread.resume_prompt()
                .ok_or_else(|| Refusal::Conflict("There is nothing to resume in this thread.".into()))?;
            if prompt.body == kiln_core::store::CONTINUE_PROMPT {
                thread.messages.push(Message::user(prompt.body.clone()).at(now()));
            }
            thread.touch(now());
            self.begin(inner, id, prompt);
            publish(inner, id);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Ask the running agent of thread `id` to stop, or stop waiting for its
    /// checkout's setup. The end of a running turn arrives as a change.
    pub fn stop(&self, id: u64) -> Result<()> {
        self.with(|inner| {
            inner.store.thread(id).ok_or_else(|| gone(id))?;
            if let Some(turn) = inner.turns.get(&id) {
                turn.client.stop(&turn.process);
                return Ok(());
            }
            if inner.waiting.remove(&id).is_some() {
                if let Some(thread) = inner.store.thread_mut(id) {
                    thread.touch(now());
                    thread.stop_turn();
                }
                // Setup nobody else waits for stops too.
                if let Ok((project, dir)) = scope(inner, id) {
                    let others = inner.waiting.keys().any(|&other| scope(inner, other).is_ok_and(|(_, d)| d == dir));
                    let setup = actions(inner, &project, &dir).ok()
                        .and_then(|actions| actions.into_iter().find(|a| a.command.setup.is_some()));
                    if let (false, Some(setup)) = (others, setup) {
                        if let Some(run) = inner.commands.get(&(dir, setup.command.name)) {
                            run.stop();
                        }
                    }
                }
                publish(inner, id);
                inner.dirty = true;
            }
            Ok(())
        })
    }

    /// Change the goal of thread `id`.
    pub fn goal(self: &Arc<Self>, id: u64, action: GoalAction) -> Result<()> {
        let command = match action {
            GoalAction::Set { text } => match goal::parse_command(&format!("/goal {text}")) {
                Some(command @ GoalCommand::Set(_)) => command,
                _ => return Err(Refusal::Invalid("Say what the goal is.".into())),
            },
            GoalAction::Pause => GoalCommand::Pause,
            GoalAction::Resume => GoalCommand::Resume,
            GoalAction::Clear => GoalCommand::Clear,
        };
        self.goal_command(id, command)
    }

    /// Hand a goal command to the provider, as the desktop app does with `/goal`.
    fn goal_command(self: &Arc<Self>, id: u64, command: GoalCommand) -> Result<()> {
        self.with(|inner| {
            if inner.waiting.contains_key(&id) {
                return Err(Refusal::Conflict("Wait for project setup to finish, or stop the thread, first.".into()));
            }
            let running = inner.turns.contains_key(&id);
            let thread = inner.store.thread_mut(id).ok_or_else(|| gone(id))?;
            let show = command == GoalCommand::Show;
            let command = match goal::prepare(thread.agent, thread.goal.as_ref(), thread.handoff, command) {
                Ok(command) => command,
                Err(note) if show => {
                    thread.messages.push(Message::notice(note).at(now()));
                    publish(inner, id);
                    inner.dirty = true;
                    return Ok(());
                }
                Err(note) => return Err(Refusal::Conflict(note)),
            };
            if running {
                // Only a change to the goal being worked on can join a running turn.
                let turn = &inner.turns[&id];
                return match command {
                    GoalCommand::Pause | GoalCommand::Resume | GoalCommand::Clear => turn.client.goal(&command)
                        .map_err(|e| Refusal::Conflict(format!("Could not change the goal: {e}"))),
                    _ => Err(Refusal::Conflict("Wait for the turn to finish, or stop it, before setting a goal.".into())),
                };
            }
            let known = thread.session_id.is_some();
            thread.touch(now());
            match command {
                GoalCommand::Set(text) => {
                    if thread.title == kiln_core::NEW_THREAD_TITLE {
                        thread.title = text.chars().take(40).collect();
                    }
                    thread.messages.push(Message::user(goal::typed(&GoalCommand::Set(text.clone()))).at(now()));
                    thread.goal = Some(Goal::new(text.clone()));
                    self.start(inner, id, Run::Goal(GoalCommand::Set(text)));
                }
                // Nothing in the provider to change before its first turn.
                command if !known => goal::change_locally(&mut thread.goal, &command),
                command => self.start(inner, id, Run::Goal(command)),
            }
            publish(inner, id);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Have the agent name thread `id` again from its conversation, and let it
    /// name the thread from now on. Without a session to ask, the thread is
    /// named from its first message.
    pub fn retitle(self: &Arc<Self>, id: u64) -> Result<()> {
        self.with(|inner| {
            if inner.turns.contains_key(&id) || inner.waiting.contains_key(&id) {
                return Err(Refusal::Conflict("Wait for the turn to finish before renaming the thread.".into()));
            }
            let thread = inner.store.thread_mut(id).ok_or_else(|| gone(id))?;
            if thread.messages.is_empty() {
                return Err(Refusal::Conflict("There is nothing to name the thread from yet.".into()));
            }
            thread.title_locked = false;
            if thread.session_id.is_none() || thread.handoff {
                thread.reset_title();
            } else {
                self.start(inner, id, Run::Retitle);
            }
            publish(inner, id);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Start a side chat of thread `id`: a thread of its own that continues
    /// from the conversation as it is now, with the same agent and checkout.
    pub fn side_chat(&self, id: u64) -> Result<ThreadSummary> {
        self.with(|inner| {
            inner.store.thread(id).ok_or_else(|| gone(id))?;
            let side = inner.store.fork_side_chat(id, now()).map_err(|e| Refusal::Conflict(e.into()))?;
            inner.published.insert(side, 0);
            publish(inner, side);
            inner.dirty = true;
            summary(inner, side).ok_or_else(|| gone(side))
        })
    }

    /// The project commands that apply in thread `id`'s checkout.
    pub fn commands(&self, id: u64) -> Result<Vec<remote::ProjectCommand>> {
        let inner = self.lock();
        let (project, dir) = scope(&inner, id)?;
        let actions = actions(&inner, &project, &dir).map_err(Refusal::Conflict)?;
        Ok(actions.into_iter().map(|action| remote::ProjectCommand {
            run: inner.commands.get(&(dir.clone(), action.command.name.clone())).map(command_run),
            trusted: trusted(&inner, &project, &action),
            name: action.command.name,
            command: action.command.command,
            source: action.source.label().to_string(),
            setup: action.command.setup,
            approval: action.approval,
        }).collect())
    }

    /// Trust command `name` of thread `id`'s project, exactly as `approval` identifies it.
    pub fn trust_command(&self, id: u64, name: &str, approval: &str) -> Result<()> {
        self.with(|inner| {
            let (project, dir) = scope(inner, id)?;
            let action = find_action(inner, &project, &dir, name)?;
            if action.approval != approval {
                return Err(Refusal::Conflict("The command changed since it was shown. Review it again.".into()));
            }
            inner.store.project_commands.entry(project).or_default().approved.insert(action.command.name, action.approval);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Run command `name` in thread `id`'s checkout. It must be trusted.
    pub fn run_command(self: &Arc<Self>, id: u64, name: &str) -> Result<()> {
        self.with(|inner| {
            let (project, dir) = scope(inner, id)?;
            let action = find_action(inner, &project, &dir, name)?;
            self.launch(inner, &project, dir, &action).map_err(Refusal::Conflict)
        })
    }

    pub fn stop_command(&self, id: u64, name: &str) -> Result<()> {
        let inner = self.lock();
        let (_, dir) = scope(&inner, id)?;
        let run = inner.commands.get(&(dir, name.to_string()))
            .ok_or_else(|| Refusal::NotFound(format!("{name} has not run in this checkout.")))?;
        run.stop();
        Ok(())
    }

    pub fn command_output(&self, id: u64, name: &str) -> Result<CommandOutput> {
        let inner = self.lock();
        let (_, dir) = scope(&inner, id)?;
        let run = inner.commands.get(&(dir, name.to_string()))
            .ok_or_else(|| Refusal::NotFound(format!("{name} has not run in this checkout.")))?;
        Ok(CommandOutput { run: command_run(run), output: run.output() })
    }

    /// Replace the commands project `dir` defines on the server.
    pub fn set_project_commands(&self, dir: &str, config: CommandConfig) -> Result<()> {
        config.validate().map_err(Refusal::Invalid)?;
        self.with(|inner| {
            let dir = PathBuf::from(dir);
            if !inner.store.projects.iter().any(|p| p.dir == dir) {
                return Err(Refusal::NotFound(format!("The server has no project at {}.", dir.display())));
            }
            inner.store.project_commands.entry(dir).or_default().config = config;
            inner.dirty = true;
            Ok(())
        })
    }

    /// Start `action` in `dir`, unless it already runs there.
    fn launch(self: &Arc<Self>, inner: &mut Inner, project: &Path, dir: PathBuf, action: &Action) -> std::result::Result<(), String> {
        let name = action.command.name.clone();
        if !trusted(inner, project, action) {
            return Err(format!(
                "Trust the project command {name} before it runs. It runs `{}` from {}.",
                action.command.command, action.source.label()
            ));
        }
        let key = (dir.clone(), name.clone());
        if inner.commands.get(&key).is_some_and(|run| run.ended.is_none()) {
            return Ok(());
        }
        let host = Arc::downgrade(self);
        let (finished_dir, finished_name) = key.clone();
        let run = crate::commands::Run::start(&dir, &action.command.command, move |success| {
            if let Some(host) = host.upgrade() {
                host.command_finished(finished_dir, finished_name, success);
            }
        }).map_err(|e| format!("Could not start {name}: {e}"))?;
        log::info!("running project command {name} in {}", dir.display());
        inner.log.push(Change::Command { dir: dir.display().to_string(), name, run: CommandRun { running: true, success: None } });
        inner.commands.insert(key, run);
        Ok(())
    }

    fn command_finished(self: &Arc<Self>, dir: PathBuf, name: String, success: bool) {
        self.with(|inner| {
            let Some(run) = inner.commands.get_mut(&(dir.clone(), name.clone())) else { return };
            run.ended = Some(success);
            inner.log.push(Change::Command {
                dir: dir.display().to_string(), name: name.clone(), run: CommandRun { running: false, success: Some(success) },
            });
            if inner.stopping {
                return;
            }
            let waiters: Vec<u64> = inner.waiting.keys().copied()
                .filter(|&id| scope(inner, id).is_ok_and(|(_, d)| d == dir)).collect();
            let is_setup = inner.store.projects.iter().find(|p| p.dir == dir || p.threads.iter().any(|t| t.checkout.dir(&p.dir) == dir))
                .map(|p| p.dir.clone())
                .and_then(|project| actions(inner, &project, &dir).ok())
                .is_some_and(|actions| actions.iter().any(|a| a.command.name == name && a.command.setup.is_some()));
            if !is_setup {
                return;
            }
            if success {
                inner.store.pending_setup.remove(&dir);
            }
            for id in waiters {
                let Some(prompt) = inner.waiting.remove(&id) else { continue };
                if success {
                    self.start(inner, id, Run::Turn(prompt));
                } else if let Some(thread) = inner.store.thread_mut(id) {
                    thread.status = Status::NeedsInput;
                    thread.messages.push(Message::notice(format!(
                        "Project setup {name} failed. Read its output, fix the problem, then resume to run it again."
                    )).at(now()));
                }
                publish(inner, id);
            }
            inner.dirty = true;
        });
    }

    /// Run the setup a new checkout of thread `id` needs. Setup that waits
    /// holds the thread's first request until it succeeds.
    fn set_up_checkout(self: &Arc<Self>, inner: &mut Inner, id: u64) {
        let Ok((project, dir)) = scope(inner, id) else { return };
        let setup = match actions(inner, &project, &dir) {
            Ok(actions) => actions.into_iter().find(|a| a.command.setup.is_some()),
            Err(error) => {
                inner.store.pending_setup.insert(dir);
                notice(inner, id, format!("Couldn’t load project setup. {error}"));
                return;
            }
        };
        let Some(action) = setup else { return };
        if action.command.setup == Some(Setup::Wait) {
            inner.store.pending_setup.insert(dir.clone());
        }
        if let Err(error) = self.launch(inner, &project, dir, &action) {
            notice(inner, id, error);
        }
    }

    /// Start a turn for `prompt`, or hold it while the checkout's setup runs.
    fn begin(self: &Arc<Self>, inner: &mut Inner, id: u64, prompt: Prompt) {
        if !self.wait_for_setup(inner, id, &prompt) {
            self.start(inner, id, Run::Turn(prompt));
        }
    }

    /// Whether `prompt` must wait for the setup of thread `id`'s new checkout.
    fn wait_for_setup(self: &Arc<Self>, inner: &mut Inner, id: u64, prompt: &Prompt) -> bool {
        let Ok((project, dir)) = scope(inner, id) else { return false };
        if !inner.store.pending_setup.contains(&dir) {
            return false;
        }
        let action = match actions(inner, &project, &dir) {
            Ok(actions) => match actions.into_iter().find(|a| a.command.setup.is_some()) {
                Some(action) => action,
                None => {
                    inner.store.pending_setup.remove(&dir);
                    return false;
                }
            },
            Err(error) => {
                blocked(inner, id, format!("Couldn’t load project setup. {error}"));
                return true;
            }
        };
        let background = action.command.setup == Some(Setup::Background);
        if background {
            inner.store.pending_setup.remove(&dir);
        }
        match self.launch(inner, &project, dir, &action) {
            Ok(()) if background => false,
            Ok(()) => {
                inner.waiting.insert(id, prompt.clone());
                if let Some(thread) = inner.store.thread_mut(id) {
                    thread.status = Status::Running;
                    thread.messages.push(Message::notice(format!(
                        "Waiting for project setup {} to finish.", action.command.name
                    )).at(now()));
                }
                true
            }
            Err(error) if background => {
                notice(inner, id, error);
                false
            }
            Err(error) => {
                blocked(inner, id, error);
                true
            }
        }
    }

    /// Answer request `approval` of thread `id`. The first answer wins; later
    /// ones, from this client or another, are refused.
    pub fn answer(&self, id: u64, approval: u64, answer: Answer) -> Result<()> {
        self.with(|inner| {
            let Inner { store, turns, .. } = &mut *inner;
            let thread = store.thread_mut(id).ok_or_else(|| gone(id))?;
            let turn = turns.get_mut(&id).filter(|turn| !turn.process.stop_requested())
                .ok_or_else(|| Refusal::Conflict("The turn that asked has ended.".into()))?;
            let index = turn.approvals.iter().position(|(n, _)| *n == approval)
                .ok_or_else(|| Refusal::Conflict("This request was already answered or withdrawn.".into()))?;
            let request = &turn.approvals[index].1;
            let note = if request.questions.is_empty() {
                let decision = answer.decision
                    .ok_or_else(|| Refusal::Invalid("Choose allow, always or deny.".into()))?;
                let allow = decision != Decision::Deny;
                let note = answer_note(&turn.client, request, allow, false);
                if decision == Decision::Always {
                    for grant in policy::grants_for(&thread.policy, &request.tool, &request.needs) {
                        if !thread.grants.contains(&grant) {
                            thread.grants.push(grant);
                        }
                    }
                }
                note
            } else {
                if let Some(answers) = &answer.answers {
                    if answers.len() != request.questions.len() {
                        return Err(Refusal::Invalid("Give one list of answers for each question.".into()));
                    }
                }
                match turn.client.answer(request, answer.answers.as_deref()) {
                    Ok(()) if answer.answers.is_some() => format!("✓ Answered: {}", request.summary),
                    Ok(()) => format!("✗ Dismissed: {}", request.summary),
                    Err(e) => format!("Could not answer the questions: {e}"),
                }
            };
            turn.approvals.remove(index);
            thread.messages.push(Message::notice(note).at(now()));
            thread.touch(now());
            // Requests already waiting that a new grant covers go ahead too.
            let waiting = std::mem::take(&mut turn.approvals);
            for (n, request) in waiting {
                if request.questions.is_empty() && policy::granted(&thread.policy, &thread.grants, &request.tool, &request.needs) {
                    thread.messages.push(Message::notice(answer_note(&turn.client, &request, true, true)).at(now()));
                } else {
                    turn.approvals.push((n, request));
                }
            }
            let approvals = approvals(thread, Some(turn));
            inner.log.push(Change::Approvals { thread: id, approvals });
            publish(inner, id);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Start the agent for thread `id`. A turn's prompt is already in the transcript.
    fn start(self: &Arc<Self>, inner: &mut Inner, id: u64, run: Run) {
        let Some(project) = inner.store.project_dir_of(id) else { return };
        let Some(thread) = inner.store.thread_mut(id) else { return };
        let dir = thread.checkout.dir(&project).to_path_buf();
        let (text, attachments, goal) = match run {
            Run::Turn(prompt) => {
                let (text, attachments) = turn_prompt(thread, &project, &dir, prompt);
                (text, attachments, None)
            }
            // The provider gets a goal command as it is typed, or it is no command.
            Run::Goal(command) => {
                let typed = if thread.agent == Agent::Codex { String::new() } else { goal::typed(&command) };
                (typed, Vec::new(), Some(command))
            }
            Run::Retitle => (kiln_core::title::retitle_prompt(), Vec::new(), None),
        };
        thread.status = Status::Running;
        let secrets = matches!(thread.agent, Agent::Claude | Agent::Codex)
            .then(|| self.secrets_dir(id))
            .filter(|dir| crate::config::create_private_dir(dir).is_ok());
        let started = if dir.is_dir() {
            run_agent(thread, dir.clone(), text, attachments, goal, secrets)
        } else {
            Err(std::io::Error::other(format!("its folder {} is missing on the server", dir.display())))
        };
        let (process, client, events) = match started {
            Ok(started) => started,
            Err(e) => {
                let error = format!("Could not start {}: {e}", thread.agent.name());
                log::warn!("thread {id}: {error}");
                apply(inner, id, AgentEvent::Done { error: Some(error) });
                return;
            }
        };
        let token = inner.next_token;
        inner.next_token += 1;
        inner.turns.insert(id, Turn {
            token, process, client, started: Instant::now(), dir,
            approvals: Vec::new(), secrets: Vec::new(), text: String::new(), background: Vec::new(),
        });
        let host = Arc::downgrade(self);
        std::thread::spawn(move || {
            while let Ok(event) = events.recv_blocking() {
                let Some(host) = host.upgrade() else { return };
                host.on_event(id, token, event);
            }
        });
    }

    fn on_event(self: &Arc<Self>, id: u64, token: u64, event: AgentEvent) {
        self.with(|inner| {
            if inner.turns.get(&id).is_none_or(|turn| turn.token != token) {
                return;
            }
            let done = matches!(event, AgentEvent::Done { .. } | AgentEvent::Stopped);
            if inner.stopping {
                // The next start reports the turn as interrupted.
                if done {
                    inner.turns.remove(&id);
                }
                return;
            }
            if let AgentEvent::Visualization(visual) = event {
                self.visualization(inner, id, visual);
                publish(inner, id);
                inner.dirty = true;
                return;
            }
            let delta = matches!(event, AgentEvent::TextDelta(_));
            if done {
                let turn = inner.turns.remove(&id).expect("checked above");
                if let Some(thread) = inner.store.thread_mut(id) {
                    thread.record_work(turn.started.elapsed());
                    if let Some((index, message)) = thread.messages.iter().enumerate().rev()
                        .find(|(_, message)| message.role == Role::User)
                    {
                        inner.log.push(Change::MessageChanged { thread: id, index, message: message.clone() });
                    }
                    // A reply cut short by a stop or a failure keeps what was written.
                    let partial = shown_text(&turn.text);
                    if !partial.is_empty() {
                        let mut message = Message::agent(partial).at(now());
                        message.checkout_dir = Some(turn.dir.clone());
                        thread.messages.push(message);
                    }
                }
                if !turn.approvals.is_empty() {
                    inner.log.push(Change::Approvals { thread: id, approvals: Vec::new() });
                }
                if !turn.background.is_empty() {
                    inner.log.push(Change::Background { thread: id, tasks: Vec::new() });
                }
                if !turn.secrets.is_empty() {
                    inner.log.push(Change::Secrets { thread: id, requests: Vec::new() });
                }
                self.withdraw_secrets(id);
                inner.recoveries.remove(&id);
            }
            apply(inner, id, event);
            if done {
                // Follow-ups sent during the turn go once it ended well.
                if let Some(prompt) = inner.store.thread_mut(id).and_then(Thread::next_queued) {
                    if let Some(thread) = inner.store.thread_mut(id) {
                        let mut message = Message::user(prompt.body.clone()).at(now());
                        message.attachments = prompt.attachments.clone();
                        thread.messages.push(message);
                    }
                    self.begin(inner, id, prompt);
                }
            }
            publish(inner, id);
            if !delta {
                inner.dirty = true;
            }
        });
    }

    /// The private folder where thread `id`'s agent asks for secrets.
    fn secrets_dir(&self, id: u64) -> PathBuf {
        self.data.join(SECRETS_DIR).join(id.to_string())
    }

    /// Pick up the secrets running agents ask for, and tell clients.
    fn watch_secrets(&self) {
        let running: Vec<u64> = self.lock().turns.keys().copied().collect();
        for id in running {
            let references = |_: &str| self.options.secrets.references.clone();
            let requests: Vec<SecretRequest> = kiln_agent::secrets::waiting(&self.secrets_dir(id))
                .into_iter()
                .map(|(name, reason)| SecretRequest { references: references(&name), name, reason })
                .collect();
            self.with(|inner| {
                let Some(turn) = inner.turns.get_mut(&id) else { return };
                if turn.secrets == requests {
                    return;
                }
                for request in requests.iter().filter(|r| !turn.secrets.iter().any(|known| known.name == r.name)) {
                    log::info!("thread {id}: the agent asks for the secret {}", request.name);
                }
                turn.secrets = requests;
                let requests = turn.secrets.clone();
                inner.log.push(Change::Secrets { thread: id, requests });
                publish(inner, id);
                inner.dirty = true;
            });
        }
    }

    /// Delete secrets older than a day, and the folders of threads that are gone.
    fn sweep_secrets(&self) {
        let root = self.data.join(SECRETS_DIR);
        let Ok(dirs) = std::fs::read_dir(&root) else { return };
        let threads: BTreeSet<u64> = self.lock().store.projects.iter().flat_map(|p| &p.threads).map(|t| t.id).collect();
        for dir in dirs.flatten() {
            let id = dir.file_name().to_str().and_then(|name| name.parse::<u64>().ok());
            if id.is_none_or(|id| !threads.contains(&id)) {
                let _ = std::fs::remove_dir_all(dir.path());
                continue;
            }
            for file in std::fs::read_dir(dir.path()).into_iter().flatten().flatten() {
                let old = file.metadata().and_then(|m| m.modified()).ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_some_and(|age| age > kiln_agent::secrets::KEEP);
                if old {
                    let _ = std::fs::remove_file(file.path());
                }
            }
        }
    }

    /// Withdraw the requests of thread `id`, whose agent no longer waits.
    fn withdraw_secrets(&self, id: u64) {
        let dir = self.secrets_dir(id);
        for (name, _) in kiln_agent::secrets::waiting(&dir) {
            let _ = std::fs::remove_file(kiln_agent::secrets::request_path(&dir, &name));
        }
    }

    /// Answer the agent's request for the secret `name` in thread `id`. A
    /// reference is read from 1Password here, on the server.
    pub fn answer_secret(&self, id: u64, name: &str, answer: SecretAnswer) -> Result<()> {
        if !kiln_agent::secrets::valid_name(name) {
            return Err(Refusal::Invalid("Invalid secret name.".into()));
        }
        let not_waiting = || Refusal::NotFound(format!("The agent is not waiting for the secret {name}."));
        let dir = self.secrets_dir(id);
        let request = kiln_agent::secrets::request_path(&dir, name);
        let value_path = kiln_agent::secrets::value_path(&dir, name);
        let declined_path = kiln_agent::secrets::declined_path(&dir, name);
        let pending = || request.is_file() && !value_path.exists() && !declined_path.exists();
        let token = self.with(|inner| {
            inner.store.thread(id).ok_or_else(|| gone(id))?;
            inner.turns.get(&id).filter(|_| pending()).map(|turn| turn.token).ok_or_else(not_waiting)
        })?;
        let (note, value) = match answer {
            SecretAnswer::Value { value } => {
                if value.is_empty() {
                    return Err(Refusal::Invalid("The secret is empty.".into()));
                }
                (format!("You gave the secret {name} privately."), Some(value.into_bytes()))
            }
            SecretAnswer::Reference { reference } => {
                if !self.options.secrets.allows(&reference) {
                    return Err(Refusal::Invalid(format!(
                        "The server does not allow {reference}. Add it, or a folder of it, to `references` under [secrets] in config.toml."
                    )));
                }
                let value = crate::secrets::read_reference(&reference, self.options.secrets.op_account.as_deref())
                    .map_err(Refusal::Conflict)?;
                (format!("You gave the secret {name} from 1Password ({reference})."), Some(value.into_bytes()))
            }
            SecretAnswer::Decline => (format!("You declined to give the secret {name}."), None),
        };
        self.with(|inner| {
            let turn = inner.turns.get_mut(&id).filter(|turn| turn.token == token && pending())
                .ok_or_else(not_waiting)?;
            let written = match &value {
                Some(value) => kiln_agent::secrets::write_private(&value_path, value),
                None => kiln_agent::secrets::write_private(&declined_path, b""),
            };
            written.map_err(|e| Refusal::Failed(format!("Could not save the answer: {e}")))?;
            turn.secrets.retain(|request| request.name != name);
            inner.log.push(Change::Secrets { thread: id, requests: turn.secrets.clone() });
            if let Some(thread) = inner.store.thread_mut(id) {
                thread.messages.push(Message::notice(note).at(now()));
            }
            publish(inner, id);
            inner.dirty = true;
            Ok(())
        })
    }

    /// Add a published visualization to thread `id`, and render its previews
    /// off the lock when the server has a browser.
    fn visualization(self: &Arc<Self>, inner: &mut Inner, id: u64, visual: kiln_agent::visualization::Visualization) {
        let Some(thread) = inner.store.thread_mut(id) else { return };
        let pending = if self.browser.is_some() { "Rendering the preview…" } else { crate::visualize::UNAVAILABLE };
        let mut message = Message::agent("").at(now());
        message.attachments.push(Attachment {
            name: visual.title,
            content: AttachmentContent::Visualization {
                html: visual.html.clone(),
                preview: Err(pending.into()),
                dark_preview: None,
            },
        });
        thread.messages.push(message);
        let index = thread.messages.len() - 1;
        let Some(browser) = self.browser.clone() else { return };
        let host = Arc::downgrade(self);
        let scratch = self.data.join("tmp");
        std::thread::spawn(move || {
            let light = browser.render(&scratch, &visual.html, false);
            let dark = light.is_ok().then(|| browser.render(&scratch, &visual.html, true).ok()).flatten();
            if let Err(error) = &light {
                log::warn!("thread {id}: {error}");
            }
            if let Some(host) = host.upgrade() {
                host.with(|inner| {
                    let Some(message) = inner.store.thread_mut(id).and_then(|t| t.messages.get_mut(index)) else { return };
                    let Some(AttachmentContent::Visualization { html, preview, dark_preview }) =
                        message.attachments.first_mut().map(|a| &mut a.content) else { return };
                    if *html != visual.html {
                        return;
                    }
                    *preview = light;
                    *dark_preview = dark;
                    let message = message.clone();
                    inner.log.push(Change::MessageChanged { thread: id, index, message });
                    inner.dirty = true;
                });
            }
        });
    }
}

fn gone(id: u64) -> Refusal {
    Refusal::NotFound(format!("There is no thread {id} on this server."))
}

/// Thread `id`'s project folder and the checkout its turns run in.
fn scope(inner: &Inner, id: u64) -> Result<(PathBuf, PathBuf)> {
    let thread = inner.store.thread(id).ok_or_else(|| gone(id))?;
    let project = inner.store.project_dir_of(id).ok_or_else(|| gone(id))?;
    let dir = thread.checkout.dir(&project).to_path_buf();
    Ok((project, dir))
}

/// The commands that apply in `dir`: its own, the defaults, then the project's.
fn actions(inner: &Inner, project: &Path, dir: &Path) -> std::result::Result<Vec<Action>, String> {
    resolve(
        read_config(dir)?,
        &inner.store.settings.project_commands,
        inner.store.project_commands.get(project).map(|local| &local.config),
    )
}

fn find_action(inner: &Inner, project: &Path, dir: &Path, name: &str) -> Result<Action> {
    actions(inner, project, dir).map_err(Refusal::Conflict)?
        .into_iter().find(|a| a.command.name == name)
        .ok_or_else(|| Refusal::NotFound(format!("This checkout has no command named {name}.")))
}

fn trusted(inner: &Inner, project: &Path, action: &Action) -> bool {
    inner.store.project_commands.get(project)
        .and_then(|local| local.approved.get(&action.command.name)) == Some(&action.approval)
}

fn command_run(run: &crate::commands::Run) -> CommandRun {
    CommandRun { running: run.ended.is_none(), success: run.ended }
}

fn notice(inner: &mut Inner, id: u64, text: String) {
    if let Some(thread) = inner.store.thread_mut(id) {
        thread.messages.push(Message::notice(text).at(now()));
    }
}

/// Say why thread `id` cannot start, leaving its request for a resume.
fn blocked(inner: &mut Inner, id: u64, text: String) {
    if let Some(thread) = inner.store.thread_mut(id) {
        thread.status = Status::NeedsInput;
    }
    notice(inner, id, text);
}

/// What the agent is sent for `prompt`, with Kiln's notes ahead of it.
fn turn_prompt(thread: &Thread, project: &Path, dir: &Path, prompt: Prompt) -> (String, Vec<Attachment>) {
    let first = thread.session_id.is_none() && thread.side_of.is_none()
        && !thread.messages.iter().any(|m| m.role == Role::Agent);
    let side_note = thread.side_of.is_some() && thread.session_id.is_none();
    let Prompt { body, mut attachments, quotes } = prompt;
    let text = kiln_core::Quote::expand_for_provider(&body, &quotes);
    let text = if thread.handoff {
        // A new session gets the conversation so far, with what the user attached to it.
        let recap = thread.recap_messages();
        for message in recap.iter().filter(|m| m.role == Role::User) {
            for attachment in &message.attachments {
                if !attachments.contains(attachment) {
                    attachments.push(attachment.clone());
                }
            }
        }
        kiln_core::checkout::handoff_prompt(&recap, &text, &dir.display().to_string())
    } else if first {
        format!("{}\n\n{text}", kiln_core::title::title_note())
    } else {
        text
    };
    let text = if side_note { format!("{}\n\n{text}", Thread::SIDE_CHAT_NOTE) } else { text };
    let note = match thread.checkout {
        Checkout::Project => None,
        Checkout::Worktree { .. } => kiln_agent::worktree::local_instructions(project, dir, thread.agent)
            .unwrap_or_else(|e| Some(format!("<kiln-context>\n{e}\n</kiln-context>"))),
    };
    let text = match note {
        Some(note) => format!("{note}\n\n{text}"),
        None => text,
    };
    (text, attachments)
}

/// What a start found of the turns the last stop cut short.
struct Recovered {
    /// Turns left paused for the user.
    paused: usize,
    /// Threads to continue now.
    resume: Vec<u64>,
}

/// Mark turns that were running when the server stopped as paused, saying
/// whether resuming continues them, and pick those to continue on their own:
/// with `resume` on, each that was not waiting for the user and has not been
/// cut short by [`MAX_RECOVERIES`] crashes in a row.
fn recover(saved: &mut Saved, resume: bool) -> Recovered {
    let mut found = Recovered { paused: 0, resume: Vec::new() };
    let clean = saved.clean;
    for thread in saved.store.projects.iter_mut().flat_map(|p| &mut p.threads) {
        if thread.status != Status::Running && !saved.live.contains(&thread.id) {
            continue;
        }
        thread.status = Status::Paused;
        let crashes = saved.recoveries.entry(thread.id).or_default();
        if !clean {
            *crashes += 1;
        }
        let waiting = saved.waiting.contains(&thread.id);
        let how = if thread.session_id.is_some() {
            "Resume to continue from the agent's session."
        } else {
            "The agent had not started a session yet, so resuming sends the last request again."
        };
        let stopped = if clean { "Kiln Server stopped" } else { "Kiln Server stopped unexpectedly" };
        let text = if !resume {
            format!("Interrupted: {stopped} while this turn was running. {how}")
        } else if waiting {
            format!("Interrupted: {stopped} while the agent waited for you, so this thread waits too. {how}")
        } else if *crashes >= MAX_RECOVERIES {
            format!(
                "Interrupted: Kiln Server stopped unexpectedly {MAX_RECOVERIES} times in a row while this turn ran, \
                 so it waits for you rather than trying again. {how}"
            )
        } else {
            found.resume.push(thread.id);
            format!("Interrupted: {stopped} while this turn was running. Continuing.")
        };
        if !found.resume.contains(&thread.id) {
            found.paused += 1;
        }
        thread.messages.push(Message::notice(text).at(now()));
    }
    // Threads no longer interrupted need no count.
    let interrupted: BTreeSet<u64> = found.resume.iter().copied()
        .chain(saved.store.projects.iter().flat_map(|p| &p.threads).filter(|t| t.status == Status::Paused).map(|t| t.id))
        .collect();
    saved.recoveries.retain(|id, _| interrupted.contains(id));
    found
}

fn run_agent(
    thread: &Thread,
    dir: PathBuf,
    prompt: String,
    attachments: Vec<Attachment>,
    goal: Option<GoalCommand>,
    secrets: Option<PathBuf>,
) -> std::io::Result<(Process, Client, async_channel::Receiver<AgentEvent>)> {
    let fork = thread.session_id.is_none() && thread.fork_from.is_some();
    let resume = thread.session_id.clone().or_else(|| thread.fork_from.clone());
    let model = Some(thread.model().to_string());
    let effort = thread.effort().id().to_string();
    let (permission_mode, policy) = (thread.permission_mode, thread.policy.clone());
    match thread.agent {
        Agent::Claude => claude::run(claude::Turn {
            browser_socket: None, secrets, dir, prompt, attachments, resume, model, effort: Some(effort),
            permission_mode, policy, compact: false, fork,
        }),
        Agent::Codex => codex::run(codex::Turn {
            browser_socket: None, secrets, dir, prompt, attachments, resume, model, effort,
            permission_mode, policy, compact: false, fork, goal,
        }),
        Agent::Antigravity => antigravity::run(antigravity::Turn {
            dir, prompt, attachments, resume, model: thread.model().to_owned(), policy, permission_mode, compact: false,
        }),
        Agent::OpenCode => opencode::run(opencode::Turn {
            browser_socket: None, secrets: None, dir, prompt, attachments, resume, model, effort,
            permission_mode, policy, compact: false, goal,
        }),
        Agent::Acp(_) => Err(std::io::Error::other(LOCAL_ACP)),
    }
}

/// Configured ACP agents belong to the computer that configured them.
const LOCAL_ACP: &str = "Local ACP agents run only on the computer where they are configured.";

/// The reply written so far, without the line that names the thread.
fn shown_text(text: &str) -> String {
    kiln_core::title::take_title(text).0
}

/// Record what the agent did in thread `id`.
fn apply(inner: &mut Inner, id: u64, event: AgentEvent) {
    let Inner { store, turns, log, next_approval, .. } = &mut *inner;
    let Some(thread) = store.thread_mut(id) else { return };
    let turn = turns.get_mut(&id);
    match event {
        AgentEvent::Session(session) => {
            thread.session_id = Some(session);
            thread.handoff = false;
            thread.fork_from = None;
            thread.inherited.clear();
        }
        AgentEvent::Model(model) => thread.reported_model = Some(model),
        AgentEvent::Models(choices) => thread.choices = choices,
        AgentEvent::Options(options) => thread.options = options,
        AgentEvent::PermissionMode(mode) => {
            if mode != thread.permission_mode {
                thread.messages.push(Message::notice(format!(
                    "{} is using {mode:?} permissions instead of {:?}.", thread.agent.name(), thread.permission_mode
                )));
            }
        }
        AgentEvent::Text(text) => {
            let (text, title) = kiln_core::title::take_title(&text);
            if let Some(title) = title {
                thread.name_by_agent(title);
            }
            if !text.is_empty() {
                let mut message = Message::agent(text).at(now());
                message.checkout_dir = turn.as_ref().map(|turn| turn.dir.clone());
                thread.messages.push(message);
            }
            if let Some(turn) = turn {
                turn.text.clear();
            }
        }
        AgentEvent::TextDelta(delta) => {
            if let Some(turn) = turn {
                turn.text.push_str(&delta);
                log.push(Change::Text { thread: id, delta });
            }
        }
        AgentEvent::Image(image) => {
            let mut message = Message::agent("").at(now());
            message.attachments.push(image);
            thread.messages.push(message);
        }
        AgentEvent::ImageFile(path) => {
            thread.messages.push(Message::notice(format!(
                "The agent saved an image on the server at {}.", path.display()
            )).at(now()));
        }
        AgentEvent::Tool { name, input, command_bytes, id: call } => {
            let mut message = Message::tool_call(name, input).at(now());
            message.command_bytes = command_bytes;
            message.tool_id = call;
            thread.messages.push(message);
        }
        AgentEvent::ToolFailed(call) => {
            if let Some(index) = thread.messages.iter().rposition(|m| m.tool_id.as_deref() == Some(&call)) {
                thread.messages[index].failed = true;
                log.push(Change::MessageChanged { thread: id, index, message: thread.messages[index].clone() });
            }
        }
        AgentEvent::Notice(text) => thread.messages.push(Message::notice(text).at(now())),
        AgentEvent::Goal(goal) => thread.apply_goal(goal, now()),
        AgentEvent::Compacted { auto, before, after } => {
            let mut note = String::from(if auto { "Context compacted automatically" } else { "Context compacted" });
            if let (Some(before), Some(after)) = (before, after) {
                note.push_str(&format!(" · {before} → {after} tokens"));
            }
            thread.messages.push(Message::compaction(note).at(now()));
            thread.context = None;
        }
        AgentEvent::Context(usage) => thread.context = Some(usage),
        AgentEvent::Background { tasks, .. } => {
            if let Some(turn) = turn {
                turn.background = tasks;
                log.push(Change::Background { thread: id, tasks: background(&turn.background) });
            }
        }
        AgentEvent::ApprovalRequested(request) => {
            if let Some(turn) = turn.filter(|turn| !turn.process.stop_requested()) {
                if request.questions.is_empty() && policy::granted(&thread.policy, &thread.grants, &request.tool, &request.needs) {
                    thread.messages.push(Message::notice(answer_note(&turn.client, &request, true, true)).at(now()));
                } else {
                    turn.approvals.push((*next_approval, request));
                    *next_approval += 1;
                    log.push(Change::Approvals { thread: id, approvals: approvals(thread, Some(turn)) });
                }
            }
        }
        AgentEvent::ApprovalResolved(resolved) => {
            if let Some(turn) = turn {
                let before = turn.approvals.len();
                turn.approvals.retain(|(_, request)| request.id != resolved);
                if turn.approvals.len() != before {
                    log.push(Change::Approvals { thread: id, approvals: approvals(thread, Some(turn)) });
                }
            }
        }
        AgentEvent::Done { error } => {
            thread.touch(now());
            if let Some(error) = error {
                thread.status = Status::NeedsInput;
                thread.messages.push(Message::notice(format!("Error: {error}")).at(now()));
                thread.pause_goal_after_stop(now());
            } else {
                thread.status = Status::Idle;
            }
        }
        AgentEvent::Stopped => {
            thread.touch(now());
            thread.stop_turn();
            thread.pause_goal_after_stop(now());
        }
        // Visualizations are taken before events are applied.
        AgentEvent::Reconnecting | AgentEvent::Compacting | AgentEvent::Commands(_) | AgentEvent::QueuedSteer(_)
        | AgentEvent::Visualization(_) => {}
    }
}

/// Tell clients what changed in thread `id` since they were last told.
fn publish(inner: &mut Inner, id: u64) {
    let Some(thread) = inner.store.thread(id) else { return };
    let from = inner.published.get(&id).copied().unwrap_or(0).min(thread.messages.len());
    let count = thread.messages.len();
    for (index, message) in thread.messages.iter().enumerate().skip(from) {
        inner.log.push(Change::Message { thread: id, index, message: message.clone() });
    }
    inner.published.insert(id, count);
    if let Some(summary) = summary(inner, id) {
        if inner.summaries.get(&id) != Some(&summary) {
            inner.summaries.insert(id, summary.clone());
            inner.log.push(Change::Thread { thread: summary });
        }
    }
}

fn summary(inner: &Inner, id: u64) -> Option<ThreadSummary> {
    let thread = inner.store.thread(id)?;
    let project = inner.store.project_dir_of(id)?;
    let turn = inner.turns.get(&id);
    let resumable = turn.is_none() && !inner.waiting.contains_key(&id) && thread.resume_prompt().is_some();
    Some(ThreadSummary {
        id,
        project: project.display().to_string(),
        title: thread.title.clone(),
        agent: thread.agent,
        model: thread.model().to_string(),
        effort: thread.effort(),
        status: thread.status,
        permission_mode: thread.permission_mode,
        checkout: thread.checkout.clone(),
        updated_at: thread.updated_at,
        settled: thread.settled,
        messages: thread.messages.len(),
        queued: thread.queue.len(),
        live: turn.is_some(),
        approvals: turn.map_or(0, |turn| turn.approvals.len()),
        secrets: turn.map_or(0, |turn| turn.secrets.len()),
        resumable,
        resumes_session: resumable && thread.session_id.is_some(),
        side_of: thread.side_of,
        goal: thread.goal.clone(),
    })
}

fn approvals(thread: &Thread, turn: Option<&Turn>) -> Vec<Approval> {
    let Some(turn) = turn else { return Vec::new() };
    turn.approvals.iter().map(|(id, request)| Approval {
        id: *id,
        tool: request.tool.clone(),
        summary: request.summary.clone(),
        needs: request.needs.iter().map(|need| need.label().to_string()).collect(),
        questions: request.questions.iter().map(|q| remote::Question {
            header: q.header.clone(),
            text: q.text.clone(),
            options: q.options.iter().map(|o| remote::Choice { label: o.label.clone(), description: o.description.clone() }).collect(),
            multiple: q.multiple,
            custom: q.custom,
            secret: q.secret,
        }).collect(),
        can_always_allow: request.questions.is_empty()
            && !policy::grants_for(&thread.policy, &request.tool, &request.needs).is_empty(),
    }).collect()
}

fn background(tasks: &[kiln_agent::BackgroundTask]) -> Vec<remote::BackgroundTask> {
    tasks.iter().map(|task| remote::BackgroundTask {
        description: task.description.clone(),
        output: match &task.output_file {
            Some(file) if task.output.is_empty() => kiln_agent::tail_file(file, 4096),
            _ => task.output.clone(),
        },
    }).collect()
}

fn answer_note(client: &Client, request: &ApprovalRequest, allow: bool, granted: bool) -> String {
    match client.respond(request, allow) {
        Ok(()) => {
            let decision = match (allow, granted) {
                (true, true) => "✓ Allowed for this thread",
                (true, false) => "✓ Allowed",
                (false, _) => "✗ Denied",
            };
            format!("{decision}: {}\n{}", request.tool, request.summary)
        }
        Err(error) => format!("Could not answer the approval: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interrupted(store: &mut Store, p: usize, session: bool) -> u64 {
        let id = store.add_thread(p, Agent::Claude, 1).unwrap();
        let thread = store.thread_mut(id).unwrap();
        thread.messages.push(Message::user("Fix it"));
        thread.status = Status::Running;
        if session {
            thread.session_id = Some("s".into());
        }
        id
    }

    #[test]
    fn a_restart_pauses_running_turns_and_says_how_they_resume() {
        let mut saved = Saved::default();
        let p = saved.store.add_project(Path::new("/srv/app"));
        let with_session = interrupted(&mut saved.store, p, true);
        let without = interrupted(&mut saved.store, p, false);
        let idle = saved.store.add_thread(p, Agent::Claude, 1).unwrap();
        let found = recover(&mut saved, false);
        assert_eq!((found.paused, found.resume.len()), (2, 0));
        let resumed = saved.store.thread(with_session).unwrap();
        assert_eq!(resumed.status, Status::Paused);
        assert!(resumed.messages.last().unwrap().body.contains("continue from the agent's session"));
        assert_eq!(resumed.resume_prompt().unwrap().body, kiln_core::store::CONTINUE_PROMPT);
        let retried = saved.store.thread(without).unwrap();
        assert!(retried.messages.last().unwrap().body.contains("sends the last request again"));
        assert_eq!(retried.resume_prompt().unwrap().body, "Fix it");
        assert_eq!(saved.store.thread(idle).unwrap().status, Status::Idle);
    }

    #[test]
    fn a_restart_continues_turns_unless_they_waited_or_kept_crashing() {
        let mut saved = Saved { clean: true, ..Saved::default() };
        let p = saved.store.add_project(Path::new("/srv/app"));
        let working = interrupted(&mut saved.store, p, true);
        let asking = interrupted(&mut saved.store, p, true);
        saved.waiting.insert(asking);
        let found = recover(&mut saved, true);
        assert_eq!(found.resume, [working]);
        assert_eq!(found.paused, 1);
        assert!(saved.store.thread(asking).unwrap().messages.last().unwrap().body.contains("waited for you"));
        // A clean stop is no crash.
        assert_eq!(saved.recoveries.get(&working), Some(&0));

        // Crash after crash while the same turn runs.
        saved.clean = false;
        saved.waiting.clear();
        for round in 1..=MAX_RECOVERIES {
            saved.store.thread_mut(working).unwrap().status = Status::Running;
            let found = recover(&mut saved, true);
            assert_eq!(found.resume.contains(&working), round < MAX_RECOVERIES, "round {round}");
        }
        let body = &saved.store.thread(working).unwrap().messages.last().unwrap().body;
        assert!(body.contains("3 times in a row"), "{body}");
    }

    #[test]
    fn the_log_drops_old_changes_and_keeps_order() {
        let mut log = Log::default();
        for n in 0..(LOG_EVENTS + 5) {
            log.push(Change::ThreadRemoved { id: n as u64 });
        }
        assert_eq!(log.events.len(), LOG_EVENTS);
        assert_eq!(log.first(), 6);
        assert_eq!(log.seq, (LOG_EVENTS + 5) as u64);
    }
}
