//! Keeping the computer from idle sleep while threads work.

/// Whether this platform can hold off sleep, so the setting is offered.
pub const SUPPORTED: bool = cfg!(target_os = "macos");

/// Holds off idle system and display sleep while on. Released when dropped,
/// and by the system when the app exits.
#[derive(Default)]
pub struct KeepAwake {
    held: bool,
}

impl KeepAwake {
    /// Hold or release; does nothing when already in that state.
    pub fn set(&mut self, on: bool) {
        if on != self.held {
            self.held = on;
            native(on);
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}

#[cfg(target_os = "macos")]
fn native(on: bool) {
    unsafe extern "C" {
        fn kiln_keep_awake(on: bool);
    }
    // SAFETY: the native side only begins or ends a process activity.
    unsafe { kiln_keep_awake(on) }
}

#[cfg(not(target_os = "macos"))]
fn native(_: bool) {}
