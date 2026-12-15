//! Runs the real server binary with a stand-in for Claude Code, and drives it
//! as two paired devices would.
#![cfg(unix)]

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Speaks enough of Claude Code's stream-json protocol for these tests. The
/// prompt picks what it does: ASK asks for approval, SLOW works until it is
/// interrupted, VIZ publishes a visualization, SECRET asks for a secret the
/// way Kiln's tool does and waits for it, a side chat says whether it forked
/// the session, a retitle names the thread anew, and anything else replies and
/// names the thread.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
case "$1" in --version) echo "2.0.0 (Claude Code)"; exit 0;; esac
IFS= read -r line
printf '%s\n' '{"type":"system","subtype":"init","session_id":"fake-session","model":"fake"}'
case "$line" in
*ASK*)
  printf '%s\n' '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"touch a"},"tool_use_id":"t1"}}'
  IFS= read -r reply
  case "$reply" in *'"behavior":"allow"'*) word=allowed;; *) word=denied;; esac
  printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"It was $word\"}]}}"
  ;;
*SLOW*)
  printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Working"}}}'
  while IFS= read -r reply; do
    case "$reply" in *interrupt*) printf '%s\n' '{"type":"result","is_error":false}'; exit 0;; esac
  done
  exit 0
  ;;
*SECRET*)
  dir=$(printf '%s' "$*" | sed -n 's/.*"--secrets","\([^"]*\)".*/\1/p')
  printf '%s\n' '{"reason":"Call the API"}' > "$dir/API_KEY.request"
  n=0
  while [ ! -f "$dir/API_KEY" ] && [ $n -lt 400 ]; do sleep 0.05; n=$((n+1)); done
  rm -f "$dir/API_KEY.request"
  size=$(wc -c < "$dir/API_KEY" | tr -d ' ')
  printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"The key has $size bytes\"}]}}"
  ;;
*VIZ*)
  printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","id":"v1","name":"mcp__kiln_visualization__publish_visualization","input":{"html":"<p>Chart</p>","title":"Builds"}}]}}'
  printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"v1","content":[{"type":"text","text":"Visualization submitted for display in the conversation."}]}]}}'
  ;;
*"side chat beside"*)
  case "$*" in *--fork-session*) how=forked;; *) how=fresh;; esac
  printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Side answer ($how)\"}]}}"
  ;;
*ENV*)
  printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"env=$KILN_TEST_TOKEN\"}]}}"
  ;;
*"Give this thread a new title"*)
  printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"KILN_THREAD_TITLE Renamed thread"}]}}'
  ;;
*)
  printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"KILN_THREAD_TITLE Test thread\nHello from the fake agent"}]}}'
  ;;
esac
printf '%s\n' '{"type":"result","is_error":false}'
cat >/dev/null
"#;

/// Stands in for the 1Password CLI: `op read --no-newline REF` knows two items.
const FAKE_OP: &str = r#"#!/bin/sh
for ref; do :; done
case "$ref" in
op://Kiln/token/credential) printf 'tok-from-1password';;
op://Kiln/stripe/key) printf 'sk_test_42';;
*) echo "[ERROR] could not read secret '$ref': not found" >&2; exit 1;;
esac
"#;

