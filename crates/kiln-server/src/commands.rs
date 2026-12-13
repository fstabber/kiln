//! Project commands the server runs in a checkout, such as a worktree's setup.
//! Each runs in a shell of its own process group, with the end of its output kept.

use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Output kept per command.
const TAIL_BYTES: usize = 64 << 10;
/// How long a stopped command may take to exit before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// A command that is running or ran.
pub struct Run {
    output: Arc<Mutex<Vec<u8>>>,
    stop: Arc<AtomicBool>,
    /// `None` while it runs; whether it succeeded once it ended.
    pub ended: Option<bool>,
}

impl Run {
    /// Start `command` with `sh -c` in `dir`. `on_exit` gets whether it succeeded.
    pub fn start(dir: &Path, command: &str, on_exit: impl FnOnce(bool) + Send + 'static) -> io::Result<Self> {
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg(command).current_dir(dir)
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Its own group, so stopping it reaches what it started and nothing else.
            cmd.process_group(0);
        }
        let mut child = cmd.spawn()?;
        let output = Arc::new(Mutex::new(Vec::new()));
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>),
                     child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)].into_iter().flatten() {
            let output = output.clone();
            std::thread::spawn(move || copy(pipe, &output));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        std::thread::spawn(move || {
            let mut signaled: Option<Instant> = None;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Some(status),
                    Ok(None) => {}
                    Err(_) => break None,
                }
                if stopping.load(Ordering::Relaxed) {
                    // The child is not reaped yet, so its group id is still ours.
                    let group = child.id() as i32;
                    match signaled {
                        None => {
                            signal(group, false);
                            signaled = Some(Instant::now());
                        }
                        Some(at) if at.elapsed() > STOP_GRACE => {
                            signal(group, true);
                        }
                        Some(_) => {}
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            };
            on_exit(status.is_some_and(|s| s.success()));
        });
        Ok(Self { output, stop, ended: None })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn output(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    }
}

#[cfg(unix)]
fn signal(group: i32, kill: bool) {
    let signal = if kill { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: a negative id names the process group this server created for the command.
    unsafe { libc::kill(-group, signal) };
}

#[cfg(not(unix))]
fn signal(_: i32, _: bool) {}

fn copy(mut pipe: Box<dyn Read + Send>, output: &Mutex<Vec<u8>>) {
    let mut buffer = [0u8; 8192];
    while let Ok(n) = pipe.read(&mut buffer) {
        if n == 0 {
            break;
        }
        let mut output = output.lock().unwrap_or_else(|e| e.into_inner());
        output.extend_from_slice(&buffer[..n]);
        let excess = output.len().saturating_sub(TAIL_BYTES);
        output.drain(..excess);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(rx: &std::sync::mpsc::Receiver<bool>) -> bool {
        rx.recv_timeout(Duration::from_secs(10)).expect("the command ended")
    }

    #[test]
    fn reports_success_failure_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let ok = tx.clone();
        let run = Run::start(dir.path(), "echo hello; echo oops >&2", move |s| ok.send(s).unwrap()).unwrap();
        assert!(wait(&rx));
        assert!(run.output().contains("hello") && run.output().contains("oops"));
        Run::start(dir.path(), "exit 3", move |s| tx.send(s).unwrap()).unwrap();
        assert!(!wait(&rx));
    }

    #[test]
    fn stopping_ends_the_command_and_what_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let run = Run::start(dir.path(), "sleep 30 & sleep 30; wait", move |s| tx.send(s).unwrap()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        run.stop();
        assert!(!wait(&rx));
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
