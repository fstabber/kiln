//! Checking GitHub Releases for a newer Kiln, and installing it on request.

mod install;
pub(crate) mod release;

use crate::workspace::Workspace;
use gpui::{Context, Task};
pub(crate) use install::Install;
use install::Restart;
use release::Release;
use semver::Version;
use std::time::Duration;

/// How long after launch the first check waits, to keep startup quiet.
const FIRST_CHECK: Duration = Duration::from_secs(10);
const CHECK_EVERY: Duration = Duration::from_secs(12 * 60 * 60);

pub(crate) struct Updates {
    /// None for builds that never check, such as from source or with Nix.
    pub install: Option<Install>,
    pub status: Status,
    schedule: Task<()>,
}

impl Default for Updates {
    fn default() -> Self {
        Self { install: Install::detect(), status: Status::Idle, schedule: Task::ready(()) }
    }
}

pub(crate) enum Status {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading { version: Version, received: u64, total: u64 },
    /// Installed; the new version starts with the next launch.
    Ready { version: Version, restart: Restart },
    Failed(String),
}

impl Updates {
    /// Kiln can check for updates at all.
    pub fn supported(&self) -> bool {
        self.install.is_some()
    }

    pub fn updates_itself(&self) -> bool {
        self.install.as_ref().is_some_and(Install::updates_itself)
    }

    /// A newer version is out or installed, worth a word outside Settings.
    pub fn pending(&self) -> Option<&Version> {
        match &self.status {
            Status::Available(release) => Some(&release.version),
            Status::Downloading { version, .. } | Status::Ready { version, .. } => Some(version),
            _ => None,
        }
    }

    /// Show a sample update for a preview, as if this were an installed app.
    #[cfg(feature = "preview")]
    pub fn preview(&mut self, state: &str) -> Result<(), String> {
        let version = Version::new(0, 0, 2);
        let found = Release { version: version.clone(), page: String::new(), assets: Vec::new() };
        self.install = Some(Install::Bundle("/Applications/Kiln.app".into()));
        self.status = match state {
            "available" => Status::Available(found),
            "downloading" => Status::Downloading { version, received: 4_200_000, total: 10_600_000 },
            "ready" => Status::Ready { version, restart: Restart::sample() },
            "failed" => Status::Failed("Could not reach GitHub. Connection refused.".into()),
            _ => return Err("update state must be available, downloading, ready or failed".into()),
        };
        Ok(())
    }

    fn busy(&self) -> bool {
        matches!(self.status, Status::Checking | Status::Downloading { .. } | Status::Ready { .. })
    }
}

impl Workspace {
    /// Check now and then, while the setting allows it.
    pub(crate) fn schedule_update_checks(&mut self, cx: &mut Context<Self>) {
        if !self.updates.supported() {
            return;
        }
        self.updates.schedule = cx.spawn(async move |this, cx| {
            let mut wait = FIRST_CHECK;
            loop {
                cx.background_executor().timer(wait).await;
                wait = CHECK_EVERY;
                let checked = this.update(cx, |this, cx| {
                    // Turning the setting off stops checks without ending the schedule.
                    if this.store.settings.check_for_updates {
                        this.check_for_updates(false, cx);
                    }
                });
                if checked.is_err() {
                    break;
                }
            }
        });
    }

    /// Ask GitHub for a newer release. A check the user asked for also reports failure.
    pub(crate) fn check_for_updates(&mut self, asked: bool, cx: &mut Context<Self>) {
        if !self.updates.supported() || self.updates.busy() {
            return;
        }
        let previous = std::mem::replace(&mut self.updates.status, Status::Checking);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(install::check).await;
            let _ = this.update(cx, |this, cx| {
                this.updates.status = match result {
                    Ok(Some(release)) => Status::Available(release),
                    Ok(None) => Status::UpToDate,
                    Err(error) if asked => Status::Failed(error),
                    Err(error) => {
                        log::warn!("update check failed: {error}");
                        previous
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Download and install the available release, or open its page when this
    /// install is updated another way.
    pub(crate) fn install_update(&mut self, cx: &mut Context<Self>) {
        let Status::Available(release) = &self.updates.status else {
            return;
        };
        let Some(install) = self.updates.install.clone().filter(Install::updates_itself) else {
            cx.open_url(&release.page);
            return;
        };
        let release = release.clone();
        let version = release.version.clone();
        self.updates.status = Status::Downloading { version: version.clone(), received: 0, total: 0 };
        cx.notify();

        let (sender, receiver) = async_channel::bounded(1);
        cx.spawn(async move |this, cx| {
            while let Ok((received, total)) = receiver.recv().await {
                let updated = this.update(cx, |this, cx| {
                    if let Status::Downloading { received: r, total: t, .. } = &mut this.updates.status {
                        (*r, *t) = (received, total);
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                install::install(&install, &release, |received, total| {
                    // A full channel means the last report is still unread; skip this one.
                    let _ = sender.try_send((received, total));
                })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.updates.status = match result {
                    Ok(restart) => Status::Ready { version, restart },
                    Err(error) => {
                        log::warn!("update failed: {error}");
                        Status::Failed(error)
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Quit and start the installed update.
    pub(crate) fn restart_to_update(&mut self, cx: &mut Context<Self>) {
        let Status::Ready { restart, .. } = &self.updates.status else {
            return;
        };
        match restart.spawn() {
            Ok(()) => cx.quit(),
            Err(error) => {
                self.updates.status = Status::Failed(format!("Could not restart Kiln. {error}"));
                cx.notify();
            }
        }
    }
}