/// Stands in for Chromium: writes Kiln's icon where the screenshot goes.
fn fake_browser(bin: &std::path::Path) -> PathBuf {
    let icon = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../packaging/icons/kiln.png");
    let script = format!(
        "#!/bin/sh\nfor a; do case \"$a\" in --screenshot=*) cp '{}' \"${{a#--screenshot=}}\";; esac; done\n",
        icon.display()
    );
    let path = bin.join("fake-chromium");
    std::fs::write(&path, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

struct Server {
    _root: tempfile::TempDir,
    data: PathBuf,
    project: PathBuf,
    path_var: String,
    port: u16,
    child: Option<Child>,
    http: ureq::Agent,
}

impl Server {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let bin = root.path().join("bin");
        let project = root.path().join("project");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        use std::os::unix::fs::PermissionsExt;
        for (name, script) in [("claude", FAKE_CLAUDE), ("op", FAKE_OP)] {
            std::fs::write(bin.join(name), script).unwrap();
            std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_var = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let mut server = Self {
            project: project.canonicalize().unwrap(),
            _root: root, data, path_var, port, child: None,
            http: ureq::Agent::new_with_defaults(),
        };
        let out = server.cli(&["init", "--listen", &format!("127.0.0.1:{port}"), "--host", "localhost", "--name", "Test box"]);
        assert!(out.contains("SHA-256 fingerprint"), "{out}");
        // A browser of the tests' own, whatever the machine has installed.
        let config = server.data.join("config.toml");
        let text = std::fs::read_to_string(&config).unwrap().replace(
            "# preview_browser = \"/usr/bin/chromium\"",
            &format!("preview_browser = {:?}", fake_browser(&bin).display().to_string()),
        );
        std::fs::write(&config, text).unwrap();
        let pem = std::fs::read(server.data.join("tls/cert.pem")).unwrap();
        let cert = ureq::tls::Certificate::from_pem(&pem).unwrap().to_owned();
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::Specific(Arc::new(vec![cert])))
            .build();
        server.http = ureq::Agent::config_builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(40)))
            .build()
            .into();
        server.start();
        server
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kiln-server"));
        cmd.arg("--data-dir").arg(&self.data).env("PATH", &self.path_var).env_remove("KILN_SERVER_DIR");
        cmd
    }

    fn cli(&self, args: &[&str]) -> String {
        let out = self.command().args(args).output().unwrap();
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "kiln-server {args:?} failed: {text}");
        text
    }

    fn start(&mut self) {
        let child = self.command().arg("serve").stdin(Stdio::null()).spawn().unwrap();
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.get(None, "/v1/health").0 != 200 {
            assert!(Instant::now() < deadline, "the server did not start");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Stop the server the way systemd does, and wait for it to exit.
    fn terminate(&mut self) {
        let mut child = self.child.take().unwrap();
        // SAFETY: the PID belongs to the child spawned above, which is not yet reaped.
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        let status = child.wait().unwrap();
        assert!(status.success(), "the server exited with {status}");
    }

    fn url(&self, path: &str) -> String {
        format!("https://localhost:{}{path}", self.port)
    }

    fn get(&self, token: Option<&str>, path: &str) -> (u16, Value) {
        let mut request = self.http.get(self.url(path));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        match request.call() {
            Ok(mut response) => (response.status().as_u16(), response.body_mut().read_json().unwrap_or(Value::Null)),
            Err(_) => (0, Value::Null),
        }
    }

    fn post(&self, token: Option<&str>, path: &str, body: Value) -> (u16, Value) {
        let mut request = self.http.post(self.url(path));
        if let Some(token) = token {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let mut response = request.send_json(body).unwrap();
        (response.status().as_u16(), response.body_mut().read_json().unwrap_or(Value::Null))
    }

    /// Pair a device with a fresh code from the command line.
    fn pair(&self, name: &str) -> (String, String) {
        let body = self.pair_with(name, &[]);
        (body["device"]["id"].as_str().unwrap().into(), body["token"].as_str().unwrap().into())
    }

    /// Pair a device with a code made with `args`, returning the server's answer.
    fn pair_with(&self, name: &str, args: &[&str]) -> Value {
        let mut all = vec!["pair", "--no-qr"];
        all.extend(args);
        let out = self.cli(&all);
        let code = out.lines().find_map(|l| l.strip_prefix("Pairing code")).unwrap().trim().to_string();
        let (status, body) = self.post(None, "/v1/pair", json!({ "code": code, "device_name": name }));
        assert!(status == 201 || status == 202, "{status} {body}");
        body
    }

    fn set_config(&self, from: &str, to: &str) {
        let path = self.data.join("config.toml");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{text}");
        std::fs::write(&path, text.replace(from, to)).unwrap();
    }

    fn thread(&self, token: &str, id: u64) -> Value {
        let (status, body) = self.get(Some(token), &format!("/v1/threads/{id}"));
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Wait until thread `id` satisfies `done`.
    fn wait_thread(&self, token: &str, id: u64, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let thread = self.thread(token, id);
            if done(&thread) {
                return thread;
            }
            assert!(Instant::now() < deadline, "timed out; thread is {thread:#}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn new_thread(&self, token: &str) -> u64 {
        let (status, body) = self.post(Some(token), "/v1/projects", json!({ "dir": self.project }));
        assert_eq!(status, 201, "{body}");
        let (status, body) = self.post(Some(token), "/v1/threads", json!({ "project": self.project, "agent": "Claude" }));
        assert_eq!(status, 201, "{body}");
        body["id"].as_u64().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn bodies(thread: &Value) -> Vec<String> {
    thread["messages"].as_array().unwrap().iter().map(|m| m["body"].as_str().unwrap_or_default().to_string()).collect()
}

#[test]
fn two_devices_follow_one_thread_and_the_first_answer_wins() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let (_, b) = server.pair("Desktop");

    // A retried request makes one thread, not two.
    server.post(Some(&a), "/v1/projects", json!({ "dir": server.project }));
    let new = json!({ "project": server.project, "agent": "Claude", "request_id": "create-1" });
    let first = server.post(Some(&a), "/v1/threads", new.clone()).1;
    let again = server.post(Some(&a), "/v1/threads", new).1;
    assert_eq!(first["id"], again["id"]);
    let id = first["id"].as_u64().unwrap();

    // B starts following from its snapshot before anything happens.
    let snapshot = server.get(Some(&b), "/v1/state").1;
    assert_eq!(snapshot["server"]["name"], "Test box");
    assert_eq!(snapshot["projects"][0]["threads"].as_array().unwrap().len(), 1);
    let (epoch, mut seq) = (snapshot["epoch"].as_str().unwrap().to_string(), snapshot["seq"].as_u64().unwrap());

    // A retried send starts one turn.
    let send = json!({ "text": "ASK to touch a file", "request_id": "send-1" });
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/messages"), send.clone()).1["sent"], "started");
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/messages"), send).1["sent"], "started");

    // B learns of the request through its events.
    let mut approval = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    while approval.is_none() {
        assert!(Instant::now() < deadline, "no approval arrived");
        let batch = server.get(Some(&b), &format!("/v1/events?epoch={epoch}&after={seq}&wait=5")).1;
        assert!(batch.get("resync").is_none(), "{batch}");
        for event in batch["events"].as_array().unwrap() {
            assert_eq!(event["seq"].as_u64().unwrap(), seq + 1, "events arrive once, in order");
            seq += 1;
            if event["type"] == "approvals" && event["thread"] == id {
                approval = event["approvals"][0]["id"].as_u64();
            }
        }
    }
    let approval = approval.unwrap();

    // Both answer; only the first counts.
    let path = format!("/v1/threads/{id}/approvals/{approval}");
    assert_eq!(server.post(Some(&b), &path, json!({ "decision": "allow" })).0, 204);
    let (status, body) = server.post(Some(&a), &path, json!({ "decision": "deny" }));
    assert_eq!(status, 409, "{body}");

    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    let texts = bodies(&thread);
    assert_eq!(texts.iter().filter(|b| b.contains("ASK to touch")).count(), 1, "{texts:?}");
    assert!(texts.iter().any(|b| b == "It was allowed"), "{texts:?}");
    assert_eq!(server.thread(&b, id)["messages"], thread["messages"]);
    let updates = server.get(Some(&b), &format!("/v1/events?epoch={epoch}&after={seq}&wait=0")).1;
    assert!(updates["events"].as_array().unwrap().iter().any(|event| {
        event["type"] == "message_changed" && event["thread"] == id
            && event["index"] == 0 && event["message"] == thread["messages"][0]
    }), "{updates}");

    // A plain reply names the thread, and both devices see it.
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "Hello" }));
    let thread = server.wait_thread(&b, id, |t| t["thread"]["status"] == "Idle" && t["thread"]["title"] == "Test thread");
    assert_eq!(bodies(&thread).last().unwrap(), "Hello from the fake agent");
}

#[test]
fn work_continues_after_its_device_is_revoked() {
    let server = Server::new();
    let (a_id, a) = server.pair("Laptop");
    let (_, b) = server.pair("Desktop");
    let id = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "SLOW job" }));
    server.wait_thread(&b, id, |t| t["live_text"] == "Working");

    let out = server.cli(&["auth", "session", "revoke", &a_id]);
    assert!(out.contains("Revoked"), "{out}");
    let (status, body) = server.get(Some(&a), "/v1/state");
    assert_eq!(status, 401, "{body}");
    assert!(body["message"].as_str().unwrap().contains("revoked"));

    // The turn A started still runs, and B can follow and stop it.
    let thread = server.thread(&b, id);
    assert_eq!(thread["thread"]["live"], true);
    assert_eq!(server.post(Some(&b), &format!("/v1/threads/{id}/stop"), json!({})).0, 204);
    let thread = server.wait_thread(&b, id, |t| t["thread"]["status"] == "Stopped");
    // What was written before the stop is kept.
    assert!(bodies(&thread).iter().any(|b| b == "Working"), "{thread:#}");
    let devices = server.get(Some(&b), "/v1/devices").1;
    assert_eq!(devices.as_array().unwrap().len(), 1);
}

