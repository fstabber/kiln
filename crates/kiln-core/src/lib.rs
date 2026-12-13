//! Domain model for Kiln. No UI and no I/O: everything here is plain data
//! so the privacy policy can be tested without a window.

pub mod checkout;
pub mod commands;
pub mod goal;
pub mod policy;
pub mod project_commands;
pub mod release;
pub mod remote;
pub mod settings;
pub mod store;
pub mod title;
pub mod usage;

pub use checkout::Checkout;
pub use settings::{Appearance, Detail, Fetch, FollowUp, Palette, Settings};
pub use store::{
    Agent, Attachment, AttachmentContent, ContextUsage, Part, Prompt, Quote, QUOTE_COMMENT_LIMIT, QUOTE_CONTEXT, QUOTE_TEXT_LIMIT, Effort, Message, ModelChoice, Project,
    Role, Status, Store, Thread, NEW_THREAD_TITLE, OPENCODE_DEFAULT_MODEL,
};
