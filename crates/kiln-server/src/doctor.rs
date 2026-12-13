//! `kiln-server doctor`: check the setup, and repair what can be repaired.

use crate::auth::Auth;
use crate::config::{self, Config};
use crate::{service, sys, tls};
use kiln_core::Agent;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Scratch files older than this are left over from a crash.
const STALE: Duration = Duration::from_secs(60 * 60);
const LOW_DISK: u64 = 1 << 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Ok,
    Note,
    Problem,
}

/// A repair doctor can make.
#[derive(Debug, Clone, PartialEq)]
enum Fix {
    /// Make the data folder private to the server's account.
    PrivateData(PathBuf),
    /// Remove leftover scratch folders.
    RemoveScratch(Vec<PathBuf>),
    /// Remove secrets agents asked for more than a day ago.
    RemoveSecrets(Vec<PathBuf>),
    EnableLinger,
}

impl Fix {
    fn describe(&self) -> String {
        match self {
            Fix::PrivateData(dir) => format!("make {} readable only by this account", dir.display()),
            Fix::RemoveScratch(paths) => format!("remove {} leftover preview folder(s)", paths.len()),
            Fix::RemoveSecrets(paths) => format!("remove {} expired secret file(s)", paths.len()),
            Fix::EnableLinger => format!("turn on lingering for {}, so the service starts at boot", sys::user_name()),
        }
    }

    fn apply(&self) -> Result<(), String> {
        match self {
            Fix::PrivateData(dir) => config::create_private_dir(dir).map_err(|e| e.to_string()),
            Fix::RemoveScratch(paths) => paths.iter().try_for_each(|p| std::fs::remove_dir_all(p).map_err(|e| e.to_string())),
            Fix::RemoveSecrets(paths) => paths.iter().try_for_each(|p| std::fs::remove_file(p).map_err(|e| e.to_string())),
            Fix::EnableLinger => service::enable_linger(),
        }
    }
}

struct Report {
    problems: usize,
    fixes: Vec<Fix>,
}

impl Report {
    fn line(&mut self, level: Level, label: &str, text: impl AsRef<str>) {
        let mark = match level {
            Level::Ok => "ok",
            Level::Note => "--",
            Level::Problem => "!!",
        };
        if level == Level::Problem {
            self.problems += 1;
        }
        println!("{mark} {label:<12} {}", text.as_ref());
    }

    fn fix(&mut self, level: Level, label: &str, text: impl AsRef<str>, fix: Fix) {
        self.line(level, label, format!("{} (fixable: {})", text.as_ref(), fix.describe()));
        self.fixes.push(fix);
    }
}

pub fn run(data: &Path, fix: bool, dry_run: bool) -> Result<(), String> {
    let mut report = Report { problems: 0, fixes: Vec::new() };
    check(data, &mut report);
    if !report.fixes.is_empty() {
        println!();
        if dry_run {
            println!("`kiln-server doctor --fix` would:");
            for fix in &report.fixes {
                println!("  {}", fix.describe());
            }
        } else if fix || sys::confirm(&format!("Make {} repair(s)?", report.fixes.len()), true) {
            for repair in &report.fixes {
                match repair.apply() {
                    Ok(()) => println!("Done: {}", repair.describe()),
                    Err(e) => println!("Could not {}: {e}", repair.describe()),
                }
            }
            if matches!(service::state(), state if state.active()) {
                println!("Restart the server to pick up the repairs: `kiln-server service restart`.");
            }
        }
    }
    match report.problems {
        0 => Ok(()),
        n => Err(format!("{n} problem(s) need attention.")),
    }
}