#[test]
fn a_restart_continues_turns_unless_they_waited_for_the_user() {
    let mut server = Server::new();
    let (_, a) = server.pair("Laptop");
    let working = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{working}/messages"), json!({ "text": "SLOW job" }));
    server.wait_thread(&a, working, |t| t["live_text"] == "Working");
    let asking = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{asking}/messages"), json!({ "text": "ASK to touch" }));
    server.wait_thread(&a, asking, |t| t["approvals"].as_array().is_some_and(|a| !a.is_empty()));
    let old_epoch = server.get(Some(&a), "/v1/state").1["epoch"].as_str().unwrap().to_string();

    server.terminate();
    server.start();

    // The pairing, the projects and the transcripts survive. The working turn
    // goes on by itself from the agent's session.
    let thread = server.wait_thread(&a, working, |t| t["thread"]["status"] == "Idle");
    let texts = bodies(&thread);
    assert!(texts.iter().any(|b| b == "Interrupted: Kiln Server stopped while this turn was running. Continuing."), "{texts:?}");
    assert_eq!(texts.last().unwrap(), "Hello from the fake agent");

    // The one that waited for an answer waits for the user again.
    let thread = server.thread(&a, asking);
    assert_eq!(thread["thread"]["status"], "Paused");
    assert_eq!(thread["thread"]["live"], false);
    assert_eq!(thread["thread"]["resumable"], true);
    assert_eq!(thread["thread"]["resumes_session"], true);
    assert!(bodies(&thread).last().unwrap().contains("waited for you"), "{thread:#}");

    // A client following from before the restart is told to start over.
    let batch = server.get(Some(&a), &format!("/v1/events?epoch={old_epoch}&after=1")).1;
    assert_eq!(batch["resync"], true);

    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{asking}/resume"), json!({})).0, 204);
    server.wait_thread(&a, asking, |t| t["thread"]["status"] == "Idle");
    let (status, _) = server.post(Some(&a), &format!("/v1/threads/{working}/resume"), json!({}));
    assert_eq!(status, 409);

    // With continuing turned off, an interrupted turn waits.
    server.set_config("resume_after_restart = true", "resume_after_restart = false");
    server.post(Some(&a), &format!("/v1/threads/{working}/messages"), json!({ "text": "SLOW again" }));
    server.wait_thread(&a, working, |t| t["live_text"] == "Working");
    server.terminate();
    server.start();
    let thread = server.thread(&a, working);
    assert_eq!(thread["thread"]["status"], "Paused");
    assert!(bodies(&thread).last().unwrap().starts_with("Interrupted: Kiln Server stopped while this turn was running. Resume"));
}

