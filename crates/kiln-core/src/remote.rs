//! What Kiln Server and its clients send each other. Plain data only: the
//! server and the desktop client both build on these types.
//!
//! A client pairs once, then reads a snapshot and follows [`EventBatch`]es
//! from the snapshot's `seq`. Every change after a snapshot arrives exactly
//! once, in order. When the server cannot continue from where a client left
//! off, because it restarted or the client fell too far behind, it answers
//! with `resync` and the client takes a new snapshot.

use crate::checkout::Checkout;
use crate::goal::Goal;
use crate::project_commands::{CommandConfig, Setup};
use crate::policy::PermissionMode;
use crate::store::{Agent, Attachment, Effort, Message, Status};
use serde::{Deserialize, Serialize};

/// The API version in every path, as in `/v1/state`.
pub const API_VERSION: &str = "v1";

/// How long a pairing code works after it is issued, in seconds.
pub const PAIRING_CODE_TTL_SECS: u64 = 10 * 60;

/// How long a new device may wait for approval, in seconds.
pub const APPROVAL_TTL_SECS: u64 = 10 * 60;

/// A device credential unused this long stops working, in seconds.
pub const SESSION_IDLE_SECS: u64 = 30 * 24 * 60 * 60;

/// The scheme of pairing links: `kiln://pair?code=…&fingerprint=…&route=…`.
pub const PAIR_LINK_PREFIX: &str = "kiln://pair";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// What the server calls itself, so a client can tell servers apart.
    pub name: String,
    pub version: String,
    /// The addresses that reach the server, most preferred first. Only paired
    /// devices are told them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub routes: Vec<Route>,
    /// SHA-256 of the certificate served on routes that are not `trusted`, as
    /// `AB:CD:…`. Clients pin it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fingerprint: String,
}

/// One address that reaches the server. A device credential works on all of them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub kind: RouteKind,
    /// Such as `https://192.168.1.20:7443`.
    pub url: String,
    /// The route's certificate is trusted publicly, as Tailscale's are, so
    /// clients check it the usual way rather than by fingerprint.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteKind {
    /// The local network.
    Lan,
    /// The server's Tailscale name, with a certificate from Tailscale.
    Tailscale,
    /// An address from the configuration: a VPN, a tunnel, or a public name.
    Custom,
    /// The machine itself.
    Local,
}

impl RouteKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Lan => "LAN",
            Self::Tailscale => "Tailscale",
            Self::Custom => "Custom",
            Self::Local => "This machine",
        }
    }
}

/// What a device may do. A device without a scope is refused that part of the API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Read projects, threads, transcripts and command output, and follow changes.
    #[serde(rename = "threads:read")]
    ThreadsRead,
    /// Start threads, send messages, stop and resume them, and answer the agent's requests.
    #[serde(rename = "threads:write")]
    ThreadsWrite,
    /// Add projects and change their commands.
    #[serde(rename = "projects:write")]
    ProjectsWrite,
    /// Trust, run and stop project commands.
    #[serde(rename = "commands:run")]
    CommandsRun,
    /// Supply secrets agents ask for.
    #[serde(rename = "secrets:write")]
    SecretsWrite,
    /// Pair, approve, list and revoke devices.
    #[serde(rename = "devices:manage")]
    DevicesManage,
}

impl Scope {
    pub const ALL: [Scope; 6] = [
        Scope::ThreadsRead, Scope::ThreadsWrite, Scope::ProjectsWrite,
        Scope::CommandsRun, Scope::SecretsWrite, Scope::DevicesManage,
    ];

    pub fn all() -> Vec<Scope> {
        Self::ALL.to_vec()
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::ThreadsRead => "threads:read",
            Self::ThreadsWrite => "threads:write",
            Self::ProjectsWrite => "projects:write",
            Self::CommandsRun => "commands:run",
            Self::SecretsWrite => "secrets:write",
            Self::DevicesManage => "devices:manage",
        }
    }

    pub fn parse(name: &str) -> Option<Scope> {
        Self::ALL.into_iter().find(|scope| scope.name() == name)
    }
}

/// Exchange a pairing code for a device credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub code: String,
    /// How the device is listed on the server, such as the computer's name.
    pub device_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairResponse {
    pub device: Device,
    /// The bearer token this device sends from now on. Shown only once.
    pub token: String,
    pub server: ServerInfo,
    /// When the server approves new devices, the code to show on this device
    /// until someone approves it there. The token works once they do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_code: Option<String>,
}

