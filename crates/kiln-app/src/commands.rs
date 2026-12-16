//! Keyboard shortcuts, the application menu, and the command palette.
use crate::workspace::sidebar::{Row, ThreadLocation, NO_PROJECT};
use crate::workspace::{self, Workspace};
use gpui::{
    actions, div, prelude::*, px, relative, rgba, App, Context, FocusHandle, Focusable, KeyBinding,
    KeyDownEvent, Menu, MenuItem, OsAction, ScrollHandle, SharedString, Window,
};
use kiln_core::Status;

actions!(
    kiln,
    [
        Quit,
        Hide,
        Minimize,
        NewThread,
        NextThread,
        PreviousThread,
        FocusComposer,
        StopTurn,
        SteerOldestQueued,
        AddProject,
        OpenCommandPalette,
        PaletteUp,
        PaletteDown,
        PaletteToggleSettled,
        TogglePanel,
        NewBrowserTab,
        ThreadDetails,
        UndoThreadAction,
        FindInConversation,
        FindNext,
        ToggleTerminal,
        NewTerminal,
        SplitTerminal,
        SplitTerminalVertically,
        NextTerminal,
        PreviousTerminal,
        FindPrevious,
        PickModel,
        PickEffort,
        PickPermissions,
        PickCheckout,
        PickBranch,
        NewThreadWithoutProject,
        NavigateBack,
        NavigateForward,
        CloseTab,
        ReopenClosedTab,
        RenameThread,
        RegenerateTitle,
        GoToThread1,
        GoToThread2,
        GoToThread3,
        GoToThread4,
        GoToThread5,
        GoToThread6,
        GoToThread7,
        GoToThread8,
        GoToThread9,
        ProjectCommand1,
        ProjectCommand2,
        ProjectCommand3,
    ]
);

/// What a shortcut or a palette entry does.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Quit,
    Hide,
    Minimize,
    NewThread,
    NextThread,
    PreviousThread,
    FocusComposer,
    StopTurn,
    AddProject,
    OpenSettings,
    ShowUsage,
    GoTo,
    TogglePanel,
    ToggleTerminal,
    NewBrowserTab,
    ThreadDetails,
    RenameThread,
    Find,
    RegenerateTitle,
    PickModel,
    PickEffort,
    PickPermissions,
    PickCheckout,
    PickBranch,
    NewThreadWithoutProject,
    /// The thread at this place in the sidebar, counting from 0.
    GoToThread(usize),
    Back,
    Forward,
    CloseTab,
    ReopenClosedTab,
    SteerQueued,
}

/// A command as the palette lists it. `chord` is the shortcut after the
/// platform modifier, such as `shift-p`.
struct Entry {
    command: Command,
    label: &'static str,
    chord: Option<&'static str>,
}

const ENTRIES: &[Entry] = &[
    Entry { command: Command::GoTo, label: "Go to…", chord: None },
    Entry { command: Command::NewThread, label: "New thread", chord: Some("n") },
    Entry { command: Command::NewThreadWithoutProject, label: "New thread without a project", chord: Some("alt-n") },
    Entry { command: Command::NextThread, label: "Next thread", chord: Some("alt-down") },
    Entry { command: Command::PreviousThread, label: "Previous thread", chord: Some("alt-up") },
    Entry { command: Command::Back, label: "Back to the previous thread shown", chord: Some("[") },
    Entry { command: Command::Forward, label: "Forward to the next thread shown", chord: Some("]") },
    Entry { command: Command::FocusComposer, label: "Focus the composer", chord: Some("l") },
    Entry { command: Command::PickModel, label: "Choose model…", chord: Some("shift-m") },
    Entry { command: Command::PickEffort, label: "Choose reasoning effort…", chord: Some("shift-e") },
    Entry { command: Command::PickPermissions, label: "Choose permissions…", chord: Some("shift-a") },
    Entry { command: Command::PickCheckout, label: "Choose checkout or worktree…", chord: Some("shift-x") },
    Entry { command: Command::PickBranch, label: "Switch Git branch…", chord: Some("shift-b") },
    Entry { command: Command::SteerQueued, label: "Send the first queued message now", chord: Some("shift-enter") },
    Entry { command: Command::StopTurn, label: "Stop the running turn", chord: None },
    Entry { command: Command::AddProject, label: "Add project", chord: Some("o") },
    Entry { command: Command::ToggleTerminal, label: "Show or hide the terminal", chord: Some("j") },
    Entry { command: Command::TogglePanel, label: "Show or hide the side panel", chord: Some("b") },
    Entry { command: Command::NewBrowserTab, label: "New browser tab", chord: Some("t") },
    Entry { command: Command::CloseTab, label: "Close the panel tab", chord: Some("w") },
    Entry { command: Command::ReopenClosedTab, label: "Reopen the closed panel tab", chord: Some("shift-t") },
    Entry { command: Command::ThreadDetails, label: "Thread details", chord: Some("i") },
    Entry { command: Command::Find, label: "Find in conversation", chord: Some("f") },
    Entry { command: Command::RenameThread, label: "Rename thread", chord: None },
    Entry { command: Command::RegenerateTitle, label: "Regenerate thread title", chord: None },
    Entry { command: Command::OpenSettings, label: "Open settings", chord: Some(",") },
    Entry { command: Command::ShowUsage, label: "Show usage limits", chord: None },
    Entry { command: Command::Minimize, label: "Minimize window", chord: Some("m") },
    Entry { command: Command::Quit, label: "Quit Kiln", chord: Some("q") },
];

