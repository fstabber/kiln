//! A native view of work owned by a paired Kiln Server.

mod approvals;
mod changes;
mod client;
mod live;
#[cfg(feature = "preview")]
pub(crate) mod preview;
mod secrets;

use crate::assets::{self, Icon};
use crate::text_input::{Colors, InputEvent, TextInput};
use crate::theme::Theme;
use crate::transcript::markdown;
use crate::transcript::selection::{Document, Selection};
use client::{device_file, Client, Error, SavedDevice};
use gpui::{
    div, list, prelude::*, px, Context, Div, Entity, Focusable, ListAlignment, ListState,
    PathPromptOptions, SharedString, Stateful, Subscription, Task, Window,
};
use kiln_core::remote::{
    AddProject, Change, NewThread, ProjectSummary, Scope, SendMessage, SendResponse, ThreadDetail,
    ThreadSummary,
};
use kiln_core::{Agent, Role, Status};
use live::Live;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

pub(crate) struct ThreadCreated(pub u64);

impl gpui::EventEmitter<ThreadCreated> for RemoteServer {}

#[derive(Clone)]
pub(crate) struct SidebarThread {
    pub id: u64,
    pub project: String,
    pub title: String,
    pub agent: Agent,
    pub status: Status,
    pub awaiting_input: bool,
    pub updated_at: u64,
    pub settled: bool,
}

pub(crate) struct RemoteServer {
    theme: Theme,
    url: Entity<TextInput>,
    code: Entity<TextInput>,
    composer: Entity<TextInput>,
    project_path: Entity<TextInput>,
    answer_input: Entity<TextInput>,
    secret_value: Entity<TextInput>,
    secret_reference: Entity<TextInput>,
    secret_for: Option<String>,
    questions: Option<approvals::QuestionDraft>,
    checkout_changes: Option<changes::Review>,
    new_thread_project: Option<String>,
    pending_thread: Option<NewThread>,
    certificate: Option<PathBuf>,
    saved: Option<SavedDevice>,
    pub(crate) selected: Option<u64>,
    drafts: HashMap<u64, String>,
    pub(crate) sidebar_revision: u64,
    live: Option<Live>,
    follow: Option<Task<()>>,
    connected: bool,
    busy: bool,
    connection_notice: Option<String>,
    action_notice: Option<String>,
    pending: Option<SendMessage>,
    transcript: ListState,
    /// Shared by every message, so a drag can select across them.
    selection: Rc<Selection>,
    /// Parsed Markdown of settled messages, by index in the open thread.
    parsed: HashMap<usize, Rc<[markdown::Block]>>,
    adding_project: bool,
    /// The server turned this device away, so the view stopped retrying.
    stopped: bool,
    _input_subscriptions: [Subscription; 5],
}

