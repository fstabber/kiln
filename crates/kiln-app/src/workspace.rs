#[cfg(feature = "preview")]
mod preview;
mod changes;
mod events;
mod goal;
mod side_chat;
mod details;
mod environment;
mod find;
mod home;
pub(crate) use details::app_icon;
mod panel;
use panel::{Panel, Tab};
mod checkout_menu;
mod terminal;
mod command_menu;
mod composer;
mod model_column;
mod model_picker;
mod pickers;
mod history;
mod conversation;
mod project_icon;
mod project_commands;
mod project_menu;
mod questions;
mod queue;
mod quotes;
mod recall;
mod undo;
pub(crate) mod sidebar;
mod window_controls;

use self::sidebar::{now, Row};
use crate::commands::Palette;
use crate::frame;
use crate::persist::{self, Loaded};
use crate::settings::SettingsModal;
use crate::text_input::{self, InputEvent, TextInput};
use self::recall::Recalled;
use crate::theme::{ui_font, Theme, MONO};
use crate::transcript::{self, markdown, Entry};
use crate::{assets, file_reference, media, visualization};
use crate::tooltip::tip;
use gpui::{
    anchored, deferred, div, img, list, point, prelude::*, px, rgb, svg, AnchoredPositionMode,
    Context, Entity, FocusHandle, Focusable, FontWeight, IntoElement, KeyDownEvent, ListAlignment,
    ListState, MouseButton, PathPromptOptions, Pixels, Point, Render, RenderImage,
    SharedString, Subscription, Task, WeakEntity, Window,
};
use kiln_agent::{
    acp_agent, antigravity, claude, codex, opencode, process::Process, project, worktree, AgentEvent, ApprovalId,
    ApprovalRequest, Client,
};
use kiln_core::goal as goals;
use kiln_core::checkout::{self, Checkout, MoveRequest, ProjectRequest, Sharing, DEFAULT_COMMIT_TYPE};
use kiln_core::policy::{self, PermissionMode};
use kiln_core::settings::WindowFrame;
use kiln_core::{
    title, Agent, Attachment, AttachmentContent, Fetch, FollowUp, Message, ModelChoice, Prompt,
    Role, Status, Store, Thread, NEW_THREAD_TITLE,
};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Widest the conversation and composer grow; they stay centered beyond it.
const COLUMN: f32 = 760.;
/// Space above and below the conversation.
const TRANSCRIPT_PADDING: f32 = 12.;
/// Height of the title bar row shared by the sidebar and the thread.
pub(crate) const TOOLBAR: f32 = 52.;
/// How often the sidebar's ages, branches, and icons are brought up to date.
const REFRESH: Duration = Duration::from_secs(30);
const MENU_ROW_HEIGHT: f32 = 28.;
/// How long typing pauses before the composer's draft is written to disk.
const DRAFT_SAVE: Duration = Duration::from_secs(1);
/// How long a window drag pauses before its frame is written to disk.
const WINDOW_SAVE: Duration = Duration::from_millis(500);

type TurnCapture = (
    kiln_agent::changes::turn::Capture,
    String,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
);

/// What a provider process is started to do.
#[derive(Clone, PartialEq)]
enum Run {
    /// Send the prompt.
    Turn,
    /// Compact the context.
    Compact,
    /// Change the thread's goal.
    Goal(goals::Command),
    /// Have the agent name the thread again, outside the conversation.
    Retitle,
}

/// A turn in progress.
pub(crate) struct RunningTurn {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    _browser: Option<crate::browser::Bridge>,
    process: Process,
    started: Instant,
    client: Client,
    /// Requests the agent is waiting on, oldest first.
    approvals: Vec<ApprovalRequest>,
    /// The answers so far to the oldest questions among `approvals`.
    answers: Option<questions::Answers>,
    /// The agent asked to change the working directory; the turn is stopped.
    move_request: Option<ThreadMove>,
    /// The message the agent is writing.
    stream: Stream,
    /// The agent is compacting its context.
    compacting: bool,
    /// The turn only renames the thread, so its end is not worth a notification.
    retitle: bool,
    /// The agent has written a message or called a tool this turn, so a quiet
    /// moment is it running something rather than thinking.
    produced: bool,
    recovery: crate::connection::Recovery,
    checkpoint: usize,
    /// Commands the agent left running in the background.
    background: Vec<kiln_agent::BackgroundTask>,
    /// The agent has finished its reply and only waits for those commands.
    idle: bool,
    /// Index of the queued prompt awaiting the provider's acknowledgement.
    queued_steer: Option<usize>,
}

enum ThreadMove {
    Worktree(MoveRequest),
    Project(ProjectRequest),
    Switch(checkout::SwitchRequest),
}

/// A message arriving in pieces, shown a finished word at a time.
#[derive(Default)]
struct Stream {
    text: String,
    /// How much of `text` is shown; see [`transcript::stream_shown`].
    shown: usize,
    /// The shown text parsed, made when next drawn.
    blocks: Option<Rc<[markdown::Block]>>,
}

impl RunningTurn {
    fn stop(&self) {
        self.client.stop(&self.process);
    }
}

struct FileIndex {
    root: PathBuf,
    loaded_at: Instant,
    files: Option<Vec<file_reference::File>>,
}

pub struct Workspace {
    #[cfg(feature = "preview")]
    preview_view: crate::preview::View,
    changes: changes::Changes,
    comparison_input: Entity<TextInput>,
    /// Filters the model picker; OpenCode can offer hundreds of models.
    model_search: Entity<TextInput>,
    /// The model picker's highlighted row; follows the first match until moved.
    model_highlight: Cell<usize>,
    /// Scroll the highlighted model into view at the next draw.
    model_reveal: Cell<bool>,
    model_catalog: std::cell::RefCell<Option<Rc<model_picker::Catalog>>>,
    /// Each thread's right panel; a thread without one shows the default.
    panels: HashMap<u64, Panel>,
    terminals: HashMap<u64, terminal::Drawer>,
    project_actions: project_commands::Commands,
    terminal_resize: Option<terminal::Resize>,
    panel_width: f32,
    sidebar_width: f32,
    /// Installed apps a folder can open in, found in the background at start.
    pub(crate) apps: Arc<Vec<crate::open_in::App>>,
    /// Holds off sleep while threads work, when the setting asks for it.
    keep_awake: crate::keep_awake::KeepAwake,
    /// The details card lists every app, not just the default.
    open_in_expanded: bool,
    /// The edge being dragged, if any.
    resizing: Option<panel::Edge>,
    /// Takes the launcher's and the + menu's single-key shortcuts.
    panel_focus: FocusHandle,
    diff_find_input: Entity<TextInput>,
    diff_find_focus: FocusHandle,
    turn_captures: HashMap<u64, (PathBuf, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
    pub(crate) store: Store,
    /// None disables saving (e.g. the existing file could not be read).
    saver: Option<persist::SaveWorker>,
    /// Kiln's own folder, which holds the worktrees it makes.
    data_dir: PathBuf,
    pub(crate) selected: Option<u64>,
    /// Each running turn, by thread id.
    pub(crate) turns: HashMap<u64, RunningTurn>,
    /// Threads whose running turn is a compaction Kiln started on its own.
    auto_compacting: HashSet<u64>,
    pub(crate) input: Entity<TextInput>,
    /// The custom branch prefix in the settings dialog.
    pub(crate) prefix_input: Entity<TextInput>,
    pub(crate) commit_instructions_input: Entity<TextInput>,
    focus: FocusHandle,
    /// Palette for the current appearance preference, refreshed every render.
    pub(crate) theme: Theme,
    pub(crate) settings_modal: Option<SettingsModal>,
    pub(crate) remote: Entity<crate::remote_server::RemoteServer>,
    pub(crate) showing_remote: bool,
    pub(crate) remote_threads: HashMap<u64, crate::remote_server::SidebarThread>,
    remote_sidebar_revision: u64,
    pub(crate) updates: crate::update::Updates,
    pub(crate) spelling: crate::settings::spelling::SpellingState,
    pub(crate) usage: crate::settings::usage::UsageState,
    /// Which providers' tools are installed, checked in the background at start.
    pub(crate) providers: crate::settings::providers::ProvidersState,
    /// The model picker's column has the keyboard, on this row.
    pub(crate) model_column: Option<usize>,
    /// The values menu open beside a column option.
    pub(crate) option_menu: Option<model_column::OptionMenu>,
    /// The Local ACP agents settings: checks and the form.
    pub(crate) acp: crate::settings::acp::AcpState,
    /// OpenCode's models for its picker, read the first time it is needed.
    pub(crate) opencode_models: Option<Result<Vec<ModelChoice>, String>>,
    pub(crate) opencode_models_load: Option<Task<()>>,
    /// Antigravity's models for its picker, read the first time it is needed.
    pub(crate) antigravity_models: Option<Result<Vec<ModelChoice>, String>>,
    pub(crate) antigravity_models_load: Option<Task<()>>,
    /// What Claude Code and Codex report; the built-in lists stand in until then.
    pub(crate) claude_models: Option<Result<Vec<ModelChoice>, String>>,
    pub(crate) claude_models_load: Option<Task<()>>,
    pub(crate) codex_models: Option<Result<Vec<ModelChoice>, String>>,
    pub(crate) codex_models_load: Option<Task<()>>,
    pub(crate) image_lightbox: Option<crate::media::image_lightbox::ImageLightbox>,
    pub(crate) image_menu: Option<crate::media::image_save::ImageMenu>,
    pub(crate) save_notice: Option<crate::media::image_save::SaveNotice>,
    pub(crate) palette: Option<Palette>,
    /// The command palette's search field.
    pub(crate) palette_input: Entity<TextInput>,
    /// The thread whose title is being edited in the sidebar.
    pub(crate) renaming: Option<u64>,
    /// The sidebar's title field.
    pub(crate) rename_input: Entity<TextInput>,
    _rename_blur: Subscription,
    /// The draft quote whose comment is being edited, and its field.
    quote_edit: Option<(u64, u64)>,
    /// The passage of a reply that a followed quote marks, for a few seconds: thread, message, lines.
    cited: Option<(u64, usize, Vec<std::rc::Rc<str>>)>,
    cited_clear: Task<()>,
    quote_input: Entity<TextInput>,
    _quote_blur: Subscription,
    /// An answer of the user's own to the agent's question in front.
    answer_input: Entity<TextInput>,
    /// Thread, request and question whose typed answer `answer_input` shows.
    answer_shown: Option<(u64, ApprovalId, usize)>,
    /// The sidebar's entries, in the order shown.
    pub(crate) rows: Vec<Row>,
    /// Virtualized sidebar list over `rows`.
    pub(crate) thread_list: ListState,
    /// Checked-out branch of each project folder that is in a repository.
    pub(crate) branches: HashMap<PathBuf, String>,
    checkout_choices: Vec<worktree::Listed>,
    /// The local branches of the shown thread's checkout, for the branch menu.
    branch_choices: Vec<String>,
    /// Holds the keyboard while a footer or toolbar menu is open.
    menu_focus: FocusHandle,
    /// The row of the open menu that Enter picks.
    menu_highlight: usize,
    branch_scroll: gpui::ScrollHandle,
    /// The threads shown before, for going back and forward.
    history: history::History,
    /// Icon of each project folder that ships one.
    pub(crate) icons: HashMap<PathBuf, Arc<RenderImage>>,
    /// The icon lookup in progress; starting another cancels it.
    icon_load: Task<()>,
    /// The transcript of each thread on screen, by thread id.
    views: HashMap<u64, conversation::View>,
    /// Find in the conversation.
    find: find::Find,
    /// Expanded work, by thread id and the index of its first message.
    open_work: HashSet<(u64, usize)>,
    /// Expanded groups of consecutive tool calls, by thread and first message.
    open_tool_groups: HashSet<(u64, usize)>,
    /// Expanded tool calls, by thread id and message index.
    open_tools: HashSet<(u64, usize)>,
    /// Background commands whose output is shown, by thread and task.
    open_background: HashSet<(u64, String)>,
    /// Reads the output files of those commands while any is shown.
    background_poll: Option<Task<()>>,
    /// The dropdown menu that is open, if any.
    pub(crate) menu: Option<Menu>,
    /// Where the open thread context menu was asked for, in window coordinates.
    pub(crate) menu_at: Point<Pixels>,
    /// The preview of a thread being dragged; gone once the drag ends.
    pub(crate) thread_drag: WeakEntity<sidebar::ThreadDrag>,
    model_scroll: gpui::UniformListScrollHandle,
    model_scroll_grab: Rc<Cell<Option<Pixels>>>,
    /// The open project menu reports that the picked file is no icon.
    pub(crate) icon_rejected: bool,
    /// The pending write of a changed draft; replacing it restarts the wait.
    draft_save: Task<()>,
    /// The pending write of a moved or resized window; dragging restarts the wait.
    window_save: Task<()>,
    file_index: Option<FileIndex>,
    file_index_load: Task<()>,
    file_suggestions: Vec<String>,
    /// The composer text whose command or skill menu the user closed.
    dismissed_slash: Option<String>,
    /// What each provider offers, by thread agent and checkout.
    command_lists: HashMap<(Agent, PathBuf), command_menu::CommandList>,
    /// The row chosen in the composer's command menu.
    command_row: usize,
    dismissed_file_query: Option<file_reference::Query>,
    attachment_jobs: HashMap<u64, VecDeque<composer::AttachmentLoad>>,
    attachment_errors: HashMap<u64, String>,
    /// The earlier prompt ArrowUp brought into the composer, until it is edited.
    recalled: Option<Recalled>,
    /// The pending write of a typed branch prefix.
    pub(crate) prefix_save: Task<()>,
    pub(crate) commit_instructions_save: Task<()>,
    /// The last thread action, while it can be undone.
    undo: Option<undo::Undo>,
    undo_serial: u64,
    /// The thread whose deletion waits on the user's answer.
    confirm_delete: Option<undo::ConfirmDelete>,
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.pause_for_quit();
        // Keep a draft typed in the last second.
        self.save();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Menu {
    NewThread,
    Model { agent: Agent },
    /// The model that writes commit messages, chosen in Settings.
    CommitModel { agent: Agent },
    Permissions,
    Project,
    Checkout,
    /// The local branches of the thread's checkout.
    Branch,
    /// A sidebar thread's context menu.
    Thread { id: u64 },
    /// An image's context menu.
    Image,
    PanelAdd,
    ProjectActions { id: u64 },
    /// What the changes panel shows.
    Comparison,
    /// The branch or commit the changes panel compares against.
    ComparisonBase,
}

/// How the user answered an approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    Deny,
    Once,
    /// Allow it, and its like for the rest of the thread.
    Always,
}

/// Answer `request` and say in the thread what happened. `granted` when a
/// standing approval answered rather than the user.
fn answer_note(client: &Client, request: &ApprovalRequest, allow: bool, granted: bool) -> String {
    match client.respond(request, allow) {
        Ok(()) => {
            let decision = match (allow, granted) {
                (true, true) => "✓ Allowed for this thread",
                (true, false) => "✓ Allowed",
                (false, _) => "✗ Denied",
            };
            format!("{decision}: {}\n{}", request.tool, request.summary)
        }
        Err(error) => format!("Could not answer the approval: {error}"),
    }
}

/// Kiln's saved state, read before the window opens so the window can take its saved frame.
pub struct Startup {
    store: Store,
    state_path: Option<PathBuf>,
    /// The threads on disk at `state_path`, so the first save skips them.
    written: persist::Written,
    data_dir: PathBuf,
    warning: Option<(&'static str, String)>,
}

impl Startup {
    pub fn load() -> Self {
        Self::load_from(persist::state_path())
    }

