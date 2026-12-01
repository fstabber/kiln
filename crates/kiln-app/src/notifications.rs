//! System notifications show the thread title and the start of the agent's message.
use kiln_agent::AgentEvent;

pub(crate) fn for_event(event: &AgentEvent, enabled: bool, canceled: bool) -> Option<&'static str> {
    if !enabled || canceled {
        return None;
    }
    match event {
        AgentEvent::Done { error: None } => Some("An agent finished its turn."),
        AgentEvent::Done { error: Some(_) } => Some("An agent encountered an error."),
        AgentEvent::ApprovalRequested(request) if !request.questions.is_empty() => {
            Some("An agent has a question for you.")
        }
        AgentEvent::ApprovalRequested(_) => Some("An agent needs your approval."),
        _ => None,
    }
}

const BODY_LIMIT: usize = 140;

/// The start of an agent message: whitespace collapsed, cut at a word where it is long.
pub(crate) fn preview(text: &str) -> Option<String> {
    let mut out = String::new();
    for word in text.split_whitespace() {
        let extra = word.chars().count() + usize::from(!out.is_empty());
        if out.chars().count() + extra > BODY_LIMIT {
            if out.is_empty() {
                out.extend(word.chars().take(BODY_LIMIT));
            }
            out.push('…');
            return Some(out);
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn show(title: String, body: String) {
    // Desktop notification services can block; never wait for them on the UI thread.
    let _ = std::thread::Builder::new()
        .name("system-notification".into())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            if let Err(error) = initialize_macos_notifications() {
                log::warn!("could not initialize system notifications: {error}");
                return;
            }

            let mut notification = notify_rust::Notification::new();
            notification.appname("Kiln").summary(&title).body(&body);

            #[cfg(windows)]
            match register_windows_app_id() {
                Ok(app_id) => {
                    notification.app_id(app_id);
                }
                Err(error) => {
                    log::warn!("could not register Kiln for system notifications: {error}")
                }
            }

            if let Err(error) = notification.show() {
                log::warn!("could not deliver system notification: {error}");
            }
        });
}

#[cfg(target_os = "macos")]
fn initialize_macos_notifications() -> Result<(), &'static str> {
    static INITIALIZED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    INITIALIZED
        .get_or_init(|| {
            // The unbundled app uses the backend's Finder fallback explicitly.
            // Automatic initialization looks up an app named "use_default" via
            // AppleScript, which opens a macOS application chooser. Serialize
            // initialization because notifications can arrive concurrently.
            notify_rust::set_application("com.apple.Finder").map_err(|error| error.to_string())
        })
        .as_ref()
        .map(|_| ())
        .map_err(String::as_str)
}

/// Windows shows a toast with the name and icon registered for its app user
/// model ID. Without one, notify-rust falls back to PowerShell's.
#[cfg(windows)]
const WINDOWS_APP_ID: &str = "Kiln.Kiln";

#[cfg(windows)]
fn register_windows_app_id() -> Result<&'static str, &'static str> {
    static REGISTERED: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    REGISTERED
        .get_or_init(|| {
            // Unpackaged apps register a display name and icon per user. The
            // icon must be an image file on disk, so keep a copy next to the state.
            let state = crate::persist::state_path();
            let dir = state.parent().ok_or("no state directory")?;
            std::fs::create_dir_all(dir).map_err(|error| error.to_string())?;
            let icon = dir.join("notification-icon.png");
            std::fs::write(&icon, include_bytes!("../../../packaging/icons/kiln.png"))
                .map_err(|error| error.to_string())?;
            let key = windows_registry::CURRENT_USER
                .create(format!(r"Software\Classes\AppUserModelId\{WINDOWS_APP_ID}"))
                .map_err(|error| error.to_string())?;
            key.set_string("DisplayName", "Kiln")
                .map_err(|error| error.to_string())?;
            key.set_string("IconUri", icon.to_string_lossy())
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map(|_| WINDOWS_APP_ID)
        .map_err(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_and_canceled_turns_are_silent() {
        let done = AgentEvent::Done { error: None };
        assert!(for_event(&done, false, false).is_none());
        assert!(for_event(&done, true, true).is_none());
        assert!(for_event(&AgentEvent::Stopped, true, false).is_none());
        assert!(for_event(&AgentEvent::TextDelta("private".into()), true, false).is_none());
    }

    #[test]
    fn previews_collapse_whitespace_and_truncate() {
        assert_eq!(preview("  Hello\n\n world  ").as_deref(), Some("Hello world"));
        assert_eq!(preview("   "), None);
        let cut = preview(&"word ".repeat(100)).unwrap();
        assert!(cut.chars().count() <= BODY_LIMIT + 1);
        assert!(cut.ends_with("word…"));
    }

    #[test]
    fn completion_and_failure_have_generic_text() {
        assert_eq!(
            for_event(&AgentEvent::Done { error: None }, true, false),
            Some("An agent finished its turn.")
        );
        assert_eq!(
            for_event(
                &AgentEvent::Done {
                    error: Some("private".into())
                },
                true,
                false
            ),
            Some("An agent encountered an error.")
        );
    }
}
