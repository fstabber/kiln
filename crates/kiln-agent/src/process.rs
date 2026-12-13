//! The child process of one turn: its output as events, and a way to stop it.

use crate::AgentEvent;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

/// A command for a helper process: an agent, git, or another tool Kiln runs.
/// On Windows it gets no console window, which a windowed app's console
/// children would otherwise each open; the processes it starts share that.
/// A bare name there is found on `PATH` with `PATHEXT`, so the `.cmd`
/// launchers npm installs run too, which `Command` alone does not find.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let found = find(program.as_ref());
        let mut cmd = Command::new(found.as_deref().map_or(program.as_ref(), Path::as_os_str));
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new(program);
        if let Some(path) = shell_path() {
            cmd.env("PATH", path);
        }
        cmd
    }
    #[cfg(target_os = "linux")]
    {
        let mut cmd = Command::new(program);
        child_oom::apply(&mut cmd);
        cmd
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Command::new(program)
}

/// Start helper processes with this out-of-memory score adjustment rather than
/// Kiln's own. Kiln Server, shielded from the OOM killer, uses it so a runaway
/// agent or build is the one stopped, not the server. Linux only.
#[cfg(target_os = "linux")]
pub fn set_child_oom_score_adj(score: i32) {
    child_oom::SCORE.store(score, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "linux")]
pub mod child_oom {
    use std::sync::atomic::{AtomicI32, Ordering};

    /// Unset while it is `i32::MIN`.
    pub(super) static SCORE: AtomicI32 = AtomicI32::new(i32::MIN);

    /// Have `cmd` set its score as it starts, when a score is set.
    pub fn apply(cmd: &mut std::process::Command) {
        use std::os::unix::process::CommandExt;
        let score = SCORE.load(Ordering::Relaxed);
        if score == i32::MIN {
            return;
        }
        let text = format!("{score}\n");
        // SAFETY: the closure only makes system calls (open, write, close) on
        // memory prepared before the fork, which is safe in the child.
        unsafe {
            cmd.pre_exec(move || {
                let fd = libc::open(c"/proc/self/oom_score_adj".as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
                if fd >= 0 {
                    // Raising the score needs no privilege; a failure leaves the inherited one.
                    libc::write(fd, text.as_ptr().cast(), text.len());
                    libc::close(fd);
                }
                Ok(())
            });
        }
    }
}

/// The PATH Kiln uses when the Mac app was launched outside a terminal.
#[cfg(target_os = "macos")]
pub fn shell_path() -> Option<&'static OsStr> {
    macos_path::get().map(OsString::as_os_str)
}

/// Where [`command`] finds a bare `program` on `PATH`, or None when it is not
/// there. On Windows the name is tried with each `PATHEXT` extension.
pub fn find(program: impl AsRef<OsStr>) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let path = macos_path::get().cloned();
    #[cfg(not(target_os = "macos"))]
    let path = std::env::var_os("PATH");
    #[cfg(windows)]
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    #[cfg(not(windows))]
    let extensions = String::new();
    find_on_path(program.as_ref(), path, &extensions)
}

/// The first folder on `path` holding a bare `program`: with one of
/// `extensions`, tried in their order, when there are any (Windows), or as an
/// executable file of that name when there are none. None for a name with a
/// folder, or with an extension while `extensions` are given.
fn find_on_path(program: &OsStr, path: Option<OsString>, extensions: &str) -> Option<PathBuf> {
    let name = Path::new(program);
    if name.components().count() != 1 {
        return None;
    }
    let extensions: Vec<_> =
        extensions.split(';').filter_map(|ext| ext.strip_prefix('.')).map(str::to_ascii_lowercase).collect();
    if extensions.is_empty() {
        return std::env::split_paths(&path?).map(|dir| dir.join(name)).find(|candidate| is_executable(candidate));
    }
    if name.extension().is_some() {
        return None;
    }
    std::env::split_paths(&path?).find_map(|dir| {
        extensions.iter().find_map(|ext| {
            let candidate = dir.join(name).with_extension(ext);
            candidate.is_file().then_some(candidate)
        })
    })
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    path.is_file()
}

