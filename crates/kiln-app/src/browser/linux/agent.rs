//! Select tabs on the GPUI thread. Wait for Chromium only on the turn's socket thread.
use super::super::{Event, channel};
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

pub struct Request {
    thread: u64,
    args: Value,
    reply: mpsc::Sender<Result<Target, String>>,
    stop: Arc<AtomicBool>,
}
struct Target {
    tab: u64,
    tabs: Vec<Value>,
    client: Arc<Client>,
    stop: Arc<AtomicBool>,
}
thread_local! {
    static LAST:RefCell<HashMap<u64,u64>>=RefCell::default();
    pub(super) static SHOWN:RefCell<HashMap<u64,u64>>=RefCell::default();
}
fn select(thread: u64, args: &Value) -> Result<u64, String> {
    let owned = |id: &u64| TABS.with_borrow(|tabs| tabs.get(id).is_some_and(|t| t.thread == thread));
    if let Some(tab) = args.get("tab") {
        return tab
            .as_u64()
            .filter(owned)
            .ok_or_else(|| "No such browser tab in this thread.".into());
    }
    if args["action"] == "navigate" && args["new_tab"] == true {
        return Ok(create(thread));
    }
    for map in [&LAST, &SHOWN] {
        if let Some(id) = map.with_borrow(|m| m.get(&thread).copied()).filter(owned) {
            return Ok(id);
        }
    }
    let existing =
        TABS.with_borrow(|tabs| tabs.iter().filter(|(_, t)| t.thread == thread).map(|(&id, _)| id).max());
    Ok(existing.unwrap_or_else(|| create(thread)))
}

impl Request {
    pub fn route(self, theme: Theme, composer: FocusHandle, window: &mut Window, cx: &mut App) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        let result = select(self.thread, &self.args).map(|tab| {
            let panel = Panel { tab, theme, composer };
            let view = panel.view(window, cx, false).expect("selected tab exists");
            let client = view.update(cx, |page, cx| {
                page.connect(cx);

                cx.notify();
                page.client.clone().unwrap()
            });
            LAST.with_borrow_mut(|m| m.insert(self.thread, tab));
            let _ = channel().0.try_send(Event::AgentUsed {
                thread: self.thread,
                tab,
            });
            let tabs = TABS.with_borrow(|tabs| {
                tabs.iter()
                    .filter(|(_, t)| t.thread == self.thread)
                    .map(|(id, t)| json!({"tab":id,"url":t.url,"title":t.title}))
                    .collect()
            });
            Target {
                tab,
                tabs,
                client,
                stop: self.stop,
            }
        });
        let _ = self.reply.send(result);
    }
}

pub fn execute(thread: u64, request: &str, stop: &Arc<AtomicBool>, timeout: Duration) -> String {
    let run = || -> Result<Value, String> {
        let args: Value = serde_json::from_str(request).map_err(|_| "Invalid browser request")?;
        let (reply, rx) = mpsc::channel();
        channel()
            .0
            .try_send(Event::Command(Request {
                thread,
                args: args.clone(),
                reply,
                stop: stop.clone(),
            }))
            .map_err(|_| "Browser unavailable")?;
        let mut target = rx.recv_timeout(timeout).map_err(|_| "Browser command timed out")??;
        let mut result = target.run(&args)?;
        let status = target.status()?;
        for entry in &mut target.tabs {
            if entry["tab"] == target.tab {
                entry["url"] = status["url"].clone();
                entry["title"] = status["title"].clone();
            }
        }
        result["status"] = status;
        result["tabs"] = json!(target.tabs);
        Ok(result)
    };
    run().unwrap_or_else(|error| json!({"error":error})).to_string()
}