#[test]
fn devices_get_scopes_routes_and_approval() {
    let mut server = Server::new();
    let (_, full) = server.pair("Laptop");

    // Routes and the fingerprint reach paired devices, not strangers.
    let health = server.get(None, "/v1/health").1;
    assert!(health.get("routes").is_none() && health.get("fingerprint").is_none(), "{health}");
    let info = &server.get(Some(&full), "/v1/state").1["server"];
    assert_eq!(server.get(Some(&full), "/v1/health").1, *info);
    let advertised = info["routes"][0]["url"].as_str().unwrap();
    let mut second_route = server.http.get(format!("{advertised}/v1/state"))
        .header("Authorization", format!("Bearer {full}"))
        .call().unwrap();
    assert_eq!(second_route.status(), 200);
    assert_eq!(second_route.body_mut().read_json::<Value>().unwrap()["server"], *info);
    assert_eq!(info["routes"][0]["kind"], "local");
    assert_eq!(info["routes"][0]["url"], format!("https://127.0.0.1:{}", server.port));
    assert_eq!(info["fingerprint"].as_str().unwrap().len(), 95);
    let status: Value = serde_json::from_str(&server.cli(&["status", "--json"])).unwrap();
    assert_eq!(status["routes"], info["routes"]);

    // A device that may only read is refused changes, on any route.
    let reader = server.pair_with("Wall screen", &["--scope", "threads:read"]);
    let reader = reader["token"].as_str().unwrap();
    assert_eq!(server.get(Some(reader), "/v1/state").0, 200);
    let (status, body) = server.post(Some(reader), "/v1/threads", json!({}));
    assert_eq!(status, 403, "{body}");
    assert!(body["message"].as_str().unwrap().contains("threads:write"), "{body}");
    assert_eq!(server.post(Some(reader), "/v1/pairing", json!({})).0, 403);

    // A paired device makes a link for another, with no more than its own scopes.
    let (status, pairing) = server.post(Some(&full), "/v1/pairing", json!({ "scopes": ["threads:read"] }));
    assert_eq!(status, 201, "{pairing}");
    assert!(pairing["link"].as_str().unwrap().starts_with("kiln://pair?name=Test%20box&code="), "{pairing}");
    let (status, _) = server.post(None, "/v1/pair", json!({ "code": pairing["code"], "device_name": "Phone" }));
    assert_eq!(status, 201);

    // A script's credential, made on the server.
    let out = server.cli(&["auth", "session", "issue", "--name", "CI", "--scope", "threads:read"]);
    let token = out.lines().find_map(|l| l.strip_prefix("Token (shown once): ")).unwrap();
    assert_eq!(server.get(Some(token), "/v1/state").0, 200);
    let list = server.cli(&["auth", "session", "list"]);
    assert!(list.contains("CI") && list.contains("Wall screen") && list.contains("Laptop"), "{list}");

    // With approval required, a new device waits until someone lets it in.
    server.set_config("require_approval = false", "require_approval = true");
    server.terminate();
    server.start();
    let waiting = server.pair_with("Tablet", &[]);
    let token = waiting["token"].as_str().unwrap();
    let shown = waiting["approval_code"].as_str().unwrap();
    let (status, body) = server.get(Some(token), "/v1/state");
    assert_eq!(status, 403);
    assert_eq!(body["code"], "awaiting_approval");
    let (status, body) = server.post(Some(&full), "/v1/devices/approve", json!({ "code": shown }));
    assert_eq!(status, 200, "{body}");
    assert_eq!(server.get(Some(token), "/v1/state").0, 200);
    let again = server.pair_with("Second tablet", &[]);
    let out = server.cli(&["auth", "approve", again["approval_code"].as_str().unwrap()]);
    assert!(out.contains("Approved Second tablet"), "{out}");
}

