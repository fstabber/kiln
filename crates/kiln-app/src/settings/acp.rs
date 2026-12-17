//! The Local ACP agents section of the Providers page: commands the user
//! entered that speak the Agent Client Protocol, and what each one supports.

use super::{hint, row_tile, setting_row, settings_button};
use crate::{
    assets::{icon, Icon},
    text_input::{InputEvent, TextInput},
    theme::MONO,
    tooltip::tip,
    workspace::{agent_icon, Workspace},
};
use gpui::{div, prelude::*, px, Context, Div, Entity, Focusable, FontWeight, SharedString, Task, Window};
use kiln_agent::acp_agent::Report;
use kiln_core::acp::{AcpAgent, AcpId};
use kiln_core::Agent;
use std::collections::HashMap;

pub(crate) struct AcpState {
    /// Each agent's last check; `None` while one runs.
    checks: HashMap<AcpId, Option<Result<Report, String>>>,
    checking: HashMap<AcpId, Task<()>>,
    /// The agent being added or edited, when the form is open.
    form: Option<Form>,
    name: Entity<TextInput>,
    program: Entity<TextInput>,
    /// One argument per line.
    args: Entity<TextInput>,
}

struct Form {
    /// `None` while adding a new agent.
    editing: Option<AcpId>,
    problem: Option<&'static str>,
}

impl AcpState {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| TextInput::new("Such as Dev Agent", window, cx).with_tab_stop());
        let program = cx.new(|cx| TextInput::new("Path or command name, such as dsh", window, cx).with_tab_stop());
        let args = cx.new(|cx| TextInput::new("One per line, such as acp", window, cx).with_tab_stop());
        for input in [&name, &program] {
            cx.subscribe(input, |this: &mut Workspace, _, ev, cx| {
                if let InputEvent::Submit = ev {
                    this.save_acp_form(cx);
                }
            })
            .detach();
        }
        cx.subscribe(&args, |_: &mut Workspace, input, ev, cx| {
            // Enter starts the next argument.
            if let InputEvent::Submit = ev {
                input.update(cx, |input, cx| {
                    let at = input.caret().unwrap_or(input.text().len());
                    input.replace_range(at..at, "\n", cx);
                });
            }
        })
        .detach();
        Self { checks: HashMap::new(), checking: HashMap::new(), form: None, name, program, args }
    }
}

impl AcpState {
    /// The form's inputs, for theming.
    pub(crate) fn inputs(&self) -> [&Entity<TextInput>; 3] {
        [&self.name, &self.program, &self.args]
    }
}

/// Literal arguments from the form, one per line. Blank lines are dropped;
/// spaces inside a line stay part of its argument.
fn parse_args(text: &str) -> Vec<String> {
    text.lines().filter(|line| !line.trim().is_empty()).map(str::to_owned).collect()
}

impl Workspace {
    /// Ask every configured agent what it supports, unless a check runs.
    pub(crate) fn check_acp_agents(&mut self, cx: &mut Context<Self>) {
        for agent in self.store.settings.acp_agents.clone() {
            self.check_acp_agent(agent, cx);
        }
    }

    fn check_acp_agent(&mut self, agent: AcpAgent, cx: &mut Context<Self>) {
        let id = agent.id;
        if self.acp.checking.contains_key(&id) || cfg!(feature = "preview") {
            return;
        }
        self.acp.checks.insert(id, None);
        let task = cx.spawn(async move |this, cx| {
            let report = blocking::unblock(move || kiln_agent::acp_agent::check(&agent)).await;
            let _ = this.update(cx, |this, cx| {
                this.acp.checking.remove(&id);
                this.acp.checks.insert(id, Some(report));
                cx.notify();
            });
        });
        self.acp.checking.insert(id, task);
        cx.notify();
    }

    /// Two sample agents: one on and checked, one off whose check failed.
    #[cfg(feature = "preview")]
    pub(crate) fn preview_acp_agents(&mut self) {
        let dev = AcpAgent {
            id: AcpId(1), name: "Dev Agent".into(), program: "dsh".into(), args: vec!["--profile".into(), "acp".into()], enabled: true,
        };
        let local = AcpAgent {
            id: AcpId(2), name: "Local model".into(), program: "/opt/agents/local-acp".into(), args: vec!["serve".into()], enabled: false,
        };
        self.acp.checks.insert(dev.id, Some(Ok(Report {
            info: Some("Dev Agent 0.9.2".into()), sessions: true, images: true, documents: false, sign_in: vec!["Browser sign-in".into()],
        })));
        self.acp.checks.insert(local.id, Some(Err("The executable was not found.".into())));
        self.store.settings.acp_agents = vec![dev, local];
        kiln_core::acp::configure(&self.store.settings.acp_agents);
    }

    /// Settings changed what is configured: tell the rest of Kiln.
    pub(crate) fn acp_agents_changed(&mut self, cx: &mut Context<Self>) {
        kiln_core::acp::configure(&self.store.settings.acp_agents);
        self.save();
        cx.notify();
    }

