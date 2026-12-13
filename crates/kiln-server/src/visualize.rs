//! Previews of the visualizations agents publish, rendered with a headless
//! Chromium when the server has one. The document may run its own scripts but
//! reaches nothing: a content policy allows no loads, and the browser has no
//! working proxy or name resolution and a throwaway profile.

use base64::{engine::general_purpose::STANDARD, Engine};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The size the desktop app renders previews at.
const WIDTH: u32 = 640;
const HEIGHT: u32 = 360;
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PNG: usize = 4 << 20;
const BROWSERS: &[&str] = &["chromium", "chromium-browser", "google-chrome", "google-chrome-stable", "headless_shell"];

/// The browser to render with: the configured one, or the first found on PATH.
pub fn find(configured: Option<&Path>) -> Option<PathBuf> {
    match configured {
        Some(path) => Some(path.to_path_buf()),
        None => BROWSERS.iter().find_map(kiln_agent::process::find),
    }
}

/// A headless Chromium that renders previews.
#[derive(Debug, Clone)]
pub struct Browser {
    pub path: PathBuf,
    /// Run it in its sandbox, as it should be unless the host cannot provide one.
    pub sandbox: bool,
}

impl Browser {
    /// Render `html` to a PNG, as base64.
    pub fn render(&self, scratch: &Path, html: &str, dark: bool) -> Result<Arc<str>, String> {
        render(&self.path, self.sandbox, scratch, html, dark)
    }
}

pub const UNAVAILABLE: &str =
    "Install Chromium on the server, or set `preview_browser` in config.toml, to render visualization previews. \
     `kiln-server browser setup` checks the rest.";

/// The Kiln palette's colors, light then dark, as the desktop app themes visualizations.
const COLORS: [[(&str, &str); 7]; 2] = [
    [("bg", "#fbfaf8"), ("text", "#292524"), ("muted", "#78716c"), ("border", "#1c191714"),
     ("fill", "#f4f2ee"), ("accent", "#b4593a"), ("on-accent", "#ffffff")],
    [("bg", "#1b1918"), ("text", "#e8e2d9"), ("muted", "#9c958e"), ("border", "#eee7dd14"),
     ("fill", "#211f1d"), ("accent", "#d68664"), ("on-accent", "#1b1918")],
];

fn document(html: &str, dark: bool) -> String {
    let mut root = String::from(if dark { "color-scheme:dark;" } else { "color-scheme:light;" });
    for (name, color) in COLORS[usize::from(dark)] {
        root.push_str(&format!("--kiln-{name}:{color};"));
    }
    format!(
        "<!doctype html><meta charset=utf-8>\
         <meta http-equiv=Content-Security-Policy content=\"default-src 'none'; script-src 'unsafe-inline'; \
         style-src 'unsafe-inline'; img-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'; \
         worker-src 'none'; frame-src 'none'\">\
         <style>:root{{{root}background:var(--kiln-bg);color:var(--kiln-text);font:14px/1.55 system-ui;\
         accent-color:var(--kiln-accent)}}body{{margin:0}}button,input,select,textarea{{font:inherit}}\
         h1,h2,h3{{font-size:1em;font-weight:600;margin:0 0 .5em}}svg text{{font-family:inherit}}</style>{html}"
    )
}

/// Render `html` to a PNG, as base64.
pub fn render(browser: &Path, sandbox: bool, scratch: &Path, html: &str, dark: bool) -> Result<Arc<str>, String> {
    let dir = scratch.join(format!("visualization-{}", crate::auth::random_hex::<8>()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not make {}: {e}", dir.display()))?;
    let result = render_in(browser, sandbox, &dir, html, dark);
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn render_in(browser: &Path, sandbox: bool, dir: &Path, html: &str, dark: bool) -> Result<Arc<str>, String> {
    let page = dir.join("index.html");
    let shot = dir.join("preview.png");
    std::fs::write(&page, document(html, dark)).map_err(|e| e.to_string())?;
    let mut cmd = kiln_agent::process::command(browser);
    if !sandbox {
        cmd.arg("--no-sandbox");
    }
    cmd.args([
        "--headless=new", "--disable-gpu", "--hide-scrollbars", "--mute-audio",
        "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-default-apps",
        "--disable-background-networking", "--disable-component-update", "--disable-sync",
        "--disable-breakpad", "--disable-domain-reliability",
        // Nothing resolves and nothing connects, whatever the document asks for.
        "--host-resolver-rules=MAP * ~NOTFOUND", "--proxy-server=127.0.0.1:9", "--proxy-bypass-list=<-loopback>",
        "--virtual-time-budget=3000",
    ])
    .arg(format!("--window-size={WIDTH},{HEIGHT}"))
    .arg(format!("--user-data-dir={}", dir.join("profile").display()))
    .arg(format!("--screenshot={}", shot.display()))
    .arg(format!("file://{}", page.display()))
    .current_dir(dir)
    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("Could not start {}: {e}", browser.display()))?;
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(mut stderr) = stderr {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < TIMEOUT => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                // Only the browser this function started is killed.
                let _ = child.kill();
                let _ = child.wait();
                return Err("The visualization preview timed out.".into());
            }
        }
    };
    let errors = errors.join().unwrap_or_default();
    let png = std::fs::read(&shot).map_err(|_| {
        let last = errors.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("no output");
        format!("Chromium could not render the preview ({status}): {last}")
    })?;
    if png.is_empty() || png.len() > MAX_PNG {
        return Err("The visualization preview is empty or too large.".into());
    }
    Ok(STANDARD.encode(png).into())
}

