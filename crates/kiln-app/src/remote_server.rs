//! A native view of work owned by a paired Kiln Server.

mod approvals;
mod changes;
mod client;
mod live;
#[cfg(feature = "preview")]
pub(crate) mod preview;
mod secrets;

use crate::text_input::{Colors, InputEvent, TextInput};
use crate::theme::Theme;
use client::{device_file, Client, Error, SavedDevice};
use gpui::{
    div, list, prelude::*, px, App, Context, Div, Entity, Global, ListAlignment, ListState,
    PathPromptOptions, Render, SharedString, Stateful, Subscription, Task, TitlebarOptions, Window,
    WindowHandle, WindowOptions,
};
use kiln_core::remote::{
    AddProject, Change, NewThread, ProjectSummary, Scope, SendMessage, SendResponse, ThreadDetail,
    ThreadSummary,
};
use kiln_core::{Agent, Role, Status};
use live::Live;
use std::path::PathBuf;
use std::time::Duration;

struct ServerWindow(WindowHandle<RemoteServer>);
impl Global for ServerWindow {}

pub(crate) fn open(theme: Theme, cx: &mut App) {
    let existing = cx.try_global::<ServerWindow>().map(|entry| entry.0);
    if existing.is_some_and(|window| {
        window
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    }) {
        return;
    }
    let options = WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Kiln Server".into()),
            ..Default::default()
        }),
        window_min_size: Some(gpui::size(px(660.), px(460.))),
        app_id: Some("kiln".into()),
        ..Default::default()
    };
    match cx.open_window(options, |window, cx| {
        cx.new(|cx| RemoteServer::new(theme, window, cx))
    }) {
        Ok(window) => cx.set_global(ServerWindow(window)),
        Err(error) => log::error!("Could not open the server window: {error}"),
    }
}

struct RemoteServer {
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
    selected: Option<u64>,
    live: Option<Live>,
    follow: Option<Task<()>>,
    connected: bool,
    busy: bool,
    connection_notice: Option<String>,
    action_notice: Option<String>,
    pending: Option<SendMessage>,
    transcript: ListState,
    _input_subscriptions: [Subscription; 5],
}

impl RemoteServer {
    fn new(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = SavedDevice::load(&device_file());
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
        let mut view = Self {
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
            live: None,
            follow: None,
            connected: false,
            busy: false,
            connection_notice,
            action_notice: None,
            pending: None,
            transcript: ListState::new(0, ListAlignment::Bottom, px(300.)),
            _input_subscriptions: subscriptions,
        };
        view.follow(cx);
        view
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

    fn select(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.selected != Some(id) && !self.busy && self.pending.is_none() {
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
            self.composer.update(cx, |input, cx| input.clear(cx));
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
                            this.live = Some(live);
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
                            for event in &batch.events {
                                match &event.change {
                                    Change::MessageChanged { thread, index, .. }
                                        if Some(*thread) == selected
                                            && *index < this.transcript.item_count() =>
                                    {
                                        this.transcript.remeasure_items(*index..*index + 1);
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
                            let old = this.transcript.item_count();
                            let new = transcript_len(live.detail.as_ref());
                            let keep = old.min(new).saturating_sub(1);
                            this.transcript.splice(keep..old, new - keep);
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
        self.connection_notice = Some(if error.status() == Some(ureq::http::StatusCode::UNAUTHORIZED) {
            format!("{error} Choose Forget device, then pair with the new code.")
        } else {
            error.to_string()
        });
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

    fn turn_action(&mut self, id: u64, action: &'static str, cx: &mut Context<Self>) {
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

fn button(
    theme: Theme,
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1p5()
        .rounded_md()
        .border_1()
        .border_color(theme.border)
        .text_sm()
        .text_color(if enabled { theme.text } else { theme.muted })
        .when(enabled, |button| {
            button.cursor_pointer().hover(|state| state.bg(theme.hover))
        })
        .child(label.into())
}

fn input(theme: Theme, field: Entity<TextInput>) -> Div {
    div()
        .border_1()
        .border_color(theme.border)
        .bg(theme.card)
        .rounded_md()
        .p_2()
        .child(field)
}

impl Render for RemoteServer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let title = self.saved.as_ref().map_or_else(
            || "Connect to Kiln Server".into(),
            |saved| saved.server_name.clone(),
        );
        let base = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.window)
            .text_color(theme.text)
            .font_family(theme.font)
            .child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(title),
                            )
                            .children(self.saved.as_ref().map(|saved| {
                                div()
                                    .text_xs()
                                    .text_color(theme.muted)
                                    .truncate()
                                    .child(saved.url.clone())
                            })),
                    )
                    .children(self.saved.as_ref().map(|_| {
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(if self.connected {
                                        theme.ok
                                    } else {
                                        theme.muted
                                    })
                                    .child(if self.connected {
                                        "Connected"
                                    } else {
                                        "Disconnected"
                                    }),
                            )
                            .child(
                                button(theme, "forget", "Forget device", !self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| this.forget(cx))),
                            )
                    })),
            )
            .children(self.connection_notice.as_ref().map(|message| {
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(theme.muted)
                    .child(message.clone())
            }))
            .children(self.action_notice.as_ref().map(|message| {
                div()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .text_color(theme.warn)
                    .child(message.clone())
            }));
        if let Some(saved) = &self.saved {
            return base
                .children(saved.approval_code.as_ref().map(|code| {
                    div().px_4().py_2().text_sm().child(format!(
                        "Approve this device on the server with code {code}."
                    ))
                }))
                .child(self.server_view(cx));
        }
        base.child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .max_w(px(520.))
                .gap_3()
                .p_4()
                .child(div().text_sm().child("Server address"))
                .child(input(theme, self.url.clone()))
                .child(div().text_sm().child("One-time pairing code"))
                .child(input(theme, self.code.clone()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            button(theme, "certificate", "Choose certificate…", true)
                                .on_click(cx.listener(|this, _, _, cx| this.choose_cert(cx))),
                        )
                        .child(
                            div().text_xs().text_color(theme.muted).truncate().child(
                                self.certificate
                                    .as_ref()
                                    .and_then(|path| path.file_name())
                                    .map_or_else(
                                        || "Optional for publicly trusted certificates".into(),
                                        |name| name.to_string_lossy().into_owned(),
                                    ),
                            ),
                        ),
                )
                .child(
                    div().flex().child(
                        button(theme, "pair", "Pair device", !self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.pair(cx))),
                    ),
                ),
        )
    }
}