    fn load_from(path: PathBuf) -> Self {
        let data_dir = path.parent().map(PathBuf::from).unwrap_or_default();
        let mut written = persist::Written::default();
        let (store, state_path, warning) = match persist::load(&path) {
            Ok(Loaded::Ok(store, on_disk, lost)) => {
                written = on_disk;
                let warning = (!lost.is_empty()).then(|| ("Some threads could not be read", lost_detail(&lost)));
                (*store, Some(path), warning)
            }
            Ok(Loaded::Missing) => (Store::default(), Some(path), None),
            Ok(Loaded::Corrupt(backup, threads)) => {
                let mut detail = format!(
                    "Kiln started with an empty workspace. The original state file was preserved here.\n{}\n\nTo recover your history, quit Kiln and replace the following file with a known-good backup.\n{}",
                    backup.display(), path.display()
                );
                if let Some(threads) = threads {
                    detail.push_str(&format!(
                        "\n\nThe thread files it listed were moved here. Move them back to the threads folder beside it.\n{}",
                        threads.display()
                    ));
                }
                (Store::default(), Some(path), Some(("Kiln could not read your history", detail)))
            }
            Ok(Loaded::Unsupported(version)) => {
                let detail = format!(
                    "This Kiln release cannot open state file version {version}.\n{}\n\nSaving is disabled for this session. Quit Kiln and open the file with a release that supports it.",
                    path.display()
                );
                (Store::default(), None, Some(("Unsupported Kiln state file", detail)))
            }
            Err(error) => {
                let detail = format!(
                    "Kiln could not load {}. {error}\n\nSaving is disabled for this session. Check that the file and its folder are accessible, then reopen Kiln.",
                    path.display()
                );
                (Store::default(), None, Some(("Kiln could not load your history", detail)))
            }
        };
        Self { store, state_path, written, data_dir, warning }
    }