#[test]
fn agents_get_secrets_without_them_entering_the_thread() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let reader = server.pair_with("Wall screen", &["--scope", "threads:read,threads:write"]);
    let reader = reader["token"].as_str().unwrap();
    let id = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "SECRET please" }));
    let thread = server.wait_thread(&a, id, |t| t["secrets"].as_array().is_some_and(|s| !s.is_empty()));
    assert_eq!(thread["secrets"][0], json!({ "name": "API_KEY", "reason": "Call the API" }));
    assert_eq!(thread["thread"]["secrets"], 1);

    let path = format!("/v1/threads/{id}/secrets/API_KEY");
    assert_eq!(server.post(Some(reader), &path, json!({ "answer": "value", "value": "s3cret" })).0, 403);
    let (status, body) = server.post(Some(&a), &path, json!({ "answer": "reference", "reference": "op://Private/x/y" }));
    assert_eq!(status, 400, "{body}");
    assert!(body["message"].as_str().unwrap().contains("references"), "{body}");
    assert_eq!(server.post(Some(&a), &path, json!({ "answer": "value", "value": "s3cret" })).0, 204);

    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    let texts = bodies(&thread);
    assert!(texts.iter().any(|b| b == "You gave the secret API_KEY privately."), "{texts:?}");
    assert_eq!(texts.last().unwrap(), "The key has 6 bytes");
    let transcript = server.get(Some(&a), &format!("/v1/threads/{id}")).1.to_string();
    let state = std::fs::read_to_string(server.data.join("state.json")).unwrap();
    assert!(!transcript.contains("s3cret") && !state.contains("s3cret"));
    let file = server.data.join(format!("secrets/{id}/API_KEY"));
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "s3cret");
    let (status, _) = server.post(Some(&a), &path, json!({ "answer": "decline" }));
    assert_eq!(status, 404);
}

