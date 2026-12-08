//! One local shell and its terminal emulator. The workspace owns the session;
//! the view can come and go without restarting the PTY.
mod input;
#[cfg(unix)]
mod pty;
mod screen;

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::event_loop::{EventLoop, EventLoopSender, Msg};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::sync::FairMutex;
use alacritty_terminal::term::{Config, Osc52, Term};
use alacritty_terminal::tty;
use gpui::{App, AppContext as _, Context, Entity, FocusHandle};

#[derive(Clone)]
struct Listener {
    tx: async_channel::Sender<Event>,
    wakeup: Arc<AtomicBool>,
}

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        if matches!(event, Event::Wakeup) && self.wakeup.swap(true, Ordering::Relaxed) {
            return;
        }
        let _ = self.tx.try_send(event);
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
    fn start(dir: &Path) -> io::Result<(Self, async_channel::Receiver<Event>, Arc<AtomicBool>)> {
        if !dir.metadata()?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "The checkout is not a directory",
            ));
        }
        let options = tty::Options {
            working_directory: Some(dir.to_path_buf()),
            env: [
                ("TERM".into(), "xterm-256color".into()),
                ("COLORTERM".into(), "truecolor".into()),
            ]
            .into(),
            drain_on_exit: true,
            #[cfg(unix)]
            shell: Some(local_shell(dir, default_shell())?),
            #[cfg(windows)]
            shell: None,
            #[cfg(windows)]
            escape_args: true,
        };
        Self::spawn(&options)
    }

    fn spawn(
        options: &tty::Options,
    ) -> io::Result<(Self, async_channel::Receiver<Event>, Arc<AtomicBool>)> {
        let (listener, events) = Self::model();
        let wakeup = listener.wakeup.clone();
        let grid = Self::grid(listener.clone());
        let pty = tty::new(options, GridSize::INITIAL.window_size(), 0)?;
        #[cfg(unix)]
        let pty = pty::OwnedPty::new(pty);
        let event_loop = EventLoop::new(grid.clone(), listener, pty, options.drain_on_exit, false)?;
        let tx = event_loop.channel();
        // Detach the reader. Shutdown wakes it so it can close its PTY and reap the child.
        drop(event_loop.spawn());
        Ok((Self { grid, tx }, events, wakeup))
    }

    fn model() -> (Listener, async_channel::Receiver<Event>) {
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
fn local_shell(dir: &Path, shell: String) -> io::Result<tty::Shell> {
    let dir = dir.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "The checkout path is not UTF-8",
        )
    })?;
    // Alacritty's Unix PTY ignores chdir failures. Check again in the child
    // before handing control to an interactive shell. Pass paths as arguments.
    Ok(tty::Shell::new(
        "/bin/sh".into(),
        vec![
            "-c".into(),
            "CDPATH= cd -- \"$1\" || exit; exec \"$2\" -l".into(),
            "kiln".into(),
            dir.into(),
            shell,
        ],
    ))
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
        let (engine, events, wakeup) = Engine::start(dir)?;
        let grid = engine.grid.clone();
        Ok(cx.new(|cx: &mut Context<Self>| {
            cx.spawn(async move |this, cx| {
                while let Ok(event) = events.recv().await {
                    if matches!(event, Event::Wakeup) {
                        wakeup.store(false, Ordering::Relaxed);
                    }
                    if this.update(cx, |this, cx| this.event(event, cx)).is_err() {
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
            shell: Some(local_shell(&checkout, "/bin/sh".into()).unwrap()),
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
                if matches!(event, Event::Wakeup) {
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
}
