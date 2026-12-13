//! Running the system's own tools: `tailscale`, `op`, `systemctl` and the like.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// What a finished tool printed.
#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    /// The last line of its errors, or of its output when it printed no errors.
    pub fn reason(&self) -> String {
        let last = |text: &str| text.lines().rev().find(|line| !line.trim().is_empty()).map(str::trim).map(String::from);
        last(&self.stderr).or_else(|| last(&self.stdout)).unwrap_or_else(|| "it printed nothing".into())
    }
}

/// Run `program` with `args`, giving up after `timeout`. Its input is empty, so
/// it cannot stop to ask for anything.
pub fn run(program: &str, args: &[&str], timeout: Duration) -> Result<Output, String> {
    run_command(kiln_agent::process::command(program).args(args), program, timeout)
}

pub fn run_command(cmd: &mut Command, program: &str, timeout: Duration) -> Result<Output, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("`{program}` is not installed, or not on PATH"),
        _ => format!("Could not run `{program}`: {e}"),
    })?;
    let read = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut text = String::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_string(&mut text);
            }
            text
        })
    };
    let stdout = read(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let stderr = read(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < timeout => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                // Only the process started here is stopped.
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("`{program}` did not finish within {} seconds", timeout.as_secs()));
            }
        }
    };
    Ok(Output {
        success: status.success(),
        stdout: stdout.join().unwrap_or_default(),
        stderr: stderr.join().unwrap_or_default(),
    })
}

/// Run `program` attached to this terminal, so it can ask for a password, as `sudo` does.
pub fn interactive(program: &str, args: &[&str]) -> Result<(), String> {
    let status = Command::new(program)
        .args(args)
        .status()
        .map_err(|e| format!("Could not run `{program}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{program} {}` failed ({status}).", args.join(" ")))
    }
}

/// Ask a yes or no question on the terminal; `default` when the answer is empty.
pub fn confirm(question: &str, default: bool) -> bool {
    use std::io::Write;
    print!("{question} {} ", if default { "[Y/n]" } else { "[y/N]" });
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).unwrap_or(0) == 0 {
        return default;
    }
    match answer.trim().to_ascii_lowercase().as_str() {
        "" => default,
        answer => answer.starts_with('y'),
    }
}

/// The account's user id.
pub fn uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { libc::getuid() }
}

pub fn user_name() -> String {
    std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).unwrap_or_else(|_| uid().to_string())
}

/// Whether `path` is inside the Nix store, where files never change in place.
pub fn in_nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_and_timeouts_are_reported() {
        let ok = run("sh", &["-c", "echo out; echo err >&2"], Duration::from_secs(5)).unwrap();
        assert!(ok.success && ok.stdout == "out\n" && ok.reason() == "err");
        let slow = run("sh", &["-c", "sleep 5"], Duration::from_millis(100));
        assert!(slow.unwrap_err().contains("did not finish"));
        assert!(run("kiln-no-such-tool", &[], Duration::from_secs(1)).unwrap_err().contains("not installed"));
    }
}
