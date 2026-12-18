#[cfg(not(target_os = "linux"))]
use crate::theme::Theme;
use gpui::Window;
#[cfg(not(target_os = "linux"))]
use gpui::{canvas, prelude::*, Rgba};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{close, close_thread, create, panel, restore, url};

#[cfg(target_os = "macos")]
fn native_view(window: &Window) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::AppKit(handle) => Some(handle.ns_view.as_ptr()),
        _ => None,
    }
}

/// Hide native content before GPUI chooses the active sidebar or presents a modal.
pub fn hide(window: &Window) {
    #[cfg(target_os = "macos")]
    if let Some(view) = native_view(window) {
        unsafe extern "C" {
            fn kiln_browser_hide(view: *mut std::ffi::c_void);
        }
        unsafe { kiln_browser_hide(view) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Colors the native browser chrome takes from the Kiln palette, as `0xRRGGBBAA`.
#[cfg(not(target_os = "linux"))]
#[repr(C)]
#[derive(Clone, Copy)]
struct NativeTheme {
    window: u32,
    fill: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
}

#[cfg(not(target_os = "linux"))]
impl From<&Theme> for NativeTheme {
    fn from(theme: &Theme) -> Self {
        let pack = |c: Rgba| {
            let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
            byte(c.r) << 24 | byte(c.g) << 16 | byte(c.b) << 8 | byte(c.a)
        };
        Self {
            window: pack(theme.window),
            fill: pack(theme.fill),
            border: pack(theme.border),
            text: pack(theme.text),
            muted: pack(theme.muted),
            accent: pack(theme.accent),
        }
    }
}

/// The page area of browser tab `tab`.
#[cfg(not(target_os = "linux"))]
pub fn panel(tab: u64, theme: &Theme) -> impl IntoElement {
    let theme = NativeTheme::from(theme);
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            #[cfg(target_os = "macos")]
            if let Some(view) = native_view(window) {
                unsafe extern "C" {
                    fn kiln_browser_attach(
                        tab: u64,
                        view: *mut std::ffi::c_void,
                        x: f64,
                        y: f64,
                        width: f64,
                        height: f64,
                        theme: *const NativeTheme,
                    );
                }
                // Canvas bounds are logical pixels, matching AppKit points at any display scale.
                unsafe {
                    kiln_browser_attach(
                        tab,
                        view,
                        f32::from(bounds.origin.x) as f64,
                        f32::from(bounds.origin.y) as f64,
                        f32::from(bounds.size.width) as f64,
                        f32::from(bounds.size.height) as f64,
                        &theme,
                    )
                };
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (tab, theme, bounds, window);
        },
    )
    .size_full()
}

/// Open a new browser tab in `thread` and return its id.
#[cfg(not(target_os = "linux"))]
pub fn create(thread: u64) -> u64 {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn kiln_browser_create(thread: u64) -> u64;
        }
        unsafe { kiln_browser_create(thread) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = thread;
        0
    }
}

/// Reopen a saved address in a fresh native tab.
#[cfg(not(target_os = "linux"))]
pub fn restore(thread: u64, url: &str) -> u64 {
    let tab = create(thread);
    #[cfg(target_os = "macos")]
    if let Ok(url) = std::ffi::CString::new(url) {
        unsafe extern "C" { fn kiln_browser_restore(tab: u64, url: *const std::ffi::c_char); }
        unsafe { kiln_browser_restore(tab, url.as_ptr()) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = url;
    tab
}

#[cfg(not(target_os = "linux"))]
pub fn url(tab: u64) -> String {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" { fn kiln_browser_url(tab: u64) -> *const std::ffi::c_char; }
        let ptr = unsafe { kiln_browser_url(tab) };
        if !ptr.is_null() {
            return unsafe { std::ffi::CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = tab;
    String::new()
}

/// Discard a browser tab and its browsing data.
#[cfg(not(target_os = "linux"))]
pub fn close(tab: u64) {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn kiln_browser_close(tab: u64);
        }
        unsafe { kiln_browser_close(tab) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = tab;
}

/// Discard every browser tab of a deleted thread.
#[cfg(not(target_os = "linux"))]
pub fn close_thread(thread: u64) {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn kiln_browser_close_thread(thread: u64);
        }
        unsafe { kiln_browser_close_thread(thread) };
    }
    #[cfg(not(target_os = "macos"))]
    let _ = thread;
}

/// What the native browser reports to the tab strip.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum Event {
    #[cfg(target_os = "linux")]
    Command(linux::Request),
    /// A tab's page title, or its host while the page has none.
    Title { tab: u64, title: String },
    /// The agent sent a command to this tab, which may be new.
    AgentUsed { thread: u64, tab: u64 },
}

fn channel() -> &'static (async_channel::Sender<Event>, async_channel::Receiver<Event>) {
    static CHANNEL: std::sync::OnceLock<(async_channel::Sender<Event>, async_channel::Receiver<Event>)> =
        std::sync::OnceLock::new();
    CHANNEL.get_or_init(async_channel::unbounded)
}

/// Native browser events, for the workspace to apply.
pub fn events() -> async_channel::Receiver<Event> {
    channel().1.clone()
}

/// Called by the native browser on the main thread.
#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "C" fn kiln_browser_event(kind: u32, thread: u64, tab: u64, text: *const std::ffi::c_char) {
    let text = if text.is_null() {
        String::new()
    } else {
        // SAFETY: native code passes a NUL-terminated UTF-8 string that lives for this call.
        unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy().into_owned()
    };
    let event = match kind {
        0 => Event::Title { tab, title: text },
        _ => Event::AgentUsed { thread, tab },
    };
    let _ = channel().0.try_send(event);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod bridge;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use bridge::Bridge;