impl RemoteServer {
    fn server_view(&self, cx: &mut Context<Self>) -> Div {
        let theme = self.theme;
        let Some(live) = &self.live else {
            return div().p_4().text_sm().text_color(theme.muted).child(
                button(theme, "retry", "Reconnect", !self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.follow(cx))),
            );
        };
        let mut projects = div()
            .id("server-projects")
            .w(px(215.))
            .flex_shrink_0()
            .h_full()
            .overflow_y_scroll()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.border)
            .p_2();
        if self.can(Scope::ProjectsWrite) {
            projects = projects.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .mb_2()
                    .child(input(theme, self.project_path.clone()))
                    .child(
                        button(
                            theme,
                            "add-server-project",
                            "Add server folder",
                            self.connected && !self.busy,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.add_project(cx))),
                    ),
            );
        }
        for project in &live.snapshot.projects {
            let dir = project.dir.clone();
            projects = projects.child(
                div()
                    .id(SharedString::from(format!("server-project-{dir}")))
                    .px_2()
                    .py_2()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .truncate()
                    .child(project.name.clone())
                    .when(self.can(Scope::ThreadsWrite), |row| {
                        row.cursor_pointer()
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
            if self.new_thread_project.as_ref() == Some(&project.dir) || project.threads.is_empty()
            {
                let can_create = self.connected && !self.busy && self.pending.is_none();
                if let Some(request) = self
                    .pending_thread
                    .as_ref()
                    .filter(|request| request.project == project.dir)
                {
                    let dir = request.project.clone();
                    let agent = request.agent;
                    projects = projects
                        .child(
                            button(theme, "retry-new-thread", "Retry new thread", can_create)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.new_thread(dir.clone(), agent, cx)
                                })),
                        )
                        .child(
                            button(theme, "discard-new-thread", "Discard retry", !self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if !this.busy {
                                        this.pending_thread = None;
                                        cx.notify();
                                    }
                                })),
                        );
                } else if self.can(Scope::ThreadsWrite) && self.pending_thread.is_none() {
                    projects = projects.child(div().flex().flex_col().gap_1().children(
                        live.snapshot.agents.iter().map(|&agent| {
                            let dir = project.dir.clone();
                            button(
                                theme,
                                SharedString::from(format!("new-{}-{}", dir, agent.name())),
                                format!("New {} thread", agent.name()),
                                can_create,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| this.new_thread(dir.clone(), agent, cx),
                            ))
                        }),
                    ));
                }
            }
            for thread in project
                .threads
                .iter()
                .filter(|thread| thread.side_of.is_none())
            {
                let id = thread.id;
                projects = projects.child(
                    div()
                        .id(("server-thread", id))
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .text_sm()
                        .truncate()
                        .when(self.selected == Some(id), |row| row.bg(theme.selected))
                        .cursor_pointer()
                        .hover(|row| row.bg(theme.hover))
                        .child(thread.title.clone())
                        .on_click(cx.listener(move |this, _, _, cx| this.select(id, cx))),
                );
            }
        }
        if live.snapshot.projects.is_empty() {
            projects = projects.child(
                div()
                    .p_2()
                    .text_sm()
                    .text_color(theme.muted)
                    .child("No projects on this server."),
            );
        }
        let content = live.detail.as_ref().map_or_else(
            || {
                div().p_4().text_sm().text_color(theme.muted).child(
                    if self.selected.is_some() && !self.connected {
                        "Loading thread…"
                    } else {
                        "Select a thread."
                    },
                )
            },
            |detail| self.conversation(detail, cx),
        );
        div().flex().flex_1().min_h_0().child(projects).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .child(content),
        )
    }

    fn conversation(
        &self,
        detail: &kiln_core::remote::ThreadDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = self.theme;
        let id = detail.thread.id;
        let can_write = self.can(Scope::ThreadsWrite);
        let writable = can_write && self.connected && !self.busy;
        let action = if detail.thread.live {
            Some(("stop", "Stop"))
        } else if detail.thread.resumable {
            Some(("resume", "Resume"))
        } else {
            None
        };
        let entity = cx.entity();
        let messages = list(self.transcript.clone(), move |index, _, cx| {
            let this = entity.read(cx);
            let detail = this.live.as_ref().and_then(|live| live.detail.as_ref());
            transcript_row(theme, detail, index).into_any_element()
        })
        .flex_1()
        .min_h_0();
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .child(div().truncate().child(detail.thread.title.clone()))
                            .child(div().text_xs().text_color(theme.muted).truncate().child(
                                format!(
                                    "{} · {}",
                                    detail.thread.project,
                                    status(detail.thread.status)
                                ),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                button(
                                    theme,
                                    "checkout-changes",
                                    if self.checkout_changes.is_some() {
                                        "Conversation"
                                    } else {
                                        "Changes"
                                    },
                                    self.connected || self.checkout_changes.is_some(),
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| this.toggle_checkout_changes(id, cx),
                                )),
                            )
                            .children(action.filter(|_| can_write).map(|(action, label)| {
                                button(theme, action, label, writable).on_click(cx.listener(
                                    move |this, _, _, cx| this.turn_action(id, action, cx),
                                ))
                            })),
                    ),
            )
            .when(self.checkout_changes.is_some(), |pane| {
                pane.child(self.checkout_review(detail, cx))
            })
            .when(self.checkout_changes.is_none(), |pane| pane.child(messages))
            .child(self.request_cards(detail, cx))
            .child(self.secret_cards(detail, cx))
            .child(self.background_output(detail))
            .when(can_write, |area| {
                area.child(
                    div()
                        .p_3()
                        .flex()
                        .items_end()
                        .gap_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(input(theme, self.composer.clone()).flex_1().min_w_0())
                        .children(self.pending.as_ref().filter(|_| !self.busy).map(|_| {
                            button(theme, "discard-retry", "Discard retry", true).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.pending = None;
                                    this.action_notice = None;
                                    cx.notify();
                                }),
                            )
                        }))
                        .child(
                            button(
                                theme,
                                "send",
                                if self.pending.is_some() {
                                    "Retry send"
                                } else {
                                    "Send"
                                },
                                writable,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                        ),
                )
            })
    }
}

fn transcript_len(detail: Option<&ThreadDetail>) -> usize {
    detail.map_or(0, |detail| {
        detail.messages.len() + usize::from(!detail.live_text.is_empty())
    })
}

fn transcript_row(theme: Theme, detail: Option<&ThreadDetail>, index: usize) -> Div {
    let Some(detail) = detail else { return div() };
    let row = div().px_4().py_2().flex().flex_col().gap_1().text_sm();
    let Some(message) = detail.messages.get(index) else {
        return row.child(kiln_core::title::take_title(&detail.live_text).0);
    };
    let label = message.tool.as_deref().unwrap_or(match message.role {
        Role::User => "You",
        Role::Agent => "Agent",
        Role::Notice | Role::Compaction => "Kiln",
    });
    row.child(
        div()
            .text_xs()
            .text_color(theme.muted)
            .child(label.to_owned()),
    )
    .child(div().whitespace_normal().child(message.body.clone()))
    .children(message.attachments.iter().map(|file| {
        div()
            .text_xs()
            .text_color(theme.muted)
            .child(file.name.clone())
    }))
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
