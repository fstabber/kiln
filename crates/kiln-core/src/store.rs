mod agent;
mod message;
mod shared;
mod thread;

pub use agent::{Agent, Effort, Model, ModelChoice, OptionChoice, OptionKind, OptionRole, ProviderOption, OPENCODE_DEFAULT_MODEL};
pub use message::{Attachment, AttachmentContent, Message, Part, Prompt, Quote, Role, QUOTE_COMMENT_LIMIT, QUOTE_CONTEXT, QUOTE_TEXT_LIMIT};
pub use shared::Shared;
pub use thread::{ContextUsage, Status, Thread, CONTINUE_PROMPT, NEW_THREAD_TITLE};

use crate::checkout::Checkout;
use crate::settings::Settings;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub dir: PathBuf,
    /// Image the user picked as the icon, in place of the one found in `dir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<PathBuf>,
    pub threads: Vec<Shared<Thread>>,
}

/// A thread taken out of the store, with where it was.
#[derive(Debug, Clone)]
pub struct Removed {
    /// Folder of its project, or `None` for a thread without one.
    project: Option<PathBuf>,
    index: usize,
    pub thread: Shared<Thread>,
}

/// The workspace arrangement restored on launch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceLayout {
    pub selected: Option<u64>,
    pub panels: std::collections::HashMap<u64, SavedPanel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedPanel {
    pub open: bool,
    pub tabs: Vec<SavedTab>,
    pub active: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SavedTab {
    Changes,
    Diff(String),
    Browser { title: String, url: String },
    /// A side chat of the thread, by its thread id.
    SideChat(u64),
}

/// Thread ids in store order: per project, then those without a project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadOrder {
    pub projects: Vec<Vec<u64>>,
    pub projectless: Vec<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub workspace: Box<WorkspaceLayout>,
    pub projects: Vec<Project>,
    /// Thread to reopen when the app starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_opened_thread: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    projectless_threads: Vec<Shared<Thread>>,
    #[serde(default)]
    next_id: u64,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub project_commands: std::collections::BTreeMap<PathBuf, crate::project_commands::LocalCommands>,
    /// Checkouts created by Kiln that still need their configured setup.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub pending_setup: std::collections::BTreeSet<PathBuf>,
    /// Whether the sidebar hides settled threads.
    #[serde(default)]
    pub settled_collapsed: bool,
    /// Whether the sidebar hides pinned threads.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned_collapsed: bool,
    /// The last choices made in the composer, independent of thread history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_agent: Option<Agent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_effort: Option<Effort>,
}

impl Store {
    /// Restore the last open thread, falling back if it was removed.
    pub fn startup_thread_id(&self) -> Option<u64> {
        self.last_opened_thread.filter(|&id| self.can_open(id)).or_else(|| self.first_thread_id())
    }

    /// Whether thread `id` is in the sidebar. An unpinned settled thread is
    /// hidden, and cannot be opened, while the settled group is collapsed.
    pub fn can_open(&self, id: u64) -> bool {
        self.thread(id).is_some_and(|t| !(self.settled_collapsed && t.settled && t.pin.is_none()))
    }

    /// Give every thread a unique id (older state files have none).
    pub fn normalize(&mut self) {
        let mut max = self.next_id;
        let mut seen = std::collections::HashSet::new();
        for t in self.threads_mut() {
            if t.id != 0 && seen.insert(t.id) {
                max = max.max(t.id);
            } else {
                t.id = 0;
            }
        }
        for t in self.threads_mut() {
            if t.id == 0 {
                max += 1;
                t.id = max;
            }
            if let Some(m) = t.agent.models().iter().find(|m| t.model.as_deref() == Some(m.alias)) {
                t.model = Some(m.id.to_string());
            }
            if t.agent.follows_agent_model() {
                let default = t.agent.default_model();
                t.choices.retain(|choice| choice.id != default);
            }
        }
        // A side chat whose parent is gone cannot be reached from anywhere.
        let ids: std::collections::HashSet<u64> = self.threads().map(|t| t.id).collect();
        for threads in self.projects.iter_mut().map(|p| &mut p.threads).chain([&mut self.projectless_threads]) {
            threads.retain(|t| t.side_of.is_none_or(|parent| ids.contains(&parent)));
        }
        if self.last_model.as_deref() == Some("default") {
            self.last_model = Some(Agent::Codex.default_model().to_string());
        }
        self.next_id = max;
    }