#[cfg(target_os = "macos")]
mod macos_path;

/// How long a process asked to stop may take before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// How long a process may linger after its turn is over before it is killed.
/// Something it started can outlive it and hold its output open, and a process
/// that never exits would leave the turn running forever.
const EXIT_GRACE: Duration = Duration::from_secs(10);

/// Handle to a turn's process. It owns the child it was spawned with, so it can
/// never signal any other process.
#[derive(Clone)]
pub struct Process {
    state: Arc<Mutex<State>>,
    grace: Duration,
}

struct State {
    child: Child,
    stop_requested: bool,
}

impl Process {
    fn new(child: Child, grace: Duration) -> Self {
        let state = State { child, stop_requested: false };
        Self { state: Arc::new(Mutex::new(state)), grace }
    }

    /// Ask the process to exit, and kill it if it is still running after a grace
    /// period. Does nothing once it has exited.
    pub fn stop(&self) {
        self.stop_with(|| Err(io::Error::other("no protocol interrupt")));
    }

    pub(crate) fn stop_with(&self, interrupt: impl FnOnce() -> io::Result<()>) {
        let mut state = self.lock();
        // Only a child that has not been reaped is sure to still own its id.
        if state.stop_requested || !matches!(state.child.try_wait(), Ok(None)) {
            return;
        }
        state.stop_requested = true;
        drop(state);
        let process = self.clone();
        thread::spawn(move || {
            thread::sleep(process.grace);
            // Does nothing if the child has been reaped by now.
            let _ = process.lock().child.kill();
        });
        if interrupt().is_err() {
            let mut state = self.lock();
            if matches!(state.child.try_wait(), Ok(None)) {
                #[cfg(unix)]
                // SAFETY: the child still owns its PID, and kill takes no pointers.
                unsafe { libc::kill(state.child.id() as libc::pid_t, libc::SIGTERM) };
                // Windows has no polite signal for a console child; end it now.
                #[cfg(not(unix))]
                let _ = state.child.kill();
            }
        }
    }

    /// End a failed connection without classifying it as a user cancellation.
    fn terminate_failed(&self) {
        let mut state = self.lock();
        if matches!(state.child.try_wait(), Ok(None)) {
            let _ = state.child.kill();
        }
    }

    pub fn stop_requested(&self) -> bool {
        self.lock().stop_requested
    }

