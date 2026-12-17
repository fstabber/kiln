//! The Providers page: whether each agent's tool is installed, and how to install it.

use super::{hint, row_tile, setting_row, settings_button};
use crate::{
    assets::{icon, Icon},
    theme::MONO,
    workspace::{agent_icon, Workspace},
};
use gpui::{div, prelude::*, px, ClipboardItem, Context, Div, FontWeight, SharedString, Task};
use kiln_agent::providers::Installed;
use kiln_core::Agent;

/// One way to install a provider's tool.
struct Step {
    /// Where the command runs, such as "Terminal" or "PowerShell".
    shell: &'static str,
    command: &'static str,
}

#[derive(Default)]
pub(crate) struct ProvidersState {
    /// Each provider's tool, in `Agent::ALL` order; `None` until its first check ends.
    found: [Option<Option<Installed>>; Agent::ALL.len()],
    checking: Vec<Task<()>>,
    pending: usize,
    /// The command last copied, shown as copied until another is.
    copied: Option<&'static str>,
}

impl Workspace {
    /// Look for every provider's tool again, unless a check is under way.
    pub(crate) fn detect_providers(&mut self, cx: &mut Context<Self>) {
        if self.providers.pending > 0 {
            return;
        }
        if self.opencode_models_load.is_none() && matches!(self.opencode_models, Some(Err(_))) {
            self.opencode_models = None;
        }
        if self.antigravity_models_load.is_none() && matches!(self.antigravity_models, Some(Err(_))) {
            self.antigravity_models = None;
        }
        self.providers.pending = Agent::ALL.len();
        self.providers.checking = Agent::ALL
            .into_iter()
            .enumerate()
            .map(|(i, agent)| {
                cx.spawn(async move |this, cx| {
                    let found = blocking::unblock(move || kiln_agent::providers::detect(agent)).await;
                    let _ = this.update(cx, |this, cx| {
                        let providers = &mut this.providers;
                        providers.found[i] = Some(found);
                        providers.pending -= 1;
                        cx.notify();
                    });
                })
            })
            .collect();
        cx.notify();
    }

    /// The last check found no tool for `agent`. False while it is unknown.
    /// A configured ACP agent is missing while it is off or removed.
    pub(crate) fn provider_missing(&self, agent: Agent) -> bool {
        match agent {
            Agent::Acp(id) => !kiln_core::acp::get(id).is_some_and(|agent| agent.enabled),
            _ => matches!(self.providers.found[index(agent)], Some(None)),
        }
    }

    /// The provider a new thread starts with: the last one chosen, unless it is
    /// missing and another is installed.
    pub(crate) fn new_thread_agent(&self) -> Agent {
        let last = self.store.last_agent();
        if !self.provider_missing(last) {
            return last;
        }
        Agent::available().into_iter().find(|agent| !self.provider_missing(*agent)).unwrap_or(last)
    }

    #[cfg(feature = "preview")]
    pub(crate) fn preview_providers(&mut self, cx: &mut Context<Self>) {
        self.providers.found = [
            Some(Some(Installed {
                path: if cfg!(windows) {
                    r"C:\Users\you\.local\bin\claude.exe".into()
                } else {
                    "/Users/you/.local/bin/claude".into()
                },
                version: Some("2.1.0 (Claude Code)".into()),
            })),
            Some(None),
            Some(None),
            Some(Some(Installed {
                path: if cfg!(windows) {
                    r"C:\Users\you\.local\bin\agy.exe".into()
                } else {
                    "/Users/you/.local/bin/agy".into()
                },
                version: Some("1.5.29".into()),
            })),
        ];
        self.preview_acp_agents();
        self.settings_modal = Some(super::SettingsModal {
            focus: cx.focus_handle(),
            previous_focus: None,
            page: super::Page::Providers,
            worktrees: Default::default(),
        });
    }

    pub(super) fn provider_settings(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = self.theme;
        let checking = self.providers.pending > 0;
        let mut rows: Vec<Div> = Agent::ALL
            .into_iter()
            .zip(&self.providers.found)
            .map(|(agent, found)| self.provider_row(agent, found.as_ref(), cx))
            .collect();
        rows.push(setting_row(
            None,
            "Installed something?",
            Some(hint(
                theme,
                "Check again. If a tool is still not found, restart Kiln so it sees the new PATH.",
            )),
            settings_button("check-providers", theme, false)
                .gap_1p5()
                .when(checking, |d| d.opacity(0.5))
                .child(icon(Icon::RefreshCw, 13.))
                .child(if checking { "Checking…" } else { "Check again" })
                .on_click(cx.listener(|this, _, _, cx| this.detect_providers(cx))),
        ));
        rows
    }

