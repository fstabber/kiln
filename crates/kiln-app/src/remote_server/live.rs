//! The server's project list and the selected thread, updated by an ordered feed.

use super::client::{Client, Error, Result};
use kiln_core::remote::{Change, EventBatch, Snapshot, ThreadDetail};
use kiln_core::Role;

pub(super) struct Live {
    pub snapshot: Snapshot,
    pub detail: Option<ThreadDetail>,
}

impl Live {
    pub fn load(client: &Client, selected: Option<u64>) -> Result<Self> {
        let snapshot = client.snapshot()?;
        let detail = selected
            .filter(|id| {
                snapshot
                    .projects
                    .iter()
                    .any(|p| p.threads.iter().any(|t| t.id == *id))
            })
            .map(|id| client.thread(id))
            .transpose()?;
        if detail
            .as_ref()
            .is_some_and(|thread| thread.epoch != snapshot.epoch)
        {
            return Err(Error::Setup(
                "The server restarted while loading the thread. Reconnecting…".into(),
            ));
        }
        Ok(Self { snapshot, detail })
    }

    /// Returns false for a gap or a new server epoch. Discard this view and reload it.
    pub fn apply(&mut self, batch: EventBatch) -> bool {
        if batch.resync || batch.epoch != self.snapshot.epoch {
            return false;
        }
        for event in batch.events {
            if event.seq <= self.snapshot.seq {
                continue;
            }
            if self.snapshot.seq.checked_add(1) != Some(event.seq)
                || !self.apply_change(event.seq, event.change)
            {
                return false;
            }
            self.snapshot.seq = event.seq;
        }
        self.snapshot.seq == batch.seq
    }

    fn apply_change(&mut self, seq: u64, change: Change) -> bool {
        match &change {
            Change::Project { dir, name } => {
                if let Some(project) = self.snapshot.projects.iter_mut().find(|p| p.dir == *dir) {
                    project.name.clone_from(name);
                } else {
                    self.snapshot
                        .projects
                        .push(kiln_core::remote::ProjectSummary {
                            dir: dir.clone(),
                            name: name.clone(),
                            threads: Vec::new(),
                        });
                }
            }
            Change::Thread { thread } => {
                let Some(project) = self
                    .snapshot
                    .projects
                    .iter_mut()
                    .find(|p| p.dir == thread.project)
                else {
                    return false;
                };
                if let Some(old) = project.threads.iter_mut().find(|t| t.id == thread.id) {
                    old.clone_from(thread);
                } else {
                    project.threads.push(thread.clone());
                }
            }
            Change::ThreadRemoved { id } => {
                for project in &mut self.snapshot.projects {
                    project.threads.retain(|t| t.id != *id);
                }
                if self
                    .detail
                    .as_ref()
                    .is_some_and(|detail| detail.thread.id == *id && seq > detail.seq)
                {
                    self.detail = None;
                }
            }
            _ => {}
        }
        let Some(detail) = self.detail.as_mut().filter(|detail| seq > detail.seq) else {
            return true;
        };
        let id = detail.thread.id;
        match change {
            Change::Thread { thread } if thread.id == id => {
                if !thread.live {
                    detail.live_text.clear();
                }
                detail.thread = thread;
            }
            Change::Message {
                thread,
                index,
                message,
            } if thread == id => {
                if index != detail.messages.len() {
                    return false;
                }
                if message.role == Role::Agent && message.tool.is_none() && !message.body.is_empty()
                {
                    detail.live_text.clear();
                }
                detail.messages.push(message);
            }
            Change::MessageChanged {
                thread,
                index,
                message,
            } if thread == id => {
                let Some(old) = detail.messages.get_mut(index) else {
                    return false;
                };
                *old = message;
            }
            Change::Text { thread, delta } if thread == id => detail.live_text.push_str(&delta),
            Change::Approvals { thread, approvals } if thread == id => detail.approvals = approvals,
            Change::Background { thread, tasks } if thread == id => detail.background = tasks,
            Change::Secrets { thread, requests } if thread == id => detail.secrets = requests,
            _ => {}
        }
        detail.seq = seq;
        true
    }
}
