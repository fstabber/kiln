//! Releases and their signatures, shared with Kiln Server.

pub use kiln_core::release::*;

/// This build came from the release workflow. Builds from source or Nix, such as
/// one of the latest `main`, are not releases.
pub fn is_release() -> bool {
    option_env!("KILN_RELEASE").is_some()
}

/// What marks this build in the sidebar and Settings: the maturity stage for a
/// release, "Dev" for anything else, so the two cannot be mistaken for each other.
pub fn badge() -> Option<&'static str> {
    if is_release() { channel() } else { Some("Dev") }
}
