//! Secrets an agent asks the user for, kept out of the conversation.
//!
//! The `request_secret` tool and Kiln meet in a private folder per thread.
//! The tool writes `NAME.request` with the agent's reason, then waits. Kiln
//! shows the request on the user's devices and writes the value to `NAME`, or
//! writes `NAME.declined`. The tool answers the agent with the file's path,
//! never the value, so shell commands can read it without it entering the
//! transcript.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// How long the tool waits for the user.
pub const WAIT: Duration = Duration::from_secs(15 * 60);
/// How long a saved value stays readable.
pub const KEEP: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_REASON: usize = 300;
const POLL: Duration = Duration::from_millis(250);

/// A name like an environment variable: a letter or `_`, then letters, digits or `_`.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn value_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

pub fn request_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.request"))
}

pub fn declined_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.declined"))
}

/// The requests waiting in `dir`: each name with its reason.
pub fn waiting(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<(String, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().to_str()?.to_string();
            let name = file.strip_suffix(".request")?.to_string();
            if !valid_name(&name) {
                return None;
            }
            let text = std::fs::read(entry.path()).ok()?;
            let reason = serde_json::from_slice::<Value>(&text).ok()?["reason"].as_str()?.to_string();
            Some((name, reason))
        })
        .collect();
    found.sort();
    found
}

/// Write `contents` so readers see all of it or nothing, readable only by this account.
pub fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(contents)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

fn fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| SystemTime::now().duration_since(at).ok())
        .is_some_and(|age| age < KEEP)
}

pub(crate) fn tool() -> Value {
    json!({
        "name": crate::visualization::SECRET_TOOL,
        "description": "Ask the user for a secret, such as an API key, token or password, without it entering the conversation. \
            The user types it, or picks a password manager item, on their own device. On success you get the path of a private \
            file holding the value, readable for 24 hours; use it in shell commands as \"$(cat PATH)\". Never print, log, \
            echo or commit the value, and do not ask for it in chat.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "pattern": "^[A-Za-z_][A-Za-z0-9_]{0,63}$",
                          "description": "An environment-style name, such as STRIPE_TEST_KEY." },
                "reason": { "type": "string", "maxLength": MAX_REASON,
                            "description": "One sentence on what it is for, shown to the user." }
            },
            "required": ["name", "reason"],
            "additionalProperties": false
        },
        "annotations": { "readOnlyHint": true, "openWorldHint": false }
    })
}

/// Ask for the secret `args` names and wait for the user's answer.
pub(crate) fn call(dir: &Path, args: &Value) -> Value {
    call_waiting(dir, args, WAIT)
}

fn call_waiting(dir: &Path, args: &Value, wait: Duration) -> Value {
    let text = |error: bool, text: String| json!({ "isError": error, "content": [{ "type": "text", "text": text }] });
    let name = args["name"].as_str().unwrap_or_default();
    if !valid_name(name) {
        return text(true, "Give the secret an environment-style name, such as STRIPE_TEST_KEY.".into());
    }
    let reason = args["reason"].as_str().unwrap_or_default().trim();
    if reason.is_empty() || reason.chars().count() > MAX_REASON {
        return text(true, format!("Say in one sentence, at most {MAX_REASON} characters, what the secret is for."));
    }
    let value = value_path(dir, name);
    let saved = |value: &Path| text(false, format!(
        "The user saved {name} in {}. Read it in shell commands as \"$(cat {})\". Do not print it.",
        value.display(), value.display()
    ));
    if fresh(&value) {
        return saved(&value);
    }
    let _ = std::fs::remove_file(&value);
    let declined = declined_path(dir, name);
    let _ = std::fs::remove_file(&declined);
    let request = request_path(dir, name);
    if let Err(e) = write_private(&request, json!({ "reason": reason }).to_string().as_bytes()) {
        return text(true, format!("Could not ask for the secret: {e}"));
    }
    let started = Instant::now();
    while started.elapsed() < wait {
        if fresh(&value) {
            let _ = std::fs::remove_file(&request);
            return saved(&value);
        }
        if declined.exists() {
            let _ = std::fs::remove_file(&declined);
            let _ = std::fs::remove_file(&request);
            return text(false, format!("The user declined to give {name}. Go on without it, or explain why it is needed."));
        }
        if !request.exists() {
            return text(false, format!("The request for {name} was withdrawn."));
        }
        std::thread::sleep(POLL);
    }
    let _ = std::fs::remove_file(&request);
    text(true, format!("The user has not answered the request for {name}. Ask again later if it is still needed."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_look_like_environment_variables() {
        assert!(valid_name("STRIPE_TEST_KEY") && valid_name("_x1"));
        assert!(!valid_name("1KEY") && !valid_name("../etc") && !valid_name("A-B") && !valid_name(""));
    }

    #[test]
    fn a_request_waits_for_a_value_and_answers_with_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let user = std::thread::spawn(move || {
            while waiting(&path).is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(waiting(&path), [("API_KEY".to_string(), "Call the API".to_string())]);
            write_private(&value_path(&path, "API_KEY"), b"s3cret").unwrap();
        });
        let reply = call_waiting(dir.path(), &json!({"name": "API_KEY", "reason": "Call the API"}), Duration::from_secs(10));
        user.join().unwrap();
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert_eq!(reply["isError"], false);
        assert!(text.contains(&value_path(dir.path(), "API_KEY").display().to_string()) && !text.contains("s3cret"));
        assert!(waiting(dir.path()).is_empty());
        // A value already given is reused without asking again.
        let again = call_waiting(dir.path(), &json!({"name": "API_KEY", "reason": "Again"}), Duration::ZERO);
        assert_eq!(again["isError"], false);
    }

    #[test]
    fn a_declined_or_unanswered_request_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_path_buf();
        let user = std::thread::spawn(move || {
            while waiting(&path).is_empty() {
                std::thread::sleep(Duration::from_millis(10));
            }
            write_private(&declined_path(&path, "TOKEN"), b"").unwrap();
        });
        let reply = call_waiting(dir.path(), &json!({"name": "TOKEN", "reason": "Deploy"}), Duration::from_secs(10));
        user.join().unwrap();
        assert!(reply["content"][0]["text"].as_str().unwrap().contains("declined"));
        let late = call_waiting(dir.path(), &json!({"name": "OTHER", "reason": "Deploy"}), Duration::from_millis(50));
        assert_eq!(late["isError"], true);
        assert!(waiting(dir.path()).is_empty());
    }
}