/// The shortcut text shown beside a command.
pub(crate) fn hint(chord: &str) -> String {
    let mac = cfg!(target_os = "macos");
    let mut text = String::from(if mac { "⌘" } else { "Ctrl+" });
    for part in chord.split('-') {
        text.push_str(match (part, mac) {
            ("shift", true) => "⇧",
            ("shift", false) => "Shift+",
            ("alt", true) => "⌥",
            ("alt", false) => "Alt+",
            ("up", _) => "↑",
            ("down", _) => "↓",
            ("enter", true) => "↩",
            ("enter", false) => "Enter",
            _ => "",
        });
        if !matches!(part, "shift" | "alt" | "up" | "down" | "enter") {
            text.push_str(&part.to_uppercase());
        }
    }
    text
}

pub fn bind_keys(cx: &mut App) {
    let modifier = if cfg!(target_os = "macos") { "cmd" } else { "ctrl" };
    // Bindings live for the whole run, so leaking their text once is harmless.
    let key = |chord: &str| -> &'static str { format!("{modifier}-{chord}").leak() };
    let outside_terminal = (!cfg!(target_os = "macos")).then_some("Workspace && !Terminal");
    cx.bind_keys([
        KeyBinding::new(key("q"), Quit, outside_terminal),
        KeyBinding::new(key("n"), NewThread, outside_terminal),
        KeyBinding::new(key("alt-down"), NextThread, None),
        KeyBinding::new(key("alt-up"), PreviousThread, None),
        KeyBinding::new("ctrl-tab", NextThread, None),
        KeyBinding::new("ctrl-shift-tab", PreviousThread, None),
        KeyBinding::new(key("l"), FocusComposer, outside_terminal),
        KeyBinding::new(key("o"), AddProject, outside_terminal),
        KeyBinding::new(key("shift-p"), OpenCommandPalette, outside_terminal),
        KeyBinding::new(key("k"), OpenCommandPalette, outside_terminal),
        KeyBinding::new(key("m"), Minimize, outside_terminal),
        KeyBinding::new(key("b"), TogglePanel, outside_terminal),
        KeyBinding::new(key("t"), NewBrowserTab, outside_terminal),
        KeyBinding::new(key("i"), ThreadDetails, outside_terminal),
        KeyBinding::new(key("shift-enter"), SteerOldestQueued, Some("Thread")),
        // A focused text field handles Undo first and can dispatch UndoThreadAction as a fallback.
        KeyBinding::new(key("z"), UndoThreadAction, Some("Workspace && !TextInput && !Terminal")),
        // Only in the thread, so a browser or terminal can keep its own find.
        KeyBinding::new(key("f"), FindInConversation, Some("Thread && !Terminal")),
        KeyBinding::new(key("g"), FindNext, Some("Thread && !Terminal")),
        KeyBinding::new(key("shift-g"), FindPrevious, Some("Thread && !Terminal")),
        KeyBinding::new(key("f"), FindInConversation, Some("DiffReview")),
        KeyBinding::new(key("g"), FindNext, Some("DiffReview")),
        KeyBinding::new(key("shift-g"), FindPrevious, Some("DiffReview")),
        KeyBinding::new(key("j"), ToggleTerminal, Some("Thread")),
        KeyBinding::new(key("n"), NewTerminal, Some("Terminal")),
        KeyBinding::new(key("d"), SplitTerminal, Some("Terminal")),
        KeyBinding::new(key("shift-d"), SplitTerminalVertically, Some("Terminal")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-]" } else { "ctrl-alt-]" }, NextTerminal, Some("Terminal")),
        KeyBinding::new(if cfg!(target_os = "macos") { "cmd-shift-[" } else { "ctrl-alt-[" }, PreviousTerminal, Some("Terminal")),
        KeyBinding::new(key("shift-m"), PickModel, outside_terminal),
        KeyBinding::new(key("shift-e"), PickEffort, outside_terminal),
        KeyBinding::new(key("shift-a"), PickPermissions, outside_terminal),
        KeyBinding::new(key("shift-x"), PickCheckout, outside_terminal),
        KeyBinding::new(key("shift-b"), PickBranch, outside_terminal),
        KeyBinding::new(key("alt-n"), NewThreadWithoutProject, outside_terminal),
        KeyBinding::new(key("["), NavigateBack, outside_terminal),
        KeyBinding::new(key("]"), NavigateForward, outside_terminal),
        KeyBinding::new(key("w"), CloseTab, None),
        KeyBinding::new(key("shift-t"), ReopenClosedTab, outside_terminal),
        KeyBinding::new(key("alt-1"), ProjectCommand1, outside_terminal),
        KeyBinding::new(key("alt-2"), ProjectCommand2, outside_terminal),
        KeyBinding::new(key("alt-3"), ProjectCommand3, outside_terminal),
        KeyBinding::new(key("1"), GoToThread1, outside_terminal),
        KeyBinding::new(key("2"), GoToThread2, outside_terminal),
        KeyBinding::new(key("3"), GoToThread3, outside_terminal),
        KeyBinding::new(key("4"), GoToThread4, outside_terminal),
        KeyBinding::new(key("5"), GoToThread5, outside_terminal),
        KeyBinding::new(key("6"), GoToThread6, outside_terminal),
        KeyBinding::new(key("7"), GoToThread7, outside_terminal),
        KeyBinding::new(key("8"), GoToThread8, outside_terminal),
        KeyBinding::new(key("9"), GoToThread9, outside_terminal),
        // Later than the text field's own bindings, so these win while it is focused.
        KeyBinding::new("up", PaletteUp, Some("Palette > TextInput")),
        KeyBinding::new("down", PaletteDown, Some("Palette > TextInput")),
        KeyBinding::new("ctrl-p", PaletteUp, Some("Palette > TextInput")),
        KeyBinding::new("ctrl-n", PaletteDown, Some("Palette > TextInput")),
        KeyBinding::new("ctrl-s", PaletteToggleSettled, Some("Palette > TextInput")),
        KeyBinding::new("shift-enter", FindPrevious, Some("FindBar > TextInput")),
        KeyBinding::new("shift-enter", FindPrevious, Some("DiffReview > TextInput")),
        KeyBinding::new("up", PaletteUp, Some("ModelPicker > TextInput")),
        KeyBinding::new("down", PaletteDown, Some("ModelPicker > TextInput")),
    ]);
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-h", Hide, None)]);
    }
    let (select_all, copy, paste) = if cfg!(target_os = "macos") {
        ("cmd-a", "cmd-c", "cmd-v")
    } else {
        ("ctrl-shift-a", "ctrl-shift-c", "ctrl-shift-v")
    };
    cx.bind_keys([
        KeyBinding::new(select_all, crate::text_input::SelectAll, Some("Terminal")),
        KeyBinding::new(copy, crate::text_input::Copy, Some("Terminal")),
        KeyBinding::new(paste, crate::text_input::Paste, Some("Terminal")),
        KeyBinding::new("shift-insert", crate::text_input::Paste, Some("Terminal")),
        KeyBinding::new("ctrl-insert", crate::text_input::Copy, Some("Terminal")),
    ]);
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_action(|_: &Hide, cx| cx.hide());
    // Closing the last window ends the app, so no process outlives its window.
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
}

