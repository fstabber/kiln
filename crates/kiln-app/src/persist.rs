//! Kiln's local state file. Loads and saves take an explicit path so tests
//! can use a temporary directory.

use kiln_core::Store;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    store: Store,
}

#[derive(Serialize)]
struct SavedFile<'a> {
    version: u32,
    store: &'a Store,
}

#[derive(Debug)]
pub enum Loaded {
    /// No state file yet.
    Missing,
    Ok(Box<Store>),
    /// File was unreadable; it was moved aside to the given name.
    Corrupt(std::path::PathBuf),
}

/// Write atomically: a crash mid-write never leaves a half file.
pub fn save(path: &Path, store: &Store) -> io::Result<()> {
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
    let file = options.open(&tmp)?;
    let mut writer = io::BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, &SavedFile { version: VERSION, store })
        .map_err(io::Error::other)?;
    io::Write::flush(&mut writer)?;
    drop(writer);
    std::fs::rename(&tmp, path)
}

/// Checkpoint unfinished replies without adding them to the live transcript.
pub(crate) fn save_checkpoint(path: &Path, mut store: Store, partials: Vec<(u64, kiln_core::Message)>) -> io::Result<()> {
    for (id, message) in partials {
        if let Some(thread) = store.thread_mut(id) {
            thread.messages.push(message);
        }
    }
    save(path, &store)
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
    pub fn new(path: PathBuf) -> Self {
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
                let result = save_checkpoint(&path, store.store, store.partials);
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
    match serde_json::from_slice::<File>(&bytes) {
        Ok(f) if f.version == VERSION => {
            let mut store = f.store;
            store.normalize();
            store.recover_interrupted_turns();
            Ok(Loaded::Ok(Box::new(store)))
        }
        _ => {
            let aside = path.with_extension("json.corrupt");
            std::fs::rename(path, &aside)?;
            Ok(Loaded::Corrupt(aside))
        }
    }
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
        let worker = SaveWorker::new(path.clone());
        let store = sample_store();
        let id = store.first_thread_id().unwrap();
        worker.submit(store.clone(), vec![(id, kiln_core::Message::agent("partial reply"))]);
        worker.flush()();
        assert!(worker.needs_retry());
        std::fs::remove_file(parent).unwrap();
        worker.submit(store.clone(), vec![(id, kiln_core::Message::agent("partial reply"))]);
        worker.flush()();
        assert!(!worker.needs_retry());
        let Loaded::Ok(saved) = load(&path).unwrap() else { panic!("expected checkpoint") };
        assert_eq!(saved.thread(id).unwrap().messages.last().unwrap().body, "partial reply");
        assert!(store.thread(id).unwrap().messages.is_empty());
        drop(worker);
        std::fs::remove_dir_all(parent).unwrap();
    }

    #[test]
    fn background_saves_keep_the_latest_snapshot_and_flush_before_drop() {
        let path = temp("background");
        let worker = SaveWorker::new(path.clone());
        let mut store = sample_store();
        for revision in 0..100 {
            store.settings.sidebar_width = Some(revision);
            worker.submit(store.clone(), vec![]);
        }
        worker.flush()();
        let Loaded::Ok(saved) = load(&path).unwrap() else { panic!("expected saved state") };
        assert_eq!(saved.settings.sidebar_width, Some(99));
        store.settings.sidebar_width = Some(321);
        worker.submit(store, vec![]);
        drop(worker);
        let Loaded::Ok(saved) = load(&path).unwrap() else { panic!("expected final state") };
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
        let Loaded::Ok(mut back) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.startup_thread_id(), Some(id));
        assert!(back.delete_thread(id));
        assert_eq!(back.startup_thread_id(), back.first_thread_id());

        let projectless = back.add_projectless_thread(Agent::Codex, 0);
        back.last_opened_thread = Some(projectless);
        back.thread_mut(projectless).unwrap().settle();
        save(&path, &back).unwrap();
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.startup_thread_id(), Some(projectless));
    }

    #[test]
    fn older_state_without_last_opened_thread_still_loads() {
        let path = temp("legacy-last-opened");
        let store = sample_store();
        save(&path, &store).unwrap();
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!("expected state") };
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
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!("expected state") };
        assert_eq!(back.workspace.selected, Some(id));
        let panel = &back.workspace.panels[&id];
        assert!(!panel.open);
        assert_eq!(panel.active, Some(1));
        assert!(matches!(&panel.tabs[0], SavedTab::Diff(p) if p == "src/main.rs"));
        assert!(matches!(&panel.tabs[1], SavedTab::Browser { url, .. } if url == "http://localhost:3000/page"));
        assert!(back.settings.thread_details);
        let mut old = serde_json::to_value(File { version: VERSION, store }).unwrap();
        old["store"].as_object_mut().unwrap().remove("workspace");
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!("expected legacy state") };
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
            system_notifications: false,
            keep_awake: true,
            appearance: Appearance::Dark,
            permission_mode: PermissionMode::FullAccess,
            web: Decision::Deny,
            branch_prefix: kiln_core::checkout::BranchPrefix::Custom("me".into()),
            fetch: kiln_core::Fetch::Always,
            follow_up: kiln_core::FollowUp::Steer,
            new_project_root: Some("/projects".into()),
            spelling: kiln_core::settings::SpellingSettings {
                english: false,
                languages: vec!["pl_PL".into()],
            },
            context_meter: false,
            thread_details: true,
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

        let Loaded::Ok(mut back) = load(&path).unwrap() else { panic!("expected state") };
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
        thread.enqueue(Prompt { body: "Add a pause button".into(), attachments: vec![] });
        save(&path, &store).unwrap();

        let Loaded::Ok(mut back) = load(&path).unwrap() else { panic!("expected a saved thread") };
        assert_eq!(back.first_thread_id(), Some(id));
        assert_eq!(back.thread(id).unwrap().status, Status::Paused);
        assert_eq!(back.thread(id).unwrap().session_id.as_deref(), Some("old-session"));
        assert!(back.project_of(id).is_none());

        let project = Path::new("/projects/timer");
        assert!(back.attach_to_project(id, project));
        assert!(!back.attach_to_project(id, Path::new("/projects/another")));
        save(&path, &back).unwrap();
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!("expected the moved thread") };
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

        let Loaded::Ok(reopened) = load(&path).unwrap() else { panic!("expected state") };
        let message = reopened.thread(id).unwrap().messages.last().unwrap();
        assert_eq!(message.attachments, [attachment]);
    }

    #[test]
    fn threads_saved_without_a_permission_mode_load_as_manual() {
        let path = temp("legacy-permissions");
        let store = sample_store();
        let id = store.projects[0].threads[0].id;
        save(&path, &store).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        json["store"]["projects"][0]["threads"][0].as_object_mut().unwrap().remove("permission_mode");
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!() };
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
        let Loaded::Ok(back) = load(&path).unwrap() else { panic!() };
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
            let Loaded::Ok(back) = load(&path).unwrap() else { panic!() };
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
            save_checkpoint(&path, store.clone(), vec![(id, Message::agent(text))]).unwrap();
        }
        assert_eq!(store.thread(id).unwrap().messages.len(), 1);
        let Loaded::Ok(reopened) = load(&path).unwrap() else { panic!() };
        let messages = &reopened.thread(id).unwrap().messages;
        assert_eq!(messages.len(), 3); // Request, latest partial, interruption notice.
        assert_eq!(messages[1].body, "Partial reply");
        let thread = store.thread_mut(id).unwrap();
        thread.status = Status::Idle;
        thread.messages.push(Message::agent("Complete reply"));
        save_checkpoint(&path, store.clone(), vec![]).unwrap();
        let Loaded::Ok(reopened) = load(&path).unwrap() else { panic!() };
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
                }] };
                let thread = store.thread_mut(id).unwrap();
                thread.status = Status::Running;
                thread.session_id = session.clone();
                let mut message = Message::user(request.body.clone());
                message.attachments = request.attachments.clone();
                thread.messages.push(message);
                thread.messages.push(Message::agent("Partial reply"));
                thread.enqueue(Prompt { body: "Next request".into(), attachments: vec![] });
                save(&path, &store).unwrap();
                let Loaded::Ok(mut reopened) = load(&path).unwrap() else { panic!() };
                let thread = reopened.thread_mut(id).unwrap();
                assert_eq!(thread.status, Status::Paused);
                assert!(thread.messages.last().unwrap().body.contains("paused because Kiln closed"));
                assert_eq!(thread.session_id, session);
                assert_eq!(thread.retry_prompt(), Some(request.clone()));
                assert_eq!(thread.resume_prompt(), Some(if session.is_some() {
                    Prompt { body: CONTINUE_PROMPT.into(), attachments: vec![] }
                } else { request }));
                assert!(thread.messages.iter().any(|m| m.body == "Partial reply"));
                assert_eq!(thread.next_queued(), None);
                assert_eq!(thread.queue.len(), 1);
                let count = thread.messages.len();
                save(&path, &reopened).unwrap();
                let Loaded::Ok(mut reopened) = load(&path).unwrap() else { panic!() };
                assert_eq!(reopened.thread(id).unwrap().status, Status::Paused);
                reopened.recover_interrupted_turns();
                assert_eq!(reopened.thread(id).unwrap().messages.len(), count);
            }
        }
    }

    #[test]
    fn missing_and_corrupt_files_are_handled() {
        let path = temp("bad");
        assert!(matches!(load(&path).unwrap(), Loaded::Missing));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        let Loaded::Corrupt(aside) = load(&path).unwrap() else { panic!() };
        assert!(aside.exists() && !path.exists());
    }
}
