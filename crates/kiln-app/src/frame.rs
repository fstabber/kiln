//! The window's saved position and size, so it reopens where it was left.

use gpui::{point, px, size, App, Bounds, Pixels, WindowBounds};
use kiln_core::settings::WindowFrame;

/// Size of a window that has no usable saved frame.
const DEFAULT_SIZE: (f32, f32) = (1280., 800.);

pub fn from_window(bounds: WindowBounds) -> WindowFrame {
    let (WindowBounds::Windowed(bounds) | WindowBounds::Maximized(bounds) | WindowBounds::Fullscreen(bounds)) = bounds;
    WindowFrame {
        x: f32::from(bounds.origin.x).round() as i32,
        y: f32::from(bounds.origin.y).round() as i32,
        width: f32::from(bounds.size.width).round().max(1.) as u32,
        height: f32::from(bounds.size.height).round().max(1.) as u32,
    }
}

/// The saved frame when its center is still on a display, otherwise a
/// default window centered on the primary display.
pub fn restore(saved: Option<WindowFrame>, cx: &App) -> Bounds<Pixels> {
    if let Some(frame) = saved {
        let bounds = Bounds::new(
            point(px(frame.x as f32), px(frame.y as f32)),
            size(px(frame.width as f32), px(frame.height as f32)),
        );
        let center = bounds.center();
        if cx.displays().iter().any(|display| display.bounds().contains(&center)) {
            return bounds;
        }
    }
    Bounds::centered(None, size(px(DEFAULT_SIZE.0), px(DEFAULT_SIZE.1)), cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maximized_window_saves_its_restore_frame() {
        let bounds = Bounds::new(point(px(-1440.4), px(80.)), size(px(1100.), px(720.6)));
        let frame = from_window(WindowBounds::Maximized(bounds));
        assert_eq!(frame, WindowFrame { x: -1440, y: 80, width: 1100, height: 721 });
    }
}