fn check(data: &Path, report: &mut Report) {
    if sys::uid() == 0 {
        report.line(Level::Problem, "Account", "running as root; run Kiln Server as an ordinary account");
    } else {
        report.line(Level::Ok, "Account", sys::user_name());
    }

    // The data folder.
    match std::fs::metadata(data) {
        Ok(meta) => {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                report.fix(Level::Problem, "Data", format!("{} is readable by other accounts", data.display()), Fix::PrivateData(data.to_path_buf()));
            } else {
                report.line(Level::Ok, "Data", data.display().to_string());
            }
        }
        Err(_) => {
            report.line(Level::Problem, "Data", format!("{} does not exist; run `kiln-server init`", data.display()));
            return;
        }
    }

    let config = match Config::load(data) {
        Ok(config) => {
            report.line(Level::Ok, "Config", data.join(config::CONFIG_FILE).display().to_string());
            config
        }
        Err(e) => {
            report.line(Level::Problem, "Config", e);
            return;
        }
    };

    match tls::Certs::load(&config.cert_path(data), &config.key_path(data)) {
        Ok(certs) => report.line(Level::Ok, "Certificate", format!("SHA-256 {}", certs.fingerprint)),
        Err(e) => report.line(Level::Problem, "Certificate", e),
    }

    let (plan, node) = crate::cli::current_plan(data, &config);
    match node {
        None => report.line(Level::Note, "Tailscale", "off (`tailscale = true` in config.toml offers it)"),
        Some(Err(e)) => report.line(Level::Problem, "Tailscale", e),
        Some(Ok(node)) if !node.can_issue => report.line(
            Level::Problem,
            "Tailscale",
            format!("{} has no certificates: turn on HTTPS for the tailnet in the admin console", node.name),
        ),
        Some(Ok(node)) if !data.join("tls/tailscale.crt").exists() => {
            report.line(Level::Note, "Tailscale", format!("{}: the server gets its certificate when it starts", node.name))
        }
        Some(Ok(node)) => report.line(Level::Ok, "Tailscale", format!("{} with a certificate from Tailscale", node.name)),
    }
    let state = service::state();
    for addr in &plan.listen {
        match std::net::TcpListener::bind(addr) {
            Ok(_) => report.line(Level::Ok, "Listen", format!("{addr} is free")),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && is_kiln_server(addr) => {
                report.line(Level::Ok, "Listen", format!("{addr} is in use by the running server"))
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => report.line(
                Level::Problem,
                "Listen",
                format!("{addr} is in use by another program; choose another port in config.toml"),
            ),
            Err(e) => report.line(Level::Problem, "Listen", crate::api::bind_error(*addr, &e)),
        }
    }
    let routes: Vec<String> = plan.routes.iter().map(|r| format!("{} {}", r.kind.label(), r.url)).collect();
    report.line(Level::Ok, "Routes", routes.join(", "));
    if plan.routes.iter().all(|r| r.kind == kiln_core::remote::RouteKind::Local) {
        report.line(Level::Note, "Routes", "only this machine reaches the server; set `lan` or `tailscale` in config.toml");
    }

    // Settings and secrets.
    if !crate::cli::check_secrets(data, &config) {
        report.problems += 1;
    }

    // Agents.
    let mut found = 0;
    for agent in Agent::ALL {
        let program = kiln_agent::providers::program(agent);
        if kiln_agent::providers::detect(agent).is_some() {
            found += 1;
            report.line(Level::Ok, "Agent", format!("{} ({program})", agent.name()));
        } else {
            report.line(Level::Note, "Agent", format!("{} not found: `{program}` is not on PATH", agent.name()));
        }
    }
    if found == 0 {
        report.line(Level::Problem, "Agent", "no agent command line tool is on PATH; install one and sign in");
    }
    if state.installed {
        report.line(Level::Note, "Agent", "the service uses the PATH it was installed with; reinstall it after adding tools");
    }

    // Previews.
    match crate::visualize::find(config.preview_browser.as_deref()) {
        Some(path) => report.line(
            Level::Ok,
            "Browser",
            format!("{}{}", path.display(), if config.browser_sandbox { "" } else { ", sandbox off" }),
        ),
        None => report.line(Level::Note, "Browser", "none: previews are not rendered; see `kiln-server browser setup`"),
    }

    // The service.
    if !state.installed {
        report.line(Level::Note, "Service", "not installed; `kiln-server service install` runs the server at boot");
    } else {
        let level = if state.active() { Level::Ok } else { Level::Problem };
        report.line(level, "Service", &state.state);
        if !state.linger {
            report.fix(Level::Problem, "Service", "lingering is off: the server stops at logout and does not start at boot", Fix::EnableLinger);
        }
        report.line(Level::Note, "OOM shield", if state.protected { "on" } else { "off (`kiln-server service protect`)" });
    }

    // Devices.
    match Auth::new(data).devices() {
        Ok(devices) => {
            let waiting = devices.iter().filter(|d| d.pending).count();
            report.line(Level::Ok, "Devices", format!("{} paired, {waiting} waiting for approval", devices.len() - waiting));
        }
        Err(e) => report.line(Level::Problem, "Devices", e.to_string()),
    }

    // Storage.
    let state_file = data.join("state.json");
    if let Ok(meta) = std::fs::metadata(&state_file) {
        report.line(Level::Ok, "Storage", format!("state.json is {}", size(meta.len())));
    }
    let scratch: Vec<PathBuf> = old_entries(&data.join("tmp"), STALE).into_iter()
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("visualization-")))
        .collect();
    if !scratch.is_empty() {
        report.fix(Level::Note, "Storage", format!("{} leftover preview folder(s)", scratch.len()), Fix::RemoveScratch(scratch));
    }
    let secrets: Vec<PathBuf> = std::fs::read_dir(data.join("secrets")).into_iter().flatten().flatten()
        .flat_map(|dir| old_entries(&dir.path(), kiln_agent::secrets::KEEP))
        .collect();
    if !secrets.is_empty() {
        report.fix(Level::Note, "Storage", format!("{} expired secret file(s)", secrets.len()), Fix::RemoveSecrets(secrets));
    }
    if let Some(free) = free_space(data) {
        let level = if free < LOW_DISK { Level::Problem } else { Level::Ok };
        report.line(level, "Storage", format!("{} free", size(free)));
    }
}

/// Whether Kiln Server answers at `addr`: to plain HTTP it says it wants TLS.
fn is_kiln_server(addr: &std::net::SocketAddr) -> bool {
    use std::io::{Read, Write};
    let target = if addr.ip().is_unspecified() { std::net::SocketAddr::from(([127, 0, 0, 1], addr.port())) } else { *addr };
    let Ok(mut tcp) = std::net::TcpStream::connect_timeout(&target, Duration::from_secs(2)) else { return false };
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(2)));
    if tcp.write_all(b"GET /v1/health HTTP/1.1\r\nHost: doctor\r\nConnection: close\r\n\r\n").is_err() {
        return false;
    }
    let mut reply = Vec::new();
    let _ = tcp.take(4096).read_to_end(&mut reply);
    String::from_utf8_lossy(&reply).contains("\"tls_required\"")
}

fn old_entries(dir: &Path, age: Duration) -> Vec<PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|entry| entry.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > age))
        .map(|entry| entry.path())
        .collect()
}

fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: statvfs fills the zeroed struct for a NUL-terminated path.
    unsafe {
        let mut stat: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut stat) == 0).then(|| stat.f_bavail as u64 * stat.f_frsize as u64)
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
        _ => format!("{:.1} GiB", bytes as f64 / 1_073_741_824.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_read_well() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(3 << 20), "3.0 MiB");
        assert!(free_space(Path::new("/")).is_some());
    }
}
