//! One local shell and its terminal emulator. The workspace owns the session;
//! the view can come and go without restarting the PTY.
mod input;
#[cfg(unix)]
mod pty;
mod screen;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::tty;
use gpui::{App, AppContext as _, Context, Entity, FocusHandle};

enum TerminalEvent {
    Terminal(Event),
    Reaped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandExit {
    Finished(std::process::ExitStatus),
    Stopped,
    Lost,
}

impl CommandExit {
    pub(crate) fn success(self) -> bool {
        matches!(self, Self::Finished(status) if status.success())
    }

    pub(crate) fn label(self) -> String {
        match self {
            Self::Finished(status) if status.success() => "Succeeded".into(),
            Self::Finished(status) => format!("Failed ({status})"),
            Self::Stopped => "Stopped".into(),
            Self::Lost => "Terminal closed before reporting an exit status".into(),
        }
    }
}

#[derive(Clone)]
struct Listener {
    tx: async_channel::Sender<TerminalEvent>,
    wakeup: Arc<AtomicBool>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::Wakeup) && self.wakeup.swap(true, Ordering::Relaxed) {
            return;
        }
        let _ = self.tx.try_send(TerminalEvent::Terminal(event));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GridSize {
    columns: u16,
    rows: u16,
    cell_width: u16,
    cell_height: u16,
}

impl GridSize {
    const INITIAL: Self = Self {
        columns: 80,
        rows: 14,
        cell_width: 8,
        cell_height: 17,
    };

    fn window_size(self) -> WindowSize {
        WindowSize {
            num_lines: self.rows,
            num_cols: self.columns,
            cell_width: self.cell_width,
            cell_height: self.cell_height,
        }
    }
}

impl Dimensions for GridSize {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.rows.into()
    }
    fn columns(&self) -> usize {
        self.columns.into()
    }
}

struct Engine {
    grid: Arc<FairMutex<Term<Listener>>>,
    tx: EventLoopSender,
}

impl Engine {
    fn start(
        dir: &Path,
        command: Option<&str>,
    ) -> io::Result<(
        Self,
        async_channel::Receiver<TerminalEvent>,
        Arc<AtomicBool>,
    )> {
        if !dir.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "The checkout is not a directory",
            ));
        }
        let env = [
            ("TERM".into(), "xterm-256color".into()),
            ("COLORTERM".into(), "truecolor".into()),
        ]
        .into();
        #[cfg(target_os = "macos")]
        let env = {
            let mut env: std::collections::HashMap<String, String> = env;
            if command.is_some() {
                if let Some(path) = kiln_agent::process::shell_path().and_then(|path| path.to_str())
                {
                    env.insert("PATH".into(), path.into());
                }
            }
            env
        };
        let options = tty::Options {
            working_directory: Some(dir.to_path_buf()),
            env,
            drain_on_exit: true,
            #[cfg(unix)]
            shell: Some(local_shell(dir, default_shell(), command)?),
            #[cfg(windows)]
            shell: command.map(|command| {
                tty::Shell::new(
                    "cmd.exe".into(),
                    vec![
                        "/d".into(),
                        "/s".into(),
                        "/c".into(),
                        format!("\"{command}\""),
                    ],
                )
            }),
            #[cfg(windows)]
            escape_args: command.is_none(),
        };
        Self::spawn_inner(&options, command.is_some())
    }

    #[cfg(all(test, unix))]
    fn spawn(
        options: &tty::Options,
    ) -> io::Result<(
        Self,
        async_channel::Receiver<TerminalEvent>,
        Arc<AtomicBool>,
    )> {
        Self::spawn_inner(options, false)
    }

    fn spawn_inner(
        options: &tty::Options,
        command: bool,
    ) -> io::Result<(
        Self,
        async_channel::Receiver<TerminalEvent>,
        Arc<AtomicBool>,
    )> {
        let (listener, events) = Self::model();
        let wakeup = listener.wakeup.clone();
        let grid = Self::grid(listener.clone());
        let pty = tty::new(options, GridSize::INITIAL.window_size(), 0)?;
        #[cfg(unix)]
        let pty = pty::OwnedPty::new(pty, command);
        let event_loop = EventLoop::new(
            grid.clone(),
            listener.clone(),
            pty,
            options.drain_on_exit,
            false,
        )?;
        let tx = event_loop.channel();
        // Detach the reader. Shutdown wakes it so it can close its PTY and reap the child.
        let reader = event_loop.spawn();
        if command {
            std::thread::spawn(move || {
                drop(reader.join());
                let _ = listener.tx.try_send(TerminalEvent::Reaped);
            });
        }
        Ok((Self { grid, tx }, events, wakeup))
    }

    fn model() -> (Listener, async_channel::Receiver<TerminalEvent>) {
        let (tx, rx) = async_channel::unbounded();
        (
            Listener {
                tx,
                wakeup: Arc::new(AtomicBool::new(false)),
            },
            rx,
        )
    }

    fn grid(listener: Listener) -> Arc<FairMutex<Term<Listener>>> {
        let config = Config {
            scrolling_history: 5_000,
            osc52: Osc52::Disabled,
            ..Config::default()
        };
        Arc::new(FairMutex::new(Term::new(
            config,
            &GridSize::INITIAL,
            listener,
        )))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
    }
}

