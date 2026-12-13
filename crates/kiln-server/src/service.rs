//! `kiln-server service`: run the server at boot as a systemd user service.
//!
//! The service belongs to the account that installs it, so agents run with
//! that account's sign-ins and tools. Lingering lets it start at boot and keep
//! running after the account logs out. `protect` shields it from the kernel's
//! out-of-memory killer; the server then starts agents at the normal score so
//! a runaway build is stopped first.

use crate::sys;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const UNIT: &str = "kiln-server.service";
const TIMEOUT: Duration = Duration::from_secs(60);
const PROTECT_SCORE: i32 = -900;
const DROP_IN: &str = "50-kiln-server-oom.conf";

/// Where the user unit lives.
pub fn unit_path() -> Result<PathBuf, String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or("Could not find the configuration folder: HOME is not set.")?;
    Ok(config.join("systemd/user").join(UNIT))
}

fn systemctl(args: &[&str]) -> Result<sys::Output, String> {
    let mut all = vec!["--user"];
    all.extend(args);
    sys::run("systemctl", &all, TIMEOUT)
}

fn systemctl_ok(args: &[&str]) -> Result<(), String> {
    let output = systemctl(args)?;
    if output.success {
        Ok(())
    } else {
        Err(format!("`systemctl --user {}` failed: {}", args.join(" "), output.reason()))
    }
}

/// What systemd says about the user service.
#[derive(Debug, Default, serde::Serialize)]
pub struct State {
    pub installed: bool,
    /// Such as `active (running)`.
    pub state: String,
    pub enabled: bool,
    /// The account's services start at boot and survive logout.
    pub linger: bool,
    pub pid: Option<u32>,
    /// Shielded from the out-of-memory killer.
    pub protected: bool,
}

impl State {
    pub fn active(&self) -> bool {
        self.state.starts_with("active")
    }
}

pub fn state() -> State {
    let mut state = State { installed: unit_path().is_ok_and(|p| p.exists()), ..State::default() };
    if let Ok(output) = systemctl(&["show", UNIT, "-p", "ActiveState,SubState,UnitFileState,MainPID"]) {
        let field = |name: &str| {
            output.stdout.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix('=')).unwrap_or_default().to_string()
        };
        state.state = format!("{} ({})", field("ActiveState"), field("SubState"));
        state.enabled = field("UnitFileState") == "enabled";
        state.installed |= !matches!(field("UnitFileState").as_str(), "" | "not-found");
        state.pid = field("MainPID").parse().ok().filter(|pid| *pid != 0);
    }
    state.linger = linger();
    state.protected = Path::new(&protect_drop_in(&format!("user@{}.service", sys::uid()))).exists();
    state
}

fn linger() -> bool {
    sys::run("loginctl", &["show-user", &sys::user_name(), "-p", "Linger"], TIMEOUT)
        .is_ok_and(|output| output.stdout.trim() == "Linger=yes")
}

/// Turn on lingering for this account, asking for sudo only when needed.
pub fn enable_linger() -> Result<(), String> {
    let user = sys::user_name();
    if sys::run("loginctl", &["enable-linger", &user], TIMEOUT).is_ok_and(|o| o.success) && linger() {
        return Ok(());
    }
    println!("Starting at boot needs lingering for {user}; asking sudo.");
    sys::interactive("sudo", &["loginctl", "enable-linger", &user])
}

/// The path the unit should run: a link on PATH that leads to this program,
/// such as a Nix profile's, so updates there take effect; else this program.
fn program() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Could not find this program: {e}"))?;
    let real = std::fs::canonicalize(&exe).unwrap_or(exe.clone());
    let on_path = kiln_agent::process::find("kiln-server")
        .filter(|found| std::fs::canonicalize(found).is_ok_and(|f| f == real))
        .filter(|found| !sys::in_nix_store(found));
    Ok(on_path.unwrap_or(real))
}

/// Quote for a systemd unit line, escaping its specifiers.
fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
}

fn unit(program: &Path, data: &Path, path: &str) -> String {
    format!(
        "# Written by `kiln-server service install`; run it again to update this file.\n\
         # Settings for the server and its agents go in {env}, not here.\n\
         [Unit]\n\
         Description=Kiln Server\n\
         Documentation=https://github.com/fstabber/kiln/blob/main/docs/server.md\n\
         After=network-online.target\n\
         \n\
         [Service]\n\
         Type=exec\n\
         ExecStart={program} --data-dir {data} serve\n\
         Environment={path}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         # Signal only the server first, so it stops its agents itself and can continue\n\
         # their turns after it starts again.\n\
         KillMode=mixed\n\
         TimeoutStopSec=30\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        env = data.join(crate::secrets::SERVICE_ENV).display(),
        program = quote(&program.to_string_lossy()),
        data = quote(&data.to_string_lossy()),
        path = quote(&format!("PATH={path}")),
    )
}