    fn open_acp_form(&mut self, editing: Option<AcpId>, window: &mut Window, cx: &mut Context<Self>) {
        let agent = editing.and_then(|id| self.store.settings.acp_agents.iter().find(|agent| agent.id == id));
        let (name, program, args) = agent.map_or_else(Default::default, |agent| {
            (agent.name.clone(), agent.program.clone(), agent.args.join("\n"))
        });
        self.acp.name.update(cx, |input, cx| input.set_text(&name, cx));
        self.acp.program.update(cx, |input, cx| input.set_text(&program, cx));
        self.acp.args.update(cx, |input, cx| input.set_text(&args, cx));
        self.acp.form = Some(Form { editing, problem: None });
        let first = if editing.is_some() { &self.acp.program } else { &self.acp.name };
        window.focus(&first.focus_handle(cx), cx);
        cx.notify();
    }

    fn close_acp_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.acp.form = None;
        self.focus_settings(window, cx);
        cx.notify();
    }

    fn save_acp_form(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &mut self.acp.form else { return };
        let agents = &self.store.settings.acp_agents;
        let editing = form.editing.and_then(|id| agents.iter().find(|agent| agent.id == id));
        let agent = AcpAgent {
            id: editing.map_or_else(|| kiln_core::acp::next_id(agents), |agent| agent.id),
            name: self.acp.name.read(cx).text().trim().to_owned(),
            program: self.acp.program.read(cx).text().trim().to_owned(),
            args: parse_args(self.acp.args.read(cx).text()),
            // A new agent stays off until the user turns it on.
            enabled: editing.is_some_and(|agent| agent.enabled),
        };
        if let Some(problem) = agent.problem() {
            form.problem = Some(problem);
            cx.notify();
            return;
        }
        self.acp.form = None;
        let agents = &mut self.store.settings.acp_agents;
        match agents.iter_mut().find(|known| known.id == agent.id) {
            Some(known) => *known = agent.clone(),
            None => agents.push(agent.clone()),
        }
        self.acp_agents_changed(cx);
        self.acp.checking.remove(&agent.id);
        self.check_acp_agent(agent, cx);
    }

    fn set_acp_enabled(&mut self, id: AcpId, enabled: bool, cx: &mut Context<Self>) {
        let Some(agent) = self.store.settings.acp_agents.iter_mut().find(|agent| agent.id == id) else { return };
        agent.enabled = enabled;
        self.acp_agents_changed(cx);
    }

    fn remove_acp_agent(&mut self, id: AcpId, cx: &mut Context<Self>) {
        self.store.settings.acp_agents.retain(|agent| agent.id != id);
        self.acp.checks.remove(&id);
        self.acp.checking.remove(&id);
        if self.acp.form.as_ref().is_some_and(|form| form.editing == Some(id)) {
            self.acp.form = None;
        }
        self.acp_agents_changed(cx);
    }

    /// The Local ACP agents section: each agent, the form, and a way to add one.
    pub(super) fn acp_settings(&self, cx: &mut Context<Self>) -> Vec<Div> {
        let theme = self.theme;
        let mut rows: Vec<Div> = self
            .store
            .settings
            .acp_agents
            .iter()
            .map(|agent| {
                if self.acp.form.as_ref().is_some_and(|form| form.editing == Some(agent.id)) {
                    self.acp_form(cx)
                } else {
                    self.acp_row(agent, cx)
                }
            })
            .collect();
        if self.acp.form.as_ref().is_some_and(|form| form.editing.is_none()) {
            rows.push(self.acp_form(cx));
        }
        let adding = self.acp.form.is_some();
        rows.push(setting_row(
            None,
            "Add a local ACP agent",
            Some(hint(
                theme,
                "Any command that speaks the Agent Client Protocol over stdio. Kiln runs it as entered, with your \
                 access, and does not sandbox it: Kiln only answers the permission requests the agent sends.",
            )),
            settings_button("add-acp-agent", theme, false)
                .gap_1p5()
                .when(adding, |d| d.opacity(0.5))
                .child(icon(Icon::Plus, 13.))
                .child("Add agent")
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !adding {
                        this.open_acp_form(None, window, cx);
                    }
                })),
        ));
        rows
    }

    fn acp_row(&self, agent: &AcpAgent, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let id = agent.id;
        let check = self.acp.checks.get(&id);
        let (status, color) = match check {
            None => ("Not checked yet.".to_owned(), theme.muted),
            Some(None) => ("Checking…".to_owned(), theme.muted),
            Some(Some(Err(error))) => (error.clone(), theme.warn),
            Some(Some(Ok(report))) => (supports(report), theme.muted),
        };
        let about = div()
            .flex()
            .flex_col()
            .gap_0p5()
            .text_xs()
            .child(div().font_family(MONO).text_color(theme.muted).truncate().child(agent.command_line()))
            .child(div().text_color(color).child(status))
            .when_some(check.and_then(|check| check.as_ref()?.as_ref().ok()).filter(|report| !report.sign_in.is_empty()), |d, report| {
                d.child(div().text_color(theme.muted).child(format!(
                    "Sign in outside Kiln if it asks ({}). Kiln never handles its credentials.",
                    report.sign_in.join(", ")
                )))
            })
            .into_any_element();
        let lead = row_tile(theme).child(agent_icon(Agent::Acp(id), 15., theme.text));
        let enabled = agent.enabled;
        let controls = div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(
                settings_button(SharedString::from(format!("acp-enabled-{}", id.0)), theme, enabled)
                    .text_xs()
                    .h(px(26.))
                    .tooltip(tip(if enabled { "Threads can use this agent" } else { "Turn on to use this agent in threads" }, theme))
                    .child(if enabled { "On" } else { "Off" })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_acp_enabled(id, !enabled, cx))),
            )
            .child(
                settings_button(SharedString::from(format!("acp-check-{}", id.0)), theme, false)
                    .h(px(26.))
                    .tooltip(tip("Check again", theme))
                    .child(icon(Icon::RefreshCw, 12.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(agent) = this.store.settings.acp_agents.iter().find(|agent| agent.id == id).cloned() {
                            this.check_acp_agent(agent, cx);
                        }
                    })),
            )
            .child(
                settings_button(SharedString::from(format!("acp-edit-{}", id.0)), theme, false)
                    .h(px(26.))
                    .tooltip(tip("Edit", theme))
                    .child(icon(Icon::Pencil, 12.))
                    .on_click(cx.listener(move |this, _, window, cx| this.open_acp_form(Some(id), window, cx))),
            )
            .child(
                settings_button(SharedString::from(format!("acp-remove-{}", id.0)), theme, false)
                    .h(px(26.))
                    .tooltip(tip("Remove", theme))
                    .child(icon(Icon::Trash2, 12.))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_acp_agent(id, cx))),
            );
        setting_row(Some(lead), agent.name.clone(), Some(about), controls)
    }

    fn acp_form(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let Some(form) = &self.acp.form else { return div() };
        let field = |label: &'static str, input: &Entity<TextInput>, id: &'static str, tall: bool| {
            let focus = input.focus_handle(cx);
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(theme.muted).child(label))
                .child(
                    div()
                        .id(id)
                        .on_click(move |_, window, cx| window.focus(&focus, cx))
                        .when(tall, |d| d.min_h(px(56.)))
                        .px_2p5()
                        .py_1p5()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.window)
                        .text_sm()
                        .when(id != "acp-name", |d| d.font_family(MONO))
                        .child(input.clone()),
                )
        };
        div()
            .flex()
            .flex_col()
            .gap_2p5()
            .px_3p5()
            .py_3()
            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(if form.editing.is_some() {
                "Edit local ACP agent"
            } else {
                "New local ACP agent"
            }))
            .child(field("Display name", &self.acp.name, "acp-name", false))
            .child(field("Executable", &self.acp.program, "acp-program", false))
            .child(field("Arguments", &self.acp.args, "acp-args", true))
            .child(hint(
                theme,
                "Arguments are passed exactly as written, one per line, without a shell: no quotes, variables or ~ expansion.",
            ))
            .when_some(form.problem, |d, problem| d.child(div().text_xs().text_color(theme.warn).child(problem)))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        settings_button("acp-cancel", theme, false)
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| this.close_acp_form(window, cx))),
                    )
                    .child(
                        settings_button("acp-save", theme, true)
                            .child(if form.editing.is_some() { "Save" } else { "Add" })
                            .on_click(cx.listener(|this, _, _, cx| this.save_acp_form(cx))),
                    ),
            )
    }
}

/// What a check found, in a line.
fn supports(report: &Report) -> String {
    let mut parts = vec![report.info.clone().unwrap_or_else(|| "ACP agent".into())];
    parts.push(if report.sessions { "continues sessions" } else { "new session each turn" }.into());
    match (report.images, report.documents) {
        (true, true) => parts.push("images and documents".into()),
        (true, false) => parts.push("images".into()),
        (false, true) => parts.push("documents".into()),
        (false, false) => parts.push("text only".into()),
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_lines_taken_literally() {
        assert_eq!(parse_args("--profile\n\n  \nmy profile\n$HOME"), ["--profile", "my profile", "$HOME"]);
        assert!(parse_args("").is_empty());
    }

    #[test]
    fn a_report_says_what_the_agent_supports() {
        let report = Report { info: Some("Dev 1.0".into()), sessions: true, images: true, documents: false, sign_in: vec![] };
        assert_eq!(supports(&report), "Dev 1.0 · continues sessions · images");
        assert_eq!(supports(&Report::default()), "ACP agent · new session each turn · text only");
    }
}