#[test]
fn setup_mistakes_get_errors_that_say_what_to_do() {
    let server = Server::new();
    // Plain HTTP to the TLS port.
    let mut tcp = std::net::TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    tcp.write_all(b"GET /v1/health HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
    let mut reply = String::new();
    tcp.read_to_string(&mut reply).unwrap();
    assert!(reply.starts_with("HTTP/1.1 400") && reply.contains("https://"), "{reply}");

    let (status, body) = server.post(None, "/v1/pair", json!({ "code": "AAAAA-AAAAA", "device_name": "x" }));
    assert_eq!(status, 401);
    assert!(body["message"].as_str().unwrap().contains("kiln-server pair"), "{body}");
    let (status, _) = server.get(None, "/v1/state");
    assert_eq!(status, 401);
    let (status, body) = server.get(Some("kiln_nope_nope"), "/v1/state");
    assert_eq!(status, 401, "{body}");

    let check = server.cli(&["doctor", "--dry-run"]);
    assert!(check.contains("Claude Code (claude)"), "{check}");
    assert!(check.contains("in use by the running server"), "{check}");
    let error = server.command().arg("init").output().unwrap();
    assert!(String::from_utf8_lossy(&error.stderr).contains("already exists"));
    let duplicate = server.command().arg("serve").output().unwrap();
    assert!(!duplicate.status.success());
    assert!(String::from_utf8_lossy(&duplicate.stderr).contains("Could not lock"));

    let fresh = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_kiln-server")).args(["--data-dir"]).arg(fresh.path()).arg("serve").output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("kiln-server init"));
}

#[test]
fn a_thread_can_work_in_its_own_worktree() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&server.project)
            .env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "start"]);
    server.post(Some(&a), "/v1/projects", json!({ "dir": server.project }));
    let (status, thread) = server.post(Some(&a), "/v1/threads",
        json!({ "project": server.project, "agent": "Claude", "checkout": "worktree" }));
    assert_eq!(status, 201, "{thread}");
    let path = PathBuf::from(thread["checkout"]["worktree"]["path"].as_str().unwrap());
    // macOS reaches the temporary directory through a symlink (/var is /private/var).
    let data = server.data.canonicalize().unwrap();
    assert!(path.canonicalize().is_ok_and(|path| path.starts_with(&data)) && path.is_dir(), "{thread:#}");
    let id = thread["id"].as_u64().unwrap();
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "Hello" }));
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    assert_eq!(thread["messages"].as_array().unwrap().last().unwrap()["checkout_dir"], json!(path));
}

#[test]
fn goals_side_chats_and_retitles_reach_the_agent() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let id = server.new_thread(&a);
    let send = |id: u64, text: &str| server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": text }));

    // A /goal message sets the goal and goes to the agent as typed.
    send(id, "/goal ship the release");
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    assert_eq!(thread["thread"]["goal"]["text"], "ship the release");
    assert_eq!(thread["thread"]["goal"]["state"], "Active");
    assert!(bodies(&thread).contains(&"/goal ship the release".to_string()));
    let (status, body) = server.post(Some(&a), &format!("/v1/threads/{id}/goal"), json!({ "action": "pause" }));
    assert_eq!(status, 409);
    assert!(body["message"].as_str().unwrap().contains("Claude cannot pause"), "{body}");
    send(id, "/goal");
    let thread = server.thread(&a, id);
    assert_eq!(bodies(&thread).last().unwrap(), "Goal (active): ship the release");
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/goal"), json!({ "action": "clear" })).0, 204);
    server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");

    // Retitling asks the agent outside the conversation.
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/retitle"), json!({})).0, 204);
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle" && t["thread"]["title"] == "Renamed thread");
    assert!(!bodies(&thread).iter().any(|b| b.contains("new title")));

    // A side chat continues from a copy of the session, and is marked as one.
    let (status, side) = server.post(Some(&a), &format!("/v1/threads/{id}/side_chats"), json!({}));
    assert_eq!(status, 201, "{side}");
    assert_eq!(side["side_of"], id);
    let side_id = side["id"].as_u64().unwrap();
    send(side_id, "What changed?");
    let side = server.wait_thread(&a, side_id, |t| t["thread"]["status"] == "Idle");
    assert_eq!(bodies(&side).last().unwrap(), "Side answer (forked)");
    assert_eq!(server.thread(&a, id)["thread"]["title"], "Renamed thread");
}