impl RemoteServer {
    pub(crate) fn new(
        theme: Theme,
        isolated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let saved = if isolated {
            Ok(None)
        } else {
            SavedDevice::load(&device_file())
        };
        let connection_notice = saved
            .as_ref()
            .err()
            .map(|error| format!("Could not read the saved device. {error}"));

        let make_input = |placeholder, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut field = TextInput::new(placeholder, window, cx).with_tab_stop();
                field.colors = Colors {
                    text: theme.text.into(),
                    placeholder: theme.muted.into(),
                    caret: theme.accent.into(),
                    selection: theme.accent.opacity(0.3).into(),
                    ..Default::default()
                };
                field
            })
        };
        let url = make_input("https://server.example:7443", window, cx);
        let code = make_input("ABCDE-FGHJK", window, cx);
        let composer = make_input("Message the agent on the server", window, cx);
        let project_path = make_input("/path/on/server", window, cx);
        let answer_input = make_input("Type an answer", window, cx);
        let secret_value = make_input("Secret value", window, cx);
        secret_value.update(cx, |input, _| input.masked = true);
        let secret_reference = make_input("op://Vault/Item/field", window, cx);
        let subscriptions = [
            cx.subscribe(&secret_value, |this, _, event, cx| {
                if matches!(event, InputEvent::Submit) {
                    this.answer_secret(None, cx);
                }
            }),
            cx.subscribe(&answer_input, |this, _, event, cx| match event {
                InputEvent::Changed => this.type_answer(cx),
                InputEvent::Submit => this.advance_questions(cx),
                _ => {}
            }),
            cx.subscribe(&code, |this, _, event, cx| {
                if matches!(event, InputEvent::Submit) {
                    this.pair(cx);
                }
            }),
            cx.subscribe(&composer, |this, _, event, cx| {
                if matches!(event, InputEvent::Submit) {
                    this.send(cx);
                }
            }),
            cx.subscribe(&project_path, |this, _, event, cx| {
                if matches!(event, InputEvent::Submit) {
                    this.add_project(cx);
                }
            }),
        ];
        Self {
            theme,
            url,
            code,
            composer,
            project_path,
            answer_input,
            secret_value,
            secret_reference,
            secret_for: None,
            questions: None,
            checkout_changes: None,
            new_thread_project: None,
            pending_thread: None,
            certificate: None,
            saved: saved.ok().flatten(),
            selected: None,
            drafts: HashMap::new(),
            sidebar_revision: 0,
            live: None,
            follow: None,
            connected: false,
            busy: false,
            connection_notice,
            action_notice: None,
            pending: None,
            transcript: ListState::new(0, ListAlignment::Bottom, px(300.)),
            selection: Rc::new(Selection::new(cx)),
            parsed: HashMap::new(),
            adding_project: false,
            stopped: false,
            _input_subscriptions: subscriptions,
        }
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.saved.as_ref().map(|saved| saved.server_name.as_str())
    }

    pub(crate) fn sidebar_threads(&self) -> impl Iterator<Item = SidebarThread> + '_ {
        self.live
            .iter()
            .flat_map(|live| &live.snapshot.projects)
            .flat_map(|project| {
                project
                    .threads
                    .iter()
                    .filter(|thread| thread.side_of.is_none())
                    .map(|thread| SidebarThread {
                        id: thread.id,
                        project: project.name.clone(),
                        title: thread.title.clone(),
                        agent: thread.agent,
                        status: thread.status,
                        awaiting_input: thread.approvals > 0 || thread.secrets > 0,
                        updated_at: thread.updated_at,
                        settled: thread.settled,
                    })
            })
    }

    pub(crate) fn connect_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.saved.is_some() && self.follow.is_none() && self.connection_notice.is_none() {
            self.follow(cx);
        }
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.live.as_ref().is_some_and(|live| live.detail.is_some())
            && self.can(Scope::ThreadsWrite)
        {
            window.focus(&self.composer.focus_handle(cx), cx);
        }
    }

    pub(crate) fn set_theme(&mut self, theme: Theme, cx: &mut Context<Self>) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        for input in [
            &self.url,
            &self.code,
            &self.composer,
            &self.project_path,
            &self.answer_input,
            &self.secret_value,
            &self.secret_reference,
        ] {
            input.update(cx, |input, _| {
                input.colors.text = theme.text.into();
                input.colors.placeholder = theme.muted.into();
                input.colors.caret = theme.accent.into();
                input.colors.selection = theme.accent.opacity(0.3).into();
            });
        }
    }

    fn choose_cert(&mut self, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose server certificate".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picker.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.certificate = paths.into_iter().next();
                cx.notify();
            });
        })
        .detach();
    }

    fn pair(&mut self, cx: &mut Context<Self>) {
        let url = self.url.read(cx).text().trim().to_owned();
        let code = self.code.read(cx).text().trim().to_owned();
        if self.busy || code.is_empty() {
            return;
        }
        let certificate = self.certificate.clone();
        self.busy = true;
        self.connection_notice = Some("Pairing…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                blocking::unblock(move || Client::pair(&url, code, certificate.as_deref())).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(saved) => {
                        this.code.update(cx, |code, cx| code.clear(cx));
                        this.action_notice = saved.save(&device_file()).err().map(|error| {
                            format!(
                                "Connected for this session. Could not save the pairing. {error}"
                            )
                        });
                        this.saved = Some(saved);
                        this.follow(cx);
                    }
                    Err(error) => this.connection_notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn forget(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let removed = std::fs::remove_file(device_file()).or_else(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            }
        });
        if let Err(error) = removed {
            self.action_notice = Some(format!("Could not remove the saved pairing. {error}"));
            cx.notify();
            return;
        }
        self.follow = None;
        self.connected = false;
        self.live = None;
        self.selected = None;
        self.drafts.clear();
        self.sidebar_revision += 1;
        self.saved = None;
        self.clear_questions(cx);
        self.secret_for = None;
        self.secret_value.update(cx, |input, cx| input.clear(cx));
        self.secret_reference
            .update(cx, |input, cx| input.clear(cx));
        self.checkout_changes = None;
        self.pending = None;
        self.pending_thread = None;
        self.new_thread_project = None;
        self.project_path.update(cx, |input, cx| input.clear(cx));
        self.composer.update(cx, |input, cx| input.clear(cx));
        self.connection_notice = None;
        self.action_notice = None;
        cx.notify();
    }

    pub(crate) fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.selected != Some(id) && !self.busy && self.pending.is_none() {
            if let Some(old) = self.selected {
                let draft = self.composer.read(cx).text().to_owned();
                if !draft.is_empty() {
                    self.drafts.insert(old, draft);
                }
            }
            self.selected = Some(id);
            self.clear_questions(cx);
            self.secret_for = None;
            self.secret_value.update(cx, |input, cx| input.clear(cx));
            self.secret_reference
                .update(cx, |input, cx| input.clear(cx));
            self.checkout_changes = None;
            if let Some(live) = &mut self.live {
                live.detail = None;
            }
            let draft = self.drafts.remove(&id).unwrap_or_default();
            self.composer
                .update(cx, |input, cx| input.set_text(&draft, cx));
            self.action_notice = None;
            self.follow(cx);
        }
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.follow = None;
        let Some(saved) = &self.saved else { return };
        let client = match Client::from_saved(saved) {
            Ok(client) => client,
            Err(error) => {
                self.connection_notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let selected = self.selected;
        self.connected = false;
        self.stopped = false;
        self.connection_notice = Some("Connecting…".into());
        cx.notify();
        self.follow = Some(cx.spawn(async move |this, cx| loop {
            let reader = client.clone();
            let loaded = blocking::unblock(move || Live::load(&reader, selected)).await;
            let mut cursor = match loaded {
                Ok(live) => {
                    let cursor = (live.snapshot.epoch.clone(), live.snapshot.seq);
                    if this
                        .update(cx, |this, cx| {
                            this.transcript.reset(transcript_len(live.detail.as_ref()));
                            this.parsed.clear();
                            this.live = Some(live);
                            this.sidebar_revision += 1;
                            this.sync_questions(cx);
                            this.sync_secrets(cx);
                            this.connected = true;
                            this.connection_notice = None;
                            if let Some(saved) = this
                                .saved
                                .as_mut()
                                .filter(|saved| saved.approval_code.is_some())
                            {
                                saved.approval_code = None;
                                let _ = saved.save(&device_file());
                            }
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                    cursor
                }
                Err(error) => {
                    if this
                        .update(cx, |this, cx| this.connection_failed(&error, cx))
                        .is_err()
                        || terminal_error(&error)
                    {
                        break;
                    }
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    continue;
                }
            };
            loop {
                let reader = client.clone();
                let (epoch, seq) = cursor.clone();
                match blocking::unblock(move || reader.changes(&epoch, seq)).await {
                    Ok(batch)
                        if batch.seq == cursor.1
                            && batch.epoch == cursor.0
                            && batch.events.is_empty()
                            && !batch.resync => {}
                    Ok(batch) => {
                        let applied = this.update(cx, |this, cx| {
                            let Some(live) = &mut this.live else {
                                return None;
                            };
                            let selected = live.detail.as_ref().map(|detail| detail.thread.id);
                            let mut sidebar_changed = false;
                            for event in &batch.events {
                                sidebar_changed |= matches!(
                                    event.change,
                                    Change::Project { .. }
                                        | Change::Thread { .. }
                                        | Change::ThreadRemoved { .. }
                                );
                                match &event.change {
                                    Change::MessageChanged { thread, index, .. }
                                        if Some(*thread) == selected
                                            && *index < this.transcript.item_count() =>
                                    {
                                        this.transcript.remeasure_items(*index..*index + 1);
                                        this.parsed.remove(index);
                                    }
                                    _ => {}
                                }
                            }
                            if !live.apply(batch) {
                                this.live = None;
                                this.connected = false;
                                this.connection_notice = Some("Refreshing server state…".into());
                                cx.notify();
                                return None;
                            }
                            if sidebar_changed {
                                this.sidebar_revision += 1;
                            }
                            let old = this.transcript.item_count();
                            let new = transcript_len(live.detail.as_ref());
                            let keep = old.min(new).saturating_sub(1);
                            this.transcript.splice(keep..old, new - keep);
                            this.parsed.retain(|index, _| *index < keep);
                            let cursor = (live.snapshot.epoch.clone(), live.snapshot.seq);
                            this.sync_questions(cx);
                            this.sync_secrets(cx);
                            cx.notify();
                            Some(cursor)
                        });
                        match applied {
                            Ok(Some(next)) => cursor = next,
                            Ok(None) => break,
                            Err(_) => return,
                        }
                    }
                    Err(error) => {
                        if this
                            .update(cx, |this, cx| this.connection_failed(&error, cx))
                            .is_err()
                            || terminal_error(&error)
                        {
                            return;
                        }
                        cx.background_executor().timer(Duration::from_secs(2)).await;
                        break;
                    }
                }
            }
        }));
    }

    fn connection_failed(&mut self, error: &Error, cx: &mut Context<Self>) {
        self.connected = false;
        self.stopped = terminal_error(error);
        self.connection_notice = Some(
            if error.status() == Some(ureq::http::StatusCode::UNAUTHORIZED) {
                "This device is no longer paired with the server. Choose Forget device, then pair \
             again with a new code from kiln-server pair."
                    .to_owned()
            } else {
                error.to_string()
            },
        );
        cx.notify();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::ThreadsWrite) {
            return;
        }
        let Some(id) = self
            .live
            .as_ref()
            .and_then(|live| live.detail.as_ref())
            .map(|detail| detail.thread.id)
        else {
            return;
        };
        let request = match &self.pending {
            Some(request) => request.clone(),
            None => {
                let text = self.composer.read(cx).text().to_owned();
                if text.trim().is_empty() {
                    return;
                }
                SendMessage {
                    text,
                    attachments: Vec::new(),
                    request_id: Some(uuid::Uuid::new_v4().to_string()),
                }
            }
        };
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        self.pending = Some(request.clone());
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let message = request.text.clone();
            let is_goal_command = kiln_core::goal::parse_command(&message).is_some();
            let result = blocking::unblock(move || {
                client.post::<SendResponse>(&format!("threads/{id}/messages"), &request)
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(_) => {
                        if this.composer.read(cx).text() == message {
                            this.composer.update(cx, |input, cx| input.clear(cx));
                        }
                        this.pending = None;
                    }
                    Err(error) => {
                        if !error.can_retry() || is_goal_command {
                            this.pending = None;
                        }
                        this.action_notice = Some(if is_goal_command && error.can_retry() {
                            format!("{error} Check the thread before repeating the goal command.")
                        } else {
                            error.to_string()
                        });
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_project(&mut self, cx: &mut Context<Self>) {
        if !self.connected || self.busy || !self.can(Scope::ProjectsWrite) {
            return;
        }
        let dir = self.project_path.read(cx).text().trim().to_owned();
        if dir.is_empty() {
            return;
        }
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                client.post::<ProjectSummary>("projects", &AddProject { dir })
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(project) => {
                        this.project_path.update(cx, |input, cx| input.clear(cx));
                        this.adding_project = false;
                        this.new_thread_project = Some(project.dir);
                        this.follow(cx);
                    }
                    Err(error) => this.action_notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn new_thread(&mut self, project: String, agent: Agent, cx: &mut Context<Self>) {
        if !self.connected || self.busy || self.pending.is_some() || !self.can(Scope::ThreadsWrite)
        {
            return;
        }
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        let request = self.pending_thread.clone().unwrap_or_else(|| NewThread {
            project,
            agent,
            model: None,
            effort: None,
            permission_mode: None,
            checkout: Default::default(),
            request_id: Some(uuid::Uuid::new_v4().to_string()),
        });
        self.new_thread_project = Some(request.project.clone());
        self.pending_thread = Some(request.clone());
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                blocking::unblock(move || client.post::<ThreadSummary>("threads", &request)).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(thread) => {
                        this.pending_thread = None;
                        this.new_thread_project = None;
                        this.select(thread.id, cx);
                        cx.emit(ThreadCreated(thread.id));
                    }
                    Err(error) => {
                        if !error.can_retry() {
                            this.pending_thread = None;
                        }
                        this.action_notice = Some(error.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn can(&self, scope: Scope) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|saved| saved.scopes.contains(&scope))
    }

    pub(crate) fn turn_action(&mut self, id: u64, action: &'static str, cx: &mut Context<Self>) {
        let Some(client) = self
            .saved
            .as_ref()
            .and_then(|saved| Client::from_saved(saved).ok())
        else {
            return;
        };
        if !self.connected || self.busy {
            return;
        }
        self.busy = true;
        self.action_notice = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = blocking::unblock(move || {
                client.post::<()>(&format!("threads/{id}/{action}"), &())
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                this.action_notice = result.err().map(|error| error.to_string());
                cx.notify();
            });
        })
        .detach();
    }
}

fn terminal_error(error: &Error) -> bool {
    use ureq::http::StatusCode;
    if error.status() == Some(StatusCode::UNAUTHORIZED) {
        return true;
    }
    matches!(error, Error::Server(StatusCode::FORBIDDEN, Some(body)) if body.code != "awaiting_approval")
}

/// The widest the transcript, cards and composer grow, as in the main window.
const COLUMN: f32 = 760.;

fn centered(child: impl IntoElement) -> Div {
    div()
        .flex()
        .justify_center()
        .w_full()
        .child(div().flex_1().min_w_0().max_w(px(COLUMN)).child(child))
}

fn action(
    theme: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    primary: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_shrink_0()
        .px_3()
        .py_1()
        .rounded_md()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .when(primary, |button| {
            button.bg(theme.accent).text_color(theme.on_accent)
        })
        .when(!primary, |button| {
            button.bg(theme.selected).text_color(theme.text)
        })
        .when(enabled, |button| {
            button
                .tab_index(0)
                .cursor_pointer()
                .hover(|state| state.opacity(0.85))
                .focus_visible(|state| state.underline())
        })
        .when(!enabled, |button| button.opacity(0.5))
        .child(label.into())
}

/// A secondary action.
fn button(
    theme: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    action(theme, id, label, enabled, false)
}

/// The action a card or form leads with.
fn primary(
    theme: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    action(theme, id, label, enabled, true)
}

fn input(theme: Theme, field: Entity<TextInput>) -> Div {
    div()
        .border_1()
        .border_color(theme.border)
        .bg(theme.window)
        .rounded_lg()
        .px_3()
        .py_1p5()
        .text_sm()
        .child(field)
}

/// A raised card above the composer, edged in `edge` when it waits on the user.
fn card(theme: Theme, edge: gpui::Rgba) -> Div {
    div()
        .w_full()
        .p_3()
        .mb_2()
        .rounded(px(12.))
        .bg(theme.card)
        .border_1()
        .border_color(edge)
        .shadow_sm()
        .text_sm()
        .flex()
        .flex_col()
        .gap_2()
}

fn card_title(color: gpui::Rgba, title: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(color)
        .child(title.into())
}

fn hint(theme: Theme, text: impl Into<SharedString>) -> Div {
    div().text_xs().text_color(theme.muted).child(text.into())
}

fn field_label(text: &'static str) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .child(text)
}

/// A slim line under the header for connection state and failed actions.
fn banner(theme: Theme, icon: Icon, color: gpui::Rgba, text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_6()
        .py_2()
        .border_b_1()
        .border_color(theme.border)
        .text_xs()
        .text_color(color)
        .child(assets::icon(icon, 13.))
        .child(div().min_w_0().child(text.into()))
}

fn status_dot(color: gpui::Rgba) -> Div {
    div().size(px(7.)).flex_shrink_0().rounded_full().bg(color)
}

impl RemoteServer {
    pub(crate) fn status(&self) -> Div {
        let theme = self.theme;
        let (dot, state) = if self.connected {
            (theme.ok, "Connected")
        } else if self.stopped {
            (theme.danger, "Disconnected")
        } else if self.live.is_some() {
            (theme.warn, "Reconnecting")
        } else if self.follow.is_some() {
            (theme.warn, "Connecting")
        } else {
            (theme.muted, "Disconnected")
        };
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .text_xs()
            .text_color(theme.muted)
            .child(status_dot(dot))
            .child(state)
    }

    pub(crate) fn connection_settings(&self, cx: &mut Context<Self>) -> Div {
        let Some(saved) = &self.saved else {
            return self.pair_form(cx);
        };
        let theme = self.theme;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .rounded_lg()
            .border_1()
            .border_color(theme.border)
            .p_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(assets::icon(Icon::Server, 18.))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(saved.server_name.clone()),
                                    )
                                    .child(hint(theme, saved.url.clone()).truncate()),
                            ),
                    )
                    .child(self.status()),
            )
            .child(self.connection_notices())
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .when(self.stopped, |actions| {
                        actions.child(
                            button(theme, "retry", "Reconnect", !self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.follow(cx))),
                        )
                    })
                    .child(
                        button(theme, "forget", "Forget device", !self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.forget(cx))),
                    ),
            )
    }

    fn connection_notices(&self) -> Div {
        let theme = self.theme;
        div()
            .flex()
            .flex_col()
            .children(
                self.saved
                    .as_ref()
                    .and_then(|saved| saved.approval_code.as_ref())
                    .map(|code| {
                        banner(
                            theme,
                            Icon::ShieldCheck,
                            theme.text,
                            format!("Approve this device on the server. Its code is {code}."),
                        )
                    }),
            )
            .children(self.connection_notice.as_ref().map(|message| {
                if self.stopped {
                    banner(theme, Icon::TriangleAlert, theme.warn, message.clone())
                } else {
                    banner(theme, Icon::Info, theme.muted, message.clone())
                }
            }))
            .children(
                self.action_notice
                    .as_ref()
                    .map(|message| banner(theme, Icon::TriangleAlert, theme.warn, message.clone())),
            )
    }

    pub(crate) fn thread_view(&self, controls_inset: f32, cx: &mut Context<Self>) -> Div {
        let detail = self.live.as_ref().and_then(|live| live.detail.as_ref());
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(self.theme.window)
            .child(match detail {
                Some(detail) => self.conversation(detail, controls_inset, cx),
                None => self.loading_thread(controls_inset),
            })
    }

    fn thread_toolbar(&self, controls_inset: f32) -> Div {
        crate::workspace::Workspace::titlebar()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_between()
            .gap_3()
            .h(px(crate::workspace::TOOLBAR))
            .pl_5()
            .pr(px(12. + controls_inset))
            .border_b_1()
            .border_color(self.theme.border)
    }

    fn pair_form(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let certificate = self
            .certificate
            .as_ref()
            .and_then(|path| path.file_name())
            .map_or_else(
                || "Not needed for publicly trusted certificates.".into(),
                |name| name.to_string_lossy().into_owned(),
            );
        div().flex().flex_1().items_center().justify_center().child(
            div()
                .w_full()
                .max_w(px(440.))
                .p_4()
                .rounded_lg()
                .border_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child("Connect to Kiln Server"),
                        )
                        .child(
                            div().text_sm().text_color(theme.muted).child(
                                "Run kiln-server pair on the server to get a one-time code.",
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(field_label("Server address"))
                        .child(input(theme, self.url.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(field_label("Pairing code"))
                        .child(input(theme, self.code.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1p5()
                        .child(field_label("Certificate"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    button(theme, "certificate", "Choose…", true).on_click(
                                        cx.listener(|this, _, _, cx| this.choose_cert(cx)),
                                    ),
                                )
                                .child(hint(theme, certificate).truncate()),
                        ),
                )
                .children(self.connection_notice.as_ref().map(|message| {
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .text_xs()
                        .text_color(theme.warn)
                        .child(assets::icon(Icon::TriangleAlert, 13.))
                        .child(div().min_w_0().child(message.clone()))
                }))
                .child(
                    div().flex().justify_end().child(
                        primary(
                            theme,
                            "pair",
                            if self.busy {
                                "Pairing…"
                            } else {
                                "Pair device"
                            },
                            !self.busy,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.pair(cx))),
                    ),
                ),
        )
    }

    pub(crate) fn project_picker(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let Some(live) = &self.live else {
            return div().px_2().py_1().child(self.status());
        };
        let row = |id: SharedString| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .px_2()
                .py_1p5()
                .rounded_md()
                .text_sm()
        };
        let can_add = self.can(Scope::ProjectsWrite);
        let mut projects = div()
            .w_full()
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .pt_2()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(div().truncate().child(self.name().unwrap_or("").to_owned()))
                    .when(can_add, |header| {
                        header.child(
                            div()
                                .id("toggle-add-project")
                                .p_1()
                                .rounded_md()
                                .cursor_pointer()
                                .hover(|state| state.bg(theme.hover).text_color(theme.text))
                                .child(assets::icon(Icon::FolderPlus, 14.))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.adding_project = !this.adding_project;
                                    if this.adding_project {
                                        window.focus(
                                            &gpui::Focusable::focus_handle(&this.project_path, cx),
                                            cx,
                                        );
                                    }
                                    cx.notify();
                                })),
                        )
                    }),
            );
        if can_add && self.adding_project {
            projects = projects.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .p_2()
                    .mb_1()
                    .rounded_lg()
                    .bg(theme.card)
                    .border_1()
                    .border_color(theme.border)
                    .child(hint(theme, "A folder on the server"))
                    .child(input(theme, self.project_path.clone()))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_1p5()
                            .child(
                                button(theme, "cancel-add-project", "Cancel", true).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.adding_project = false;
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                primary(
                                    theme,
                                    "add-server-project",
                                    "Add",
                                    self.connected && !self.busy,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.add_project(cx))),
                            ),
                    ),
            );
        }
        let can_start = self.can(Scope::ThreadsWrite);
        for project in &live.snapshot.projects {
            let dir = project.dir.clone();
            let open = self.new_thread_project.as_ref() == Some(&project.dir);
            projects = projects.child(
                row(format!("server-project-{dir}").into())
                    .mt_2()
                    .text_color(theme.muted)
                    .child(assets::icon(
                        if open { Icon::FolderOpen } else { Icon::Folder },
                        14.,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.text)
                            .child(project.name.clone()),
                    )
                    .when(can_start, |row| {
                        row.child(assets::icon(Icon::SquarePen, 13.))
                            .cursor_pointer()
                            .hover(|row| row.bg(theme.hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.pending_thread.is_none() {
                                    this.new_thread_project = (this.new_thread_project.as_ref()
                                        != Some(&dir))
                                    .then(|| dir.clone());
                                    cx.notify();
                                }
                            }))
                    }),
            );
            if open || project.threads.is_empty() {
                let can_create = self.connected && !self.busy && self.pending.is_none();
                if let Some(request) = self
                    .pending_thread
                    .as_ref()
                    .filter(|request| request.project == project.dir)
                {
                    let dir = request.project.clone();
                    let agent = request.agent;
                    projects = projects.child(
                        div()
                            .flex()
                            .gap_1p5()
                            .pl_6()
                            .py_1()
                            .child(
                                primary(theme, "retry-new-thread", "Retry new thread", can_create)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.new_thread(dir.clone(), agent, cx)
                                    })),
                            )
                            .child(
                                button(theme, "discard-new-thread", "Discard", !self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if !this.busy {
                                            this.pending_thread = None;
                                            cx.notify();
                                        }
                                    })),
                            ),
                    );
                } else if can_start && self.pending_thread.is_none() {
                    projects = projects.children(live.snapshot.agents.iter().map(|&agent| {
                        let dir = project.dir.clone();
                        row(format!("new-{}-{}", dir, agent.name()).into())
                            .pl_6()
                            .text_color(theme.muted)
                            .when(!can_create, |row| row.opacity(0.5))
                            .when(can_create, |row| {
                                row.cursor_pointer()
                                    .hover(|row| row.bg(theme.hover).text_color(theme.text))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.new_thread(dir.clone(), agent, cx)
                                    }))
                            })
                            .child(crate::workspace::agent_icon(agent, 13., theme.muted))
                            .child(format!("New {} thread", agent.name()))
                    }));
                }
            }
        }
        if live.snapshot.projects.is_empty() {
            projects = projects.child(div().px_2().py_1().child(hint(
                theme,
                if can_add {
                    "No projects yet. Add a folder on the server to start."
                } else {
                    "No projects on this server."
                },
            )));
        }
        projects.children(self.action_notice.as_ref().map(|message| {
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(theme.warn)
                .child(message.clone())
        }))
    }

    fn loading_thread(&self, controls_inset: f32) -> Div {
        let theme = self.theme;
        let known = self
            .live
            .iter()
            .flat_map(|live| &live.snapshot.projects)
            .any(|project| {
                project
                    .threads
                    .iter()
                    .any(|thread| Some(thread.id) == self.selected)
            });
        let label = if self.connected && !known {
            "This thread is no longer available."
        } else {
            "Loading thread…"
        };
        div()
            .flex()
            .flex_1()
            .flex_col()
            .min_h_0()
            .child(
                self.thread_toolbar(controls_inset)
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .child(self.name().unwrap_or("").to_owned()),
                    )
                    .child(self.status().flex_shrink_0()),
            )
            .child(self.connection_notices())
            .child(
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(label),
            )
    }

    fn conversation(
        &self,
        detail: &kiln_core::remote::ThreadDetail,
        controls_inset: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let id = detail.thread.id;
        let can_write = self.can(Scope::ThreadsWrite);
        let writable = can_write && self.connected && !self.busy;
        let turn = if detail.thread.live {
            Some(("stop", "Stop"))
        } else if detail.thread.resumable {
            Some(("resume", "Resume"))
        } else {
            None
        };
        let entity = cx.entity();
        let messages = list(self.transcript.clone(), move |index, window, cx| {
            entity.update(cx, |this, cx| this.transcript_row(index, window, cx))
        })
        .flex_1()
        .min_h_0();
        let reviewing = self.checkout_changes.is_some();
        let project = self
            .live
            .as_ref()
            .and_then(|live| {
                live.snapshot
                    .projects
                    .iter()
                    .find(|project| project.dir == detail.thread.project)
            })
            .map_or(detail.thread.project.as_str(), |project| {
                project.name.as_str()
            });
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                self.thread_toolbar(controls_inset)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_sm()
                                    .truncate()
                                    .child(detail.thread.title.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .text_color(theme.muted)
                                    .child(crate::workspace::agent_icon(
                                        detail.thread.agent,
                                        12.,
                                        theme.muted,
                                    ))
                                    .child(div().truncate().child(format!(
                                        "{} · {} · {}",
                                        project,
                                        self.name().unwrap_or("Kiln Server"),
                                        status(detail.thread.status)
                                    ))),
                            ),
                    )
                    .child(
                        div()
                            .occlude()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                button(
                                    theme,
                                    "checkout-changes",
                                    if reviewing { "Conversation" } else { "Changes" },
                                    self.connected || reviewing,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.toggle_checkout_changes(id, cx),
                                )),
                            )
                            .children(turn.filter(|_| can_write).map(|(turn, label)| {
                                button(theme, turn, label, writable).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.turn_action(id, turn, cx)
                                    }),
                                )
                            })),
                    ),
            )
            .child(self.connection_notices())
            .when(reviewing, |pane| {
                pane.child(self.checkout_review(detail, cx))
            })
            .when(!reviewing, |pane| pane.child(messages))
            .child(
                div().flex_shrink_0().px_6().child(centered(
                    div()
                        .flex()
                        .flex_col()
                        .child(self.request_cards(detail, cx))
                        .child(self.secret_cards(detail, cx))
                        .child(self.background_output(detail)),
                )),
            )
            .when(can_write && !reviewing, |area| {
                area.child(self.composer_card(detail, writable, cx))
            })
    }

    fn composer_card(&self, detail: &ThreadDetail, writable: bool, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let retrying = self.pending.is_some();
        div().flex_shrink_0().px_6().pb_4().pt_1().child(centered(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .px_4()
                .pt_3()
                .pb_2()
                .rounded(px(16.))
                .bg(theme.card)
                .border_1()
                .border_color(theme.border)
                .shadow_md()
                .text_sm()
                .child(self.composer.clone())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .text_color(theme.muted)
                                .child(crate::workspace::agent_icon(
                                    detail.thread.agent,
                                    13.,
                                    theme.muted,
                                ))
                                .child(format!("{} on the server", detail.thread.agent.name())),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .children(self.pending.as_ref().filter(|_| !self.busy).map(|_| {
                                    button(theme, "discard-retry", "Discard retry", true).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.pending = None;
                                            this.action_notice = None;
                                            cx.notify();
                                        }),
                                    )
                                }))
                                .child(if retrying {
                                    primary(theme, "send", "Retry send", writable)
                                        .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
                                } else {
                                    div()
                                        .id("send")
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(28.))
                                        .rounded_full()
                                        .bg(if writable {
                                            theme.accent
                                        } else {
                                            theme.selected
                                        })
                                        .text_color(if writable {
                                            theme.on_accent
                                        } else {
                                            theme.muted
                                        })
                                        .when(writable, |send| {
                                            send.cursor_pointer().hover(|state| state.opacity(0.85))
                                        })
                                        .child(assets::icon(Icon::ArrowUp, 15.))
                                        .on_click(cx.listener(|this, _, _, cx| this.send(cx)))
                                }),
                        ),
                ),
        ))
    }

    fn transcript_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let theme = self.theme;
        let Some(detail) = self.live.as_ref().and_then(|live| live.detail.as_ref()) else {
            return div().into_any_element();
        };
        let mut document = Document::new(self.selection.clone(), index);
        // Paths in remote messages name files on the server, not here.
        let scratch = Path::new("");
        let body = div().min_w_0().text_sm().line_height(gpui::relative(1.55));
        let Some(message) = detail.messages.get(index) else {
            let text = kiln_core::title::take_title(&detail.live_text).0;
            let blocks = markdown::parse_at(&text, None);
            let reply = body.child(markdown::render(
                &blocks,
                theme,
                None,
                scratch,
                &mut document,
                window,
                cx,
            ));
            return document
                .render(
                    centered(reply).px_6().py_2(),
                    theme.accent.opacity(0.3).into(),
                )
                .into_any_element();
        };
        let files = message.attachments.iter().map(|file| {
            div()
                .flex()
                .items_center()
                .gap_1()
                .text_xs()
                .text_color(theme.muted)
                .child(assets::icon(Icon::Paperclip, 12.))
                .child(file.name.clone())
        });
        let (content, padding) = match (&message.tool, message.role) {
            (Some(tool), _) => {
                let first = message.body.lines().next().unwrap_or_default().to_owned();
                (
                    div()
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .min_w_0()
                        .text_xs()
                        .text_color(theme.muted)
                        .child(assets::icon(Icon::Wrench, 12.))
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(document.plain(tool.clone())),
                        )
                        .child(div().min_w_0().truncate().child(first)),
                    (2., 2.),
                )
            }
            (None, Role::User) => (
                div().flex().justify_end().child(
                    body.max_w(px(560.))
                        .px_3p5()
                        .py_2()
                        .rounded(px(18.))
                        .bg(theme.fill)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(markdown::render_user(
                            &message.body,
                            theme,
                            None,
                            scratch,
                            &mut document,
                            window,
                            cx,
                        ))
                        .children(files),
                ),
                (if index == 0 { 8. } else { 24. }, 12.),
            ),
            (None, Role::Agent) => {
                let blocks = self
                    .parsed
                    .entry(index)
                    .or_insert_with(|| markdown::parse_at(&message.body, None).into())
                    .clone();
                (
                    body.child(markdown::render(
                        &blocks,
                        theme,
                        None,
                        scratch,
                        &mut document,
                        window,
                        cx,
                    ))
                    .children(files),
                    (8., 8.),
                )
            }
            (None, Role::Notice | Role::Compaction) => {
                let rule = || div().flex_1().h(px(1.)).bg(theme.border);
                let body = message.body.trim();
                let (summary, details) = body.split_once('\n').unwrap_or((body, ""));
                (
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(theme.muted)
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .items_center()
                                .gap_3()
                                .child(rule())
                                .child(
                                    div()
                                        .min_w_0()
                                        .max_w(px(520.))
                                        .text_center()
                                        .child(document.plain(summary.to_owned())),
                                )
                                .child(rule()),
                        )
                        .when(!details.is_empty(), |notice| {
                            notice.child(
                                div()
                                    .max_w(px(520.))
                                    .text_center()
                                    .text_size(px(11.))
                                    .child(document.plain(details.trim().to_owned())),
                            )
                        }),
                    (10., 10.),
                )
            }
        };
        let row = centered(content).px_6().pt(px(padding.0)).pb(px(padding.1));
        document
            .render(row, theme.accent.opacity(0.3).into())
            .into_any_element()
    }
}

fn transcript_len(detail: Option<&ThreadDetail>) -> usize {
    detail.map_or(0, |detail| {
        detail.messages.len() + usize::from(!detail.live_text.is_empty())
    })
}

fn status(status: Status) -> &'static str {
    match status {
        Status::Idle => "Idle",
        Status::Running => "Working",
        Status::NeedsInput => "Needs input",
        Status::Paused => "Paused",
        Status::Stopped => "Stopped",
    }
}
