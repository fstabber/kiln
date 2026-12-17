//! Isolated native UI capture for development.
use gpui::{point, px, size, AppContext, Bounds, WindowBounds, WindowOptions};
use kiln_core::{Agent, Appearance, Attachment, Message, Palette, Status, Store};
use serde::Deserialize;
use std::{path::PathBuf, time::Instant};

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum View {
    #[default]
    Workspace,
    Thread,
    Composer,
    Sidebar,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Type { text: String },
    Submit,
    Reply { text: String },
    Theme { theme: Appearance },
    View { view: View },
    Panel { open: bool },
    /// Show a checkout review with sample file changes.
    Changes { #[serde(default)] split: bool, #[serde(default)] wide: bool },
    Scroll { pixels: f32 },
    /// Find `text` in the conversation, then step `next` occurrences on.
    Find {
        text: String,
        #[serde(default)]
        next: usize,
    },
    /// Open the Usage dialog on sample data: `limits`, `activity` or `spend`.
    Usage {
        tab: String,
        #[serde(default)]
        hover: Option<usize>,
        #[serde(default)]
        confirm: bool,
    },
    /// Open General settings with a sample update: `available`, `downloading`,
    /// `ready` or `failed`. The sidebar shows it too.
    Update { state: String },
    /// Open the Providers settings with Claude Code installed and Codex missing.
    Providers,
    /// Choose how much of the agent's activity the conversation shows: `full`, `problems`, `messages` or `answers`.
    Detail { mode: kiln_core::Detail },
    /// Add sample tool calls, one of them failed, before the shown thread's final reply, and open its work.
    Tools,
    /// A failed turn with a preserved reply and held follow-up.
    Interrupted,
    /// A response paused by closing Kiln.
    Paused,
    /// Give the shown thread a goal: `active`, `paused` or `achieved`.
    Goal { state: String },
    /// Show the thread details card.
    Details,
    Terminal,
    /// Open a side chat of the shown thread with one exchange, as `/side` does.
    /// With `stay`, the shown thread stays on screen.
    SideChat { prompt: String, reply: String, #[serde(default)] stay: bool, #[serde(default)] running: bool },
    /// Have the agent ask sample questions, waiting for answers.
    Question,
    /// Pick an option of the question in front, counting from zero.
    Pick { choice: usize },
    /// Have the agent ask to run a sample command, waiting for approval.
    Approval,
    /// Leave sample commands running in the background of the shown thread.
    Background,
    /// Give the shown thread's provider sample commands and skills.
    Commands,
    /// Paste `text` into the composer as a large paste does, as a text attachment.
    Paste { text: String },
    /// Add sample images to the draft and warm their production thumbnails.
    AttachImages { #[serde(default)] single: bool },
    /// Cite `text` from the shown thread's last agent reply, with an optional comment.
    Cite { text: String, comment: Option<String>, prefix: Option<String>, suffix: Option<String>, editing: Option<bool> },
    /// Follow the first quote of the last sent message back to its reply.
    FollowQuote,
    /// Choose the next row of the composer's command menu.
    MenuDown,
    /// Start a fresh provider session in the shown thread, as `/clear` does.
    Clear,
    /// Always allow the approval request in front for the rest of the thread.
    Always,
    /// Open the shown thread's Permissions menu.
    Permissions,
    /// Move the shown thread to a sample local ACP agent with reasoning, mode
    /// and on/off options, and open the model picker with the mode's values shown.
    AcpOptions,
    /// Open the model picker with the keyboard in its reasoning column, moved
    /// `down` rows from the current level as the arrow keys do.
    Effort {
        #[serde(default)]
        down: usize,
    },
    /// Open the model picker on sample OpenCode models, optionally searching.
    Models {
        #[serde(default)]
        search: String,
        #[serde(default)]
        antigravity: bool,
    },
    /// Settle the shown thread.
    Settle,
    /// Pin the shown thread.
    Pin,
    /// Open the shown thread's context menu in the sidebar.
    ThreadMenu,
    /// Open a sample image in the lightbox, optionally with its context menu
    /// or a save `notice` shown.
    Image { #[serde(default)] menu: bool, notice: Option<String> },
    /// Edit the shown thread's title in the sidebar, starting from `text`.
    Rename {
        text: String,
    },
    /// Ask to delete the shown thread, or delete it when it has no messages.
    Delete,
    /// Answer the delete question with Delete.
    ConfirmDelete,
    Hold,
}

#[derive(Deserialize)]
struct Step {
    #[serde(flatten)]
    action: Action,
    #[serde(default = "duration")]
    duration_ms: u32,
    #[serde(default = "one")]
    frames: u32,
}
fn duration() -> u32 {
    500
}
fn one() -> u32 {
    1
}

impl Step {
    fn validate(&self) -> Result<(), String> {
        if self.frames == 0
            || self.frames > 120
            || self.duration_ms == 0
            || !self.duration_ms.is_multiple_of(self.frames * 50)
        {
            return Err(
                "step duration must be a positive multiple of frames * 50 ms (1–120 frames)".into(),
            );
        }
        if self.frames > 1 && !matches!(self.action, Action::Type { .. } | Action::Reply { .. }) {
            return Err("only type and reply steps support multiple frames".into());
        }
        Ok(())
    }
}

struct Options {
    scene: String,
    appearance: Appearance,
    palette: Palette,
    width: u32,
    height: u32,
    output: PathBuf,
    view: View,
    crop: Option<[u32; 4]>,
    steps: Vec<Step>,
}

impl Options {
    fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut options = Self {
            scene: "conversation".into(),
            appearance: Appearance::Dark,
            palette: Palette::Kiln,
            width: 1280,
            height: 800,
            output: "preview.png".into(),
            view: View::Workspace,
            crop: None,
            steps: vec![],
        };
        let mut args = args;
        while let Some(flag) = args.next() {
            let value = args
                .next()
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag.as_str() {
                "--scene" if matches!(value.as_str(), "empty" | "conversation" | "home" | "readme") => {
                    options.scene = value
                }
                "--theme" => {
                    options.appearance = match value.as_str() {
                        "dark" => Appearance::Dark,
                        "light" => Appearance::Light,
                        _ => return Err("theme must be dark or light".into()),
                    }
                }
                "--palette" => {
                    options.palette = Palette::ALL
                        .into_iter()
                        .find(|palette| palette.label().eq_ignore_ascii_case(&value))
                        .ok_or("palette must be kiln, graphite or sage")?
                }
                "--size" => {
                    let (w, h) = value.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
                    options.width = w.parse().map_err(|_| "invalid width")?;
                    options.height = h.parse().map_err(|_| "invalid height")?;
                    if !(320..=4096).contains(&options.width)
                        || !(240..=4096).contains(&options.height)
                    {
                        return Err("size must be between 320x240 and 4096x4096".into());
                    }
                }
                "--view" => {
                    options.view = serde_json::from_value(serde_json::Value::String(value))
                        .map_err(|e| e.to_string())?
                }
                "--crop" => {
                    let values: Vec<u32> = value
                        .split(',')
                        .map(str::parse)
                        .collect::<Result<_, _>>()
                        .map_err(|_| "crop must be X,Y,WIDTH,HEIGHT")?;
                    options.crop = Some(
                        values
                            .try_into()
                            .map_err(|_| "crop must have four values")?,
                    );
                }
                "--script" => {
                    let bytes = std::fs::read(value).map_err(|e| e.to_string())?;
                    options.steps = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
                }
                "--output" => options.output = value.into(),
                _ => return Err(format!("unknown option or scene: {flag} {value}")),
            }
        }
        if !matches!(
            options.output.extension().and_then(|s| s.to_str()),
            Some("png" | "gif" | "mp4")
        ) {
            return Err("output extension must be png, gif or mp4".into());
        }
        if let Some([x, y, w, h]) = options.crop {
            if w == 0
                || h == 0
                || x.saturating_add(w) > options.width
                || y.saturating_add(h) > options.height
            {
                return Err("crop must fit within the logical window size".into());
            }
        }
        let mut frames = 1u64;
        let mut duration = 500u64;
        for step in &options.steps {
            step.validate()?;
            frames += step.frames as u64;
            duration += step.duration_ms as u64;
        }
        if frames > 240 || duration > 60_000 {
            return Err("script limit is 240 frames and 60 seconds".into());
        }
        if options.scene == "empty" && matches!(options.view, View::Composer) {
            return Err("composer view needs conversation scene".into());
        }
        Ok(options)
    }

    fn store(&self) -> Store {
        let mut store = Store::default();
        store.settings.appearance = self.appearance;
        store.settings.palette = self.palette;
        if self.scene == "home" {
            store.settled_collapsed = true;
            for (title, agent, at, status, unread, settled) in [
                ("Ship the release notes", Agent::Claude, 2, Status::Idle, false, false),
                ("Native UI previews", Agent::Codex, 50, Status::Running, false, false),
                ("Fix sidebar drag and drop", Agent::Claude, 40, Status::Idle, true, false),
                ("Spell check the composer", Agent::Codex, 90, Status::Idle, false, false),
                ("Tidy the changelog", Agent::Claude, 300, Status::Idle, false, true),
                ("Old experiment", Agent::Codex, 3000, Status::Idle, false, true),
            ] {
                let id = store.add_projectless_thread(agent, crate::workspace::sidebar::now().saturating_sub(at * 60));
                let thread = store.thread_mut(id).unwrap();
                thread.title = title.into();
                thread.messages = vec![Message::user(title)];
                (thread.status, thread.unread) = (status, unread);
                if settled {
                    thread.settle();
                }
            }
            // The script settles the shown thread to go home.
            let shown = store.thread_ids(false)[0];
            store.workspace.selected = Some(shown);
        }
        if self.scene == "readme" {
            let now = crate::workspace::sidebar::now();
            for (name, agent, at, status, unread, settled, title) in README_THREADS {
                let p = store.add_project(&readme_dir(name));
                let id = store.add_thread(p, agent, now.saturating_sub(at * 60)).unwrap();
                let thread = store.thread_mut(id).unwrap();
                thread.title = title.into();
                thread.messages = vec![Message::user(title)];
                (thread.status, thread.unread) = (status, unread);
                if settled {
                    thread.settle();
                }
            }
            let shown = store.thread_ids(false)[0];
            store.workspace.selected = Some(shown);
            let asked = now.saturating_sub(5 * 60);
            let thread = store.thread_mut(shown).unwrap();
            thread.messages = vec![
                Message::user("Group sessions by day and make the next race easier to spot. Keep the calendar compact on smaller screens.").at(asked),
                Message::agent("I'll keep the schedule in local time, add clear day separators, and give the next session a subtle highlight.").at(asked + 10),
                Message::agent("The calendar now groups sessions by day, with the next session highlighted and finished sessions dimmed.\n\n- Added sticky day labels while scrolling.\n- Kept series colors and local start times visible.\n- Tightened spacing on mobile without hiding session details.\n\n```text\n✓ Calendar grouping and timezone checks\n✓ Keyboard navigation\n✓ Mobile layout at 375px and 768px\n```\n\nAll checks passed. The changes are ready to review.").at(asked + 60),
            ];
        }
        if self.scene == "conversation" {
            let id = store.add_projectless_thread(Agent::Codex, 0);
            store.workspace.panels.insert(
                id,
                kiln_core::store::SavedPanel {
                    open: false,
                    tabs: vec![],
                    active: None,
                },
            );
            let thread = store.thread_mut(id).unwrap();
            thread.title = "Native UI previews".into();
            thread.messages = vec![Message::user("Add a fast native preview workflow."),
                Message::agent("The preview renders the actual Kiln interface offscreen.\n\n- Isolated sample data\n- Native fonts and icons\n- Direct PNG capture\n\n```sh\nkiln preview --output preview.png\n```\n\nReady for review.")];
        }
        store
    }
}

/// The README screenshot: fictional projects, newest thread first.
const README_THREADS: [(&str, Agent, u64, Status, bool, bool, &str); 7] = [
    ("Outlap", Agent::Codex, 4, Status::Idle, false, false, "Make race weekends easier to scan"),
    ("Outlap", Agent::Claude, 7, Status::Running, false, false, "Add series filters"),
    ("Mulsanne", Agent::Claude, 12, Status::Idle, true, false, "Compare lap consistency"),
    ("Mulsanne", Agent::Codex, 14, Status::Idle, false, false, "Simplify the stint summary"),
    ("Kiln", Agent::Codex, 19, Status::Idle, false, false, "Improve keyboard navigation"),
    ("Kiln", Agent::Claude, 22, Status::Idle, false, false, "Keep project search fast"),
    ("Kiln", Agent::Claude, 24, Status::Idle, false, true, "Refine the empty state"),
];

/// Each README project's branch and icon. The folders are never read.
const README_PROJECTS: [(&str, &str, &[u8]); 3] = [
    ("Outlap", "master", br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><g stroke="#E5322D" stroke-width="2"><path d="M1 14 5 2M5 14 9 2M9 14 13 2M13 14 17 2"/></g></svg>"##),
    ("Mulsanne", "master", br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect width="16" height="16" rx="3" fill="#F5EFE6"/><path d="M3 13 8 3h2L5 13z" fill="#D81E2C"/><path d="M7 13l5-10h2L9 13z" fill="#1C1917"/></svg>"##),
    ("Kiln", "main", include_bytes!("../assets/brand/kiln-icon.svg")),
];

fn readme_dir(name: &str) -> PathBuf {
    PathBuf::from("/preview").join(name)
}

pub(crate) fn sample_attachments() -> &'static [Attachment] {
    static IMAGES: std::sync::LazyLock<[Attachment; 2]> = std::sync::LazyLock::new(|| {
        [("sunrise.png", 170), ("skyline.png", 235)].map(|(name, blue)| {
            let image = image::RgbaImage::from_fn(640, 400, |x, y| {
                let ridge = 180. + 55. * (x as f32 / 76. + blue as f32).sin();
                if y as f32 > ridge {
                    image::Rgba([31, 48, blue / 2, 255])
                } else {
                    image::Rgba([blue - (y / 5) as u8, 95 + (x / 8) as u8, blue, 255])
                }
            });
            let mut png = std::io::Cursor::new(Vec::new());
            image.write_to(&mut png, image::ImageFormat::Png).unwrap();
            crate::media::attach_image(name.into(), png.get_ref()).unwrap()
        })
    });
    &*IMAGES
}

pub(crate) fn run() {
    let args: Vec<_> = std::env::args().skip(2).collect();
    if args.iter().any(|arg| arg == "--help") {
        println!("kiln preview [--scene conversation|empty|home|readme] [--theme dark|light] [--palette kiln|graphite|sage] [--size 1280x800] [--view workspace|thread|composer|sidebar] [--crop X,Y,W,H] [--script steps.json] [--output preview.png|demo.gif|demo.mp4]");
        return;
    }
    if let Some(at) = args.iter().position(|arg| arg == "--server-script") {
        let script = args.get(at + 1).map(PathBuf::from).unwrap_or_default();
        let dark = !args.windows(2).any(|pair| pair[0] == "--theme" && pair[1] == "light");
        let (width, height) = args.windows(2).find(|pair| pair[0] == "--size")
            .and_then(|pair| pair[1].split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((1100, 720));
        crate::remote_server::preview::run(script, dark, width, height);
        return;
    }
    let options = Options::parse(args.into_iter()).unwrap_or_else(|error| {
        eprintln!("kiln preview: {error}");
        std::process::exit(2)
    });
    let started = Instant::now();
    // A headless app whose GPU renderer reads pixels back on Linux and macOS.
    let text = gpui_platform::current_platform(true).text_system();
    let mut cx = gpui::HeadlessAppContext::with_platform(
        text,
        std::sync::Arc::new(crate::assets::Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.allow_parking();
    // Images such as the sidebar's lockup load in the background, so wait for
    // the bundled ones before drawing the first frame.
    let bundled = [crate::assets::LOCKUP_DARK, crate::assets::LOCKUP_LIGHT, crate::assets::GEMINI].map(|path| {
        match gpui::ImageSource::from(path) {
            gpui::ImageSource::Resource(resource) => resource,
            _ => unreachable!("bundled images are resources"),
        }
    });
    let preview_attachments = options.steps.iter().any(|step| matches!(step.action, Action::AttachImages { .. }));
    let loaded = move |cx: &mut gpui::App| {
        let branding = bundled.iter().all(|resource| cx.fetch_asset::<gpui::ImgResourceLoader>(resource).is_some());
        let thumbnails = !preview_attachments || crate::media::warm_attachment_tiles(sample_attachments(), cx);
        branding && thumbnails
    };
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while !cx.update(&loaded) {
        if Instant::now() > deadline {
            eprintln!("kiln preview: bundled images did not load");
            std::process::exit(1);
        }
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(2));
        cx.advance_clock(std::time::Duration::from_millis(2));
    }
    cx.update(move |cx| render(cx, options, started));
}

fn render(cx: &mut gpui::App, options: Options, started: Instant) {
            let result = (|| -> Result<(), String> {
                crate::assets::load_icon_font(cx).map_err(|e| e.to_string())?;
                let store = options.store();
                let window = cx
                    .open_window(
                        WindowOptions {
                            window_bounds: Some(WindowBounds::Windowed(Bounds {
                                origin: point(px(-10000.), px(-10000.)),
                                size: size(px(options.width as f32), px(options.height as f32)),
                            })),
                            show: false,
                            focus: false,
                            titlebar: None,
                            ..Default::default()
                        },
                        |window, cx| {
                            cx.new(|cx| crate::workspace::Workspace::preview(store, window, cx))
                        },
                    )
                    .map_err(|e| e.to_string())?;
                if options.scene == "readme" {
                    let projects = README_PROJECTS.map(|(name, branch, icon)| (readme_dir(name), branch, icon));
                    window
                        .update(cx, |workspace, _, _| workspace.preview_projects(&projects))
                        .map_err(|e| e.to_string())?;
                }
                window
                    .update(cx, |workspace, _, cx| {
                        workspace.preview_step(&Action::View { view: options.view }, 1., true, cx)
                    })
                    .map_err(|e| e.to_string())??;
                let animated = options.output.extension().is_some_and(|s| s != "png");
                let mut output = if animated {
                    Some(Output::new(&options.output)?)
                } else {
                    None
                };
                if let Some(output) = &mut output {
                    output.frame(capture(cx, window.into(), &options)?, 500)?;
                }
                for step in &options.steps {
                    for frame in 1..=step.frames {
                        window
                            .update(cx, |workspace, _, cx| {
                                workspace.preview_step(
                                    &step.action,
                                    frame as f32 / step.frames as f32,
                                    frame == 1,
                                    cx,
                                )
                            })
                            .map_err(|e| e.to_string())??;
                        if let Some(output) = &mut output {
                            output.frame(
                                capture(cx, window.into(), &options)?,
                                step.duration_ms / step.frames,
                            )?;
                        }
                    }
                }
                if let Some(output) = output {
                    output.finish()?;
                } else {
                    capture(cx, window.into(), &options)?
                        .save_with_format(&options.output, image::ImageFormat::Png)
                        .map_err(|e| e.to_string())?;
                }
                eprintln!(
                    "Preview: {} ({:.0} ms)",
                    options.output.display(),
                    started.elapsed().as_secs_f64() * 1000.
                );
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("kiln preview: {error}");
                std::process::exit(1);
            }
            cx.quit();
}

fn capture(
    cx: &mut gpui::App,
    window: gpui::AnyWindowHandle,
    options: &Options,
) -> Result<image::RgbaImage, String> {
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        let mut image = window.render_to_image().map_err(|e| e.to_string())?;
        let scale = image.width() as f64 / options.width as f64;
        if let Some([x, y, w, h]) = options.crop {
            image = image::imageops::crop_imm(
                &image,
                (x as f64 * scale).round() as u32,
                (y as f64 * scale).round() as u32,
                (w as f64 * scale).round() as u32,
                (h as f64 * scale).round() as u32,
            )
            .to_image();
        }
        // Animation uses logical resolution to keep encoding and file sizes small.
        if options.output.extension().is_some_and(|s| s != "png") {
            let [_, _, w, h] = options
                .crop
                .unwrap_or([0, 0, options.width, options.height]);
            image = image::imageops::resize(&image, w, h, image::imageops::FilterType::Triangle);
        }
        Ok(image)
    })
    .map_err(|e| e.to_string())?
}

enum Output {
    Gif(image::codecs::gif::GifEncoder<std::fs::File>),
    Video {
        path: PathBuf,
        child: Option<std::process::Child>,
    },
}
impl Output {
    fn new(path: &std::path::Path) -> Result<Self, String> {
        if path.extension().is_some_and(|s| s == "gif") {
            let mut encoder = image::codecs::gif::GifEncoder::new_with_speed(
                std::fs::File::create(path).map_err(|e| e.to_string())?,
                30,
            );
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .map_err(|e| e.to_string())?;
            Ok(Self::Gif(encoder))
        } else {
            Ok(Self::Video {
                path: path.into(),
                child: None,
            })
        }
    }
    fn frame(&mut self, image: image::RgbaImage, duration_ms: u32) -> Result<(), String> {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        match self {
            Self::Gif(encoder) => encoder
                .encode_frame(image::Frame::from_parts(
                    image,
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(duration_ms, 1),
                ))
                .map_err(|e| e.to_string()),
            Self::Video { path, child } => {
                if child.is_none() {
                    *child = Some(
                        Command::new("ffmpeg")
                            .args([
                                "-hide_banner",
                                "-loglevel",
                                "error",
                                "-y",
                                "-f",
                                "rawvideo",
                                "-pixel_format",
                                "rgba",
                                "-video_size",
                                &format!("{}x{}", image.width(), image.height()),
                                "-framerate",
                                "20",
                                "-i",
                                "pipe:0",
                                "-an",
                                "-vf",
                                "pad=ceil(iw/2)*2:ceil(ih/2)*2",
                                "-c:v",
                                "libx264",
                                "-preset",
                                "fast",
                                "-crf",
                                "23",
                                "-pix_fmt",
                                "yuv420p",
                                "-movflags",
                                "+faststart",
                            ])
                            .arg(path)
                            .stdin(Stdio::piped())
                            .spawn()
                            .map_err(|e| {
                                format!("video export needs local ffmpeg with libx264: {e}")
                            })?,
                    );
                }
                let stdin = child
                    .as_mut()
                    .unwrap()
                    .stdin
                    .as_mut()
                    .ok_or("video encoder input closed")?;
                for _ in 0..duration_ms / 50 {
                    stdin.write_all(image.as_raw()).map_err(|e| e.to_string())?;
                }
                Ok(())
            }
        }
    }
    fn finish(mut self) -> Result<(), String> {
        if let Self::Video {
            child: Some(child), ..
        } = &mut self
        {
            drop(child.stdin.take());
            let status = child.wait().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err(format!("ffmpeg failed: {status}"));
            }
        }
        Ok(())
    }
}
impl Drop for Output {
    fn drop(&mut self) {
        if let Self::Video {
            child: Some(child), ..
        } = self
        {
            drop(child.stdin.take());
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_capture_requests_before_starting_the_app() {
        for args in [
            vec!["--size", "0x800"],
            vec!["--size", "4097x800"],
            vec!["--theme", "system"],
            vec!["--scene", "unknown"],
            vec!["--output"],
        ] {
            assert!(Options::parse(args.into_iter().map(String::from)).is_err());
        }
    }

    #[test]
    fn fixtures_have_no_project_paths_or_persisted_state() {
        for scene in ["conversation", "empty"] {
            let options = Options::parse(["--scene", scene].into_iter().map(String::from)).unwrap();
            let store = options.store();
            assert!(store.projects.is_empty());
            assert!(store.checkout_dirs().is_empty());
            assert_eq!(
                store.thread_ids(false).len(),
                usize::from(scene == "conversation")
            );
        }
    }
    #[test]
    fn validates_scripts_and_crop_bounds() {
        let steps: Vec<Step> =
            serde_json::from_str(include_str!("../../../docs/examples/preview-demo.json")).unwrap();
        assert_eq!(steps.len(), 5);
        for step in steps {
            step.validate().unwrap();
        }
        for json in [
            r#"{"action":"hold","frames":2}"#,
            r#"{"action":"type","text":"hi","frames":0}"#,
            r#"{"action":"hold","duration_ms":51}"#,
        ] {
            assert!(serde_json::from_str::<Step>(json)
                .unwrap()
                .validate()
                .is_err());
        }
        for args in [
            vec!["--crop", "1280,0,1,1"],
            vec!["--crop", "0,0,0,1"],
            vec!["--output", "demo.mov"],
            vec!["--view", "unknown"],
        ] {
            assert!(Options::parse(args.into_iter().map(String::from)).is_err());
        }
    }

    #[test]
    fn gif_export_preserves_frame_count_and_timing() {
        use image::AnimationDecoder;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo.gif");
        let mut output = Output::new(&path).unwrap();
        output
            .frame(
                image::RgbaImage::from_pixel(8, 6, image::Rgba([255, 0, 0, 255])),
                100,
            )
            .unwrap();
        output
            .frame(
                image::RgbaImage::from_pixel(8, 6, image::Rgba([0, 255, 0, 255])),
                500,
            )
            .unwrap();
        output.finish().unwrap();
        let decoder = image::codecs::gif::GifDecoder::new(std::io::BufReader::new(
            std::fs::File::open(path).unwrap(),
        ))
        .unwrap();
        let frames = decoder.into_frames().collect_frames().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].buffer().dimensions(), (8, 6));
        assert_eq!(frames[0].delay().numer_denom_ms(), (100, 1));
        assert_eq!(frames[1].delay().numer_denom_ms(), (500, 1));
    }
}
