//! The HTTPS endpoint clients connect to, and what each request does.

use crate::auth::{Auth, Denied, PairError};
use crate::host::{Host, Refusal};
use crate::http::{self, ReadError, Request};
use kiln_core::remote::{self, ApiError, Device, PairResponse, Pairing, Scope, ServerInfo};
use serde::Serialize;
use std::io::{self, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Connections served at once; more wait in the listen queue.
const MAX_CONNECTIONS: usize = 256;
/// A connection idle this long between requests is closed.
const IDLE: Duration = Duration::from_secs(90);
/// The longest a client may wait for changes in one request.
const MAX_WAIT: Duration = Duration::from_secs(30);
/// How often a waiting client's credential is checked again.
const RECHECK: Duration = Duration::from_secs(2);
/// How long to keep trying an address that is not up yet, such as a VPN's.
const BIND_PATIENCE: Duration = Duration::from_secs(120);

pub struct Api {
    pub host: Arc<Host>,
    pub auth: Auth,
    pub tls: Arc<rustls::ServerConfig>,
    pub fingerprint: String,
    /// New devices wait for approval.
    pub require_approval: bool,
}

/// Listen on `addr`. An address that is not assigned yet is retried for a
/// while, since a VPN may come up after the server starts.
pub fn bind(addr: SocketAddr) -> Result<TcpListener, String> {
    let started = Instant::now();
    loop {
        match TcpListener::bind(addr) {
            Ok(listener) => return Ok(listener),
            Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable && started.elapsed() < BIND_PATIENCE => {
                if started.elapsed() < Duration::from_secs(1) {
                    log::warn!("{addr} is not an address of this machine yet; waiting for it (is the VPN up?)");
                }
                std::thread::sleep(Duration::from_secs(2));
            }
            Err(e) => return Err(bind_error(addr, &e)),
        }
    }
}

pub fn bind_error(addr: SocketAddr, e: &io::Error) -> String {
    let hint = match e.kind() {
        io::ErrorKind::AddrInUse => format!(
            "Something else is listening on port {}. Stop it, or choose another `listen` port in config.toml.",
            addr.port()
        ),
        io::ErrorKind::AddrNotAvailable => format!(
            "{} is not an address of this machine. Check that the VPN or network interface is up, \
             or set `listen` in config.toml to an address `ip addr` lists, or 0.0.0.0.",
            addr.ip()
        ),
        io::ErrorKind::PermissionDenied => format!(
            "This account may not listen on port {}. Choose a port above 1023 in config.toml.",
            addr.port()
        ),
        _ => "Check `listen` in config.toml.".into(),
    };
    format!("Could not listen on {addr}: {e}. {hint}")
}

impl Api {
    pub fn serve(self: Arc<Self>, listener: TcpListener) {
        let active = Arc::new(AtomicUsize::new(0));
        for stream in listener.incoming() {
            let stream = match stream {
                Ok(stream) => stream,
                Err(e) => {
                    log::warn!("could not accept a connection: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                    continue;
                }
            };
            if active.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
                log::warn!("refused a connection: {MAX_CONNECTIONS} are already open");
                continue;
            }
            active.fetch_add(1, Ordering::Relaxed);
            let api = self.clone();
            let active = active.clone();
            std::thread::spawn(move || {
                let peer = stream.peer_addr().ok();
                if let Err(e) = api.connection(stream) {
                    log::debug!("connection from {peer:?} ended: {e}");
                }
                active.fetch_sub(1, Ordering::Relaxed);
            });
        }
    }

    fn connection(&self, mut tcp: TcpStream) -> io::Result<()> {
        tcp.set_read_timeout(Some(IDLE))?;
        tcp.set_write_timeout(Some(IDLE))?;
        tcp.set_nodelay(true)?;
        let peer = tcp.peer_addr()?;
        // A TLS connection opens with a handshake record. Anything else is most
        // likely plain HTTP, which deserves an answer it can show.
        let mut first = [0u8; 1];
        if tcp.peek(&mut first)? == 1 && first[0] != 0x16 {
            log::info!("{peer} spoke plain HTTP to the TLS endpoint");
            let body = error_body("tls_required", "Kiln Server only accepts HTTPS. Use an https:// address.");
            // Read what was sent, or closing with it unread would reset the
            // connection before the client sees the answer.
            tcp.set_read_timeout(Some(Duration::from_millis(200)))?;
            let _ = io::Read::read(&mut tcp, &mut [0; 16 << 10]);
            http::write_response(&mut tcp, 400, &body, true)?;
            return tcp.shutdown(std::net::Shutdown::Write);
        }
        let mut conn = rustls::ServerConnection::new(self.tls.clone()).map_err(io::Error::other)?;
        while conn.is_handshaking() {
            if let Err(e) = conn.complete_io(&mut tcp) {
                log_handshake_failure(peer, &e, &self.fingerprint);
                return Ok(());
            }
        }
        let stream = rustls::StreamOwned::new(conn, tcp);
        let mut reader = BufReader::new(stream);
        loop {
            let request = match http::read_request(&mut reader) {
                Ok(request) => request,
                Err(ReadError::Closed) => return Ok(()),
                Err(ReadError::Bad(status, message)) => {
                    let body = error_body("bad_request", message);
                    return http::write_response(reader.get_mut(), status, &body, true);
                }
                Err(ReadError::Io(e)) => return Err(e),
            };
            let close = request.close;
            let (status, body) = self.handle(&request);
            http::write_response(reader.get_mut(), status, &body, close)?;
            if close {
                reader.get_mut().conn.send_close_notify();
                let _ = reader.get_mut().flush();
                return Ok(());
            }
        }
    }

    fn handle(&self, request: &Request) -> (u16, Vec<u8>) {
        let segments = request.segments();
        if segments.first() != Some(&remote::API_VERSION) {
            return (404, error_body("not_found", "Unknown address. Kiln Server's API is under /v1."));
        }
        let method = request.method.as_str();
        let token = request.authorization.as_deref().and_then(|value| value.strip_prefix("Bearer "));
        match (method, &segments[1..]) {
            ("GET", ["health"]) => {
                if token.is_some_and(|token| self.auth.authenticate(token.trim()).is_ok()) {
                    return json(200, &self.host.info);
                }
                return json(200, &ServerInfo { routes: Vec::new(), fingerprint: String::new(), ..self.host.info.clone() });
            }
            ("POST", ["pair"]) => return self.pair(request),
            _ => {}
        }
        let device = match token.map(|token| self.auth.authenticate(token.trim())) {
            Some(Ok(device)) => device,
            Some(Err(Denied::Pending)) => return (403, error_body(
                "awaiting_approval",
                "This device waits for approval. Approve the code it shows with `kiln-server auth approve CODE` on the server, or from a paired device.",
            )),
            _ => return (401, error_body(
                "unauthorized",
                "This device is not paired with the server, its pairing was revoked, or it went unused for 30 days. Pair it again with a new code from `kiln-server pair`.",
            )),
        };
        let needed = scope_for(method, &segments[1..]);
        if let Some(scope) = needed.filter(|scope| !device.can(*scope)) {
            return (403, error_body(
                "forbidden",
                &format!("This device may not do that: it lacks the `{}` scope. Pair it again with that scope.", scope.name()),
            ));
        }
        let thread_id = |raw: &str| raw.parse::<u64>().map_err(|_| Refusal::Invalid("Bad thread id.".into()));
        let result: Result<(u16, Vec<u8>), Refusal> = (|| match (method, &segments[1..]) {
            ("GET", ["state"]) => Ok(json(200, &self.host.snapshot())),
            ("POST", ["pairing"]) => Ok(json(201, &self.new_pairing(&device, parse(&request.body)?)?)),
            ("POST", ["devices", "approve"]) => {
                let body: remote::ApproveDevice = parse(&request.body)?;
                match self.auth.approve(&body.code).map_err(|e| Refusal::Failed(e.to_string()))? {
                    Some(approved) => {
                        log::info!("device {} approved device {} ({})", device.id, approved.id, approved.name);
                        Ok(json(200, &approved))
                    }
                    None => Err(Refusal::NotFound("No device waits with that code. Codes work for 10 minutes.".into())),
                }
            }
            ("GET", ["events"]) => Ok(self.events(request, token.unwrap_or_default())),
            ("GET", ["devices"]) => {
                let devices = self.auth.devices().map_err(|e| Refusal::Failed(e.to_string()))?;
                Ok(json(200, &devices))
            }
            ("DELETE", ["devices", id]) => {
                if self.auth.revoke(id).map_err(|e| Refusal::Failed(e.to_string()))? {
                    log::info!("device {} revoked device {id}", device.id);
                    Ok((204, Vec::new()))
                } else {
                    Err(Refusal::NotFound("There is no such device.".into()))
                }
            }
            ("POST", ["projects"]) => {
                let body: remote::AddProject = parse(&request.body)?;
                Ok(json(201, &self.host.add_project(&body.dir)?))
            }
            ("POST", ["threads"]) => Ok(json(201, &self.host.new_thread(parse(&request.body)?)?)),
            ("GET", ["threads", id]) => Ok(json(200, &self.host.thread(thread_id(id)?)?)),
            ("GET", ["threads", id, "changes"]) => Ok(json(200, &self.host.checkout_changes(thread_id(id)?)?)),
            ("POST", ["threads", id, "messages"]) => {
                let sent = self.host.send(thread_id(id)?, parse(&request.body)?)?;
                Ok(json(200, &remote::SendResponse { sent }))
            }
            ("POST", ["threads", id, "approvals", approval]) => {
                let approval = approval.parse().map_err(|_| Refusal::Invalid("Bad request id.".into()))?;
                self.host.answer(thread_id(id)?, approval, parse(&request.body)?)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "approvals", approval, "answer"]) => {
                let request: remote::ApprovalAnswer = parse(&request.body)?;
                if request.epoch != self.host.epoch {
                    return Err(Refusal::Conflict("The server restarted. Review its current requests before answering.".into()));
                }
                self.host.answer(thread_id(id)?, thread_id(approval)?, request.answer)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "stop"]) => {
                self.host.stop(thread_id(id)?)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "resume"]) => {
                self.host.resume(thread_id(id)?)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "goal"]) => {
                self.host.goal(thread_id(id)?, parse(&request.body)?)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "retitle"]) => {
                self.host.retitle(thread_id(id)?)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "side_chats"]) => Ok(json(201, &self.host.side_chat(thread_id(id)?)?)),
            ("POST", ["threads", id, "secrets", name]) => {
                self.host.answer_secret(thread_id(id)?, name, parse(&request.body)?)?;
                Ok((204, Vec::new()))
            }
            ("GET", ["threads", id, "commands"]) => Ok(json(200, &self.host.commands(thread_id(id)?)?)),
            ("GET", ["threads", id, "commands", name, "output"]) => {
                Ok(json(200, &self.host.command_output(thread_id(id)?, name)?))
            }
            ("POST", ["threads", id, "commands", name, "trust"]) => {
                let body: remote::TrustCommand = parse(&request.body)?;
                self.host.trust_command(thread_id(id)?, name, &body.approval)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "commands", name, "run"]) => {
                self.host.run_command(thread_id(id)?, name)?;
                Ok((204, Vec::new()))
            }
            ("POST", ["threads", id, "commands", name, "stop"]) => {
                self.host.stop_command(thread_id(id)?, name)?;
                Ok((204, Vec::new()))
            }
            ("PUT", ["projects", "commands"]) => {
                let body: remote::SetProjectCommands = parse(&request.body)?;
                self.host.set_project_commands(&body.dir, body.config)?;
                Ok((204, Vec::new()))
            }
            _ => Err(Refusal::NotFound("Unknown address.".into())),
        })();
        result.unwrap_or_else(|refusal| match refusal {
            Refusal::NotFound(message) => (404, error_body("not_found", &message)),
            Refusal::Conflict(message) => (409, error_body("conflict", &message)),
            Refusal::Invalid(message) => (400, error_body("invalid", &message)),
            Refusal::Failed(message) => {
                log::error!("{} {}: {message}", request.method, request.path);
                (500, error_body("failed", &message))
            }
        })
    }

    fn pair(&self, request: &Request) -> (u16, Vec<u8>) {
        let body: remote::PairRequest = match parse(&request.body) {
            Ok(body) => body,
            Err(_) => return (400, error_body("invalid", "Send a pairing code and a device name.")),
        };
        match self.auth.pair(&body.code, &body.device_name, self.require_approval) {
            Ok(paired) => {
                let device = paired.device;
                match &paired.approval_code {
                    Some(_) => log::info!(
                        "device {} ({}) paired and waits for approval",
                        device.id, device.name
                    ),
                    None => log::info!("paired device {} ({})", device.id, device.name),
                }
                let status = if paired.approval_code.is_some() { 202 } else { 201 };
                json(status, &PairResponse {
                    device,
                    token: paired.token,
                    server: self.host.info.clone(),
                    approval_code: paired.approval_code,
                })
            }
            Err(PairError::Invalid) => (401, error_body(
                "invalid_code",
                "That pairing code is wrong, expired, or already used. Run `kiln-server pair` on the server for a new one.",
            )),
            Err(PairError::TooManyAttempts) => (429, error_body(
                "too_many_attempts",
                "Too many wrong pairing codes. Wait a minute and try again.",
            )),
            Err(PairError::Io(e)) => {
                log::error!("pairing failed: {e}");
                (500, error_body("failed", "The server could not save the pairing."))
            }
        }
    }

    /// A pairing code for another device, which may do at most what `device` may.
    fn new_pairing(&self, device: &Device, request: remote::NewPairing) -> Result<Pairing, Refusal> {
        let scopes = if request.scopes.is_empty() { device.scopes.clone() } else { request.scopes };
        if let Some(scope) = scopes.iter().find(|scope| !device.can(**scope)) {
            return Err(Refusal::Invalid(format!("This device cannot give the `{}` scope it lacks.", scope.name())));
        }
        let (code, expires_at) = self.auth.issue_code(&scopes).map_err(|e| Refusal::Failed(e.to_string()))?;
        log::info!("device {} made a pairing code", device.id);
        Ok(Pairing { link: crate::pairing::link(&self.host.info, &code), code, expires_at })
    }

    /// Wait for changes after `after`, checking the credential while waiting.
    fn events(&self, request: &Request, token: &str) -> (u16, Vec<u8>) {
        let epoch = request.query("epoch").unwrap_or_default();
        let Some(after) = request.query("after").and_then(|after| after.parse::<u64>().ok()) else {
            return (400, error_body("invalid", "Give `after`, the last sequence number seen."));
        };
        let wait = request.query("wait").and_then(|w| w.parse().ok()).map_or(MAX_WAIT, Duration::from_secs).min(MAX_WAIT);
        let deadline = Instant::now() + wait;
        loop {
            let slice = deadline.saturating_duration_since(Instant::now()).min(RECHECK);
            let Some((seq, events)) = self.host.changes(epoch, after, slice) else {
                // The client takes a new snapshot, which says where to go on from.
                let body = serde_json::json!({ "epoch": self.host.epoch, "seq": 0, "events": [], "resync": true });
                return json(200, &body);
            };
            if seq != after || Instant::now() >= deadline {
                let epoch = serde_json::to_string(&self.host.epoch).unwrap_or_default();
                return (200, format!(r#"{{"epoch":{epoch},"seq":{seq},"events":{events}}}"#).into_bytes());
            }
            if self.auth.authenticate(token).is_err() {
                return (401, error_body("unauthorized", "This device's pairing was revoked or expired. Pair it again with a new code from `kiln-server pair`."));
            }
        }
    }
}

/// The scope a request needs, by its method and path after `/v1`.
fn scope_for(method: &str, path: &[&str]) -> Option<Scope> {
    Some(match (method, path) {
        ("GET", ["state" | "events"] | ["threads", ..]) => Scope::ThreadsRead,
        (_, ["devices", ..] | ["pairing"]) => Scope::DevicesManage,
        (_, ["projects", ..]) => Scope::ProjectsWrite,
        ("POST", ["threads", _, "commands", ..]) => Scope::CommandsRun,
        ("POST", ["threads", _, "secrets", ..]) => Scope::SecretsWrite,
        ("POST", ["threads", ..]) => Scope::ThreadsWrite,
        _ => return None,
    })
}

fn parse<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refusal> {
    serde_json::from_slice(body).map_err(|e| Refusal::Invalid(format!("The request body is not what this address takes: {e}")))
}

fn json(status: u16, value: &impl Serialize) -> (u16, Vec<u8>) {
    match serde_json::to_vec(value) {
        Ok(body) => (status, body),
        Err(e) => (500, error_body("failed", &e.to_string())),
    }
}

fn error_body(code: &str, message: &str) -> Vec<u8> {
    serde_json::to_vec(&ApiError { code: code.into(), message: message.into() }).unwrap_or_default()
}

fn log_handshake_failure(peer: SocketAddr, e: &io::Error, fingerprint: &str) {
    let text = e.to_string();
    if text.contains("AlertReceived") && (text.contains("UnknownCA") || text.contains("BadCertificate") || text.contains("CertificateUnknown")) {
        log::warn!(
            "{peer} does not trust this server's certificate. Give the client the certificate, \
             or check that its fingerprint is {fingerprint}"
        );
    } else {
        log::info!("TLS handshake with {peer} failed: {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_request_needs_its_scope() {
        assert_eq!(scope_for("GET", &["events"]), Some(Scope::ThreadsRead));
        assert_eq!(scope_for("GET", &["threads", "4", "commands"]), Some(Scope::ThreadsRead));
        assert_eq!(scope_for("POST", &["threads", "4", "messages"]), Some(Scope::ThreadsWrite));
        assert_eq!(scope_for("POST", &["threads"]), Some(Scope::ThreadsWrite));
        assert_eq!(scope_for("POST", &["threads", "4", "commands", "test", "run"]), Some(Scope::CommandsRun));
        assert_eq!(scope_for("POST", &["threads", "4", "secrets", "KEY"]), Some(Scope::SecretsWrite));
        assert_eq!(scope_for("PUT", &["projects", "commands"]), Some(Scope::ProjectsWrite));
        assert_eq!(scope_for("DELETE", &["devices", "ab"]), Some(Scope::DevicesManage));
        assert_eq!(scope_for("POST", &["pairing"]), Some(Scope::DevicesManage));
    }
}
