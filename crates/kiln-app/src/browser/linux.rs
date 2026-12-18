mod agent;
mod chrome;
use crate::{
    text_input::{InputEvent, TextInput},
    theme::Theme,
};
pub use agent::{Request, execute};
use chrome::{Client, Update};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point, RenderImage, ScrollEvent, Window, canvas, div, img,
    prelude::*, px,
};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::Arc,
};

#[derive(Default)]
struct Tab {
    thread: u64,
    url: String,
    title: String,
    view: Option<Entity<Page>>,
}
thread_local! {
    static TABS: RefCell<HashMap<u64,Tab>> = RefCell::default();
    static NEXT: Cell<u64> = const { Cell::new(1) };
}
pub fn create(thread: u64) -> u64 {
    restore(thread, "")
}
pub fn restore(thread: u64, url: &str) -> u64 {
    let id = NEXT.with(|next| next.replace(next.get() + 1));
    TABS.with_borrow_mut(|tabs| {
        tabs.insert(
            id,
            Tab {
                thread,
                url: url.into(),
                title: String::new(),
                view: None,
            },
        )
    });
    id
}
pub fn url(tab: u64) -> String {
    TABS.with_borrow(|tabs| tabs.get(&tab).map(|t| t.url.clone()).unwrap_or_default())
}
pub fn close(tab: u64) {
    TABS.with_borrow_mut(|tabs| tabs.remove(&tab));
}
pub fn close_thread(thread: u64) {
    TABS.with_borrow_mut(|tabs| tabs.retain(|_, t| t.thread != thread));
    agent::forget(thread);
}

fn address(input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    let raw = if input.bytes().all(|b| b.is_ascii_digit()) {
        format!("http://localhost:{input}")
    } else if input.contains("://") {
        input.to_string()
    } else {
        format!("http://{input}")
    };
    let url = url::Url::parse(&raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.into())
}

#[derive(IntoElement)]
struct Panel {
    tab: u64,
    theme: Theme,
    composer: FocusHandle,
}
pub fn panel(tab: u64, theme: &Theme, composer: FocusHandle) -> impl IntoElement {
    Panel {
        tab,
        theme: *theme,
        composer,
    }
}
impl Panel {
    fn view(&self, window: &mut Window, cx: &mut App, shown: bool) -> Option<Entity<Page>> {
        let view = TABS.with_borrow_mut(|tabs| {
            let tab = tabs.get_mut(&self.tab)?;
            if shown {
                agent::SHOWN.with_borrow_mut(|m| m.insert(tab.thread, self.tab));
            }
            Some(
                tab.view
                    .get_or_insert_with(|| {
                        cx.new(|cx| {
                            Page::new(self.tab, &tab.url, shown, self.theme, self.composer.clone(), window, cx)
                        })
                    })
                    .clone(),
            )
        });
        if let Some(view) = &view {
            view.update(cx, |page, _| {
                page.theme = self.theme;
                page.composer = self.composer.clone();
            });
        }
        view
    }
}
impl RenderOnce for Panel {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let view = self.view(window, cx, true);
        div().flex_1().min_h_0().flex().flex_col().children(view)
    }
}

