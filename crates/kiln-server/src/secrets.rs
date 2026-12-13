//! The server's environment file, and 1Password references.
//!
//! `service.env` in the data folder sets environment variables for the server
//! and every agent it starts, such as an API key. Each line is `NAME=value`,
//! taken literally: no shell expansion, and quotes only around the whole
//! value. A value that is a 1Password reference, `op://vault/item/field`, is
//! read with the 1Password CLI when the server starts, so the secret itself
//! never sits in a file. On a headless server `op` signs in with a service
//! account (`OP_SERVICE_ACCOUNT_TOKEN`) or a Connect server
//! (`OP_CONNECT_HOST` and `OP_CONNECT_TOKEN`), set in the same file.

use crate::sys;
use std::path::Path;
use std::time::Duration;

pub const SERVICE_ENV: &str = "service.env";
/// Names the file may not set: the service decides these.
pub const RESERVED: &[&str] = &["PATH", "HOME", "USER", "KILN_SERVER_DIR", "STATE_DIRECTORY"];
const OP_TIMEOUT: Duration = Duration::from_secs(60);

/// One setting of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub name: String,
    pub value: String,
}

impl Setting {
    pub fn is_reference(&self) -> bool {
        self.value.starts_with("op://")
    }
}

/// Read the settings in `path`; none when there is no file.
pub fn read_env(path: &Path) -> Result<Vec<Setting>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Could not read {}: {e}", path.display())),
    };
    parse_env(&text).map_err(|(line, problem)| format!("{} line {line}: {problem}", path.display()))
}

fn parse_env(text: &str) -> Result<Vec<Setting>, (usize, String)> {
    let mut settings: Vec<Setting> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (name, value) = line.split_once('=').ok_or((n + 1, "expected NAME=value".to_string()))?;
        let name = name.trim();
        if !kiln_agent::secrets::valid_name(name) {
            return Err((n + 1, format!("{name:?} is not a variable name")));
        }
        if RESERVED.contains(&name) {
            return Err((n + 1, format!("{name} is set by the service; it cannot be changed here")));
        }
        let value = value.trim();
        let value = match value.as_bytes() {
            [b'"', .., b'"'] | [b'\'', .., b'\''] if value.len() >= 2 => &value[1..value.len() - 1],
            _ => value,
        };
        settings.retain(|s| s.name != name);
        settings.push(Setting { name: name.to_string(), value: value.to_string() });
    }
    Ok(settings)
}

/// Read the secret a 1Password `reference` names, with the `op` CLI.
pub fn read_reference(reference: &str, account: Option<&str>) -> Result<String, String> {
    read_reference_with_env(reference, account, &[])
}

pub fn read_reference_with_env(reference: &str, account: Option<&str>, settings: &[Setting]) -> Result<String, String> {
    if !reference.starts_with("op://") {
        return Err(format!("{reference} is not a 1Password reference (op://vault/item/field)."));
    }
    let mut args = vec!["read", "--no-newline"];
    if let Some(account) = account {
        args.extend(["--account", account]);
    }
    args.push(reference);
    let mut op = kiln_agent::process::command("op");
    op.args(args).envs(settings.iter().filter(|s| !s.is_reference()).map(|s| (&s.name, &s.value)));
    let output = sys::run_command(&mut op, "op", OP_TIMEOUT).map_err(|e| {
        format!("{e}. Install the 1Password CLI on the server to use op:// references.")
    })?;
    if !output.success {
        let reason = output.reason();
        let hint = if reason.contains("sign in") || reason.contains("signed in") || reason.contains("authoriz")
            || reason.contains("account") || reason.contains("session")
        {
            " Sign `op` in for the server's account: on a headless server put OP_SERVICE_ACCOUNT_TOKEN, or \
             OP_CONNECT_HOST and OP_CONNECT_TOKEN, in service.env."
        } else {
            ""
        };
        return Err(format!("1Password could not read {reference}: {reason}.{hint}"));
    }
    Ok(output.stdout)
}

/// Set the variables of `service.env` in `data` for the server and its agents,
/// reading 1Password references. Runs before any other thread starts. Returns
/// problems with single settings, which are left out.
pub fn apply_env(data: &Path, account: Option<&str>) -> Result<Vec<String>, String> {
    let settings = read_env(&data.join(SERVICE_ENV))?;
    // `op` itself may need the plain settings, such as a service account token.
    for setting in settings.iter().filter(|s| !s.is_reference()) {
        std::env::set_var(&setting.name, &setting.value);
    }
    let mut problems = Vec::new();
    for setting in settings.iter().filter(|s| s.is_reference()) {
        match read_reference(&setting.value, account) {
            Ok(value) => std::env::set_var(&setting.name, value),
            Err(e) => problems.push(format!("{}: {e}", setting.name)),
        }
    }
    Ok(problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_literal() {
        let settings = parse_env(
            "# keys\nANTHROPIC_API_KEY=sk-1 # not a comment\nexport QUOTED=\"a b # c\"\nREF=op://Dev/Item/key\nREF=op://Dev/Item/other\nEMPTY=\nHOMEY='$HOME'\n",
        )
        .unwrap();
        let value = |name: &str| settings.iter().find(|s| s.name == name).unwrap().value.clone();
        assert_eq!(value("ANTHROPIC_API_KEY"), "sk-1 # not a comment");
        assert_eq!(value("QUOTED"), "a b # c");
        assert_eq!(value("REF"), "op://Dev/Item/other");
        assert_eq!(value("EMPTY"), "");
        assert_eq!(value("HOMEY"), "$HOME");
        assert_eq!(settings.len(), 5);
        assert!(settings.iter().find(|s| s.name == "REF").unwrap().is_reference());
    }

    #[test]
    fn reserved_and_bad_lines_are_refused() {
        assert_eq!(parse_env("A=1\nPATH=/tmp\n").unwrap_err().0, 2);
        assert!(parse_env("not a setting").is_err());
        assert!(parse_env("1A=b").is_err());
    }

    #[test]
    fn only_references_are_read() {
        assert!(read_reference("vault/item", None).unwrap_err().contains("not a 1Password reference"));
    }
}
