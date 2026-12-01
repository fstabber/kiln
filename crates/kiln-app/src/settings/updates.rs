//! The version and update rows of the Settings dialog.

use super::{hint, row_icon, setting_row, settings_button};
use crate::{
    assets::Icon,
    update::{release, Status},
    workspace::Workspace,
};
use gpui::{div, prelude::*, Context, Div};

impl Workspace {
    pub(super) fn update_settings(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = self.theme;
        let updates = &self.updates;
        let check = |label| {
            settings_button("check-for-updates", theme, false)
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| this.check_for_updates(true, cx)))
                .into_any_element()
        };
        let (text, control) = match &updates.status {
            _ if !updates.supported() => {
                ("This build does not check for updates; update it the way it was built.".into(), None)
            }
            Status::Idle if self.store.settings.check_for_updates => {
                ("Kiln looks for new releases twice a day.".into(), Some(check("Check now")))
            }
            Status::Idle => ("Automatic checks are off.".into(), Some(check("Check now"))),
            Status::Checking => ("Checking for updates…".into(), None),
            Status::UpToDate => ("Kiln is up to date.".into(), Some(check("Check now"))),
            Status::Available(found) => {
                let (text, label) = if updates.updates_itself() {
                    (format!("Kiln {} is available.", found.version), "Update")
                } else if updates.install == Some(crate::update::Install::Package) {
                    (format!("Kiln {} is out; install its package to update.", found.version), "Release notes")
                } else {
                    (format!("Kiln {} is available.", found.version), "Download…")
                };
                let button = settings_button("install-update", theme, true)
                    .child(label)
                    .on_click(cx.listener(|this, _, _, cx| this.install_update(cx)))
                    .into_any_element();
                (text, Some(button))
            }
            Status::Downloading { version, received, total } => {
                let percent = (*received * 100).checked_div(*total).unwrap_or(0).min(100);
                (format!("Downloading Kiln {version}… {percent}%"), None)
            }
            Status::Ready { version, .. } => {
                let text = if self.turns.is_empty() {
                    format!("Kiln {version} is installed. Restart to use it.")
                } else {
                    format!("Kiln {version} is installed. Restarting stops running turns.")
                };
                let button = settings_button("restart-to-update", theme, true)
                    .child("Restart")
                    .on_click(cx.listener(|this, _, _, cx| this.restart_to_update(cx)))
                    .into_any_element();
                (text, Some(button))
            }
            Status::Failed(error) => (error.clone(), Some(check("Try again"))),
        };
        let version = setting_row(
            Some(row_icon(theme, Icon::Package)),
            match release::channel() {
                Some(channel) => format!("Kiln {} · {channel}", release::current()),
                None => format!("Kiln {}", release::current()),
            },
            Some(hint(theme, text)),
            div().children(control),
        );
        let mut rows = vec![version];
        if updates.supported() {
            rows.push(setting_row(
                Some(row_icon(theme, Icon::RefreshCw)),
                "Check for updates automatically",
                Some(hint(theme, "Asks GitHub Releases, sending nothing about this computer.")),
                self.segmented(
                    "check-for-updates-automatically",
                    self.store.settings.check_for_updates,
                    [(true, "On", None), (false, "Off", None)],
                    |s, value| s.check_for_updates = value,
                    cx,
                ),
            ));
        }
        rows
    }
}