struct Page {
    tab: u64,
    input: Entity<TextInput>,
    focus: FocusHandle,
    composer: FocusHandle,
    theme: Theme,
    client: Option<Arc<Client>>,
    user_control: bool,
    pointer: Option<(f32, f32)>,
    pointer_timer: Option<gpui::Task<()>>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    image: Option<Arc<RenderImage>>,
    pending: Rc<RefCell<Vec<u64>>>,
    error: Option<String>,
}
impl Page {
    fn new(
        tab: u64,
        initial: &str,
        shown: bool,
        theme: Theme,
        composer: FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            let mut field = TextInput::new("Enter URL or port", window, cx);
            field.set_text(initial, cx);
            field
        });
        cx.subscribe_in(&input, window, |page, _, event, window, cx| {
            if matches!(event, InputEvent::Submit) {
                page.navigate(cx);
                if page.error.is_none() {
                    window.focus(&page.focus, cx);
                }
            }
        })
        .detach();
        cx.on_release(|page, cx| {
            if let Some(client) = &page.client {
                client.state.lock().unwrap().closed = true;
            }
            if let Some(old) = page.image.take() {
                cx.drop_image(old, None)
            }
        })
        .detach();
        let mut page = Self {
            tab,
            input,
            focus: cx.focus_handle(),
            composer,
            theme,
            client: None,
            user_control: false,
            pointer: None,
            pointer_timer: None,
            bounds: Default::default(),
            image: None,
            pending: Default::default(),
            error: None,
        };
        if initial.is_empty() && shown {
            window.focus(&page.input.focus_handle(cx), cx);
        } else if !initial.is_empty() {
            page.navigate(cx);
        }
        page
    }

    fn send(&self, method: &'static str, params: Value) {
        if let Some(client) = &self.client {
            client.send(method, params)
        }
    }

    fn navigate(&mut self, cx: &mut Context<Self>) {
        let Some(url) = address(self.input.read(cx).text()) else {
            self.error = Some("Enter an HTTP or HTTPS address or a port number.".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.connect(cx);
        self.send("Page.navigate", json!({"url":url}));
        cx.notify();
    }
    fn connect(&mut self, cx: &mut Context<Self>) {
        if self.client.is_none() {
            let (client, updates) = chrome::start();
            client.state.lock().unwrap().user = self.user_control;
            self.client = Some(Arc::new(client));
            self.bounds.set(Bounds::default());
            cx.spawn(async move |this, cx| {
                while let Ok(update) = updates.recv().await {
                    if this.update(cx, |page, cx| page.apply(update, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
    }

    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        match update {
            Update::Pointer(position) => {
                self.pointer = position;
                self.pointer_timer = position.map(|_| {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_secs(4)).await;
                        let _ = this.update(cx, |page, cx| {
                            page.pointer = None;
                            cx.notify();
                        });
                    })
                });
            }
            Update::Resized => self.pointer = None,
            Update::Frame(image, id) => {
                self.pending.borrow_mut().push(id);
                if let Some(old) = self.image.replace(image) {
                    cx.drop_image(old, None);
                }
            }
            Update::Page(url, title) => {
                let Some(url) = address(&url) else { return };
                TABS.with_borrow_mut(|tabs| {
                    if let Some(tab) = tabs.get_mut(&self.tab) {
                        tab.title = title.clone()
                    }
                });
                if url != self::url(self.tab) {
                    TABS.with_borrow_mut(|tabs| {
                        if let Some(tab) = tabs.get_mut(&self.tab) {
                            tab.url = url.clone()
                        }
                    });
                    self.input.update(cx, |input, cx| input.set_text(&url, cx));
                }
                let title = if title.is_empty() { url } else { title };
                let _ = super::channel()
                    .0
                    .try_send(super::Event::Title { tab: self.tab, title });
            }
            Update::Error(error) => {
                self.error = Some(error);
                self.client = None;
                self.pending.borrow_mut().clear();
            }
        }
        cx.notify();
    }

    fn transform(&self) -> (Point<Pixels>, f32) {
        let bounds = self.bounds.get();
        let Some((w, h)) = self.client.as_ref().and_then(|c| c.state.lock().unwrap().fixed) else {
            return (bounds.origin, 1.);
        };
        let size = bounds.size;
        let scale = (f32::from(size.width) / w as f32)
            .min(f32::from(size.height) / h as f32)
            .max(0.001);
        let offset = gpui::point(
            (size.width - px(w as f32 * scale)) * 0.5,
            (size.height - px(h as f32 * scale)) * 0.5,
        );
        (bounds.origin + offset, scale)
    }
    fn mouse(&self, kind: &str, pos: Point<Pixels>, button: &str, count: usize, delta: Point<Pixels>) {
        let (origin, scale) = self.transform();
        let p = (pos - origin) * (1. / scale);
        self.send(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind, "x": f32::from(p.x), "y": f32::from(p.y),
                "button": button, "clickCount": count,
                "deltaX": -f32::from(delta.x), "deltaY": -f32::from(delta.y)
            }),
        );
    }

    fn key(&self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        if k.key == "escape" {
            window.focus(&self.composer, cx);
            cx.stop_propagation();
            return;
        }
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform {
            return;
        }
        let (key, code, text) = match k.key.as_str() {
            "enter" => ("Enter", 13, "\r"),
            "tab" => ("Tab", 9, ""),
            "backspace" => ("Backspace", 8, ""),
            "delete" => ("Delete", 46, ""),
            "left" => ("ArrowLeft", 37, ""),
            "right" => ("ArrowRight", 39, ""),
            "up" => ("ArrowUp", 38, ""),
            "down" => ("ArrowDown", 40, ""),
            "space" => (" ", 32, " "),
            _ => {
                let Some(text) = k.key_char.as_deref() else { return };
                (text, 0, text)
            }
        };
        for kind in ["keyDown", "keyUp"] {
            self.send(
                "Input.dispatchKeyEvent",
                json!({
                    "type": kind, "key": key, "windowsVirtualKeyCode": code,
                    "text": if kind == "keyDown" { text } else { "" },
                    "modifiers": if k.modifiers.shift { 8 } else { 0 }
                }),
            );
        }
        cx.stop_propagation();
    }
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        self.input.update(cx, |field, _| {
            field.colors = crate::text_input::Colors {
                text: theme.text.into(),
                placeholder: theme.muted.into(),
                caret: theme.accent.into(),
                selection: gpui::Rgba { a: 0.3, ..theme.accent }.into(),
                ..Default::default()
            };
        });
        let mut bar = div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .text_sm()
            .text_color(theme.text);
        for (label, offset) in [("←", -1), ("→", 1), ("↻", 0)] {
            bar = bar.child(
                div()
                    .id(label)
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .hover(move |d| d.bg(theme.fill))
                    .child(label)
                    .on_click(cx.listener(move |page, _, _, cx| {
                        if label == "↻" && page.client.is_none() {
                            page.navigate(cx)
                        } else if offset == 0 {
                            page.send("Page.reload", json!({}));
                        } else {
                            page.send("history", json!(offset));
                        }
                    })),
            );
        }
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .bg(theme.fill)
                .rounded_md()
                .px_2()
                .py_1()
                .child(self.input.clone()),
        );
        let user = self.user_control;
        bar = bar.child(
            div()
                .id("control")
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_color(theme.accent)
                .hover(move |d| d.bg(theme.fill))
                .child(if user { "Allow agent" } else { "Take control" })
                .on_click(cx.listener(|page, _, _, cx| {
                    page.user_control = !page.user_control;
                    page.pointer = None;
                    if let Some(client) = &page.client {
                        client.state.lock().unwrap().user = page.user_control;
                    }
                    cx.notify();
                })),
        );
        let bounds = self.bounds.clone();
        let pending = self.pending.clone();
        let client = self.client.clone();
        let surface = canvas(
            |_, _, _| (),
            move |area, _, _, _| {
                let Some(client) = client else { return };
                if bounds.replace(area).size != area.size {
                    let dim = |p: Pixels| f32::from(p).round().clamp(1., 8192.) as u32;
                    client.send(
                        "Emulation.setDeviceMetricsOverride",
                        json!({
                            "width": dim(area.size.width), "height": dim(area.size.height),
                            "deviceScaleFactor": 1, "mobile": false
                        }),
                    );
                }
                // Acknowledge only painted frames so hidden tabs stop streaming.
                for id in pending.borrow_mut().drain(..) {
                    client.send("Page.screencastFrameAck", json!({"sessionId": id}));
                }
            },
        );
        let viewport = div()
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|page, e: &MouseDownEvent, window, cx| {
                    window.focus(&page.focus, cx);
                    page.mouse("mousePressed", e.position, "left", e.click_count, Default::default());
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|page, e: &MouseUpEvent, _, _| {
                    page.mouse("mouseReleased", e.position, "left", e.click_count, Default::default());
                }),
            )
            .on_mouse_move(cx.listener(|page, e: &MouseMoveEvent, _, _| {
                let button = if e.pressed_button == Some(MouseButton::Left) {
                    "left"
                } else {
                    "none"
                };
                page.mouse("mouseMoved", e.position, button, 0, Default::default());
            }))
            .on_scroll(cx.listener(|page, e: &ScrollEvent, _, cx| {
                page.mouse("mouseWheel", e.position, "none", 0, e.delta.pixel_delta(px(32.)));
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|page, e, window, cx| page.key(e, window, cx)))
            .children(
                self.image
                    .clone()
                    .map(|image| img(image).absolute().size_full().object_fit(ObjectFit::Contain)),
            )
            .child(surface.absolute().size_full())
            .children(self.pointer.filter(|_| !user).map(|(x, y)| {
                let (origin, scale) = self.transform();
                let offset = origin - self.bounds.get().origin;
                div()
                    .absolute()
                    .left(offset.x + px(x * scale - 2.))
                    .top(offset.y + px(y * scale - 2.))
                    .flex()
                    .items_start()
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                for (inset, color) in [(0., theme.window), (2., theme.accent)] {
                                    let mut arrow = gpui::PathBuilder::fill();
                                    let at = |x, y| bounds.origin + gpui::point(px(x), px(y));
                                    arrow.move_to(at(inset, inset));
                                    arrow.line_to(at(21. - inset * 2., 9.));
                                    arrow.line_to(at(12. - inset, 12. - inset));
                                    arrow.line_to(at(9., 21. - inset * 2.));
                                    arrow.close();
                                    if let Ok(path) = arrow.build() {
                                        window.paint_path(path, color);
                                    }
                                }
                            },
                        )
                        .size(px(19.)),
                    )
                    .child(
                        div()
                            .mt_4()
                            .rounded_md()
                            .px_1()
                            .text_xs()
                            .bg(theme.accent)
                            .text_color(theme.on_accent)
                            .child("Agent"),
                    )
            }));
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.window)
            .text_color(theme.text)
            .child(bar)
            .children(
                self.error
                    .clone()
                    .map(|error| div().p_2().text_sm().text_color(theme.text).child(error)),
            )
            .child(viewport)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalizes_dev_addresses() {
        assert_eq!(address(" 3000 ").unwrap(), "http://localhost:3000/");
        assert_eq!(address("127.0.0.1:8080/test").unwrap(), "http://127.0.0.1:8080/test");
        assert_eq!(address("https://example.org").unwrap(), "https://example.org/");
        for invalid in [
            "",
            "file:///etc/hosts",
            "javascript:alert(1)",
            "ftp://example.com",
            "99999",
        ] {
            assert!(address(invalid).is_none());
        }
    }

    #[test]
    fn closing_a_thread_preserves_other_tabs() {
        let a = restore(1, "http://localhost:3000/");
        let b = create(1);
        let c = restore(2, "http://localhost:8000/");
        assert_ne!(a, b);
        close_thread(1);
        assert!(url(a).is_empty());
        assert_eq!(url(c), "http://localhost:8000/");
        close(c);
    }

    #[test]
    #[ignore = "requires Chromium on PATH"]
    fn renders_local_page_and_clicks() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            time::{Duration, Instant},
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let mut request = [0; 4096];
                socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
                if socket.read(&mut request).is_err() || !request.starts_with(b"GET ") {
                    continue;
                }
                socket
                    .write_all(
                        concat!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n",
                            "<title>Ready</title><button style='width:200px;height:80px' ",
                            "onclick='location.hash=innerWidth'>Click</button>"
                        )
                        .as_bytes(),
                    )
                    .unwrap();
                break;
            }
        });
        let (client, updates) = chrome::start();
        client.send(
            "Emulation.setDeviceMetricsOverride",
            json!({"width":480,"height":360,"deviceScaleFactor":1,"mobile":false}),
        );
        client.send("Page.navigate", json!({"url":url}));
        let start = Instant::now();
        let mut frame = false;
        let mut clicked = false;
        let mut went_back = false;
        let mut went_forward = false;
        while start.elapsed() < Duration::from_secs(15) {
            match updates.try_recv() {
                Ok(Update::Error(error)) => panic!("{error}"),
                Ok(Update::Frame(_, id)) => {
                    frame = true;
                    client.send("Page.screencastFrameAck", json!({"sessionId":id}));
                }
                Ok(Update::Page(page, _)) if clicked && page == url => {
                    went_back = true;
                    client.send("history", json!(1));
                }
                Ok(Update::Page(ref page, ref title)) if page == &url && title == "Ready" => {
                    for kind in ["mousePressed", "mouseReleased"] {
                        client.send(
                            "Input.dispatchMouseEvent",
                            json!({"type":kind,"x":35,"y":30,"button":"left","clickCount":1}),
                        );
                    }
                }
                Ok(Update::Page(page, _)) if page.ends_with("#480") => {
                    if went_back {
                        went_forward = true;
                    } else {
                        clicked = true;
                        client.send("history", json!(-1));
                    }
                }
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
            if went_forward && frame {
                return;
            }
        }
        panic!("frame={frame}, clicked={clicked}, went_back={went_back}, went_forward={went_forward}");
    }

    #[cfg(feature = "preview")]
    #[test]
    fn escape_returns_page_focus_to_composer() {
        let mut app = gpui::HeadlessAppContext::with_platform(
            gpui_platform::current_platform(true).text_system(),
            Arc::new(crate::assets::Assets),
            gpui_platform::current_headless_renderer,
        );
        app.allow_parking();
        app.update(|cx| {
            let window = cx
                .open_window(
                    gpui::WindowOptions {
                        show: false,
                        focus: false,
                        ..Default::default()
                    },
                    |window, cx| {
                        let composer = cx.focus_handle();
                        let theme = Theme::of(kiln_core::Palette::Kiln, false, "DejaVu Sans");
                        cx.new(|cx| Page::new(1, "", true, theme, composer, window, cx))
                    },
                )
                .unwrap();
            let (focus, composer) = window
                .update(cx, |page, _, _| (page.focus.clone(), page.composer.clone()))
                .unwrap();
            cx.update_window(window.into(), |_, window, cx| {
                window.focus(&focus, cx);
                window.draw(cx).clear(cx);
                assert!(focus.is_focused(window));
                window.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
                assert!(composer.is_focused(window));
            })
            .unwrap();
        });
    }
}