const ENV_TEMPLATE: &str = "\
# Environment for Kiln Server and the agents it runs. One NAME=value per line,
# taken literally: no shell expansion. Restart the server after changing it
# (`kiln-server service restart`). PATH and HOME are set by the service.
#
# A 1Password reference is read when the server starts:
# ANTHROPIC_API_KEY=op://Dev/Anthropic/credential
# On a headless server, sign the 1Password CLI in with a service account:
# OP_SERVICE_ACCOUNT_TOKEN=ops_...
";

pub fn install(data: &Path) -> Result<(), String> {
    refuse_root()?;
    crate::config::Config::load(data)?;
    let path = unit_path()?;
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(format!(
            "{} is managed elsewhere, such as by Home Manager. Change the service there.",
            path.display()
        ));
    }
    if Path::new("/etc/systemd/system").join(UNIT).exists() {
        println!("Note: a system-wide {UNIT} is installed too. Run only one of them.");
    }
    let program = program()?;
    let search = std::env::var("PATH").unwrap_or_default();
    let mut dirs: Vec<String> = std::env::split_paths(&search).map(|p| p.display().to_string()).collect();
    if let Some(dir) = program.parent().map(|d| d.display().to_string()).filter(|d| !dirs.contains(d)) {
        dirs.push(dir);
    }
    let contents = unit(&program, data, &dirs.join(":"));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, contents).map_err(|e| format!("Could not write {}: {e}", path.display()))?;
    println!("Wrote {}", path.display());
    let env = data.join(crate::secrets::SERVICE_ENV);
    if !env.exists() {
        crate::config::write_private(&env, ENV_TEMPLATE.as_bytes())
            .map_err(|e| format!("Could not write {}: {e}", env.display()))?;
        println!("Wrote {}", env.display());
    }
    systemctl_ok(&["daemon-reload"])?;
    systemctl_ok(&["enable", UNIT])?;
    systemctl_ok(&["restart", UNIT])?;
    println!("Started {UNIT}, running {}", program.display());
    if let Err(e) = enable_linger() {
        println!("Could not turn on lingering ({e}). Without it the server stops when you log out.");
    }
    println!();
    status_text(&state());
    Ok(())
}

pub fn status() -> Result<(), String> {
    status_text(&state());
    Ok(())
}

fn status_text(state: &State) {
    if !state.installed {
        println!("Service      not installed. `kiln-server service install` runs the server at boot.");
        return;
    }
    println!("Service      {UNIT}: {}{}", state.state, state.pid.map(|p| format!(", PID {p}")).unwrap_or_default());
    let boot = match (state.enabled, state.linger) {
        (true, true) => "yes".to_string(),
        (false, _) => "no: the service is not enabled (`kiln-server service install`)".to_string(),
        (true, false) => format!("no: lingering is off (`sudo loginctl enable-linger {}`)", sys::user_name()),
    };
    println!("At boot      {boot}");
    println!("OOM shield   {}", if state.protected { "on" } else { "off (`kiln-server service protect`)" });
    println!("Logs         journalctl --user -u kiln-server -f");
}

pub fn restart() -> Result<(), String> {
    systemctl_ok(&["restart", UNIT])?;
    println!("Restarted {UNIT}. Turns it interrupted continue on their own.");
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    let path = unit_path()?;
    if !path.exists() {
        return Err(format!("{} is not installed.", path.display()));
    }
    let _ = systemctl(&["disable", "--now", UNIT]);
    std::fs::remove_file(&path).map_err(|e| format!("Could not remove {}: {e}", path.display()))?;
    systemctl_ok(&["daemon-reload"])?;
    println!("Stopped and removed {UNIT}. The data folder is kept.");
    if state().protected {
        println!("The OOM shield is still on for this account; `kiln-server service protect --undo` removes it.");
    }
    Ok(())
}

fn protect_drop_in(unit: &str) -> String {
    format!("/etc/systemd/system/{unit}.d/{DROP_IN}")
}

/// System services worth shielding too, so the server stays reachable.
const NEIGHBOURS: [&str; 3] = ["tailscaled.service", "sshd.service", "ssh.service"];

fn system_unit_loaded(unit: &str) -> bool {
    sys::run("systemctl", &["show", unit, "-p", "LoadState", "--value"], TIMEOUT)
        .is_ok_and(|output| output.stdout.trim() == "loaded")
}

