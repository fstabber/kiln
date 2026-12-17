//! Kiln's local state. `state.json` is a small index: settings, layout and the
//! order of threads. Each thread lives in its own file under `threads/`, so a
//! save rewrites only the threads that changed. Loads and saves take an
//! explicit path so tests can use a temporary directory.

use kiln_core::store::{Shared, ThreadOrder};
use kiln_core::{Store, Thread};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const VERSION: u64 = 3;
const BACKUP_LIMIT: usize = 5;

#[derive(Deserialize)]
struct Header {
    version: u64,
}

/// Versions 1 and 2 kept every thread in the state file.
#[derive(Deserialize)]
struct File {
    store: Store,
}

#[derive(Deserialize)]
struct Index {
    store: Store,
    threads: ThreadOrder,
}

#[derive(Serialize)]
struct SavedIndex<'a> {
    version: u64,
    store: &'a Store,
    threads: &'a ThreadOrder,
}

/// The threads as they are on disk. A thread that is still the same shared
/// value has not changed since it was written.
#[derive(Default)]
pub(crate) struct Written(Threads);

type Threads = HashMap<u64, Shared<Thread>>;

impl std::fmt::Debug for Written {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Written").field(&self.0.len()).finish()
    }
}

#[derive(Debug)]
pub enum Loaded {
    /// No state file yet.
    Missing,
    /// The store, what is on disk, and threads that could not be read.
    Ok(Box<Store>, Written, Vec<Lost>),
    /// File was unreadable; it was moved aside to the given name, with the
    /// thread files it named moved to the second.
    Corrupt(PathBuf, Option<PathBuf>),
    /// The file was left in place and must not be written by this version.
    Unsupported(u64),
}

/// A thread named by the index whose file was missing or unreadable.
#[derive(Debug)]
pub struct Lost {
    /// Where an unreadable file was moved aside.
    pub backup: Option<PathBuf>,
}

fn threads_dir(path: &Path) -> PathBuf {
    path.with_file_name("threads")
}