/// A paired device. The credential itself never leaves the server again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Unix seconds.
    pub paired_at: u64,
    /// Unix seconds, updated at most every few minutes; 0 when never seen.
    #[serde(default)]
    pub last_seen: u64,
    #[serde(default = "Scope::all")]
    pub scopes: Vec<Scope>,
    /// Waits for approval on the server before its token works.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

impl Device {
    pub fn can(&self, scope: Scope) -> bool {
        self.scopes.contains(&scope)
    }

    /// Unix seconds after which the credential stops working unless used.
    pub fn expires_at(&self) -> u64 {
        self.last_seen.max(self.paired_at) + SESSION_IDLE_SECS
    }
}

/// Make a pairing code from a paired device.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewPairing {
    /// What the new device may do; every scope the asking device has when empty.
    #[serde(default)]
    pub scopes: Vec<Scope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Pairing {
    pub code: String,
    /// Unix seconds.
    pub expires_at: u64,
    /// The code with the server's routes and fingerprint, as a `kiln://pair` link.
    pub link: String,
}

/// Approve a waiting device by the code it shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveDevice {
    pub code: String,
}

/// A secret the agent asked for. Its value never appears in the thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRequest {
    /// The environment-style name the agent gave it, such as `STRIPE_TEST_KEY`.
    pub name: String,
    /// Why the agent wants it, in its words.
    pub reason: String,
    /// Password manager references the server would accept for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
}

/// The answer to a [`SecretRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum SecretAnswer {
    Value { value: String },
    /// A 1Password reference, such as `op://Dev/Stripe/test key`, that the server resolves.
    Reference { reference: String },
    Decline,
}

/// An error the server reports. `code` is stable; `message` is for people.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectSummary {
    /// The project's folder on the server, which also names it in requests.
    pub dir: String,
    pub name: String,
    pub threads: Vec<ThreadSummary>,
}

/// What a thread list needs, without the transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadSummary {
    pub id: u64,
    /// The folder of its project on the server.
    pub project: String,
    pub title: String,
    pub agent: Agent,
    pub model: String,
    pub effort: Effort,
    pub status: Status,
    pub permission_mode: PermissionMode,
    pub checkout: Checkout,
    pub updated_at: u64,
    pub settled: bool,
    pub messages: usize,
    /// Follow-ups waiting for the running turn to end.
    pub queued: usize,
    /// An agent process is running for it now.
    pub live: bool,
    /// Requests waiting for an answer.
    pub approvals: usize,
    /// Secrets the agent waits for.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub secrets: usize,
    /// Resuming continues the stopped or interrupted work.
    pub resumable: bool,
    /// Resuming continues the provider's session, rather than sending the
    /// last request again to a new one.
    pub resumes_session: bool,
    /// The thread this one is a side chat of. Side chats stay out of thread lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_of: Option<u64>,
    /// The standing objective the agent works toward, as the provider reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<Goal>,
}

/// A thread with its whole transcript and live state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadDetail {
    /// The event sequence number this view is current as of.
    pub seq: u64,
    pub epoch: String,
    pub thread: ThreadSummary,
    pub messages: Vec<Message>,
    pub approvals: Vec<Approval>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretRequest>,
    /// Text of the reply being written, not yet a message.
    pub live_text: String,
    pub background: Vec<BackgroundTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub seq: u64,
    /// Changes when the server restarts; events from another epoch do not continue this snapshot.
    pub epoch: String,
    pub server: ServerInfo,
    /// Providers whose command line tools the server found.
    pub agents: Vec<Agent>,
    pub projects: Vec<ProjectSummary>,
}

/// A request from the agent waiting for an answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    /// Names the request within the server; never reused.
    pub id: u64,
    pub tool: String,
    pub summary: String,
    /// What allowing it lets the agent do; empty for questions.
    pub needs: Vec<String>,
    /// Not empty when the agent asks rather than seeks approval.
    pub questions: Vec<Question>,
    /// "Always allow" would grant something.
    pub can_always_allow: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub header: String,
    pub text: String,
    pub options: Vec<Choice>,
    pub multiple: bool,
    pub custom: bool,
    pub secret: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackgroundTask {
    pub description: String,
    pub output: String,
}