/// `kiln-server browser setup`: check that this host can run headless
/// Chromium, and offer to fix what it can.
pub fn setup(configured: Option<&Path>, sandbox: bool, scratch: &Path, yes: bool) -> Result<(), String> {
    let Some(path) = find(configured) else {
        return Err(format!("No Chromium or Chrome found (looked for {}). {}", BROWSERS.join(", "), install_hint()));
    };
    let version = crate::sys::run(&path.to_string_lossy(), &["--version"], Duration::from_secs(20))
        .ok()
        .filter(|output| output.success)
        .map(|output| output.stdout.trim().to_string())
        .unwrap_or_else(|| "version unknown".into());
    println!("Browser     {} ({version})", path.display());
    let resolved = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
    if resolved.starts_with("/snap") {
        println!(
            "Warning     This is the Snap package, which cannot read Kiln's files. Install Chromium or Chrome \
             from another source and set `preview_browser` in config.toml."
        );
    }
    let fonts = crate::sys::run("fc-list", &[], Duration::from_secs(20))
        .map(|output| output.stdout.lines().count())
        .unwrap_or(0);
    if fonts == 0 {
        println!("Fonts       none found; previews will show boxes for text. {}", font_hint());
    } else {
        println!("Fonts       {fonts} found");
    }
    if sandbox {
        sandbox_setup(&resolved, yes)?;
    } else {
        println!("Sandbox     off (`browser_sandbox = false` in config.toml)");
    }
    print!("Test        rendering a preview… ");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    match render(&path, sandbox, scratch, "<p>Kiln</p>", false) {
        Ok(_) => {
            println!("ok");
            println!("\nPreviews work. Restart the server if it is running: `kiln-server service restart`.");
            Ok(())
        }
        Err(error) => {
            println!("failed");
            let without = sandbox && render(&path, false, scratch, "<p>Kiln</p>", false).is_ok();
            let advice = if without {
                "It works without Chromium's sandbox. Fix the sandbox as above, or, where the host cannot give one \
                 (some containers), set `browser_sandbox = false` in config.toml."
                    .to_string()
            } else if error.contains("shared libraries") {
                format!("Chromium is missing system libraries. {}", install_hint())
            } else {
                "See the error above.".to_string()
            };
            Err(format!("{error}\n{advice}"))
        }
    }
}