fn thread_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// Write the threads that differ from `written`, then the index, then remove
/// the files of threads that are gone. Each file is synced before it replaces
/// the old one, so a crash at any point leaves a complete earlier state.
pub(crate) fn save(path: &Path, store: &Store, written: &mut Written) -> io::Result<()> {
    let dir = threads_dir(path);
    std::fs::create_dir_all(&dir)?;
    let mut index = store.clone();
    let (order, threads) = index.take_threads();
    let mut current = HashMap::with_capacity(threads.len());
    let mut staged = Vec::new();
    for thread in threads {
        if !written.0.get(&thread.id).is_some_and(|old| Shared::same(old, &thread)) {
            staged.push(stage(&thread_path(&dir, thread.id), |w| serde_json::to_writer(w, &*thread))?);
        }
        current.insert(thread.id, thread);
    }
    // New thread files must be in place before an index names them.
    if !staged.is_empty() {
        commit(staged)?;
        sync_dir(&dir)?;
    }
    write_atomic(path, |w| serde_json::to_writer(w, &SavedIndex { version: VERSION, store: &index, threads: &order }))?;
    let gone: Vec<u64> = written.0.keys().filter(|id| !current.contains_key(id)).copied().collect();
    if !gone.is_empty() {
        // Old files go only once the index without them is durable.
        sync_dir(path.parent().unwrap_or(Path::new(".")))?;
        for id in gone {
            match std::fs::remove_file(thread_path(&dir, id)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    written.0 = current;
    Ok(())
}

/// Replace `path` with a complete, synced file: a crash mid-write never
/// leaves a half file.
fn write_atomic(path: &Path, write: impl FnOnce(&mut io::BufWriter<std::fs::File>) -> serde_json::Result<()>) -> io::Result<()> {
    commit(vec![stage(path, write)?])
}

/// A complete file written beside the one it will replace.
struct Staged {
    file: std::fs::File,
    tmp: PathBuf,
    path: PathBuf,
}

fn stage(path: &Path, write: impl FnOnce(&mut io::BufWriter<std::fs::File>) -> serde_json::Result<()>) -> io::Result<Staged> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut writer = io::BufWriter::new(options.open(&tmp)?);
    write(&mut writer).map_err(io::Error::other)?;
    let file = writer.into_inner().map_err(io::IntoInnerError::into_error)?;
    Ok(Staged { file, tmp, path: path.to_path_buf() })
}

/// Sync staged files, then move them into place.
fn commit(staged: Vec<Staged>) -> io::Result<()> {
    // On macOS `sync_all` also flushes the drive's whole cache, which is slow.
    // Hand each file to the drive, then flush its cache once for all of them.
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        for staged in &staged {
            // SAFETY: the descriptor belongs to a file that is open for the whole call.
            if unsafe { libc::fsync(staged.file.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        if let Some(last) = staged.last() {
            last.file.sync_all()?;
        }
    }
    #[cfg(not(target_os = "macos"))]
    for staged in &staged {
        staged.file.sync_all()?;
    }
    for staged in staged {
        std::fs::rename(&staged.tmp, &staged.path)?;
    }
    Ok(())
}

/// Make renames in `dir` durable. Windows has no directory handles to sync.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Checkpoint unfinished replies without adding them to the live transcript.
/// Only the threads with a partial reply are copied.
pub(crate) fn save_checkpoint(
    path: &Path,
    mut store: Store,
    partials: Vec<(u64, kiln_core::Message)>,
    written: &mut Written,
) -> io::Result<()> {
    for (id, message) in partials {
        if let Some(thread) = store.thread_mut(id) {
            thread.messages.push(message);
        }
    }
    save(path, &store, written)
}

/// One disk writer with at most one pending snapshot. New saves replace pending
/// work, but never race an in-flight atomic replacement.
pub(crate) struct SaveWorker {
    shared: std::sync::Arc<(std::sync::Mutex<Pending>, std::sync::Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

struct Checkpoint {
    store: Store,
    partials: Vec<(u64, kiln_core::Message)>,
}

#[derive(Default)]
struct Pending {
    store: Option<Checkpoint>,
    failed: bool,
    revision: u64,
    written: u64,
    closing: bool,
}

impl SaveWorker {
    /// `written` is what [`load`] found on disk at `path`.
    pub fn new(path: PathBuf, mut written: Written) -> Self {
        let shared = std::sync::Arc::new((std::sync::Mutex::new(Pending::default()), std::sync::Condvar::new()));
        let worker = shared.clone();
        let thread = std::thread::spawn(move || {
            let (lock, wake) = &*worker;
            loop {
                let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
                while pending.store.is_none() && !pending.closing {
                    pending = wake.wait(pending).unwrap_or_else(|e| e.into_inner());
                }
                let Some(store) = pending.store.take() else { break };
                let revision = pending.revision;
                drop(pending);
                let result = save_checkpoint(&path, store.store, store.partials, &mut written);
                if let Err(error) = &result {
                    log::error!("could not save state: {error}");
                }
                let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
                pending.failed = result.is_err();
                pending.written = revision;
                wake.notify_all();
            }
        });
        Self { shared, thread: Some(thread) }
    }

    pub fn submit(&self, store: Store, partials: Vec<(u64, kiln_core::Message)>) {
        let (lock, wake) = &*self.shared;
        let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
        pending.revision += 1;
        let obsolete = pending.store.replace(Checkpoint { store, partials });
        wake.notify_all();
        drop(pending);
        drop(obsolete);
    }

    pub fn needs_retry(&self) -> bool {
        self.shared.0.lock().unwrap_or_else(|e| e.into_inner()).failed
    }

    /// Capture the current revision; wait on a background executor at quit.
    pub fn flush(&self) -> impl FnOnce() + Send + 'static {
        let shared = self.shared.clone();
        let revision = shared.0.lock().unwrap_or_else(|e| e.into_inner()).revision;
        move || {
            let (lock, wake) = &*shared;
            let mut pending = lock.lock().unwrap_or_else(|e| e.into_inner());
            while pending.written < revision {
                pending = wake.wait(pending).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

impl Drop for SaveWorker {
    fn drop(&mut self) {
        let (lock, wake) = &*self.shared;
        lock.lock().unwrap_or_else(|e| e.into_inner()).closing = true;
        wake.notify_all();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

pub fn load(path: &Path) -> io::Result<Loaded> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Loaded::Missing),
        Err(e) => return Err(e),
    };
    // Read the version independently of the store, whose shape can change.
    let version = match serde_json::from_slice::<Header>(&bytes) {
        Ok(header) => header.version,
        Err(_) => return preserve_unreadable(path, &bytes),
    };
    let (mut store, written, lost) = match version {
        1 | 2 => {
            let mut store = match serde_json::from_slice::<File>(&bytes) {
                Ok(file) => file.store,
                Err(_) => return preserve_unreadable(path, &bytes),
            };
            let backup = backup_state(path, &bytes)?;
            if version == 1 {
                migrate_v1_to_v2(&mut store);
            } else {
                store.normalize();
            }
            let mut written = Written::default();
            save(path, &store, &mut written).map_err(|error| {
                io::Error::other(format!(
                    "Could not migrate state to version {VERSION}. {error}\n\nThe original was backed up at\n{}",
                    backup.display()
                ))
            })?;
            (store, written, Vec::new())
        }
        VERSION => {
            let Index { mut store, threads: order } = match serde_json::from_slice(&bytes) {
                Ok(index) => index,
                Err(_) => return preserve_unreadable(path, &bytes),
            };
            let (threads, lost) = read_threads(path, &order)?;
            let written = Written(threads.clone());
            store.put_threads(&order, threads);
            // Changes made here copy the thread, so the next save writes it.
            store.normalize();
            (store, written, lost)
        }
        _ => return Ok(Loaded::Unsupported(version)),
    };
    store.recover_interrupted_turns();
    Ok(Loaded::Ok(Box::new(store), written, lost))
}

/// Read the threads `order` names, and remove thread files it does not name:
/// those a crash left behind before their index was written, or after it
/// stopped naming them.
fn read_threads(path: &Path, order: &ThreadOrder) -> io::Result<(Threads, Vec<Lost>)> {
    let dir = threads_dir(path);
    let mut threads = HashMap::new();
    let mut lost = Vec::new();
    for &id in order.projects.iter().flatten().chain(&order.projectless) {
        let file = thread_path(&dir, id);
        let bytes = match std::fs::read(&file) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                lost.push(Lost { backup: None });
                continue;
            }
            Err(error) => return Err(error),
        };
        match serde_json::from_slice::<Thread>(&bytes) {
            Ok(thread) if thread.id == id => {
                threads.insert(id, Shared::new(thread));
            }
            _ => {
                let backup = backup_state(&file, &bytes)?;
                std::fs::remove_file(&file)?;
                lost.push(Lost { backup: Some(backup) });
            }
        }
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok((threads, lost)),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let orphan = match name.strip_suffix(".json") {
            Some(id) => id.parse().is_ok_and(|id: u64| !threads.contains_key(&id)),
            None => name.ends_with(".json.tmp"),
        };
        if orphan {
            if let Err(error) = std::fs::remove_file(&path) {
                log::warn!("could not remove {}: {error}", path.display());
            }
        }
    }
    Ok((threads, lost))
}

fn migrate_v1_to_v2(store: &mut Store) {
    store.normalize();
    // Early v1 builds used the workspace selection to remember the open thread.
    if store.last_opened_thread.is_none() {
        store.last_opened_thread = store.workspace.selected.filter(|&id| store.thread(id).is_some());
    }
}

fn preserve_unreadable(path: &Path, bytes: &[u8]) -> io::Result<Loaded> {
    let backup = backup_state(path, bytes)?;
    let unreadable = |error: io::Error| io::Error::other(format!(
        "Could not move the unreadable file aside. {error}\n\nThe original was backed up at\n{}",
        backup.display()
    ));
    // New threads reuse ids from 1, so their files must not replace these.
    let threads = threads_dir(path);
    let moved = match std::fs::symlink_metadata(&threads) {
        Ok(_) => {
            let to = backup.with_extension("threads");
            std::fs::rename(&threads, &to).map_err(unreadable)?;
            Some(to)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(unreadable(error)),
    };
    std::fs::remove_file(path).map_err(unreadable)?;
    Ok(Loaded::Corrupt(backup, moved))
}

fn backup_state(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let prefix = format!("{name}.backup-");
    let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.9fZ");
    // Publish only complete copies and never replace a previous backup.
    let mut file = tempfile::Builder::new()
        .prefix(&format!("{prefix}{timestamp}-"))
        .suffix(".tmp")
        .rand_bytes(12)
        .tempfile_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let backup = file.path().with_extension("bak");
    file.persist_noclobber(&backup)?;
    if let Err(error) = prune_backups(dir, &prefix, &backup) {
        log::warn!("could not prune state backups: {error}");
    }
    Ok(backup)
}

fn prune_backups(dir: &Path, prefix: &str, latest: &Path) -> io::Result<()> {
    let mut older = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        if Some(name.as_os_str()) != latest.file_name()
            && name.as_encoded_bytes().starts_with(prefix.as_bytes())
            && path.extension().is_some_and(|ext| ext == "bak")
            && entry.file_type()?.is_file()
        {
            older.push(path);
        }
    }
    older.sort_unstable();
    let excess = (older.len() + 1).saturating_sub(BACKUP_LIMIT);
    for path in older.into_iter().take(excess) {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    Ok(())
}

/// `KILN_STATE_DIR` overrides the location so dev and test runs never touch real data.
pub(crate) fn state_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("KILN_STATE_DIR") {
        return PathBuf::from(dir).join("state.json");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let local_app_data = || std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Kiln")
    } else if let Some(dir) = local_app_data().filter(|_| cfg!(windows)) {
        dir.join("Kiln")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(|d| PathBuf::from(d).join("kiln"))
            .unwrap_or_else(|| home.join(".local/share/kiln"))
    };
    base.join("state.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiln_core::policy::{Decision, PermissionMode};
    use kiln_core::{Agent, Appearance, Effort, Settings, Status};

    /// Write every thread, as a first save does.
    fn save(path: &Path, store: &Store) -> io::Result<()> {
        super::save(path, store, &mut Written::default())
    }

    /// The single-file layout of versions 1 and 2.
    #[derive(Serialize)]
    struct SavedFile<'a> {
        version: u64,
        store: &'a Store,
    }

    fn sample_store() -> Store {
        let mut store = Store::default();
        let project = store.add_project(Path::new("/tmp/kiln-sample"));
        store.add_thread(project, Agent::Claude, 0);
        store.add_thread(project, Agent::Claude, 0);
        store
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("kiln-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("state.json")
    }

    #[test]
    fn background_checkpoint_failures_can_retry_without_mutating_the_live_store() {
        let path = temp("background-retry");
        let parent = path.parent().unwrap();
        std::fs::write(parent, "not a directory").unwrap();
        let worker = SaveWorker::new(path.clone(), Written::default());
        let store = sample_store();
        let id = store.first_thread_id().unwrap();
        worker.submit(store.clone(), vec![(id, kiln_core::Message::agent("partial reply"))]);
        worker.flush()();
        assert!(worker.needs_retry());
        std::fs::remove_file(parent).unwrap();
        worker.submit(store.clone(), vec![(id, kiln_core::Message::agent("partial reply"))]);
        worker.flush()();
        assert!(!worker.needs_retry());
        let Loaded::Ok(saved, ..) = load(&path).unwrap() else { panic!("expected checkpoint") };
        assert_eq!(saved.thread(id).unwrap().messages.last().unwrap().body, "partial reply");
        assert!(store.thread(id).unwrap().messages.is_empty());
        drop(worker);
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn background_saves_keep_the_latest_snapshot_and_flush_before_drop() {
        let path = temp("background");
        let worker = SaveWorker::new(path.clone(), Written::default());
        let mut store = sample_store();
        for revision in 0..100 {
            store.settings.sidebar_width = Some(revision);
            worker.submit(store.clone(), vec![]);
        }
        worker.flush()();
        let Loaded::Ok(saved, ..) = load(&path).unwrap() else { panic!("expected saved state") };
        assert_eq!(saved.settings.sidebar_width, Some(99));
        store.settings.sidebar_width = Some(321);
        worker.submit(store, vec![]);
        drop(worker);
        let Loaded::Ok(saved, ..) = load(&path).unwrap() else { panic!("expected final state") };
        assert_eq!(saved.settings.sidebar_width, Some(321));
        assert!(!path.with_extension("json.tmp").exists());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn restores_last_opened_thread_across_launches() {
        let path = temp("last-opened");
        let mut store = sample_store();
        let id = store.projects[0].threads[1].id;
        store.last_opened_thread = Some(id);
        save(&path, &store).unwrap();
        let Loaded::Ok(mut back, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.startup_thread_id(), Some(id));
        assert!(back.delete_thread(id));
        assert_eq!(back.startup_thread_id(), back.first_thread_id());

        let projectless = back.add_projectless_thread(Agent::Codex, 0);
        back.last_opened_thread = Some(projectless);
        back.thread_mut(projectless).unwrap().settle();
        save(&path, &back).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.startup_thread_id(), Some(projectless));
    }

    #[test]
    fn older_state_without_last_opened_thread_still_loads() {
        let path = temp("legacy-last-opened");
        let store = sample_store();
        save(&path, &store).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.last_opened_thread, None);
        assert_eq!(back.startup_thread_id(), back.first_thread_id());
        assert_eq!(Store::default().startup_thread_id(), None);
    }

    #[test]
    fn restores_workspace_and_accepts_older_state() {
        use kiln_core::store::{SavedPanel, SavedTab};
        let path = temp("workspace");
        let mut store = sample_store();
        let id = store.first_thread_id().unwrap();
        store.workspace.selected = Some(id);
        store.workspace.panels.insert(id, SavedPanel {
            open: false,
            tabs: vec![SavedTab::Diff("src/main.rs".into()), SavedTab::Browser {
                title: "Local preview".into(), url: "http://localhost:3000/page".into(),
            }],
            active: Some(1),
        });
        store.settings.thread_details = true;
        save(&path, &store).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.workspace.selected, Some(id));
        let panel = &back.workspace.panels[&id];
        assert!(!panel.open);
        assert_eq!(panel.active, Some(1));
        assert!(matches!(&panel.tabs[0], SavedTab::Diff(p) if p == "src/main.rs"));
        assert!(matches!(&panel.tabs[1], SavedTab::Browser { url, .. } if url == "http://localhost:3000/page"));
        assert!(back.settings.thread_details);
        let mut old = serde_json::to_value(SavedFile { version: 2, store: &store }).unwrap();
        old["store"].as_object_mut().unwrap().remove("workspace");
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected legacy state") };
        assert!(back.workspace.panels.is_empty());
        assert_eq!(back.workspace.selected, None);
    }

    #[test]
    fn round_trips_sessions_policy_and_settings() {
        let path = temp("roundtrip");
        let mut store = sample_store();
        let id = store.projects[0].threads[0].id;
        let t = store.thread_mut(id).unwrap();
        t.session_id = Some("sess-1".into());
        t.model = Some("claude-sonnet-5-5".into());
        t.policy.network = Decision::Allow;
        let grant = kiln_core::policy::Grant { tool: "Bash".into(), capability: kiln_core::policy::Capability::Exec };
        t.grants.push(grant.clone());
        t.updated_at = 42;
        t.settled = true;
        store.settled_collapsed = true;
        store.projects[0].icon = Some("/pictures/mark.png".into());
        store.settings = Settings {
            diff: Default::default(),
            system_notifications: false,
            keep_awake: true,
            appearance: Appearance::Dark,
            palette: kiln_core::Palette::Sage,
            permission_mode: PermissionMode::FullAccess,
            web: Decision::Deny,
            branch_prefix: kiln_core::checkout::BranchPrefix::Custom("me".into()),
            fetch: kiln_core::Fetch::Always,
            commit_instructions: "Write in English.".into(),
            acp_agents: vec![kiln_core::acp::AcpAgent {
                id: kiln_core::acp::AcpId(2), name: "Dev".into(), program: "dsh".into(), args: vec!["acp".into()], enabled: true,
            }],
            commit_model: Some(kiln_core::settings::AgentModel {
                agent: kiln_core::Agent::Claude,
                model: "claude-haiku-5-5".into(),
            }),
            follow_up: kiln_core::FollowUp::Steer,
            detail: kiln_core::Detail::Answers,
            slash_skills: false,
            new_project_root: Some("/projects".into()),
            spelling: kiln_core::settings::SpellingSettings {
                english: false,
                languages: vec!["pl_PL".into()],
            },
            context_meter: false,
            auto_compact_tokens: Some(250_000),
            thread_details: true,
            project_commands: kiln_core::project_commands::CommandConfig::parse(
                r#"{"commands":[{"name":"Test","command":"cargo test","icon":"test"}]}"#,
            ).unwrap(),
            open_in: Some("dev.zed.Zed".into()),
            sidebar_width: Some(300),
            panel_width: Some(560),
            debug_logs: Some(true),
            window: Some(kiln_core::settings::WindowFrame { x: -1440, y: 80, width: 1100, height: 720 }),
            check_for_updates: false,
        };
        let second = store.projects[0].threads[1].id;
        store.thread_mut(second).unwrap().permission_mode = PermissionMode::Auto;
        assert!(store.select_model(second, "claude-haiku-5-5"));
        assert!(store.select_effort(second, Effort::High));
        save(&path, &store).unwrap();

        let Loaded::Ok(mut back, ..) = load(&path).unwrap() else { panic!("expected state") };
        let t = back.thread(id).unwrap();
        assert_eq!(t.session_id.as_deref(), Some("sess-1"));
        assert_eq!(t.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(t.permission_mode, PermissionMode::Manual);
        assert_eq!(t.policy.network, Decision::Allow);
        assert_eq!(t.grants, vec![grant]);
        assert_eq!((t.updated_at, t.settled), (42, true));
        assert!(back.settled_collapsed);
        assert_eq!(back.projects[0].icon.as_deref(), Some(Path::new("/pictures/mark.png")));
        assert_eq!(back.settings, store.settings);
        assert_eq!(back.thread(second).unwrap().permission_mode, PermissionMode::Auto);
        let new_id = back.add_thread(0, Agent::Claude, 0).unwrap();
        let new_thread = back.thread(new_id).unwrap();
        assert_eq!((new_thread.model(), new_thread.effort()), ("claude-haiku-5-5", Effort::High));
        assert_eq!(new_thread.permission_mode, PermissionMode::FullAccess);
    }

    #[test]
    fn a_projectless_thread_is_saved_and_can_move_without_losing_history() {
        use kiln_core::{Message, Prompt};

        let path = temp("projectless");
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 7);
        let thread = store.thread_mut(id).unwrap();
        thread.status = Status::Running;
        thread.session_id = Some("old-session".into());
        thread.messages.push(Message::user("Build a timer"));
        thread.enqueue(Prompt { body: "Add a pause button".into(), attachments: vec![], quotes: vec![] });
        save(&path, &store).unwrap();

        let Loaded::Ok(mut back, ..) = load(&path).unwrap() else { panic!("expected a saved thread") };
        assert_eq!(back.first_thread_id(), Some(id));
        assert_eq!(back.thread(id).unwrap().status, Status::Paused);
        assert_eq!(back.thread(id).unwrap().session_id.as_deref(), Some("old-session"));
        assert!(back.project_of(id).is_none());

        let project = Path::new("/projects/timer");
        assert!(back.attach_to_project(id, project));
        assert!(!back.attach_to_project(id, Path::new("/projects/another")));
        save(&path, &back).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected the moved thread") };
        assert_eq!(back.thread_ids(false), vec![id]);
        assert_eq!(back.checkout_dir_of(id).as_deref(), Some(project));
        let thread = back.thread(id).unwrap();
        assert_eq!(thread.session_id, None);
        assert!(thread.handoff);
        assert_eq!(thread.messages[0].body, "Build a timer");
        assert_eq!(thread.queue[0].body, "Add a pause button");
    }

    #[test]
    fn round_trips_visualization_source_and_preview() {
        use kiln_core::{Attachment, AttachmentContent, Message};

        let path = temp("visualization");
        let mut store = sample_store();
        let id = store.projects[0].threads[0].id;
        let mut message = Message::agent("");
        let attachment = Attachment {
            name: "Weekly builds".into(),
            content: AttachmentContent::Visualization {
                html: "<svg></svg>".into(),
                preview: Ok("AA==".into()),
                dark_preview: Some("AQ==".into()),
            },
        };
        message.attachments.push(attachment.clone());
        store.thread_mut(id).unwrap().messages.push(message);
        save(&path, &store).unwrap();

        let Loaded::Ok(reopened, ..) = load(&path).unwrap() else { panic!("expected state") };
        let message = reopened.thread(id).unwrap().messages.last().unwrap();
        assert_eq!(message.attachments, [attachment]);
    }

    #[test]
    fn threads_saved_without_a_permission_mode_load_as_manual() {
        let path = temp("legacy-permissions");
        let store = sample_store();
        let id = store.projects[0].threads[0].id;
        let mut json = serde_json::to_value(SavedFile { version: 2, store: &store }).unwrap();
        json["store"]["projects"][0]["threads"][0].as_object_mut().unwrap().remove("permission_mode");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!() };
        assert_eq!(back.thread(id).unwrap().permission_mode, PermissionMode::Manual);
    }

    #[test]
    fn running_threads_restore_with_manual_recovery() {
        let path = temp("running");
        let mut store = sample_store();
        let id = store.projects[0].threads[0].id;
        let projectless = store.add_projectless_thread(Agent::Codex, 0);
        store.thread_mut(id).unwrap().status = Status::Running;
        store.thread_mut(projectless).unwrap().status = Status::Running;
        save(&path, &store).unwrap();
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!() };
        assert_eq!(back.thread(id).unwrap().status, Status::Paused);
        assert_eq!(back.thread(projectless).unwrap().status, Status::Paused);
    }

    #[test]
    fn quitting_preserves_paused_stopped_and_failed_reasons_across_launches() {
        use kiln_core::Message;
        let path = temp("quit-reasons");
        let mut store = Store::default();
        let mut ids = Vec::new();
        for (status, notice) in [
            (Status::Running, "Partial reply"),
            (Status::Stopped, "Stopped"),
            (Status::NeedsInput, "Error: provider failed"),
        ] {
            let id = store.add_projectless_thread(Agent::Codex, 0);
            let thread = store.thread_mut(id).unwrap();
            thread.status = status;
            thread.messages.push(Message::user("Build it"));
            thread.messages.push(Message::notice(notice));
            ids.push(id);
        }
        store.recover_interrupted_turns();
        for _ in 0..2 {
            save(&path, &store).unwrap();
            let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!() };
            store = *back;
        }
        for (id, status, notice, count) in [
            (ids[0], Status::Paused, "Response paused because Kiln closed. Resume to continue the last request.", 3),
            (ids[1], Status::Stopped, "Stopped", 2),
            (ids[2], Status::NeedsInput, "Error: provider failed", 2),
        ] {
            let thread = store.thread(id).unwrap();
            assert_eq!(thread.status, status);
            assert_eq!(thread.messages.last().unwrap().body, notice);
            assert_eq!(thread.messages.len(), count);
        }
    }

    #[test]
    fn checkpoints_replace_partial_text_without_duplicating_the_live_transcript() {
        use kiln_core::Message;
        let path = temp("checkpoint");
        let mut store = Store::default();
        let id = store.add_projectless_thread(Agent::Codex, 0);
        let thread = store.thread_mut(id).unwrap();
        thread.status = Status::Running;
        thread.messages.push(Message::user("Go"));
        for text in ["Part", "Partial reply"] {
            save_checkpoint(&path, store.clone(), vec![(id, Message::agent(text))], &mut Written::default()).unwrap();
        }
        assert_eq!(store.thread(id).unwrap().messages.len(), 1);
        let Loaded::Ok(reopened, ..) = load(&path).unwrap() else { panic!() };
        let messages = &reopened.thread(id).unwrap().messages;
        assert_eq!(messages.len(), 3); // Request, latest partial, interruption notice.
        assert_eq!(messages[1].body, "Partial reply");
        let thread = store.thread_mut(id).unwrap();
        thread.status = Status::Idle;
        thread.messages.push(Message::agent("Complete reply"));
        save_checkpoint(&path, store.clone(), vec![], &mut Written::default()).unwrap();
        let Loaded::Ok(reopened, ..) = load(&path).unwrap() else { panic!() };
        assert_eq!(reopened.thread(id).unwrap().messages.len(), 2);
        assert_eq!(reopened.thread(id).unwrap().messages[1].body, "Complete reply");
    }

    #[test]
    fn interrupted_sessions_keep_requests_partial_replies_and_held_follow_ups() {
        use kiln_core::{Attachment, AttachmentContent, Message, Prompt};
        use kiln_core::store::CONTINUE_PROMPT;
        for agent in Agent::ALL {
            for session in [None, Some("provider-session".to_owned())] {
                let path = temp(&format!("interrupted-{}-{}", agent.label(), session.is_some()));
                let mut store = Store::default();
                let id = store.add_projectless_thread(agent, 0);
                let request = Prompt { body: "Inspect the attachment".into(), attachments: vec![Attachment {
                    name: "input.txt".into(), content: AttachmentContent::Text("original bytes".into()),
                }], quotes: vec![] };
                let thread = store.thread_mut(id).unwrap();
                thread.status = Status::Running;
                thread.session_id = session.clone();
                let mut message = Message::user(request.body.clone());
                message.attachments = request.attachments.clone();
                thread.messages.push(message);
                thread.messages.push(Message::agent("Partial reply"));
                thread.enqueue(Prompt { body: "Next request".into(), attachments: vec![], quotes: vec![] });
                save(&path, &store).unwrap();
                let Loaded::Ok(mut reopened, ..) = load(&path).unwrap() else { panic!() };
                let thread = reopened.thread_mut(id).unwrap();
                assert_eq!(thread.status, Status::Paused);
                assert!(thread.messages.last().unwrap().body.contains("paused because Kiln closed"));
                assert_eq!(thread.session_id, session);
                assert_eq!(thread.retry_prompt(), Some(request.clone()));
                assert_eq!(thread.resume_prompt(), Some(if session.is_some() {
                    Prompt { body: CONTINUE_PROMPT.into(), attachments: vec![], quotes: vec![] }
                } else { request }));
                assert!(thread.messages.iter().any(|m| m.body == "Partial reply"));
                assert_eq!(thread.next_queued(), None);
                assert_eq!(thread.queue.len(), 1);
                let count = thread.messages.len();
                save(&path, &reopened).unwrap();
                let Loaded::Ok(mut reopened, ..) = load(&path).unwrap() else { panic!() };
                assert_eq!(reopened.thread(id).unwrap().status, Status::Paused);
                reopened.recover_interrupted_turns();
                assert_eq!(reopened.thread(id).unwrap().messages.len(), count);
            }
        }
    }

    #[test]
    fn migrates_version_one_history_and_backs_up_the_original_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = sample_store();
        let id = store.projects[0].threads[1].id;
        store.workspace.selected = Some(id);
        let thread = store.thread_mut(id).unwrap();
        thread.session_id = Some("old-session".into());
        thread.messages.push(kiln_core::Message::user("Keep this conversation"));
        let original = serde_json::to_vec_pretty(&SavedFile { version: 1, store: &store }).unwrap();
        std::fs::write(&path, &original).unwrap();

        for _ in 0..2 {
            let Loaded::Ok(migrated, ..) = load(&path).unwrap() else { panic!("expected migrated state") };
            assert_eq!(migrated.startup_thread_id(), Some(id));
            let thread = migrated.thread(id).unwrap();
            assert_eq!(thread.session_id.as_deref(), Some("old-session"));
            assert_eq!(thread.messages[0].body, "Keep this conversation");
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(serde_json::from_slice::<Header>(&bytes).unwrap().version, VERSION);
        }
        let backups = backups_in(dir.path());
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), original);
    }

    #[test]
    fn refuses_newer_state_with_an_unknown_shape_without_touching_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let version = VERSION + 1;
        let bytes = format!(r#"{{"version":{version},"history":[1,2,3]}}"#);
        std::fs::write(&path, &bytes).unwrap();
        assert!(matches!(load(&path).unwrap(), Loaded::Unsupported(v) if v == version));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn leaves_version_one_in_place_when_migration_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let store = sample_store();
        let bytes = serde_json::to_vec(&SavedFile { version: 1, store: &store }).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
        assert!(load(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read(&backups_in(dir.path())[0]).unwrap(), bytes);
    }

    #[test]
    fn truncated_state_is_preserved_and_repeated_corruption_rotates_backups() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        assert!(matches!(load(&path).unwrap(), Loaded::Missing));
        let legacy = path.with_extension("json.corrupt");
        std::fs::write(&legacy, "older copy").unwrap();
        let mut copies = Vec::new();
        for index in 0..(BACKUP_LIMIT + 2) {
            let bytes = format!(r#"{{"version":{VERSION},"store":{{"projects":[{index}"#);
            std::fs::write(&path, &bytes).unwrap();
            let Loaded::Corrupt(backup, None) = load(&path).unwrap() else { panic!("expected corrupt state") };
            assert!(!path.exists());
            assert!(copies.iter().all(|(previous, _)| *previous != backup));
            copies.push((backup, bytes));
            for (file, expected) in &copies[copies.len().saturating_sub(BACKUP_LIMIT)..] {
                assert_eq!(std::fs::read_to_string(file).unwrap(), *expected);
            }
        }
        assert_eq!(backups_in(dir.path()).len(), BACKUP_LIMIT);
        assert_eq!(std::fs::read_to_string(legacy).unwrap(), "older copy");
    }

    #[test]
    fn saves_rewrite_only_changed_threads_and_remove_deleted_ones() {
        use kiln_core::Message;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = sample_store();
        let [first, second] = [0, 1].map(|t| store.projects[0].threads[t].id);
        let third = store.add_projectless_thread(Agent::Codex, 0);
        let Loaded::Missing = load(&path).unwrap() else { panic!("expected no state") };
        let worker = SaveWorker::new(path.clone(), Written::default());
        worker.submit(store.clone(), vec![]);
        worker.flush()();
        let threads = dir.path().join("threads");
        // A file the next save rewrites loses this marker.
        let marked = |id: u64| std::fs::read(thread_path(&threads, id)).unwrap() == b"unchanged";
        for id in [first, second] {
            std::fs::write(thread_path(&threads, id), "unchanged").unwrap();
        }
        store.thread_mut(second).unwrap().messages.push(Message::user("Only this changed"));
        assert!(store.delete_thread(third));
        worker.submit(store.clone(), vec![]);
        worker.flush()();
        assert!(marked(first));
        assert!(!marked(second));
        assert!(!thread_path(&threads, third).exists());
        std::fs::write(thread_path(&threads, first), serde_json::to_vec(&*store.projects[0].threads[0]).unwrap()).unwrap();
        drop(worker);
        let Loaded::Ok(back, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.thread_ids(false), store.thread_ids(false));
        assert_eq!(back.thread(second).unwrap().messages[0].body, "Only this changed");
        assert!(back.thread(third).is_none());
    }

    #[test]
    fn the_first_save_after_launch_writes_only_threads_changed_while_loading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = sample_store();
        let [idle, running] = [0, 1].map(|t| store.projects[0].threads[t].id);
        store.thread_mut(running).unwrap().status = Status::Running;
        save(&path, &store).unwrap();
        let Loaded::Ok(back, written, lost) = load(&path).unwrap() else { panic!("expected state") };
        assert!(lost.is_empty());
        let threads = dir.path().join("threads");
        std::fs::write(thread_path(&threads, idle), "unchanged").unwrap();
        let worker = SaveWorker::new(path.clone(), written);
        worker.submit(*back, vec![]);
        drop(worker);
        assert_eq!(std::fs::read(thread_path(&threads, idle)).unwrap(), b"unchanged");
        let reopened: Thread = serde_json::from_slice(&std::fs::read(thread_path(&threads, running)).unwrap()).unwrap();
        assert_eq!(reopened.status, Status::Paused);
    }

    #[test]
    fn loading_reports_lost_threads_and_removes_files_a_crash_left_behind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = sample_store();
        let [kept, missing] = [0, 1].map(|t| store.projects[0].threads[t].id);
        let unreadable = store.add_projectless_thread(Agent::Codex, 0);
        save(&path, &store).unwrap();
        let threads = dir.path().join("threads");
        std::fs::remove_file(thread_path(&threads, missing)).unwrap();
        std::fs::write(thread_path(&threads, unreadable), "{\"id\":").unwrap();
        // A thread written before a crash stopped its index, and a half write.
        std::fs::write(thread_path(&threads, 99), "{}").unwrap();
        std::fs::write(threads.join("7.json.tmp"), "{").unwrap();
        let Loaded::Ok(back, _, lost) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.thread_ids(false), vec![kept]);
        assert_eq!(lost.len(), 2);
        let backup = lost.iter().find_map(|l| l.backup.clone()).unwrap();
        assert_eq!(std::fs::read(backup).unwrap(), b"{\"id\":");
        let mut left: Vec<_> = std::fs::read_dir(&threads).unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".json") || name.ends_with(".tmp")).collect();
        left.sort();
        assert_eq!(left, vec![format!("{kept}.json")]);
    }

    #[test]
    fn migrates_version_two_into_an_index_and_thread_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = sample_store();
        let id = store.projects[0].threads[0].id;
        store.thread_mut(id).unwrap().messages.push(kiln_core::Message::user("Keep this"));
        let original = serde_json::to_vec_pretty(&SavedFile { version: 2, store: &store }).unwrap();
        std::fs::write(&path, &original).unwrap();
        let Loaded::Ok(migrated, ..) = load(&path).unwrap() else { panic!("expected migrated state") };
        assert_eq!(migrated.thread(id).unwrap().messages[0].body, "Keep this");
        let index: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(index["version"], VERSION);
        assert!(index["store"]["projects"][0]["threads"].as_array().unwrap().is_empty());
        assert_eq!(index["threads"]["projects"][0], serde_json::json!(store.projects[0].threads.iter().map(|t| t.id).collect::<Vec<_>>()));
        assert!(thread_path(&dir.path().join("threads"), id).exists());
        assert_eq!(std::fs::read(&backups_in(dir.path())[0]).unwrap(), original);
        let Loaded::Ok(reopened, ..) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(reopened.thread(id).unwrap().messages[0].body, "Keep this");
        assert_eq!(backups_in(dir.path()).len(), 1);
    }

    /// `cargo test --release -p kiln-app --bin kiln large_history -- --ignored --nocapture`
    #[test]
    #[ignore = "measures save cost on a large synthetic history"]
    fn large_history_save_cost() {
        use kiln_core::Message;
        use std::time::Instant;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut store = Store::default();
        let project = store.add_project(Path::new("/tmp/kiln-bench"));
        let body = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(8);
        let mut ids = Vec::new();
        for _ in 0..500 {
            let id = store.add_thread(project, Agent::Claude, 0).unwrap();
            let thread = store.thread_mut(id).unwrap();
            for i in 0..100 {
                thread.messages.push(if i % 2 == 0 { Message::user(body.clone()) } else { Message::agent(body.clone()) });
            }
            ids.push(id);
        }
        let mut written = Written::default();
        let started = Instant::now();
        super::save(&path, &store, &mut written).unwrap();
        eprintln!("first save of every thread: {:?}", started.elapsed());
        let (mut clone, mut write) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for &id in &ids[..20] {
            store.thread_mut(id).unwrap().messages.push(Message::agent("more"));
            let started = Instant::now();
            let snapshot = store.clone();
            clone += started.elapsed();
            let started = Instant::now();
            save_checkpoint(&path, snapshot, vec![(id, Message::agent("partial"))], &mut written).unwrap();
            write += started.elapsed();
        }
        eprintln!("ui snapshot: {:?}", clone / 20);
        eprintln!("save after one thread changed: {:?}", write / 20);
    }

    #[test]
    fn an_unreadable_index_moves_its_thread_files_aside_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let store = sample_store();
        let id = store.projects[0].threads[0].id;
        save(&path, &store).unwrap();
        std::fs::write(&path, format!(r#"{{"version":{VERSION},"store":"#)).unwrap();
        let Loaded::Corrupt(_, Some(threads)) = load(&path).unwrap() else { panic!("expected moved threads") };
        assert!(thread_path(&threads, id).exists());
        assert!(!dir.path().join("threads").exists());
        let mut fresh = Store::default();
        assert_eq!(fresh.add_projectless_thread(Agent::Codex, 0), id);
        save(&path, &fresh).unwrap();
        let Loaded::Ok(..) = load(&path).unwrap() else { panic!("expected fresh state") };
        assert!(thread_path(&threads, id).exists());
    }

    fn backups_in(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "bak"))
            .collect()
    }
}
