//! Chromium DevTools Protocol over inherited descriptors. No listening socket.
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui::RenderImage;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

pub enum Update {
    Frame(Arc<RenderImage>, u64),
    Page(String, String),
    Error(String),
    Pointer(Option<(f32, f32)>),
    Resized,
}

enum Message {
    Command(&'static str, Value),
    Call(&'static str, Value, mpsc::Sender<Result<Value, String>>),
    Pointer(Option<(f32, f32)>),
    Event(Value),
    Closed,
    Stop,
}
#[derive(Default)]
pub struct State {
    pub loading: bool,
    pub error: Option<String>,
    pub console: Vec<String>,
    pub fixed: Option<(u32, u32)>,
    pub panel: Option<(u32, u32)>,
    pub user: bool,
    pub closed: bool,
}
impl State {
    fn log(&mut self, line: String) {
        if self.console.len() >= 50 {
            self.console.remove(0);
        }
        self.console.push(line.chars().take(1024).collect());
    }
}
pub struct Client {
    messages: mpsc::Sender<Message>,
    pub state: Arc<Mutex<State>>,
}
impl Client {
    pub fn pointer(&self, point: Option<(f32, f32)>) {
        let _ = self.messages.send(Message::Pointer(point));
    }
    pub fn call(&self, method: &'static str, params: Value) -> Result<Value, String> {
        let (tx, rx) = mpsc::channel();
        self.messages
            .send(Message::Call(method, params, tx))
            .map_err(|_| "Browser closed")?;
        rx.recv_timeout(Duration::from_secs(10))
            .map_err(|_| "Browser unavailable or command timed out")?
    }
    pub fn send(&self, method: &'static str, params: Value) {
        let _ = self.messages.send(Message::Command(method, params));
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Stop);
    }
}

struct Browser {
    child: Child,
    _profile: tempfile::TempDir,
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn launch() -> io::Result<(Browser, UnixStream)> {
    let profile = tempfile::tempdir()?;
    let (parent, child) = UnixStream::pair()?;
    let fd = child.as_raw_fd();
    let candidates = ["chromium", "chromium-browser", "google-chrome", "google-chrome-stable"];
    for program in candidates.into_iter().chain(option_env!("KILN_CHROMIUM")) {
        let mut cmd = Command::new(program);
        cmd.arg(format!("--user-data-dir={}", profile.path().display()))
            .args([
                "--headless",
                "--remote-debugging-pipe",
                "--no-first-run",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
                "--disable-extensions",
                "--disable-breakpad",
                "--password-store=basic",
                "--deny-permission-prompts",
                "about:blank",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: only async-signal-safe descriptor operations before exec.
        // Duplicate via a spare descriptor if fd is 3 or 4 to clear CLOEXEC.
        unsafe {
            cmd.pre_exec(move || {
                let (first, second) = if fd == 3 { (4, 3) } else { (3, 4) };
                if libc::dup2(fd, first) < 0 || libc::dup2(first, second) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        match cmd.spawn() {
            Ok(child) => {
                return Ok((
                    Browser {
                        child,
                        _profile: profile,
                    },
                    parent,
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Install Chromium or Google Chrome on PATH to use browser tabs.",
    ))
}

struct Pipe {
    socket: UnixStream,
    id: u64,
    session: Value,
}

impl Pipe {
    fn send(&mut self, method: &str, params: Value) -> io::Result<()> {
        self.id += 1;
        let mut message = json!({"method":method, "params":params, "id":self.id});
        if !self.session.is_null() && !method.starts_with("Target.") && !method.starts_with("Browser.") {
            message["sessionId"] = self.session.clone();
        }
        let mut bytes = serde_json::to_vec(&message)?;
        bytes.push(0);
        self.socket.write_all(&bytes)
    }

    fn call(&mut self, reader: &mut impl BufRead, method: &str, params: Value) -> io::Result<Value> {
        self.send(method, params)?;
        loop {
            let msg = read(reader)?;
            if msg["id"] == self.id {
                if msg["error"].is_object() {
                    return Err(io::Error::other(format!("Chromium rejected {method}")));
                }
                return Ok(msg["result"].clone());
            }
        }
    }
}

fn read(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut bytes = vec![];
    if reader.read_until(0, &mut bytes)? == 0 {
        return Err(io::Error::other(
            "Chromium stopped. Check that it can run with its sandbox enabled.",
        ));
    }
    bytes.pop();
    Ok(serde_json::from_slice(&bytes)?)
}

fn frame(data: &str) -> io::Result<Arc<RenderImage>> {
    let bytes = STANDARD.decode(data).map_err(io::Error::other)?;
    let mut pixels = image::load_from_memory(&bytes).map_err(io::Error::other)?.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Arc::new(RenderImage::new([image::Frame::new(pixels)])))
}

fn run(
    state: Arc<Mutex<State>>,
    events: mpsc::Sender<Message>,
    incoming: mpsc::Receiver<Message>,
    updates: &async_channel::Sender<Update>,
) -> io::Result<()> {
    let (_browser, socket) = launch()?;
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    socket.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(socket.try_clone()?);
    let mut pipe = Pipe {
        socket,
        id: 0,
        session: Value::Null,
    };
    let targets = pipe.call(&mut reader, "Target.getTargets", json!({}))?;
    let target = targets["targetInfos"]
        .as_array()
        .and_then(|list| list.iter().find(|t| t["type"] == "page"))
        .ok_or_else(|| io::Error::other("Chromium did not open a page"))?["targetId"]
        .clone();
    pipe.session = pipe.call(
        &mut reader,
        "Target.attachToTarget",
        json!({"targetId":target,"flatten":true}),
    )?["sessionId"]
        .clone();
    pipe.call(&mut reader, "Browser.grantPermissions", json!({"permissions":[]}))?;
    pipe.call(&mut reader, "Browser.setDownloadBehavior", json!({"behavior":"deny"}))?;
    pipe.call(&mut reader, "Page.enable", json!({}))?;
    pipe.call(&mut reader, "Runtime.enable", json!({}))?;
    pipe.call(&mut reader, "Log.enable", json!({}))?;
    pipe.call(
        &mut reader,
        "Page.addScriptToEvaluateOnNewDocument",
        json!({
            "source":include_str!("../automation.js"),"worldName":"kiln","runImmediately":true
        }),
    )?;
    pipe.socket.set_read_timeout(None)?;

    pipe.send("Page.startScreencast", json!({"format":"jpeg","quality":90}))?;

    std::thread::spawn(move || {
        while let Ok(msg) = read(&mut reader) {
            if events.send(Message::Event(msg)).is_err() {
                return;
            }
        }
        let _ = events.send(Message::Closed);
    });
    let mut history = Value::Null;
    let mut pending = std::collections::HashMap::new();
    let mut main_frame = target;

    while let Ok(message) = incoming.recv() {
        match message {
            Message::Pointer(point) => {
                let _ = updates.send_blocking(Update::Pointer(point));
            }
            Message::Call(method, params, reply) => {
                let (method, params) = if method == "resize" {
                    let mut shared = state.lock().unwrap();
                    shared.fixed = params["width"]
                        .as_u64()
                        .zip(params["height"].as_u64())
                        .map(|(w, h)| (w as u32, h as u32));
                    let (width, height) = shared.fixed.or(shared.panel).unwrap_or((800, 600));
                    drop(shared);
                    let _ = updates.send_blocking(Update::Resized);
                    (
                        "Emulation.setDeviceMetricsOverride",
                        json!({"width":width,"height":height,"deviceScaleFactor":1,"mobile":false}),
                    )
                } else {
                    (method, params)
                };
                pipe.send(method, params)?;
                pending.insert(pipe.id, reply);
            }
            Message::Command("Emulation.setDeviceMetricsOverride", params) => {
                let mut shared = state.lock().unwrap();
                shared.panel = Some((
                    params["width"].as_u64().unwrap() as u32,
                    params["height"].as_u64().unwrap() as u32,
                ));
                if shared.fixed.is_none() {
                    drop(shared);
                    pipe.send("Emulation.setDeviceMetricsOverride", params)?;
                }
            }
            Message::Command("history", offset) => {
                let index =
                    history["currentIndex"].as_i64().unwrap_or_default() + offset.as_i64().unwrap_or_default();
                let Ok(index) = usize::try_from(index) else { continue };
                let entry = &history["entries"][index];
                if entry["url"] == "about:blank" {
                    continue;
                }
                if let Some(id) = entry["id"].as_i64() {
                    pipe.send("Page.navigateToHistoryEntry", json!({"entryId":id}))?;
                }
            }
            Message::Command(method, params) => pipe.send(method, params)?,
            Message::Stop => break,
            Message::Closed => return Err(io::Error::other("Chromium disconnected")),
            Message::Event(mut msg) => {
                if let Some(reply) = msg["id"].as_u64().and_then(|id| pending.remove(&id)) {
                    let result = match msg["error"]["message"].as_str() {
                        Some(error) => Err(error.to_owned()),
                        None => Ok(msg["result"].take()),
                    };
                    let _ = reply.send(result);
                    continue;
                }
                let p = &msg["params"];
                let method = msg["method"].as_str();
                if method == Some("Page.frameNavigated") && p["frame"]["parentId"].is_null() {
                    main_frame = p["frame"]["id"].clone();
                    let mut shared = state.lock().unwrap();
                    shared.error = p["frame"]["unreachableUrl"]
                        .as_str()
                        .map(|u| format!("Failed to load {u}"));
                    if let Some(error) = shared.error.clone() {
                        shared.log(error);
                    }
                    drop(shared);
                    let _ = updates.send_blocking(Update::Pointer(None));
                }
                match method {
                    Some("Page.frameStartedLoading" | "Page.frameStoppedLoading")
                        if p["frameId"] == main_frame =>
                    {
                        state.lock().unwrap().loading = method == Some("Page.frameStartedLoading");
                    }
                    Some("Runtime.consoleAPICalled") if p["type"] == "error" || p["type"] == "warning" => {
                        let line = p["args"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|a| a["value"].as_str().or(a["description"].as_str()).unwrap_or_default())
                            .collect::<Vec<_>>()
                            .join(" ");
                        state.lock().unwrap().log(line);
                    }
                    Some("Runtime.exceptionThrown") => {
                        let d = &p["exceptionDetails"];
                        state.lock().unwrap().log(
                            d["exception"]["description"]
                                .as_str()
                                .or(d["text"].as_str())
                                .unwrap_or_default()
                                .into(),
                        );
                    }
                    Some("Log.entryAdded") if p["entry"]["level"] == "error" => {
                        state
                            .lock()
                            .unwrap()
                            .log(p["entry"]["text"].as_str().unwrap_or_default().into());
                    }
                    _ => {}
                }

                let update = match msg["method"].as_str() {
                    Some("Page.screencastFrame") => Update::Frame(
                        frame(p["data"].as_str().unwrap_or_default())?,
                        p["sessionId"].as_u64().unwrap_or_default(),
                    ),
                    Some("Page.loadEventFired" | "Page.navigatedWithinDocument" | "Page.frameNavigated") => {
                        pipe.send("Page.getNavigationHistory", json!({}))?;
                        continue;
                    }
                    None if msg["result"]["entries"].is_array() => {
                        history = msg["result"].take();
                        let index = history["currentIndex"].as_u64().unwrap_or_default() as usize;
                        let info = &history["entries"][index];
                        Update::Page(
                            info["url"].as_str().unwrap_or_default().into(),
                            info["title"].as_str().unwrap_or_default().into(),
                        )
                    }
                    Some("Page.javascriptDialogOpening") => {
                        pipe.send("Page.handleJavaScriptDialog", json!({"accept":false}))?;
                        continue;
                    }
                    Some("Inspector.targetCrashed") => return Err(io::Error::other("Page crashed")),
                    _ => continue,
                };
                if updates.send_blocking(update).is_err() {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

pub fn start() -> (Client, async_channel::Receiver<Update>) {
    let (tx, rx) = mpsc::channel();
    let (updates, events) = async_channel::bounded(4);
    let events_tx = tx.clone();
    let state = Arc::new(Mutex::new(State::default()));
    let worker = state.clone();
    std::thread::spawn(move || {
        if let Err(e) = run(worker, events_tx, rx, &updates) {
            let _ = updates.send_blocking(Update::Error(e.to_string()));
        }
    });
    (Client { messages: tx, state }, events)
}