    fn provider_row(&self, agent: Agent, found: Option<&Option<Installed>>, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let (status, color, about) = match found {
            None => ("Checking…", theme.muted, hint(theme, "Looking for it on PATH.")),
            Some(Some(installed)) => (
                "Installed",
                theme.ok,
                div()
                    .flex()
                    .flex_col()
                    .text_xs()
                    .text_color(theme.muted)
                    .children(installed.version.clone())
                    .child(div().font_family(MONO).child(installed.path.display().to_string()))
                    .into_any_element(),
            ),
            Some(None) if agent == Agent::Antigravity => (
                "Unavailable",
                theme.warn,
                hint(theme, "Install or update agy on PATH to a version with ACP, sandboxing and the telemetry opt-out."),
            ),
            Some(None) => (
                "Not installed",
                theme.warn,
                hint(
                    theme,
                    format!(
                        "No {} command on PATH, where threads start it. Install it with one of these:",
                        kiln_agent::providers::program(agent)
                    ),
                ),
            ),
        };
        let lead = row_tile(theme).child(agent_icon(agent, 15., theme.text));
        let sign_in = match agent {
            Agent::Acp(_) => None,
            Agent::OpenCode => Some("Uses the providers you signed in to with `opencode auth login`."),
            Agent::Antigravity => Some("Uses the account configured in the Antigravity CLI. Requires an eligible account."),
            _ => None,
        };
        let about = if let (Some(sign_in), Some(Some(_))) = (sign_in, found) {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(about)
                .child(hint(theme, sign_in))
                .into_any_element()
        } else {
            about
        };
        let badge = div()
            .flex()
            .items_center()
            .gap_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(color)
            .child(div().size(px(6.)).rounded_full().bg(color))
            .child(status);
        setting_row(Some(lead), agent.name(), Some(about), badge).when(matches!(found, Some(None)), |d| {
            d.child(self.install_steps(agent, cx))
        })
    }

    /// The commands that install `agent`'s tool on this system, and its guide.
    fn install_steps(&self, agent: Agent, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let (steps, guide) = install(agent);
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .pl(px(40.))
            .children(steps.iter().map(|step| {
                let command = step.command;
                let copied = self.providers.copied == Some(command);
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(76.)).flex_shrink_0().text_xs().text_color(theme.muted).child(step.shell))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.window)
                            .text_xs()
                            .font_family(MONO)
                            .child(command),
                    )
                    .child(
                        settings_button(SharedString::from(format!("copy-{command}")), theme, false)
                            .h(px(26.))
                            .gap_1()
                            .text_xs()
                            .child(icon(if copied { Icon::Check } else { Icon::Copy }, 12.))
                            .child(if copied { "Copied" } else { "Copy" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(command.to_owned()));
                                this.providers.copied = Some(command);
                                cx.notify();
                            })),
                    )
            }))
            .child(
                div().flex().child(
                    div()
                        .id(SharedString::from(format!("install-guide-{}", agent.label())))
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.accent)
                        .cursor_pointer()
                        .hover(|d| d.underline())
                        .child(format!("{} install guide", agent.name()))
                        .child(icon(Icon::ExternalLink, 11.))
                        .on_click(move |_, _, cx| cx.open_url(guide)),
                ),
            )
            .when(agent == Agent::OpenCode, |d| {
                d.child(hint(theme, "OpenCode uses the providers you sign in to with `opencode auth login`."))
            })
    }
}

/// Where a built-in provider is in `Agent::ALL`.
fn index(agent: Agent) -> usize {
    Agent::ALL.iter().position(|a| *a == agent).expect("a built-in provider")
}

/// Install commands for `agent` on this system, most direct first, and the
/// provider's own install guide.
fn install(agent: Agent) -> (&'static [Step], &'static str) {
    const NPM_CLAUDE: Step = Step { shell: "npm", command: "npm install -g @anthropic-ai/claude-code" };
    const NPM_CODEX: Step = Step { shell: "npm", command: "npm install -g @openai/codex" };
    const NPM_OPENCODE: Step = Step { shell: "npm", command: "npm install -g @opencode/cli" };
    const CURL_OPENCODE: Step = Step { shell: "Terminal", command: "curl -fsSL https://opencode.ai/v2/install | bash" };
    match agent {
        Agent::Claude => (
            if cfg!(windows) {
                &[Step { shell: "PowerShell", command: "irm https://claude.ai/install.ps1 | iex" }, NPM_CLAUDE]
            } else if cfg!(target_os = "macos") {
                &[
                    Step { shell: "Terminal", command: "curl -fsSL https://claude.ai/install.sh | bash" },
                    Step { shell: "Homebrew", command: "brew install --cask claude-code" },
                    NPM_CLAUDE,
                ]
            } else {
                &[Step { shell: "Terminal", command: "curl -fsSL https://claude.ai/install.sh | bash" }, NPM_CLAUDE]
            },
            "https://code.claude.com/docs/en/setup",
        ),
        Agent::Codex => (
            if cfg!(target_os = "macos") {
                &[NPM_CODEX, Step { shell: "Homebrew", command: "brew install --cask codex" }]
            } else {
                &[NPM_CODEX]
            },
            "https://developers.openai.com/codex/cli",
        ),
        Agent::Antigravity => (
            if cfg!(windows) {
                &[Step { shell: "PowerShell", command: "irm https://antigravity.google/cli/install.ps1 | iex" }]
            } else {
                &[Step { shell: "Terminal", command: "curl -fsSL https://antigravity.google/cli/install.sh | bash" }]
            },
            "https://antigravity.google/docs/cli/acp/",
        ),
        Agent::OpenCode => (
            if cfg!(target_os = "macos") {
                &[CURL_OPENCODE, Step { shell: "Homebrew", command: "brew install anomalyco/tap/opencode-v2" }, NPM_OPENCODE]
            } else if cfg!(windows) {
                &[NPM_OPENCODE]
            } else {
                &[CURL_OPENCODE, NPM_OPENCODE]
            },
            "https://opencode.ai/docs/",
        ),
        // Configured by the user, not installed by Kiln.
        Agent::Acp(_) => (&[], "https://agentclientprotocol.com/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_has_a_way_to_install() {
        for agent in Agent::ALL {
            let (steps, guide) = install(agent);
            assert!(!steps.is_empty());
            assert!(guide.starts_with("https://"));
        }
    }

    #[test]
    fn indexes_follow_the_provider_order() {
        for (i, agent) in Agent::ALL.into_iter().enumerate() {
            assert_eq!(index(agent), i);
        }
    }
}
