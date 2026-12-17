//! Adapters that run coding agents as local child processes.

mod acp;
pub mod acp_agent;
pub mod antigravity;
pub mod browser;
pub mod changes;
pub mod claude;
pub mod codex;
pub mod commands;
pub mod models;
pub mod opencode;
pub mod process;
pub mod project;
pub mod project_commands;
pub mod providers;
pub mod secrets;
pub mod usage;
pub mod usage_history;
pub mod visualization;
pub mod worktree;

use kiln_core::{Attachment, AttachmentContent};
use process::Process;
use serde_json::Value;
use std::io;

/// Provider-neutral event stream a thread consumes.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Session(String),
    /// The model the provider says is running this turn.
    Model(String),
    /// Models the provider advertised for this thread.
    Models(Vec<kiln_core::ModelChoice>),
    /// Settings besides the model the provider offers for this thread.
    Options(Vec<kiln_core::ProviderOption>),
    /// The permission mode the provider reports at startup.
    PermissionMode(kiln_core::policy::PermissionMode),
    /// A finished message of the agent's reply.
    Text(String),
    /// Image output supplied directly by the provider.
    Image(Attachment),
    /// Generated output saved by the provider on this machine.
    ImageFile(std::path::PathBuf),
    Visualization(visualization::Visualization),
    /// Text of the message being written, ahead of its `Text`, which repeats it whole.
    TextDelta(String),
    /// A tool call: the provider's tool name and what it was called with.
    Tool {
        name: String,
        input: String,
        /// Length of the shell source after the displayed `$ ` prompt.
        command_bytes: Option<usize>,
        /// The provider's id for the call, which a later `ToolFailed` names.
        id: Option<String>,
    },
    /// The call with this id ended in failure.
    ToolFailed(String),
    /// A live request that the provider is waiting for Kiln to answer.
    ApprovalRequested(ApprovalRequest),
    /// The provider cleared a live request, for example on interruption.
    ApprovalResolved(ApprovalId),
    Notice(String),
    /// The provider's reply to the queued follow-up being sent to a live turn.
    QueuedSteer(Result<(), String>),
    /// The provider's goal for the thread changed; `None` when it was cleared.
    Goal(Option<kiln_core::goal::Goal>),
    /// The provider is retrying its connection; the existing turn still owns the work.
    Reconnecting,
    /// The provider began compacting the conversation's context.
    Compacting,
    /// The provider replaced earlier turns with a summary. `auto` when it did
    /// so on its own; the context sizes before and after, when known.
    Compacted { auto: bool, before: Option<u64>, after: Option<u64> },
    /// How full the session's context is now.
    Context(kiln_core::ContextUsage),
    /// The commands the provider offers in this session.
    Commands(Vec<kiln_core::commands::ProviderCommand>),
    /// The commands the agent has running in the background, now. `idle` is
    /// set while nothing else is happening and the turn only waits for them.
    Background { tasks: Vec<BackgroundTask>, idle: bool },
    /// The turn finished. `error` carries a message when it failed.
    Done { error: Option<String> },
    /// The turn was stopped on request and its process has exited.
    Stopped,
}

/// A command the agent left running in the background.
#[derive(Debug, Clone, PartialEq)]
pub struct BackgroundTask {
    /// How the provider names it, for stopping it.
    pub id: String,
    /// What it runs, or what the agent called it.
    pub description: String,
    /// The end of what it has printed, when the provider reports it.
    pub output: String,
    /// A file the provider writes the output to, for providers that do not
    /// report it. Read it with [`tail_file`].
    pub output_file: Option<std::path::PathBuf>,
    /// The provider can stop it alone.
    pub stoppable: bool,
}

impl BackgroundTask {
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self { id: id.into(), description: description.into(), output: String::new(), output_file: None, stoppable: true }
    }
}

/// The end of a file, at most `max` bytes, or nothing when it cannot be read.
pub fn tail_file(path: &std::path::Path, max: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let read = || -> std::io::Result<Vec<u8>> {
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(max)))?;
        let mut bytes = Vec::new();
        file.take(max).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    read().map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
}

/// Names a live request within its turn.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalId(pub(crate) Value);

/// An action the provider holds until the user allows or denies it, or
/// questions it holds until the user answers them.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub id: ApprovalId,
    pub tool: String,
    pub summary: String,
    /// Not empty when the agent asks rather than seeks approval.
    pub questions: Vec<Question>,
    /// What allowing it lets the agent do; empty for questions.
    pub needs: Vec<kiln_core::policy::Capability>,
    pub(crate) reply: Reply,
}

/// A question the agent asks, with answers to pick from.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    /// A short label for the question, such as "Database".
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    /// More than one option may be picked.
    pub multiple: bool,
    /// The user may type an answer of their own.
    pub custom: bool,
    /// What is typed is a secret and stays out of the transcript.
    pub secret: bool,
    /// How the provider names the question in the answer.
    pub(crate) key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// What an answer must carry back to the provider.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    /// A plain accept or decline.
    Decision,
    /// Only the permissions that were displayed may be granted.
    Permissions(Value),
    /// The tool runs with exactly the input that was displayed.
    Input(Value),
    /// Answers to the questions, keyed as the provider named them.
    Answers,
    AcpPermission { allow_once: String, reject_once: Option<String> },
    AcpForm,
}

