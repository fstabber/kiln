//! System notifications contain no conversation content.
use kiln_agent::AgentEvent;

pub(crate) fn for_event(event: &AgentEvent, enabled: bool, canceled: bool) -> Option<&'static str> {
    if !enabled || canceled {
        return None;
    }
    match event {
        AgentEvent::Done { error: None } => Some("An agent finished its turn."),
        AgentEvent::Done { error: Some(_) } => Some("An agent encountered an error."),
        AgentEvent::ApprovalRequested(_) => Some("An agent needs your approval."),
        _ => None,
    }
}

pub(crate) fn show(body: &'static str) {
    // Desktop notification services can block; never wait for them on the UI thread.
    let _ = std::thread::Builder::new()
        .name("system-notification".into())
        .spawn(move || {
            if let Err(error) = notify_rust::Notification::new()
                .appname("Kiln")
                .summary("Kiln")
                .body(body)
                .show()
            {
                eprintln!("kiln: could not deliver system notification: {error}");
            }
        });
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