    /// Wait for the exit, leaving the process free to be stopped meanwhile.
    fn wait(&self) -> io::Result<std::process::ExitStatus> {
        loop {
            if let Some(status) = self.lock().child.try_wait()? {
                return Ok(status);
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Wait for the exit, killing the process when it is still running after
    /// `limit`. The flag tells whether it had to be killed.
    fn wait_then_kill(&self, limit: Duration) -> (io::Result<std::process::ExitStatus>, bool) {
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            match self.lock().child.try_wait() {
                Ok(Some(status)) => return (Ok(status), false),
                Ok(None) => {}
                Err(error) => return (Err(error), false),
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = self.lock().child.kill();
        (self.wait(), true)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays valid even if a holder panicked.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Ordered, bounded writes. The UI only enqueues; serialization and pipe I/O
/// belong to the writer thread. Delivery failures stop the turn and are visible.
pub(crate) struct PipeWriter(std::sync::mpsc::SyncSender<serde_json::Value>);

impl PipeWriter {
    fn new(mut input: ChildStdin, process: Process, events: async_channel::Sender<AgentEvent>) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel::<serde_json::Value>(16);
        thread::spawn(move || {
            use std::io::Write;
            while let Ok(message) = rx.recv() {
                let result = (|| {
                    serde_json::to_writer(&mut input, &message).map_err(io::Error::other)?;
                    input.write_all(b"\n")?;
                    input.flush()
                })();
                if let Err(error) = result {
                    if !process.stop_requested() {
                        process.terminate_failed();
                        let _ = events.send_blocking(AgentEvent::Notice(format!("Could not send to provider: {error}")));
                    }
                    break;
                }
            }
        });
        Self(tx)
    }

    pub(crate) fn send(&self, message: serde_json::Value) -> io::Result<()> {
        self.0.try_send(message).map_err(|error| match error {
            std::sync::mpsc::TrySendError::Full(_) => io::Error::new(io::ErrorKind::WouldBlock, "Provider input queue is full; try again"),
            std::sync::mpsc::TrySendError::Disconnected(_) => io::Error::new(io::ErrorKind::BrokenPipe, "Provider input has closed"),
        })
    }
}

/// Spawn a bidirectional provider. The driver closes its input and returns
/// when the turn is over. Publish the terminal event after the child exits.
///
/// The last event is `Done`, or `Stopped` once a stopped process has exited, and
/// the channel then closes. Dropping the receiver stops the process.
pub(crate) fn spawn_protocol<F>(
    cmd: Command,
    driver: F,
) -> io::Result<(Process, async_channel::Receiver<AgentEvent>)>
where
    F: FnOnce(PipeWriter, ChildStdout, &async_channel::Sender<AgentEvent>) -> io::Result<()>
        + Send + 'static,
{
    spawn_with_grace(cmd, driver, STOP_GRACE)
}

fn spawn_with_grace<F>(
    mut cmd: Command,
    driver: F,
    grace: Duration,
) -> io::Result<(Process, async_channel::Receiver<AgentEvent>)>
where
    F: FnOnce(PipeWriter, ChildStdout, &async_channel::Sender<AgentEvent>) -> io::Result<()>
        + Send + 'static,
{
    // The child's stderr is only read when it would be logged.
    let errors = if log::log_enabled!(log::Level::Debug) { Stdio::piped() } else { Stdio::null() };
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(errors).spawn()?;
    let pid = child.id();
    log::debug!("{program} started as {pid} in {:?}", cmd.get_current_dir());
    let input = child.stdin.take().expect("piped stdin");
    let output = child.stdout.take().expect("piped stdout");
    if let Some(stderr) = child.stderr.take() {
        thread::spawn(move || {
            for line in io::BufRead::lines(io::BufReader::new(stderr)).map_while(Result::ok) {
                log::debug!("{program} {pid} stderr: {line}");
            }
        });
    }
    let process = Process::new(child, grace);
    let reader = process.clone();
    let (tx, rx) = async_channel::bounded(1024);
    thread::spawn(move || {
        let input = PipeWriter::new(input, reader.clone(), tx.clone());
        let result = driver(input, output, &tx);
        // Nobody is listening for the rest of the turn.
        if tx.is_closed() {
            reader.stop();
        }
        // A failed protocol can leave the provider alive after stdin closes.
        // Reap our child before offering recovery, without classifying failure
        // as a user stop or leaving a second turn able to overlap it.
        if result.is_err() && !reader.stop_requested() {
            reader.terminate_failed();
        }
        let (status, killed) =
            if result.is_ok() { reader.wait_then_kill(EXIT_GRACE) } else { (reader.wait(), false) };
        log::debug!("{pid} exited with {status:?}, stop requested: {}, driver: {result:?}", reader.stop_requested());
        if killed && !reader.stop_requested() {
            let _ = tx.send_blocking(AgentEvent::Notice(
                "The agent was still running after its reply, so Kiln ended it. Background commands it started were stopped."
                    .into(),
            ));
        }
        let event = if reader.stop_requested() {
            AgentEvent::Stopped
        } else {
            AgentEvent::Done { error: result.err().map(|e| e.to_string()) }
        };
        let _ = tx.send_blocking(event);
    });
    Ok((process, rx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::time::Instant;

    /// Every line is a text event, until `done`.
    fn lines(
        input: PipeWriter,
        output: ChildStdout,
        events: &async_channel::Sender<AgentEvent>,
    ) -> io::Result<()> {
        drop(input);
        for line in BufReader::new(output).lines() {
            match line?.as_str() {
                "done" => return Ok(()),
                text => events.send_blocking(AgentEvent::Text(text.into())).map_err(io::Error::other)?,
            }
        }
        Err(io::Error::other("exited without a result"))
    }

    fn shell(script: &str, grace: Duration) -> (Process, async_channel::Receiver<AgentEvent>) {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        spawn_with_grace(cmd, lines, grace).unwrap()
    }

    fn rest(rx: &async_channel::Receiver<AgentEvent>) -> Vec<AgentEvent> {
        std::iter::from_fn(|| rx.recv_blocking().ok()).collect()
    }

    fn exited(process: &Process) -> bool {
        matches!(process.lock().child.try_wait(), Ok(Some(_)))
    }

    #[test]
    fn protocol_failure_reaps_a_provider_that_keeps_waiting() {
        // Use a driver that fails while the child remains alive.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo ready; exec sleep 60"]);
        let (process, events) = spawn_protocol(cmd, |input, output, _| {
            let mut line = String::new();
            BufReader::new(output).read_line(&mut line)?;
            drop(input);
            Err(io::Error::other("connection lost"))
        }).unwrap();
        let event = events.recv_blocking().unwrap();
        assert_eq!(event, AgentEvent::Done { error: Some("connection lost".into()) });
        assert!(exited(&process));
        assert!(!process.stop_requested());
    }

    #[test]
    fn stopping_ends_the_process_and_reports_it() {
        let grace = Duration::from_secs(30);
        let (process, rx) = shell("echo ready; exec sleep 60", grace);
        assert_eq!(rx.recv_blocking(), Ok(AgentEvent::Text("ready".into())));
        let start = Instant::now();
        process.stop();
        assert_eq!(rest(&rx), vec![AgentEvent::Stopped]);
        assert!(start.elapsed() < grace, "it should exit when asked to");
        assert!(exited(&process));
    }

    #[test]
    fn a_process_that_ignores_the_request_is_killed() {
        let script = "trap '' TERM; echo ready; exec sleep 60";
        let (process, rx) = shell(script, Duration::from_millis(200));
        assert_eq!(rx.recv_blocking(), Ok(AgentEvent::Text("ready".into())));
        process.stop();
        assert_eq!(rest(&rx), vec![AgentEvent::Stopped]);
        assert!(exited(&process));
    }

    // Windows has no polite stop signal, so there is no handler to run.
    #[cfg(unix)]
    #[test]
    fn a_result_printed_while_stopping_is_dropped() {
        let script = "trap 'echo bye; echo done; exit' TERM; echo ready; \
                      while :; do sleep 0.05; done";
        let (process, rx) = shell(script, Duration::from_secs(30));
        assert_eq!(rx.recv_blocking(), Ok(AgentEvent::Text("ready".into())));
        process.stop();
        assert_eq!(rest(&rx), vec![AgentEvent::Text("bye".into()), AgentEvent::Stopped]);
    }

    #[test]
    fn stopping_after_the_exit_changes_nothing() {
        let (process, rx) = shell("echo done", Duration::from_secs(30));
        assert_eq!(rest(&rx), vec![AgentEvent::Done { error: None }]);
        process.stop();
        assert!(!process.stop_requested());
    }

    #[test]
    fn exiting_without_a_result_is_an_error() {
        let (_process, rx) = shell("exit 1", Duration::from_secs(30));
        let error = Some("exited without a result".into());
        assert_eq!(rest(&rx), vec![AgentEvent::Done { error }]);
    }

    #[test]
    fn dropping_the_receiver_stops_the_process() {
        let script = "while :; do echo tick; sleep 0.02; done";
        let (process, rx) = shell(script, Duration::from_secs(30));
        drop(rx);
        let start = Instant::now();
        while !exited(&process) {
            assert!(start.elapsed() < Duration::from_secs(10), "still running");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_failed_driver_ends_the_child_and_reports_the_error() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exec sleep 60"]);
        let start = Instant::now();
        let (process, rx) = spawn_with_grace(cmd, |_, _, _| {
            Err(io::Error::other("provider protocol failed"))
        }, Duration::from_millis(100)).unwrap();
        assert_eq!(rest(&rx), vec![AgentEvent::Done { error: Some("provider protocol failed".into()) }]);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(exited(&process));
    }

    #[test]
    fn a_stalled_pipe_does_not_block_sends_or_stop() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "trap '' TERM; echo ready; exec sleep 60"]);
        let (sender, receiver) = std::sync::mpsc::channel();
        let (process, rx) = spawn_with_grace(cmd, move |input, output, events| {
            sender.send(input).unwrap();
            for line in BufReader::new(output).lines() {
                events.send_blocking(AgentEvent::Text(line?)).map_err(io::Error::other)?;
            }
            Ok(())
        }, Duration::from_millis(100)).unwrap();
        let writer = receiver.recv().unwrap();
        assert_eq!(rx.recv_blocking(), Ok(AgentEvent::Text("ready".into())));
        let payload = serde_json::Value::String("x".repeat(4 * 1024 * 1024));
        let start = Instant::now();
        writer.send(payload).unwrap();
        let mut full = false;
        for _ in 0..32 {
            if let Err(error) = writer.send(serde_json::json!({"message":"queued"})) {
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                full = true;
                break;
            }
        }
        assert!(full, "a stalled provider must have a bounded input queue");
        process.stop_with(|| writer.send(serde_json::json!({"interrupt":true})));
        assert!(start.elapsed() < Duration::from_millis(500), "sending blocked the caller");
        drop(writer);
        assert_eq!(rest(&rx).last(), Some(&AgentEvent::Stopped));
        assert!(start.elapsed() < Duration::from_secs(3), "Stop failed to kill the stalled provider");
        assert!(exited(&process));
    }

    #[test]
    fn bare_names_are_found_with_path_extensions_in_order() {
        let base = std::env::temp_dir().join(format!("kiln-path-{}", std::process::id()));
        let (first, second) = (base.join("first"), base.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("codex.cmd"), "").unwrap();
        std::fs::write(second.join("codex.exe"), "").unwrap();
        std::fs::write(second.join("claude.exe"), "").unwrap();
        std::fs::write(second.join("claude.cmd"), "").unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        let find = |name: &str| find_on_path(OsStr::new(name), Some(path.clone()), ".COM;.EXE;.BAT;.CMD");
        // The first folder wins, then the first extension within it.
        assert_eq!(find("codex"), Some(first.join("codex.cmd")));
        assert_eq!(find("claude"), Some(second.join("claude.exe")));
        assert_eq!(find("git"), None);
        assert_eq!(find("claude.exe"), None);
        assert_eq!(find("bin/claude"), None);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn bare_names_without_extensions_must_be_executable() {
        use std::os::unix::fs::PermissionsExt;
        let base = std::env::temp_dir().join(format!("kiln-exec-{}", std::process::id()));
        let (first, second) = (base.join("first"), base.join("second"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("claude"), "").unwrap();
        std::fs::write(second.join("claude"), "").unwrap();
        std::fs::set_permissions(second.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        let find = |name: &str| find_on_path(OsStr::new(name), Some(path.clone()), "");
        // The first folder's file is not executable, so the second one is found.
        assert_eq!(find("claude"), Some(second.join("claude")));
        assert_eq!(find("codex"), None);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
