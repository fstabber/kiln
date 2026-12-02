//! Local connectivity and wake observations. No probes or provider requests.

#[derive(Default)]
pub(crate) struct Monitor {
    previous: u64,
}

impl Monitor {
    pub(crate) fn poll(&mut self) -> (bool, bool) {
        #[cfg(target_os = "macos")]
        let state = {
            unsafe extern "C" { fn kiln_connection_state() -> u64; }
            // Called on the UI thread, as are the native wake notifications.
            unsafe { kiln_connection_state() }
        };
        #[cfg(not(target_os = "macos"))]
        let state = 0;
        let woke = state >> 1 != self.previous >> 1;
        self.previous = state;
        (state & 1 != 0, woke)
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(crate) struct Recovery {
    offline: bool,
    after_wake: bool,
    reconnecting: bool,
}

impl Recovery {
    pub(crate) fn observe(&mut self, offline: bool, woke: bool) {
        self.offline = offline;
        self.after_wake |= woke;
    }

    pub(crate) fn reconnecting(&mut self) {
        self.reconnecting = true;
    }

    pub(crate) fn progress(&mut self) {
        self.after_wake = false;
        self.reconnecting = false;
    }

    pub(crate) fn label(&self) -> Option<&'static str> {
        if self.offline {
            Some("Waiting for a connection…")
        } else if self.reconnecting {
            Some("Provider reconnecting…")
        } else if self.after_wake {
            Some("Awake · waiting for the provider…")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_and_wake_leave_the_existing_turn_in_control() {
        let mut recovery = Recovery::default();
        recovery.observe(true, false);
        assert_eq!(recovery.label(), Some("Waiting for a connection…"));
        recovery.observe(false, false);
        assert_eq!(recovery.label(), None);
        recovery.observe(false, true);
        assert_eq!(recovery.label(), Some("Awake · waiting for the provider…"));
        recovery.reconnecting();
        assert_eq!(recovery.label(), Some("Provider reconnecting…"));
        recovery.progress();
        assert_eq!(recovery.label(), None);
    }
}