fn main_pid(unit: &str) -> Option<String> {
    sys::run("systemctl", &["show", unit, "-p", "MainPID", "--value"], TIMEOUT)
        .ok()
        .map(|output| output.stdout.trim().to_string())
        .filter(|pid| !pid.is_empty() && pid != "0")
}

/// Shield the server, and optionally Tailscale and SSH, from the OOM killer.
pub fn protect(undo: bool, yes: bool) -> Result<(), String> {
    refuse_root()?;
    if Path::new("/etc/NIXOS").exists() {
        return Err("On NixOS, set `services.kiln-server.protect = true` in the NixOS module instead.".into());
    }
    let manager = format!("user@{}.service", sys::uid());
    let mut units = vec![manager.clone()];
    if undo {
        units.extend(NEIGHBOURS.iter().map(|u| u.to_string()).filter(|u| Path::new(&protect_drop_in(u)).exists()));
    } else {
        for unit in NEIGHBOURS.into_iter().filter(|u| system_unit_loaded(u)) {
            if yes || sys::confirm(&format!("Shield {unit} too, so the server stays reachable?"), true) {
                units.push(unit.to_string());
            }
        }
    }
    println!();
    for unit in &units {
        if undo {
            println!("Remove {}", protect_drop_in(unit));
        } else {
            println!("Write  {}:\n         [Service]\n         OOMScoreAdjust={PROTECT_SCORE}", protect_drop_in(unit));
        }
    }
    println!(
        "\nThe shield covers every process of {} that its service manager starts. Kiln Server starts its \
         agents and commands at the normal score, so they are stopped before it.",
        sys::user_name()
    );
    if !yes && !sys::confirm("Go ahead, with sudo?", true) {
        return Err("Nothing changed.".into());
    }
    for unit in &units {
        let file = protect_drop_in(unit);
        if undo {
            sys::interactive("sudo", &["rm", "-f", &file])?;
        } else {
            let dir = Path::new(&file).parent().expect("a folder").display().to_string();
            let tmp = std::env::temp_dir().join(format!("kiln-server-oom-{}", crate::auth::random_hex::<4>()));
            std::fs::write(&tmp, format!("[Service]\nOOMScoreAdjust={PROTECT_SCORE}\n"))
                .map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
            let done = sys::interactive("sudo", &["mkdir", "-p", &dir])
                .and_then(|()| sys::interactive("sudo", &["install", "-m", "644", &tmp.to_string_lossy(), &file]));
            let _ = std::fs::remove_file(&tmp);
            done?;
        }
    }
    sys::interactive("sudo", &["systemctl", "daemon-reload"])?;
    // Apply it to the running managers and services now, rather than at the next boot.
    for unit in &units {
        let score = if undo {
            sys::run("systemctl", &["show", unit, "-p", "OOMScoreAdjust", "--value"], TIMEOUT)
                .map(|o| o.stdout.trim().to_string())
                .unwrap_or_default()
        } else {
            PROTECT_SCORE.to_string()
        };
        if let (Some(pid), false) = (main_pid(unit), score.is_empty()) {
            let target = format!("/proc/{pid}/oom_score_adj");
            let mut tee = std::process::Command::new("sudo");
            tee.args(["tee", &target]).stdout(std::process::Stdio::null()).stdin(std::process::Stdio::piped());
            if let Ok(mut child) = tee.spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    use std::io::Write;
                    let _ = writeln!(stdin, "{score}");
                }
                let _ = child.wait();
            }
        }
    }
    if undo {
        println!("Removed the OOM shield. Run `kiln-server service restart` to restart the server without it.");
    } else {
        println!("Shielded. Run `kiln-server service restart` so the server starts with it.");
    }
    Ok(())
}

/// Running as root would give agents the run of the machine.
pub fn refuse_root() -> Result<(), String> {
    if sys::uid() == 0 {
        return Err("Kiln Server does not run as root: its agents would have the run of the machine. \
                    Run it as an ordinary account; see docs/server.md."
            .into());
    }
    Ok(())
}

/// The server's own OOM score adjustment.
pub fn own_oom_score() -> Option<i32> {
    std::fs::read_to_string("/proc/self/oom_score_adj").ok()?.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_quotes_paths_and_escapes_specifiers() {
        let text = unit(Path::new("/opt/kiln 1/kiln-server"), Path::new("/home/a/100%"), "/usr/bin:/bin");
        assert!(text.contains("ExecStart=\"/opt/kiln 1/kiln-server\" --data-dir \"/home/a/100%%\" serve"));
        assert!(text.contains("Environment=\"PATH=/usr/bin:/bin\""));
        assert!(text.contains("KillMode=mixed") && text.contains("WantedBy=default.target"));
    }
}