    pub fn window_frame(&self) -> Option<WindowFrame> {
        self.store.settings.window
    }
}

fn lost_detail(lost: &[persist::Lost]) -> String {
    let mut detail = format!("{} saved thread(s) were missing or unreadable and are not shown.", lost.len());
    let backups: Vec<String> = lost.iter().filter_map(|l| l.backup.as_ref()).map(|b| b.display().to_string()).collect();
    if !backups.is_empty() {
        detail.push_str("\n\nThe unreadable files were preserved here.\n");
        detail.push_str(&backups.join("\n"));
    }
    detail
}

impl Workspace {
    pub fn new(startup: Startup, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some((title, detail)) = startup.warning {
            log::warn!("{title}: {detail}");
            window.defer(cx, move |window, cx| {
                drop(window.prompt(gpui::PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
            });
        }
        let state = startup.state_path.map(|path| (path, startup.written));
        Self::from_store(startup.store, state, startup.data_dir, false, window, cx)
    }

    #[cfg(feature = "preview")]
    pub(crate) fn preview(store: Store, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::from_store(store, None, PathBuf::new(), true, window, cx)
    }

    fn from_store(
        store: Store,
        state: Option<(PathBuf, persist::Written)>,
        data_dir: PathBuf,
        isolated: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        kiln_core::acp::configure(&store.settings.acp_agents);
        let acp = crate::settings::acp::AcpState::new(window, cx);
        cx.on_app_quit(|this, cx| {
            this.close_terminals(cx);
            this.pause_for_quit();
            this.save();
            let saver = this.saver.take();
            cx.background_executor().spawn(async move {
                if let Some(saver) = saver { saver.flush()(); }
            })
        }).detach();
        if !isolated {
            cx.observe_window_appearance(window, |_, _, cx| cx.notify()).detach();
            // Branches may have been switched while the window was in the background.
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.refresh(cx);
                }
            })
            .detach();
            cx.observe_window_bounds(window, |this, window, cx| this.keep_window_frame(window, cx)).detach();
            // Every change to a thread's status or the settings notifies, even
            // while the window is hidden and nothing renders.
            cx.observe_self(|this, _| {
                this.keep_awake.set(this.store.settings.keep_awake && this.store.any_running());
            })
            .detach();
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_secs(60)).await;
                if this.update(cx, |this, cx| this.refresh_pull_requests(None, cx)).is_err() {
                    break;
                }
            })
            .detach();
            cx.spawn(async move |this, cx| loop {
                cx.background_executor().timer(REFRESH).await;
                if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                    break;
                }
            })
            .detach();
        }
        crate::logs::set_enabled(store.settings.debug_logs());
        let selected = store.workspace.selected.filter(|&id| store.can_open(id)).or_else(|| store.startup_thread_id());
        let panels = panel::restore(&store);
        let panel_width = store.settings.panel_width.map_or(panel::DEFAULT_WIDTH, |w| w as f32);
        let sidebar_width = store.settings.sidebar_width.map_or(panel::SIDEBAR_DEFAULT, |w| w as f32);
        let font = ui_font(&cx.text_system().all_font_names());
        let theme = Theme::new(window.appearance(), store.settings.appearance, store.settings.palette, font);
        let remote = cx.new(|cx| crate::remote_server::RemoteServer::new(theme, isolated, window, cx));
        cx.observe(&remote, |this, remote, cx| {
            let remote = remote.read(cx);
            let sidebar_changed = this.remote_sidebar_revision != remote.sidebar_revision;
            if sidebar_changed {
                this.remote_sidebar_revision = remote.sidebar_revision;
                this.remote_threads = remote.sidebar_threads().map(|thread| (thread.id, thread)).collect();
                this.sync_rows();
            }
            if this.showing_remote && remote.name().is_none() {
                this.showing_remote = false;
                this.reset_settings_restore_focus();
            }
            if sidebar_changed || this.showing_remote || this.environments_open()
                || this.menu == Some(Menu::NewThread)
            {
                cx.notify();
            }
        }).detach();
        cx.subscribe_in(&remote, window, |this, _, event: &crate::remote_server::ThreadCreated, window, cx| {
            this.open_sidebar_thread(sidebar::ThreadLocation::Server(event.0), window, cx);
        }).detach();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("Ask the agent to do something", window, cx).with_tab_stop();
            input.paste_attachments = true;
            input.large_paste = Some(media::LARGE_PASTE);
            input.max_len = Some(media::MESSAGE_LIMIT);
            input.file_references = true;
            input.spelling_theme = Some(theme);
            input
        });
        cx.subscribe_in(&input, window, |this, _, ev, window, cx| match ev {
            InputEvent::Submit => this.submit(false, cx),
            InputEvent::SubmitAlternate => this.submit(true, cx),
            InputEvent::Changed => {
                this.forget_edited_recall(cx);
                this.keep_draft(cx);
                this.discover_commands(cx);
            }
            InputEvent::Recall(direction) => this.recall_prompt(*direction, window, cx),
            InputEvent::Quote(action) => this.quote_action(*action, window, cx),
            InputEvent::QuotesPasted(quotes) => this.quotes_pasted(quotes.clone(), cx),
            InputEvent::CaretMoved => {
                this.suggest_files(cx);
                this.discover_commands(cx);
            }
            InputEvent::LargePaste(text) => {
                if let Some(id) = this.selected {
                    if text.len() > media::PASTED_TEXT_LIMIT {
                        let message = format!(
                            "That paste is over {} MiB. Attach it as a file, or paste less.",
                            media::PASTED_TEXT_LIMIT / (1024 * 1024),
                        );
                        this.set_attachment_error(id, Some(message), cx);
                    } else {
                        let text = text.clone();
                        this.load_attachments(id, move || vec![Ok(media::pasted_text(&text))], cx);
                    }
                }
            }
            InputEvent::TooLong => {
                if let Some(id) = this.selected {
                    let message = format!(
                        "A message can be up to {} KiB. That paste would make it longer; attach the text as a file instead.",
                        media::MESSAGE_LIMIT / 1024,
                    );
                    this.set_attachment_error(id, Some(message), cx);
                }
            }
            InputEvent::Images(images) => {
                if let Some(id) = this.selected {
                    let images = images.clone();
                    this.load_attachments(id, move || {
                        images.iter().take(media::COUNT_LIMIT + 1).map(|image| {
                            media::attach_image("Clipboard image".into(), &image.bytes)
                        }).collect()
                    }, cx);
                }
            }
            InputEvent::Files(paths) => {
                if let Some(id) = this.selected {
                    this.add_files(id, paths.to_vec(), cx);
                }
            }
        })
        .detach();
        let prefix_input = cx.new(|cx| TextInput::new("Prefix, such as team/name", window, cx));
        cx.subscribe(&prefix_input, |this, _, ev, cx| {
            if let InputEvent::Changed = ev {
                this.keep_branch_prefix(cx);
            }
        })
        .detach();
        let commit_instructions_input = cx.new(|cx| {
            TextInput::new("Such as: use Conventional Commits and add a short body", window, cx)
        });
        cx.subscribe(&commit_instructions_input, |this, _, ev, cx| {
            if let InputEvent::Changed = ev {
                this.keep_commit_instructions(cx);
            }
        })
        .detach();
        let palette_input =
            cx.new(|cx| TextInput::new("Type a command or a thread", window, cx));
        cx.subscribe_in(&palette_input, window, |this, _, ev, window, cx| match ev {
            InputEvent::Submit => this.pick_selected(window, cx),
            InputEvent::SubmitAlternate | InputEvent::CaretMoved | InputEvent::Recall(_) | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
            InputEvent::Changed => this.palette_changed(cx),
        })
        .detach();
        let diff_find = cx.new(|cx| TextInput::new("Find in changes", window, cx).with_tab_stop());
        cx.subscribe(&diff_find, |this, _, event, cx| match event {
            InputEvent::Changed => this.search_diff(0, cx),
            InputEvent::Submit => this.search_diff(1, cx),
            InputEvent::SubmitAlternate => this.search_diff(-1, cx),
            _ => {}
        }).detach();
        let find_input = cx.new(|cx| TextInput::new("Find in conversation", window, cx));
        cx.subscribe(&find_input, |this, _, ev, cx| match ev {
            InputEvent::Changed => this.find_changed(cx),
            InputEvent::Submit => this.step_find(1, cx),
            InputEvent::SubmitAlternate => this.step_find(-1, cx),
            InputEvent::Recall(text_input::Recall::Older) => this.step_find(-1, cx),
            InputEvent::Recall(text_input::Recall::Newer) => this.step_find(1, cx),
            InputEvent::CaretMoved | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
        })
        .detach();
        let rename_input = cx.new(|cx| TextInput::new("Thread title", window, cx));
        cx.subscribe_in(&rename_input, window, |this, _, ev, window, cx| match ev {
            InputEvent::Submit => this.finish_rename(true, window, cx),
            InputEvent::SubmitAlternate | InputEvent::CaretMoved | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Changed | InputEvent::Recall(_) | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
        })
        .detach();
        let rename_blur = cx.on_blur(&rename_input.focus_handle(cx), window, |this, window, cx| {
            this.finish_rename(true, window, cx)
        });
        let quote_input = cx.new(|cx| TextInput::new("Add an optional comment...", window, cx));
        cx.subscribe_in(&quote_input, window, |this, _, ev, window, cx| match ev {
            InputEvent::Submit => this.finish_quote_comment(true, window, cx),
            InputEvent::SubmitAlternate => this.save_comment_and_send(window, cx),
            InputEvent::CaretMoved | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Changed | InputEvent::Recall(_) | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
        })
        .detach();
        let quote_blur = cx.on_blur(&quote_input.focus_handle(cx), window, |this, window, cx| {
            this.finish_quote_comment(true, window, cx)
        });
        let answer_input = cx.new(|cx| TextInput::new("Type your own answer", window, cx));
        cx.subscribe(&answer_input, |this, _, ev, cx| match ev {
            InputEvent::Submit | InputEvent::SubmitAlternate => this.advance_questions(cx),
            InputEvent::Changed => this.keep_typed_answer(cx),
            InputEvent::CaretMoved | InputEvent::Recall(_) | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
        })
        .detach();
        let comparison_input = cx.new(|cx| TextInput::new("Search refs…", window, cx));
        cx.subscribe(&comparison_input, |_, _, _, cx| cx.notify()).detach();
        let model_search = cx.new(|cx| TextInput::new("Search models…", window, cx));
        cx.subscribe_in(&model_search, window, |this, _, ev, window, cx| match ev {
            InputEvent::Changed => {
                this.reset_model_scroll();
                this.model_highlight.set(model_picker::FIRST_MATCH);
                cx.notify();
            }
            InputEvent::Submit => {
                if !this.choose_in_model_column(cx) {
                    this.choose_highlighted_model(window, cx);
                }
            }
            InputEvent::SubmitAlternate | InputEvent::CaretMoved | InputEvent::Recall(_) | InputEvent::Images(_) | InputEvent::Files(_) | InputEvent::LargePaste(_) | InputEvent::TooLong | InputEvent::Quote(_) | InputEvent::QuotesPasted(_) => {}
        })
        .detach();
        let mut this = Self {
            #[cfg(feature = "preview")]
            preview_view: crate::preview::View::Workspace,
            store,
            saver: state.map(|(path, written)| persist::SaveWorker::new(path, written)),
            data_dir,
            selected,
            turns: HashMap::new(),
            auto_compacting: HashSet::new(),
            changes: changes::Changes::new(),
            comparison_input,
            model_search,
            model_highlight: Cell::new(model_picker::FIRST_MATCH),
            model_reveal: Cell::new(false),
            model_catalog: Default::default(),
            panels,
            terminals: HashMap::new(),
            project_actions: Default::default(),
            terminal_resize: None,
            panel_width,
            sidebar_width,
            apps: Arc::default(),
            keep_awake: Default::default(),
            open_in_expanded: false,
            resizing: None,
            panel_focus: cx.focus_handle(),
            diff_find_input: diff_find,
            diff_find_focus: cx.focus_handle(),
            turn_captures: HashMap::new(),
            input,
            prefix_input,
            commit_instructions_input,
            focus: cx.focus_handle(),
            theme,
            settings_modal: None,
            remote,
            showing_remote: false,
            remote_threads: HashMap::new(),
            remote_sidebar_revision: 0,
            updates: Default::default(),
            spelling: Default::default(),
            usage: Default::default(),
            providers: Default::default(),
            model_column: None,
            option_menu: None,
            acp,
            opencode_models: None,
            opencode_models_load: None,
            antigravity_models: None,
            antigravity_models_load: None,
            claude_models: None,
            claude_models_load: None,
            codex_models: None,
            codex_models_load: None,
            image_lightbox: None,
            image_menu: None,
            save_notice: None,
            palette: None,
            palette_input,
            renaming: None,
            rename_input,
            _rename_blur: rename_blur,
            quote_edit: None,
            cited: None,
            cited_clear: Task::ready(()),
            quote_input,
            _quote_blur: quote_blur,
            answer_input,
            answer_shown: None,
            rows: Vec::new(),
            thread_list: ListState::new(0, ListAlignment::Top, px(200.)),
            branches: HashMap::new(),
            checkout_choices: vec![],
            branch_choices: vec![],
            menu_focus: cx.focus_handle(),
            menu_highlight: 0,
            branch_scroll: gpui::ScrollHandle::new(),
            history: history::History::default(),
            icons: HashMap::new(),
            icon_load: Task::ready(()),
            views: HashMap::new(),
            find: find::Find::new(find_input),
            open_work: HashSet::new(),
            open_tool_groups: HashSet::new(),
            open_tools: HashSet::new(),
            open_background: HashSet::new(),
            background_poll: None,
            menu: None,
            menu_at: Point::default(),
            thread_drag: WeakEntity::new_invalid(),
            model_scroll: gpui::UniformListScrollHandle::new(),
            model_scroll_grab: Rc::default(),
            icon_rejected: false,
            draft_save: Task::ready(()),
            window_save: Task::ready(()),
            file_index: None,
            file_index_load: Task::ready(()),
            file_suggestions: vec![],
            dismissed_slash: None,
            command_lists: HashMap::new(),
            command_row: 0,
            dismissed_file_query: None,
            attachment_jobs: HashMap::new(),
            attachment_errors: HashMap::new(),
            recalled: None,
            prefix_save: Task::ready(()),
            commit_instructions_save: Task::ready(()),
            undo: None,
            undo_serial: 0,
            confirm_delete: None,
        };
        if !isolated {
            cx.spawn(async move |this, cx| {
                let mut monitor = crate::connection::Monitor::default();
                // Register the wake observer before the first turn starts.
                monitor.poll();
                loop {
                    cx.background_executor().timer(Duration::from_secs(2)).await;
                    if this.update(cx, |this, cx| {
                        let (offline, woke) = monitor.poll();
                        let mut changed = false;
                        let mut checkpoint = this.saver.as_ref().is_some_and(persist::SaveWorker::needs_retry);
                        for turn in this.turns.values_mut() {
                            let before = turn.recovery.label();
                            turn.recovery.observe(offline, woke);
                            changed |= before != turn.recovery.label();
                            checkpoint |= turn.checkpoint != turn.stream.text.len();
                        }
                        if checkpoint { this.save(); }
                        if changed { cx.notify(); }
                    }).is_err() { break; }
                }
            }).detach();
            let detect = cx.background_executor().spawn(async { crate::open_in::detect() });
            cx.spawn(async move |this, cx| {
                let apps = Arc::new(detect.await);
                let _ = this.update(cx, |this, cx| {
                    this.apps = apps;
                    cx.notify();
                });
            })
            .detach();
            let events = crate::browser::events();
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(event) = events.recv().await {
                    if this.update_in(cx, |this, window, cx| this.apply_browser_event(event, window, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            this.restore_spelling(cx);
            this.schedule_update_checks(cx);
        }
        this.show_draft(cx);
        this.sync_rows();
        if !isolated {
            this.refresh(cx);
            this.detect_providers(cx);
            this.remote.update(cx, |remote, cx| remote.connect_if_needed(cx));
        }
        this
    }

    /// Reread the branches and redraw, which also brings the ages up to date.
    /// The icons follow once they are read.
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reload_project_commands();
        let branches: HashMap<_, _> = self
            .store
            .checkout_dirs()
            .into_iter()
            .filter_map(|dir| Some((project::branch(&dir)?, dir)))
            .map(|(branch, dir)| (dir, branch))
            .collect();
        let changed: Vec<_> = branches.iter().filter_map(|(dir, branch)| {
            let previous = self.branches.get(dir)?;
            (previous != branch).then(|| (dir.clone(), previous.clone(), branch.clone()))
        }).collect();
        let branch_changed = !changed.is_empty();
        for (dir, previous, branch) in changed {
            let ids: Vec<_> = self.store.projects.iter().flat_map(|p| p.threads.iter()
                .filter(|t| t.checkout.dir(&p.dir) == dir)
                .map(|t| t.id)).collect();
            for id in ids {
                if let Some(thread) = self.store.thread_mut(id) {
                    thread.messages.push(Message::notice(format!(
                        "Branch changed from {previous} to {branch} in {}.", dir.display()
                    )));
                }
            }
        }
        self.branches = branches;
        if branch_changed { self.save(); }
        self.load_icons(cx);
        self.refresh_changes(cx);
        cx.notify();
    }

    /// Reread the project icons away from the UI thread.
    fn load_icons(&mut self, cx: &mut Context<Self>) {
        let projects: Vec<_> =
            self.store.projects.iter().map(|p| (p.dir.clone(), p.icon.clone())).collect();
        let load = cx.background_executor().spawn(async move {
            projects.into_iter()
                .filter_map(|(dir, chosen)| {
                    let icon = project_icon::load(&dir, chosen.as_deref())?;
                    Some((dir, icon))
                })
                .collect::<HashMap<_, _>>()
        });
        self.icon_load = cx.spawn(async move |this, cx| {
            let icons = load.await;
            let _ = this.update(cx, |this, cx| this.set_icons(icons, cx));
        });
    }

    fn set_icons(&mut self, mut icons: HashMap<PathBuf, Arc<RenderImage>>, cx: &mut Context<Self>) {
        let mut changed = icons.len() != self.icons.len();
        for (dir, old) in self.icons.drain() {
            match icons.get_mut(&dir) {
                // Keep the image already uploaded to the GPU.
                Some(new) if project_icon::same(&old, new) => *new = old,
                _ => {
                    changed = true;
                    cx.drop_image(old, None);
                }
            }
        }
        self.icons = icons;
        if changed {
            cx.notify();
        }
    }

    /// Write the state to disk. Every change to the thread list ends here, so
    /// the sidebar is rebuilt too.
    pub(crate) fn save(&mut self) {
        self.store.last_opened_thread = self.host();
        self.sync_rows();
        *self.store.workspace = panel::snapshot(self.host(), &self.panels, &self.store);
        crate::logs::set_enabled(self.store.settings.debug_logs());
        if let Some(saver) = &self.saver {
            // Save a snapshot of unfinished text without adding it to the live
            // transcript, where a completed message will replace the stream.
            let partials = self.turns.iter().filter_map(|(&id, turn)| {
                let thread = self.store.thread(id)?;
                let partial = conversation::shown_reply(&turn.stream.text, &thread.checkout, self.store.project_of(id).is_none());
                if partial.is_empty() { return None; }
                let mut message = Message::agent(partial).at(now());
                message.checkout_dir = self.checkout_dir(id);
                Some((id, message))
            }).collect();
            saver.submit(self.store.clone(), partials);
            for turn in self.turns.values_mut() { turn.checkpoint = turn.stream.text.len(); }
        }
    }

    pub(crate) fn log_dir(&self) -> PathBuf {
        crate::logs::dir(&self.data_dir)
    }

    pub(crate) fn dictionary_cache(&self) -> PathBuf {
        self.data_dir.join("dictionaries")
    }

    /// Where Kiln makes the worktrees of the project named `project`.
    pub(crate) fn worktree_root(&self, project: &str) -> PathBuf {
        worktree::root(&self.data_dir, project)
    }

    /// Bring the rows up to date with the shown thread, telling the list only
    /// about those that changed so it keeps its place.
    pub(crate) fn add_project(&mut self, cx: &mut Context<Self>) {
        self.prompt_project(false, cx);
    }

    pub(crate) fn add_project_for_thread(&mut self, cx: &mut Context<Self>) {
        self.prompt_project(true, cx);
    }

    fn prompt_project(&mut self, new_thread: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add project".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                let p = this.store.add_project(&dir);
                if new_thread || this.store.projects[p].threads.is_empty() {
                    this.new_thread(Some(p), cx);
                } else {
                    this.save();
                }
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Start a thread with the last provider chosen, or an installed one if it is missing.
    pub(crate) fn new_thread(&mut self, p: Option<usize>, cx: &mut Context<Self>) {
        let agent = self.new_thread_agent();
        let thread = match p {
            Some(p) => self.store.add_thread(p, agent, now()),
            None => Some(self.store.add_projectless_thread(agent, now())),
        };
        if let Some(id) = thread {
            self.select(Some(id), cx);
        }
    }

    /// Show thread `id` with its draft in the composer, or the home view for a
    /// thread the sidebar hides. The thread left behind is discarded if
    /// nothing was sent or typed in it.
    pub(crate) fn select(&mut self, id: Option<u64>, cx: &mut Context<Self>) {
        self.showing_remote = false;
        self.show_thread(id, true, cx);
    }

    /// Go back or forward through the threads shown before.
    pub(crate) fn navigate(&mut self, back: bool, cx: &mut Context<Self>) {
        let store = &self.store;
        let open = |id| store.can_open(id);
        let target = if back {
            self.history.back(self.selected, open)
        } else {
            self.history.forward(self.selected, open)
        };
        if target.is_some() {
            self.show_thread(target, false, cx);
        }
    }

    /// `select`, which also remembers the thread left when `remember`.
    fn show_thread(&mut self, id: Option<u64>, remember: bool, cx: &mut Context<Self>) {
        let id = id.filter(|&id| self.store.can_open(id));
        let left = self.selected.filter(|&old| {
            Some(old) != id && !self.attachment_jobs.contains_key(&old) && !self.terminals.contains_key(&old)
                && self.store.thread(old).is_some_and(|thread| thread.is_untouched() && thread.side_of.is_none())
                && self.store.side_chats(old).is_empty()
        });
        let switched = self.selected != id;
        if let Some(old) = self.selected.filter(|_| switched && remember) {
            self.history.leave(old);
        }
        self.selected = id;
        if let Some(id) = id {
            self.reveal_side_chat(id);
        }
        if let Some(thread) = id.and_then(|id| self.store.thread_mut(id)) {
            thread.unread = false;
        }
        if let Some(old) = left {
            self.discard(old);
        }
        if switched {
            self.reset_changes_selection();
            if matches!(self.menu, Some(Menu::ProjectActions { .. })) {
                self.menu = None;
            }
            self.show_draft(cx);
        }
        self.save();
        cx.notify();
    }

    /// Put the shown thread's draft in the composer.
    fn show_draft(&mut self, cx: &mut Context<Self>) {
        self.file_suggestions.clear();
        self.dismissed_file_query = None;
        self.recalled = None;
        let draft = self.selected.and_then(|id| self.store.thread(id)).map_or("", |t| &t.draft);
        let draft = draft.to_owned();
        self.sync_quote_labels(cx);
        let checkout = self.selected.and_then(|id| self.checkout_dir(id));
        let scratch = self.selected.map(|id| self.scratch_dir(id));
        self.input.update(cx, |input, cx| {
            input.set_reference_paths(checkout, scratch);
            input.set_text(&draft, cx);
        });
    }

    /// Store the composer's text with the shown thread, and write it once
    /// typing pauses.
    fn keep_draft(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let Some(thread) = self.selected.and_then(|id| self.store.thread_mut(id)) else {
            return;
        };
        let text = self.input.read(cx).text();
        if thread.draft == text {
            return;
        }
        thread.draft = text.to_owned();
        let text = text.to_owned();
        self.prune_quotes(&text);
        self.sync_quote_labels(cx);
        self.draft_save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DRAFT_SAVE).await;
            let _ = this.update(cx, |this, _| this.save());
        });
    }

    /// Remember where the window is, and write it once moving or resizing pauses.
    ///
    /// A window on its way out reports no usable frame, so the last one Kiln
    /// saw is kept rather than overwritten.
    fn keep_window_frame(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(frame) = frame::from_window(window.window_bounds()) else {
            return;
        };
        if self.store.settings.window == Some(frame) {
            return;
        }
        self.store.settings.window = Some(frame);
        self.window_save = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(WINDOW_SAVE).await;
            let _ = this.update(cx, |this, _| this.save());
        });
    }

    pub(crate) fn set_settled(&mut self, id: u64, settled: bool, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else {
            return;
        };
        let before = (thread.settled, thread.status);
        if settled {
            if !thread.settle() {
                return;
            }
        } else {
            thread.settled = false;
        }
        if settled { self.project_commands_on_settle(id, cx); }
        self.offer_settle_undo(id, before, cx);
        self.leave_hidden_thread(cx);
        self.save();
        cx.notify();
    }

    /// Go to the home view when the shown thread has left the sidebar, as a
    /// settled one does while the settled group is collapsed.
    pub(crate) fn leave_hidden_thread(&mut self, cx: &mut Context<Self>) {
        if self.showing_remote {
            if self.store.settled_collapsed && self.remote.read(cx).selected
                .and_then(|id| self.remote_threads.get(&id)).is_some_and(|thread| thread.settled)
            {
                self.showing_remote = false;
            }
            return;
        }
        if self.selected.is_some_and(|id| !self.store.can_open(id)) {
            self.select(None, cx);
        }
    }

    /// Remove an idle thread and what was expanded in it, without saving.
    fn discard(&mut self, id: u64) -> bool {
        if !self.store.delete_thread(id) {
            return false;
        }
        for panel in self.panels.values_mut() {
            panel.retain(|tab| *tab != panel::Tab::SideChat(id));
        }
        self.forget(id);
        true
    }

    /// Let go of what a deleted thread held outside the store.
    fn forget(&mut self, id: u64) {
        crate::browser::close_thread(id);
        self.terminals.remove(&id);
        self.panels.remove(&id);
        self.open_work.retain(|&(thread, _)| thread != id);
        self.open_tools.retain(|&(thread, _)| thread != id);
        self.open_background.retain(|(thread, _)| *thread != id);
        self.open_tool_groups.retain(|&(thread, _)| thread != id);
        self.attachment_errors.remove(&id);
    }

    pub(crate) fn remove_project(&mut self, p: usize, cx: &mut Context<Self>) {
        let Some(project) = self.store.projects.get(p).map(|p| p.dir.clone()) else { return };
        if self.store.remove_project(p) {
            self.forget_project_commands(&project, cx);
            self.open_tools.retain(|&(id, _)| self.store.thread(id).is_some());
            self.open_tool_groups.retain(|&(id, _)| self.store.thread(id).is_some());
            self.attachment_errors.retain(|id, _| self.store.thread(*id).is_some());
            if self.selected.is_some_and(|id| self.store.thread(id).is_none()) {
                self.select(self.store.first_thread_id(), cx);
            }
            self.save();
            cx.notify();
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_command_modal_open() {
            if ev.keystroke.key == "escape" && !ev.is_held {
                self.close_project_command_modal(window, cx);
                cx.stop_propagation();
            } else if ev.keystroke.key == "tab"
                && self.cycle_project_action_field(ev.keystroke.modifiers.shift, window, cx)
            {
                cx.stop_propagation();
            }
            return;
        }
        if self.showing_remote {
            self.on_remote_key(ev, window, cx);
            return;
        }
        if self.focused_terminal(window, cx).is_some()
            || self.selected.is_some_and(|id| self.project_command_has_focus(id, window, cx))
        {
            return;
        }
        if ev.keystroke.modifiers == Default::default() && self.command_menu(window, cx).is_some() {
            match ev.keystroke.key.as_str() {
                "tab" => {
                    cx.stop_propagation();
                    if !ev.is_held {
                        self.accept_command_row(window, cx);
                    }
                    return;
                }
                "escape" => {
                    if !ev.is_held {
                        self.dismiss_command_menu(window, cx);
                    }
                    return;
                }
                _ => {}
            }
        }
        if ev.keystroke.key == "tab"
            && ev.keystroke.modifiers == Default::default()
            && self.suggestions_visible(window, cx)
        {
            if let (Some(id), Some(query), Some(path)) = (
                self.selected,
                self.input.read(cx).reference_query(),
                self.file_suggestions.first().cloned(),
            ) {
                cx.stop_propagation();
                if !ev.is_held {
                    self.choose_reference(id, query, &path, window, cx);
                }
                return;
            }
        }

        let modifiers = ev.keystroke.modifiers;
        if ev.keystroke.key == "tab"
            && !modifiers.control && !modifiers.alt && !modifiers.platform && !modifiers.function
            && self.selected.is_some() && self.settings_modal.is_none() && self.palette.is_none()
            && self.image_lightbox.is_none() && self.menu.is_none()
        {
            cx.stop_propagation();
            if modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            return;
        }

        // A held key must not close a menu and then go on to stop the turn.
        if ev.keystroke.key != "escape" || ev.is_held {
            return;
        }
        if self.quote_edit.is_some() {
            cx.stop_propagation();
            self.finish_quote_comment(false, window, cx);
        } else if self.dismiss_selection(window, cx) {
            cx.stop_propagation();
        } else if self.renaming.is_some() {
            cx.stop_propagation();
            self.finish_rename(false, window, cx);
        } else if let Some(menu) = self.menu.take() {
            if matches!(menu, Menu::Model { .. } | Menu::ProjectActions { .. }) {
                window.focus(&self.input.focus_handle(cx), cx);
            }
            cx.notify();
        } else if self.suggestions_visible(window, cx) {
            self.dismissed_file_query = self.input.read(cx).reference_query();
            self.file_suggestions.clear();
            cx.notify();
        } else if self.close_diff_find(window, cx) {
            cx.stop_propagation();
        } else if self.find.open {
            self.close_find(window, cx);
        } else if let Some(id) = self.selected {
            self.stop(id, cx);
        }
    }

    /// Show or hide what one background command has printed.
    fn toggle_background(&mut self, id: u64, task: &str, cx: &mut Context<Self>) {
        let key = (id, task.to_owned());
        if !self.open_background.remove(&key) {
            self.open_background.insert(key);
            self.poll_background(cx);
        }
        self.remeasure_activity(id);
        cx.notify();
    }

    /// While a command's output is shown, read the file it is written to once
    /// a second, off the main thread. Providers that report output themselves
    /// need no reading.
    fn poll_background(&mut self, cx: &mut Context<Self>) {
        if self.background_poll.is_some() {
            return;
        }
        self.background_poll = Some(cx.spawn(async move |this, cx| loop {
            let Ok(files) = this.update(cx, |this, _| {
                // Commands that finished no longer keep their output open.
                let turns = &this.turns;
                this.open_background.retain(|(id, task)| {
                    turns.get(id).is_some_and(|turn| turn.background.iter().any(|t| &t.id == task))
                });
                this.open_background.iter().filter_map(|(id, task)| {
                    let path = this.turns.get(id)?.background.iter().find(|t| &t.id == task)?.output_file.clone()?;
                    Some((*id, task.clone(), path))
                }).collect::<Vec<_>>()
            }) else { break };
            let read = cx.background_executor().spawn(async move {
                files.into_iter().map(|(id, task, path)| (id, task, kiln_agent::tail_file(&path, 16 * 1024))).collect::<Vec<_>>()
            }).await;
            let open = this.update(cx, |this, cx| {
                for (id, task, text) in read {
                    let changed = this.turns.get_mut(&id)
                        .and_then(|turn| turn.background.iter_mut().find(|t| t.id == task))
                        .is_some_and(|t| t.output != text && { t.output = text; true });
                    if changed {
                        this.remeasure_activity(id);
                        cx.notify();
                    }
                }
                if this.open_background.is_empty() {
                    this.background_poll = None;
                }
                !this.open_background.is_empty()
            });
            if !open.unwrap_or(false) { break }
            cx.background_executor().timer(Duration::from_secs(1)).await;
        }));
    }

    /// Stop one command the agent left running, without ending the turn.
    fn stop_background(&mut self, id: u64, task: &str, cx: &mut Context<Self>) {
        let Some(turn) = self.turns.get(&id).filter(|turn| !turn.process.stop_requested()) else { return };
        if let Err(error) = turn.client.stop_background(task) {
            if let Some(thread) = self.store.thread_mut(id) {
                thread.messages.push(Message::notice(format!("Could not stop the command: {error}")));
            }
            self.views.remove(&id);
            self.save();
        }
        cx.notify();
    }

    /// Stop the thread's turn. It stays running until the process has exited.
    pub(crate) fn stop(&mut self, id: u64, cx: &mut Context<Self>) {
        self.stop_waiting_setup(id, cx);
        if let Some(turn) = self.turns.get(&id) {
            turn.stop();
            cx.notify();
        }
    }

    /// Preserve interrupted replies before stopping providers, so their exit
    /// events cannot replace the quit reason or start queued follow-ups.
    pub(crate) fn pause_for_quit(&mut self) {
        self.finish_undo();
        for (id, turn) in std::mem::take(&mut self.turns) {
            let projectless = self.store.project_of(id).is_none();
            let checkout_dir = self.checkout_dir(id);
            if let Some(thread) = self.store.thread_mut(id) {
                thread.record_work(turn.started.elapsed());
                let partial = conversation::shown_reply(&turn.stream.text, &thread.checkout, projectless);
                if !partial.is_empty() {
                    let mut message = Message::agent(partial).at(now());
                    message.checkout_dir = checkout_dir;
                    thread.messages.push(message);
                }
                if turn.process.stop_requested() {
                    thread.stop_turn();
                }
            }
            turn.stop();
        }
        self.store.recover_interrupted_turns();
    }

    fn checkout_dir(&self, id: u64) -> Option<PathBuf> {
        self.store.checkout_dir_of(id)
            .or_else(|| self.store.thread(id).map(|_| self.scratch_dir(id)))
    }

    /// A side chat shares its parent's scratch folder, which holds the session it continues.
    fn scratch_dir(&self, id: u64) -> PathBuf {
        let id = self.store.thread(id).and_then(|thread| thread.side_of).unwrap_or(id);
        self.data_dir.join("tmp").join(id.to_string())
    }

    fn follow_up_mode(&self, agent: Agent, alternate: bool) -> FollowUp {
        if !agent.supports_steering() {
            return FollowUp::Queue;
        }
        let mode = self.store.settings.follow_up;
        if alternate { mode.other() } else { mode }
    }

    /// Send a new turn or a follow-up to the thread that is running.
    fn submit(&mut self, alternate: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let Some(thread) = self.store.thread(id) else { return };
        if self.attachment_jobs.contains_key(&id) {
            return;
        }
        let prompt = self.composer_prompt(thread, cx);
        if prompt.is_empty() {
            return;
        }
        let side_chat = kiln_core::commands::side_chat(&prompt.body).map(str::to_owned);
        if side_chat.is_some() && self.store.thread(id).is_some_and(|thread| thread.side_of.is_some()) {
            // The draft stays, so the text is not lost.
            self.set_attachment_error(id, Some("A side chat cannot start another side chat.".into()), cx);
            return;
        }
        self.clear_composer(id, cx);
        // A side chat leaves this thread alone, so it opens even while a turn runs.
        if let Some(body) = side_chat {
            self.start_side_chat(id, Prompt { body, attachments: prompt.attachments, quotes: prompt.quotes }, cx);
            return;
        }
        let Some(thread) = self.store.thread(id) else { return };
        let (running, agent) = (thread.status == Status::Running, thread.agent);
        if let Some(command) = goals::parse_command(&prompt.body).filter(|_| agent.supports_goals()) {
            self.goal_command(id, command, cx);
            return;
        }
        // Other commands wait for the turn to finish; one would not make sense as guidance.
        if running && queue::is_slash_command(&prompt.body) {
            if let Some(thread) = self.store.thread_mut(id) {
                thread.enqueue(prompt);
            }
            self.save();
            cx.notify();
            return;
        }
        if let Some(command) = kiln_core::commands::parse(&prompt.body) {
            self.kiln_command(id, command, cx);
            return;
        }
        if running {
            match self.follow_up_mode(agent, alternate) {
                FollowUp::Steer => self.steer(id, prompt, cx),
                FollowUp::Queue => {
                    if let Some(thread) = self.store.thread_mut(id) {
                        thread.enqueue(prompt);
                    }
                    self.save();
                    cx.notify();
                }
            }
        } else {
            self.send(id, prompt, cx);
        }
    }

    fn send(&mut self, id: u64, prompt: Prompt, cx: &mut Context<Self>) {
        let checkout = self.checkout_dir(id);
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.title == NEW_THREAD_TITLE || (thread.side_of.is_some() && thread.title == Thread::SIDE_CHAT_TITLE) {
            let label = if prompt.body.is_empty() {
                prompt.attachments.first().map_or_else(|| NEW_THREAD_TITLE.to_owned(), |file| file.name.clone())
            } else {
                kiln_core::Quote::plain_text(&prompt.body, &prompt.quotes)
            };
            thread.title = label.chars().take(40).collect();
        }
        let mut message = Message::user(prompt.body.clone()).at(now());
        message.attachments = prompt.attachments.clone();
        message.quotes = prompt.quotes.clone();
        message.checkout_dir = checkout;
        thread.messages.push(message);
        thread.touch(now());
        self.views.remove(&id);
        self.save();
        self.start_turn(id, prompt, cx);
    }

    fn steer(&mut self, id: u64, prompt: Prompt, cx: &mut Context<Self>) {
        if self.try_steer(id, &prompt, false).is_ok() {
            self.record_steer(id, prompt);
        } else if let Some(thread) = self.store.thread_mut(id) {
            thread.enqueue(prompt);
        }
        self.views.remove(&id);
        self.save();
        cx.notify();
    }

    /// Start the oldest queued follow-up if the last turn ended well.
    fn send_queued(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        while let Some(prompt) = self.store.thread_mut(id).and_then(Thread::next_queued) {
            match kiln_core::commands::parse(&prompt.body) {
                Some(command) if self.kiln_command(id, command, cx) => return true,
                // A command that started nothing lets the next follow-up go.
                Some(_) => {}
                None => {
                    self.send(id, prompt, cx);
                    return true;
                }
            }
        }
        false
    }

    /// Put a queued follow-up back in the composer to be changed.
    fn edit_queued(&mut self, id: u64, i: usize, cx: &mut Context<Self>) {
        if self.pending_queued_steer(id) == Some(i) {
            return;
        }
        let Some(thread) = self.store.thread_mut(id) else { return };
        if i >= thread.queue.len() {
            return;
        }
        let queued = &thread.queue[i];
        let size = queued.attachments.iter().chain(&thread.draft_attachments)
            .map(Attachment::stored_bytes).sum::<usize>();
        if queued.attachments.len() + thread.draft_attachments.len() > media::COUNT_LIMIT
            || size > media::TOTAL_LIMIT
        {
            self.set_attachment_error(id, Some("Remove draft attachments before editing this follow-up.".into()), cx);
            return;
        }
        let queued = thread.queue.remove(i);
        thread.draft_attachments.extend(queued.attachments);
        let (queued, issued) = kiln_core::Quote::reissue(&queued.body, &queued.quotes, &thread.draft_quotes);
        thread.draft_quotes.extend(issued);
        let draft = self.input.read(cx).text();
        let text = if draft.trim().is_empty() { queued } else { format!("{queued}\n\n{draft}") };
        thread.draft.clone_from(&text);
        self.queued_entry_removed(id, i);
        self.input.update(cx, |input, cx| input.replace_text(&text, cx));
        self.save();
        cx.notify();
    }

    fn remove_queued(&mut self, id: u64, i: usize, cx: &mut Context<Self>) {
        if self.pending_queued_steer(id) == Some(i) {
            return;
        }
        let Some(thread) = self.store.thread_mut(id) else { return };
        if i < thread.queue.len() {
            thread.queue.remove(i);
            self.queued_entry_removed(id, i);
            self.save();
            cx.notify();
        }
    }

    /// Start the first queued follow-up of a thread whose last turn did not
    /// end well, once the user chooses to go on.
    fn resume_queue(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.status != Status::Running && !thread.queue.is_empty() {
            let body = thread.queue.remove(0);
            self.send(id, body, cx);
        }
    }

    fn resume(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.turns.contains_key(&id) { return; }
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.subscription_limits.iter().any(|limit| limit.blocks(thread.agent, now())) {
            return;
        }
        let Some(prompt) = thread.resume_prompt() else { return };
        // A resent request is already in the thread; a nudge is a new message.
        if thread.session_id.is_some() {
            thread.messages.push(Message::user(prompt.body.clone()).at(now()));
            thread.touch(now());
            self.save();
        }
        self.views.remove(&id);
        self.start_turn(id, prompt, cx);
    }

    /// Run one agent turn and fold its events into the thread. A turn in the
    /// shared project checkout first learns what else is working there.
    fn start_turn(&mut self, id: u64, request: Prompt, cx: &mut Context<Self>) {
        if self.turns.contains_key(&id) || self.wait_for_project_setup(id, &request, cx) { return; }
        let Some(thread) = self.store.thread(id) else {
            return;
        };
        let project_dir = self.store.project_dir_of(id);
        let registered_projects = self.store.projects.iter()
            .map(|p| p.dir.display().to_string()).collect::<Vec<_>>().join("\n");
        let scratch_dir = self.scratch_dir(id);
        let dir = project_dir.as_deref().map(|project| thread.checkout.dir(project).to_path_buf());
        let shared = project_dir.is_some() && thread.checkout == Checkout::Project;
        let agent = thread.agent;
        // Changes already there cannot be this thread's before its first reply.
        let first = thread.session_id.is_none() && thread.side_of.is_none()
            && !thread.messages.iter().any(|m| m.role == Role::Agent);
        // A provider session keeps what it was told, so standing instructions go
        // only to a session that has not seen them. Resent each turn they would
        // pile up in the context. A copy of the parent's session has seen them.
        let fresh = (thread.session_id.is_none() && thread.fork_from.is_none()) || thread.handoff;
        let side_note = thread.side_of.is_some() && thread.session_id.is_none();
        let recap = thread.recap_messages();
        let Prompt { body, mut attachments, quotes } = request;
        let prompt = kiln_core::Quote::expand_for_provider(&body, &quotes);
        if thread.handoff {
            for message in recap.iter().filter(|m| m.role == Role::User) {
                for attachment in &message.attachments {
                    if !attachments.contains(attachment) {
                        attachments.push(attachment.clone());
                    }
                }
            }
        }
        let prompt = if thread.handoff {
            let place = dir.as_deref().unwrap_or(&scratch_dir).display().to_string();
            checkout::handoff_prompt(&recap, &prompt, &place)
        } else if first {
            format!("{}\n\n{prompt}", title::title_note())
        } else {
            prompt
        };
        let prompt = if side_note { format!("{}\n\n{prompt}", Thread::SIDE_CHAT_NOTE) } else { prompt };
        let running = if shared { self.store.running_beside(id) } else { vec![] };
        let prefix = self.store.settings.branch_prefix.clone();
        let fetches = self.store.settings.fetch == Fetch::Always;
        if matches!(self.menu, Some(Menu::Permissions | Menu::Checkout)) {
            self.menu = None;
        }
        if let Some(thread) = self.store.thread_mut(id) {
            thread.status = Status::Running;
        }
        self.save();
        cx.notify();
        let capture_token = dir.as_ref().map(|dir| {
            use std::sync::atomic::{AtomicBool, Ordering};
            let mut overlap = false;
            for (other, token) in self.turn_captures.values() {
                if other == dir {
                    token.store(true, Ordering::Relaxed);
                    overlap = true;
                }
            }
            let token = std::sync::Arc::new(AtomicBool::new(overlap));
            self.turn_captures.insert(id, (dir.clone(), token.clone()));
            token
        });
        let capture_label = body.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
        let prepare = cx.background_executor().spawn(async move {
            let scratch = std::fs::create_dir_all(&scratch_dir)
                .ok().and_then(|()| media::scratch_root(&scratch_dir));
            let dir = match dir {
                Some(dir) => dir,
                None => scratch.clone().ok_or_else(|| format!(
                    "Could not open the thread's scratch directory at {}.", scratch_dir.display()
                ))?,
            };
            if !dir.is_dir() {
                return Err(format!(
                    "The checkout at {} is missing. Choose where this thread runs from its branch \
                     menu above.",
                    dir.display()
                ));
            }
            let mut sharing = Sharing::default();
            if shared && worktree::is_repo(&dir) {
                sharing.running = running;
                if first {
                    sharing.changed_files = worktree::changed_files(&dir).unwrap_or(0);
                }
            }
            let note = match project_dir {
                Some(_) if shared => checkout::sharing_note(&sharing, &prefix, fetches),
                Some(project_dir) => worktree::local_instructions(&project_dir, &dir, agent)
                    .map_err(|e| e.to_string())?,
                None => Some(format!(
                    "<kiln-context>\n\
                     This thread has no project and runs in its own scratch folder. If the task would benefit \
                     from a new project, end your reply with this line before creating any project files:\n\
                     {} {{\"name\": \"my-project\"}}\n\
                     Use up to 80 letters, numbers, hyphens, or underscores, starting with a letter or number. \
                     Kiln uses the user's preferred folder if one is set. Otherwise it asks the user to \
                     choose a parent folder for this repository. After a folder is chosen, Kiln creates a \
                     new Git repository and continues this request there. Scratch files stay in the scratch \
                     folder.\n</kiln-context>",
                    checkout::PROJECT_REQUEST,
                )),
            };
            let prompt = if fresh {
                format!(
                    "<kiln-context>\nTo move this thread to a registered project or an existing worktree of it, end your reply with:\n{} {{\"project\": \"/absolute/project/path\", \"worktree\": null}}\nworktree is an absolute path or null. Kiln continues there with a recap. Use this only when the task needs another directory.\nRegistered projects:\n{registered_projects}\n</kiln-context>\n\n{prompt}",
                    checkout::SWITCH_REQUEST,
                )
            } else {
                prompt
            };
            let prompt = match note {
                Some(note) => format!("{note}\n\n{prompt}"),
                None => prompt,
            };
            let prompt = match &scratch {
                Some(scratch_dir) if fresh => {
                    let path = scratch_dir.display();
                    format!(
                        "Scratch directory for this thread's temporary files, scripts, and previews: {path}. \
                         To show a preview inline, use Markdown image syntax with its absolute path, \
                         for example ![Preview](<{path}/preview.png>). Images, GIFs \
                         (![Demo](<{path}/demo.gif>)), and on macOS silent MP4, MOV, M4V, or WebM \
                         video (up to 60 seconds and 100 MB) work; use a GIF if video is unsupported. \
                         Capture headless or offscreen and keep previews inline; open no extra window \
                         unless the user asks.\n\n{prompt}"
                    )
                }
                _ => prompt,
            };
            let prompt = match &scratch {
                Some(scratch) if matches!(agent, Agent::Codex | Agent::OpenCode) => media::save_documents(scratch, &prompt, &attachments)?,
                _ => prompt,
            };
            let capture = capture_token.and_then(|token| {
                (!token.load(std::sync::atomic::Ordering::Relaxed)).then(|| kiln_agent::changes::turn::Capture::start(&dir).ok()).flatten()
                    .map(|capture| (capture, capture_label, token))
            });
            Ok(((dir, Prompt { body: prompt, attachments, quotes: vec![] }), capture))
        });
        cx.spawn(async move |this, cx| {
            let (prepared, capture) = match prepare.await {
                Ok((prepared, capture)) => (Ok(prepared), capture),
                Err(error) => (Err(error), None),
            };
            let _ = this.update(cx, |this, cx| this.launch_captured(id, prepared, Run::Turn, capture, cx));
        })
        .detach();
    }

    /// Compact the thread after a turn left its context at or past the
    /// configured size. Any queued follow-up waits and goes out once the
    /// compaction ends. A compaction Kiln started is never followed by another
    /// at once, so a provider that cannot shrink the context does not loop.
    fn auto_compact(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        if self.auto_compacting.remove(&id) {
            return false;
        }
        let Some(limit) = self.store.settings.auto_compact_tokens else { return false };
        let full = self.store.thread(id).is_some_and(|thread| {
            thread.status == Status::Idle && thread.context.as_ref().is_some_and(|usage| usage.used >= limit)
        });
        if full && self.compact(id, cx) {
            self.auto_compacting.insert(id);
            return true;
        }
        false
    }

    /// Have the agent compact the thread's context now, in a turn of its own.
    /// Only a session that already holds the conversation can be compacted.
    pub(super) fn compact(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let project_dir = self.store.project_dir_of(id);
        let scratch_dir = self.scratch_dir(id);
        let Some(thread) = self.store.thread_mut(id) else { return false };
        if thread.status == Status::Running || thread.session_id.is_none() || thread.handoff || !thread.agent.compacts() {
            return false;
        }
        let dir = match project_dir {
            Some(project) => Ok(thread.checkout.dir(&project).to_path_buf()),
            None => media::scratch_root(&scratch_dir).ok_or_else(|| format!(
                "Could not open the thread's scratch directory at {}.", scratch_dir.display()
            )),
        };
        thread.status = Status::Running;
        thread.touch(now());
        self.views.remove(&id);
        self.launch(id, dir.map(|dir| (dir, Prompt::default())), Run::Compact, cx);
        true
    }

    /// Have the agent name the thread again from the conversation, and let it
    /// name the thread from now on. Nothing is sent for a thread with no
    /// messages. A thread whose provider session cannot be resumed is named
    /// from its first message instead.
    pub(crate) fn regenerate_title(&mut self, id: u64, cx: &mut Context<Self>) {
        let project_dir = self.store.project_dir_of(id);
        let scratch_dir = self.scratch_dir(id);
        let Some(thread) = self.store.thread_mut(id) else { return };
        if thread.status == Status::Running || thread.messages.is_empty() {
            return;
        }
        thread.title_locked = false;
        if thread.session_id.is_none() || thread.handoff {
            thread.reset_title();
            self.save();
            cx.notify();
            return;
        }
        let dir = match project_dir {
            Some(project) => Ok(thread.checkout.dir(&project).to_path_buf()),
            None => media::scratch_root(&scratch_dir).ok_or_else(|| format!(
                "Could not open the thread's scratch directory at {}.", scratch_dir.display()
            )),
        };
        thread.status = Status::Running;
        let prompt = Prompt { body: title::retitle_prompt(), ..Prompt::default() };
        self.launch(id, dir.map(|dir| (dir, prompt)), Run::Retitle, cx);
    }

    /// Start the agent process of a turn once its checkout has been checked.
    fn launch(
        &mut self,
        id: u64,
        prepared: Result<(PathBuf, Prompt), String>,
        run: Run,
        cx: &mut Context<Self>,
    ) {
        self.launch_captured(id, prepared, run, None, cx);
    }

    fn launch_captured(
        &mut self,
        id: u64,
        prepared: Result<(PathBuf, Prompt), String>,
        run: Run,
        capture: Option<TurnCapture>,
        cx: &mut Context<Self>,
    ) {
        if capture.is_none() && run == Run::Turn {
            self.turn_captures.remove(&id);
        }
        let Some(thread) = self.store.thread_mut(id) else {
            return;
        };
        // Preparation may finish while quit is flushing the paused snapshot.
        if thread.status != Status::Running { return; }
        let permission_mode = thread.permission_mode;
        let title = thread.title.clone();
        let (dir, Prompt { body: prompt, attachments, .. }) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                if self.store.settings.system_notifications {
                    crate::notifications::show(title, "An agent encountered an error.".into());
                }
                self.apply(id, AgentEvent::Done { error: Some(error) }, permission_mode);
                self.save();
                cx.notify();
                return;
            }
        };
        let compact = run == Run::Compact;
        let retitle = run == Run::Retitle;
        let agent = thread.agent;
        let policy = thread.policy.clone();
        // A side chat's first turn starts from a copy of its parent's session.
        let fork = thread.session_id.is_none() && thread.fork_from.is_some();
        let resume = thread.session_id.clone().or_else(|| thread.fork_from.clone());
        let model = thread.model();
        let effort = thread.effort().id().to_string();
        let options = thread.chosen_options();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let browser = crate::browser::Bridge::start(id).ok();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let browser_socket = browser.as_ref().map(crate::browser::Bridge::path);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let browser_socket = None;
        let started = match agent {
            Agent::Claude => claude::run(claude::Turn {
                browser_socket: browser_socket.clone(), secrets: None,
                dir: dir.clone(), prompt, attachments, resume, model: Some(model.to_string()), effort: Some(effort),
                permission_mode, policy, compact, fork,
            }),
            Agent::Codex => codex::run(codex::Turn {
                browser_socket, secrets: None,
                dir: dir.clone(), prompt, attachments, resume, model: Some(model.to_string()),
                effort, permission_mode, policy, compact, fork,
                goal: match run { Run::Goal(command) => Some(command), _ => None },
            }),
            Agent::Antigravity => antigravity::run(antigravity::Turn {
                dir: dir.clone(), prompt, attachments, resume, model: model.to_owned(), policy, permission_mode, compact,
            }),
            Agent::OpenCode => opencode::run(opencode::Turn {
                browser_socket, secrets: None,
                dir: dir.clone(), prompt, attachments, resume, model: Some(model.to_string()),
                effort, permission_mode, policy, compact,
                goal: match run { Run::Goal(command) => Some(command), _ => None },
            }),
            Agent::Acp(_) if compact => Err(std::io::Error::other("this agent cannot compact its context")),
            Agent::Acp(acp) => acp_agent::configured(acp).and_then(|agent| acp_agent::run(acp_agent::Turn {
                agent, dir: dir.clone(), prompt, attachments, resume, model: model.to_owned(), options,
                policy, permission_mode,
            })),
        };
        cx.notify();
        let (process, client, rx) = match started {
            Ok(started) => started,
            Err(e) => {
                self.turn_captures.remove(&id);
                log::warn!("thread {id}: could not start {}: {e}", agent.name());
                let error = Some(format!("Could not start {}: {e}", agent.name()));
                if self.store.settings.system_notifications {
                    crate::notifications::show(title, "An agent encountered an error.".into());
                }
                self.apply(id, AgentEvent::Done { error }, permission_mode);
                self.save();
                return;
            }
        };
        self.turns.insert(id, RunningTurn {
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            _browser: browser,
            process, client, started: Instant::now(), approvals: Vec::new(), answers: None, move_request: None,
            stream: Stream::default(), compacting: compact, retitle, produced: false,
            recovery: Default::default(), checkpoint: 0, background: Vec::new(), idle: false,
            queued_steer: None,
        });

        let scratch_dir = self.scratch_dir(id);
        cx.spawn(async move |this, cx| {
            let mut slice = Instant::now();
            let mut events = events::Events::new(rx);
            let mut capture = capture;
            while let Some(mut ev) = events.next().await {
                // Receiving an already-ready event does not yield to input.
                if slice.elapsed() >= Duration::from_millis(3) {
                    cx.background_executor().timer(Duration::from_millis(1)).await;
                    slice = Instant::now();
                }
                if let AgentEvent::Visualization(visual) = ev {
                    let palette = this.update(cx, |this, _| this.store.settings.palette).unwrap_or_default();
                    let preview = visualization::snapshot(&visual.html, palette, false).await;
                    let dark_preview = if preview.is_ok() {
                        visualization::snapshot(&visual.html, palette, true).await.ok()
                    } else {
                        None
                    };
                    let _ = this.update(cx, |this, cx| {
                        let Some(thread) = this.store.thread_mut(id) else { return };
                        let mut message = Message::agent("").at(now());
                        message.attachments.push(Attachment {
                            name: visual.title,
                            content: AttachmentContent::Visualization { html: visual.html, preview, dark_preview },
                        });
                        thread.messages.push(message);
                        this.save();
                        cx.notify();
                    });
                    continue;
                }
                if let AgentEvent::ImageFile(path) = ev {
                    let root = dir.clone();
                    let scratch = scratch_dir.clone();
                    ev = cx.background_executor().spawn(async move {
                        match media::generated_image(&path, &root, &scratch) {
                            Ok(image) => AgentEvent::Image(image),
                            Err(error) => AgentEvent::Notice(error),
                        }
                    }).await;
                }
                let done = matches!(ev, AgentEvent::Done { .. } | AgentEvent::Stopped);
                let captured = if done {
                    if let Some((capture, label, overlap)) = capture.take() {
                        blocking::unblock(move || {
                            use std::sync::atomic::Ordering;
                            if overlap.load(Ordering::Relaxed) {
                                return None;
                            }
                            let changes = capture.finish(label).ok()?;
                            (!overlap.load(Ordering::Relaxed)).then_some(changes)
                        }).await
                    } else {
                        None
                    }
                } else {
                    None
                };
                let delta = matches!(ev, AgentEvent::TextDelta(_));
                let _ = this.update(cx, |this, cx| {
                    if !this.turns.contains_key(&id) { return; }
                    let mut ev = ev;
                    let mut move_request = None;
                    let mut steer_unconfirmed = false;
                    let canceled = this.turns.get(&id).is_some_and(|turn| turn.process.stop_requested());
                    let retitle = this.turns.get(&id).is_some_and(|turn| turn.retitle);
                    let notification = crate::notifications::for_event(
                        &ev, this.store.settings.system_notifications && !retitle, canceled,
                    );
                    // What the agent asked, when the event carries it.
                    let asked = match &ev {
                        AgentEvent::ApprovalRequested(request) => request
                            .questions
                            .first()
                            .map(|question| question.text.as_str())
                            .or(Some(request.summary.as_str()))
                            .and_then(crate::notifications::preview),
                        _ => None,
                    };
                    if done {
                        this.turn_captures.remove(&id);
                        let turn = this.turns.remove(&id);
                        let projectless = this.store.project_of(id).is_none();
                        if let (Some(turn), Some(thread)) = (turn, this.store.thread_mut(id)) {
                            steer_unconfirmed = turn.queued_steer.is_some();
                            if let AgentEvent::Done { error: Some(error) } = &mut ev {
                                if let Some(reason) = turn.recovery.label() {
                                    *error = format!("{reason} The turn ended: {error}");
                                }
                            }
                            if let Some(mut changes) = captured.filter(|changes| !changes.files.is_empty() || changes.truncated) {
                                changes.id = thread.turn_changes.last().map_or(1, |turn| turn.id + 1);
                                if thread.turn_changes.len() >= 12 {
                                    thread.turn_changes.remove(0);
                                }
                                thread.turn_changes.push(changes);
                            }
                            thread.record_work(turn.started.elapsed());
                            // A reply cut short by a stop or a failure keeps what was written.
                            let partial = conversation::shown_reply(&turn.stream.text, &thread.checkout, projectless);
                            if !partial.is_empty() {
                                let mut message = Message::agent(partial).at(now());
                                message.checkout_dir = Some(dir.clone());
                                thread.messages.push(message);
                            }
                            // Kiln stopped the turn to move it; a failed turn stays.
                            let ended = matches!(ev, AgentEvent::Stopped | AgentEvent::Done { error: None });
                            if let (true, Some(request)) = (ended, turn.move_request) {
                                move_request = Some(request);
                                ev = AgentEvent::Done { error: None };
                            }
                        }
                    }
                    let shown = |this: &Self| this.turns.get(&id).map(|turn| turn.stream.shown);
                    let before = shown(this);
                    let waiting = this.turns.get(&id).and_then(|turn| turn.recovery.label());
                    let limited = matches!(&ev, AgentEvent::Done { error: Some(error) }
                        if this.store.thread(id).is_some_and(|thread| kiln_core::usage::SubscriptionLimit::from_error(thread.agent, error).is_some()));
                    this.apply(id, ev, permission_mode);
                    if limited {
                        this.refresh_usage(cx);
                    }
                    if steer_unconfirmed {
                        this.hold_unconfirmed_queue(id);
                    }
                    if !delta && !done { this.save(); }
                    if let Some(generic) = notification.filter(|_| move_request.is_none()) {
                        let thread = this.store.thread(id);
                        let reply = match (asked, done) {
                            (Some(asked), _) => Some(asked),
                            (None, true) if generic == "An agent finished its turn." => thread
                                .and_then(|thread| thread.messages.last())
                                .filter(|message| message.role == Role::Agent)
                                .and_then(|message| crate::notifications::preview(&message.body)),
                            _ => None,
                        };
                        let title = thread.map_or_else(|| "Kiln".to_string(), |thread| thread.title.clone());
                        crate::notifications::show(title, reply.unwrap_or_else(|| generic.to_string()));
                    }
                    // Text within an unfinished word changes nothing on screen.
                    if delta && shown(this) == before
                        && waiting == this.turns.get(&id).and_then(|turn| turn.recovery.label()) {
                        return;
                    }
                    if done {
                        this.save();
                        // The turn may have switched branches.
                        this.refresh(cx);
                    }
                    match move_request {
                        Some(ThreadMove::Worktree(request)) => {
                            let fetch = this.store.settings.fetch == Fetch::Always;
                            this.move_to_worktree(id, Some(request), fetch, cx);
                        }
                        Some(ThreadMove::Switch(request)) => {
                            this.switch_context(id, request, true, cx);
                        }
                        Some(ThreadMove::Project(request)) => this.create_thread_project(id, request, cx),
                        None if done && !this.auto_compact(id, cx) && !this.send_queued(id, cx) && this.selected != Some(id) => {
                            // The result waits for the user in a thread out of view.
                            if let Some(thread) = this.store.thread_mut(id) {
                                thread.unread = true;
                                this.save();
                            }
                        }
                        None => {}
                    }
                    cx.notify();
                });
                if done {
                    break;
                }
            }
        })
        .detach();
    }

    /// Make a project for this thread and continue its request in the new checkout.
    fn create_thread_project(&mut self, id: u64, request: ProjectRequest, cx: &mut Context<Self>) {
        if self.store.project_of(id).is_some() {
            return;
        }
        let root = self.store.settings.new_project_root.clone();
        let Some(thread) = self.store.thread_mut(id) else { return };
        let Some(message) = thread.messages.iter().rev().find(|m| m.role == Role::User) else { return };
        let prompt = Prompt { body: message.body.clone(), attachments: message.attachments.clone(), quotes: message.quotes.clone() };
        thread.status = Status::Running;
        let choose_folder = root.is_none().then(|| cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Project Folder".into()),
        }));
        cx.spawn(async move |this, cx| {
            let root = match choose_folder {
                Some(chooser) => match chooser.await {
                    Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                    Ok(Err(error)) => Err(format!("Could not open the folder picker: {error}")),
                    Err(_) => Ok(None),
                },
                None => Ok(root),
            };
            let created = match root {
                Ok(Some(root)) => cx.background_executor().spawn(async move {
                    worktree::init_project(&root, &request.name)
                        .map(Some)
                        .map_err(|error| format!("Could not create the project: {error}"))
                }).await,
                other => other,
            };
            let _ = this.update(cx, |this, cx| {
                match created {
                    Ok(Some(dir)) => {
                        if !this.store.attach_to_project(id, &dir) {
                            return;
                        }
                        let Some(thread) = this.store.thread_mut(id) else { return };
                        thread.messages.push(Message::notice(format!("Created project at {}", dir.display())));
                        this.save();
                        this.refresh(cx);
                        if this.selected == Some(id) {
                            this.suggest_files(cx);
                        }
                        this.start_turn(id, prompt, cx);
                    }
                    result => {
                        let Some(thread) = this.store.thread_mut(id) else { return };
                        let (status, note) = match result {
                            Err(error) => (Status::NeedsInput, error),
                            _ => (Status::Idle, "Project creation canceled.".into()),
                        };
                        thread.status = status;
                        thread.unread = this.selected != Some(id);
                        thread.messages.push(Message::notice(note));
                        this.save();
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn switch_context(
        &mut self, id: u64, request: checkout::SwitchRequest, resume: bool, cx: &mut Context<Self>,
    ) {
        let result = (|| {
            let project = self.store.projects.iter().find(|p| p.dir == request.project)
                .ok_or("The target project is not registered in Kiln.")?;
            let thread = self.store.thread(id).ok_or("The thread no longer exists.")?;
            if thread.status == Status::Running { return Err("The thread is still running."); }
            let old = self.store.checkout_dir_of(id).unwrap_or_else(|| self.scratch_dir(id));
            let checkout = if let Some(path) = &request.worktree {
                // Validate membership through Git, including worktrees created outside Kiln.
                let trees = worktree::list_all(&project.dir).map_err(|_| "Could not list project worktrees.")?;
                let path = path.canonicalize().map_err(|_| "The worktree is missing.")?;
                let tree = trees.into_iter().find(|t| t.path == path)
                    .ok_or("The directory is not a worktree of the target project.")?;
                let branch = tree.branch.unwrap_or_else(|| "detached".into());
                Checkout::Worktree { path, base: branch.clone(), branch }
            } else { Checkout::Project };
            let target = checkout.dir(&project.dir).to_path_buf();
            if !target.is_dir() { return Err("The target directory is missing."); }
            if old == target { return Ok(None); }
            let branch = project::branch(&target).unwrap_or_else(|| "outside Git".into());
            let prompt = thread.messages.iter().rev().find(|m| m.role == Role::User)
                .map(|m| Prompt { body: m.body.clone(), attachments: m.attachments.clone(), quotes: m.quotes.clone() });
            if !self.store.switch_project(id, &request.project) { return Err("Could not move the thread."); }
            let thread = self.store.thread_mut(id).unwrap();
            thread.move_to(checkout);
            thread.messages.push(Message::notice(format!(
                "Switched context from {} to {} ({}).", old.display(), target.display(), branch
            )));
            thread.touch(now());
            Ok(prompt)
        })();
        match result {
            Ok(prompt) => {
                self.save();
                self.refresh(cx);
                if resume {
                    if let Some(prompt) = prompt { self.start_turn(id, prompt, cx); }
                }
            }
            Err(error) => {
                if let Some(thread) = self.store.thread_mut(id) {
                    thread.messages.push(Message::notice(format!("Could not switch context: {error}")));
                    thread.status = Status::NeedsInput;
                }
                self.save();
                cx.notify();
            }
        }
    }

    /// Give the thread a new worktree of its project and run later turns there.
    /// The user's worktrees start from the latest main branch. The agent's
    /// `request` chooses its own start, and its request continues at once.
    /// `fetch` fetches `origin` first.
    pub(crate) fn move_to_worktree(
        &mut self,
        id: u64,
        request: Option<MoveRequest>,
        fetch: bool,
        cx: &mut Context<Self>,
    ) {
        let Some((p, t)) = self.store.locate(id) else { return };
        let project = &self.store.projects[p];
        let thread = &project.threads[t];
        if thread.status == Status::Running {
            return;
        }
        let resume = request.is_some();
        let request = request.unwrap_or_else(|| MoveRequest {
            commit_type: Some(DEFAULT_COMMIT_TYPE.into()),
            ..MoveRequest::default()
        });
        let prefix = self.store.settings.branch_prefix.resolve(request.commit_type.as_deref());
        let plan = worktree::Plan {
            branch: checkout::branch_name(&prefix, &request.name, &thread.title),
            base: match request.base.filter(|base| !base.trim().is_empty()) {
                Some(base) => worktree::Base::Ref(base),
                None if resume => worktree::Base::Head,
                None => worktree::Base::Main,
            },
            carry_changes: request.carry_changes,
            fetch,
        };
        let repo = project.dir.clone();
        let root = self.worktree_root(&project.name);
        // Nothing else may start in the thread while its checkout is made.
        self.store.projects[p].threads[t].status = Status::Running;
        cx.notify();
        let create = cx.background_executor()
            .spawn(async move { worktree::create(&repo, &root, &plan) });
        cx.spawn(async move |this, cx| {
            let created = create.await;
            let _ = this.update(cx, |this, cx| {
                let Some(thread) = this.store.thread_mut(id) else { return };
                thread.touch(now());
                thread.status = Status::Idle;
                let locally_created = !resume && created.is_ok();
                let mut next = None;
                match created {
                    Ok(created) => {
                        let mut note = String::new();
                        if let Checkout::Worktree { branch, base, .. } = &created.checkout {
                            note = format!("Moved to a new worktree on {branch}, from {base}.");
                        }
                        let carried = match created.carried {
                            Some(Ok(0)) => Some("There were no uncommitted changes to carry over.".to_string()),
                            Some(Ok(n)) => Some(format!(
                                "Copied the uncommitted changes in {n} {} here; the project checkout still has them.",
                                if n == 1 { "file" } else { "files" }
                            )),
                            Some(Err(e)) => Some(format!(
                                "Could not carry over the uncommitted changes, so the worktree starts clean: {e}"
                            )),
                            None => None,
                        };
                        let fetched = match created.fetched {
                            Some(Ok(())) => Some("Fetched origin first.".to_string()),
                            Some(Err(e)) => Some(format!(
                                "Could not fetch origin, so it starts from what was fetched before: {e}"
                            )),
                            None => None,
                        };
                        for line in [&fetched, &carried].into_iter().flatten() {
                            note = format!("{note}\n{line}");
                        }
                        thread.messages.push(Message::notice(note));
                        thread.move_to(created.checkout);
                        next = resume
                            .then(|| thread.messages.iter().rev().find(|m| m.role == Role::User))
                            .flatten()
                            .map(|m| Prompt {
                                body: match &carried {
                                    Some(carried) => format!("<kiln-context>\n{carried}\n</kiln-context>\n\n{}", m.body),
                                    None => m.body.clone(),
                                },
                                attachments: m.attachments.clone(),
                                quotes: m.quotes.clone(),
                            });
                    }
                    Err(e) => {
                        if resume {
                            thread.status = Status::NeedsInput;
                        }
                        thread.messages.push(Message::notice(format!(
                            "Could not create a worktree: {e}"
                        )));
                    }
                }
                this.save();
                this.refresh(cx);
                if locally_created {
                    this.setup_created_checkout(id, cx);
                }
                if let Some(prompt) = next {
                    this.start_turn(id, prompt, cx);
                }
            });
        })
        .detach();
    }

    /// Run the thread's later turns in the project checkout again. Its
    /// worktree stays where it is.
    pub(crate) fn return_to_project(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        let Checkout::Worktree { path, .. } = &thread.checkout else { return };
        if thread.status == Status::Running {
            return;
        }
        let note = format!("Back in the project checkout. The worktree stays at:\n{}", path.display());
        thread.messages.push(Message::notice(note));
        thread.move_to(Checkout::Project);
        thread.touch(now());
        self.save();
        self.refresh(cx);
    }

    /// Remove the thread's worktree, which Git allows only while it holds no
    /// uncommitted or untracked work, and go back to the project checkout. The
    /// branch is kept.
    pub(crate) fn remove_worktree(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(repo) = self.store.project_dir_of(id) else { return };
        let Some(thread) = self.store.thread(id) else { return };
        let Checkout::Worktree { path, branch, .. } = thread.checkout.clone() else { return };
        if thread.status == Status::Running {
            return;
        }
        if !self.begin_project_command_cleanup(&path, cx) {
            self.setup_notice(id, "Stop the project commands in this worktree before removing it.".into(), false, cx);
            return;
        }
        self.store.thread_mut(id).unwrap().status = Status::Running;
        cx.notify();
        let at = path.clone();
        let remove = cx.background_executor().spawn(async move { worktree::remove(&repo, &at) });
        cx.spawn(async move |this, cx| {
            let removed = remove.await;
            let _ = this.update(cx, |this, cx| {
                this.finish_project_command_cleanup(&path, removed.is_ok());
                let Some(thread) = this.store.thread_mut(id) else { return };
                thread.status = Status::Idle;
                thread.touch(now());
                let note = match removed {
                    Ok(()) => {
                        thread.move_to(Checkout::Project);
                        format!(
                            "Removed the worktree at {}. The branch {branch} is kept, and the \
                             thread runs in the project checkout again.",
                            path.display()
                        )
                    }
                    Err(e) => format!(
                        "Could not remove the worktree: {e}\nKiln never removes a worktree that \
                         holds uncommitted or untracked work."
                    ),
                };
                thread.messages.push(Message::notice(note));
                this.save();
                this.refresh(cx);
            });
        })
        .detach();
    }

    /// Fold one event of a running turn into its thread.
    fn apply(&mut self, id: u64, ev: AgentEvent, permission_mode: PermissionMode) {
        if let AgentEvent::Commands(commands) = ev {
            self.provider_commands(id, commands);
            return;
        }
        let root = if matches!(ev, AgentEvent::Text(_)) {
            self.checkout_dir(id)
        } else {
            None
        };
        if matches!(ev, AgentEvent::Text(_) | AgentEvent::TextDelta(_) | AgentEvent::Tool { .. }
            | AgentEvent::ApprovalRequested(_) | AgentEvent::Compacting | AgentEvent::Compacted { .. }) {
            if let Some(turn) = self.turns.get_mut(&id) {
                turn.recovery.progress();
                turn.idle = false;
            }
        }
        let projectless = matches!(ev, AgentEvent::Text(_)) && self.store.project_of(id).is_none();
        let Some(thread) = self.store.thread_mut(id) else { return };
        match ev {
            AgentEvent::QueuedSteer(result) => self.finish_queued_steer(id, result),
            AgentEvent::Session(id) => {
                thread.session_id = Some(id);
                thread.handoff = false;
                thread.fork_from = None;
                thread.inherited.clear();
            }
            AgentEvent::Model(model) => thread.reported_model = Some(model),
            AgentEvent::Models(choices) => {
                if thread.agent == Agent::Antigravity
                    && !choices.is_empty()
                    && !matches!(self.antigravity_models, Some(Ok(_)))
                {
                    self.antigravity_models = Some(Ok(choices.clone()));
                }
                thread.choices = choices;
            }
            AgentEvent::Options(options) => thread.options = options,
            AgentEvent::PermissionMode(mode) => {
                if mode != permission_mode {
                    thread.messages.push(Message::notice(format!(
                        "{} is using {} permissions instead of {}.",
                        thread.agent.name(), permission_label(mode), permission_label(permission_mode)
                    )));
                }
            }
            AgentEvent::Text(text) => {
                let (text, title) = title::take_title(&text);
                if let Some(title) = title {
                    thread.name_by_agent(title);
                }
                let (text, switch) = checkout::take_switch_request(&text);
                let (text, request) = if let Some(request) = switch {
                    (text, Some(ThreadMove::Switch(request)))
                } else if projectless {
                    let (text, request) = checkout::take_project_request(&text);
                    (text, request.map(ThreadMove::Project))
                } else if thread.checkout == Checkout::Project {
                    let (text, request) = checkout::take_move_request(&text);
                    (text, request.map(ThreadMove::Worktree))
                } else {
                    (text, None)
                };
                // Nothing may be edited here once the agent chose to move.
                if let (Some(request), Some(turn)) = (request, self.turns.get_mut(&id)) {
                    turn.move_request.get_or_insert(request);
                    turn.approvals.clear();
                    questions::sync(turn);
                    turn.stop();
                }
                if !text.is_empty() {
                    let mut message = Message::agent(text).at(now());
                    message.checkout_dir = root;
                    thread.messages.push(message);
                }
                // The whole message replaces what streamed of it.
                if let Some(turn) = self.turns.get_mut(&id) {
                    turn.stream = Stream::default();
                    turn.produced = true;
                }
                self.remeasure_activity(id);
            }
            AgentEvent::Goal(goal) => thread.apply_goal(goal, now()),
            AgentEvent::Image(image) => {
                let mut message = Message::agent("").at(now());
                message.attachments.push(image);
                thread.messages.push(message);
            }
            AgentEvent::ImageFile(_) => {
                thread.messages.push(Message::notice("The generated image is unavailable."));
            }
            AgentEvent::Visualization(_) => unreachable!("visualizations render before applying events"),
            AgentEvent::TextDelta(delta) => {
                let Some(turn) = self.turns.get_mut(&id) else { return };
                let stream = &mut turn.stream;
                stream.text.push_str(&delta);
                let shown = transcript::stream_shown(&stream.text);
                if shown != stream.shown {
                    stream.shown = shown;
                    stream.blocks = None;
                    self.remeasure_activity(id);
                }
            }
            AgentEvent::Tool { name, input, command_bytes, id: call } => {
                let mut message = Message::tool_call(name, input);
                message.command_bytes = command_bytes;
                message.tool_id = call;
                thread.messages.push(message);
                if let Some(turn) = self.turns.get_mut(&id) {
                    turn.produced = true;
                }
            }
            AgentEvent::ToolFailed(call) => {
                if let Some(message) = thread.messages.iter_mut().rev().find(|m| m.tool_id.as_deref() == Some(&call)) {
                    message.failed = true;
                }
            }
            AgentEvent::Notice(text) => thread.messages.push(Message::notice(text)),
            AgentEvent::Reconnecting => {
                if let Some(turn) = self.turns.get_mut(&id) { turn.recovery.reconnecting(); }
            }
            AgentEvent::Compacting => {
                if let Some(turn) = self.turns.get_mut(&id) {
                    turn.compacting = true;
                }
            }
            AgentEvent::Compacted { auto, before, after } => {
                let auto = auto || self.auto_compacting.contains(&id);
                let mut note = String::from(if auto { "Context compacted automatically" } else { "Context compacted" });
                match (before, after) {
                    (Some(before), Some(after)) => note.push_str(&format!(
                        " · {} → {} tokens", transcript::tokens(before), transcript::tokens(after),
                    )),
                    (Some(before), None) => note.push_str(&format!(" · {} tokens summarized", transcript::tokens(before))),
                    _ => {}
                }
                thread.messages.push(Message::compaction(note).at(now()));
                // The old count is gone; the provider reports the new one.
                thread.context = None;
                if let Some(turn) = self.turns.get_mut(&id) {
                    turn.compacting = false;
                }
            }
            AgentEvent::Context(usage) => thread.context = Some(usage),
            // Taken above, as they belong to the checkout rather than the thread.
            AgentEvent::Commands(_) => {}
            AgentEvent::Background { tasks, idle } => {
                if let Some(turn) = self.turns.get_mut(&id) {
                    let mut tasks = tasks;
                    // Output read from a file stays until the next read.
                    for task in tasks.iter_mut().filter(|task| task.output.is_empty()) {
                        if let Some(old) = turn.background.iter().find(|old| old.id == task.id) {
                            task.output.clone_from(&old.output);
                        }
                    }
                    turn.background = tasks;
                    turn.idle = idle;
                }
                self.remeasure_activity(id);
            }
            AgentEvent::ApprovalRequested(request) => {
                if let Some(turn) = self.turns.get_mut(&id).filter(|turn| !turn.process.stop_requested()) {
                    if policy::granted(&thread.policy, &thread.grants, &request.tool, &request.needs) {
                        thread.messages.push(Message::notice(answer_note(&turn.client, &request, true, true)));
                    } else {
                        turn.approvals.push(request);
                        questions::sync(turn);
                    }
                }
            }
            AgentEvent::ApprovalResolved(request) => {
                if let Some(turn) = self.turns.get_mut(&id) {
                    turn.approvals.retain(|approval| approval.id != request);
                    questions::sync(turn);
                }
            }
            AgentEvent::Done { error } => {
                log::debug!("thread {id}: turn done, error: {error:?}");
                thread.touch(now());
                if let Some(e) = error {
                    thread.status = Status::NeedsInput;
                    if let Some(mut limit) = kiln_core::usage::SubscriptionLimit::from_error(thread.agent, &e) {
                        limit.resets_at = kiln_core::usage::SubscriptionLimit::reset_after(&e).map(|secs| now() + secs);
                        thread.subscription_limits.retain(|prior| prior.agent != limit.agent);
                        thread.subscription_limits.push(limit);
                    }
                    thread.messages.push(Message::notice(format!("Error: {e}")));
                    thread.pause_goal_after_stop(now());
                } else {
                    thread.subscription_limits.retain(|limit| limit.agent != thread.agent);
                    thread.status = Status::Idle;
                }
                thread.hand_off_without_session();
            }
            AgentEvent::Stopped => {
                log::debug!("thread {id}: turn stopped");
                thread.touch(now());
                thread.stop_turn();
                thread.pause_goal_after_stop(now());
                thread.hand_off_without_session();
            }
        }
    }

    /// Have the list measure the live row of thread `id` again, as its height changed.
    fn remeasure_activity(&mut self, id: u64) {
        if let Some(view) = self.views.get(&id).filter(|view| view.entries.ends_with(&[Entry::LiveReply, Entry::Activity])) {
            let row = view.entries.len() - 2;
            view.list.remeasure_items(row..view.entries.len());
        }
    }

    pub(crate) fn has_live_approval(&self, id: u64) -> bool {
        self.turns.get(&id).is_some_and(|turn| {
            !turn.approvals.is_empty() && !turn.process.stop_requested()
        })
    }

    pub(crate) fn is_stopping(&self, id: u64) -> bool {
        self.turns.get(&id).is_some_and(|turn| turn.process.stop_requested())
    }

    fn decide(
        &mut self,
        id: u64,
        started: Instant,
        request_id: &ApprovalId,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        let Some(turn) = self.turns.get_mut(&id) else { return };
        if turn.started != started || turn.process.stop_requested() {
            return;
        }
        let Some(index) = turn.approvals.iter().position(|request| &request.id == request_id) else { return };
        let Some(thread) = self.store.thread_mut(id) else { return };
        let request = turn.approvals.remove(index);
        let allow = answer != Answer::Deny;
        thread.touch(now());
        thread.messages.push(Message::notice(answer_note(&turn.client, &request, allow, false)));
        if answer == Answer::Always {
            for grant in policy::grants_for(&thread.policy, &request.tool, &request.needs) {
                if !thread.grants.contains(&grant) {
                    thread.grants.push(grant);
                }
            }
            // Requests already waiting that the new grant covers go ahead too.
            let (covered, waiting) = std::mem::take(&mut turn.approvals).into_iter().partition(|waiting: &ApprovalRequest| {
                policy::granted(&thread.policy, &thread.grants, &waiting.tool, &waiting.needs)
            });
            turn.approvals = waiting;
            for request in covered {
                thread.messages.push(Message::notice(answer_note(&turn.client, &request, true, true)));
            }
            questions::sync(turn);
        }
        self.save();
        cx.notify();
    }

    /// Withdraw a standing approval; requests it covered ask again.
    pub(crate) fn revoke_grant(&mut self, id: u64, grant: &policy::Grant, cx: &mut Context<Self>) {
        let Some(thread) = self.store.thread_mut(id) else { return };
        thread.grants.retain(|kept| kept != grant);
        self.save();
        cx.notify();
    }

    fn approval_cards(&self, id: u64, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let mut col = div().id("approvals").flex().flex_col().flex_shrink_0()
            .gap_2().px_6().max_h(px(240.)).overflow_y_scroll();
        let Some(turn) = self.turns.get(&id).filter(|_| self.has_live_approval(id)) else {
            return col;
        };
        for (i, request) in turn.approvals.iter().enumerate().filter(|(_, request)| request.questions.is_empty()) {
            let button = |id: String, label: &'static str, primary: bool| {
                div().id(SharedString::from(id)).px_3().py_1().rounded_md().text_xs()
                    .font_weight(FontWeight::MEDIUM).cursor_pointer()
                    .when(primary, |d| d.bg(theme.accent).text_color(theme.on_accent))
                    .when(!primary, |d| d.bg(theme.selected).text_color(theme.text))
                    .hover(|h| h.opacity(0.85))
                    .child(label)
            };
            let (started, allow_id, deny_id) = (turn.started, request.id.clone(), request.id.clone());
            let always_id = request.id.clone();
            let grants = self.store.thread(id)
                .map(|thread| policy::grants_for(&thread.policy, &request.tool, &request.needs))
                .unwrap_or_default();
            let always = (!grants.is_empty()).then(|| {
                let reach = grants.iter().map(|grant| grant.capability.label()).collect::<Vec<_>>().join(" and ");
                button(format!("always{i}"), "Always allow", false)
                    .tooltip(tip(format!("Let {} use {reach} for the rest of this thread", request.tool), theme))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.decide(id, started, &always_id, Answer::Always, cx);
                    }))
            });
            col = col.child(centered(
                div().flex().items_start().gap_2().w_full()
                    .p_3().mb_2().rounded(px(12.)).bg(theme.card)
                    .border_1().border_color(theme.warn).shadow_sm()
                    .child(
                        div().flex().flex_col().flex_1().min_w_0().gap_1()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.warn)
                                .child(format!("{} needs approval", request.tool)))
                            .child(div().font_family(MONO).text_xs().text_color(theme.text)
                                .child(request.summary.clone())),
                    )
                    .child(button(format!("deny{i}"), "Deny", false)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.decide(id, started, &deny_id, Answer::Deny, cx);
                        })))
                    .children(always)
                    .child(button(format!("allow{i}"), "Allow", true)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.decide(id, started, &allow_id, Answer::Once, cx);
                        }))),
            ).flex_shrink_0());
        }
        col
    }

    pub(crate) fn toggle_menu(&mut self, menu: Menu, cx: &mut Context<Self>) {
        if matches!(menu, Menu::Model { .. } | Menu::CommitModel { .. }) {
            self.reset_model_scroll();
        }
        self.menu = (self.menu != Some(menu)).then_some(menu);
        if let Some(Menu::Model { agent } | Menu::CommitModel { agent }) = self.menu {
            self.load_provider_models(agent, cx);
        }
        self.icon_rejected = false;
        cx.notify();
    }

    /// A see-through layer under an open menu. It catches clicks outside the
    /// menu, including on its button, so one click only closes the menu.
    pub(crate) fn backdrop(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let close = |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if matches!(this.menu.take(), Some(Menu::CommitModel { .. })) {
                this.focus_settings(window, cx);
            }
            // The menu that held the keyboard is going away.
            if this.menu_focus.is_focused(window) {
                window.focus(&this.input.focus_handle(cx), cx);
            }
            cx.notify();
        };
        let layer = div().id("menu-backdrop").w(viewport.width).h(viewport.height).occlude()
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| close(this, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, window, cx| close(this, window, cx)));
        deferred(
            anchored().position_mode(AnchoredPositionMode::Window).position(point(px(0.), px(0.)))
                .child(layer),
        )
        .with_priority(1)
    }

    pub(crate) fn menu_surface(&self, id: &'static str) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        div().id(id).flex().flex_col().p_1().rounded(px(10.)).bg(theme.card)
            .border_1().border_color(theme.border).shadow_lg().occlude()
    }

    pub(crate) fn menu_panel(&self, id: &'static str, title: impl Into<SharedString>) -> gpui::Stateful<gpui::Div> {
        self.menu_surface(id).w(px(220.))
            .child(div().flex_shrink_0().px_2().pt_1().pb_1p5().text_xs().font_weight(FontWeight::SEMIBOLD)
                .text_color(self.theme.muted).child(title.into()))
    }

    pub(crate) fn menu_item(
        &self,
        id: impl Into<SharedString>,
        icon: Option<Agent>,
        label: impl Into<SharedString>,
        hint: Option<&'static str>,
        active: bool,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        div().id(id.into()).flex().items_center().gap_2().h(px(MENU_ROW_HEIGHT)).px_2().rounded_md().text_sm()
            .text_color(theme.text).cursor_pointer().hover(|h| h.bg(theme.hover))
            .when_some(icon, |d, agent| d.child(agent_icon(agent, 14., theme.text)))
            .child(div().flex_1().child(label.into()))
            .when_some(hint, |d, hint| {
                d.child(div().text_xs().text_color(theme.muted).child(hint))
            })
            .child(div().w(px(12.)).text_xs().text_color(theme.accent)
                .child(if active { "✓" } else { "" }))
    }

    /// Drags the window. On Windows the system handles a double click; elsewhere
    /// the custom title bar uses desktop zoom rather than macOS fullscreen.
    pub(super) fn titlebar() -> gpui::Div {
        let bar = div().window_control_area(gpui::WindowControlArea::Drag);
        if cfg!(target_os = "windows") {
            return bar;
        }
        bar.on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.zoom_window();
            }
        })
    }

    fn toolbar(&self, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let project = self.store.project_of(thread.id);
        Self::titlebar().flex().flex_shrink_0().items_center().gap_3().px_5().h(px(TOOLBAR))
            .map(|d| if self.panel_shown(thread.id, window) { d.pr(px(12.)) } else { d.pr(px(12. + window_controls::INSET)) })
            .border_b_1().border_color(theme.border)
            .child(
                div().flex().flex_col().flex_1().min_w_0()
                    .child(div().truncate().text_sm().font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.text).child(thread.title.clone()))
                    .when(project.is_none(), |d| {
                        d.when(thread.can_change_agent(), |d| d.child(div().occlude().child(self.project_picker(None, thread, window, cx))))
                            .when(!thread.can_change_agent(), |d| d.child(div().text_xs().text_color(theme.muted).child(sidebar::NO_PROJECT)))
                    })
                    .when_some(project, |d, project| {
                        d.child(div().occlude().flex().min_w_0().items_center().gap_1()
                            .child(self.project_picker(Some(project), thread, window, cx))
                            .children(self.checkout_picker(project, thread, window, cx)))
                    }),
            )
            .child(div().occlude().child(self.corner_buttons(thread, window, cx)))
    }

    fn thread(&self, id: u64, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        self.thread_view(id, None, window, cx)
    }

    /// A thread's conversation and composer. The main pane tops it with the
    /// thread's toolbar; a side chat in the panel brings its own `header`.
    pub(super) fn thread_view(
        &self,
        id: u64,
        header: Option<gpui::AnyElement>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(thread) = self.store.thread(id) else {
            return self.home(cx).into_any_element();
        };
        let main = header.is_none();
        // One composer serves both panes; the pane without it shows its draft.
        let active = self.selected == Some(id);
        let this = cx.entity();
        let Some(view) = self.views.get(&id) else { return div().into_any_element() };
        let selection = view.selection.clone();
        let messages = list(view.list.clone(), move |row, window, cx| {
            this.update(cx, |this, cx| this.entry(id, row, window, cx))
        })
        .flex_1()
        .min_h_0()
        .py(px(TRANSCRIPT_PADDING));
        div().flex().flex_col().flex_1().min_w_0().h_full().bg(self.theme.window)
            .key_context("Thread")
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.focus_pane(id, window, cx)))
            // The composer's command menu takes the arrow keys and Enter while it is open.
            .capture_action(cx.listener(|this, _: &text_input::Up, window, cx| {
                if this.move_command_row(false, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_input::Down, window, cx| {
                if this.move_command_row(true, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &text_input::Submit, window, cx| {
                if this.accept_command_row(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &crate::commands::SteerOldestQueued, _, cx| {
                this.steer_oldest_queued(cx);
            }))
            .child(match header {
                Some(header) => header,
                None => self.toolbar(thread, window, cx).into_any_element(),
            })
            .child(div().relative().flex().flex_col().flex_1().min_h_0()
                .track_focus(&selection.focus)
                .key_context("Transcript")
                .on_action({
                    let selection = selection.clone();
                    cx.listener(move |this, _: &crate::transcript::selection::FocusCite, window, cx| this.focus_cite(&selection, window, cx))
                })
                .on_action(move |_: &text_input::Copy, _, cx| selection.copy(cx))
                .child(messages)
                .when(main, |d| d.child(div().absolute().top_3().right_3().bottom_3().flex().flex_col().items_end().gap_2()
                    .children(self.find_bar(cx))
                    .children(self.floating_details(thread, cx)))))
            .when(active, |d| d.child(self.question_card(id, cx)))
            .child(self.approval_cards(id, cx))
            .child(self.goal_panel(thread, cx))
            .child(self.queue_panel(thread, cx))
            .child(if active {
                self.composer(thread, window, cx).into_any_element()
            } else {
                self.idle_composer(thread).into_any_element()
            })
            .children(self.project_command_drawer(id, window, cx).or_else(|| self.terminal_drawer(id, window, cx)))
            .into_any_element()
    }
}

pub(crate) fn permission_label(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Manual => "Manual",
        PermissionMode::Auto => "Auto",
        PermissionMode::FullAccess => "Full access",
    }
}

/// Center `child` in the conversation column.
///
/// It has to be a row: that settles the capped width before the height is
/// measured. Centering from a column measures wrapped text at the uncapped
/// width, so it comes out lines short and the next element overlaps it.
fn centered(child: impl IntoElement) -> gpui::Div {
    div().flex().justify_center().w_full()
        .child(div().flex_1().min_w_0().max_w(px(COLUMN)).child(child))
}

/// The provider's mark at the size of the surrounding text.
pub(crate) fn agent_icon(agent: Agent, size: f32, foreground: gpui::Rgba) -> gpui::AnyElement {
    match agent {
        Agent::Claude => svg().path(assets::CLAUDE).flex_shrink_0().size(px(size))
            .text_color(rgb(0xd97757)).into_any_element(),
        Agent::Codex => svg().path(assets::OPENAI).flex_shrink_0().size(px(size))
            .text_color(foreground).into_any_element(),
        Agent::Antigravity => assets::gemini_icon(size).into_any_element(),
        Agent::OpenCode => svg().path(assets::OPENCODE).flex_shrink_0().size(px(size))
            .text_color(foreground).into_any_element(),
        Agent::Acp(_) => assets::icon(assets::Icon::Cpu, size).text_color(foreground).into_any_element(),
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::browser::hide(window);
        self.theme = Theme::new(
            window.appearance(), self.store.settings.appearance, self.store.settings.palette, self.theme.font,
        );
        if self.showing_remote || self.environments_open() || self.menu == Some(Menu::NewThread) {
            self.remote.update(cx, |remote, cx| remote.set_theme(self.theme, cx));
        }
        self.sync_terminals(window, cx);
        self.sync_project_commands();
        if window.focused(cx).is_none() {
            window.focus(&self.input.focus_handle(cx), cx);
        }
        let theme = self.theme;
        let selection = gpui::Rgba { a: 0.3, ..theme.accent };
        let checkout = self.selected.and_then(|id| self.checkout_dir(id));
        let scratch = self.selected.map(|id| self.scratch_dir(id));
        self.input.update(cx, |input, _| {
            input.set_reference_paths(checkout, scratch);
            input.spelling_theme = Some(theme);
        });
        self.update_project_command_terminals(cx);
        let project_input = self.project_actions.editor.iter().flat_map(|editor| [&editor.name, &editor.command, &editor.preview_url]);
        for input in [&self.input, &self.prefix_input, &self.commit_instructions_input, &self.palette_input, &self.answer_input, &self.model_search, &self.rename_input, &self.quote_input, &self.find.input].into_iter().chain(project_input).chain(self.acp.inputs()) {
            input.update(cx, |input, _| {
                input.colors = text_input::Colors {
                    text: theme.text.into(),
                    placeholder: theme.muted.into(),
                    caret: theme.accent.into(),
                    selection: selection.into(),
                    reference: file_reference::ChipColors {
                        text: theme.text.into(),
                        border: theme.accent.opacity(0.55).into(),
                    },
                }
            });
        }
        if self.changes.root != self.selected.and_then(|id| self.checkout_dir(id)) {
            self.refresh_changes(cx);
        }
        self.sync_transcripts(cx);
        self.refresh_find();
        self.sync_answer_input(cx);
        #[cfg(feature = "preview")]
        if let Some(content) = self.preview_content(window, cx) {
            return content;
        }
        let control_held = window.modifiers().control;
        // No root background: the macOS sidebar lets the blur through.
        let root = div().relative().flex().size_full().font_family(self.theme.font).text_color(self.theme.text)
            .track_focus(&self.focus)
            .on_modifiers_changed(cx.listener(move |_, ev: &gpui::ModifiersChangedEvent, _, cx| {
                if ev.modifiers.control != control_held {
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, ev, window, cx| this.on_key(ev, window, cx)));
        let root = self.panel_resizing(root, cx);
        let root = self.terminal_resizing(root, cx);
        self.command_handlers(root, cx)
            .child(self.sidebar(window, cx))
            .child(if self.showing_remote {
                self.remote_thread_view(cx).into_any_element()
            } else {
                match self.host() {
                    Some(id) => self.thread(id, window, cx),
                    None => self.home(cx).into_any_element(),
                }
            })
            .children((!self.showing_remote).then(|| self.host()).flatten()
                .and_then(|id| self.inspector(id, window, cx)))
            .children(self.delete_dialog(cx))
            .children(self.render_settings(window, cx))
            .children(self.render_palette(cx))
            .children(self.project_command_editor(cx))
            .children(self.project_command_review(cx))
            .children(self.render_image_lightbox(window, cx))
            .children(self.image_menu(window, cx))
            .children(self.save_notice())
            .children((!self.showing_remote).then(|| self.render_file_drop(cx)).flatten())
            .children(self.window_controls(window))
            .into_any_element()
    }
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn unsupported_state_disables_saving_and_explains_how_to_open_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        std::fs::write(&path, r#"{"version":999,"new_history":[]}"#).unwrap();
        let startup = Startup::load_from(path.clone());
        assert!(startup.state_path.is_none());
        let (_, detail) = startup.warning.unwrap();
        assert!(detail.contains("version 999"));
        assert!(detail.contains(path.to_str().unwrap()));
        assert!(detail.contains("a release that supports it"));
    }

    #[test]
    fn incompatible_state_shape_reports_the_preserved_file_and_recovery_steps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let bytes = br#"{"version":1,"store":{"projects":42}}"#;
        std::fs::write(&path, bytes).unwrap();
        let startup = Startup::load_from(path.clone());
        assert_eq!(startup.state_path.as_deref(), Some(path.as_path()));
        let (_, detail) = startup.warning.unwrap();
        let backup = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(&backup).unwrap(), bytes);
        assert!(detail.contains(backup.to_str().unwrap()));
        assert!(detail.contains("quit Kiln"));
        assert!(detail.contains("known-good backup"));
    }
}