/// Register a folder on the server as a project.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddProject {
    pub dir: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewCheckout {
    /// Work in the project folder itself.
    #[default]
    Project,
    /// Work in a new Git worktree of the project.
    Worktree,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewThread {
    /// The folder of the project on the server.
    pub project: String,
    pub agent: Agent,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<Effort>,
    #[serde(default)]
    pub permission_mode: Option<PermissionMode>,
    #[serde(default)]
    pub checkout: NewCheckout,
    /// Picked by the client; a retried request with the same id returns the
    /// thread the first one made rather than making another.
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessage {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Picked by the client; a retried request with the same id is not sent twice.
    #[serde(default)]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sent {
    /// A turn started with it.
    Started,
    /// It waits for the running turn to end.
    Queued,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendResponse {
    pub sent: Sent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    /// Allow, and let the same tool do the same again in this thread.
    Always,
    Deny,
}

/// The answer to an [`Approval`]: a decision, or answers to its questions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Answer {
    #[serde(default)]
    pub decision: Option<Decision>,
    /// One list of chosen or typed answers per question; `None` dismisses them.
    #[serde(default)]
    pub answers: Option<Vec<Vec<String>>>,
}

/// An answer tied to the server process that issued the approval ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalAnswer {
    pub epoch: String,
    #[serde(flatten)]
    pub answer: Answer,
}

/// Uncommitted changes from a thread's server-side checkout.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutChanges {
    pub files: Vec<CheckoutFileChange>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutFileChange {
    pub path: String,
    pub patch: String,
}

/// Change a thread's goal. Sending a message that starts with `/goal` does the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GoalAction {
    Set { text: String },
    Pause,
    Resume,
    Clear,
}

/// A command a project defines, as it applies in one checkout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectCommand {
    pub name: String,
    /// The shell command it runs.
    pub command: String,
    /// Where the definition comes from, such as `.kiln/commands.json`.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<Setup>,
    /// Identifies this exact definition; trusting a command names it.
    pub approval: String,
    /// The user trusted this definition in this project.
    pub trusted: bool,
    /// Its last or current run in this checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<CommandRun>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRun {
    pub running: bool,
    /// Whether it succeeded, once it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success: Option<bool>,
}

/// The end of what a command printed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandOutput {
    pub run: CommandRun,
    pub output: String,
}

/// Trust exactly the definition a client was shown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustCommand {
    pub approval: String,
}

/// Replace a project's own commands, kept on the server beside the ones its checkouts carry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetProjectCommands {
    pub dir: String,
    pub config: CommandConfig,
}

/// One change, in the order the server made them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub seq: u64,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Change {
    Project { dir: String, name: String },
    /// A thread was made or changed. Its transcript changes arrive as messages.
    Thread { thread: ThreadSummary },
    ThreadRemoved { id: u64 },
    /// The message at `index` of thread `thread` was added.
    Message { thread: u64, index: usize, message: Message },
    /// The message at `index` changed, for example a tool call that failed.
    MessageChanged { thread: u64, index: usize, message: Message },
    /// More of the reply being written. It ends when a message arrives.
    Text { thread: u64, delta: String },
    /// The requests waiting for an answer now.
    Approvals { thread: u64, approvals: Vec<Approval> },
    Background { thread: u64, tasks: Vec<BackgroundTask> },
    /// The secrets the agent waits for now.
    Secrets { thread: u64, requests: Vec<SecretRequest> },
    /// A project command started or ended in the checkout at `dir`.
    Command { dir: String, name: String, run: CommandRun },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventBatch {
    pub epoch: String,
    /// The last sequence number this batch covers; ask for events after it next.
    pub seq: u64,
    pub events: Vec<Event>,
    /// The client cannot continue from where it was and must take a new snapshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resync: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_use_their_names() {
        for scope in Scope::ALL {
            assert_eq!(serde_json::to_value(scope).unwrap(), scope.name());
            assert_eq!(Scope::parse(scope.name()), Some(scope));
        }
        // Devices paired before scopes existed may do everything.
        let device: Device = serde_json::from_value(serde_json::json!({"id": "a", "name": "b", "paired_at": 1})).unwrap();
        assert_eq!(device.scopes, Scope::all());
    }

    #[test]
    fn events_flatten_their_change_and_name_its_type() {
        let event = Event { seq: 7, change: Change::Text { thread: 3, delta: "hi".into() } };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json, serde_json::json!({"seq": 7, "type": "text", "thread": 3, "delta": "hi"}));
        let back: Event = serde_json::from_value(json).unwrap();
        assert!(matches!(back.change, Change::Text { thread: 3, .. }));
    }
}