#[cfg(unix)]
fn default_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| "/bin/sh".into())
}

#[cfg(unix)]
fn local_shell(dir: &Path, shell: String, command: Option<&str>) -> io::Result<tty::Shell> {
    let dir = dir.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The checkout path is not UTF-8",
        )
    })?;
    // Alacritty's Unix PTY ignores chdir failures. Check again in the child
    // before handing control to an interactive shell. Pass paths as arguments.
    let mut args = vec!["-c".into()];
    args.push(if command.is_some() {
        "CDPATH= cd -- \"$1\" || exit; exec \"$2\" -c \"$3\"".into()
    } else {
        "CDPATH= cd -- \"$1\" || exit; exec \"$2\" -l".into()
    });
    args.extend(["kiln".into(), dir.into(), shell]);
    args.extend(command.map(str::to_owned));
    Ok(tty::Shell::new("/bin/sh".into(), args))
}

pub(crate) struct Terminal {
    grid: Arc<FairMutex<Term<Listener>>>,
    engine: Option<Engine>,
    pub(crate) focus: FocusHandle,
    dimensions: GridSize,
    screen: screen::Geometry,
    theme: crate::theme::Theme,
    exited: bool,
    exit_status: Option<String>,
    command_exit: Option<CommandExit>,
    command_status: Option<std::process::ExitStatus>,
    stopping_command: bool,
    marked: String,
    wheel_remainder: f32,
    selecting: bool,
    mouse_button: Option<u8>,
}

impl Terminal {
    pub(crate) fn open(
        dir: &Path,
        theme: crate::theme::Theme,
        cx: &mut App,
    ) -> io::Result<Entity<Self>> {
        Self::open_inner(dir, None, theme, cx)
    }

    pub(crate) fn run_command(
        dir: &Path,
        command: &str,
        theme: crate::theme::Theme,
        cx: &mut App,
    ) -> io::Result<Entity<Self>> {
        Self::open_inner(dir, Some(command), theme, cx)
    }