fn reply_image(mime: &str, base64: &str) -> AgentEvent {
    if base64.len() > 14 * 1024 * 1024 || !matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
        return AgentEvent::Notice("This reply contains an oversized or unsupported image.".into());
    }
    AgentEvent::Image(Attachment {
        name: "Agent image".into(),
        content: AttachmentContent::Image { mime: mime.into(), base64: base64.into() },
    })
}

/// Text attachments go into the prompt as named content, even outside the checkout.
fn prompt_text(text: &str, attachments: &[Attachment]) -> String {
    use std::fmt::Write;
    let mut prompt = text.to_owned();
    for attachment in attachments {
        if let AttachmentContent::Text(content) = &attachment.content {
            let _ = write!(prompt, "\n\nAttached text file {:?} ({} bytes):\n{content}",
                attachment.name, content.len());
        }
    }
    prompt
}

/// The live connection of a turn, for answering its requests and stopping it.
#[derive(Clone)]
pub enum Client {
    Claude(claude::Client),
    Codex(codex::Client),
    OpenCode(opencode::Client),
    Antigravity(antigravity::Client),
    Acp(acp_agent::Client),
}

impl Client {
    pub fn respond(&self, request: &ApprovalRequest, allow: bool) -> io::Result<()> {
        match self {
            Client::Claude(client) => client.respond(request, allow),
            Client::Codex(client) => client.respond(request, allow),
            Client::OpenCode(client) => client.respond(request, allow),
            Client::Antigravity(client) => client.respond(request, allow),
            Client::Acp(client) => client.respond(request, allow),
        }
    }

    /// Answer the questions of `request`, one list of answers per question,
    /// or `None` when the user dismissed them.
    pub fn answer(&self, request: &ApprovalRequest, answers: Option<&[Vec<String>]>) -> io::Result<()> {
        match self {
            Client::Claude(client) => client.answer_questions(request, answers),
            Client::Codex(client) => client.answer_questions(request, answers),
            Client::OpenCode(client) => client.answer_questions(request, answers),
            Client::Antigravity(client) => client.answer(request, answers),
            Client::Acp(client) => client.answer(request, answers),
        }
    }

    /// Send guidance to the running turn. Every provider folds it into the turn.
    pub fn steer(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        match self {
            Client::Claude(client) => client.steer_with(text, attachments),
            Client::Codex(client) => client.steer_with(text, attachments),
            Client::OpenCode(client) => client.steer_with(text, attachments),
            Client::Antigravity(_) => Err(io::Error::other("Queue a follow-up until the Antigravity turn ends")),
            Client::Acp(_) => Err(io::Error::other("Queue a follow-up until the agent's turn ends")),
        }
    }

    /// Try only the current turn. A successful write is followed by a
    /// `QueuedSteer` event when the provider replies.
    pub fn steer_queued(&self, text: &str, attachments: &[Attachment]) -> io::Result<()> {
        match self {
            Client::Claude(client) => client.steer_queued(text, attachments),
            Client::Codex(client) => client.steer_queued(text, attachments),
            Client::OpenCode(client) => client.steer_queued(text, attachments),
            Client::Antigravity(_) => Err(io::Error::other("Antigravity follow-ups run after the current turn")),
            Client::Acp(_) => Err(io::Error::other("Follow-ups to this agent run after the current turn")),
        }
    }

    /// Stop one background command without ending the turn.
    pub fn stop_background(&self, id: &str) -> io::Result<()> {
        match self {
            Client::Claude(client) => client.stop_background(id),
            Client::Codex(client) => client.stop_background(id),
            Client::OpenCode(client) => client.stop_background(id),
            Client::Antigravity(_) => Err(io::Error::other("Stop the Antigravity turn to interrupt its tools")),
            Client::Acp(_) => Err(io::Error::other("Stop the agent's turn to interrupt its tools")),
        }
    }

    /// Pause, resume or clear the thread's goal in the running turn. Claude
    /// holds its goal inside the turn and cannot take a change until it ends.
    pub fn goal(&self, command: &kiln_core::goal::Command) -> io::Result<()> {
        self.send_goal(command, false)
    }

    pub fn queued_goal(&self, command: &kiln_core::goal::Command) -> io::Result<()> {
        self.send_goal(command, true)
    }

    fn send_goal(&self, command: &kiln_core::goal::Command, queued: bool) -> io::Result<()> {
        match self {
            Client::Codex(client) => client.goal(command, queued),
            Client::OpenCode(client) => client.goal(command, queued),
            Client::Claude(_) | Client::Antigravity(_) | Client::Acp(_) => {
                Err(io::Error::other("this agent cannot change its goal while it works; stop the turn first"))
            }
        }
    }

    /// Ask the agent to stop through its protocol, then end the process.
    pub fn stop(&self, process: &Process) {
        match self {
            Client::Claude(client) => client.stop(process),
            Client::Codex(client) => client.stop(process),
            Client::OpenCode(client) => client.stop(process),
            Client::Antigravity(client) => client.stop(process),
            Client::Acp(client) => client.stop(process),
        }
    }
}