    /// Add a project for `dir`, or return the existing one.
    pub fn add_project(&mut self, dir: &Path) -> usize {
        if let Some(i) = self.projects.iter().position(|p| p.dir == dir) {
            return i;
        }
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| dir.display().to_string());
        let dir = dir.to_path_buf();
        self.projects.push(Project { name, dir, icon: None, threads: vec![] });
        self.projects.len() - 1
    }

    /// Add a thread to project `p`, created at `now`; returns its id. It starts
    /// with the last model and reasoning choices the agent supports, and the
    /// configured permission defaults.
    pub fn add_thread(&mut self, p: usize, agent: Agent, now: u64) -> Option<u64> {
        self.projects.get(p)?;
        let thread = self.new_thread(agent, now);
        let id = thread.id;
        self.projects[p].threads.push(thread.into());
        Some(id)
    }

    pub fn add_projectless_thread(&mut self, agent: Agent, now: u64) -> u64 {
        let thread = self.new_thread(agent, now);
        let id = thread.id;
        self.projectless_threads.push(thread.into());
        id
    }

    fn new_thread(&mut self, agent: Agent, now: u64) -> Thread {
        self.next_id += 1;
        let id = self.next_id;
        let mut thread = Thread::new(id, agent, now);
        let runtime_choice = self.last_agent == Some(agent)
            && agent.runtime_models();
        thread.model = self
            .last_model
            .as_ref()
            .filter(|id| {
                !id.is_empty()
                    && (runtime_choice || agent.models().iter().any(|model| model.id == id.as_str()))
            })
            .cloned();
        thread.effort = self.last_effort;
        if agent.permission_modes().contains(&self.settings.permission_mode) {
            thread.permission_mode = self.settings.permission_mode;
        }
        thread.policy.network = self.settings.web;
        thread
    }

    /// Start a side chat of thread `parent`: a new thread beside it that
    /// continues from the parent's conversation as it is now, with the parent's
    /// provider, model, permissions and checkout. It is not listed in the sidebar.
    pub fn fork_side_chat(&mut self, parent: u64, now: u64) -> Result<u64, &'static str> {
        let (project, _) = self.locate_thread(parent).ok_or("This thread is gone.")?;
        let source = self.thread(parent).ok_or("This thread is gone.")?.clone();
        if source.side_of.is_some() {
            return Err("A side chat cannot start another side chat.");
        }
        let mut thread = self.new_thread(source.agent, now);
        thread.model = source.model;
        thread.effort = source.effort;
        thread.permission_mode = source.permission_mode;
        thread.policy = source.policy;
        thread.grants = source.grants;
        thread.checkout = source.checkout;
        thread.title = Thread::SIDE_CHAT_TITLE.into();
        thread.title_locked = true;
        thread.side_of = Some(parent);
        match source.session_id {
            Some(session) if source.agent.forks_sessions() && !source.handoff => {
                thread.fork_from = Some(session);
            }
            _ if !source.messages.is_empty() => {
                thread.inherited = source.messages;
                thread.handoff = true;
            }
            _ => {}
        }
        let id = thread.id;
        match project {
            Some(project) => self.projects[project].threads.push(thread.into()),
            None => self.projectless_threads.push(thread.into()),
        }
        Ok(id)
    }

    /// The side chats of thread `parent`, oldest first.
    pub fn side_chats(&self, parent: u64) -> Vec<u64> {
        self.threads().filter(|t| t.side_of == Some(parent)).map(|t| t.id).collect()
    }

    /// Attach a projectless thread to its new checkout, keeping its history.
    pub fn attach_to_project(&mut self, id: u64, dir: &Path) -> bool {
        let Some((None, index)) = self.locate_thread(id) else { return false };
        let mut thread = self.projectless_threads.remove(index);
        thread.move_to(Checkout::Project);
        let project = self.add_project(dir);
        self.projects[project].threads.push(thread);
        true
    }

    /// Change the project before a conversation starts, preserving the draft.
    pub fn change_thread_project(&mut self, id: u64, dir: Option<&Path>) -> bool {
        let Some(thread) = self.thread(id) else { return false };
        if !thread.can_change_agent() { return false; }
        if self.project_of(id).map(|p| p.dir.as_path()) == dir { return true; }
        let Some((project, index)) = self.locate_thread(id) else { return false };
        let mut thread = match project {
            Some(project) => self.projects[project].threads.remove(index),
            None => self.projectless_threads.remove(index),
        };
        thread.move_to(Checkout::Project);
        match dir {
            Some(dir) => {
                let project = self.add_project(dir);
                self.projects[project].threads.push(thread);
            }
            None => self.projectless_threads.push(thread),
        }
        true
    }

    /// Move an idle thread between registered projects while retaining its history.
    pub fn switch_project(&mut self, id: u64, dir: &Path) -> bool {
        let Some(target) = self.projects.iter().position(|p| p.dir == dir) else { return false };
        let Some((source, index)) = self.locate_thread(id) else { return false };
        if self.thread(id).is_some_and(|t| t.status == Status::Running) { return false; }
        if source == Some(target) { return true; }
        let mut thread = match source {
            Some(source) => self.projects[source].threads.remove(index),
            None => self.projectless_threads.remove(index),
        };
        thread.move_to(Checkout::Project);
        self.projects[target].threads.push(thread);
        true
    }

    /// Reset turns whose child processes did not survive an app restart.
    pub fn recover_interrupted_turns(&mut self) {
        for thread in self.threads_mut() {
            if thread.status == Status::Running {
                thread.status = Status::Paused;
                thread.messages.push(Message::notice("Response paused because Kiln closed. Resume to continue the last request."));
            }
        }
    }

    fn threads_mut(&mut self) -> impl Iterator<Item = &mut Shared<Thread>> {
        self.projects.iter_mut().flat_map(|p| &mut p.threads).chain(&mut self.projectless_threads)
    }

    /// Provider for a new thread: the last one chosen in the composer.
    pub fn last_agent(&self) -> Agent {
        self.last_agent.unwrap_or_default()
    }

    /// Delete an idle thread. Running threads are refused.
    pub fn delete_thread(&mut self, id: u64) -> bool {
        self.take_thread(id).is_some()
    }

    /// Remove an idle thread, keeping where it was so [`Store::put_back`] can
    /// restore it. Running threads are refused.
    pub fn take_thread(&mut self, id: u64) -> Option<Removed> {
        let (p, t) = self.locate_thread(id)?;
        let threads = match p {
            Some(p) => &mut self.projects[p].threads,
            None => &mut self.projectless_threads,
        };
        if threads[t].status == Status::Running {
            return None;
        }
        let thread = threads.remove(t);
        Some(Removed { project: p.map(|p| self.projects[p].dir.clone()), index: t, thread })
    }

    /// Return a removed thread to its place. Refused when its project has
    /// been removed since.
    pub fn put_back(&mut self, removed: Removed) -> bool {
        let threads = match &removed.project {
            Some(dir) => match self.projects.iter_mut().find(|p| &p.dir == dir) {
                Some(project) => &mut project.threads,
                None => return false,
            },
            None => &mut self.projectless_threads,
        };
        threads.insert(removed.index.min(threads.len()), removed.thread);
        true
    }

    pub fn remove_project(&mut self, p: usize) -> bool {
        let busy = self
            .projects
            .get(p)
            .is_none_or(|pr| pr.threads.iter().any(|t| t.status == Status::Running));
        if busy {
            return false;
        }
        self.projects.remove(p);
        true
    }

    pub fn locate(&self, id: u64) -> Option<(usize, usize)> {
        self.projects.iter().enumerate().find_map(|(p, pr)| {
            pr.threads.iter().position(|t| t.id == id).map(|t| (p, t))
        })
    }

    fn locate_thread(&self, id: u64) -> Option<(Option<usize>, usize)> {
        self.locate(id).map(|(p, t)| (Some(p), t)).or_else(|| {
            self.projectless_threads.iter().position(|t| t.id == id).map(|t| (None, t))
        })
    }

    pub fn project_of(&self, id: u64) -> Option<&Project> {
        let (p, _) = self.locate(id)?;
        self.projects.get(p)
    }

    pub fn thread(&self, id: u64) -> Option<&Thread> {
        let (p, t) = self.locate_thread(id)?;
        Some(match p {
            Some(p) => &self.projects[p].threads[t],
            None => &self.projectless_threads[t],
        })
    }

    pub fn thread_mut(&mut self, id: u64) -> Option<&mut Thread> {
        let (p, t) = self.locate_thread(id)?;
        Some(match p {
            Some(p) => &mut self.projects[p].threads[t],
            None => &mut self.projectless_threads[t],
        })
    }

    /// Apply an explicit composer choice to this thread and remember it for new ones.
    pub fn select_model(&mut self, id: u64, model: &str) -> bool {
        let Some(thread) = self.thread_mut(id) else { return false };
        thread.model = Some(model.to_owned());
        self.last_model = Some(model.to_owned());
        true
    }

    /// Select the next model in the same thread. Provider sessions cannot cross
    /// providers, so a switch starts a fresh session with a conversation handoff.
    pub fn choose_model(&mut self, id: u64, agent: Agent, model: &str, now: u64) -> Option<u64> {
        self.choose_model_from(id, agent, model, &[], now)
    }

    pub fn choose_model_from(
        &mut self,
        id: u64,
        agent: Agent,
        model: &str,
        choices: &[ModelChoice],
        now: u64,
    ) -> Option<u64> {
        let known = agent.models().iter().any(|choice| choice.id == model)
            || choices.iter().any(|choice| choice.id == model)
            // ACP providers advertise their models at runtime; the picker only offers known ids.
            || (agent.runtime_models() && !model.is_empty());
        if !known {
            return None;
        }
        let inherited = self.thread(id)
            .filter(|thread| thread.agent != agent && thread.fork_from.is_some())
            .and_then(|thread| thread.side_of)
            .and_then(|parent| self.thread(parent))
            .map(|parent| parent.messages.clone());
        let source = self.thread_mut(id)?;
        let changed = source.agent != agent || source.model() != model;
        let visible_change = source.agent != agent || source.display_model() != model;
        let source_name = source.model_name().to_owned();
        let target_choices: &[ModelChoice] = if !choices.is_empty() {
            choices
        } else if source.agent == agent {
            &source.choices
        } else {
            &[]
        };
        let target_name = target_choices.iter().find(|choice| choice.id == model)
            .map_or_else(|| agent.model_name(model).to_owned(), |choice| choice.name.clone());
        let notice = (visible_change && !source.messages.is_empty()).then(|| format!(
            "Switched from {} · {} to {} · {}",
            source.agent.name(), source_name, agent.name(), target_name,
        ));
        if source.agent != agent {
            if source.status == Status::Running {
                return None;
            }
            source.agent = agent;
            if !agent.permission_modes().contains(&source.permission_mode) {
                source.permission_mode = crate::policy::PermissionMode::Manual;
            }
            source.session_id = None;
            source.fork_from = None;
            if let Some(inherited) = inherited {
                source.inherited = inherited;
            }
            source.reported_model = None;
            source.choices.clear();
            source.options.clear();
            source.option_values.clear();
            source.effort = None;
            source.handoff = !source.messages.is_empty() || !source.inherited.is_empty();
        }
        if !choices.is_empty() && source.choices.is_empty() {
            source.choices = choices.to_vec();
        }
        if changed {
            // Another model has another window; the next turn reports it.
            source.context = None;
        }
        if let Some(notice) = notice {
            source.messages.push(Message::notice(notice).at(now));
        }
        self.last_agent = Some(agent);
        self.select_model(id, model).then_some(id)
    }

    /// Apply an explicit composer choice to this thread and remember it for new ones.
    pub fn select_effort(&mut self, id: u64, effort: Effort) -> bool {
        let Some(thread) = self.thread_mut(id) else { return false };
        if !thread.agent.efforts(thread.model()).contains(&effort) {
            return false;
        }
        thread.effort = Some(effort);
        self.last_effort = Some(effort);
        true
    }

    /// Choose `value` for the provider option `option` of thread `id`, from
    /// the next turn. False when the provider does not offer it.
    pub fn select_option(&mut self, id: u64, option: &str, value: &str) -> bool {
        let Some(thread) = self.thread_mut(id) else { return false };
        let offered = thread.options.iter().any(|known| known.id == option && known.accepts(value));
        if !offered || thread.option_value(option) == Some(value) {
            return false;
        }
        thread.option_values.retain(|(known, _)| known != option);
        thread.option_values.push((option.to_owned(), value.to_owned()));
        true
    }

    pub fn project_dir_of(&self, id: u64) -> Option<PathBuf> {
        Some(self.project_of(id)?.dir.clone())
    }

    /// The folder the thread's turns run in.
    pub fn checkout_dir_of(&self, id: u64) -> Option<PathBuf> {
        let (p, t) = self.locate(id)?;
        let project = &self.projects[p];
        Some(project.threads[t].checkout.dir(&project.dir).to_path_buf())
    }

    /// Every folder a thread runs in: the projects and their worktrees.
    pub fn checkout_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.projects.iter().map(|p| p.dir.clone()).collect();
        for p in &self.projects {
            for t in &p.threads {
                if let Checkout::Worktree { path, .. } = &t.checkout {
                    dirs.push(path.clone());
                }
            }
        }
        dirs
    }

    /// Titles of the threads other than `id` that are running in its folder.
    pub fn running_beside(&self, id: u64) -> Vec<String> {
        let Some(dir) = self.checkout_dir_of(id) else { return vec![] };
        self.projects
            .iter()
            .flat_map(|p| p.threads.iter().map(move |t| (p, t)))
            .filter(|(p, t)| {
                t.id != id && t.status == Status::Running && t.checkout.dir(&p.dir) == dir
            })
            .map(|(_, t)| t.title.clone())
            .collect()
    }

    /// Take every thread out, keeping where each was, so the rest of the store
    /// can be saved apart from the threads.
    pub fn take_threads(&mut self) -> (ThreadOrder, Vec<Shared<Thread>>) {
        let mut threads = Vec::new();
        let mut take = |list: &mut Vec<Shared<Thread>>| {
            let ids = list.iter().map(|t| t.id).collect();
            threads.append(list);
            ids
        };
        let projects = self.projects.iter_mut().map(|p| take(&mut p.threads)).collect();
        let projectless = take(&mut self.projectless_threads);
        (ThreadOrder { projects, projectless }, threads)
    }

    /// Put threads back where `order` says. Ids without a thread are skipped.
    pub fn put_threads(&mut self, order: &ThreadOrder, mut threads: std::collections::HashMap<u64, Shared<Thread>>) {
        let mut put = |ids: &[u64]| ids.iter().filter_map(|id| threads.remove(id)).collect::<Vec<_>>();
        for (project, ids) in self.projects.iter_mut().zip(&order.projects) {
            project.threads = put(ids);
        }
        self.projectless_threads = put(&order.projectless);
    }

    /// All threads, including side chats and threads without a project.
    pub fn threads(&self) -> impl Iterator<Item = &Thread> {
        self.projects.iter().flat_map(|p| &p.threads).chain(&self.projectless_threads).map(|t| &**t)
    }

    /// Whether any thread is working.
    pub fn any_running(&self) -> bool {
        self.threads().any(|t| t.status == Status::Running)
    }

    pub fn has_settled_threads(&self) -> bool {
        self.threads().any(|t| t.side_of.is_none() && t.settled && t.pin.is_none())
    }

    /// The unpinned active or settled threads, latest activity first. A turn
    /// ending counts as activity, so a finished thread moves to the top then
    /// and stays there when it is read.
    pub fn thread_ids(&self, settled: bool) -> Vec<u64> {
        let mut threads: Vec<&Thread> = self
            .threads()
            .filter(|t| t.side_of.is_none() && t.pin.is_none() && t.settled == settled)
            .collect();
        threads.sort_unstable_by_key(|t| std::cmp::Reverse((t.updated_at, t.id)));
        threads.into_iter().map(|t| t.id).collect()
    }

    /// The pinned threads, in the order the user placed them.
    pub fn pinned_ids(&self) -> Vec<u64> {
        let mut threads: Vec<(u32, u64)> = self
            .threads()
            .filter_map(|t| t.side_of.is_none().then_some((t.pin?, t.id)))
            .collect();
        threads.sort_unstable();
        threads.into_iter().map(|(_, id)| id).collect()
    }

    /// Pin thread `id` in the place of the pinned thread `at`, which moves
    /// aside, or last when `at` is `None` or not pinned. A pinned thread moves
    /// to that place.
    pub fn pin(&mut self, id: u64, at: Option<u64>) -> bool {
        if self.thread(id).is_none() {
            return false;
        }
        let mut order = self.pinned_ids();
        let place = at.and_then(|at| order.iter().position(|&other| other == at));
        order.retain(|&other| other != id);
        order.insert(place.unwrap_or(order.len()).min(order.len()), id);
        for (place, id) in (0..).zip(order) {
            if let Some(thread) = self.thread_mut(id) {
                thread.pin = Some(place);
            }
        }
        true
    }

    pub fn unpin(&mut self, id: u64) -> bool {
        let Some(thread) = self.thread_mut(id) else { return false };
        thread.pin = None;
        true
    }

    /// The thread at the top of the list: pinned ones come first, then
    /// active ones, then settled ones unless they are collapsed.
    pub fn first_thread_id(&self) -> Option<u64> {
        let settled = if self.settled_collapsed { Vec::new() } else { self.thread_ids(true) };
        self.pinned_ids().first()
            .or(self.thread_ids(false).first())
            .or(settled.first())
            .copied()
    }

    /// Test fixture: one project with two threads.
    #[cfg(test)]
    pub fn sample() -> Self {
        let mut s = Self::default();
        let p = s.add_project(Path::new("/tmp/kiln-sample"));
        s.add_thread(p, Agent::Claude, 0);
        s.add_thread(p, Agent::Claude, 0);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_thread_without_a_choice_uses_the_default_model() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        assert_eq!(t.model(), "claude-opus-5-5");
        t.model = Some("claude-haiku-5-5".into());
        assert_eq!(t.model(), "claude-haiku-5-5");
        assert_eq!(t.agent.model_name(t.model()), "Haiku 5.5");
        assert_eq!(t.agent.model_name("claude-mystery-9"), "claude-mystery-9");
    }

    #[test]
    fn antigravity_shows_the_reported_model_until_the_user_picks_one() {
        let mut thread = Thread::new(1, Agent::Antigravity, 0);
        let default = thread.agent.default_model();
        assert_eq!(thread.model_name(), "Antigravity");
        thread.choices.push(crate::ModelChoice { id: "gemini-neon".into(), name: "Gemini Neon".into() });
        thread.reported_model = Some("gemini-neon".into());
        assert_eq!(thread.model(), default);
        assert_eq!(thread.display_model(), "gemini-neon");
        assert_eq!(thread.model_name(), "Gemini Neon");
        thread.model = Some("gemini-carbon".into());
        assert_eq!(thread.display_model(), "gemini-carbon");
    }

    fn started_thread(store: &mut Store, agent: Agent) -> u64 {
        let id = store.add_thread(0, agent, 1).unwrap();
        let thread = store.thread_mut(id).unwrap();
        thread.messages.push(Message::user("Add a cache"));
        thread.messages.push(Message::agent("Done."));
        thread.session_id = Some("session".into());
        thread.permission_mode = crate::policy::PermissionMode::Auto;
        id
    }

    #[test]
    fn a_side_chat_copies_the_parents_session_and_settings_and_stays_out_of_the_sidebar() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        let before = store.thread_ids(false);
        let side = store.fork_side_chat(parent, 5).unwrap();
        let chat = store.thread(side).unwrap();
        assert_eq!(chat.side_of, Some(parent));
        assert_eq!(chat.fork_from.as_deref(), Some("session"));
        assert_eq!((chat.session_id.clone(), chat.handoff, chat.messages.len()), (None, false, 0));
        assert_eq!(chat.permission_mode, crate::policy::PermissionMode::Auto);
        assert_eq!(chat.title, Thread::SIDE_CHAT_TITLE);
        assert_eq!(store.side_chats(parent), vec![side]);
        // The parent keeps its place and its session, and the sidebar does not list the side chat.
        assert_eq!(store.thread_ids(false), before);
        assert_eq!(store.thread(parent).unwrap().session_id.as_deref(), Some("session"));
        assert!(!store.thread_ids(false).contains(&side) && !store.pinned_ids().contains(&side));
    }

    #[test]
    fn a_side_chat_cannot_start_another() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        let side = store.fork_side_chat(parent, 5).unwrap();
        assert_eq!(store.fork_side_chat(side, 6), Err("A side chat cannot start another side chat."));
        assert_eq!(store.fork_side_chat(999, 6), Err("This thread is gone."));
    }

    #[test]
    fn a_provider_that_cannot_copy_a_session_continues_from_a_recap() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::OpenCode);
        let side = store.fork_side_chat(parent, 5).unwrap();
        let chat = store.thread_mut(side).unwrap();
        assert_eq!((chat.fork_from.clone(), chat.handoff, chat.inherited.len()), (None, true, 2));
        chat.messages.push(Message::user("Why?"));
        let recap: Vec<_> = chat.recap_messages().iter().map(|m| m.body.clone()).collect();
        assert_eq!(recap, ["Add a cache", "Done.", "Why?"]);
    }

    #[test]
    fn switching_a_pending_side_chat_to_antigravity_keeps_the_recap() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        let side = store.fork_side_chat(parent, 5).unwrap();
        let agent = Agent::Antigravity;
        assert_eq!(store.choose_model(side, agent, agent.default_model(), 6), Some(side));
        let chat = store.thread(side).unwrap();
        assert!(chat.fork_from.is_none() && chat.handoff);
        let recap: Vec<_> = chat.inherited.iter().map(|message| message.body.as_str()).collect();
        assert_eq!(recap, ["Add a cache", "Done."]);
        assert_eq!(chat.permission_mode, crate::policy::PermissionMode::Auto);
    }

    #[test]
    fn a_parent_that_was_moved_between_sessions_hands_its_conversation_over_too() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        store.thread_mut(parent).unwrap().move_to(crate::checkout::Checkout::Project);
        let side = store.fork_side_chat(parent, 5).unwrap();
        let chat = store.thread(side).unwrap();
        assert_eq!((chat.fork_from.as_deref(), chat.handoff, chat.inherited.len()), (None, true, 2));
    }

    #[test]
    fn a_side_chat_of_an_empty_thread_starts_empty() {
        let mut store = Store::sample();
        let parent = store.projects[0].threads[0].id;
        let side = store.fork_side_chat(parent, 5).unwrap();
        let chat = store.thread(side).unwrap();
        assert_eq!((chat.fork_from.clone(), chat.handoff, chat.inherited.len()), (None, false, 0));
    }

    #[test]
    fn side_chats_whose_parent_is_gone_are_dropped_on_load() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        let kept = started_thread(&mut store, Agent::Claude);
        let orphan = store.fork_side_chat(parent, 5).unwrap();
        let side = store.fork_side_chat(kept, 5).unwrap();
        assert!(store.delete_thread(parent));
        store.normalize();
        assert!(store.thread(orphan).is_none());
        assert!(store.thread(side).is_some());
    }

    #[test]
    fn side_chat_fields_are_saved_only_when_set() {
        let mut store = Store::sample();
        let parent = started_thread(&mut store, Agent::Claude);
        let side = store.fork_side_chat(parent, 5).unwrap();
        let json = serde_json::to_value(store.thread(parent).unwrap()).unwrap();
        assert!(json.get("side_of").is_none() && json.get("fork_from").is_none() && json.get("inherited").is_none());
        let json = serde_json::to_value(store.thread(side).unwrap()).unwrap();
        assert_eq!((json["side_of"].as_u64(), json["fork_from"].as_str()), (Some(parent), Some("session")));
    }

    #[test]
    fn a_stopped_turn_can_resume_with_or_without_a_session() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        t.status = Status::Running;
        t.session_id = Some("sess-1".into());
        t.messages.push(Message::user("go"));
        t.stop_turn();
        assert_eq!(t.status, Status::Stopped);
        assert_eq!(t.session_id.as_deref(), Some("sess-1"));
        assert_eq!(t.messages.len(), 2);
        assert_eq!(t.messages[1].role, Role::Notice);
        assert_eq!(
            t.resume_prompt().map(|p| p.body).as_deref(),
            Some(CONTINUE_PROMPT),
        );
        t.messages.push(Message::user(CONTINUE_PROMPT));
        assert_eq!(t.resume_prompt().map(|p| p.body).as_deref(), Some(CONTINUE_PROMPT));
        t.session_id = None;
        assert_eq!(t.resume_prompt().map(|p| p.body).as_deref(), Some("go"));
        assert!(t.settle());
        assert_eq!(t.resume_prompt(), None);
    }

    #[test]
    fn quit_recovery_only_pauses_running_turns_and_is_idempotent() {
        let mut store = Store::default();
        let p = store.add_project(Path::new("/project"));
        for status in [Status::Running, Status::Idle, Status::Stopped, Status::NeedsInput, Status::Paused] {
            let id = store.add_thread(p, Agent::Claude, 0).unwrap();
            let t = store.thread_mut(id).unwrap();
            t.status = status;
            t.messages.push(Message::user("Build it"));
        }
        let id = store.add_projectless_thread(Agent::Codex, 0);
        store.thread_mut(id).unwrap().status = Status::Running;
        store.recover_interrupted_turns();
        for (t, before) in store.projects[p].threads.iter().zip([
            Status::Running, Status::Idle, Status::Stopped, Status::NeedsInput, Status::Paused,
        ]) {
            assert_eq!(t.status, if before == Status::Running { Status::Paused } else { before });
            assert_eq!(t.messages.len(), if before == Status::Running { 2 } else { 1 });
        }
        assert_eq!(store.thread(id).unwrap().status, Status::Paused);
        let once = serde_json::to_value(&store).unwrap();
        store.recover_interrupted_turns();
        assert_eq!(serde_json::to_value(&store).unwrap(), once);
    }

    #[test]
    fn failed_turns_offer_recovery_but_active_and_successful_turns_do_not() {
        let mut thread = Thread::new(1, Agent::Codex, 0);
        thread.messages.push(Message::user("Build it"));
        thread.status = Status::NeedsInput;
        assert_eq!(thread.resume_prompt().unwrap().body, "Build it");
        thread.session_id = Some("session".into());
        assert_eq!(thread.resume_prompt().unwrap().body, CONTINUE_PROMPT);
        for status in [Status::Running, Status::Idle] {
            thread.status = status;
            assert_eq!(thread.resume_prompt(), None);
        }
    }

    #[test]
    fn queued_follow_ups_go_out_only_after_a_good_turn() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        assert!(!t.enqueue(Prompt { body: "  ".trim().into(), attachments: vec![], quotes: vec![] }));
        assert!(t.enqueue(Prompt { body: " first ".trim().into(), attachments: vec![], quotes: vec![] }));
        assert!(t.enqueue(Prompt { body: "second".trim().into(), attachments: vec![], quotes: vec![] }));
        t.status = Status::Running;
        assert_eq!(t.next_queued(), None);
        for status in [Status::NeedsInput, Status::Stopped, Status::Paused] {
            t.status = status;
            assert_eq!(t.next_queued(), None);
        }
        assert_eq!(t.queue.iter().map(|p| p.body.as_str()).collect::<Vec<_>>(), ["first", "second"]);
        t.status = Status::Idle;
        assert_eq!(t.next_queued().map(|p| p.body).as_deref(), Some("first"));
        assert_eq!(t.queue[0].body, "second");
    }

    #[test]
    fn queue_and_unread_are_saved_only_when_set() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        let plain = serde_json::to_value(&t).unwrap();
        assert!(plain.get("queue").is_none() && plain.get("unread").is_none());
        t.enqueue(Prompt { body: "later".trim().into(), attachments: vec![], quotes: vec![] });
        t.unread = true;
        let back: Thread = serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        assert_eq!((back.queue[0].body.as_str(), back.unread), ("later", true));
        let mut legacy = plain;
        legacy["queue"] = serde_json::json!(["from an older Kiln"]);
        let back: Thread = serde_json::from_value(legacy).unwrap();
        assert_eq!(back.queue[0].body, "from an older Kiln");
    }

    #[test]
    fn work_adds_up_on_the_latest_user_message() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        t.messages.push(Message::user("first"));
        t.messages.push(Message::user("second"));
        t.messages.push(Message::agent("ok"));
        t.record_work(Duration::from_millis(1500));
        t.record_work(Duration::from_millis(700));
        assert_eq!((t.messages[0].worked_ms, t.messages[1].worked_ms), (0, 2200));
    }

    #[test]
    fn messages_saved_without_times_still_load() {
        let saved = serde_json::json!({"role": "User", "body": "hi"});
        let m: Message = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!((m.at, m.worked_ms), (0, 0));
        assert_eq!(serde_json::to_value(m).unwrap(), saved);
    }

    #[test]
    fn effort_is_stored_as_the_value_the_agent_takes() {
        for &effort in Agent::Claude.efforts(Agent::Claude.default_model()) {
            let stored = serde_json::to_value(effort).unwrap();
            assert_eq!(stored, effort.id());
        }
    }

    #[test]
    fn threads_saved_without_an_effort_still_load() {
        let mut value = serde_json::to_value(Thread::new(1, Agent::Claude, 0)).unwrap();
        value.as_object_mut().unwrap().remove("effort");
        let thread: Thread = serde_json::from_value(value).unwrap();
        assert_eq!(thread.effort(), Effort::Medium);
    }

    #[test]
    fn normalize_pins_stored_model_aliases() {
        let mut s = Store::sample();
        s.projects[0].threads[0].model = Some("sonnet".into());
        s.projects[0].threads[1].model = Some("claude-custom-1".into());
        s.normalize();
        assert_eq!(s.projects[0].threads[0].model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(s.projects[0].threads[1].model.as_deref(), Some("claude-custom-1"));
    }

    #[test]
    fn old_codex_default_resolves_to_a_named_model() {
        let mut store = Store::sample();
        let id = store.add_thread(0, Agent::Codex, 0).unwrap();
        assert_eq!(store.thread(id).unwrap().model(), "gpt-6.3-astra");
        assert!(store.select_model(id, "default"));
        store.normalize();
        assert_eq!(store.thread(id).unwrap().model(), "gpt-6.3-astra");
        assert_eq!(store.last_model.as_deref(), Some("gpt-6.3-astra"));
        assert!(Agent::Codex.models().iter().all(|model| model.id != "default"));
    }

    #[test]
    fn codex_keeps_effort_across_its_models() {
        let mut store = Store::sample();
        let id = store.add_thread(0, Agent::Codex, 0).unwrap();
        assert!(store.select_effort(id, Effort::Max));
        assert_eq!(store.choose_model(id, Agent::Codex, "gpt-5.6-luna", 1), Some(id));
        assert_eq!(store.thread(id).unwrap().effort(), Effort::Max);
        assert_eq!(store.choose_model(id, Agent::Codex, "gpt-6-luna", 2), Some(id));
        assert_eq!(store.thread(id).unwrap().effort(), Effort::Max);
    }

    #[test]
    fn new_threads_get_the_default_policy_and_unique_ids() {
        let s = Store::sample();
        let ids: Vec<_> = s.projects[0].threads.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        let asks = |t: &Thread| t.policy.network == crate::policy::Decision::Ask;
        assert!(s.projects[0].threads.iter().map(|t| &**t).all(asks));
    }

    #[test]
    fn new_threads_start_with_the_last_composer_choices() {
        let mut s = Store::sample();
        let first = s.projects[0].threads[0].id;
        let second = s.projects[0].threads[1].id;
        assert!(s.select_model(first, "claude-sonnet-5-5"));
        assert!(s.select_model(second, "claude-haiku-5-5"));
        assert!(s.select_effort(first, Effort::High));
        s.settings.web = crate::policy::Decision::Deny;
        let id = s.add_thread(0, Agent::Claude, 0).unwrap();
        let t = s.thread(id).unwrap();
        assert_eq!((t.model(), t.effort()), ("claude-haiku-5-5", Effort::High));
        assert_eq!(t.policy.network, crate::policy::Decision::Deny);
        assert_eq!(s.thread(first).unwrap().model(), "claude-sonnet-5-5");
        assert_eq!(s.thread(second).unwrap().effort(), Agent::Claude.default_effort());

        assert!(s.select_model(second, Agent::Claude.default_model()));
        assert!(s.select_effort(second, Agent::Claude.default_effort()));
        let id = s.add_thread(0, Agent::Claude, 0).unwrap();
        let t = s.thread(id).unwrap();
        assert_eq!(t.model(), Agent::Claude.default_model());
        assert_eq!(t.effort(), Agent::Claude.default_effort());
    }

    #[test]
    fn new_threads_fall_back_when_the_last_model_is_unavailable() {
        let mut s = Store::sample();
        s.last_model = Some("claude-retired-1".into());
        let id = s.add_thread(0, Agent::Claude, 0).unwrap();
        assert_eq!(s.thread(id).unwrap().model(), Agent::Claude.default_model());
    }

    #[test]
    fn choosing_a_codex_model_changes_the_provider_of_an_empty_thread() {
        let mut store = Store::sample();
        let id = store.projects[0].threads[0].id;
        assert_eq!(store.choose_model(id, Agent::Codex, "gpt-6.2-sol", 1), Some(id));
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.agent, Agent::Codex);
        assert_eq!(thread.model(), "gpt-6.2-sol");
        assert_eq!(store.projects[0].threads.len(), 2);
        assert!(store.choose_model(id, Agent::Claude, "gpt-6.2-sol", 2).is_none());
        assert_eq!(store.thread(id).unwrap().agent, Agent::Codex);
    }

    #[test]
    fn new_threads_use_the_last_chosen_provider() {
        let mut store = Store::sample();
        assert_eq!(store.last_agent(), Agent::Claude);
        let id = store.projects[0].threads[0].id;
        assert!(store.choose_model(id, Agent::Codex, "gpt-6.2-astra", 1).is_some());
        assert_eq!(store.last_agent(), Agent::Codex);
        let id = store.add_thread(0, store.last_agent(), 2).unwrap();
        assert_eq!(store.thread(id).unwrap().model(), "gpt-6.2-astra");

        let choices = [ModelChoice { id: "gemini-4-carbon".into(), name: "Gemini 4 Carbon".into() }];
        store.thread_mut(id).unwrap().messages.push(Message::user("Hi"));
        assert_eq!(store.choose_model_from(id, Agent::Antigravity, "gemini-4-carbon", &choices, 3), Some(id));
        assert_eq!(store.thread(id).unwrap().messages[1].body, "Switched from Codex · GPT-6.2-Astra to Antigravity · Gemini 4 Carbon");
        let next = store.add_thread(0, store.last_agent(), 4).unwrap();
        assert_eq!(store.thread(next).unwrap().model(), "gemini-4-carbon");
        let claude = store.add_thread(0, Agent::Claude, 5).unwrap();
        assert_eq!(store.thread(claude).unwrap().model(), Agent::Claude.default_model());
    }

    #[test]
    fn a_thread_with_a_draft_or_history_is_not_untouched() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        assert!(t.is_untouched());
        t.draft = "  ".into();
        assert!(t.is_untouched());
        t.draft = "fix the build".into();
        assert!(!t.is_untouched());
        t.draft.clear();
        t.messages.push(Message::user("hi"));
        assert!(!t.is_untouched());
    }

    #[test]
    fn drafts_are_saved_only_when_present() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        assert!(serde_json::to_value(&t).unwrap().get("draft").is_none());
        t.draft = "half a thought".into();
        let back: Thread = serde_json::from_value(serde_json::to_value(&t).unwrap()).unwrap();
        assert_eq!(back.draft, "half a thought");
    }

    #[test]
    fn choosing_a_different_provider_preserves_an_existing_conversation() {
        let mut store = Store::sample();
        let id = store.projects[0].threads[0].id;
        let thread = store.thread_mut(id).unwrap();
        thread.messages.push(Message::user("Existing prompt"));
        thread.session_id = Some("existing-session".into());
        let target = store.choose_model(id, Agent::Codex, "gpt-6.2-astra", 1).unwrap();
        assert_eq!(target, id);
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.agent, Agent::Codex);
        assert_eq!(thread.model(), "gpt-6.2-astra");
        assert_eq!(thread.messages[0].body, "Existing prompt");
        assert!(thread.session_id.is_none() && thread.handoff);
        let saved = serde_json::to_string(&store).unwrap();
        let mut store: Store = serde_json::from_str(&saved).unwrap();
        assert!(store.thread(id).unwrap().handoff);
        store.thread_mut(id).unwrap().status = Status::Running;
        assert_eq!(store.choose_model(id, Agent::Claude, Agent::Claude.default_model(), 2), None);
        store.thread_mut(id).unwrap().status = Status::Idle;
        assert_eq!(store.choose_model(id, Agent::Claude, Agent::Claude.default_model(), 3), Some(id));
        assert!(store.thread(id).unwrap().handoff);

    }

    #[test]
    fn any_running_sees_projectless_threads() {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Claude, 0);
        assert!(!store.any_running());
        store.thread_mut(id).unwrap().status = Status::Running;
        assert!(store.any_running());
    }

    #[test]
    fn model_switch_notices_record_only_changes_in_existing_conversations() {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Claude, 0);
        store.choose_model(id, Agent::Codex, "gpt-6.2-astra", 1).unwrap();
        assert!(store.thread(id).unwrap().messages.is_empty());
        store.thread_mut(id).unwrap().messages.push(Message::user("Hello"));
        store.choose_model(id, Agent::Codex, "gpt-6.2-astra", 2).unwrap();
        assert_eq!(store.thread(id).unwrap().messages.len(), 1);
        store.thread_mut(id).unwrap().status = Status::Running;
        assert!(store.choose_model(id, Agent::Claude, Agent::Claude.default_model(), 3).is_none());
        assert_eq!(store.thread(id).unwrap().messages.len(), 1);
        store.thread_mut(id).unwrap().status = Status::Idle;
        store.choose_model(id, Agent::Codex, "gpt-6.2-sol", 4).unwrap();
        let notice = &store.thread(id).unwrap().messages[1];
        assert_eq!(notice.role, Role::Notice);
        assert_eq!(notice.at, 4);
        assert_eq!(notice.body, format!("Switched from Codex · {} to Codex · {}",
            Agent::Codex.model_name("gpt-6.2-astra"), Agent::Codex.model_name("gpt-6.2-sol")));
        store.choose_model(id, Agent::Claude, Agent::Claude.default_model(), 5).unwrap();
        let restored: Store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        let notice = &restored.thread(id).unwrap().messages[2];
        assert!(notice.body.starts_with("Switched from Codex · "));
        assert!(notice.body.contains(" to Claude Code · "));
        assert_eq!(notice.at, 5);
    }

    #[test]
    fn same_provider_model_switch_keeps_native_context() {
        let mut store = Store::sample();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        let thread = store.thread_mut(id).unwrap();
        thread.session_id = Some("session".into());
        thread.messages.push(Message::user("Keep working"));
        thread.draft = "next step".into();
        thread.enqueue(Prompt { body: "queued".into(), attachments: vec![], quotes: vec![] });
        assert_eq!(store.choose_model(id, Agent::Codex, "gpt-6.2-astra", 1), Some(id));
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.session_id.as_deref(), Some("session"));
        assert!(!thread.handoff);
        assert_eq!(store.choose_model(id, Agent::Claude, Agent::Claude.default_model(), 2), Some(id));
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.draft, "next step");
        assert_eq!(thread.queue[0].body, "queued");
        assert_eq!(thread.messages[0].body, "Keep working");
        assert!(thread.handoff && thread.session_id.is_none());
    }

    #[test]
    fn stores_saved_without_settings_still_load() {
        let mut value = serde_json::to_value(Store::sample()).unwrap();
        value.as_object_mut().unwrap().remove("settings");
        let mut store: Store = serde_json::from_value(value).unwrap();
        assert_eq!(store.settings, Settings::default());
        let id = store.add_thread(0, Agent::Claude, 0).unwrap();
        let thread = store.thread(id).unwrap();
        assert_eq!((thread.model.as_deref(), thread.effort), (None, None));
    }

    #[test]
    fn changing_an_empty_threads_project_preserves_its_draft_and_choices() {
        let mut store = Store::default();
        let a = store.add_project(Path::new("/x/a"));
        let id = store.add_thread(a, Agent::Codex, 10).unwrap();
        let thread = store.thread_mut(id).unwrap();
        thread.draft = "fix this".into();
        thread.model = Some("gpt-6.2-astra".into());
        thread.checkout = Checkout::Worktree {
            path: "/x/worktree".into(), branch: "feature".into(), base: "main".into(),
        };
        assert!(store.change_thread_project(id, Some(Path::new("/x/b"))));
        assert!(store.projects[a].threads.is_empty());
        assert_eq!(store.checkout_dir_of(id).as_deref(), Some(Path::new("/x/b")));
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.draft, "fix this");
        assert_eq!(thread.model(), "gpt-6.2-astra");
        assert_eq!(thread.agent, Agent::Codex);
        assert_eq!(thread.checkout, Checkout::Project);
        assert!(store.change_thread_project(id, None));
        assert!(store.project_of(id).is_none());
        assert_eq!(store.thread(id).unwrap().draft, "fix this");
        assert!(store.change_thread_project(id, Some(Path::new("/x/a"))));
        assert_eq!(store.projects.len(), 2);
        assert_eq!(store.projects[a].threads[0].id, id);
    }

    #[test]
    fn project_changes_refuse_history_running_threads_and_sessions() {
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Claude, 0);
        store.thread_mut(id).unwrap().status = Status::Running;
        assert!(!store.change_thread_project(id, Some(Path::new("/x/a"))));
        store.thread_mut(id).unwrap().status = Status::Idle;
        store.thread_mut(id).unwrap().session_id = Some("session".into());
        assert!(!store.change_thread_project(id, Some(Path::new("/x/a"))));
        store.thread_mut(id).unwrap().session_id = None;
        store.thread_mut(id).unwrap().messages.push(Message::user("hi"));
        assert!(!store.change_thread_project(id, Some(Path::new("/x/a"))));
        assert!(store.projects.is_empty());
        assert!(!store.change_thread_project(999, None));
    }

    #[test]
    fn adding_the_same_folder_twice_reuses_the_project() {
        let mut s = Store::default();
        let a = s.add_project(Path::new("/x/app"));
        assert_eq!(s.add_project(Path::new("/x/app")), a);
        assert_eq!(s.projects[a].name, "app");
    }

    #[test]
    fn ids_survive_deleting_an_earlier_thread() {
        let mut s = Store::sample();
        let (first, second) = (s.projects[0].threads[0].id, s.projects[0].threads[1].id);
        assert!(s.delete_thread(first));
        assert_eq!(s.locate(second), Some((0, 0)));
        let third = s.add_thread(0, Agent::Claude, 0).unwrap();
        assert!(third != first && third != second);
    }

    #[test]
    fn running_threads_cannot_be_deleted() {
        let mut s = Store::sample();
        let id = s.projects[0].threads[0].id;
        s.thread_mut(id).unwrap().status = Status::Running;
        assert!(!s.delete_thread(id));
        assert!(!s.remove_project(0));
    }

    #[test]
    fn threads_of_all_projects_are_listed_by_latest_activity() {
        let mut s = Store::default();
        let a = s.add_project(Path::new("/x/a"));
        let b = s.add_project(Path::new("/x/b"));
        let first = s.add_thread(a, Agent::Claude, 10).unwrap();
        let second = s.add_thread(b, Agent::Claude, 20).unwrap();
        let third = s.add_thread(a, Agent::Claude, 20).unwrap();
        assert_eq!(s.thread_ids(false), [third, second, first]);

        s.thread_mut(first).unwrap().touch(30);
        assert_eq!(s.thread_ids(false), [first, third, second]);

        assert!(s.thread_mut(first).unwrap().settle());
        assert_eq!(s.thread_ids(false), [third, second]);
        assert_eq!(s.thread_ids(true), [first]);
        assert_eq!(s.first_thread_id(), Some(third));

        for id in [second, third] {
            assert!(s.thread_mut(id).unwrap().settle());
        }
        assert_eq!(s.first_thread_id(), Some(first));

        // Collapsed settled threads cannot be opened, unless pinned.
        s.settled_collapsed = true;
        assert!(!s.can_open(first));
        assert_eq!(s.first_thread_id(), None);
        assert!(s.pin(first, None));
        assert!(s.can_open(first));
    }

    #[test]
    fn reading_a_finished_thread_does_not_move_it() {
        let mut s = Store::default();
        let project = s.add_project(Path::new("/x/a"));
        let done = s.add_thread(project, Agent::Claude, 10).unwrap();
        let newer = s.add_projectless_thread(Agent::Claude, 20);
        let working = s.add_thread(project, Agent::Claude, 5).unwrap();
        s.thread_mut(working).unwrap().status = Status::Running;
        s.thread_mut(done).unwrap().touch(40);
        s.thread_mut(done).unwrap().unread = true;
        assert_eq!(s.thread_ids(false), [done, newer, working]);

        s.thread_mut(done).unwrap().unread = false;
        assert_eq!(s.thread_ids(false), [done, newer, working]);

        s.thread_mut(newer).unwrap().settle();
        s.thread_mut(done).unwrap().settle();
        assert_eq!(s.thread_ids(true), [done, newer]);
    }

    #[test]
    fn pinned_threads_keep_their_place_apart_from_the_others() {
        let mut s = Store::sample();
        let (a, b) = (s.projects[0].threads[0].id, s.projects[0].threads[1].id);
        let c = s.add_projectless_thread(Agent::Claude, 0);
        assert!(s.pin(b, None) && s.pin(c, None));
        assert_eq!(s.pinned_ids(), [b, c]);
        assert_eq!(s.thread_ids(false), [a]);
        assert_eq!(s.first_thread_id(), Some(b));

        // A thread dropped on a pinned one takes its place, from either side.
        assert!(s.pin(c, Some(b)));
        assert_eq!(s.pinned_ids(), [c, b]);
        assert!(s.pin(c, Some(b)));
        assert_eq!(s.pinned_ids(), [b, c]);
        assert!(s.pin(c, Some(c)));
        assert_eq!(s.pinned_ids(), [b, c]);
        assert!(s.pin(a, Some(c)));
        assert_eq!(s.pinned_ids(), [b, a, c]);
        assert!(s.pin(b, Some(404)));
        assert_eq!(s.pinned_ids(), [a, c, b]);
        assert!(s.pin(b, Some(a)));
        assert_eq!(s.pinned_ids(), [b, a, c]);

        // A pinned settled thread stays pinned and out of the settled group.
        assert!(s.thread_mut(a).unwrap().settle());
        assert!(!s.has_settled_threads());
        assert!(s.unpin(a));
        assert_eq!(s.thread_ids(true), [a]);
        assert_eq!(s.pinned_ids(), [b, c]);
        assert!(!s.pin(404, None));
    }

    #[test]
    fn a_removed_thread_goes_back_to_its_place() {
        let mut s = Store::sample();
        let ids: Vec<u64> = s.projects[0].threads.iter().map(|t| t.id).collect();
        let loose = s.add_projectless_thread(Agent::Claude, 0);
        let removed = s.take_thread(ids[0]).unwrap();
        assert!(s.thread(ids[0]).is_none());
        assert!(s.put_back(removed));
        assert_eq!(s.projects[0].threads.iter().map(|t| t.id).collect::<Vec<_>>(), ids);

        let removed = s.take_thread(loose).unwrap();
        assert!(s.put_back(removed));
        assert!(s.thread(loose).is_some());

        // Its project went away meanwhile.
        let removed = s.take_thread(ids[1]).unwrap();
        assert!(s.remove_project(0));
        assert!(!s.put_back(removed));

        s.thread_mut(loose).unwrap().status = Status::Running;
        assert!(s.take_thread(loose).is_none());
    }

    #[test]
    fn new_activity_brings_a_settled_thread_back() {
        let mut t = Thread::new(1, Agent::Claude, 10);
        assert!(t.settle());
        t.touch(20);
        assert!(!t.settled);
        assert_eq!(t.updated_at, 20);
    }

    #[test]
    fn only_threads_that_need_nothing_can_be_settled() {
        let mut t = Thread::new(1, Agent::Claude, 0);
        t.status = Status::Running;
        assert!(!t.settle());
        assert!(!t.settled);

        // A failed turn leaves nothing to approve, so settling dismisses it.
        t.status = Status::NeedsInput;
        assert!(t.settle());
        assert_eq!(t.status, Status::Idle);
    }

    #[test]
    fn threads_saved_without_activity_or_settled_state_still_load() {
        let mut value = serde_json::to_value(Thread::new(1, Agent::Claude, 10)).unwrap();
        let fields = value.as_object_mut().unwrap();
        fields.remove("updated_at");
        fields.remove("settled");
        let thread: Thread = serde_json::from_value(value).unwrap();
        assert_eq!((thread.updated_at, thread.settled), (0, false));
    }

    #[test]
    fn threads_report_who_else_runs_in_their_checkout() {
        let mut s = Store::sample();
        let (a, b) = (s.projects[0].threads[0].id, s.projects[0].threads[1].id);
        let c = s.add_thread(0, Agent::Claude, 0).unwrap();
        s.thread_mut(b).unwrap().title = "Other".into();
        s.thread_mut(b).unwrap().status = Status::Running;
        assert_eq!(s.running_beside(a), ["Other"]);
        assert!(s.running_beside(b).is_empty());

        let worktree = Checkout::Worktree {
            path: "/tmp/kiln-wt".into(),
            branch: "kiln/x".into(),
            base: "main".into(),
        };
        s.thread_mut(a).unwrap().session_id = Some("old".into());
        s.thread_mut(a).unwrap().messages.push(Message::user("hi"));
        s.thread_mut(a).unwrap().move_to(worktree.clone());
        assert_eq!(s.thread(a).unwrap().session_id, None);
        assert!(s.thread(a).unwrap().handoff);
        s.thread_mut(c).unwrap().move_to(Checkout::Project);
        assert!(!s.thread(c).unwrap().handoff, "nothing to recap");
        assert_eq!(s.checkout_dir_of(a).as_deref(), Some(Path::new("/tmp/kiln-wt")));
        assert!(s.running_beside(a).is_empty());
        assert_eq!(s.running_beside(c), ["Other"]);
        assert!(s.checkout_dirs().contains(&PathBuf::from("/tmp/kiln-wt")));

        let back: Thread = serde_json::from_value(serde_json::to_value(s.thread(a).unwrap()).unwrap()).unwrap();
        assert_eq!(back.checkout, worktree);
        let plain = serde_json::to_value(s.thread(c).unwrap()).unwrap();
        assert!(plain.get("checkout").is_none());
    }

    #[test]
    fn normalize_assigns_ids_to_legacy_threads() {
        let mut s = Store::sample();
        for t in &mut s.projects[0].threads {
            t.id = 0;
        }
        s.normalize();
        let a = s.projects[0].threads[0].id;
        let b = s.projects[0].threads[1].id;
        assert!(a != 0 && b != 0 && a != b);
        let c = s.add_thread(0, Agent::Claude, 0).unwrap();
        assert!(c != a && c != b);
    }
    #[test]
    fn switching_projects_preserves_history_and_refuses_running_threads() {
        let mut store = Store::default();
        let source = store.add_project(Path::new("/source"));
        let target = store.add_project(Path::new("/target"));
        let id = store.add_thread(source, Agent::Claude, 0).unwrap();
        let thread = store.thread_mut(id).unwrap();
        thread.messages.push(Message::user("Continue this work"));
        thread.session_id = Some("old-session".into());
        thread.status = Status::Running;
        assert!(!store.switch_project(id, Path::new("/target")));
        store.thread_mut(id).unwrap().status = Status::Idle;
        assert!(!store.switch_project(id, Path::new("/unknown")));
        assert!(store.switch_project(id, Path::new("/target")));
        assert!(store.projects[source].threads.is_empty());
        assert_eq!(store.projects[target].threads[0].id, id);
        let thread = store.thread(id).unwrap();
        assert_eq!(thread.messages[0].body, "Continue this work");
        assert!(thread.session_id.is_none() && thread.handoff);
    }

}