    fn open_inner(
        dir: &Path,
        command: Option<&str>,
        theme: crate::theme::Theme,
        cx: &mut App,
    ) -> io::Result<Entity<Self>> {
        let (engine, events, wakeup) = Engine::start(dir, command)?;
        let is_command = command.is_some();
        let grid = engine.grid.clone();
        Ok(cx.new(|cx: &mut Context<Self>| {
            cx.spawn(async move |this, cx| {
                while let Ok(event) = events.recv().await {
                    if this
                        .update(cx, |this, cx| match event {
                            TerminalEvent::Terminal(event) => {
                                if matches!(event, Event::Wakeup) {
                                    wakeup.store(false, Ordering::Relaxed);
                                }
                                if is_command {
                                    if let Event::ChildExit(status) = event {
                                        this.command_status = Some(status);
                                        return;
                                    }
                                }
                                this.event(event, cx);
                            }
                            TerminalEvent::Reaped => {
                                this.engine.take();
                                this.exited = true;
                                this.command_exit = Some(if this.stopping_command {
                                    CommandExit::Stopped
                                } else {
                                    this.command_status
                                        .map_or(CommandExit::Lost, CommandExit::Finished)
                                });
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            Self::with_grid(grid, Some(engine), theme, cx)
        }))
    }

    fn with_grid(
        grid: Arc<FairMutex<Term<Listener>>>,
        engine: Option<Engine>,
        theme: crate::theme::Theme,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            grid,
            engine,
            theme,
            focus: cx.focus_handle().tab_stop(true),
            dimensions: GridSize::INITIAL,
            screen: screen::Geometry::default(),
            exited: false,
            exit_status: None,
            command_exit: None,
            command_status: None,
            stopping_command: false,
            marked: String::new(),
            wheel_remainder: 0.,
            selecting: false,
            mouse_button: None,
        }
    }

    #[cfg(feature = "preview")]
    pub(crate) fn fixture(theme: crate::theme::Theme, text: &str, cx: &mut Context<Self>) -> Self {
        let (listener, _) = Engine::model();
        let grid = Engine::grid(listener);
        alacritty_terminal::vte::ansi::Processor::<alacritty_terminal::vte::ansi::StdSyncHandler>::new()
            .advance(&mut *grid.lock(), text.as_bytes());
        Self::with_grid(grid, None, theme, cx)
    }

    pub(crate) fn set_theme(&mut self, theme: crate::theme::Theme, cx: &mut Context<Self>) {
        if self.theme != theme {
            self.theme = theme;
            cx.notify();
        }
    }

    fn event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Wakeup => cx.notify(),
            Event::ChildExit(status) => {
                self.exit_status = Some(format!("Shell exited ({status})"));
                cx.notify();
            }
            Event::Exit => {
                self.exited = true;
                cx.notify();
            }
            Event::PtyWrite(text) => self.send(text.into_bytes()),
            Event::TextAreaSizeRequest(format) => {
                self.send(format(self.dimensions.window_size()).into_bytes())
            }
            Event::ColorRequest(index, format) => {
                let color = self.grid.lock().colors()[index]
                    .unwrap_or_else(|| screen::palette(index, self.theme));
                self.send(format(color).into_bytes());
            }
            _ => {}
        }
    }

    pub(crate) fn command_exit(&self) -> Option<CommandExit> {
        self.command_exit
    }

    pub(crate) fn stop_command(&mut self) {
        if let Some(engine) = &self.engine {
            if self.command_status.is_none() {
                self.stopping_command = true;
                let _ = engine.tx.send(Msg::Shutdown);
            }
        }
    }

    pub(crate) fn close(&mut self) {
        self.engine.take();
        self.exited = true;
    }

    fn send(&self, bytes: Vec<u8>) {
        if let Some(engine) = &self.engine {
            let _ = engine.tx.send(Msg::Input(bytes.into()));
        }
    }

    fn type_bytes(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if self.exited || bytes.is_empty() {
            return;
        }
        {
            let mut grid = self.grid.lock();
            grid.selection = None;
            grid.scroll_display(Scroll::Bottom);
        }
        self.send(bytes);
        cx.notify();
    }

    fn resize(&mut self, dimensions: GridSize) {
        if dimensions != self.dimensions {
            self.dimensions = dimensions;
            self.grid.lock().resize(dimensions);
            if let Some(engine) = &self.engine {
                let _ = engine.tx.send(Msg::Resize(dimensions.window_size()));
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn pty_uses_its_checkout_and_keeps_scrollback_after_a_resize() {
        let project = tempfile::tempdir().unwrap();
        let checkout = project.path().join("worktree with spaces");
        std::fs::create_dir(&checkout).unwrap();
        let checkout = checkout.canonicalize().unwrap();
        let (engine, events, wakeup) = Engine::spawn(&tty::Options {
            shell: Some(local_shell(&checkout, "/bin/sh".into(), None).unwrap()),
            // Exercise the child's checkout validation without relying on the PTY's chdir.
            working_directory: Some(project.path().to_path_buf()),
            env: [
                ("HOME".into(), project.path().to_str().unwrap().into()),
                ("TERM".into(), "xterm-256color".into()),
            ]
            .into(),
            drain_on_exit: true,
        })
        .unwrap();
        let dimensions = GridSize {
            rows: 8,
            columns: 150,
            ..GridSize::INITIAL
        };
        engine.grid.lock().resize(dimensions);
        engine
            .tx
            .send(Msg::Resize(dimensions.window_size()))
            .unwrap();
        let script = b"trap '' HUP; printf '\\ncheckout=%s\\n' \"$PWD\"; stty size; for n in 1 2 3 4 5 6 7 8 9 10 11 12; do echo line-$n; done; printf 'last-%s\\n' marker\r";
        engine
            .tx
            .send(Msg::Input(script.as_slice().into()))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut output = String::new();
        while Instant::now() < deadline {
            while let Ok(event) = events.try_recv() {
                if matches!(event, TerminalEvent::Terminal(Event::Wakeup)) {
                    wakeup.store(false, Ordering::Relaxed);
                }
            }
            {
                use alacritty_terminal::index::{Column, Line, Point};
                let grid = engine.grid.lock();
                output = grid.bounds_to_string(
                    Point::new(Line(-(grid.history_size() as i32)), Column(0)),
                    Point::new(
                        Line(grid.screen_lines() as i32 - 1),
                        Column(grid.columns() - 1),
                    ),
                );
            }
            if output.contains("last-marker") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            output.contains(&format!("checkout={}", checkout.display())),
            "{output}"
        );
        assert!(
            output.lines().any(|line| line.trim() == "8 150"),
            "{output}"
        );
        assert!(
            output.lines().any(|line| line.trim() == "line-1"),
            "{output}"
        );
        assert!(output.contains("last-marker"), "{output}");
        let mut term = engine.grid.lock();
        assert!(term.history_size() > 0);
        term.scroll_display(Scroll::Top);
        assert_eq!(term.grid().display_offset(), term.history_size());
        drop(term);

        drop(engine);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !events.is_closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            events.is_closed(),
            "closing must stop and release the PTY worker"
        );
    }

    #[test]
    fn command_terminal_reports_status_after_draining_output() {
        let checkout = tempfile::tempdir().unwrap();
        let (engine, events, _) =
            Engine::start(checkout.path(), Some("printf 'complete\\n'; exit 23")).unwrap();
        let mut status = None;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match events.try_recv() {
                Ok(TerminalEvent::Terminal(Event::ChildExit(exit))) => status = exit.code(),
                Ok(TerminalEvent::Reaped) => break,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
            assert!(Instant::now() < deadline, "Expected the command to exit");
        }
        assert_eq!(status, Some(23));
        use alacritty_terminal::index::{Column, Line, Point};
        let grid = engine.grid.lock();
        assert_eq!(
            grid.bounds_to_string(
                Point::new(Line(0), Column(0)),
                Point::new(Line(0), Column(7))
            ),
            "complete"
        );
    }

    #[test]
    fn stopping_a_command_reaps_the_shell_and_terminates_its_group() {
        let checkout = tempfile::tempdir().unwrap();
        let (engine, events, _) = Engine::start(
            checkout.path(),
            // Use a POSIX shell for the fixture even when the login shell is fish.
            Some("sh -c '(sleep 1; touch survived) & touch ready; wait'"),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !checkout.path().join("ready").exists() {
            assert!(Instant::now() < deadline, "Expected the command to start");
            std::thread::sleep(Duration::from_millis(5));
        }
        engine.tx.send(Msg::Shutdown).unwrap();
        loop {
            if matches!(events.try_recv(), Ok(TerminalEvent::Reaped)) {
                break;
            }
            assert!(Instant::now() < deadline, "Expected the shell to be reaped");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(1050));
        assert!(!checkout.path().join("survived").exists());
    }
}
