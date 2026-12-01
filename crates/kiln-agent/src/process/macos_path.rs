//! Finder launches do not inherit terminal shell setup. Keep discovery and
//! every helper's PATH identical without changing the process-wide environment.
use std::ffi::OsString;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub(super) fn get() -> Option<&'static OsString> {
    static PATH: OnceLock<Option<OsString>> = OnceLock::new();
    PATH.get_or_init(|| {
        let inherited = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/zsh".into());
        let shell_path = read_shell_path(&shell);
        // Nix's shell initialization can itself depend on PATH inherited from
        // the terminal. Also cover common standalone and package-manager installs.
        let mut fallback = vec![];
        if let Some(home) = home {
            for dir in [".nix-profile/bin", ".local/bin", ".cargo/bin", ".bun/bin"] {
                fallback.push(home.join(dir));
            }
        }
        fallback.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/run/current-system/sw/bin",
                "/usr/bin",
                "/bin",
                "/usr/sbin",
                "/sbin",
            ]
            .map(PathBuf::from),
        );
        merge(shell_path, inherited, fallback)
    })
    .as_ref()
}

fn merge(
    shell: Option<OsString>,
    inherited: Option<OsString>,
    fallback: Vec<PathBuf>,
) -> Option<OsString> {
    let mut dirs = Vec::new();
    for path in [shell, inherited].into_iter().flatten() {
        for dir in std::env::split_paths(&path) {
            if dir.is_absolute() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    for dir in fallback {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).ok()
}

fn read_shell_path(shell: &std::ffi::OsStr) -> Option<OsString> {
    let mut child = Command::new(shell)
        .args(["-ilc", "printf '\\n__KILN_PATH__%s\\n' \"$PATH\""])
        .current_dir(std::env::var_os("HOME").unwrap_or_else(|| "/".into()))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    // Drain while waiting so noisy startup files cannot fill the pipe.
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.take(1024 * 1024).read_to_end(&mut out);
        out
    });
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if start.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    // A shell startup background job may hold stdout open after the shell exits.
    while !reader.is_finished() {
        if start.elapsed() >= Duration::from_secs(3) {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    use std::os::unix::ffi::OsStringExt;
    let out = reader.join().ok()?;
    out.split(|b| *b == b'\n')
        .rev()
        .find_map(|line| {
            line.strip_prefix(b"__KILN_PATH__")
                .filter(|p| !p.is_empty())
        })
        .map(|path| OsString::from_vec(path.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_path_keeps_shell_order_and_adds_install_locations() {
        let path = merge(
            Some("/custom/node/bin:/usr/bin".into()),
            Some("/usr/bin:/bin".into()),
            vec!["/Users/test/.nix-profile/bin".into(), "/bin".into()],
        )
        .unwrap();
        assert_eq!(
            path,
            "/custom/node/bin:/usr/bin:/bin:/Users/test/.nix-profile/bin"
        );
    }

    #[test]
    fn missing_shell_still_has_fallbacks() {
        assert_eq!(
            merge(
                None,
                Some("/usr/bin".into()),
                vec!["/opt/homebrew/bin".into()]
            )
            .unwrap(),
            "/usr/bin:/opt/homebrew/bin"
        );
        assert!(read_shell_path(std::ffi::OsStr::new("/nonexistent/kiln-shell")).is_none());
    }
}