impl Target {
    fn check(&self, write: bool) -> Result<(), String> {
        let state = self.client.state.lock().unwrap();
        if self.stop.load(Ordering::Relaxed) || state.closed {
            return Err("Browser session ended.".into());
        }
        if write && state.user {
            return Err("The user has taken control. Ask them to hand it back before acting.".into());
        }
        Ok(())
    }
    fn call(&self, method: &'static str, params: Value) -> Result<Value, String> {
        self.check(false)?;
        self.client.call(method, params)
    }
    fn status(&self) -> Result<Value, String> {
        let history = self.call("Page.getNavigationHistory", json!({}))?;
        let i = history["currentIndex"].as_u64().unwrap_or_default() as usize;
        let entries = &history["entries"];
        let page = &entries[i];
        let state = self.client.state.lock().unwrap();
        let (width, height) = state.fixed.or(state.panel).unwrap_or((800, 600));
        Ok(
            json!({"tab":self.tab,"url":page["url"],"title":page["title"],"loading":state.loading,
            "canGoBack":i>0 && entries[i-1]["url"]!="about:blank","canGoForward":!entries[i+1].is_null(),
            "control":if state.user{"user"}else{"agent"},"error":state.error,"viewport":{"width":width,"height":height}}),
        )
    }
    fn script(&self, expression: String, isolated: bool, write: bool) -> Result<Value, String> {
        let mut params = json!({"expression":expression,"awaitPromise":true,"returnByValue":true,"timeout":8000});
        if isolated {
            let tree = self.call("Page.getFrameTree", json!({}))?;
            let world = self.call(
                "Page.createIsolatedWorld",
                json!({"frameId":tree["frameTree"]["frame"]["id"],"worldName":"kiln"}),
            )?;
            params["contextId"] = world["executionContextId"].clone();
        }
        self.check(write)?;
        let mut value = self.call("Runtime.evaluate", params)?;
        if let Some(error) = value.get("exceptionDetails") {
            return Err(error["exception"]["description"]
                .as_str()
                .or(error["text"].as_str())
                .unwrap_or("Script failed")
                .into());
        }
        Ok(value["result"]["value"].take())
    }
    fn settle(&self) -> Result<(), String> {
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            std::thread::sleep(Duration::from_millis(150));
            self.check(false)?;
            if !self.client.state.lock().unwrap().loading || Instant::now() >= until {
                return Ok(());
            }
        }
    }
    fn run(&self, args: &Value) -> Result<Value, String> {
        let action = args["action"].as_str().unwrap_or_default();
        self.check(!matches!(action, "status" | "snapshot" | "wait_for"))?;
        match action {
            "status" => {}
            "navigate" => {
                self.client.pointer(None);
                match args["history"].as_str() {
                    Some("reload") => {
                        self.call("Page.reload", json!({}))?;
                    }
                    Some("back" | "forward") => self
                        .client
                        .send("history", json!(if args["history"] == "back" { -1 } else { 1 })),
                    _ => {
                        let url = args["url"]
                            .as_str()
                            .and_then(address)
                            .ok_or("Provide an HTTP or HTTPS URL.")?;
                        let result = self.call("Page.navigate", json!({"url":url}))?;
                        if let Some(error) = result["errorText"].as_str() {
                            return Err(error.into());
                        }
                    }
                }
                self.settle()?;
            }
            "snapshot" => {
                let mut reply = json!({});
                match self.script("kiln.snapshot(20000)".into(), true, false) {
                    Ok(tree) => reply["page"] = tree,
                    Err(error) => reply["pageError"] = error.into(),
                }
                let console = std::mem::take(&mut self.client.state.lock().unwrap().console);
                if !console.is_empty() {
                    reply["console"] = json!(console)
                }
                if args["image"] == true {
                    match self.call("Page.captureScreenshot", json!({"format":"png"})) {
                        Ok(mut image) => reply["image"] = image["data"].take(),
                        Err(error) => reply["imageError"] = error.into(),
                    }
                }
                return Ok(reply);
            }
            "wait_for" => {
                if !["text", "selector", "url"].iter().any(|k| args[k].is_string()) {
                    return Err("Provide text, selector or url.".into());
                }
                let until = Instant::now()
                    + Duration::from_millis(args["timeout_ms"].as_f64().unwrap_or(10000.).clamp(0., 30000.) as u64);
                loop {
                    self.check(false)?;
                    let result = self.script(format!("kiln.matches({args})"), true, false);
                    if matches!(&result,Ok(v) if *v==true) {
                        return Ok(json!({"text":"Conditions met."}));
                    }
                    if Instant::now() >= until {
                        return Err(result
                            .err()
                            .unwrap_or_else(|| "Timed out before conditions matched.".into()));
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
            }
            "act" => {
                let result = self.script(format!("kiln.actWithPosition({args})"), true, true)?;
                self.client.pointer(
                    result["x"]
                        .as_f64()
                        .zip(result["y"].as_f64())
                        .map(|(x, y)| (x as f32, y as f32)),
                );
                self.settle()?;
                return Ok(json!({"text":result["text"]}));
            }
            "evaluate" => {
                let script = args["script"]
                    .as_str()
                    .filter(|s| s.len() <= 32000)
                    .ok_or("Provide a script of at most 32000 characters.")?;
                let result = self.script(format!("(async()=>{{\n{script}\n}})()"), false, true)?;
                return Ok(json!({"text":result.to_string().chars().take(64000).collect::<String>()}));
            }
            "resize" => {
                let size = match args["preset"].as_str() {
                    Some("fill") => json!({}),
                    Some("phone") => json!({"width":390,"height":844}),
                    Some("tablet") => json!({"width":768,"height":1024}),
                    Some("desktop") => json!({"width":1280,"height":800}),
                    _ => {
                        let dim = |key: &str| {
                            args[key]
                                .as_f64()
                                .filter(|v| (200.0..=4000.0).contains(v))
                                .map(|v| v.round() as u32)
                                .ok_or("Provide a preset or dimensions from 200 to 4000.")
                        };
                        json!({"width":dim("width")?,"height":dim("height")?})
                    }
                };
                self.call("resize", size)?;
            }
            _ => return Err("Unknown browser action.".into()),
        }
        Ok(json!({}))
    }
}
pub(super) fn forget(thread: u64) {
    for map in [&LAST, &SHOWN] {
        map.with_borrow_mut(|m| m.remove(&thread));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tab_selection_is_scoped_to_the_turn() {
        let a = create(11);
        let b = create(22);
        assert!(select(11, &json!({"tab":b})).is_err());
        let c = select(11, &json!({"action":"navigate","new_tab":true})).unwrap();
        assert_ne!(a, c);
        SHOWN.with_borrow_mut(|m| m.insert(11, a));
        assert_eq!(select(11, &json!({})).unwrap(), a);
        LAST.with_borrow_mut(|m| m.insert(11, c));
        assert_eq!(select(11, &json!({})).unwrap(), c);
        close(c);
        assert_eq!(select(11, &json!({})).unwrap(), a);
        close_thread(11);
        close_thread(22);
    }

    #[cfg(feature = "preview")]
    #[test]
    #[ignore = "requires Chromium and an offscreen renderer"]
    fn browser_tools_use_the_visible_tab() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
        };
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for socket in server.incoming() {
                let mut socket = socket.unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                let mut buf = [0; 4096];
                if socket.read(&mut buf).is_err() || !buf.starts_with(b"GET ") {
                    continue;
                }
                socket.write_all(concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n",
                    "<title>Local preview</title><style>body{margin:0}button{width:200px;height:80px}</style>",
                    "<button onclick='this.textContent=\"Saved\"'>Save</button><script>console.error('test log')</script>"
                ).as_bytes()).unwrap();
                break;
            }
        });
        let mut app = gpui::HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(crate::assets::Assets),
            gpui_platform::current_headless_renderer,
        );
        app.allow_parking();
        let tab = create(55);
        let theme = Theme::of(kiln_core::Palette::Kiln, false, "DejaVu Sans");
        let window = app.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: gpui::size(px(480.), px(670.)),
                    })),
                    show: false,
                    focus: false,
                    ..Default::default()
                },
                |window, cx| {
                    let composer = cx.focus_handle();
                    Panel { tab, theme, composer }.view(window, cx, true).unwrap()
                },
            )
            .unwrap()
        });
        let bridge = crate::browser::Bridge::start(55).unwrap();
        let path = bridge.path();
        let worker = std::thread::spawn(move || {
            let call = |name: &str, args: Value| {
                let mut out = vec![];
                let request = json!({"id":1,"method":"tools/call","params":{"name":name,"arguments":args}});
                kiln_agent::browser::serve(&path, request.to_string().as_bytes(), &mut out).unwrap();
                let result = serde_json::from_slice::<Value>(&out).unwrap()["result"].clone();
                assert_eq!(result["isError"], false, "{}", result["content"][0]["text"]);
                result["content"].clone()
            };
            call("browser_navigate", json!({"url":url}));
            call(
                "browser_wait_for",
                json!({"text":"Save","selector":"button","timeout_ms":1000}),
            );
            let snapshot = call("browser_snapshot", json!({"image":true}));
            let text = snapshot[0]["text"].as_str().unwrap();
            assert!(text.contains("test log") && text.contains("ref=e1"), "{text}");
            assert!(snapshot[1]["data"].as_str().unwrap().starts_with("iVBOR"));
            call("browser_resize", json!({"preset":"phone"}));
            let result = call("browser_evaluate", json!({"script":"return [innerWidth,innerHeight]"}));
            assert!(result[0]["text"].as_str().unwrap().contains("[390,844]"));
            call("browser_act", json!({"kind":"click","ref":"e1"}));
            call("browser_wait_for", json!({"text":"Saved","timeout_ms":1000}));
            call("browser_status", json!({}));
        });
        let until = Instant::now() + Duration::from_secs(25);
        while !worker.is_finished() {
            assert!(Instant::now() < until);
            app.update(|cx| {
                while let Ok(event) = channel().1.try_recv() {
                    if let Event::Command(request) = event {
                        cx.update_window(window.into(), |_, window, cx| {
                            let composer = cx.focus_handle();
                            request.route(theme, composer, window, cx);
                        })
                        .unwrap();
                    }
                }
            });
            app.update(|cx| {
                cx.update_window(window.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap()
            });
            app.run_until_parked();
            app.advance_clock(Duration::from_millis(5));
            std::thread::sleep(Duration::from_millis(5));
        }
        worker.join().unwrap();
        app.update(|cx| {
            window
                .update(cx, |page, _, cx| {
                    assert_eq!(page.pointer, Some((100., 40.)));
                    assert_eq!(page.input.read(cx).text(), super::super::url(tab));
                    assert!(page.image.is_some());
                    let (origin, scale) = page.transform();
                    assert!(origin.x > page.bounds.get().origin.x);
                    assert!(scale > 0. && scale < 1.);
                    let client = page.client.clone().unwrap();
                    client.state.lock().unwrap().user = true;
                    let target = Target {
                        tab,
                        tabs: vec![],
                        client,
                        stop: Arc::new(AtomicBool::new(false)),
                    };
                    assert!(target.run(&json!({"action":"evaluate","script":"return 1"})).is_err());
                    assert!(target.run(&json!({"action":"status"})).is_ok());
                })
                .unwrap();
            close_thread(55);
        });
    }
}
