//! Whether each provider's command-line tool is installed where Kiln looks for it.

use kiln_core::Agent;
use std::io::Read;
use std::path::PathBuf;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

/// How long a provider may take to print its version.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// A provider's tool as found on this computer.
#[derive(Debug, Clone, PartialEq)]
pub struct Installed {
    pub path: PathBuf,
    /// The first line the tool prints for `--version`, when it printed one.
    pub version: Option<String>,
}

/// The program Kiln runs for `agent`.
pub fn program(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude",
        Agent::Codex => "codex",
        Agent::OpenCode => "opencode",
    }
}

/// Look for `agent`'s tool the way a turn would start it, and ask its version.
/// Runs a process; call off the main thread.
pub fn detect(agent: Agent) -> Option<Installed> {
    let path = crate::process::find(program(agent))?;
    let version = version(agent, &path);
    Some(Installed { path, version })
}

fn version(agent: Agent, path: &std::path::Path) -> Option<String> {
    let mut cmd = crate::process::command(path);
    cmd.arg("--version")
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if agent == Agent::Claude {
        cmd.env("DISABLE_TELEMETRY", "1")
            .env("DISABLE_ERROR_REPORTING", "1")
            .env("DISABLE_AUTOUPDATER", "1");
    }
    if agent == Agent::OpenCode {
        cmd.env("OPENCODE_DISABLE_AUTOUPDATE", "1");
    }
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < VERSION_TIMEOUT => thread::sleep(Duration::from_millis(20)),
            _ => {
                // Only the child spawned above is killed.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    first_line(&out)
}

fn first_line(out: &str) -> Option<String> {
    out.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_first_line_with_text() {
        assert_eq!(first_line("\n  2.1.0 (Claude Code)\nmore\n").as_deref(), Some("2.1.0 (Claude Code)"));
        assert_eq!(first_line(" \n\n"), None);
    }

    #[test]
    fn programs_match_provider_labels() {
        for agent in Agent::ALL {
            assert_eq!(program(agent), agent.label());
        }
    }
}
