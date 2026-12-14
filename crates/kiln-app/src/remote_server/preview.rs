//! Drive the real server view offscreen against a live Kiln Server, for testing.
//!
//! `kiln preview --scene server --server-script steps.json` runs each step in
//! order. Steps act through the same methods the view's buttons call, wait for
//! the server's state to arrive, and capture PNGs. The device file lives in
//! `KILN_STATE_DIR`, which must point at a temporary folder.

use super::RemoteServer;
use crate::theme::{ui_font, Theme};
use gpui::{point, px, size, App, AppContext, Bounds, WindowBounds, WindowHandle, WindowOptions};
use kiln_core::remote::{Decision, SecretAnswer};
use kiln_core::{Appearance, Palette, Status};
use serde::Deserialize;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
#[serde(tag = "step", rename_all = "snake_case", deny_unknown_fields)]
enum Step {
    /// Fill the pairing form as a user would, then press Pair device.
    Pair { url: String, code: String, cert: Option<PathBuf> },
    /// Wait for a state: `connected`, `thread`, `approval`, `secret`, `idle`, `changes`, or `text:…`.
    Wait { until: String, #[serde(default = "patience")] seconds: u64 },
    Select { thread: u64 },
    AddProject { dir: String },
    NewThread { project: String },
    Send { text: String },
    Answer { decision: Decision },
    Secret { value: String },
    Changes,
    Stop,
    Forget,
    Capture { output: PathBuf },
}

fn patience() -> u64 {
    20
}

pub(crate) fn run(script: PathBuf, dark: bool, width: u32, height: u32) {
    if std::env::var_os("KILN_STATE_DIR").is_none() {
        eprintln!("kiln preview: the server scene needs KILN_STATE_DIR set to a temporary folder");
        std::process::exit(2);
    }
    let steps: Vec<Step> = std::fs::read(&script).map_err(|e| e.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|e| e.to_string()))
        .unwrap_or_else(|error| {
            eprintln!("kiln preview: {}: {error}", script.display());
            std::process::exit(2)
        });
    gpui_platform::application().with_assets(crate::assets::Assets).run(move |cx| {
        if let Err(error) = crate::assets::load_icon_font(cx) {
            eprintln!("kiln preview: {error}");
            std::process::exit(1);
        }
        let font = ui_font(&cx.text_system().all_font_names());
        let appearance = if dark { Appearance::Dark } else { Appearance::Light };
        let window = cx.open_window(WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(-10000.), px(-10000.)),
                size: size(px(width as f32), px(height as f32)),
            })),
            show: false,
            focus: false,
            titlebar: None,
            ..Default::default()
        }, |window, cx| {
            let theme = Theme::new(window.appearance(), appearance, Palette::Kiln, font);
            cx.new(|cx| RemoteServer::new(theme, window, cx))
        });
        let window = match window {
            Ok(window) => window,
            Err(error) => {
                eprintln!("kiln preview: {error}");
                std::process::exit(1);
            }
        };
        cx.spawn(async move |cx| {
            let mut failed = None;
            for (index, step) in steps.into_iter().enumerate() {
                if let Err(error) = perform(window, step, cx).await {
                    failed = Some(format!("step {}: {error}", index + 1));
                    break;
                }
            }
            cx.update(|cx| {
                if let Some(error) = &failed {
                    eprintln!("kiln preview: {error}");
                    let _ = window.update(cx, |view, _, _| {
                        eprintln!("  connection: {:?}\n  action: {:?}", view.connection_notice, view.action_notice);
                    });
                }
                cx.quit();
            });
            if failed.is_some() {
                std::process::exit(1);
            }
        }).detach();
    });
}

type Act = Box<dyn FnOnce(&mut RemoteServer, &mut gpui::Context<RemoteServer>)>;