#[test]
fn visualizations_get_previews() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let id = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "VIZ please" }));
    let thread = server.wait_thread(&a, id, |t| {
        t["messages"].as_array().unwrap().iter().any(|m| m["attachments"][0]["content"]["Visualization"]["preview"]["Ok"].is_string())
    });
    let message = thread["messages"].as_array().unwrap().iter().find(|m| m["attachments"].is_array()).unwrap();
    let visual = &message["attachments"][0];
    assert_eq!(visual["name"], "Builds");
    assert_eq!(visual["content"]["Visualization"]["html"], "<p>Chart</p>");
    assert!(visual["content"]["Visualization"]["dark_preview"].is_string());
}

#[test]
fn a_new_worktree_waits_for_its_trusted_setup() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&server.project)
            .env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    std::fs::create_dir_all(server.project.join(".kiln")).unwrap();
    std::fs::write(server.project.join(".kiln/commands.json"), r#"{"commands":[
        {"name":"Setup","command":"sleep 0.3; echo installed; touch setup-done","setup":"wait"},
        {"name":"Fail","command":"echo broken; exit 2"}
    ]}"#).unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "start"]);
    server.post(Some(&a), "/v1/projects", json!({ "dir": server.project }));
    let (_, thread) = server.post(Some(&a), "/v1/threads",
        json!({ "project": server.project, "agent": "Claude", "checkout": "worktree" }));
    let id = thread["id"].as_u64().unwrap();
    let tree = PathBuf::from(thread["checkout"]["worktree"]["path"].as_str().unwrap());

    // Untrusted setup holds the request and says why.
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "Hello" }));
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "NeedsInput");
    assert!(bodies(&thread).last().unwrap().contains("Trust the project command Setup"), "{thread:#}");
    assert!(!tree.join("setup-done").exists());

    let commands = server.get(Some(&a), &format!("/v1/threads/{id}/commands")).1;
    let setup = commands.as_array().unwrap().iter().find(|c| c["name"] == "Setup").unwrap();
    assert_eq!((setup["trusted"].clone(), setup["setup"].clone()), (json!(false), json!("wait")));
    let (status, _) = server.post(Some(&a), &format!("/v1/threads/{id}/commands/Setup/trust"), json!({ "approval": "stale" }));
    assert_eq!(status, 409);
    let approval = setup["approval"].as_str().unwrap();
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/commands/Setup/trust"), json!({ "approval": approval })).0, 204);

    // Resuming runs setup first, then the held request.
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/resume"), json!({})).0, 204);
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    assert!(tree.join("setup-done").exists());
    let texts = bodies(&thread);
    assert!(texts.iter().any(|b| b == "Waiting for project setup Setup to finish."), "{texts:?}");
    assert_eq!(texts.last().unwrap(), "Hello from the fake agent");
    let output = server.get(Some(&a), &format!("/v1/threads/{id}/commands/Setup/output")).1;
    assert_eq!(output["run"], json!({ "running": false, "success": true }));
    assert!(output["output"].as_str().unwrap().contains("installed"));

    // Other commands run on request once trusted, and report how they ended.
    let (status, body) = server.post(Some(&a), &format!("/v1/threads/{id}/commands/Fail/run"), json!({}));
    assert_eq!(status, 409, "{body}");
    let commands = server.get(Some(&a), &format!("/v1/threads/{id}/commands")).1;
    let fail = commands.as_array().unwrap().iter().find(|c| c["name"] == "Fail").unwrap().clone();
    server.post(Some(&a), &format!("/v1/threads/{id}/commands/Fail/trust"), json!({ "approval": fail["approval"] }));
    assert_eq!(server.post(Some(&a), &format!("/v1/threads/{id}/commands/Fail/run"), json!({})).0, 204);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let output = server.get(Some(&a), &format!("/v1/threads/{id}/commands/Fail/output")).1;
        if output["run"]["running"] == false {
            assert_eq!(output["run"]["success"], false);
            assert!(output["output"].as_str().unwrap().contains("broken"));
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn one_password_references_fill_the_environment_and_answer_requests() {
    let mut server = Server::new();
    std::fs::write(
        server.data.join("service.env"),
        "KILN_TEST_TOKEN=op://Kiln/token/credential\nKILN_TEST_MISSING=op://Kiln/nothing/here\n",
    )
    .unwrap();
    server.set_config("references = []", "references = [\"op://Kiln/\"]");
    let check = server.command().args(["secrets", "check"]).output().unwrap();
    let text = String::from_utf8_lossy(&check.stdout);
    assert!(!check.status.success());
    assert!(text.contains("KILN_TEST_TOKEN from 1Password: ok") && text.contains("KILN_TEST_MISSING: 1Password could not read"), "{text}");
    assert!(!text.contains("tok-from-1password"));
    server.terminate();
    server.start();

    // Agents get the variables service.env sets, read from 1Password.
    let (_, a) = server.pair("Laptop");
    let id = server.new_thread(&a);
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "ENV" }));
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    assert_eq!(bodies(&thread).last().unwrap(), "env=tok-from-1password");

    // A request is answered with a reference the server allows.
    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "SECRET please" }));
    let thread = server.wait_thread(&a, id, |t| t["secrets"].as_array().is_some_and(|s| !s.is_empty()));
    assert_eq!(thread["secrets"][0]["references"], json!(["op://Kiln/"]));
    let path = format!("/v1/threads/{id}/secrets/API_KEY");
    let (status, body) = server.post(Some(&a), &path, json!({ "answer": "reference", "reference": "op://Kiln/missing/key" }));
    assert_eq!(status, 409, "{body}");
    assert!(body["message"].as_str().unwrap().contains("could not read"), "{body}");
    let (status, body) = server.post(Some(&a), &path, json!({ "answer": "reference", "reference": "op://Kiln/stripe/key" }));
    assert_eq!(status, 204, "{body}");
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    let texts = bodies(&thread);
    assert_eq!(texts.last().unwrap(), "The key has 10 bytes");
    assert!(texts.iter().any(|b| b == "You gave the secret API_KEY from 1Password (op://Kiln/stripe/key)."), "{texts:?}");
}