/// The menu bar on macOS, which also lists the shortcuts.
pub fn set_menus(cx: &mut App) {
    if !cfg!(target_os = "macos") {
        return;
    }
    cx.set_menus([
        Menu::new("Kiln").items([
            MenuItem::action("Settings…", crate::settings::OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Hide Kiln", Hide),
            MenuItem::separator(),
            MenuItem::action("Quit Kiln", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Thread", NewThread),
            MenuItem::action("New Thread Without a Project", NewThreadWithoutProject),
            MenuItem::action("Add Project…", AddProject),
            MenuItem::separator(),
            MenuItem::action("Close Tab", CloseTab),
            MenuItem::action("Reopen Closed Panel Tab", ReopenClosedTab),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Cut", crate::text_input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", crate::text_input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", crate::text_input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", crate::text_input::SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Go").items([
            MenuItem::action("Command Palette…", OpenCommandPalette),
            MenuItem::separator(),
            MenuItem::action("Back", NavigateBack),
            MenuItem::action("Forward", NavigateForward),
            MenuItem::separator(),
            MenuItem::action("Next Thread", NextThread),
            MenuItem::action("Previous Thread", PreviousThread),
            MenuItem::action("Focus the Composer", FocusComposer),
            MenuItem::action("Toggle Terminal", ToggleTerminal),
        ]),
        Menu::new("Thread").items([
            MenuItem::action("Choose Model…", PickModel),
            MenuItem::action("Choose Reasoning Effort…", PickEffort),
            MenuItem::action("Choose Permissions…", PickPermissions),
            MenuItem::action("Choose Checkout or Worktree…", PickCheckout),
            MenuItem::action("Switch Git Branch…", PickBranch),
            MenuItem::separator(),
            MenuItem::action("Send the First Queued Message Now", SteerOldestQueued),
            MenuItem::action("Stop the Running Turn", StopTurn),
            MenuItem::separator(),
            MenuItem::action("Rename Thread", RenameThread),
            MenuItem::action("Regenerate Title", RegenerateTitle),
        ]),
        Menu::new("Window").items([MenuItem::action("Minimize", Minimize)]),
    ]);
}

/// A row of the palette.
#[derive(Clone)]
enum Choice {
    Command(Command),
    ProjectCommand(u64, String),
    AddProjectAction(u64, bool),
    Thread(ThreadLocation),
    Project(Option<usize>),
    AddProject,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteStep {
    Commands,
    Projects,
    Threads,
}

pub(crate) struct Palette {
    step: PaletteStep,
    show_settled: bool,
    previous_focus: Option<FocusHandle>,
    selected: usize,
    scroll: ScrollHandle,
}

impl Workspace {
    pub(crate) fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() || self.settings_modal.is_some() || self.image_lightbox.is_some() || self.project_command_modal_open() {
            return;
        }
        self.menu = None;
        self.palette_input.update(cx, |input, cx| input.clear(cx));
        self.palette = Some(Palette {
            step: PaletteStep::Commands,
            show_settled: false,
            previous_focus: window.focused(cx),
            selected: 0,
            scroll: ScrollHandle::new(),
        });
        window.focus(&self.palette_input.focus_handle(cx), cx);
        cx.notify();
    }

    pub(crate) fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(palette) = self.palette.take() {
            let focus = palette.previous_focus.unwrap_or_else(|| self.input.focus_handle(cx));
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    /// Run a command, unless a dialog is open that should keep the keyboard.
    pub(crate) fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::Quit => return self.quit(cx),
            Command::Hide => return cx.hide(),
            _ => {}
        }
        if self.settings_modal.is_some() || self.image_lightbox.is_some() || self.project_command_modal_open() {
            return;
        }
        if self.showing_remote && !self.command_available(command) {
            return;
        }
        self.close_palette(window, cx);
        match command {
            Command::Quit | Command::Hide => {}
            Command::Minimize => window.minimize_window(),
            Command::NewThread if self.showing_remote => self.toggle_menu(workspace::Menu::NewThread, cx),
            Command::NewThread => self.new_thread_here(window, cx),
            Command::GoTo => {
                self.open_palette(window, cx);
                self.set_palette_step(PaletteStep::Threads, cx);
            }
            Command::NextThread => self.step_thread(1, window, cx),
            Command::PreviousThread => self.step_thread(-1, window, cx),
            Command::FocusComposer if self.showing_remote => {
                self.remote.update(cx, |remote, cx| remote.focus(window, cx));
            }
            Command::FocusComposer => window.focus(&self.input.focus_handle(cx), cx),
            Command::StopTurn if self.showing_remote => {
                if let Some(ThreadLocation::Server(id)) = self.active_sidebar_thread(cx) {
                    self.remote.update(cx, |remote, cx| remote.turn_action(id, "stop", cx));
                }
            }
            Command::StopTurn => {
                if let Some(id) = self.selected {
                    self.stop(id, cx);
                }
            }
            Command::AddProject => self.add_project(cx),
            Command::OpenSettings => self.open_settings(window, cx),
            Command::ShowUsage => self.open_usage(window, cx),
            Command::TogglePanel => self.toggle_panel(cx),
            Command::ToggleTerminal => {
                if let Some(id) = self.focused_terminal(window, cx).map(|(id, _, _)| id).or(self.selected) {
                    self.toggle_terminal(id, window, cx);
                }
            }
            Command::NewBrowserTab => self.new_browser_tab(cx),
            Command::ThreadDetails => self.toggle_details(cx),
            Command::RenameThread => {
                if let Some(id) = self.selected {
                    self.start_rename(id, window, cx);
                }
            }
            Command::Find => self.open_find(window, cx),
            Command::RegenerateTitle => {
                if let Some(id) = self.selected {
                    self.regenerate_title(id, cx);
                }
            }
            Command::PickModel => {
                if let Some(thread) = self.selected.and_then(|id| self.store.thread(id)) {
                    let agent = thread.agent;
                    self.open_picker(workspace::Menu::Model { agent }, window, cx);
                }
            }
            Command::PickEffort => self.open_picker(workspace::Menu::Effort, window, cx),
            Command::PickPermissions => self.open_picker(workspace::Menu::Permissions, window, cx),
            Command::PickCheckout => self.open_picker(workspace::Menu::Checkout, window, cx),
            Command::PickBranch => self.open_picker(workspace::Menu::Branch, window, cx),
            Command::NewThreadWithoutProject => {
                self.new_thread(None, cx);
                window.focus(&self.input.focus_handle(cx), cx);
            }
            Command::GoToThread(index) => {
                if let Some(&thread) = self.sidebar_threads().get(index) {
                    self.open_sidebar_thread(thread, window, cx);
                }
            }
            Command::Back => self.navigate(true, cx),
            Command::Forward => self.navigate(false, cx),
            Command::CloseTab => {
                if !self.close_focused_project_command(window, cx) && !self.close_focused_terminal(window, cx) {
                    self.close_active_tab(window, cx);
                }
            }
            Command::ReopenClosedTab => self.reopen_closed_tab(cx),
            Command::SteerQueued => self.steer_oldest_queued(cx),
        }
    }

    /// Whether the palette offers `command` for what is shown now.
    fn command_available(&self, command: Command) -> bool {
        if self.showing_remote {
            return matches!(command,
                Command::Quit | Command::Hide | Command::Minimize | Command::NewThread
                | Command::NewThreadWithoutProject | Command::GoTo | Command::NextThread
                | Command::PreviousThread | Command::GoToThread(_) | Command::FocusComposer
                | Command::StopTurn | Command::AddProject | Command::OpenSettings | Command::ShowUsage
            );
        }
        let thread = self.selected.and_then(|id| self.store.thread(id));
        let running = thread.is_some_and(|t| t.status == Status::Running);
        match command {
            Command::StopTurn => running,
            Command::SteerQueued => running && thread.is_some_and(|t| !t.queue.is_empty()),
            Command::RenameThread | Command::RegenerateTitle | Command::PickModel | Command::PickEffort
            | Command::PickPermissions | Command::ThreadDetails | Command::NewBrowserTab
            | Command::TogglePanel => thread.is_some(),
            Command::PickCheckout | Command::PickBranch => {
                !running && self.selected.and_then(|id| self.store.checkout_dir_of(id))
                    .is_some_and(|dir| self.branches.contains_key(&dir))
            }
            Command::CloseTab => self.can_close_tab(),
            Command::ToggleTerminal => self.selected.is_some_and(|id| self.store.checkout_dir_of(id).is_some()),
            Command::ReopenClosedTab => self.can_reopen_tab(),
            _ => true,
        }
    }

    /// Stop what is running and leave. Dropping the workspace would do the same,
    /// but quitting does not wait for it.
    fn quit(&mut self, cx: &mut Context<Self>) {
        self.close_terminals(cx);
        self.pause_for_quit();
        self.save();
        cx.quit();
    }

    /// Start a thread alongside the shown one, or in the first project when
    /// nothing is selected.
    fn new_thread_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = match self.selected {
            Some(id) => self.store.locate(id).map(|(p, _)| p),
            None => (!self.store.projects.is_empty()).then_some(0),
        };
        self.new_thread(project, cx);
        window.focus(&self.input.focus_handle(cx), cx);
    }

    /// The threads in the sidebar, top to bottom.
    fn sidebar_threads(&self) -> Vec<ThreadLocation> {
        self.rows.iter().filter_map(|row| match row {
            Row::Thread { location, .. } => Some(*location),
            Row::Header { .. } => None,
        }).collect()
    }

    /// Show the thread `by` places down the sidebar, wrapping around.
    fn step_thread(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let threads = self.sidebar_threads();
        if threads.is_empty() {
            return;
        }
        let next = match self.active_sidebar_thread(cx).and_then(|thread| threads.iter().position(|&i| i == thread)) {
            Some(at) => (at as isize + by).rem_euclid(threads.len() as isize) as usize,
            None if by > 0 => 0,
            None => threads.len() - 1,
        };
        self.open_sidebar_thread(threads[next], window, cx);
    }

    fn set_palette_step(&mut self, step: PaletteStep, cx: &mut Context<Self>) {
        if let Some(palette) = &mut self.palette {
            palette.step = step;
            palette.selected = 0;
            palette.scroll.scroll_to_item(0);
        }
        self.palette_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    /// Search within the current step.
    fn palette_choices(&self, cx: &Context<Self>) -> Vec<(Choice, SharedString, Option<String>)> {
        let query = self.palette_input.read(cx).text().to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let matches = |label: &str| {
            let label = label.to_lowercase();
            words.iter().all(|word| label.contains(word))
        };
        let mut choices = Vec::new();
        let Some(palette) = &self.palette else { return choices };
        if palette.step == PaletteStep::Projects {
            if matches(NO_PROJECT) {
                choices.push((Choice::Project(None), NO_PROJECT.into(), None));
            }
            for (index, project) in self.store.projects.iter().enumerate() {
                if matches(&format!("{} {}", project.name, project.dir.display())) {
                    choices.push((Choice::Project(Some(index)), project.name.clone().into(), None));
                }
            }
            if matches("Add/create project…") {
                choices.push((Choice::AddProject, "Add/create project…".into(), None));
            }
            return choices;
        }
        if palette.step == PaletteStep::Commands {
            for entry in ENTRIES {
                if self.command_available(entry.command) && matches(entry.label) {
                    choices.push((
                        Choice::Command(entry.command),
                        entry.label.into(),
                        entry.chord.map(hint),
                    ));
                }
            }
            if let Some(id) = self.selected.filter(|id| !self.showing_remote && self.store.project_of(*id).is_some()) {
                for (label, app_default) in [("Add project action", false), ("Add app default action", true)] {
                    if matches(label) {
                        choices.push((Choice::AddProjectAction(id, app_default), label.into(), None));
                    }
                }
                for (name, shortcut) in self.project_command_choices(id) {
                    let label = format!("Project command · {name}");
                    if matches(&label) {
                        choices.push((Choice::ProjectCommand(id, name), label.into(), shortcut));
                    }
                }
            }
            for (index, location) in self.sidebar_threads().into_iter().take(9).enumerate() {
                let title = match location {
                    ThreadLocation::Local(id) => self.store.thread(id).map(|thread| &thread.title),
                    ThreadLocation::Server(id) => self.remote_threads.get(&id).map(|thread| &thread.title),
                };
                let Some(title) = title else { continue };
                let label = format!("Go to thread {}: {}", index + 1, title);
                if matches(&label) {
                    let chord = (index + 1).to_string();
                    choices.push((Choice::Command(Command::GoToThread(index)), label.into(), Some(hint(&chord))));
                }
            }
        }
        if palette.step != PaletteStep::Threads {
            return choices;
        }
        for settled in [false, true] {
            // Collapsed settled threads stay out of reach here too.
            if settled && (!palette.show_settled || self.store.settled_collapsed) {
                continue;
            }
            for location in self.threads_by_activity(settled) {
                let (title, source) = match location {
                    ThreadLocation::Local(id) => {
                        let Some(thread) = self.store.thread(id) else { continue };
                        (&thread.title, self.store.project_of(id).map_or(NO_PROJECT, |p| &p.name).to_owned())
                    }
                    ThreadLocation::Server(id) => {
                        let Some(thread) = self.remote_threads.get(&id) else { continue };
                        let server = self.remote.read(cx).name().unwrap_or("Kiln Server");
                        (&thread.title, format!("{} · {server}", thread.project))
                    }
                };
                if matches(&format!("{title} {source}")) {
                    let source = if settled { format!("{source} · Settled") } else { source };
                    choices.push((Choice::Thread(location), title.clone().into(), Some(source)));
                }
            }
        }
        choices
    }

    fn pick(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        match choice {
            Choice::Command(Command::NewThread) if !self.showing_remote => self.set_palette_step(PaletteStep::Projects, cx),
            Choice::Command(Command::GoTo) => self.set_palette_step(PaletteStep::Threads, cx),
            Choice::Command(command) => self.run(command, window, cx),
            Choice::ProjectCommand(id, name) => {
                self.close_palette(window, cx);
                self.run_project_action(id, &name, window, cx);
            }
            Choice::AddProjectAction(id, app_default) => {
                self.close_palette(window, cx);
                self.edit_project_commands(id, app_default, window, cx);
            }
            Choice::Project(project) => {
                self.close_palette(window, cx);
                self.new_thread(project, cx);
                window.focus(&self.input.focus_handle(cx), cx);
            }
            Choice::AddProject => {
                self.close_palette(window, cx);
                self.add_project_for_thread(cx);
            }
            Choice::Thread(thread) => {
                self.close_palette(window, cx);
                self.open_sidebar_thread(thread, window, cx);
            }
        }
    }

    /// Run the highlighted row, as Enter does.
    pub(crate) fn pick_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(palette) = &self.palette else { return };
        let selected = palette.selected;
        if let Some((choice, ..)) = self.palette_choices(cx).into_iter().nth(selected) {
            self.pick(choice, window, cx);
        }
    }

    /// The typed text changed, so the first match is highlighted again.
    pub(crate) fn palette_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(palette) = &mut self.palette {
            palette.selected = 0;
            palette.scroll.scroll_to_item(0);
            cx.notify();
        }
    }

    fn toggle_palette_settled(&mut self, cx: &mut Context<Self>) {
        if let Some(palette) = &mut self.palette {
            if palette.step != PaletteStep::Threads || self.store.settled_collapsed {
                return;
            }
            palette.show_settled = !palette.show_settled;
        }
        self.palette_changed(cx);
    }

    fn move_palette(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.palette_choices(cx).len();
        let Some(palette) = &mut self.palette else { return };
        if count == 0 {
            return;
        }
        palette.selected = (palette.selected as isize + by).rem_euclid(count as isize) as usize;
        palette.scroll.scroll_to_item(palette.selected);
        cx.notify();
    }

    /// Hook the shortcuts up on the root element.
    pub(crate) fn command_handlers(&self, root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        macro_rules! on {
            ($root:ident, $action:ty, $command:expr) => {
                $root = $root.on_action(cx.listener(|this, _: &$action, window, cx| {
                    this.run($command, window, cx)
                }));
            };
        }
        let mut root = root.key_context("Workspace");
        on!(root, Quit, Command::Quit);
        on!(root, Hide, Command::Hide);
        on!(root, Minimize, Command::Minimize);
        on!(root, NewThread, Command::NewThread);
        on!(root, NextThread, Command::NextThread);
        on!(root, PreviousThread, Command::PreviousThread);
        on!(root, FocusComposer, Command::FocusComposer);
        on!(root, StopTurn, Command::StopTurn);
        on!(root, AddProject, Command::AddProject);
        on!(root, TogglePanel, Command::TogglePanel);
        on!(root, ToggleTerminal, Command::ToggleTerminal);
        on!(root, NewBrowserTab, Command::NewBrowserTab);
        on!(root, ThreadDetails, Command::ThreadDetails);
        on!(root, FindInConversation, Command::Find);
        on!(root, crate::settings::OpenSettings, Command::OpenSettings);
        on!(root, PickModel, Command::PickModel);
        on!(root, PickEffort, Command::PickEffort);
        on!(root, PickPermissions, Command::PickPermissions);
        on!(root, PickCheckout, Command::PickCheckout);
        on!(root, PickBranch, Command::PickBranch);
        on!(root, NewThreadWithoutProject, Command::NewThreadWithoutProject);
        on!(root, NavigateBack, Command::Back);
        on!(root, NavigateForward, Command::Forward);
        on!(root, CloseTab, Command::CloseTab);
        on!(root, ReopenClosedTab, Command::ReopenClosedTab);
        on!(root, RenameThread, Command::RenameThread);
        on!(root, RegenerateTitle, Command::RegenerateTitle);
        on!(root, GoToThread1, Command::GoToThread(0));
        on!(root, GoToThread2, Command::GoToThread(1));
        on!(root, GoToThread3, Command::GoToThread(2));
        on!(root, GoToThread4, Command::GoToThread(3));
        on!(root, GoToThread5, Command::GoToThread(4));
        on!(root, GoToThread6, Command::GoToThread(5));
        on!(root, GoToThread7, Command::GoToThread(6));
        on!(root, GoToThread8, Command::GoToThread(7));
        on!(root, GoToThread9, Command::GoToThread(8));
        let root = root.on_action(cx.listener(|this, _: &OpenCommandPalette, window, cx| {
            this.open_palette(window, cx);
        }))
        .on_action(cx.listener(|this, _: &PaletteUp, _, cx| this.move_palette(-1, cx)))
        .on_action(cx.listener(|this, _: &PaletteDown, _, cx| this.move_palette(1, cx)))
        .on_action(cx.listener(|this, _: &PaletteToggleSettled, _, cx| this.toggle_palette_settled(cx)));
        if self.showing_remote {
            return root;
        }
        root.on_action(cx.listener(|this, _: &ProjectCommand1, window, cx| this.project_command_shortcut(1, window, cx)))
        .on_action(cx.listener(|this, _: &ProjectCommand2, window, cx| this.project_command_shortcut(2, window, cx)))
        .on_action(cx.listener(|this, _: &ProjectCommand3, window, cx| this.project_command_shortcut(3, window, cx)))
        .on_action(cx.listener(|this, _: &UndoThreadAction, window, cx| this.undo_shortcut(window, cx)))
        .on_action(cx.listener(|this, _: &FindNext, window, cx| {
            if this.diff_has_focus(window, cx) { this.search_diff(1, cx); } else { this.step_find(1, cx); }
        }))
        .on_action(cx.listener(|this, _: &NewTerminal, window, cx| this.terminal_shortcut(None, window, cx)))
        .on_action(cx.listener(|this, _: &SplitTerminal, window, cx| this.terminal_shortcut(Some(false), window, cx)))
        .on_action(cx.listener(|this, _: &SplitTerminalVertically, window, cx| this.terminal_shortcut(Some(true), window, cx)))
        .on_action(cx.listener(|this, _: &NextTerminal, window, cx| this.cycle_terminal(false, window, cx)))
        .on_action(cx.listener(|this, _: &PreviousTerminal, window, cx| this.cycle_terminal(true, window, cx)))
        .on_action(cx.listener(|this, _: &FindPrevious, window, cx| {
            if this.diff_has_focus(window, cx) { this.search_diff(-1, cx); } else { this.step_find(-1, cx); }
        }))
    }

    pub(crate) fn render_palette(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let palette = self.palette.as_ref()?;
        let theme = self.theme;
        let choices = self.palette_choices(cx);
        let mut list = div()
            .id("palette-list")
            .track_scroll(&palette.scroll)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .max_h(px(320.))
            .p_1();
        if choices.is_empty() {
            list = list.child(
                div().px_2().py_1p5().text_sm().text_color(theme.muted).child("Nothing matches"),
            );
        }
        for (ix, (choice, label, hint)) in choices.into_iter().enumerate() {
            list = list.child(
                div()
                    .id(("palette-choice", ix))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .h(px(30.))
                    .px_2()
                    .rounded_md()
                    .text_sm()
                    .text_color(theme.text)
                    .cursor_pointer()
                    .when(ix == palette.selected, |d| d.bg(theme.selected))
                    .hover(|h| h.bg(theme.hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.pick(choice.clone(), window, cx)
                    }))
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .when_some(hint, |d, hint| {
                        d.child(div().flex_shrink_0().text_xs().text_color(theme.muted).child(hint))
                    }),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .pt(relative(0.15))
                .p_4()
                .child(
                    div()
                        .id("palette-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(rgba(0x00000055))
                        .occlude()
                        .on_click(cx.listener(|this, _, window, cx| this.close_palette(window, cx))),
                )
                .child(
                    div()
                        .id("palette")
                        .key_context("Palette")
                        .occlude()
                        .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "escape" {
                                cx.stop_propagation();
                                if !ev.is_held {
                                    if this.palette.as_ref().is_some_and(|p| p.step != PaletteStep::Commands) {
                                        this.set_palette_step(PaletteStep::Commands, cx);
                                    } else {
                                        this.close_palette(window, cx);
                                    }
                                }
                            }
                        }))
                        .flex()
                        .flex_col()
                        .w(px(520.))
                        .max_w(relative(1.))
                        .rounded(px(12.))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.card)
                        .shadow_lg()
                        .child(
                            div()
                                .px_3()
                                .py_2p5()
                                .border_b_1()
                                .border_color(theme.border)
                                .text_sm()
                                .child(self.palette_input.clone()),
                        )
                        .when(palette.step != PaletteStep::Commands, |d| d.child(
                            div().flex().justify_between().px_3().py_2().text_sm()
                                .child(div().id("palette-back").cursor_pointer().child("← Commands")
                                    .on_click(cx.listener(|this, _, _, cx| this.set_palette_step(PaletteStep::Commands, cx))))
                                .child(match palette.step { PaletteStep::Projects => "New thread · Select project", _ => "Go to · Search threads" })
                        ))
                        .when(palette.step == PaletteStep::Threads && !self.store.settled_collapsed, |d| d.child(
                            div().id("palette-settled").px_3().py_2().text_sm().cursor_pointer()
                                .child(if palette.show_settled { "☑ Show settled threads · Ctrl+S" } else { "☐ Show settled threads · Ctrl+S" })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.toggle_palette_settled(cx);
                                }))
                        ))
                        .child(list),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_use_the_platform_modifier_symbols() {
        if cfg!(target_os = "macos") {
            assert_eq!(hint("shift-m"), "⌘⇧M");
            assert_eq!(hint("alt-n"), "⌘⌥N");
            assert_eq!(hint("shift-enter"), "⌘⇧↩");
        } else {
            assert_eq!(hint("shift-m"), "Ctrl+Shift+M");
            assert_eq!(hint("alt-n"), "Ctrl+Alt+N");
            assert_eq!(hint("shift-enter"), "Ctrl+Shift+Enter");
        }
        assert!(hint("[").ends_with('['));
    }

    #[test]
    fn no_two_palette_commands_share_a_shortcut() {
        let chords: Vec<_> = ENTRIES.iter().filter_map(|entry| entry.chord).collect();
        for (i, chord) in chords.iter().enumerate() {
            assert!(!chords[i + 1..].contains(chord), "{chord} is listed twice");
        }
    }
}
