//! System notifications contain no conversation content.
use kiln_agent::AgentEvent;

pub(crate) fn for_event(event: &AgentEvent, enabled: bool, canceled: bool) -> Option<&'static str> {
    if !enabled || canceled {
        return None;
    }
    match event {
        AgentEvent::Done { error: None } => Some("An agent finished its turn."),
        AgentEvent::Done { error: Some(_) } => Some("An agent encountered an error."),
        AgentEvent::ApprovalRequested(request) if !request.questions.is_empty() => Some("An agent has a question for you."),
        AgentEvent::ApprovalRequested(_) => Some("An agent needs your approval."),
        _ => None,
    }
}

pub(crate) fn show(body: &'static str) {
    // Desktop notification services can block; never wait for them on the UI thread.
    let _ = std::thread::Builder::new()
        .name("system-notification".into())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            if let Err(error) = initialize_macos_notifications() {
                log::warn!("could not initialize system notifications: {error}");
                return;
            }

            if let Err(error) = notify_rust::Notification::new()
                .appname("Kiln")
                .summary("Kiln")
                .body(body)
                .show()
            {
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