#[test]
fn answers_name_the_server_run_and_checkouts_show_their_changes() {
    let server = Server::new();
    let (_, a) = server.pair("Laptop");
    let git = |args: &[&str]| {
        let out = Command::new("git").args(args).current_dir(&server.project)
            .env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t").env("GIT_COMMITTER_EMAIL", "t@example.com")
            .output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q"]);
    std::fs::write(server.project.join("notes.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "start"]);
    let id = server.new_thread(&a);
    let changes = server.get(Some(&a), &format!("/v1/threads/{id}/changes")).1;
    assert_eq!(changes["files"], json!([]));
    std::fs::write(server.project.join("notes.txt"), "one\ntwo\n").unwrap();
    let changes = server.get(Some(&a), &format!("/v1/threads/{id}/changes")).1;
    assert_eq!(changes["files"][0]["path"], "notes.txt", "{changes}");
    assert!(changes["files"][0]["patch"].as_str().unwrap().contains("+two"), "{changes}");
    assert_eq!(changes["truncated"], false);

    server.post(Some(&a), &format!("/v1/threads/{id}/messages"), json!({ "text": "ASK to touch" }));
    let thread = server.wait_thread(&a, id, |t| t["approvals"].as_array().is_some_and(|a| !a.is_empty()));
    let approval = thread["approvals"][0]["id"].as_u64().unwrap();
    let path = format!("/v1/threads/{id}/approvals/{approval}/answer");
    let (status, body) = server.post(Some(&a), &path, json!({ "epoch": "an-earlier-run", "decision": "allow" }));
    assert_eq!(status, 409, "{body}");
    let (status, body) = server.post(Some(&a), &path, json!({ "epoch": thread["epoch"], "decision": "allow" }));
    assert_eq!(status, 204, "{body}");
    let thread = server.wait_thread(&a, id, |t| t["thread"]["status"] == "Idle");
    assert_eq!(bodies(&thread).last().unwrap(), "It was allowed");
}