/// Chromium sandboxes itself with user namespaces. Some systems restrict them
/// to programs AppArmor allows, or turn them off.
fn sandbox_setup(browser: &Path, yes: bool) -> Result<(), String> {
    let read = |path: &str| std::fs::read_to_string(path).ok().map(|text| text.trim().to_string());
    if read("/proc/sys/kernel/apparmor_restrict_unprivileged_userns").as_deref() == Some("1") {
        let profile = Path::new(APPARMOR_PROFILE);
        let text = apparmor_profile(browser);
        if std::fs::read_to_string(profile).ok().as_deref() == Some(text.as_str()) {
            println!("Sandbox     AppArmor allows {} to sandbox itself", browser.display());
            return Ok(());
        }
        println!("Sandbox     AppArmor keeps {} from making its sandbox.", browser.display());
        println!("            Allowing it writes {APPARMOR_PROFILE} and loads it, with sudo:\n");
        println!("{}", text.lines().map(|l| format!("              {l}")).collect::<Vec<_>>().join("\n"));
        if !yes && !crate::sys::confirm("\n            Write and load it?", true) {
            println!("            Skipped.");
            return Ok(());
        }
        let tmp = std::env::temp_dir().join(format!("kiln-server-apparmor-{}", crate::auth::random_hex::<4>()));
        std::fs::write(&tmp, &text).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
        let installed = crate::sys::interactive("sudo", &["install", "-m", "644", &tmp.to_string_lossy(), APPARMOR_PROFILE])
            .and_then(|()| crate::sys::interactive("sudo", &["apparmor_parser", "-r", APPARMOR_PROFILE]));
        let _ = std::fs::remove_file(&tmp);
        installed?;
        println!("Sandbox     allowed");
        return Ok(());
    }
    match read("/proc/sys/kernel/unprivileged_userns_clone").as_deref() {
        Some("0") => println!(
            "Sandbox     user namespaces are off. Turn them on with \
             `sudo sysctl -w kernel.unprivileged_userns_clone=1` (and in /etc/sysctl.d to keep it), \
             or set `browser_sandbox = false`."
        ),
        _ if read("/proc/sys/user/max_user_namespaces").as_deref() == Some("0") => println!(
            "Sandbox     user namespaces are off (user.max_user_namespaces = 0). Raise it with sysctl, \
             or set `browser_sandbox = false`."
        ),
        _ => println!("Sandbox     user namespaces available"),
    }
    Ok(())
}

const APPARMOR_PROFILE: &str = "/etc/apparmor.d/kiln-server-chromium";

fn apparmor_profile(browser: &Path) -> String {
    format!(
        "# Lets Kiln Server's preview browser make its sandbox. Written by `kiln-server browser setup`.\n\
         abi <abi/4.0>,\n\
         include <tunables/global>\n\
         \n\
         profile kiln-server-chromium {} flags=(unconfined) {{\n  userns,\n\n  include if exists <local/kiln-server-chromium>\n}}\n",
        browser.display()
    )
}

/// How to install a browser on this distribution.
fn install_hint() -> String {
    match distribution().as_str() {
        "debian" | "ubuntu" => "Install it, for example `sudo apt install chromium` (Debian) or Google Chrome's .deb \
            (Ubuntu's chromium is a Snap, which cannot read Kiln's files).".into(),
        "fedora" | "rhel" | "centos" => "Install it with `sudo dnf install chromium`.".into(),
        "arch" => "Install it with `sudo pacman -S chromium`.".into(),
        "nixos" => "Add `pkgs.chromium` to the server's packages (the NixOS module's `browser` option does this).".into(),
        _ => "Install Chromium or Chrome with your package manager.".into(),
    }
}

fn font_hint() -> String {
    match distribution().as_str() {
        "debian" | "ubuntu" => "Install `fonts-liberation` and `fonts-noto-color-emoji`.".into(),
        "fedora" | "rhel" | "centos" => "Install `liberation-fonts` and `google-noto-emoji-color-fonts`.".into(),
        "arch" => "Install `ttf-liberation` and `noto-fonts-emoji`.".into(),
        _ => "Install a few fonts, such as Liberation and Noto.".into(),
    }
}

fn distribution() -> String {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| release.lines().find_map(|line| line.strip_prefix(key)).map(|v| v.trim_matches('"').to_string());
    let id = field("ID=").unwrap_or_default();
    let like = field("ID_LIKE=").unwrap_or_default();
    ["debian", "ubuntu", "fedora", "rhel", "centos", "arch", "nixos"]
        .into_iter()
        .find(|known| id == *known || like.split(' ').any(|l| l == *known))
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_document_allows_no_loads_and_carries_the_theme() {
        let light = document("<p>Hi</p>", false);
        assert!(light.contains("default-src 'none'") && light.contains("--kiln-accent:#b4593a"));
        assert!(light.ends_with("<p>Hi</p>"));
        assert!(document("", true).contains("color-scheme:dark;"));
    }

    #[test]
    fn a_missing_browser_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let error = render(Path::new("/nonexistent/chromium"), true, dir.path(), "<p>x</p>", false).unwrap_err();
        assert!(error.contains("Could not start"), "{error}");
    }

    #[test]
    fn the_apparmor_profile_names_the_browser() {
        let profile = apparmor_profile(Path::new("/usr/lib/chromium/chromium"));
        assert!(profile.contains("profile kiln-server-chromium /usr/lib/chromium/chromium flags=(unconfined)"));
        assert!(profile.contains("userns,"));
    }
}
