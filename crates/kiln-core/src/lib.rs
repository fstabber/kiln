//! Domain model for Kiln. No UI and no I/O: everything here is plain data
//! so the privacy policy can be tested without a window.

pub mod acp;
pub mod checkout;
pub mod commands;
pub mod goal;
pub mod policy;
pub mod project_commands;
pub mod pull_request;
pub mod release;
pub mod remote;
pub mod settings;
pub mod store;
pub mod title;
pub mod usage;

pub use checkout::Checkout;
pub use settings::{Appearance, Detail, Fetch, FollowUp, Palette, Settings};
pub use store::{
    Agent, Attachment, AttachmentContent, ContextUsage, Part, Prompt, Quote, QUOTE_COMMENT_LIMIT, QUOTE_CONTEXT, QUOTE_TEXT_LIMIT, Effort, Message, ModelChoice, OptionChoice, OptionKind, OptionRole, Project, ProviderOption,
    Role, Status, Store, Thread, NEW_THREAD_TITLE, OPENCODE_DEFAULT_MODEL,
};

/// The file patches recorded for one turn.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TurnChanges {
    pub id: u64,
    pub prompt: String,
    pub files: Vec<FilePatch>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Hash, serde::Serialize, serde::Deserialize)]
pub struct FilePatch {
    pub path: String,
    pub lines: Vec<String>,
}