async fn perform(window: WindowHandle<RemoteServer>, step: Step, cx: &mut gpui::AsyncApp) -> Result<(), String> {
    let act = |cx: &mut gpui::AsyncApp, f: Act| {
        cx.update(|cx| window.update(cx, |view, _, cx| f(view, cx))).map_err(|e| e.to_string())
    };
    match step {
        Step::Pair { url, code, cert } => act(cx, Box::new(move |view, cx| {
            view.url.update(cx, |input, cx| input.set_text(&url, cx));
            view.code.update(cx, |input, cx| input.set_text(&code, cx));
            view.certificate = cert;
            view.pair(cx);
        })),
        Step::Select { thread } => act(cx, Box::new(move |view, cx| view.select(thread, cx))),
        Step::AddProject { dir } => act(cx, Box::new(move |view, cx| {
            view.project_path.update(cx, |input, cx| input.set_text(&dir, cx));
            view.add_project(cx);
        })),
        Step::NewThread { project } => act(cx, Box::new(move |view, cx| {
            let agent = view.live.as_ref().and_then(|live| live.snapshot.agents.first().copied())
                .unwrap_or(kiln_core::Agent::Claude);
            view.new_thread(project, agent, cx);
        })),
        Step::Send { text } => act(cx, Box::new(move |view, cx| {
            view.composer.update(cx, |input, cx| input.set_text(&text, cx));
            view.send(cx);
        })),
        Step::Answer { decision } => act(cx, Box::new(move |view, cx| view.answer_first(decision, cx))),
        Step::Secret { value } => act(cx, Box::new(move |view, cx| {
            if value.is_empty() {
                view.answer_secret(Some(SecretAnswer::Decline), cx);
            } else {
                view.secret_value.update(cx, |input, cx| input.set_text(&value, cx));
                view.answer_secret(None, cx);
            }
        })),
        Step::Changes => act(cx, Box::new(|view, cx| {
            if let Some(id) = view.selected {
                view.toggle_checkout_changes(id, cx);
            }
        })),
        Step::Stop => act(cx, Box::new(|view, cx| {
            if let Some(id) = view.selected {
                view.turn_action(id, "stop", cx);
            }
        })),
        Step::Forget => act(cx, Box::new(|view, cx| view.forget(cx))),
        Step::Wait { until, seconds } => {
            let deadline = Instant::now() + Duration::from_secs(seconds);
            loop {
                let done = cx.update(|cx| window.read_with(cx, |view, _| reached(view, &until)))
                    .map_err(|e| e.to_string())?;
                if done {
                    return Ok(());
                }
                if Instant::now() > deadline {
                    return Err(format!("timed out waiting for {until}"));
                }
                cx.background_executor().timer(Duration::from_millis(50)).await;
            }
        }
        Step::Capture { output } => cx.update(|cx| capture(cx, window, &output)),
    }
}

fn reached(view: &RemoteServer, until: &str) -> bool {
    let detail = view.live.as_ref().and_then(|live| live.detail.as_ref());
    let settled = !view.busy;
    settled && match until {
        "connected" => view.connected,
        "thread" => detail.is_some(),
        "approval" => detail.is_some_and(|d| !d.approvals.is_empty()),
        "secret" => detail.is_some_and(|d| !d.secrets.is_empty()),
        "idle" => detail.is_some_and(|d| d.thread.status == Status::Idle && !d.thread.live),
        "changes" => view.checkout_changes.as_ref().is_some_and(|review| review.ready()),
        "unpaired" => view.saved.is_none(),
        other => match other.strip_prefix("text:") {
            Some(text) => detail.is_some_and(|d| d.messages.iter().any(|m| m.body.contains(text)))
                || view.action_notice.as_deref().is_some_and(|n| n.contains(text))
                || view.connection_notice.as_deref().is_some_and(|n| n.contains(text)),
            None => false,
        },
    }
}

fn capture(cx: &mut App, window: WindowHandle<RemoteServer>, output: &std::path::Path) -> Result<(), String> {
    cx.update_window(window.into(), |_, window, cx| {
        window.draw(cx).clear(cx);
        match window.render_to_image() {
            Ok(image) => {
                image.save_with_format(output, image::ImageFormat::Png).map_err(|e| e.to_string())?;
                eprintln!("Preview: {}", output.display());
            }
            // Some platforms draw offscreen but cannot read the pixels back.
            Err(error) => eprintln!("Drawn, not saved ({error}): {}", output.display()),
        }
        Ok(())
    }).map_err(|e| e.to_string())?
}
