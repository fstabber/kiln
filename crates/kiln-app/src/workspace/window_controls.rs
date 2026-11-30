//! Minimize, maximize and close for Windows, where the title bar is our own.
//!
//! Each button is a native caption area, so Windows handles the click, the
//! hover snap layouts on maximize, and the system behavior around them.
use super::*;
use assets::Icon;
use gpui::{rgb, WindowControlArea};

const BUTTON_WIDTH: f32 = 46.;
/// The header height, short of its bottom border.
const BUTTON_HEIGHT: f32 = TOOLBAR - 1.;

/// Room the top-right header keeps clear for the buttons.
pub(crate) const INSET: f32 = if cfg!(target_os = "windows") { BUTTON_WIDTH * 3. } else { 0. };

impl Workspace {
    /// The buttons pinned to the window's top-right corner, on Windows only.
    pub(super) fn window_controls(&self, window: &Window) -> Option<impl IntoElement> {
        if !cfg!(target_os = "windows") {
            return None;
        }
        let theme = self.theme;
        let button = |id: &'static str, icon: Icon, area: WindowControlArea| {
            let close = area == WindowControlArea::Close;
            div().id(id).occlude().flex().items_center().justify_center()
                .w(px(BUTTON_WIDTH)).h_full().text_color(theme.muted)
                .window_control_area(area)
                .map(|d| if close {
                    d.hover(|d| d.bg(rgb(0xc42b1c)).text_color(gpui::white()))
                } else {
                    d.hover(|d| d.bg(theme.hover).text_color(theme.text))
                })
                .child(assets::icon(icon, 14.))
        };
        let maximize = if window.is_maximized() { Icon::Copy } else { Icon::Square };
        Some(
            div().absolute().top_0().right_0().flex().h(px(BUTTON_HEIGHT))
                .child(button("window-minimize", Icon::Minus, WindowControlArea::Min))
                .child(button("window-maximize", maximize, WindowControlArea::Max))
                .child(button("window-close", Icon::X, WindowControlArea::Close)),
        )
    }
}
